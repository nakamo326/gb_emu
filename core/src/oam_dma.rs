/// 転送にかかる M-cycle 数。1 M-cycle に 1 バイト進む。
const TRANSFER: u8 = 160;
/// 0xFF46 へ書いてから、最初のバイトを転送するまでの遅れ。
const START_DELAY: u8 = 2;

/// OAM DMA (0xFF46) の時間経過。転送中は CPU から OAM を読み書きできない。
///
/// 内容のコピーは、最初のバイトを転送する時点で [`crate::mmu::Mmu`] がまとめて行う。実機は 1 バイトずつ転送し、転送元と
/// 同じバスへの CPU アクセスとも競合するが、ソフトは HRAM で完了を待つため、どちらも再現しない。
pub struct OamDma {
    /// 最後に指定された転送元の上位バイト
    page: u8,
    /// 転送完了までの残り CPU M-cycle 数。転送していなければ 0
    remaining: u8,
    /// 転送中に再開すると、新しい転送が始まるまで前の転送が続くため、`remaining` からは決まらない
    blocks_oam: bool,
}

impl OamDma {
    pub fn new() -> Self {
        Self { page: 0xFF, remaining: 0, blocks_oam: false }
    }

    pub fn page(&self) -> u8 {
        self.page
    }

    pub fn blocks_oam(&self) -> bool {
        self.blocks_oam
    }

    pub fn start(&mut self, page: u8) {
        self.page = page;
        self.remaining = START_DELAY + TRANSFER;
    }

    /// 0xFF46 への書き込みから、転送が始まるまでの間か。
    pub fn is_starting(&self) -> bool {
        self.remaining > TRANSFER
    }

    /// 次に `blocks_oam` が変わりうるまでの M-cycle 数。転送していなければ `u32::MAX`。
    #[inline(always)]
    pub fn cycles_to_next_event(&self) -> u32 {
        match self.remaining {
            0 => u32::MAX,
            r if r > TRANSFER => (r - TRANSFER) as u32,
            r => r as u32,
        }
    }

    /// `n` M-cycle まとめて進める。転送が始まったら true を返す。
    #[inline(always)]
    pub fn advance(&mut self, n: u32) -> bool {
        self.remaining != 0 && self.advance_transfer(n)
    }

    #[inline(never)]
    fn advance_transfer(&mut self, n: u32) -> bool {
        let was_starting = self.is_starting();
        self.remaining = (self.remaining as u32).saturating_sub(n) as u8;
        if self.is_starting() {
            return false;
        }
        self.blocks_oam = self.remaining != 0;
        was_starting
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 開始から 1 M-cycle ずつ進めたとき、OAM が塞がっている区間 (先頭, 末尾)。
    fn blocked_range(dma: &mut OamDma) -> (usize, usize) {
        let blocked: Vec<usize> = (0..400)
            .filter(|_| {
                let blocked = dma.blocks_oam();
                dma.advance(1);
                blocked
            })
            .collect();
        (blocked[0], blocked[blocked.len() - 1])
    }

    #[test]
    fn oam_is_blocked_for_160_cycles_after_the_start_delay() {
        let mut dma = OamDma::new();
        dma.start(0xC0);
        assert_eq!(blocked_range(&mut dma), (2, 161));
    }

    #[test]
    fn restarting_keeps_oam_blocked_by_the_previous_transfer() {
        let mut dma = OamDma::new();
        dma.start(0xC0);
        dma.advance(100);
        dma.start(0xC1);
        assert_eq!(blocked_range(&mut dma), (0, 161));
    }

    #[test]
    fn events_fall_exactly_on_the_changes() {
        let mut dma = OamDma::new();
        assert_eq!(dma.cycles_to_next_event(), u32::MAX);
        dma.start(0xC0);
        for (cycles, starts) in [(2, true), (160, false)] {
            assert_eq!(dma.cycles_to_next_event(), cycles);
            assert!(!dma.advance(cycles - 1));
            assert_ne!(dma.blocks_oam(), starts);
            assert_eq!(dma.advance(1), starts);
            assert_eq!(dma.blocks_oam(), starts);
        }
    }
}
