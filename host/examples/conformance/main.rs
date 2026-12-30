//! game-boy-test-roms を展開したディレクトリの検証 ROM を実行し、合否の一覧を Markdown で出力する。
//!
//! 使い方: cargo run -p gb-host --release --example conformance <dir> <failures.txt>
//!
//! 通常は `tools/conformance.sh` から使う。数の多い gambatte の不合格は `<failures.txt>` に書き出す。

mod gambatte;
mod screen;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use gb_core::bootrom::Bootrom;
use gb_core::gameboy::GameBoy;
use gb_core::input::{ButtonState, NullInput};
use gb_core::mmu::Mmu;
use gb_core::platform::{NullAudio, NullDisplay};
use gb_host::load_cartridge;

const SUITES: &[&str] = &[
    "blargg/cpu_instrs/individual",
    "blargg/instr_timing",
    "blargg/mem_timing/individual",
    "blargg/mem_timing-2/rom_singles",
    "blargg/interrupt_time",
    "blargg/halt_bug.gb",
    "blargg/dmg_sound/rom_singles",
    "blargg/cgb_sound/rom_singles",
    "blargg/oam_bug/rom_singles",
    "mooneye-test-suite/acceptance",
    "mooneye-test-suite/emulator-only/mbc1",
    "mooneye-test-suite/emulator-only/mbc2",
    "mooneye-test-suite/emulator-only/mbc5",
];

/// 名前の末尾がこれなら、DMG では失敗するのが正しい。
const OTHER_MODELS: &[&str] = &["-S", "-dmg0", "-mgb", "-sgb", "-sgb2"];

/// 合否を出さずに止まる ROM を打ち切る長さ。最も長い blargg の ROM でも、これより早く終わる。
const MAX_FRAMES: usize = 60 * 60;

/// Mooneye は合否をシリアルに送る。
const MOONEYE_PASS: [u8; 6] = [3, 5, 8, 13, 21, 34];
const MOONEYE_FAIL: [u8; 6] = [0x42; 6];

fn collect_roms(path: &Path, roms: &mut Vec<PathBuf>) {
    if !path.is_dir() {
        assert!(path.is_file(), "{} がない", path.display());
        let stem = path.file_stem().unwrap().to_str().unwrap();
        let is_rom = path.extension().is_some_and(|e| e == "gb" || e == "gbc");
        if is_rom && !OTHER_MODELS.iter().any(|m| stem.ends_with(m)) {
            roms.push(path.to_path_buf());
        }
        return;
    }
    for entry in std::fs::read_dir(path).unwrap() {
        collect_roms(&entry.unwrap().path(), roms);
    }
}

fn passes(rom: &Path) -> bool {
    let cart = load_cartridge(rom.to_str().unwrap()).unwrap();
    let mut gb = GameBoy::new(Mmu::new(Bootrom::disabled(), cart), NullDisplay, NullAudio, NullInput);
    for _ in 0..MAX_FRAMES {
        gb.run_frame();
        let test = &gb.mmu().test;
        if test.serial_log.ends_with(&MOONEYE_PASS) {
            return true;
        }
        if test.serial_log.ends_with(&MOONEYE_FAIL) {
            return false;
        }
        if test.test_done {
            let passed = |log: &[u8]| String::from_utf8_lossy(log).contains("Passed");
            return passed(&test.serial_log) || passed(&test.ram_text_buf);
        }
    }
    false
}

/// `items` を全コアに分けて `f` に渡し、結果を元の順で返す。
fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let next = AtomicUsize::new(0);
    let mut results: Vec<(usize, R)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut done = vec![];
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(i) else { return done };
                        done.push((i, f(item)));
                    }
                })
            })
            .collect();
        workers.into_iter().flat_map(|w| w.join().unwrap()).collect()
    });
    results.sort_by_key(|(i, _)| *i);
    results.into_iter().map(|(_, r)| r).collect()
}

/// 行の途中でレジスタを変える ROM。1 画素のずれまで問うので、合否ではなく不一致の画素数を出す。
fn print_mealybug(root: &Path) {
    const FRAMES: usize = 30;
    let mut roms = vec![];
    collect_roms(&root.join("mealybug-tearoom-tests/ppu"), &mut roms);
    let expected = |rom: &Path| rom.with_extension("").to_str().unwrap().to_string() + "_dmg_blob.png";
    roms.retain(|rom| Path::new(&expected(rom)).exists());
    roms.sort();
    assert!(!roms.is_empty());
    let diffs = parallel_map(&roms, |rom| {
        let output = screen::run(std::fs::read(rom).unwrap(), FRAMES, |_| ButtonState::default());
        screen::count_diff(&output.screen, &screen::read_png(expected(rom).as_ref()), screen::dmg_color)
    });
    println!("\n## mealybug-tearoom-tests (DMG)\n");
    println!("Pixels that differ from the reference image, out of 23,040.\n");
    println!("| ROM | Different pixels |\n|---|---|");
    for (rom, diff) in roms.iter().zip(&diffs) {
        println!("| `{}` | {diff} |", rom.file_stem().unwrap().display());
    }
    println!("| **Total** | **{}** |", diffs.iter().sum::<usize>());
}

/// MBC3 の時計の ROM。メニューで試験を選び、終わるまで待って画面を比べる。
fn print_rtc3test(root: &Path) {
    /// 60 フレーム目から 20 フレームおきに下を `down` 回押し、140 フレーム目で A を押す。
    fn select(frame: usize, down: usize) -> ButtonState {
        let mut buttons = ButtonState::default();
        buttons.down = (0..down).any(|i| (60 + i * 20..65 + i * 20).contains(&frame));
        buttons.a = (140..145).contains(&frame);
        buttons
    }
    // CGB の色は RGB555 の各 5bit を 8bit に広げたもの
    let color = |c: u16| [c, c >> 5, c >> 10].map(|v| ((v & 31) << 3 | (v & 31) >> 2) as u8);
    let dir = root.join("rtc3test");
    let tests: [(&str, usize, fn(usize) -> ButtonState); 3] = [
        ("basic-tests", 20, |f| select(f, 0)),
        ("range-tests", 15, |f| select(f, 1)),
        ("sub-second-writes", 35, |f| select(f, 2)),
    ];
    let passed = parallel_map(&tests, |&(name, seconds, buttons)| {
        let output = screen::run(std::fs::read(dir.join("rtc3test.gb")).unwrap(), seconds * 60, buttons);
        let expected = screen::read_png(&dir.join(format!("rtc3test-{name}-cgb.png")));
        screen::count_diff(&output.screen, &expected, color) == 0
    });
    println!("\n## rtc3test (MBC3 clock)\n\n| Test | Result |\n|---|---|");
    for ((name, ..), passed) in tests.iter().zip(passed) {
        println!("| {name} | {} |", if passed { "pass" } else { "**fail**" });
    }
}

fn main() {
    let mut args = std::env::args().skip(1).map(PathBuf::from);
    let (Some(root), Some(gambatte_failures)) = (args.next(), args.next()) else {
        panic!("usage: conformance <dir> <failures.txt>");
    };
    let mut summary = String::new();
    let mut failures = String::new();
    let (mut total_passed, mut total) = (0, 0);
    for suite in SUITES {
        let mut roms = vec![];
        collect_roms(&root.join(suite), &mut roms);
        roms.sort();
        let results = parallel_map(&roms, |rom| passes(rom));
        let failed: Vec<_> = roms.iter().zip(results).filter(|(_, ok)| !ok).map(|(rom, _)| rom).collect();
        let passed = roms.len() - failed.len();
        summary += &format!("| `{suite}` | {passed} / {} |\n", roms.len());
        for rom in failed {
            failures += &format!("- `{}`\n", rom.strip_prefix(&root).unwrap().display());
        }
        total_passed += passed;
        total += roms.len();
    }
    println!("| Suite | Passed |\n|---|---|\n{summary}| **Total** | **{total_passed} / {total}** |");
    print!("\n### Failing ROMs\n\n{failures}");
    print_mealybug(&root);
    print_rtc3test(&root);
    let failures = gambatte::print_summary(&root.join("gambatte"));
    std::fs::write(gambatte_failures, failures).unwrap();
}
