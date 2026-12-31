//! ヘッドレス実行ツール: ROM を指定フレーム数実行し、フレームバッファの
//! 統計を出力して、最終フレームを PPM、音を WAV で保存する（動作確認・デバッグ用）。
//!
//! 使い方: cargo run -p gba-core --release --example headless <rom.gba> [frames] [out.ppm] [out.wav]
//!
//! - `KEYS=60:start,120:a,180:` のように、フレーム番号から押すキーを `+` 区切りで指定できる
//! - `SAVE=game.sav` があれば読み込み、ゲームが書き込んだら終了時に保存する

use gba_core::apu::SAMPLE_RATE;
use gba_core::gba::Gba;
use gba_core::ppu::{HEIGHT, WIDTH};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

const KEYS: [&str; 10] = ["a", "b", "select", "start", "right", "left", "up", "down", "r", "l"];

/// `(押し始めるフレーム, キーのビットマスク)` の列
fn parse_keys(spec: &str) -> Vec<(u32, u16)> {
    let parse = |item: &str| {
        let (frame, names) = item.split_once(':')?;
        let mut mask = 0;
        for name in names.split('+').filter(|n| !n.is_empty()) {
            mask |= 1 << KEYS.iter().position(|k| *k == name)?;
        }
        Some((frame.parse().ok()?, mask))
    };
    let items = spec.split(',').filter(|s| !s.is_empty());
    items.map(|item| parse(item).unwrap_or_else(|| panic!("KEYS を読めない: {item}"))).collect()
}

fn wav(samples: &[[i16; 2]]) -> Vec<u8> {
    let len = samples.len() as u32 * 4;
    let mut out = b"RIFF".to_vec();
    out.extend((36 + len).to_le_bytes());
    out.extend(b"WAVEfmt \x10\0\0\0\x01\0\x02\0");
    out.extend(SAMPLE_RATE.to_le_bytes());
    out.extend((SAMPLE_RATE * 4).to_le_bytes());
    out.extend(b"\x04\0\x10\0data");
    out.extend(len.to_le_bytes());
    out.extend(samples.iter().flatten().flat_map(|s| s.to_le_bytes()));
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = args.get(1).expect("usage: headless <rom.gba> [frames] [out.ppm] [out.wav]");
    let frames: u32 = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(300);
    let out = args.get(3).map(String::as_str).unwrap_or("gba_frame.ppm");
    let keys = parse_keys(&std::env::var("KEYS").unwrap_or_default());
    let save_path = std::env::var("SAVE").ok();

    let rom = std::fs::read(path).unwrap();
    let bios = std::fs::read("gba_bios.bin").ok().filter(|b| b.len() == 0x4000);
    println!("bios: {}", if bios.is_some() { "real" } else { "HLE" });
    let mut gba = Gba::new(rom, bios);
    println!("save: {:?}, rtc: {}", gba.bus.backup.kind(), gba.bus.rtc.is_some());
    if let Some(save) = save_path.as_ref().and_then(|p| std::fs::read(p).ok()) {
        gba.bus.backup.load(&save);
    }
    let start = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();

    let mut audio = Vec::new();
    for f in 0..frames {
        if let Some(rtc) = &mut gba.bus.rtc {
            rtc.set_clock(start + f as u64 / 60);
        }
        if let Some(&(_, mask)) = keys.iter().rev().find(|k| k.0 <= f) {
            gba.set_keys(mask);
        }
        gba.run_frame();
        audio.extend_from_slice(gba.bus.apu.samples());
        gba.bus.apu.clear_samples();
        if (f + 1) % 60 == 0 {
            let fb = gba.framebuffer();
            let nonzero = fb.iter().filter(|&&p| p != 0).count();
            let uniq: HashSet<u16> = fb.iter().copied().collect();
            println!("frame {:4}: nonzero={:5} unique_colors={}", f + 1, nonzero, uniq.len());
        }
    }

    println!(
        "cpu: pc={:08X} thumb={} halted={} ie={:04X} if={:04X} ime={}",
        gba.cpu.regs[15],
        gba.cpu.thumb(),
        gba.cpu.halted,
        gba.bus.ie,
        gba.bus.if_,
        gba.bus.ime,
    );
    let peak = audio.iter().flatten().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    println!("audio: {} samples, peak {}", audio.len(), peak);

    let mut ppm = format!("P6\n{} {}\n255\n", WIDTH, HEIGHT).into_bytes();
    for &px in gba.framebuffer() {
        ppm.push(((px & 0x1F) << 3) as u8);
        ppm.push(((px >> 5 & 0x1F) << 3) as u8);
        ppm.push(((px >> 10 & 0x1F) << 3) as u8);
    }
    std::fs::write(out, ppm).unwrap();
    println!("wrote {}", out);
    if let Some(path) = args.get(4) {
        std::fs::write(path, wav(&audio)).unwrap();
        println!("wrote {}", path);
    }
    if let Some(path) = save_path.filter(|_| gba.bus.backup.dirty) {
        std::fs::write(&path, gba.bus.backup.data()).unwrap();
        println!("wrote {}", path);
    }
}
