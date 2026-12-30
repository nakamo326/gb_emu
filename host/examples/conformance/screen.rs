//! 画面で合否を判定する ROM の実行と、正解画像の読み込み。

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use gb_core::bootrom::Bootrom;
use gb_core::cartridge::{self, Cartridge};
use gb_core::gameboy::GameBoy;
use gb_core::input::{ButtonState, InputSource};
use gb_core::mmu::Mmu;
use gb_core::platform::{AudioSink, Display};

pub const WIDTH: usize = 160;
pub const HEIGHT: usize = 144;

#[derive(Default)]
struct LastFrame(Vec<u16>);
impl Display for LastFrame {
    fn draw(&mut self, buffer: &[u16]) {
        self.0 = buffer.to_vec();
    }
}

/// 音のサンプル。出力先には外から触れないため、共有して読む。
#[derive(Clone, Default)]
struct SharedAudio(Rc<RefCell<Vec<(f32, f32)>>>);
impl AudioSink for SharedAudio {
    fn push(&mut self, left: f32, right: f32) {
        self.0.borrow_mut().push((left, right));
    }
}

/// フレーム番号から押すボタンを決める入力。
struct Script {
    frame: usize,
    buttons: fn(usize) -> ButtonState,
}
impl InputSource for Script {
    fn poll(&mut self) -> ButtonState {
        self.frame += 1;
        (self.buttons)(self.frame)
    }
}

/// 最後のフレームの結果。
pub struct Output {
    /// RGB555 の画面
    pub screen: Vec<u16>,
    /// 音の波形が一定だったか
    pub silent: bool,
}

pub fn run(rom: Vec<u8>, frames: usize, buttons: fn(usize) -> ButtonState) -> Output {
    let ram = vec![0; cartridge::ram_size(&rom)];
    let mmu = Mmu::new(Bootrom::disabled(), Cartridge::new(rom, ram));
    let input = Script { frame: 0, buttons };
    let audio = SharedAudio::default();
    let mut gb = GameBoy::new(mmu, LastFrame::default(), audio.clone(), input);
    for _ in 0..frames {
        audio.0.borrow_mut().clear();
        while !gb.run_frame().frame_ready {}
    }
    let samples = audio.0.borrow();
    Output {
        screen: std::mem::take(&mut gb.display_mut().0),
        silent: samples.iter().all(|s| *s == samples[0]),
    }
}

pub fn read_png(path: &Path) -> Vec<[u8; 3]> {
    let file = std::fs::File::open(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let pixels: Vec<[u8; 3]> = buf[..info.buffer_size()]
        .chunks(info.color_type.samples())
        .map(|c| if c.len() < 3 { [c[0]; 3] } else { [c[0], c[1], c[2]] })
        .collect();
    assert_eq!(pixels.len(), WIDTH * HEIGHT, "{}", path.display());
    pixels
}

pub fn count_diff(screen: &[u16], expected: &[[u8; 3]], color: fn(u16) -> [u8; 3]) -> usize {
    screen.iter().zip(expected).filter(|&(&c, &e)| color(c) != e).count()
}

/// DMG の画面の色。正解画像はグレースケールなので、緑系パレットの 4 色を明るい順に対応させる。
pub fn dmg_color(c: u16) -> [u8; 3] {
    match c {
        0x6BFC => [0xFF; 3],
        0x3B11 => [0xAA; 3],
        0x29A6 => [0x55; 3],
        0x1061 => [0x00; 3],
        _ => panic!("unexpected color {c:#06x}"),
    }
}
