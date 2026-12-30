//! PPU。スキャンライン単位で 240x160 の RGB555 フレームバッファへ描画する。
//!
//! 1 ライン = 1232 サイクル（可視 1006 + HBlank 226）、228 ライン（可視 160 + VBlank 68）。
//! HBlank 開始時に現在ラインを一括描画するスキャンライン方式。
//! 未実装: HBlank Interval Free、サイクル単位のフェッチタイミング。

#[cfg(feature = "alloc")]
use alloc::boxed::Box;
#[cfg(feature = "alloc")]
use alloc::vec;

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
            vram: &$ppu.vram[..],
            oam: &$ppu.oam[..],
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
    vram: &'a [u8],
    oam: &'a [u8],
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
        let dispcnt = self.dispcnt;

        if dispcnt & 0x80 != 0 {
            // forced blank は白
            out.fill(encode_color(0x7FFF));
            return;
        }

        let mode = dispcnt & 7;
        let windows_active = dispcnt & 0xE000 != 0;
        let bld_mode = (self.bldcnt >> 6) & 3;
        let obj_on = dispcnt & 0x1000 != 0;

        // BG のモザイクはレイヤーごとに掛けるので、レイヤーを分けて描く合成パスが要る
        let bg_mosaic =
            self.mosaic & 0xFF != 0 && (0..4).any(|n| dispcnt & (0x100 << n) != 0 && self.bgcnt[n] & 0x40 != 0);

        // ウィンドウなし & 色特殊効果なしの場合、半透明 OBJ が無ければ Painter's algorithm で
        // 中間 BG バッファ (1.9KB) とコンポジット探索を完全にスキップできる
        if !windows_active && bld_mode == 0 && !bg_mosaic {
            if !obj_on {
                self.render_scanline_painter(ly, mode, None, out);
                return;
            }
            let mut obj_color = [TRANSPARENT; WIDTH];
            let mut obj_prio = [4u8; WIDTH];
            let mut obj_semi = [false; WIDTH];
            let mut obj_win = [false; WIDTH];
            let meta = self.render_objs(
                ly,
                &mut obj_color,
                &mut obj_prio,
                &mut obj_semi,
                &mut obj_win,
            );
            if !meta.has_semi || (self.bldcnt & 0x3F00) == 0 {
                self.render_scanline_painter(ly, mode, Some((&obj_color, &obj_prio, meta)), out);
                return;
            }
            self.render_scanline_full(ly, mode, &obj_color, &obj_prio, &obj_semi, &obj_win, out);
            return;
        }

        let mut obj_color = [TRANSPARENT; WIDTH];
        let mut obj_prio = [4u8; WIDTH];
        let mut obj_semi = [false; WIDTH];
        let mut obj_win = [false; WIDTH];
        if obj_on {
            self.render_objs(ly, &mut obj_color, &mut obj_prio, &mut obj_semi, &mut obj_win);
        }
        self.render_scanline_full(ly, mode, &obj_color, &obj_prio, &obj_semi, &obj_win, out);
    }

    /// ウィンドウ・色特殊効果なし時の高速パス（Painter's algorithm）。
    /// バックドロップで塗った後、優先度 3→0 の降順（同一優先度では BG3→BG0→OBJ）で直接上書きする。
    fn render_scanline_painter(
        &self,
        ly: usize,
        mode: u16,
        objs: Option<(&[u16; WIDTH], &[u8; WIDTH], ObjLineMeta)>,
        fb_row: &mut [u16; WIDTH],
    ) {
        let dispcnt = self.dispcnt;
        let pal_out = self.pal_painter;
        let backdrop = pal_out[0];
        let bgcnt = self.bgcnt;
        let bghofs = self.bghofs;
        let bgvofs = self.bgvofs;
        let bgpa = self.bgpa;
        let bgpc = self.bgpc;
        let bgx_int = self.bgx_int;
        let bgy_int = self.bgy_int;
        let vram = self.vram;

        fb_row.fill(backdrop);

        // 各モードで有効になり得る BG（同一優先度は BG0 > BG1 > BG2 > BG3 のため奥から降順に描画）
        let bg_order: &[usize] = match mode {
            0 => &[3, 2, 1, 0],
            1 => &[2, 1, 0],
            2 => &[3, 2],
            3..=5 => &[2],
            _ => &[],
        };

        for prio in (0..4u8).rev() {
            for &n in bg_order {
                if dispcnt & (0x100 << n) != 0 && (bgcnt[n] & 3) as u8 == prio {
                    match mode {
                        0 => render_text_bg_raw(vram, pal_out, bgcnt[n], bghofs[n], bgvofs[n], ly, fb_row),
                        1 => {
                            if n < 2 {
                                render_text_bg_raw(vram, pal_out, bgcnt[n], bghofs[n], bgvofs[n], ly, fb_row);
                            } else {
                                render_affine_bg_raw(
                                    vram, pal_out, bgcnt[2], bgpa[0], bgpc[0], bgx_int[0], bgy_int[0], fb_row,
                                );
                            }
                        }
                        2 => {
                            let i = n - 2;
                            render_affine_bg_raw(
                                vram, pal_out, bgcnt[n], bgpa[i], bgpc[i], bgx_int[i], bgy_int[i], fb_row,
                            );
                        }
                        3..=5 => render_bitmap_raw::<true>(
                            vram, pal_out, dispcnt, bgpa[0], bgpc[0], bgx_int[0], bgy_int[0], fb_row,
                        ),
                        _ => {}
                    }
                }
            }
            if let Some((obj_color, obj_prio, meta)) = objs {
                if meta.prio_mask & (1 << prio) != 0 {
                    for x in meta.min_x..meta.max_x {
                        if obj_prio[x] == prio {
                            fb_row[x] = encode_color(obj_color[x]);
                        }
                    }
                }
            }
        }
    }

    /// ウィンドウ・ブレンディング・半透明 OBJ 対応のフル合成パス（RGB555 空間で厳密合成し最後に出力形式へ変換）。
    #[allow(clippy::too_many_arguments)]
    fn render_scanline_full(
        &self,
        ly: usize,
        mode: u16,
        obj_color: &[u16; WIDTH],
        obj_prio: &[u8; WIDTH],
        obj_semi: &[bool; WIDTH],
        obj_win: &[bool; WIDTH],
        fb_row: &mut [u16; WIDTH],
    ) {
        let dispcnt = self.dispcnt;
        let mut bg = [[TRANSPARENT; WIDTH]; 4];
        let bg_on = |n: usize| dispcnt & (0x100 << n) != 0;
        let vram = self.vram;
        let pal_u16 = self.pal_u16;
        // モザイクの縦: ブロックの先頭の行をくり返し描く
        let mosaic_h = (self.mosaic & 0xF) as usize + 1;
        let mosaic_v = (self.mosaic >> 4 & 0xF) as usize + 1;
        let mosaic_on = |n: usize| self.bgcnt[n] & 0x40 != 0;
        let text_line = |n: usize| if mosaic_on(n) { ly - ly % mosaic_v } else { ly };
        let affine_ref = |n: usize| {
            let i = n - 2;
            let back = if mosaic_on(n) { (ly % mosaic_v) as i32 } else { 0 };
            (self.bgx_int[i] - self.bgpb[i] as i32 * back, self.bgy_int[i] - self.bgpd[i] as i32 * back)
        };
        for (n, line) in bg.iter_mut().enumerate() {
            if !bg_on(n) {
                continue;
            }
            match (mode, n) {
                (0, _) | (1, 0 | 1) => render_text_bg_raw(
                    vram, pal_u16, self.bgcnt[n], self.bghofs[n], self.bgvofs[n], text_line(n), line,
                ),
                (1, 2) | (2, 2 | 3) => {
                    let (fx, fy) = affine_ref(n);
                    render_affine_bg_raw(
                        vram, pal_u16, self.bgcnt[n], self.bgpa[n - 2], self.bgpc[n - 2], fx, fy, line,
                    );
                }
                (3..=5, 2) => {
                    let (fx, fy) = affine_ref(n);
                    render_bitmap_raw::<false>(
                        vram, pal_u16, dispcnt, self.bgpa[0], self.bgpc[0], fx, fy, line,
                    );
                }
                _ => continue,
            }
            if mosaic_on(n) && mosaic_h > 1 {
                for block in line.chunks_mut(mosaic_h) {
                    block.fill(block[0]);
                }
            }
        }

        let backdrop = self.pal_u16[0];
        // 有効かつこのモードで描画される BG だけを (prio_key = (prio << 3) | (n + 1)) 昇順に事前ソート
        let bg_avail: &[usize] = match mode {
            0 => &[0, 1, 2, 3],
            1 => &[0, 1, 2],
            2 => &[2, 3],
            _ => &[2],
        };
        let mut sorted_bgs = [(0u8, 0usize); 4];
        let mut bg_count = 0usize;
        for &n in bg_avail {
            if bg_on(n) {
                let key = ((self.bgcnt[n] & 3) as u8) << 3 | (n as u8 + 1);
                sorted_bgs[bg_count] = (key, n);
                bg_count += 1;
            }
        }
        // 最大 4 要素の挿入ソート
        for i in 1..bg_count {
            let item = sorted_bgs[i];
            let mut j = i;
            while j > 0 && sorted_bgs[j - 1].0 > item.0 {
                sorted_bgs[j] = sorted_bgs[j - 1];
                j -= 1;
            }
            sorted_bgs[j] = item;
        }

        let windows_active = dispcnt & 0xE000 != 0;
        let mut win_ctl = [0x3Fu8; WIDTH];
        if windows_active {
            win_ctl.fill((self.winout & 0x3F) as u8);
            if dispcnt & 0x8000 != 0 {
                let ow = ((self.winout >> 8) & 0x3F) as u8;
                for x in 0..WIDTH {
                    if obj_win[x] {
                        win_ctl[x] = ow;
                    }
                }
            }
            if dispcnt & 0x4000 != 0 && self.win1_in_v {
                fill_window_h(&mut win_ctl, self.win1h, ((self.winin >> 8) & 0x3F) as u8);
            }
            if dispcnt & 0x2000 != 0 && self.win0_in_v {
                fill_window_h(&mut win_ctl, self.win0h, (self.winin & 0x3F) as u8);
            }
        }

        let bldcnt = self.bldcnt;
        let bld_mode = (bldcnt >> 6) & 3;
        let eva = (self.bldalpha & 0x1F).min(16) as u32;
        let evb = (self.bldalpha >> 8 & 0x1F).min(16) as u32;
        let bldy = (self.bldy as u32).min(16);
        let active_bgs = &sorted_bgs[..bg_count];

        for x in 0..WIDTH {
            let ctl = if windows_active { win_ctl[x] } else { 0x3F };
            let enable = ctl & 0x1F;
            let blend_ok = ctl & 0x20 != 0;

            // 事前ソート済み BG から最前面・2 番目を取得し、最後に OBJ を優先度キーで挿入する
            let mut top_color = backdrop;
            let mut top_layer = 5usize;
            let mut top_key = 255u8;
            let mut bot_color = backdrop;
            let mut bot_layer = 5usize;
            let mut bot_key = 255u8;

            for &(key, n) in active_bgs {
                if enable & (1 << n) != 0 {
                    let c = bg[n][x];
                    if c != TRANSPARENT {
                        if top_layer == 5 {
                            top_color = c;
                            top_layer = n;
                            top_key = key;
                        } else {
                            bot_color = c;
                            bot_layer = n;
                            bot_key = key;
                            break;
                        }
                    }
                }
            }

            let op = obj_prio[x];
            if enable & 0x10 != 0 && op < 4 {
                let obj_key = op << 3; // 同一優先度では常に BG0 (= prio<<3 | 1) より小さい
                let oc = obj_color[x];
                if obj_key < top_key {
                    bot_color = top_color;
                    bot_layer = top_layer;
                    top_color = oc;
                    top_layer = 4;
                } else if obj_key < bot_key {
                    bot_color = oc;
                    bot_layer = 4;
                }
            }

            let mut color = top_color;
            if blend_ok {
                let bot_sel = bldcnt & (0x100 << bot_layer) != 0;
                if top_layer == 4 && obj_semi[x] && bot_sel {
                    // 半透明 OBJ は BLDCNT のモードに関係なく αブレンド
                    color = alpha_blend(top_color, bot_color, eva, evb);
                } else if bldcnt & (1 << top_layer) != 0 {
                    match bld_mode {
                        1 if bot_sel => color = alpha_blend(top_color, bot_color, eva, evb),
                        2 => color = fade(top_color, bldy, true),
                        3 => color = fade(top_color, bldy, false),
                        _ => {}
                    }
                }
            }
            fb_row[x] = encode_color(color);
        }
    }

    fn render_objs(
        &self,
        ly: usize,
        color: &mut [u16; WIDTH],
        prio: &mut [u8; WIDTH],
        semi: &mut [bool; WIDTH],
        obj_win: &mut [bool; WIDTH],
    ) -> ObjLineMeta {
        let mut meta = ObjLineMeta {
            has_semi: false,
            prio_mask: 0,
            min_x: WIDTH,
            max_x: 0,
        };
        let oam = self.oam;
        let vram = self.vram;
        let pal_u16 = self.pal_u16;
        let map_1d = self.dispcnt & 0x40 != 0;
        let bitmap_mode = self.bitmap_mode();
        let ly_i32 = ly as i32;

        // OAM インデックス昇順に走査し、同一ピクセルは優先度値が小さい方
        // （同値なら先勝ち = 若いインデックス）を採用する
        for i in 0..128usize {
            let base = i * 8;
            let attr0 = u16::from_le_bytes([oam[base], oam[base + 1]]);
            // 非表示 (!affine && bit9) を 1 比較で即スキップ
            if (attr0 & 0x0300) == 0x0200 {
                continue;
            }
            let mode = (attr0 >> 10) & 3;
            let shape = (attr0 >> 14) as usize;
            if mode == 3 || shape == 3 {
                continue; // 禁止値
            }
            let attr1 = u16::from_le_bytes([oam[base + 2], oam[base + 3]]);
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

            let attr2 = u16::from_le_bytes([oam[base + 4], oam[base + 5]]);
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
                    if mode == 2 {
                        for col in col_start..col_end {
                            let sx = (left + col) as usize;
                            let tx = (if h_flip { w - 1 - col } else { col }) as usize;
                            let tile = tile_row_base + (tx >> 3);
                            if bitmap_mode && tile < 512 {
                                continue;
                            }
                            let b = vram[obj_vram(tile, ty_off + ((tx & 7) >> 1))];
                            let nib = (b >> ((tx & 1) * 4)) & 0xF;
                            if nib != 0 {
                                obj_win[sx] = true;
                            }
                        }
                    } else {
                        for col in col_start..col_end {
                            let sx = (left + col) as usize;
                            if prio[sx] <= obj_prio {
                                continue;
                            }
                            let tx = (if h_flip { w - 1 - col } else { col }) as usize;
                            let tile = tile_row_base + (tx >> 3);
                            if bitmap_mode && tile < 512 {
                                continue;
                            }
                            let b = vram[obj_vram(tile, ty_off + ((tx & 7) >> 1))];
                            let nib = ((b >> ((tx & 1) * 4)) & 0xF) as usize;
                            if nib != 0 {
                                color[sx] = pal[nib];
                                prio[sx] = obj_prio;
                                semi[sx] = is_semi;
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
                meta.prio_mask |= 1 << obj_prio;
                if is_semi {
                    meta.has_semi = true;
                }
                if sx_start < meta.min_x {
                    meta.min_x = sx_start;
                }
                if sx_end > meta.max_x {
                    meta.max_x = sx_end;
                }
            }
        }
        meta
    }
}

#[derive(Clone, Copy)]
struct ObjLineMeta {
    has_semi: bool,
    prio_mask: u8,
    min_x: usize,
    max_x: usize,
}

fn render_text_bg_raw(
    vram: &[u8],
    pal_u16: &[u16; 512],
    cnt: u16,
    hofs: u16,
    vofs: u16,
    ly: usize,
    buf: &mut [u16; WIDTH],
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
        let mut x = 0usize;
        while x < WIDTH {
            let px = (x + hofs) & w_mask;
            let sub_x = px & 7;
            let count = (8 - sub_x).min(WIDTH - x);
            let map_base = if px < 256 { map_base0 } else { map_base1 };
            let entry_off = map_base + ((px & 255) >> 3) * 2;
            let entry = u16::from_le_bytes([vram[entry_off], vram[entry_off + 1]]);
            let tile = (entry & 0x3FF) as usize;
            let ty = if entry & 0x800 != 0 { ty_flip } else { ty_norm };
            let row_off = char_base + tile * 32 + ty * 4;
            if row_off < 0x1_0000 {
                let row_word = u32::from_le_bytes([
                    vram[row_off],
                    vram[row_off + 1],
                    vram[row_off + 2],
                    vram[row_off + 3],
                ]);
                if row_word != 0 {
                    let pal = &pal_u16[((entry >> 12) as usize) * 16..][..16];
                    let h_flip = entry & 0x400 != 0;
                    if count == 8 {
                        let dst = &mut buf[x..x + 8];
                        if !h_flip {
                            let p0 = (row_word & 0xF) as usize;
                            if p0 != 0 { dst[0] = pal[p0]; }
                            let p1 = ((row_word >> 4) & 0xF) as usize;
                            if p1 != 0 { dst[1] = pal[p1]; }
                            let p2 = ((row_word >> 8) & 0xF) as usize;
                            if p2 != 0 { dst[2] = pal[p2]; }
                            let p3 = ((row_word >> 12) & 0xF) as usize;
                            if p3 != 0 { dst[3] = pal[p3]; }
                            let p4 = ((row_word >> 16) & 0xF) as usize;
                            if p4 != 0 { dst[4] = pal[p4]; }
                            let p5 = ((row_word >> 20) & 0xF) as usize;
                            if p5 != 0 { dst[5] = pal[p5]; }
                            let p6 = ((row_word >> 24) & 0xF) as usize;
                            if p6 != 0 { dst[6] = pal[p6]; }
                            let p7 = (row_word >> 28) as usize;
                            if p7 != 0 { dst[7] = pal[p7]; }
                        } else {
                            let p0 = (row_word & 0xF) as usize;
                            if p0 != 0 { dst[7] = pal[p0]; }
                            let p1 = ((row_word >> 4) & 0xF) as usize;
                            if p1 != 0 { dst[6] = pal[p1]; }
                            let p2 = ((row_word >> 8) & 0xF) as usize;
                            if p2 != 0 { dst[5] = pal[p2]; }
                            let p3 = ((row_word >> 12) & 0xF) as usize;
                            if p3 != 0 { dst[4] = pal[p3]; }
                            let p4 = ((row_word >> 16) & 0xF) as usize;
                            if p4 != 0 { dst[3] = pal[p4]; }
                            let p5 = ((row_word >> 20) & 0xF) as usize;
                            if p5 != 0 { dst[2] = pal[p5]; }
                            let p6 = ((row_word >> 24) & 0xF) as usize;
                            if p6 != 0 { dst[1] = pal[p6]; }
                            let p7 = (row_word >> 28) as usize;
                            if p7 != 0 { dst[0] = pal[p7]; }
                        }
                    } else {
                        for i in 0..count {
                            let tx = if h_flip { 7 - (sub_x + i) } else { sub_x + i };
                            let nib = ((row_word >> (tx * 4)) & 0xF) as usize;
                            if nib != 0 {
                                buf[x + i] = pal[nib];
                            }
                        }
                    }
                }
            }
            x += count;
        }
    } else {
        let mut x = 0usize;
        while x < WIDTH {
            let px = (x + hofs) & w_mask;
            let sub_x = px & 7;
            let count = (8 - sub_x).min(WIDTH - x);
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
                                    dst[i] = pal_u16[idx];
                                }
                            }
                        } else {
                            for i in 0..8 {
                                let idx = row[7 - i] as usize;
                                if idx != 0 {
                                    dst[i] = pal_u16[idx];
                                }
                            }
                        }
                    } else {
                        for i in 0..count {
                            let tx = if h_flip { 7 - (sub_x + i) } else { sub_x + i };
                            let idx = row[tx] as usize;
                            if idx != 0 {
                                buf[x + i] = pal_u16[idx];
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
fn render_affine_bg_raw(
    vram: &[u8],
    pal_u16: &[u16; 512],
    cnt: u16,
    pa: i16,
    pc: i16,
    mut fx: i32,
    mut fy: i32,
    buf: &mut [u16; WIDTH],
) {
    let char_base = ((cnt >> 2 & 3) as usize) * 0x4000;
    let screen_base = ((cnt >> 8 & 0x1F) as usize) * 0x800;
    let size_shift = 7 + (cnt >> 14) as usize;
    let size = 1i32 << size_shift;
    let size_mask = size - 1;
    let map_stride_shift = size_shift - 3;
    let pa = pa as i32;
    let pc = pc as i32;
    // char_base <= 0xC000, tile <= 255 なので char_base + tile*64 + 63 <= 0xFFFF < 0x10000 が常に保証される
    let tile_map = &vram[screen_base..];
    let char_mem = &vram[char_base..];

    if cnt & 0x2000 != 0 {
        for dst in buf.iter_mut() {
            let px = ((fx >> 8) & size_mask) as usize;
            let py = ((fy >> 8) & size_mask) as usize;
            fx += pa;
            fy += pc;
            let tile = tile_map[((py >> 3) << map_stride_shift) + (px >> 3)] as usize;
            let idx = char_mem[(tile << 6) + ((py & 7) << 3) + (px & 7)] as usize;
            if idx != 0 {
                *dst = pal_u16[idx];
            }
        }
    } else {
        let size_u = size as u32;
        for dst in buf.iter_mut() {
            let px_i = fx >> 8;
            let py_i = fy >> 8;
            fx += pa;
            fy += pc;
            if (px_i as u32) >= size_u || (py_i as u32) >= size_u {
                continue;
            }
            let px = px_i as usize;
            let py = py_i as usize;
            let tile = tile_map[((py >> 3) << map_stride_shift) + (px >> 3)] as usize;
            let idx = char_mem[(tile << 6) + ((py & 7) << 3) + (px & 7)] as usize;
            if idx != 0 {
                *dst = pal_u16[idx];
            }
        }
    }
}

/// ビットマップ BG (モード 3-5) も BG2 として回転拡縮できる。画面外にはみ出した部分は透明になる。
#[allow(clippy::too_many_arguments)]
fn render_bitmap_raw<const ENCODE: bool>(
    vram: &[u8],
    pal_u16: &[u16; 512],
    dispcnt: u16,
    pa: i16,
    pc: i16,
    mut fx: i32,
    mut fy: i32,
    buf: &mut [u16; WIDTH],
) {
    let mode = dispcnt & 7;
    let (w, h) = if mode == 5 { (160, 128) } else { (WIDTH, HEIGHT) };
    let bytes = if mode == 4 { 1 } else { 2 };
    // モード 4/5 は DISPCNT bit4 でページフリップ
    let page = if mode != 3 && dispcnt & 0x10 != 0 { 0xA000 } else { 0 };
    let put = |dst: &mut u16, px: &[u8]| {
        if bytes == 2 {
            let c = u16::from_le_bytes([px[0], px[1]]) & 0x7FFF;
            *dst = if ENCODE { encode_color(c) } else { c };
        } else if px[0] != 0 {
            *dst = pal_u16[px[0] as usize];
        }
    };

    if pa == 0x100 && pc == 0 && fx >> 8 == 0 {
        // 等倍で横にずれていない行は、VRAM の並びのまま写せる
        let y = (fy >> 8) as usize;
        if y < h {
            let row = &vram[page + y * w * bytes..][..w * bytes];
            for (dst, px) in buf[..w].iter_mut().zip(row.chunks_exact(bytes)) {
                put(dst, px);
            }
        }
        return;
    }
    for dst in buf.iter_mut() {
        let (x, y) = ((fx >> 8) as usize, (fy >> 8) as usize);
        fx += pa as i32;
        fy += pc as i32;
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

/// WINxH の水平範囲に対して制御バイトを一括設定する
#[inline]
fn fill_window_h(buf: &mut [u8; WIDTH], h: u16, ctl: u8) {
    let x1 = (h >> 8) as usize;
    let x2 = (h & 0xFF) as usize;
    if x1 <= x2 {
        let s = x1.min(WIDTH);
        let e = x2.min(WIDTH);
        buf[s..e].fill(ctl);
    } else {
        buf[..x2.min(WIDTH)].fill(ctl);
        buf[x1.min(WIDTH)..].fill(ctl);
    }
}

#[inline(always)]
fn alpha_blend(top: u16, bot: u16, eva: u32, evb: u32) -> u16 {
    let r = ((((top & 0x1F) as u32) * eva + ((bot & 0x1F) as u32) * evb) >> 4).min(31);
    let g = (((((top >> 5) & 0x1F) as u32) * eva + (((bot >> 5) & 0x1F) as u32) * evb) >> 4).min(31);
    let b = (((((top >> 10) & 0x1F) as u32) * eva + (((bot >> 10) & 0x1F) as u32) * evb) >> 4).min(31);
    (r | (g << 5) | (b << 10)) as u16
}

/// evy による白フェード（to_white=true）/ 黒フェード
#[inline(always)]
fn fade(color: u16, evy: u32, to_white: bool) -> u16 {
    let r = (color & 0x1F) as u32;
    let g = ((color >> 5) & 0x1F) as u32;
    let b = ((color >> 10) & 0x1F) as u32;
    let (nr, ng, nb) = if to_white {
        (
            (r + (((31 - r) * evy) >> 4)).min(31),
            (g + (((31 - g) * evy) >> 4)).min(31),
            (b + (((31 - b) * evy) >> 4)).min(31),
        )
    } else {
        (
            r - ((r * evy) >> 4),
            g - ((g * evy) >> 4),
            b - ((b * evy) >> 4),
        )
    };
    (nr | (ng << 5) | (nb << 10)) as u16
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
