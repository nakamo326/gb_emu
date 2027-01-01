//! 起動時の ROM 選択画面。機種ごとに違う部分は [`Console`] に任せる。

use gb_core::input::InputSource;
use heapless::String;

use crate::block::{BlockDevice, DeviceError};
use crate::browser::{Action, Cursor, Entry, KeyRepeat};
use crate::card::{Card, CardError, FileKind, Path};

/// 画面の桁数の上限。
pub const MAX_COLUMNS: usize = Entry::MAX_LABEL;

/// 行単位で文字を出す画面。
pub trait TextScreen {
    /// 桁数と行数。桁数は 20 から [`MAX_COLUMNS`] まで。
    fn size(&self) -> (usize, usize);
    /// 行全体を書き換える。長すぎる分は切り捨てる。`inverted` は白地に黒。
    fn text_line(&mut self, row: usize, text: &str, inverted: bool);
    /// 書き換えた行を画面に出す。[`TextScreen::text_line`] ですぐ出る画面では何もしなくてよい。
    fn show(&mut self) {}
}

/// 差し替えられるカードのスロット。
pub trait CardSlot: BlockDevice {
    /// 挿さっているカードを使えるようにする。差し替えた後は呼び直す。
    fn init(&mut self) -> Result<(), DeviceError>;
}

/// ROM を動かす機種。
///
/// [`Menu`] が型引数でなく `dyn` で受け取るのは、Teensy でこのクレートごとサイズ優先にコンパイルするため。
pub trait Console {
    /// 一覧に出すファイル
    fn files(&self) -> &'static FileKind;
    /// 最初に選んでおく ROM のパス
    fn last(&self) -> Option<Path>;
    /// カードを使わずに始められる ROM があるか。あれば、選ぶものがないときは一覧を出さない。
    fn has_builtin_rom(&self) -> bool {
        false
    }
    /// `path` の ROM とセーブを読み込む。始められなければ理由を見せ、false を返す。
    fn load(&mut self, ui: &mut Ui, card: &Card, path: &Path) -> bool;
}

/// 画面とボタン。
pub struct Ui<'a> {
    pub screen: &'a mut dyn TextScreen,
    pub input: &'a mut dyn InputSource,
    /// 1/60 秒待つ
    pub wait_frame: &'a mut dyn FnMut(),
    pub keys: KeyRepeat,
}

pub struct Menu<'a> {
    pub ui: Ui<'a>,
    pub entries: &'a mut [Entry],
}

const BUILTIN: &str = "B: BUILT-IN ROM";

pub(crate) type Line = String<MAX_COLUMNS>;

impl Menu<'_> {
    /// 見出しと、選択中の名前の全体を出す 2 行を除いた行数。
    fn list_rows(&self) -> usize {
        self.ui.screen.size().1 - 3
    }

    /// ROM が選ばれ、始められるようになるまで戻らない。カードの ROM を使わないことにしたら false を返す。
    #[inline(never)]
    pub fn run(&mut self, sd: &mut dyn CardSlot, console: &mut dyn Console) -> bool {
        loop {
            let error = match sd.init() {
                Err(_) => "NO SD CARD",
                Ok(()) => match self.browse(sd, console) {
                    Ok(started) => return started,
                    Err(e) => e.message(),
                },
            };
            self.ui.message(error, "A: RETRY");
            if console.has_builtin_rom() {
                self.ui.screen.text_line(5, BUILTIN, false);
            }
            loop {
                match self.ui.wait_key() {
                    Action::Open => break,
                    Action::Back if console.has_builtin_rom() => return false,
                    _ => {}
                }
            }
        }
    }

    fn browse(
        &mut self,
        device: &mut dyn BlockDevice,
        console: &mut dyn Console,
    ) -> Result<bool, CardError> {
        let (files, rows) = (console.files(), self.list_rows());
        let card = Card::mount(device)?;
        // 前回の ROM を選んだ状態で始める
        let last = console.last();
        let (mut dir, last_name) = split_owned(last.as_deref().unwrap_or(""));
        let mut len = match card.list(&dir, files, self.entries) {
            Ok(len) => len,
            Err(CardError::Device) => return Err(CardError::Device),
            Err(_) => {
                dir.clear();
                card.list(&dir, files, self.entries)?
            }
        };
        let ordinal = card.ordinal_of(&dir, &last_name)?;
        let selected = self.entries[..len].iter().position(|e| Some(e.ordinal()) == ordinal);
        let mut cursor = Cursor::new(selected.unwrap_or(0), len, rows);

        if console.has_builtin_rom() {
            match &self.entries[..len] {
                [] => return card.unmount().map(|()| false),
                [rom] if !rom.is_dir() => {
                    let path = card.path_of(&dir, rom)?;
                    if console.load(&mut self.ui, &card, &path) {
                        return card.unmount().map(|()| true);
                    }
                }
                _ => {}
            }
        }

        loop {
            self.draw(console, &dir, len, cursor);
            match self.ui.wait_key() {
                Action::Up => cursor.move_by(-1, len, rows),
                Action::Down => cursor.move_by(1, len, rows),
                Action::PageUp => cursor.move_by(-(rows as isize), len, rows),
                Action::PageDown => cursor.move_by(rows as isize, len, rows),
                Action::Back => {
                    if !dir.is_empty() {
                        let (parent, name) = split_owned(&dir);
                        len = card.list(&parent, files, self.entries)?;
                        let ordinal = card.ordinal_of(&parent, &name)?;
                        let from = self.entries[..len].iter().position(|e| Some(e.ordinal()) == ordinal);
                        cursor = Cursor::new(from.unwrap_or(0), len, rows);
                        dir = parent;
                    } else if console.has_builtin_rom() {
                        return card.unmount().map(|()| false);
                    }
                }
                Action::Open if len == 0 => {}
                Action::Open => {
                    let entry = self.entries[cursor.selected];
                    let path = card.path_of(&dir, &entry)?;
                    if entry.is_dir() {
                        len = card.list(&path, files, self.entries)?;
                        dir = path;
                        cursor = Cursor::default();
                    } else if console.load(&mut self.ui, &card, &path) {
                        return card.unmount().map(|()| true);
                    }
                }
            }
        }
    }

    fn draw(&mut self, console: &dyn Console, dir: &str, len: usize, cursor: Cursor) {
        let (columns, _) = self.ui.screen.size();
        let title = match dir {
            "" if console.has_builtin_rom() => BUILTIN,
            "" => "SD CARD",
            dir => dir,
        };
        let mut line = Line::new();
        for c in title.chars().take(columns) {
            let _ = line.push(if c.is_ascii() { c } else { '?' });
        }
        self.ui.screen.text_line(0, &line, false);

        for row in 0..self.list_rows() {
            let index = cursor.top + row;
            line.clear();
            if len == 0 && row == 0 {
                let _ = line.push_str(console.files().none_found);
            } else if index < len {
                let entry = &self.entries[index];
                let prefix = if entry.is_dir() { "/" } else { "" };
                for c in prefix.chars().chain(entry.label().chars()).take(columns) {
                    let _ = line.push(c);
                }
            }
            self.ui.screen.text_line(1 + row, &line, len > 0 && index == cursor.selected);
        }

        // 一覧で切れる長い名前も、版の違いなどが分かるようにする
        let label = if len > 0 { self.entries[cursor.selected].label() } else { "" };
        let (first, second) = label.split_at(label.len().min(columns));
        self.ui.screen.text_line(self.list_rows() + 1, first, false);
        self.ui.screen.text_line(self.list_rows() + 2, second, false);
    }
}

impl Ui<'_> {
    pub fn clear(&mut self, title: &str) {
        self.screen.text_line(0, title, false);
        for row in 1..self.screen.size().1 {
            self.screen.text_line(row, "", false);
        }
    }

    pub fn message(&mut self, first: &str, second: &str) {
        self.clear("");
        self.screen.text_line(2, first, false);
        self.screen.text_line(4, second, false);
    }

    /// 次の操作を待つ。
    pub fn wait_key(&mut self) -> Action {
        self.screen.show();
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
