#[derive(Copy, Clone, PartialEq, Eq)]
enum Mode {
    HBlank,
    VBlank,
    OAMScan,
    Drawing,
}

const PPU_ENABLE: u8 = 1 << 7;
const WINDOW_TILE_MAP: u8 = 1 << 6;
const WINDOW_ENABLE: u8 = 1 << 5;
const TILE_DATA_ADDRESSING_MODE: u8 = 1 << 4;
const BG_TILE_MAP: u8 = 1 << 3;
const SPRITE_SIZE: u8 = 1 << 2;
const SPRITE_ENABLE: u8 = 1 << 1;
const BG_WINDOW_ENABLE: u8 = 1 << 0;

const LYC_EQ_LY_INT: u8 = 1 << 6;
const OAM_SCAN_INT: u8 = 1 << 5;
const VBLANK_INT: u8 = 1 << 4;
const HBLANK_INT: u8 = 1 << 3;
const LYC_EQ_LY: u8 = 1 << 2;

pub const LCD_WIDTH: usize = 160;
pub const LCD_HEIGHT: usize = 144;

/// RGB555 形式: bits 0-4=R, bits 5-9=G, bits 10-14=B（GBC ネイティブ形式）
const fn rgb555(r: u8, g: u8, b: u8) -> u16 {
    (r as u16 >> 3) | ((g as u16 >> 3) << 5) | ((b as u16 >> 3) << 10)
}

/// PPU 出力バッファ用のピクセル形式へ変換する。
/// デフォルトは RGB555、`rgb565-output` 有効時は LCD (ST7789 等) 向けの RGB565 を直接生成する。
#[inline(always)]
const fn encode_color(rgb555: u16) -> u16 {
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

/// 8bit を 2bit 間隔へ展開するテーブル（ビット b → 位置 2*b）。
/// 2 プレーン (lo, hi) から 8 ピクセル分の 2bit インデックスを `EXPAND[lo] | (EXPAND[hi] << 1)`
/// の 2 回のテーブル引きで一括パックする (512 バイト)。
const EXPAND_2BPP: [u16; 256] = {
    let mut lut = [0u16; 256];
    let mut v = 0usize;
    while v < 256 {
        let mut out = 0u16;
        let mut b = 0usize;
        while b < 8 {
            if (v & (1 << b)) != 0 {
                out |= 1u16 << (b * 2);
            }
            b += 1;
        }
        lut[v] = out;
        v += 1;
    }
    lut
};

/// DMG グリーン 4 色パレット
const DMG_PALETTE: [u16; 4] = [
    encode_color(rgb555(0xE0, 0xF8, 0xD0)),
    encode_color(rgb555(0x88, 0xC0, 0x70)),
    encode_color(rgb555(0x34, 0x68, 0x56)),
    encode_color(rgb555(0x0E, 0x18, 0x20)),
];

#[derive(Clone, Copy)]
struct SpriteData {
    x: u8,
    y: u8,
    tile_num: u8,
    flags: u8,
}

pub struct Ppu {
    /// CGB モードで動作しているか（ROM ヘッダ 0x0143 で決定）
    pub cgb_mode: bool,
    mode: Mode,
    lcdc: u8,
    stat: u8,
    scy: u8,
    scx: u8,
    ly: u8,
    lyc: u8,
    bgp: u8,
    obp0: u8,
    obp1: u8,
    wy: u8,
    wx: u8,
    /// VRAM: バンク 0 (0x8000-0x9FFF) + バンク 1 (CGB 専用)
    vram: [[u8; 0x2000]; 2],
    /// VBK (0xFF4F): 現在の VRAM バンク番号 (0 or 1)
    vbk: u8,
    oam: [u8; 0xA0],
    buffer: [u16; LCD_WIDTH * LCD_HEIGHT],
    /// 現在スキャンラインの BGP 適用前ピクセル値（スプライト優先度判定用・1行分 160B）
    bg_pixel_buffer: [u8; LCD_WIDTH],
    /// OAMScan で収集したスプライト（最大10）
    sprite_buffer: heapless::Vec<SpriteData, 10>,
    /// ウィンドウ内部 Y カウンタ（VBlank でリセット）
    window_line_counter: u8,
    cycle: u8,
    /// VBlank 割り込み要求フラグ
    pub vblank_irq: bool,
    /// STAT 割り込み要求フラグ
    pub stat_irq: bool,
    /// HBlank 突入フラグ（HBlank DMA のトリガーに使用）
    pub hblank_trigger: bool,
    /// CGB BG カラーパレット RAM (8 パレット × 4 色 × 2 バイト = 64 バイト)
    bg_palette_ram: [u8; 64],
    /// 事前変換済み CGB BG パレットキャッシュ (`0xFF69` 書込時にのみ更新)
    bg_pal_cache: [[u16; 4]; 8],
    /// BCPS (0xFF68): BG パレット仕様レジスタ（インデックス + オートインクリメント）
    bcps: u8,
    /// CGB OBJ カラーパレット RAM (8 パレット × 4 色 × 2 バイト = 64 バイト)
    obj_palette_ram: [u8; 64],
    /// 事前変換済み CGB OBJ パレットキャッシュ (`0xFF6B` 書込時にのみ更新)
    obj_pal_cache: [[u16; 4]; 8],
    /// OCPS (0xFF6A): OBJ パレット仕様レジスタ
    ocps: u8,
    /// OPRI (0xFF6C): OBJ 優先度モード (0=OAM 順, 1=X 座標順/DMG 互換)
    opri: u8,
}

impl Ppu {
    pub fn new() -> Self {
        Self {
            cgb_mode: false,
            mode: Mode::OAMScan,
            lcdc: 0,
            stat: 0,
            scy: 0,
            scx: 0,
            ly: 0,
            lyc: 0,
            bgp: 0,
            obp0: 0,
            obp1: 0,
            wy: 0,
            wx: 0,
            cycle: 20,
            vram: [[0u8; 0x2000]; 2],
            vbk: 0,
            oam: [0; 0xA0],
            buffer: [0; LCD_WIDTH * LCD_HEIGHT],
            bg_pixel_buffer: [0; LCD_WIDTH],
            sprite_buffer: heapless::Vec::new(),
            window_line_counter: 0,
            vblank_irq: false,
            stat_irq: false,
            hblank_trigger: false,
            bg_palette_ram: [0xFF; 64],
            bg_pal_cache: [[encode_color(0xFFFF); 4]; 8],
            bcps: 0,
            obj_palette_ram: [0xFF; 64],
            obj_pal_cache: [[encode_color(0xFFFF); 4]; 8],
            ocps: 0,
            opri: 0,
        }
    }

    /// スタック上に約 63KB の一時コピーを作らず、`dst` を直接初期化する。
    ///
    /// # Safety
    /// `dst` はアラインされた書き込み可能な `Ppu` 領域を指していること。
    pub unsafe fn init_in_place(dst: *mut Self) {
        unsafe {
            core::ptr::write_bytes(dst, 0, 1);
            core::ptr::addr_of_mut!((*dst).mode).write(Mode::OAMScan);
            core::ptr::addr_of_mut!((*dst).cycle).write(20);
            core::ptr::addr_of_mut!((*dst).sprite_buffer).write(heapless::Vec::new());
            core::ptr::addr_of_mut!((*dst).bg_palette_ram).write([0xFF; 64]);
            core::ptr::addr_of_mut!((*dst).bg_pal_cache).write([[encode_color(0xFFFF); 4]; 8]);
            core::ptr::addr_of_mut!((*dst).obj_palette_ram).write([0xFF; 64]);
            core::ptr::addr_of_mut!((*dst).obj_pal_cache).write([[encode_color(0xFFFF); 4]; 8]);
        }
    }

    pub fn read(&self, addr: u16) -> u8 {
        match addr {
            0x8000..=0x9FFF => {
                if self.mode == Mode::Drawing {
                    0xFF
                } else {
                    self.vram[self.vbk as usize][addr as usize & 0x1FFF]
                }
            }
            0xFE00..=0xFE9F => {
                if self.mode == Mode::Drawing || self.mode == Mode::OAMScan {
                    0xFF
                } else {
                    self.oam[addr as usize & 0xFF]
                }
            }
            0xFF40 => self.lcdc,
            0xFF41 => 0x80 | self.stat | self.mode as u8,
            0xFF42 => self.scy,
            0xFF43 => self.scx,
            0xFF44 => self.ly,
            0xFF45 => self.lyc,
            0xFF47 => self.bgp,
            0xFF48 => self.obp0,
            0xFF49 => self.obp1,
            0xFF4A => self.wy,
            0xFF4B => self.wx,
            // CGB レジスタ（DMG モードでは 0xFF を返す）
            0xFF4F => self.vbk | 0xFE, // 上位 7bit は 1 固定
            0xFF68 => self.bcps | if self.cgb_mode { 0 } else { 0xFF },
            0xFF69 => {
                if self.cgb_mode {
                    self.bg_palette_ram[(self.bcps & 0x3F) as usize]
                } else {
                    0xFF
                }
            }
            0xFF6A => self.ocps | if self.cgb_mode { 0 } else { 0xFF },
            0xFF6B => {
                if self.cgb_mode {
                    self.obj_palette_ram[(self.ocps & 0x3F) as usize]
                } else {
                    0xFF
                }
            }
            0xFF6C => self.opri | 0xFE,
            _ => 0xFF,
        }
    }

    pub fn write(&mut self, addr: u16, val: u8) {
        match addr {
            0x8000..=0x9FFF => {
                if self.mode != Mode::Drawing {
                    self.vram[self.vbk as usize][addr as usize & 0x1FFF] = val;
                }
            }
            0xFE00..=0xFE9F => {
                if self.mode != Mode::Drawing && self.mode != Mode::OAMScan {
                    self.oam[addr as usize & 0xFF] = val;
                }
            }
            0xFF40 => self.lcdc = val,
            0xFF41 => self.stat = (self.stat & LYC_EQ_LY) | (val & 0xF8),
            0xFF42 => self.scy = val,
            0xFF43 => self.scx = val,
            0xFF44 => {}
            0xFF45 => self.lyc = val,
            0xFF47 => self.bgp = val,
            0xFF48 => self.obp0 = val,
            0xFF49 => self.obp1 = val,
            0xFF46 => {} // DMA転送はMMU側で処理済み
            0xFF4A => self.wy = val,
            0xFF4B => self.wx = val,
            // CGB レジスタ
            0xFF4F => {
                if self.cgb_mode {
                    self.vbk = val & 0x01;
                }
            }
            0xFF68 => {
                if self.cgb_mode {
                    self.bcps = val & 0xBF; // bit6 は書き込み可（オートインクリメント）
                }
            }
            0xFF69 => {
                if self.cgb_mode {
                    let idx = (self.bcps & 0x3F) as usize;
                    self.bg_palette_ram[idx] = val;
                    let base = idx & !1;
                    let raw = u16::from_le_bytes([
                        self.bg_palette_ram[base],
                        self.bg_palette_ram[base + 1],
                    ]);
                    self.bg_pal_cache[idx >> 3][(idx >> 1) & 3] = encode_color(raw);
                    if self.bcps & 0x80 != 0 {
                        self.bcps = (self.bcps & 0x80) | ((idx as u8 + 1) & 0x3F);
                    }
                }
            }
            0xFF6A => {
                if self.cgb_mode {
                    self.ocps = val & 0xBF;
                }
            }
            0xFF6B => {
                if self.cgb_mode {
                    let idx = (self.ocps & 0x3F) as usize;
                    self.obj_palette_ram[idx] = val;
                    let base = idx & !1;
                    let raw = u16::from_le_bytes([
                        self.obj_palette_ram[base],
                        self.obj_palette_ram[base + 1],
                    ]);
                    self.obj_pal_cache[idx >> 3][(idx >> 1) & 3] = encode_color(raw);
                    if self.ocps & 0x80 != 0 {
                        self.ocps = (self.ocps & 0x80) | ((idx as u8 + 1) & 0x3F);
                    }
                }
            }
            0xFF6C => {
                if self.cgb_mode {
                    self.opri = val & 0x01;
                }
            }
            _ => {}
        }
    }

    /// 8 ピクセル分のタイル行を境界チェックなし・全 4 色単色即塗り＋2bpp LUT 展開で書き出す。
    /// 固定長 `[u8; 8]` / `[u16; 8]` へ一括代入することで 32bit ARM でも 32bit ストア結合を誘発する。
    #[inline(always)]
    fn write_tile8(
        dst_buf: &mut [u16],
        dst_px: &mut [u8],
        lo: u8,
        hi: u8,
        pal: &[u16; 4],
        prio_bit: u8,
        h_flip: bool,
    ) {
        let b: &mut [u16; 8] = (&mut dst_buf[..8]).try_into().unwrap();
        let p: &mut [u8; 8] = (&mut dst_px[..8]).try_into().unwrap();
        // lo, hi が共に 0x00 または 0xFF なら全 8px が同一色 (色 0..=3) のため一括塗りつぶし
        if (lo.wrapping_add(1) | hi.wrapping_add(1)) <= 1 {
            let px = (lo & 1) | ((hi & 1) << 1);
            *p = [px | prio_bit; 8];
            *b = [pal[px as usize]; 8];
            return;
        }
        let packed = (EXPAND_2BPP[lo as usize] | (EXPAND_2BPP[hi as usize] << 1)) as usize;
        let (p0, p1, p2, p3, p4, p5, p6, p7) = if !h_flip {
            (
                packed >> 14,
                (packed >> 12) & 3,
                (packed >> 10) & 3,
                (packed >> 8) & 3,
                (packed >> 6) & 3,
                (packed >> 4) & 3,
                (packed >> 2) & 3,
                packed & 3,
            )
        } else {
            (
                packed & 3,
                (packed >> 2) & 3,
                (packed >> 4) & 3,
                (packed >> 6) & 3,
                (packed >> 8) & 3,
                (packed >> 10) & 3,
                (packed >> 12) & 3,
                packed >> 14,
            )
        };
        *p = [
            p0 as u8 | prio_bit,
            p1 as u8 | prio_bit,
            p2 as u8 | prio_bit,
            p3 as u8 | prio_bit,
            p4 as u8 | prio_bit,
            p5 as u8 | prio_bit,
            p6 as u8 | prio_bit,
            p7 as u8 | prio_bit,
        ];
        *b = [
            pal[p0], pal[p1], pal[p2], pal[p3], pal[p4], pal[p5], pal[p6], pal[p7],
        ];
    }

    #[inline(always)]
    fn fetch_cgb_bg_tile(
        &self,
        tile_addr: usize,
        pixel_row: u8,
        unsigned_tiles: bool,
    ) -> (u8, u8, [u16; 4], u8, bool) {
        let raw_idx = self.vram[0][tile_addr];
        let tile_idx = if unsigned_tiles {
            raw_idx as usize
        } else {
            (0x100i16 + (raw_idx as i8) as i16) as usize
        };
        let attrs = self.vram[1][tile_addr];
        let pal = self.bg_pal_cache[(attrs & 0x07) as usize];
        let vram_bank = ((attrs >> 3) & 0x01) as usize;
        let h_flip = attrs & 0x20 != 0;
        let v_flip = attrs & 0x40 != 0;
        let prio_bit = attrs & 0x80;
        let r = if v_flip { 7 - pixel_row } else { pixel_row } as usize;
        let taddr = ((tile_idx << 4) | (r << 1)) & 0x1FFF;
        (self.vram[vram_bank][taddr], self.vram[vram_bank][taddr + 1], pal, prio_bit, h_flip)
    }

    #[inline(always)]
    fn fetch_dmg_bg_tile(&self, tile_addr: usize, row_offset: usize, unsigned_tiles: bool) -> (u8, u8) {
        let raw_idx = self.vram[0][tile_addr];
        let tile_idx = if unsigned_tiles {
            raw_idx as usize
        } else {
            (0x100i16 + (raw_idx as i8) as i16) as usize
        };
        let taddr = ((tile_idx << 4) | row_offset) & 0x1FFF;
        (self.vram[0][taddr], self.vram[0][taddr + 1])
    }

    fn render_bg(&mut self) {
        // DMG のみ: LCDC bit0=0 で BG 無効（白画面）。
        // CGB では bit0=0 は "BG master priority 無効" であり BG は普通に描画する。
        // スプライトとの優先度は render_sprites 側で bit0 を見て制御する。
        if self.lcdc & BG_WINDOW_ENABLE == 0 && !self.cgb_mode {
            self.bg_pixel_buffer.fill(0);
            return;
        }
        let y = self.ly.wrapping_add(self.scy);
        let tile_map_base = if self.lcdc & BG_TILE_MAP != 0 { 0x1C00 } else { 0x1800 };
        let tile_row_base = tile_map_base + (((y >> 3) as usize) << 5);
        let pixel_row = y & 7;
        let unsigned_tiles = self.lcdc & TILE_DATA_ADDRESSING_MODE != 0;
        let line_base = LCD_WIDTH * self.ly as usize;
        let fine_x = (self.scx & 7) as usize;
        let mut tile_col = (self.scx >> 3) as usize;

        if self.cgb_mode {
            let mut i = 0usize;
            if fine_x != 0 {
                let lead = 8 - fine_x;
                let (lo, hi, pal, prio_bit, h_flip) =
                    self.fetch_cgb_bg_tile(tile_row_base + tile_col, pixel_row, unsigned_tiles);
                for k in 0..lead {
                    let col = fine_x + k;
                    let shift = if h_flip { col } else { 7 - col };
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    self.bg_pixel_buffer[k] = pixel | prio_bit;
                    self.buffer[line_base + k] = pal[pixel as usize];
                }
                i = lead;
                tile_col = (tile_col + 1) & 31;
            }
            while i + 8 <= LCD_WIDTH {
                let (lo, hi, pal, prio_bit, h_flip) =
                    self.fetch_cgb_bg_tile(tile_row_base + tile_col, pixel_row, unsigned_tiles);
                Self::write_tile8(
                    &mut self.buffer[line_base + i..],
                    &mut self.bg_pixel_buffer[i..],
                    lo,
                    hi,
                    &pal,
                    prio_bit,
                    h_flip,
                );
                i += 8;
                tile_col = (tile_col + 1) & 31;
            }
            if i < LCD_WIDTH {
                let tail = LCD_WIDTH - i;
                let (lo, hi, pal, prio_bit, h_flip) =
                    self.fetch_cgb_bg_tile(tile_row_base + tile_col, pixel_row, unsigned_tiles);
                for k in 0..tail {
                    let shift = if h_flip { k } else { 7 - k };
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    let px_x = i + k;
                    self.bg_pixel_buffer[px_x] = pixel | prio_bit;
                    self.buffer[line_base + px_x] = pal[pixel as usize];
                }
            }
        } else {
            let dmg_pal = [
                DMG_PALETTE[(self.bgp & 0b11) as usize],
                DMG_PALETTE[((self.bgp >> 2) & 0b11) as usize],
                DMG_PALETTE[((self.bgp >> 4) & 0b11) as usize],
                DMG_PALETTE[((self.bgp >> 6) & 0b11) as usize],
            ];
            let r = (pixel_row as usize) << 1;
            let mut i = 0usize;
            if fine_x != 0 {
                let lead = 8 - fine_x;
                let (lo, hi) = self.fetch_dmg_bg_tile(tile_row_base + tile_col, r, unsigned_tiles);
                for k in 0..lead {
                    let shift = 7 - (fine_x + k);
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    self.bg_pixel_buffer[k] = pixel;
                    self.buffer[line_base + k] = dmg_pal[pixel as usize];
                }
                i = lead;
                tile_col = (tile_col + 1) & 31;
            }
            while i + 8 <= LCD_WIDTH {
                let (lo, hi) = self.fetch_dmg_bg_tile(tile_row_base + tile_col, r, unsigned_tiles);
                Self::write_tile8(
                    &mut self.buffer[line_base + i..],
                    &mut self.bg_pixel_buffer[i..],
                    lo,
                    hi,
                    &dmg_pal,
                    0,
                    false,
                );
                i += 8;
                tile_col = (tile_col + 1) & 31;
            }
            if i < LCD_WIDTH {
                let tail = LCD_WIDTH - i;
                let (lo, hi) = self.fetch_dmg_bg_tile(tile_row_base + tile_col, r, unsigned_tiles);
                for k in 0..tail {
                    let shift = 7 - k;
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    let px_x = i + k;
                    self.bg_pixel_buffer[px_x] = pixel;
                    self.buffer[line_base + px_x] = dmg_pal[pixel as usize];
                }
            }
        }
    }

    fn collect_sprites(&mut self) {
        self.sprite_buffer.clear();
        if self.lcdc & SPRITE_ENABLE == 0 {
            return;
        }
        let sprite_height: u8 = if self.lcdc & SPRITE_SIZE != 0 { 16 } else { 8 };
        let ly_plus16 = self.ly.wrapping_add(16);
        for i in 0..40usize {
            let base = i * 4;
            let y = self.oam[base];
            // y <= ly + 16 < y + sprite_height  ⇔  (ly + 16) - y < sprite_height (y == 0 は非表示)
            if y != 0 && ly_plus16.wrapping_sub(y) < sprite_height && y <= ly_plus16 {
                let x = self.oam[base + 1];
                let tile_num = self.oam[base + 2];
                let flags = self.oam[base + 3];
                let _ = self.sprite_buffer.push(SpriteData { x, y, tile_num, flags });
                if self.sprite_buffer.len() >= 10 {
                    break;
                }
            }
        }
        // OPRI=0 (CGB デフォルト): OAM インデックス順（既に昇順なのでソート不要）
        // OPRI=1 または DMG: X 座標優先、同値は OAM 順。
        // 既に OAM 昇順で収集済みのため、最大 10 要素への安定挿入ソートで pdqsort 呼出を避ける。
        let len = self.sprite_buffer.len();
        if !(self.cgb_mode && self.opri == 0) && len > 1 {
            let buf = self.sprite_buffer.as_mut_slice();
            for i in 1..len {
                let key = buf[i];
                let mut j = i;
                while j > 0 && buf[j - 1].x > key.x {
                    buf[j] = buf[j - 1];
                    j -= 1;
                }
                buf[j] = key;
            }
        }
    }

    fn render_sprites(&mut self) {
        if self.lcdc & SPRITE_ENABLE == 0 || self.sprite_buffer.is_empty() {
            return;
        }
        let sprite_height: u8 = if self.lcdc & SPRITE_SIZE != 0 { 16 } else { 8 };
        let line_base = LCD_WIDTH * self.ly as usize;
        let bg_master_prio = self.lcdc & BG_WINDOW_ENABLE != 0;
        // 160 ピクセル分の解決済みビットセット (32bit ARM でも 1 命令シフトできる [u32; 5] = 160bit)
        let mut resolved = [0u32; 5];

        for i in 0..self.sprite_buffer.len() {
            let s = &self.sprite_buffer[i];
            // 画面外 (x == 0 または x >= 168) は 10 枚上限には数えるが描画不要のため即スキップ
            if s.x == 0 || s.x >= 168 {
                continue;
            }
            let screen_x = s.x.wrapping_sub(8);
            let screen_y = s.y.wrapping_sub(16);
            let y_flip = s.flags & 0x40 != 0;
            let x_flip = s.flags & 0x20 != 0;
            let oam_bg_priority = s.flags & 0x80 != 0;

            let cgb_palette_num = (s.flags & 0x07) as usize;
            let vram_bank = if self.cgb_mode { ((s.flags >> 3) & 0x01) as usize } else { 0 };

            let row = self.ly.wrapping_sub(screen_y);
            let tile_row = if y_flip { sprite_height - 1 - row } else { row };

            let tile_num = if sprite_height == 16 {
                if tile_row < 8 { s.tile_num & 0xFE } else { s.tile_num | 0x01 }
            } else {
                s.tile_num
            };
            let effective_row = (tile_row & 7) as usize;
            let taddr = (((tile_num as usize) << 4) | (effective_row << 1)) & 0x1FFF;
            let lo = self.vram[vram_bank][taddr];
            let hi = self.vram[vram_bank][taddr + 1];
            if (lo | hi) == 0 {
                continue; // この行は全ピクセル透明
            }

            let pal = if self.cgb_mode {
                self.obj_pal_cache[cgb_palette_num]
            } else {
                let p = if s.flags & 0x10 != 0 { self.obp1 } else { self.obp0 };
                [
                    0,
                    DMG_PALETTE[((p >> 2) & 0b11) as usize],
                    DMG_PALETTE[((p >> 4) & 0b11) as usize],
                    DMG_PALETTE[((p >> 6) & 0b11) as usize],
                ]
            };

            let packed = (EXPAND_2BPP[lo as usize] | (EXPAND_2BPP[hi as usize] << 1)) as usize;
            let col_start = 8u8.saturating_sub(s.x);
            let col_end = (168 - s.x).min(8);
            for col in col_start..col_end {
                let px_u = screen_x.wrapping_add(col) as usize;
                let word = px_u >> 5;
                let bit = 1u32 << (px_u & 31);
                if (resolved[word] & bit) != 0 {
                    continue;
                }
                let shift = if x_flip { (col as usize) << 1 } else { (7 - col as usize) << 1 };
                let pixel = (packed >> shift) & 3;
                if pixel == 0 {
                    continue;
                }
                resolved[word] |= bit;

                let buf_idx = line_base + px_u;
                let bg_px = self.bg_pixel_buffer[px_u];
                let bg_opaque = (bg_px & 0x03) != 0;

                let hidden = if self.cgb_mode {
                    bg_master_prio && (oam_bg_priority || (bg_px & 0x80 != 0)) && bg_opaque
                } else {
                    oam_bg_priority && bg_opaque
                };
                if hidden {
                    continue;
                }

                self.buffer[buf_idx] = pal[pixel];
            }
        }
    }

    fn render_window(&mut self) {
        // DMG のみ: BG_WINDOW_ENABLE(bit0)=0 でウィンドウも無効。
        // CGB では bit0=0 でもウィンドウは描画される（スプライト優先度のみ変わる）。
        if self.lcdc & WINDOW_ENABLE == 0 {
            return;
        }
        if self.lcdc & BG_WINDOW_ENABLE == 0 && !self.cgb_mode {
            return;
        }
        if self.ly < self.wy {
            return;
        }
        let win_x_start = self.wx.saturating_sub(7) as usize;
        if win_x_start >= LCD_WIDTH {
            return;
        }
        let tile_map_base = if self.lcdc & WINDOW_TILE_MAP != 0 { 0x1C00 } else { 0x1800 };
        let tile_row_base = tile_map_base + (((self.window_line_counter >> 3) as usize) << 5);
        let pixel_row = self.window_line_counter & 7;
        let unsigned_tiles = self.lcdc & TILE_DATA_ADDRESSING_MODE != 0;
        let line_base = LCD_WIDTH * self.ly as usize;

        if self.cgb_mode {
            let mut i = win_x_start;
            let mut tile_col = 0usize;
            while i + 8 <= LCD_WIDTH {
                let (lo, hi, pal, prio_bit, h_flip) =
                    self.fetch_cgb_bg_tile(tile_row_base + tile_col, pixel_row, unsigned_tiles);
                Self::write_tile8(
                    &mut self.buffer[line_base + i..],
                    &mut self.bg_pixel_buffer[i..],
                    lo,
                    hi,
                    &pal,
                    prio_bit,
                    h_flip,
                );
                i += 8;
                tile_col += 1;
            }
            if i < LCD_WIDTH {
                let tail = LCD_WIDTH - i;
                let (lo, hi, pal, prio_bit, h_flip) =
                    self.fetch_cgb_bg_tile(tile_row_base + tile_col, pixel_row, unsigned_tiles);
                for k in 0..tail {
                    let shift = if h_flip { k } else { 7 - k };
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    let px_x = i + k;
                    self.bg_pixel_buffer[px_x] = pixel | prio_bit;
                    self.buffer[line_base + px_x] = pal[pixel as usize];
                }
            }
        } else {
            let dmg_pal = [
                DMG_PALETTE[(self.bgp & 0b11) as usize],
                DMG_PALETTE[((self.bgp >> 2) & 0b11) as usize],
                DMG_PALETTE[((self.bgp >> 4) & 0b11) as usize],
                DMG_PALETTE[((self.bgp >> 6) & 0b11) as usize],
            ];
            let r = (pixel_row as usize) << 1;
            let mut i = win_x_start;
            let mut tile_col = 0usize;
            while i + 8 <= LCD_WIDTH {
                let (lo, hi) =
                    self.fetch_dmg_bg_tile(tile_row_base + tile_col, r, unsigned_tiles);
                Self::write_tile8(
                    &mut self.buffer[line_base + i..],
                    &mut self.bg_pixel_buffer[i..],
                    lo,
                    hi,
                    &dmg_pal,
                    0,
                    false,
                );
                i += 8;
                tile_col += 1;
            }
            if i < LCD_WIDTH {
                let tail = LCD_WIDTH - i;
                let (lo, hi) =
                    self.fetch_dmg_bg_tile(tile_row_base + tile_col, r, unsigned_tiles);
                for k in 0..tail {
                    let shift = 7 - k;
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    let px_x = i + k;
                    self.bg_pixel_buffer[px_x] = pixel;
                    self.buffer[line_base + px_x] = dmg_pal[pixel as usize];
                }
            }
        }
        self.window_line_counter += 1;
    }

    fn check_lyc_eq_ly(&mut self) {
        if self.ly == self.lyc {
            self.stat |= LYC_EQ_LY;
        } else {
            self.stat &= !LYC_EQ_LY;
        }
    }

    /// 次の PPU モード遷移（描画/HBlank/VBlank 境界）までの通常 M-cycle 数。LCD 無効時は `u32::MAX`。
    #[inline(always)]
    pub fn cycles_to_next_event(&self) -> u32 {
        if self.lcdc & PPU_ENABLE == 0 {
            u32::MAX
        } else {
            self.cycle as u32
        }
    }

    /// `n` 通常 M-cycle 進める（呼び出し側は `n <= cycles_to_next_event()` を保証すること）。
    /// フレーム完成 (VSync) で true を返す。
    #[inline(always)]
    pub fn advance(&mut self, n: u32) -> bool {
        if n == 0 || self.lcdc & PPU_ENABLE == 0 {
            return false;
        }
        if n < self.cycle as u32 {
            self.cycle -= n as u8;
            return false;
        }
        self.cycle = 1;
        self.emulate_cycle()
    }

    #[inline(always)]
    pub fn emulate_cycle(&mut self) -> bool {
        if self.lcdc & PPU_ENABLE == 0 {
            return false;
        }

        self.cycle -= 1;
        if self.cycle > 0 {
            return false;
        }

        let mut is_vsync = false;

        match self.mode {
            Mode::HBlank => {
                self.ly += 1;
                if self.ly < 144 {
                    self.mode = Mode::OAMScan;
                    self.cycle = 20;
                    if self.stat & OAM_SCAN_INT != 0 {
                        self.stat_irq = true;
                    }
                } else {
                    self.mode = Mode::VBlank;
                    self.cycle = 114;
                    self.window_line_counter = 0;
                    self.vblank_irq = true;
                    if self.stat & VBLANK_INT != 0 {
                        self.stat_irq = true;
                    }
                }
                self.check_lyc_eq_ly();
                if self.ly == self.lyc && self.stat & LYC_EQ_LY_INT != 0 {
                    self.stat_irq = true;
                }
            }
            Mode::VBlank => {
                self.ly += 1;
                if self.ly > 153 {
                    self.ly = 0;
                    self.mode = Mode::OAMScan;
                    self.cycle = 20;
                    is_vsync = true;
                    if self.stat & OAM_SCAN_INT != 0 {
                        self.stat_irq = true;
                    }
                } else {
                    self.cycle = 114;
                }
                self.check_lyc_eq_ly();
                if self.ly == self.lyc && self.stat & LYC_EQ_LY_INT != 0 {
                    self.stat_irq = true;
                }
            }
            Mode::OAMScan => {
                self.collect_sprites();
                self.mode = Mode::Drawing;
                self.cycle = 43;
            }
            Mode::Drawing => {
                self.render_bg();
                self.render_window();
                self.render_sprites();
                self.mode = Mode::HBlank;
                self.cycle = 51;
                self.hblank_trigger = true;
                if self.stat & HBLANK_INT != 0 {
                    self.stat_irq = true;
                }
            }
        }

        is_vsync
    }

    pub fn pixel_buffer(&self) -> &[u16] {
        &self.buffer
    }

    /// 現在の PPU モードで OAM へ書き込み可能か（Drawing / OAMScan 中は不可）。
    #[inline(always)]
    pub fn can_write_oam(&self) -> bool {
        self.mode != Mode::Drawing && self.mode != Mode::OAMScan
    }

    /// OAM DMA (0xFF46) 用に 160 バイトを一括コピーする（呼び出し側で `can_write_oam()` を確認済みであること）。
    #[inline(always)]
    pub fn oam_dma_copy_from(&mut self, src: &[u8]) {
        self.oam.copy_from_slice(&src[..0xA0]);
    }

    /// デバッグ用: 現在の LCDC 値。
    pub fn lcdc(&self) -> u8 {
        self.lcdc
    }

    /// デバッグ用: BG カラーパレット `idx` (0-7) の色 0 (RGB555 raw)。
    pub fn bg_palette_color0(&self, idx: usize) -> u16 {
        let base = idx * 8;
        self.bg_palette_ram[base] as u16 | ((self.bg_palette_ram[base + 1] as u16) << 8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `write_tile8`（無地ファストパス＋2bpp LUT 展開）が全 256×256 `(lo, hi)` ×
    /// `h_flip` × `prio_bit` についてナイーブ実装とビット完全一致することを網羅検証する。
    #[test]
    fn write_tile8_matches_reference_exhaustive() {
        let pal = [0x1111u16, 0x2222, 0x3333, 0x4444];
        for prio_bit in [0x00u8, 0x80] {
            for h_flip in [false, true] {
                for lo in 0u8..=255 {
                    for hi in 0u8..=255 {
                        let mut got_buf = [0xFFFFu16; 8];
                        let mut got_px = [0xFFu8; 8];
                        Ppu::write_tile8(
                            &mut got_buf,
                            &mut got_px,
                            lo,
                            hi,
                            &pal,
                            prio_bit,
                            h_flip,
                        );

                        let mut exp_buf = [0u16; 8];
                        let mut exp_px = [0u8; 8];
                        for col in 0..8usize {
                            let shift = if h_flip { col } else { 7 - col };
                            let px = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                            exp_px[col] = px | prio_bit;
                            exp_buf[col] = pal[px as usize];
                        }
                        assert_eq!(got_buf, exp_buf, "buf mismatch lo={lo:#04x} hi={hi:#04x} h_flip={h_flip}");
                        assert_eq!(got_px, exp_px, "px mismatch lo={lo:#04x} hi={hi:#04x} h_flip={h_flip}");
                    }
                }
            }
        }
    }

    /// スキャンライン共有 `bg_pixel_buffer` が複数ラインにまたがる BG・Window・Sprite の
    /// 優先度判定で前ラインの値を漏らさず正しく描画できることを DMG / CGB 両方で検証する。
    #[test]
    fn scanline_bg_window_sprite_priority_dmg_and_cgb() {
        // --- DMG テスト ---
        let mut ppu = Ppu::new();
        ppu.write(0xFF40, PPU_ENABLE | TILE_DATA_ADDRESSING_MODE | BG_WINDOW_ENABLE | SPRITE_ENABLE | WINDOW_ENABLE);
        ppu.write(0xFF47, 0xE4); // BGP: 0->0, 1->1, 2->2, 3->3
        ppu.write(0xFF48, 0xE4); // OBP0
        ppu.write(0xFF4A, 1);    // WY = 1 (line 1 から Window 有効)
        ppu.write(0xFF4B, 15);   // WX = 15 (x = 8 から Window)

        // タイル 0: 無地 (全 0)
        // タイル 1: 全行カラー 1 (lo=0xFF, hi=0x00)
        // タイル 2: 全行カラー 2 (lo=0x00, hi=0xFF)
        for row in 0..8u16 {
            ppu.write(0x8010 + row * 2, 0xFF);
            ppu.write(0x8010 + row * 2 + 1, 0x00);
            ppu.write(0x8020 + row * 2, 0x00);
            ppu.write(0x8020 + row * 2 + 1, 0xFF);
        }
        // BG マップ行 0: x=0..8 はタイル 1 (不透明)、x=8..16 はタイル 0 (色 0)
        ppu.write(0x9800, 1);
        ppu.write(0x9801, 0);
        // Window (同じ 0x9800 マップを使用、x=8..16 にタイル 1 が乗る)

        // スプライト 0: x=0..8, y=0..8, タイル 2, BG 背面優先度 (0x80)
        // (Ppu::new() 初期モードは OAMScan のため oam へ直接配置)
        ppu.oam[0..4].copy_from_slice(&[16, 8, 2, 0x80]);

        // スプライト 1: x=8..16, y=0..8, タイル 2, BG 背面優先度 (0x80)
        ppu.oam[4..8].copy_from_slice(&[16, 16, 2, 0x80]);

        // 2 ラインぶん進める (1 ライン = 114 M-cycles)
        for _ in 0..(114 * 2) {
            ppu.emulate_cycle();
        }

        let buf = ppu.pixel_buffer();
        // Line 0: x=0..8 は BG(色1) がスプライト(背面優先)に勝つ
        assert_eq!(buf[0], DMG_PALETTE[1]);
        // Line 0: x=8..16 は BG が色 0 なのでスプライト(色2)が見える
        assert_eq!(buf[8], DMG_PALETTE[2]);
        // Line 1: x=8..16 は Window(タイル1=色1) が上書きするためスプライトは隠れる
        assert_eq!(buf[LCD_WIDTH + 8], DMG_PALETTE[1]);

        // --- CGB テスト: BG 属性 bit7 優先度 ---
        let mut cgb = Ppu::new();
        cgb.cgb_mode = true;
        cgb.write(0xFF40, PPU_ENABLE | TILE_DATA_ADDRESSING_MODE | BG_WINDOW_ENABLE | SPRITE_ENABLE);
        // BG パレット 0: 色0=0x0000, 色1=0x001F (赤)
        cgb.write(0xFF68, 0x80);
        for b in [0x00, 0x00, 0x1F, 0x00, 0xE0, 0x03, 0x00, 0x7C] {
            cgb.write(0xFF69, b);
        }
        // OBJ パレット 0: 色0=0x0000, 色1=0x7C00 (青)
        cgb.write(0xFF6A, 0x80);
        for b in [0x00, 0x00, 0x00, 0x7C, 0xE0, 0x03, 0x1F, 0x00] {
            cgb.write(0xFF6B, b);
        }
        // タイル 1 = 全カラー 1
        for row in 0..8u16 {
            cgb.write(0x8010 + row * 2, 0xFF);
        }
        // 行 0 のタイル (0,0) に BG 優先度 bit7=1 を設定、行 1 相当のタイル (0,1) は bit7=0
        cgb.write(0x9800, 1);
        cgb.write(0x9820, 1);
        cgb.write(0xFF4F, 1); // VRAM バンク 1 (属性)
        cgb.write(0x9800, 0x80); // タイル行 0: BG 優先
        cgb.write(0x9820, 0x00); // タイル行 1: 通常
        cgb.write(0xFF4F, 0);

        // スプライト (x=0..8, y=0..8 と y=8..16 に前面スプライト)
        cgb.oam[0..4].copy_from_slice(&[16, 8, 1, 0x00]);
        cgb.oam[4..8].copy_from_slice(&[24, 8, 1, 0x00]);

        for _ in 0..(114 * 9) {
            cgb.emulate_cycle();
        }
        let cgb_buf = cgb.pixel_buffer();
        // Line 0 (y=0): BG 属性 bit7=1 により BG(赤) が前面スプライト(青)に勝つ
        assert_eq!(cgb_buf[0], encode_color(0x001F));
        // Line 8 (y=8): BG 属性 bit7=0 により前面スプライト(青)が勝つ（前ラインの bit7 が漏れていないこと）
        assert_eq!(cgb_buf[LCD_WIDTH * 8], encode_color(0x7C00));
    }

    #[test]
    fn ppu_size_reflects_scanline_bg_buffer() {
        // フルフレーム bg_pixel_buffer (23KB) 削除により Ppu 全体は 68KB 未満に収まる
        assert!(core::mem::size_of::<Ppu>() < 68 * 1024);
    }

    /// `scx = 0..=255` 全 256 通りについて、DMG / CGB それぞれの `render_bg` が
    /// 1 ピクセルずつのリファレンス実装（ラップアラウンド・h_flip・全4色単色含む）と
    /// 完全に一致することを網羅検証する。
    #[test]
    fn render_bg_all_scx_matches_reference() {
        for cgb_mode in [false, true] {
            let mut ppu = Ppu::new();
            ppu.cgb_mode = cgb_mode;
            ppu.write(0xFF40, PPU_ENABLE | TILE_DATA_ADDRESSING_MODE | BG_WINDOW_ENABLE);
            ppu.write(0xFF47, 0xE4);

            if cgb_mode {
                ppu.write(0xFF68, 0x80);
                for p in 0..8u16 {
                    for c in 0..4u16 {
                        let rgb = ((p * 3 + c) & 0x1F) | (((c * 7) & 0x1F) << 5) | (((p * 4) & 0x1F) << 10);
                        ppu.write(0xFF69, rgb as u8);
                        ppu.write(0xFF69, (rgb >> 8) as u8);
                    }
                }
            }

            // タイル 0..=5: 単色 4 種 + 非対称柄 2 種
            let tile_rows: [(u8, u8); 6] = [
                (0x00, 0x00), // 単色 0
                (0xFF, 0x00), // 単色 1
                (0x00, 0xFF), // 単色 2
                (0xFF, 0xFF), // 単色 3
                (0xB3, 0x6C), // 非対称柄 A
                (0x1D, 0xE2), // 非対称柄 B
            ];
            for (t, &(lo, hi)) in tile_rows.iter().enumerate() {
                ppu.vram[0][t * 16] = lo;
                ppu.vram[0][t * 16 + 1] = hi;
                ppu.vram[1][t * 16] = hi;
                ppu.vram[1][t * 16 + 1] = lo;
            }
            for col in 0..32usize {
                ppu.vram[0][0x1800 + col] = (col % 6) as u8;
                // 属性: パレット・VRAMバンク・HFlip・優先度を混ぜる
                ppu.vram[1][0x1800 + col] =
                    ((col & 7) as u8) | (((col & 1) as u8) << 3) | (((col & 2) as u8) << 4) | (((col & 4) as u8) << 5);
            }

            let dmg_pal = [DMG_PALETTE[0], DMG_PALETTE[1], DMG_PALETTE[2], DMG_PALETTE[3]];
            for scx in 0u8..=255 {
                ppu.scx = scx;
                ppu.ly = 0;
                ppu.render_bg();

                for i in 0..LCD_WIDTH {
                    let x = (i as u8).wrapping_add(scx);
                    let tile_addr = 0x1800 + ((x >> 3) as usize);
                    let tile_idx = ppu.vram[0][tile_addr] as usize;
                    let (lo, hi, pal, prio_bit, h_flip) = if cgb_mode {
                        let attrs = ppu.vram[1][tile_addr];
                        let bank = ((attrs >> 3) & 1) as usize;
                        let taddr = tile_idx << 4;
                        (
                            ppu.vram[bank][taddr],
                            ppu.vram[bank][taddr + 1],
                            ppu.bg_pal_cache[(attrs & 7) as usize],
                            attrs & 0x80,
                            attrs & 0x20 != 0,
                        )
                    } else {
                        let taddr = tile_idx << 4;
                        (ppu.vram[0][taddr], ppu.vram[0][taddr + 1], dmg_pal, 0, false)
                    };
                    let col = (x & 7) as usize;
                    let shift = if h_flip { col } else { 7 - col };
                    let px = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    assert_eq!(ppu.buffer[i], pal[px as usize], "cgb={cgb_mode} scx={scx} i={i}");
                    assert_eq!(ppu.bg_pixel_buffer[i], px | prio_bit, "cgb={cgb_mode} scx={scx} i={i}");
                }
            }
        }
    }

    /// 挿入ソート化した `collect_sprites` が DMG 仕様の「X 座標昇順、同値は OAM 昇順」と
    /// 10 個上限・`SPRITE_ENABLE=0` 早期スキップを正しく守ること、および WRAM からの
    /// 一括 OAM DMA (`0xFF46`) が正しく転送されることを検証する。
    #[test]
    fn sprite_insertion_sort_stability_and_oam_dma_bulk_copy() {
        use crate::bootrom::Bootrom;
        use crate::mmu::Mmu;
        use crate::platform::NullCartridge;

        let mut ppu = Ppu::new();
        ppu.write(0xFF40, PPU_ENABLE | SPRITE_ENABLE);
        // 12 個配置（うち先頭 10 個のみ収集）。同一 X 座標のペアで tile_num により OAM 順を確認
        let entries: [(u8, u8, u8); 12] = [
            (16, 40, 10),
            (16, 20, 11),
            (16, 20, 12), // X=20 で 2 番目
            (16, 10, 13),
            (16, 40, 14), // X=40 で 2 番目
            (16, 20, 15), // X=20 で 3 番目
            (16, 30, 16),
            (16, 10, 17), // X=10 で 2 番目
            (16, 50, 18),
            (16, 5, 19),
            (16, 1, 20),  // 11 個目: 10 個上限で無視されるべき
            (16, 2, 21),  // 12 個目: 無視
        ];
        for (i, &(y, x, tile)) in entries.iter().enumerate() {
            ppu.oam[i * 4..i * 4 + 4].copy_from_slice(&[y, x, tile, 0]);
        }
        ppu.ly = 0;
        ppu.collect_sprites();

        let got: Vec<(u8, u8)> = ppu.sprite_buffer.iter().map(|s| (s.x, s.tile_num)).collect();
        assert_eq!(
            got,
            vec![
                (5, 19),
                (10, 13),
                (10, 17),
                (20, 11),
                (20, 12),
                (20, 15),
                (30, 16),
                (40, 10),
                (40, 14),
                (50, 18),
            ]
        );

        // SPRITE_ENABLE=0 では即座に空になること
        ppu.write(0xFF40, PPU_ENABLE);
        ppu.collect_sprites();
        assert!(ppu.sprite_buffer.is_empty());

        // WRAM からの OAM DMA (0xFF46) 一括転送検証（HBlank 状態で実施）
        let mut mmu = Mmu::new(Bootrom::disabled(), NullCartridge);
        mmu.ppu.write(0xFF40, PPU_ENABLE);
        for _ in 0..64 {
            mmu.ppu.emulate_cycle(); // OAMScan(20) + Drawing(43) → HBlank へ
        }
        for i in 0..0xA0u16 {
            mmu.write(0xC200 + i, (i as u8).wrapping_mul(3).wrapping_add(7));
        }
        mmu.write(0xFF46, 0xC2);
        for i in 0..0xA0u16 {
            assert_eq!(mmu.read(0xFE00 + i), (i as u8).wrapping_mul(3).wrapping_add(7));
        }
    }

    /// `render_window` の端数ループ分離が、DMG/CGB の全 `wx ∈ 0..=170` について
    /// 1 ピクセル単位リファレンスと完全一致することを検証する。
    #[test]
    fn render_window_all_wx_matches_reference() {
        for cgb_mode in [false, true] {
            let mut ppu = Ppu::new();
            ppu.cgb_mode = cgb_mode;
            ppu.write(0xFF40, PPU_ENABLE | WINDOW_ENABLE | BG_WINDOW_ENABLE | TILE_DATA_ADDRESSING_MODE);
            ppu.write(0xFF47, 0xE4);
            ppu.write(0xFF4A, 0); // WY=0

            // 8 種のタイルデータ（単色4種 + 非単色4種）
            for t in 0..8usize {
                let (lo, hi) = match t {
                    0 => (0x00, 0x00),
                    1 => (0xFF, 0x00),
                    2 => (0x00, 0xFF),
                    3 => (0xFF, 0xFF),
                    4 => (0xAA, 0x55),
                    5 => (0xF0, 0xCC),
                    6 => (0x12, 0x34),
                    _ => (0x81, 0x42),
                };
                ppu.vram[0][t * 16] = lo;
                ppu.vram[0][t * 16 + 1] = hi;
                ppu.vram[1][t * 16] = lo ^ 0x3C;
                ppu.vram[1][t * 16 + 1] = hi ^ 0x5A;
            }
            for col in 0..32usize {
                ppu.vram[0][0x1800 + col] = (col % 8) as u8;
                ppu.vram[1][0x1800 + col] =
                    ((col % 8) as u8) | if col % 2 == 1 { 0x08 } else { 0 } | if col % 3 == 0 { 0x20 } else { 0 } | if col % 5 == 0 { 0x80 } else { 0 };
            }
            if cgb_mode {
                for p in 0..8usize {
                    for c in 0..4usize {
                        ppu.bg_pal_cache[p][c] = ((p as u16) << 8) | ((c as u16) + 1);
                    }
                }
            }
            let dmg_pal = [DMG_PALETTE[0], DMG_PALETTE[1], DMG_PALETTE[2], DMG_PALETTE[3]];

            for wx in 0u8..=170 {
                ppu.buffer[..LCD_WIDTH].fill(0xBEEF);
                ppu.bg_pixel_buffer.fill(0x55);
                ppu.ly = 0;
                ppu.window_line_counter = 0;
                ppu.write(0xFF4B, wx);
                ppu.render_window();

                let win_x_start = wx.saturating_sub(7) as usize;
                for i in 0..LCD_WIDTH {
                    if i < win_x_start {
                        assert_eq!(ppu.buffer[i], 0xBEEF, "cgb={cgb_mode} wx={wx} i={i}");
                        assert_eq!(ppu.bg_pixel_buffer[i], 0x55, "cgb={cgb_mode} wx={wx} i={i}");
                        continue;
                    }
                    let x = i - win_x_start;
                    let tile_addr = 0x1800 + (x >> 3);
                    let tile_idx = ppu.vram[0][tile_addr] as usize;
                    let (lo, hi, pal, prio_bit, h_flip) = if cgb_mode {
                        let attrs = ppu.vram[1][tile_addr];
                        let bank = ((attrs >> 3) & 1) as usize;
                        let taddr = tile_idx << 4;
                        (
                            ppu.vram[bank][taddr],
                            ppu.vram[bank][taddr + 1],
                            ppu.bg_pal_cache[(attrs & 7) as usize],
                            attrs & 0x80,
                            attrs & 0x20 != 0,
                        )
                    } else {
                        let taddr = tile_idx << 4;
                        (ppu.vram[0][taddr], ppu.vram[0][taddr + 1], dmg_pal, 0, false)
                    };
                    let col = x & 7;
                    let shift = if h_flip { col } else { 7 - col };
                    let px = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    assert_eq!(ppu.buffer[i], pal[px as usize], "cgb={cgb_mode} wx={wx} i={i}");
                    assert_eq!(ppu.bg_pixel_buffer[i], px | prio_bit, "cgb={cgb_mode} wx={wx} i={i}");
                }
            }
        }
    }

    /// 画面外スプライト (`x=0`, `x=168`) の早期スキップ、左右端部分クリップ (`x=1`, `x=167`)、
    /// および `[u32; 5]` resolved ビットセットの 32px ワード境界またぎ優先度を検証する。
    #[test]
    fn render_sprites_edge_clipping_and_u32_bitset_boundaries() {
        let mut ppu = Ppu::new();
        ppu.write(0xFF40, PPU_ENABLE | SPRITE_ENABLE | BG_WINDOW_ENABLE);
        ppu.write(0xFF47, 0xE4);
        ppu.write(0xFF48, 0xE4); // OBP0: color1=light, color2=dark, color3=black
        ppu.write(0xFF49, 0x1B); // OBP1: 逆順パレット（重なり優先度判定用）

        // タイル 1: 全 8px = color 1 (lo=0xFF, hi=0x00)
        ppu.vram[0][16] = 0xFF;
        ppu.vram[0][17] = 0x00;
        // タイル 2: 全 8px = color 3 (lo=0xFF, hi=0xFF)
        ppu.vram[0][32] = 0xFF;
        ppu.vram[0][33] = 0xFF;

        // OAM 配置 (ly=0 → y=16):
        // 0: x=0   (完全画面外)
        // 1: x=1   (px=0 のみ可視, tile1/OBP0 → color1)
        // 2: x=36  (px=28..=35: 32px 境界またぎ, tile1/OBP0 → color1 が先勝)
        // 3: x=38  (px=30..=37: 30..=35 は 2 に負けて 36..=37 のみ tile2/OBP1)
        // 4: x=167 (px=159 のみ可視, tile2/OBP0 → color3)
        // 5: x=168 (完全画面外)
        let sprites: [(u8, u8, u8, u8); 6] = [
            (16, 0, 2, 0x00),
            (16, 1, 1, 0x00),
            (16, 36, 1, 0x00),
            (16, 38, 2, 0x10),
            (16, 167, 2, 0x00),
            (16, 168, 2, 0x00),
        ];
        for (i, &(y, x, tile, flags)) in sprites.iter().enumerate() {
            ppu.oam[i * 4..i * 4 + 4].copy_from_slice(&[y, x, tile, flags]);
        }

        ppu.ly = 0;
        ppu.buffer[..LCD_WIDTH].fill(DMG_PALETTE[0]);
        ppu.bg_pixel_buffer.fill(0);
        ppu.collect_sprites();
        // 画面外 2 個も 10 枚上限カウントのため sprite_buffer に残る
        assert_eq!(ppu.sprite_buffer.len(), 6);
        ppu.render_sprites();

        let obp0_c1 = DMG_PALETTE[1];
        let obp0_c3 = DMG_PALETTE[3];
        let obp1_c3 = DMG_PALETTE[0]; // OBP1=0x1B → bits 7..6 = 00 → DMG_PALETTE[0]
        assert_eq!(ppu.buffer[0], obp0_c1);
        assert_eq!(ppu.buffer[1], DMG_PALETTE[0]);
        for px in 28..=35 {
            assert_eq!(ppu.buffer[px], obp0_c1, "px={px}");
        }
        for px in 36..=37 {
            assert_eq!(ppu.buffer[px], obp1_c3, "px={px}");
        }
        assert_eq!(ppu.buffer[158], DMG_PALETTE[0]);
        assert_eq!(ppu.buffer[159], obp0_c3);
    }
}
