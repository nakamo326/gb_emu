//! 描画の個別の機能。画面全体のハッシュは `reference.rs` が見る。
#![cfg(all(feature = "alloc", not(feature = "scanline-only"), not(feature = "rgb565-output")))]

use gba_core::gba::Gba;
use gba_core::ppu::WIDTH;

const IO: u32 = 0x0400_0000;
const VRAM: u32 = 0x0600_0000;
const PALETTE: u32 = 0x0500_0000;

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
