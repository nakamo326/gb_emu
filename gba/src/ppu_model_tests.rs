//! GBATEK の説明どおりに 1 画素ずつ求める単純な描画と、実際の描画を、乱数の設定で比べる。
//!
//! 描画は行や区間でまとめて処理するので、モードと効果の組み合わせで崩れていないことをここで確かめる。
//! 次は比べない: 禁止の設定、範囲が逆のウィンドウ、BG 用 VRAM の外を指すマップ、
//! 2D 配置の 256 色 OBJ の奇数のタイル番号、背景色を第 1 と第 2 の両方の対象にした αブレンド。
//! 最初の番号と個数は、環境変数 `SEED` と `FUZZ` で変えられる。

use crate::ppu::{HEIGHT, Ppu, WIDTH, encode_color};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }

    fn one_in(&mut self, n: u32) -> bool {
        self.below(n) == 0
    }
}

struct Model {
    io: [u16; 0x30],
    vram: Vec<u8>,
    oam: Vec<u16>,
    palette: Vec<u16>,
}

/// 1 画素に重なったレイヤー
#[derive(Clone, Copy)]
struct Layer {
    /// 0-3: BG、4: OBJ、5: バックドロップ
    n: usize,
    prio: u16,
    color: u16,
    semi: bool,
}

/// 1 画素での OBJ
struct ObjPixel {
    layer: Option<Layer>,
    in_window: bool,
}

const OBJ_SIZES: [[(i32, i32); 4]; 3] = [
    [(8, 8), (16, 16), (32, 32), (64, 64)],
    [(16, 8), (32, 8), (32, 16), (64, 32)],
    [(8, 16), (8, 32), (16, 32), (32, 64)],
];

impl Model {
    fn reg(&self, off: usize) -> u16 {
        self.io[off / 2]
    }

    fn mode(&self) -> u16 {
        self.reg(0) & 7
    }

    fn vram16(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.vram[at], self.vram[at + 1]])
    }

    /// タイルの画素の色番号。4bit なら `bank` のパレットの中の番号にする。0 なら透明
    fn tile_pixel(&self, at: usize, x: usize, y: usize, bpp8: bool, bank: usize) -> Option<usize> {
        let index = if bpp8 {
            self.vram[at + y * 8 + x] as usize
        } else {
            (self.vram[at + y * 4 + x / 2] >> (x % 2 * 4) & 0xF) as usize
        };
        (index != 0).then_some(if bpp8 { index } else { bank * 16 + index })
    }

    fn text_bg(&self, n: usize, x: usize, y: usize) -> Option<u16> {
        let cnt = self.reg(8 + n * 2) as usize;
        let (w, h) = ([256, 512][cnt >> 14 & 1], [256, 512][cnt >> 15]);
        let x = (x + self.reg(0x10 + n * 4) as usize) % w;
        let y = (y + self.reg(0x12 + n * 4) as usize) % h;
        let screen = x / 256 + y / 256 * (w / 256);
        let entry = self.vram16((cnt >> 8 & 31) * 0x800 + screen * 0x800 + (y % 256 / 8 * 32 + x % 256 / 8) * 2);
        let tx = if entry & 0x400 != 0 { 7 - x % 8 } else { x % 8 };
        let ty = if entry & 0x800 != 0 { 7 - y % 8 } else { y % 8 };
        let bpp8 = cnt & 0x80 != 0;
        let at = (cnt >> 2 & 3) * 0x4000 + (entry & 0x3FF) as usize * if bpp8 { 64 } else { 32 };
        // OBJ 用の領域のタイルは BG には出ない
        if at >= 0x1_0000 {
            return None;
        }
        self.tile_pixel(at, tx, ty, bpp8, (entry >> 12) as usize).map(|i| self.palette[i])
    }

    /// 画面の (x, y) に当たる、回転拡縮 BG の中の位置
    fn affine_position(&self, n: usize, x: usize, y: usize) -> (i32, i32) {
        let base = 0x20 + (n - 2) * 0x10;
        let p = |i: usize| self.reg(base + i * 2) as i16 as i32;
        // 28bit の符号つき
        let origin = |off: usize| ((self.reg(base + off) as u32 | (self.reg(base + off + 2) as u32) << 16) << 4) as i32 >> 4;
        let (x, y) = (x as i32, y as i32);
        ((origin(8) + p(0) * x + p(1) * y) >> 8, (origin(12) + p(2) * x + p(3) * y) >> 8)
    }

    fn affine_bg(&self, n: usize, x: usize, y: usize) -> Option<u16> {
        let cnt = self.reg(8 + n * 2) as usize;
        let size = 128i32 << (cnt >> 14);
        let (mut x, mut y) = self.affine_position(n, x, y);
        if cnt & 0x2000 != 0 {
            (x, y) = (x.rem_euclid(size), y.rem_euclid(size));
        }
        if x < 0 || y < 0 || x >= size || y >= size {
            return None;
        }
        let (x, y) = (x as usize, y as usize);
        let tile = self.vram[(cnt >> 8 & 31) * 0x800 + y / 8 * (size as usize / 8) + x / 8] as usize;
        self.tile_pixel((cnt >> 2 & 3) * 0x4000 + tile * 64, x % 8, y % 8, true, 0).map(|i| self.palette[i])
    }

    fn bitmap_bg(&self, x: usize, y: usize) -> Option<u16> {
        let (x, y) = self.affine_position(2, x, y);
        let (w, h) = if self.mode() == 5 { (160, 128) } else { (240, 160) };
        if x < 0 || y < 0 || x >= w || y >= h {
            return None;
        }
        let at = (y * w + x) as usize;
        let page = if self.reg(0) & 0x10 != 0 { 0xA000 } else { 0 };
        match self.mode() {
            3 => Some(self.vram16(at * 2) & 0x7FFF),
            4 => Some(self.vram[page + at] as usize).filter(|&i| i != 0).map(|i| self.palette[i]),
            _ => Some(self.vram16(page + at * 2) & 0x7FFF),
        }
    }

    fn bg(&self, n: usize, mut x: usize, mut y: usize) -> Option<Layer> {
        let cnt = self.reg(8 + n * 2);
        if self.reg(0) & 0x100 << n == 0 {
            return None;
        }
        if cnt & 0x40 != 0 {
            let mosaic = self.reg(0x4C) as usize;
            x -= x % ((mosaic & 0xF) + 1);
            y -= y % ((mosaic >> 4 & 0xF) + 1);
        }
        let color = match (self.mode(), n) {
            (0, _) | (1, 0 | 1) => self.text_bg(n, x, y),
            (1, 2) | (2, 2 | 3) => self.affine_bg(n, x, y),
            (3..=5, 2) => self.bitmap_bg(x, y),
            _ => None,
        }?;
        Some(Layer { n, prio: cnt & 3, color, semi: false })
    }

    /// OBJ `i` の画素のパレット番号
    fn obj(&self, i: usize, x: usize, y: usize) -> Option<usize> {
        let [a0, a1, a2] = [0, 1, 2].map(|k| self.oam[i * 4 + k] as i32);
        let affine = a0 & 0x100 != 0;
        if !affine && a0 & 0x200 != 0 {
            return None;
        }
        let (w, h) = OBJ_SIZES[(a0 >> 14) as usize][(a1 >> 14) as usize];
        let double = if affine && a0 & 0x200 != 0 { 2 } else { 1 };
        // 縦は 256、横は 512 で回り込む。高さ 128 の OBJ が下へはみ出すときは、上端だけに出る
        let top = a0 & 0xFF;
        let mut row = y as i32 - if top + h * double > 256 { top - 256 } else { top };
        let mut col = (x as i32 - a1) & 0x1FF;
        if !(0..h * double).contains(&row) || col >= w * double {
            return None;
        }
        if a0 & 0x1000 != 0 {
            let mosaic = self.reg(0x4C) as i32;
            row = (row - y as i32 % ((mosaic >> 12 & 0xF) + 1)).max(0);
            col = (col - x as i32 % ((mosaic >> 8 & 0xF) + 1)).max(0);
        }
        let (tx, ty) = if affine {
            let p = |k: i32| self.oam[((a1 >> 9 & 31) * 16 + k * 4 + 3) as usize] as i16 as i32;
            let (dx, dy) = (col - w * double / 2, row - h * double / 2);
            ((p(0) * dx + p(1) * dy >> 8) + w / 2, (p(2) * dx + p(3) * dy >> 8) + h / 2)
        } else {
            (
                if a1 & 0x1000 != 0 { w - 1 - col } else { col },
                if a1 & 0x2000 != 0 { h - 1 - row } else { row },
            )
        };
        if tx < 0 || ty < 0 || tx >= w || ty >= h {
            return None;
        }
        // タイル番号は 256 色でも 32 バイト単位
        let units = if a0 & 0x2000 != 0 { 2 } else { 1 };
        let stride = if self.reg(0) & 0x40 != 0 { w / 8 * units } else { 32 };
        let tile = (a2 & 0x3FF) + ty / 8 * stride + tx / 8 * units;
        // ビットマップモードでは、前半のタイルは BG に使われていて出ない
        if self.mode() >= 3 && tile < 512 {
            return None;
        }
        let within = tile as usize * 32 % 0x8000;
        // 256 色のタイルが末尾からはみ出すときは先頭へ回り込む
        let (tx, ty) = (tx as usize % 8, ty as usize % 8);
        let at = if units == 2 { 0x1_0000 + (within + ty * 8 + tx) % 0x8000 - ty * 8 - tx } else { 0x1_0000 + within };
        self.tile_pixel(at, tx, ty, units == 2, (a2 >> 12) as usize).map(|i| 256 + i)
    }

    fn objs(&self, x: usize, y: usize) -> ObjPixel {
        let mut out = ObjPixel { layer: None, in_window: false };
        if self.reg(0) & 0x1000 == 0 {
            return out;
        }
        for i in 0..128 {
            let Some(index) = self.obj(i, x, y) else { continue };
            let kind = self.oam[i * 4] >> 10 & 3;
            let prio = self.oam[i * 4 + 2] >> 10 & 3;
            if kind == 2 {
                out.in_window = true;
            } else if out.layer.is_none_or(|top| prio < top.prio) {
                out.layer = Some(Layer { n: 4, prio, color: self.palette[index], semi: kind == 1 });
            }
        }
        out
    }

    /// ウィンドウで表示が許されるレイヤー (bit0-4) と、効果の可否 (bit5)
    fn window(&self, x: usize, y: usize, in_obj_window: bool) -> u16 {
        let dispcnt = self.reg(0);
        if dispcnt & 0xE000 == 0 {
            return 0x3F;
        }
        let inside = |n: usize| {
            let (h, v) = (self.reg(0x40 + n * 2) as usize, self.reg(0x44 + n * 2) as usize);
            dispcnt & 0x2000 << n != 0 && (h >> 8..h & 0xFF).contains(&x) && (v >> 8..v & 0xFF).contains(&y)
        };
        if inside(0) {
            self.reg(0x48)
        } else if inside(1) {
            self.reg(0x48) >> 8
        } else if dispcnt & 0x8000 != 0 && in_obj_window {
            self.reg(0x4A) >> 8
        } else {
            self.reg(0x4A)
        }
    }

    fn pixel(&self, x: usize, y: usize) -> u16 {
        let obj = self.objs(x, y);
        let window = self.window(x, y, obj.in_window);
        let mut layers: Vec<Layer> = obj.layer.into_iter().chain((0..4).filter_map(|n| self.bg(n, x, y))).collect();
        layers.retain(|l| window & 1 << l.n != 0);
        // 同じ優先度では OBJ、BG0、BG1、… の順に手前。並べ替えは安定
        layers.sort_by_key(|l| l.prio);
        layers.push(Layer { n: 5, prio: 4, color: self.palette[0], semi: false });

        let top = layers[0];
        let bldcnt = self.reg(0x50);
        let second = layers.get(1).filter(|l| bldcnt & 0x100 << l.n != 0);
        let first = bldcnt & 1 << top.n != 0;
        let channels = |f: &dyn Fn(u32) -> u32| (0..3).fold(0, |v, i| v | (f(i * 5) as u16) << (i * 5));
        let of = |color: u16, shift: u32| (color >> shift & 31) as u32;
        let evy = (self.reg(0x54) as u32 & 31).min(16);
        match (window & 0x20 != 0, bldcnt >> 6 & 3, second) {
            (true, mode, Some(under)) if top.semi || first && mode == 1 => {
                let eva = (self.reg(0x52) as u32 & 31).min(16);
                let evb = (self.reg(0x52) as u32 >> 8 & 31).min(16);
                channels(&|s| ((of(top.color, s) * eva + of(under.color, s) * evb) / 16).min(31))
            }
            (true, 2, _) if first => channels(&|s| of(top.color, s) + (31 - of(top.color, s)) * evy / 16),
            (true, 3, _) if first => channels(&|s| of(top.color, s) - of(top.color, s) * evy / 16),
            _ => top.color,
        }
    }
}

fn random_model(rng: &mut Rng) -> Model {
    // 透明な画素の割合を変える
    let blank = rng.below(4);
    let vram = (0..0x1_8000).map(|_| if rng.below(4) < blank { 0 } else { rng.next() as u8 }).collect();
    let palette = (0..512).map(|_| rng.next() as u16 & 0x7FFF).collect();
    let mut io = [0; 0x30];
    io[0] = rng.below(6) as u16 | rng.next() as u16 & 0xFF50;
    if rng.one_in(3) {
        io[0] &= 0x1FFF; // ウィンドウなし
    }
    let mode = io[0] & 7;
    for n in 0..4 {
        // 512x512 のマップと 1024x1024 の回転拡縮のマップが、BG 用の 64KB に収まる位置
        let mosaic = if rng.one_in(3) { 0x40 } else { 0 };
        io[4 + n] = rng.next() as u16 & 0xE08F | (rng.below(24) << 8) as u16 | mosaic;
        io[8 + n * 2] = rng.below(512) as u16;
        io[9 + n * 2] = rng.below(512) as u16;
    }
    for i in 0..2 {
        let at = 0x10 + i * 8;
        let identity = rng.one_in(3);
        for k in 0..4 {
            io[at + k] = if identity { [0x100, 0, 0, 0x100][k] } else { rng.below(0x400) as u16 };
            io[at + k] = if rng.one_in(8) { io[at + k].wrapping_neg() } else { io[at + k] };
        }
        for k in [4, 6] {
            let origin = rng.below(0x1_0000) as i32 - 0x4000;
            io[at + k] = origin as u16;
            io[at + k + 1] = (origin >> 16) as u16 & 0xFFF;
        }
    }
    let mut range = |max| {
        let (a, b) = (rng.below(max), rng.below(max));
        (a.min(b) << 8 | a.max(b)) as u16
    };
    (io[0x20], io[0x21], io[0x22], io[0x23]) = (range(256), range(256), range(228), range(228));
    for reg in [0x24, 0x25, 0x26, 0x28, 0x29] {
        io[reg] = rng.next() as u16 & [0x3F3F, 0x3F3F, 0xFFFF, 0, 0x3FFF, 0x1F1F][reg - 0x24];
    }
    io[0x2A] = rng.below(32) as u16;
    if io[0x28] & 0x2020 == 0x2020 {
        io[0x28] &= !0x20;
    }
    if rng.one_in(4) {
        io[0x2A] = 0;
    }
    if rng.one_in(4) {
        io[0x29] = 0x0010;
    }

    let shown = rng.below(129) as usize;
    let mut oam: Vec<u16> = (0..512).map(|_| rng.next() as u16).collect();
    for (i, obj) in oam.chunks_exact_mut(4).enumerate() {
        obj[0] = obj[0] & 0xF3FF | (rng.below(3) << 10) as u16;
        if obj[0] >> 14 == 3 {
            obj[0] &= 0x3FFF;
        }
        if i >= shown {
            obj[0] = 0x0200;
        }
        if rng.one_in(2) {
            obj[0] &= !0x1000;
        }
        if obj[0] & 0x2000 != 0 && io[0] & 0x40 == 0 {
            obj[2] &= !1;
        }
        if mode >= 3 {
            obj[2] |= 0x200;
        }
        obj[3] = if rng.one_in(8) { obj[3] } else { rng.below(0x300) as u16 };
    }
    Model { io, vram, oam, palette }
}

fn compare(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let model = random_model(&mut rng);
    let mut ppu = Ppu::new();
    ppu.vram.copy_from_slice(&model.vram);
    for (i, &v) in model.oam.iter().enumerate() {
        ppu.oam[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
    }
    for (i, &c) in model.palette.iter().enumerate() {
        ppu.write_palette16(i * 2, c);
    }
    for (i, &v) in model.io.iter().enumerate() {
        if !matches!(i * 2, 4 | 6) {
            ppu.write_io(i * 2, v, 0xFFFF);
        }
    }
    // 1 フレーム目の途中で決まる状態（ウィンドウの縦の範囲など）を落ち着かせてから比べる
    for _ in 0..2 {
        while !ppu.step(1006).frame_done {}
    }
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let (got, want) = (ppu.framebuffer[y * WIDTH + x], encode_color(model.pixel(x, y)));
            assert_eq!(got, want, "seed {seed}: ({x}, {y}) {got:04X} != {want:04X}, I/O {:04X?}", model.io);
        }
    }
}

#[test]
fn random_scenes_match_per_pixel_model() {
    let var = |name, default: u64| std::env::var(name).map_or(default, |s| s.parse().unwrap());
    let (first, count) = (var("SEED", 1), var("FUZZ", 200));
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()) as u64;
    std::thread::scope(|scope| {
        for t in 0..threads {
            scope.spawn(move || (first + t..first + count).step_by(threads as usize).for_each(compare));
        }
    });
}
