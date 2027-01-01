//! ROM の選択画面の状態。描画はしない。

use core::cmp::Ordering;

use gb_core::input::ButtonState;

/// 一覧の 1 項目。
#[derive(Clone, Copy)]
pub struct Entry {
    /// フォルダーの中で何番目の項目か
    ordinal: u16,
    is_dir: bool,
    len: u8,
    label: [u8; Self::MAX_LABEL],
}

impl Entry {
    pub const MAX_LABEL: usize = 40;
    pub const EMPTY: Self = Self { ordinal: 0, is_dir: false, len: 0, label: [0; Self::MAX_LABEL] };

    /// `label` は ASCII。長すぎる分は切り捨てる。
    pub fn new(ordinal: u16, is_dir: bool, label: &str) -> Self {
        debug_assert!(label.is_ascii());
        let mut entry = Self { ordinal, is_dir, ..Self::EMPTY };
        let len = label.len().min(Self::MAX_LABEL);
        entry.label[..len].copy_from_slice(&label.as_bytes()[..len]);
        entry.len = len as u8;
        entry
    }

    pub fn ordinal(&self) -> u16 {
        self.ordinal
    }

    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    pub fn label(&self) -> &str {
        core::str::from_utf8(&self.label[..self.len as usize]).unwrap_or("")
    }

    /// フォルダーを先に、大文字と小文字を区別せずに名前の順に並べる。
    pub fn compare(&self, other: &Self) -> Ordering {
        let key = |e: &Self| e.label.map(|b| b.to_ascii_lowercase());
        other.is_dir.cmp(&self.is_dir).then_with(|| key(self).cmp(&key(other)))
    }
}

/// 一覧のどこを選び、どこから表示しているか。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub selected: usize,
    pub top: usize,
}

impl Cursor {
    pub fn new(selected: usize, len: usize, rows: usize) -> Self {
        let mut cursor = Self::default();
        cursor.move_by(selected as isize, len, rows);
        cursor
    }

    /// `delta` だけ動かす。1 つずつの移動だけは、端で反対側へ回る。
    pub fn move_by(&mut self, delta: isize, len: usize, rows: usize) {
        if len == 0 {
            *self = Self::default();
            return;
        }
        let last = len - 1;
        self.selected = match delta {
            1 if self.selected >= last => 0,
            -1 if self.selected == 0 => last,
            _ => self.selected.saturating_add_signed(delta).min(last),
        };
        self.top = self.top.clamp((self.selected + 1).saturating_sub(rows), self.selected);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Up,
    Down,
    PageUp,
    PageDown,
    Open,
    Back,
}

/// 押したときと、押し続けたときの繰り返しで [`Action`] を出す。
#[derive(Default)]
pub struct KeyRepeat {
    held: Option<Action>,
    ticks: u32,
}

impl KeyRepeat {
    /// 繰り返しが始まるまでと、その後の間隔。[`KeyRepeat::update`] の呼び出し回数で数える。
    const DELAY: u32 = 20;
    const INTERVAL: u32 = 4;

    /// 1/60 秒ごとに呼ぶ。
    pub fn update(&mut self, b: &ButtonState) -> Option<Action> {
        let now = [
            (b.up, Action::Up),
            (b.down, Action::Down),
            (b.left, Action::PageUp),
            (b.right, Action::PageDown),
            (b.a || b.start, Action::Open),
            (b.b, Action::Back),
        ]
        .into_iter()
        .find_map(|(pressed, action)| pressed.then_some(action));
        if now != self.held {
            (self.held, self.ticks) = (now, 0);
            return now;
        }
        self.ticks += 1;
        let repeats = !matches!(now, Some(Action::Open | Action::Back));
        let due = self.ticks >= Self::DELAY && (self.ticks - Self::DELAY).is_multiple_of(Self::INTERVAL);
        now.filter(|_| repeats && due)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_wraps_and_scrolls() {
        let mut c = Cursor::default();
        for (delta, selected, top) in
            [(1, 1, 0), (1, 2, 0), (1, 3, 1), (-1, 2, 1), (10, 9, 7), (1, 0, 0), (-1, 9, 7), (-3, 6, 6), (-10, 0, 0)]
        {
            c.move_by(delta, 10, 3);
            assert_eq!(c, Cursor { selected, top }, "delta={delta}");
        }
        c.move_by(1, 0, 3);
        assert_eq!(c, Cursor::default());
        assert_eq!(Cursor::new(1, 2, 3), Cursor { selected: 1, top: 0 });
        assert_eq!(Cursor::new(5, 10, 3), Cursor { selected: 5, top: 3 });
    }

    #[test]
    fn repeats_only_movement() {
        let count = |b: ButtonState| {
            let mut k = KeyRepeat::default();
            (0..60).filter(|_| k.update(&b).is_some()).count()
        };
        assert_eq!(count(ButtonState::default()), 0);
        assert_eq!(count(ButtonState { a: true, ..Default::default() }), 1);
        assert_eq!(count(ButtonState { down: true, ..Default::default() }), 11);
    }
}
