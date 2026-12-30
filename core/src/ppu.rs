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

/// IF のビット
const VBLANK_IRQ: u8 = 1 << 0;
const STAT_IRQ: u8 = 1 << 1;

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

/// 1 行の M-cycle 数と、そのうちモード 2 の分
const LINE_CYCLES: u8 = 114;
const OAM_SCAN_CYCLES: u8 = 20;

/// モード 3 の開始から左端の画素が出るまでのドット数（SCX の端数を除く）。
/// CPU の書き込みは M-cycle 単位でしか位置が決まらないため、[`Ppu::draw_before_write`] の補正値と合わせて、
/// mealybug-tearoom-tests の実機画像との不一致が最も少なくなる値を選んでいる。
const FIRST_PIXEL_DOTS: i32 = 11;

/// モード 3 の最短の M-cycle 数。
const MIN_DRAWING_CYCLES: u8 = 43;

/// [`Ppu::hblank_dot`] がこの値の行では、HBlank 割り込みが 1 M-cycle 遅れる（gambatte の `m2int_m0irq`・`m0int_m0stat`・
/// `m0enable` による推定）。
const LATE_HBLANK_DOT: u8 = 3;

/// [`Ppu::irqs_visible`] のうち、割り込みではなく、遅らせている HBlank DMA を表すビット。
const HBLANK_DMA: u8 = 0x80;

/// DMG グリーン 4 色パレット
const DMG_PALETTE: [u16; 4] = [
    encode_color(rgb555(0xE0, 0xF8, 0xD0)),
    encode_color(rgb555(0x88, 0xC0, 0x70)),
    encode_color(rgb555(0x34, 0x68, 0x56)),
    encode_color(rgb555(0x0E, 0x18, 0x20)),
];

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

/// 描画バッファ前後の余白。行の左右端で欠けるタイルも 8px 単位のまま描けるようにする。
const LINE_PAD: usize = 8;
/// 余白込みの 1 行の長さ。この範囲を切り出すと画面 x の画素は `[x + LINE_PAD]` にある。
const LINE_SPAN: usize = LCD_WIDTH + 2 * LINE_PAD;

/// 1 行分のビット列。ビット 0 (先頭バイトの MSB) が左端で、最長の用途でも 24 バイトに収まる。
type LineBits = [u8; 24];

/// `pos` ビット目から 8px 分を取り出す（左端 = bit7）。
#[inline(always)]
fn bits8(bits: &LineBits, pos: usize) -> u8 {
    let i = (pos >> 3).min(22);
    ((u16::from_be_bytes([bits[i], bits[i + 1]]) << (pos & 7)) >> 8) as u8
}

/// `pos` ビット目からの 8px へ `v` を OR する。
#[inline(always)]
fn or_bits8(bits: &mut LineBits, pos: usize, v: u8) {
    let i = (pos >> 3).min(22);
    let [a, b] = (((v as u16) << 8) >> (pos & 7)).to_be_bytes();
    bits[i] |= a;
    bits[i + 1] |= b;
}

/// スプライト優先度判定に必要な BG / Window の情報。タイル単位のまま持ち、先頭 1 バイトは余白
/// （画面 x の画素は `x + 8 + SCX の端数` ビット目）。
#[derive(Default)]
struct BgMask {
    /// 色番号 1–3 の画素
    opaque: LineBits,
    /// そのうち CGB 属性 bit7 (BG 優先) が立ったタイルの画素
    front: LineBits,
}

impl BgMask {
    /// `pos` ビット目以降を Window 側の `tiles` タイル分で置き換える。
    fn overlay(&mut self, win: &BgMask, pos: usize, tiles: usize) {
        for (dst, src) in [(&mut self.opaque, &win.opaque), (&mut self.front, &win.front)] {
            let shift = 8 - (pos & 7);
            let mut i = pos >> 3;
            let mut carry = dst[i] & !(0xFF >> (pos & 7));
            for &w in &src[1..=tiles] {
                let v = (w as u16) << shift;
                dst[i] = carry | (v >> 8) as u8;
                carry = v as u8;
                i += 1;
            }
            dst[i] = carry;
        }
    }
}

/// タイル 1 行 (下位バイト = 下位プレーン、上位バイト = 上位プレーン) の左右反転。
#[inline(always)]
fn flip_tile_row(v: u32) -> u32 {
    (v.reverse_bits() >> 16).swap_bytes().rotate_right(16)
}

/// タイル 1 行の 8 画素の色番号を、左端を最上位とする 2bit × 8 に詰める。
#[inline(always)]
fn pack_tile_row(v: u32) -> usize {
    (EXPAND_2BPP[(v & 0xFF) as usize] as u32 | ((EXPAND_2BPP[(v >> 8 & 0xFF) as usize] as u32) << 1))
        as usize
}

/// タイル 1 行を 2px ペア LUT で展開して書き出す。
#[inline(always)]
fn blit_tile_row(dst: &mut [u16; 8], v: u32, pairs: &[u32; 16]) {
    // 両プレーンとも全ビットが同じなら 8px 単色（空白タイルが多数を占めるため先に判定）
    let words = if (v ^ (v << 1)) & 0xFEFE == 0 {
        // pairs[c * 5] = 色 c が 2 つ並んだペア
        [pairs[(((v & 1) | ((v >> 7) & 2)) * 5) as usize & 15]; 4]
    } else {
        let packed = pack_tile_row(v);
        [
            pairs[packed >> 12 & 15],
            pairs[packed >> 8 & 15],
            pairs[packed >> 4 & 15],
            pairs[packed & 15],
        ]
    };
    // `dst` は 2 バイト整列しか保証されないが、Cortex-M7 は非整列 32bit ストアを 1 命令で行える
    unsafe { (dst.as_mut_ptr() as *mut [u32; 4]).write_unaligned(words) };
}

/// タイルマップ上の描画開始位置。
struct TileCursor {
    /// マップ行の先頭 (VRAM オフセット)
    map_row: usize,
    /// 開始列 (0–31、右端で折り返す)
    col: usize,
    /// タイル内の行 (0–7)
    row: usize,
}

/// 1 行の BG のタイルの並び。
#[derive(Clone, Copy)]
struct BgTiles {
    /// 左端で捨てる画素数 (0–7)
    skip: u8,
    /// 左端のタイルのマップ上の列。32 で折り返す
    col: u8,
}

/// `dst` をタイル 1 行ずつ (8px 単位) で埋める。BG と Window の共通処理。
/// `MASK` はスプライトのある行でだけ必要になる `mask` を生成するか。
fn draw_tiles<const CGB: bool, const MASK: bool, const PALETTES: usize>(
    vram: &[[u8; 0x2000]; 2],
    pairs: &[[u32; 16]; PALETTES],
    lcdc: u8,
    at: TileCursor,
    dst: &mut [u16],
    mask: &mut BgMask,
) {
    // unsigned (0x8000 基準): そのまま 0..=255
    // signed   (0x8800 基準): 0..=127 -> 256..=383, 128..=255 -> 128..=255
    if lcdc & TILE_DATA_ADDRESSING_MODE != 0 {
        draw_biased_tiles::<CGB, MASK, PALETTES, 0>(vram, pairs, at, dst, mask);
    } else {
        draw_biased_tiles::<CGB, MASK, PALETTES, 0x80>(vram, pairs, at, dst, mask);
    }
}

/// [`draw_tiles`] の本体。タイル番号の補正 `BIAS` を定数にして、ループで使うレジスタを空ける。
///
/// VRAM を 1 本の配列として索引すると、Cortex-M7 ではレジスタが足りず退避が増えて遅くなる。
/// 128bit 単位の書き込みは 0.2% しか縮まず、`unsafe` を増やすほどではない（いずれも m7_bench で計測）。
fn draw_biased_tiles<const CGB: bool, const MASK: bool, const PALETTES: usize, const BIAS: u8>(
    vram: &[[u8; 0x2000]; 2],
    pairs: &[[u32; 16]; PALETTES],
    at: TileCursor,
    dst: &mut [u16],
    mask: &mut BgMask,
) {
    let tiles: &[u8; 32] = vram[0][at.map_row..][..32].try_into().unwrap();
    let attrs: &[u8; 32] = vram[1][at.map_row..][..32].try_into().unwrap();
    // `& 7` で番地が必ずバンクに収まり、境界検査が消える
    let row = (at.row & 7) << 1;
    let mut col = at.col;

    let masks = mask.opaque[1..].iter_mut().zip(mask.front[1..].iter_mut());
    for (px, (opaque, front)) in dst.chunks_exact_mut(8).zip(masks) {
        let c = col & 31;
        col += 1;
        let attr = if CGB { attrs[c] } else { 0 };
        let row = if attr & 0x40 != 0 { row ^ 14 } else { row };
        let addr = (((tiles[c] ^ BIAS) as usize + BIAS as usize) << 4) | row;
        let bank = &vram[(attr >> 3 & 1) as usize];
        let mut v = u16::from_le_bytes([bank[addr], bank[addr + 1]]) as u32;
        if attr & 0x20 != 0 {
            v = flip_tile_row(v);
        }
        if MASK {
            *opaque = (v | (v >> 8)) as u8;
            *front = if attr & 0x80 != 0 { *opaque } else { 0 };
        }
        let pal = if CGB { (attr & 7) as usize } else { 0 };
        blit_tile_row(px.try_into().unwrap(), v, &pairs[pal]);
    }
}

/// Window の開始時に、タイルを読み直す間だけ画素の出力が止まるドット数。
const WINDOW_START_DOTS: u8 = 6;

/// スプライトのタイルを読む間に、画素の出力が止まるドット数の計算。
struct SpriteDelays {
    fine_x: u8,
    /// BG の各タイルについて、読み終わりを待ったドット数。同じタイルでは 1 度しか待たない
    waited: [u8; 22],
}

impl SpriteDelays {
    fn new(fine_x: u8) -> Self {
        Self { fine_x, waited: [0; 22] }
    }

    /// OAM の X 座標が `x` のスプライトで増える分。
    #[inline(always)]
    fn add(&mut self, x: u8) -> u32 {
        if x >= 168 {
            return 0;
        }
        let pos = x + self.fine_x;
        let wait = 5u8.saturating_sub(pos & 7);
        let waited = &mut self.waited[(pos >> 3) as usize];
        let extra = wait.saturating_sub(*waited);
        *waited += extra;
        6 + extra as u32
    }
}

#[derive(Clone, Copy)]
struct SpriteData {
    x: u8,
    y: u8,
    tile_num: u8,
    flags: u8,
}

/// OAM DMA の転送中に順番が来て、PPU が走査 (モード 2) で見つけられないスプライト。
struct OamScanBlock {
    transferring: bool,
    /// 転送中のとき、次の走査で見つけられない最初のスプライトの OAM 番号
    since: u8,
    /// 転送が始まるまでに調べたスプライトを、もう集めたか
    collected: bool,
    /// 次の走査のうち、すでに終わった転送が隠したスプライト（OAM 番号 n = MSB から n 番目）
    ended: u64,
    /// 直前の走査で隠れたスプライト。`Ppu::oam_lines` の要素と同じ並び
    hidden: [u32; 2],
}

impl OamScanBlock {
    const fn new() -> Self {
        Self { transferring: false, since: 0, collected: false, ended: 0, hidden: [0; 2] }
    }

    /// OAM 番号が `n` 以上のスプライト
    fn sprites_from(n: u8) -> u64 {
        u64::MAX >> n
    }

    /// `next_sprite` は次に調べるスプライトの OAM 番号。走査が始まっていなければ 0、終わる直前なら 40。
    fn set(&mut self, transferring: bool, next_sprite: u8) {
        if self.transferring {
            self.ended |= Self::sprites_from(self.since) & !Self::sprites_from(next_sprite);
        }
        self.transferring = transferring;
        self.since = next_sprite;
    }

    fn hidden(&self) -> [u32; 2] {
        let current = if self.transferring { Self::sprites_from(self.since) } else { 0 };
        let hidden = self.ended | current;
        [(hidden >> 32) as u32, hidden as u32]
    }

    /// 次の行の走査に備える。転送は前の行から続いているものとして扱う。
    fn start_line(&mut self) {
        self.since = 0;
        self.collected = false;
        self.ended = 0;
    }

    /// 走査を終える。スプライトをもう集めてあれば true を返す。
    #[inline(always)]
    fn finish_scan(&mut self) -> bool {
        if !self.transferring && self.ended == 0 {
            self.hidden = [0; 2];
            return false;
        }
        self.hidden = self.hidden();
        let collected = self.collected;
        self.start_line();
        collected
    }
}

/// CGB の STAT と LYC への書き込みのうち、まだ効いていないもの。
#[derive(Clone, Copy)]
enum LateWrite {
    /// 行の境目か HBlank の始まりと同じ M-cycle に書かれた STAT。[`Ppu::write_misses_line_event`] と
    /// [`Ppu::write_misses_hblank`] を参照
    Stat(u8),
    /// LYC。書いた M-cycle の終わりに効く。[`Ppu::write_misses_hblank`] なら、さらに 1 M-cycle 遅れる
    Lyc(u8),
    /// LY と同時に、今の行から次の行の番号へ変えた LYC。LY=LYC が途切れないので割り込みにならない（DMG でも起きる）
    LycFollowsLy,
}

/// 即値オフセットで届くよう、大きな配列は末尾に置く（[`crate::mmu::Mmu`] と同じ理由）。
#[repr(C)]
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
    /// VBK (0xFF4F): 現在の VRAM バンク番号 (0 or 1)
    vbk: u8,
    oam: [u8; 0xA0],
    /// CGB で OAM の後ろ (0xFEA0–0xFEFF) にある RAM。DMG にはない
    after_oam: [u8; 0x60],
    /// OAMScan で収集したスプライト（最大10）
    sprite_buffer: heapless::Vec<SpriteData, 10>,
    /// `sprite_buffer` を集めたときのスプライトの集合（`oam_lines` と同じ並び）
    sprite_set: [u32; 2],
    /// OAM DMA のために走査で見つけられないスプライト
    oam_scan_block: OamScanBlock,
    /// ウィンドウ内部 Y カウンタ（VBlank でリセット）
    window_line_counter: u8,
    /// このフレームで LY=WY になったか。以後 WY を変えても、次の VBlank まで Window は出続ける
    window_triggered: bool,
    /// この行で描き終えた画素数。行の途中でレジスタが変わったときだけ、描画の終わりを待たずに進む
    drawn: u8,
    /// この行でモード 3 が最短より延びる M-cycle 数
    drawing_extra: u8,
    /// この行のモード 3 の最短の M-cycle 数
    drawing_base: u8,
    /// そのうち、SCX の端数とスプライトによる分（ドット数）
    fetch_dots: u8,
    /// `sprite_dots` を計算したときの SCX の端数。OAM が変わったら無効値 `u8::MAX` にする
    sprite_dots_fine_x: u8,
    /// `sprite_dots` を計算したときのスプライトの集合（`oam_lines` の要素）
    sprite_dots_set: [u32; 2],
    /// スプライトでモード 3 が延びるドット数。同じスプライトが続く行で使い回す
    sprite_dots: u32,
    /// HBlank に入ってから割り込みが起きるまでの 1 M-cycle の間か
    hblank_irq_delay: bool,
    /// この行のモード 3 の長さを、4 で割った余りのドット数。HBlank 割り込みの時刻を決める
    hblank_dot: u8,
    /// HBlank を、モード 2 の割り込みが起きる行末の 1 M-cycle 前で区切っているか
    splits_line_end: bool,
    double_speed: bool,
    /// 倍速で、PPU の 1 M-cycle のうち前半が過ぎたか。CPU の 1 M-cycle は PPU の半分にあたる。通常速度では常に false
    pub half_elapsed: bool,
    /// この行の途中で、描画に関わるレジスタが書かれたか
    line_split: bool,
    /// 途中まで描いた行の、左端で捨てる画素数。実機は行の最初にしか SCX の下位 3bit を見ない
    line_fine_x: u8,
    /// 途中まで描いた行の BG の並び。列は SCX の上位 5bit からの差
    line_bg: BgTiles,
    /// 途中まで描いた行で、すでに始まっている Window の WX
    line_wx: Option<u8>,
    /// WX がこの値より小さい Window は、位置を通り過ぎたためこの行ではもう始まらない
    line_wx_min: u8,
    /// この行の途中で無効になった Window が、画素の出力を止めたドット数
    stopped_window_dots: u8,
    /// 行末にある 2 回の LY=WY の比較のうち、レジスタが書かれる前に済ませた回数
    wy_checks: u8,
    cycle: u8,
    /// 直前の M-cycle で起きた割り込み（IF のビット）。IF を読めば見えるが、CPU が受け付けるのは次の M-cycle から
    irqs_visible: u8,
    /// CPU が受け付ける VBlank 割り込みがあるか
    vblank_irq: bool,
    /// CPU が受け付ける STAT 割り込みがあるか
    pub stat_irq: bool,
    /// STAT 割り込み線のレベル。各要因の OR で、立ち上がりだけが割り込みになる
    stat_line: bool,
    /// 153 行目で LY が 0 に戻ってから、LYC と比べられるまでの 1 M-cycle の間か
    lyc_compare_delay: bool,
    /// 行末の 1 M-cycle の間、モード 2 の要因が割り込み線を立てているか
    mode2_line: bool,
    /// 次に [`Self::emulate_cycle`] で進めたときに反映する書き込み
    late_write: Option<LateWrite>,
    /// LCD を止めてから経過した行数（LCD 動作中は 0）
    off_lines: u8,
    /// LCD ON 直後の行の、モード 3 が終わるまでの間か。OAM 走査は行われず、その間は CPU からモード 0 に見える
    first_line: bool,
    /// HBlank 突入フラグ（HBlank DMA のトリガーに使用）
    pub hblank_trigger: bool,
    /// 遅らせていた HBlank DMA が始まる時刻になったか
    hblank_dma_due: bool,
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
    /// `oam_lines` 構築時のスプライト高さ (8 or 16)
    oam_cached_height: u8,
    /// OAM の Y 座標または DMA 転送で変更が入ったか
    oam_y_dirty: bool,
    /// 各スキャンラインにかかるスプライトの集合（OAM 番号 n = 要素 n/32 の MSB から n%32 番目）。
    /// OAM の Y 座標かスプライト高さが変わったときに遅延再構築する
    oam_lines: [[u32; 2]; LCD_HEIGHT],
    /// VRAM: バンク 0 (0x8000-0x9FFF) + バンク 1 (CGB 専用)
    vram: [[u8; 0x2000]; 2],
    /// 画面 (`LINE_PAD..LINE_PAD + 160 * 144`) と、その前後の余白
    buffer: [u16; LCD_WIDTH * LCD_HEIGHT + 2 * LINE_PAD],
}

// Teensy の表示転送は `pixel_buffer()` を 2px = 32bit 単位で読む。整列が崩れると黙って低速な経路へ落ちる。
const _: () = assert!((core::mem::offset_of!(Ppu, buffer) + LINE_PAD * 2) % 4 == 0);

/// パレット RAM の `idx` バイト目を含む色。
fn palette_color(ram: &[u8; 64], idx: usize) -> u16 {
    encode_color(u16::from_le_bytes([ram[idx & !1], ram[idx | 1]]))
}

/// パレット RAM へ書いた後の BCPS / OCPS。bit 7 が立っていれば番地が進む。
fn next_palette_index(spec: u8) -> u8 {
    if spec & 0x80 != 0 { 0x80 | (spec + 1) & 0x3F } else { spec }
}

impl Ppu {
    pub fn new() -> Self {
        let dmg0 = [DMG_PALETTE[0]; 4];
        let obp0 = [0, DMG_PALETTE[0], DMG_PALETTE[0], DMG_PALETTE[0]];
        let white = [encode_color(0xFFFF); 4];
        Self {
            cgb_mode: false,
            mode: Mode::HBlank,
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
            cycle: 114,
            vram: [[0u8; 0x2000]; 2],
            vbk: 0,
            oam: [0; 0xA0],
            after_oam: [0; 0x60],
            buffer: [0; LCD_WIDTH * LCD_HEIGHT + 2 * LINE_PAD],
            sprite_buffer: heapless::Vec::new(),
            sprite_set: [0; 2],
            oam_scan_block: OamScanBlock::new(),
            window_line_counter: 0,
            window_triggered: false,
            drawn: 0,
            drawing_extra: 0,
            drawing_base: MIN_DRAWING_CYCLES,
            double_speed: false,
            half_elapsed: false,
            hblank_dot: 0,
            splits_line_end: false,
            fetch_dots: 0,
            sprite_dots_fine_x: u8::MAX,
            sprite_dots_set: [0; 2],
            sprite_dots: 0,
            hblank_irq_delay: false,
            line_split: false,
            line_fine_x: 0,
            line_bg: BgTiles { skip: 0, col: 0 },
            line_wx: None,
            line_wx_min: 0,
            stopped_window_dots: 0,
            wy_checks: 0,
            irqs_visible: 0,
            lyc_compare_delay: false,
            mode2_line: false,
            late_write: None,
            vblank_irq: false,
            stat_irq: false,
            stat_line: false,
            off_lines: 0,
            first_line: false,
            hblank_trigger: false,
            hblank_dma_due: false,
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
            oam_lines: [[0; 2]; LCD_HEIGHT],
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
            core::ptr::addr_of_mut!((*dst).mode).write(Mode::HBlank);
            core::ptr::addr_of_mut!((*dst).sprite_dots_fine_x).write(u8::MAX);
            core::ptr::addr_of_mut!((*dst).line_wx).write(None);
            core::ptr::addr_of_mut!((*dst).late_write).write(None);
            core::ptr::addr_of_mut!((*dst).cycle).write(114);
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
        if self.visible_mode() == Mode::Drawing {
            0xFF
        } else {
            self.vram[(self.vbk & 1) as usize][addr as usize & 0x1FFF]
        }
    }

    /// VRAM (`0x8000..=0x9FFF`, 選択中バンク) への書き込み。
    #[inline(always)]
    pub fn write_vram(&mut self, addr: u16, val: u8) {
        if self.visible_mode() != Mode::Drawing {
            self.vram[(self.vbk & 1) as usize][addr as usize & 0x1FFF] = val;
        }
    }

    /// HDMA の転送先となる、選択中バンクの 16 バイト。
    /// Mode 3 中と VRAM 末尾を超えた `offset` は書き込みが無視されるため `None`。
    pub fn vram_block_mut(&mut self, offset: u16) -> Option<&mut [u8; 16]> {
        if self.visible_mode() == Mode::Drawing {
            return None;
        }
        self.vram[(self.vbk & 1) as usize].get_mut(offset as usize..)?.first_chunk_mut()
    }

    pub fn read(&self, addr: u16) -> u8 {
        match addr {
            0x8000..=0x9FFF => self.read_vram(addr),
            0xFE00..=0xFE9F => {
                if matches!(self.visible_mode(), Mode::Drawing | Mode::OAMScan) {
                    0xFF
                } else {
                    self.oam[addr as usize & 0xFF]
                }
            }
            0xFEA0..=0xFEFF => match self.visible_mode() {
                Mode::Drawing | Mode::OAMScan => 0xFF,
                _ if self.cgb_mode => self.after_oam[addr as usize - 0xFEA0],
                _ => 0x00,
            },
            0xFF40 => self.lcdc,
            0xFF41 if self.cycle == 1 && self.lyc_released() => {
                0x80 | self.stat & !LYC_EQ_LY | self.visible_mode() as u8
            }
            0xFF41 => 0x80 | self.stat | self.visible_mode() as u8,
            0xFF42 => self.scy,
            0xFF43 => self.scx,
            0xFF44 => self.visible_ly(),
            0xFF45 => self.lyc,
            0xFF47 => self.bgp,
            0xFF48 => self.obp0,
            0xFF49 => self.obp1,
            0xFF4A => self.wy,
            0xFF4B => self.wx,
            // CGB レジスタ（DMG では MMU が 0xFF を返すのでここには来ない）
            0xFF4F => self.vbk | 0xFE, // 上位 7bit は 1 固定
            0xFF68 => self.bcps | 0x40, // bit6 は 1 固定
            0xFF69 | 0xFF6B if self.palette_ram_locked() => 0xFF,
            0xFF69 => self.bg_palette_ram[(self.bcps & 0x3F) as usize],
            0xFF6A => self.ocps | 0x40,
            0xFF6B => self.obj_palette_ram[(self.ocps & 0x3F) as usize],
            0xFF6C => self.opri | 0xFE,
            _ => 0xFF,
        }
    }

    pub fn write(&mut self, addr: u16, val: u8) {
        if self.write_splits_line(addr, val) {
            self.draw_before_write(addr, val);
        }
        let controls_window = self.write_controls_window(addr, val);
        if controls_window {
            self.check_wy_before_write();
        }
        match addr {
            0x8000..=0x9FFF => self.write_vram(addr, val),
            0xFE00..=0xFE9F => {
                if !matches!(self.visible_mode(), Mode::Drawing | Mode::OAMScan) {
                    let off = addr as usize & 0xFF;
                    self.oam[off] = val;
                    self.sprite_dots_fine_x = u8::MAX;
                    if (off & 3) == 0 {
                        self.oam_y_dirty = true;
                    }
                }
            }
            0xFEA0..=0xFEFF => {
                if self.cgb_mode && !matches!(self.visible_mode(), Mode::Drawing | Mode::OAMScan) {
                    self.after_oam[addr as usize - 0xFEA0] = val;
                }
            }
            0xFF40 => self.write_lcdc(val),
            0xFF41 if self.write_misses_hblank() => self.late_write = Some(LateWrite::Stat(val)),
            0xFF41 if self.write_misses_line_event() => {
                self.stat_irq |= self.late_mode2_enable_raises_irq(val);
                // モード 1 と 2 の割り込みの有効・無効だけは間に合う（gambatte の `m1irq_disable` と `late_enable_ly0` による推定）
                const IN_TIME: u8 = VBLANK_INT | OAM_SCAN_INT;
                self.stat = (self.stat & !IN_TIME) | (val & IN_TIME);
                self.late_write = Some(LateWrite::Stat(val));
            }
            0xFF41 => {
                self.stat_irq |= self.stat_write_raises_irq(val);
                let changed = self.stat ^ val;
                self.stat = (self.stat & LYC_EQ_LY) | (val & 0x78);
                // 変わらないときは、高速パスが位置を合わせずに書くことがある
                if changed & OAM_SCAN_INT != 0 {
                    self.split_line_end();
                }
                if self.ly_is_changing() {
                    self.mode2_line = val & OAM_SCAN_INT != 0;
                }
                self.stat_line = self.stat_level(self.stat, self.matches_lyc(self.lyc));
            }
            0xFF42 => self.scy = val,
            0xFF43 => {
                self.scx = val;
                // SCX の端数は、モード 3 が STAT に見えてからの 1 M-cycle まで間に合う（gambatte の `late_scx4` による推定）
                if self.line_split && self.starts_drawing() {
                    self.fetch_dots = self.count_fetch_dots();
                    self.update_drawing_extra();
                }
            }
            0xFF44 => {}
            0xFF45 if self.delays_lyc_write() => self.late_write = Some(LateWrite::Lyc(val)),
            0xFF45 => self.stat_irq |= self.set_lyc(val),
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
                    self.bcps = val & 0xBF;
                }
            }
            0xFF69 => {
                if self.cgb_mode {
                    let idx = (self.bcps & 0x3F) as usize;
                    if !self.palette_ram_locked() {
                        self.bg_palette_ram[idx] = val;
                        let pal = idx >> 3;
                        self.bg_pal_cache[pal][(idx >> 1) & 3] = palette_color(&self.bg_palette_ram, idx);
                        self.bg_pal_pairs[pal] = build_pal_pairs(&self.bg_pal_cache[pal]);
                    }
                    self.bcps = next_palette_index(self.bcps);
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
                    if !self.palette_ram_locked() {
                        self.obj_palette_ram[idx] = val;
                        self.obj_pal_cache[idx >> 3][(idx >> 1) & 3] = palette_color(&self.obj_palette_ram, idx);
                    }
                    self.ocps = next_palette_index(self.ocps);
                }
            }
            0xFF6C => {
                if self.cgb_mode {
                    self.opri = val & 0x01;
                }
            }
            _ => {}
        }
        if controls_window {
            self.check_wy_after_write(addr);
        }
        if self.line_split && matches!(addr, 0xFF40 | 0xFF4A | 0xFF4B) {
            self.update_drawing_extra();
        }
    }

    #[inline(never)]
    fn rebuild_oam_lines(&mut self, sprite_height: u8) {
        self.oam_lines = [[0; 2]; LCD_HEIGHT];
        for (i, entry) in self.oam.chunks_exact(4).enumerate() {
            // OAM の Y は画面 y + 16
            let top = entry[0] as usize;
            let bottom = (top + sprite_height as usize).min(LCD_HEIGHT + 16);
            let bit = 0x8000_0000u32 >> (i & 31);
            for y in top.max(16)..bottom {
                self.oam_lines[y - 16][i >> 5] |= bit;
            }
        }
        self.oam_cached_height = sprite_height;
        self.oam_y_dirty = false;
    }

    /// `ly` 行目にかかるスプライトを、`hidden` を除いて集める。
    fn collect_sprites(&mut self, ly: u8, hidden: [u32; 2]) {
        self.sprite_buffer.clear();
        if self.lcdc & SPRITE_ENABLE == 0 {
            return;
        }
        let sprite_height: u8 = if self.lcdc & SPRITE_SIZE != 0 { 16 } else { 8 };
        if self.oam_y_dirty || self.oam_cached_height != sprite_height {
            self.rebuild_oam_lines(sprite_height);
        }
        let line = self.oam_lines[ly as usize];
        self.sprite_set = [line[0] & !hidden[0], line[1] & !hidden[1]];
        'words: for (word, &line) in self.sprite_set.iter().enumerate() {
            let mut rest = line;
            while rest != 0 {
                let n = rest.leading_zeros();
                rest &= !(0x8000_0000 >> n);
                let at = (word * 32 + n as usize) * 4;
                let entry: &[u8; 4] = self.oam[at..at + 4].try_into().unwrap();
                let [y, x, tile_num, flags] = *entry;
                if self.sprite_buffer.push(SpriteData { x, y, tile_num, flags }).is_err() {
                    break 'words;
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

    /// 描画中に `addr` へ `val` を書くと、画面の残りの部分が変わるか。
    /// 真になる書き込みは、実行位置を正確に合わせてから [`Self::write`] へ渡すこと。
    #[inline(always)]
    pub fn write_splits_line(&self, addr: u16, val: u8) -> bool {
        self.mode == Mode::Drawing && self.draw_register(addr).is_some_and(|old| old != val)
    }

    /// 行の途中で変えると、そこから右の画素だけに効くレジスタの値。
    /// CGB のパレット RAM は、実機ではモード 3 中に書けないため含めない。
    fn draw_register(&self, addr: u16) -> Option<u8> {
        Some(match addr {
            0xFF40 => self.lcdc,
            0xFF42 => self.scy,
            0xFF43 => self.scx,
            0xFF47 => self.bgp,
            0xFF48 => self.obp0,
            0xFF49 => self.obp1,
            0xFF4B => self.wx,
            _ => return None,
        })
    }

    /// この行の左端で捨てる画素数。
    fn fine_x(&self) -> u8 {
        if self.drawn > 0 { self.line_fine_x } else { self.scx & 7 }
    }

    /// 出力中の画素の位置。画面の左端に達する前は負になる。出力中の Window が始まるときの停止は含めない。
    fn output_x(&self) -> i32 {
        let elapsed = match self.mode {
            Mode::Drawing => (self.drawing_cycles() - self.cycle) as i32,
            _ => -(self.cycle as i32),
        };
        let mut x = (elapsed + self.first_line_lead() as i32) * 4 - FIRST_PIXEL_DOTS - self.fine_x() as i32;
        // 左から順に、スプライトのタイルを読む間だけ出力が止まる
        let mut sprites = self.sprite_buffer.clone();
        sprites.sort_unstable_by_key(|s| s.x);
        let mut delays = SpriteDelays::new(self.fine_x());
        for s in &sprites {
            let left = s.x as i32 - 8;
            if x <= left {
                break;
            }
            x = left.max(x - delays.add(s.x) as i32);
        }
        x - self.stopped_window_dots as i32
    }

    /// Window が有効で、LY=WY になった後か。
    #[inline(always)]
    fn window_enabled(&self) -> bool {
        self.lcdc & WINDOW_ENABLE != 0 && self.window_triggered
    }

    /// まだ Window が始まっていないとき、この行で始まるか。
    #[inline(always)]
    fn window_will_start(&self) -> bool {
        self.window_enabled() && (self.line_wx_min..167).contains(&self.wx)
    }

    /// WX がこの値より小さい Window は、画素 `x` を出力中に `addr` を書いても間に合わない。
    /// 書いた値が比較に届くまでの時間はレジスタごとに違う（gambatte の期待値による）。
    fn wx_limit(&self, x: i32, addr: u16) -> i32 {
        let enabled = self.lcdc & WINDOW_ENABLE != 0;
        let dots = match (addr, self.cgb_mode) {
            (0xFF40, false) if enabled => 4,
            (0xFF40, false) => 5,
            (0xFF40, true) if enabled => 3,
            // WY の比較はモードではなく LY に合わせて進む
            (0xFF4A, false) => -2 + 4 * !self.double_speed as i32,
            (0xFF4A, true) => -6 + 4 * !self.double_speed as i32,
            (_, false) => 3,
            (_, true) => 2,
        };
        x + FIRST_PIXEL_DOTS + 1 - dots
    }

    /// `addr` が `val` に変わる前に、もう変わらない左側を今の設定で描いておく。
    #[cold]
    #[inline(never)]
    fn draw_before_write(&mut self, addr: u16, val: u8) {
        self.line_split = true;
        let output_x = self.output_x();
        let lcdc = if addr == 0xFF40 { self.lcdc ^ val } else { 0 };
        let controls_window = addr == 0xFF4B || lcdc & WINDOW_ENABLE != 0;
        let wx_limit = self.wx_limit(output_x, if controls_window { addr } else { 0xFF4B });
        if self.line_wx.is_none() {
            if self.window_will_start() && (self.wx as i32) < wx_limit {
                self.line_wx = Some(self.wx);
            } else if controls_window {
                self.line_wx_min = self.line_wx_min.max(wx_limit.clamp(0, 255) as u8);
            }
        }
        let (x, skip) = match self.line_wx {
            Some(wx) => {
                let left = wx as i32 - 7;
                ((output_x - WINDOW_START_DOTS as i32).max(left), -left & 7)
            }
            None if self.drawn > 0 => (output_x, self.line_bg.skip as i32),
            None => (output_x, self.fine_x() as i32),
        };
        // 次のタイルの番号やデータを読み終えているかで、変化が現れるタイルが決まる
        let from_next_tile = |offset: i32| ((x + skip + offset) & !7) + 8 - skip;
        let end = match addr {
            0xFF40 if lcdc & (BG_TILE_MAP | WINDOW_TILE_MAP) != 0 => from_next_tile(7),
            0xFF40 if lcdc & TILE_DATA_ADDRESSING_MODE != 0 => from_next_tile(4),
            0xFF40 if lcdc & WINDOW_ENABLE != 0 && self.line_wx.is_some() => {
                from_next_tile(if self.cgb_mode { 9 } else { 7 })
            }
            0xFF40 if lcdc & WINDOW_ENABLE != 0 => x,
            0xFF40 => x + 1,
            0xFF42 => from_next_tile(4),
            0xFF43 => from_next_tile(7),
            _ => x,
        };
        self.draw_until(end.clamp(0, LCD_WIDTH as i32) as u8);
        if lcdc & WINDOW_ENABLE != 0
            && let Some(wx) = self.line_wx.take()
        {
            // 残りの BG は、Window のタイルの並びのまま続く
            self.line_bg = BgTiles {
                skip: skip as u8,
                col: (((self.scx as i32 - skip) >> 3) - (self.scx >> 3) as i32) as u8,
            };
            let stopped = output_x + FIRST_PIXEL_DOTS - wx as i32 - if self.cgb_mode { 2 } else { 0 };
            self.stopped_window_dots += stopped.clamp(0, WINDOW_START_DOTS as i32) as u8;
            self.count_window_line();
        }
    }

    /// 今の設定で、行の途中の `end` 画素目までを描く。
    fn draw_until(&mut self, end: u8) {
        let start = self.drawn;
        if end <= start {
            return;
        }
        if start == 0 {
            self.line_fine_x = self.scx & 7;
            self.line_bg = BgTiles { skip: self.scx & 7, col: 0 };
        }
        // 1 行分を描いてから、描き終えていた部分を戻す
        let line_start = LINE_PAD + LCD_WIDTH * self.ly as usize;
        let done: [u16; LCD_WIDTH] = self.buffer[line_start..][..LCD_WIDTH].try_into().unwrap();
        let bg = BgTiles {
            skip: self.line_bg.skip,
            col: self.line_bg.col.wrapping_add(self.scx >> 3),
        };
        self.render_line(bg, self.line_wx.map_or(usize::MAX, usize::from));
        self.buffer[line_start..][..start as usize].copy_from_slice(&done[..start as usize]);
        self.drawn = end;
    }

    /// LCD ON 直後の行だけ、モード 3 で画素を出し始めるのが早い M-cycle 数。長さもこの分だけ短い（gambatte の
    /// `enable_display` と `lcd_offset` による推定）。倍速では再現しない。
    #[inline(always)]
    fn first_line_lead(&self) -> u8 {
        (self.first_line && !self.double_speed) as u8
    }

    pub fn set_double_speed(&mut self, on: bool) {
        self.double_speed = on;
    }

    /// この行のモード 3 の M-cycle 数（内部のモードが変わってから）。
    #[inline(always)]
    fn drawing_cycles(&self) -> u8 {
        self.drawing_base + self.drawing_extra
    }

    #[inline(always)]
    fn hblank_cycles(&self) -> u8 {
        LINE_CYCLES - OAM_SCAN_CYCLES - self.drawing_cycles()
    }

    /// HBlank 割り込みが有効で、その時刻を [`Self::hblank_dot`] に合わせて変えるか。倍速では再現しない。
    #[inline(always)]
    fn has_hblank_irq(&self) -> bool {
        !self.double_speed && self.stat & HBLANK_INT != 0
    }

    /// SCX の端数とスプライトで、モード 3 が最短より延びるドット数。
    fn count_fetch_dots(&mut self) -> u8 {
        let fine_x = self.scx & 7;
        let mut dots = fine_x as u32;
        if !self.sprite_buffer.is_empty() {
            let set = self.sprite_set;
            if self.sprite_dots_fine_x != fine_x || self.sprite_dots_set != set {
                let mut delays = SpriteDelays::new(fine_x);
                self.sprite_dots = self.sprite_buffer.iter().map(|s| delays.add(s.x)).sum();
                self.sprite_dots_fine_x = fine_x;
                self.sprite_dots_set = set;
            }
            dots += self.sprite_dots;
        }
        dots as u8
    }

    /// Window の分を合わせて、モード 3 が最短より延びるドット数。
    fn extra_dots(&self) -> u8 {
        let window = self.line_wx.is_some() || self.window_will_start();
        // DMG では、右端の 1 画素だけに出る Window はモード 3 を延ばさない（gambatte の期待値による）
        let window = window && (self.cgb_mode || self.line_wx.unwrap_or(self.wx) != 166);
        self.fetch_dots + self.stopped_window_dots + if window { WINDOW_START_DOTS } else { 0 }
    }

    /// 行の途中で Window の設定が変わったときに、モード 3 の残りを合わせる。
    fn update_drawing_extra(&mut self) {
        if self.mode == Mode::Drawing {
            let elapsed = self.drawing_cycles() - self.cycle;
            self.drawing_extra = self.extra_dots() / 4;
            // すでに過ぎた時刻までは縮められない
            let short = (elapsed + 1).saturating_sub(self.drawing_cycles());
            self.drawing_extra += short;
            self.cycle = self.drawing_cycles() - elapsed;
        }
    }

    /// 現在の走査線を描き終える。
    fn finish_line(&mut self) {
        if self.line_split {
            if self.line_wx.is_none() && self.window_will_start() {
                self.line_wx = Some(self.wx);
            }
            self.draw_until(LCD_WIDTH as u8);
            if self.line_wx.is_some() {
                self.count_window_line();
            }
            self.reset_line();
        } else {
            let bg = BgTiles { skip: self.scx & 7, col: self.scx >> 3 };
            let window = self.render_line(bg, self.wx as usize);
            self.window_line_counter += window as u8;
        }
    }

    /// Window を 1 度描き終えるたびに、次に描く Window の行へ進む。1 行に 2 度始まれば 2 行進む。
    fn count_window_line(&mut self) {
        if self.cgb_mode || self.lcdc & BG_WINDOW_ENABLE != 0 {
            self.window_line_counter = self.window_line_counter.wrapping_add(1);
        }
    }

    /// 途中まで描いた行の状態を捨てる。
    fn reset_line(&mut self) {
        self.line_split = false;
        self.drawn = 0;
        self.line_wx = None;
        self.line_wx_min = 0;
        self.stopped_window_dots = 0;
    }

    /// 現在の走査線を、BG を `bg` の並びで、Window を `wx` から始めるものとして描画する。
    /// Window を描いたら true を返す。
    fn render_line(&mut self, bg: BgTiles, wx: usize) -> bool {
        let sprites = self.lcdc & SPRITE_ENABLE != 0 && !self.sprite_buffer.is_empty();
        let mut mask = BgMask::default();
        // DMG のみ: LCDC bit0=0 で BG / Window とも無効になり、全面が色番号 0 になる。
        // CGB では bit0=0 は "BG master priority 無効" であり BG は普通に描画する（render_sprites 側で参照）。
        let window = match (self.cgb_mode, sprites) {
            (true, true) => self.render_background::<true, true>(&mut mask, bg, wx),
            (true, false) => self.render_background::<true, false>(&mut mask, bg, wx),
            (false, _) if self.lcdc & BG_WINDOW_ENABLE == 0 => {
                let start = LINE_PAD + LCD_WIDTH * self.ly as usize;
                self.buffer[start..start + LCD_WIDTH].fill(self.dmg_bgp_cache[0]);
                false
            }
            (false, true) => self.render_background::<false, true>(&mut mask, bg, wx),
            (false, false) => self.render_background::<false, false>(&mut mask, bg, wx),
        };
        match (sprites, self.cgb_mode) {
            (false, _) => {}
            (true, true) => self.render_sprites::<true>(&mask, bg.skip as usize),
            (true, false) => self.render_sprites::<false>(&mask, bg.skip as usize),
        }
        window
    }

    fn render_background<const CGB: bool, const MASK: bool>(
        &mut self,
        mask: &mut BgMask,
        bg: BgTiles,
        wx: usize,
    ) -> bool {
        let fine_x = bg.skip as usize;
        let win_active = self.window_enabled() && wx < LCD_WIDTH + 7;
        // Window の下に隠れる BG は描かない
        let bg_width = if win_active { wx.saturating_sub(7) } else { LCD_WIDTH };
        let map_base = |bit: u8| if self.lcdc & bit != 0 { 0x1C00 } else { 0x1800 };

        let y = self.ly.wrapping_add(self.scy) as usize;
        let bg_at = TileCursor {
            map_row: map_base(BG_TILE_MAP) + ((y >> 3) << 5),
            col: bg.col as usize,
            row: y & 7,
        };
        let win_y = self.window_line_counter as usize;
        let win_at = TileCursor {
            map_row: map_base(WINDOW_TILE_MAP) + ((win_y >> 3) << 5),
            col: 0,
            row: win_y & 7,
        };

        let vram = &self.vram;
        let lcdc = self.lcdc;
        let line: &mut [u16; LINE_SPAN] =
            (&mut self.buffer[LCD_WIDTH * self.ly as usize..][..LINE_SPAN]).try_into().unwrap();
        // タイル単位で描くと両端が隣の行へはみ出すため、描画後に戻す
        let left: [u16; LINE_PAD] = line[..LINE_PAD].try_into().unwrap();
        let right: [u16; LINE_PAD] = line[LINE_SPAN - LINE_PAD..].try_into().unwrap();

        if bg_width > 0 {
            let tiles = (fine_x + bg_width + 7) >> 3;
            let dst = &mut line[LINE_PAD - fine_x..][..tiles * 8];
            if CGB {
                draw_tiles::<true, MASK, 8>(vram, &self.bg_pal_pairs, lcdc, bg_at, dst, mask);
            } else {
                let pairs = core::array::from_ref(&self.dmg_bgp_pairs);
                draw_tiles::<false, MASK, 1>(vram, pairs, lcdc, bg_at, dst, mask);
            }
        }
        if win_active {
            // WX < 7 では Window の左端が画面の外（余白）から始まる
            let left_edge = LINE_PAD + wx - 7;
            let tiles = (LINE_PAD + LCD_WIDTH - left_edge + 7) >> 3;
            let dst = &mut line[left_edge..][..tiles * 8];
            let mut win_mask = BgMask::default();
            if CGB {
                draw_tiles::<true, MASK, 8>(vram, &self.bg_pal_pairs, lcdc, win_at, dst, &mut win_mask);
            } else {
                let pairs = core::array::from_ref(&self.dmg_bgp_pairs);
                draw_tiles::<false, MASK, 1>(vram, pairs, lcdc, win_at, dst, &mut win_mask);
            }
            if MASK {
                mask.overlay(&win_mask, fine_x + left_edge, tiles);
            }
        }

        line[..LINE_PAD].copy_from_slice(&left);
        line[LINE_SPAN - LINE_PAD..].copy_from_slice(&right);
        win_active
    }

    fn render_sprites<const CGB: bool>(&mut self, bg: &BgMask, fine_x: usize) {
        let sprite_height: u8 = if self.lcdc & SPRITE_SIZE != 0 { 16 } else { 8 };
        let bg_master_prio = self.lcdc & BG_WINDOW_ENABLE != 0;
        let line: &mut [u16; LINE_SPAN] =
            (&mut self.buffer[LCD_WIDTH * self.ly as usize..][..LINE_SPAN]).try_into().unwrap();
        // より優先度の高いスプライトが占有した画素（OAM の X 座標系 = 画面 x + 8）。
        // 画面外の左右 8px を最初から占有済みにしておくことで、端のクリップ処理を不要にする。
        let mut taken: LineBits = [0; 24];
        taken[0] = 0xFF;
        taken[21] = 0xFF;

        for s in &self.sprite_buffer {
            // 画面外 (x == 0 または x >= 168) は 10 枚上限には数えるが描画不要
            if s.x == 0 || s.x >= 168 {
                continue;
            }
            let x = s.x as usize;
            let oam_bg_priority = s.flags & 0x80 != 0;

            let row = self.ly.wrapping_add(16).wrapping_sub(s.y);
            // 行の途中で高さを 8 に変えると、行がスプライトの外になることがある
            let row = if s.flags & 0x40 != 0 { (sprite_height - 1).wrapping_sub(row) } else { row };
            let tile_num = if sprite_height == 16 {
                if row < 8 { s.tile_num & 0xFE } else { s.tile_num | 0x01 }
            } else {
                s.tile_num
            };
            let addr = (((tile_num as usize) << 4) | (((row & 7) as usize) << 1)) & 0x1FFE;
            let bank = &self.vram[if CGB { (s.flags >> 3 & 1) as usize } else { 0 }];
            let mut v = u16::from_le_bytes([bank[addr], bank[addr + 1]]) as u32;
            if s.flags & 0x20 != 0 {
                v = flip_tile_row(v);
            }

            let mut show = (v | (v >> 8)) as u8 & !bits8(&taken, x);
            if show == 0 {
                continue;
            }
            // BG に隠れる画素も、優先度の低いスプライトからは占有済みとして扱う
            or_bits8(&mut taken, x, show);
            if if CGB { bg_master_prio } else { oam_bg_priority } {
                let hides = if !CGB || oam_bg_priority { &bg.opaque } else { &bg.front };
                show &= !bits8(hides, x + fine_x);
            }

            let pal: &[u16; 4] = if CGB {
                &self.obj_pal_cache[(s.flags & 0x07) as usize]
            } else if s.flags & 0x10 != 0 {
                &self.dmg_obp1_cache
            } else {
                &self.dmg_obp0_cache
            };
            let packed = pack_tile_row(v);
            let px: &mut [u16; 8] = (&mut line[x..x + 8]).try_into().unwrap();
            for (col, px) in px.iter_mut().enumerate() {
                if show & (0x80 >> col) != 0 {
                    *px = pal[packed >> (14 - col * 2) & 3];
                }
            }
        }
    }

    /// BootROM が制御を渡した時点の走査位置（VBlank 中）にする。
    /// `ly` = 0 は 153 行目の後半を表す。`cycle` は次の行までの残り M-cycle 数。
    pub fn set_boot_position(&mut self, ly: u8, cycle: u8) {
        self.mode = Mode::VBlank;
        self.first_line = false;
        self.ly = ly;
        self.cycle = cycle;
        self.compare_lyc();
    }

    fn write_lcdc(&mut self, val: u8) {
        let toggled = (self.lcdc ^ val) & PPU_ENABLE != 0;
        let sprites_enabled = !self.lcdc & val & SPRITE_ENABLE != 0;
        self.lcdc = val;
        if !toggled {
            if sprites_enabled && self.mode == Mode::Drawing {
                // 走査のときに無効だったため、まだ集めていない
                self.collect_sprites(self.ly, self.oam_scan_block.hidden);
            }
            return;
        }
        self.ly = 0;
        self.reset_line();
        self.hblank_irq_delay = false;
        self.splits_line_end = false;
        self.lyc_compare_delay = false;
        self.mode2_line = false;
        self.window_line_counter = 0;
        self.window_triggered = false;
        self.wy_checks = 0;
        self.off_lines = 0;
        if val & PPU_ENABLE == 0 {
            // LCD OFF 中は LY=0・モード 0 で止まり、VRAM / OAM はいつでも触れる。
            // LY=LYC フラグは直前の値が残る
            self.mode = Mode::HBlank;
            self.cycle = 114;
            self.first_line = false;
            // 残った LY=LYC は割り込み線も保つので、ON にして成立したままなら割り込みは起きない
            self.stat_line = self.stat & LYC_EQ_LY != 0 && self.stat & LYC_EQ_LY_INT != 0;
        } else {
            self.first_line = true;
            self.oam_scan_block.start_line();
            self.mode = Mode::OAMScan;
            self.cycle = OAM_SCAN_CYCLES;
            // 行末を通らない 0 行目の比較は、ON にした瞬間に行われる
            self.compare_wy(0);
            self.update_stat_line(0);
            self.accept_visible_irqs();
        }
    }

    /// CPU から見えるモード。
    #[inline(always)]
    fn visible_mode(&self) -> Mode {
        if self.first_line && self.mode == Mode::OAMScan {
            Mode::HBlank
        } else if self.ends_vblank() {
            Mode::HBlank
        } else {
            self.mode
        }
    }

    /// モード 3 の最初の 1 M-cycle か。LCD ON 直後の行と倍速は、書き込みがもう間に合わないので含めない。
    fn starts_drawing(&self) -> bool {
        self.mode == Mode::Drawing
            && self.cycle == self.drawing_cycles()
            && !self.first_line
            && !self.double_speed
    }

    /// 0–144 行目の最初の 1 M-cycle か。
    fn starts_line(&self) -> bool {
        !self.double_speed
            && !self.first_line
            && match self.mode {
                Mode::OAMScan => self.cycle == OAM_SCAN_CYCLES,
                Mode::VBlank => self.ly == 144 && self.cycle == LINE_CYCLES,
                Mode::HBlank | Mode::Drawing => false,
            }
    }

    /// VBlank の最後の 1 M-cycle か。STAT にはモード 0 が見える（gambatte の `ly0stat` と `m2stat_count` による推定）。
    #[inline(always)]
    fn ends_vblank(&self) -> bool {
        self.cycle == 1
            && self.mode == Mode::VBlank
            && self.ly == 0
            && !self.lyc_compare_delay
            && !self.double_speed
    }

    /// CPU から見える LY。モード 1・2 と LY=LYC より 1 M-cycle 早く変わる（gambatte の `lycint_ly` などによる推定）。
    fn visible_ly(&self) -> u8 {
        match self.ly {
            ly if !self.ly_is_changing() => ly,
            153 => 0,
            ly => ly + 1,
        }
    }

    /// 行の最後の 1 M-cycle で、CPU からはもう次の LY が見えるか。
    #[inline(always)]
    fn ly_is_changing(&self) -> bool {
        self.cycle == 1
            && !self.double_speed
            && match self.mode {
                Mode::HBlank => !self.splits_line_end && !self.hblank_irq_delay && self.lcdc & PPU_ENABLE != 0,
                Mode::VBlank => self.ly != 0,
                Mode::OAMScan | Mode::Drawing => false,
            }
    }

    /// 次の行の LY が見えてから LYC と比べられるまでの間で、LY=LYC がどの値でも成立しないか
    /// （gambatte の `lycint_lycflag` による推定）。153 行目が終わるときは、[`Self::lyc_compare_delay`] で扱う。
    #[inline(always)]
    fn lyc_released(&self) -> bool {
        self.ly_is_changing() && self.ly != 153
    }

    /// CGB のパレット RAM を CPU から読み書きできないか。モード 3 の間は、PPU が色を引くのに使っている。
    /// gambatte の期待値では、STAT に見えるモード 3 より、始まりも終わりも CPU の 1 M-cycle だけ遅い。
    fn palette_ram_locked(&self) -> bool {
        if self.lcdc & PPU_ENABLE == 0 {
            return false;
        }
        let just_changed = |mode_cycles| self.cycle == mode_cycles && !self.half_elapsed;
        match self.mode {
            Mode::Drawing => !just_changed(self.drawing_cycles()),
            Mode::HBlank => {
                self.hblank_irq_delay || just_changed(self.hblank_cycles() - self.splits_line_end as u8)
            }
            Mode::OAMScan | Mode::VBlank => false,
        }
    }

    /// 次のモード遷移まで [`Self::palette_ram_locked`] が変わらないか。モードが変わった直後だけ偽になる。
    pub fn palette_ram_lock_is_stable(&self) -> bool {
        self.palette_ram_locked() == (self.mode == Mode::Drawing)
    }

    /// HBlank の残り M-cycle 数。
    fn hblank_remaining(&self) -> u8 {
        self.cycle + self.splits_line_end as u8
    }

    /// モード 2 の割り込みが有効なら、行末の 1 M-cycle 前で HBlank を区切る。
    #[inline(always)]
    fn split_line_end(&mut self) {
        if self.mode != Mode::HBlank || self.hblank_irq_delay || self.lcdc & PPU_ENABLE == 0 {
            return;
        }
        let remaining = self.hblank_remaining();
        // 残り 1 M-cycle で有効にしても間に合わない。CGB では [`Self::late_mode2_enable_raises_irq`] が扱う
        let in_time = remaining > 1;
        self.splits_line_end = !self.double_speed && self.stat & OAM_SCAN_INT != 0 && in_time;
        self.cycle = remaining - self.splits_line_end as u8;
    }

    /// LY=WY の比較。一度でも一致すれば、以後 WY を変えても次の VBlank まで Window は出続ける。
    #[inline(always)]
    fn compare_wy(&mut self, ly: u8) {
        self.window_triggered |= self.lcdc & WINDOW_ENABLE != 0 && ly == self.wy;
    }

    /// 行末の比較。今の行と次の行の 2 回あり、`wy_checks` 回目までは済んでいる。
    #[inline(always)]
    fn compare_wy_at_line_end(&mut self) {
        if self.wy_checks == 0 {
            self.compare_wy(self.ly);
        }
        if self.wy_checks < 2 {
            self.compare_wy(self.ly + 1);
        }
        self.wy_checks = 0;
    }

    /// WY か Window の有効・無効が変わるか。
    /// 真になる書き込みは、実行位置を正確に合わせてから [`Self::write`] へ渡すこと。
    #[inline(always)]
    pub fn write_controls_window(&self, addr: u16, val: u8) -> bool {
        match addr {
            0xFF40 => (self.lcdc ^ val) & WINDOW_ENABLE != 0,
            0xFF4A => self.wy != val,
            _ => false,
        }
    }

    /// 行末の比較のうち、もう済んだ分を書き込み前の値で行う。
    /// 比較の時刻は gambatte の期待値による。
    fn check_wy_before_write(&mut self) {
        let next = self.cgb_mode as u8 + self.double_speed as u8;
        match self.mode {
            Mode::HBlank if !self.hblank_irq_delay && self.ly < 143 => {
                if self.wy_checks == 0 && self.hblank_remaining() <= next + 1 {
                    self.compare_wy(self.ly);
                    self.wy_checks = 1;
                }
                if self.wy_checks == 1 && self.hblank_remaining() <= next {
                    self.compare_wy(self.ly + 1);
                    self.wy_checks = 2;
                }
            }
            Mode::VBlank if self.double_speed && self.ly == 0 && self.wy_checks == 0 && self.cycle == 1 => {
                self.compare_wy(0);
                self.wy_checks = 2;
            }
            _ => {}
        }
    }

    /// 走査中の行が WY になったとき、まだ通り過ぎていない位置からは Window が始まる。
    fn check_wy_after_write(&mut self, addr: u16) {
        if self.window_triggered
            || self.lcdc & (PPU_ENABLE | WINDOW_ENABLE) != PPU_ENABLE | WINDOW_ENABLE
            || self.ly != self.wy
            || !matches!(self.mode, Mode::OAMScan | Mode::Drawing)
            || !self.double_speed && !self.first_line && self.mode == Mode::OAMScan && self.cycle == OAM_SCAN_CYCLES
        {
            return;
        }
        self.window_triggered = true;
        if addr == 0xFF4A {
            let limit = self.wx_limit(self.output_x(), addr).clamp(0, 255) as u8;
            self.line_wx_min = self.line_wx_min.max(limit);
            self.line_split |= limit > 0 || self.mode == Mode::Drawing;
        }
    }

    fn matches_lyc(&self, lyc: u8) -> bool {
        self.ly == lyc && !self.lyc_compare_delay && !self.lyc_released()
    }

    fn compare_lyc(&mut self) {
        if self.matches_lyc(self.lyc) {
            self.stat |= LYC_EQ_LY;
        } else {
            self.stat &= !LYC_EQ_LY;
        }
    }

    /// STAT 割り込み線のレベル。
    /// モード 2 の要因は行頭の一瞬だけ立つパルスなので含めない（[`Self::update_stat_line`] で扱う）。
    fn stat_level(&self, stat: u8, matches_lyc: bool) -> bool {
        if self.lcdc & PPU_ENABLE == 0 {
            return false;
        }
        let mode_int = match self.mode {
            Mode::HBlank if self.hblank_irq_delay => 0,
            Mode::HBlank => HBLANK_INT,
            Mode::VBlank => VBLANK_INT,
            Mode::OAMScan | Mode::Drawing => 0,
        };
        stat & mode_int != 0 || (stat & LYC_EQ_LY_INT != 0 && matches_lyc)
    }

    /// 行の境目の直前に、LY=LYC と、0–142 行目ではモード 0 の要因が外れる（[`Self::lyc_released`]）。
    /// 次の行で要因が成立すれば、もう一度割り込みになる（gambatte の `lycint143_m1irq` と `ff41_disable` による推定）。
    fn release_stat_line(&mut self) {
        if !self.double_speed {
            let held = match self.mode {
                Mode::HBlank if self.ly == 143 => HBLANK_INT,
                Mode::VBlank => VBLANK_INT,
                _ => 0,
            };
            self.stat_line = self.mode2_line || self.stat & held != 0;
        }
        self.mode2_line = false;
    }

    /// モードか LY が変わった後に呼び、割り込み線の立ち上がりを検出する。`pulse` は一瞬だけ立つ要因。
    fn update_stat_line(&mut self, pulse: u8) {
        // 行の境目の後なので、[`Self::lyc_released`] ではない
        let matches = self.ly == self.lyc && !self.lyc_compare_delay;
        self.stat = self.stat & !LYC_EQ_LY | if matches { LYC_EQ_LY } else { 0 };
        let level = self.stat_level(self.stat, matches);
        if !self.stat_line && (level || self.stat & pulse != 0) {
            self.irqs_visible |= STAT_IRQ;
        }
        self.stat_line = level;
    }

    /// STAT へ `val` を書くと、割り込みが起きるか、次のイベントの時刻が変わるか。
    pub fn stat_write_affects_events(&self, val: u8) -> bool {
        let changed = self.stat ^ val;
        changed & HBLANK_INT != 0
            || changed & OAM_SCAN_INT != 0 && self.mode == Mode::HBlank
            || self.stat_write_raises_irq(val)
    }

    /// STAT へ `val` を書くと割り込み線が立ち上がるか。
    /// DMG には、書き込みの瞬間だけ全要因が有効になるハードウェアの不具合がある。
    fn stat_write_raises_irq(&self, val: u8) -> bool {
        let enables = if self.cgb_mode { val } else { 0xFF };
        !self.stat_line && self.stat_level(enables, self.matches_lyc(self.lyc))
    }

    /// STAT か LYC への書き込みが、同じ M-cycle にある行の境目の判定に間に合わず、割り込みも起こさないか。
    /// DMG では間に合う（gambatte の `lycEnable`・`m1`・`m2enable` による推定）。
    fn write_misses_line_event(&self) -> bool {
        self.cgb_mode && (self.lyc_released() || self.lyc_compare_delay || self.ends_vblank())
    }

    /// STAT か LYC への書き込みが、次に進めたときに起きる HBlank 割り込みの判定に間に合わないか。
    /// CGB で、HBlank 割り込みが M-cycle の最初のドットで起きるときだけ間に合わない（gambatte の `m0enable` にある
    /// `disable` と `lycdisable` の、DMG と CGB の期待値の差による推定）。倍速では再現しない。
    fn write_misses_hblank(&self) -> bool {
        self.cgb_mode
            && !self.double_speed
            && self.lcdc & PPU_ENABLE != 0
            && (self.hblank_irq_delay || self.mode == Mode::Drawing && self.cycle == 1 && self.extra_dots() % 4 == 0)
    }

    /// [`Self::write_misses_line_event`] のときでも、モード 2 の割り込みだけは有効にすれば起きる
    /// （gambatte の `m2enable/late_enable` による推定）。
    fn late_mode2_enable_raises_irq(&self, val: u8) -> bool {
        val & !self.stat & OAM_SCAN_INT != 0
            && self.mode == Mode::HBlank
            && self.ly < 143
            && !self.stat_level(val, self.matches_lyc(self.lyc))
    }

    /// 行の境目か HBlank の始まりの割り込みを判定し、待たせていた書き込みを反映する。
    #[cold]
    fn update_stat_line_with_late_write(&mut self, pulse: u8, late: LateWrite) {
        self.late_write = None;
        let was_high = self.stat_line;
        if matches!(late, LateWrite::LycFollowsLy) {
            self.stat_line |= self.stat & LYC_EQ_LY_INT != 0;
            return self.update_stat_line(pulse);
        }
        self.update_stat_line(pulse);
        match late {
            LateWrite::Stat(val) => self.stat = (self.stat & LYC_EQ_LY) | (val & 0x78),
            LateWrite::Lyc(val) => self.lyc = val,
            LateWrite::LycFollowsLy => {}
        }
        self.stat_line |= was_high;
        self.update_stat_line(0);
    }

    /// 割り込みの判定と重ならない M-cycle で、待たせていた LYC への書き込みを反映する。
    #[cold]
    fn apply_late_lyc_write(&mut self) {
        if self.write_misses_hblank() {
            return;
        }
        if let Some(LateWrite::Lyc(val)) = self.late_write {
            self.late_write = None;
            if self.set_lyc(val) {
                self.irqs_visible |= STAT_IRQ;
            }
        }
    }

    /// CGB では、LYC への書き込みが DMG より 1 M-cycle 遅れて効く（gambatte の `lycEnable` で、名前に `ff45` が付く
    /// ROM の DMG と CGB の期待値の差による推定）。倍速では再現しない。
    fn delays_lyc_write(&self) -> bool {
        self.cgb_mode && !self.double_speed && self.lcdc & PPU_ENABLE != 0
    }

    /// LYC を変え、割り込み線が立ち上がったら true を返す。
    fn set_lyc(&mut self, val: u8) -> bool {
        let raises_irq = self.lyc_write_raises_irq(val);
        if self.lyc == self.ly && val == self.ly + 1 && self.lyc_released() {
            // gambatte の `ff45_enable_weirdpoint` と `lyc153_late_ff45_enable` による推定
            self.late_write = Some(LateWrite::LycFollowsLy);
        }
        self.lyc = val;
        if self.lcdc & PPU_ENABLE != 0 {
            self.compare_lyc();
            self.stat_line = self.stat_level(self.stat, self.matches_lyc(val));
        }
        raises_irq
    }

    /// LYC へ `val` を書くと割り込み線が立ち上がるか。
    fn lyc_write_raises_irq(&self, val: u8) -> bool {
        !self.stat_line && self.stat_level(self.stat, self.matches_lyc(val))
    }

    /// LYC へ `val` を書く時刻が 1 命令の中でずれても、結果が変わらないか。
    pub fn lyc_write_is_stable(&self, val: u8) -> bool {
        if self.delays_lyc_write() { self.lyc == val } else { !self.lyc_write_raises_irq(val) }
    }

    /// CPU が受け付けるようになった割り込みを、IF のビットで取り出す。
    /// HALT 中の CPU は、さらに 1 M-cycle 遅れることがある（[`Self::halted_cpu_wakes_late`]）。
    #[inline(always)]
    pub fn take_irqs(&mut self, halted: bool) -> u8 {
        if !self.vblank_irq && !self.stat_irq {
            return 0;
        }
        if halted && self.stat_irq && self.halted_cpu_wakes_late() {
            self.stat_irq = false;
            self.irqs_visible |= STAT_IRQ;
        }
        let vblank = core::mem::take(&mut self.vblank_irq);
        let stat = core::mem::take(&mut self.stat_irq);
        vblank as u8 | (stat as u8) << 1
    }

    /// HALT 中の CPU が、いま受け付ける STAT 割り込みで起きるのが 1 M-cycle 遅れるか。
    /// モード 2 の割り込みはいつも遅れる。HBlank 割り込みは、CGB ではいつも、DMG では起きるドットによって遅れる
    /// （mooneye の `hblank_ly_scx_timing-GS` と、gambatte の `halt` にある `m0int_m0stat`・`m0irq_m0stat` による推定）。
    fn halted_cpu_wakes_late(&self) -> bool {
        if self.mode != Mode::HBlank {
            return self.starts_line();
        }
        let since_hblank = 1 + (self.hblank_dot == LATE_HBLANK_DOT) as u8;
        self.has_hblank_irq()
            && self.hblank_remaining() + since_hblank == self.hblank_cycles()
            && (self.cgb_mode || matches!(self.hblank_dot, 1 | 2))
    }

    /// IF を読むと見える、まだ CPU が受け付けない割り込み。
    pub fn irqs_visible_early(&self) -> u8 {
        self.irqs_visible & !HBLANK_DMA
    }

    /// IF の `mask` のビットへの書き込み。まだ CPU が受け付けていない割り込みは、書いた値に置き換わる。
    pub fn on_if_write(&mut self, mask: u8) {
        self.irqs_visible &= !mask | HBLANK_DMA;
        if mask & STAT_IRQ != 0 && self.hblank_irq_delay {
            self.stat_line = true;
        }
    }

    /// CPU が IF を消した次の M-cycle。VBlank と、LY が変わってから起きる STAT 割り込みと、M-cycle の最初のドットで
    /// 起きる HBlank 割り込みは、まだ消える（gambatte の `ly0`・`m1`・`lyc153int_m2irq`・`irq_precedence` にある
    /// `late_retrigger` と `late_m0irq_retrigger` による推定）。
    pub fn finish_acknowledging_irq(&mut self, mask: u8) {
        let hblank_starts = self.hblank_dot == 0 && self.hblank_remaining() == self.hblank_cycles();
        if self.mode != Mode::HBlank || hblank_starts {
            self.irqs_visible &= !mask;
        }
    }

    /// IF に見えている割り込みを、CPU が受け付けるようにする。
    #[inline(always)]
    fn accept_visible_irqs(&mut self) {
        if self.irqs_visible != 0 {
            let irqs = core::mem::take(&mut self.irqs_visible);
            self.vblank_irq |= irqs & VBLANK_IRQ != 0;
            self.stat_irq |= irqs & STAT_IRQ != 0;
            if irqs & HBLANK_DMA != 0 {
                self.hblank_trigger = true;
                self.hblank_dma_due = true;
            }
        }
    }

    /// 次の PPU モード遷移（描画/HBlank/VBlank 境界）か、CPU が割り込みを受け付けるまでの通常 M-cycle 数。
    #[inline(always)]
    pub fn cycles_to_next_event(&self) -> u32 {
        if self.irqs_visible != 0 { 1 } else { self.cycle as u32 }
    }

    /// 次のモード遷移を命令の途中でまたいではいけないか。
    /// フレーム完成の直前と、1 M-cycle で終わる LY=153 の前後、HBlank 割り込みを遅らせる 1 M-cycle の前後、
    /// モード 2 の割り込みから行末までの 1 M-cycle が該当する。
    #[inline(always)]
    pub fn next_event_is_exact(&self) -> bool {
        self.mode == Mode::VBlank && (self.ly == 0 || self.ly >= 152)
            || self.off_lines == 153
            || self.hblank_irq_delay
            || self.splits_line_end
            || self.mode == Mode::Drawing && self.has_hblank_irq()
    }

    /// `n` 通常 M-cycle 進める（最大 1 回のモード遷移まで超過可: 次モードの cycle >= 20 のため安全。
    /// 例外は [`Self::next_event_is_exact`]）。
    /// フレーム完成 (VSync) で true を返す。
    #[inline(always)]
    pub fn advance(&mut self, n: u32) -> bool {
        if n == 0 {
            return false;
        }
        self.accept_visible_irqs();
        let c = self.cycle as u32;
        if n < c {
            self.cycle = (c - n) as u8;
            return false;
        }
        let overshoot = n - c;
        let vsync = self.step_mode();
        if overshoot > 0 {
            self.cycle -= overshoot as u8;
            self.accept_visible_irqs();
        }
        vsync
    }

    #[inline(always)]
    pub fn emulate_cycle(&mut self) -> bool {
        self.accept_visible_irqs();
        self.cycle -= 1;
        let is_vsync = self.cycle == 0 && self.step_mode();
        if self.late_write.is_some() {
            self.apply_late_lyc_write();
        }
        is_vsync
    }

    /// モード遷移・描画・割り込み要求の本体。
    /// 1〜114 M-cycle に 1 回しか呼ばれないため `#[inline(never)]` で 1 箇所に集約し、
    /// `GameBoy::run_frame` 内のコード重複と I-cache / ITCM 圧迫を防ぐ。
    #[inline(never)]
    fn step_mode(&mut self) -> bool {
        if self.lcdc & PPU_ENABLE == 0 {
            return self.step_off_line();
        }
        let mut is_vsync = false;
        let mut pulse = 0;

        match self.mode {
            Mode::HBlank if self.hblank_irq_delay => {
                self.hblank_irq_delay = false;
                self.cycle = self.hblank_cycles() - 1;
                self.split_line_end();
            }
            Mode::HBlank if self.splits_line_end => {
                self.splits_line_end = false;
                self.cycle = 1;
                if !self.stat_line {
                    self.irqs_visible = STAT_IRQ;
                }
                // 直後の LY=LYC は、割り込み線が続くので割り込みにならない
                self.mode2_line = true;
                return false;
            }
            Mode::HBlank => {
                self.release_stat_line();
                self.compare_wy_at_line_end();
                self.ly += 1;
                // VBlank の先頭でもモード 2 の要因が一瞬だけ立つ。倍速でなければ、もう済んでいる
                pulse = if self.double_speed { OAM_SCAN_INT } else { 0 };
                if self.ly < 144 {
                    self.mode = Mode::OAMScan;
                    self.cycle = OAM_SCAN_CYCLES;
                } else {
                    self.mode = Mode::VBlank;
                    self.cycle = 114;
                    self.window_line_counter = 0;
                    self.window_triggered = false;
                    self.irqs_visible |= VBLANK_IRQ;
                }
            }
            // LY は 153 行目の最初の 1 M-cycle だけ 153 になり、残りは VBlank のまま 0 を返す
            Mode::VBlank => match self.ly {
                0 if self.lyc_compare_delay => {
                    self.lyc_compare_delay = false;
                    self.cycle = 112;
                }
                0 => {
                    if self.wy_checks == 0 {
                        self.compare_wy(0);
                    }
                    self.wy_checks = 0;
                    self.mode = Mode::OAMScan;
                    self.cycle = OAM_SCAN_CYCLES;
                    pulse = OAM_SCAN_INT;
                    is_vsync = true;
                }
                153 => {
                    self.ly = 0;
                    self.lyc_compare_delay = !self.double_speed;
                    self.cycle = if self.lyc_compare_delay { 1 } else { 113 };
                }
                _ => {
                    self.release_stat_line();
                    self.ly += 1;
                    self.cycle = if self.ly == 153 { 1 } else { 114 };
                }
            },
            Mode::OAMScan => {
                if !self.oam_scan_block.finish_scan() {
                    self.collect_sprites(self.ly, self.oam_scan_block.hidden);
                }
                self.mode = Mode::Drawing;
                self.fetch_dots = self.count_fetch_dots();
                self.drawing_base = MIN_DRAWING_CYCLES - self.first_line_lead();
                self.drawing_extra = self.extra_dots() / 4;
                self.cycle = self.drawing_cycles();
            }
            Mode::Drawing => {
                self.hblank_dot = self.extra_dots() % 4;
                self.hblank_irq_delay = self.hblank_dot == LATE_HBLANK_DOT && self.has_hblank_irq();
                self.finish_line();
                self.first_line = false;
                self.mode = Mode::HBlank;
                self.cycle = if self.hblank_irq_delay { 1 } else { self.hblank_cycles() };
                self.split_line_end();
                self.hblank_trigger = true;
            }
        }
        match self.late_write {
            None => self.update_stat_line(pulse),
            Some(late) => self.update_stat_line_with_late_write(pulse, late),
        }
        if self.irqs_visible != 0 && self.double_speed {
            // 倍速では、IF に見える時刻と受け付ける時刻をまだ分けていない
            self.accept_visible_irqs();
        }

        is_vsync
    }

    /// LCD OFF 中の 1 行分。実機は何も出力しないが、1 フレームの時間ごとに白画面を完成させることで、
    /// 表示を消しつつ、呼び出し側が入力のポーリングとフレーム単位の同期を続けられるようにする。
    #[cold]
    fn step_off_line(&mut self) -> bool {
        self.cycle = 114;
        self.off_lines += 1;
        if self.off_lines < 154 {
            return false;
        }
        self.off_lines = 0;
        self.buffer.fill(if self.cgb_mode { encode_color(0x7FFF) } else { DMG_PALETTE[0] });
        true
    }

    pub fn pixel_buffer(&self) -> &[u16] {
        &self.buffer[LINE_PAD..LINE_PAD + LCD_WIDTH * LCD_HEIGHT]
    }

    /// HBlank DMA の始まりが、STAT がモード 0 を示すより 1 M-cycle 遅れるか（gambatte の `hdma_start` による推定）。
    /// 倍速では再現しない。
    pub fn delays_hblank_dma(&self) -> bool {
        !self.double_speed && self.hblank_dot >= 2
    }

    /// 1 M-cycle 後に、もう一度 [`Self::hblank_trigger`] を立てる。
    pub fn schedule_hblank_dma(&mut self) {
        self.irqs_visible |= HBLANK_DMA;
    }

    pub fn hblank_dma_is_scheduled(&self) -> bool {
        self.irqs_visible & HBLANK_DMA != 0
    }

    pub fn take_hblank_dma_due(&mut self) -> bool {
        core::mem::take(&mut self.hblank_dma_due)
    }

    /// STAT のモードが 0 か（LCD OFF 中も 0）。
    pub fn in_hblank(&self) -> bool {
        self.mode == Mode::HBlank
    }

    /// OAM DMA が VRAM から読む値。CPU と違い、モード 3 は LY に合わせた時刻に始まる。
    /// OAM DMA の転送が始まるか終わったことを知らせる。
    /// `half_cycles` は、PPU が最後に進んでからその時刻までの長さ（0.5 M-cycle 単位）。
    #[cold]
    pub fn set_oam_dma_transferring(&mut self, transferring: bool, half_cycles: u32) {
        // 走査する行と、その走査が始まってから PPU が進んだ M-cycle 数（始まる前は負）
        let (line, position) = match self.mode {
            Mode::OAMScan => (self.ly, OAM_SCAN_CYCLES as i32 - self.cycle as i32),
            Mode::HBlank if !self.hblank_irq_delay && self.ly < 143 => (self.ly + 1, -(self.hblank_remaining() as i32)),
            Mode::VBlank if self.ly == 0 && !self.lyc_compare_delay => (0, -(self.cycle as i32)),
            _ => return self.oam_scan_block.set(transferring, 0),
        };
        // 0.5 M-cycle に 1 個ずつ調べる。始まる時刻は gambatte の `oamdma/late_sp*` による
        let next_sprite = 2 * (position + self.first_line_lead() as i32) + 1 + half_cycles as i32;
        self.oam_scan_block.set(transferring, next_sprite.clamp(0, 40) as u8);
        if transferring && next_sprite > 0 {
            // 転送が OAM を書き換える前に、もう調べ終えたスプライトを集めておく
            self.collect_sprites(line, self.oam_scan_block.hidden());
            self.oam_scan_block.collected = true;
        }
    }

    pub fn oam_dma_read_vram(&self, addr: u16) -> u8 {
        if self.mode == Mode::Drawing { 0xFF } else { self.vram[(self.vbk & 1) as usize][addr as usize & 0x1FFF] }
    }

    /// OAM DMA (0xFF46) の転送先への書き込み。CPU からの書き込みと違い PPU のモードに制限されない。
    #[inline(always)]
    pub fn oam_dma_write(&mut self, position: u8, bytes: &[u8]) {
        self.oam[position as usize..][..bytes.len()].copy_from_slice(bytes);
        self.sprite_dots_fine_x = u8::MAX;
        self.oam_y_dirty = true;
    }

    /// モードによるアクセス制限を受けない VRAM (両バンク) と OAM の内容。
    #[cfg(test)]
    pub(crate) fn memory_snapshot(&self) -> (&[[u8; 0x2000]; 2], &[u8; 0xA0]) {
        (&self.vram, &self.oam)
    }

    #[cfg(all(test, not(feature = "rgb565-output")))]
    pub(crate) fn fill_screen(&mut self, color: u16) {
        self.buffer.fill(color);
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
    fn reference_line(ppu: &Ppu, line: &mut [u16]) {
        let cgb = ppu.cgb_mode;
        let bit = |m: u8| ppu.lcdc & m != 0;
        let ly = ppu.ly;
        let bg_on = cgb || bit(BG_WINDOW_ENABLE);
        // WX=7 が画面の左端。それより小さければ Window は画面の外から始まる
        let win_x = ppu.wx as i32 - 7;
        let win_on = bg_on && bit(WINDOW_ENABLE) && (ppu.window_triggered || ly == ppu.wy);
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
                let (map_bit, tx, ty) = if win_on && x as i32 >= win_x {
                    (WINDOW_TILE_MAP, (x as i32 - win_x) as usize, ppu.window_line_counter as usize)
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
                if cgb {
                    line[x] = ppu.bg_pal_cache[(attr & 7) as usize][bg_px as usize];
                }
            }
            if !cgb {
                // BG 無効時は bg_px = 0 のまま、全面が色番号 0 になる
                line[x] = DMG_PALETTE[((ppu.bgp >> (bg_px * 2)) & 3) as usize];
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
            // この試験の書き込みは、最初の画素を読み始める前とみなす
            ppu.set_double_speed(true);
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


    /// タイル行の反転・単色ファストパス・2px ペア展開が、全 65536 通りの (lo, hi) で
    /// 1 画素ずつの評価と一致することを検証する。
    #[test]
    fn blit_tile_row_matches_reference_exhaustive() {
        let pal = [0x1111u16, 0x2222, 0x3333, 0x4444];
        let pairs = build_pal_pairs(&pal);
        for v in 0..=0xFFFFu32 {
            let (lo, hi) = (v as u8, (v >> 8) as u8);
            for h_flip in [false, true] {
                let row = if h_flip { flip_tile_row(v) } else { v };
                let mut got = [0xFFFFu16; 8];
                blit_tile_row(&mut got, row, &pairs);
                let packed = pack_tile_row(row);
                for col in 0..8usize {
                    let shift = if h_flip { col } else { 7 - col };
                    let px = ((lo >> shift) & 1) | (((hi >> shift) & 1) << 1);
                    assert_eq!(got[col], pal[px as usize], "v={v:#06x} h_flip={h_flip} col={col}");
                    assert_eq!(packed >> (14 - col * 2) & 3, px as usize);
                }
            }
        }
    }

    /// `ppu` の現在行を実際に描画し、参照レンダラと比較する。
    /// 行の前後の画素を壊していないことも同時に確認する。
    fn assert_line_matches_reference(ppu: &mut Ppu, ctx: &str) {
        ppu.collect_sprites(ppu.ly, [0; 2]);
        ppu.window_line_counter = 0;
        ppu.window_triggered = true;
        let at = ppu.ly as usize * LCD_WIDTH;
        let mut expected = ppu.pixel_buffer().to_vec();
        reference_line(ppu, &mut expected[at..at + LCD_WIDTH]);
        ppu.finish_line();
        assert!(ppu.pixel_buffer() == &expected[..], "{ctx}");
    }

    /// 透明・単色・非対称柄のタイルと、全属性ビットが混ざるマップを敷き詰めた PPU。
    fn patterned_ppu(cgb_mode: bool, lcdc: u8) -> Ppu {
        let mut ppu = Ppu::new();
        ppu.cgb_mode = cgb_mode;
        for (reg, val) in [(0xFF40, lcdc), (0xFF47, 0xE4), (0xFF48, 0x1B), (0xFF49, 0x72)] {
            ppu.write(reg, val);
        }
        for (spec, data) in [(0xFF68, 0xFF69), (0xFF6A, 0xFF6B)] {
            ppu.write(spec, 0x80);
            for i in 0..64u8 {
                ppu.write(data, i.wrapping_mul(73) ^ spec as u8);
            }
        }
        for bank in 0..2usize {
            for tile in 0..384usize {
                for row in 0..8usize {
                    let k = (tile * 7 + row * 3 + bank * 5) as u8;
                    let (lo, hi) = match (tile + bank) % 6 {
                        0 => (0x00, 0x00),
                        1 => (0xFF, 0x00),
                        2 => (0x00, 0xFF),
                        3 => (0xFF, 0xFF),
                        4 => (0xB3 ^ k, 0x6C),
                        _ => (0x1D, 0xE2 ^ k),
                    };
                    ppu.vram[bank][tile * 16 + row * 2] = lo;
                    ppu.vram[bank][tile * 16 + row * 2 + 1] = hi;
                }
            }
            for i in 0..0x800usize {
                ppu.vram[bank][0x1800 + i] = (i * 37 + (i >> 5) * 11) as u8;
            }
        }
        ppu.buffer.fill(0xBEEF);
        ppu
    }

    /// 全 SCX（256 通り）と、全 WX × SCX 端数を、両タイルアドレッシング・DMG/CGB で検証する。
    /// 画面の上端・下端の行を使い、行の左右端の処理が画面外の余白でも成り立つことを確認する。
    #[test]
    fn background_and_window_match_reference_for_all_positions() {
        for cgb_mode in [false, true] {
            for addressing in [0, TILE_DATA_ADDRESSING_MODE] {
                let base = PPU_ENABLE | BG_WINDOW_ENABLE | WINDOW_TILE_MAP | addressing;
                let mut ppu = patterned_ppu(cgb_mode, base);
                for scx in 0..=255u8 {
                    (ppu.ly, ppu.scx) = (0, scx);
                    assert_line_matches_reference(&mut ppu, &format!("cgb={cgb_mode} scx={scx}"));
                }
                ppu.write(0xFF40, base | WINDOW_ENABLE);
                for scx in 0..8u8 {
                    for wx in 0..=170u8 {
                        (ppu.ly, ppu.scx, ppu.wx) = (143, scx, wx);
                        assert_line_matches_reference(
                            &mut ppu,
                            &format!("cgb={cgb_mode} scx={scx} wx={wx}"),
                        );
                    }
                }
            }
        }
    }

    /// スプライトの全 X 座標（画面外・左右端の部分クリップ含む）を、BG の SCX 端数・
    /// 反転・優先度・Window 境界との重なりと組み合わせて検証する。
    #[test]
    fn sprites_match_reference_for_all_x_positions() {
        for cgb_mode in [false, true] {
            for lcdc_extra in [0, BG_WINDOW_ENABLE, BG_WINDOW_ENABLE | WINDOW_ENABLE] {
                let mut ppu = patterned_ppu(cgb_mode, PPU_ENABLE | SPRITE_ENABLE | lcdc_extra);
                ppu.wx = 91;
                for x in 0..=170u8 {
                    for flags in [0x00u8, 0x20, 0x80, 0xB8] {
                        // 4px ずれた 2 枚目が背後に重なる
                        ppu.oam[..8].copy_from_slice(&[16, x, 4, flags, 14, x.wrapping_add(4), 5, 0x11]);
                        ppu.oam_y_dirty = true;
                        ppu.scx = x.wrapping_mul(3) & 7;
                        assert_line_matches_reference(
                            &mut ppu,
                            &format!("cgb={cgb_mode} extra={lcdc_extra:#x} x={x} flags={flags:#x}"),
                        );
                    }
                }
            }
        }
    }

    /// BG・Window・Sprite の優先度判定が前ラインの値を漏らさず正しく行われることを DMG / CGB 両方で検証する。
    #[test]
    fn scanline_bg_window_sprite_priority_dmg_and_cgb() {
        // --- DMG テスト ---
        let mut ppu = Ppu::new();
        ppu.write(0xFF4A, 1); // WY = 1 (line 1 から Window 有効)
        ppu.write(0xFF40, PPU_ENABLE | TILE_DATA_ADDRESSING_MODE | BG_WINDOW_ENABLE | SPRITE_ENABLE | WINDOW_ENABLE);
        ppu.write(0xFF47, 0xE4); // BGP: 0->0, 1->1, 2->2, 3->3
        ppu.write(0xFF48, 0xE4); // OBP0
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
    fn ppu_size_has_no_full_frame_side_buffers() {
        // VRAM 16KB + 画面 45KB が大半。フルフレームの補助バッファ (BG 色番号 23KB 等) を持たないこと
        assert!(core::mem::size_of::<Ppu>() < 68 * 1024);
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
        ppu.collect_sprites(ppu.ly, [0; 2]);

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
        ppu.collect_sprites(ppu.ly, [0; 2]);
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
        mmu.advance_oam_dma(162, 0);
        for i in 0..0xA0u16 {
            assert_eq!(mmu.read(0xFE00 + i), (i as u8).wrapping_mul(3).wrapping_add(7));
        }
    }

    /// 走査の途中で OAM DMA が始まるか終わると、転送中に順番が来たスプライトだけが消える。
    /// 時刻と番号の対応は gambatte の `oamdma/late_sp*` と同じ。
    #[test]
    fn oam_dma_hides_only_sprites_scanned_during_the_transfer() {
        // 全スプライトを 5 行目に置き、その行の走査で見つかった番号を返す
        let visible = |events: &[(i32, bool)]| -> Vec<u8> {
            let mut ppu = Ppu::new();
            for i in 0..40 {
                ppu.oam[i * 4..][..4].copy_from_slice(&[21, i as u8, i as u8, 0]);
            }
            ppu.write(0xFF40, PPU_ENABLE | SPRITE_ENABLE);
            while (ppu.mode, ppu.ly, ppu.cycle) != (Mode::HBlank, 4, 9) {
                ppu.emulate_cycle();
            }
            // 時刻は、モード 2 が始まってからの M-cycle 数
            for time in -9..=20 {
                for &(_, transferring) in events.iter().filter(|&&(at, _)| at == time) {
                    ppu.set_oam_dma_transferring(transferring, 2);
                    if transferring {
                        // 前に調べたスプライトは、転送で書き換わる前の値で描かれる
                        ppu.oam_dma_write(0, &[0; 160]);
                    } else {
                        for i in 0..40 {
                            ppu.oam_dma_write(i * 4, &[21, i, i, 0]);
                        }
                    }
                }
                ppu.emulate_cycle();
            }
            assert!(ppu.mode == Mode::Drawing && ppu.ly == 5);
            ppu.sprite_buffer.iter().map(|s| s.tile_num).collect()
        };
        let first_ten = |from: u8| (from..40).take(10).collect::<Vec<_>>();
        assert_eq!(visible(&[]), first_ten(0));

        assert_eq!(visible(&[(-9, true)]), []);
        assert_eq!(visible(&[(-2, true)]), []);
        assert_eq!(visible(&[(-1, true)]), [0]);
        assert_eq!(visible(&[(0, true)]), [0, 1, 2]);
        assert_eq!(visible(&[(18, true)]), first_ten(0));

        assert_eq!(visible(&[(-9, true), (-2, false)]), first_ten(0));
        assert_eq!(visible(&[(-9, true), (-1, false)]), first_ten(1));
        assert_eq!(visible(&[(-9, true), (18, false)]), [39]);
        assert_eq!(visible(&[(-9, true), (19, false)]), []);
        assert_eq!(visible(&[(-9, true), (0, false), (3, true)]), [3, 4, 5, 6, 7, 8]);
    }

    /// 行別スプライト集合 `oam_lines` が、全 `y ∈ 0..=255` × `ly ∈ 0..144` × 高さ {8, 16}、
    /// および OAM 書込・DMA・高さ切替の後でも、定義どおりの可視判定と一致することを検証する。
    #[test]
    fn oam_lines_match_reference_exhaustive() {
        for &sprite_height in &[8u8, 16u8] {
            // 単体スプライト全 y=0..=255 について oam_lines と厳密可視判定を全ライン照合
            let mut ppu = Ppu::new();
            let lcdc = PPU_ENABLE | SPRITE_ENABLE | if sprite_height == 16 { SPRITE_SIZE } else { 0 };
            ppu.write(0xFF40, lcdc);
            ppu.mode = Mode::HBlank;
            for y in 0u8..=255 {
                ppu.write(0xFE00, y);
                ppu.write(0xFE01, 16);
                ppu.write(0xFE02, 1);
                ppu.write(0xFE03, 0);
                for ly in 0u8..144 {
                    ppu.ly = ly;
                    ppu.collect_sprites(ppu.ly, [0; 2]);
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

        // 複数スプライト（上端・32 行境界またぎ・下端）＋高さ切替＋OAM DMA 更新の検証
        let mut ppu = Ppu::new();
        ppu.write(0xFF40, PPU_ENABLE | SPRITE_ENABLE); // 8x8
        ppu.mode = Mode::HBlank;
        let mut dma_src = [0u8; 0xA0];
        dma_src[0..4].copy_from_slice(&[16, 20, 1, 0]);  // ly 0..8
        dma_src[4..8].copy_from_slice(&[44, 30, 2, 0]);  // ly 28..36 
        dma_src[8..12].copy_from_slice(&[156, 40, 3, 0]); // ly 140..144
        ppu.oam_dma_write(0, &dma_src);

        for ly in 0u8..144 {
            ppu.ly = ly;
            ppu.collect_sprites(ppu.ly, [0; 2]);
            let exp_visible = (ly < 8) || (28..36).contains(&ly) || (140..144).contains(&ly);
            assert_eq!(!ppu.sprite_buffer.is_empty(), exp_visible, "8x8 ly={ly}");
        }

        // 8x16 へ切替（OAM は触らない）→ 自動的に oam_lines が再構築されること
        ppu.write(0xFF40, PPU_ENABLE | SPRITE_ENABLE | SPRITE_SIZE);
        for ly in 0u8..144 {
            ppu.ly = ly;
            ppu.collect_sprites(ppu.ly, [0; 2]);
            let exp_visible = (ly < 16) || (28..44).contains(&ly) || (140..144).contains(&ly);
            assert_eq!(!ppu.sprite_buffer.is_empty(), exp_visible, "8x16 ly={ly}");
        }
    }

    /// LCD を有効にした直後（0 行目の先頭）の PPU。
    fn lcd_on() -> Ppu {
        let mut ppu = Ppu::new();
        ppu.write(0xFF40, PPU_ENABLE);
        ppu
    }

    /// `n` M-cycle 進め、その間に STAT 割り込みが要求された回数を返す。
    fn count_stat_irqs(ppu: &mut Ppu, n: u32) -> u32 {
        let mut count = 0;
        for _ in 0..n {
            ppu.emulate_cycle();
            count += core::mem::take(&mut ppu.stat_irq) as u32;
        }
        count
    }

    /// 模様のない BG と Window を並べ、行の途中で `writes` (モード 3 の開始からの M-cycle, 番地, 値) を行う。
    /// 戻り値は、画素の色が変わる x。
    fn color_edges(lcdc: u8, writes: &[(u32, u16, u8)]) -> Vec<usize> {
        let mut ppu = Ppu::new();
        // BG マップ 0 はタイル 0 (色 0)、マップ 1 はタイル 1 (色 3)
        for i in 0..16 {
            ppu.write(0x8010 + i, 0xFF);
        }
        for i in 0..0x400 {
            ppu.write(0x9C00 + i, 1);
        }
        ppu.write(0xFF47, 0xE4);
        ppu.write(0xFF4B, 87);
        ppu.write(0xFF40, 0x91 | lcdc);
        advance_one_by_one(&mut ppu, 114 + 20);
        let mut now = 0;
        for &(at, addr, val) in writes {
            advance_one_by_one(&mut ppu, at - now);
            now = at;
            assert!(ppu.write_splits_line(addr, val));
            ppu.write(addr, val);
        }
        advance_one_by_one(&mut ppu, 114 - now);
        let line = &ppu.pixel_buffer()[LCD_WIDTH..2 * LCD_WIDTH];
        (1..LCD_WIDTH).filter(|&x| line[x] != line[x - 1]).collect()
    }

    fn advance_one_by_one(ppu: &mut Ppu, m_cycles: u32) {
        (0..m_cycles).for_each(|_| _ = ppu.emulate_cycle());
    }

    #[test]
    fn register_changes_split_the_line() {
        // パレットは出力中の画素から変わる
        assert_eq!(color_edges(0, &[(20, 0xFF47, 0xFF)]), [69]);
        assert_eq!(color_edges(0, &[(10, 0xFF47, 0xFF), (20, 0xFF47, 0xE4)]), [29, 69]);
        // 左端の画素が出る前なら行全体、右端より後なら次の行から変わる
        assert_eq!(color_edges(0, &[(2, 0xFF47, 0xFF)]), []);
        assert_eq!(color_edges(0, &[(41, 0xFF47, 0xFF)]), [153]);
        // タイルマップは、読み終えたタイルの次から変わる
        assert_eq!(color_edges(0, &[(20, 0xFF40, 0x99)]), [80]);
    }

    /// LCD ON から `STAT` の `enable` による割り込みが、IF に見えるまでと、受け付けられるまでの M-cycle 数（2 行目以降）。
    fn stat_irq_times(double_speed: bool, halted: bool, enable: u8) -> (u32, u32) {
        let mut ppu = lcd_on();
        ppu.set_double_speed(double_speed);
        ppu.write(0xFF45, 2);
        advance_one_by_one(&mut ppu, 114 + 1);
        ppu.write(0xFF41, enable);
        ppu.take_irqs(false);
        let mut visible = None;
        for now in 116.. {
            ppu.emulate_cycle();
            let taken = ppu.take_irqs(halted) & STAT_IRQ != 0;
            if taken || ppu.irqs_visible_early() & STAT_IRQ != 0 {
                visible.get_or_insert(now);
            }
            if taken {
                return (visible.unwrap(), now);
            }
        }
        unreachable!()
    }

    /// 割り込みは、IF に見えた 1 M-cycle 後に受け付けられる。モード 2 は LY=LYC より 1 M-cycle 早いが、
    /// HALT 中の CPU は同時に受け付ける。
    #[test]
    fn stat_irqs_are_visible_one_cycle_before_they_are_taken() {
        for halted in [false, true] {
            assert_eq!(stat_irq_times(false, halted, LYC_EQ_LY_INT), (228, 229));
            assert_eq!(stat_irq_times(true, halted, LYC_EQ_LY_INT), (228, 228), "倍速では同時");
            assert_eq!(stat_irq_times(true, halted, OAM_SCAN_INT), (228, 228), "倍速では同時");
        }
        assert_eq!(stat_irq_times(false, false, OAM_SCAN_INT), (227, 228));
        assert_eq!(stat_irq_times(false, true, OAM_SCAN_INT), (227, 229));
        // 両方とも有効なら、後の LY=LYC は続いた割り込み線に隠れる
        let mut ppu = lcd_on();
        ppu.write(0xFF45, 1);
        ppu.write(0xFF41, OAM_SCAN_INT | LYC_EQ_LY_INT);
        ppu.take_irqs(false);
        assert_eq!(count_stat_irqs(&mut ppu, 114 + 50), 1);
    }

    /// VBlank も同じで、受け付けられる前に IF を書くか、CPU が IF を消すと、要求は取り消される。
    #[test]
    fn irqs_can_be_cancelled_before_they_are_taken() {
        type Cancel = fn(&mut Ppu);
        let cases: [(Cancel, u8); 5] = [
            (|_| {}, VBLANK_IRQ | STAT_IRQ),
            (|ppu| ppu.on_if_write(0xFF), 0),
            (|ppu| ppu.on_if_write(VBLANK_IRQ), STAT_IRQ),
            (|ppu| ppu.on_if_write(STAT_IRQ), VBLANK_IRQ),
            (|ppu| ppu.finish_acknowledging_irq(STAT_IRQ), VBLANK_IRQ),
        ];
        for (cancel, taken) in cases {
            let mut ppu = lcd_on();
            ppu.write(0xFF41, VBLANK_INT);
            ppu.take_irqs(false);
            advance_one_by_one(&mut ppu, 114 * 144);
            assert_eq!((ppu.irqs_visible_early(), ppu.take_irqs(false)), (VBLANK_IRQ | STAT_IRQ, 0));
            assert_eq!(ppu.cycles_to_next_event(), 1, "高速パスも、受け付ける時刻で止まる");
            cancel(&mut ppu);
            ppu.emulate_cycle();
            assert_eq!((ppu.irqs_visible_early(), ppu.take_irqs(false)), (0, taken));
        }
    }

    #[test]
    fn ly_changes_one_cycle_before_the_line_starts() {
        let mut ppu = lcd_on();
        let mut seen = |n| {
            advance_one_by_one(&mut ppu, n);
            (ppu.read(0xFF44), ppu.read(0xFF41) & 3)
        };
        assert_eq!(seen(114 * 2 - 2), (1, 0));
        assert_eq!(seen(1), (2, 0));
        assert_eq!(seen(1), (2, 2));
        assert_eq!(seen(19), (2, 2));
        assert_eq!(seen(1), (2, 3));
        assert_eq!(seen(42), (2, 3));
        assert_eq!(seen(1), (2, 0));
    }

    /// LY が変わってから行が始まるまでの 1 M-cycle は、LYC がどの値でも LY=LYC にならない。
    #[test]
    fn lyc_matches_nothing_while_ly_changes() {
        for (time, lyc, expected) in [
            (114 * 2 - 2, 1, true),
            (114 * 2 - 1, 1, false),
            (114 * 2 - 1, 2, false),
            (114 * 2, 2, true),
            // 153 行目の LY はすぐ 0 に戻るが、LYC とは 153、比較なし、0 の順に比べられる
            (114 * 153 - 1, 153, false),
            (114 * 153, 153, true),
            (114 * 153 + 1, 153, false),
            (114 * 153 + 1, 0, false),
            (114 * 153 + 2, 0, true),
        ] {
            let mut ppu = lcd_on();
            ppu.write(0xFF45, lyc);
            advance_one_by_one(&mut ppu, time);
            assert_eq!(ppu.read(0xFF41) & LYC_EQ_LY != 0, expected, "time={time} lyc={lyc}");
        }
    }

    /// 行の境目と同じ M-cycle の STAT と LYC への書き込みは、DMG では境目の割り込みに間に合い、CGB では間に合わない。
    #[test]
    fn cgb_writes_at_the_line_boundary_miss_the_lyc_irq() {
        for cgb in [false, true] {
            for (addr, before, after) in [(0xFF41, LYC_EQ_LY_INT, 0), (0xFF45, 2, 99)] {
                for (left, in_time) in [(2, true), (1, !cgb)] {
                    let mut ppu = lcd_on();
                    ppu.cgb_mode = cgb;
                    ppu.write(0xFF45, 2);
                    ppu.write(0xFF41, LYC_EQ_LY_INT);
                    ppu.write(addr, before);
                    advance_one_by_one(&mut ppu, 114 * 2 - left);
                    ppu.take_irqs(false);
                    ppu.write(addr, after);
                    // DMG では、STAT への書き込みそのものが割り込みを起こすことがある
                    ppu.take_irqs(false);
                    assert_eq!(count_stat_irqs(&mut ppu, left + 1), !in_time as u32, "cgb={cgb} {addr:X} left={left}");
                    let written = ppu.read(addr);
                    assert_eq!(if addr == 0xFF41 { written & 0x78 } else { written }, after, "割り込みの後で反映される");
                }
            }
        }
    }

    /// パレット RAM は、STAT に見えるモード 3 より CPU の 1 M-cycle だけ遅れて閉じ、同じだけ遅れて開く。
    #[test]
    fn palette_ram_is_locked_one_cpu_cycle_after_mode_3() {
        for double_speed in [false, true] {
            for (scx, stat) in [(0, 0), (5, 0), (0, HBLANK_INT), (0, OAM_SCAN_INT)] {
                let mut ppu = lcd_on();
                ppu.cgb_mode = true;
                ppu.bg_palette_ram.fill(0);
                ppu.obj_palette_ram.fill(0);
                ppu.set_double_speed(double_speed);
                ppu.write(0xFF43, scx);
                ppu.write(0xFF41, stat);
                let mut was_drawing = false;
                let mut locked_cycles = 0;
                for cycle in 0..114 * 160 * (1 + double_speed as u32) {
                    for (spec, data) in [(0xFF68, 0xFF69), (0xFF6A, 0xFF6B)] {
                        ppu.write(spec, 0x80);
                        assert_eq!(ppu.read(data) == 0xFF, was_drawing, "ds={double_speed} scx={scx} cycle={cycle}");
                        let val = cycle as u8 & 0x7F;
                        let before = if data == 0xFF69 { ppu.bg_palette_ram[0] } else { ppu.obj_palette_ram[0] };
                        ppu.write(data, val);
                        let after = if data == 0xFF69 { ppu.bg_palette_ram[0] } else { ppu.obj_palette_ram[0] };
                        assert_eq!(after, if was_drawing { before } else { val });
                        // 書き込みが無視されても番地は進む
                        assert_eq!(ppu.read(spec), 0xC1);
                    }
                    locked_cycles += was_drawing as u32;
                    was_drawing = ppu.read(0xFF41) & 3 == 3;
                    ppu.half_elapsed = double_speed && !ppu.half_elapsed;
                    if !ppu.half_elapsed {
                        ppu.emulate_cycle();
                    }
                }
                assert!(locked_cycles > 0);
                ppu.write(0xFF40, 0);
                for _ in 0..200 {
                    assert!(!ppu.palette_ram_locked());
                    ppu.emulate_cycle();
                }
            }
        }
    }

    /// HBlank 割り込みは、CPU が受け付ける 1 M-cycle 前から IF に見え、その間に IF へ書けば取り消せる。
    /// 時刻は SCX の端数で変わる。HALT 中の CPU が起きるまでの遅れは、端数と機種で変わる。
    #[test]
    fn hblank_irq_timing_depends_on_scx_and_halt() {
        // HBlank に入ってから、IF に見えるまでと、受け付けられるまでの M-cycle 数
        let times = |scx, cgb, halted, clear_if| {
            let mut ppu = lcd_on();
            ppu.cgb_mode = cgb;
            ppu.write(0xFF43, scx);
            ppu.write(0xFF41, HBLANK_INT);
            ppu.take_irqs(false);
            while ppu.mode != Mode::Drawing {
                ppu.emulate_cycle();
            }
            while ppu.mode == Mode::Drawing {
                ppu.emulate_cycle();
            }
            let mut visible = None;
            for now in 0..5 {
                if ppu.take_irqs(halted) != 0 {
                    return (visible, Some(now));
                }
                if ppu.irqs_visible_early() != 0 {
                    visible.get_or_insert(now);
                    if clear_if {
                        ppu.on_if_write(0xFF);
                    }
                }
                ppu.emulate_cycle();
            }
            (visible, None)
        };
        // (SCX, IF に見える, 通常, DMG の HALT, CGB の HALT)
        for (scx, visible, running, dmg, cgb) in
            [(0, 0, 1, 1, 2), (1, 0, 1, 2, 2), (2, 0, 1, 2, 2), (3, 1, 2, 2, 3), (4, 0, 1, 1, 2)]
        {
            for is_cgb in [false, true] {
                assert_eq!(times(scx, is_cgb, false, false), (Some(visible), Some(running)), "scx={scx}");
                assert_eq!(times(scx, is_cgb, false, true), (Some(visible), None), "scx={scx}");
            }
            assert_eq!(times(scx, false, true, false), (Some(visible), Some(dmg)), "scx={scx}");
            assert_eq!(times(scx, true, true, false), (Some(visible), Some(cgb)), "scx={scx}");
        }
    }

    /// 2 行目でモード 3 が続く M-cycle 数。`sprites` は OAM の X 座標。
    fn mode3_length(cgb: bool, lcdc: u8, scx: u8, wx: u8, sprites: &[u8]) -> usize {
        let mut ppu = Ppu::new();
        ppu.cgb_mode = cgb;
        for (i, &x) in sprites.iter().enumerate() {
            for (offset, val) in [16, x, 0, 0].into_iter().enumerate() {
                ppu.write(0xFE00 + (i * 4 + offset) as u16, val);
            }
        }
        ppu.write(0xFF43, scx);
        ppu.write(0xFF4B, wx);
        ppu.write(0xFF40, 0x80 | lcdc);
        advance_one_by_one(&mut ppu, 114);
        (0..114)
            .filter(|_| {
                let drawing = ppu.read(0xFF41) & 3 == 3;
                ppu.emulate_cycle();
                drawing
            })
            .count()
    }

    #[test]
    fn mode3_length_depends_on_scx_window_and_sprites() {
        for (cgb, base) in [(false, 43), (true, 43)] {
            let length = |lcdc, scx, wx, sprites| mode3_length(cgb, lcdc, scx, wx, sprites) - base;
            assert_eq!(length(0x01, 0, 0, &[]), 0);
            assert_eq!(length(0x01, 3, 0, &[]), 0);
            assert_eq!(length(0x01, 7, 0, &[]), 1);
            assert_eq!(length(0x21, 0, 87, &[]), 1);
            assert_eq!(length(0x21, 0, 166, &[]), cgb as usize, "右端の 1 画素だけの Window");
            assert_eq!(length(0x21, 0, 167, &[]), 0, "画面外の Window");
            // 期待値は mooneye の intr_2_mode0_timing_sprites による
            assert_eq!(length(0x03, 0, 0, &[0]), 2);
            assert_eq!(length(0x03, 0, 0, &[167]), 1);
            assert_eq!(length(0x03, 0, 0, &[168]), 0);
            assert_eq!(length(0x03, 0, 0, &[0; 10]), 16);
            assert_eq!(length(0x03, 0, 0, &[7, 0]), 4, "並び順によらない");
            assert_eq!(length(0x01, 0, 0, &[0; 10]), 0, "スプライトが無効");
        }
    }

    #[test]
    fn window_changes_in_the_middle_of_a_line() {
        let window = WINDOW_ENABLE | WINDOW_TILE_MAP;
        assert_eq!(color_edges(window, &[(10, 0xFF4B, 107)]), [100], "始まる前なら動く");
        assert_eq!(color_edges(window, &[(35, 0xFF4B, 47)]), [80], "始まった後は動かない");
        assert_eq!(color_edges(window, &[(15, 0xFF4B, 17)]), [], "通り過ぎた位置からは始まらない");
        assert_eq!(color_edges(window, &[(35, 0xFF40, 0xD1)]), [80, 136], "無効にすると、タイルの境目から BG に戻る");
    }

    /// 1 行で Window を切ってもう一度始めると、Window の行が 2 つ進む。
    #[test]
    fn window_restarted_in_a_line_advances_two_rows() {
        for (restart, rows) in [(false, 1), (true, 2)] {
            let mut ppu = lcd_on();
            ppu.write(0xFF4B, 17);
            ppu.write(0xFF40, 0xB1);
            advance_one_by_one(&mut ppu, 20 + 20);
            ppu.write(0xFF40, 0x91);
            ppu.write(0xFF4B, 150);
            if restart {
                ppu.write(0xFF40, 0xB1);
            }
            advance_one_by_one(&mut ppu, 60);
            assert_eq!(ppu.window_line_counter, rows);
        }
    }

    /// 2 行目のモード 3 で `writes` (モード 3 の開始からの M-cycle, 番地, 値) を行い、モード 3 の M-cycle 数を返す。
    fn mode3_length_with_writes(cgb: bool, wx: u8, writes: &[(u32, u16, u8)]) -> u32 {
        let mut ppu = Ppu::new();
        ppu.cgb_mode = cgb;
        ppu.write(0xFF4B, wx);
        ppu.write(0xFF40, 0xB1);
        advance_one_by_one(&mut ppu, 114 + 20);
        let mut now = 0;
        while ppu.visible_mode() == Mode::Drawing {
            for &(_, addr, val) in writes.iter().filter(|w| w.0 == now) {
                ppu.write(addr, val);
            }
            ppu.emulate_cycle();
            now += 1;
        }
        // 行の長さは変わらない
        advance_one_by_one(&mut ppu, 114 - 20 - now);
        assert_eq!((ppu.ly, ppu.mode as u8), (2, Mode::OAMScan as u8));
        now
    }

    /// Window が始まる前に消すか動かすと、モード 3 は延びない。時刻は gambatte の `late_disable` などによる。
    #[test]
    fn mode3_length_follows_window_changes() {
        for (cgb, base) in [(false, 43), (true, 43)] {
            let length = |wx, writes: &[_]| mode3_length_with_writes(cgb, wx, writes) - base;
            assert_eq!(length(7, &[]), 1);
            assert_eq!(length(7, &[(2, 0xFF4B, 255)]), 0);
            assert_eq!(length(7, &[(3, 0xFF4B, 255)]), 1);
            assert_eq!(length(255, &[(2, 0xFF4B, 7)]), 1);
            assert_eq!(length(255, &[(3, 0xFF4B, 7)]), 0);
            assert_eq!(length(7, &[(2, 0xFF40, 0x91)]), 0);
            assert_eq!(length(7, &[(4, 0xFF40, 0x91)]), 1);
            assert_eq!(length(7, &[(0, 0xFF40, 0x91), (2, 0xFF40, 0xB1)]), 1);
            assert_eq!(length(7, &[(0, 0xFF40, 0x91), (3, 0xFF40, 0xB1)]), 0);
            assert_eq!(length(47, &[(20, 0xFF40, 0x91), (22, 0xFF4B, 120), (24, 0xFF40, 0xB1)]), 3);
            // 行の終わり際に書いても、モード 3 は書き込みより前には終わらない
            assert_eq!(length(165, &[(base, 0xFF4B, 255)]), 1);
        }
    }

    /// WY は、行末に今の行と次の行の番号で 1 度ずつ比べる。時刻は gambatte の `late_wy` による。
    #[test]
    fn wy_is_compared_at_the_end_of_each_line() {
        // 1 行目の最後の `left` M-cycle で WY を `from` から `to` に変えたとき、Window が出るようになるか
        let triggered = |cgb, left: u32, from, to| {
            let mut ppu = lcd_on();
            ppu.cgb_mode = cgb;
            ppu.write(0xFF4A, from);
            ppu.write(0xFF40, 0xB1);
            advance_one_by_one(&mut ppu, 114 * 2 - left);
            ppu.write(0xFF4A, to);
            advance_one_by_one(&mut ppu, left + 60);
            ppu.window_triggered
        };
        for (cgb, next) in [(false, 0), (true, 1)] {
            assert!(triggered(cgb, next + 2, 99, 1), "今の行の比較に間に合う");
            assert!(!triggered(cgb, next + 1, 99, 1), "今の行の比較の後");
            assert!(!triggered(cgb, next + 1, 2, 99), "次の行の比較の前");
            assert!(triggered(cgb, next, 2, 99), "次の行の比較の後");
            assert!(triggered(cgb, next + 1, 99, 2));
        }
    }

    /// LCD を ON にした瞬間の WY が 0 なら、直後に WY を変えても Window は出る。
    #[test]
    fn wy_is_compared_when_the_lcd_turns_on() {
        for (at_on, after, triggered) in [(0, 99, true), (99, 98, false)] {
            let mut ppu = Ppu::new();
            ppu.write(0xFF4A, at_on);
            ppu.write(0xFF40, 0xB1);
            ppu.write(0xFF4A, after);
            assert_eq!(ppu.window_triggered, triggered);
        }
    }

    #[test]
    fn lcd_off_stops_at_line_0_and_unlocks_memory() {
        let mut ppu = lcd_on();
        count_stat_irqs(&mut ppu, 114 * 5 + 30);
        assert_eq!((ppu.read(0xFF44), ppu.read(0xFF41) & 3), (5, 3));
        ppu.write(0xFF40, 0);
        assert_eq!((ppu.read(0xFF44), ppu.read(0xFF41) & 3), (0, 0));
        ppu.write(0x8000, 0x12);
        ppu.write(0xFE00, 0x34);
        assert_eq!((ppu.read(0x8000), ppu.read(0xFE00)), (0x12, 0x34));
        // 再開すると必ず 0 行目から始まる
        count_stat_irqs(&mut ppu, 1000);
        ppu.write(0xFF40, PPU_ENABLE);
        count_stat_irqs(&mut ppu, 112);
        assert_eq!(ppu.read(0xFF44), 0);
        count_stat_irqs(&mut ppu, 1);
        assert_eq!(ppu.read(0xFF44), 1);
    }

    #[test]
    fn lcd_off_still_completes_white_frames() {
        let mut ppu = lcd_on();
        ppu.write(0xFF40, 0);
        ppu.buffer.fill(0);
        for _ in 0..2 {
            for _ in 0..114 * 154 - 1 {
                assert!(!ppu.emulate_cycle());
            }
            assert!(ppu.emulate_cycle());
        }
        assert!(ppu.pixel_buffer().iter().all(|&p| p == DMG_PALETTE[0]));
    }

    #[test]
    fn ly_reads_153_for_one_cycle_then_0() {
        let mut ppu = lcd_on();
        count_stat_irqs(&mut ppu, 114 * 153 - 2);
        assert_eq!(ppu.read(0xFF44), 152);
        count_stat_irqs(&mut ppu, 1);
        assert_eq!(ppu.read(0xFF44), 153);
        count_stat_irqs(&mut ppu, 1);
        assert_eq!((ppu.read(0xFF44), ppu.read(0xFF41) & 3), (0, 1));
        count_stat_irqs(&mut ppu, 113);
        assert_eq!((ppu.read(0xFF44), ppu.read(0xFF41) & 3), (0, 0), "VBlank の最後だけモード 0 に見える");
        count_stat_irqs(&mut ppu, 1);
        assert_eq!((ppu.read(0xFF44), ppu.read(0xFF41) & 3), (0, 2));
    }

    /// LYC への書き込みは、DMG ではすぐ、CGB では 1 M-cycle 進めたときに効く。
    #[test]
    fn lyc_write_updates_flag_and_irq() {
        for cgb in [false, true] {
            let mut ppu = lcd_on();
            ppu.cgb_mode = cgb;
            ppu.write(0xFF45, 7);
            ppu.emulate_cycle();
            ppu.write(0xFF41, LYC_EQ_LY_INT);
            ppu.take_irqs(false);

            ppu.write(0xFF45, 0);
            assert_eq!(ppu.read(0xFF41) & LYC_EQ_LY != 0, !cgb);
            assert_eq!(ppu.take_irqs(false), if cgb { 0 } else { STAT_IRQ });
            ppu.emulate_cycle();
            assert_ne!(ppu.read(0xFF41) & LYC_EQ_LY, 0);
            assert_eq!((ppu.irqs_visible_early(), ppu.take_irqs(false)), (if cgb { STAT_IRQ } else { 0 }, 0));
            assert_eq!(count_stat_irqs(&mut ppu, 1), cgb as u32);
            // 線が立ったままの再書き込みでは割り込まない
            ppu.write(0xFF45, 0);
            assert_eq!(count_stat_irqs(&mut ppu, 3), 0);
        }
    }

    /// HBlank に入るのと同じ M-cycle に割り込みを無効にすると、DMG では間に合う。CGB では、SCX の端数が 0 か 3 なら間に合わない。
    #[test]
    fn stat_write_may_miss_hblank_irq_on_cgb() {
        for (scx, misses) in [(0, true), (1, false), (2, false), (3, true), (4, true)] {
            for cgb in [false, true] {
                for (early, expected) in [(1, false), (0, cgb && misses)] {
                    let mut ppu = lcd_on();
                    ppu.cgb_mode = cgb;
                    ppu.write(0xFF43, scx);
                    advance_one_by_one(&mut ppu, 114 + 30);
                    ppu.write(0xFF41, HBLANK_INT);
                    // 端数 3 の行では、割り込みが HBlank の 1 M-cycle 後に起きる
                    let at_irq = if scx == 3 { 0 } else { 1 };
                    while !(ppu.mode == Mode::Drawing && ppu.cycle as u32 == 1 + early) {
                        ppu.emulate_cycle();
                    }
                    advance_one_by_one(&mut ppu, 1 - at_irq);
                    ppu.write(0xFF41, 0);
                    assert_eq!(count_stat_irqs(&mut ppu, 4) != 0, expected, "scx={scx} cgb={cgb} early={early}");
                }
            }
        }
    }

    /// LY と同時に LYC を今の行から次の行へ変えると、LY=LYC が途切れないので割り込みは起きない。
    #[test]
    fn lyc_that_follows_ly_does_not_raise_irq() {
        // 2 行目が始まる `left` M-cycle 前に、LYC を `from` から `to` に変えたときの割り込みの数
        let irqs = |cgb, left: u32, from, to| {
            let mut ppu = lcd_on();
            ppu.cgb_mode = cgb;
            ppu.write(0xFF45, from);
            ppu.write(0xFF41, LYC_EQ_LY_INT);
            advance_one_by_one(&mut ppu, 114 * 2 - left);
            ppu.take_irqs(false);
            ppu.write(0xFF45, to);
            ppu.take_irqs(false);
            count_stat_irqs(&mut ppu, left + 2)
        };
        for (cgb, same_time) in [(false, 1), (true, 2)] {
            assert_eq!(irqs(cgb, same_time + 1, 1, 2), 1, "LY より早く変える");
            assert_eq!(irqs(cgb, same_time, 1, 2), 0, "LY と同時に変える");
            assert_eq!(irqs(cgb, same_time, 99, 2), 1, "もとの LYC が今の行と違う");
        }
        assert_eq!(irqs(true, 1, 1, 2), 1, "CGB では、境目の後で効く書き込みが割り込みを起こす");
    }

    #[test]
    fn stat_irq_fires_only_on_rising_edge() {
        let mut ppu = lcd_on();
        ppu.cgb_mode = true;
        // HBlank から OAM スキャンへ線が立ったままつながるので、1 行に 1 回だけ割り込む
        ppu.write(0xFF41, HBLANK_INT | OAM_SCAN_INT);
        assert_eq!(count_stat_irqs(&mut ppu, 114 * 10), 10);
        // OAM スキャンだけなら毎行 1 回。144 行目（VBlank の先頭）でも要求される
        let mut ppu = lcd_on();
        ppu.cgb_mode = true;
        ppu.write(0xFF41, OAM_SCAN_INT);
        assert_eq!(count_stat_irqs(&mut ppu, 114 * 154 + 1), 145);
    }

    #[test]
    fn dmg_stat_write_raises_spurious_irq() {
        for (cgb, expected) in [(false, true), (true, false)] {
            let mut ppu = lcd_on();
            ppu.cgb_mode = cgb;
            count_stat_irqs(&mut ppu, 70); // HBlank
            ppu.write(0xFF41, 0);
            assert_eq!(ppu.stat_irq, expected);
        }
    }

    /// OAM DMA は描画中でも行われ、0xE000 以上の転送元は WRAM のエコーになること。
    #[test]
    fn oam_dma_ignores_ppu_mode_and_mirrors_high_sources() {
        use crate::{bootrom::Bootrom, mmu::Mmu, platform::NullCartridge};
        for (page, wram_page) in [(0xC1u8, 0xC1u16), (0xE1, 0xC1), (0xFE, 0xDE), (0xFF, 0xDF)] {
            for cycles in [5, 30, 70] {
                let mut mmu = Mmu::new(Bootrom::disabled(), NullCartridge);
                for i in 0..0xA0u16 {
                    mmu.write((wram_page << 8) + i, i as u8 ^ page);
                }
                mmu.write(0xFF40, PPU_ENABLE);
                count_stat_irqs(&mut mmu.ppu, cycles);
                mmu.write(0xFF46, page);
                mmu.advance_oam_dma(162, 0);
                assert!(mmu.ppu.oam.iter().enumerate().all(|(i, &b)| b == i as u8 ^ page));
                assert_eq!(mmu.read(0xFF46), page);
            }
        }
    }

    /// Window は LY=WY になった行から出始め、その後 WY を変えてもフレームの終わりまで出続けること。
    #[test]
    fn window_starts_only_when_ly_reaches_wy() {
        let visible_lines = |wy_writes: &[(u32, u8)]| {
            let mut ppu = lcd_on();
            ppu.write(0xFF47, 0xE4);
            ppu.write(0xFF4B, 7);
            ppu.write(0xFF4A, 200);
            // BG はタイル 0（白）、Window はタイル 1（黒）
            ppu.vram[0][0x10..0x20].fill(0xFF);
            ppu.vram[0][0x1C00..].fill(1);
            let all = PPU_ENABLE | BG_WINDOW_ENABLE | WINDOW_ENABLE | WINDOW_TILE_MAP;
            ppu.write(0xFF40, all | TILE_DATA_ADDRESSING_MODE);
            for line in 0..144 {
                for &(_, wy) in wy_writes.iter().filter(|w| w.0 == line) {
                    ppu.write(0xFF4A, wy);
                }
                count_stat_irqs(&mut ppu, 114);
            }
            let black = DMG_PALETTE[3];
            let lines: Vec<usize> =
                (0..144).filter(|y| ppu.pixel_buffer()[y * LCD_WIDTH] == black).collect();
            lines.first().map(|&first| (first, lines.len()))
        };
        assert_eq!(visible_lines(&[(0, 50)]), Some((50, 94)));
        assert_eq!(visible_lines(&[(0, 50), (60, 200)]), Some((50, 94)), "後から WY を増やす");
        assert_eq!(visible_lines(&[(60, 50)]), None, "通り過ぎた行を WY にする");
    }

    /// LCD を ON にした直後は OAM 走査がなく、CPU からはモード 0 に見えて OAM にも触れる。
    #[test]
    fn first_line_after_lcd_on_has_no_oam_scan() {
        let mut ppu = lcd_on();
        assert_eq!(ppu.read(0xFF41) & 3, 0);
        ppu.write(0xFE00, 0x5A);
        assert_eq!(ppu.read(0xFE00), 0x5A);
        count_stat_irqs(&mut ppu, 20);
        assert_eq!(ppu.read(0xFF41) & 3, 3);
        count_stat_irqs(&mut ppu, 114);
        assert_eq!((ppu.read(0xFF44), ppu.read(0xFF41) & 3), (1, 3));
    }

    /// LY=LYC が LCD OFF の前後を通して成立しているなら、割り込みは起きない。
    #[test]
    fn lyc_match_kept_across_lcd_off_does_not_raise_irq() {
        for lyc_while_off in [0, 1] {
            let mut ppu = lcd_on();
            ppu.write(0xFF45, 5);
            ppu.write(0xFF41, LYC_EQ_LY_INT);
            while ppu.ly != 5 {
                ppu.emulate_cycle();
            }
            ppu.emulate_cycle();
            assert!(core::mem::take(&mut ppu.stat_irq));
            ppu.write(0xFF40, 0);
            ppu.write(0xFF45, lyc_while_off);
            assert_ne!(ppu.read(0xFF41) & LYC_EQ_LY, 0, "OFF 中は比較が止まる");
            ppu.write(0xFF40, PPU_ENABLE);
            assert!(!ppu.stat_irq);
            assert_eq!(ppu.read(0xFF41) & LYC_EQ_LY != 0, lyc_while_off == 0);
        }
    }
}
