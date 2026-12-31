//! カートリッジの時計 (S-3511)。ROM 内の GPIO (0x080000C4-C8) に 3 線でつながる。
//!
//! 時刻はホストが [`Rtc::set_clock`] で渡す。ゲームからの時刻の書き換えと、毎分の割り込みには
//! 対応しない。電池切れの状態にはならない。

/// ライブラリが ROM に埋め込む識別文字列
const ID: &[u8] = b"SIIRTC_V";

const SCK: u8 = 1;
const SIO: u8 = 2;
const CS: u8 = 4;

/// 制御レジスタの bit6: 24 時間制
const HOUR24: u8 = 0x40;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// コマンドを受け取っている。上位 bit から届く
    Command,
    /// ゲームが読むデータを、下位 bit から `out` で送っている
    Read,
    /// 制御レジスタに書くデータを、下位 bit から受け取っている
    WriteControl,
    /// CS が下がるまで何もしない
    Done,
}

pub struct Rtc {
    data: u8,
    direction: u8,
    readable: bool,
    /// 時計が SIO に出している値
    sio_out: bool,
    phase: Phase,
    shift: u8,
    bits: u8,
    out: [u8; 7],
    control: u8,
    /// 2000-01-01 00:00:00 からの秒数
    now: u32,
}

impl Rtc {
    /// ROM が時計のライブラリを含んでいれば作る。
    pub(crate) fn detect(rom: &[u8]) -> Option<Self> {
        // ヘッダーより短い ROM には、GPIO の場所もない
        let body = rom.get(0xCC..)?;
        body.chunks_exact(4)
            .enumerate()
            .any(|(i, word)| word == &ID[..4] && body[i * 4..].starts_with(ID))
            .then_some(Self {
                data: 0,
                direction: 0,
                readable: false,
                sio_out: false,
                phase: Phase::Done,
                shift: 0,
                bits: 0,
                out: [0; 7],
                control: HOUR24,
                now: 0,
            })
    }

    /// 現在の時刻を、現地時間の 1970-01-01 00:00:00 からの秒数で渡す。進めるにはこれを呼び続ける
    pub fn set_clock(&mut self, local_unix_secs: u64) {
        const UNIX_2000: u64 = 946_684_800;
        self.now = local_unix_secs.saturating_sub(UNIX_2000) as u32;
    }

    /// GPIO のレジスタ (0xC4 / 0xC6 / 0xC8) へ書く。
    pub(crate) fn write(&mut self, off: usize, val: u16) {
        let old = self.pins();
        match off {
            0xC4 => self.data = val as u8 & 0xF,
            0xC6 => self.direction = val as u8 & 0xF,
            0xC8 => self.readable = val & 1 != 0,
            _ => return,
        }
        self.pins_changed(old, self.pins());
    }

    /// GPIO のレジスタを ROM の番地から読めるか。読めない間は ROM の中身が見える
    pub(crate) fn is_readable(&self) -> bool {
        self.readable
    }

    /// GPIO のレジスタ (0xC4 / 0xC6 / 0xC8) を読む。
    pub(crate) fn read(&self, off: usize) -> u16 {
        let device = if self.sio_out { SIO } else { 0 };
        match off {
            0xC4 => (self.pins() | device & !self.direction) as u16,
            0xC6 => self.direction as u16,
            _ => 1,
        }
    }

    /// ゲーム側が出している線の値
    fn pins(&self) -> u8 {
        self.data & self.direction
    }

    fn pins_changed(&mut self, old: u8, new: u8) {
        if new & CS == 0 {
            self.phase = Phase::Done;
            self.sio_out = false;
            return;
        }
        if old & CS == 0 {
            self.phase = Phase::Command;
            self.shift = 0;
            self.bits = 0;
            return;
        }
        let rising = !old & new & SCK != 0;
        let falling = old & !new & SCK != 0;
        let bit = (new & SIO != 0) as u8;
        match self.phase {
            Phase::Command if rising => {
                self.shift = self.shift << 1 | bit;
                self.bits += 1;
                if self.bits == 8 {
                    self.bits = 0;
                    self.start_command(self.shift);
                }
            }
            Phase::Read if falling => {
                let byte = self.out.get(self.bits as usize / 8).copied().unwrap_or(0xFF);
                self.sio_out = byte >> (self.bits & 7) & 1 != 0;
                self.bits = self.bits.saturating_add(1);
            }
            Phase::WriteControl if rising => {
                self.shift = self.shift >> 1 | bit << 7;
                self.bits += 1;
                if self.bits == 8 {
                    self.control = self.shift & 0x6A;
                    self.phase = Phase::Done;
                }
            }
            _ => {}
        }
    }

    fn start_command(&mut self, command: u8) {
        self.phase = Phase::Done;
        if command & 0xF0 != 0x60 {
            return;
        }
        let read = command & 1 != 0;
        self.out = [0xFF; 7];
        match command >> 1 & 7 {
            // 読んでも書いてもリセットになる
            0 => self.control = 0,
            1 if !read => self.phase = Phase::WriteControl,
            1 => self.out[0] = self.control,
            2 => self.out = self.date_time(),
            3 => {
                let time = self.date_time();
                self.out[..3].copy_from_slice(&time[4..]);
            }
            _ => {}
        }
        if read {
            self.phase = Phase::Read;
        }
    }

    /// 年、月、日、曜日 (0 = 日曜)、時、分、秒。曜日のほかは BCD
    fn date_time(&self) -> [u8; 7] {
        let bcd = |n: u32| (n / 10 * 16 + n % 10) as u8;
        let secs = self.now % 86_400;
        let days = self.now / 86_400;
        let mut day = days;
        // 2000 年から 2099 年までは、4 で割り切れる年がすべてうるう年
        let mut year = 0;
        let year_len = |year: u32| if year % 4 == 0 { 366 } else { 365 };
        while day >= year_len(year) {
            day -= year_len(year);
            year += 1;
        }
        let mut month = 0;
        let feb = if year % 4 == 0 { 29 } else { 28 };
        let month_len = [31, feb, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        while day >= month_len[month] {
            day -= month_len[month];
            month += 1;
        }
        let hour = secs / 3600;
        let shown = if self.control & HOUR24 != 0 { hour } else { hour % 12 };
        let pm = if hour >= 12 { 0x80 } else { 0 };
        [
            bcd(year % 100),
            bcd(month as u32 + 1),
            bcd(day + 1),
            // 2000-01-01 は土曜
            ((days + 6) % 7) as u8,
            bcd(shown) | pm,
            bcd(secs / 60 % 60),
            bcd(secs % 60),
        ]
    }
}

/// ゲームのライブラリと同じ手順で GPIO から読み書きする。
#[cfg(all(test, feature = "alloc"))]
mod tests {
    use crate::gba::Gba;

    const DATA: u32 = 0x0800_00C4;
    const DIR: u32 = 0x0800_00C6;
    const CTRL: u32 = 0x0800_00C8;

    fn gba_with(id: &[u8]) -> Gba {
        let mut rom = vec![0; 0x200];
        rom[0x100..0x100 + id.len()].copy_from_slice(id);
        Gba::new(rom, None)
    }

    fn begin(gba: &mut Gba, command: u8) {
        gba.bus.write16(DATA, 1);
        gba.bus.write16(DATA, 5);
        gba.bus.write16(DIR, 7);
        for i in (0..8).rev() {
            send_bit(gba, command >> i & 1);
        }
    }

    fn send_bit(gba: &mut Gba, bit: u8) {
        gba.bus.write16(DATA, 4 | (bit as u16) << 1);
        gba.bus.write16(DATA, 5 | (bit as u16) << 1);
    }

    fn end(gba: &mut Gba) {
        gba.bus.write16(DATA, 1);
        gba.bus.write16(DATA, 1);
    }

    fn read(gba: &mut Gba, command: u8, len: usize) -> Vec<u8> {
        begin(gba, command);
        gba.bus.write16(DIR, 5);
        let out = (0..len)
            .map(|_| {
                (0..8).fold(0, |byte, i| {
                    gba.bus.write16(DATA, 4);
                    gba.bus.write16(DATA, 5);
                    byte | ((gba.bus.read16(DATA) >> 1 & 1) as u8) << i
                })
            })
            .collect();
        end(gba);
        out
    }

    fn write(gba: &mut Gba, command: u8, val: u8) {
        begin(gba, command);
        for i in 0..8 {
            send_bit(gba, val >> i & 1);
        }
        end(gba);
    }

    #[test]
    fn reads_host_clock() {
        let mut gba = gba_with(b"SIIRTC_V001");
        gba.bus.write16(CTRL, 1);
        assert_eq!(read(&mut gba, 0x63, 1), [0x40], "24 時間制で、電池は切れていない");

        let rtc = gba.bus.rtc.as_mut().unwrap();
        rtc.set_clock(1_709_214_599); // 2024-02-29 (木) 13:49:59
        let want = [0x24, 0x02, 0x29, 4, 0x93, 0x49, 0x59];
        assert_eq!(read(&mut gba, 0x65, 7), want);
        assert_eq!(read(&mut gba, 0x67, 3), want[4..]);

        write(&mut gba, 0x62, 0); // 12 時間制
        assert_eq!(read(&mut gba, 0x63, 1), [0]);
        assert_eq!(read(&mut gba, 0x67, 1), [0x81]);

        for (secs, date) in [
            (946_684_800, [0x00, 0x01, 0x01, 6]),
            (1_798_675_200, [0x26, 0x12, 0x31, 4]),
            (1_740_787_200, [0x25, 0x03, 0x01, 6]),
        ] {
            gba.bus.rtc.as_mut().unwrap().set_clock(secs);
            assert_eq!(read(&mut gba, 0x65, 4), date);
        }
    }

    #[test]
    fn gpio_is_visible_only_when_enabled() {
        let mut gba = gba_with(b"SIIRTC_V001");
        gba.bus.write16(DIR, 7);
        gba.bus.write16(DATA, 5);
        assert_eq!(gba.bus.read16(DATA), 0);
        gba.bus.write16(CTRL, 1);
        assert_eq!((gba.bus.read16(DATA), gba.bus.read16(DIR), gba.bus.read16(CTRL)), (5, 7, 1));

        // 時計のない ROM では、ROM への書き込みは無視される
        let mut gba = gba_with(b"");
        assert!(gba.bus.rtc.is_none());
        gba.bus.write16(CTRL, 1);
        assert_eq!(gba.bus.read16(CTRL), 0);
    }
}
