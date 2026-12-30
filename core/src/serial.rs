/// 転送していないときの残りサイクル数。
const IDLE: u32 = u32::MAX;
/// 1 バイトの転送にかかる、システムカウンタのエッジの数。2 回ごとに SB が 1 bit ずれる
const EDGES: u32 = 16;

/// シリアルポート (0xFF01–0xFF02)。通信相手がいない（ケーブル未接続）ものとして動く。
///
/// 自分がクロックを出す転送は時間どおりに完了し、受信データは 0xFF になる。相手のクロックを待つ転送は
/// 完了しない。
pub struct Serial {
    /// この転送で `shifted` bit ずらしたところの SB の値
    data: u8,
    shifted: u32,
    control: u8,
    /// 転送完了までの残り CPU M-cycle 数
    remaining: u32,
    /// 直前の M-cycle で割り込みを要求した。IF を読めば見えるが、CPU が受け付けるのは次の M-cycle から
    irq_visible: bool,
}

impl Serial {
    pub fn new() -> Self {
        Self { data: 0, shifted: 0, control: 0, remaining: IDLE, irq_visible: false }
    }

    /// 転送が完了するか、CPU がその割り込みを受け付けるまでの M-cycle 数。どちらもなければ `u32::MAX`。
    #[inline(always)]
    pub fn cycles_to_next_event(&self) -> u32 {
        if self.irq_visible { 1 } else { self.remaining }
    }

    /// `n` M-cycle まとめて進める。CPU がシリアル割り込みを受け付けるようになったら true を返す。
    #[inline(always)]
    pub fn advance(&mut self, n: u32) -> bool {
        if self.remaining == IDLE && !self.irq_visible {
            return false;
        }
        self.advance_busy(n)
    }

    #[inline(never)]
    fn advance_busy(&mut self, n: u32) -> bool {
        let accepted = n > 0 && core::mem::take(&mut self.irq_visible);
        if self.remaining == IDLE {
            return accepted;
        }
        if n < self.remaining {
            self.remaining -= n;
            return accepted;
        }
        self.irq_visible = n == self.remaining;
        self.remaining = 0;
        self.data = self.shifted_data();
        self.remaining = IDLE;
        self.control &= !0x80;
        accepted || !self.irq_visible
    }

    /// IF を読むと見える、まだ CPU が受け付けない割り込みがあるか。
    pub fn irq_visible(&self) -> bool {
        self.irq_visible
    }

    /// IF への書き込み。まだ CPU が受け付けていない割り込みは、書いた値に置き換わる。
    pub fn on_if_write(&mut self) {
        self.irq_visible = false;
    }

    pub fn read(&self, addr: u16, cgb_mode: bool) -> u8 {
        match addr {
            0xFF01 => self.shifted_data(),
            _ => self.control | if cgb_mode { 0x7C } else { 0x7E },
        }
    }

    pub fn write_data(&mut self, val: u8) {
        self.data = val;
        self.shifted = self.shifts();
    }

    /// クロックのエッジの間隔 (M-cycle)。8192 Hz、CGB の高速モードは 262144 Hz の周期の半分。
    fn edge_interval(&self) -> u32 {
        if self.control & 0x02 != 0 { 2 } else { 64 }
    }

    /// この転送で SB がずれた bit 数。転送していなければ 0。
    fn shifts(&self) -> u32 {
        if self.remaining == IDLE { 0 } else { (EDGES - self.remaining.div_ceil(self.edge_interval())) / 2 }
    }

    /// 今の SB の値。相手がいないので、空いた下位には 1 が入る。
    fn shifted_data(&self) -> u8 {
        let shifts = if self.remaining == IDLE { 0 } else { self.shifts() - self.shifted };
        !((!self.data as u32) << shifts) as u8
    }

    /// DIV への書き込み。`counter` は 0 に戻る前のシステムカウンタ (M-cycle)。
    /// クロックの元になる bit が 1 から 0 に落ちると、エッジが 1 つ早く来る。
    pub fn on_div_reset(&mut self, counter: u32) {
        if self.remaining == IDLE {
            return;
        }
        let interval = self.edge_interval();
        let edge = counter & (interval / 2) != 0;
        let edges = self.remaining.div_ceil(interval) - edge as u32;
        // 最後のエッジなら、この M-cycle で転送が完了する
        self.remaining = (edges * interval).max(1);
    }

    /// SC への書き込み。`counter` は転送クロックの元になるシステムカウンタ (M-cycle)。
    pub fn write_control(&mut self, val: u8, cgb_mode: bool, counter: u32) {
        self.data = self.shifted_data();
        self.shifted = 0;
        self.control = val & if cgb_mode { 0x83 } else { 0x81 };
        self.remaining = if self.control & 0x81 == 0x81 {
            let interval = self.edge_interval();
            EDGES * interval - counter % interval
        } else {
            IDLE
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_clock_transfer_receives_ff_and_requests_irq() {
        for (sc, cgb, counter, cycles) in
            [(0x81, false, 0, 1024), (0x81, false, 100, 988), (0x83, true, 0, 32), (0x83, false, 0, 1024)]
        {
            let mut s = Serial::new();
            s.write_data(0x12);
            s.write_control(sc, cgb, counter);
            assert_eq!(s.cycles_to_next_event(), cycles);
            assert!(!s.advance(cycles - 1));
            assert_ne!(s.read(0xFF02, cgb) & 0x80, 0);
            assert!(!s.advance(1));
            assert_eq!(s.read(0xFF01, cgb), 0xFF);
            assert_eq!(s.read(0xFF02, cgb) & 0x80, 0);
            // CPU が受け付けるのは、IF に見えた 1 M-cycle 後
            assert!(s.irq_visible());
            assert_eq!(s.cycles_to_next_event(), 1);
            assert!(s.advance(1));
            assert!(!s.irq_visible());
            assert_eq!(s.cycles_to_next_event(), u32::MAX);
        }
    }

    #[test]
    fn external_clock_transfer_never_completes() {
        let mut s = Serial::new();
        s.write_control(0x80, true, 0);
        assert!(!s.advance(1 << 24));
        assert_eq!(s.read(0xFF02, true), 0xFC);
    }

    /// まとめて進めても、1 M-cycle ずつ進めたときと同じになること。
    #[test]
    fn bulk_advance_matches_single_cycles() {
        for chunk in 1..=7 {
            let (mut a, mut b) = (Serial::new(), Serial::new());
            for s in [&mut a, &mut b] {
                s.write_control(0x83, true, 0);
            }
            for step in 0..40 {
                let irq = (0..chunk).fold(false, |irq, _| b.advance(1) | irq);
                assert_eq!(a.advance(chunk), irq, "chunk={chunk} step={step}");
                assert_eq!((a.irq_visible(), a.cycles_to_next_event()), (b.irq_visible(), b.cycles_to_next_event()));
            }
        }
    }

    #[test]
    fn sb_shifts_one_bit_at_a_time() {
        let mut s = Serial::new();
        s.write_data(0b0101_0101);
        s.write_control(0x81, false, 0);
        for (shifts, expected) in [0x55, 0xAB, 0x57, 0xAF, 0x5F, 0xBF, 0x7F, 0xFF].into_iter().enumerate() {
            assert_eq!(s.read(0xFF01, false), expected, "{shifts}");
            s.advance(127);
            assert_eq!(s.read(0xFF01, false), expected, "{shifts}");
            s.advance(1);
        }
        assert_eq!(s.read(0xFF01, false), 0xFF);

        // 転送の途中で書いた値は、残りの bit 数だけずれる
        s.write_control(0x81, false, 0);
        s.advance(5 * 128);
        s.write_data(0x00);
        assert_eq!(s.read(0xFF01, false), 0x00);
        s.advance(3 * 128);
        assert_eq!(s.read(0xFF01, false), 0b0000_0111);
        // 終わった後はそのまま読める
        s.write_data(0x12);
        assert_eq!(s.read(0xFF01, false), 0x12);
    }

    /// 転送は 64 M-cycle (高速モードは 2) ごとのエッジ 16 回で終わる。DIV への書き込みは、
    /// 間隔の後半ならエッジを 1 つ早め、どちらでも間隔を数え直させる。
    #[test]
    fn div_reset_moves_the_clock_edges() {
        for (sc, interval) in [(0x81, 64), (0x83, 2)] {
            for edges in 0..16 {
                for offset in 0..interval {
                    let mut s = Serial::new();
                    s.write_control(sc, true, 0);
                    let counter = edges * interval + offset;
                    s.advance(counter);
                    s.on_div_reset(counter);
                    let left = 16 - edges - (offset >= interval / 2) as u32;
                    assert_eq!(s.cycles_to_next_event(), (left * interval).max(1), "{sc:#x} {edges} {offset}");
                }
            }
            let mut idle = Serial::new();
            idle.on_div_reset(interval / 2);
            assert_eq!(idle.cycles_to_next_event(), u32::MAX);
        }
    }
}
