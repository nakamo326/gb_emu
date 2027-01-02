//! 乱数で作った画面を描き、色のハッシュを求める。
//!
//! 描画は Cortex-M7 だけアセンブリを使うので、PC の単体テスト (`gba-core` の `render_tests`) と
//! QEMU の `compare` の両方で実行し、同じ [`DIGEST`] になることを確かめる。

use super::{Gba, ScanlineSink, WIDTH};

/// 描く画面の数
const SCENES: u32 = 150;

/// RGB565 で描いた、すべての画面のハッシュ。描画の仕様を変えたときだけ更新する
pub const DIGEST: u32 = 0xd336_6232;

pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    pub fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }

    pub fn one_in(&mut self, n: u32) -> bool {
        self.below(n) == 0
    }
}

struct Digest(u32);

impl ScanlineSink for Digest {
    fn on_scanline(&mut self, _y: usize, line: &[u16; WIDTH]) {
        for &color in line {
            self.0 = (self.0 ^ color as u32).wrapping_mul(0x0100_0193);
        }
    }
}

/// `gba` の CPU は、I/O を触らずに待ち続けていること。
pub fn digest(gba: &mut Gba) -> u32 {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut sink = Digest(0x811C_9DC5);
    for scene in 0..SCENES {
        // VRAM の中身は重いので、ときどき作り直す
        if scene % 25 == 0 {
            fill_vram(gba, &mut rng);
        }
        set_objs(gba, &mut rng);
        set_registers(gba, &mut rng, scene % 6);
        gba.run_frame_with_sink(&mut sink);
        gba.bus.apu.clear_samples();
    }
    sink.0
}

fn fill_vram(gba: &mut Gba, rng: &mut Rng) {
    for addr in (0x0600_0000..0x0601_8000).step_by(4) {
        // 透明な画素と、透明な 8 画素の並びがよく出るようにする
        let word = match rng.below(4) {
            0 => 0,
            1 => rng.next() & rng.next() & rng.next(),
            _ => rng.next(),
        };
        gba.bus.write32(addr, word);
    }
    for addr in (0x0500_0000..0x0500_0400).step_by(4) {
        gba.bus.write32(addr, rng.next());
    }
}

fn set_objs(gba: &mut Gba, rng: &mut Rng) {
    let shown = [0, 8, 40, 128][rng.below(4) as usize];
    for i in 0..128 {
        let obj = 0x0700_0000 + i * 8;
        // 半透明、OBJ ウィンドウ、モザイク、256 色、形は乱数。回転は 4 つに 1 つ
        let mut attr0 = rng.next() & 0xFCFF;
        if i >= shown {
            attr0 = 0x0200;
        } else if rng.one_in(4) {
            attr0 |= 0x0100 | rng.below(2) << 9;
        }
        gba.bus.write16(obj, attr0 as u16);
        gba.bus.write16(obj + 2, rng.next() as u16);
        gba.bus.write16(obj + 4, rng.next() as u16);
        // 回転の行列。等倍の前後
        gba.bus.write16(obj + 6, (rng.below(0x400) as i32 - 0x180) as u16);
    }
}

fn set_registers(gba: &mut Gba, rng: &mut Rng, mode: u32) {
    let mut set = |offset: u32, value: u32| gba.bus.write16(0x0400_0000 + offset, value as u16);
    // OBJ の 1D と 2D、ウィンドウの有無も乱数。強制的に白くするビットは立てない
    let windows = if rng.one_in(2) { rng.next() & 0xE000 } else { 0 };
    set(0x00, mode | rng.next() & 0x0050 | 0x1000 | rng.next() & 0x0F00 | windows);
    for bg in 0..4 {
        let mosaic = if rng.one_in(6) { 0x40 } else { 0 };
        // マップは後半に置き、タイルとの重なりは気にしない
        set(0x08 + bg * 2, rng.next() & 0xE08F | (16 + rng.below(8)) << 8 | mosaic);
        set(0x10 + bg * 4, rng.next());
        set(0x12 + bg * 4, rng.next());
    }
    for bg in [0x20, 0x30] {
        let straight = rng.one_in(4);
        for i in 0..4 {
            let near = rng.below(0x300) as i32 - 0x180;
            set(bg + i * 2, if straight { [0x100, 0, 0, 0x100][i as usize] } else { near as u32 });
        }
        for i in [8, 12] {
            let at = (rng.below(0x3_0000) as i32 - 0x1_0000) as u32;
            set(bg + i, at);
            set(bg + i + 2, at >> 16);
        }
    }
    for offset in [0x40, 0x42, 0x44, 0x46] {
        let (a, b) = (rng.below(241), rng.below(241));
        set(offset, a.min(b) << 8 | a.max(b));
    }
    set(0x48, rng.next());
    set(0x4A, rng.next());
    set(0x4C, rng.next());
    // 第 1 と第 2 の対象は多めにして、効果の掛かる画素を増やす
    set(0x50, rng.next() | rng.next());
    set(0x52, rng.below(18) | rng.below(18) << 8);
    set(0x54, rng.below(18));
}
