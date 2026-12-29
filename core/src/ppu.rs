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

/// 4bit (= 2px 分の 2bit インデックス) → `[左px, 右px]` 変換テーブル (32 バイト)。
const PAIR_PX: [[u8; 2]; 16] = {
    let mut t = [[0u8; 2]; 16];
    let mut q = 0usize;
    while q < 16 {
        t[q] = [(q >> 2) as u8, (q & 3) as u8];
        q += 1;
    }
    t
};

/// 2 ピクセル分の u16 色値をネイティブバイト順の 1 個の `u32` へパックする。
#[inline(always)]
const fn pack_pair(p0: u16, p1: u16) -> u32 {
    let a = p0.to_ne_bytes();
    let b = p1.to_ne_bytes();
    u32::from_ne_bytes([a[0], a[1], b[0], b[1]])
}

/// 4 色パレットから 2px 並列パックテーブル (`[u32; 16]`) を構築する。
/// 4 バイト整列のため 32bit ロード／ストア一発で 2 ピクセルを処理でき、`h_flip` も `rotate_right(16)` (ARM `ROR #16`) 1 命令で済む。
#[inline(always)]
const fn build_pal_pairs(pal: &[u16; 4]) -> [u32; 16] {
    let mut pairs = [0u32; 16];
    let mut q = 0usize;
    while q < 16 {
        pairs[q] = pack_pair(pal[q >> 2], pal[q & 3]);
        q += 1;
    }
    pairs
}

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
    /// DMG パレットキャッシュ (`0xFF47`/`0xFF48`/`0xFF49` 書込時にのみ更新)
    dmg_bgp_cache: [u16; 4],
    dmg_obp0_cache: [u16; 4],
    dmg_obp1_cache: [u16; 4],
    /// DMG BG 2px 並列パック LUT (`0xFF47` 書込時に更新)
    dmg_bgp_pairs: [u32; 16],
    /// CGB BG カラーパレット RAM (8 パレット × 4 色 × 2 バイト = 64 バイト)
    bg_palette_ram: [u8; 64],
    /// 事前変換済み CGB BG パレットキャッシュ (`0xFF69` 書込時にのみ更新)
    bg_pal_cache: [[u16; 4]; 8],
    /// CGB BG 2px 並列パック LUT (8 パレット × 16 ペア = 512 バイト)
    bg_pal_pairs: [[u32; 16]; 8],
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
    /// 各スキャンライン (0..144) に可視スプライトが存在するかのビットマスク (OAM 更新時に遅延再構築)
    oam_active_lines: [u32; 5],
    /// `oam_active_lines` 構築時のスプライト高さ (8 or 16)
    oam_cached_height: u8,
    /// OAM の Y 座標または DMA 転送で変更が入ったか
    oam_y_dirty: bool,
}

impl Ppu {
    pub fn new() -> Self {
        let dmg0 = [DMG_PALETTE[0]; 4];
        let obp0 = [0, DMG_PALETTE[0], DMG_PALETTE[0], DMG_PALETTE[0]];
        let white = [encode_color(0xFFFF); 4];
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
            dmg_bgp_cache: dmg0,
            dmg_obp0_cache: obp0,
            dmg_obp1_cache: obp0,
            dmg_bgp_pairs: build_pal_pairs(&dmg0),
            bg_palette_ram: [0xFF; 64],
            bg_pal_cache: [white; 8],
            bg_pal_pairs: [build_pal_pairs(&white); 8],
            bcps: 0,
            obj_palette_ram: [0xFF; 64],
            obj_pal_cache: [white; 8],
            ocps: 0,
            opri: 0,
            oam_active_lines: [0; 5],
            oam_cached_height: 0,
            oam_y_dirty: true,
        }
    }

    /// スタック上に約 64KB の一時コピーを作らず、`dst` を直接初期化する。
    ///
    /// # Safety
    /// `dst` はアラインされた書き込み可能な `Ppu` 領域を指していること。
    pub unsafe fn init_in_place(dst: *mut Self) {
        let dmg0 = [DMG_PALETTE[0]; 4];
        let obp0 = [0, DMG_PALETTE[0], DMG_PALETTE[0], DMG_PALETTE[0]];
        let white = [encode_color(0xFFFF); 4];
        unsafe {
            core::ptr::write_bytes(dst, 0, 1);
            core::ptr::addr_of_mut!((*dst).mode).write(Mode::OAMScan);
            core::ptr::addr_of_mut!((*dst).cycle).write(20);
            core::ptr::addr_of_mut!((*dst).sprite_buffer).write(heapless::Vec::new());
            core::ptr::addr_of_mut!((*dst).dmg_bgp_cache).write(dmg0);
            core::ptr::addr_of_mut!((*dst).dmg_obp0_cache).write(obp0);
            core::ptr::addr_of_mut!((*dst).dmg_obp1_cache).write(obp0);
            core::ptr::addr_of_mut!((*dst).dmg_bgp_pairs).write(build_pal_pairs(&dmg0));
            core::ptr::addr_of_mut!((*dst).bg_palette_ram).write([0xFF; 64]);
            core::ptr::addr_of_mut!((*dst).bg_pal_cache).write([white; 8]);
            core::ptr::addr_of_mut!((*dst).bg_pal_pairs).write([build_pal_pairs(&white); 8]);
            core::ptr::addr_of_mut!((*dst).obj_palette_ram).write([0xFF; 64]);
            core::ptr::addr_of_mut!((*dst).obj_pal_cache).write([white; 8]);
            core::ptr::addr_of_mut!((*dst).oam_y_dirty).write(true);
        }
    }

    #[inline(always)]
    fn update_dmg_bgp(&mut self) {
        let p = self.bgp;
        self.dmg_bgp_cache = [
            DMG_PALETTE[(p & 0b11) as usize],
            DMG_PALETTE[((p >> 2) & 0b11) as usize],
            DMG_PALETTE[((p >> 4) & 0b11) as usize],
            DMG_PALETTE[((p >> 6) & 0b11) as usize],
        ];
        self.dmg_bgp_pairs = build_pal_pairs(&self.dmg_bgp_cache);
    }

    #[inline(always)]
    fn update_dmg_obp(p: u8) -> [u16; 4] {
        [
            0,
            DMG_PALETTE[((p >> 2) & 0b11) as usize],
            DMG_PALETTE[((p >> 4) & 0b11) as usize],
            DMG_PALETTE[((p >> 6) & 0b11) as usize],
        ]
    }

    /// VRAM (`0x8000..=0x9FFF`, 選択中バンク) の読み出し。
    #[inline(always)]
    pub fn read_vram(&self, addr: u16) -> u8 {
        if self.mode == Mode::Drawing {
            0xFF
        } else {
            self.vram[(self.vbk & 1) as usize][addr as usize & 0x1FFF]
        }
    }

    /// VRAM (`0x8000..=0x9FFF`, 選択中バンク) への書き込み。
    #[inline(always)]
    pub fn write_vram(&mut self, addr: u16, val: u8) {
        if self.mode != Mode::Drawing {
            self.vram[(self.vbk & 1) as usize][addr as usize & 0x1FFF] = val;
        }
    }

    pub fn read(&self, addr: u16) -> u8 {
        match addr {
            0x8000..=0x9FFF => self.read_vram(addr),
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
            0x8000..=0x9FFF => self.write_vram(addr, val),
            0xFE00..=0xFE9F => {
                if self.mode != Mode::Drawing && self.mode != Mode::OAMScan {
                    let off = addr as usize & 0xFF;
                    self.oam[off] = val;
                    if (off & 3) == 0 {
                        self.oam_y_dirty = true;
                    }
                }
            }
            0xFF40 => self.lcdc = val,
            0xFF41 => self.stat = (self.stat & LYC_EQ_LY) | (val & 0xF8),
            0xFF42 => self.scy = val,
            0xFF43 => self.scx = val,
            0xFF44 => {}
            0xFF45 => self.lyc = val,
            0xFF47 => {
                self.bgp = val;
                self.update_dmg_bgp();
            }
            0xFF48 => {
                self.obp0 = val;
                self.dmg_obp0_cache = Self::update_dmg_obp(val);
            }
            0xFF49 => {
                self.obp1 = val;
                self.dmg_obp1_cache = Self::update_dmg_obp(val);
            }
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
                    let pal_idx = idx >> 3;
                    self.bg_pal_cache[pal_idx][(idx >> 1) & 3] = encode_color(raw);
                    self.bg_pal_pairs[pal_idx] = build_pal_pairs(&self.bg_pal_cache[pal_idx]);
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

    /// `[u16; 8]`（16 バイト）へ 32bit ワード 4 本を連続書き込みする。
    /// ARMv7E-M (Cortex-M7) / ARMv8-M (Cortex-M33) / x86_64 いずれも非整列 32bit ストアを 1 命令で実行可能。
    #[inline(always)]
    fn store_tile8_u32(dst: &mut [u16; 8], w0: u32, w1: u32, w2: u32, w3: u32) {
        let p = dst.as_mut_ptr() as *mut u32;
        unsafe {
            p.write_unaligned(w0);
            p.add(1).write_unaligned(w1);
            p.add(2).write_unaligned(w2);
            p.add(3).write_unaligned(w3);
        }
    }

    /// 8 ピクセル分のタイル行を境界チェックなし・全 4 色単色即塗り＋`[u32; 16]` 2px ペア LUT 展開で書き出す。
    /// `WRITE_PX = false` のときは `bg_pixel_buffer` 書き込みを完全に省略する（スプライトなし行向け）。
    #[inline(always)]
    fn write_tile8<const WRITE_PX: bool>(
        dst_buf: &mut [u16; 8],
        dst_px: &mut [u8; 8],
        lo: u8,
        hi: u8,
        pairs: &[u32; 16],
        prio_bit: u8,
        h_flip: bool,
    ) {
        // lo, hi が共に 0x00 または 0xFF なら全 8px が同一色 (色 0..=3) のため一括塗りつぶし
        if (lo.wrapping_add(1) | hi.wrapping_add(1)) <= 1 {
            let px = (lo & 1) | ((hi & 1) << 1);
            if WRITE_PX {
                *dst_px = [px | prio_bit; 8];
            }
            // pairs[px * 5] = pack_pair(pal[px], pal[px]) (0->0, 1->5, 2->10, 3->15)
            let c32 = pairs[(px as usize) * 5];
            Self::store_tile8_u32(dst_buf, c32, c32, c32, c32);
            return;
        }
        let packed = (EXPAND_2BPP[lo as usize] | (EXPAND_2BPP[hi as usize] << 1)) as usize;
        let q0 = packed >> 12;
        let q1 = (packed >> 8) & 15;
        let q2 = (packed >> 4) & 15;
        let q3 = packed & 15;
        if !h_flip {
            Self::store_tile8_u32(dst_buf, pairs[q0], pairs[q1], pairs[q2], pairs[q3]);
            if WRITE_PX {
                let [p0, p1] = PAIR_PX[q0];
                let [p2, p3] = PAIR_PX[q1];
                let [p4, p5] = PAIR_PX[q2];
                let [p6, p7] = PAIR_PX[q3];
                *dst_px = [
                    p0 | prio_bit,
                    p1 | prio_bit,
                    p2 | prio_bit,
                    p3 | prio_bit,
                    p4 | prio_bit,
                    p5 | prio_bit,
                    p6 | prio_bit,
                    p7 | prio_bit,
                ];
            }
        } else {
            Self::store_tile8_u32(
                dst_buf,
                pairs[q3].rotate_right(16),
                pairs[q2].rotate_right(16),
                pairs[q1].rotate_right(16),
                pairs[q0].rotate_right(16),
            );
            if WRITE_PX {
                let [p1, p0] = PAIR_PX[q3];
                let [p3, p2] = PAIR_PX[q2];
                let [p5, p4] = PAIR_PX[q1];
                let [p7, p6] = PAIR_PX[q0];
                *dst_px = [
                    p0 | prio_bit,
                    p1 | prio_bit,
                    p2 | prio_bit,
                    p3 | prio_bit,
                    p4 | prio_bit,
                    p5 | prio_bit,
                    p6 | prio_bit,
                    p7 | prio_bit,
                ];
            }
        }
    }

    fn render_bg<const WRITE_PX: bool>(&mut self, bg_width: usize) {
        let bg_width = bg_width.min(LCD_WIDTH);
        if bg_width == 0 {
            return;
        }
        // DMG のみ: LCDC bit0=0 で BG 無効（白画面）。
        // CGB では bit0=0 は "BG master priority 無効" であり BG は普通に描画する。
        // スプライトとの優先度は render_sprites 側で bit0 を見て制御する。
        if self.lcdc & BG_WINDOW_ENABLE == 0 && !self.cgb_mode {
            if WRITE_PX {
                self.bg_pixel_buffer[..bg_width].fill(0);
            }
            return;
        }
        let y = self.ly.wrapping_add(self.scy);
        let tile_map_base = if self.lcdc & BG_TILE_MAP != 0 { 0x1C00 } else { 0x1800 };
        let tile_row_base = tile_map_base + (((y >> 3) as usize) << 5);
        let pixel_row = y & 7;
        // ブランチレスタイル番号展開:
        // unsigned (0x8000): tile_xor=0, tile_add=0 -> raw (0..255)
        // signed   (0x8800): tile_xor=0x80, tile_add=0x80 -> 0..127 -> 256..383, 128..255 -> 128..255
        let tile_xor: u8 = if self.lcdc & TILE_DATA_ADDRESSING_MODE != 0 { 0 } else { 0x80 };
        let tile_add = tile_xor as usize;
        let line_base = LCD_WIDTH * self.ly as usize;
        let fine_x = (self.scx & 7) as usize;
        let mut tile_col = (self.scx >> 3) as usize;

        let line_buf = &mut self.buffer[line_base..line_base + bg_width];
        let bg_px = &mut self.bg_pixel_buffer[..bg_width];
        let vram0 = &self.vram[0];
        let map0 = &vram0[tile_row_base..tile_row_base + 32];

        if self.cgb_mode {
            let vram = &self.vram;
            let map1 = &vram[1][tile_row_base..tile_row_base + 32];
            let bg_pal_cache = &self.bg_pal_cache;
            let bg_pal_pairs = &self.bg_pal_pairs;
            let mut i = 0usize;
            if fine_x != 0 {
                let lead = (8 - fine_x).min(bg_width);
                let col_idx = tile_col & 31;
                let tile_idx = ((map0[col_idx] ^ tile_xor) as usize) + tile_add;
                let attrs = map1[col_idx];
                let pal = &bg_pal_cache[(attrs & 0x07) as usize];
                let vram_bank = ((attrs >> 3) & 0x01) as usize;
                let h_flip = attrs & 0x20 != 0;
                let r = if attrs & 0x40 != 0 { 7 - pixel_row } else { pixel_row } as usize;
                let prio_bit = attrs & 0x80;
                let taddr = ((tile_idx << 4) | (r << 1)) & 0x1FFE;
                let lo = vram[vram_bank][taddr];
                let hi = vram[vram_bank][taddr + 1];
                for k in 0..lead {
                    let col = fine_x + k;
                    let shift = if h_flip { col } else { 7 - col };
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    if WRITE_PX {
                        bg_px[k] = pixel | prio_bit;
                    }
                    line_buf[k] = pal[pixel as usize];
                }
                i = lead;
                tile_col = (tile_col + 1) & 31;
            }
            let mid_end = i + ((bg_width - i) & !7);
            if WRITE_PX {
                for (bt, pt) in line_buf[i..mid_end]
                    .chunks_exact_mut(8)
                    .zip(bg_px[i..mid_end].chunks_exact_mut(8))
                {
                    let col_idx = tile_col & 31;
                    let tile_idx = ((map0[col_idx] ^ tile_xor) as usize) + tile_add;
                    let attrs = map1[col_idx];
                    let pairs = &bg_pal_pairs[(attrs & 0x07) as usize];
                    let vram_bank = ((attrs >> 3) & 0x01) as usize;
                    let h_flip = attrs & 0x20 != 0;
                    let r = if attrs & 0x40 != 0 { 7 - pixel_row } else { pixel_row } as usize;
                    let prio_bit = attrs & 0x80;
                    let taddr = ((tile_idx << 4) | (r << 1)) & 0x1FFE;
                    let lo = vram[vram_bank][taddr];
                    let hi = vram[vram_bank][taddr + 1];
                    Self::write_tile8::<true>(
                        bt.try_into().unwrap(),
                        pt.try_into().unwrap(),
                        lo,
                        hi,
                        pairs,
                        prio_bit,
                        h_flip,
                    );
                    tile_col = (tile_col + 1) & 31;
                }
            } else {
                let mut dummy_px = [0u8; 8];
                for bt in line_buf[i..mid_end].chunks_exact_mut(8) {
                    let col_idx = tile_col & 31;
                    let tile_idx = ((map0[col_idx] ^ tile_xor) as usize) + tile_add;
                    let attrs = map1[col_idx];
                    let pairs = &bg_pal_pairs[(attrs & 0x07) as usize];
                    let vram_bank = ((attrs >> 3) & 0x01) as usize;
                    let h_flip = attrs & 0x20 != 0;
                    let r = if attrs & 0x40 != 0 { 7 - pixel_row } else { pixel_row } as usize;
                    let taddr = ((tile_idx << 4) | (r << 1)) & 0x1FFE;
                    let lo = vram[vram_bank][taddr];
                    let hi = vram[vram_bank][taddr + 1];
                    Self::write_tile8::<false>(
                        bt.try_into().unwrap(),
                        &mut dummy_px,
                        lo,
                        hi,
                        pairs,
                        0,
                        h_flip,
                    );
                    tile_col = (tile_col + 1) & 31;
                }
            }
            i = mid_end;
            if i < bg_width {
                let tail = bg_width - i;
                let col_idx = tile_col & 31;
                let tile_idx = ((map0[col_idx] ^ tile_xor) as usize) + tile_add;
                let attrs = map1[col_idx];
                let pal = &bg_pal_cache[(attrs & 0x07) as usize];
                let vram_bank = ((attrs >> 3) & 0x01) as usize;
                let h_flip = attrs & 0x20 != 0;
                let r = if attrs & 0x40 != 0 { 7 - pixel_row } else { pixel_row } as usize;
                let prio_bit = attrs & 0x80;
                let taddr = ((tile_idx << 4) | (r << 1)) & 0x1FFE;
                let lo = vram[vram_bank][taddr];
                let hi = vram[vram_bank][taddr + 1];
                for k in 0..tail {
                    let shift = if h_flip { k } else { 7 - k };
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    let px_x = i + k;
                    if WRITE_PX {
                        bg_px[px_x] = pixel | prio_bit;
                    }
                    line_buf[px_x] = pal[pixel as usize];
                }
            }
        } else {
            let dmg_pal = &self.dmg_bgp_cache;
            let dmg_pairs = &self.dmg_bgp_pairs;
            let r = (pixel_row as usize) << 1;
            let mut i = 0usize;
            if fine_x != 0 {
                let lead = (8 - fine_x).min(bg_width);
                let tile_idx = ((map0[tile_col & 31] ^ tile_xor) as usize) + tile_add;
                let taddr = ((tile_idx << 4) | r) & 0x1FFE;
                let lo = vram0[taddr];
                let hi = vram0[taddr + 1];
                for k in 0..lead {
                    let shift = 7 - (fine_x + k);
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    if WRITE_PX {
                        bg_px[k] = pixel;
                    }
                    line_buf[k] = dmg_pal[pixel as usize];
                }
                i = lead;
                tile_col = (tile_col + 1) & 31;
            }
            let mid_end = i + ((bg_width - i) & !7);
            if WRITE_PX {
                for (bt, pt) in line_buf[i..mid_end]
                    .chunks_exact_mut(8)
                    .zip(bg_px[i..mid_end].chunks_exact_mut(8))
                {
                    let tile_idx = ((map0[tile_col & 31] ^ tile_xor) as usize) + tile_add;
                    let taddr = ((tile_idx << 4) | r) & 0x1FFE;
                    let lo = vram0[taddr];
                    let hi = vram0[taddr + 1];
                    Self::write_tile8::<true>(
                        bt.try_into().unwrap(),
                        pt.try_into().unwrap(),
                        lo,
                        hi,
                        dmg_pairs,
                        0,
                        false,
                    );
                    tile_col = (tile_col + 1) & 31;
                }
            } else {
                let mut dummy_px = [0u8; 8];
                for bt in line_buf[i..mid_end].chunks_exact_mut(8) {
                    let tile_idx = ((map0[tile_col & 31] ^ tile_xor) as usize) + tile_add;
                    let taddr = ((tile_idx << 4) | r) & 0x1FFE;
                    let lo = vram0[taddr];
                    let hi = vram0[taddr + 1];
                    Self::write_tile8::<false>(
                        bt.try_into().unwrap(),
                        &mut dummy_px,
                        lo,
                        hi,
                        dmg_pairs,
                        0,
                        false,
                    );
                    tile_col = (tile_col + 1) & 31;
                }
            }
            i = mid_end;
            if i < bg_width {
                let tail = bg_width - i;
                let tile_idx = ((map0[tile_col & 31] ^ tile_xor) as usize) + tile_add;
                let taddr = ((tile_idx << 4) | r) & 0x1FFE;
                let lo = vram0[taddr];
                let hi = vram0[taddr + 1];
                for k in 0..tail {
                    let shift = 7 - k;
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    let px_x = i + k;
                    if WRITE_PX {
                        bg_px[px_x] = pixel;
                    }
                    line_buf[px_x] = dmg_pal[pixel as usize];
                }
            }
        }
    }

    #[inline(never)]
    fn rebuild_oam_active_lines(&mut self, sprite_height: u8) {
        let mut lines = [0u32; 5];
        for entry in self.oam.chunks_exact(4) {
            let y = entry[0];
            // y == 0 や y >= 160 は可視スキャンライン (ly ∈ 0..144 → ly+16 ∈ 16..159) と交差しない
            if y == 0 || y >= 160 {
                continue;
            }
            let start = y.saturating_sub(16);
            let end = (y + sprite_height).saturating_sub(16).min(144);
            if start < end {
                let len = end - start; // 1..=16
                let w = (start >> 5) as usize;
                let b = start & 31;
                let mask = (1u32 << len) - 1;
                lines[w] |= mask << b;
                if b + len > 32 {
                    lines[w + 1] |= mask >> (32 - b);
                }
            }
        }
        self.oam_active_lines = lines;
        self.oam_cached_height = sprite_height;
        self.oam_y_dirty = false;
    }

    fn collect_sprites(&mut self) {
        self.sprite_buffer.clear();
        if self.lcdc & SPRITE_ENABLE == 0 {
            return;
        }
        let sprite_height: u8 = if self.lcdc & SPRITE_SIZE != 0 { 16 } else { 8 };
        if self.oam_y_dirty || self.oam_cached_height != sprite_height {
            self.rebuild_oam_active_lines(sprite_height);
        }
        let ly = self.ly;
        if (self.oam_active_lines[(ly >> 5) as usize] & (1u32 << (ly & 31))) == 0 {
            return;
        }
        let ly_plus16 = ly.wrapping_add(16);
        for entry in self.oam.chunks_exact(4) {
            let y = entry[0];
            // ly ∈ 0..144 (ly_plus16 ∈ 16..=159), sprite_height ∈ {8, 16} のため
            // y == 0 および y > ly_plus16 では wrapping_sub >= 16 >= sprite_height となり 1 比較で厳密等価
            if ly_plus16.wrapping_sub(y) < sprite_height {
                let _ = self.sprite_buffer.push(SpriteData {
                    x: entry[1],
                    y,
                    tile_num: entry[2],
                    flags: entry[3],
                });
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
        if self.cgb_mode {
            self.render_sprites_inner::<true>();
        } else {
            self.render_sprites_inner::<false>();
        }
    }

    fn render_sprites_inner<const CGB: bool>(&mut self) {
        let sprite_height: u8 = if self.lcdc & SPRITE_SIZE != 0 { 16 } else { 8 };
        let line_base = LCD_WIDTH * self.ly as usize;
        let bg_master_prio = self.lcdc & BG_WINDOW_ENABLE != 0;
        // 160 ピクセル分の解決済みビットセット (32bit ARM でも 1 命令シフトできる [u32; 5] = 160bit)
        let mut resolved = [0u32; 5];

        let line_buf = &mut self.buffer[line_base..line_base + LCD_WIDTH];
        let bg_px_buf = &self.bg_pixel_buffer;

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

            let vram_bank = if CGB { ((s.flags >> 3) & 0x01) as usize } else { 0 };
            let row = self.ly.wrapping_sub(screen_y);
            let tile_row = if y_flip { sprite_height - 1 - row } else { row };

            let tile_num = if sprite_height == 16 {
                if tile_row < 8 { s.tile_num & 0xFE } else { s.tile_num | 0x01 }
            } else {
                s.tile_num
            };
            let effective_row = (tile_row & 7) as usize;
            let taddr = (((tile_num as usize) << 4) | (effective_row << 1)) & 0x1FFE;
            let mut lo = self.vram[vram_bank][taddr];
            let mut hi = self.vram[vram_bank][taddr + 1];
            let mut opaque = lo | hi;
            if opaque == 0 {
                continue; // この行は全ピクセル透明
            }

            // 画面左右端のクリッピングを 8bit マスクへ畳み込み（bit7 = col 0 .. bit0 = col 7）、
            // 不透明ピクセルだけを `leading_zeros()` (ARM `CLZ` 1 命令) で直接走査する。
            let col_start = 8u8.saturating_sub(s.x);
            let col_end = (168 - s.x).min(8);
            let clip = (0xFFu8 >> col_start) & (0xFFu8 << (8 - col_end));
            if x_flip {
                lo = lo.reverse_bits();
                hi = hi.reverse_bits();
                opaque = opaque.reverse_bits();
            }
            let mut mask = ((opaque & clip) as u32) << 24;
            if mask == 0 {
                continue;
            }

            let pal: &[u16; 4] = if CGB {
                &self.obj_pal_cache[(s.flags & 0x07) as usize]
            } else if s.flags & 0x10 != 0 {
                &self.dmg_obp1_cache
            } else {
                &self.dmg_obp0_cache
            };

            let check_bg = if CGB { bg_master_prio } else { oam_bg_priority };
            while mask != 0 {
                let col = mask.leading_zeros() as usize;
                mask ^= 0x8000_0000 >> col;
                let px_u = screen_x.wrapping_add(col as u8) as usize;
                let word = px_u >> 5;
                let bit = 1u32 << (px_u & 31);
                if (resolved[word] & bit) != 0 {
                    continue;
                }
                resolved[word] |= bit;

                if check_bg {
                    let bg_px = bg_px_buf[px_u];
                    if (bg_px & 0x03) != 0 && (!CGB || oam_bg_priority || (bg_px & 0x80 != 0)) {
                        continue;
                    }
                }

                let shift = 7 - col;
                let pixel = (((lo >> shift) & 1) | (((hi >> shift) & 1) << 1)) as usize;
                line_buf[px_u] = pal[pixel];
            }
        }
    }

    fn render_window<const WRITE_PX: bool>(&mut self) {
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
        let tile_xor: u8 = if self.lcdc & TILE_DATA_ADDRESSING_MODE != 0 { 0 } else { 0x80 };
        let tile_add = tile_xor as usize;
        let line_base = LCD_WIDTH * self.ly as usize;

        let line_buf = &mut self.buffer[line_base..line_base + LCD_WIDTH];
        let bg_px = &mut self.bg_pixel_buffer;
        let vram0 = &self.vram[0];
        let map0 = &vram0[tile_row_base..tile_row_base + 32];

        if self.cgb_mode {
            let vram = &self.vram;
            let map1 = &vram[1][tile_row_base..tile_row_base + 32];
            let bg_pal_cache = &self.bg_pal_cache;
            let bg_pal_pairs = &self.bg_pal_pairs;
            let mut tile_col = 0usize;
            let mid_end = win_x_start + ((LCD_WIDTH - win_x_start) & !7);
            if WRITE_PX {
                for (bt, pt) in line_buf[win_x_start..mid_end]
                    .chunks_exact_mut(8)
                    .zip(bg_px[win_x_start..mid_end].chunks_exact_mut(8))
                {
                    let col_idx = tile_col & 31;
                    let tile_idx = ((map0[col_idx] ^ tile_xor) as usize) + tile_add;
                    let attrs = map1[col_idx];
                    let pairs = &bg_pal_pairs[(attrs & 0x07) as usize];
                    let vram_bank = ((attrs >> 3) & 0x01) as usize;
                    let h_flip = attrs & 0x20 != 0;
                    let r = if attrs & 0x40 != 0 { 7 - pixel_row } else { pixel_row } as usize;
                    let prio_bit = attrs & 0x80;
                    let taddr = ((tile_idx << 4) | (r << 1)) & 0x1FFE;
                    let lo = vram[vram_bank][taddr];
                    let hi = vram[vram_bank][taddr + 1];
                    Self::write_tile8::<true>(
                        bt.try_into().unwrap(),
                        pt.try_into().unwrap(),
                        lo,
                        hi,
                        pairs,
                        prio_bit,
                        h_flip,
                    );
                    tile_col += 1;
                }
            } else {
                let mut dummy_px = [0u8; 8];
                for bt in line_buf[win_x_start..mid_end].chunks_exact_mut(8) {
                    let col_idx = tile_col & 31;
                    let tile_idx = ((map0[col_idx] ^ tile_xor) as usize) + tile_add;
                    let attrs = map1[col_idx];
                    let pairs = &bg_pal_pairs[(attrs & 0x07) as usize];
                    let vram_bank = ((attrs >> 3) & 0x01) as usize;
                    let h_flip = attrs & 0x20 != 0;
                    let r = if attrs & 0x40 != 0 { 7 - pixel_row } else { pixel_row } as usize;
                    let taddr = ((tile_idx << 4) | (r << 1)) & 0x1FFE;
                    let lo = vram[vram_bank][taddr];
                    let hi = vram[vram_bank][taddr + 1];
                    Self::write_tile8::<false>(
                        bt.try_into().unwrap(),
                        &mut dummy_px,
                        lo,
                        hi,
                        pairs,
                        0,
                        h_flip,
                    );
                    tile_col += 1;
                }
            }
            if mid_end < LCD_WIDTH {
                let tail = LCD_WIDTH - mid_end;
                let col_idx = tile_col & 31;
                let tile_idx = ((map0[col_idx] ^ tile_xor) as usize) + tile_add;
                let attrs = map1[col_idx];
                let pal = &bg_pal_cache[(attrs & 0x07) as usize];
                let vram_bank = ((attrs >> 3) & 0x01) as usize;
                let h_flip = attrs & 0x20 != 0;
                let r = if attrs & 0x40 != 0 { 7 - pixel_row } else { pixel_row } as usize;
                let prio_bit = attrs & 0x80;
                let taddr = ((tile_idx << 4) | (r << 1)) & 0x1FFE;
                let lo = vram[vram_bank][taddr];
                let hi = vram[vram_bank][taddr + 1];
                for k in 0..tail {
                    let shift = if h_flip { k } else { 7 - k };
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    let px_x = mid_end + k;
                    if WRITE_PX {
                        bg_px[px_x] = pixel | prio_bit;
                    }
                    line_buf[px_x] = pal[pixel as usize];
                }
            }
        } else {
            let dmg_pal = &self.dmg_bgp_cache;
            let dmg_pairs = &self.dmg_bgp_pairs;
            let r = (pixel_row as usize) << 1;
            let mut tile_col = 0usize;
            let mid_end = win_x_start + ((LCD_WIDTH - win_x_start) & !7);
            if WRITE_PX {
                for (bt, pt) in line_buf[win_x_start..mid_end]
                    .chunks_exact_mut(8)
                    .zip(bg_px[win_x_start..mid_end].chunks_exact_mut(8))
                {
                    let tile_idx = ((map0[tile_col & 31] ^ tile_xor) as usize) + tile_add;
                    let taddr = ((tile_idx << 4) | r) & 0x1FFE;
                    let lo = vram0[taddr];
                    let hi = vram0[taddr + 1];
                    Self::write_tile8::<true>(
                        bt.try_into().unwrap(),
                        pt.try_into().unwrap(),
                        lo,
                        hi,
                        dmg_pairs,
                        0,
                        false,
                    );
                    tile_col += 1;
                }
            } else {
                let mut dummy_px = [0u8; 8];
                for bt in line_buf[win_x_start..mid_end].chunks_exact_mut(8) {
                    let tile_idx = ((map0[tile_col & 31] ^ tile_xor) as usize) + tile_add;
                    let taddr = ((tile_idx << 4) | r) & 0x1FFE;
                    let lo = vram0[taddr];
                    let hi = vram0[taddr + 1];
                    Self::write_tile8::<false>(
                        bt.try_into().unwrap(),
                        &mut dummy_px,
                        lo,
                        hi,
                        dmg_pairs,
                        0,
                        false,
                    );
                    tile_col += 1;
                }
            }
            if mid_end < LCD_WIDTH {
                let tail = LCD_WIDTH - mid_end;
                let tile_idx = ((map0[tile_col & 31] ^ tile_xor) as usize) + tile_add;
                let taddr = ((tile_idx << 4) | r) & 0x1FFE;
                let lo = vram0[taddr];
                let hi = vram0[taddr + 1];
                for k in 0..tail {
                    let shift = 7 - k;
                    let pixel = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    let px_x = mid_end + k;
                    if WRITE_PX {
                        bg_px[px_x] = pixel;
                    }
                    line_buf[px_x] = dmg_pal[pixel as usize];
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

    /// 次のモード遷移がフレーム完成 (VSync: VBlank 最終ライン ly=153→0) か。
    #[inline(always)]
    pub fn is_vsync_next(&self) -> bool {
        self.mode == Mode::VBlank && self.ly == 153
    }

    /// `n` 通常 M-cycle 進める（最大 1 回のモード遷移まで超過可: 次モードの cycle >= 20 のため安全）。
    /// フレーム完成 (VSync) で true を返す。
    #[inline(always)]
    pub fn advance(&mut self, n: u32) -> bool {
        if n == 0 || self.lcdc & PPU_ENABLE == 0 {
            return false;
        }
        let c = self.cycle as u32;
        if n < c {
            self.cycle = (c - n) as u8;
            return false;
        }
        let overshoot = n - c;
        let vsync = self.step_mode();
        if overshoot > 0 {
            self.cycle -= overshoot as u8;
        }
        vsync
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

        self.step_mode()
    }

    /// モード遷移・描画・割り込み要求の本体。
    /// 20〜114 M-cycle に 1 回しか呼ばれないため `#[inline(never)]` で 1 箇所に集約し、
    /// `GameBoy::run_frame` 内のコード重複と I-cache / ITCM 圧迫を防ぐ。
    #[inline(never)]
    fn step_mode(&mut self) -> bool {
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
                // Window が有効な行では win_x_start..160 が完全上書きされるため、BG 描画幅を遮蔽クリップする
                let win_active = (self.lcdc & WINDOW_ENABLE != 0)
                    && (self.cgb_mode || (self.lcdc & BG_WINDOW_ENABLE != 0))
                    && self.ly >= self.wy
                    && self.wx < (LCD_WIDTH as u8 + 7);
                let bg_width = if win_active {
                    self.wx.saturating_sub(7) as usize
                } else {
                    LCD_WIDTH
                };
                let need_px = (self.lcdc & SPRITE_ENABLE != 0) && !self.sprite_buffer.is_empty();
                if need_px {
                    if bg_width > 0 {
                        self.render_bg::<true>(bg_width);
                    }
                    if win_active {
                        self.render_window::<true>();
                    }
                    self.render_sprites();
                } else {
                    if bg_width > 0 {
                        self.render_bg::<false>(bg_width);
                    }
                    if win_active {
                        self.render_window::<false>();
                    }
                }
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
        self.oam_y_dirty = true;
    }

    /// モードによるアクセス制限を受けない VRAM (両バンク) と OAM の内容。
    #[cfg(test)]
    pub(crate) fn memory_snapshot(&self) -> (&[[u8; 0x2000]; 2], &[u8; 0xA0]) {
        (&self.vram, &self.oam)
    }

    /// 現在の LCDC 値。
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

    /// 高速化の都合を一切持ち込まない、1 画素ずつ評価する参照レンダラ。
    /// `line` には描画前の行内容（DMG の BG 無効時はそのまま残る）を渡す。
    fn reference_line(ppu: &Ppu, line: &mut [u16]) {
        let cgb = ppu.cgb_mode;
        let bit = |m: u8| ppu.lcdc & m != 0;
        let ly = ppu.ly;
        let bg_on = cgb || bit(BG_WINDOW_ENABLE);
        let win_x = ppu.wx.saturating_sub(7) as usize;
        let win_on = bg_on && bit(WINDOW_ENABLE) && ly >= ppu.wy;
        let height: u8 = if bit(SPRITE_SIZE) { 16 } else { 8 };

        // 走査線上の先頭 10 枚 → 優先順（CGB かつ OPRI=0 は OAM 順、それ以外は X 座標順の安定ソート）
        let mut sprites: Vec<[u8; 4]> = ppu
            .oam
            .chunks(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .filter(|s| (ly + 16) >= s[0] && (ly + 16) < s[0].saturating_add(height))
            .take(10)
            .collect();
        if !(cgb && ppu.opri == 0) {
            sprites.sort_by_key(|s| s[1]);
        }

        let tile_px = |bank: usize, addr: usize, col: usize| {
            let (lo, hi) = (ppu.vram[bank][addr], ppu.vram[bank][addr + 1]);
            ((lo >> (7 - col)) & 1) | (((hi >> (7 - col)) & 1) << 1)
        };

        for x in 0..LCD_WIDTH {
            let (mut bg_px, mut bg_prio) = (0u8, false);
            if bg_on {
                let (map_bit, tx, ty) = if win_on && x >= win_x {
                    (WINDOW_TILE_MAP, x - win_x, ppu.window_line_counter as usize)
                } else {
                    (BG_TILE_MAP, (x + ppu.scx as usize) & 255, ly.wrapping_add(ppu.scy) as usize)
                };
                let map = if bit(map_bit) { 0x1C00 } else { 0x1800 } + (ty >> 3) * 32 + (tx >> 3);
                let tile = ppu.vram[0][map];
                let attr = if cgb { ppu.vram[1][map] } else { 0 };
                let base = if bit(TILE_DATA_ADDRESSING_MODE) {
                    tile as usize * 16
                } else {
                    (0x1000 + (tile as i8 as isize) * 16) as usize
                };
                let row = if attr & 0x40 != 0 { 7 - (ty & 7) } else { ty & 7 };
                let col = if attr & 0x20 != 0 { 7 - (tx & 7) } else { tx & 7 };
                bg_px = tile_px((attr >> 3 & 1) as usize, base + row * 2, col);
                bg_prio = attr & 0x80 != 0;
                line[x] = if cgb {
                    ppu.bg_pal_cache[(attr & 7) as usize][bg_px as usize]
                } else {
                    DMG_PALETTE[((ppu.bgp >> (bg_px * 2)) & 3) as usize]
                };
            }
            if !bit(SPRITE_ENABLE) {
                continue;
            }
            for s in &sprites {
                let col = x as isize + 8 - s[1] as isize;
                if !(0..8).contains(&col) {
                    continue;
                }
                let mut row = ly + 16 - s[0];
                if s[3] & 0x40 != 0 {
                    row = height - 1 - row;
                }
                let tile = if height == 16 { (s[2] & 0xFE) | (row >> 3) } else { s[2] };
                let col = if s[3] & 0x20 != 0 { 7 - col } else { col } as usize;
                let bank = if cgb { (s[3] >> 3 & 1) as usize } else { 0 };
                let px = tile_px(bank, tile as usize * 16 + (row as usize & 7) * 2, col);
                if px == 0 {
                    continue;
                }
                let behind = if cgb {
                    bit(BG_WINDOW_ENABLE) && (s[3] & 0x80 != 0 || bg_prio)
                } else {
                    s[3] & 0x80 != 0
                };
                if !(behind && bg_px != 0) {
                    line[x] = if cgb {
                        ppu.obj_pal_cache[(s[3] & 7) as usize][px as usize]
                    } else {
                        let obp = if s[3] & 0x10 != 0 { ppu.obp1 } else { ppu.obp0 };
                        DMG_PALETTE[((obp >> (px * 2)) & 3) as usize]
                    };
                }
                break;
            }
        }
    }

    /// 乱数の VRAM / OAM / パレットと、行ごとに変わるスクロール・ウィンドウ・LCDC で
    /// 全 144 行を描画し、フレーム全体が参照レンダラと一致することを検証する。
    #[test]
    fn frame_matches_per_pixel_reference_on_random_scenes() {
        let mut seed = 0x1234_5678_9ABC_DEF1u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 24) as u32
        };
        for scene in 0..300 {
            let mut ppu = Ppu::new();
            ppu.cgb_mode = scene % 3 != 0;
            for bank in 0..2 {
                for a in (0..0x1800).step_by(2) {
                    // 透明・単色・柄を混在させる
                    let (lo, hi) = match rnd() % 4 {
                        0 => (0, 0),
                        1 => ((rnd() & 1) as u8 * 0xFF, (rnd() & 1) as u8 * 0xFF),
                        _ => (rnd() as u8, rnd() as u8),
                    };
                    ppu.vram[bank][a] = lo;
                    ppu.vram[bank][a + 1] = hi;
                }
                for a in 0x1800..0x2000 {
                    ppu.vram[bank][a] = rnd() as u8;
                }
            }
            // 一部の行へ密集させて 10 枚制限と重なりを起こす
            let (yr, xr) = (1 + rnd() % 176, 1 + rnd() % 176);
            for s in ppu.oam.chunks_mut(4) {
                s.copy_from_slice(&[
                    (rnd() % yr) as u8,
                    (rnd() % xr) as u8,
                    rnd() as u8,
                    rnd() as u8,
                ]);
            }
            for (spec, data) in [(0xFF68, 0xFF69), (0xFF6A, 0xFF6B)] {
                ppu.write(spec, 0x80);
                for _ in 0..64 {
                    ppu.write(data, rnd() as u8);
                }
            }
            ppu.write(0xFF6C, rnd() as u8);
            for reg in [0xFF47, 0xFF48, 0xFF49, 0xFF4A, 0xFF4B] {
                ppu.write(reg, rnd() as u8);
            }
            ppu.write(0xFF40, rnd() as u8 | PPU_ENABLE);
            for px in ppu.buffer.iter_mut() {
                *px = rnd() as u16;
            }

            let mut expected = ppu.pixel_buffer().to_vec();
            for ly in 0..LCD_HEIGHT {
                assert!(ppu.mode == Mode::OAMScan && ppu.ly as usize == ly);
                ppu.step_mode();
                // 描画パラメータは OAM 走査後の書込も反映される
                match rnd() % 8 {
                    0 => ppu.write(0xFF43, rnd() as u8),
                    1 => ppu.write(0xFF42, rnd() as u8),
                    2 => ppu.write(0xFF4B, rnd() as u8),
                    3 => ppu.write(0xFF4A, rnd() as u8),
                    4 => {
                        let keep = PPU_ENABLE | SPRITE_SIZE;
                        let v = (ppu.lcdc & keep) | (rnd() as u8 & !keep);
                        // 走査時に収集済みのスプライトを途中で有効化しても実装は描かない (許容差)
                        let v = if ppu.lcdc & SPRITE_ENABLE == 0 { v & !SPRITE_ENABLE } else { v };
                        ppu.write(0xFF40, v);
                    }
                    _ => {}
                }
                let at = ly * LCD_WIDTH;
                reference_line(&ppu, &mut expected[at..at + LCD_WIDTH]);
                ppu.step_mode();
                assert_eq!(
                    &ppu.pixel_buffer()[at..at + LCD_WIDTH],
                    &expected[at..at + LCD_WIDTH],
                    "scene={scene} ly={ly} lcdc={:#04x} scx={} wx={} wy={}",
                    ppu.lcdc, ppu.scx, ppu.wx, ppu.wy,
                );
                ppu.step_mode();
            }
            // 行の描画が隣の行を壊していないこと
            assert!(ppu.pixel_buffer() == &expected[..], "scene={scene}: frame");
        }
    }


    /// `write_tile8`（無地ファストパス＋2px ペア LUT 展開・`WRITE_PX` 特殊化）が全 256×256 `(lo, hi)` ×
    /// `h_flip` × `prio_bit` についてナイーブ実装とビット完全一致することを網羅検証する。
    #[test]
    fn write_tile8_matches_reference_exhaustive() {
        let pal = [0x1111u16, 0x2222, 0x3333, 0x4444];
        let pairs = build_pal_pairs(&pal);
        for prio_bit in [0x00u8, 0x80] {
            for h_flip in [false, true] {
                for lo in 0u8..=255 {
                    for hi in 0u8..=255 {
                        let mut got_buf = [0xFFFFu16; 8];
                        let mut got_px = [0xFFu8; 8];
                        Ppu::write_tile8::<true>(
                            &mut got_buf,
                            &mut got_px,
                            lo,
                            hi,
                            &pairs,
                            prio_bit,
                            h_flip,
                        );

                        let mut got_buf_nopx = [0xFFFFu16; 8];
                        let mut untouched_px = [0xA5u8; 8];
                        Ppu::write_tile8::<false>(
                            &mut got_buf_nopx,
                            &mut untouched_px,
                            lo,
                            hi,
                            &pairs,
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
                        assert_eq!(got_buf_nopx, exp_buf, "nopx buf mismatch lo={lo:#04x} hi={hi:#04x} h_flip={h_flip}");
                        assert_eq!(untouched_px, [0xA5u8; 8], "nopx touched bg_px");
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
                ppu.render_bg::<true>(LCD_WIDTH);
                let expected_line: [u16; LCD_WIDTH] = ppu.buffer[..LCD_WIDTH].try_into().unwrap();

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

                // WRITE_PX=false でも buffer 出力は完全一致し、bg_pixel_buffer は触らない
                ppu.buffer[..LCD_WIDTH].fill(0xDEAD);
                ppu.bg_pixel_buffer.fill(0xA5);
                ppu.render_bg::<false>(LCD_WIDTH);
                assert_eq!(&ppu.buffer[..LCD_WIDTH], &expected_line, "nopx buf cgb={cgb_mode} scx={scx}");
                assert!(ppu.bg_pixel_buffer.iter().all(|&b| b == 0xA5), "nopx touched bg_px");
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
                    ppu.bg_pal_pairs[p] = build_pal_pairs(&ppu.bg_pal_cache[p]);
                }
            }
            let dmg_pal = [DMG_PALETTE[0], DMG_PALETTE[1], DMG_PALETTE[2], DMG_PALETTE[3]];

            for wx in 0u8..=170 {
                ppu.buffer[..LCD_WIDTH].fill(0xBEEF);
                ppu.bg_pixel_buffer.fill(0x55);
                ppu.ly = 0;
                ppu.window_line_counter = 0;
                ppu.write(0xFF4B, wx);
                ppu.render_window::<true>();
                let expected_line: [u16; LCD_WIDTH] = ppu.buffer[..LCD_WIDTH].try_into().unwrap();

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

                // WRITE_PX=false でも buffer 出力は完全一致し、bg_pixel_buffer は触らない
                ppu.buffer[..LCD_WIDTH].fill(0xBEEF);
                ppu.bg_pixel_buffer.fill(0x55);
                ppu.window_line_counter = 0;
                ppu.render_window::<false>();
                assert_eq!(&ppu.buffer[..LCD_WIDTH], &expected_line, "nopx win buf cgb={cgb_mode} wx={wx}");
                assert!(ppu.bg_pixel_buffer.iter().all(|&b| b == 0x55), "nopx win touched bg_px");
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

    #[test]
    fn render_sprites_clz_matches_reference_all_x_flip_and_priority() {
        // 透明画素を含む非対称パターン (lo=0xA4, hi=0x52 -> px: 1,2,1,0,0,3,2,0)
        let lo: u8 = 0xA4;
        let hi: u8 = 0x52;
        for &cgb in &[false, true] {
            for &bg_master in &[false, true] {
                for &x_flip in &[false, true] {
                    for &oam_prio in &[false, true] {
                        let mut ppu = Ppu::new();
                        ppu.cgb_mode = cgb;
                        let lcdc = PPU_ENABLE
                            | SPRITE_ENABLE
                            | if bg_master { BG_WINDOW_ENABLE } else { 0 };
                        ppu.write(0xFF40, lcdc);
                        ppu.write(0xFF48, 0xE4);
                        if cgb {
                            ppu.write(0xFF6A, 0x80);
                            for &rgb in &[0x0000u16, 0x001F, 0x03E0, 0x7C00] {
                                ppu.write(0xFF6B, (rgb & 0xFF) as u8);
                                ppu.write(0xFF6B, (rgb >> 8) as u8);
                            }
                        }
                        ppu.vram[0][16] = lo;
                        ppu.vram[0][17] = hi;
                        let pal = if cgb { ppu.obj_pal_cache[0] } else { ppu.dmg_obp0_cache };
                        let flags = (if x_flip { 0x20 } else { 0 })
                            | (if oam_prio { 0x80 } else { 0 });

                        for x in [0u8, 1, 2, 7, 8, 31, 32, 80, 159, 160, 166, 167, 168] {
                            ppu.ly = 0;
                            ppu.buffer[..LCD_WIDTH].fill(0x1234);
                            let mut bg_px = [0u8; LCD_WIDTH];
                            for px in 0..LCD_WIDTH {
                                bg_px[px] = ((px & 3) as u8) | if (px & 4) != 0 { 0x80 } else { 0 };
                            }
                            ppu.bg_pixel_buffer = bg_px;
                            ppu.oam.fill(0);
                            ppu.oam[0..4].copy_from_slice(&[16, x, 1, flags]);
                            ppu.rebuild_oam_active_lines(8);
                            ppu.collect_sprites();
                            ppu.render_sprites();

                            // リファレンス: 8px 愚直ループ
                            let mut expected = [0x1234u16; LCD_WIDTH];
                            if x > 0 && x < 168 {
                                let screen_x = x.wrapping_sub(8);
                                for col in 0u8..8 {
                                    let px = screen_x.wrapping_add(col);
                                    if px >= LCD_WIDTH as u8 {
                                        continue;
                                    }
                                    let shift = if x_flip { col } else { 7 - col };
                                    let pixel = (((lo >> shift) & 1) | (((hi >> shift) & 1) << 1)) as usize;
                                    if pixel == 0 {
                                        continue;
                                    }
                                    let bp = bg_px[px as usize];
                                    let bg_opaque = (bp & 3) != 0;
                                    let hidden = if cgb {
                                        bg_master && (oam_prio || (bp & 0x80) != 0) && bg_opaque
                                    } else {
                                        oam_prio && bg_opaque
                                    };
                                    if !hidden {
                                        expected[px as usize] = pal[pixel];
                                    }
                                }
                            }
                            assert_eq!(
                                &ppu.buffer[..LCD_WIDTH],
                                &expected[..],
                                "cgb={cgb} bg_master={bg_master} x_flip={x_flip} oam_prio={oam_prio} x={x}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// LCDC bit4=0（符号付きタイルアドレッシング 0x8800 基準）でブランチレス展開
    /// `((raw ^ 0x80) as usize) + 0x80` が全 256 タイル番号および `render_bg` 出力で
    /// リファレンス `(0x100i16 + (raw as i8) as i16) as usize` と完全一致することを検証する。
    #[test]
    fn signed_tile_addressing_matches_reference() {
        for raw in 0u8..=255 {
            let expected = (0x100i16 + (raw as i8) as i16) as usize;
            let got = ((raw ^ 0x80) as usize) + 0x80;
            assert_eq!(got, expected, "raw={raw:#04x}");
        }

        // 実際に render_bg (DMG, signed mode) で境界値 0x00, 0x7F, 0x80, 0xFF を描画確認
        let mut ppu = Ppu::new();
        ppu.write(0xFF40, PPU_ENABLE | BG_WINDOW_ENABLE); // bit4=0 (signed)
        ppu.write(0xFF47, 0xE4);
        // signed 0x00 -> tile 256 (0x1000): color 1
        // signed 0x7F -> tile 383 (0x17F0): color 2
        // signed 0x80 -> tile 128 (0x0800): color 3
        // signed 0xFF -> tile 255 (0x0FF0): color 0
        ppu.vram[0][256 * 16] = 0xFF;
        ppu.vram[0][256 * 16 + 1] = 0x00;
        ppu.vram[0][383 * 16] = 0x00;
        ppu.vram[0][383 * 16 + 1] = 0xFF;
        ppu.vram[0][128 * 16] = 0xFF;
        ppu.vram[0][128 * 16 + 1] = 0xFF;
        ppu.vram[0][255 * 16] = 0x00;
        ppu.vram[0][255 * 16 + 1] = 0x00;

        ppu.vram[0][0x1800] = 0x00;
        ppu.vram[0][0x1801] = 0x7F;
        ppu.vram[0][0x1802] = 0x80;
        ppu.vram[0][0x1803] = 0xFF;
        ppu.ly = 0;
        ppu.render_bg::<false>(LCD_WIDTH);

        assert_eq!(ppu.buffer[0], DMG_PALETTE[1]);
        assert_eq!(ppu.buffer[8], DMG_PALETTE[2]);
        assert_eq!(ppu.buffer[16], DMG_PALETTE[3]);
        assert_eq!(ppu.buffer[24], DMG_PALETTE[0]);
    }

    /// 1 比較スプライト判定 (`ly_plus16.wrapping_sub(y) < sprite_height`) および
    /// `oam_active_lines` 144bit スキャンラインマスクが全 `y ∈ 0..=255` × `ly ∈ 0..144` ×
    /// `sprite_height ∈ {8, 16}`、ならびに OAM 書込・DMA・高さ切替でリファレンスと完全一致することを検証する。
    #[test]
    fn oam_active_lines_and_single_cmp_match_reference_exhaustive() {
        for &sprite_height in &[8u8, 16u8] {
            for ly in 0u8..144 {
                let ly_plus16 = ly.wrapping_add(16);
                for y in 0u8..=255 {
                    let ref_vis = y != 0 && ly_plus16.wrapping_sub(y) < sprite_height && y <= ly_plus16;
                    let fast_vis = ly_plus16.wrapping_sub(y) < sprite_height;
                    assert_eq!(fast_vis, ref_vis, "h={sprite_height} ly={ly} y={y}");
                }
            }

            // 単体スプライト全 y=0..=255 について oam_active_lines と厳密可視判定を全ライン照合
            let mut ppu = Ppu::new();
            ppu.mode = Mode::HBlank;
            let lcdc = PPU_ENABLE | SPRITE_ENABLE | if sprite_height == 16 { SPRITE_SIZE } else { 0 };
            ppu.write(0xFF40, lcdc);
            for y in 0u8..=255 {
                ppu.write(0xFE00, y);
                ppu.write(0xFE01, 16);
                ppu.write(0xFE02, 1);
                ppu.write(0xFE03, 0);
                for ly in 0u8..144 {
                    ppu.ly = ly;
                    ppu.collect_sprites();
                    let ly_plus16 = ly.wrapping_add(16);
                    let expected = y != 0 && ly_plus16.wrapping_sub(y) < sprite_height && y <= ly_plus16;
                    assert_eq!(
                        !ppu.sprite_buffer.is_empty(),
                        expected,
                        "bitmask mismatch h={sprite_height} y={y} ly={ly}"
                    );
                }
            }
        }

        // 複数スプライト（上端・32px境界またぎ・下端）＋高さ切替＋OAM DMA 更新の検証
        let mut ppu = Ppu::new();
        ppu.mode = Mode::HBlank;
        ppu.write(0xFF40, PPU_ENABLE | SPRITE_ENABLE); // 8x8
        let mut dma_src = [0u8; 0xA0];
        dma_src[0..4].copy_from_slice(&[16, 20, 1, 0]);  // ly 0..8
        dma_src[4..8].copy_from_slice(&[44, 30, 2, 0]);  // ly 28..36 (word 0->1 境界またぎ)
        dma_src[8..12].copy_from_slice(&[156, 40, 3, 0]); // ly 140..144
        ppu.oam_dma_copy_from(&dma_src);

        for ly in 0u8..144 {
            ppu.ly = ly;
            ppu.collect_sprites();
            let exp_visible = (ly < 8) || (28..36).contains(&ly) || (140..144).contains(&ly);
            assert_eq!(!ppu.sprite_buffer.is_empty(), exp_visible, "8x8 ly={ly}");
        }

        // 8x16 へ切替（OAM は触らない）→ 自動的にビットマスク再構築されること
        ppu.write(0xFF40, PPU_ENABLE | SPRITE_ENABLE | SPRITE_SIZE);
        for ly in 0u8..144 {
            ppu.ly = ly;
            ppu.collect_sprites();
            let exp_visible = (ly < 16) || (28..44).contains(&ly) || (140..144).contains(&ly);
            assert_eq!(!ppu.sprite_buffer.is_empty(), exp_visible, "8x16 ly={ly}");
        }
    }

    /// Window 遮蔽クリッピング (`render_bg(bg_width)` + `render_window`) が、
    /// DMG/CGB × `scx ∈ 0..8` × `wx ∈ 0..=170` の全組み合わせで全幅 BG 描画後上書きと
    /// `buffer` および `bg_pixel_buffer` の両面でビット完全一致することを検証する。
    #[test]
    fn window_occlusion_clipping_matches_full_bg_draw() {
        for cgb_mode in [false, true] {
            let mut ppu = Ppu::new();
            ppu.cgb_mode = cgb_mode;
            ppu.write(
                0xFF40,
                PPU_ENABLE | WINDOW_ENABLE | BG_WINDOW_ENABLE | TILE_DATA_ADDRESSING_MODE | WINDOW_TILE_MAP,
            );
            ppu.write(0xFF47, 0xE4);
            ppu.write(0xFF4A, 0);

            if cgb_mode {
                ppu.write(0xFF68, 0x80);
                for p in 0..8u16 {
                    for c in 0..4u16 {
                        let rgb = ((p * 3 + c + 1) & 0x1F) | (((c * 5) & 0x1F) << 5) | (((p * 2) & 0x1F) << 10);
                        ppu.write(0xFF69, rgb as u8);
                        ppu.write(0xFF69, (rgb >> 8) as u8);
                    }
                }
            }

            // BG (0x9800) と Window (0x9C00) で異なるタイルパターンを配置
            for t in 0..8usize {
                ppu.vram[0][t * 16] = (t as u8).wrapping_mul(0x35) ^ 0xA1;
                ppu.vram[0][t * 16 + 1] = (t as u8).wrapping_mul(0x53) ^ 0x5C;
                ppu.vram[1][t * 16] = (t as u8).wrapping_mul(0x71) ^ 0x1E;
                ppu.vram[1][t * 16 + 1] = (t as u8).wrapping_mul(0x17) ^ 0xC3;
            }
            for col in 0..32usize {
                ppu.vram[0][0x1800 + col] = (col % 8) as u8;
                ppu.vram[1][0x1800 + col] = ((col & 7) as u8) | (((col & 1) as u8) << 3) | (((col & 2) as u8) << 4);
                ppu.vram[0][0x1C00 + col] = ((col + 3) % 8) as u8;
                ppu.vram[1][0x1C00 + col] = (((col + 5) & 7) as u8) | (((col & 2) as u8) << 2) | 0x80;
            }

            for scx in [0u8, 1, 3, 7, 13] {
                ppu.scx = scx;
                for wx in 0u8..=170 {
                    ppu.ly = 0;
                    ppu.write(0xFF4B, wx);

                    // リファレンス: 全幅 BG → Window 上書き
                    ppu.buffer[..LCD_WIDTH].fill(0xCAFE);
                    ppu.bg_pixel_buffer.fill(0xCC);
                    ppu.window_line_counter = 0;
                    ppu.render_bg::<true>(LCD_WIDTH);
                    ppu.render_window::<true>();
                    let ref_buf: [u16; LCD_WIDTH] = ppu.buffer[..LCD_WIDTH].try_into().unwrap();
                    let ref_px = ppu.bg_pixel_buffer;

                    // 遮蔽クリップ版: Mode::Drawing と同条件で bg_width のみ描画
                    ppu.buffer[..LCD_WIDTH].fill(0xDEAD);
                    ppu.bg_pixel_buffer.fill(0x33);
                    ppu.window_line_counter = 0;
                    let win_active = wx < (LCD_WIDTH as u8 + 7);
                    let bg_width = if win_active { wx.saturating_sub(7) as usize } else { LCD_WIDTH };
                    if bg_width > 0 {
                        ppu.render_bg::<true>(bg_width);
                    }
                    if win_active {
                        ppu.render_window::<true>();
                    }
                    assert_eq!(&ppu.buffer[..LCD_WIDTH], &ref_buf, "buf cgb={cgb_mode} scx={scx} wx={wx}");
                    assert_eq!(ppu.bg_pixel_buffer, ref_px, "px cgb={cgb_mode} scx={scx} wx={wx}");
                }
            }
        }
    }
}
