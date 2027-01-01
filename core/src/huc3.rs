use crate::rtc::CYCLES_PER_SECOND;

const CYCLES_PER_MINUTE: u32 = 60 * CYCLES_PER_SECOND;
const MINUTES_PER_DAY: u16 = 24 * 60;

/// 現在時刻の位置。0 時からの分と日数を、3 桁ずつ下の桁から並べる。
const MINUTE: usize = 0x10;
const DAY: usize = 0x13;
/// 現在時刻とまとめてやり取りする桁数。6 桁が時刻で、残りの 1 桁の意味は分かっていない。
const TIME_LEN: usize = 7;

/// HuC3 の時計を受け持つ内蔵マイコン。エミュレーション上の時間で進み、電源を入れたときは 0 日 0 時から始まる。
///
/// ゲームは 256 個の 4bit 値が並ぶメモリを、コマンドで読み書きする。
/// 仕様は [Pan Docs](https://gbdev.io/pandocs/HuC3.html) による。
///
/// 対応していないもの。どちらも、ゲーム中の動作に影響する経路が見つかっていない。
/// - ブザー。アラームは、本体の電源が切れている間にだけ鳴るという報告がある
/// - 時計を合わせたときに、アラームの時刻 (0x58–0x5D) もずらす動作
pub struct Huc3Rtc {
    /// 各要素の下位 4bit だけを使う
    memory: [u8; 256],
    address: u8,
    /// 最後に書かれたコマンド (bit4–6) と引数 (bit0–3)
    command: u8,
    /// 最後に実行したコマンドの結果
    result: u8,
    /// 次の分に向けて経過した M-cycle 数
    sub_minute: u32,
}

impl Huc3Rtc {
    pub fn new() -> Self {
        Self { memory: [0; 256], address: 0, command: 0, result: 0, sub_minute: 0 }
    }

    /// コマンドと引数を置く。[`Huc3Rtc::write_semaphore`] まで実行しない。
    pub fn write_command(&mut self, val: u8) {
        self.command = val & 0x7F;
    }

    /// 最後に書かれたコマンドと、最後の結果。bit7 はつながっていない。
    pub fn read_response(&self) -> u8 {
        0x80 | self.command & 0x70 | self.result
    }

    /// bit0 が 0 なら、置いてあるコマンドを実行する。
    ///
    /// 実機で実行にかかる時間は分かっていない。ゲームは終わるまで待つので、すぐに終わることにする。
    pub fn write_semaphore(&mut self, val: u8) {
        if val & 1 != 0 {
            return;
        }
        let arg = self.command & 0x0F;
        match self.command >> 4 {
            1 => {
                self.result = self.memory[self.address as usize];
                self.address = self.address.wrapping_add(1);
            }
            3 => {
                self.memory[self.address as usize] = arg;
                self.address = self.address.wrapping_add(1);
            }
            4 => self.address = self.address & 0xF0 | arg,
            5 => self.address = self.address & 0x0F | arg << 4,
            6 => match arg {
                0 => self.memory.copy_within(MINUTE..MINUTE + TIME_LEN, 0),
                1 => self.memory.copy_within(0..TIME_LEN, MINUTE),
                // 状態の確認。1 を返さないとゲームが始まらない
                2 => self.result = 1,
                _ => {}
            },
            // Pocket Family GB2 が使うコマンド 2 も、役割が分かっていない
            _ => {}
        }
    }

    #[inline(always)]
    pub fn advance(&mut self, m_cycles: u32) {
        self.sub_minute += m_cycles;
        if self.sub_minute >= CYCLES_PER_MINUTE {
            self.sub_minute -= CYCLES_PER_MINUTE;
            self.tick();
        }
    }

    #[cold]
    #[inline(never)]
    fn tick(&mut self) {
        let minute = self.digits(MINUTE) + 1;
        if minute < MINUTES_PER_DAY {
            self.set_digits(MINUTE, minute);
        } else {
            self.set_digits(MINUTE, 0);
            self.set_digits(DAY, self.digits(DAY) + 1);
        }
    }

    /// `at` から下の桁の順に並ぶ 12bit の値。
    fn digits(&self, at: usize) -> u16 {
        (0..3).fold(0, |val, i| val | (self.memory[at + i] as u16) << (4 * i))
    }

    fn set_digits(&mut self, at: usize, val: u16) {
        for i in 0..3 {
            self.memory[at + i] = (val >> (4 * i)) as u8 & 0x0F;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(rtc: &mut Huc3Rtc, command: u8) -> u8 {
        rtc.write_command(command);
        rtc.write_semaphore(0xFE);
        rtc.read_response()
    }

    fn seek(rtc: &mut Huc3Rtc, address: u8) {
        run(rtc, 0x40 | address & 0x0F);
        run(rtc, 0x50 | address >> 4);
    }

    /// ゲームと同じ手順で、0 番地を経由して時刻を合わせる。
    fn set_time(rtc: &mut Huc3Rtc, minute: u16, day: u16) {
        seek(rtc, 0);
        for val in [minute, day] {
            for shift in [0, 4, 8] {
                run(rtc, 0x30 | (val >> shift) as u8 & 0x0F);
            }
        }
        run(rtc, 0x61);
    }

    fn time(rtc: &mut Huc3Rtc) -> (u16, u16) {
        run(rtc, 0x60);
        seek(rtc, 0);
        let mut val = || (0..3).fold(0, |v, i| v | ((run(rtc, 0x10) & 0x0F) as u16) << (4 * i));
        (val(), val())
    }

    #[test]
    fn minutes_carry_into_days() {
        for (before, after) in [
            ((0, 0), (1, 0)),
            ((0x0FF, 5), (0x100, 5)),
            ((1438, 7), (1439, 7)),
            ((1439, 0x0FF), (0, 0x100)),
            ((1439, 0xFFF), (0, 0)),
        ] {
            let mut rtc = Huc3Rtc::new();
            set_time(&mut rtc, before.0, before.1);
            rtc.advance(CYCLES_PER_MINUTE - 1);
            assert_eq!(time(&mut rtc), before);
            rtc.advance(1);
            assert_eq!(time(&mut rtc), after);
        }
    }

    #[test]
    fn time_is_copied_only_on_request() {
        let mut rtc = Huc3Rtc::new();
        set_time(&mut rtc, 100, 2);
        rtc.advance(CYCLES_PER_MINUTE);
        seek(&mut rtc, 0);
        assert_eq!(run(&mut rtc, 0x10) & 0x0F, 100 & 0x0F, "写し取るまで前の値のまま");
        assert_eq!(time(&mut rtc), (101, 2));
    }

    #[test]
    fn command_runs_only_when_semaphore_is_cleared() {
        let mut rtc = Huc3Rtc::new();
        rtc.write_command(0x62);
        assert_eq!(rtc.read_response(), 0xE0);
        rtc.write_semaphore(0xFF);
        assert_eq!(rtc.read_response(), 0xE0);
        rtc.write_semaphore(0xFE);
        assert_eq!(rtc.read_response(), 0xE1);
    }

    #[test]
    fn memory_access_advances_address_and_wraps() {
        let mut rtc = Huc3Rtc::new();
        seek(&mut rtc, 0xFF);
        run(&mut rtc, 0x3A);
        run(&mut rtc, 0x35);
        seek(&mut rtc, 0xFF);
        assert_eq!(run(&mut rtc, 0x10), 0x9A);
        assert_eq!(run(&mut rtc, 0x10), 0x95);
    }
}
