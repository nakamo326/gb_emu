pub struct Timer {
    div: u8,
    pub tima: u8,
    pub tma: u8,
    pub tac: u8,
    div_counter: u32,
    tima_counter: u32,
}

impl Timer {
    pub fn new() -> Self {
        Self {
            div: 0,
            tima: 0,
            tma: 0,
            tac: 0,
            div_counter: 0,
            tima_counter: 0,
        }
    }

    /// 次のタイマー割り込みまでの M-cycle 数。タイマー無効時は `u32::MAX`。
    #[inline(always)]
    pub fn cycles_to_irq(&self) -> u32 {
        if self.tac & 0x04 == 0 {
            return u32::MAX;
        }
        let threshold: u32 = match self.tac & 0x03 {
            0 => 256,
            1 => 4,
            2 => 16,
            _ => 64,
        };
        let to_next_tick = threshold.saturating_sub(self.tima_counter).max(1);
        let remaining_ticks = 255u32 - self.tima as u32;
        to_next_tick + remaining_ticks * threshold
    }

    /// `n` M-cycle まとめて進める（呼び出し側は `n <= cycles_to_irq()` を保証し、
    /// `tima_counter < threshold` の通常状態であること）。タイマー割り込みが発生したら true を返す。
    #[inline(always)]
    pub fn advance(&mut self, n: u32) -> bool {
        let total_div = self.div_counter + n;
        self.div = self.div.wrapping_add((total_div >> 6) as u8);
        self.div_counter = total_div & 63;

        if self.tac & 0x04 == 0 {
            return false;
        }

        let threshold: u32 = match self.tac & 0x03 {
            0 => 256,
            1 => 4,
            2 => 16,
            _ => 64,
        };
        if self.tima_counter >= threshold {
            // TAC 変更直後でカウンタが閾値以上の場合は 1 サイクルずつ正確に処理する
            let mut irq = false;
            for _ in 0..n {
                self.tima_counter = self.tima_counter.wrapping_add(1);
                if self.tima_counter >= threshold {
                    self.tima_counter = 0;
                    let (new_tima, overflow) = self.tima.overflowing_add(1);
                    if overflow {
                        self.tima = self.tma;
                        irq = true;
                    } else {
                        self.tima = new_tima;
                    }
                }
            }
            return irq;
        }
        let shift: u32 = match self.tac & 0x03 {
            0 => 8, // 256
            1 => 2, // 4
            2 => 4, // 16
            _ => 6, // 64
        };
        let total_tima = self.tima_counter + n;
        let ticks = total_tima >> shift;
        self.tima_counter = total_tima & ((1u32 << shift) - 1);
        if ticks == 0 {
            return false;
        }
        let sum = self.tima as u32 + ticks;
        if sum >= 256 {
            self.tima = self.tma.wrapping_add((sum - 256) as u8);
            return true;
        }
        self.tima = sum as u8;
        false
    }

    /// 1 M-cycle進める。タイマー割り込みが発生したら true を返す。
    #[inline(always)]
    pub fn emulate_cycle(&mut self) -> bool {
        self.div_counter = self.div_counter.wrapping_add(1);
        // DIV は 64 M-cycle ごとにインクリメント (4MHz / 64 = 16384Hz)
        if self.div_counter & 63 == 0 {
            self.div = self.div.wrapping_add(1);
        }

        if self.tac & 0x04 == 0 {
            return false;
        }

        self.tima_counter = self.tima_counter.wrapping_add(1);
        let threshold: u32 = match self.tac & 0x03 {
            0 => 256, // 4096 Hz
            1 => 4,   // 262144 Hz
            2 => 16,  // 65536 Hz
            3 => 64,  // 16384 Hz
            _ => unreachable!(),
        };

        if self.tima_counter >= threshold {
            self.tima_counter = 0;
            let (new_tima, overflow) = self.tima.overflowing_add(1);
            if overflow {
                self.tima = self.tma;
                return true;
            }
            self.tima = new_tima;
        }
        false
    }

    pub fn read(&self, addr: u16) -> u8 {
        match addr {
            0xFF04 => self.div,
            0xFF05 => self.tima,
            0xFF06 => self.tma,
            0xFF07 => self.tac,
            _ => 0xFF,
        }
    }

    pub fn write(&mut self, addr: u16, val: u8) {
        match addr {
            0xFF04 => {
                // DIV への書き込みはリセット
                self.div = 0;
                self.div_counter = 0;
            }
            0xFF05 => self.tima = val,
            0xFF06 => self.tma = val,
            0xFF07 => self.tac = val & 0x07,
            _ => {}
        }
    }
}
