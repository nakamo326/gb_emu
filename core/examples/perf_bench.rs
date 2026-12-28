//! `gb-core` のヘッドレス性能ベンチマーク（外部 ROM 不要）。
//!
//! 使い方:
//!   cargo run -p gb-core --release --features rgb565-output --example perf_bench [rounds]
//!
//! 構造体サイズ (`Ppu` / `GameBoy`) および代表的なワークロード（DMG/CGB 倍速フル実行、
//! PPU 無地/柄/スクロール+スプライト描画、APU 4ch 発音/無音 PCM16 変換）の処理時間中央値を出力する。

use gb_core::apu::{Apu, raw_acc_to_i16, raw_const_to_i16};
use gb_core::bootrom::Bootrom;
use gb_core::gameboy::GameBoy;
use gb_core::input::NullInput;
use gb_core::mmu::Mmu;
use gb_core::platform::{AudioSink, CartridgeBus, Display};
use gb_core::ppu::Ppu;
use std::hint::black_box;
use std::time::Instant;

struct VecCart(Vec<u8>);
impl CartridgeBus for VecCart {
    #[inline(always)]
    fn read(&self, addr: u16) -> u8 {
        self.0[addr as usize & 0x7FFF]
    }
    fn write(&mut self, _addr: u16, _val: u8) {}
}

struct ChecksumDisplay(u64);
impl Display for ChecksumDisplay {
    fn draw(&mut self, buffer: &[u16]) {
        self.0 = self.0.wrapping_add(buffer[0] as u64 + buffer[1234] as u64);
    }
}

/// Teensy の `SaiAudio` 相当（`push_raw` / `push_raw_const` 整数固定小数点パス）を模擬するシンク。
struct PcmAudio(u64);
impl AudioSink for PcmAudio {
    const BATCH_CONST_SAMPLES: bool = true;

    #[inline(always)]
    fn push(&mut self, left: f32, right: f32) {
        const VOLUME: f32 = 0.2;
        let l = ((left * VOLUME).clamp(-1.0, 1.0) * i16::MAX as f32) as i16 as u16;
        let r = ((right * VOLUME).clamp(-1.0, 1.0) * i16::MAX as f32) as i16 as u16;
        self.0 = self.0.wrapping_add((l as u64) ^ ((r as u64) << 16));
    }

    #[inline(always)]
    fn push_raw(&mut self, left_acc: u32, right_acc: u32, acc_n: u32) {
        let l = raw_acc_to_i16::<20>(left_acc, acc_n) as u16;
        let r = raw_acc_to_i16::<20>(right_acc, acc_n) as u16;
        self.0 = self.0.wrapping_add((l as u64) ^ ((r as u64) << 16));
    }

    #[inline(always)]
    fn push_raw_const(&mut self, cur_l: u32, cur_r: u32, count: u32) {
        let l = raw_const_to_i16::<20>(cur_l) as u16;
        let r = raw_const_to_i16::<20>(cur_r) as u16;
        let frame = (l as u64) ^ ((r as u64) << 16);
        self.0 = self.0.wrapping_add(frame.wrapping_mul(count as u64));
    }
}

fn build_workload_rom(cgb_double_speed: bool, solid_bg_ratio: bool) -> Vec<u8> {
    let mut rom = vec![0x00u8; 0x8000];
    if cgb_double_speed {
        rom[0x0143] = 0x80; // CGB 対応フラグ
    }
    // 0x0040: VBlank ISR (HRAM[0x80]++)
    let vblank_isr: &[u8] = &[0xF5, 0xF0, 0x80, 0x3C, 0xE0, 0x80, 0xF1, 0xD9];
    rom[0x0040..0x0040 + vblank_isr.len()].copy_from_slice(vblank_isr);
    // 0x0050: Timer ISR (HRAM[0x81]++)
    let timer_isr: &[u8] = &[0xF5, 0xF0, 0x81, 0x3C, 0xE0, 0x81, 0xF1, 0xD9];
    rom[0x0050..0x0050 + timer_isr.len()].copy_from_slice(timer_isr);

    // 0x0100: JP $0150 (ヘッダ領域を保護)
    rom[0x0100..0x0103].copy_from_slice(&[0xC3, 0x50, 0x01]);
    let mut p = 0x0150usize;
    fn emit(rom: &mut [u8], p: &mut usize, bytes: &[u8]) {
        rom[*p..*p + bytes.len()].copy_from_slice(bytes);
        *p += bytes.len();
    }

    emit(&mut rom, &mut p, &[0x31, 0x00, 0xD0]); // LD SP, $D000
    if cgb_double_speed {
        emit(&mut rom, &mut p, &[0x3E, 0x01, 0xE0, 0x4D, 0x10, 0x00]); // KEY1=1; STOP
    }
    // Timer (262144Hz) + APU CH1/CH2 発音 + VBlank/Timer 割り込み有効化
    emit(&mut rom, &mut p, &[0x3E, 0x80, 0xE0, 0x06, 0x3E, 0x05, 0xE0, 0x07]);
    emit(
        &mut rom,
        &mut p,
        &[
            0x3E, 0x80, 0xE0, 0x11, 0x3E, 0xF3, 0xE0, 0x12, 0x3E, 0x40, 0xE0, 0x13, 0x3E, 0x87,
            0xE0, 0x14,
        ],
    );
    emit(
        &mut rom,
        &mut p,
        &[
            0x3E, 0x40, 0xE0, 0x16, 0x3E, 0xE2, 0xE0, 0x17, 0x3E, 0x90, 0xE0, 0x18, 0x3E, 0x86,
            0xE0, 0x19,
        ],
    );
    emit(&mut rom, &mut p, &[0x3E, 0x05, 0xE0, 0xFF, 0xFB]);

    // タイル 1 に柄パターンを書き込む
    emit(&mut rom, &mut p, &[0x21, 0x10, 0x80, 0x06, 0x10]);
    let tile_loop = p;
    emit(&mut rom, &mut p, &[0x3E, 0xA5, 0x22, 0x05]);
    let rel = (tile_loop as isize - (p as isize + 2)) as u8;
    emit(&mut rom, &mut p, &[0x20, rel]);

    // BG マップ初期化 (solid_bg_ratio=true で 75% 無地 / 25% 柄、false で 100% 柄)
    emit(&mut rom, &mut p, &[0x21, 0x00, 0x98, 0x01, 0x00, 0x04]);
    let map_loop = p;
    if solid_bg_ratio {
        emit(&mut rom, &mut p, &[0x79, 0xE6, 0x03, 0xFE, 0x00]);
        emit(&mut rom, &mut p, &[0x28, 0x03]);
        emit(&mut rom, &mut p, &[0xAF, 0x18, 0x02]);
        emit(&mut rom, &mut p, &[0x3E, 0x01]);
        emit(&mut rom, &mut p, &[0x22]);
    } else {
        emit(&mut rom, &mut p, &[0x3E, 0x01, 0x22]);
    }
    emit(&mut rom, &mut p, &[0x0B, 0x78, 0xB1]);
    let rel = (map_loop as isize - (p as isize + 2)) as u8;
    emit(&mut rom, &mut p, &[0x20, rel]);

    emit(&mut rom, &mut p, &[0x3E, 0x93, 0xE0, 0x40]); // LCDC: BG + Sprite ON

    // メインループ: STAT ポーリング + BIT 1,(HL) ポーリング + LY ポーリング + SCX 更新 + HALT
    let main_loop = p;
    let wait_hblank = p;
    emit(&mut rom, &mut p, &[0xF0, 0x41, 0xE6, 0x03]);
    let rel = (wait_hblank as isize - (p as isize + 2)) as u8;
    emit(&mut rom, &mut p, &[0x20, rel]);

    emit(&mut rom, &mut p, &[0x21, 0x41, 0xFF]);
    let wait_stat = p;
    emit(&mut rom, &mut p, &[0xCB, 0x4E]);
    let rel = (wait_stat as isize - (p as isize + 2)) as u8;
    emit(&mut rom, &mut p, &[0x20, rel]);

    let wait_vblank = p;
    emit(&mut rom, &mut p, &[0xF0, 0x44, 0xFE, 0x90]);
    let rel = (wait_vblank as isize - (p as isize + 2)) as u8;
    emit(&mut rom, &mut p, &[0x38, rel]);

    emit(&mut rom, &mut p, &[0xF0, 0x43, 0x3C, 0xE0, 0x43]); // SCX++
    emit(&mut rom, &mut p, &[0x76]); // HALT
    emit(&mut rom, &mut p, &[0xC3, (main_loop & 0xFF) as u8, (main_loop >> 8) as u8]);
    rom
}

fn run_full(rom: &[u8], frames: usize) -> u64 {
    let mmu = Mmu::new(Bootrom::disabled(), VecCart(rom.to_vec()));
    let mut gb = GameBoy::new(mmu, ChecksumDisplay(0), PcmAudio(0), NullInput);
    for _ in 0..frames {
        let r = gb.run_frame();
        black_box(r.frame_ready);
    }
    gb.display_mut().0
}

fn run_ppu_only(cgb: bool, solid_bg: bool, scx: u8, with_sprites: bool, frames: usize) -> u64 {
    let mut ppu = Ppu::new();
    ppu.cgb_mode = cgb;
    // タイル 1 に柄を配置、タイル 2 に全 1 (黒ベタ) を配置
    for row in 0..8u16 {
        ppu.write(0x8010 + row * 2, 0xAA);
        ppu.write(0x8010 + row * 2 + 1, 0x55);
        ppu.write(0x8020 + row * 2, 0xFF);
        ppu.write(0x8020 + row * 2 + 1, 0xFF);
    }
    for idx in 0..1024u16 {
        let tile = if solid_bg {
            match idx & 3 {
                0 => 1, // 25% 柄
                1 => 2, // 25% 単色(色3)
                _ => 0, // 50% 無地(色0)
            }
        } else {
            1
        };
        ppu.write(0x9800 + idx, tile);
    }
    ppu.write(0xFF43, scx);
    ppu.write(0xFF47, 0xE4);
    ppu.write(0xFF48, 0xE4);
    ppu.write(0xFF40, if with_sprites { 0x93 } else { 0x91 });

    // HBlank まで進めてから OAM にスプライトを配置（実機同様にロック外で書き込む）
    if with_sprites {
        for _ in 0..64 {
            ppu.emulate_cycle();
        }
        for i in 0..10u16 {
            let base = 0xFE00 + i * 4;
            ppu.write(base, 24 + (i as u8 & 1) * 40); // y
            ppu.write(base + 1, 140 - i as u8 * 12);  // x (逆順でソート負荷を与える)
            ppu.write(base + 2, 1);                   // tile
            ppu.write(base + 3, 0x00);                // flags
        }
    }

    let mut acc = 0u64;
    for _ in 0..frames {
        let mut rem = 17556u32;
        while rem > 0 {
            let step = ppu.cycles_to_next_event().min(rem);
            ppu.advance(step);
            rem -= step;
        }
        acc = acc.wrapping_add(ppu.pixel_buffer()[0] as u64);
    }
    acc
}

fn run_apu_only(active_4ch: bool, frames: usize) -> u64 {
    let mut apu = Apu::new();
    apu.write(0xFF26, 0x80);
    apu.write(0xFF24, 0x77);
    apu.write(0xFF25, 0xFF);
    if active_4ch {
        apu.write(0xFF11, 0x80); apu.write(0xFF12, 0xF0); apu.write(0xFF13, 0x40); apu.write(0xFF14, 0x87);
        apu.write(0xFF16, 0x40); apu.write(0xFF17, 0xE0); apu.write(0xFF18, 0x80); apu.write(0xFF19, 0x86);
        apu.write(0xFF1A, 0x80); apu.write(0xFF1C, 0x20); apu.write(0xFF1E, 0x87);
        apu.write(0xFF21, 0xC0); apu.write(0xFF22, 0x35); apu.write(0xFF23, 0x80);
    }
    let mut sink = PcmAudio(0);
    for _ in 0..frames {
        let mut rem = 17556u32;
        while rem > 0 {
            let step = rem.min(64);
            apu.advance(step, &mut sink);
            rem -= step;
        }
    }
    sink.0
}

fn run_bench<F: FnMut() -> u64>(label: &str, frames: usize, rounds: usize, mut f: F) {
    // ウォームアップ
    black_box(f());
    let mut ts = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let t0 = Instant::now();
        black_box(f());
        ts.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    ts.sort_by(|a, b| a.total_cmp(b));
    let med_ms = ts[rounds / 2];
    let fps = frames as f64 / (med_ms / 1000.0);
    println!("{label:<46} | {med_ms:8.2} ms | {fps:9.0} fps");
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(7)
        .max(1);

    println!("=== Struct Sizes ===");
    println!("Ppu     : {} B", std::mem::size_of::<Ppu>());
    println!(
        "GameBoy : {} B",
        std::mem::size_of::<GameBoy<VecCart, ChecksumDisplay, PcmAudio, NullInput>>()
    );
    println!();

    let rom_dmg_solid = build_workload_rom(false, true);
    let rom_cgb_dense = build_workload_rom(true, false);

    println!("=== Benchmarks (median of {rounds} rounds) ===");
    run_bench("DMG Full (polling+HALT+75% solid BG, 2000f)", 2000, rounds, || {
        run_full(&rom_dmg_solid, 2000)
    });
    run_bench("CGB 2x Full (polling+dense BG, 1000f)", 1000, rounds, || {
        run_full(&rom_cgb_dense, 1000)
    });
    run_bench("PPU DMG (75% solid, scx=0, no spr, 5000f)", 5000, rounds, || {
        run_ppu_only(false, true, 0, false, 5000)
    });
    run_bench("PPU DMG (75% solid, scx=3, 10 spr, 5000f)", 5000, rounds, || {
        run_ppu_only(false, true, 3, true, 5000)
    });
    run_bench("PPU CGB (100% dense, scx=0, no spr, 5000f)", 5000, rounds, || {
        run_ppu_only(true, false, 0, false, 5000)
    });
    run_bench("APU 4ch active -> PCM16 (3000f)", 3000, rounds, || {
        run_apu_only(true, 3000)
    });
    run_bench("APU silent (powered) -> PCM16 (3000f)", 3000, rounds, || {
        run_apu_only(false, 3000)
    });
}
