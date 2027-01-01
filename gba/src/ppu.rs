//! PPU。スキャンライン単位で 240x160 の RGB555 フレームバッファへ描画する。
//!
//! 1 ライン = 1232 サイクル（可視 1006 + HBlank 226）、228 ライン（可視 160 + VBlank 68）。
//! HBlank 開始時に現在ラインを一括描画するスキャンライン方式。
//! 未実装: HBlank Interval Free、サイクル単位のフェッチタイミング。

#[cfg(feature = "alloc")]
use alloc::boxed::Box;
#[cfg(feature = "alloc")]
use alloc::vec;
use core::ops::Range;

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

/// ラインバッファの透過画素。色は 15bit なので bit15 を番兵に使う
const TRANSPARENT: u16 = 0x8000;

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

pub struct Ppu {
    pub vram: RamBuf<VRAM_SIZE>,
    pub palette: RamBuf<PALETTE_SIZE>,
    /// パレット RAM の 16bit ミラーキャッシュ（RGB555, & 0x7FFF 済み）。描画時の 2 バイト結合を排除する
    pal_u16: [u16; 512],
    /// `rgb565-output` 有効時の事前変換済み RGB565 パレットキャッシュ（ファストパス 0 コスト描画用）
    #[cfg(feature = "rgb565-output")]
    pal_out: [u16; 512],
    pub oam: RamBuf<OAM_SIZE>,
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

/// `$ppu` から [`PpuRenderView`] を作る。`framebuffer` を同時に可変で借りられるよう、
/// メソッドにせずフィールドごとに借りる。
macro_rules! render_view {
    ($ppu:ident) => {
        PpuRenderView {
            vram: &$ppu.vram,
            oam: &$ppu.oam,
            pal_u16: &$ppu.pal_u16,
            #[cfg(feature = "rgb565-output")]
            pal_painter: &$ppu.pal_out,
            #[cfg(not(feature = "rgb565-output"))]
            pal_painter: &$ppu.pal_u16,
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
            pal_u16: [0; 512],
            #[cfg(feature = "rgb565-output")]
            pal_out: [0; 512],
            oam,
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
        let c555 = val & 0x7FFF;
        let idx = a >> 1;
        self.pal_u16[idx] = c555;
        #[cfg(feature = "rgb565-output")]
        {
            self.pal_out[idx] = encode_color(c555);
        }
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
        let c0 = (val as u16) & 0x7FFF;
        let c1 = ((val >> 16) as u16) & 0x7FFF;
        self.pal_u16[idx] = c0;
        self.pal_u16[idx + 1] = c1;
        #[cfg(feature = "rgb565-output")]
        {
            self.pal_out[idx] = encode_color(c0);
            self.pal_out[idx + 1] = encode_color(c1);
        }
    }

    /// `self.palette` 生バイト列から `pal_u16`（および `rgb565-output` 時 `pal_out`）を再構築する。
    pub fn sync_palette_cache(&mut self) {
        for (i, chunk) in self.palette.chunks_exact(2).enumerate() {
            let c555 = u16::from_le_bytes([chunk[0], chunk[1]]) & 0x7FFF;
            self.pal_u16[i] = c555;
            #[cfg(feature = "rgb565-output")]
            {
                self.pal_out[i] = encode_color(c555);
            }
        }
    }

    /// パレット RAM とミラーキャッシュを 0 クリアする（HLE RegisterRamReset 用）。
    pub fn clear_palette(&mut self) {
        self.palette.fill(0);
        self.pal_u16.fill(0);
        #[cfg(feature = "rgb565-output")]
        self.pal_out.fill(0);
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

    /// 次イベントに到達しないことが保証されたサイクル数だけ内部カウンタを進める。
    #[inline(always)]
    pub(crate) fn advance_no_event(&mut self, cycles: u32) {
        debug_assert!(cycles < self.cycles_to_next_event());
        self.line_cycles += cycles;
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
            let mut line = [0u16; WIDTH];
            ppu.render_scanline_into(ly, &mut line);
            sink.on_scanline(ly, &line);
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
        let view = render_view!(self);
        let fb_row: &mut [u16; WIDTH] =
            (&mut self.framebuffer[ly * WIDTH..ly * WIDTH + WIDTH]).try_into().unwrap();
        view.render_scanline(ly, fb_row);
    }

    /// 任意の 1 ラインバッファ (240px) へ現在状態の `ly` 行目を描画する。
    pub fn render_scanline_into(&self, ly: usize, out: &mut [u16; WIDTH]) {
        let view = render_view!(self);
        view.render_scanline(ly, out);
    }
}

/// `Ppu::framebuffer` と分離借用するための読み取り専用レンダリングビュー。
struct PpuRenderView<'a> {
    // 大きさを型に持たせ、番地がマスクで収まると分かる所の範囲の判定をなくす
    vram: &'a [u8; VRAM_SIZE],
    oam: &'a [u8; OAM_SIZE],
    pal_u16: &'a [u16; 512],
    pal_painter: &'a [u16; 512],
    dispcnt: u16,
    bgcnt: [u16; 4],
    bghofs: [u16; 4],
    bgvofs: [u16; 4],
    bgpa: [i16; 2],
    bgpb: [i16; 2],
    bgpc: [i16; 2],
    bgpd: [i16; 2],
    bgx_int: [i32; 2],
    bgy_int: [i32; 2],
    win0h: u16,
    win1h: u16,
    win0_in_v: bool,
    win1_in_v: bool,
    winin: u16,
    winout: u16,
    mosaic: u16,
    bldcnt: u16,
    bldalpha: u16,
    bldy: u16,
}

impl PpuRenderView<'_> {
    #[inline(always)]
    fn bitmap_mode(&self) -> bool {
        self.dispcnt & 7 >= 3
    }

    fn render_scanline(&self, ly: usize, out: &mut [u16; WIDTH]) {
        if self.dispcnt & 0x80 != 0 {
            // forced blank は白
            out.fill(encode_color(0x7FFF));
            return;
        }

        let mut objs = ObjLine {
            color: [TRANSPARENT; WIDTH],
            prio: [4; WIDTH],
            semi: [false; WIDTH],
            window: [false; WIDTH],
            has_semi: false,
            blocks: [0; 4],
        };
        if self.dispcnt & 0x1000 != 0 {
            self.render_objs(ly, &mut objs);
        }

        let mut spans = [Span::default(); WIDTH];
        let count = self.window_spans(&objs, &mut spans);
        let spans = &spans[..count];

        if self.has_effects(objs.has_semi) {
            let backdrop = self.pal_u16[0] as u32 | self.layer_tag(5);
            let mut line = [[backdrop; 2]; WIDTH];
            self.paint_layers(ly, self.pal_u16, &objs, spans, &mut line);
            self.resolve_effects(spans, &line, out);
        } else {
            out.fill(self.pal_painter[0]);
            self.paint_layers(ly, self.pal_painter, &objs, spans, out);
        }
    }

    /// 色特殊効果で色が変わる画素がありうるか。BLDCNT を設定したまま、係数だけ 0 にして効果を
    /// 止めるゲームが多いので、係数まで見る
    fn has_effects(&self, has_semi: bool) -> bool {
        let first = self.bldcnt & 0x3F != 0;
        let second = self.bldcnt & 0x3F00 != 0;
        // 係数 16 と 0 の αブレンドでは、手前の色がそのまま残る
        let alpha = self.bldalpha & 0x1F < 16 || self.bldalpha & 0x1F00 != 0;
        let blended = second && alpha && (has_semi || first && self.bldcnt >> 6 & 3 == 1);
        blended || first && self.bldcnt & 0x80 != 0 && self.bldy != 0
    }

    /// レイヤー `n` (0-3: BG、4: OBJ、5: バックドロップ) が BLDCNT の対象かを画素に添える印
    fn layer_tag(&self, n: usize) -> u32 {
        let bldcnt = self.bldcnt as u32 >> n;
        (bldcnt & 1) * TAG_FIRST | (bldcnt >> 8 & 1) * TAG_SECOND
    }

    /// ウィンドウの制御値が同じ区間に 1 ラインを分ける。区間の数を返す。
    fn window_spans(&self, objs: &ObjLine, spans: &mut [Span; WIDTH]) -> usize {
        let dispcnt = self.dispcnt;
        if dispcnt & 0xE000 == 0 {
            spans[0] = Span { start: 0, end: WIDTH as u8, ctl: 0x3F };
            return 1;
        }
        // WIN0、WIN1 の順に優先する
        let outside = (self.winout & 0x3F) as u8;
        let windows = [
            (dispcnt & 0x2000 != 0 && self.win0_in_v, self.win0h, (self.winin & 0x3F) as u8),
            (dispcnt & 0x4000 != 0 && self.win1_in_v, self.win1h, (self.winin >> 8 & 0x3F) as u8),
        ];

        let mut count = 0;
        let mut push = |start: usize, end: usize, ctl: u8| {
            if count > 0 && spans[count - 1].ctl == ctl {
                spans[count - 1].end = end as u8;
            } else {
                spans[count] = Span { start: start as u8, end: end as u8, ctl };
                count += 1;
            }
        };
        // 制御値が変わりうるのはウィンドウの端だけなので、端から端までをまとめて決める
        let mut start = 0;
        while start < WIDTH {
            let mut end = WIDTH;
            let mut ctl = None;
            for (enabled, h, value) in windows {
                if !enabled {
                    continue;
                }
                let (x1, x2) = ((h >> 8) as usize, (h & 0xFF) as usize);
                for edge in [x1, x2] {
                    if edge > start {
                        end = end.min(edge);
                    }
                }
                let inside = if x1 <= x2 { (x1..x2).contains(&start) } else { start < x2 || start >= x1 };
                if inside && ctl.is_none() {
                    ctl = Some(value);
                }
            }
            match ctl {
                Some(ctl) => push(start, end, ctl),
                // OBJ ウィンドウは、WIN0 と WIN1 の外でだけ効く
                None if dispcnt & 0x8000 != 0 => {
                    let inside = (self.winout >> 8 & 0x3F) as u8;
                    for x in start..end {
                        push(x, x + 1, if objs.window[x] { inside } else { outside });
                    }
                }
                None => push(start, end, outside),
            }
            start = end;
        }
        count
    }

    /// 優先度 3→0 の順（同じ優先度では BG3→BG0→OBJ）に、奥から手前へ塗り重ねる。
    fn paint_layers<P: Pixel>(
        &self,
        ly: usize,
        pal: &[u16; 512],
        objs: &ObjLine,
        spans: &[Span],
        line: &mut [P; WIDTH],
    ) {
        // 各モードで有効になり得る BG（同一優先度は BG0 > BG1 > BG2 > BG3 のため奥から降順に描画）
        let bg_order: &[usize] = match self.dispcnt & 7 {
            0 => &[3, 2, 1, 0],
            1 => &[2, 1, 0],
            2 => &[3, 2],
            3..=5 => &[2],
            _ => &[],
        };
        let obj_tag = self.layer_tag(4);
        for prio in (0..4u8).rev() {
            for &n in bg_order {
                if self.dispcnt & (0x100 << n) == 0 || (self.bgcnt[n] & 3) as u8 != prio {
                    continue;
                }
                let tag = self.layer_tag(n);
                if self.bgcnt[n] & 0x40 != 0 && self.mosaic & 0xFF != 0 {
                    self.paint_mosaic_bg(n, ly, tag, spans, line);
                    continue;
                }
                for_each_range(spans, 1 << n, 0..WIDTH, |range| self.paint_bg(n, ly, 0, pal, tag, range, line));
            }
            let mut blocks = objs.blocks[prio as usize];
            while blocks != 0 {
                let first = blocks.trailing_zeros();
                let count = (blocks >> first).trailing_ones();
                blocks &= !(((1 << count) - 1) << first);
                let within = first as usize * 8..(first + count) as usize * 8;
                for_each_range(spans, 0x10, within, |range| {
                    let pixels = objs.prio[range.clone()].iter().zip(&objs.color[range.clone()]).zip(&objs.semi[range.clone()]);
                    for (dst, ((&p, &c), &semi)) in line[range].iter_mut().zip(pixels) {
                        if p == prio {
                            let semi = if semi { TAG_SEMI } else { 0 };
                            dst.put(if P::ENCODED { encode_color(c) } else { c }, obj_tag | semi);
                        }
                    }
                });
            }
        }
    }

    /// BG `n` の `range` だけを塗る。`back` は、モザイクで何ライン前の行を使うか。
    #[allow(clippy::too_many_arguments)]
    fn paint_bg<P: Pixel>(
        &self,
        n: usize,
        ly: usize,
        back: usize,
        pal: &[u16; 512],
        tag: u32,
        range: Range<usize>,
        line: &mut [P; WIDTH],
    ) {
        let vram = self.vram;
        let mode = self.dispcnt & 7;
        if mode == 0 || mode == 1 && n < 2 {
            render_text_bg(vram, pal, self.bgcnt[n], self.bghofs[n], self.bgvofs[n], ly - back, tag, range, line);
            return;
        }
        let i = n - 2;
        let (pa, pc) = (self.bgpa[i] as i32, self.bgpc[i] as i32);
        let (back, skip) = (back as i32, range.start as i32);
        let fx = self.bgx_int[i] - self.bgpb[i] as i32 * back + pa * skip;
        let fy = self.bgy_int[i] - self.bgpd[i] as i32 * back + pc * skip;
        let line = &mut line[range];
        if mode < 3 {
            render_affine_bg(vram, pal, self.bgcnt[n], pa, pc, fx, fy, tag, line);
        } else {
            render_bitmap(vram, pal, self.dispcnt, pa, pc, fx, fy, tag, line);
        }
    }

    /// モザイクの縦はブロックの先頭の行をくり返し描き、横は描いた後の行をブロックごとに揃える。
    fn paint_mosaic_bg<P: Pixel>(
        &self,
        n: usize,
        ly: usize,
        tag: u32,
        spans: &[Span],
        line: &mut [P; WIDTH],
    ) {
        let width = (self.mosaic & 0xF) as usize + 1;
        let height = (self.mosaic >> 4 & 0xF) as usize + 1;
        // 透明な画素には、`put` が必ず消す TAG_NONE を残す
        let mut raw = [[TAG_NONE; 2]; WIDTH];
        self.paint_bg(n, ly, ly % height, self.pal_u16, 0, 0..WIDTH, &mut raw);
        for_each_range(spans, 1 << n, 0..WIDTH, |range| {
            for x in range {
                let [c, _] = raw[x - x % width];
                if c != TAG_NONE {
                    let c = c as u16;
                    line[x].put(if P::ENCODED { encode_color(c) } else { c }, tag);
                }
            }
        });
    }

    /// 塗り重ねた上位 2 層から、αブレンドと明暗の効果を掛けた色を決める。
    fn resolve_effects(&self, spans: &[Span], line: &[[u32; 2]; WIDTH], out: &mut [u16; WIDTH]) {
        let eva = (self.bldalpha & 0x1F).min(16) as u32;
        let evb = (self.bldalpha >> 8 & 0x1F).min(16) as u32;
        let evy = self.bldy.min(16) as u32;
        let mode = self.bldcnt >> 6 & 3;
        // 明暗は、画素ごとに変わらない色を足すブレンドになる。暗くするときの 15 は切り上げのため
        let fade_to = if mode == 2 { spread(0x7FFF) * evy } else { spread(0x3DEF) };
        for span in spans {
            let range = span.start as usize..span.end as usize;
            let pixels = out[range.clone()].iter_mut().zip(&line[range]);
            if span.ctl & 0x20 == 0 {
                pixels.for_each(|(out, &[top, _])| *out = encode_color(top as u16));
                continue;
            }
            for (out, &[top, bottom]) in pixels {
                let first = top & TAG_FIRST != 0;
                let mut color = top as u16;
                // 半透明 OBJ は、BLDCNT のモードによらず αブレンドになる
                if (top & TAG_SEMI != 0 || first && mode == 1) && bottom & TAG_SECOND != 0 {
                    color = pack(spread(color) * eva + spread(bottom as u16) * evb);
                } else if first && mode >= 2 {
                    color = pack(spread(color) * (16 - evy) + fade_to);
                }
                *out = encode_color(color);
            }
        }
    }

    fn render_objs(&self, ly: usize, line: &mut ObjLine) {
        let ObjLine { color, prio, semi, window: obj_win, has_semi, blocks } = line;
        let oam = self.oam;
        let vram = self.vram;
        let pal_u16 = self.pal_u16;
        let map_1d = self.dispcnt & 0x40 != 0;
        let bitmap_mode = self.bitmap_mode();
        let ly_i32 = ly as i32;

        // OAM インデックス昇順に走査し、同一ピクセルは優先度値が小さい方
        // （同値なら先勝ち = 若いインデックス）を採用する
        for entry in oam.chunks_exact(8) {
            let attr0 = u16::from_le_bytes([entry[0], entry[1]]);
            // 非表示 (!affine && bit9) を 1 比較で即スキップ
            if (attr0 & 0x0300) == 0x0200 {
                continue;
            }
            let mode = (attr0 >> 10) & 3;
            let shape = (attr0 >> 14) as usize;
            if mode == 3 || shape == 3 {
                continue; // 禁止値
            }
            let attr1 = u16::from_le_bytes([entry[2], entry[3]]);
            let size = (attr1 >> 14) as usize;
            let (w, h) = OBJ_SIZES[shape][size];
            let affine = attr0 & 0x100 != 0;
            let (bw, bh) = if affine && attr0 & 0x200 != 0 { (w * 2, h * 2) } else { (w, h) };

            let mut top = (attr0 & 0xFF) as i32;
            if top + bh > 256 {
                top -= 256;
            }
            let mut row = ly_i32 - top;
            if (row as u32) >= (bh as u32) {
                continue;
            }
            let mosaic = attr0 & 0x1000 != 0 && self.mosaic >> 8 != 0;
            let mut mosaic_h = 1;
            if mosaic {
                // ブロックの左上の画素を使う。OBJ の外に出るときは OBJ の端に寄せる
                mosaic_h = (self.mosaic >> 8 & 0xF) as usize + 1;
                row = (row - ly_i32 % ((self.mosaic >> 12) as i32 + 1)).max(0);
            }

            let mut left = (attr1 & 0x1FF) as i32;
            if left >= 256 {
                left -= 512;
            }
            if left >= WIDTH as i32 || left + bw <= 0 {
                continue; // 水平画面外
            }
            let col_start = (-left).max(0);
            let col_end = bw.min(WIDTH as i32 - left);
            let sx_start = (left + col_start) as usize;
            let sx_end = (left + col_end) as usize;

            let attr2 = u16::from_le_bytes([entry[4], entry[5]]);
            let bpp8 = attr0 & 0x2000 != 0;
            let base_tile = (attr2 & 0x3FF) as usize;
            let obj_prio = ((attr2 >> 10) & 3) as u8;
            let pal_bank = (attr2 >> 12) as usize;
            let row_stride = if map_1d { (w as usize >> 3) << (bpp8 as usize) } else { 32 };
            let is_semi = mode == 1;
            let mut drew_any = false;

            if !affine && !mosaic {
                let ty = (if attr1 & 0x2000 != 0 { h - 1 - row } else { row }) as usize;
                let h_flip = attr1 & 0x1000 != 0;
                let tile_row_base = base_tile + (ty >> 3) * row_stride;

                if !bpp8 {
                    let ty_off = (ty & 7) * 4;
                    let pal = &pal_u16[256 + pal_bank * 16..][..16];
                    // 8 画素ずつ、1 行分のタイルをまとめて読む
                    let mut col = col_start;
                    while col < col_end {
                        let end = ((col | 7) + 1).min(col_end);
                        let cols = col..end;
                        let sx = (left + col) as usize..(left + end) as usize;
                        col = end;
                        let tx = (if h_flip { w - 1 - cols.start } else { cols.start }) as usize;
                        let tile = tile_row_base + (tx >> 3);
                        if bitmap_mode && tile < 512 {
                            continue;
                        }
                        let at = obj_vram(tile, ty_off) & !3;
                        let row = u32::from_le_bytes(vram[at..at + 4].try_into().unwrap());
                        if row == 0 {
                            continue;
                        }
                        // 左端の画素が下位に来るように並べ、右へ 4bit ずつ送る
                        let row = if h_flip { (row & 0x0F0F_0F0F) << 4 | row >> 4 & 0x0F0F_0F0F } else { row };
                        let row = if h_flip { row.swap_bytes() } else { row };
                        let mut row = row >> ((cols.start & 7) * 4);
                        if mode == 2 {
                            for win in &mut obj_win[sx] {
                                *win |= row & 0xF != 0;
                                row >>= 4;
                            }
                            continue;
                        }
                        let dst = prio[sx.clone()].iter_mut().zip(&mut color[sx.clone()]).zip(&mut semi[sx]);
                        for ((prio, color), semi) in dst {
                            let nib = (row & 0xF) as usize;
                            row >>= 4;
                            if nib != 0 && *prio > obj_prio {
                                *color = pal[nib];
                                *prio = obj_prio;
                                *semi = is_semi;
                                drew_any = true;
                            }
                        }
                    }
                } else {
                    let ty_off = (ty & 7) * 8;
                    for col in col_start..col_end {
                        let sx = (left + col) as usize;
                        if mode != 2 && prio[sx] <= obj_prio {
                            continue;
                        }
                        let tx = (if h_flip { w - 1 - col } else { col }) as usize;
                        let tile = tile_row_base + (tx >> 3) * 2;
                        if bitmap_mode && tile < 512 {
                            continue;
                        }
                        let idx = vram[obj_vram(tile, ty_off + (tx & 7))] as usize;
                        if idx == 0 {
                            continue;
                        }
                        if mode == 2 {
                            obj_win[sx] = true;
                        } else {
                            color[sx] = pal_u16[256 + idx];
                            prio[sx] = obj_prio;
                            semi[sx] = is_semi;
                            drew_any = true;
                        }
                    }
                }
            } else {
                // アフィン OBJ: 開始座標のみ乗算で算出し、水平方向は PA/PC 加算のみで進める。
                // 回転しない OBJ のモザイクも、等倍か反転の行列としてここで描く
                let (mut fx, mut fy, pa, pc);
                if affine {
                    let g = ((attr1 >> 9) & 0x1F) as usize * 32;
                    pa = i16::from_le_bytes([oam[g + 6], oam[g + 7]]) as i32;
                    let pb = i16::from_le_bytes([oam[g + 14], oam[g + 15]]) as i32;
                    pc = i16::from_le_bytes([oam[g + 22], oam[g + 23]]) as i32;
                    let pd = i16::from_le_bytes([oam[g + 30], oam[g + 31]]) as i32;
                    let lx0 = col_start - bw / 2;
                    let lyy = row - bh / 2;
                    fx = pa * lx0 + pb * lyy + ((w / 2) << 8);
                    fy = pc * lx0 + pd * lyy + ((h / 2) << 8);
                } else {
                    let h_flip = attr1 & 0x1000 != 0;
                    pa = if h_flip { -0x100 } else { 0x100 };
                    pc = 0;
                    fx = (if h_flip { w - 1 - col_start } else { col_start }) << 8;
                    fy = (if attr1 & 0x2000 != 0 { h - 1 - row } else { row }) << 8;
                }
                let (mut tx_i, mut ty_i) = (0, 0);
                let pal_base = if bpp8 { 256 } else { 256 + pal_bank * 16 };
                let tile_step = if bpp8 { 2 } else { 1 };

                for sx in sx_start..sx_end {
                    if mosaic_h == 1 || sx == sx_start || sx % mosaic_h == 0 {
                        tx_i = fx >> 8;
                        ty_i = fy >> 8;
                    }
                    fx += pa;
                    fy += pc;
                    if (tx_i as u32) >= (w as u32) || (ty_i as u32) >= (h as u32) {
                        continue;
                    }
                    if mode != 2 && prio[sx] <= obj_prio {
                        continue;
                    }
                    let tx = tx_i as usize;
                    let ty = ty_i as usize;
                    let tile = base_tile + (ty >> 3) * row_stride + (tx >> 3) * tile_step;
                    if bitmap_mode && tile < 512 {
                        continue;
                    }
                    let idx = if bpp8 {
                        vram[obj_vram(tile, (ty & 7) * 8 + (tx & 7))] as usize
                    } else {
                        let b = vram[obj_vram(tile, (ty & 7) * 4 + ((tx & 7) >> 1))];
                        ((b >> ((tx & 1) * 4)) & 0xF) as usize
                    };
                    if idx == 0 {
                        continue;
                    }
                    if mode == 2 {
                        obj_win[sx] = true;
                    } else {
                        color[sx] = pal_u16[pal_base + idx];
                        prio[sx] = obj_prio;
                        semi[sx] = is_semi;
                        drew_any = true;
                    }
                }
            }

            if drew_any {
                blocks[obj_prio as usize] |= (2 << ((sx_end - 1) / 8)) - (1 << (sx_start / 8));
                *has_semi |= is_semi;
            }
        }
    }
}

/// 1 ラインに描いた OBJ
struct ObjLine {
    color: [u16; WIDTH],
    /// 4 なら OBJ の画素がない
    prio: [u8; WIDTH],
    semi: [bool; WIDTH],
    /// OBJ ウィンドウの内側
    window: [bool; WIDTH],
    has_semi: bool,
    /// 画素がありうる 8 画素ごとの区画のビットマスク。優先度ごとに持つ
    blocks: [u32; 4],
}

/// ウィンドウの制御値 (bit0-3: BG、bit4: OBJ、bit5: 色特殊効果) が同じ区間
#[derive(Clone, Copy, Default)]
struct Span {
    start: u8,
    end: u8,
    ctl: u8,
}

/// `bit` の立つ区間を、隣り合うものはつないで、`within` の中だけ順に渡す。
#[inline(always)]
fn for_each_range(spans: &[Span], bit: u8, within: Range<usize>, mut f: impl FnMut(Range<usize>)) {
    let mut i = 0;
    while i < spans.len() {
        if spans[i].ctl & bit == 0 {
            i += 1;
            continue;
        }
        let start = (spans[i].start as usize).max(within.start);
        while i < spans.len() && spans[i].ctl & bit != 0 {
            i += 1;
        }
        let end = (spans[i - 1].end as usize).min(within.end);
        if start < end {
            f(start..end);
        }
    }
}

/// BLDCNT の第 1 対象
const TAG_FIRST: u32 = 1 << 16;
/// BLDCNT の第 2 対象
const TAG_SECOND: u32 = 1 << 17;
/// 半透明 OBJ
const TAG_SEMI: u32 = 1 << 18;
/// 何も塗っていない
const TAG_NONE: u32 = 1 << 19;

/// 奥から塗り重ねる先の画素
trait Pixel: Copy {
    /// 色を [`encode_color`] で変換してから渡すか
    const ENCODED: bool;
    fn put(&mut self, color: u16, tag: u32);
}

/// 手前の色だけを残す。色特殊効果がないとき用で、出力の行へ直接塗る
impl Pixel for u16 {
    const ENCODED: bool = true;
    #[inline(always)]
    fn put(&mut self, color: u16, _tag: u32) {
        *self = color;
    }
}

/// `[手前, 2 番目]`。色 (RGB555) に `TAG_*` を添える
impl Pixel for [u32; 2] {
    const ENCODED: bool = false;
    #[inline(always)]
    fn put(&mut self, color: u16, tag: u32) {
        *self = [color as u32 | tag, self[0]];
    }
}

/// RGB555 の 3 色を離して置き、1 回の乗算で係数 (0-16) を掛けられるようにする
#[inline(always)]
const fn spread(color: u16) -> u32 {
    (color as u32 | (color as u32) << 16) & 0x03E0_7C1F
}

/// [`spread`] した色に係数を掛けて足した値を 16 で割り、31 で頭打ちにして RGB555 へ戻す
#[inline(always)]
const fn pack(sum: u32) -> u16 {
    let v = sum >> 4 & 0x07E0_FC3F;
    let over = v & 0x0400_8020;
    let v = (v | (over - (over >> 5))) & 0x03E0_7C1F;
    (v | v >> 16) as u16
}

#[allow(clippy::too_many_arguments)]
fn render_text_bg<P: Pixel>(
    vram: &[u8; VRAM_SIZE],
    pal_u16: &[u16; 512],
    cnt: u16,
    hofs: u16,
    vofs: u16,
    ly: usize,
    tag: u32,
    range: Range<usize>,
    buf: &mut [P; WIDTH],
) {
    let char_base = ((cnt >> 2 & 3) as usize) * 0x4000;
    let screen_base = ((cnt >> 8 & 0x1F) as usize) * 0x800;
    let bpp8 = cnt & 0x80 != 0;
    let wide = cnt & 0x4000 != 0;
    let w_mask = if wide { 511 } else { 255 };
    let h_mask = if cnt & 0x8000 != 0 { 511 } else { 255 };
    let py = (ly + vofs as usize) & h_mask;

    let y_block_off = (py >> 8) * if wide { 0x1000 } else { 0x800 };
    let map_base0 = screen_base + y_block_off + ((py & 255) >> 3) * 64;
    let map_base1 = if wide { map_base0 + 0x800 } else { map_base0 };
    let ty_norm = py & 7;
    let ty_flip = 7 - ty_norm;
    let hofs = hofs as usize;

    if !bpp8 {
        let mut x = range.start;
        while x < range.end {
            let px = (x + hofs) & w_mask;
            let sub_x = px & 7;
            let count = (8 - sub_x).min(range.end - x);
            let map_base = if px < 256 { map_base0 } else { map_base1 };
            let entry_off = map_base + ((px & 255) >> 3) * 2;
            let entry = u16::from_le_bytes([vram[entry_off], vram[entry_off + 1]]);
            let tile = (entry & 0x3FF) as usize;
            let ty = if entry & 0x800 != 0 { ty_flip } else { ty_norm };
            let row_off = char_base + tile * 32 + ty * 4;
            if row_off < 0x1_0000 {
                let row_word = u32::from_le_bytes(vram[row_off..row_off + 4].try_into().unwrap());
                if row_word != 0 {
                    let pal = &pal_u16[((entry >> 12) as usize) * 16..][..16];
                    let h_flip = entry & 0x400 != 0;
                    if count == 8 {
                        let dst = &mut buf[x..x + 8];
                        if !h_flip {
                            let p0 = (row_word & 0xF) as usize;
                            if p0 != 0 { dst[0].put(pal[p0], tag); }
                            let p1 = ((row_word >> 4) & 0xF) as usize;
                            if p1 != 0 { dst[1].put(pal[p1], tag); }
                            let p2 = ((row_word >> 8) & 0xF) as usize;
                            if p2 != 0 { dst[2].put(pal[p2], tag); }
                            let p3 = ((row_word >> 12) & 0xF) as usize;
                            if p3 != 0 { dst[3].put(pal[p3], tag); }
                            let p4 = ((row_word >> 16) & 0xF) as usize;
                            if p4 != 0 { dst[4].put(pal[p4], tag); }
                            let p5 = ((row_word >> 20) & 0xF) as usize;
                            if p5 != 0 { dst[5].put(pal[p5], tag); }
                            let p6 = ((row_word >> 24) & 0xF) as usize;
                            if p6 != 0 { dst[6].put(pal[p6], tag); }
                            let p7 = (row_word >> 28) as usize;
                            if p7 != 0 { dst[7].put(pal[p7], tag); }
                        } else {
                            let p0 = (row_word & 0xF) as usize;
                            if p0 != 0 { dst[7].put(pal[p0], tag); }
                            let p1 = ((row_word >> 4) & 0xF) as usize;
                            if p1 != 0 { dst[6].put(pal[p1], tag); }
                            let p2 = ((row_word >> 8) & 0xF) as usize;
                            if p2 != 0 { dst[5].put(pal[p2], tag); }
                            let p3 = ((row_word >> 12) & 0xF) as usize;
                            if p3 != 0 { dst[4].put(pal[p3], tag); }
                            let p4 = ((row_word >> 16) & 0xF) as usize;
                            if p4 != 0 { dst[3].put(pal[p4], tag); }
                            let p5 = ((row_word >> 20) & 0xF) as usize;
                            if p5 != 0 { dst[2].put(pal[p5], tag); }
                            let p6 = ((row_word >> 24) & 0xF) as usize;
                            if p6 != 0 { dst[1].put(pal[p6], tag); }
                            let p7 = (row_word >> 28) as usize;
                            if p7 != 0 { dst[0].put(pal[p7], tag); }
                        }
                    } else {
                        for i in 0..count {
                            let tx = if h_flip { 7 - (sub_x + i) } else { sub_x + i };
                            let nib = ((row_word >> (tx * 4)) & 0xF) as usize;
                            if nib != 0 {
                                buf[x + i].put(pal[nib], tag);
                            }
                        }
                    }
                }
            }
            x += count;
        }
    } else {
        let mut x = range.start;
        while x < range.end {
            let px = (x + hofs) & w_mask;
            let sub_x = px & 7;
            let count = (8 - sub_x).min(range.end - x);
            let map_base = if px < 256 { map_base0 } else { map_base1 };
            let entry_off = map_base + ((px & 255) >> 3) * 2;
            let entry = u16::from_le_bytes([vram[entry_off], vram[entry_off + 1]]);
            let tile = (entry & 0x3FF) as usize;
            let ty = if entry & 0x800 != 0 { ty_flip } else { ty_norm };
            let row_off = char_base + tile * 64 + ty * 8;
            if row_off < 0x1_0000 {
                let row = &vram[row_off..row_off + 8];
                let row_u64 = u64::from_le_bytes([
                    row[0], row[1], row[2], row[3], row[4], row[5], row[6], row[7],
                ]);
                if row_u64 != 0 {
                    let h_flip = entry & 0x400 != 0;
                    if count == 8 {
                        let dst = &mut buf[x..x + 8];
                        if !h_flip {
                            for i in 0..8 {
                                let idx = row[i] as usize;
                                if idx != 0 {
                                    dst[i].put(pal_u16[idx], tag);
                                }
                            }
                        } else {
                            for i in 0..8 {
                                let idx = row[7 - i] as usize;
                                if idx != 0 {
                                    dst[i].put(pal_u16[idx], tag);
                                }
                            }
                        }
                    } else {
                        for i in 0..count {
                            let tx = if h_flip { 7 - (sub_x + i) } else { sub_x + i };
                            let idx = row[tx] as usize;
                            if idx != 0 {
                                buf[x + i].put(pal_u16[idx], tag);
                            }
                        }
                    }
                }
            }
            x += count;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_affine_bg<P: Pixel>(
    vram: &[u8; VRAM_SIZE],
    pal_u16: &[u16; 512],
    cnt: u16,
    pa: i32,
    pc: i32,
    mut fx: i32,
    mut fy: i32,
    tag: u32,
    buf: &mut [P],
) {
    let size_shift = 7 + (cnt >> 14) as u32;
    // 1 枚は 16KB 以下で、BG の VRAM の先頭 64KB から始まるので、どちらも VRAM に収まる
    let window = |base: usize| -> &[u8; 0x4000] { vram[base..][..0x4000].try_into().unwrap() };
    let tile_map = window((cnt >> 8 & 0x1F) as usize * 0x800);
    let char_mem = window((cnt >> 2 & 3) as usize * 0x4000);

    // はみ出した所を透明にする BG は、画面に入る範囲を先に求め、画素ごとの判定をなくす
    let mut buf = buf;
    if cnt & 0x2000 == 0 {
        let limit = 0x100 << size_shift;
        let (xs, ys) = (steps_inside(fx, pa, limit, buf.len()), steps_inside(fy, pc, limit, buf.len()));
        let (start, end) = (xs.start.max(ys.start), xs.end.min(ys.end));
        if start >= end {
            return;
        }
        buf = &mut buf[start..end];
        fx += pa * start as i32;
        fy += pc * start as i32;
    }

    let row = match (size_shift, pc == 0) {
        (7, false) => affine_row::<P, 4, true>,
        (8, false) => affine_row::<P, 5, true>,
        (9, false) => affine_row::<P, 6, true>,
        (_, false) => affine_row::<P, 7, true>,
        (7, true) => affine_row::<P, 4, false>,
        (8, true) => affine_row::<P, 5, false>,
        (9, true) => affine_row::<P, 6, false>,
        (_, true) => affine_row::<P, 7, false>,
    };
    row(tile_map, char_mem, pal_u16, [fx, fy], [pa, pc], tag, buf);
}

/// 1 辺が `1 << TILES` タイルの回転拡縮 BG を 1 行塗る。位置は 1/256 画素単位で、端は回り込む。
/// `ROTATE` でなければ、縦の位置は行の中で変わらない。
///
/// 画素ごとの値がレジスタに収まるよう、大きさごとに分けて展開し、呼び出し元にも混ぜない。
#[inline(never)]
fn affine_row<P: Pixel, const TILES: u32, const ROTATE: bool>(
    tile_map: &[u8; 0x4000],
    char_mem: &[u8; 0x4000],
    pal: &[u16; 512],
    [mut fx, mut fy]: [i32; 2],
    [pa, pc]: [i32; 2],
    tag: u32,
    buf: &mut [P],
) {
    let mask = (1usize << TILES) - 1;
    // タイルマップの行の先頭と、タイルの中の行の先頭
    let rows = |fy: i32| ((fy >> 11) as usize & mask) << TILES | ((fy >> 5) as usize & 0x38) << 16;
    let mut row = rows(fy);
    for dst in buf {
        if ROTATE {
            row = rows(fy);
            fy += pc;
        }
        let tile = tile_map[row & 0x3FFF | (fx >> 11) as usize & mask] as usize;
        let idx = char_mem[tile << 6 | row >> 16 | (fx >> 8) as usize & 7] as usize;
        fx += pa;
        if idx != 0 {
            dst.put(pal[idx], tag);
        }
    }
}

/// `pos` から `step` ずつ `len` 回進むうち、`0..limit` に入っている回の範囲
fn steps_inside(pos: i32, step: i32, limit: i32, len: usize) -> Range<usize> {
    // 戻る向きは、端から測り直して進む向きにそろえる
    let (pos, step) = if step < 0 { (limit - 1 - pos, -step) } else { (pos, step) };
    if step == 0 {
        return if (0..limit).contains(&pos) { 0..len } else { 0..0 };
    }
    // `to` 以上になる最初の回
    let first = |to: i32| if pos >= to { 0 } else { (((to - pos - 1) / step) as usize + 1).min(len) };
    first(0)..first(limit)
}

/// ビットマップ BG (モード 3-5) も BG2 として回転拡縮できる。画面外にはみ出した部分は透明になる。
#[allow(clippy::too_many_arguments)]
fn render_bitmap<P: Pixel>(
    vram: &[u8; VRAM_SIZE],
    pal_u16: &[u16; 512],
    dispcnt: u16,
    pa: i32,
    pc: i32,
    mut fx: i32,
    mut fy: i32,
    tag: u32,
    buf: &mut [P],
) {
    let mode = dispcnt & 7;
    let (w, h) = if mode == 5 { (160, 128) } else { (WIDTH, HEIGHT) };
    let bytes = if mode == 4 { 1 } else { 2 };
    // モード 4/5 は DISPCNT bit4 でページフリップ
    let page = if mode != 3 && dispcnt & 0x10 != 0 { 0xA000 } else { 0 };
    let put = |dst: &mut P, px: &[u8]| {
        if bytes == 2 {
            let c = u16::from_le_bytes([px[0], px[1]]) & 0x7FFF;
            dst.put(if P::ENCODED { encode_color(c) } else { c }, tag);
        } else if px[0] != 0 {
            dst.put(pal_u16[px[0] as usize], tag);
        }
    };

    if pa == 0x100 && pc == 0 && fx >= 0 {
        // 等倍の行は、VRAM の並びのまま写せる
        let (x, y) = ((fx >> 8) as usize, (fy >> 8) as usize);
        if x < w && y < h {
            let row = &vram[page + (y * w + x) * bytes..][..(w - x) * bytes];
            for (dst, px) in buf.iter_mut().zip(row.chunks_exact(bytes)) {
                put(dst, px);
            }
        }
        return;
    }
    for dst in buf.iter_mut() {
        let (x, y) = ((fx >> 8) as usize, (fy >> 8) as usize);
        fx += pa;
        fy += pc;
        if x < w && y < h {
            put(dst, &vram[page + (y * w + x) * bytes..][..bytes]);
        }
    }
}

/// OBJ のタイルデータの位置。最後のタイルからはみ出す 256 色の OBJ は、OBJ 用 32KB の先頭へ回り込む
#[inline(always)]
fn obj_vram(tile: usize, off: usize) -> usize {
    0x1_0000 + (tile * 32 + off & 0x7FFF)
}

const OBJ_SIZES: [[(i32, i32); 4]; 3] = [
    [(8, 8), (16, 16), (32, 32), (64, 64)],   // 正方形
    [(16, 8), (32, 8), (32, 16), (64, 32)],   // 横長
    [(8, 16), (8, 32), (16, 32), (32, 64)],   // 縦長
];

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
