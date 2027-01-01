/// 1 秒あたりの通常速度の M-cycle 数。
pub(crate) const CYCLES_PER_SECOND: u32 = 1 << 20;

const HALT: u8 = 0x40;
const DAY_OVERFLOW: u8 = 0x80;

/// 各レジスタの有効なビット。残りは常に 0 と読める。
const VALID_BITS: [u8; 5] = [0x3F, 0x3F, 0x1F, 0xFF, HALT | DAY_OVERFLOW | 0x01];

/// MBC3 の時計。エミュレーション上の時間で進み、電源を入れたときは 0 日 0 時から始まる。
pub struct Rtc {
    /// 秒・分・時・日の下位 8bit・制御（日の最上位ビット、停止、日の桁あふれ）
    regs: [u8; 5],
    /// CPU から見える、ラッチした時点の `regs`
    latched: [u8; 5],
    /// 次の秒に向けて経過した M-cycle 数
    sub_second: u32,
    latch_armed: bool,
}

impl Rtc {
    pub fn new() -> Self {
        Self { regs: [0; 5], latched: [0; 5], sub_second: 0, latch_armed: false }
    }

    /// `index` は、レジスタ番号 0x08–0x0C から 0x08 を引いたもの。
    pub fn read(&self, index: u8) -> u8 {
        self.latched[index as usize]
    }

    pub fn write(&mut self, index: u8, val: u8) {
        self.regs[index as usize] = val & VALID_BITS[index as usize];
        // 秒を書いたときだけ、1 秒未満の端数も 0 に戻る
        if index == 0 {
            self.sub_second = 0;
        }
    }

    /// ラッチレジスタへの書き込み。0 に続けて 1 を書くと、現在の時刻を写し取る。
    pub fn write_latch(&mut self, val: u8) {
        if self.latch_armed && val == 1 {
            self.latched = self.regs;
        }
        self.latch_armed = val == 0;
    }

    #[inline(always)]
    pub fn advance(&mut self, m_cycles: u32) {
        if self.regs[4] & HALT != 0 {
            return;
        }
        self.sub_second += m_cycles;
        if self.sub_second >= CYCLES_PER_SECOND {
            self.sub_second -= CYCLES_PER_SECOND;
            self.tick();
        }
    }

    #[cold]
    #[inline(never)]
    fn tick(&mut self) {
        for (i, last) in [59, 59, 23].into_iter().enumerate() {
            if self.regs[i] != last {
                // 範囲外の値はそのまま数え続け、ビット幅で 0 に戻っても桁上がりしない
                self.regs[i] = (self.regs[i] + 1) & VALID_BITS[i];
                return;
            }
            self.regs[i] = 0;
        }
        let day = u16::from_le_bytes([self.regs[3], self.regs[4] & 1]) + 1;
        self.regs[3] = day as u8;
        self.regs[4] = self.regs[4] & !1 | (day >> 8) as u8 & 1;
        if day > 0x1FF {
            self.regs[4] |= DAY_OVERFLOW;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after_one_second(regs: [u8; 5]) -> [u8; 5] {
        let mut rtc = Rtc::new();
        for (i, val) in regs.into_iter().enumerate() {
            rtc.write(i as u8, val);
        }
        rtc.advance(CYCLES_PER_SECOND - 1);
        assert_eq!(rtc.regs, regs);
        rtc.advance(1);
        rtc.regs
    }

    #[test]
    fn carries_through_every_register() {
        assert_eq!(after_one_second([58, 59, 23, 0xFF, 0]), [59, 59, 23, 0xFF, 0]);
        assert_eq!(after_one_second([59, 59, 23, 0xFF, 0]), [0, 0, 0, 0, 1]);
        assert_eq!(after_one_second([59, 59, 23, 0xFF, 1]), [0, 0, 0, 0, DAY_OVERFLOW]);
        // 桁あふれは、書き直すまで残る
        assert_eq!(after_one_second([59, 59, 23, 1, DAY_OVERFLOW]), [0, 0, 0, 2, DAY_OVERFLOW]);
    }

    #[test]
    fn out_of_range_values_wrap_without_carry() {
        assert_eq!(after_one_second([63, 5, 5, 5, 0]), [0, 5, 5, 5, 0]);
        assert_eq!(after_one_second([59, 63, 5, 5, 0]), [0, 0, 5, 5, 0]);
        assert_eq!(after_one_second([59, 59, 31, 5, 0]), [0, 0, 0, 5, 0]);
    }

    #[test]
    fn halt_keeps_the_fraction_and_writing_seconds_clears_it() {
        let mut rtc = Rtc::new();
        rtc.advance(CYCLES_PER_SECOND - 10);
        rtc.write(4, HALT);
        rtc.advance(CYCLES_PER_SECOND);
        rtc.write(4, 0);
        rtc.advance(9);
        assert_eq!(rtc.regs[0], 0);
        rtc.advance(1);
        assert_eq!(rtc.regs[0], 1);
        rtc.advance(CYCLES_PER_SECOND - 1);
        rtc.write(0, 7);
        rtc.advance(1);
        assert_eq!(rtc.regs[0], 7);
    }

    #[test]
    fn latch_needs_0_then_1() {
        let mut rtc = Rtc::new();
        rtc.write(0, 5);
        assert_eq!(rtc.read(0), 0);
        rtc.write_latch(1);
        assert_eq!(rtc.read(0), 0);
        rtc.write_latch(0);
        rtc.write_latch(1);
        assert_eq!(rtc.read(0), 5);
        rtc.write(0, 6);
        rtc.write_latch(1);
        assert_eq!(rtc.read(0), 5);
    }
}
