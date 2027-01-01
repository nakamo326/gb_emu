//! 公開されている GBA の検証 ROM を実行し、合否の一覧を Markdown で出力する。
//!
//! 使い方: cargo run -p gba-core --release --example conformance <dir>
//!
//! `<dir>` の構成は `tools/conformance.sh` が作る。通常はそこから使う。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use gba_core::gba::Gba;
use gba_core::ppu::WIDTH;

/// 合否を画面の文字で出す ROM。ここに挙げたディレクトリの下をすべて実行する。
const SUITES: &[(&str, Judge)] = &[
    ("jsmolka/gba-tests", jsmolka),
    ("DenSinH/FuzzARM", fuzzarm),
    ("nba-emu/hw-test/bus", hw_test),
    ("nba-emu/hw-test/dma", hw_test),
    ("nba-emu/hw-test/haltcnt", hw_test),
    ("nba-emu/hw-test/irq", hw_test),
    ("nba-emu/hw-test/ppu/vram-mirror", hw_test),
    ("nba-emu/hw-test/timer", hw_test),
    ("alyosha-tas/gba-tests/Bus", jsmolka),
    ("alyosha-tas/gba-tests/DMA", jsmolka),
    ("alyosha-tas/gba-tests/Interactions", jsmolka),
    ("alyosha-tas/gba-tests/LDM", jsmolka),
    ("alyosha-tas/gba-tests/STM_ALU_IMM.gba", jsmolka),
    ("alyosha-tas/gba-tests/Serial", jsmolka),
    ("alyosha-tas/gba-tests/arm", jsmolka),
    ("alyosha-tas/gba-tests/arm_branches", jsmolka),
    ("alyosha-tas/gba-tests/fifo_dma", jsmolka),
    ("alyosha-tas/gba-tests/irq", jsmolka),
    ("alyosha-tas/gba-tests/memory", jsmolka),
    ("alyosha-tas/gba-tests/ppu", jsmolka),
    ("alyosha-tas/gba-tests/prefetcher", jsmolka),
    ("alyosha-tas/gba-tests/psr", jsmolka),
    ("alyosha-tas/gba-tests/thumb", jsmolka),
    ("alyosha-tas/gba-tests/timer", jsmolka),
    ("alyosha-tas/gba-tests/timing", jsmolka),
    ("alyosha-tas/gba-tests/unsafe", jsmolka),
];

/// 絵を出すだけで、合否を出さない ROM。
const NO_VERDICT: &[&str] = &[
    "hello",
    "shades",
    "stripes",
    "stripes_x_offset",
    "Sprite_Disable_Midline",
    "Sprite_Disable_on_VRAM_Access",
];

/// mGBA suite のメニューの並び。最後の Video tests は目で見比べるものなので除く。
const MGBA_SUITES: usize = 13;

/// 合格なら `Ok`、そうでなければ分かる範囲の理由。
type Verdict = Result<(), String>;
type Judge = fn(Vec<u8>) -> Verdict;

fn run(gba: &mut Gba, keys: u16, frames: usize) {
    gba.set_keys(keys);
    for _ in 0..frames {
        gba.run_frame();
    }
}

/// `b .` で止まっているか。合否を出し終えた ROM の目印。
fn is_idle(gba: &mut Gba) -> bool {
    let pc = gba.cpu.regs[15];
    !gba.cpu.thumb() && gba.bus.read32(pc) == 0xEAFF_FFFE
}

/// `base` にある文字の画面の `row` 行目。タイル番号は ASCII から `first` を引いたもの。
fn text_row(gba: &Gba, base: usize, first: u8, row: usize) -> String {
    let tile = |x: usize| gba.bus.ppu.vram[base + (row * 32 + x) * 2];
    (0..30).map(|x| tile(x).wrapping_add(first) as char).collect::<String>().trim_end().to_string()
}

/// jsmolka の枠組みを使う ROM は、"All tests passed" か "Failed test 番号" を画面に出して止まる。
/// 番号は最初に失敗した試験だが、alyosha-tas の ROM には測った時間を入れるものもある。
fn jsmolka(rom: Vec<u8>) -> Verdict {
    const MAX_FRAMES: usize = 600;
    let passed = jsmolka_screen(include_bytes!("../testdata/jsmolka/arm.gba").to_vec(), 60).1;
    let (mut gba, screen) = jsmolka_screen(rom, MAX_FRAMES);
    if screen == passed {
        return Ok(());
    }
    // 番号の 3 桁は、画面に出す前に IWRAM の先頭へ 1 ワードずつ置かれる
    let digits = [0, 4, 8].map(|i| gba.bus.read32(0x0300_0000 + i));
    let number = digits.iter().fold(0, |n, &d| n * 10 + d.min(10));
    if screen.is_empty() || number == 0 || digits.iter().any(|&d| d > 9) {
        return Err("no result".to_string());
    }
    Err(format!("failed test {number:03}"))
}

/// 止まるまで実行し、合否の文字が出る行に描かれた画素の位置を返す。
///
/// パレットを書き換える ROM があるので、色ではなく Mode 4 の VRAM を見る。
fn jsmolka_screen(rom: Vec<u8>, max_frames: usize) -> (Gba, Vec<usize>) {
    let mut gba = Gba::new(rom, None);
    for _ in 0..max_frames {
        run(&mut gba, 0, 1);
        if is_idle(&mut gba) {
            break;
        }
    }
    let lines = 76 * WIDTH..84 * WIDTH;
    let drawn = lines.filter(|&i| gba.bus.ppu.vram[i] != 0).collect();
    (gba, drawn)
}

/// FuzzARM は、失敗すると内容を EWRAM の先頭に書いてキーを待ち、すべて終われば `b .` で止まる。
fn fuzzarm(rom: Vec<u8>) -> Verdict {
    const MAX_FRAMES: usize = 3000;
    let mut gba = Gba::new(rom, None);
    for _ in 0..MAX_FRAMES {
        run(&mut gba, 0, 1);
        if gba.bus.read32(0x0200_0000) != 0 {
            return Err("failed".to_string());
        }
        if is_idle(&mut gba) {
            return Ok(());
        }
    }
    Err("no result".to_string())
}

/// hw-test は libgba のコンソールに、項目ごとの PASS / FAIL を出す。
fn hw_test(rom: Vec<u8>) -> Verdict {
    const FRAMES: usize = 240;
    let mut gba = Gba::new(rom, None);
    run(&mut gba, 0, FRAMES);
    let base = (gba.bus.read16(0x0400_0008) as usize >> 8 & 0x1F) * 0x800;
    let rows: Vec<String> = (0..20).map(|y| text_row(&gba, base, 0, y)).collect();
    let count = |word: &str| rows.iter().filter(|r| r.contains(word)).count();
    let (pass, fail) = (count(": PASS"), count(": FAIL"));
    // 下まで埋まっていれば、上に流れた行がある。全部合格する ROM はどれも 1 画面に収まる
    let scrolled = !rows[18].trim_matches('\0').is_empty();
    match (pass, fail) {
        (0, 0) => Err("no result".to_string()),
        (_, 0) if !scrolled => Ok(()),
        _ if scrolled => Err("failed".to_string()),
        _ => Err(format!("{pass} of {} passed", pass + fail)),
    }
}

/// mGBA suite の `index` 番目を選んで実行し、`(名前, 合格数, 総数)` を返す。終わらなければ数はない。
fn mgba_suite(rom: Vec<u8>, index: usize) -> (String, Option<(u32, u32)>) {
    const KEY_A: u16 = 1 << 0;
    const KEY_DOWN: u16 = 1 << 7;
    const MAX_FRAMES: usize = 1200;
    let mut gba = Gba::new(rom, None);
    run(&mut gba, 0, 60);
    for _ in 0..index {
        run(&mut gba, KEY_DOWN, 4);
        run(&mut gba, 0, 4);
    }
    run(&mut gba, KEY_A, 4);
    for _ in 0..MAX_FRAMES {
        run(&mut gba, 0, 1);
        // 終わると 1 行目の 21 桁目から "合格数/総数" が出る
        let title = text_row(&gba, 0x800, b' ', 1);
        if let Some((name, counts)) = title.split_at_checked(21)
            && let Some((passed, total)) = counts.split_once('/')
            && let (Ok(passed), Ok(total)) = (passed.trim().parse(), total.trim().parse())
        {
            return (name.trim().to_string(), Some((passed, total)));
        }
    }
    (text_row(&gba, 0x800, b' ', 1), None)
}

fn collect_roms(path: &Path, roms: &mut Vec<PathBuf>) {
    if !path.is_dir() {
        assert!(path.is_file(), "{} がない", path.display());
        let stem = path.file_stem().unwrap().to_str().unwrap();
        if path.extension().is_some_and(|e| e == "gba") && !NO_VERDICT.contains(&stem) {
            roms.push(path.to_path_buf());
        }
        return;
    }
    for entry in std::fs::read_dir(path).unwrap() {
        collect_roms(&entry.unwrap().path(), roms);
    }
}

/// `items` を 1 つずつ別のスレッドで `f` に渡し、結果を元の順で返す。
fn parallel_map<T: Send, R: Send>(items: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    std::thread::scope(|scope| {
        let f = &f;
        let workers: Vec<_> = items.into_iter().map(|item| scope.spawn(move || f(item))).collect();
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    })
}

fn main() {
    let root = PathBuf::from(std::env::args().nth(1).expect("usage: conformance <dir>"));
    let mut summary = String::new();
    let mut failures = String::new();
    let (mut total_passed, mut total) = (0, 0);
    // alyosha-tas/gba-tests は jsmolka/gba-tests から分かれたもので、同じ ROM を含む
    let mut seen = HashSet::new();
    for &(suite, judge) in SUITES {
        let mut paths = vec![];
        collect_roms(&root.join(suite), &mut paths);
        paths.sort();
        let mut roms: Vec<_> = paths.into_iter().map(|p| (std::fs::read(&p).unwrap(), p)).collect();
        roms.retain(|(rom, _)| seen.insert(rom.clone()));
        let count = roms.len();
        let results = parallel_map(roms, |(rom, path)| (path, judge(rom)));
        let mut passed = 0;
        for (path, result) in results {
            match result {
                Ok(()) => passed += 1,
                Err(why) => failures += &format!("- `{}` ({why})\n", path.strip_prefix(&root).unwrap().display()),
            }
        }
        summary += &format!("| `{suite}` | {passed} / {count} |\n");
        total_passed += passed;
        total += count;
    }
    println!("| Suite | Passed |\n|---|---|\n{summary}| **Total** | **{total_passed} / {total}** |");
    print!("\n### Failing ROMs\n\n{failures}");

    let rom = include_bytes!("../testdata/mgba-suite/suite.gba");
    println!("\n## mGBA suite\n\n| Suite | Passed |\n|---|---|");
    for (name, counts) in parallel_map((0..MGBA_SUITES).collect(), |i| mgba_suite(rom.to_vec(), i)) {
        let counts = counts.map_or("did not finish".to_string(), |(passed, total)| format!("{passed} / {total}"));
        println!("| {name} | {counts} |");
    }
}
