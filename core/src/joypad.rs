use crate::input::ButtonState;

pub struct Joypad {
    /// アクションボタン: [A, B, Select, Start]
    action: [bool; 4],
    /// 方向ボタン: [Right, Left, Up, Down]
    direction: [bool; 4],
    /// セレクトビット (bit5=action選択, bit4=方向選択、0=選択中)
    select: u8,
}

impl Joypad {
    pub fn new() -> Self {
        Self {
            action: [false; 4],
            direction: [false; 4],
            select: 0x00, // 起動直後は両方選択
        }
    }

    pub fn read(&self) -> u8 {
        let mut nibble = 0x0F;
        if self.select & 0x20 == 0 {
            // bit5=0: アクションボタン選択
            for (i, &pressed) in self.action.iter().enumerate() {
                if pressed {
                    nibble &= !(1 << i);
                }
            }
        }
        if self.select & 0x10 == 0 {
            // bit4=0: 方向ボタン選択
            for (i, &pressed) in self.direction.iter().enumerate() {
                if pressed {
                    nibble &= !(1 << i);
                }
            }
        }
        0xC0 | self.select | nibble
    }

    pub fn write(&mut self, val: u8) {
        self.select = val & 0x30;
    }

    /// ボタン状態を更新し、選択中の列で新たに押下されたボタンがあれば true を返す
    pub fn update(&mut self, s: &ButtonState) -> bool {
        let before = self.read();
        self.action = [s.a, s.b, s.select, s.start];
        self.direction = [s.right, s.left, s.up, s.down];
        before & !self.read() != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_column_is_readable() {
        let mut j = Joypad::new();
        j.update(&ButtonState { a: true, start: true, left: true, ..Default::default() });
        for (select, expected) in [(0x30, 0xFF), (0x10, 0xD6), (0x20, 0xED), (0x00, 0xC4)] {
            j.write(select);
            assert_eq!(j.read(), expected, "select={select:#04x}");
        }
    }

    #[test]
    fn irq_only_for_new_press_in_selected_column() {
        let mut j = Joypad::new();
        let a = ButtonState { a: true, ..Default::default() };
        for (select, expected) in [(0x30, false), (0x20, false), (0x10, true), (0x00, true)] {
            j.write(select);
            assert_eq!(j.update(&a), expected, "select={select:#04x}");
            assert!(!j.update(&a), "押したままでは起きない");
            assert!(!j.update(&ButtonState::default()), "離しても起きない");
        }
    }
}
