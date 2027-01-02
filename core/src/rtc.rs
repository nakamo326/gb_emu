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
    /// 前回 [`Rtc::take_modified`] を呼んだ後に、ゲームが時刻を書き換えたか
    modified: bool,
}

/// 電源を切っている間も残す、時計の状態。並びは MBC3 のレジスタ番号 0x08–0x0C と同じ。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RtcState {
    pub regs: [u8; 5],
    pub latched: [u8; 5],
}

impl Rtc {
    pub fn new() -> Self {
        Self { regs: [0; 5], latched: [0; 5], sub_second: 0, latch_armed: false, modified: false }
    }

    pub fn state(&self) -> RtcState {
        RtcState { regs: self.regs, latched: self.latched }
    }

    /// 保存しておいた状態に戻し、電源を切っていた `elapsed_seconds` 秒だけ進める。
    pub fn restore(&mut self, state: RtcState, elapsed_seconds: u64) {
        for (i, mask) in VALID_BITS.into_iter().enumerate() {
            self.regs[i] = state.regs[i] & mask;
            self.latched[i] = state.latched[i] & mask;
        }
        self.sub_second = 0;
        self.advance_seconds(elapsed_seconds);
    }

    fn advance_seconds(&mut self, mut seconds: u64) {
        if self.regs[4] & HALT != 0 {
            return;
        }
        // 範囲外の値は桁上がりのしかたが違うので、範囲に入るまで 1 秒ずつ進める
        while seconds > 0 && !(self.regs[0] < 60 && self.regs[1] < 60 && self.regs[2] < 24) {
            self.tick();
            seconds -= 1;
        }
        if seconds == 0 {
            return;
        }
        let [s, m, h, day_low, control] = self.regs;
        let day = u16::from_le_bytes([day_low, control & 1]) as u64;
        let total = ((day * 24 + h as u64) * 60 + m as u64) * 60 + s as u64 + seconds;
        let day = total / 86400;
        self.regs[0] = (total % 60) as u8;
        self.regs[1] = (total / 60 % 60) as u8;
        self.regs[2] = (total / 3600 % 24) as u8;
        self.regs[3] = day as u8;
        self.regs[4] = control & !1 | (day >> 8) as u8 & 1;
        if day > 0x1FF {
            self.regs[4] |= DAY_OVERFLOW;
        }
    }

    /// 前回呼んだ後に、ゲームが時刻を書き換えたか。
    pub fn take_modified(&mut self) -> bool {
        core::mem::take(&mut self.modified)
    }

    /// `index` は、レジスタ番号 0x08–0x0C から 0x08 を引いたもの。
    pub fn read(&self, index: u8) -> u8 {
        self.latched[index as usize]
    }

    pub fn write(&mut self, index: u8, val: u8) {
        self.regs[index as usize] = val & VALID_BITS[index as usize];
        self.modified = true;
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

    /// まとめて進めても、1 秒ずつ進めたときと同じになること。
    #[test]
    fn restore_matches_ticking() {
        for regs in [[0; 5], [59, 59, 23, 0xFF, 1], [63, 61, 30, 5, 0], [10, 20, 5, 0xFE, 0x80], [1, 2, 3, 4, HALT]] {
            for seconds in [0, 1, 59, 3_600, 90_061, 200_000] {
                let state = RtcState { regs, latched: [1, 2, 3, 4, 0] };
                let (mut a, mut b) = (Rtc::new(), Rtc::new());
                a.restore(state, seconds);
                b.restore(state, 0);
                for _ in 0..seconds {
                    b.advance(CYCLES_PER_SECOND);
                }
                assert_eq!(a.state(), b.state(), "{regs:?} + {seconds}");
            }
        }
    }

    #[test]
    fn only_game_writes_mark_it_modified() {
        let mut rtc = Rtc::new();
        rtc.restore(RtcState::default(), 100);
        rtc.advance(CYCLES_PER_SECOND);
        assert!(!rtc.take_modified());
        rtc.write(2, 1);
        assert!(rtc.take_modified());
        assert!(!rtc.take_modified());
    }
}
