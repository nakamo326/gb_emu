use core::cell::Cell;
use core::ops::Range;

/// 転送するバイト数。1 M-cycle に 1 バイト進む。
const LEN: u8 = 160;
/// 0xFF46 へ書いてから、最初のバイトを転送するまでの遅れ。
const START_DELAY: u8 = 2;

/// OAM DMA (0xFF46) の時間経過。転送中は CPU から OAM を読み書きできない。
///
/// 実際に読み書きし、CPU のアクセスとの競合を調べるのは [`crate::mmu::Mmu`]。
pub struct OamDma {
    /// 転送中か、転送が始まるのを待っているか。毎命令調べるので、ほかのフィールドから求めずに持っておく
    busy: bool,
    /// これから転送するバイトの位置。転送していなければ [`LEN`]
    position: u8,
    /// 転送を始めるまでの残り M-cycle 数。待っていなければ 0。前の転送はその間も続く
    start_delay: u8,
    /// 最後に指定された転送元の上位バイト。転送中に変えると、続きのバイトから反映される
    page: u8,
    /// CPU のアクセスと競合したために、この M-cycle で転送元の代わりに OAM へ書かれる値。
    /// 読み出し (`&self`) でも起こるので `Cell` にする
    replaced: Cell<Option<u8>>,
}

impl OamDma {
    pub fn new() -> Self {
        Self {
            busy: false,
            position: LEN,
            start_delay: 0,
            page: 0xFF,
            replaced: Cell::new(None),
        }
    }

    pub fn page(&self) -> u8 {
        self.page
    }

    /// この M-cycle にバスを使って転送するか。
    #[inline(always)]
    pub fn is_transferring(&self) -> bool {
        self.position < LEN
    }

    #[inline(always)]
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// この M-cycle に転送するバイトのアドレス。
    pub fn source(&self) -> u16 {
        u16::from_be_bytes([self.page, self.position])
    }

    pub fn start(&mut self, page: u8) {
        self.busy = true;
        self.page = page;
        self.start_delay = START_DELAY;
    }

    /// この M-cycle に OAM へ書かれる値を `val` に変える。
    pub fn replace_byte(&self, val: u8) {
        self.replaced.set(Some(val));
    }

    pub fn take_replaced(&mut self) -> Option<u8> {
        self.replaced.take()
    }

    /// 次に状態が変わるまでの M-cycle 数。変わる予定がなければ `u32::MAX`。
    #[inline(always)]
    pub fn cycles_to_next_event(&self) -> u32 {
        if self.is_busy() { self.busy_cycles_to_next_event() } else { u32::MAX }
    }

    #[inline(never)]
    fn busy_cycles_to_next_event(&self) -> u32 {
        [LEN - self.position, self.start_delay]
            .into_iter()
            .filter(|&cycles| cycles != 0)
            .min()
            .map_or(u32::MAX, u32::from)
    }

    /// 最大 `n` M-cycle を、次に状態が変わるところまで進める。進めた M-cycle 数と、その間に転送する位置を返す。
    pub fn advance(&mut self, n: u32) -> (u32, Range<u8>) {
        let next_event = self.cycles_to_next_event();
        if next_event == u32::MAX {
            return (n, 0..0);
        }
        let n = n.min(next_event);
        let cycles = n as u8;
        let start = self.position;
        if self.is_transferring() {
            self.position += cycles;
        }
        let transferred = start..self.position;
        if self.start_delay != 0 {
            self.start_delay -= cycles;
            if self.start_delay == 0 {
                self.position = 0;
            }
        }
        self.busy = self.is_transferring() || self.start_delay != 0;
        (n, transferred)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 M-cycle ずつ進め、転送した (M-cycle, 位置) を返す。
    fn transferred(dma: &mut OamDma, cycles: usize) -> Vec<(usize, u8)> {
        (0..cycles).flat_map(|cycle| dma.advance(1).1.map(move |position| (cycle, position))).collect()
    }

    #[test]
    fn transfers_160_bytes_after_the_start_delay() {
        let mut dma = OamDma::new();
        dma.start(0xC0);
        assert_eq!(transferred(&mut dma, 400), (0..160).map(|i| (i as usize + 2, i)).collect::<Vec<_>>());
        assert!(!dma.is_busy());
    }

    #[test]
    fn restarting_continues_the_previous_transfer_until_the_new_one_starts() {
        let mut dma = OamDma::new();
        dma.start(0xC0);
        transferred(&mut dma, 102);
        dma.start(0xC1);
        assert_eq!(dma.source(), 0xC164);
        assert_eq!(transferred(&mut dma, 4), [(0, 100), (1, 101), (2, 0), (3, 1)]);
    }

    /// まとめて進めても、1 M-cycle ずつ進めたときと同じになること。
    #[test]
    fn bulk_advance_matches_single_cycles() {
        for step in [1, 3, 50, 400] {
            let mut dma = OamDma::new();
            dma.start(0xC0);
            let mut positions = vec![];
            let mut cycles = 400;
            while cycles > 0 {
                let (n, range) = dma.advance(cycles.min(step));
                positions.extend(range);
                cycles -= n;
            }
            assert_eq!(positions, (0..160).collect::<Vec<_>>());
        }
    }
}
