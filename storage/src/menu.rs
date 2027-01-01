//! 起動時の ROM 選択画面。

use core::fmt::Write as _;

use gb_core::cartridge::{has_battery, has_rtc, ram_size};
use gb_core::input::InputSource;
use heapless::String;

use crate::block::{BlockDevice, DeviceError};
use crate::browser::{Action, Cursor, Entry, KeyRepeat};
use crate::card::{Card, CardError, Path, SaveMap, SavedClock};
use crate::rom_store::{self, RomFlash};

/// 240×240 の画面に、12×18 の文字を並べたときの桁数と行数。
pub const TEXT_COLUMNS: usize = 20;
pub const TEXT_ROWS: usize = 13;

/// 行単位で文字を出す画面。
pub trait TextScreen {
    /// 行全体を書き換える。長すぎる分は切り捨てる。`inverted` は白地に黒。
    fn text_line(&mut self, row: usize, text: &str, inverted: bool);
}

/// 差し替えられるカードのスロット。
pub trait CardSlot: BlockDevice {
    /// 挿さっているカードを使えるようにする。差し替えた後は呼び直す。
    fn init(&mut self) -> Result<(), DeviceError>;
}

/// 見出しと、選択中の名前の全体を出す 2 行を除いた行数。
const LIST_ROWS: usize = TEXT_ROWS - 3;

/// 選んだ ROM。中身は Flash に、セーブは渡された RAM にある。
pub struct Selected {
    pub rom_len: usize,
    pub save: Option<(SaveMap, Option<SavedClock>)>,
}

pub struct Menu<'a> {
    pub screen: &'a mut dyn TextScreen,
    pub input: &'a mut dyn InputSource,
    /// 1/60 秒待つ
    pub wait_frame: &'a mut dyn FnMut(),
    pub entries: &'a mut [Entry],
    /// 外部 RAM の最大の大きさ
    pub ram: &'a mut [u8],
    pub keys: KeyRepeat,
}

type Line = String<TEXT_COLUMNS>;

impl Menu<'_> {
    /// ROM が選ばれ、始められるようになるまで戻らない。
    #[inline(never)]
    pub fn run(&mut self, sd: &mut dyn CardSlot, flash: &mut dyn RomFlash) -> Selected {
        loop {
            let error = match sd.init() {
                Err(_) => "NO SD CARD",
                Ok(()) => match self.browse(sd, flash) {
                    Ok(selected) => return selected,
                    Err(e) => e.message(),
                },
            };
            self.message(error, "A: RETRY");
            while self.wait_key() != Action::Open {}
        }
    }

    fn browse(
        &mut self,
        device: &mut dyn BlockDevice,
        flash: &mut dyn RomFlash,
    ) -> Result<Selected, CardError> {
        let card = Card::mount(device)?;
        // 前回の ROM を選んだ状態で始める
        let last = rom_store::stored(flash).and_then(|(path, _)| Path::try_from(path).ok());
        let (mut dir, last_name) = split_owned(last.as_deref().unwrap_or(""));
        let mut len = match card.list(&dir, self.entries) {
            Ok(len) => len,
            Err(CardError::Device) => return Err(CardError::Device),
            Err(_) => {
                dir.clear();
                card.list(&dir, self.entries)?
            }
        };
        let ordinal = card.ordinal_of(&dir, &last_name)?;
        let selected = self.entries[..len].iter().position(|e| Some(e.ordinal()) == ordinal);
        let mut cursor = Cursor::new(selected.unwrap_or(0), len, LIST_ROWS);

        loop {
            self.draw(&dir, len, cursor);
            match self.wait_key() {
                Action::Up => cursor.move_by(-1, len, LIST_ROWS),
                Action::Down => cursor.move_by(1, len, LIST_ROWS),
                Action::PageUp => cursor.move_by(-(LIST_ROWS as isize), len, LIST_ROWS),
                Action::PageDown => cursor.move_by(LIST_ROWS as isize, len, LIST_ROWS),
                Action::Back => {
                    if !dir.is_empty() {
                        let (parent, name) = split_owned(&dir);
                        len = card.list(&parent, self.entries)?;
                        let ordinal = card.ordinal_of(&parent, &name)?;
                        let from = self.entries[..len].iter().position(|e| Some(e.ordinal()) == ordinal);
                        cursor = Cursor::new(from.unwrap_or(0), len, LIST_ROWS);
                        dir = parent;
                    }
                }
                Action::Open if len == 0 => {}
                Action::Open => {
                    let entry = self.entries[cursor.selected];
                    let path = card.path_of(&dir, &entry)?;
                    if entry.is_dir() {
                        len = card.list(&path, self.entries)?;
                        dir = path;
                        cursor = Cursor::default();
                    } else if let Some(selected) = self.start(&card, &path, flash) {
                        card.unmount()?;
                        return Ok(selected);
                    }
                }
            }
        }
    }

    /// ROM とセーブを読み込む。始められなければ理由を見せ、`None` を返す。
    fn start(
        &mut self,
        card: &Card,
        path: &Path,
        flash: &mut dyn RomFlash,
    ) -> Option<Selected> {
        self.clear("LOADING");
        let screen = &mut *self.screen;
        let loaded = rom_store::load(card, path, flash, &mut |percent| {
            let mut line = Line::new();
            let _ = write!(line, "{percent}%");
            screen.text_line(2, &line, false);
        });
        let rom_len = match loaded {
            Ok(len) => len,
            Err(e) => {
                self.message(e.message(), "A: BACK");
                self.wait_key();
                return None;
            }
        };

        let rom = &flash.rom()[..rom_len];
        let ram = &mut self.ram[..ram_size(rom)];
        ram.fill(0);
        if !has_battery(rom) {
            return Some(Selected { rom_len, save: None });
        }
        match card.open_save(path, ram, has_rtc(rom)) {
            Ok(save) => Some(Selected { rom_len, save: Some(save) }),
            Err(e) => {
                self.message(e.message(), "CANNOT SAVE");
                self.screen.text_line(5, "START: PLAY ANYWAY", false);
                self.screen.text_line(6, "B: BACK", false);
                loop {
                    match self.wait_key() {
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

    fn draw(&mut self, dir: &str, len: usize, cursor: Cursor) {
        let title = if dir.is_empty() { "SD CARD" } else { dir };
        let mut line = Line::new();
        for c in title.chars().take(TEXT_COLUMNS) {
            let _ = line.push(if c.is_ascii() { c } else { '?' });
        }
        self.screen.text_line(0, &line, false);

        for row in 0..LIST_ROWS {
            let index = cursor.top + row;
            line.clear();
            if len == 0 && row == 0 {
                let _ = line.push_str("NO GB/GBC FILES");
            } else if index < len {
                let entry = &self.entries[index];
                let prefix = if entry.is_dir() { "/" } else { "" };
                for c in prefix.chars().chain(entry.label().chars()).take(TEXT_COLUMNS) {
                    let _ = line.push(c);
                }
            }
            self.screen.text_line(1 + row, &line, len > 0 && index == cursor.selected);
        }

        // 一覧で切れる長い名前も、版の違いなどが分かるようにする
        let label = if len > 0 { self.entries[cursor.selected].label() } else { "" };
        let (first, second) = label.split_at(label.len().min(TEXT_COLUMNS));
        self.screen.text_line(TEXT_ROWS - 2, first, false);
        self.screen.text_line(TEXT_ROWS - 1, second, false);
    }

    fn clear(&mut self, title: &str) {
        self.screen.text_line(0, title, false);
        for row in 1..TEXT_ROWS {
            self.screen.text_line(row, "", false);
        }
    }

    fn message(&mut self, first: &str, second: &str) {
        self.clear("");
        self.screen.text_line(2, first, false);
        self.screen.text_line(4, second, false);
    }

    /// 次の操作を待つ。
    fn wait_key(&mut self) -> Action {
        loop {
            if let Some(action) = self.keys.update(&self.input.poll()) {
                return action;
            }
            (self.wait_frame)();
        }
    }
}

fn split_owned(path: &str) -> (Path, Path) {
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    // 元の長さを超えないので、必ず入る
    (Path::try_from(dir).unwrap_or_default(), Path::try_from(name).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{FatKind, RamDisk, RamFlash, rom_with_title};
    use gb_core::input::ButtonState;

    #[derive(Default)]
    struct Screen {
        rows: Vec<(std::string::String, bool)>,
        /// これまでに選択中だった項目
        history: Vec<std::string::String>,
        /// これまでに出たエラー（一覧の 2 行目も混ざる）
        messages: Vec<std::string::String>,
    }

    impl TextScreen for Screen {
        fn text_line(&mut self, row: usize, text: &str, inverted: bool) {
            self.rows.resize(TEXT_ROWS, Default::default());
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
        let selected = Menu {
            screen: &mut screen,
            input: &mut Script::new(keys),
            wait_frame: &mut || {},
            entries: &mut vec![Entry::EMPTY; 64],
            ram: &mut ram,
            keys: KeyRepeat::default(),
        }
        .run(disk, flash);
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
