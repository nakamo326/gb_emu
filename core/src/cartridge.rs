//! メモリ上の ROM を `CartridgeBus` として見せる MBC の実装。
//!
//! PC では `Vec<u8>`、Teensy では Flash 上の ROM と OCRAM 上の RAM を渡して共用する。
//! 実カートリッジは本物の MBC が動くので使わない。

use crate::huc3::Huc3Rtc;
pub use crate::huc3::Huc3State;
use crate::platform::CartridgeBus;
use crate::rtc::Rtc;
pub use crate::rtc::RtcState;

const ROM_BANK: usize = 0x4000;
const RAM_BANK: usize = 0x2000;

/// MBC の種類と、読み出し位置の計算に必要なレジスタ。
///
/// 対応していないもの:
/// - HuC1 と HuC3 の赤外線（常に受光なしと読める）
/// - HuC3 のブザー（理由は `huc3.rs` にある）
/// - MBC6・MBC7・TAMA5・ポケットカメラ（MBC なしとして扱う）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mbc {
    None,
    /// `high` は ROM バンクの上位 2bit、または RAM バンク。
    /// `mode` が true なら 0x0000–0x3FFF と RAM にも効く。
    /// `multicart` は、`low` の最上位ビットがつながっていない複数ゲーム入りの基板 (MBC1M)。
    Mbc1 { low: u8, high: u8, mode: bool, multicart: bool },
    Mbc2 { rom_bank: u8 },
    /// `ram_bank` の 0x08–0x0C は RTC レジスタを指す。
    Mbc3 { rom_bank: u8, ram_bank: u8 },
    Mbc5 { rom_bank: u16, ram_bank: u8, rumble: bool },
    /// `ir` が true なら、RAM の代わりに赤外線の受光レジスタが見える。
    Huc1 { rom_bank: u8, ram_bank: u8, ir: bool },
    /// `mode` は 0xA000–0xBFFF に見えるもの。RAM、時計、赤外線を切り替える。
    Huc3 { rom_bank: u8, ram_bank: u8, mode: u8 },
    Mmm01(Mmm01),
}

/// 複数ゲーム入りの MMM01 のレジスタ。
///
/// 電源投入時は ROM の末尾 32KB にあるメニューが見える。メニューがゲームの範囲を設定して `mapped` を立てると、
/// 以後はマスクされていないビットしか変えられず、ゲームからは MBC1 のように見える。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mmm01 {
    mapped: bool,
    rom_low: u8,
    rom_mid: u8,
    rom_high: u8,
    /// `rom_low` のうち、ゲームから変えられないビット
    rom_mask: u8,
    ram_low: u8,
    ram_high: u8,
    /// `ram_low` のうち、ゲームから変えられないビット
    ram_mask: u8,
    mode: bool,
    mode_locked: bool,
    /// `rom_mid` と `ram_low` の役割を入れ替え、MBC1 のように 5bit を超える ROM バンクを使わせる
    multiplex: bool,
}

impl Mmm01 {
    fn rom_banks(self) -> [usize; 2] {
        if !self.mapped {
            return [0x1FE, 0x1FF];
        }
        let mid = if self.multiplex { self.ram_low } else { self.rom_mid } as usize;
        let mid0 = if self.multiplex && !self.mode { mid & self.ram_mask as usize } else { mid };
        let high = (self.rom_high as usize) << 7;
        let bank0 = high | mid0 << 5 | (self.rom_low & self.rom_mask) as usize;
        let mut bank = high | mid << 5 | self.rom_low as usize;
        // 0 → 1 の読み替えは、ゲームから変えられるビットだけを見る
        if self.rom_low & !self.rom_mask == 0 {
            bank |= 1;
        }
        [bank0, bank]
    }

    fn ram_bank(self) -> usize {
        let low = if self.multiplex { self.rom_mid } else { self.ram_low };
        (self.ram_high << 2 | low) as usize
    }

    /// RAM の有効・無効以外のレジスタへ書き込む。
    fn write(&mut self, addr: u16, val: u8) {
        match addr {
            0x0000..=0x1FFF if !self.mapped => {
                self.ram_mask = val >> 4 & 0x03;
                self.mapped = val & 0x40 != 0;
            }
            0x0000..=0x1FFF => {}
            0x2000..=0x3FFF => {
                let mask = if self.mapped { self.rom_mask } else { 0 };
                self.rom_low = self.rom_low & mask | val & 0x1F & !mask;
                if !self.mapped {
                    self.rom_mid = val >> 5 & 0x03;
                }
            }
            0x4000..=0x5FFF => {
                let mask = if self.mapped { self.ram_mask } else { 0 };
                self.ram_low = self.ram_low & mask | val & 0x03 & !mask;
                if !self.mapped {
                    self.ram_high = val >> 2 & 0x03;
                    self.rom_high = val >> 4 & 0x03;
                    self.mode_locked = val & 0x40 != 0;
                }
            }
            _ => {
                if !self.mode_locked {
                    self.mode = val & 0x01 != 0;
                }
                if !self.mapped {
                    // 値の bit2–5 が rom_low の bit1–4 に対応する
                    self.rom_mask = val >> 1 & 0x1E;
                    self.multiplex = val & 0x40 != 0;
                }
            }
        }
    }
}

/// 起動時に見えるヘッダの位置。MMM01 では、末尾 32KB のメニューのヘッダが見える。
fn header_base(rom: &[u8]) -> usize {
    let menu = rom.len().saturating_sub(0x8000);
    if matches!(header_byte(rom, menu + 0x147), 0x0B..=0x0D) && has_logo(rom, menu) { menu } else { 0 }
}

/// `base` から始まる 32KB に、起動時に検査される任天堂ロゴがあるか。
fn has_logo(rom: &[u8], base: usize) -> bool {
    const LOGO_START: [u8; 4] = [0xCE, 0xED, 0x66, 0x66];
    rom.get(base + 0x104..).is_some_and(|logo| logo.starts_with(&LOGO_START))
}

/// 複数ゲーム入りの MBC1 か。ヘッダでは区別できないため、2 本目のゲームが始まる位置のロゴで判定する。
fn is_mbc1_multicart(rom: &[u8]) -> bool {
    rom.len() == 0x10_0000 && has_logo(rom, 0x10 * ROM_BANK)
}

impl Mbc {
    fn from_header(rom: &[u8]) -> Self {
        match header_byte(rom, header_base(rom) + 0x147) {
            0x01..=0x03 => {
                Mbc::Mbc1 { low: 1, high: 0, mode: false, multicart: is_mbc1_multicart(rom) }
            }
            0x05 | 0x06 => Mbc::Mbc2 { rom_bank: 1 },
            0x0B..=0x0D => Mbc::Mmm01(Mmm01::default()),
            0x0F..=0x13 => Mbc::Mbc3 { rom_bank: 1, ram_bank: 0 },
            kind @ 0x19..=0x1E => Mbc::Mbc5 { rom_bank: 1, ram_bank: 0, rumble: kind >= 0x1C },
            0xFE => Mbc::Huc3 { rom_bank: 1, ram_bank: 0, mode: 0 },
            0xFF => Mbc::Huc1 { rom_bank: 1, ram_bank: 0, ir: false },
            _ => Mbc::None,
        }
    }

    /// 0x0000 側と 0x4000 側に見える ROM バンク。
    fn rom_banks(self) -> [usize; 2] {
        match self {
            Mbc::None => [0, 1],
            Mbc::Mbc1 { low, high, mode, multicart } => {
                let (low, high) = if multicart {
                    (low as usize & 0x0F, (high as usize) << 4)
                } else {
                    (low as usize, (high as usize) << 5)
                };
                [if mode { high } else { 0 }, high | low]
            }
            Mbc::Mbc2 { rom_bank }
            | Mbc::Mbc3 { rom_bank, .. }
            | Mbc::Huc1 { rom_bank, .. }
            | Mbc::Huc3 { rom_bank, .. } => [0, rom_bank as usize],
            Mbc::Mbc5 { rom_bank, .. } => [0, rom_bank as usize],
            Mbc::Mmm01(regs) => regs.rom_banks(),
        }
    }

    fn ram_bank(self) -> usize {
        match self {
            Mbc::None | Mbc::Mbc2 { .. } | Mbc::Mbc1 { mode: false, .. } => 0,
            Mbc::Mbc1 { high, .. } => high as usize,
            Mbc::Mbc3 { ram_bank, .. } | Mbc::Huc1 { ram_bank, .. } | Mbc::Huc3 { ram_bank, .. } => {
                ram_bank as usize
            }
            Mbc::Mmm01(regs) => regs.ram_bank(),
            // Rumble 付きでは bit3 がモーターにつながっている
            Mbc::Mbc5 { ram_bank, rumble, .. } => {
                (ram_bank & if rumble { 0x07 } else { 0x0F }) as usize
            }
        }
    }
}

fn header_byte(rom: &[u8], addr: usize) -> u8 {
    rom.get(addr).copied().unwrap_or(0)
}

/// ヘッダが示す外部 RAM の容量。[`Cartridge::new`] にはこの長さの RAM を渡す。
pub fn ram_size(rom: &[u8]) -> usize {
    let base = header_base(rom);
    match header_byte(rom, base + 0x147) {
        // MBC2 はチップに 512 × 4bit を内蔵し、ヘッダの RAM サイズは 0 になっている
        0x05 | 0x06 => 0x200,
        0x02 | 0x03 | 0x08 | 0x09 | 0x0C | 0x0D | 0x10 | 0x12 | 0x13 | 0x1A | 0x1B | 0x1D | 0x1E | 0xFE | 0xFF => {
            match header_byte(rom, base + 0x149) {
                0x01 => 0x800,
                0x02 => 0x2000,
                0x03 => 0x8000,
                0x04 => 0x2_0000,
                0x05 => 0x1_0000,
                _ => 0,
            }
        }
        _ => 0,
    }
}

/// 外部 RAM か時計を電池で保つカートか。
pub fn has_battery(rom: &[u8]) -> bool {
    matches!(
        header_byte(rom, header_base(rom) + 0x147),
        0x03 | 0x06 | 0x09 | 0x0D | 0x0F | 0x10 | 0x13 | 0x1B | 0x1E | 0xFE | 0xFF
    )
}

/// カートに付いている時計の種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockKind {
    Mbc3,
    Huc3,
}

impl ClockKind {
    pub fn from_header(rom: &[u8]) -> Option<Self> {
        match header_byte(rom, 0x147) {
            0x0F | 0x10 => Some(Self::Mbc3),
            0xFE => Some(Self::Huc3),
            _ => None,
        }
    }
}

/// 電源を切っている間も残す、時計の状態。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockState {
    Mbc3(RtcState),
    Huc3(Huc3State),
}

pub struct Cartridge<Rom, Ram> {
    rom: Rom,
    ram: Ram,
    mbc: Mbc,
    ram_enabled: bool,
    /// 選択中のバンクの先頭。毎命令の読み出しを軽くするため、レジスタを書いたときに計算しておく。
    rom_offsets: [usize; 2],
    ram_offset: usize,
    /// MBC3 の時計。付いていないカートでは `None`
    rtc: Option<Rtc>,
    /// HuC3 の時計。ほかのカートでは `None`
    huc3_rtc: Option<Huc3Rtc>,
}

impl<Rom: AsRef<[u8]>, Ram: AsRef<[u8]> + AsMut<[u8]>> Cartridge<Rom, Ram> {
    pub fn new(rom: Rom, ram: Ram) -> Self {
        let mbc = Mbc::from_header(rom.as_ref());
        // MBC なしと HuC1 には RAM を無効にする機能がない
        let rtc = (ClockKind::from_header(rom.as_ref()) == Some(ClockKind::Mbc3)).then(Rtc::new);
        let ram_enabled = matches!(mbc, Mbc::None | Mbc::Huc1 { .. });
        let huc3_rtc = matches!(mbc, Mbc::Huc3 { .. }).then(Huc3Rtc::new);
        let mut cart =
            Self { rom, ram, mbc, ram_enabled, rom_offsets: [0; 2], ram_offset: 0, rtc, huc3_rtc };
        cart.update_offsets();
        cart
    }

    /// 外部 RAM の中身。保存に使う。
    pub fn ram(&self) -> &[u8] {
        self.ram.as_ref()
    }

    /// 時計の今の状態。時計のないカートでは `None`。
    pub fn clock_state(&self) -> Option<ClockState> {
        match (&self.rtc, &self.huc3_rtc) {
            (Some(rtc), _) => Some(ClockState::Mbc3(rtc.state())),
            (_, Some(rtc)) => Some(ClockState::Huc3(rtc.state())),
            _ => None,
        }
    }

    /// 保存しておいた状態に戻し、電源を切っていた `elapsed_seconds` 秒だけ進める。種類が違えば何もしない。
    pub fn restore_clock(&mut self, state: ClockState, elapsed_seconds: u64) {
        match state {
            ClockState::Mbc3(state) => {
                if let Some(rtc) = &mut self.rtc {
                    rtc.restore(state, elapsed_seconds);
                }
            }
            ClockState::Huc3(state) => {
                if let Some(rtc) = &mut self.huc3_rtc {
                    rtc.restore(state, elapsed_seconds);
                }
            }
        }
    }

    /// 前回呼んだ後に、ゲームが時計を書き換えたか。
    pub fn take_clock_modified(&mut self) -> bool {
        self.rtc.as_mut().is_some_and(Rtc::take_modified)
            || self.huc3_rtc.as_mut().is_some_and(Huc3Rtc::take_modified)
    }

    /// 存在しないバンクは、実機ではアドレス線が足りずに折り返して見える。
    fn update_offsets(&mut self) {
        let rom_banks = (self.rom.as_ref().len() / ROM_BANK).max(1);
        self.rom_offsets = self.mbc.rom_banks().map(|bank| bank % rom_banks * ROM_BANK);
        let ram_banks = (self.ram.as_ref().len() / RAM_BANK).max(1);
        self.ram_offset = self.mbc.ram_bank() % ram_banks * RAM_BANK;
    }

    /// RAM 内の位置。8KB より小さい RAM は窓の中で折り返す。
    fn ram_index(&self, addr: u16) -> Option<usize> {
        let len = self.ram.as_ref().len();
        if !self.ram_enabled || len == 0 {
            return None;
        }
        // 容量は 2 の冪なので、剰余の代わりにマスクで折り返せる
        Some(self.ram_offset + (addr as usize & (len.min(RAM_BANK) - 1)))
    }

    fn write_register(&mut self, addr: u16, val: u8) {
        let enables_ram = val & 0x0F == 0x0A;
        match (&mut self.mbc, addr) {
            (Mbc::None, _) => {}
            (Mbc::Mbc1 { low, high, mode, .. }, _) => match addr {
                0x0000..=0x1FFF => self.ram_enabled = enables_ram,
                0x2000..=0x3FFF => *low = (val & 0x1F).max(1),
                0x4000..=0x5FFF => *high = val & 0x03,
                _ => *mode = val & 0x01 != 0,
            },
            // MBC2 はアドレスの bit8 でどちらのレジスタかが決まる
            (Mbc::Mbc2 { rom_bank }, 0x0000..=0x3FFF) => {
                if addr & 0x100 == 0 {
                    self.ram_enabled = enables_ram;
                } else {
                    *rom_bank = (val & 0x0F).max(1);
                }
            }
            (Mbc::Mbc2 { .. }, _) => {}
            (Mbc::Mbc3 { rom_bank, ram_bank }, _) => match addr {
                0x0000..=0x1FFF => self.ram_enabled = enables_ram,
                0x2000..=0x3FFF => {
                    // 2MB を超える ROM には、バンク番号が 8bit の MBC30 が使われている
                    let mask = if self.rom.as_ref().len() > 0x20_0000 { 0xFF } else { 0x7F };
                    *rom_bank = (val & mask).max(1);
                }
                0x4000..=0x5FFF => *ram_bank = val & 0x0F,
                _ => {
                    if let Some(rtc) = &mut self.rtc {
                        rtc.write_latch(val);
                    }
                }
            },
            (Mbc::Mbc5 { rom_bank, ram_bank, .. }, _) => match addr {
                // ほかの MBC と違い、8bit すべてを比較する
                0x0000..=0x1FFF => self.ram_enabled = val == 0x0A,
                0x2000..=0x2FFF => *rom_bank = *rom_bank & 0x100 | val as u16,
                0x3000..=0x3FFF => *rom_bank = *rom_bank & 0x0FF | (val as u16 & 1) << 8,
                0x4000..=0x5FFF => *ram_bank = val,
                _ => {}
            },
            (Mbc::Huc1 { rom_bank, ram_bank, ir }, _) => match addr {
                0x0000..=0x1FFF => *ir = val & 0x0F == 0x0E,
                0x2000..=0x3FFF => *rom_bank = (val & 0x3F).max(1),
                0x4000..=0x5FFF => *ram_bank = val & 0x03,
                _ => {}
            },
            (Mbc::Huc3 { rom_bank, ram_bank, mode }, _) => match addr {
                0x0000..=0x1FFF => {
                    *mode = val & 0x0F;
                    self.ram_enabled = matches!(*mode, 0x00 | 0x0A);
                }
                // MBC5 と同じく、バンク 0 も選べる
                0x2000..=0x3FFF => *rom_bank = val & 0x7F,
                0x4000..=0x5FFF => *ram_bank = val & 0x03,
                _ => {}
            },
            (Mbc::Mmm01(regs), _) => {
                if addr < 0x2000 {
                    self.ram_enabled = enables_ram;
                }
                regs.write(addr, val);
            }
        }
        self.update_offsets();
    }

    fn read_ram(&self, addr: u16) -> u8 {
        match self.mbc {
            Mbc::Mbc3 { ram_bank: bank @ 0x08.., .. } => {
                return match &self.rtc {
                    Some(rtc) if self.ram_enabled && bank <= 0x0C => rtc.read(bank - 0x08),
                    _ => 0xFF,
                };
            }
            Mbc::Huc1 { ir: true, .. } | Mbc::Huc3 { mode: 0x0E, .. } => return 0xC0, // 受光なし
            Mbc::Huc3 { mode: 0x0C, .. } => {
                return self.huc3_rtc.as_ref().map_or(0xFF, Huc3Rtc::read_response);
            }
            // コマンドはすぐに終わるので、時計のマイコンはいつも空いている
            Mbc::Huc3 { mode: 0x0D, .. } => return 0xFF,
            _ => {}
        }
        let Some(index) = self.ram_index(addr) else { return 0xFF };
        match self.mbc {
            Mbc::Mbc2 { .. } => self.ram.as_ref()[index] | 0xF0,
            _ => self.ram.as_ref()[index],
        }
    }

    fn write_ram(&mut self, addr: u16, val: u8) {
        match self.mbc {
            Mbc::Mbc3 { ram_bank: bank @ 0x08.., .. } => {
                if let Some(rtc) = &mut self.rtc
                    && self.ram_enabled
                    && bank <= 0x0C
                {
                    rtc.write(bank - 0x08, val);
                }
                return;
            }
            Mbc::Huc1 { ir: true, .. } => return,
            Mbc::Huc3 { mode, .. } if mode != 0x0A => {
                if let Some(rtc) = &mut self.huc3_rtc {
                    match mode {
                        0x0B => rtc.write_command(val),
                        0x0D => rtc.write_semaphore(val),
                        _ => {} // モード 0 の RAM は読み出し専用
                    }
                }
                return;
            }
            _ => {}
        }
        if let Some(index) = self.ram_index(addr) {
            self.ram.as_mut()[index] = val;
        }
    }
}

impl<Rom: AsRef<[u8]>, Ram: AsRef<[u8]> + AsMut<[u8]>> CartridgeBus for Cartridge<Rom, Ram> {
    #[inline(always)]
    fn read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7FFF => self.read_rom(addr),
            0xA000..=0xBFFF => self.read_ram(addr),
            _ => 0xFF,
        }
    }

    #[inline(always)]
    fn read_rom(&self, addr: u16) -> u8 {
        let offset = self.rom_offsets[(addr >> 14) as usize & 1];
        self.rom.as_ref().get(offset + (addr as usize & (ROM_BANK - 1))).copied().unwrap_or(0xFF)
    }

    #[inline(always)]
    fn advance_clock(&mut self, m_cycles: u32) {
        if let Some(rtc) = &mut self.rtc {
            rtc.advance(m_cycles);
        } else if let Some(rtc) = &mut self.huc3_rtc {
            rtc.advance(m_cycles);
        }
    }

    fn write(&mut self, addr: u16, val: u8) {
        match addr {
            0x0000..=0x7FFF => self.write_register(addr, val),
            0xA000..=0xBFFF => self.write_ram(addr, val),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestCart = Cartridge<Vec<u8>, Vec<u8>>;

    /// 各バンクの先頭 2 バイトにバンク番号を書いた ROM を挿したカート。
    fn cart(kind: u8, rom_banks: usize, ram_code: u8) -> TestCart {
        let mut rom = vec![0; rom_banks * ROM_BANK];
        for (i, bank) in rom.chunks_mut(ROM_BANK).enumerate() {
            bank[..2].copy_from_slice(&(i as u16).to_le_bytes());
        }
        (rom[0x147], rom[0x149]) = (kind, ram_code);
        let ram = vec![0; ram_size(&rom)];
        Cartridge::new(rom, ram)
    }

    /// 0x0000 と 0x4000 に見えている ROM バンク。
    fn visible_banks(cart: &TestCart) -> (u16, u16) {
        let at = |a| u16::from_le_bytes([cart.read(a), cart.read(a + 1)]);
        (at(0x0000), at(0x4000))
    }

    #[test]
    fn mbc1_combines_bank_registers() {
        let mut c = cart(0x01, 128, 0);
        assert_eq!(visible_banks(&c), (0, 1));
        for (low, high, mode, expected) in [
            (0x00, 0, 0, (0x00, 0x01)),
            (0x12, 2, 0, (0x00, 0x52)), // 上位 2bit はモード 0 でも 0x4000 側に効く
            (0x12, 2, 1, (0x40, 0x52)),
            (0x00, 1, 0, (0x00, 0x21)), // 0x20 は選べず 0x21 になる
            (0xE5, 3, 1, (0x60, 0x65)),
        ] {
            c.write(0x2000, low);
            c.write(0x4000, high);
            c.write(0x6000, mode);
            assert_eq!(visible_banks(&c), expected, "{low:#x} {high} {mode}");
        }
    }

    #[test]
    fn rom_bank_wraps_at_rom_size() {
        let mut c = cart(0x01, 8, 0);
        c.write(0x2000, 0x0A);
        assert_eq!(visible_banks(&c), (0, 2));
        // 0 → 1 の読み替えは折り返しの前に行われるので、0x10 はバンク 0 になる
        c.write(0x2000, 0x10);
        assert_eq!(visible_banks(&c), (0, 0));

        let mut c = cart(0x19, 64, 0);
        c.write(0x2000, 0x45);
        assert_eq!(visible_banks(&c), (0, 5));
    }

    #[test]
    fn mbc3_bank_width_depends_on_rom_size() {
        for (banks, expected) in [(128, 0x01), (256, 0x80)] {
            let mut c = cart(0x11, banks, 0);
            c.write(0x2000, 0x80);
            assert_eq!(visible_banks(&c), (0, expected));
        }
    }

    #[test]
    fn mbc5_uses_9bit_bank_and_allows_bank_0() {
        let mut c = cart(0x19, 512, 0);
        c.write(0x2000, 0x34);
        c.write(0x3000, 0x01);
        assert_eq!(visible_banks(&c), (0, 0x134));
        c.write(0x2000, 0);
        c.write(0x3000, 0);
        assert_eq!(visible_banks(&c), (0, 0));
    }

    #[test]
    fn ram_is_gated_and_banked() {
        for kind in [0x03, 0x13, 0x1B] {
            let mut c = cart(kind, 4, 0x03);
            c.write(0x6000, 1); // MBC1 で RAM バンクを使うモード（ほかでは無害）
            c.write(0xA000, 0x55);
            assert_eq!(c.read(0xA000), 0xFF, "無効な間は読み書きできない");
            c.write(0x0000, 0x0A);
            assert_eq!(c.read(0xA000), 0x00);
            for bank in 0..4 {
                c.write(0x4000, bank);
                c.write(0xA123, 0x10 + bank);
            }
            for bank in 0..4 {
                c.write(0x4000, bank);
                assert_eq!(c.read(0xA123), 0x10 + bank, "kind={kind:#x}");
            }
        }
    }

    #[test]
    fn small_ram_mirrors_and_needs_no_enable_without_mbc() {
        let mut c = cart(0x09, 2, 0x01); // ROM + 2KB RAM
        c.write(0xA001, 0x77);
        assert_eq!(c.read(0xB801), 0x77);
        assert_eq!(visible_banks(&c), (0, 1));
        // RAM のないカートはヘッダの RAM サイズが何であれ 0xFF
        let mut c = cart(0x00, 2, 0x02);
        c.write(0xA000, 0x77);
        assert_eq!(c.read(0xA000), 0xFF);
    }

    #[test]
    fn mbc2_has_built_in_4bit_ram() {
        let mut c = cart(0x06, 16, 0);
        c.write(0x0000, 0x0A); // bit8 = 0: RAM 有効化
        c.write(0x2100, 0x05); // bit8 = 1: ROM バンク
        assert_eq!(visible_banks(&c), (0, 5));
        c.write(0xA000, 0xAB);
        assert_eq!((c.read(0xA000), c.read(0xA200)), (0xFB, 0xFB));
    }

    #[test]
    fn mbc3_rtc_registers_do_not_touch_ram() {
        for (kind, visible) in [(0x10, 0x09), (0x13, 0xFF)] {
            let mut c = cart(kind, 4, 0x03);
            c.write(0x0000, 0x0A);
            c.write(0x4000, 0x08);
            c.write(0xA000, 0x09);
            c.write(0x6000, 0);
            c.write(0x6000, 1);
            assert_eq!(c.read(0xA000), visible);
            c.write(0x0000, 0x00);
            assert_eq!(c.read(0xA000), 0xFF, "無効な間は読めない");
            c.write(0x0000, 0x0A);
            c.write(0x4000, 0x00);
            assert_eq!(c.read(0xA000), 0x00);
        }
    }

    fn put_logo(rom: &mut [u8], bank: usize) {
        rom[bank * ROM_BANK + 0x104..][..4].copy_from_slice(&[0xCE, 0xED, 0x66, 0x66]);
    }

    #[test]
    fn mbc1_multicart_ignores_bit_4_of_low_register() {
        let mut rom = cart(0x01, 64, 0).rom;
        put_logo(&mut rom, 0x10);
        let mut c = Cartridge::new(rom, vec![]);
        for (low, high, mode, expected) in [
            (0x12, 2, 0, (0x00, 0x22)),
            (0x12, 2, 1, (0x20, 0x22)),
            (0x10, 1, 1, (0x10, 0x10)), // 0 → 1 の読み替えは 5bit 全体で判定する
            (0x00, 3, 1, (0x30, 0x31)),
        ] {
            c.write(0x2000, low);
            c.write(0x4000, high);
            c.write(0x6000, mode);
            assert_eq!(visible_banks(&c), expected, "{low:#x} {high} {mode}");
        }
    }

    #[test]
    fn huc1_switches_between_ram_and_infrared() {
        let mut c = cart(0xFF, 64, 0x03);
        c.write(0x2000, 0x25);
        c.write(0x4000, 0x02);
        assert_eq!(visible_banks(&c), (0, 0x25));
        c.write(0xA000, 0x42);
        assert_eq!(c.read(0xA000), 0x42, "有効化しなくても使える");
        c.write(0x0000, 0x0E);
        c.write(0xA000, 0x01);
        assert_eq!(c.read(0xA000), 0xC0);
        c.write(0x0000, 0x00);
        assert_eq!(c.read(0xA000), 0x42);
    }

    #[test]
    fn huc3_banks_rom_and_protects_ram_in_mode_0() {
        let mut c = cart(0xFE, 128, 0x03);
        assert_eq!(visible_banks(&c), (0, 1));
        for (val, expected) in [(0x45, 0x45), (0xFF, 0x7F), (0x00, 0x00)] {
            c.write(0x2000, val);
            assert_eq!(visible_banks(&c), (0, expected));
        }
        c.write(0x0000, 0x0A);
        for bank in 0..4 {
            c.write(0x4000, bank);
            c.write(0xA123, 0x10 + bank);
        }
        c.write(0x0000, 0x00);
        for bank in 0..4 {
            c.write(0x4000, bank);
            c.write(0xA123, 0x77);
            assert_eq!(c.read(0xA123), 0x10 + bank, "モード 0 では読み出しだけできる");
        }
    }

    #[test]
    fn huc3_maps_clock_and_infrared_instead_of_ram() {
        let mut c = cart(0xFE, 4, 0x03);
        // ゲームが起動時に行う状態の確認
        c.write(0x0000, 0x0D);
        assert_eq!(c.read(0xA000) & 1, 1);
        c.write(0x0000, 0x0B);
        c.write(0xA000, 0x62);
        c.write(0x0000, 0x0D);
        c.write(0xA000, 0xFE);
        assert_eq!(c.read(0xA000) & 1, 1);
        c.write(0x0000, 0x0C);
        assert_eq!(c.read(0xBFFF) & 0x0F, 1, "窓の中の位置は関係ない");

        c.write(0x0000, 0x0E);
        c.write(0xA000, 0x01);
        assert_eq!(c.read(0xA000), 0xC0);
        c.write(0x0000, 0x05);
        assert_eq!(c.read(0xA000), 0xFF);
        assert!(c.ram.iter().all(|&byte| byte == 0), "RAM には書かれない");
    }

    #[test]
    fn huc3_clock_survives_power_off() {
        let mut c = cart(0xFE, 4, 0x03);
        assert!(has_battery(&c.rom));
        // アラームの時刻の 1 桁目に 9 を書く
        c.write(0x0000, 0x0B);
        for command in [0x48, 0x55, 0x39] {
            c.write(0xA000, command);
            c.write(0x0000, 0x0D);
            c.write(0xA000, 0xFE);
            c.write(0x0000, 0x0B);
        }
        assert!(c.take_clock_modified());

        let mut next = cart(0xFE, 4, 0x03);
        next.restore_clock(c.clock_state().unwrap(), 25 * 3600);
        let Some(ClockState::Huc3(state)) = next.clock_state() else { panic!("HuC3 の時計がない") };
        assert_eq!(state.memory[0x58], 9);
        assert_eq!(state.memory[0x10..0x16], [60 & 0x0F, 60 >> 4, 0, 1, 0, 0], "1 日と 60 分");
    }

    #[test]
    fn huc3_clock_follows_emulated_time() {
        let mut c = cart(0xFE, 4, 0x03);
        for _ in 0..60 {
            c.advance_clock(1 << 20);
        }
        // 時刻を写し取り、0 番地から分の下位の桁を読む
        for command in [0x60, 0x40, 0x50, 0x10] {
            c.write(0x0000, 0x0B);
            c.write(0xA000, command);
            c.write(0x0000, 0x0D);
            c.write(0xA000, 0xFE);
        }
        c.write(0x0000, 0x0C);
        assert_eq!(c.read(0xA000), 0x91);
    }

    /// 32 バンクの MMM01。先頭はふつうの MBC1 のゲームで、末尾 32KB にメニューがある。
    fn mmm01() -> TestCart {
        let mut rom = cart(0x01, 32, 0).rom;
        put_logo(&mut rom, 30);
        rom[30 * ROM_BANK + 0x147] = 0x0D;
        rom[30 * ROM_BANK + 0x149] = 0x03;
        let ram = vec![0; ram_size(&rom)];
        Cartridge::new(rom, ram)
    }

    #[test]
    fn mmm01_starts_at_menu_and_maps_game() {
        let mut c = mmm01();
        assert_eq!(visible_banks(&c), (30, 31));
        // バンク 8–15 の 128KB のゲームを選ぶ: rom_low の bit3–4 を固定し、RAM はバンク 2 に固定する
        c.write(0x2000, 0x08);
        c.write(0x6000, 0x30);
        c.write(0x4000, 0x02);
        assert_eq!(visible_banks(&c), (30, 31), "確定するまではメニューのまま");
        c.write(0x0000, 0x7A);
        assert_eq!(visible_banks(&c), (8, 9));
        // ゲームからは 3bit の ROM バンクだけが見える
        c.write(0x2000, 0x13);
        assert_eq!(visible_banks(&c), (8, 11));
        c.write(0x2000, 0x00);
        assert_eq!(visible_banks(&c), (8, 9));
        c.write(0xA000, 0x55);
        c.write(0x4000, 0x01);
        assert_eq!(c.read(0xA000), 0x55, "RAM バンクは変えられない");
        assert_eq!(c.ram[2 * RAM_BANK], 0x55);
        c.write(0x0000, 0x00);
        assert_eq!(c.read(0xA000), 0xFF);
    }

    #[test]
    fn mbc5_rumble_bit_does_not_select_ram_bank() {
        for (kind, expected) in [(0x1E, 0x42), (0x1B, 0x00)] {
            let mut c = cart(kind, 4, 0x04);
            c.write(0x0000, 0x0A);
            c.write(0xA000, 0x42);
            c.write(0x4000, 0x08);
            assert_eq!(c.read(0xA000), expected);
        }
    }
}
