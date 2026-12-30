//! gambatte のテスト。期待値は ROM のファイル名か、隣にある画像で示されている。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use gb_core::input::ButtonState;

use crate::screen::{self, Output, WIDTH};
use crate::{collect_roms, parallel_map};

/// 15 フレームで結果が出る。最初のフレームは起動直後の VBlank の途中から始まって短いので、1 つ足す。
const FRAMES: usize = 16;

/// 画面左上に出る 16 進の数字 0–F の形。1 行を上位の桁から 1 バイトに詰めてある。
const DIGITS: [u64; 16] = [
    0x007f41414141417f, 0x0008080808080808, 0x007f01017f40407f, 0x007f01013f01017f,
    0x004141417f010101, 0x007f40407e01017e, 0x007f40407f41417f, 0x007f010204081010,
    0x003e41413e41413e, 0x007f41417f01017f, 0x000822417f414141, 0x007e41417e41417e,
    0x003e41404040413e, 0x007e41414141417e, 0x007f40407f40407f, 0x007f40407f404040,
];

#[derive(Clone, Copy, PartialEq)]
enum Model {
    Dmg,
    Cgb,
}

impl Model {
    /// ファイル名での呼び名。
    fn name(self) -> &'static str {
        match self {
            Model::Dmg => "dmg08",
            Model::Cgb => "cgb04c",
        }
    }
}

enum Expected {
    Digits(Vec<usize>),
    Silent(bool),
    Image(PathBuf),
}

/// 名前は `<説明>_dmg08_cgb04c_out3` や `<説明>_dmg08_out1_cgb04c_out0` の形をしている。
/// 期待値がないか、`xout`（gambatte 自身も実機と違う）なら `None`。
fn expected(rom: &Path, model: Model) -> Option<Expected> {
    let stem = rom.file_stem()?.to_str()?;
    let mut applies = false;
    for part in stem.split('_') {
        if [Model::Dmg, Model::Cgb].iter().any(|m| m.name() == part) {
            applies |= part == model.name();
        } else if let (true, Some(value)) = (applies, part.strip_prefix("out")) {
            return match value.strip_prefix("audio") {
                Some(audio) => Some(Expected::Silent(audio == "0")),
                None => value
                    .chars()
                    .map(|c| c.to_digit(16).map(|d| d as usize))
                    .collect::<Option<_>>()
                    .map(Expected::Digits),
            };
        } else {
            applies = false;
        }
    }
    let image = rom.with_file_name(format!("{stem}_{}.png", model.name()));
    image.exists().then_some(Expected::Image(image))
}

fn digit_at(screen: &[u16], column: usize) -> u64 {
    let background = screen[0];
    (0..64).fold(0, |bits, i| {
        let pixel = screen[i / 8 * WIDTH + column * 8 + i % 8];
        bits << 1 | (pixel != background) as u64
    })
}

/// 正解画像の CGB の色は、gambatte 独自の式で変換されている。
fn cgb_color(c: u16) -> [u8; 3] {
    let [r, g, b] = [c, c >> 5, c >> 10].map(|v| (v & 31) as u32);
    [(r * 13 + g * 2 + b) / 2, (g * 3 + b) * 2, (r * 3 + g * 2 + b * 11) / 2].map(|v| v as u8)
}

fn matches(output: &Output, expected: &Expected, model: Model) -> bool {
    match expected {
        Expected::Digits(digits) => {
            digits.iter().enumerate().all(|(i, &d)| digit_at(&output.screen, i) == DIGITS[d])
        }
        Expected::Silent(silent) => output.silent == *silent,
        Expected::Image(path) => {
            let color = if model == Model::Dmg { screen::dmg_color } else { cgb_color };
            screen::count_diff(&output.screen, &screen::read_png(path), color) == 0
        }
    }
}

/// 分類ごとの合格数を出力し、不合格の一覧を返す。
pub fn print_summary(root: &Path) -> String {
    let mut roms = vec![];
    collect_roms(root, &mut roms);
    roms.sort();
    let mut tests = vec![];
    for rom in &roms {
        for model in [Model::Dmg, Model::Cgb] {
            let mut image = std::fs::read(rom).unwrap();
            // CGB 用の ROM も、DMG に挿せば DMG として動く
            match model {
                Model::Dmg => image[0x143] = 0,
                Model::Cgb if image[0x143] & 0x80 == 0 => continue,
                Model::Cgb => {}
            }
            if let Some(expected) = expected(rom, model) {
                tests.push((rom, model, image, expected));
            }
        }
    }
    let results = parallel_map(&tests, |(_, model, image, expected)| {
        let output = screen::run(image.clone(), FRAMES, |_| ButtonState::default());
        matches(&output, expected, *model)
    });

    // 分類 → 機種ごとの (合格, 総数)
    let mut groups = BTreeMap::<&str, [(usize, usize); 2]>::new();
    let mut total = [(0, 0); 2];
    let mut failures = String::new();
    for ((rom, model, ..), passed) in tests.iter().zip(results) {
        let path = rom.strip_prefix(root).unwrap().to_str().unwrap();
        let group = path.split_once('/').map_or("(top level)", |(dir, _)| dir);
        for counts in [groups.entry(group).or_default(), &mut total] {
            let (ok, all) = &mut counts[*model as usize];
            *ok += passed as usize;
            *all += 1;
        }
        if !passed {
            failures += &format!("{} {path}\n", model.name());
        }
    }
    println!("\n## gambatte\n\n| Group | DMG | CGB |\n|---|---|---|");
    let cell = |(ok, all)| if all == 0 { "–".to_string() } else { format!("{ok} / {all}") };
    for (group, [dmg, cgb]) in groups {
        println!("| `{group}` | {} | {} |", cell(dmg), cell(cgb));
    }
    println!("| **Total** | **{}** | **{}** |", cell(total[0]), cell(total[1]));
    failures
}
