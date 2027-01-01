//! 起動時の文字の画面。

use gb_storage::menu::{MAX_COLUMNS, TextScreen};
use gba_core::ppu::{HEIGHT, ScanlineSink, WIDTH};

use crate::display::font;
use crate::gba_display::GbaDmaDisplay;

const CELL_W: usize = font::WIDTH + 1;
const ROW_H: usize = 10;
const COLUMNS: usize = WIDTH / CELL_W;
const ROWS: usize = HEIGHT / ROW_H;
const _: () = assert!(COLUMNS <= MAX_COLUMNS);

const BLACK: u16 = 0;
const WHITE: u16 = 0xFFFF;

/// 画面は上の行から順にしか送れないので、文字を溜めておき、[`TextScreen::show`] で全体を送る。
pub struct GbaTextScreen<'a> {
    display: &'a mut GbaDmaDisplay,
    rows: [([u8; COLUMNS], bool); ROWS],
}

impl<'a> GbaTextScreen<'a> {
    pub fn new(display: &'a mut GbaDmaDisplay) -> Self {
        Self { display, rows: [([b' '; COLUMNS], false); ROWS] }
    }
}

impl TextScreen for GbaTextScreen<'_> {
    fn size(&self) -> (usize, usize) {
        (COLUMNS, ROWS)
    }

    #[inline(never)]
    #[unsafe(link_section = ".xip.boot")]
    fn text_line(&mut self, row: usize, text: &str, inverted: bool) {
        let mut line = [b' '; COLUMNS];
        for (to, from) in line.iter_mut().zip(text.bytes()) {
            *to = from;
        }
        self.rows[row] = (line, inverted);
    }

    #[inline(never)]
    #[unsafe(link_section = ".xip.boot")]
    fn show(&mut self) {
        for y in 0..HEIGHT {
            let (text, inverted) = &self.rows[y / ROW_H];
            let (ink, paper) = if *inverted { (BLACK, WHITE) } else { (WHITE, BLACK) };
            let mut line = [paper; WIDTH];
            // 行の上に 1 ドット空ける
            let glyph_y = (y % ROW_H).wrapping_sub(1);
            if glyph_y < font::HEIGHT {
                for (cell, &c) in line.chunks_exact_mut(CELL_W).zip(text) {
                    let bits = font::glyph(c)[glyph_y];
                    for (x, pixel) in cell[..font::WIDTH].iter_mut().enumerate() {
                        if bits >> (font::WIDTH - 1 - x) & 1 != 0 {
                            *pixel = ink;
                        }
                    }
                }
            }
            self.display.on_scanline(y, &line);
        }
    }
}
