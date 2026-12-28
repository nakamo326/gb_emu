/// TAC 下位 2bit → TIMA カウンタ閾値 (`1 << shift` M-cycles: 256, 4, 16, 64) のシフト量テーブル。
const TIMA_SHIFTS: [u8; 4] = [8, 2, 4, 6];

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
        let shift = TIMA_SHIFTS[(self.tac & 0x03) as usize] as u32;
        let threshold = 1u32 << shift;
        let to_next_tick = threshold.saturating_sub(self.tima_counter).max(1);
        let remaining_ticks = 255u32 - self.tima as u32;
        to_next_tick + (remaining_ticks << shift)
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

        let shift = TIMA_SHIFTS[(self.tac & 0x03) as usize] as u32;
        let threshold = 1u32 << shift;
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
        let total_tima = self.tima_counter + n;
        let ticks = total_tima >> shift;
        self.tima_counter = total_tima & (threshold - 1);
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
        self.div_counter += 1;
        // DIV は 64 M-cycle ごとにインクリメント (4MHz / 64 = 16384Hz)
        // advance() が div_counter ∈ 0..64 を前提とするため 64 到達時に 0 へ戻す
        if self.div_counter >= 64 {
            self.div_counter = 0;
            self.div = self.div.wrapping_add(1);
        }

        if self.tac & 0x04 == 0 {
            return false;
        }

        self.tima_counter = self.tima_counter.wrapping_add(1);
        let threshold = 1u32 << TIMA_SHIFTS[(self.tac & 0x03) as usize];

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
                let budget = batch_t.cycles_to_irq();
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
}
