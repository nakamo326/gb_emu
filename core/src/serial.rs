/// 転送していないときの残りサイクル数。
const IDLE: u32 = u32::MAX;
/// 1 バイトの転送にかかる M-cycle 数。8192 Hz で 8 bit と、CGB の高速モードの 262144 Hz で 8 bit
const TRANSFER_CYCLES: u32 = 1024;
const FAST_TRANSFER_CYCLES: u32 = 32;

/// シリアルポート (0xFF01–0xFF02)。通信相手がいない（ケーブル未接続）ものとして動く。
///
/// 自分がクロックを出す転送は時間どおりに完了し、受信データは 0xFF になる。相手のクロックを待つ転送は
/// 完了しない。転送中の SB は、終わるまで変わらないものとして扱う。
pub struct Serial {
    data: u8,
    control: u8,
    /// 転送完了までの残り CPU M-cycle 数
    remaining: u32,
}

impl Serial {
    pub fn new() -> Self {
        Self { data: 0, control: 0, remaining: IDLE }
    }

    /// 転送が完了するまでの M-cycle 数。転送していなければ `u32::MAX`。
    #[inline(always)]
    pub fn cycles_to_next_event(&self) -> u32 {
        self.remaining
    }

    /// `n` M-cycle まとめて進める。転送が完了し、割り込みが起きたら true を返す。
    #[inline(always)]
    pub fn advance(&mut self, n: u32) -> bool {
        if self.remaining == IDLE {
            return false;
        }
        if n < self.remaining {
            self.remaining -= n;
            return false;
        }
        self.data = 0xFF;
        self.remaining = IDLE;
        self.control &= !0x80;
        true
    }

    pub fn read(&self, addr: u16, cgb_mode: bool) -> u8 {
        match addr {
            0xFF01 => self.data,
            _ => self.control | if cgb_mode { 0x7C } else { 0x7E },
        }
    }

    pub fn write_data(&mut self, val: u8) {
        self.data = val;
    }

    /// SC への書き込み。
    pub fn write_control(&mut self, val: u8, cgb_mode: bool) {
        self.control = val & if cgb_mode { 0x83 } else { 0x81 };
        self.remaining = match self.control {
            0x81 => TRANSFER_CYCLES,
            0x83 => FAST_TRANSFER_CYCLES,
            _ => IDLE,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_clock_transfer_receives_ff_and_requests_irq() {
        for (sc, cgb, cycles) in [(0x81, false, 1024), (0x83, true, 32), (0x83, false, 1024)] {
            let mut s = Serial::new();
            s.write_data(0x12);
            s.write_control(sc, cgb);
            assert_eq!(s.cycles_to_next_event(), cycles);
            assert!(!s.advance(cycles - 1));
            assert_ne!(s.read(0xFF02, cgb) & 0x80, 0);
            assert!(s.advance(1));
            assert_eq!(s.read(0xFF01, cgb), 0xFF);
            assert_eq!(s.read(0xFF02, cgb) & 0x80, 0);
            assert_eq!(s.cycles_to_next_event(), u32::MAX);
        }
    }

    #[test]
    fn external_clock_transfer_never_completes() {
        let mut s = Serial::new();
        s.write_control(0x80, true);
        assert!(!s.advance(1 << 24));
        assert_eq!(s.read(0xFF02, true), 0xFC);
    }

    /// まとめて進めても、1 M-cycle ずつ進めたときと同じになること。
    #[test]
    fn bulk_advance_matches_single_cycles() {
        for chunk in 1..=7 {
            let (mut a, mut b) = (Serial::new(), Serial::new());
            for s in [&mut a, &mut b] {
                s.write_control(0x83, true);
            }
            for step in 0..40 {
                let irq = (0..chunk).fold(false, |irq, _| b.advance(1) | irq);
                assert_eq!(a.advance(chunk), irq, "chunk={chunk} step={step}");
                assert_eq!(a.cycles_to_next_event(), b.cycles_to_next_event());
            }
        }
    }
}
