//! PPU。スキャンライン単位で 240x160 の RGB555 フレームバッファへ描画する。
//!
//! 1 ライン = 1232 サイクル（可視 1006 + HBlank 226）、228 ライン（可視 160 + VBlank 68）。
//! HBlank 開始時に現在ラインを一括描画するスキャンライン方式。
//! 未実装: HBlank Interval Free、サイクル単位のフェッチタイミング。

#[cfg(feature = "alloc")]
use alloc::boxed::Box;
#[cfg(feature = "alloc")]
use alloc::vec;
use crate::render::{RenderView, Scratch, index_objs};
use core::ops::{Deref, DerefMut};

pub const WIDTH: usize = 240;
pub const HEIGHT: usize = 160;
pub const VRAM_SIZE: usize = 0x1_8000;
pub const PALETTE_SIZE: usize = 0x400;
pub const OAM_SIZE: usize = 0x400;

#[cfg(feature = "alloc")]
type RamBuf<const N: usize> = Box<[u8; N]>;
#[cfg(not(feature = "alloc"))]
type RamBuf<const N: usize> = &'static mut [u8; N];

#[cfg(all(feature = "alloc", not(feature = "scanline-only")))]
type FbBuf = Box<[u16]>;
#[cfg(all(not(feature = "alloc"), not(feature = "scanline-only")))]
type FbBuf = &'static mut [u16; WIDTH * HEIGHT];

const CYCLES_PER_LINE: u32 = 1232;
/// GBATEK: H-Blank フラグはサイクル 1006 で立つ
const HBLANK_START: u32 = 1006;
const TOTAL_LINES: u16 = 228;

/// PPU の出力ピクセル形式へ変換する。
/// デフォルトは GBA ネイティブ RGB555、`rgb565-output` 有効時は LCD (ST7789 等) 向けの RGB565 を直接生成する。
#[inline(always)]
pub const fn encode_color(rgb555: u16) -> u16 {
    #[cfg(feature = "rgb565-output")]
    {
        let r = rgb555 << 11;
        let g = ((rgb555 & 0x03E0) << 1) | ((rgb555 >> 4) & 0x0020);
        let b = (rgb555 >> 10) & 0x001F;
        r | g | b
    }
    #[cfg(not(feature = "rgb565-output"))]
    {
        rgb555
    }
}

/// PPU が 1 スキャンライン (240px) を描画完了するたびに呼び出される出力シンク。
/// 組込み環境（Teensy 4.1 等）では 76.8KB フレームバッファを省略し、ライン単位で直接 LCD/DMA へ送出できる。
pub trait ScanlineSink {
    fn on_scanline(&mut self, y: usize, line: &[u16; WIDTH]);

    /// true の間は描画を省き、`on_scanline` も呼ばない。ゲームから見える状態は変わらない。
    fn skips_rendering(&self) -> bool {
        false
    }
}

/// [`Ppu::step`] の結果。呼び出し側（Gba）が IF・DMA へ配線する。
#[derive(Default)]
pub struct PpuEvents {
    /// IF に立てるビット (bit0:vblank, bit1:hblank, bit2:vcount)
    pub irq: u16,
    /// 可視ラインの HBlank 開始（HBlank DMA のトリガー）
    pub hblank_dma: bool,
    /// VBlank 開始（VBlank DMA のトリガー）
    pub vblank_dma: bool,
    /// フレーム完成（VBlank 突入時）
    pub frame_done: bool,
}

/// OAM。可変で借りるたびに、書き換わったものとして扱う
pub struct Oam {
    data: RamBuf<OAM_SIZE>,
    stale: bool,
}

impl Deref for Oam {
    type Target = [u8; OAM_SIZE];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.data
    }
}

impl DerefMut for Oam {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.stale = true;
        &mut self.data
    }
}

pub struct Ppu {
    pub vram: RamBuf<VRAM_SIZE>,
    pub palette: RamBuf<PALETTE_SIZE>,
    /// 出力形式 ([`encode_color`]) に変換したパレット。描画のたびに変換しないで済ませる
    pal: [u16; 512],
    pub oam: Oam,
    /// 各ラインにかかる OBJ のビットマスク。1 ラインごとに OAM をすべて調べないで済ませる
    obj_lines: [[u32; 4]; HEIGHT],
    scratch: Scratch,
    /// `ScanlineSink` に渡す行
    line: [u16; WIDTH],
    #[cfg(not(feature = "scanline-only"))]
    pub framebuffer: FbBuf,

    dispcnt: u16,
    dispstat: u16,
    vcount: u16,
    bgcnt: [u16; 4],
    bghofs: [u16; 4],
    bgvofs: [u16; 4],
    // アフィン BG (BG2/BG3) パラメータ。添字 0=BG2, 1=BG3
    bgpa: [i16; 2],
    bgpb: [i16; 2],
    bgpc: [i16; 2],
    bgpd: [i16; 2],
    bgx: [i32; 2],
    bgy: [i32; 2],
    // ライン毎に PB/PD で進む内部リファレンス（フレーム先頭で BGX/BGY から再ロード）
    bgx_int: [i32; 2],
    bgy_int: [i32; 2],
    win0h: u16,
    win1h: u16,
    win0v: u16,
    win1v: u16,
    winin: u16,
    winout: u16,
    mosaic: u16,
    bldcnt: u16,
    bldalpha: u16,
    bldy: u16,

    line_cycles: u32,
    in_hblank: bool,
    /// WIN0V/WIN1V の実機準拠ライン開始ラッチ（VBlank 含む毎ラインで y1 一致=true / y2 一致=false）
    win0_in_v: bool,
    win1_in_v: bool,
    win_v_init: bool,
}

/// `$ppu` の `$ly` 行目を描く [`RenderView`] を作る。`framebuffer` を同時に可変で借りられるよう、
/// メソッドにせずフィールドごとに借りる。
macro_rules! render_view {
    ($ppu:ident, $ly:expr) => {
        RenderView {
            vram: &$ppu.vram,
            oam: &$ppu.oam.data,
            objs: $ppu.obj_lines[$ly],
            pal: &$ppu.pal,
            dispcnt: $ppu.dispcnt,
            bgcnt: $ppu.bgcnt,
            bghofs: $ppu.bghofs,
            bgvofs: $ppu.bgvofs,
            bgpa: $ppu.bgpa,
            bgpb: $ppu.bgpb,
            bgpc: $ppu.bgpc,
            bgpd: $ppu.bgpd,
            bgx_int: $ppu.bgx_int,
            bgy_int: $ppu.bgy_int,
            win0h: $ppu.win0h,
            win1h: $ppu.win1h,
            win0_in_v: $ppu.win0_in_v,
            win1_in_v: $ppu.win1_in_v,
            winin: $ppu.winin,
            winout: $ppu.winout,
            mosaic: $ppu.mosaic,
            bldcnt: $ppu.bldcnt,
            bldalpha: $ppu.bldalpha,
            bldy: $ppu.bldy,
        }
    };
}

impl Ppu {
    #[cfg(feature = "alloc")]
    pub fn new() -> Self {
        Self::from_buffers(
            vec![0; VRAM_SIZE].into_boxed_slice().try_into().unwrap(),
            vec![0; PALETTE_SIZE].into_boxed_slice().try_into().unwrap(),
            vec![0; OAM_SIZE].into_boxed_slice().try_into().unwrap(),
            #[cfg(not(feature = "scanline-only"))]
            vec![0; WIDTH * HEIGHT].into_boxed_slice(),
        )
    }

    /// ヒープ割当なしで外部配置バッファ（DTCM 推奨）から PPU を初期化する。
    #[cfg(not(feature = "alloc"))]
    pub fn new_static(
        vram: &'static mut [u8; VRAM_SIZE],
        palette: &'static mut [u8; PALETTE_SIZE],
        oam: &'static mut [u8; OAM_SIZE],
        #[cfg(not(feature = "scanline-only"))] framebuffer: &'static mut [u16; WIDTH * HEIGHT],
    ) -> Self {
        let mut ppu = Self::from_buffers(
            vram,
            palette,
            oam,
            #[cfg(not(feature = "scanline-only"))]
            framebuffer,
        );
        ppu.sync_palette_cache();
        ppu
    }

    fn from_buffers(
        vram: RamBuf<VRAM_SIZE>,
        palette: RamBuf<PALETTE_SIZE>,
        oam: RamBuf<OAM_SIZE>,
        #[cfg(not(feature = "scanline-only"))] framebuffer: FbBuf,
    ) -> Self {
        Self {
            vram,
            palette,
            pal: [0; 512],
            oam: Oam { data: oam, stale: true },
            obj_lines: [[0; 4]; HEIGHT],
            scratch: Scratch::new(),
            line: [0; WIDTH],
            #[cfg(not(feature = "scanline-only"))]
            framebuffer,
            dispcnt: 0x80, // 起動直後は forced blank
            dispstat: 0,
            vcount: 0,
            bgcnt: [0; 4],
            bghofs: [0; 4],
            bgvofs: [0; 4],
            bgpa: [0x100; 2],
            bgpb: [0; 2],
            bgpc: [0; 2],
            bgpd: [0x100; 2],
            bgx: [0; 2],
            bgy: [0; 2],
            bgx_int: [0; 2],
            bgy_int: [0; 2],
            win0h: 0,
            win1h: 0,
            win0v: 0,
            win1v: 0,
            winin: 0,
            winout: 0,
            mosaic: 0,
            bldcnt: 0,
            bldalpha: 0,
            bldy: 0,
            line_cycles: 0,
            in_hblank: false,
            win0_in_v: false,
            win1_in_v: false,
            win_v_init: false,
        }
    }

    /// パレット RAM へ半語 (16bit) を書き込み、ミラーキャッシュを同期する。
    #[inline(always)]
    pub fn write_palette16(&mut self, off: usize, val: u16) {
        let a = off & 0x3FE;
        let b = val.to_le_bytes();
        self.palette[a] = b[0];
        self.palette[a + 1] = b[1];
        self.pal[a >> 1] = encode_color(val & 0x7FFF);
    }

    /// パレット RAM へワード (32bit) を書き込み、ミラーキャッシュを同期する。
    #[inline(always)]
    pub fn write_palette32(&mut self, off: usize, val: u32) {
        let a = off & 0x3FC;
        let b = val.to_le_bytes();
        self.palette[a] = b[0];
        self.palette[a + 1] = b[1];
        self.palette[a + 2] = b[2];
        self.palette[a + 3] = b[3];
        let idx = a >> 1;
        self.pal[idx] = encode_color(val as u16 & 0x7FFF);
        self.pal[idx + 1] = encode_color((val >> 16) as u16 & 0x7FFF);
    }

    /// `self.palette` 生バイト列から `pal` を再構築する。
    pub fn sync_palette_cache(&mut self) {
        for (color, raw) in self.pal.iter_mut().zip(self.palette.chunks_exact(2)) {
            *color = encode_color(u16::from_le_bytes([raw[0], raw[1]]) & 0x7FFF);
        }
    }

    /// パレット RAM とミラーキャッシュを 0 クリアする（HLE RegisterRamReset 用）。
    pub fn clear_palette(&mut self) {
        self.palette.fill(0);
        self.pal.fill(0);
    }

    /// ビットマップモード（3-5）か。VRAM の OBJ 領域境界判定に使う
    pub fn bitmap_mode(&self) -> bool {
        self.dispcnt & 7 >= 3
    }

    /// 次の PPU イベント（HBlank 開始またはライン終端）までの残りサイクル数。
    /// この値未満であれば `Ppu::step` はイベントを起こさず `DISPSTAT`/`VCOUNT` も変化しない。
    #[inline(always)]
    pub fn cycles_to_next_event(&self) -> u32 {
        let target = if !self.in_hblank { HBLANK_START } else { CYCLES_PER_LINE };
        target.saturating_sub(self.line_cycles).max(1)
    }

    /// 内部フレームバッファへスキャンライン描画しつつ PPU を進める（デフォルト API）。
    #[cfg(not(feature = "scanline-only"))]
    pub fn step(&mut self, cycles: u32) -> PpuEvents {
        self.step_inner(cycles, |ppu, ly| ppu.render_scanline_to_fb(ly))
    }

    /// 内部フレームバッファを使わず、可視スキャンラインごとに `sink.on_scanline(y, line)` へ直接出力する。
    pub fn step_with_sink<S: ScanlineSink>(&mut self, cycles: u32, sink: &mut S) -> PpuEvents {
        self.step_inner(cycles, |ppu, ly| {
            if sink.skips_rendering() {
                return;
            }
            ppu.index_objs();
            render_view!(ppu, ly).render_scanline(ly, &mut ppu.scratch, &mut ppu.line);
            sink.on_scanline(ly, &ppu.line);
        })
    }

    #[inline]
    fn update_window_v(&mut self) {
        let y = self.vcount;
        if y == (self.win0v >> 8) {
            self.win0_in_v = true;
        }
        if y == (self.win0v & 0xFF) {
            self.win0_in_v = false;
        }
        if y == (self.win1v >> 8) {
            self.win1_in_v = true;
        }
        if y == (self.win1v & 0xFF) {
            self.win1_in_v = false;
        }
    }

    #[inline(always)]
    fn step_inner<F: FnOnce(&mut Self, usize)>(&mut self, cycles: u32, render: F) -> PpuEvents {
        let mut ev = PpuEvents::default();
        self.line_cycles += cycles;

        if !self.in_hblank && self.line_cycles >= HBLANK_START {
            self.in_hblank = true;
            if self.vcount < HEIGHT as u16 {
                if !self.win_v_init {
                    self.win_v_init = true;
                    self.update_window_v();
                }
                let ly = self.vcount as usize;
                render(self, ly);
                // アフィン内部リファレンスをライン毎に進める
                for i in 0..2 {
                    self.bgx_int[i] += self.bgpb[i] as i32;
                    self.bgy_int[i] += self.bgpd[i] as i32;
                }
                ev.hblank_dma = true;
            }
            if self.dispstat & 0x10 != 0 {
                ev.irq |= 0x02;
            }
        }

        if self.line_cycles >= CYCLES_PER_LINE {
            self.line_cycles -= CYCLES_PER_LINE;
            self.in_hblank = false;
            self.vcount += 1;
            if self.vcount == TOTAL_LINES {
                self.vcount = 0;
                // フレーム先頭でアフィン内部リファレンスを再ロード
                self.bgx_int = self.bgx;
                self.bgy_int = self.bgy;
            }
            self.win_v_init = true;
            self.update_window_v();
            if self.vcount == HEIGHT as u16 {
                ev.frame_done = true;
                ev.vblank_dma = true;
                if self.dispstat & 0x08 != 0 {
                    ev.irq |= 0x01;
                }
            }
            if self.vcount == self.dispstat >> 8 && self.dispstat & 0x20 != 0 {
                ev.irq |= 0x04;
            }
        }
        ev
    }

    pub fn read_io(&self, off: usize) -> u16 {
        match off {
            0x00 => self.dispcnt,
            0x04 => {
                let mut v = self.dispstat & 0xFFB8;
                // VBlank フラグはライン 160-226 で立つ（227 では立たない）
                if (HEIGHT as u16..TOTAL_LINES - 1).contains(&self.vcount) {
                    v |= 0x01;
                }
                if self.line_cycles >= HBLANK_START {
                    v |= 0x02;
                }
                if self.vcount == self.dispstat >> 8 {
                    v |= 0x04;
                }
                v
            }
            0x06 => self.vcount,
            0x08 | 0x0A | 0x0C | 0x0E => self.bgcnt[(off - 0x08) / 2],
            0x48 => self.winin,
            0x4A => self.winout,
            0x50 => self.bldcnt,
            0x52 => self.bldalpha,
            _ => 0,
        }
    }

    pub fn write_io(&mut self, off: usize, val: u16, mask: u16) {
        let merge = |cur: u16| cur & !mask | val & mask;
        match off {
            0x00 => self.dispcnt = merge(self.dispcnt),
            0x04 => self.dispstat = merge(self.dispstat) & 0xFFB8,
            0x08 | 0x0A | 0x0C | 0x0E => {
                let i = (off - 0x08) / 2;
                self.bgcnt[i] = merge(self.bgcnt[i]);
            }
            0x10 | 0x14 | 0x18 | 0x1C => {
                let i = (off - 0x10) / 4;
                self.bghofs[i] = merge(self.bghofs[i]) & 0x1FF;
            }
            0x12 | 0x16 | 0x1A | 0x1E => {
                let i = (off - 0x12) / 4;
                self.bgvofs[i] = merge(self.bgvofs[i]) & 0x1FF;
            }
            0x20 | 0x30 => self.bgpa[(off - 0x20) / 0x10] = merge_i16(self.bgpa[(off - 0x20) / 0x10], val, mask),
            0x22 | 0x32 => self.bgpb[(off - 0x22) / 0x10] = merge_i16(self.bgpb[(off - 0x22) / 0x10], val, mask),
            0x24 | 0x34 => self.bgpc[(off - 0x24) / 0x10] = merge_i16(self.bgpc[(off - 0x24) / 0x10], val, mask),
            0x26 | 0x36 => self.bgpd[(off - 0x26) / 0x10] = merge_i16(self.bgpd[(off - 0x26) / 0x10], val, mask),
            0x28 | 0x2A | 0x38 | 0x3A => {
                let i = if off >= 0x38 { 1 } else { 0 };
                let hi = off & 2 != 0;
                self.bgx[i] = merge_ref(self.bgx[i], val, mask, hi);
                self.bgx_int[i] = self.bgx[i];
            }
            0x2C | 0x2E | 0x3C | 0x3E => {
                let i = if off >= 0x3C { 1 } else { 0 };
                let hi = off & 2 != 0;
                self.bgy[i] = merge_ref(self.bgy[i], val, mask, hi);
                self.bgy_int[i] = self.bgy[i];
            }
            0x40 => self.win0h = merge(self.win0h),
            0x42 => self.win1h = merge(self.win1h),
            0x44 => self.win0v = merge(self.win0v),
            0x46 => self.win1v = merge(self.win1v),
            0x48 => self.winin = merge(self.winin) & 0x3F3F,
            0x4A => self.winout = merge(self.winout) & 0x3F3F,
            0x4C => self.mosaic = merge(self.mosaic),
            0x50 => self.bldcnt = merge(self.bldcnt) & 0x3FFF,
            0x52 => self.bldalpha = merge(self.bldalpha) & 0x1F1F,
            0x54 => self.bldy = merge(self.bldy) & 0x1F,
            _ => {}
        }
    }

    /// 内部フレームバッファの `ly` 行目へゼロコピー描画する。
    #[cfg(not(feature = "scanline-only"))]
    fn render_scanline_to_fb(&mut self, ly: usize) {
        self.index_objs();
        let fb_row: &mut [u16; WIDTH] =
            (&mut self.framebuffer[ly * WIDTH..ly * WIDTH + WIDTH]).try_into().unwrap();
        render_view!(self, ly).render_scanline(ly, &mut self.scratch, fb_row);
    }

    /// OAM が書き換わっていたら、各ラインにかかる OBJ を調べ直す。
    #[inline(always)]
    fn index_objs(&mut self) {
        if core::mem::take(&mut self.oam.stale) {
            index_objs(&self.oam.data, &mut self.obj_lines);
        }
    }
}

/// BG リファレンスレジスタ（28bit 符号付き固定小数点）の半語書き込みマージ
fn merge_ref(cur: i32, val: u16, mask: u16, hi: bool) -> i32 {
    let (val, mask) = if hi {
        ((val as u32) << 16, (mask as u32) << 16)
    } else {
        (val as u32, mask as u32)
    };
    let raw = (cur as u32) & !mask | val & mask;
    // 28bit を 32bit へ符号拡張
    ((raw << 4) as i32) >> 4
}

fn merge_i16(cur: i16, val: u16, mask: u16) -> i16 {
    (cur as u16 & !mask | val & mask) as i16
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use crate::ppu::encode_color;
    #[cfg(feature = "scanline-only")]
    use crate::test_util::CaptureSink;
    use crate::test_util::setup;

    #[test]
    fn encode_color_values() {
        #[cfg(not(feature = "rgb565-output"))]
        {
            assert_eq!(encode_color(0x0000), 0x0000);
            assert_eq!(encode_color(0x001F), 0x001F);
            assert_eq!(encode_color(0x03E0), 0x03E0);
            assert_eq!(encode_color(0x7C00), 0x7C00);
            assert_eq!(encode_color(0x7FFF), 0x7FFF);
        }
        #[cfg(feature = "rgb565-output")]
        {
            assert_eq!(encode_color(0x0000), 0x0000); // 黒
            assert_eq!(encode_color(0x001F), 0xF800); // 赤 (R=31)
            assert_eq!(encode_color(0x03E0), 0x07E0); // 緑 (G=31 -> 6bit 63)
            assert_eq!(encode_color(0x7C00), 0x001F); // 青 (B=31)
            assert_eq!(encode_color(0x7FFF), 0xFFFF); // 白
            // 中間色: R=16(10000), G=16(10000 -> 100001), B=8(01000)
            assert_eq!(encode_color(16 | (16 << 5) | (8 << 10)), (16 << 11) | (33 << 5) | 8);
        }
    }

    #[test]
    fn ppu_mode3_renders_pixel() {
        let mut gba = setup(&[0xEAFF_FFFE]); // B self (自己ループ)
        // モード 3 + BG2
        gba.bus.write16(0x0400_0000, 0x0403);
        // (x=10, y=5) に赤
        gba.bus.write16(0x0600_0000 + (5 * 240 + 10) * 2, 0x001F);
        #[cfg(not(feature = "scanline-only"))]
        {
            gba.run_frame();
            assert_eq!(gba.framebuffer()[5 * 240 + 10], encode_color(0x001F));
            assert_eq!(gba.framebuffer()[0], 0);
        }
        #[cfg(feature = "scanline-only")]
        {
            let mut sink = CaptureSink::new();
            gba.run_frame_with_sink(&mut sink);
            assert_eq!(sink.fb[5 * 240 + 10], encode_color(0x001F));
            assert_eq!(sink.fb[0], 0);
        }
    }
}

/// 機能ごとの画素。画面全体のハッシュは `reference_tests.rs` が見る。
#[cfg(all(test, feature = "alloc", not(feature = "scanline-only")))]
mod feature_tests {
    use crate::gba::Gba;
    use crate::ppu::WIDTH;

    const IO: u32 = 0x0400_0000;
    const VRAM: u32 = 0x0600_0000;
    const PALETTE: u32 = 0x0500_0000;
    const OAM: u32 = 0x0700_0000;

    /// 期待値を出力形式によらず RGB555 で書けるように戻す。
    fn to_rgb555(c: u16) -> u16 {
        if cfg!(feature = "rgb565-output") { c >> 11 | (c >> 6 & 31) << 5 | (c & 31) << 10 } else { c }
    }

    /// CPU は無限ループのまま、`setup` の設定で 1 フレーム描く。結果は RGB555。
    fn render(setup: impl FnOnce(&mut Gba)) -> Vec<u16> {
        let mut gba = Gba::new(0xEAFF_FFFEu32.to_le_bytes().to_vec(), None);
        gba.run_frame(); // 内部の参照点は VBlank の間に読み込まれる
        setup(&mut gba);
        gba.run_frame();
        gba.framebuffer().iter().map(|&c| to_rgb555(c)).collect()
    }

    fn px(fb: &[u16], x: usize, y: usize) -> u16 {
        fb[y * WIDTH + x]
    }

    #[test]
    fn mode5_scaled_to_full_width() {
        // 160x128 のページを横 1.5 倍、縦 1.25 倍に広げる
        let fb = render(|gba| {
            gba.bus.write16(IO, 0x0405);
            gba.bus.write16(IO + 0x20, 0x100 * 160 / 240);
            gba.bus.write16(IO + 0x26, 0x100 * 128 / 160);
            for y in 0..128 {
                for x in 0..160 {
                    gba.bus.write16(VRAM + (y * 160 + x) * 2, (y << 8 | x) as u16);
                }
            }
        });
        for (x, y) in [(0, 0), (120, 80), (239, 159)] {
            let (sx, sy) = (x * 0xAA >> 8, y * 0xCC >> 8);
            assert_eq!(px(&fb, x, y), (sy << 8 | sx) as u16, "({x}, {y})");
        }
    }

    #[test]
    fn mode4_scrolled_by_reference_point() {
        let fb = render(|gba| {
            gba.bus.write16(IO, 0x0404);
            gba.bus.write16(PALETTE, 0x1111);
            gba.bus.write16(PALETTE + 2, 0x2222);
            gba.bus.write16(VRAM + 10 * 240 + 20, 0x0001); // (20, 10)
            gba.bus.write32(IO + 0x28, 5 << 8); // 右へ 5、上へ 3 ずらす
            gba.bus.write32(IO + 0x2C, (-3i32 << 8) as u32);
        });
        assert_eq!(px(&fb, 15, 13), 0x2222);
        assert_eq!(fb.iter().filter(|&&c| c == 0x2222).count(), 1);
    }

    /// 1 画素ごとに色の違う模様を、BG0 の全体に敷く。(x, y) の色番号は (x + y * 3) % 15 + 1
    fn fill_bg0_and_obj(gba: &mut Gba) {
        for i in 0..16 {
            gba.bus.write16(PALETTE + i * 2, i as u16);
            gba.bus.write16(PALETTE + 0x200 + i * 2, 0x100 | i as u16);
        }
        for base in [VRAM, VRAM + 0x1_0000] {
            for ty in 0..8 {
                let row = (0..8).fold(0, |v, tx| v | color(tx, ty) << (tx * 4));
                gba.bus.write32(base + ty * 4, row);
            }
        }
        gba.bus.write16(IO + 0x08, 0x0100); // マップは 0x800。中身は 0 なのでタイル 0 が並ぶ
    }

    fn color(tx: u32, ty: u32) -> u32 {
        (tx + ty * 3) % 15 + 1
    }

    #[test]
    fn bg_mosaic_repeats_top_left_pixel() {
        let fb = render(|gba| {
            fill_bg0_and_obj(gba);
            gba.bus.write16(IO, 0x0100);
            gba.bus.write16(IO + 0x08, 0x0140);
            gba.bus.write16(IO + 0x4C, 0x0023); // 横 4、縦 3
        });
        for (x, y) in [(0, 0), (5, 1), (6, 5), (239, 159)] {
            let (bx, by) = (x - x % 4, y - y % 3);
            assert_eq!(px(&fb, x, y) as u32, color(bx as u32 % 8, by as u32 % 8), "({x}, {y})");
        }
    }

    #[test]
    fn affine_bg_mosaic_repeats_first_line() {
        let fb = render(|gba| {
            gba.bus.write16(IO, 0x0403);
            gba.bus.write16(IO + 0x0C, 0x0040);
            gba.bus.write16(IO + 0x4C, 0x0077);
            for y in 0..160 {
                for x in 0..240 {
                    gba.bus.write16(VRAM + (y * 240 + x) * 2, (y << 8 | x) as u16 & 0x7FFF);
                }
            }
        });
        for (x, y) in [(7, 7), (8, 8), (100, 45), (239, 127)] {
            assert_eq!(px(&fb, x, y) as usize, (y & !7) << 8 | x & !7, "({x}, {y})");
        }
    }

    #[test]
    fn obj_mosaic_uses_screen_grid_and_clamps_to_obj() {
        // (6, 5) に 8x8 の OBJ を置く。左右反転でも、右端の画素から始まるほかは同じ
        for flip in [false, true] {
            let fb = render(|gba| {
                fill_bg0_and_obj(gba);
                gba.bus.write16(IO, 0x1000);
                gba.bus.write16(IO + 0x4C, 0x3300); // 横 4、縦 4
                for i in 0..128 {
                    gba.bus.write16(OAM + i * 8, 0x0200);
                }
                gba.bus.write16(OAM, 0x1000 | 5);
                gba.bus.write16(OAM + 2, 6 | (flip as u16) << 12);
                gba.bus.write16(OAM + 4, 0);
            });
            for (x, y) in [(6, 5), (7, 7), (8, 8), (11, 11), (13, 12)] {
                let col = (x & !3usize).max(6) as u32 - 6;
                let row = (y & !3usize).max(5) as u32 - 5;
                let col = if flip { 7 - col } else { col };
                assert_eq!(px(&fb, x, y) as u32, 0x100 | color(col, row), "({x}, {y}) flip={flip}");
            }
            assert_eq!(px(&fb, 5, 5), 0);
            assert_eq!(px(&fb, 14, 5), 0);
        }
    }

    #[test]
    fn obj_tiles_wrap_inside_obj_vram() {
        // 256 色の OBJ が最後のタイル番号を使うと、後半は OBJ 用 VRAM の先頭になる
        let fb = render(|gba| {
            gba.bus.write16(PALETTE + 0x202, 0x001F);
            gba.bus.write16(PALETTE + 0x204, 0x03E0);
            gba.bus.ppu.vram[0x1_7FE0..].fill(1);
            gba.bus.ppu.vram[0x1_0000..0x1_0020].fill(2);
            for i in 1..128 {
                gba.bus.write16(OAM + i * 8, 0x0200); // 非表示
            }
            gba.bus.write16(OAM, 0x2000);
            gba.bus.write16(OAM + 4, 0x03FF);
            gba.bus.write16(IO, 0x1040);
        });
        assert_eq!([fb[0], fb[4 * WIDTH]], [0x001F, 0x03E0]);
    }
}
