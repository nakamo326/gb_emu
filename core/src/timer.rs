/// TAC 下位 2bit → TIMA カウンタ閾値 (`1 << shift` M-cycles: 256, 4, 16, 64) のシフト量テーブル。
const TIMA_SHIFTS: [u8; 4] = [8, 2, 4, 6];

/// TIMA オーバーフロー後の状態。実機はオーバーフローした M-cycle では TIMA が 0 になるだけで、
/// TMA の再ロードと割り込み要求は次の M-cycle に行う。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reload {
    None,
    /// 次の M-cycle で TMA を再ロードする。それまでに TIMA へ書き込めば取り消せる
    Pending,
    /// 直前の M-cycle で再ロードした。この間の TIMA への書き込みは無視され、TMA への書き込みは TIMA にも届く
    Loaded,
}

pub struct Timer {
    /// M-cycle を数えるシステムカウンタ。DIV はその bit 6-13、TIMA は特定ビットの立ち下がりで進む
    counter: u32,
    tima: u8,
    pub tma: u8,
    tac: u8,
    reload: Reload,
    /// 直前の M-cycle で割り込みを要求した。IF を読めば見えるが、CPU が受け付けるのは次の M-cycle から
    irq_visible: bool,
}

impl Timer {
    pub fn new() -> Self {
        Self { counter: 0, tima: 0, tma: 0, tac: 0, reload: Reload::None, irq_visible: false }
    }

    /// システムカウンタを直接設定する（起動直後の DIV とその位相の再現用）。
    pub fn set_counter(&mut self, m_cycles: u32) {
        self.counter = m_cycles;
    }

    /// システムカウンタの現在値 (M-cycle)。
    pub fn counter(&self) -> u32 {
        self.counter
    }

    /// APU の Frame Sequencer を駆動する DIV ビット（通常速度は DIV bit 4 = counter bit 10、
    /// CGB 倍速は DIV bit 5 = counter bit 11）の現在値。立ち下がりで 1 ステップ進む。
    #[inline(always)]
    pub fn div_apu_bit(&self, double_speed: bool) -> bool {
        (self.counter >> (10 + double_speed as u32)) & 1 != 0
    }

    #[inline(always)]
    fn enabled(&self) -> bool {
        self.tac & 0x04 != 0
    }

    #[inline(always)]
    fn shift(&self) -> u32 {
        TIMA_SHIFTS[(self.tac & 0x03) as usize] as u32
    }

    /// TIMA を進める信号の現在のレベル（立ち下がりで TIMA が 1 進む）。
    fn tick_signal(&self) -> bool {
        self.enabled() && self.counter >> (self.shift() - 1) & 1 != 0
    }

    /// 割り込みが IF に見えるか、CPU が受け付けるまでの M-cycle 数の、小さいほう。どちらもなければ `u32::MAX`。
    #[inline(always)]
    pub fn cycles_to_next_event(&self) -> u32 {
        if self.reload != Reload::None {
            return 1;
        }
        if !self.enabled() {
            return u32::MAX;
        }
        self.cycles_to_overflow() + 1
    }

    /// TIMA が 0xFF から 0 へ戻るまでの M-cycle 数。
    #[inline(always)]
    fn cycles_to_overflow(&self) -> u32 {
        let shift = self.shift();
        ((256 - self.tima as u32) << shift) - (self.counter & ((1 << shift) - 1))
    }

    /// `n` M-cycle まとめて進める。CPU がタイマー割り込みを受け付けるようになったら true を返す。
    /// 1 回の呼び出しで割り込みが 2 回起きる `n` は渡さないこと。
    #[inline(always)]
    pub fn advance(&mut self, n: u32) -> bool {
        if self.reload != Reload::None && n > 0 {
            return self.advance_reload(n);
        }
        let old = self.counter;
        self.counter = old.wrapping_add(n);
        if !self.enabled() {
            return false;
        }
        let shift = self.shift();
        let ticks = ((old & ((1 << shift) - 1)) + n) >> shift;
        let sum = self.tima as u32 + ticks;
        if sum < 256 {
            self.tima = sum as u8;
            return false;
        }
        let since_overflow = (self.counter & ((1 << shift) - 1)) + ((sum - 256) << shift);
        if since_overflow == 0 {
            self.tima = 0;
            self.reload = Reload::Pending;
            return false;
        }
        self.tima = self.tma.wrapping_add((sum - 256) as u8);
        if since_overflow == 1 {
            self.reload = Reload::Loaded;
            self.irq_visible = true;
            return false;
        }
        true
    }

    #[cold]
    #[inline(never)]
    fn advance_reload(&mut self, n: u32) -> bool {
        let mut irq = self.emulate_cycle();
        for _ in 1..n {
            irq |= self.emulate_cycle();
        }
        irq
    }

    /// 1 M-cycle 進める。CPU がタイマー割り込みを受け付けるようになったら true を返す。
    #[inline(always)]
    pub fn emulate_cycle(&mut self) -> bool {
        let before = self.tick_signal();
        self.counter = self.counter.wrapping_add(1);
        let accepted = core::mem::replace(&mut self.irq_visible, self.reload == Reload::Pending);
        self.reload = if self.irq_visible {
            self.tima = self.tma;
            Reload::Loaded
        } else {
            Reload::None
        };
        if before && !self.tick_signal() {
            self.tick();
        }
        accepted
    }

    /// IF を読むと見える、まだ CPU が受け付けない割り込みがあるか。
    pub fn irq_visible(&self) -> bool {
        self.irq_visible
    }

    /// IF への書き込み。まだ CPU が受け付けていない割り込みは、書いた値に置き換わる。
    pub fn on_if_write(&mut self) {
        self.irq_visible = false;
    }

    fn tick(&mut self) {
        self.tima = self.tima.wrapping_add(1);
        if self.tima == 0 {
            self.reload = Reload::Pending;
        }
    }

    pub fn read(&self, addr: u16) -> u8 {
        match addr {
            0xFF04 => (self.counter >> 6) as u8,
            0xFF05 => self.tima,
            0xFF06 => self.tma,
            0xFF07 => self.tac | 0xF8,
            _ => 0xFF,
        }
    }

    pub fn write(&mut self, addr: u16, val: u8) {
        match addr {
            // DIV への書き込みと TAC の変更は信号を強制的に下げ、TIMA を余分に 1 進めることがある
            0xFF04 | 0xFF07 => {
                let before = self.tick_signal();
                if addr == 0xFF04 {
                    self.counter = 0;
                } else {
                    self.tac = val & 0x07;
                }
                if before && !self.tick_signal() {
                    self.tick();
                }
            }
            0xFF05 => {
                if self.reload != Reload::Loaded {
                    self.tima = val;
                    self.reload = Reload::None;
                }
            }
            0xFF06 => {
                self.tma = val;
                if self.reload == Reload::Loaded {
                    self.tima = val;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 全 4 種類の TAC クロック設定において `advance()` と `emulate_cycle()` が
    /// DIV / TIMA / IRQ 発火タイミングのすべてで完全一致することを検証する。
    #[test]
    fn timer_advance_matches_emulate_cycle_all_tac_modes() {
        for tac in 0x04u8..=0x07 {
            let mut ref_t = Timer::new();
            let mut batch_t = Timer::new();
            ref_t.write(0xFF06, 0xC3); // TMA
            batch_t.write(0xFF06, 0xC3);
            ref_t.write(0xFF07, tac);
            batch_t.write(0xFF07, tac);

            let chunks = [1u32, 3, 7, 15, 31, 64, 128, 255];
            let mut idx = 0usize;
            for _ in 0..200 {
                let budget = batch_t.cycles_to_next_event();
                let n = chunks[idx % chunks.len()].min(budget);
                idx += 1;

                let mut ref_irq = false;
                for _ in 0..n {
                    ref_irq |= ref_t.emulate_cycle();
                }
                let batch_irq = batch_t.advance(n);

                assert_eq!(batch_irq, ref_irq, "irq mismatch tac={tac:#04x} n={n}");
                assert_eq!(batch_t.read(0xFF04), ref_t.read(0xFF04), "DIV mismatch");
                assert_eq!(batch_t.read(0xFF05), ref_t.read(0xFF05), "TIMA mismatch");
            }
        }
    }

    /// TIMA=0xFF, TMA=0x55, 4 M-cycle 周期で、オーバーフローする直前まで進めた Timer。
    fn before_overflow() -> Timer {
        let mut t = Timer::new();
        t.write(0xFF07, 0x05);
        t.write(0xFF05, 0xFF);
        t.write(0xFF06, 0x55);
        assert!(!t.advance(3));
        t
    }

    /// オーバーフローの 1 M-cycle 後に再ロードと割り込みの要求があり、その 1 M-cycle 後に CPU が受け付ける。
    #[test]
    fn cpu_accepts_irq_one_cycle_after_tma_reload() {
        for clear_if in [false, true] {
            let mut t = before_overflow();
            assert!(!t.emulate_cycle());
            assert_eq!((t.read(0xFF05), t.irq_visible()), (0x00, false));
            assert_eq!(t.cycles_to_next_event(), 1);
            assert!(!t.emulate_cycle());
            assert_eq!((t.read(0xFF05), t.irq_visible()), (0x55, true));
            assert_eq!(t.cycles_to_next_event(), 1);
            if clear_if {
                t.on_if_write();
            }
            assert_eq!(t.emulate_cycle(), !clear_if);
            assert!(!t.irq_visible());
        }
    }

    #[test]
    fn tima_write_before_reload_cancels_irq() {
        let mut t = before_overflow();
        t.emulate_cycle();
        t.write(0xFF05, 0x12);
        assert!(!t.emulate_cycle());
        assert_eq!(t.read(0xFF05), 0x12);
    }

    #[test]
    fn writes_right_after_reload() {
        let mut t = before_overflow();
        t.advance(2);
        t.write(0xFF05, 0x12); // 無視される
        assert_eq!(t.read(0xFF05), 0x55);
        t.write(0xFF06, 0x77); // TIMA にも届く
        assert_eq!(t.read(0xFF05), 0x77);
    }

    #[test]
    fn div_and_tac_writes_tick_tima_on_falling_edge() {
        for (addr, val) in [(0xFF04, 0x00), (0xFF07, 0x01)] {
            for (cycles, expected) in [(1, 0x10), (2, 0x11), (3, 0x11)] {
                let mut t = Timer::new();
                t.write(0xFF07, 0x05);
                t.write(0xFF05, 0x10);
                t.advance(cycles);
                t.write(addr, val);
                assert_eq!(t.read(0xFF05), expected, "addr={addr:#x} cycles={cycles}");
            }
        }
    }

    /// 割り込みをまたぐ刻み幅でも `advance()` が 1 サイクルずつ進めた結果と一致すること
    /// （高速パスは命令の途中で割り込みが起きる場合、最大 5 M-cycle またぐ）。
    #[test]
    fn advance_across_irq_matches_emulate_cycle() {
        for tac in 0x04u8..=0x07 {
            for tma in [0x00u8, 0x80, 0xFD, 0xFE] {
                for tima in [0xFDu8, 0xFE, 0xFF] {
                    for chunk in 1..=7u32 {
                        let mut a = Timer::new();
                        a.write(0xFF07, tac);
                        a.write(0xFF05, tima);
                        a.write(0xFF06, tma);
                        a.advance(chunk - 1);
                        let mut b = Timer { ..a };
                        for step in 0..1200 / chunk {
                            let irq = a.advance(chunk);
                            let expected = (0..chunk).fold(false, |f, _| b.emulate_cycle() | f);
                            let ctx = format!("{tac:#x} {tma:#x} {tima:#x} {chunk} {step}");
                            assert_eq!(irq, expected, "irq {ctx}");
                            assert_eq!(a.read(0xFF05), b.read(0xFF05), "TIMA {ctx}");
                            assert_eq!(a.irq_visible(), b.irq_visible(), "IF {ctx}");
                            assert_eq!(a.cycles_to_next_event(), b.cycles_to_next_event(), "{ctx}");
                        }
                    }
                }
            }
        }
    }
}
