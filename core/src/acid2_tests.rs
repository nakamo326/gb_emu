//! PPU の検証 ROM [dmg-acid2](https://github.com/mattcurrie/dmg-acid2) /
//! [cgb-acid2](https://github.com/mattcurrie/cgb-acid2) の画面を、配布元の正解画像と全画素比較する。
//!
//! 単体テストの参照レンダラは実装と同じ仕様の誤解をしうるため、第三者の正解で確かめる。

use crate::bootrom::Bootrom;
use crate::gameboy::GameBoy;
use crate::input::NullInput;
use crate::mmu::Mmu;
use crate::platform::{CartridgeBus, Display, NullAudio};

const WIDTH: usize = 160;

struct RomOnly(&'static [u8]);
impl CartridgeBus for RomOnly {
    fn read(&self, addr: u16) -> u8 {
        self.0.get(addr as usize).copied().unwrap_or(0xFF)
    }
    fn write(&mut self, _addr: u16, _val: u8) {}
}

#[derive(Default)]
struct LastFrame(Vec<u16>);
impl Display for LastFrame {
    fn draw(&mut self, buffer: &[u16]) {
        self.0 = buffer.to_vec();
    }
}

/// 両 ROM とも 10 フレーム表示した時点を比較の目安としている。初期化中の分を足して余裕を持たせる。
const FRAMES: usize = 20;

/// 画面に現れない色（RGB555 は 15bit なので最上位ビットは立たない）。
const UNDRAWN: u16 = 0xFFFF;

fn screen(rom: &'static [u8], exact: bool) -> Vec<u16> {
    let mmu = Mmu::new(Bootrom::disabled(), RomOnly(rom));
    let mut gb = GameBoy::new(mmu, LastFrame::default(), NullAudio, NullInput);
    for frame in 0..=FRAMES {
        if frame == FRAMES {
            // 塗り忘れた行があっても、起動直後の白画面が残って正しく見えてしまうため、
            // 比較するフレームの前に画面を消しておく
            gb.mmu_mut().ppu.fill_screen(UNDRAWN);
        }
        if exact {
            while !gb.step().frame_ready {}
        } else {
            while !gb.run_frame().frame_ready {}
        }
    }
    core::mem::take(&mut gb.display_mut().0)
}

fn decode_png(png: &[u8]) -> Vec<[u8; 3]> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    match info.color_type {
        png::ColorType::Rgb => buf.chunks(3).map(|c| [c[0], c[1], c[2]]).collect(),
        png::ColorType::Grayscale => buf.iter().map(|&v| [v; 3]).collect(),
        other => panic!("unexpected color type {other:?}"),
    }
}

fn check(name: &str, rom: &'static [u8], reference: &[u8], color: fn(u16) -> [u8; 3]) {
    let to_rgb = |c| if c == UNDRAWN { [0xFF, 0x00, 0xFF] } else { color(c) };
    let expected = decode_png(reference);
    for (mode, exact) in [("run_frame", false), ("step", true)] {
        let actual: Vec<[u8; 3]> = screen(rom, exact).into_iter().map(to_rgb).collect();
        assert_eq!(actual.len(), expected.len());
        let diff: Vec<usize> = (0..actual.len()).filter(|&i| actual[i] != expected[i]).collect();
        if let Some(&first) = diff.first() {
            let path = std::env::temp_dir().join(format!("{name}-{mode}.ppm"));
            let mut ppm = format!("P6 {WIDTH} {} 255\n", actual.len() / WIDTH).into_bytes();
            ppm.extend(actual.as_flattened());
            std::fs::write(&path, ppm).unwrap();
            panic!(
                "{name} ({mode}): {} 画素が不一致。最初は x={} y={} (actual {:02x?}, expected {:02x?})。画面: {}",
                diff.len(), first % WIDTH, first / WIDTH, actual[first], expected[first],
                path.display(),
            );
        }
    }
}

#[test]
fn dmg_acid2() {
    check(
        "dmg-acid2",
        include_bytes!("../testdata/acid2/dmg-acid2.gb"),
        include_bytes!("../testdata/acid2/dmg-acid2.png"),
        // 正解画像はグレースケールなので、緑系パレットの 4 色を明るい順に対応させる
        |c| match c {
            0x6BFC => [0xFF; 3],
            0x3B11 => [0xAA; 3],
            0x29A6 => [0x55; 3],
            0x1061 => [0x00; 3],
            _ => panic!("unexpected color {c:#06x}"),
        },
    );
}

#[test]
fn cgb_acid2() {
    check(
        "cgb-acid2",
        include_bytes!("../testdata/acid2/cgb-acid2.gbc"),
        include_bytes!("../testdata/acid2/cgb-acid2.png"),
        |c| [c, c >> 5, c >> 10].map(|v| ((v & 31) << 3 | (v & 31) >> 2) as u8),
    );
}
