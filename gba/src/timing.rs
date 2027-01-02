//! 領域ごとのアクセス時間。
//!
//! GBATEK の "GBA Memory Map"、"WAITCNT"、"GamePak Prefetch"、"ARM CPU Instruction Cycle Times" に従う。
//! 命令ごとに計算しないよう、WAITCNT が変わったときに表を作り直す。
//!
//! プリフェッチは、データのアクセス中と内部サイクルの間に次の命令を先読みできた分だけ、
//! その命令の取り込みを短くする。次の命令より先まで溜まった分は数えない。
//! PPU が VRAM などを読んでいる間の 1 サイクルの待ちも数えない。

/// データのアクセスの種類。バイトは半語と同じ時間になる
#[derive(Clone, Copy)]
pub enum Access {
    Load16 = 0x00,
    Load32 = 0x10,
    Store16 = 0x20,
    Store32 = 0x30,
}

/// 命令を実行している場所で決まる時間
#[derive(Clone, Copy, Default)]
pub struct Code {
    /// 続きの命令を 1 つ取り込む時間 (1S)
    pub fetch: u8,
    /// 分岐した先でパイプラインを満たし直す時間 (1N+1S)
    pub refill: u8,
    /// [`Timing::data`] の行。0x00: RAM など、0x40: ROM の Thumb、0x80: ROM の ARM
    pub class: u8,
}

pub struct Timing {
    /// 1 回目 (N) と続き (S) のアクセス時間。`[16bit, 32bit][領域]`
    nonseq: [[u8; 16]; 2],
    seq: [[u8; 16]; 2],
    /// `[ARM, Thumb][領域]`
    code: [[Code; 16]; 2],
    /// 1 回のロードかストアが、命令の 1S に足す時間。`Code::class | Access | 領域` で引く
    data: [u8; 256],
}

impl Timing {
    pub fn new(waitcnt: u16) -> Self {
        let mut t = Self {
            nonseq: [[1; 16]; 2],
            seq: [[1; 16]; 2],
            code: [[Code::default(); 16]; 2],
            data: [0; 256],
        };
        for table in [&mut t.nonseq, &mut t.seq] {
            // EWRAM は 2 ウェイトの 16bit バス。パレットと VRAM は 16bit バス
            table[0][2] = 3;
            table[1][2] = 6;
            table[1][5] = 2;
            table[1][6] = 2;
        }
        const FIRST: [u8; 4] = [4, 3, 2, 8];
        for (ws, second) in [2u8, 4, 8].into_iter().enumerate() {
            let bits = waitcnt >> (2 + ws * 3);
            let n = 1 + FIRST[bits as usize & 3];
            let s = 1 + if bits & 4 != 0 { 1 } else { second };
            for region in [8 + ws * 2, 9 + ws * 2] {
                t.nonseq[0][region] = n;
                t.nonseq[1][region] = n + s;
                t.seq[0][region] = s;
                t.seq[1][region] = s * 2;
            }
        }
        // SRAM は 8bit バスで、CPU は 1 バイトしか読み書きしない
        for region in [0xE, 0xF] {
            for width in 0..2 {
                t.nonseq[width][region] = 1 + FIRST[waitcnt as usize & 3];
                t.seq[width][region] = 1 + FIRST[waitcnt as usize & 3];
            }
        }

        let is_rom = |region: usize| (8..0xE).contains(&region);
        for thumb in 0..2 {
            for region in 0..16 {
                let (n, s) = (t.nonseq[1 - thumb][region], t.seq[1 - thumb][region]);
                let class = match (is_rom(region), thumb) {
                    (false, _) => 0x00,
                    (true, 1) => 0x40,
                    (true, _) => 0x80,
                };
                t.code[thumb][region] = Code { fetch: s, refill: n + s, class };
            }
        }

        let prefetch = waitcnt & 0x4000 != 0;
        for (class, code_width) in [(0x00, None), (0x40, Some(0)), (0x80, Some(1))] {
            for access in [Access::Load16, Access::Load32, Access::Store16, Access::Store32] {
                for region in 0..16 {
                    let width = access as usize >> 4 & 1;
                    let internal = (access as usize & 0x20 == 0) as i32;
                    let busy = t.nonseq[width][region] as i32 + internal;
                    // 次の命令の取り込みが 1S からどれだけ変わるか。ROM はどのウェイト領域でも
                    // 近い設定で使われるので、WS0 で代表させる
                    let fetch = code_width.map_or(0, |w: usize| {
                        let (n, s) = (t.nonseq[w][8] as i32, t.seq[w][8] as i32);
                        if prefetch && !is_rom(region) { (s - busy).max(1) - s } else { n - s }
                    });
                    t.data[class | access as usize | region] = (busy + fetch) as u8;
                }
            }
        }
        t
    }

    #[inline(always)]
    pub fn code(&self, pc: u32, thumb: bool) -> Code {
        self.code[thumb as usize][(pc >> 24 & 0xF) as usize]
    }

    #[inline(always)]
    pub fn data(&self, class: u8, access: Access, addr: u32) -> u32 {
        self.data[(class | access as u8 | (addr >> 24) as u8 & 0xF) as usize] as u32
    }

    /// [`Timing::data`] の `class` の行と、続きの 32bit のアクセス時間の表。`cpu::fast` が直接引く
    #[cfg(target_arch = "arm")]
    pub fn tables(&self, class: u8) -> (*const u8, *const u8) {
        (self.data[class as usize..].as_ptr(), self.seq[1].as_ptr())
    }

    /// 32bit を `n` 個まとめて転送する LDM/STM の、[`Timing::data`] に当たる時間
    #[inline(always)]
    pub fn multiple(&self, class: u8, access: Access, addr: u32, n: u32) -> u32 {
        self.data(class, access, addr) + (n - 1) * self.sequential(4, addr)
    }

    /// `unit` バイトの 1 回目のアクセス時間
    pub fn first(&self, unit: u32, addr: u32) -> u32 {
        self.nonseq[unit as usize >> 2 & 1][(addr >> 24 & 0xF) as usize] as u32
    }

    /// `unit` バイトの、続きの番地のアクセス時間
    #[inline(always)]
    pub fn sequential(&self, unit: u32, addr: u32) -> u32 {
        self.seq[unit as usize >> 2 & 1][(addr >> 24 & 0xF) as usize] as u32
    }

    /// `n` 単位の DMA の時間: 2N+2(n-1)S+xI
    pub fn dma(&self, unit: u32, src: u32, dst: u32, n: u32) -> u32 {
        let rom = |addr: u32| (0x8..0xE).contains(&(addr >> 24));
        let internal = if rom(src) && rom(dst) { 4 } else { 2 };
        self.first(unit, src)
            + self.first(unit, dst)
            + (n - 1) * (self.sequential(unit, src) + self.sequential(unit, dst))
            + internal
    }
}

#[cfg(test)]
mod tests {
    use super::{Access, Timing};

    /// 命令 1 つの時間。取り込みとデータを足す
    fn cost(t: &Timing, pc: u32, thumb: bool, access: Access, addr: u32) -> u32 {
        let code = t.code(pc, thumb);
        code.fetch as u32 + t.data(code.class, access, addr)
    }

    #[test]
    fn default_waits_match_gbatek_memory_map() {
        let t = Timing::new(0);
        // "GamePak ROM 16bit 5/5/8"。続きは 1+2
        assert_eq!((t.first(2, 0x0800_0000), t.first(4, 0x0800_0000)), (5, 8));
        assert_eq!((t.sequential(2, 0x0800_0000), t.sequential(4, 0x0800_0000)), (3, 6));
        assert_eq!((t.first(2, 0x0200_0000), t.first(4, 0x0200_0000)), (3, 6));
        assert_eq!((t.first(2, 0x0600_0000), t.first(4, 0x0600_0000)), (1, 2));
        assert_eq!(t.first(2, 0x0E00_0000), 5);
    }

    #[test]
    fn load_is_1s_1n_1i_and_store_is_2n() {
        let t = Timing::new(0);
        assert_eq!(cost(&t, 0x0300_0000, false, Access::Load32, 0x0300_0000), 3);
        assert_eq!(cost(&t, 0x0300_0000, false, Access::Store32, 0x0300_0000), 2);
        // プリフェッチなしの ROM では、次の命令の取り込みが 1N になる
        assert_eq!(cost(&t, 0x0800_0000, true, Access::Load32, 0x0300_0000), 5 + 1 + 1);
        assert_eq!(cost(&t, 0x0800_0000, true, Access::Store32, 0x0300_0000), 5 + 1);
    }

    #[test]
    fn prefetch_shortens_next_fetch() {
        // 市販ゲームの標準の設定 (3,1、プリフェッチあり)
        let t = Timing::new(0x4317);
        assert_eq!(t.code(0x0800_0000, true).fetch, 2);
        assert_eq!(cost(&t, 0x0800_0000, true, Access::Load32, 0x0300_0000), 1 + 1 + 1);
        assert_eq!(cost(&t, 0x0800_0000, true, Access::Load32, 0x0800_0000), 4 + 6 + 1);
    }

    #[test]
    fn dma_time() {
        let t = Timing::new(0x4317);
        // EWRAM → VRAM、32bit を 4 個: 6*4 + 2*4 + 2
        assert_eq!(t.dma(4, 0x0200_0000, 0x0600_0000, 4), 34);
        // ROM → IWRAM、16bit を 3 個: 4+2*2 + 3 + 2
        assert_eq!(t.dma(2, 0x0800_0000, 0x0300_0000, 3), 13);
    }
}
