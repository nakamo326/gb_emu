//! 公開 GBA テストスイート ([jsmolka/gba-tests](https://github.com/jsmolka/gba-tests), MIT License) の自動検証テスト。
//!
//! 対象 ROM（MIT License、`gba/testdata/jsmolka/` に無改変同梱）:
//! - `arm.gba`: ARM7TDMI ARM 命令全般（条件・分岐・フラグ・シフト・ALU・PSR・乗算・転送・SWP・LDM/STM）
//! - `thumb.gba`: ARM7TDMI Thumb 命令全般（論理・シフト・算術・分岐・メモリ・LDM/STM）
//! - `memory.gba`: メモリミラー・VRAM/Palette/OAM バイト書込仕様
//! - `sram.gba`: SRAM 8bit バス（未初期化 0xFF・ミラー・16/32bit 読出複製・回転単一バイト書込）
//! - `ppu_hello.gba`: Mode 4 テキスト描画 ("Hello world!")
//! - `ppu_shades.gba`: Mode 0 4bpp タイル＋パレット 16 階調青グラデーション（全 38,400 px 厳密比較）
//! - `ppu_stripes.gba`: Mode 0 4bpp タイル 8px 縦ストライプ（全 38,400 px 厳密比較）
//!
//! すべて `run_frame()`（イベント駆動バッチ高速パス）と `step()`（1 命令リファレンス）の
//! 両方で実行し、結果レジスタおよび全 38,400 ピクセルの完全一致を検証する。
#![cfg(feature = "alloc")]

use gba_core::gba::Gba;
use gba_core::ppu::{HEIGHT, WIDTH, encode_color};

const MAX_FRAMES: usize = 30;

/// テスト ROM を `exact` (`step()`) または `run_frame()` で実行し、
/// 自己ループ (`B .` = `0xEAFF_FFFE`) 到達後に 1 フレーム完了させた `(result_reg, pc, framebuffer)` を返す。
fn run_jsmolka_rom(rom: &[u8], result_reg: usize, exact: bool) -> (u32, u32, Vec<u16>) {
    let mut gba = Gba::new(rom.to_vec(), None);
    let mut reached_idle = false;
    let mut last_fb = vec![0u16; WIDTH * HEIGHT];

    for _ in 0..MAX_FRAMES {
        #[cfg(not(feature = "scanline-only"))]
        {
            if exact {
                while !gba.step() {}
            } else {
                gba.run_frame();
            }
            last_fb.copy_from_slice(gba.framebuffer());
        }
        #[cfg(feature = "scanline-only")]
        {
            use gba_core::ppu::ScanlineSink;
            struct Cap<'a>(&'a mut [u16]);
            impl ScanlineSink for Cap<'_> {
                fn on_scanline(&mut self, y: usize, line: &[u16; WIDTH]) {
                    self.0[y * WIDTH..y * WIDTH + WIDTH].copy_from_slice(line);
                }
            }
            let mut cap = Cap(&mut last_fb);
            if exact {
                while !gba.step_with_sink(&mut cap) {}
            } else {
                gba.run_frame_with_sink(&mut cap);
            }
        }

        let pc = gba.cpu.regs[15];
        if !gba.cpu.thumb() && gba.bus.read32(pc) == 0xEAFF_FFFE {
            if reached_idle {
                break;
            }
            reached_idle = true;
        }
    }
    assert!(
        reached_idle,
        "test ROM did not reach idle loop within {MAX_FRAMES} frames (pc=0x{:08X}, r{result_reg}={})",
        gba.cpu.regs[15],
        gba.cpu.regs[result_reg]
    );
    (gba.cpu.regs[result_reg], gba.cpu.regs[15], last_fb)
}

fn assert_jsmolka_pass(name: &str, rom: &[u8], result_reg: usize) {
    let (res_fast, pc_fast, fb_fast) = run_jsmolka_rom(rom, result_reg, false);
    assert_eq!(
        res_fast, 0,
        "jsmolka/{name} (run_frame): Failed test #{res_fast} (pc=0x{pc_fast:08X})"
    );
    let (res_step, pc_step, fb_step) = run_jsmolka_rom(rom, result_reg, true);
    assert_eq!(
        res_step, 0,
        "jsmolka/{name} (step): Failed test #{res_step} (pc=0x{pc_step:08X})"
    );
    assert_eq!(pc_fast, pc_step, "jsmolka/{name}: idle PC mismatch between run_frame and step");
    assert_eq!(
        fb_fast, fb_step,
        "jsmolka/{name}: framebuffer mismatch between run_frame and step"
    );

    // Mode 4 画面に白背景 (0x7FFF) 上の黒文字 (0x0000) で "All tests passed" が描画されていることを確認
    let white = encode_color(0x7FFF);
    let black = encode_color(0x0000);
    let black_pixels = fb_fast.iter().filter(|&&p| p == black).count();
    let white_pixels = fb_fast.iter().filter(|&&p| p == white).count();
    assert!(
        black_pixels > 100 && white_pixels > 30_000 && black_pixels + white_pixels == WIDTH * HEIGHT,
        "jsmolka/{name}: unexpected Mode 4 screen content (black={black_pixels}, white={white_pixels})"
    );
}

#[test]
fn jsmolka_arm() {
    assert_jsmolka_pass("arm", include_bytes!("../testdata/jsmolka/arm.gba"), 12);
}

#[test]
fn jsmolka_thumb() {
    assert_jsmolka_pass("thumb", include_bytes!("../testdata/jsmolka/thumb.gba"), 7);
}

#[test]
fn jsmolka_memory() {
    assert_jsmolka_pass("memory", include_bytes!("../testdata/jsmolka/memory.gba"), 12);
}

#[test]
fn jsmolka_sram() {
    assert_jsmolka_pass("sram", include_bytes!("../testdata/jsmolka/sram.gba"), 12);
}

#[test]
fn jsmolka_ppu_hello() {
    let rom = include_bytes!("../testdata/jsmolka/ppu_hello.gba");
    let (_, pc_fast, fb_fast) = run_jsmolka_rom(rom, 0, false);
    let (_, pc_step, fb_step) = run_jsmolka_rom(rom, 0, true);
    assert_eq!(pc_fast, pc_step);
    assert_eq!(fb_fast, fb_step);

    // Mode 4: 黒背景 (0x0000) 上に白文字 (0x7FFF) で "Hello world!" が描画される
    let white = encode_color(0x7FFF);
    let black = encode_color(0x0000);
    let white_pixels = fb_fast.iter().filter(|&&p| p == white).count();
    let black_pixels = fb_fast.iter().filter(|&&p| p == black).count();
    assert!(
        white_pixels > 100 && black_pixels > 30_000 && white_pixels + black_pixels == WIDTH * HEIGHT,
        "jsmolka/ppu_hello: unexpected pixels (white={white_pixels}, black={black_pixels})"
    );
}

#[test]
fn jsmolka_ppu_shades() {
    let rom = include_bytes!("../testdata/jsmolka/ppu_shades.gba");
    let (_, _, fb_fast) = run_jsmolka_rom(rom, 0, false);
    let (_, _, fb_step) = run_jsmolka_rom(rom, 0, true);
    assert_eq!(fb_fast, fb_step);

    // Mode 0 BG0: 16px 幅ごとにパレット 0..14 (色 = (idx * 2) << 10 の青グラデーション) が並ぶ
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let band = (x / 16) as u16;
            let expected = encode_color((band * 2) << 10);
            assert_eq!(
                fb_fast[y * WIDTH + x],
                expected,
                "jsmolka/ppu_shades mismatch at ({x}, {y})"
            );
        }
    }
}

#[test]
fn jsmolka_ppu_stripes() {
    let rom = include_bytes!("../testdata/jsmolka/ppu_stripes.gba");
    let (_, _, fb_fast) = run_jsmolka_rom(rom, 0, false);
    let (_, _, fb_step) = run_jsmolka_rom(rom, 0, true);
    assert_eq!(fb_fast, fb_step);

    // Mode 0 BG0: stripes.asm はタイル 0 に色 1 (0x6290) を塗り、偶数列マップへ透過のタイル 1 (バックドロップ 0x560B)、
    // 奇数列マップへタイル 0 (0x6290) を配置する
    let c_even = encode_color(0x560B);
    let c_odd = encode_color(0x6290);
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let expected = if (x / 8) % 2 == 0 { c_even } else { c_odd };
            assert_eq!(
                fb_fast[y * WIDTH + x],
                expected,
                "jsmolka/ppu_stripes mismatch at ({x}, {y})"
            );
        }
    }
}
