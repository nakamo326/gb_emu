use gb_core::platform::CartridgeBus;
use std::fs;

#[derive(Debug, Clone, Copy)]
pub enum CartridgeType {
    RomOnly = 0x00,
    Mbc1 = 0x01,
    Mbc1Ram = 0x02,
    Mbc1RamBattery = 0x03,
    Mbc2 = 0x05,
    Mbc2Battery = 0x06,
    RomRam = 0x08,
    RomRamBattery = 0x09,
    Mbc3 = 0x11,
    Mbc3Ram = 0x12,
    Mbc3RamBattery = 0x13,
    Mbc3Timer = 0x0F,
    Mbc3TimerRam = 0x10,
    Mbc5 = 0x19,
    Mbc5Ram = 0x1A,
    Mbc5RamBattery = 0x1B,
    Mbc5Rumble = 0x1C,
    Mbc5RumbleRam = 0x1D,
    Mbc5RumbleRamBattery = 0x1E,
}

impl From<u8> for CartridgeType {
    fn from(value: u8) -> Self {
        match value {
            0x00 => CartridgeType::RomOnly,
            0x01 => CartridgeType::Mbc1,
            0x02 => CartridgeType::Mbc1Ram,
            0x03 => CartridgeType::Mbc1RamBattery,
            0x05 => CartridgeType::Mbc2,
            0x06 => CartridgeType::Mbc2Battery,
            0x08 => CartridgeType::RomRam,
            0x09 => CartridgeType::RomRamBattery,
            0x0F => CartridgeType::Mbc3Timer,
            0x10 => CartridgeType::Mbc3TimerRam,
            0x11 => CartridgeType::Mbc3,
            0x12 => CartridgeType::Mbc3Ram,
            0x13 => CartridgeType::Mbc3RamBattery,
            0x19 => CartridgeType::Mbc5,
            0x1A => CartridgeType::Mbc5Ram,
            0x1B => CartridgeType::Mbc5RamBattery,
            0x1C => CartridgeType::Mbc5Rumble,
            0x1D => CartridgeType::Mbc5RumbleRam,
            0x1E => CartridgeType::Mbc5RumbleRamBattery,
            _ => CartridgeType::RomOnly,
        }
    }
}

pub trait MemoryBankController {
    fn read(&self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, value: u8);
}

/// ROM と外部 RAM。存在しないバンクや番地は、実機ではアドレス線が足りずに折り返して見えるため、
/// 容量の剰余で読み書きする。
struct Memory {
    rom: Vec<u8>,
    ram: Vec<u8>,
}

impl Memory {
    fn new(rom: Vec<u8>, ram_size: usize) -> Self {
        Self { rom, ram: vec![0; ram_size] }
    }

    fn read_rom(&self, bank: usize, addr: u16) -> u8 {
        self.rom[(bank * 0x4000 + (addr as usize & 0x3FFF)) % self.rom.len()]
    }

    fn read_ram(&self, bank: usize, addr: u16) -> u8 {
        if self.ram.is_empty() {
            return 0xFF;
        }
        self.ram[(bank * 0x2000 + (addr as usize & 0x1FFF)) % self.ram.len()]
    }

    fn write_ram(&mut self, bank: usize, addr: u16, value: u8) {
        if self.ram.is_empty() {
            return;
        }
        let len = self.ram.len();
        self.ram[(bank * 0x2000 + (addr as usize & 0x1FFF)) % len] = value;
    }
}

/// MBC なし（ROM のみ、または ROM + RAM）。
pub struct RomOnly {
    mem: Memory,
}

impl RomOnly {
    pub fn new(rom: Vec<u8>, ram_size: usize) -> Self {
        Self { mem: Memory::new(rom, ram_size) }
    }
}

impl MemoryBankController for RomOnly {
    fn read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7FFF => self.mem.rom.get(addr as usize).copied().unwrap_or(0xFF),
            0xA000..=0xBFFF => self.mem.read_ram(0, addr),
            _ => 0xFF,
        }
    }

    fn write(&mut self, addr: u16, value: u8) {
        if let 0xA000..=0xBFFF = addr {
            self.mem.write_ram(0, addr, value);
        }
    }
}

pub struct Mbc1 {
    mem: Memory,
    /// 0x2000 レジスタ: ROM バンクの下位 5bit（0 は 1 になる）
    bank_low: u8,
    /// 0x4000 レジスタ: ROM バンクの上位 2bit、または RAM バンク
    bank_high: u8,
    ram_enabled: bool,
    /// true なら `bank_high` が 0x0000–0x3FFF と RAM にも効く
    mode: bool,
}

impl Mbc1 {
    pub fn new(rom: Vec<u8>, ram_size: usize) -> Self {
        let mem = Memory::new(rom, ram_size);
        Self { mem, bank_low: 1, bank_high: 0, ram_enabled: false, mode: false }
    }

    fn high_if_mode(&self) -> usize {
        if self.mode { self.bank_high as usize } else { 0 }
    }
}

impl MemoryBankController for Mbc1 {
    fn read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x3FFF => self.mem.read_rom(self.high_if_mode() << 5, addr),
            0x4000..=0x7FFF => {
                let bank = (self.bank_high << 5 | self.bank_low) as usize;
                self.mem.read_rom(bank, addr)
            }
            0xA000..=0xBFFF if self.ram_enabled => self.mem.read_ram(self.high_if_mode(), addr),
            _ => 0xFF,
        }
    }

    fn write(&mut self, addr: u16, value: u8) {
        match addr {
            0x0000..=0x1FFF => self.ram_enabled = value & 0x0F == 0x0A,
            0x2000..=0x3FFF => self.bank_low = (value & 0x1F).max(1),
            0x4000..=0x5FFF => self.bank_high = value & 0x03,
            0x6000..=0x7FFF => self.mode = value & 0x01 != 0,
            0xA000..=0xBFFF if self.ram_enabled => {
                self.mem.write_ram(self.high_if_mode(), addr, value);
            }
            _ => {}
        }
    }
}

/// MBC2。RAM はチップに内蔵された 512 × 4bit で、ヘッダの RAM サイズは 0 になっている。
pub struct Mbc2 {
    mem: Memory,
    rom_bank: u8,
    ram_enabled: bool,
}

impl Mbc2 {
    pub fn new(rom: Vec<u8>) -> Self {
        Self { mem: Memory::new(rom, 0x200), rom_bank: 1, ram_enabled: false }
    }
}

impl MemoryBankController for Mbc2 {
    fn read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x3FFF => self.mem.read_rom(0, addr),
            0x4000..=0x7FFF => self.mem.read_rom(self.rom_bank as usize, addr),
            0xA000..=0xBFFF if self.ram_enabled => self.mem.read_ram(0, addr) | 0xF0,
            _ => 0xFF,
        }
    }

    fn write(&mut self, addr: u16, value: u8) {
        match addr {
            // アドレスの bit8 でどちらのレジスタかが決まる
            0x0000..=0x3FFF if addr & 0x100 == 0 => self.ram_enabled = value & 0x0F == 0x0A,
            0x0000..=0x3FFF => self.rom_bank = (value & 0x0F).max(1),
            0xA000..=0xBFFF if self.ram_enabled => self.mem.write_ram(0, addr, value),
            _ => {}
        }
    }
}

/// MBC3。RTC は未実装で、レジスタは常に 0 と読める。
pub struct Mbc3 {
    mem: Memory,
    rom_bank: u8,
    /// 0x00–0x07 は RAM バンク、0x08–0x0C は RTC レジスタ
    ram_bank: u8,
    ram_enabled: bool,
}

impl Mbc3 {
    pub fn new(rom: Vec<u8>, ram_size: usize) -> Self {
        let mem = Memory::new(rom, ram_size);
        Self { mem, rom_bank: 1, ram_bank: 0, ram_enabled: false }
    }
}

impl MemoryBankController for Mbc3 {
    fn read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x3FFF => self.mem.read_rom(0, addr),
            0x4000..=0x7FFF => self.mem.read_rom(self.rom_bank as usize, addr),
            0xA000..=0xBFFF if self.ram_enabled => match self.ram_bank {
                0x00..=0x07 => self.mem.read_ram(self.ram_bank as usize, addr),
                0x08..=0x0C => 0x00,
                _ => 0xFF,
            },
            _ => 0xFF,
        }
    }

    fn write(&mut self, addr: u16, value: u8) {
        match addr {
            0x0000..=0x1FFF => self.ram_enabled = value & 0x0F == 0x0A,
            0x2000..=0x3FFF => {
                // 2MB を超える ROM には、バンク番号が 8bit の MBC30 が使われている
                let mask = if self.mem.rom.len() > 0x20_0000 { 0xFF } else { 0x7F };
                self.rom_bank = (value & mask).max(1);
            }
            0x4000..=0x5FFF => self.ram_bank = value & 0x0F,
            0xA000..=0xBFFF if self.ram_enabled && self.ram_bank <= 0x07 => {
                self.mem.write_ram(self.ram_bank as usize, addr, value);
            }
            _ => {}
        }
    }
}

pub struct Mbc5 {
    mem: Memory,
    rom_bank: u16,
    ram_bank: u8,
    /// Rumble 付きでは RAM バンクの bit3 がモーターにつながっている
    ram_bank_mask: u8,
    ram_enabled: bool,
}

impl Mbc5 {
    pub fn new(rom: Vec<u8>, ram_size: usize, rumble: bool) -> Self {
        let ram_bank_mask = if rumble { 0x07 } else { 0x0F };
        let mem = Memory::new(rom, ram_size);
        Self { mem, rom_bank: 1, ram_bank: 0, ram_bank_mask, ram_enabled: false }
    }
}

impl MemoryBankController for Mbc5 {
    fn read(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x3FFF => self.mem.read_rom(0, addr),
            0x4000..=0x7FFF => self.mem.read_rom(self.rom_bank as usize, addr),
            0xA000..=0xBFFF if self.ram_enabled => self.mem.read_ram(self.ram_bank as usize, addr),
            _ => 0xFF,
        }
    }

    fn write(&mut self, addr: u16, value: u8) {
        match addr {
            // ほかの MBC と違い、8bit すべてを比較する
            0x0000..=0x1FFF => self.ram_enabled = value == 0x0A,
            0x2000..=0x2FFF => self.rom_bank = self.rom_bank & 0x100 | value as u16,
            0x3000..=0x3FFF => self.rom_bank = self.rom_bank & 0x0FF | (value as u16 & 1) << 8,
            0x4000..=0x5FFF => self.ram_bank = value & self.ram_bank_mask,
            0xA000..=0xBFFF if self.ram_enabled => {
                self.mem.write_ram(self.ram_bank as usize, addr, value);
            }
            _ => {}
        }
    }
}

pub struct Cartridge {
    mbc: Box<dyn MemoryBankController>,
    header: CartridgeHeader,
}

#[derive(Debug)]
pub struct CartridgeHeader {
    pub title: String,
    pub cartridge_type: CartridgeType,
    pub rom_size: u8,
    pub ram_size: u8,
    /// ROM ヘッダ 0x0143: 0x80=CGB 対応、0xC0=CGB 専用、その他=DMG
    pub cgb_flag: u8,
}

impl Cartridge {
    pub fn new(rom_path: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let rom = fs::read(rom_path)?;
        
        if rom.len() < 0x150 {
            return Err("ROM file too small".into());
        }

        let header = CartridgeHeader {
            // 0x0143 は CGB フラグのためタイトルは 0x134..0x143（15 バイト）まで
            title: String::from_utf8_lossy(&rom[0x134..0x143])
                .trim_end_matches('\0')
                .to_string(),
            cartridge_type: CartridgeType::from(rom[0x147]),
            rom_size: rom[0x148],
            ram_size: rom[0x149],
            cgb_flag: rom[0x0143],
        };

        let ram_size = match header.ram_size {
            0x00 => 0,
            0x01 => 0x800,    // 2KB
            0x02 => 0x2000,   // 8KB
            0x03 => 0x8000,   // 32KB
            0x04 => 0x20000,  // 128KB
            0x05 => 0x10000,  // 64KB
            _ => 0,
        };

        let mbc: Box<dyn MemoryBankController> = match header.cartridge_type {
            CartridgeType::RomOnly | CartridgeType::RomRam | CartridgeType::RomRamBattery => {
                Box::new(RomOnly::new(rom, ram_size))
            }
            CartridgeType::Mbc1 | CartridgeType::Mbc1Ram | CartridgeType::Mbc1RamBattery => {
                Box::new(Mbc1::new(rom, ram_size))
            }
            CartridgeType::Mbc2 | CartridgeType::Mbc2Battery => Box::new(Mbc2::new(rom)),
            CartridgeType::Mbc3
            | CartridgeType::Mbc3Ram
            | CartridgeType::Mbc3RamBattery
            | CartridgeType::Mbc3Timer
            | CartridgeType::Mbc3TimerRam => Box::new(Mbc3::new(rom, ram_size)),
            CartridgeType::Mbc5 | CartridgeType::Mbc5Ram | CartridgeType::Mbc5RamBattery => {
                Box::new(Mbc5::new(rom, ram_size, false))
            }
            CartridgeType::Mbc5Rumble
            | CartridgeType::Mbc5RumbleRam
            | CartridgeType::Mbc5RumbleRamBattery => Box::new(Mbc5::new(rom, ram_size, true)),
        };

        Ok(Self { mbc, header })
    }

    pub fn read(&self, addr: u16) -> u8 {
        self.mbc.read(addr)
    }

    pub fn write(&mut self, addr: u16, value: u8) {
        self.mbc.write(addr, value);
    }

    pub fn header(&self) -> &CartridgeHeader {
        &self.header
    }
}

impl CartridgeBus for Cartridge {
    fn read(&self, addr: u16) -> u8 {
        self.mbc.read(addr)
    }
    fn write(&mut self, addr: u16, val: u8) {
        self.mbc.write(addr, val);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 各バンクの先頭 2 バイトにバンク番号を書いた ROM。
    fn numbered_rom(banks: usize) -> Vec<u8> {
        let mut rom = vec![0; banks * 0x4000];
        for (i, bank) in rom.chunks_mut(0x4000).enumerate() {
            bank[..2].copy_from_slice(&(i as u16).to_le_bytes());
        }
        rom
    }

    /// 0x0000 と 0x4000 に見えている ROM バンク。
    fn visible_banks(mbc: &impl MemoryBankController) -> (u16, u16) {
        let at = |a| u16::from_le_bytes([mbc.read(a), mbc.read(a + 1)]);
        (at(0x0000), at(0x4000))
    }

    #[test]
    fn mbc1_combines_bank_registers() {
        let mut m = Mbc1::new(numbered_rom(128), 0x8000);
        assert_eq!(visible_banks(&m), (0, 1));
        for (low, high, mode, expected) in [
            (0x00, 0, 0, (0x00, 0x01)),
            (0x12, 2, 0, (0x00, 0x52)), // 上位 2bit はモード 0 でも 0x4000 側に効く
            (0x12, 2, 1, (0x40, 0x52)),
            (0x00, 1, 0, (0x00, 0x21)), // 0x20 は選べず 0x21 になる
            (0xE5, 3, 1, (0x60, 0x65)),
        ] {
            m.write(0x2000, low);
            m.write(0x4000, high);
            m.write(0x6000, mode);
            assert_eq!(visible_banks(&m), expected, "{low:#x} {high} {mode}");
        }
    }

    #[test]
    fn rom_bank_wraps_at_rom_size() {
        let mut m = Mbc1::new(numbered_rom(8), 0);
        m.write(0x2000, 0x0A);
        assert_eq!(visible_banks(&m), (0, 2));
        // 0 → 1 の読み替えは折り返しの前に行われるので、0x10 はバンク 0 になる
        m.write(0x2000, 0x10);
        assert_eq!(visible_banks(&m), (0, 0));

        let mut m = Mbc5::new(numbered_rom(64), 0, false);
        m.write(0x2000, 0x45);
        assert_eq!(visible_banks(&m), (0, 5));
    }

    #[test]
    fn mbc3_bank_width_depends_on_rom_size() {
        for (banks, expected) in [(128, 0x01), (256, 0x80)] {
            let mut m = Mbc3::new(numbered_rom(banks), 0);
            m.write(0x2000, 0x80);
            assert_eq!(visible_banks(&m), (0, expected));
        }
    }

    #[test]
    fn mbc5_uses_9bit_bank_and_allows_bank_0() {
        let mut m = Mbc5::new(numbered_rom(512), 0, false);
        m.write(0x2000, 0x34);
        m.write(0x3000, 0x01);
        assert_eq!(visible_banks(&m), (0, 0x134));
        m.write(0x2000, 0);
        m.write(0x3000, 0);
        assert_eq!(visible_banks(&m), (0, 0));
    }

    #[test]
    fn ram_is_gated_banked_and_mirrored() {
        // (コントローラ, RAM 有効値, RAM バンクを選ぶ手順)
        let rom = || numbered_rom(4);
        let mut mbc1 = Mbc1::new(rom(), 0x8000);
        mbc1.write(0x6000, 1);
        let controllers: [Box<dyn MemoryBankController>; 3] = [
            Box::new(mbc1),
            Box::new(Mbc3::new(rom(), 0x8000)),
            Box::new(Mbc5::new(rom(), 0x8000, false)),
        ];
        for mut m in controllers {
            m.write(0xA000, 0x55);
            assert_eq!(m.read(0xA000), 0xFF, "無効な間は読み書きできない");
            m.write(0x0000, 0x0A);
            assert_eq!(m.read(0xA000), 0x00);
            for bank in 0..4 {
                m.write(0x4000, bank);
                m.write(0xA123, 0x10 + bank);
            }
            for bank in 0..4 {
                m.write(0x4000, bank);
                assert_eq!(m.read(0xA123), 0x10 + bank);
            }
        }
        // 2KB の RAM は 8KB の窓に 4 回折り返して見える
        let mut m = RomOnly::new(rom(), 0x800);
        m.write(0xA001, 0x77);
        assert_eq!(m.read(0xB801), 0x77);
    }

    #[test]
    fn mbc2_has_built_in_4bit_ram() {
        let mut m = Mbc2::new(numbered_rom(16));
        m.write(0x0000, 0x0A); // bit8 = 0: RAM 有効化
        m.write(0x2100, 0x05); // bit8 = 1: ROM バンク
        assert_eq!(visible_banks(&m), (0, 5));
        m.write(0xA000, 0xAB);
        assert_eq!((m.read(0xA000), m.read(0xA200)), (0xFB, 0xFB));
    }

    #[test]
    fn mbc5_rumble_bit_does_not_select_ram_bank() {
        for (rumble, expected) in [(true, 0x42), (false, 0x00)] {
            let mut m = Mbc5::new(numbered_rom(4), 0x20000, rumble);
            m.write(0x0000, 0x0A);
            m.write(0xA000, 0x42);
            m.write(0x4000, 0x08);
            assert_eq!(m.read(0xA000), expected);
        }
    }
}
