//! 起動時の文字の画面と、ROM の選択。

use gba_core::ppu::{HEIGHT, ScanlineSink, WIDTH};
use gba_storage::{RomEntry, RomList};

use crate::display::font;
use crate::gba_display::GbaDmaDisplay;

const CELL_W: usize = font::WIDTH + 1;
const ROW_H: usize = 10;
const ROWS: usize = HEIGHT / ROW_H;
/// 選択画面で一度に見せる ROM の数。1 行目は見出し
const VISIBLE: usize = ROWS - 2;

/// KEYINPUT の A
const A: u16 = 1 << 0;

const BLACK: u16 = 0;
const WHITE: u16 = 0xFFFF;

/// 画面いっぱいに文字を出す。`row` は行の文字列と、反転するかを返す。
#[inline(never)]
#[unsafe(link_section = ".xip.boot")]
fn draw<'a>(display: &mut GbaDmaDisplay, row: &dyn Fn(usize) -> (&'a str, bool)) {
    for y in 0..HEIGHT {
        let (text, inverted) = row(y / ROW_H);
        let (ink, paper) = if inverted { (BLACK, WHITE) } else { (WHITE, BLACK) };
        let mut line = [paper; WIDTH];
        // 行の上に 1 ドット空ける
        let glyph_y = (y % ROW_H).wrapping_sub(1);
        if glyph_y < font::HEIGHT {
            for (cell, c) in line.chunks_exact_mut(CELL_W).skip(1).zip(text.bytes()) {
                let bits = font::glyph(c.to_ascii_uppercase())[glyph_y];
                for (x, px) in cell[..font::WIDTH].iter_mut().enumerate() {
                    if bits >> (font::WIDTH - 1 - x) & 1 != 0 {
                        *px = ink;
                    }
                }
            }
        }
        display.on_scanline(y, &line);
    }
}

#[inline(never)]
#[unsafe(link_section = ".xip.boot")]
pub fn message(display: &mut GbaDmaDisplay, lines: &[&str]) {
    draw(display, &|row| (row.checked_sub(1).and_then(|i| lines.get(i)).copied().unwrap_or(""), false));
}

/// A が押されるまで待つ
#[inline(never)]
#[unsafe(link_section = ".xip.boot")]
pub fn wait_for_a(keys: &mut dyn FnMut() -> u16) {
    while keys() & A != 0 {}
    while keys() & A == 0 {}
}

/// 十字キーと A で ROM を選ばせる。`keys` は 1 フレーム待ってから、GBA の並びのキーを返す。
#[inline(never)]
#[unsafe(link_section = ".xip.boot")]
pub fn choose_rom(display: &mut GbaDmaDisplay, roms: &RomList, keys: &mut dyn FnMut() -> u16) -> RomEntry {
    const START: u16 = 1 << 3;
    const RIGHT: u16 = 1 << 4;
    const LEFT: u16 = 1 << 5;
    const UP: u16 = 1 << 6;
    const DOWN: u16 = 1 << 7;
    /// 押し続けたときに、繰り返し始めるまでと、繰り返す間隔 (フレーム)
    const REPEAT_DELAY: u32 = 24;
    const REPEAT_INTERVAL: u32 = 4;

    let last = roms.len() - 1;
    let mut selected = 0;
    // 電源を入れたときから押されているボタンでは選ばない
    let mut held = !0;
    let mut held_frames = 0;
    let mut redraw = true;
    loop {
        if redraw {
            let page = selected / VISIBLE * VISIBLE;
            draw(display, &|row| match row.checked_sub(2) {
                None => (if row == 0 { "SELECT ROM  A: START" } else { "" }, false),
                Some(i) => (roms.get(page + i).map_or("", |rom| rom.label()), page + i == selected),
            });
        }
        let now = keys();
        held_frames = if now == held { held_frames + 1 } else { 0 };
        let repeats = held_frames >= REPEAT_DELAY && (held_frames - REPEAT_DELAY) % REPEAT_INTERVAL == 0;
        let pressed = now & !held;
        held = now;
        if pressed & (A | START) != 0 {
            return *roms.get(selected).unwrap();
        }
        let before = selected;
        let moved = if repeats { now } else { pressed };
        if moved & UP != 0 {
            selected = selected.saturating_sub(1);
        } else if moved & DOWN != 0 {
            selected = (selected + 1).min(last);
        } else if moved & LEFT != 0 {
            selected = selected.saturating_sub(VISIBLE);
        } else if moved & RIGHT != 0 {
            selected = (selected + VISIBLE).min(last);
        }
        redraw = selected != before;
    }
}
