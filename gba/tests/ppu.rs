//! 描画の個別の機能。画面全体のハッシュは `reference.rs` が見る。
#![cfg(all(feature = "alloc", not(feature = "scanline-only"), not(feature = "rgb565-output")))]

use gba_core::gba::Gba;
use gba_core::ppu::WIDTH;

const IO: u32 = 0x0400_0000;
const VRAM: u32 = 0x0600_0000;
const PALETTE: u32 = 0x0500_0000;
const OAM: u32 = 0x0700_0000;

/// CPU は無限ループのまま、`setup` の設定で 1 フレーム描く。
fn render(setup: impl FnOnce(&mut Gba)) -> Vec<u16> {
    let mut gba = Gba::new(0xEAFF_FFFEu32.to_le_bytes().to_vec(), None);
    gba.run_frame(); // 内部の参照点は VBlank の間に読み込まれる
    setup(&mut gba);
    gba.run_frame();
    gba.framebuffer().to_vec()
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
