//! 実機で確認された検証 ROM [Mooneye Test Suite](https://github.com/Gekkio/mooneye-test-suite) /
//! [SameSuite](https://github.com/LIJI32/SameSuite) のうち、合格しているものの回帰テスト。
//!
//! 合格していない ROM は同梱しない。理由は `docs/IMPLEMENTATION_STATUS.md` にまとめてある。

use std::path::{Path, PathBuf};

use crate::bootrom::Bootrom;
use crate::gameboy::GameBoy;
use crate::input::NullInput;
use crate::mmu::Mmu;
use crate::platform::{CartridgeBus, NullAudio, NullDisplay};

/// 32KB の ROM と、常に有効な 8KB の RAM。
struct Cart {
    rom: Vec<u8>,
    ram: [u8; 0x2000],
}
impl CartridgeBus for Cart {
    fn read(&self, addr: u16) -> u8 {
        match addr {
            0xA000..=0xBFFF => self.ram[addr as usize & 0x1FFF],
            _ => self.rom.get(addr as usize).copied().unwrap_or(0xFF),
        }
    }
    fn write(&mut self, addr: u16, val: u8) {
        if let 0xA000..=0xBFFF = addr {
            self.ram[addr as usize & 0x1FFF] = val;
        }
    }
}

/// 最も長い ROM でも 60 フレーム以内に終わる。
const MAX_FRAMES: usize = 120;

fn passes(rom: &Path, exact: bool) -> bool {
    let cart = Cart { rom: std::fs::read(rom).unwrap(), ram: [0; 0x2000] };
    let mmu = Mmu::new(Bootrom::disabled(), cart);
    let mut gb = GameBoy::new(mmu, NullDisplay, NullAudio, NullInput);
    (0..MAX_FRAMES).any(|_| {
        if exact {
            while !gb.step().frame_ready {}
        } else {
            while !gb.run_frame().frame_ready {}
        }
        // 合格した ROM は BC, DE, HL にフィボナッチ数を入れて止まる。失敗なら 0x42 で埋まる
        let [_, bc, de, hl, ..] = gb.cpu_snapshot();
        [bc, de, hl] == [0x0305, 0x080D, 0x1522]
    })
}

fn collect_roms(dir: &Path, roms: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_roms(&path, roms);
        } else if path.extension().is_some_and(|e| e == "gb") {
            roms.push(path);
        }
    }
}

fn check_all(suite: &str, expected_count: usize) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata").join(suite);
    let mut roms = vec![];
    collect_roms(&dir, &mut roms);
    // 読み漏らして何も確かめないまま成功しないようにする
    assert_eq!(roms.len(), expected_count);
    let mut failures = vec![];
    for rom in &roms {
        for (mode, exact) in [("run_frame", false), ("step", true)] {
            if !passes(rom, exact) {
                failures.push(format!("{} ({mode})", rom.strip_prefix(&dir).unwrap().display()));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn mooneye() {
    check_all("mooneye", 42);
}

#[test]
fn same_suite() {
    check_all("same-suite", 6);
}
