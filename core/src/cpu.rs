mod decode;
mod exec;
mod fast;
mod instr;
mod operand;
mod registers;

use crate::mmu::MemoryBus;
use instr::Instr;
use registers::Registers;

pub struct Cpu {
    regs: Registers,
    /// 割り込みマスタ有効フラグ
    pub ime: bool,
    /// EI 命令後の1命令遅延フラグ
    ei_delay: bool,
    /// HALT 状態フラグ
    halted: bool,
    /// 割り込みがなくても HALT が終わるまでの M-cycle 数。速度の切り替え以外では `u32::MAX`
    halt_remaining: u32,
    /// HALT バグ: 次の fetch() で PC をインクリメントしない
    halt_bug: bool,
    /// 実行中の命令ユニット（step を内包）
    instr: Instr,
    /// 内部一時レジスタ（即値・アドレス・中間値。実機WZ相当）
    wz: u16,
    /// fetch 済みの次オペコード
    opcode: u8,
    /// 現命令が完了し、次の命令境界にいるか
    done: bool,
}

impl Cpu {
    pub fn new() -> Self {
        Self {
            regs: Registers::new(),
            ime: false,
            ei_delay: false,
            halted: false,
            halt_remaining: u32::MAX,
            halt_bug: false,
            instr: Instr::nop(),
            wz: 0,
            opcode: 0,
            done: true,
        }
    }

    /// BootROM をスキップして DMG の初期レジスタ値をセットする
    pub fn apply_dmg_init(&mut self) {
        self.regs.set_a(0x01);
        self.regs.set_f(0xB0);
        self.regs.set_b(0x00);
        self.regs.set_c(0x13);
        self.regs.set_d(0x00);
        self.regs.set_e(0xD8);
        self.regs.set_h(0x01);
        self.regs.set_l(0x4D);
        self.regs.sp = 0xFFFE;
        self.regs.pc = 0x0100;
    }

    /// BootROM をスキップして CGB の初期レジスタ値をセットする
    pub fn apply_cgb_init(&mut self) {
        self.regs.set_a(0x11); // CGB 識別値（A=0x11 で CGB と判定するソフトが多い）
        self.regs.set_f(0x80);
        self.regs.set_b(0x00);
        self.regs.set_c(0x00);
        self.regs.set_d(0xFF);
        self.regs.set_e(0x56);
        self.regs.set_h(0x00);
        self.regs.set_l(0x0D);
        self.regs.sp = 0xFFFE;
        self.regs.pc = 0x0100;
    }

    /// 命令境界にいるか
    #[inline(always)]
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// HALT 状態か
    #[inline(always)]
    pub fn is_halted(&self) -> bool {
        self.halted
    }

    /// 割り込みがなくても HALT が終わるまでの M-cycle 数。
    #[inline(always)]
    pub fn halt_remaining(&self) -> u32 {
        self.halt_remaining
    }

    /// HALT のまま `n` M-cycle 進める。`n` は [`Self::halt_remaining`] を超えない値であること。
    #[inline(always)]
    pub fn advance_halt(&mut self, n: u32) {
        if self.halt_remaining != u32::MAX {
            self.halt_remaining -= n;
        }
    }

    fn enter_halt<B: MemoryBus>(&mut self, bus: &mut B, remaining: u32) {
        self.halted = true;
        self.halt_remaining = remaining;
        bus.on_halt();
    }

    #[inline(always)]
    fn leave_halt<B: MemoryBus>(&mut self, bus: &mut B) {
        self.halted = false;
        bus.on_unhalt();
    }

    /// 命令単位の高速一括実行 (`run_fast`) に入れる状態か
    #[inline(always)]
    pub fn can_run_fast(&self, pending_irq: u8) -> bool {
        self.done
            && !self.halted
            && !self.ei_delay
            && !self.halt_bug
            && !(self.ime && pending_irq != 0)
    }

    /// HALT から割り込みに移るまでに、もう 1 M-cycle かかるか（gambatte の `tima` による推定）。
    /// VBlank と STAT は、この遅れを含めた時刻に PPU が要求するので、ここでは待たない。
    #[inline(always)]
    fn waits_after_halt(pending_irq: u8) -> bool {
        pending_irq != 0 && pending_irq & 0x03 == 0
    }

    /// 割り込みディスパッチ (5 M-cycle) を一括高速実行できる状態か
    #[inline(always)]
    pub fn can_dispatch_interrupt_fast(&self, pending_irq: u8) -> bool {
        self.done
            && !self.ei_delay
            && !self.halt_bug
            && self.ime
            && pending_irq != 0
            && !(self.halted && Self::waits_after_halt(pending_irq))
    }

    /// デバッグ用: 現在の PC・HALT 状態・IME。
    pub fn debug_state(&self) -> (u16, bool, bool) {
        (self.regs.pc, self.halted, self.ime)
    }

    /// デバッグ用: (A, HL, SP)。
    pub fn debug_regs(&self) -> (u8, u16, u16) {
        (self.regs.a(), self.regs.hl(), self.regs.sp)
    }

    /// 全レジスタ (AF, BC, DE, HL, SP, PC)。
    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> [u16; 6] {
        let r = &self.regs;
        [r.af(), r.bc(), r.de(), r.hl(), r.sp, r.pc]
    }

    /// 次のオペコードを先読みする（実機同様のオーバーラップ fetch）
    #[inline(always)]
    pub fn fetch<B: MemoryBus>(&mut self, bus: &B) {
        self.opcode = bus.read(self.regs.pc);
        if self.halt_bug {
            // HALT バグ: PC をインクリメントしない（次命令の第1オペランドが opcode と同じアドレスになる）
            self.halt_bug = false;
        } else {
            self.regs.pc = self.regs.pc.wrapping_add(1);
        }
    }

    /// 1 M-cycle 進める。完了なら次命令を decode、未完了なら現命令を継続する。
    pub fn emulate_cycle<B: MemoryBus>(&mut self, bus: &mut B) {
        if self.done {
            // === 命令境界 ===
            // EI の遅延処理: 前の命令が EI だったら今ここで IME を有効化。
            // ただし EI 直後の1命令は必ず実行してから割り込みをチェックする。
            let was_ei_delayed = self.ei_delay;
            if self.ei_delay {
                self.ei_delay = false;
                self.ime = true;
            }

            let pending = bus.ie() & bus.if_() & 0x1F;

            // HALT から割り込みか時間切れで復帰
            if self.halted {
                if pending != 0 || self.halt_remaining == 0 {
                    self.leave_halt(bus);
                    if self.ime && Self::waits_after_halt(pending) {
                        return;
                    }
                } else {
                    // まだ HALT 中: 命令境界を維持して待機
                    self.advance_halt(1);
                    return;
                }
            }

            // 割り込みディスパッチ（EI の直後サイクルはスキップ）か、通常 decode
            self.instr = if self.ime && pending != 0 && !was_ei_delayed {
                Instr::interrupt()
            } else {
                decode::decode(self.opcode)
            };
            self.done = false;
        }

        if self.instr.op.dispatch(self, bus) {
            self.fetch(bus);
            self.done = true;
        }
    }
}

#[cfg(test)]
mod tests {
    //! CPU再設計のベースライン安全網。
    //! 現行(static)実装はグローバル状態を共有するため `cargo test -- --test-threads=1` で直列実行する。
    //! 再設計後も同じ期待値が通ることを完了条件とする（サイクル数・フラグ・結果・割り込みタイミング）。
    use super::*;
    use crate::bootrom::Bootrom;
    use crate::mmu::Mmu;
    use crate::platform::NullCartridge;

    const PROG: u16 = 0xC000; // プログラム配置先(WRAM)
    const STACK: u16 = 0xD000; // スタック初期値

    /// プログラムを WRAM に配置し、最初の opcode を fetch 済みにした Cpu/Mmu を返す
    fn setup(program: &[u8]) -> (Cpu, Mmu<NullCartridge>) {
        let mut mmu = Mmu::new(Bootrom::disabled(), NullCartridge);
        let mut cpu = Cpu::new();
        for (i, &b) in program.iter().enumerate() {
            mmu.write(PROG + i as u16, b);
        }
        cpu.regs.pc = PROG;
        cpu.regs.sp = STACK;
        cpu.fetch(&mmu);
        (cpu, mmu)
    }

    /// 指定 M-cycle 数だけ実行
    fn run<B: MemoryBus>(cpu: &mut Cpu, mmu: &mut B, cycles: usize) {
        for _ in 0..cycles {
            cpu.emulate_cycle(mmu);
        }
    }

    // ── LD 8bit ─────────────────────────────
    #[test]
    fn ld_b_c_1cycle() {
        let (mut c, mut m) = setup(&[0x41]); // LD B,C
        c.regs.set_c(0x55);
        run(&mut c, &mut m, 1);
        assert_eq!(c.regs.b(), 0x55);
    }

    #[test]
    fn ld_a_d8_2cycle() {
        let (mut c, mut m) = setup(&[0x3E, 0x42]); // LD A,d8
        run(&mut c, &mut m, 2);
        assert_eq!(c.regs.a(), 0x42);
    }

    #[test]
    fn ld_a_hl_2cycle() {
        let (mut c, mut m) = setup(&[0x7E]); // LD A,(HL)
        c.regs.write_hl(0xC050);
        m.write(0xC050, 0x99);
        run(&mut c, &mut m, 2);
        assert_eq!(c.regs.a(), 0x99);
    }

    #[test]
    fn ld_hl_d8_3cycle() {
        let (mut c, mut m) = setup(&[0x36, 0x77]); // LD (HL),d8
        c.regs.write_hl(0xC050);
        run(&mut c, &mut m, 3);
        assert_eq!(m.read(0xC050), 0x77);
    }

    // ── LD 16bit ────────────────────────────
    #[test]
    fn ld_bc_d16_3cycle() {
        let (mut c, mut m) = setup(&[0x01, 0x34, 0x12]); // LD BC,d16
        run(&mut c, &mut m, 3);
        assert_eq!(c.regs.bc(), 0x1234);
    }

    #[test]
    fn ld_a16_sp_5cycle() {
        let (mut c, mut m) = setup(&[0x08, 0x50, 0xC0]); // LD (a16),SP
        c.regs.sp = 0x1234;
        run(&mut c, &mut m, 5);
        assert_eq!(m.read(0xC050), 0x34);
        assert_eq!(m.read(0xC051), 0x12);
    }

    // ── スタック ────────────────────────────
    #[test]
    fn push_bc_4cycle() {
        let (mut c, mut m) = setup(&[0xC5]); // PUSH BC
        c.regs.write_bc(0x1234);
        run(&mut c, &mut m, 4);
        assert_eq!(c.regs.sp, STACK - 2);
        assert_eq!(m.read(STACK - 1), 0x12);
        assert_eq!(m.read(STACK - 2), 0x34);
    }

    #[test]
    fn pop_bc_3cycle() {
        let (mut c, mut m) = setup(&[0xC1]); // POP BC
        c.regs.sp = STACK - 2;
        m.write(STACK - 2, 0x34);
        m.write(STACK - 1, 0x12);
        run(&mut c, &mut m, 3);
        assert_eq!(c.regs.bc(), 0x1234);
        assert_eq!(c.regs.sp, STACK);
    }

    // ── 分岐（オーバーラップfetchで完了時 PC = 宛先+1）───
    #[test]
    fn call_6cycle() {
        let (mut c, mut m) = setup(&[0xCD, 0x00, 0xD0]); // CALL 0xD000
        run(&mut c, &mut m, 6);
        assert_eq!(c.regs.sp, STACK - 2);
        // 戻りアドレス = CALL の次命令 0xC003
        assert_eq!(m.read(STACK - 1), 0xC0);
        assert_eq!(m.read(STACK - 2), 0x03);
        assert_eq!(c.regs.pc, 0xD001); // 0xD000 を fetch 済み
    }

    #[test]
    fn ret_4cycle() {
        let (mut c, mut m) = setup(&[0xC9]); // RET
        c.regs.sp = STACK - 2;
        m.write(STACK - 2, 0x00);
        m.write(STACK - 1, 0xD0); // 戻り先 0xD000
        run(&mut c, &mut m, 4);
        assert_eq!(c.regs.sp, STACK);
        assert_eq!(c.regs.pc, 0xD001);
    }

    #[test]
    fn jr_3cycle() {
        let (mut c, mut m) = setup(&[0x18, 0x05]); // JR +5
        run(&mut c, &mut m, 3);
        // オペランド後 0xC002 + 5 = 0xC007、fetch で +1
        assert_eq!(c.regs.pc, 0xC008);
    }

    #[test]
    fn jr_nz_taken_3cycle() {
        let (mut c, mut m) = setup(&[0x20, 0x05]); // JR NZ,+5
        c.regs.set_zf(false); // NZ 成立
        run(&mut c, &mut m, 3);
        assert_eq!(c.regs.pc, 0xC008);
    }

    #[test]
    fn jr_nz_not_taken_2cycle() {
        let (mut c, mut m) = setup(&[0x20, 0x05]); // JR NZ,+5
        c.regs.set_zf(true); // NZ 不成立
        run(&mut c, &mut m, 2);
        assert_eq!(c.regs.pc, 0xC003); // 分岐せず次命令を fetch
    }

    // ── ALU / フラグ ────────────────────────
    #[test]
    fn add_a_hl_2cycle() {
        let (mut c, mut m) = setup(&[0x86]); // ADD A,(HL)
        c.regs.set_a(0x01);
        c.regs.write_hl(0xC050);
        m.write(0xC050, 0x02);
        run(&mut c, &mut m, 2);
        assert_eq!(c.regs.a(), 0x03);
    }

    #[test]
    fn inc_hl_mem_3cycle() {
        let (mut c, mut m) = setup(&[0x34]); // INC (HL)
        c.regs.write_hl(0xC050);
        m.write(0xC050, 0x0F);
        run(&mut c, &mut m, 3);
        assert_eq!(m.read(0xC050), 0x10);
        assert!(c.regs.hf()); // ハーフキャリー
        assert!(!c.regs.zf());
    }

    // ── CB ──────────────────────────────────
    #[test]
    fn cb_swap_b_2cycle() {
        let (mut c, mut m) = setup(&[0xCB, 0x30]); // SWAP B
        c.regs.set_b(0x12);
        run(&mut c, &mut m, 2);
        assert_eq!(c.regs.b(), 0x21);
    }

    #[test]
    fn cb_bit0_b_2cycle() {
        let (mut c, mut m) = setup(&[0xCB, 0x40]); // BIT 0,B
        c.regs.set_b(0x01);
        run(&mut c, &mut m, 2);
        assert!(!c.regs.zf()); // bit0=1 → Z=0
    }

    #[test]
    fn cb_res0_hl_4cycle() {
        let (mut c, mut m) = setup(&[0xCB, 0x86]); // RES 0,(HL)
        c.regs.write_hl(0xC050);
        m.write(0xC050, 0xFF);
        run(&mut c, &mut m, 4);
        assert_eq!(m.read(0xC050), 0xFE);
    }

    #[test]
    fn cb_swap_hl_4cycle() {
        let (mut c, mut m) = setup(&[0xCB, 0x36]); // SWAP (HL)
        c.regs.write_hl(0xC050);
        m.write(0xC050, 0x12);
        run(&mut c, &mut m, 4);
        assert_eq!(m.read(0xC050), 0x21);
    }

    // ── 割り込み / 制御 ─────────────────────
    #[test]
    fn interrupt_dispatch() {
        // VBlank 割り込みでベクタ 0x0040 へ。SP に戻りアドレスを積む。
        // 実機に合わせ5 M-cycle: 内部NOP×2 → PCH push → PCL push → PC←ベクタ
        let (mut c, mut m) = setup(&[0x00]);
        c.ime = true;
        m.ie = 0x01; // VBlank 許可
        m.if_ = 0x01; // VBlank 要求
        // setup 直後が命令境界のため、最初の emulate_cycle で即割り込みディスパッチ開始。
        run(&mut c, &mut m, 5); // 割り込みディスパッチ（5 M-cycle）
        assert_eq!(c.regs.pc, 0x0041); // 0x0040 を fetch 済み
        assert!(!c.ime); // 割り込みで IME クリア
        assert_eq!(m.if_ & 0x01, 0); // 要求クリア
        assert_eq!(c.regs.sp, STACK - 2);
        // 戻りアドレス = 割り込み直前に実行するはずだった命令 (PROG)
        assert_eq!(m.read(STACK - 1), (PROG >> 8) as u8);
        assert_eq!(m.read(STACK - 2), PROG as u8);
    }

    /// 未定義命令を実行した CPU は、割り込みがあっても電源を切るまで動かない。
    #[test]
    fn undefined_opcodes_lock_the_cpu() {
        for opcode in [0xD3, 0xDB, 0xDD, 0xE3, 0xE4, 0xEB, 0xEC, 0xED, 0xF4, 0xFC, 0xFD] {
            let (mut c, mut m) = setup(&[opcode, 0x3C]); // <未定義>; INC A
            c.ime = true;
            run(&mut c, &mut m, 1);
            let locked = c.snapshot();
            m.ie = 0x01;
            m.if_ = 0x01;
            run(&mut c, &mut m, 100);
            assert_eq!((c.snapshot(), m.if_), (locked, 0x01), "{opcode:#04x}");
        }
    }

    #[test]
    fn ei_delayed_one_instruction() {
        // EI の次の1命令を実行してから割り込みが有効になる
        let (mut c, mut m) = setup(&[0xFB, 0x00]); // EI; NOP
        m.ie = 0x01;
        m.if_ = 0x01;
        run(&mut c, &mut m, 1); // EI 完了（この時点では IME まだ無効）
        assert!(!c.ime);
        run(&mut c, &mut m, 1); // NOP 完了。境界で IME 有効化されるが直後割り込みは次境界
        assert!(c.ime);
    }

    /// HALT からの割り込みは、VBlank と STAT 以外では 1 M-cycle 余分にかかる。IME=0 なら待たずに続ける。
    #[test]
    fn halt_takes_one_more_cycle_before_timer_and_serial_interrupts() {
        for (irq, ime, cycles) in [(0x01, true, 5), (0x02, true, 5), (0x04, true, 6), (0x08, true, 6), (0x04, false, 1)] {
            let (mut c, mut m) = setup(&[0x76, 0x3C]); // HALT; INC A
            c.ime = ime;
            m.ie = 0x1F;
            run(&mut c, &mut m, 10);
            assert!(c.halted);
            m.if_ = irq;
            let started = c.snapshot();
            run(&mut c, &mut m, cycles - 1);
            assert!(!c.done || c.snapshot() == started, "irq={irq:#04x}");
            run(&mut c, &mut m, 1);
            let expected = if ime { 0x0041 + 8 * irq.trailing_zeros() as u16 } else { PROG + 3 };
            assert_eq!((c.regs.pc, c.done), (expected, true), "irq={irq:#04x} ime={ime}");
        }
    }

    /// 割り込みに応じている間に次の要求が IF に見えると、IF を消す M-cycle までに見えたものは一緒に消える。
    /// タイマーの要求では、CGB のほうが 1 M-cycle 長く消える。
    #[test]
    fn acknowledging_timer_irq_clears_requests_that_just_became_visible() {
        for cgb in [false, true] {
            for visible_at in 2..=8 {
                let (mut c, mut m) = setup(&[]);
                m.set_cgb_mode(cgb);
                c.ime = true;
                m.ie = 0x04;
                m.if_ = 0x04;
                // 1024 M-cycle 周期で、`visible_at` M-cycle 目の終わりに要求が見えるようにする
                m.timer.set_counter(1024 - (visible_at - 1));
                m.write(0xFF05, 0xFF);
                m.write(0xFF07, 0x04);
                for cycle in 1..=10 {
                    c.emulate_cycle(&mut m);
                    m.if_ |= (m.timer.emulate_cycle() as u8) << 2;
                    assert!(cycle != visible_at || m.timer.irq_visible());
                }
                let last_cleared = if cgb { 4 } else { 3 };
                assert_eq!(m.if_ & 0x04 != 0, visible_at > last_cleared, "cgb={cgb} visible_at={visible_at}");
            }
        }
    }

    #[test]
    fn repeated_ei_does_not_postpone_interrupt() {
        let (mut c, mut m) = setup(&[0xFB, 0xFB, 0xFB]); // EI; EI; EI
        m.ie = 0x01;
        m.if_ = 0x01;
        run(&mut c, &mut m, 2 + 5);
        assert_eq!(c.regs.pc, 0x0041);
        // 2 個目の EI の直後に受け付ける
        assert_eq!(m.read(STACK - 2), PROG as u8 + 2);
    }

    #[test]
    fn interrupt_pending_at_ei_halt_returns_to_halt() {
        let (mut c, mut m) = setup(&[0xFB, 0x76]); // EI; HALT
        m.ie = 0x01;
        m.if_ = 0x01;
        run(&mut c, &mut m, 2 + 5);
        assert_eq!(c.regs.pc, 0x0041);
        assert_eq!(m.read(STACK - 2), PROG as u8 + 1);
        assert!(!c.halted);
    }

    /// PCH のプッシュが IE を書き換えると、応じる割り込みが変わる（なくなれば 0x0000 へ飛ぶ）。
    #[test]
    fn pushing_pch_onto_ie_changes_vector() {
        for (ie_after, vector, if_after) in [(0xC0u8, 0x0000u16, 0x03u8), (0xC2, 0x0048, 0x01)] {
            let (mut c, mut m) = setup(&[]);
            c.regs.pc = (ie_after as u16) << 8 | 0x01; // 戻り先は PC - 1
            c.regs.sp = 0x0000;
            c.ime = true;
            m.ie = 0x01;
            m.if_ = 0x03;
            run(&mut c, &mut m, 5);
            assert_eq!((c.regs.pc, m.if_), (vector + 1, if_after));
        }
    }
}
