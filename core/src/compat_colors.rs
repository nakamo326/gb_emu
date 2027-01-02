//! GB 専用カセットを GBC で動かしたときの配色。
//!
//! GBC の BootROM は、任天堂が発売したカセットだけをタイトルで見分けて配色を選び、ほかはすべて同じ配色にする
//! ([Pan Docs](https://gbdev.io/pandocs/Power_Up_Sequence.html#compatibility-palettes))。
//! 起動時のボタン操作で配色を変える機能はない。
//!
//! 表は [SameBoy] の `BootROMs/cgb_boot.asm` から移した (Expat License、全文は `core/LICENSE-SameBoy`)。
//!
//! [SameBoy]: https://github.com/LIJI32/SameBoy

use crate::platform::CartridgeBus;

/// GB モードの 3 つのパレットに割り当てる RGB555 の色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompatColors {
    pub bg: [u16; 4],
    /// OBP0、OBP1 の順
    pub obj: [[u16; 4]; 2],
}

impl CompatColors {
    /// カセットのヘッダから、GBC と同じ規則で選ぶ。
    pub fn for_cart(cart: &impl CartridgeBus) -> Self {
        let [obp0, obp1, bg] = COMBINATIONS[combination(cart)].map(|start| {
            let start = start as usize;
            core::array::from_fn(|i| COLORS[start + i])
        });
        Self { bg, obj: [obp0, obp1] }
    }
}

fn combination(cart: &impl CartridgeBus) -> usize {
    let by_nintendo = match cart.read(0x014B) {
        0x33 => [cart.read(0x0144), cart.read(0x0145)] == *b"01",
        code => code == 0x01,
    };
    if !by_nintendo {
        return 0;
    }
    let sum = (0x0134..=0x0143).fold(0u8, |sum, addr| sum.wrapping_add(cart.read(addr)));
    let letter = cart.read(0x0137);
    let by_title = BY_TITLE.iter().find(|e| e.0 == sum).map(|e| e.1);
    let by_letter = || BY_TITLE_AND_LETTER.iter().find(|e| (e.0, e.1) == (sum, letter)).map(|e| e.2);
    by_title.or_else(by_letter).unwrap_or(0) as usize
}

/// タイトルの合計だけで決まるもの: (タイトル 16 バイトの合計, 組み合わせの番号)
const BY_TITLE: [(u8, u8); 65] = [
    (0x00, 0), // Default
    (0x88, 4), // ALLEY WAY
    (0x16, 5), // YAKUMAN
    (0x36, 35), // BASEBALL, (Game and Watch 2)
    (0xD1, 34), // TENNIS
    (0xDB, 3), // TETRIS
    (0xF2, 31), // QIX
    (0x3C, 15), // DR.MARIO
    (0x8C, 10), // RADARMISSION
    (0x92, 5), // F1RACE
    (0x3D, 19), // YOSSY NO TAMAGO
    (0x5C, 36),
    (0x58, 7), // X
    (0xC9, 37), // MARIOLAND2
    (0x3E, 30), // YOSSY NO COOKIE
    (0x70, 44), // ZELDA
    (0x1D, 21),
    (0x59, 32),
    (0x69, 31), // TETRIS FLASH
    (0x19, 20), // DONKEY KONG
    (0x35, 5), // MARIO'S PICROSS
    (0xA8, 33),
    (0x14, 13), // POKEMON RED, (GAMEBOYCAMERA G)
    (0xAA, 14), // POKEMON GREEN
    (0x75, 5), // PICROSS 2
    (0x95, 29), // YOSSY NO PANEPON
    (0x99, 5), // KIRAKIRA KIDS
    (0x34, 18), // GAMEBOY GALLERY
    (0x6F, 9), // POCKETCAMERA
    (0x15, 3),
    (0xFF, 2), // BALLOON KID
    (0x97, 26), // KINGOFTHEZOO
    (0x4B, 25), // DMG FOOTBALL
    (0x90, 25), // WORLD CUP
    (0x17, 41), // OTHELLO
    (0x10, 42), // SUPER RC PRO-AM
    (0x39, 26), // DYNABLASTER
    (0xF7, 45), // BOY AND BLOB GB2
    (0xF6, 42), // MEGAMAN
    (0xA2, 45), // STAR WARS-NOA
    (0x49, 36),
    (0x4E, 38), // WAVERACE
    (0x43, 26),
    (0x68, 42), // LOLO2
    (0xE0, 30), // YOSHI'S COOKIE
    (0x8B, 41), // MYSTIC QUEST
    (0xF0, 34),
    (0xCE, 34), // TOPRANKINGTENNIS
    (0x0C, 5), // MANSELL
    (0x29, 42), // MEGAMAN3
    (0xE8, 6), // SPACE INVADERS
    (0xB7, 5), // GAME&WATCH
    (0x86, 33), // DONKEYKONGLAND95
    (0x9A, 25), // ASTEROIDS/MISCMD
    (0x52, 42), // STREET FIGHTER 2
    (0x01, 42), // DEFENDER/JOUST
    (0x9D, 40), // KILLERINSTINCT95
    (0x71, 2), // TETRIS BLAST
    (0x9C, 16), // PINOCCHIO
    (0xBD, 25),
    (0x5D, 42), // BA.TOSHINDEN
    (0x6D, 42), // NETTOU KOF 95
    (0x67, 5),
    (0x3F, 0), // TETRIS PLUS
    (0x6B, 39), // DONKEYKONGLAND 3
];

/// 合計が重なるタイトルは 4 文字目で見分ける: (タイトルの合計, 4 文字目, 組み合わせの番号)
const BY_TITLE_AND_LETTER: [(u8, u8, u8); 29] = [
    (0xB3, b'B', 36),
    (0x46, b'E', 22), // SUPER MARIOLAND
    (0x28, b'F', 25), // GOLF
    (0xA5, b'A', 6), // SOLARSTRIKER
    (0xC6, b'A', 32), // GBWARS
    (0xD3, b'R', 12), // KAERUNOTAMENI
    (0x27, b'B', 36),
    (0x61, b'E', 11), // POKEMON BLUE
    (0x18, b'K', 39), // DONKEYKONGLAND
    (0x66, b'E', 18), // GAMEBOY GALLERY2
    (0x6A, b'K', 39), // DONKEYKONGLAND 2
    (0xBF, b' ', 24), // KID ICARUS
    (0x0D, b'R', 31), // TETRIS2
    (0xF4, b'-', 50),
    (0xB3, b'U', 17), // MOGURANYA
    (0x46, b'R', 46),
    (0x28, b'A', 6), // GALAGA&GALAXIAN
    (0xA5, b'R', 27), // BT2RAGNAROKWORLD
    (0xC6, b' ', 0), // KEN GRIFFEY JR
    (0xD3, b'I', 47),
    (0x27, b'N', 41), // MAGNETIC SOCCER
    (0x61, b'A', 41), // VEGAS STAKES
    (0x18, b'I', 0),
    (0x66, b'L', 0), // MILLI/CENTI/PEDE
    (0x6A, b'I', 19), // MARIO & YOSHI
    (0xBF, b'C', 34), // SOCCER
    (0x0D, b'E', 23), // POKEBOM
    (0xF4, b' ', 18), // G&W GALLERY
    (0xB3, b'R', 29), // TETRIS ATTACK
];

/// 配色の組み合わせ: `COLORS` のうち (OBP0, OBP1, BG) が始まる位置。
/// 22、34、35、36 は 4 色の区切りからずれた位置を使う。
const COMBINATIONS: [[u8; 3]; 51] = [
    [16, 16, 116], // 0
    [72, 72, 72], // 1
    [80, 80, 80], // 2
    [96, 96, 96], // 3
    [36, 36, 36], // 4
    [0, 0, 0], // 5
    [108, 108, 108], // 6
    [20, 20, 20], // 7
    [48, 48, 48], // 8
    [104, 104, 104], // 9
    [64, 32, 32], // 10
    [16, 112, 112], // 11
    [16, 8, 8], // 12
    [12, 16, 16], // 13
    [16, 116, 116], // 14
    [112, 16, 112], // 15
    [8, 68, 8], // 16
    [64, 64, 32], // 17
    [16, 16, 28], // 18
    [16, 16, 72], // 19
    [16, 16, 80], // 20
    [76, 76, 36], // 21
    [15, 15, 44], // 22
    [68, 68, 8], // 23
    [16, 16, 8], // 24
    [16, 16, 12], // 25
    [112, 112, 0], // 26
    [12, 12, 0], // 27
    [0, 0, 4], // 28
    [72, 88, 72], // 29
    [80, 88, 80], // 30
    [96, 88, 96], // 31
    [64, 88, 32], // 32
    [68, 16, 52], // 33
    [111, 0, 56], // 34
    [111, 16, 60], // 35
    [76, 91, 36], // 36
    [64, 112, 40], // 37
    [16, 92, 112], // 38
    [68, 88, 8], // 39
    [16, 0, 8], // 40
    [16, 112, 12], // 41
    [112, 12, 0], // 42
    [12, 112, 16], // 43
    [84, 112, 16], // 44
    [12, 112, 0], // 45
    [100, 12, 112], // 46
    [0, 112, 32], // 47
    [16, 12, 112], // 48
    [112, 12, 24], // 49
    [16, 112, 116], // 50
];

/// RGB555 の色
#[rustfmt::skip]
const COLORS: [u16; 120] = [
    0x7FFF, 0x32BF, 0x00D0, 0x0000,
    0x639F, 0x4279, 0x15B0, 0x04CB,
    0x7FFF, 0x6E31, 0x454A, 0x0000,
    0x7FFF, 0x1BEF, 0x0200, 0x0000,
    0x7FFF, 0x421F, 0x1CF2, 0x0000,
    0x7FFF, 0x5294, 0x294A, 0x0000,
    0x7FFF, 0x03FF, 0x012F, 0x0000,
    0x7FFF, 0x03EF, 0x01D6, 0x0000,
    0x7FFF, 0x42B5, 0x3DC8, 0x0000,
    0x7E74, 0x03FF, 0x0180, 0x0000,
    0x67FF, 0x77AC, 0x1A13, 0x2D6B,
    0x7ED6, 0x4BFF, 0x2175, 0x0000,
    0x53FF, 0x4A5F, 0x7E52, 0x0000,
    0x4FFF, 0x7ED2, 0x3A4C, 0x1CE0,
    0x03ED, 0x7FFF, 0x255F, 0x0000,
    0x036A, 0x021F, 0x03FF, 0x7FFF,
    0x7FFF, 0x01DF, 0x0112, 0x0000,
    0x231F, 0x035F, 0x00F2, 0x0009,
    0x7FFF, 0x03EA, 0x011F, 0x0000,
    0x299F, 0x001A, 0x000C, 0x0000,
    0x7FFF, 0x027F, 0x001F, 0x0000,
    0x7FFF, 0x03E0, 0x0206, 0x0120,
    0x7FFF, 0x7EEB, 0x001F, 0x7C00,
    0x7FFF, 0x3FFF, 0x7E00, 0x001F,
    0x7FFF, 0x03FF, 0x001F, 0x0000,
    0x03FF, 0x001F, 0x000C, 0x0000,
    0x7FFF, 0x033F, 0x0193, 0x0000,
    0x0000, 0x4200, 0x037F, 0x7FFF,
    0x7FFF, 0x7E8C, 0x7C00, 0x0000,
    0x7FFF, 0x1BEF, 0x6180, 0x0000,
];

#[cfg(test)]
mod tests {
    use super::*;

    struct Header([u8; 0x150]);
    impl CartridgeBus for Header {
        fn read(&self, addr: u16) -> u8 {
            self.0[addr as usize]
        }
        fn write(&mut self, _: u16, _: u8) {}
    }

    fn header(title: &str, old_licensee: u8, new_licensee: &[u8; 2]) -> Header {
        let mut rom = [0; 0x150];
        rom[0x134..][..title.len()].copy_from_slice(title.as_bytes());
        rom[0x144..0x146].copy_from_slice(new_licensee);
        rom[0x14B] = old_licensee;
        Header(rom)
    }

    #[test]
    fn nintendo_titles_select_their_own_colors() {
        for (title, expected) in [
            ("TETRIS", 3),
            ("ZELDA", 44),
            ("SUPER MARIOLAND", 22),
            ("POKEMON RED", 13),
            ("POKEMON GREEN", 14),
            ("SUPERDONKEYKONG ", 33),
            // 合計が同じで、4 文字目だけが違う
            ("POKEMON BLUE", 11),
            ("VEGAS STAKES", 41),
            ("NO SUCH GAME", 0),
        ] {
            assert_eq!(combination(&header(title, 0x01, b"\0\0")), expected, "{title}");
            assert_eq!(combination(&header(title, 0x33, b"01")), expected, "{title}");
        }
    }

    #[test]
    fn other_publishers_share_the_default_colors() {
        for (old, new) in [(0x08, b"01"), (0x33, b"08"), (0x00, b"\0\0")] {
            assert_eq!(combination(&header("TETRIS", old, new)), 0);
        }
        let colors = CompatColors::for_cart(&header("TETRIS", 0x08, b"\0\0"));
        assert_eq!(colors.bg, [0x7FFF, 0x1BEF, 0x6180, 0x0000]);
        assert_eq!(colors.obj, [[0x7FFF, 0x421F, 0x1CF2, 0x0000]; 2]);
    }

    /// 4 色の区切りからずれた組み合わせも、BG・OBP0・OBP1 に正しく割り当てられること。
    #[test]
    fn colors_are_assigned_to_each_palette() {
        let colors = CompatColors::for_cart(&header("TENNIS", 0x01, b"\0\0"));
        assert_eq!(colors.bg, [0x03ED, 0x7FFF, 0x255F, 0x0000]);
        assert_eq!(colors.obj[0], [0x7FFF, 0x7FFF, 0x7E8C, 0x7C00]);
        assert_eq!(colors.obj[1], [0x7FFF, 0x32BF, 0x00D0, 0x0000]);
    }

    #[test]
    fn every_entry_points_to_existing_colors() {
        let ids = BY_TITLE.iter().map(|e| e.1).chain(BY_TITLE_AND_LETTER.iter().map(|e| e.2));
        assert!(ids.max().unwrap() < COMBINATIONS.len() as u8);
        assert!(COMBINATIONS.as_flattened().iter().all(|&c| c as usize + 4 <= COLORS.len()));
    }
}
