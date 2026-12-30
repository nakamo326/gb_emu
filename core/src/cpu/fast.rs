//! 命令単位の高速直接実行パス (`Cpu::run_fast`)。
//!
//! 次の Timer / PPU イベントまでの予算 `max_cycles` 内で、I/O 領域 (`0xFF00..=0xFF7F`, `0xFFFF`) を
//! 触らない高頻度命令をステートマシン (`self.instr.step`) を経由せずに一括実行する。
//! I/O アクセス・イベント境界またぎ・稀な命令（HALT/STOP/EI/RETI 等）に遭遇した時点で即座に中断し、
//! 呼び出し側 (`GameBoy::run_frame`) が周辺回路を同期したうえで 1 M-cycle 厳密実行へフォールバックする。
//! これにより `blargg` 系のサイクル厳密精度を 100% 保ったまま、ディスパッチと周辺回路の呼び出し回数を大幅に削減する。

use super::Cpu;
use super::registers::{REG_A, REG_B, REG_C, REG_D, REG_E, REG_H, REG_L};
use crate::mmu::MemoryBus;

/// Timer / PPU I/O / APU / IF / IE を含まない安全なアドレスか（読み書き両用）。
/// - `0x0000..=0xFEFF` (ROM / VRAM / SRAM / WRAM / OAM): PPU モードと OAM DMA の状態はイベント境界まで不変のため安全
/// - `0xFF80..=0xFFFE` (HRAM): 周辺回路非依存のため安全
/// - `0xFF00..=0xFF7F` (I/O) と `0xFFFF` (IE): 周辺回路同期が必要なため除外
#[inline(always)]
fn is_non_io(addr: u16) -> bool {
    addr < 0xFF00 || addr.wrapping_sub(0xFF80) < 0x7F
}

/// PPU モード遷移・LY/STAT 更新・Timer 割り込みに一切影響されない読み出し/フェッチ先か (ROM / WRAM / HRAM)。
#[inline(always)]
fn is_ppu_independent_read(addr: u16) -> bool {
    addr < 0x8000 || is_ppu_independent_write(addr)
}

/// PPU モード遷移・Cartridge MBC に一切影響しない書き込み先か (WRAM / Echo RAM / HRAM)。
#[inline(always)]
fn is_ppu_independent_write(addr: u16) -> bool {
    addr.wrapping_sub(0xC000) < 0x3E00 || addr.wrapping_sub(0xFF80) < 0x7F
}

/// `sp` と `sp + 1` がともに WRAM/Echo 域にあるか。
#[inline(always)]
fn is_wram_pair(sp: u16) -> bool {
    sp.wrapping_sub(0xC000) < 0x3DFF
}

/// 命令オペランド読出 (最大 +2 バイト) と次 fetch が、すべて PPU のモードに影響されない番地に収まる PC か。
#[inline(always)]
fn is_safe_pc(pc: u32) -> bool {
    pc < 0x7FFD || pc.wrapping_sub(0xA000) < 0x5DFD || pc.wrapping_sub(0xFF80) <= 0x7B
}

/// ROM 直通域 (`pc < rom_end`) の外からのフェッチ／即値読み出し。
/// 各命令アームへ `Mmu::read` のアドレスデコードが重複展開されないよう 1 箇所に集約する。
#[inline(never)]
fn fetch_outside_rom<B: MemoryBus>(bus: &B, pc: u32) -> u8 {
    bus.read_without_conflict(pc as u16)
}

/// WRAM 以外 (HRAM・SRAM 等) への `PUSH`。書き込めない番地なら何もせず `false`。
#[cold]
#[inline(never)]
fn push_slow<B: MemoryBus>(bus: &mut B, sp2: u16, val: u16, within_budget: bool) -> bool {
    let sp1 = sp2.wrapping_add(1);
    let ok = if within_budget { is_non_io } else { is_ppu_independent_write };
    if !ok(sp1) || !ok(sp2) {
        return false;
    }
    bus.write_without_conflict(sp1, (val >> 8) as u8);
    bus.write_without_conflict(sp2, val as u8);
    true
}

/// WRAM 以外 (HRAM・SRAM 等) からの `POP`。読み出せない番地なら `None`。
#[cold]
#[inline(never)]
fn pop_slow<B: MemoryBus>(bus: &B, sp0: u16, within_budget: bool) -> Option<u16> {
    let sp1 = sp0.wrapping_add(1);
    let ok = if within_budget { is_non_io } else { is_ppu_independent_read };
    if !ok(sp0) || !ok(sp1) {
        return None;
    }
    Some((bus.read_without_conflict(sp0) as u16) | ((bus.read_without_conflict(sp1) as u16) << 8))
}

/// `0xFF00 + lo` へのアクセスが APU レジスタを読み書きしうるか。
/// HDMA5 (0x55) は、転送元に I/O 域を指定されると APU を読むため含める。
#[inline(always)]
fn may_touch_apu(lo: u8) -> bool {
    matches!(lo, 0x10..=0x3F | 0x55)
}

/// ポーリングワープ用の高速除算。
/// `loop_cyc == 8` は右シフト、`loop_cyc == 6` は 32bit 乗算シフトで `udiv` を回避する。
/// `(avail * 0xAAAB) >> 18` は `avail <= 98_301` でオーバーフローせず `avail / 6` と完全一致する
/// （`run_fast` の `max_cycles <= 1024` なので常に正確）。
#[inline(always)]
fn fast_div_poll(avail: u32, loop_cyc: u32) -> u32 {
    if avail < loop_cyc {
        0
    } else if loop_cyc == 8 {
        avail >> 3
    } else if loop_cyc == 6 {
        avail.wrapping_mul(0xAAAB) >> 18
    } else {
        avail / loop_cyc
    }
}

/// `run_fast` のポーリング追跡値。0 = 未追跡、`1..POLL_CHAIN_END` = A ロードからの経過サイクル
/// （純粋なテスト命令を後続させてよい）。
const POLL_CHAIN_END: u32 = 32;
/// `BIT b,(HL)` で開始（直後の条件分岐のみ許可）。下位 8bit は経過サイクル。
const POLL_BIT_HL: u32 = 0x100;

impl Cpu {
    /// 次の Timer/PPU イベントまで最大 `max_cycles` M-cycle 分だけ高頻度命令を一括実行し、
    /// 実際に消費した M-cycle 数を返す。
    ///
    /// `allow_overshoot` が true の場合、VSync・HBlank DMA・Timer 二重オーバーフローの恐れがない
    /// 境界に限り、PPU/Timer 非依存命令が最後の 1 命令だけ `max_cycles` を安全にまたぐことを許可し、
    /// 厳密 1 サイクルフォールバックの呼び出し回数を大幅に削減する。
    ///
    /// 前提: `self.can_run_fast(pending)` が true であること。
    ///
    /// 命令アームは意図的に「1 アーム = 1 種類の演算」まで分けている。レジスタ番号や ALU 種別を
    /// 実行時に再デコードする形へまとめるとソースは短くなるが、二段目の分岐テーブルと
    /// 選択したレジスタのアドレス退避が毎命令入り、Cortex-M7 で命令あたり 2 倍近く遅くなる。
    ///
    /// 範囲パターン (`0x80..=0x87` 等) は使わず全 opcode を列挙する。範囲が混ざると rustc が
    /// 単一の分岐テーブルではなく「範囲比較の連鎖 + テーブル」に落とし、全命令で約 25 命令余分に走る。
    pub fn run_fast<B: MemoryBus>(
        &mut self,
        bus: &mut B,
        max_cycles: u32,
        allow_overshoot: bool,
    ) -> u32 {
        // 残り予算。境界をまたいだ最後の 1 命令でのみ負になる。
        let mut rem = max_cycles as i32;
        let mut pc = self.regs.pc as u32;
        let mut op = self.opcode;
        // pc < rom_end なら pc / pc+1 / 次 opcode がすべて ROM 域にある。
        // run_fast 中は I/O 書込 (0xFF50) が起きないため BootROM 状態はループ不変。
        let rom_end: u32 = if bus.bootrom_active() { 0 } else { 0x7FFE };
        // 予算超過を許す PC の上限（0 なら常に不許可）。
        let cross_end: u32 = if allow_overshoot { rom_end } else { 0 };
        // 予算内不変ポーリングループ（LY/STAT/HRAM フラグ待ち等）の先頭 PC と追跡値。
        let mut poll_start: u32 = 0;
        let mut poll: u32 = 0;

        /// `$n` サイクルの命令を開始できなければ中断する。
        macro_rules! need {
            ($n:expr) => {
                if rem < $n && pc >= cross_end {
                    break;
                }
            };
        }
        macro_rules! fetch {
            ($at:expr) => {{
                let at: u32 = $at;
                if at < rom_end { bus.read_rom(at as u16) } else { fetch_outside_rom(bus, at) }
            }};
        }
        macro_rules! imm16 {
            () => {
                if pc < rom_end {
                    let lo = bus.read_rom(pc as u16) as u32;
                    lo | ((bus.read_rom(pc as u16 + 1) as u32) << 8)
                } else {
                    let lo = fetch_outside_rom(bus, pc) as u32;
                    lo | ((fetch_outside_rom(bus, pc + 1) as u32) << 8)
                }
            };
        }
        /// `$n` サイクル命令の `$at` サイクル目に行われるデータ読み出し。
        /// 予算を超える命令でも、読み出し自体が境界より前か PPU 非依存なら厳密モデルと一致する。
        macro_rules! load {
            ($n:expr, $at:expr, $addr:expr) => {{
                let addr: u16 = $addr;
                need!($n);
                if rem < $at && !is_ppu_independent_read(addr) {
                    break;
                }
                match bus.read_stable(addr) {
                    Some(v) => v,
                    None => break,
                }
            }};
        }
        /// `$n` サイクル命令のデータ書き込み。
        macro_rules! store {
            ($n:expr, $addr:expr, $val:expr) => {{
                let addr: u16 = $addr;
                if rem < $n && (pc >= cross_end || !is_ppu_independent_write(addr)) {
                    break;
                }
                if !bus.write_stable(addr, $val) {
                    break;
                }
            }};
        }
        /// (HL) への read-modify-write。書き込めない番地ならフラグを戻して中断する。
        macro_rules! rmw_hl {
            ($n:expr, |$v:ident| $f:expr) => {{
                let hl = self.regs.hl();
                if rem < $n && (pc >= cross_end || !is_ppu_independent_write(hl)) {
                    break;
                }
                let Some($v) = bus.read_stable(hl) else { break };
                let old_f = self.regs.f();
                let nv = $f;
                if !bus.write_stable(hl, nv) {
                    self.regs.set_f(old_f);
                    break;
                }
            }};
        }
        /// `$n` サイクル命令の最終サイクルに `$target` をフェッチする分岐。
        macro_rules! jump {
            ($n:expr, $target:expr) => {{
                let target: u32 = $target;
                if rem < $n {
                    if !is_ppu_independent_read(target as u16) {
                        break;
                    }
                } else if !is_non_io(target as u16) {
                    break;
                }
                pc = target;
            }};
        }
        macro_rules! push {
            ($n:expr, $val:expr) => {{
                let val: u16 = $val;
                let sp2 = self.regs.sp.wrapping_sub(2);
                if is_wram_pair(sp2) {
                    bus.write_wram16(sp2, val);
                } else if !push_slow(bus, sp2, val, rem >= $n) {
                    break;
                }
                self.regs.sp = sp2;
            }};
        }
        macro_rules! pop {
            ($n:expr) => {{
                let sp0 = self.regs.sp;
                if is_wram_pair(sp0) {
                    bus.read_wram16(sp0)
                } else {
                    match pop_slow(bus, sp0, rem >= $n) {
                        Some(v) => v,
                        None => break,
                    }
                }
            }};
        }
        /// 条件成立した分岐が追跡中のポーリング先頭へ戻るなら、予算内の残り反復をまとめて消費する。
        macro_rules! poll_warp {
            ($n:expr, $prev:expr) => {{
                if $prev != 0 && pc == poll_start && rem >= $n {
                    let loop_cyc = ($prev & 0xFF) + $n as u32;
                    $n + (fast_div_poll((rem - $n) as u32, loop_cyc) * loop_cyc) as i32
                } else {
                    $n
                }
            }};
        }
        macro_rules! jr_cc {
            ($prev:expr, $take:expr) => {
                if $take {
                    need!(3);
                    let off = fetch!(pc) as i8 as u32;
                    jump!(3, pc.wrapping_add(1).wrapping_add(off) & 0xFFFF);
                    poll_warp!(3, $prev)
                } else {
                    need!(2);
                    pc += 1;
                    2
                }
            };
        }
        /// 直前がポーリングの連鎖中なら `$n` サイクル延長する（A とフラグしか変えない命令用）。
        macro_rules! extend_poll {
            ($prev:expr, $n:expr) => {
                if $prev.wrapping_sub(1) < POLL_CHAIN_END - 1 {
                    poll = $prev + $n;
                }
            };
        }
        macro_rules! alu_r {
            ($prev:expr, $f:ident) => {{
                let v = self.regs.r8(op);
                self.$f(v);
                extend_poll!($prev, 1);
                1
            }};
        }
        macro_rules! alu_hl {
            ($f:ident) => {{
                let v = load!(2, 1, self.regs.hl());
                self.$f(v);
                2
            }};
        }
        macro_rules! alu_imm {
            ($prev:expr, $f:ident) => {{
                need!(2);
                let v = fetch!(pc);
                pc += 1;
                self.$f(v);
                extend_poll!($prev, 2);
                2
            }};
        }
        macro_rules! ld_r_hl {
            ($dst:expr) => {{
                self.regs.r[$dst] = load!(2, 1, self.regs.hl());
                2
            }};
        }
        macro_rules! ld_r_imm {
            ($dst:expr) => {{
                need!(2);
                self.regs.r[$dst] = fetch!(pc);
                pc += 1;
                2
            }};
        }
        macro_rules! inc_r {
            ($r:expr) => {{
                self.regs.r[$r] = self.inc8_val(self.regs.r[$r]);
                1
            }};
        }
        macro_rules! dec_r {
            ($r:expr) => {{
                self.regs.r[$r] = self.dec8_val(self.regs.r[$r]);
                1
            }};
        }

        if pc >= rom_end && !is_safe_pc(pc) {
            return 0;
        }
        while rem > 0 {
            let prev_poll = poll;
            poll = 0;

            let cyc: i32 = match op {
                // NOP
                0x00 => {
                    extend_poll!(prev_poll, 1);
                    1
                }

                // LD r, (HL)
                0x46 => ld_r_hl!(REG_B),
                0x4E => ld_r_hl!(REG_C),
                0x56 => ld_r_hl!(REG_D),
                0x5E => ld_r_hl!(REG_E),
                0x66 => ld_r_hl!(REG_H),
                0x6E => ld_r_hl!(REG_L),
                0x7E => {
                    self.regs.r[REG_A] = load!(2, 1, self.regs.hl());
                    poll_start = pc - 1;
                    poll = 2;
                    2
                }

                // LD (HL), r
                0x70 | 0x71 | 0x72 | 0x73 | 0x74 | 0x75 | 0x77 => {
                    store!(2, self.regs.hl(), self.regs.r8(op));
                    2
                }

                // LD r, r'
                0x40 | 0x41 | 0x42 | 0x43 | 0x44 | 0x45 | 0x47
                | 0x48 | 0x49 | 0x4A | 0x4B | 0x4C | 0x4D | 0x4F
                | 0x50 | 0x51 | 0x52 | 0x53 | 0x54 | 0x55 | 0x57
                | 0x58 | 0x59 | 0x5A | 0x5B | 0x5C | 0x5D | 0x5F
                | 0x60 | 0x61 | 0x62 | 0x63 | 0x64 | 0x65 | 0x67
                | 0x68 | 0x69 | 0x6A | 0x6B | 0x6C | 0x6D | 0x6F
                | 0x78 | 0x79 | 0x7A | 0x7B | 0x7C | 0x7D | 0x7F => {
                    self.regs.set_r8(op >> 3, self.regs.r8(op));
                    1
                }

                // 8bit ALU
                0x86 => alu_hl!(alu_add),
                0x8E => alu_hl!(alu_adc),
                0x96 => alu_hl!(alu_sub),
                0x9E => alu_hl!(alu_sbc),
                0xA6 => alu_hl!(alu_and),
                0xAE => alu_hl!(alu_xor),
                0xB6 => alu_hl!(alu_or),
                0xBE => alu_hl!(alu_cp),
                0x80 | 0x81 | 0x82 | 0x83 | 0x84 | 0x85 | 0x87 => alu_r!(prev_poll, alu_add),
                // ADC / SBC は C を入力に取り反復ごとに結果が変わりうるため、ポーリングを連鎖させない
                0x88 | 0x89 | 0x8A | 0x8B | 0x8C | 0x8D | 0x8F => alu_r!(0u32, alu_adc),
                0x90 | 0x91 | 0x92 | 0x93 | 0x94 | 0x95 | 0x97 => alu_r!(prev_poll, alu_sub),
                0x98 | 0x99 | 0x9A | 0x9B | 0x9C | 0x9D | 0x9F => alu_r!(0u32, alu_sbc),
                0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5 | 0xA7 => alu_r!(prev_poll, alu_and),
                0xA8 | 0xA9 | 0xAA | 0xAB | 0xAC | 0xAD | 0xAF => alu_r!(prev_poll, alu_xor),
                0xB0 | 0xB1 | 0xB2 | 0xB3 | 0xB4 | 0xB5 | 0xB7 => alu_r!(prev_poll, alu_or),
                0xB8 | 0xB9 | 0xBA | 0xBB | 0xBC | 0xBD | 0xBF => alu_r!(prev_poll, alu_cp),
                0xC6 => alu_imm!(prev_poll, alu_add),
                0xCE => alu_imm!(0u32, alu_adc),
                0xD6 => alu_imm!(prev_poll, alu_sub),
                0xDE => alu_imm!(0u32, alu_sbc),
                0xE6 => alu_imm!(prev_poll, alu_and),
                0xEE => alu_imm!(prev_poll, alu_xor),
                0xF6 => alu_imm!(prev_poll, alu_or),
                0xFE => alu_imm!(prev_poll, alu_cp),

                // LD r, d8 / LD (HL), d8
                0x06 => ld_r_imm!(REG_B),
                0x0E => ld_r_imm!(REG_C),
                0x16 => ld_r_imm!(REG_D),
                0x1E => ld_r_imm!(REG_E),
                0x26 => ld_r_imm!(REG_H),
                0x2E => ld_r_imm!(REG_L),
                0x3E => ld_r_imm!(REG_A),
                0x36 => {
                    need!(3);
                    let v = fetch!(pc);
                    store!(3, self.regs.hl(), v);
                    pc += 1;
                    3
                }

                // INC r / DEC r / INC (HL) / DEC (HL)
                0x04 => inc_r!(REG_B),
                0x0C => inc_r!(REG_C),
                0x14 => inc_r!(REG_D),
                0x1C => inc_r!(REG_E),
                0x24 => inc_r!(REG_H),
                0x2C => inc_r!(REG_L),
                0x3C => inc_r!(REG_A),
                0x05 => dec_r!(REG_B),
                0x0D => dec_r!(REG_C),
                0x15 => dec_r!(REG_D),
                0x1D => dec_r!(REG_E),
                0x25 => dec_r!(REG_H),
                0x2D => dec_r!(REG_L),
                0x3D => dec_r!(REG_A),
                0x34 => {
                    rmw_hl!(3, |v| self.inc8_val(v));
                    3
                }
                0x35 => {
                    rmw_hl!(3, |v| self.dec8_val(v));
                    3
                }

                // LD rr, d16
                0x01 | 0x11 | 0x21 => {
                    need!(3);
                    let v = imm16!();
                    self.regs.set_pair(op >> 4, v as u16);
                    pc += 2;
                    3
                }
                0x31 => {
                    need!(3);
                    self.regs.sp = imm16!() as u16;
                    pc += 2;
                    3
                }

                // INC rr / DEC rr
                0x03 | 0x13 | 0x23 => {
                    need!(2);
                    self.regs.set_pair(op >> 4, self.regs.pair(op >> 4).wrapping_add(1));
                    2
                }
                0x33 => {
                    need!(2);
                    self.regs.sp = self.regs.sp.wrapping_add(1);
                    2
                }
                0x0B | 0x1B | 0x2B => {
                    need!(2);
                    self.regs.set_pair(op >> 4, self.regs.pair(op >> 4).wrapping_sub(1));
                    2
                }
                0x3B => {
                    need!(2);
                    self.regs.sp = self.regs.sp.wrapping_sub(1);
                    2
                }

                // ADD HL, rr
                0x09 | 0x19 | 0x29 => {
                    need!(2);
                    self.add_hl(self.regs.pair(op >> 4));
                    2
                }
                0x39 => {
                    need!(2);
                    self.add_hl(self.regs.sp);
                    2
                }

                // LD (BC/DE/HL+/HL-), A
                0x02 | 0x12 => {
                    store!(2, self.regs.pair(op >> 4), self.regs.a());
                    2
                }
                0x22 => {
                    let hl = self.regs.hl();
                    store!(2, hl, self.regs.a());
                    self.regs.write_hl(hl.wrapping_add(1));
                    2
                }
                0x32 => {
                    let hl = self.regs.hl();
                    store!(2, hl, self.regs.a());
                    self.regs.write_hl(hl.wrapping_sub(1));
                    2
                }

                // LD A, (BC/DE/HL+/HL-)
                0x0A | 0x1A => {
                    let v = load!(2, 1, self.regs.pair(op >> 4));
                    self.regs.set_a(v);
                    2
                }
                0x2A => {
                    let hl = self.regs.hl();
                    let v = load!(2, 1, hl);
                    self.regs.write_hl(hl.wrapping_add(1));
                    self.regs.set_a(v);
                    2
                }
                0x3A => {
                    let hl = self.regs.hl();
                    let v = load!(2, 1, hl);
                    self.regs.write_hl(hl.wrapping_sub(1));
                    self.regs.set_a(v);
                    2
                }

                // LDH (a8), A / LDH A, (a8)
                0xE0 => {
                    need!(3);
                    let a8 = fetch!(pc);
                    if a8.wrapping_sub(0x80) < 0x7F {
                        bus.write_hram(a8, self.regs.a());
                    } else {
                        store!(3, 0xFF00 | a8 as u16, self.regs.a());
                    }
                    pc += 1;
                    3
                }
                0xF0 => {
                    need!(3);
                    let a8 = fetch!(pc);
                    let v = if a8.wrapping_sub(0x80) < 0x7F {
                        bus.read_hram(a8)
                    } else {
                        load!(3, 2, 0xFF00 | a8 as u16)
                    };
                    self.regs.set_a(v);
                    poll_start = pc - 1;
                    poll = 3;
                    pc += 1;
                    3
                }

                // LD (a16), A / LD A, (a16)
                0xEA => {
                    need!(4);
                    let addr = imm16!() as u16;
                    store!(4, addr, self.regs.a());
                    pc += 2;
                    4
                }
                0xFA => {
                    need!(4);
                    let addr = imm16!() as u16;
                    let v = load!(4, 3, addr);
                    self.regs.set_a(v);
                    poll_start = pc - 1;
                    poll = 4;
                    pc += 2;
                    4
                }

                // LD ($FF00+C), A / LD A, ($FF00+C)
                0xE2 => {
                    store!(2, 0xFF00 | self.regs.c() as u16, self.regs.a());
                    2
                }
                0xF2 => {
                    let v = load!(2, 1, 0xFF00 | self.regs.c() as u16);
                    self.regs.set_a(v);
                    poll_start = pc - 1;
                    poll = 2;
                    2
                }

                // LD (a16), SP
                0x08 => {
                    if rem < 5 {
                        break;
                    }
                    let addr = imm16!() as u16;
                    let addr1 = addr.wrapping_add(1);
                    if !is_non_io(addr) || !is_non_io(addr1) {
                        break;
                    }
                    pc += 2;
                    bus.write_without_conflict(addr, self.regs.sp as u8);
                    bus.write_without_conflict(addr1, (self.regs.sp >> 8) as u8);
                    5
                }

                // ADD SP, e8 / LD HL, SP+e8
                0xE8 => {
                    need!(4);
                    self.regs.sp = self.sp_plus_e8(fetch!(pc));
                    pc += 1;
                    4
                }
                0xF8 => {
                    need!(3);
                    let v = self.sp_plus_e8(fetch!(pc));
                    self.regs.write_hl(v);
                    pc += 1;
                    3
                }

                // DAA
                0x27 => {
                    let mut a = self.regs.a();
                    let mut cf = self.regs.cf();
                    if !self.regs.nf() {
                        if cf || a > 0x99 {
                            a = a.wrapping_add(0x60);
                            cf = true;
                        }
                        if self.regs.hf() || (a & 0x0F) > 0x09 {
                            a = a.wrapping_add(0x06);
                        }
                    } else {
                        if cf {
                            a = a.wrapping_sub(0x60);
                        }
                        if self.regs.hf() {
                            a = a.wrapping_sub(0x06);
                        }
                    }
                    self.regs.set_a(a);
                    self.regs.set_f(
                        (self.regs.f() & 0x40) | (((a == 0) as u8) << 7) | ((cf as u8) << 4),
                    );
                    1
                }

                // LD SP, HL
                0xF9 => {
                    need!(2);
                    self.regs.sp = self.regs.hl();
                    2
                }

                // ローテート・フラグ操作・DI
                0x07 => {
                    let a = self.regs.a();
                    self.regs.set_a(a.rotate_left(1));
                    self.regs.set_f((a >> 7) << 4);
                    1
                }
                0x0F => {
                    let a = self.regs.a();
                    self.regs.set_a(a.rotate_right(1));
                    self.regs.set_f((a & 1) << 4);
                    1
                }
                0x17 => {
                    let a = self.regs.a();
                    self.regs.set_a((a << 1) | ((self.regs.f() >> 4) & 1));
                    self.regs.set_f((a >> 7) << 4);
                    1
                }
                0x1F => {
                    let a = self.regs.a();
                    self.regs.set_a((a >> 1) | ((self.regs.f() & 0x10) << 3));
                    self.regs.set_f((a & 1) << 4);
                    1
                }
                0x2F => {
                    self.regs.set_a(!self.regs.a());
                    self.regs.set_f(self.regs.f() | 0x60);
                    1
                }
                0x37 => {
                    self.regs.set_f((self.regs.f() & 0x80) | 0x10);
                    1
                }
                0x3F => {
                    self.regs.set_f((self.regs.f() & 0x90) ^ 0x10);
                    1
                }
                0xF3 => {
                    self.ime = false;
                    self.ei_delay = false;
                    1
                }

                // JR e8 / JR cc, e8
                0x18 => {
                    need!(3);
                    let off = fetch!(pc) as i8 as u32;
                    jump!(3, pc.wrapping_add(1).wrapping_add(off) & 0xFFFF);
                    3
                }
                0x20 => jr_cc!(prev_poll, self.regs.f() & 0x80 == 0),
                0x28 => jr_cc!(prev_poll, self.regs.f() & 0x80 != 0),
                0x30 => jr_cc!(prev_poll, self.regs.f() & 0x10 == 0),
                0x38 => jr_cc!(prev_poll, self.regs.f() & 0x10 != 0),

                // JP nn / JP cc, nn / JP HL
                0xC3 => {
                    need!(4);
                    jump!(4, imm16!());
                    4
                }
                0xC2 | 0xCA | 0xD2 | 0xDA => {
                    if self.branch_taken(op) {
                        need!(4);
                        jump!(4, imm16!());
                        poll_warp!(4, prev_poll)
                    } else {
                        need!(3);
                        pc += 2;
                        3
                    }
                }
                0xE9 => {
                    let target = self.regs.hl();
                    if !is_ppu_independent_read(target) {
                        break;
                    }
                    pc = target as u32;
                    1
                }

                // CALL nn / CALL cc, nn
                0xCD | 0xC4 | 0xCC | 0xD4 | 0xDC => {
                    if op == 0xCD || self.branch_taken(op) {
                        need!(6);
                        let target = imm16!();
                        let ok = if rem < 6 { is_ppu_independent_read } else { is_non_io };
                        if !ok(target as u16) {
                            break;
                        }
                        push!(6, pc as u16 + 2);
                        pc = target;
                        6
                    } else {
                        need!(3);
                        pc += 2;
                        3
                    }
                }

                // RET / RETI / RET cc
                0xC9 => {
                    need!(4);
                    let target = pop!(4);
                    jump!(4, target as u32);
                    self.regs.sp = self.regs.sp.wrapping_add(2);
                    4
                }
                0xD9 => {
                    need!(4);
                    let target = pop!(4);
                    jump!(4, target as u32);
                    self.regs.sp = self.regs.sp.wrapping_add(2);
                    self.ime = true;
                    // 次命令のオーバーラップ fetch 後、ペンディング割り込みがあれば即座に厳密パスへ渡す
                    op = fetch!(pc);
                    pc += 1;
                    rem -= 4;
                    if (bus.ie() & bus.if_() & 0x1F) != 0 || (pc >= rom_end && !is_safe_pc(pc)) {
                        break;
                    }
                    continue;
                }
                0xC0 | 0xC8 | 0xD0 | 0xD8 => {
                    if self.branch_taken(op) {
                        need!(5);
                        let target = pop!(5);
                        jump!(5, target as u32);
                        self.regs.sp = self.regs.sp.wrapping_add(2);
                        5
                    } else {
                        need!(2);
                        2
                    }
                }

                // RST n
                0xC7 | 0xCF | 0xD7 | 0xDF | 0xE7 | 0xEF | 0xF7 | 0xFF => {
                    need!(4);
                    push!(4, pc as u16);
                    pc = (op & 0x38) as u32;
                    4
                }

                // PUSH rr
                0xC5 | 0xD5 | 0xE5 => {
                    need!(4);
                    push!(4, self.regs.pair(op >> 4));
                    4
                }
                0xF5 => {
                    need!(4);
                    push!(4, self.regs.af());
                    4
                }

                // POP rr
                0xC1 | 0xD1 | 0xE1 => {
                    need!(3);
                    let v = pop!(3);
                    self.regs.sp = self.regs.sp.wrapping_add(2);
                    self.regs.set_pair(op >> 4, v);
                    3
                }
                0xF1 => {
                    need!(3);
                    let v = pop!(3);
                    self.regs.sp = self.regs.sp.wrapping_add(2);
                    self.regs.write_af(v);
                    3
                }

                // CB プリフィックス（レジスタ対象 2 サイクル、(HL) の BIT 3 / RMW 4 サイクル）
                0xCB => {
                    let cb = fetch!(pc);
                    let mask = 1u8 << ((cb >> 3) & 7);
                    if cb & 7 != 6 {
                        need!(2);
                        let v = self.regs.r8(cb);
                        match cb >> 6 {
                            0 => {
                                let nv = self.cb_shift(cb, v);
                                self.regs.set_r8(cb, nv);
                            }
                            1 => {
                                self.bit_test_mask(v, mask);
                                if cb & 7 == 7 {
                                    extend_poll!(prev_poll, 2);
                                }
                            }
                            2 => self.regs.set_r8(cb, v & !mask),
                            _ => self.regs.set_r8(cb, v | mask),
                        }
                        pc += 1;
                        2
                    } else if cb >> 6 == 1 {
                        // BIT b,(HL) は 2 サイクル目に読出完了・3 サイクル目は ROM フェッチのみ
                        let v = load!(3, 2, self.regs.hl());
                        self.bit_test_mask(v, mask);
                        poll_start = pc - 1;
                        poll = POLL_BIT_HL | 3;
                        pc += 1;
                        3
                    } else {
                        rmw_hl!(4, |v| match cb >> 6 {
                            0 => self.cb_shift(cb, v),
                            2 => v & !mask,
                            _ => v | mask,
                        });
                        pc += 1;
                        4
                    }
                }

                // STOP / HALT / EI / 未定義命令は厳密パスへ。HALT / EI は割り込みとの同期の境界で、
                // ここに取り込んでも約 2% しか縮まず、`step()` と一致させる難しさに見合わない。
                // `_` でまとめると分岐テーブル前の範囲チェックが毎命令残るため、ここも列挙する。
                0x10 | 0x76 | 0xFB | 0xD3 | 0xDB | 0xDD | 0xE3 | 0xE4 | 0xEB | 0xEC | 0xED | 0xF4
                | 0xFC | 0xFD => break,
            };

            // 次命令のオーバーラップ fetch (halt_bug == false は前提)
            rem -= cyc;
            if pc < rom_end {
                op = bus.read_rom(pc as u16);
                pc += 1;
            } else {
                op = fetch_outside_rom(bus, pc);
                pc += 1;
                // ROM 直通域から 1 命令で出ても pc は高々 rom_end なので、判定はここだけで足りる
                if !is_safe_pc(pc) {
                    break;
                }
            }
        }

        self.regs.pc = pc as u16;
        self.opcode = op;
        (max_cycles as i32 - rem) as u32
    }

    /// 条件付き `JP` / `CALL` / `RET` の条件 (bit4-3: 0=NZ, 1=Z, 2=NC, 3=C) が成立するか。
    #[inline(always)]
    fn branch_taken(&self, op: u8) -> bool {
        let flag = if op & 0x10 != 0 { 0x10 } else { 0x80 };
        (self.regs.f() & flag != 0) == (op & 0x08 != 0)
    }

    #[inline(always)]
    fn add_hl(&mut self, v: u16) {
        let (hl, v) = (self.regs.hl() as u32, v as u32);
        let r = hl + v;
        self.regs.set_f(
            (self.regs.f() & 0x80)
                | ((((hl ^ v ^ r) >> 7) & 0x20) as u8)
                | (((r >> 12) & 0x10) as u8),
        );
        self.regs.write_hl(r as u16);
    }

    /// `SP + e8`（フラグは下位 8bit 加算の H / C）。
    #[inline(always)]
    fn sp_plus_e8(&mut self, e: u8) -> u16 {
        let e = e as i8 as u16;
        let sp = self.regs.sp;
        let r = sp.wrapping_add(e);
        let carries = sp ^ e ^ r;
        self.regs.set_f((((carries & 0x10) << 1) | ((carries & 0x100) >> 4)) as u8);
        r
    }

    /// CB 00–3F のローテート／シフト（`cb` の bit5-3 が種別）。
    #[inline(always)]
    fn cb_shift(&mut self, cb: u8, v: u8) -> u8 {
        match (cb >> 3) & 7 {
            0 => self.rlc_t(v),
            1 => self.rrc_t(v),
            2 => self.rl_t(v),
            3 => self.rr_t(v),
            4 => self.sla_t(v),
            5 => self.sra_t(v),
            6 => self.swap_t(v),
            _ => self.srl_t(v),
        }
    }

    #[inline(always)]
    fn bit_test_mask(&mut self, v: u8, mask: u8) {
        self.regs
            .set_f((self.regs.f() & 0x10) | 0x20 | (((v & mask == 0) as u8) << 7));
    }

    /// 割り込みディスパッチ（5 M-cycle）を一括高速実行する。
    /// 前提: `self.can_dispatch_interrupt_fast(pending)` かつ `cycles_to_next_event >= 5`。
    /// SP が非 I/O 域にあり正常にディスパッチ完了したら `true` を返す。
    #[inline(always)]
    pub fn dispatch_interrupt_fast<B: MemoryBus>(&mut self, bus: &mut B) -> bool {
        let sp1 = self.regs.sp.wrapping_sub(1);
        let sp2 = self.regs.sp.wrapping_sub(2);
        if !is_non_io(sp1) || !is_non_io(sp2) {
            return false;
        }
        let pending = bus.ie() & bus.if_() & 0x1F;
        if pending == 0 {
            return false;
        }
        let bit = pending.trailing_zeros() as u8;
        let vector = 0x0040u16 + (bit as u16) * 0x08;
        if self.halted {
            self.leave_halt(bus);
        }
        self.ime = false;
        bus.set_if(bus.if_() & !(1 << bit));
        let ret = self.regs.pc.wrapping_sub(1);
        bus.write_without_conflict(sp1, (ret >> 8) as u8);
        bus.write_without_conflict(sp2, ret as u8);
        self.regs.sp = sp2;
        self.opcode = if !bus.bootrom_active() {
            bus.read_rom(vector)
        } else {
            bus.read_without_conflict(vector)
        };
        self.regs.pc = vector.wrapping_add(1);
        true
    }

    /// HRAM の `DEC r / JR NZ` で OAM DMA の完了を待つループを、分岐が成立する間だけ回すのにかかる M-cycle 数。
    /// そのループの先頭にいなければ 0。
    #[cold]
    #[inline(never)]
    pub fn hram_delay_loop_cycles<B: MemoryBus>(&self, bus: &B) -> u32 {
        let pc = self.regs.pc;
        let is_dec_r = self.opcode & 0xC7 == 0x05 && self.opcode != 0x35;
        if !is_dec_r || !(0xFF80..0xFFFE).contains(&pc) {
            return 0;
        }
        if (bus.read_hram(pc as u8), bus.read_hram(pc as u8 + 1)) != (0x20, 0xFD) {
            return 0;
        }
        self.regs.r8(self.opcode >> 3).wrapping_sub(1) as u32 * 4
    }

    /// これから厳密実行する 1 命令が APU レジスタ域 (`0xFF10..=0xFF3F`) へアクセスしうるか判定する。
    /// false の場合、毎サイクルの APU 強制フラッシュを省略し 256 サイクルバッチを維持できる。
    #[inline(always)]
    pub fn strict_step_needs_apu_sync<B: MemoryBus>(&self, bus: &B) -> bool {
        // VRAM / OAM 上のコードは、オペランドを読むまでに PPU モードが変わると読み出し値も変わり、
        // ここでの先読み判定が当てにならないため常に同期する。
        let pc = self.regs.pc;
        if !self.done || pc.wrapping_sub(0x7FFE) < 0x2002 || pc >= 0xFDFE {
            return true;
        }
        let pending = bus.ie() & bus.if_() & 0x1F;
        if self.halted && pending == 0 && self.halt_remaining > 0 {
            return false;
        }
        if self.ime && pending != 0 && !self.ei_delay {
            return self.regs.sp >= 0xFF00;
        }
        match self.opcode {
            // STOP（速度切替で DIV リセット → DIV-APU クロックが起きうる）
            0x10 => true,
            // LDH (a8), A / LDH A, (a8)（書き込み側は DIV 0xFF04 リセットでも APU が動く）
            0xE0 | 0xF0 => {
                let a8 = if !bus.bootrom_active() && self.regs.pc < 0x8000 {
                    bus.read_rom(self.regs.pc)
                } else {
                    bus.read(self.regs.pc)
                };
                may_touch_apu(a8) || (self.opcode == 0xE0 && a8 == 0x04)
            }
            // LD ($FF00+C), A / LD A, ($FF00+C)
            0xE2 | 0xF2 => {
                let c = self.regs.c();
                may_touch_apu(c) || (self.opcode == 0xE2 && c == 0x04)
            }
            // LD (a16), A / LD A, (a16) / LD (a16), SP
            0xEA | 0xFA | 0x08 => {
                let hi_addr = self.regs.pc.wrapping_add(1);
                let hi = if !bus.bootrom_active() && hi_addr < 0x8000 {
                    bus.read_rom(hi_addr)
                } else {
                    bus.read(hi_addr)
                };
                hi == 0xFF
            }
            // BC / DE 間接アクセス
            0x02 | 0x0A => self.regs.b() == 0xFF,
            0x12 | 0x1A => self.regs.d() == 0xFF,
            // HL 間接アクセスがありうる命令（CB (HL) 含む）
            0x22 | 0x2A | 0x32 | 0x3A | 0x34 | 0x35 | 0x36 | 0x46 | 0x4E | 0x56 | 0x5E | 0x66
            | 0x6E | 0x70..=0x75 | 0x77 | 0x7E | 0x86 | 0x8E | 0x96 | 0x9E | 0xA6 | 0xAE | 0xB6
            | 0xBE | 0xCB => self.regs.h() == 0xFF,
            // スタック操作命令
            0xC0 | 0xC1 | 0xC4 | 0xC5 | 0xC7 | 0xC8 | 0xC9 | 0xCC | 0xCD | 0xCF | 0xD0 | 0xD1
            | 0xD4 | 0xD5 | 0xD7 | 0xD8 | 0xD9 | 0xDC | 0xDF | 0xE1 | 0xE5 | 0xE7 | 0xEF | 0xF1
            | 0xF5 | 0xF7 | 0xFF => self.regs.sp >= 0xFF00,
            // それ以外のレジスタ・即値・分岐・制御命令はメモリ I/O を一切行わない
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_div_poll_matches_exact_division() {
        for &loop_cyc in &[5u32, 6, 7, 8, 9, 10, 12] {
            for avail in 0u32..=2048 {
                assert_eq!(
                    fast_div_poll(avail, loop_cyc),
                    avail / loop_cyc,
                    "mismatch at avail={avail}, loop_cyc={loop_cyc}"
                );
            }
        }
    }
}
