//! 1 ラインの描画。
//!
//! 画素は色ではなく、BG のパレット番号 (1 バイト) で重ねる。4 画素を 1 語にまとめて
//! 読み書きできるので、1 画素ずつ色を置くより速い。色を引くのは、重ね終えた後の 1 回だけにする。
//!
//! OBJ のパレット番号は BG と別の表を指すので、OBJ が見える画素には 0 を置く。BG の透明でない
//! 画素は必ず 0 以外なので、重ね終えて 0 の所だけが OBJ かバックドロップになる。

use crate::ppu::{HEIGHT, OAM_SIZE, VRAM_SIZE, WIDTH, encode_color};
use crate::simd::{
    LINE_LEN, Layers, Line, MARGIN, ObjPixels, affine_row, keep_at_least, push_layer, select, splat, widen_high, widen_low,
};
#[cfg(target_arch = "arm")]
use crate::simd::{
    ObjTiles, hide_under_objs, lookup_colors, lookup_obj_colors, overlay, paint_obj_tiles, paint_tiles_layers, paint_tiles_top,
};
use core::ops::Range;

impl Line {
    /// `at` 番目からの 4 画素。位置は 256 で回り込ませ、範囲の判定をなくす
    #[inline(always)]
    fn word(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.0[at & 0xFF..][..4].try_into().unwrap())
    }

    #[inline(always)]
    fn set_word(&mut self, at: usize, v: u32) {
        self.0[at & 0xFF..][..4].copy_from_slice(&v.to_le_bytes());
    }

    /// `mask` のバイトが 0 でない所を `v` にする。
    #[inline(always)]
    fn set_where(&mut self, at: usize, mask: u32, v: u32) {
        let [v] = select(mask, [v], [self.word(at)]);
        self.set_word(at, v);
    }

    fn screen(&self) -> &[u8; WIDTH] {
        self.0[MARGIN..][..WIDTH].try_into().unwrap()
    }

    fn screen_mut(&mut self) -> &mut [u8; WIDTH] {
        (&mut self.0[MARGIN..][..WIDTH]).try_into().unwrap()
    }
}

/// 8 画素。左の 4 画素から順に、左端を下位に置く
type Pixels = [u32; 2];

/// 奥から塗り重ねる先
trait Canvas {
    /// `at` 番目からの 8 画素のうち、`mask` のバイトが 0 でない所を `index` にする。
    /// `tag` は、塗る画素に添える `TAG_*`
    fn paint(&mut self, at: usize, mask: Pixels, index: Pixels, tag: Pixels);

    /// `at` 番目から、4bit のタイルを並べて塗る。`tiles` は 1024 枚で、`tile_y` はその中の行
    #[inline(always)]
    fn paint_tiles(&mut self, at: usize, entries: &[[u8; 2]], tiles: &[[u8; 4]; 0x2000], tile_y: usize, tag: u32) {
        for (i, &entry) in entries.iter().enumerate() {
            let entry = u16::from_le_bytes(entry) as usize;
            let row = tiles[(entry & 0x3FF) * 8 + (tile_y ^ flip_y(entry))];
            self.paint_tile(at + i * 8, entry, u32::from_le_bytes(row), tag);
        }
    }

    /// 1 ラインを重ねる。
    #[inline(always)]
    fn paint_line(&mut self, layer: &Line, tag: u32) {
        for at in (MARGIN..MARGIN + WIDTH).step_by(8) {
            let index = [layer.word(at), layer.word(at + 4)];
            self.paint(at, index, index, [tag; 2]);
        }
    }

    /// 優先度が `prio` の OBJ が見える所を 0 にする。
    #[inline(always)]
    fn paint_objs(&mut self, objs: &ObjLine, prio: u8, tag: u32) {
        let mut blocks = objs.blocks[prio as usize];
        while blocks != 0 {
            let at = MARGIN + blocks.trailing_zeros() as usize * 8;
            blocks &= blocks - 1;
            let keys = [objs.pixels.key.word(at), objs.pixels.key.word(at + 4)];
            let mask = keys.map(|key| {
                let other = (key ^ splat(obj_key(prio, false))) & splat(!1);
                let [mask] = select(other, [0], [!0]);
                mask
            });
            self.paint(at, mask, [0; 2], keys.map(|key| tag | (key & splat(1)) * TAG_SEMI as u32));
        }
    }

    /// 4bit のタイルの 1 行を、タイルマップの項目 `entry` の向きとパレットで塗る。
    #[inline(always)]
    fn paint_tile(&mut self, at: usize, entry: usize, row: u32, tag: u32) {
        if row == 0 {
            return;
        }
        let (l, r) = (widen_low(row), widen_high(row));
        let mask = if entry & 0x400 != 0 { [r.swap_bytes(), l.swap_bytes()] } else { [l, r] };
        let bank = splat((entry >> 8) as u8 & 0xF0);
        self.paint(at, mask, mask.map(|v| v | bank), [tag; 2]);
    }
}

/// 上下反転するタイルの、行の番号に掛ける排他的論理和
#[inline(always)]
const fn flip_y(entry: usize) -> usize {
    if entry & 0x800 != 0 { 7 } else { 0 }
}

/// 手前の画素だけを残す。色特殊効果がないとき用
impl Canvas for Line {
    #[inline(always)]
    fn paint(&mut self, at: usize, mask: Pixels, index: Pixels, _tag: Pixels) {
        let (line, _) = self.0[at & 0xFF..][..8].as_chunks_mut::<4>();
        for (i, line) in line.iter_mut().enumerate() {
            let [v] = select(mask[i], [index[i]], [u32::from_le_bytes(*line)]);
            *line = v.to_le_bytes();
        }
    }

    #[cfg(target_arch = "arm")]
    fn paint_tiles(&mut self, at: usize, entries: &[[u8; 2]], tiles: &[[u8; 4]; 0x2000], tile_y: usize, _tag: u32) {
        paint_tiles_top(self, at, entries, tiles, tile_y);
    }

    #[cfg(target_arch = "arm")]
    fn paint_line(&mut self, layer: &Line, _tag: u32) {
        overlay(self, layer);
    }

    #[cfg(target_arch = "arm")]
    fn paint_objs(&mut self, objs: &ObjLine, prio: u8, _tag: u32) {
        hide_under_objs(self, &objs.pixels, objs.blocks[prio as usize], obj_key(prio, false));
    }
}

/// 手前の 2 層を残す。色特殊効果があるとき用
struct Stack(Layers);

/// 手前の画素が BLDCNT の第 1 対象
const TAG_FIRST: u8 = 1;
/// 手前の画素が半透明 OBJ
const TAG_SEMI: u8 = 2;
/// 手前の画素が BLDCNT の第 2 対象
const TAG_SECOND: u8 = 4;
/// 2 番目の画素が BLDCNT の第 2 対象
const TAG_BEHIND: u8 = TAG_SECOND << 1;

impl Canvas for Stack {
    #[inline(always)]
    fn paint(&mut self, at: usize, mask: Pixels, index: Pixels, tag: Pixels) {
        for i in 0..2 {
            push_layer(&mut self.0, at + i * 4, mask[i], index[i], tag[i]);
        }
    }

    #[cfg(target_arch = "arm")]
    fn paint_tiles(&mut self, at: usize, entries: &[[u8; 2]], tiles: &[[u8; 4]; 0x2000], tile_y: usize, tag: u32) {
        paint_tiles_layers(&mut self.0, at, entries, tiles, tile_y, tag);
    }
}

/// 1 ラインの OBJ
struct ObjLine {
    /// `key` は [`obj_key`]。画素がない所は [`NO_OBJ`]
    pixels: ObjPixels,
    has_semi: bool,
    /// 画素がありうる 8 画素ごとの区画のビットマスク。優先度ごとに持つ
    blocks: [u32; 4],
}

/// OBJ の画素の優先度と、半透明か。小さいほど手前で、同じ優先度の半透明とそうでないものは隣り合う
#[inline(always)]
const fn obj_key(prio: u8, semi: bool) -> u8 {
    prio * 2 + semi as u8
}

const NO_OBJ: u8 = 0x40;

/// ウィンドウの制御値 (bit0-3: BG、bit4: OBJ、bit5: 色特殊効果) が同じ区間
#[derive(Clone, Copy)]
struct Span {
    start: u8,
    end: u8,
    ctl: u8,
}

/// これより細かく区切られた BG は、1 ライン分を描いてから切り抜く
const MAX_DIRECT_SPANS: usize = 8;

/// モード 3 と 5 の、パレットを使わない BG の色 (出力形式)。番号が 0 でない画素の色になる
type Direct = [u16; WIDTH];

/// 描画の途中で使う領域。ラインごとに 0 で埋め直すと時間がかかるので、使い回す
pub(crate) struct Scratch {
    objs: ObjLine,
    /// OBJ ウィンドウの内側が 1
    window: Line,
    stack: Stack,
    /// 重ねる前に加工する BG の 1 ライン
    layer: Line,
    direct: Direct,
    spans: [Span; WIDTH],
}

impl Scratch {
    pub const fn new() -> Self {
        Self {
            objs: ObjLine { pixels: ObjPixels { index: Line::new(), key: Line::new() }, has_semi: false, blocks: [0; 4] },
            window: Line::new(),
            stack: Stack(Layers { top: Line::new(), second: Line::new(), tag: Line::new() }),
            layer: Line::new(),
            direct: [0; WIDTH],
            spans: [Span { start: 0, end: 0, ctl: 0 }; WIDTH],
        }
    }
}

/// 描画に要る PPU の状態
pub(crate) struct RenderView<'a> {
    // 大きさを型に持たせ、番地がマスクで収まると分かる所の範囲の判定をなくす
    pub vram: &'a [u8; VRAM_SIZE],
    pub oam: &'a [u8; OAM_SIZE],
    /// このラインにかかる OBJ のビットマスク
    pub objs: [u32; 4],
    /// 出力形式 ([`encode_color`]) のパレット
    pub pal: &'a [u16; 512],
    pub dispcnt: u16,
    pub bgcnt: [u16; 4],
    pub bghofs: [u16; 4],
    pub bgvofs: [u16; 4],
    pub bgpa: [i16; 2],
    pub bgpb: [i16; 2],
    pub bgpc: [i16; 2],
    pub bgpd: [i16; 2],
    pub bgx_int: [i32; 2],
    pub bgy_int: [i32; 2],
    pub win0h: u16,
    pub win1h: u16,
    pub win0_in_v: bool,
    pub win1_in_v: bool,
    pub winin: u16,
    pub winout: u16,
    pub mosaic: u16,
    pub bldcnt: u16,
    pub bldalpha: u16,
    pub bldy: u16,
}

impl RenderView<'_> {
    pub fn render_scanline(&self, ly: usize, scratch: &mut Scratch, out: &mut [u16; WIDTH]) {
        if self.dispcnt & 0x80 != 0 {
            // forced blank は白
            out.fill(encode_color(0x7FFF));
            return;
        }

        let Scratch { objs, window, stack, layer, direct, spans } = scratch;
        let obj_window = self.dispcnt & 0x8000 != 0;
        if obj_window {
            window.fill(0);
        }
        objs.has_semi = false;
        objs.blocks = [0; 4];
        if self.dispcnt & 0x1000 != 0 && self.objs != [0; 4] {
            objs.pixels.index.fill(0);
            objs.pixels.key.fill(NO_OBJ);
            self.render_objs(ly, objs, window);
        }

        let spans: &[Span] = if self.dispcnt & 0xE000 == 0 {
            &[Span { start: 0, end: WIDTH as u8, ctl: 0x3F }]
        } else {
            let count = self.window_spans(obj_window.then_some(&*window), spans);
            &spans[..count]
        };
        let objs = if objs.blocks != [0; 4] {
            for span in spans.iter().filter(|span| span.ctl & 0x10 == 0) {
                let range = span.start as usize..span.end as usize;
                objs.pixels.index.screen_mut()[range.clone()].fill(0);
                objs.pixels.key.screen_mut()[range].fill(NO_OBJ);
            }
            Some(&*objs)
        } else {
            None
        };

        stack.0.top.fill(0);
        if self.has_effects(objs.is_some_and(|objs| objs.has_semi)) {
            let backdrop = self.layer_tag(5);
            stack.0.second.fill(0);
            stack.0.tag.fill(backdrop | (backdrop & TAG_SECOND) << 1);
            self.paint_layers(ly, objs, spans, layer, direct, stack);
            for span in spans.iter().filter(|span| span.ctl & 0x20 == 0) {
                stack.0.tag.screen_mut()[span.start as usize..span.end as usize].fill(0);
            }
            self.resolve(&stack.0.top, objs, direct, out);
            if self.is_direct() {
                self.apply_effects(stack, objs, |x, _| direct[x], out);
            } else {
                self.apply_palette_effects(stack, objs, out);
            }
        } else {
            self.paint_layers(ly, objs, spans, layer, direct, &mut stack.0.top);
            self.resolve(&stack.0.top, objs, direct, out);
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
    fn layer_tag(&self, n: usize) -> u8 {
        let bldcnt = self.bldcnt >> n;
        (bldcnt & 1) as u8 * TAG_FIRST | (bldcnt >> 8 & 1) as u8 * TAG_SECOND
    }

    /// ウィンドウの制御値が同じ区間に 1 ラインを分ける。区間の数を返す。
    fn window_spans(&self, obj_window: Option<&Line>, spans: &mut [Span; WIDTH]) -> usize {
        let dispcnt = self.dispcnt;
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
            match (ctl, obj_window) {
                (Some(ctl), _) => push(start, end, ctl),
                // OBJ ウィンドウは、WIN0 と WIN1 の外でだけ効く
                (None, Some(window)) => {
                    let inside = (self.winout >> 8 & 0x3F) as u8;
                    let mut x = start;
                    while x < end {
                        let value = window.screen()[x];
                        let from = x;
                        while x < end {
                            // 同じ値が続く所は 4 画素ずつ進める
                            if window.word(MARGIN + x) == splat(value) {
                                x += 4;
                            } else if window.screen()[x] == value {
                                x += 1;
                            } else {
                                break;
                            }
                        }
                        x = x.min(end);
                        push(from, x, if value != 0 { inside } else { outside });
                    }
                }
                (None, None) => push(start, end, outside),
            }
            start = end;
        }
        count
    }

    /// 優先度 3→0 の順（同じ優先度では BG3→BG0→OBJ の順）に、奥から手前へ塗り重ねる。
    fn paint_layers<C: Canvas>(
        &self,
        ly: usize,
        objs: Option<&ObjLine>,
        spans: &[Span],
        layer: &mut Line,
        direct: &mut Direct,
        canvas: &mut C,
    ) {
        // 各モードで有効になり得る BG
        let bg_order: &[usize] = match self.dispcnt & 7 {
            0 => &[0, 1, 2, 3],
            1 => &[0, 1, 2],
            2 => &[2, 3],
            3..=5 => &[2],
            _ => &[],
        };
        // 優先度ごとの、表示する BG のビットマスク
        let mut bgs = [0u32; 4];
        for &n in bg_order {
            bgs[(self.bgcnt[n] & 3) as usize] |= (self.dispcnt >> 8 & 1 << n) as u32;
        }
        for prio in (0..4u8).rev() {
            let mut rest = bgs[prio as usize];
            while rest != 0 {
                let n = rest.ilog2() as usize & 3;
                rest &= !(1 << n);
                let tag = splat(self.layer_tag(n));
                let mosaic = self.bgcnt[n] & 0x40 != 0 && self.mosaic & 0xFF != 0;
                let text = self.dispcnt & 7 == 0 || self.dispcnt & 7 == 1 && n < 2;
                if text && !mosaic && spans.len() <= MAX_DIRECT_SPANS {
                    for_each_range(spans, 1 << n, |range| self.text_bg(n, ly, tag, range, canvas));
                    continue;
                }

                // 1 ライン分を別に描き、モザイクとウィンドウを掛けてから重ねる
                // 端で回り込む回転拡縮 BG は、行のすべての画素を書く
                if text || self.dispcnt & 7 > 2 || self.bgcnt[n] & 0x2000 == 0 {
                    layer.fill(0);
                }
                // モザイクの縦は、ブロックの先頭の行をくり返し描く
                let back = if mosaic { ly % ((self.mosaic >> 4 & 0xF) as usize + 1) } else { 0 };
                if text {
                    self.text_bg(n, ly - back, 0, 0..WIDTH, layer);
                } else {
                    self.affine_bg(n, back, direct, layer.screen_mut());
                }
                let width = (self.mosaic & 0xF) as usize + 1;
                if mosaic && width > 1 {
                    layer.screen_mut().chunks_mut(width).for_each(|block| block.fill(block[0]));
                    direct.chunks_mut(width).for_each(|block| block.fill(block[0]));
                }
                for span in spans.iter().filter(|span| span.ctl & 1 << n == 0) {
                    layer.screen_mut()[span.start as usize..span.end as usize].fill(0);
                }
                canvas.paint_line(layer, tag);
            }

            let Some(objs) = objs else { continue };
            canvas.paint_objs(objs, prio, splat(self.layer_tag(4)));
        }
    }

    /// BG の色をパレットから引かず、`Direct` に置くモードか
    #[inline(always)]
    fn is_direct(&self) -> bool {
        matches!(self.dispcnt & 7, 3 | 5)
    }

    /// 重ね終えた行の色を引く。
    fn resolve(&self, line: &Line, objs: Option<&ObjLine>, direct: &Direct, out: &mut [u16; WIDTH]) {
        let pal = self.pal;
        if self.is_direct() {
            for ((out, &index), &color) in out.iter_mut().zip(line.screen()).zip(direct) {
                *out = if index != 0 { color } else { pal[0] };
            }
        } else {
            lookup_colors(line, pal, out);
        }
        let Some(objs) = objs else { return };
        let blocks = objs.blocks.iter().fold(0, |all, blocks| all | blocks);
        lookup_obj_colors(line, &objs.pixels, blocks, pal, out);
    }

    /// BG の色をすべてパレットから引くときの [`Self::apply_effects`]
    #[cfg(not(all(target_arch = "arm", feature = "rgb565-output")))]
    fn apply_palette_effects(&self, stack: &Stack, objs: Option<&ObjLine>, out: &mut [u16; WIDTH]) {
        self.apply_effects(stack, objs, |_, index| self.pal[index as usize], out);
    }

    #[cfg(all(target_arch = "arm", feature = "rgb565-output"))]
    fn apply_palette_effects(&self, stack: &Stack, objs: Option<&ObjLine>, out: &mut [u16; WIDTH]) {
        const _: () = assert!(TAG_FIRST == 1 && TAG_SEMI == 2 && TAG_SECOND == 4 && TAG_BEHIND == 8);
        let mode = self.bldcnt >> 6 & 3;
        if self.bldcnt & 0x3F00 != 0 {
            let blends = TAG_SEMI | if mode == 1 { TAG_FIRST } else { 0 };
            let factors = [self.bldalpha, self.bldalpha >> 8].map(|v| (v & 0x1F).min(16) as u32);
            crate::simd::blend_colors(&stack.0, objs.map(|objs| &objs.pixels), self.pal, SPREAD, blends, factors, out);
        }
        if mode >= 2 {
            let evy = self.bldy.min(16) as u32;
            let fade_to = if mode == 2 { spread(!0) * evy } else { ROUND_UP };
            crate::simd::fade_colors(&stack.0, SPREAD, 16 - evy, fade_to, out);
        }
    }

    /// 手前の層の色が入った `out` に、2 番目の層とのαブレンドと、明暗の効果を掛ける。
    /// `bg` は BG の画素の色
    #[inline(never)]
    fn apply_effects(
        &self,
        stack: &Stack,
        objs: Option<&ObjLine>,
        bg: impl Fn(usize, u8) -> u16,
        out: &mut [u16; WIDTH],
    ) {
        let pal = self.pal;
        let eva = (self.bldalpha & 0x1F).min(16) as u32;
        let evb = (self.bldalpha >> 8 & 0x1F).min(16) as u32;
        let evy = self.bldy.min(16) as u32;
        let mode = self.bldcnt >> 6 & 3;
        // 明暗は、画素ごとに変わらない色を足すブレンドになる。暗くするときの 15 は切り上げのため
        let fade_to = if mode == 2 { spread(!0) * evy } else { ROUND_UP };
        // 半透明 OBJ は、BLDCNT のモードによらずαブレンドになる
        let blends = splat(TAG_SEMI | if mode == 1 { TAG_FIRST } else { 0 });
        let fades = splat(if mode >= 2 { TAG_FIRST } else { 0 });
        const _: () = assert!(TAG_FIRST == 1 && TAG_SEMI == 2 && TAG_SECOND == 4 && TAG_BEHIND == 8);

        let (top, second) = (stack.0.top.screen(), stack.0.second.screen());
        for (i, out) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let tags = stack.0.tag.word(MARGIN + i * 4);
            let blended = tags & blends;
            // 効果の掛かる画素だけ、それぞれのバイトの bit0 を立てる
            let mut blended = (blended | blended >> 1) & tags >> 3 & splat(1);
            let mut faded = tags & fades & !blended;
            while blended != 0 {
                let at = blended.trailing_zeros() as usize / 8 & 3;
                blended &= blended - 1;
                let x = i * 4 + at;
                // 0 の画素は OBJ で、OBJ もなければバックドロップ
                let behind = match (second[x], objs) {
                    (0, Some(objs)) if top[x] != 0 && objs.pixels.index.screen()[x] != 0 => {
                        pal[256 + objs.pixels.index.screen()[x] as usize]
                    }
                    (0, _) => pal[0],
                    (index, _) => bg(x, index),
                };
                out[at] = pack(spread(out[at]) * eva + spread(behind) * evb);
            }
            while faded != 0 {
                let at = faded.trailing_zeros() as usize / 8 & 3;
                faded &= faded - 1;
                out[at] = pack(spread(out[at]) * (16 - evy) + fade_to);
            }
        }
    }

    /// BG `n` がテキスト BG のとき、`range` だけを塗る。
    #[inline(never)]
    fn text_bg<C: Canvas>(&self, n: usize, ly: usize, tag: u32, range: Range<usize>, canvas: &mut C) {
        let cnt = self.bgcnt[n];
        let bpp8 = cnt & 0x80 != 0;
        // BG のタイルは先頭の 64KB にある。1 行分 (4bit なら 4 バイト、8bit なら 8 バイト) を 1 語とする
        let (words, _) = self.vram[..0x1_0000].as_chunks::<4>();
        let tiles = &words[(cnt >> 2 & 3) as usize * 0x1000..];
        // 4bit のタイル 1024 枚がすべて 64KB に収まるなら、1 枚ごとの範囲の判定がいらない
        let whole: Option<&[[u8; 4]; 0x2000]> = if bpp8 { None } else { tiles.first_chunk() };
        let screen_base = (cnt >> 8 & 0x1F) as usize * 0x800;
        let wide = cnt & 0x4000 != 0;
        let py = (ly + self.bgvofs[n] as usize) & if cnt & 0x8000 != 0 { 511 } else { 255 };
        let map_base = screen_base + (py >> 8) * if wide { 0x1000 } else { 0x800 } + ((py & 255) >> 3) * 64;
        let tile_y = py & 7;

        let px = range.start + self.bghofs[n] as usize;
        let (mut at, mut column) = (MARGIN + range.start - (px & 7), px >> 3);
        // 画面の端からはみ出す分は余白に書けるので、切り落とすのは途中で区切られたときだけでよい
        let start = if range.start == 0 { 0 } else { MARGIN + range.start };
        let end = MARGIN + range.end;
        let clip_end = if range.end == WIDTH { LINE_LEN } else { end };
        while at < end {
            let map = map_base + if wide && column & 32 != 0 { 0x800 } else { 0 };
            let (map, _) = self.vram[map..][..64].as_chunks::<2>();
            let entries = &map[column & 31..];
            let inside = if at < start { 0 } else { entries.len().min((clip_end - at) / 8).min((end - at).div_ceil(8)) };
            if let (Some(tiles), 1..) = (whole, inside) {
                canvas.paint_tiles(at, &entries[..inside], tiles, tile_y, tag);
                at += inside * 8;
                column += inside;
                continue;
            }

            let entry = u16::from_le_bytes(entries[0]) as usize;
            let row = (entry & 0x3FF) * 8 + (tile_y ^ flip_y(entry));
            // はみ出す画素を透明にする。4bit で 1 画素
            let mut keep = !0u32;
            if at < start {
                keep <<= (start - at) * 4;
            }
            if at + 8 > clip_end {
                keep &= !0 >> ((at + 8 - clip_end) * 4);
            }
            let h_flip = entry & 0x400 != 0;
            if !bpp8 {
                if let Some(&row) = tiles.get(row) {
                    let keep = if h_flip { flip_nibbles(keep) } else { keep };
                    canvas.paint_tile(at, entry, u32::from_le_bytes(row) & keep, tag);
                }
            } else if let Some(&[l, r]) = tiles.get(row * 2..row * 2 + 2).and_then(|row| row.as_array()) {
                let (l, r) = (u32::from_le_bytes(l), u32::from_le_bytes(r));
                let (l, r) = if h_flip { (r.swap_bytes(), l.swap_bytes()) } else { (l, r) };
                let pixels = [l & widen_low(keep) * 0x11, r & widen_high(keep) * 0x11];
                if pixels != [0; 2] {
                    canvas.paint(at, pixels, pixels, [tag; 2]);
                }
            }
            at += 8;
            column += 1;
        }
    }

    /// 回転拡縮 BG とビットマップ BG の 1 ラインを、何も塗っていない `line` に描く。
    /// `back` は、何ライン前の行を使うか。
    fn affine_bg(&self, n: usize, back: usize, direct: &mut Direct, line: &mut [u8; WIDTH]) {
        let i = n - 2;
        let (pa, pc) = (self.bgpa[i] as i32, self.bgpc[i] as i32);
        let fx = self.bgx_int[i] - self.bgpb[i] as i32 * back as i32;
        let fy = self.bgy_int[i] - self.bgpd[i] as i32 * back as i32;
        if self.dispcnt & 7 < 3 {
            tile_affine_row(self.vram, self.bgcnt[n], [pa, pc], [fx, fy], line);
        } else {
            self.bitmap_row([pa, pc], [fx, fy], direct, line);
        }
    }

    /// ビットマップ BG (モード 3-5) も BG2 として回転拡縮できる。画面外にはみ出した部分は透明になる。
    fn bitmap_row(
        &self,
        [pa, pc]: [i32; 2],
        [mut fx, mut fy]: [i32; 2],
        direct: &mut Direct,
        line: &mut [u8; WIDTH],
    ) {
        let (w, h) = if self.dispcnt & 7 == 5 { (160, 128) } else { (WIDTH, HEIGHT) };
        let (xs, ys) = (
            steps_inside(fx, pa, (w as i32) << 8, WIDTH),
            steps_inside(fy, pc, (h as i32) << 8, WIDTH),
        );
        let (start, end) = (xs.start.max(ys.start), xs.end.min(ys.end));
        if start >= end {
            return;
        }
        fx += pa * start as i32;
        fy += pc * start as i32;
        let straight = pa == 0x100 && pc == 0;
        // モード 4/5 は DISPCNT bit4 でページフリップ
        let page = if self.dispcnt & 7 != 3 && self.dispcnt & 0x10 != 0 { 0xA000 } else { 0 };
        let vram = &self.vram[page..];
        let line = &mut line[start..end];
        let pos = |fx: i32, fy: i32| (fy >> 8) as usize * w + (fx >> 8) as usize;
        if self.dispcnt & 7 != 4 {
            line.fill(1);
            let direct = &mut direct[start..end];
            let color = |px: &[u8]| encode_color(u16::from_le_bytes([px[0], px[1]]) & 0x7FFF);
            if straight {
                // 等倍の行は、VRAM の並びのまま写せる
                let row = &vram[pos(fx, fy) * 2..][..direct.len() * 2];
                for (dst, px) in direct.iter_mut().zip(row.chunks_exact(2)) {
                    *dst = color(px);
                }
                return;
            }
            for dst in direct {
                *dst = color(&vram[pos(fx, fy) * 2..][..2]);
                fx += pa;
                fy += pc;
            }
        } else if straight {
            line.copy_from_slice(&vram[pos(fx, fy)..][..line.len()]);
        } else {
            for dst in line {
                *dst = vram[pos(fx, fy)];
                fx += pa;
                fy += pc;
            }
        }
    }

    fn render_objs(&self, ly: usize, line: &mut ObjLine, window: &mut Line) {
        let (groups, _) = self.oam.as_chunks::<8>();
        // OAM インデックス昇順に走査し、同一ピクセルは優先度値が小さい方
        // （同値なら先勝ち = 若いインデックス）を採用する
        for (groups, &objs) in groups.chunks_exact(32).zip(&self.objs) {
            let mut objs = objs;
            while objs != 0 {
                let [a0, a1, b0, b1, c0, c1, ..] = groups[objs.trailing_zeros() as usize & 31];
                objs &= objs - 1;
                let (attr0, attr1) = (u16::from_le_bytes([a0, a1]), u16::from_le_bytes([b0, b1]));
                let attr2 = u16::from_le_bytes([c0, c1]);
                let mode = attr0 >> 10 & 3;
                if mode == 2 && self.dispcnt & 0x8000 == 0 {
                    continue;
                }
                let shape = ObjShape::new(attr0, attr1);
                let (w, h) = (shape.w, shape.h);
                let bpp8 = attr0 & 0x2000 != 0;
                let prio = (attr2 >> 10 & 3) as u8;
                let pixels = ObjSource {
                    tile: (attr2 & 0x3FF) as usize,
                    stride: if self.dispcnt & 0x40 != 0 { (w as usize >> 3) << bpp8 as usize } else { 32 },
                    // ビットマップモードでは、OBJ のタイルの前半が BG の VRAM と重なり、表示されない
                    first_tile: if self.dispcnt & 7 >= 3 { 512 } else { 0 },
                    bpp8,
                    bank: if bpp8 { 0 } else { (attr2 >> 12 << 4) as u8 },
                    prio,
                    semi: mode == 1,
                    is_window: mode == 2,
                };
                let row = ly as i32 - shape.top;
                let drew_any = if attr0 & 0x100 != 0 || attr0 & 0x1000 != 0 && self.mosaic >> 8 != 0 {
                    self.draw_obj_matrix(&pixels, &shape, attr0, attr1, ly, line, window)
                } else {
                    let row = if attr1 & 0x2000 != 0 { h - 1 - row } else { row };
                    self.draw_obj_tiles(&pixels, &shape, row as usize, attr1 & 0x1000 != 0, line, window)
                };
                if drew_any && mode != 2 {
                    let cols = shape.cols();
                    let (first, last) = ((shape.left + cols.start) as u32 / 8, (shape.left + cols.end - 1) as u32 / 8);
                    line.blocks[prio as usize] |= (2 << last) - (1 << first);
                    line.has_semi |= mode == 1;
                }
            }
        }
    }

    /// 回転しない OBJ の `row` 行目を、8 画素ずつ描く。画素があれば `true`
    #[inline(always)]
    fn draw_obj_tiles(
        &self,
        pixels: &ObjSource,
        shape: &ObjShape,
        row: usize,
        h_flip: bool,
        line: &mut ObjLine,
        window: &mut Line,
    ) -> bool {
        let &ObjSource { bpp8, prio, is_window, .. } = pixels;
        let cols = shape.cols();
        // 画面の端からはみ出す分は余白に書く
        let (first, end) = (cols.start as usize >> 3, (cols.end as usize + 7) >> 3);
        let tile_row = pixels.tile + (row >> 3) * pixels.stride;
        let last = (shape.w as usize >> 3) - 1;
        let (bank, key) = (splat(pixels.bank), splat(obj_key(prio, pixels.semi)));
        let in_front_of = splat(obj_key(prio + 1, false));
        let mut at = (MARGIN as i32 + shape.left + first as i32 * 8) as usize;
        #[cfg(target_arch = "arm")]
        if !is_window && pixels.first_tile == 0 {
            let step = 32i32 << bpp8 as u32;
            let (column, step) = if h_flip { (last - first, -step) } else { (first, step) };
            let tiles = ObjTiles {
                offset: tile_row * 32 + (column * 32 + (row & 7) * 4 << bpp8 as usize),
                step,
                count: end - first,
                bpp8,
                bank: pixels.bank,
            };
            let vram = self.vram[0x1_0000..].first_chunk().unwrap();
            return paint_obj_tiles(&mut line.pixels, at, vram, &tiles, obj_key(prio + 1, false), obj_key(prio, pixels.semi));
        }
        let mut drew_any = false;
        for column in first..end {
            let x = at;
            at += 8;
            let tile = tile_row + ((if h_flip { last - column } else { column }) << bpp8 as usize);
            if tile < pixels.first_tile {
                continue;
            }
            let word = |off: usize| {
                let at = obj_vram(tile, off) & !3;
                u32::from_le_bytes(self.vram[at..at + 4].try_into().unwrap())
            };
            let (l, r);
            if bpp8 {
                (l, r) = (word((row & 7) * 8), word((row & 7) * 8 + 4));
            } else {
                let pixels = word((row & 7) * 4);
                if pixels == 0 {
                    continue;
                }
                (l, r) = (widen_low(pixels), widen_high(pixels));
            }
            let (l, r) = if h_flip { (r.swap_bytes(), l.swap_bytes()) } else { (l, r) };
            drew_any = true;
            for (at, pixels) in [(x, l), (x + 4, r)] {
                if is_window {
                    window.set_where(at, pixels, splat(1));
                    continue;
                }
                let old = line.pixels.key.word(at);
                let pixels = keep_at_least(old, in_front_of, pixels);
                let [index, key] = select(pixels, [pixels | bank, key], [line.pixels.index.word(at), old]);
                line.pixels.index.set_word(at, index);
                line.pixels.key.set_word(at, key);
            }
        }
        drew_any
    }

    /// 回転拡縮する OBJ の 1 行を描く。画素があれば `true`。
    /// 回転しない OBJ のモザイクも、等倍か反転の行列としてここで描く。
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn draw_obj_matrix(
        &self,
        pixels: &ObjSource,
        shape: &ObjShape,
        attr0: u16,
        attr1: u16,
        ly: usize,
        line: &mut ObjLine,
        window: &mut Line,
    ) -> bool {
        let &ObjShape { left, top, w, h, bw, bh } = shape;
        let &ObjSource { bpp8, prio, .. } = pixels;
        let cols = shape.cols();
        let mut row = ly as i32 - top;
        let mosaic = attr0 & 0x1000 != 0 && self.mosaic >> 8 != 0;
        if mosaic {
            // ブロックの左上の画素を使う。OBJ の外に出るときは OBJ の端に寄せる
            row = (row - ly as i32 % ((self.mosaic >> 12) as i32 + 1)).max(0);
        }
        // 開始座標のみ乗算で算出し、水平方向は PA/PC 加算のみで進める
        let (mut fx, mut fy, pa, pc);
        if attr0 & 0x100 != 0 {
            let matrix = (attr1 >> 9 & 0x1F) as usize * 32;
            let param = |i: usize| i16::from_le_bytes([self.oam[matrix + i * 8 + 6], self.oam[matrix + i * 8 + 7]]) as i32;
            let (pb, pd) = (param(1), param(3));
            (pa, pc) = (param(0), param(2));
            let (x, y) = (cols.start - bw / 2, row - bh / 2);
            fx = pa * x + pb * y + ((w / 2) << 8);
            fy = pc * x + pd * y + ((h / 2) << 8);
        } else {
            let h_flip = attr1 & 0x1000 != 0;
            (pa, pc) = (if h_flip { -0x100 } else { 0x100 }, 0);
            fx = (if h_flip { w - 1 - cols.start } else { cols.start }) << 8;
            fy = (if attr1 & 0x2000 != 0 { h - 1 - row } else { row }) << 8;
        }

        let mosaic_w = if mosaic { (self.mosaic >> 8 & 0xF) as usize + 1 } else { 1 };
        let start = (left + cols.start) as usize;
        let (mut tx, mut ty) = (0, 0);
        let mut drew_any = false;
        for sx in start..(left + cols.end) as usize {
            if mosaic_w == 1 || sx == start || sx % mosaic_w == 0 {
                (tx, ty) = (fx >> 8, fy >> 8);
            }
            fx += pa;
            fy += pc;
            if tx as u32 >= w as u32 || ty as u32 >= h as u32 {
                continue;
            }
            let at = MARGIN + sx;
            if !pixels.is_window && line.pixels.key.0[at] < obj_key(prio + 1, false) {
                continue;
            }
            let (tx, ty) = (tx as usize, ty as usize);
            let tile = pixels.tile + (ty >> 3) * pixels.stride + (tx >> 3 << bpp8 as usize);
            if tile < pixels.first_tile {
                continue;
            }
            let index = if bpp8 {
                self.vram[obj_vram(tile, (ty & 7) * 8 + (tx & 7))]
            } else {
                self.vram[obj_vram(tile, (ty & 7) * 4 + ((tx & 7) >> 1))] >> ((tx & 1) * 4) & 0xF
            };
            if index == 0 {
                continue;
            }
            if pixels.is_window {
                window.0[at] = 1;
                continue;
            }
            line.pixels.index.0[at] = index | pixels.bank;
            line.pixels.key.0[at] = obj_key(prio, pixels.semi);
            drew_any = true;
        }
        drew_any
    }
}

/// 画面の画素の色を `pal` から引く。
#[cfg(not(target_arch = "arm"))]
fn lookup_colors(line: &Line, pal: &[u16; 512], out: &mut [u16; WIDTH]) {
    for (out, &index) in out.iter_mut().zip(line.screen()) {
        *out = pal[index as usize];
    }
}

/// `blocks` の立つ 8 画素ごとの区画で、`line` が 0 で OBJ の番号が 0 でない画素に、OBJ の色を置く。
#[cfg(not(target_arch = "arm"))]
fn lookup_obj_colors(line: &Line, objs: &ObjPixels, blocks: u32, pal: &[u16; 512], out: &mut [u16; WIDTH]) {
    for (x, out) in out.iter_mut().enumerate() {
        let index = objs.index.screen()[x];
        if blocks & 1 << (x / 8) != 0 && line.screen()[x] == 0 && index != 0 {
            *out = pal[256 + index as usize];
        }
    }
}

/// OBJ の画素の読み出し方と、重ね方
struct ObjSource {
    tile: usize,
    /// 縦に 1 つ隣のタイルまでの番号の差
    stride: usize,
    /// これより小さい番号のタイルは表示されない
    first_tile: usize,
    bpp8: bool,
    bank: u8,
    prio: u8,
    semi: bool,
    is_window: bool,
}

/// OBJ が画面に占める範囲
struct ObjShape {
    left: i32,
    top: i32,
    w: i32,
    h: i32,
    /// 描く範囲の大きさ。倍角の回転 OBJ では `w`、`h` の 2 倍
    bw: i32,
    bh: i32,
}

impl ObjShape {
    #[inline(always)]
    fn new(attr0: u16, attr1: u16) -> Self {
        let (w, h) = OBJ_SIZES[(attr0 >> 14) as usize][(attr1 >> 14) as usize];
        let (w, h) = (w as i32, h as i32);
        let (bw, bh) = if attr0 & 0x300 == 0x300 { (w * 2, h * 2) } else { (w, h) };
        let top = (attr0 & 0xFF) as i32;
        let top = if top + bh > 256 { top - 256 } else { top };
        // X 座標は 9bit の符号つき
        let left = ((attr1 << 7) as i16 >> 7) as i32;
        Self { left, top, w, h, bw, bh }
    }

    /// 画面に入る列
    #[inline(always)]
    fn cols(&self) -> Range<i32> {
        (-self.left).max(0)..self.bw.min(WIDTH as i32 - self.left)
    }
}

/// 各ラインにかかる OBJ を、OAM の番号のビットマスクで求める。表示しないものは除く。
pub(crate) fn index_objs(oam: &[u8; OAM_SIZE], lines: &mut [[u32; 4]; HEIGHT]) {
    *lines = [[0; 4]; HEIGHT];
    for (i, &[a0, a1, b0, b1, ..]) in oam.as_chunks::<8>().0.iter().enumerate() {
        let attr0 = u16::from_le_bytes([a0, a1]);
        // 非表示 (!affine && bit9) か、モードと形の禁止値
        if attr0 & 0x0300 == 0x0200 || attr0 & 0x0C00 == 0x0C00 || attr0 & 0xC000 == 0xC000 {
            continue;
        }
        let shape = ObjShape::new(attr0, u16::from_le_bytes([b0, b1]));
        if shape.cols().is_empty() {
            continue;
        }
        let end = (shape.top + shape.bh).clamp(0, HEIGHT as i32) as usize;
        for line in lines.get_mut(shape.top.max(0) as usize..end).unwrap_or_default() {
            line[i / 32] |= 1 << (i % 32);
        }
    }
}

/// `bit` の立つ区間を、隣り合うものはつないで順に渡す。
#[inline(always)]
fn for_each_range(spans: &[Span], bit: u8, mut f: impl FnMut(Range<usize>)) {
    let mut i = 0;
    while i < spans.len() {
        let start = spans[i].start as usize;
        let mut end = start;
        while i < spans.len() && spans[i].ctl & bit != 0 {
            end = spans[i].end as usize;
            i += 1;
        }
        if start < end {
            f(start..end);
        }
        i += 1;
    }
}

/// 8 画素の並びを左右反転する。
#[inline(always)]
const fn flip_nibbles(row: u32) -> u32 {
    ((row & 0x0F0F_0F0F) << 4 | row >> 4 & 0x0F0F_0F0F).swap_bytes()
}

// 出力形式の 3 色を離して置き、1 回の乗算で係数 (0-16) を掛けられるようにする。
// RGB565 の緑の最下位は最上位の写しなので、落として 5bit で計算し、最後に作り直す

#[cfg(not(feature = "rgb565-output"))]
const SPREAD: u32 = 0x03E0_7C1F;
#[cfg(feature = "rgb565-output")]
const SPREAD: u32 = 0x07C0_F81F;

/// 離して置いた 3 色の、それぞれの最下位
const SPREAD_LOW: u32 = SPREAD & !(SPREAD << 1);

/// 16 で割った値を切り上げるために足す 15
const ROUND_UP: u32 = SPREAD_LOW * 15;

#[inline(always)]
const fn spread(color: u16) -> u32 {
    (color as u32 | (color as u32) << 16) & SPREAD
}

/// [`spread`] した色に係数を掛けて足した値を 16 で割り、31 で頭打ちにして出力形式へ戻す
#[inline(always)]
const fn pack(sum: u32) -> u16 {
    let v = sum >> 4 & (SPREAD | SPREAD << 1);
    let over = v & SPREAD_LOW << 5;
    let v = (v | (over - (over >> 5))) & SPREAD;
    let v = v | v >> 16;
    #[cfg(feature = "rgb565-output")]
    let v = v | v >> 5 & 0x20;
    v as u16
}

/// 回転拡縮 BG を 1 行描く。
fn tile_affine_row(
    vram: &[u8; VRAM_SIZE],
    cnt: u16,
    [pa, pc]: [i32; 2],
    [mut fx, mut fy]: [i32; 2],
    line: &mut [u8],
) {
    let size_shift = 7 + (cnt >> 14) as u32;
    // 1 枚は 16KB 以下で、BG の VRAM の先頭 64KB から始まるので、どちらも VRAM に収まる
    let window = |base: usize| -> &[u8; 0x4000] { vram[base..][..0x4000].try_into().unwrap() };
    let tile_map = window((cnt >> 8 & 0x1F) as usize * 0x800);
    let char_mem = window((cnt >> 2 & 3) as usize * 0x4000);

    // はみ出した所を透明にする BG は、画面に入る範囲を先に求め、画素ごとの判定をなくす
    let mut line = line;
    if cnt & 0x2000 == 0 {
        let limit = 0x100 << size_shift;
        let (xs, ys) = (steps_inside(fx, pa, limit, WIDTH), steps_inside(fy, pc, limit, WIDTH));
        let (start, end) = (xs.start.max(ys.start), xs.end.min(ys.end));
        if start >= end {
            return;
        }
        line = &mut line[start..end];
        fx += pa * start as i32;
        fy += pc * start as i32;
    }

    let row = match size_shift {
        7 => affine_row::<4>,
        8 => affine_row::<5>,
        9 => affine_row::<6>,
        _ => affine_row::<7>,
    };
    row(tile_map, char_mem, [fx, fy], [pa, pc], line);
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

/// OBJ のタイルデータの位置。最後のタイルからはみ出す 256 色の OBJ は、OBJ 用 32KB の先頭へ回り込む
#[inline(always)]
fn obj_vram(tile: usize, off: usize) -> usize {
    0x1_0000 + (tile * 32 + off & 0x7FFF)
}

/// 幅と高さ。最後の形は禁止値で、表示されない
const OBJ_SIZES: [[(u8, u8); 4]; 4] = [
    [(8, 8), (16, 16), (32, 32), (64, 64)], // 正方形
    [(16, 8), (32, 8), (32, 16), (64, 32)], // 横長
    [(8, 16), (8, 32), (16, 32), (32, 64)], // 縦長
    [(0, 0); 4],
];
