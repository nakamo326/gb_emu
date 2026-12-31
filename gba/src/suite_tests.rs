//! 公開 GBA テストスイート ([jsmolka/gba-tests](https://github.com/jsmolka/gba-tests), MIT License) の自動検証テスト。
//!
//! 対象 ROM（MIT License、`gba/testdata/jsmolka/` に無改変同梱）:
//! - `arm.gba`: ARM7TDMI ARM 命令全般（条件・分岐・フラグ・シフト・ALU・PSR・乗算・転送・SWP・LDM/STM）
//! - `thumb.gba`: ARM7TDMI Thumb 命令全般（論理・シフト・算術・分岐・メモリ・LDM/STM）
//! - `memory.gba`: メモリミラー・VRAM/Palette/OAM バイト書込仕様
//! - `bios.gba`: 外から BIOS を読んだときの値（起動後・SWI 後・割り込み中・割り込み後）
//! - `sram.gba`: SRAM 8bit バス（未初期化 0xFF・ミラー・16/32bit 読出複製・回転単一バイト書込）
//! - `flash64.gba` / `flash128.gba`: Flash セーブ（ID・書き込み・消去・バンク切り替え）
//! - `ppu_hello.gba`: Mode 4 テキスト描画 ("Hello world!")
//! - `ppu_shades.gba`: Mode 0 4bpp タイル＋パレット 16 階調青グラデーション（全 38,400 px 厳密比較）
//! - `ppu_stripes.gba`: Mode 0 4bpp タイル 8px 縦ストライプ（全 38,400 px 厳密比較）
//!
//! すべて `run_frame()`（イベント駆動バッチ高速パス）と `step()`（1 命令リファレンス）の
//! 両方で実行し、結果レジスタおよび全 38,400 ピクセルの完全一致を検証する。

use crate::gba::Gba;
use crate::ppu::{HEIGHT, WIDTH, encode_color};

const MAX_FRAMES: usize = 200;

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
            use crate::ppu::ScanlineSink;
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
fn jsmolka_bios() {
    assert_jsmolka_pass("bios", include_bytes!("../testdata/jsmolka/bios.gba"), 12);
}

#[test]
fn jsmolka_sram() {
    assert_jsmolka_pass("sram", include_bytes!("../testdata/jsmolka/sram.gba"), 12);
}

#[test]
fn jsmolka_flash64() {
    assert_jsmolka_pass("flash64", include_bytes!("../testdata/jsmolka/flash64.gba"), 12);
}

#[test]
fn jsmolka_flash128() {
    assert_jsmolka_pass("flash128", include_bytes!("../testdata/jsmolka/flash128.gba"), 12);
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

// ---- destoer/gba_tests (MIT License) ----

/// `destoer/gba_tests` の `text.s` が BG0 スクリーンマップ (`0x0600_0800`) へ描画した文字列を読み出す。
/// タイル番号は ASCII - 0x20（未書込 0 はスペース）。
fn read_destoer_screen_lines(gba: &Gba) -> Vec<String> {
    let mut lines = Vec::new();
    for row in 0..20usize {
        let mut s = String::new();
        for col in 0..30usize {
            let off = 0x4000 + (row * 32 + col) * 2;
            let tile = u16::from_le_bytes([gba.bus.ppu.vram[off], gba.bus.ppu.vram[off + 1]]) & 0x3FF;
            let ch = if tile < 96 { (tile as u8 + 0x20) as char } else { '?' };
            s.push(ch);
        }
        let trimmed = s.trim_end();
        if !trimmed.is_empty() {
            lines.push(trimmed.to_string());
        }
    }
    lines
}

fn run_frames(gba: &mut Gba, frames: usize, exact: bool) -> Vec<u16> {
    let mut last_fb = vec![0u16; WIDTH * HEIGHT];
    for _ in 0..frames {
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
            use crate::ppu::ScanlineSink;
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
    }
    last_fb
}

#[test]
fn destoer_cond_invalid() {
    let rom = include_bytes!("../testdata/destoer/cond_invalid.gba");
    let mut g_fast = Gba::new(rom.to_vec(), None);
    let mut g_step = Gba::new(rom.to_vec(), None);
    let fb_fast = run_frames(&mut g_fast, 20, false);
    let fb_step = run_frames(&mut g_step, 20, true);
    assert_eq!(fb_fast, fb_step);

    // 条件コード 0xF (NV) は全 16 通りの NZCV フラグ組合せで実行されず r2 = 00000000 が 16 行並ぶ
    let lines = read_destoer_screen_lines(&g_fast);
    assert_eq!(lines.len(), 16, "unexpected lines: {lines:?}");
    for (i, line) in lines.iter().enumerate() {
        assert_eq!(line, "r2 = 00000000", "cond_invalid failed at NZCV={i:#x}: {line}");
    }
}

#[test]
fn destoer_if_ack() {
    let rom = include_bytes!("../testdata/destoer/if_ack.gba");
    let mut g_fast = Gba::new(rom.to_vec(), None);
    let mut g_step = Gba::new(rom.to_vec(), None);
    let fb_fast = run_frames(&mut g_fast, 20, false);
    let fb_step = run_frames(&mut g_step, 20, true);
    assert_eq!(fb_fast, fb_step);

    // VBlank IF が 00000001 で検出され、1 書込クリア後に 00000000 となること
    let lines = read_destoer_screen_lines(&g_fast);
    assert_eq!(
        lines,
        vec!["if vblank acknowledge", "00000001", "00000000"],
        "unexpected if_ack output: {lines:?}"
    );
}

fn decode_png_rgb(data: &[u8]) -> Vec<[u8; 3]> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    match info.color_type {
        png::ColorType::Rgb => buf.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect(),
        png::ColorType::Rgba => buf.chunks_exact(4).map(|c| [c[0], c[1], c[2]]).collect(),
        other => panic!("unexpected png color type: {other:?}"),
    }
}

/// 出力ピクセル（RGB555 または RGB565）を 5bit/ch (0..31) の (r, g, b) に戻す。
fn pixel_to_rgb5(px: u16) -> [u8; 3] {
    #[cfg(feature = "rgb565-output")]
    {
        let r = ((px >> 11) & 0x1F) as u8;
        let g = ((px >> 6) & 0x1F) as u8;
        let b = (px & 0x1F) as u8;
        [r, g, b]
    }
    #[cfg(not(feature = "rgb565-output"))]
    {
        let r = (px & 0x1F) as u8;
        let g = ((px >> 5) & 0x1F) as u8;
        let b = ((px >> 10) & 0x1F) as u8;
        [r, g, b]
    }
}

#[test]
fn destoer_window_midframe() {
    let rom = include_bytes!("../testdata/destoer/window_midframe.gba");
    let expected_rgb = decode_png_rgb(include_bytes!("../testdata/destoer/window_midframe.png"));
    assert_eq!(expected_rgb.len(), WIDTH * HEIGHT);

    let mut g_fast = Gba::new(rom.to_vec(), None);
    let mut g_step = Gba::new(rom.to_vec(), None);
    // window_loop はフレーム境界またぎの VBlank ラッチも検証するため数フレーム回して定常画面を比較
    let fb_fast = run_frames(&mut g_fast, 30, false);
    let fb_step = run_frames(&mut g_step, 30, true);
    assert_eq!(fb_fast, fb_step, "window_midframe: run_frame vs step mismatch");

    let mut mismatches = 0usize;
    let mut first_diff = None;
    for (i, (&px, &exp)) in fb_fast.iter().zip(expected_rgb.iter()).enumerate() {
        let act5 = pixel_to_rgb5(px);
        let exp5 = [exp[0] >> 3, exp[1] >> 3, exp[2] >> 3];
        if act5 != exp5 {
            mismatches += 1;
            if first_diff.is_none() {
                first_diff = Some((i % WIDTH, i / WIDTH, act5, exp5));
            }
        }
    }
    assert_eq!(
        mismatches, 0,
        "destoer/window_midframe: {mismatches} pixels differ from expected.png (first at {first_diff:?})"
    );
}
