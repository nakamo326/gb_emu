//! DMA 4 チャンネル。レジスタ管理とトリガー判定のみを持ち、
//! 実際の転送はバス全体へアクセスできる [`crate::bus::Bus::dma_service`] が行う。
//! DMA3 の映像キャプチャ（タイミング 3）は起動しない。

#[derive(Default, Clone, Copy)]
pub struct Channel {
    pub sad: u32,
    pub dad: u32,
    /// CNT_L（転送カウントのリロード値）
    pub count: u16,
    /// CNT_H（制御）
    pub cnt: u16,
    // 有効化時にラッチされる内部状態
    pub src: u32,
    pub dst: u32,
    pub remaining: u32,
    pub pending: bool,
}

impl Channel {
    /// Direct Sound の FIFO への転送か。語数と幅の設定によらず、4 ワードを同じ番地へ送る
    pub(crate) fn is_fifo(&self, idx: usize) -> bool {
        matches!(idx, 1 | 2) && self.cnt >> 12 & 3 == 3
    }
}

pub struct Dma {
    pub ch: [Channel; 4],
    /// pending 状態のチャンネルビットマスク（bit0..3 = ch0..3）。通常時の空走査を O(1) 化する
    pub pending_mask: u8,
}

impl Dma {
    pub fn new() -> Self {
        Self { ch: [Channel::default(); 4], pending_mask: 0 }
    }

    /// カウント 0 は最大値扱い（ch0-2: 0x4000, ch3: 0x10000）
    pub fn count_of(idx: usize, count: u16) -> u32 {
        let max = if idx == 3 { 0x1_0000 } else { 0x4000 };
        let masked = count as u32 & (max - 1);
        if masked == 0 { max } else { masked }
    }

    /// 指定タイミング (1:vblank, 2:hblank) の有効チャンネルを起動する。
    #[inline]
    pub fn trigger(&mut self, timing: u16) {
        for (idx, ch) in self.ch.iter_mut().enumerate() {
            if ch.cnt & 0x8000 != 0 && (ch.cnt >> 12) & 3 == timing {
                ch.pending = true;
                self.pending_mask |= 1 << idx;
            }
        }
    }

    /// `fifo` (0: A、1: B) を宛先にした Direct Sound 用の DMA1/2 を起動する。
    pub fn trigger_fifo(&mut self, fifo: usize) {
        for idx in 1..=2 {
            let ch = &mut self.ch[idx];
            if ch.is_fifo(idx) && ch.cnt & 0x8000 != 0 && ch.dst == 0x0400_00A0 + fifo as u32 * 4 {
                ch.pending = true;
                self.pending_mask |= 1 << idx;
            }
        }
    }

    /// 優先度順（ch0 が最優先）で pending のチャンネル番号を返す。
    #[inline(always)]
    pub fn next_pending(&self) -> Option<usize> {
        if self.pending_mask == 0 {
            None
        } else {
            Some(self.pending_mask.trailing_zeros() as usize)
        }
    }

    #[inline(always)]
    pub fn clear_pending(&mut self, idx: usize) {
        self.ch[idx].pending = false;
        self.pending_mask &= !(1 << idx);
    }

    pub fn read_io(&self, off: usize) -> u16 {
        let idx = (off - 0xB0) / 12;
        // CNT_H のみ読み出し可。SAD/DAD/CNT_L は書き込み専用
        if (off - 0xB0) % 12 == 10 { self.ch[idx].cnt } else { 0 }
    }

    pub fn write_io(&mut self, off: usize, val: u16, mask: u16) {
        let idx = (off - 0xB0) / 12;
        let ch = &mut self.ch[idx];
        let merge = |cur: u16| cur & !mask | val & mask;
        match (off - 0xB0) % 12 {
            0 => ch.sad = ch.sad & !(mask as u32) | (val & mask) as u32,
            2 => ch.sad = ch.sad & !((mask as u32) << 16) | ((val & mask) as u32) << 16,
            4 => ch.dad = ch.dad & !(mask as u32) | (val & mask) as u32,
            6 => ch.dad = ch.dad & !((mask as u32) << 16) | ((val & mask) as u32) << 16,
            8 => ch.count = merge(ch.count),
            10 => {
                let old = ch.cnt;
                ch.cnt = merge(ch.cnt);
                // 有効化の立ち上がりで内部状態をラッチ
                if old & 0x8000 == 0 && ch.cnt & 0x8000 != 0 {
                    ch.src = ch.sad & 0x0FFF_FFFF;
                    ch.dst = ch.dad & 0x0FFF_FFFF;
                    ch.remaining = Self::count_of(idx, ch.count);
                    if (ch.cnt >> 12) & 3 == 0 {
                        ch.pending = true;
                        self.pending_mask |= 1 << idx;
                    }
                }
                if ch.cnt & 0x8000 == 0 {
                    ch.pending = false;
                    self.pending_mask &= !(1 << idx);
                }
            }
            _ => {}
        }
    }
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use crate::gba::Gba;
    use crate::test_util::{IWRAM, setup, step_gba};

    const EWRAM: u32 = 0x0200_0000;

    #[test]
    fn dma_immediate_transfer() {
        let mut gba = setup(&[0xE1A0_0000]); // NOP
        for i in 0..4u32 {
            gba.bus.write32(IWRAM + 0x700 + i * 4, 0x1111_0000 + i);
        }
        // DMA3: src=IWRAM+0x700, dst=IWRAM+0x800, 4 ワード, 32bit, 即時
        gba.bus.write32(0x0400_00D4, IWRAM + 0x700);
        gba.bus.write32(0x0400_00D8, IWRAM + 0x800);
        gba.bus.write16(0x0400_00DC, 4);
        gba.bus.write16(0x0400_00DE, 0x8400);
        step_gba(&mut gba);
        for i in 0..4u32 {
            assert_eq!(gba.bus.read32(IWRAM + 0x800 + i * 4), 0x1111_0000 + i);
        }
    }

    #[test]
    fn dma_modes_inc_dec_fixed_and_bulk() {
        let rom: Vec<u8> = (0..0x400u32).map(|i| (i & 0xFF) as u8).collect();
        let mut gba = Gba::new(rom, None);

        // DMA3: ROM -> VRAM 32bit inc (64 words = 256 bytes)
        gba.bus.write32(0x0400_00D4, 0x0800_0020);
        gba.bus.write32(0x0400_00D8, 0x0600_0100);
        gba.bus.write16(0x0400_00DC, 64);
        gba.bus.write16(0x0400_00DE, 0x8400);
        gba.bus.dma_service();
        for i in 0..64u32 {
            assert_eq!(
                gba.bus.read32(0x0600_0100 + i * 4),
                gba.bus.read32(0x0800_0020 + i * 4)
            );
        }

        // DMA3: IWRAM -> EWRAM 16bit fixed src (fill 16 halfwords)
        gba.bus.write16(IWRAM + 0x10, 0x5AA5);
        gba.bus.write32(0x0400_00D4, IWRAM + 0x10);
        gba.bus.write32(0x0400_00D8, EWRAM + 0x200);
        gba.bus.write16(0x0400_00DC, 16);
        gba.bus.write16(0x0400_00DE, 0x8100); // src=fixed(2<<7=0x100), 16bit, immediate
        gba.bus.dma_service();
        for i in 0..16u32 {
            assert_eq!(gba.bus.read16(EWRAM + 0x200 + i * 2), 0x5AA5);
        }

        // DMA3: decrementing src & dst (4 words)
        for i in 0..4u32 {
            gba.bus.write32(IWRAM + 0x100 + i * 4, 0xA000_0000 + i);
        }
        gba.bus.write32(0x0400_00D4, IWRAM + 0x10C);
        gba.bus.write32(0x0400_00D8, IWRAM + 0x20C);
        gba.bus.write16(0x0400_00DC, 4);
        gba.bus.write16(0x0400_00DE, 0x84A0); // dst=dec(1<<5), src=dec(1<<7), 32bit
        gba.bus.dma_service();
        for i in 0..4u32 {
            assert_eq!(gba.bus.read32(IWRAM + 0x200 + i * 4), 0xA000_0000 + i);
        }
    }
}
