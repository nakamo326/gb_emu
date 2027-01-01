//! GB / GBC の ROM を内蔵 Flash へ、セーブを外部 RAM へ読み込む。

use core::fmt::Write as _;

use gb_core::cartridge::{has_battery, has_rtc, ram_size};

use crate::browser::Action;
use crate::card::{Card, FileKind, Path, SaveMap, SavedClock};
use crate::menu::{Console, Line, Ui};
use crate::rom_store::{self, RomFlash};

pub const FILES: FileKind =
    FileKind { extensions: &["gb", "gbc"], title: 0x134..0x144, none_found: "NO GB/GBC FILES" };

/// 選んだ ROM。中身は Flash に、セーブは渡された RAM にある。
pub struct Selected {
    pub rom_len: usize,
    pub save: Option<(SaveMap, Option<SavedClock>)>,
}

pub struct Gb<'a> {
    pub flash: &'a mut dyn RomFlash,
    /// 外部 RAM の最大の大きさ
    pub ram: &'a mut [u8],
    pub selected: Option<Selected>,
}

impl Console for Gb<'_> {
    fn files(&self) -> &'static FileKind {
        &FILES
    }

    fn last(&self) -> Option<Path> {
        rom_store::stored(self.flash).and_then(|(path, _)| Path::try_from(path).ok())
    }

    fn load(&mut self, ui: &mut Ui, card: &Card, path: &Path) -> bool {
        self.selected = self.start(ui, card, path);
        self.selected.is_some()
    }
}

impl Gb<'_> {
    /// ROM とセーブを読み込む。始められなければ理由を見せ、`None` を返す。
    fn start(&mut self, ui: &mut Ui, card: &Card, path: &Path) -> Option<Selected> {
        ui.clear("LOADING");
        let screen = &mut *ui.screen;
        let loaded = rom_store::load(card, path, self.flash, &mut |percent| {
            let mut line = Line::new();
            let _ = write!(line, "{percent}%");
            screen.text_line(2, &line, false);
        });
        let rom_len = match loaded {
            Ok(len) => len,
            Err(e) => {
                ui.message(e.message(), "A: BACK");
                ui.wait_key();
                return None;
            }
        };

        let rom = &self.flash.rom()[..rom_len];
        let ram = &mut self.ram[..ram_size(rom)];
        ram.fill(0);
        if !has_battery(rom) {
            return Some(Selected { rom_len, save: None });
        }
        match card.open_save(path, ram, has_rtc(rom)) {
            Ok(save) => Some(Selected { rom_len, save: Some(save) }),
            Err(e) => {
                ui.message(e.message(), "CANNOT SAVE");
                ui.screen.text_line(5, "START: PLAY ANYWAY", false);
                ui.screen.text_line(6, "B: BACK", false);
                loop {
                    match ui.wait_key() {
                        Action::Open => {
                            self.ram.fill(0);
                            return Some(Selected { rom_len, save: None });
                        }
                        Action::Back => return None,
                        _ => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::DeviceError;
    use crate::browser::{Entry, KeyRepeat};
    use crate::menu::{CardSlot, Menu, TextScreen};
    use crate::test_util::{FatKind, RamDisk, RamFlash, rom_with_title};
    use gb_core::input::{ButtonState, InputSource};

    #[derive(Default)]
    struct Screen {
        rows: Vec<(std::string::String, bool)>,
        /// これまでに選択中だった項目
        history: Vec<std::string::String>,
        /// これまでに出たエラー（一覧の 2 行目も混ざる）
        messages: Vec<std::string::String>,
    }

    const COLUMNS: usize = 20;
    const ROWS: usize = 13;

    impl TextScreen for Screen {
        fn size(&self) -> (usize, usize) {
            (COLUMNS, ROWS)
        }
        fn text_line(&mut self, row: usize, text: &str, inverted: bool) {
            self.rows.resize(ROWS, Default::default());
            self.rows[row] = (text.to_string(), inverted);
            if inverted {
                self.history.push(text.to_string());
            } else if row == 2 {
                self.messages.push(text.to_string());
            }
        }
    }

    /// 1 文字を 1 回の操作とみなし、押しては離す。
    struct Script(Vec<ButtonState>);

    impl Script {
        fn new(keys: &str) -> Self {
            let mut states: Vec<_> = keys
                .chars()
                .flat_map(|key| {
                    let mut b = ButtonState::default();
                    match key {
                        'u' => b.up = true,
                        'd' => b.down = true,
                        'r' => b.right = true,
                        'a' => b.a = true,
                        'b' => b.b = true,
                        _ => unreachable!(),
                    }
                    [b, ButtonState::default()]
                })
                .collect();
            states.reverse();
            Self(states)
        }
    }

    impl InputSource for Script {
        fn poll(&mut self) -> ButtonState {
            self.0.pop().expect("操作が足りず、始まらなかった")
        }
    }

    impl CardSlot for RamDisk {
        fn init(&mut self) -> Result<(), DeviceError> {
            // 1 回目だけカードがない
            if std::mem::take(&mut self.missing) { Err(DeviceError) } else { Ok(()) }
        }
    }

    fn run(disk: &mut RamDisk, flash: &mut RamFlash, keys: &str) -> (Selected, Screen, Vec<u8>) {
        let mut screen = Screen::default();
        let mut ram = vec![0xEE; 0x2_0000];
        let mut gb = Gb { flash, ram: &mut ram, selected: None };
        Menu {
            ui: Ui {
                screen: &mut screen,
                input: &mut Script::new(keys),
                wait_frame: &mut || {},
                keys: KeyRepeat::default(),
            },
            entries: &mut vec![Entry::EMPTY; 64],
        }
        .run(disk, &mut gb);
        let selected = gb.selected.unwrap();
        (selected, screen, ram)
    }

    fn battery_rom(title: &str) -> Vec<u8> {
        let mut rom = rom_with_title(title);
        (rom[0x147], rom[0x149]) = (0x1B, 0x02);
        rom[0x14D] = rom[0x134..=0x14C].iter().fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
        rom
    }

    fn disk() -> RamDisk {
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        disk.add("A.gb", &rom_with_title("A"));
        disk.add("B.gb", b"broken");
        disk.add("sub/C.gbc", &battery_rom("C"));
        disk.add("sub/C.sav", &[7; 0x2000]);
        disk
    }

    #[test]
    fn opens_folder_and_loads_rom_with_save() {
        let (mut disk, mut flash) = (disk(), RamFlash::new(1));
        let (selected, _, ram) = run(&mut disk, &mut flash, "aa");
        assert_eq!(selected.save.unwrap().0.lbas().len(), 16);
        assert!(ram[..0x2000].iter().all(|&b| b == 7));
        assert!(flash.rom()[..selected.rom_len] == battery_rom("C"));

        // 次は同じ ROM が選ばれた状態で始まり、戻ると出てきたフォルダーを指す
        disk.add("another/Z.gb", b"x");
        let (_, screen, _) = run(&mut disk, &mut flash, "bda");
        assert_eq!(screen.history, ["C", "/sub", "A"]);
    }

    #[test]
    fn errors_return_to_the_list() {
        let (mut disk, mut flash) = (disk(), RamFlash::new(1));
        disk.missing = true;
        // カードなし → 再試行 → 壊れた ROM → 戻る → A.gb
        let (selected, screen, _) = run(&mut disk, &mut flash, "auaaua");
        assert!(selected.save.is_none(), "電池がなければセーブは作らない");
        for message in ["NO SD CARD", "NOT A GB ROM"] {
            assert!(screen.messages.iter().any(|s| s == message), "{message}");
        }
    }

    #[test]
    fn full_card_asks_before_playing_without_a_save() {
        let (mut disk, mut flash) = (RamDisk::formatted(FatKind::Fat16), RamFlash::new(1));
        disk.add("A.gb", &battery_rom("A"));
        disk.fill();
        let (selected, screen, ram) = run(&mut disk, &mut flash, "abaa");
        assert!(selected.save.is_none());
        assert_eq!(screen.messages.iter().filter(|s| *s == "SD CARD FULL").count(), 2);
        assert!(ram[..0x2000].iter().all(|&b| b == 0));
    }
}
