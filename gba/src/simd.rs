//! 32bit の整数レジスタに並べた 4 画素 (1 画素 1 バイト) をまとめて選ぶ。
//!
//! Cortex-M7 (DSP 拡張) では、バイトごとの加減算の桁上がりを GE フラグに受け、`SEL` で選ぶ。
//! ほかの環境では同じ結果を整数演算で求める。

/// 各バイトを `b` で埋める
pub const fn splat(b: u8) -> u32 {
    b as u32 * 0x0101_0101
}

/// 1 画素 1 バイトの行。画面の左端は [`MARGIN`] 番目
#[repr(align(8))]
pub struct Line(pub [u8; LINE_LEN]);

/// 行の左右の余白。画面の端にかかるタイルも、8 画素まとめて書けるようにする
pub const MARGIN: usize = 8;
pub const LINE_LEN: usize = MARGIN + 256;

impl Line {
    pub const fn new() -> Self {
        Self([0; LINE_LEN])
    }

    /// 1 ラインに何度も使うので、汎用の `memset` より速いものを用意する
    #[inline(always)]
    pub fn fill(&mut self, value: u8) {
        #[cfg(target_arch = "arm")]
        // SAFETY: 8 バイトずつ、ちょうど `LINE_LEN` バイトを書く
        unsafe {
            core::arch::asm!(
                ".rept {n}", "strd {v}, {v}, [{p}], #8", ".endr",
                n = const LINE_LEN / 8, v = in(reg) splat(value), p = inout(reg) self.0.as_mut_ptr() => _,
                options(nostack),
            );
        }
        #[cfg(not(target_arch = "arm"))]
        self.0.fill(value);
    }
}

/// `mask` のバイトが 0 でない所は `new`、0 の所は `old` を選ぶ。
#[inline(always)]
pub fn select<const N: usize>(mask: u32, new: [u32; N], old: [u32; N]) -> [u32; N] {
    #[cfg(target_arch = "arm")]
    {
        let mut out = old;
        // SAFETY: レジスタの計算だけで、メモリもスタックも触らない
        unsafe {
            match N {
                1 => core::arch::asm!(
                    "usub8 {t}, {m}, {low}", "sel {a}, {a1}, {a}",
                    t = out(reg) _, m = in(reg) mask, low = in(reg) splat(1),
                    a = inout(reg) out[0], a1 = in(reg) new[0],
                    options(pure, nomem, nostack),
                ),
                2 => core::arch::asm!(
                    "usub8 {t}, {m}, {low}", "sel {a}, {a1}, {a}", "sel {b}, {b1}, {b}",
                    t = out(reg) _, m = in(reg) mask, low = in(reg) splat(1),
                    a = inout(reg) out[0], a1 = in(reg) new[0],
                    b = inout(reg) out[1], b1 = in(reg) new[1],
                    options(pure, nomem, nostack),
                ),
                _ => unreachable!(),
            }
        }
        out
    }
    #[cfg(not(target_arch = "arm"))]
    {
        let high = ((mask & splat(0x7F)) + splat(0x7F) | mask) & splat(0x80);
        let mask = (high >> 7) * 0xFF;
        core::array::from_fn(|i| new[i] & mask | old[i] & !mask)
    }
}

/// 手前から 2 層分の行。`tag` は画素に添える値
#[repr(C)]
pub struct Layers {
    pub top: Line,
    pub second: Line,
    pub tag: Line,
}

/// 1 ラインの OBJ の画素
#[repr(C)]
pub struct ObjPixels {
    /// パレットの番号。画素がない所は 0
    pub index: Line,
    /// 小さいほど手前
    pub key: Line,
}

/// `at` 番目からの 4 画素のうち、`mask` のバイトが 0 でない所の手前に `index` を重ねる。
/// 手前だった画素は 2 番目へ移り、その `tag` の bit2 は bit3 へ移る。
/// 位置は 256 で回り込む。
#[inline(always)]
pub fn push_layer(layers: &mut Layers, at: usize, mask: u32, index: u32, tag: u32) {
    let at = at & 0xFF;
    #[cfg(target_arch = "arm")]
    // レジスタが足りなくなる所なので、読み書きの順番まで決める
    // SAFETY: `at` は 255 以下なので、どの行も `LINE_LEN` に収まる。`ldr` と `str` は 4 の倍数でない番地も扱える
    unsafe {
        core::arch::asm!(
            "ldr {t}, [{p}, #{tag_at}]", "ldr {a}, [{p}]",
            "and {n}, {t}, {low}, lsl #2", "ldr {b}, [{p}, #{second_at}]",
            "orr {n}, {tag}, {n}, lsl #1",
            "usub8 {x}, {mask}, {low}",
            "sel {b}, {a}, {b}", "sel {t}, {n}, {t}", "sel {a}, {index}, {a}",
            "str {b}, [{p}, #{second_at}]", "str {t}, [{p}, #{tag_at}]", "str {a}, [{p}]",
            p = in(reg) core::ptr::from_mut(layers).cast::<u8>().add(at),
            mask = in(reg) mask, index = in(reg) index, tag = in(reg) tag,
            low = in(reg) splat(1),
            a = out(reg) _, b = out(reg) _, t = out(reg) _, n = out(reg) _, x = out(reg) _,
            second_at = const core::mem::offset_of!(Layers, second),
            tag_at = const core::mem::offset_of!(Layers, tag),
            options(nostack),
        );
    }
    #[cfg(not(target_arch = "arm"))]
    {
        let lines = [&mut layers.top, &mut layers.second, &mut layers.tag].map(|line| {
            let word: &mut [u8; 4] = (&mut line.0[at..][..4]).try_into().unwrap();
            word
        });
        let [top, second, old_tag] = [0, 1, 2].map(|i| u32::from_le_bytes(*lines[i]));
        let new = [index, top, tag | (old_tag & splat(4)) << 1];
        for (line, v) in lines.into_iter().zip(select(mask, new, [top, second, old_tag])) {
            *line = v.to_le_bytes();
        }
    }
}

/// `value` のバイトが `least` 以上の所だけ `a` を残し、ほかは 0 にする。どちらも 0x7F 以下に限る。
#[inline(always)]
pub fn keep_at_least(value: u32, least: u32, a: u32) -> u32 {
    #[cfg(target_arch = "arm")]
    {
        let out;
        // SAFETY: レジスタの計算だけで、メモリもスタックも触らない
        unsafe {
            core::arch::asm!(
                "usub8 {t}, {v}, {l}", "sel {o}, {a}, {z}",
                t = out(reg) _, v = in(reg) value, l = in(reg) least,
                o = lateout(reg) out, a = in(reg) a, z = in(reg) 0u32,
                options(pure, nomem, nostack),
            );
        }
        out
    }
    #[cfg(not(target_arch = "arm"))]
    {
        a & (((value | splat(0x80)) - least & splat(0x80)) >> 7) * 0xFF
    }
}

/// 8 つ並んだ 4bit 値の下位 4 つを、1 バイトずつに広げる。
#[inline(always)]
pub const fn widen_low(nibbles: u32) -> u32 {
    let v = (nibbles & 0xFFFF | nibbles << 8 & 0xFFFF_0000) & 0x00FF_00FF;
    (v | v << 4) & 0x0F0F_0F0F
}

/// 8 つ並んだ 4bit 値の上位 4 つを、1 バイトずつに広げる。
#[inline(always)]
pub const fn widen_high(nibbles: u32) -> u32 {
    let v = (nibbles >> 16 | nibbles >> 8 & 0xFFFF_0000) & 0x00FF_00FF;
    (v | v << 4) & 0x0F0F_0F0F
}

#[cfg(target_arch = "arm")]
core::arch::global_asm!(include_str!("render.s"), options(raw));

#[cfg(target_arch = "arm")]
type PaintTiles =
    unsafe extern "C" fn(*const [u8; 2], *const [u8; 2], *mut u8, *const [u8; 4], *const [u8; 4], u32, u32);

#[cfg(target_arch = "arm")]
unsafe extern "C" {
    fn gba_render_tiles_top(
        entries: *const [u8; 2], end: *const [u8; 2], line: *mut u8,
        rows: *const [u8; 4], flipped: *const [u8; 4], ones: u32, tag: u32,
    );
    fn gba_render_tiles_layers(
        entries: *const [u8; 2], end: *const [u8; 2], line: *mut u8,
        rows: *const [u8; 4], flipped: *const [u8; 4], ones: u32, tag: u32,
    );
    fn gba_render_obj_4bpp(
        tiles: *const u8, offset: u32, step: i32, count: u32, line: *mut u8, in_front_of: u32, bank: u32, key: u32,
    ) -> u32;
    fn gba_render_obj_8bpp(
        tiles: *const u8, offset: u32, step: i32, count: u32, line: *mut u8, in_front_of: u32, bank: u32, key: u32,
    ) -> u32;
    fn gba_render_colors(index: *const u8, out: *mut u16, pal: *const u16, end: *const u8);
    fn gba_render_hide_under_objs(line: *mut u8, objs: *const u8, blocks: u32, key: u32);
    fn gba_render_obj_colors(line: *const u8, objs: *const u8, blocks: u32, pal: *const u16, out: *mut u16);
    fn gba_render_affine(
        map: *const u8, chars: *const u8, line: *mut u8, end: *const u8, pos: u32, step: u32,
        tile_mask: u32, tile_scale: u32, dot_mask: u32, dot_scale: u32,
    );
    fn gba_render_overlay(line: *mut u8, layer: *const u8, end: *const u8, ones: u32);
    #[cfg(feature = "rgb565-output")]
    fn gba_render_blend(
        top: *const u8, out: *mut u16, pal: *const u16, obj_delta: isize,
        blends: u32, spread: u32, eva: u32, evb: u32, end: *const u8,
    );
    #[cfg(feature = "rgb565-output")]
    fn gba_render_fade(top: *const u8, out: *mut u16, end: *const u8, add: u32, mul: u32, spread: u32);
}

/// OBJ の 1 行で、同じ間隔で並ぶタイル
#[cfg(target_arch = "arm")]
pub struct ObjTiles {
    /// 初めに描くタイルの行の、OBJ 用 VRAM の中の位置。4 の倍数
    pub offset: usize,
    /// 次に描くタイルまでの差。負なら左右反転する
    pub step: i32,
    pub count: usize,
    pub bpp8: bool,
    pub bank: u8,
}

/// OBJ のタイルを `at` 番目から並べる。`key` が `in_front_of` 以上の画素にだけ重ねる。透明でない画素があれば `true`
#[cfg(target_arch = "arm")]
#[inline(always)]
pub fn paint_obj_tiles(
    line: &mut ObjPixels, at: usize, vram: &[u8; 0x8000], tiles: &ObjTiles, in_front_of: u8, key: u8,
) -> bool {
    let &ObjTiles { offset, step, count, bpp8, bank } = tiles;
    const { assert!(core::mem::offset_of!(ObjPixels, key) == 264) };
    assert!(count != 0 && at + count * 8 <= LINE_LEN && offset % if bpp8 { 8 } else { 4 } == 0 && step % 32 == 0);
    let line: *mut ObjPixels = line;
    let paint = if bpp8 { gba_render_obj_8bpp } else { gba_render_obj_4bpp };
    // SAFETY: 書く範囲は上で確かめた。読む位置は 32KB で回り込み、1 回に読む大きさの倍数なので、端をまたがない
    unsafe {
        let line = line.cast::<u8>().add(at);
        let offset = (offset & 0x7FFF) as u32;
        paint(vram.as_ptr(), offset, step, count as u32, line, splat(in_front_of), splat(bank), splat(key)) != 0
    }
}

/// `layer` の画面の中の、0 でない画素を `line` に重ねる。
#[cfg(target_arch = "arm")]
pub fn overlay(line: &mut Line, layer: &Line) {
    // SAFETY: 1 回に 16 画素を進め、240 画素でちょうど終わる。行は 8 の倍数の番地にある
    unsafe {
        let line = line.0.as_mut_ptr().add(MARGIN);
        gba_render_overlay(line, layer.0.as_ptr().add(MARGIN), line.add(240), splat(1));
    }
}

/// 画面の画素の色を `pal` から引く。
#[cfg(target_arch = "arm")]
pub fn lookup_colors(line: &Line, pal: &[u16; 512], out: &mut [u16; 240]) {
    const { assert!(MARGIN + 240 <= LINE_LEN) };
    let screen = line.0[MARGIN..][..240].as_ptr_range();
    // SAFETY: 1 回に 16 画素を進め、240 画素でちょうど終わる。番号は 1 バイトなので `pal` に収まる
    unsafe { gba_render_colors(screen.start, out.as_mut_ptr(), pal.as_ptr(), screen.end) }
}

/// 画面の外の区画を除く
#[cfg(target_arch = "arm")]
const ON_SCREEN: u32 = (1 << 240 / 8) - 1;

/// `blocks` の立つ 8 画素ごとの区画で、OBJ の優先度が bit0 を除いて `key` と同じ画素を 0 にする。
#[cfg(target_arch = "arm")]
pub fn hide_under_objs(line: &mut Line, objs: &ObjPixels, blocks: u32, key: u8) {
    let blocks = blocks & ON_SCREEN;
    if blocks == 0 {
        return;
    }
    let objs: *const ObjPixels = objs;
    // SAFETY: 区画は 30 個までなので、どちらの行も画面の中に収まる
    unsafe {
        gba_render_hide_under_objs(line.0.as_mut_ptr().add(MARGIN), objs.cast::<u8>().add(MARGIN), blocks, splat(key));
    }
}

/// `blocks` の立つ 8 画素ごとの区画で、`line` が 0 で OBJ の番号が 0 でない画素に、OBJ の色を置く。
#[cfg(target_arch = "arm")]
pub fn lookup_obj_colors(line: &Line, objs: &ObjPixels, blocks: u32, pal: &[u16; 512], out: &mut [u16; 240]) {
    let blocks = blocks & ON_SCREEN;
    if blocks == 0 {
        return;
    }
    // SAFETY: 区画は 30 個までなので、どの行も画面の中に収まる。番号は 1 バイトなので `pal` の後半に収まる
    unsafe {
        let (line, index) = (line.0.as_ptr().add(MARGIN), objs.index.0.as_ptr().add(MARGIN));
        gba_render_obj_colors(line, index, blocks, pal.as_ptr().add(256), out.as_mut_ptr());
    }
}

/// 4bit のタイルを `at` 番目から並べ、透明でない画素を `line` に書く。`tile_y` はタイルの中の行
#[cfg(target_arch = "arm")]
pub fn paint_tiles_top(line: &mut Line, at: usize, entries: &[[u8; 2]], tiles: &[[u8; 4]; 0x2000], tile_y: usize) {
    let line: *mut Line = line;
    paint_tiles(gba_render_tiles_top, line.cast(), at, entries, tiles, tile_y, 0);
}

/// 4bit のタイルを `at` 番目から並べ、透明でない画素を [`push_layer`] のように重ねる。
#[cfg(target_arch = "arm")]
pub fn paint_tiles_layers(
    layers: &mut Layers, at: usize, entries: &[[u8; 2]], tiles: &[[u8; 4]; 0x2000], tile_y: usize, tag: u32,
) {
    const _: () = {
        assert!(core::mem::offset_of!(Layers, second) == 264 && core::mem::offset_of!(Layers, tag) == 528);
    };
    let layers: *mut Layers = layers;
    paint_tiles(gba_render_tiles_layers, layers.cast(), at, entries, tiles, tile_y, tag);
}

#[cfg(target_arch = "arm")]
#[inline(always)]
fn paint_tiles(
    paint: PaintTiles, line: *mut u8, at: usize, entries: &[[u8; 2]], tiles: &[[u8; 4]; 0x2000], tile_y: usize, tag: u32,
) {
    assert!(!entries.is_empty() && at + entries.len() * 8 <= LINE_LEN && tile_y < 8);
    let entries = entries.as_ptr_range();
    // SAFETY: 書く範囲は上で確かめた。タイルの番号は 10 ビットなので、どの行も `tiles` に収まる
    unsafe {
        let (rows, flipped) = (tiles.as_ptr().add(tile_y), tiles.as_ptr().add(tile_y ^ 7));
        paint(entries.start, entries.end, line.add(at), rows, flipped, splat(1), tag);
    }
}

/// `tag` から、`blends` のどれかが立ち、奥も第 2 対象の画素を探し、`out` に奥の色を混ぜる。
/// `pal` は番号から引く色。`[eva, evb]` は手前と奥の係数で、16 以下
#[cfg(all(target_arch = "arm", feature = "rgb565-output"))]
pub fn blend_colors(
    layers: &Layers, objs: Option<&ObjPixels>, pal: &[u16; 512], spread: u32, blends: u8, [eva, evb]: [u32; 2],
    out: &mut [u16; 240],
) {
    let layers: *const Layers = layers;
    // SAFETY: 1 回に 8 画素を進め、240 画素でちょうど終わる。OBJ の行は `obj_delta` を足して読む。
    // どの行も 8 の倍数の番地にあり、番号は 1 バイトなので `pal` に収まる
    unsafe {
        let top = layers.cast::<u8>().add(MARGIN);
        let obj_delta = objs.map_or(0, |objs| objs.index.0.as_ptr() as isize - layers as isize);
        let blends = splat(blends);
        gba_render_blend(top, out.as_mut_ptr(), pal.as_ptr(), obj_delta, blends, spread, eva, evb, top.add(240));
    }
}

/// `tag` が第 1 対象の画素に `mul` を掛け、`add` を足す。奥が第 2 対象の半透明 OBJ は除く。
#[cfg(all(target_arch = "arm", feature = "rgb565-output"))]
pub fn fade_colors(layers: &Layers, spread: u32, mul: u32, add: u32, out: &mut [u16; 240]) {
    let layers: *const Layers = layers;
    // SAFETY: 1 回に 8 画素を進め、240 画素でちょうど終わる。行は 8 の倍数の番地にある
    unsafe {
        let top = layers.cast::<u8>().add(MARGIN);
        gba_render_fade(top, out.as_mut_ptr(), top.add(240), add, mul, spread);
    }
}

/// 1 辺が `1 << TILES` タイルの回転拡縮 BG を 1 行描く。位置は 1/256 画素単位で、端は回り込む。
pub fn affine_row<const TILES: u32>(
    tile_map: &[u8; 0x4000],
    char_mem: &[u8; 0x4000],
    [mut fx, mut fy]: [i32; 2],
    [pa, pc]: [i32; 2],
    line: &mut [u8],
) {
    const { assert!(TILES <= 7) };
    #[cfg(target_arch = "arm")]
    let line = {
        let (groups, rest) = line.as_chunks_mut::<4>();
        if !groups.is_empty() {
            affine_groups::<TILES>(tile_map, char_mem, [fx, fy], [pa, pc], groups);
            fx += pa * groups.len() as i32 * 4;
            fy += pc * groups.len() as i32 * 4;
        }
        rest
    };
    let mask = (1usize << TILES) - 1;
    for dst in line {
        let tile = tile_map[((fy >> 11) as usize & mask) << TILES | (fx >> 11) as usize & mask] as usize;
        *dst = char_mem[tile << 6 | ((fy >> 8) as usize & 7) << 3 | (fx >> 8) as usize & 7];
        fx += pa;
        fy += pc;
    }
}

/// 空でない `groups` を左から順に埋める。
#[cfg(target_arch = "arm")]
#[inline(always)]
fn affine_groups<const TILES: u32>(
    tile_map: &[u8; 0x4000],
    char_mem: &[u8; 0x4000],
    [fx, fy]: [i32; 2],
    [pa, pc]: [i32; 2],
    groups: &mut [[u8; 4]],
) {
    let groups = groups.as_mut_ptr_range();
    let line = groups.start.cast::<u8>()..groups.end.cast::<u8>();
    if TILES <= 5 {
        // 1 周が 16 ビットに収まるので、縦と横を 1 語に並べ、半語ごとの加算で一度に進める
        let pair = |y: i32, x: i32| (y as u32) << 16 | x as u32 & 0xFFFF;
        let (pos, step) = (pair(fy, fx), pair(pc, pa));
        let (tile_mask, tile_scale) = (pair((1 << TILES) - 1, (1 << TILES) - 1), pair(1 << TILES, 1));
        // SAFETY: マスクした位置は、`tile_map` では 2 * `TILES` ビット、`char_mem` では 8 + 6 ビットに収まる。
        // 1 回に 4 画素を進め、`groups` の終わりでちょうど止まる
        unsafe {
            let (map, chars) = (tile_map.as_ptr(), char_mem.as_ptr());
            gba_render_affine(
                map, chars, line.start, line.end, pos, step, tile_mask, tile_scale, pair(7, 7), pair(8, 1),
            );
        }
        return;
    }
    // コンパイラに任せると、展開したときにレジスタがあふれて遅くなる
    // SAFETY: 上と同じく、どの位置も 0x4000 に収まり、`groups` の終わりでちょうど止まる
    unsafe {
        core::arch::asm!(
            "2:",
            ".rept 4",
            "ubfx {a}, {fy}, #11, #{bits}", "ubfx {b}, {fx}, #11, #{bits}",
            "add {a}, {b}, {a}, lsl #{bits}", "ldrb {a}, [{map}, {a}]",
            "ubfx {b}, {fy}, #8, #3", "add {a}, {b}, {a}, lsl #3",
            "ubfx {b}, {fx}, #8, #3", "add {a}, {b}, {a}, lsl #3",
            "add {fx}, {fx}, {pa}", "ldrb {a}, [{chars}, {a}]",
            "add {fy}, {fy}, {pc}", "strb {a}, [{dst}], #1",
            ".endr",
            "cmp {dst}, {end}", "bne 2b",
            bits = const TILES, fx = inout(reg) fx => _, fy = inout(reg) fy => _, pa = in(reg) pa, pc = in(reg) pc,
            map = in(reg) tile_map.as_ptr(), chars = in(reg) char_mem.as_ptr(),
            dst = inout(reg) line.start => _, end = in(reg) line.end,
            a = out(reg) _, b = out(reg) _,
            options(nostack),
        );
    }
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use super::*;

    #[test]
    fn matches_bytewise_definition() {
        let mut seed = 1u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed ^ seed >> 15
        };
        for _ in 0..10_000 {
            // 0 のバイトがよく出るようにする
            let (mask, a, b) = (next() & splat(1) * (next() >> 24 & 0x81), next(), next());
            let (m, x, y) = (mask.to_le_bytes(), a.to_le_bytes(), b.to_le_bytes());
            let want = core::array::from_fn(|i| if m[i] != 0 { x[i] } else { y[i] });
            assert_eq!(select(mask, [a], [b]), [u32::from_le_bytes(want)]);
            let [swapped] = select(mask, [b], [a]);
            assert_eq!(select(mask, [a, b, a], [b, a, b]), [u32::from_le_bytes(want), swapped, u32::from_le_bytes(want)]);

            let (value, least) = (next() & splat(0x7F), splat((next() & 0x7F) as u8));
            let v = value.to_le_bytes();
            let want = core::array::from_fn(|i| if v[i] >= least as u8 { x[i] } else { 0 });
            assert_eq!(keep_at_least(value, least, a), u32::from_le_bytes(want));
        }
        assert_eq!((widen_low(0x8765_4321), widen_high(0x8765_4321)), (0x0403_0201, 0x0807_0605));
    }
}
