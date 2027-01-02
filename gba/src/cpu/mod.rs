//! ARM7TDMI。ARM / Thumb 両命令セット、モード別バンクレジスタ、例外を実装する。
//!
//! パイプラインは実体を持たず、「実行中命令のアドレス + 8（Thumb は +4）を
//! r15 が指す」規約で近似する。命令の時間は [`crate::timing`] の表から求める。

mod arm;
#[cfg(target_arch = "arm")]
mod fast;
mod idle;
pub(crate) mod swi;
mod thumb;

use crate::bus::Bus;

pub const MODE_USR: u32 = 0x10;
pub const MODE_FIQ: u32 = 0x11;
pub const MODE_IRQ: u32 = 0x12;
pub const MODE_SVC: u32 = 0x13;
pub const MODE_ABT: u32 = 0x17;
pub const MODE_UND: u32 = 0x1B;
pub const MODE_SYS: u32 = 0x1F;

pub const FLAG_N: u32 = 1 << 31;
pub const FLAG_Z: u32 = 1 << 30;
pub const FLAG_C: u32 = 1 << 29;
pub const FLAG_V: u32 = 1 << 28;
pub const FLAG_I: u32 = 1 << 7;
pub const FLAG_T: u32 = 1 << 5;

/// HLE BIOS の IRQ ハンドラ復帰先。BIOS 領域内の実在しないアドレスを
/// マジック値として使い、フェッチされたら復帰処理を行う
const HLE_IRQ_RETURN: u32 = 0x0000_0138;

/// 割り込み 1 回で、BIOS がハンドラを呼ぶまでと戻るまでにかかる時間。
/// mGBA の hle-bios.s の irqBase を数えた: 例外 3、分岐 3、STM 7、MOV/ADD 2、LDR PC 5、LDM 8、SUBS PC 3
const HLE_IRQ_CYCLES: u32 = 31;

/// 命令の実行は、取り込み (1S) 以外の時間を返す。r15 を書き換えた命令は、この印を混ぜる
const BRANCHED: u32 = 1 << 31;

/// [`fast`] があるときは、そこで扱えなかった 1 命令だけを Rust の解釈器で実行して戻る
const ONE_BY_ONE: bool = cfg!(target_arch = "arm");

/// 乗数の上位バイトがすべて 0 かすべて 1 なら早く終わる (GBATEK の `m`)
#[inline(always)]
fn multiply_cycles(rs: u32) -> u32 {
    let significant = 32 - (rs ^ (rs as i32 >> 31) as u32).leading_zeros();
    significant.div_ceil(8).max(1)
}

/// BIOS を抜けるときに、先読みされて残る命令。jsmolka の `bios.gba` が実機の値として調べる
mod bios_bus {
    pub const BOOT: u32 = 0xE129_F000;
    pub const SWI: u32 = 0xE3A0_2004;
    pub const IRQ: u32 = 0xE25E_F004;
    pub const IRQ_RETURN: u32 = 0xE55E_C002;
}

/// HLE の BIOS 関数の残り時間。結果は先に書いてあり、時間だけを後から進める。
/// その間も割り込みは受け、ハンドラから `resume` へ戻ったら残りを続ける。
#[derive(Default)]
pub(crate) struct Busy {
    pub(crate) cycles: u32,
    resume: u32,
    /// `resume` にいるか調べる必要がある。SWI の直後と、割り込みから戻ったときに立てる
    check: bool,
}

/// HLE の IntrWait で待っている状態
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IntrWait {
    /// 待つ割り込み。ユーザーのハンドラが BIOS フラグに立てる
    mask: u16,
    /// 待ち終えたときに進む番地
    resume: u32,
}

// `fast` のアセンブリが `regs` と `fast` を 1 つの番地から読み書きするので、並びを固定する
#[repr(C)]
pub struct Cpu {
    pub regs: [u32; 16],
    #[cfg(target_arch = "arm")]
    fast: fast::Context,
    pub cpsr: u32,
    /// r8-r12 の退避（FIQ 以外のモード用と FIQ 用）
    bank_r8_12: [u32; 5],
    bank_r8_12_fiq: [u32; 5],
    /// r13-r14 のモード別バンク。添字は [`bank_index`]
    bank_r13_14: [[u32; 2]; 6],
    spsr: [u32; 6],
    pub halted: bool,
    /// HLE の IntrWait で待っている割り込み
    pub(crate) intr_wait: Option<IntrWait>,
    /// 実 BIOS 非搭載時に SWI と IRQ ディスパッチを HLE する
    pub hle_bios: bool,
    /// SWI と例外が、`exec_arm` / `exec_thumb` の戻り値として返す時間。[`BRANCHED`] も立てる
    swi_extra: u32,
    /// 実行している場所の [`crate::timing::Code::class`]
    class: u8,
    busy: Busy,
    /// BIOS が最後に取り込んだ命令。HLE では [`bios_bus`] の値で代える
    bios_bus: u32,
}

/// モード → バンク添字 (0:usr/sys 1:fiq 2:irq 3:svc 4:abt 5:und)
fn bank_index(mode: u32) -> usize {
    match mode {
        MODE_FIQ => 1,
        MODE_IRQ => 2,
        MODE_SVC => 3,
        MODE_ABT => 4,
        MODE_UND => 5,
        _ => 0,
    }
}

impl Cpu {
    pub fn new() -> Self {
        Self {
            regs: [0; 16],
            #[cfg(target_arch = "arm")]
            fast: fast::Context::new(),
            cpsr: MODE_SVC | FLAG_I | FLAG_F_INIT,
            bank_r8_12: [0; 5],
            bank_r8_12_fiq: [0; 5],
            bank_r13_14: [[0; 2]; 6],
            spsr: [0; 6],
            halted: false,
            intr_wait: None,
            hle_bios: false,
            swi_extra: 0,
            class: 0,
            busy: Busy::default(),
            bios_bus: bios_bus::BOOT,
        }
    }

    /// BIOS 起動完了直後の状態を再現する（HLE BIOS 用）。
    pub fn apply_post_bios_state(&mut self) {
        self.bank_r13_14[bank_index(MODE_IRQ)][0] = 0x0300_7FA0;
        self.bank_r13_14[bank_index(MODE_SVC)][0] = 0x0300_7FE0;
        self.regs[13] = 0x0300_7F00;
        self.cpsr = MODE_SYS;
        self.regs[15] = 0x0800_0000;
    }

    pub fn thumb(&self) -> bool {
        self.cpsr & FLAG_T != 0
    }

    fn mode(&self) -> u32 {
        self.cpsr & 0x1F
    }

    /// モード変更に伴い r8-r14 のバンクを入れ替える。cpsr のモードビットも更新する。
    pub fn set_mode(&mut self, new_mode: u32) {
        let old = self.mode();
        if old != new_mode {
            let (oi, ni) = (bank_index(old), bank_index(new_mode));
            if oi != ni {
                self.bank_r13_14[oi] = [self.regs[13], self.regs[14]];
                self.regs[13] = self.bank_r13_14[ni][0];
                self.regs[14] = self.bank_r13_14[ni][1];
                // r8-r12 は FIQ だけが独自バンクを持つ
                if old == MODE_FIQ {
                    self.bank_r8_12_fiq.copy_from_slice(&self.regs[8..13]);
                    self.regs[8..13].copy_from_slice(&self.bank_r8_12);
                } else if new_mode == MODE_FIQ {
                    self.bank_r8_12.copy_from_slice(&self.regs[8..13]);
                    self.regs[8..13].copy_from_slice(&self.bank_r8_12_fiq);
                }
            }
        }
        self.cpsr = self.cpsr & !0x1F | new_mode;
    }

    /// LDM/STM の S ビット用: ユーザーバンクのレジスタへアクセスする。
    fn user_reg(&self, r: usize) -> u32 {
        let mode = self.mode();
        if r >= 13 && !matches!(mode, MODE_USR | MODE_SYS) {
            self.bank_r13_14[0][r - 13]
        } else if (8..13).contains(&r) && mode == MODE_FIQ {
            self.bank_r8_12[r - 8]
        } else {
            self.regs[r]
        }
    }

    fn set_user_reg(&mut self, r: usize, val: u32) {
        let mode = self.mode();
        if r >= 13 && !matches!(mode, MODE_USR | MODE_SYS) {
            self.bank_r13_14[0][r - 13] = val;
        } else if (8..13).contains(&r) && mode == MODE_FIQ {
            self.bank_r8_12[r - 8] = val;
        } else {
            self.regs[r] = val;
        }
    }

    fn spsr(&self) -> u32 {
        let i = bank_index(self.mode());
        if i == 0 { self.cpsr } else { self.spsr[i] }
    }

    fn set_spsr(&mut self, val: u32) {
        let i = bank_index(self.mode());
        if i != 0 {
            self.spsr[i] = val;
        }
    }

    /// SPSR を CPSR へ復帰する（例外からの復帰）。モードバンクも切り替わる。
    /// 割り込みの禁止が解けたかもしれないので、バッチを止めて保留中の割り込みを見させる。
    fn restore_cpsr(&mut self, bus: &mut Bus) {
        bus.batch.stop();
        let spsr = self.spsr();
        self.set_mode(spsr & 0x1F);
        self.cpsr = spsr;
    }

    fn exception(&mut self, mode: u32, vector: u32, lr: u32) {
        let old_cpsr = self.cpsr;
        self.set_mode(mode);
        self.set_spsr(old_cpsr);
        self.regs[14] = lr;
        self.cpsr = self.cpsr & !FLAG_T | FLAG_I;
        self.regs[15] = vector;
        self.swi_extra |= BRANCHED;
    }

    /// IRQ 例外へ遷移する。呼び出し時点で regs[15] は次に実行する命令を指すこと。
    /// I フラグが立っていれば何もしない。
    pub fn irq(&mut self, bus: &mut Bus) {
        if self.cpsr & FLAG_I != 0 {
            return;
        }
        // ハンドラは SUBS PC, LR, #4 で復帰するため LR = 次命令 + 4
        let lr = self.regs[15].wrapping_add(4);
        self.exception(MODE_IRQ, 0x18, lr);
        if self.hle_bios {
            self.hle_irq_dispatch(bus);
        }
    }

    /// BIOS の IRQ スタブ相当: r0-r3,r12,lr を退避し [0x03007FFC] のハンドラへ。
    /// 復帰先には HLE_IRQ_RETURN を渡し、フェッチ時に復帰処理を行う。
    fn hle_irq_dispatch(&mut self, bus: &mut Bus) {
        let mut sp = self.regs[13];
        for r in [14usize, 12, 3, 2, 1, 0] {
            sp = sp.wrapping_sub(4);
            bus.write32(sp, self.regs[r]);
        }
        self.regs[13] = sp;
        self.regs[0] = 0x0400_0000;
        self.regs[14] = HLE_IRQ_RETURN;
        self.regs[15] = bus.read32(0x0300_7FFC) & !3;
        self.bios_bus = bios_bus::IRQ;
    }

    /// HLE IRQ ハンドラからの復帰（レジスタ復元 + SUBS PC, LR, #4 相当）。
    fn hle_irq_return(&mut self, bus: &mut Bus) -> u32 {
        let mut sp = self.regs[13];
        for r in [0usize, 1, 2, 3, 12, 14] {
            self.regs[r] = bus.read32(sp);
            sp = sp.wrapping_add(4);
        }
        self.regs[13] = sp;
        self.regs[15] = self.regs[14].wrapping_sub(4);
        self.restore_cpsr(bus);
        // BIOS の IntrWait は、ハンドラから戻るたびにフラグを見て、待っていた割り込みでなければ
        // また HALT する。多重割り込みの内側から戻ったときは、まだハンドラの途中なので見ない
        if let Some(wait) = self.intr_wait.as_ref().filter(|w| w.resume == self.regs[15]) {
            let flags = bus.read16(swi::BIOS_IRQ_FLAGS);
            if flags & wait.mask != 0 {
                bus.write16(swi::BIOS_IRQ_FLAGS, flags & !wait.mask);
                self.intr_wait = None;
            } else {
                self.halted = true;
            }
        }
        self.busy.check = true;
        self.bios_bus = bios_bus::IRQ_RETURN;
        HLE_IRQ_CYCLES + bus.timing.code(self.regs[15], self.thumb()).refill as u32
    }

    /// BIOS の関数の途中なら、残り時間を返す。
    #[inline(always)]
    pub(crate) fn busy(&mut self) -> Option<&mut Busy> {
        if !self.busy.check {
            return None;
        }
        self.busy.check = self.busy.cycles != 0 && self.busy.resume == self.regs[15];
        self.busy.check.then_some(&mut self.busy)
    }

    /// BIOS の関数の時間を足す。
    fn spend(&mut self, bus: &mut Bus, cycles: u32) {
        // PPU の次のイベントを飛び越えない長さなら、命令の時間として済ませる
        if cycles <= 100 {
            self.swi_extra += cycles;
            return;
        }
        // 割り込みのハンドラから呼ばれ、割り込まれた側にも残りがあれば、長いほうだけを数える
        if cycles > self.busy.cycles {
            let size = if self.thumb() { 2 } else { 4 };
            self.busy = Busy { cycles, resume: self.regs[15].wrapping_sub(size), check: true };
            bus.batch.stop();
        }
    }

    // ---- ロード命令の読み出し ----

    /// 何もつながっていない番地と、外からは読めない BIOS で、バスに残っている値を返す
    /// (GBATEK "GBA Unpredictable Things")。ほかの番地なら `None`。
    ///
    /// ポインタが 0 のまま読むゲームがあり、値によってその後の動作が変わる。
    #[cold]
    fn open_bus(&self, bus: &mut Bus, addr: u32) -> Option<u32> {
        match addr {
            0..0x4000 if self.hle_bios => return Some(self.bios_bus),
            0x4000..0x0200_0000 | 0x1000_0000.. => {}
            _ => return None,
        }
        // 実行中の r15 は、先読みしている命令を指す
        let pc = self.regs[15];
        if !self.thumb() {
            return Some(bus.fetch32_fast(pc));
        }
        // 16bit のバスでは同じ半語が両側に見え、32bit のバスでは隣の半語が残る
        let mut half = |addr| bus.fetch16_fast(addr) as u32;
        let (lo, hi) = match (pc >> 24, pc & 2) {
            (0x7, 0) => (half(pc), half(pc + 2)),
            (0x3, 0) => (half(pc), half(pc - 2)),
            (0x3 | 0x7, _) => (half(pc - 2), half(pc)),
            _ => (half(pc), half(pc)),
        };
        Some(hi << 16 | lo)
    }

    #[inline(always)]
    fn load8(&self, bus: &mut Bus, addr: u32) -> u8 {
        bus.read8_or(addr, |bus, addr| match self.open_bus(bus, addr) {
            Some(word) => (word >> (8 * (addr & 3))) as u8,
            None => bus.read8_slow(addr),
        })
    }

    #[inline(always)]
    fn load16(&self, bus: &mut Bus, addr: u32) -> u16 {
        bus.read16_or(addr, |bus, addr| match self.open_bus(bus, addr) {
            Some(word) => (word >> (8 * (addr & 2))) as u16,
            None => bus.read16_slow(addr),
        })
    }

    #[inline(always)]
    fn load32(&self, bus: &mut Bus, addr: u32) -> u32 {
        bus.read32_or(addr, |bus, addr| match self.open_bus(bus, addr) {
            Some(word) => word,
            None => bus.read32_slow(addr),
        })
    }

    // ---- LDM / STM / PUSH / POP ----

    /// `list` のレジスタへ、`addr` から `n` 語を番号の若い順に読み込む。`n` は `list` の数
    #[inline]
    fn load_multiple(&mut self, bus: &mut Bus, mut list: u32, mut addr: u32, n: u32) {
        if let Some(words) = bus.read_words(addr, n) {
            for word in words.chunks_exact(4) {
                let r = list.trailing_zeros() as usize;
                list &= list.wrapping_sub(1);
                self.regs[r & 15] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
            }
            return;
        }
        while list != 0 {
            let r = list.trailing_zeros() as usize;
            list &= list - 1;
            self.regs[r] = self.load32(bus, addr);
            addr = addr.wrapping_add(4);
        }
    }

    /// `list` のレジスタを、`addr` から番号の若い順に書き込む。`n` は `list` の数
    #[inline]
    fn store_multiple(&self, bus: &mut Bus, mut list: u32, mut addr: u32, n: u32) {
        if let Some(words) = bus.ram_words_mut(addr, n) {
            for word in words.chunks_exact_mut(4) {
                let r = list.trailing_zeros() as usize;
                list &= list.wrapping_sub(1);
                word.copy_from_slice(&self.regs[r & 15].to_le_bytes());
            }
            return;
        }
        while list != 0 {
            let r = list.trailing_zeros() as usize;
            list &= list - 1;
            bus.write32(addr, self.regs[r]);
            addr = addr.wrapping_add(4);
        }
    }

    /// 1 命令実行し、消費サイクル（概算）を返す。
    pub fn step(&mut self, bus: &mut Bus) -> u32 {
        if self.hle_bios && self.regs[15] == HLE_IRQ_RETURN {
            return self.hle_irq_return(bus);
        }
        let code = bus.timing.code(self.regs[15], self.thumb());
        self.class = code.class;
        let extra;
        if self.thumb() {
            let addr = self.regs[15] & !1;
            let op = bus.fetch16_fast(addr);
            self.regs[15] = addr.wrapping_add(4);
            extra = self.exec_thumb(bus, op);
            if extra & BRANCHED == 0 {
                self.regs[15] = addr.wrapping_add(2);
            } else if !self.thumb() {
                self.regs[15] &= !3;
            } else {
                self.regs[15] &= !1;
            }
        } else {
            let addr = self.regs[15] & !3;
            let op = bus.fetch32_fast(addr);
            self.regs[15] = addr.wrapping_add(8);
            let cond = op >> 28;
            extra = if cond == 0xE || self.check_cond(cond) { self.exec_arm(bus, op) } else { 0 };
            if extra & BRANCHED == 0 {
                self.regs[15] = addr.wrapping_add(4);
            } else if self.thumb() {
                self.regs[15] &= !1;
            } else {
                self.regs[15] &= !3;
            }
        }
        let refill = if extra & BRANCHED != 0 {
            bus.timing.code(self.regs[15], self.thumb()).refill
        } else {
            0
        };
        code.fetch as u32 + (extra & !BRANCHED) + refill as u32
    }

    /// 残り時間 (`bus.batch`) がなくなるまで命令を続けて実行する。
    /// Thumb と ARM を分け、`pc` と取り込み元をローカルに持つ。挙動は [`Cpu::step`] の繰り返しと一致する。
    pub(crate) fn run_batch(&mut self, bus: &mut Bus, budget: u32) {
        self.skip_idle_loop(bus, budget);
        #[cfg(target_arch = "arm")]
        self.map_memory(bus);
        while bus.batch.left > 0 {
            #[cfg(target_arch = "arm")]
            {
                self.run_fast(bus);
                if bus.batch.left <= 0 {
                    return;
                }
            }
            if self.hle_bios && self.regs[15] == HLE_IRQ_RETURN {
                let c = self.hle_irq_return(bus);
                bus.batch.left -= c as i32;
            } else if self.thumb() {
                self.run_thumb_batch(bus);
            } else {
                self.run_arm_batch(bus);
            }
        }
    }

    fn run_thumb_batch(&mut self, bus: &mut Bus) {
        let mut pc = self.regs[15] & !1;
        let mut code = bus.timing.code(pc, true);
        self.class = code.class;
        loop {
            let op = bus.fetch16_fast(pc);
            self.regs[15] = pc.wrapping_add(4);
            let extra = self.exec_thumb(bus, op);
            if extra & BRANCHED == 0 {
                pc = pc.wrapping_add(2);
                bus.batch.left -= (code.fetch as u32 + extra) as i32;
                if bus.batch.left <= 0 || ONE_BY_ONE {
                    self.regs[15] = pc;
                    return;
                }
            } else {
                let next = bus.timing.code(self.regs[15], self.thumb());
                bus.batch.left -= (code.fetch as u32 + (extra & !BRANCHED) + next.refill as u32) as i32;
                if !self.thumb() {
                    self.regs[15] &= !3;
                    return;
                }
                pc = self.regs[15] & !1;
                code = next;
                self.class = code.class;
                if bus.batch.left <= 0 || ONE_BY_ONE || (self.hle_bios && pc == HLE_IRQ_RETURN) {
                    self.regs[15] = pc;
                    return;
                }
            }
        }
    }

    fn run_arm_batch(&mut self, bus: &mut Bus) {
        let mut pc = self.regs[15] & !3;
        let mut code = bus.timing.code(pc, false);
        self.class = code.class;
        loop {
            let op = bus.fetch32_fast(pc);
            self.regs[15] = pc.wrapping_add(8);
            let cond = op >> 28;
            let extra = if cond == 0xE || self.check_cond(cond) { self.exec_arm(bus, op) } else { 0 };
            if extra & BRANCHED == 0 {
                pc = pc.wrapping_add(4);
                bus.batch.left -= (code.fetch as u32 + extra) as i32;
                if bus.batch.left <= 0 || ONE_BY_ONE {
                    self.regs[15] = pc;
                    return;
                }
            } else {
                let next = bus.timing.code(self.regs[15], self.thumb());
                bus.batch.left -= (code.fetch as u32 + (extra & !BRANCHED) + next.refill as u32) as i32;
                if self.thumb() {
                    self.regs[15] &= !1;
                    return;
                }
                pc = self.regs[15] & !3;
                code = next;
                self.class = code.class;
                if bus.batch.left <= 0 || ONE_BY_ONE || (self.hle_bios && pc == HLE_IRQ_RETURN) {
                    self.regs[15] = pc;
                    return;
                }
            }
        }
    }

    #[inline(always)]
    pub(crate) fn check_cond(&self, cond: u32) -> bool {
        ((COND_LUT[(cond & 0xF) as usize] >> (self.cpsr >> 28)) & 1) != 0
    }

    // ---- フラグ計算ヘルパー（ARM / Thumb 共用、単一 RMW 化） ----

    #[inline(always)]
    fn set_nz(&mut self, v: u32) {
        let nz = (v & FLAG_N) | (((v == 0) as u32) << 30);
        self.cpsr = (self.cpsr & !(FLAG_N | FLAG_Z)) | nz;
    }

    #[inline(always)]
    fn set_nzc(&mut self, v: u32, c: bool) {
        let nzc = (v & FLAG_N) | (((v == 0) as u32) << 30) | ((c as u32) << 29);
        self.cpsr = (self.cpsr & !(FLAG_N | FLAG_Z | FLAG_C)) | nzc;
    }

    #[inline(always)]
    fn set_nzcv(&mut self, r: u32, c: bool, v_sign_bit: u32) {
        let nzcv = (r & FLAG_N)
            | (((r == 0) as u32) << 30)
            | ((c as u32) << 29)
            | ((v_sign_bit >> 31) << 28);
        self.cpsr = (self.cpsr & !0xF000_0000) | nzcv;
    }

    #[inline(always)]
    fn add_flags(&mut self, a: u32, b: u32, set: bool) -> u32 {
        let (r, c) = a.overflowing_add(b);
        if set {
            self.set_nzcv(r, c, !(a ^ b) & (a ^ r));
        }
        r
    }

    #[inline(always)]
    fn sub_flags(&mut self, a: u32, b: u32, set: bool) -> u32 {
        let r = a.wrapping_sub(b);
        if set {
            self.set_nzcv(r, a >= b, (a ^ b) & (a ^ r));
        }
        r
    }

    #[inline(always)]
    fn adc_flags(&mut self, a: u32, b: u32, set: bool) -> u32 {
        let carry = (self.cpsr >> 29) & 1;
        let sum = (a as u64) + (b as u64) + (carry as u64);
        let r = sum as u32;
        if set {
            self.set_nzcv(r, sum > 0xFFFF_FFFF, !(a ^ b) & (a ^ r));
        }
        r
    }

    #[inline(always)]
    fn sbc_flags(&mut self, a: u32, b: u32, set: bool) -> u32 {
        let borrow = ((self.cpsr >> 29) & 1) ^ 1;
        let r = a.wrapping_sub(b).wrapping_sub(borrow);
        if set {
            self.set_nzcv(r, (a as u64) >= (b as u64) + (borrow as u64), (a ^ b) & (a ^ r));
        }
        r
    }
}

/// ARM/Thumb 条件コード判定 LUT (32B)。
/// `COND_LUT[cond]` の bit `nzcv` (bit3=N, bit2=Z, bit1=C, bit0=V) が 1 なら条件成立。
const COND_LUT: [u16; 16] = {
    let mut t = [0u16; 16];
    let mut cond = 0usize;
    while cond < 16 {
        let mut mask = 0u16;
        let mut f = 0usize;
        while f < 16 {
            let n = (f & 8) != 0;
            let z = (f & 4) != 0;
            let c = (f & 2) != 0;
            let v = (f & 1) != 0;
            let ok = match cond {
                0x0 => z,
                0x1 => !z,
                0x2 => c,
                0x3 => !c,
                0x4 => n,
                0x5 => !n,
                0x6 => v,
                0x7 => !v,
                0x8 => c && !z,
                0x9 => !c || z,
                0xA => n == v,
                0xB => n != v,
                0xC => !z && n == v,
                0xD => z || n != v,
                0xE => true,
                _ => false,
            };
            if ok {
                mask |= 1 << f;
            }
            f += 1;
        }
        t[cond] = mask;
        cond += 1;
    }
    t
};

/// リセット時は FIQ 無効。GBA では FIQ は使われないため以後固定
const FLAG_F_INIT: u32 = 1 << 6;

// ---- バレルシフタ（ARM オペランド 2 / Thumb シフト命令共用） ----

/// 即値シフト。amount==0 は各タイプ特殊（LSR/ASR は 32、ROR は RRX）
pub(crate) fn shift_by_immediate(val: u32, ty: u32, amount: u32, carry: &mut bool) -> u32 {
    match (ty, amount) {
        (0, 0) => val,
        (0, n) => {
            *carry = val & (1 << (32 - n)) != 0;
            val << n
        }
        (1, 0) => {
            *carry = val & 0x8000_0000 != 0;
            0
        }
        (1, n) => {
            *carry = val & (1 << (n - 1)) != 0;
            val >> n
        }
        (2, 0) => {
            *carry = val & 0x8000_0000 != 0;
            ((val as i32) >> 31) as u32
        }
        (2, n) => {
            *carry = val & (1 << (n - 1)) != 0;
            ((val as i32) >> n) as u32
        }
        (_, 0) => {
            // RRX
            let old_c = *carry as u32;
            *carry = val & 1 != 0;
            val >> 1 | old_c << 31
        }
        (_, n) => {
            *carry = val & (1 << (n - 1)) != 0;
            val.rotate_right(n)
        }
    }
}

/// レジスタ量シフト。amount==0 は値・キャリーとも不変、32 以上も定義どおり
pub(crate) fn shift_by_register(val: u32, ty: u32, amount: u32, carry: &mut bool) -> u32 {
    if amount == 0 {
        return val;
    }
    match ty {
        0 => match amount {
            1..=31 => {
                *carry = val & (1 << (32 - amount)) != 0;
                val << amount
            }
            32 => {
                *carry = val & 1 != 0;
                0
            }
            _ => {
                *carry = false;
                0
            }
        },
        1 => match amount {
            1..=31 => {
                *carry = val & (1 << (amount - 1)) != 0;
                val >> amount
            }
            32 => {
                *carry = val & 0x8000_0000 != 0;
                0
            }
            _ => {
                *carry = false;
                0
            }
        },
        2 => {
            if amount >= 32 {
                *carry = val & 0x8000_0000 != 0;
                ((val as i32) >> 31) as u32
            } else {
                *carry = val & (1 << (amount - 1)) != 0;
                ((val as i32) >> amount) as u32
            }
        }
        _ => {
            let n = amount & 31;
            if n == 0 {
                *carry = val & 0x8000_0000 != 0;
                val
            } else {
                *carry = val & (1 << (n - 1)) != 0;
                val.rotate_right(n)
            }
        }
    }
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use crate::cpu::{MODE_IRQ, MODE_SYS};
    use crate::test_util::{IWRAM, setup, step, step_gba};

    #[test]
    fn hle_irq_dispatch_and_return() {
        // IRQ 発生 → HLE で [0x03007FFC] のハンドラへ、復帰マジックで元の位置へ戻る
        let mut gba = setup(&[0xE1A0_0000, 0xE1A0_0000]); // NOP; NOP
        gba.bus.write32(0x0300_7FFC, IWRAM + 0x100); // ユーザーハンドラ
        gba.bus.write16(0x0400_0200, 0x0001); // IE: VBlank
        gba.bus.write16(0x0400_0208, 1); // IME
        gba.bus.if_ |= 1; // VBlank IRQ 要求
        let step_result = step_gba(&mut gba); // IRQ ディスパッチ + ハンドラ 1 命令目
        assert!(!step_result);
        assert_eq!(gba.cpu.cpsr & 0x1F, MODE_IRQ);
        // ハンドラ先頭 (IWRAM+0x100) の命令が実行された後の PC を確認
        assert_eq!(gba.cpu.regs[15], IWRAM + 0x104);
        // ハンドラが IF を ack して復帰する状況を再現
        gba.bus.write16(0x0400_0202, 0x0001);
        gba.cpu.regs[15] = gba.cpu.regs[14]; // BX lr 相当（マジックアドレスへ）
        step_gba(&mut gba);
        assert_eq!(gba.cpu.cpsr & 0x1F, MODE_SYS);
        assert_eq!(gba.cpu.regs[15], IWRAM); // 中断された NOP へ復帰
    }

    /// 先読みした命令が見える。GBATEK "Reading from Unused Memory"
    #[test]
    fn unmapped_address_reads_prefetched_opcode() {
        const UNMAPPED: u32 = 0x1000_0000;
        let run = |code: u32, thumb: bool, ops: &[u32]| {
            let mut gba = setup(&[]);
            for (i, &op) in ops.iter().enumerate() {
                gba.bus.write32(code + i as u32 * 4, op);
            }
            gba.cpu.regs[1] = UNMAPPED;
            gba.cpu.regs[15] = code;
            if thumb {
                gba.cpu.cpsr |= crate::cpu::FLAG_T;
            }
            step(&mut gba, 1);
            gba
        };
        // LDR r0, [r1] の 2 つ先
        let arm = run(IWRAM, false, &[0xE591_0000, 0x1111_1111, 0x2222_2222]);
        assert_eq!(arm.cpu.regs[0], 0x2222_2222);
        // LDRB r0, [r1, #1]
        assert_eq!(run(IWRAM, false, &[0xE5D1_0001, 0, 0x1234_5678]).cpu.regs[0], 0x56);

        // LDR r0, [r1]; 0x46C0; 0x1234; 0x5678
        let thumb = [0x46C0_6808, 0x5678_1234];
        assert_eq!(run(0x0200_0000, true, &thumb).cpu.regs[0], 0x1234_1234);
        assert_eq!(run(IWRAM, true, &thumb).cpu.regs[0], 0x46C0_1234);
        // 4 の倍数でない番地の命令
        let mut gba = run(IWRAM, true, &[0x6808_46C0, 0x5678_1234]);
        step(&mut gba, 1);
        assert_eq!(gba.cpu.regs[0], 0x5678_1234);
    }
}
