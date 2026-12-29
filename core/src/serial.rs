/// 転送していないときの残りサイクル数。
const IDLE: u32 = u32::MAX;

/// シリアルポート (0xFF01–0xFF02)。通信相手がいない（ケーブル未接続）ものとして動く。
///
/// 自分がクロックを出す転送は時間どおりに完了し、受信データは 0xFF になる。相手のクロックを待つ転送は
/// 完了しない。転送中の SB は 1 bit ずつシフトするが、途中の値を使うソフトは想定せず再現しない。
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

    /// 次のシリアル割り込みまでの M-cycle 数。転送中でなければ `u32::MAX`。
    #[inline(always)]
    pub fn cycles_to_irq(&self) -> u32 {
        self.remaining
    }

    /// `n` M-cycle まとめて進める。転送が完了したら true を返す。
    #[inline(always)]
    pub fn advance(&mut self, n: u32) -> bool {
        if self.remaining == IDLE {
            return false;
        }
        if n < self.remaining {
            self.remaining -= n;
            return false;
        }
        self.remaining = IDLE;
        self.data = 0xFF;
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

    /// SC への書き込み。`counter` は転送クロックの元になるシステムカウンタ (M-cycle)。
    pub fn write_control(&mut self, val: u8, cgb_mode: bool, counter: u32) {
        self.control = val & if cgb_mode { 0x83 } else { 0x81 };
        self.remaining = if self.control & 0x81 == 0x81 {
            // 8192 Hz、CGB の高速モードは 262144 Hz。周期の半分ごとに刻まれる
            // システムカウンタのエッジに合わせて始まる
            let period = if self.control & 0x02 != 0 { 4 } else { 128 };
            period * 8 - counter % (period / 2)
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
            assert_eq!(s.cycles_to_irq(), cycles);
            assert!(!s.advance(cycles - 1));
            assert_ne!(s.read(0xFF02, cgb) & 0x80, 0);
            assert!(s.advance(1));
            assert_eq!(s.read(0xFF01, cgb), 0xFF);
            assert_eq!(s.read(0xFF02, cgb) & 0x80, 0);
        }
    }

    #[test]
    fn external_clock_transfer_never_completes() {
        let mut s = Serial::new();
        s.write_control(0x80, true, 0);
        assert!(!s.advance(1 << 24));
        assert_eq!(s.read(0xFF02, true), 0xFC);
    }
}
