//! カートリッジのセーブメモリ（SRAM / Flash / EEPROM）。
//!
//! ROM ヘッダーに種類の欄はないので、Nintendo のライブラリが ROM に埋め込む
//! 識別文字列（`FLASH1M_V` など）で見分ける。文字列がなければ SRAM とみなす。
//! 書き込みと消去は待ち時間なしで終わる。

/// 最大の Flash 128KB に合わせたバッファの大きさ
pub const SAVE_SIZE: usize = 0x2_0000;
const BANK_SIZE: usize = 0x1_0000;
/// ホストが変更分だけをファイルに書くときの単位。SD カードのブロックに合わせる
pub const SAVE_BLOCK: usize = 512;

#[cfg(feature = "alloc")]
pub(crate) type SaveBuf = alloc::boxed::Box<[u8]>;
#[cfg(not(feature = "alloc"))]
pub(crate) type SaveBuf = &'static mut [u8; SAVE_SIZE];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveKind {
    Sram,
    Flash64,
    Flash128,
    /// 512B か 8KB かは、ゲームが送るアドレスの幅で分かる
    Eeprom,
}

impl SaveKind {
    /// 識別文字列はワード境界に置かれる。
    pub fn detect(rom: &[u8]) -> Self {
        for (i, word) in rom.chunks_exact(4).enumerate() {
            if !matches!(word, b"EEPR" | b"SRAM" | b"FLAS") {
                continue;
            }
            let s = &rom[i * 4..];
            if s.starts_with(b"EEPROM_V") {
                return Self::Eeprom;
            } else if s.starts_with(b"SRAM_V") || s.starts_with(b"SRAM_F_V") {
                return Self::Sram;
            } else if s.starts_with(b"FLASH1M_V") {
                return Self::Flash128;
            } else if s.starts_with(b"FLASH_V") || s.starts_with(b"FLASH512_V") {
                return Self::Flash64;
            }
        }
        Self::Sram
    }
}

/// Flash のコマンド列 (0x5555 = AA, 0x2AAA = 55, 0x5555 = コマンド) の進み具合
#[derive(Clone, Copy, PartialEq, Eq)]
enum FlashState {
    Idle,
    Unlock1,
    Unlock2,
    /// 次の書き込みがデータになる
    Program,
    /// 次の書き込みがバンク番号になる
    SelectBank,
}

struct Flash {
    state: FlashState,
    /// 消去コマンド (0x80) を受け付け、対象の指定を待っている
    erase: bool,
    id_mode: bool,
    bank: usize,
}

/// 1bit ずつやりとりする EEPROM の通信状態
struct Eeprom {
    /// アドレスの bit 数 (6: 512B, 14: 8KB)
    addr_bits: u32,
    received: u128,
    count: u32,
    /// 読み出し中のブロックの先頭と、次に返す bit (先頭の 4bit はダミー)
    read: Option<(usize, u32)>,
}

pub struct Backup {
    data: SaveBuf,
    kind: SaveKind,
    flash: Flash,
    eeprom: Eeprom,
    /// 書き込みがあった。ホストは、書き込みが落ち着いたかを見るためにこれを消してよい
    pub dirty: bool,
    /// ホストがまだファイルに書いていないブロック
    changed: [u32; SAVE_SIZE / SAVE_BLOCK / 32],
}

impl Backup {
    pub(crate) fn new(data: SaveBuf, kind: SaveKind) -> Self {
        Self {
            data,
            kind,
            flash: Flash { state: FlashState::Idle, erase: false, id_mode: false, bank: 0 },
            eeprom: Eeprom { addr_bits: 14, received: 0, count: 0, read: None },
            dirty: false,
            changed: [0; _],
        }
    }

    pub fn kind(&self) -> SaveKind {
        self.kind
    }

    fn len(&self) -> usize {
        match self.kind {
            SaveKind::Sram | SaveKind::Flash64 => BANK_SIZE,
            SaveKind::Flash128 => SAVE_SIZE,
            SaveKind::Eeprom => 8 << self.eeprom.addr_bits.min(10),
        }
    }

    /// セーブファイルとして保存する中身。EEPROM の長さは、ゲームが最初に触るまで 8KB とみなす
    pub fn data(&self) -> &[u8] {
        &self.data[..self.len()]
    }

    /// ホストがセーブファイルを直接読み込むための [`data`](Self::data)
    pub fn data_mut(&mut self) -> &mut [u8] {
        let len = self.data().len();
        &mut self.data[..len]
    }

    /// セーブファイルの中身を戻す。長い分は捨てる
    pub fn load(&mut self, save: &[u8]) {
        let n = save.len().min(self.len());
        self.data[..n].copy_from_slice(&save[..n]);
    }

    fn mark(&mut self, start: usize, len: usize) {
        self.dirty = true;
        for block in start / SAVE_BLOCK..(start + len).div_ceil(SAVE_BLOCK) {
            self.mark_changed(block);
        }
    }

    /// `block` をファイルに書けなかったときに、もう一度書く対象に戻す。
    pub fn mark_changed(&mut self, block: usize) {
        self.changed[block / 32] |= 1 << (block % 32);
    }

    /// ファイルにまだ書いていないブロックを 1 つ取り出す。`data()` の `block * SAVE_BLOCK` から
    /// [`SAVE_BLOCK`] バイトを書く
    pub fn take_changed(&mut self) -> Option<usize> {
        let i = self.changed.iter().position(|&bits| bits != 0)?;
        let block = i * 32 + self.changed[i].trailing_zeros() as usize;
        self.changed[i] &= self.changed[i] - 1;
        Some(block)
    }

    // ---- 0x0E000000 からの 8bit バス (SRAM / Flash) ----

    pub(crate) fn read(&self, addr: u32) -> u8 {
        let a = addr as usize & (BANK_SIZE - 1);
        match self.kind {
            SaveKind::Sram => self.data[a],
            // 64KB は Panasonic、128KB は Sanyo のチップを名乗る
            SaveKind::Flash64 if self.flash.id_mode && a < 2 => [0x32, 0x1B][a],
            SaveKind::Flash128 if self.flash.id_mode && a < 2 => [0x62, 0x13][a],
            SaveKind::Flash64 | SaveKind::Flash128 => self.data[self.flash.bank * BANK_SIZE + a],
            // SRAM が載っていないことを確かめるゲームがある
            SaveKind::Eeprom => 0xFF,
        }
    }

    pub(crate) fn write(&mut self, addr: u32, val: u8) {
        let a = addr as usize & (BANK_SIZE - 1);
        match self.kind {
            // 同じ値を書き直し続けるゲームのために、変わったときだけ記録する
            SaveKind::Sram if self.data[a] == val => {}
            SaveKind::Sram => {
                self.data[a] = val;
                self.mark(a, 1);
            }
            SaveKind::Flash64 | SaveKind::Flash128 => self.write_flash(a, val),
            SaveKind::Eeprom => {}
        }
    }

    fn write_flash(&mut self, a: usize, val: u8) {
        let base = self.flash.bank * BANK_SIZE;
        let state = core::mem::replace(&mut self.flash.state, FlashState::Idle);
        match (state, a, val) {
            (FlashState::Program, ..) => {
                self.data[base + a] = val;
                self.mark(base + a, 1);
            }
            (FlashState::SelectBank, 0, _) => self.flash.bank = val as usize & 1,
            (FlashState::Idle, 0x5555, 0xAA) => self.flash.state = FlashState::Unlock1,
            (FlashState::Unlock1, 0x2AAA, 0x55) => self.flash.state = FlashState::Unlock2,
            (FlashState::Unlock2, ..) => {
                let erase = core::mem::take(&mut self.flash.erase);
                match (a, val) {
                    (0x5555, 0x90) => self.flash.id_mode = true,
                    (0x5555, 0xF0) => self.flash.id_mode = false,
                    (0x5555, 0x80) => self.flash.erase = true,
                    (0x5555, 0xA0) => self.flash.state = FlashState::Program,
                    (0x5555, 0xB0) if self.kind == SaveKind::Flash128 => {
                        self.flash.state = FlashState::SelectBank;
                    }
                    (0x5555, 0x10) if erase => {
                        let len = self.len();
                        self.data[..len].fill(0xFF);
                        self.mark(0, len);
                    }
                    (_, 0x30) if erase => {
                        let sector = base + (a & 0xF000);
                        self.data[sector..sector + 0x1000].fill(0xFF);
                        self.mark(sector, 0x1000);
                    }
                    _ => {}
                }
            }
            // Macronix は、コマンド列なしの F0 でも ID モードなどを抜ける
            (_, _, 0xF0) => {
                self.flash.erase = false;
                self.flash.id_mode = false;
            }
            _ => {}
        }
    }

    // ---- 0x0D000000 付近の 1bit シリアル (EEPROM) ----

    /// DMA の開始。1 回の DMA が 1 つのコマンドなので、その長さからアドレスの幅が分かる。
    pub(crate) fn eeprom_begin(&mut self, units: u32) {
        match units {
            9 | 73 => self.eeprom.addr_bits = 6,
            17 | 81 => self.eeprom.addr_bits = 14,
            _ => {}
        }
        self.eeprom.count = 0;
    }

    pub(crate) fn eeprom_read(&mut self) -> u16 {
        let Some((base, pos)) = self.eeprom.read else {
            return 1; // 書き込み完了
        };
        self.eeprom.read = (pos < 67).then_some((base, pos + 1));
        if pos < 4 {
            return 0;
        }
        let bit = pos as usize - 4;
        (self.data[base + bit / 8] >> (7 - bit % 8)) as u16 & 1
    }

    pub(crate) fn eeprom_write(&mut self, val: u16) {
        let e = &mut self.eeprom;
        e.received = e.received << 1 | (val & 1) as u128;
        e.count += 1;
        // いちばん長いコマンドは 2 + 14 + 64 + 1 ビット
        if !(2..=81).contains(&e.count) {
            return;
        }
        let is_read = match (e.received >> (e.count - 2)) as u8 & 3 {
            0b11 => true,
            0b10 => false,
            _ => return,
        };
        let data_bits = if is_read { 0 } else { 64 };
        if e.count != 2 + e.addr_bits + data_bits + 1 {
            return;
        }
        e.count = 0;
        // アドレスは 8 バイト単位。8KB の 14bit は下位 10bit だけが有効
        let block = (e.received >> (data_bits + 1)) as usize & ((1 << e.addr_bits.min(10)) - 1);
        let base = block * 8;
        if is_read {
            e.read = Some((base, 0));
        } else {
            let data = (e.received >> 1) as u64;
            self.data[base..base + 8].copy_from_slice(&data.to_be_bytes());
            self.mark(base, 8);
        }
    }
}

/// Flash は `suite_tests.rs` の検証 ROM が確かめる。
#[cfg(all(test, feature = "alloc"))]
mod tests {
    use crate::gba::Gba;
    use crate::save::SaveKind;

    const EWRAM: u32 = 0x0200_0000;

    fn rom_with(id: &[u8], len: usize) -> Vec<u8> {
        let mut rom = vec![0; len];
        rom[0..4].copy_from_slice(&0xEAFF_FFFEu32.to_le_bytes()); // B .
        rom[0x100..0x100 + id.len()].copy_from_slice(id);
        rom
    }

    /// DMA3 を使い、`units` 個の半語を転送する。
    fn dma3(gba: &mut Gba, src: u32, dst: u32, units: u16) {
        gba.bus.write32(0x0400_00D4, src);
        gba.bus.write32(0x0400_00D8, dst);
        gba.bus.write32(0x0400_00DC, 0x8000_0000 | units as u32);
        gba.bus.dma_service();
    }

    fn send(gba: &mut Gba, port: u32, bits: &[u16]) {
        for (i, &b) in bits.iter().enumerate() {
            gba.bus.write16(EWRAM + i as u32 * 2, b);
        }
        dma3(gba, EWRAM, port, bits.len() as u16);
    }

    fn bits_of(val: u64, n: u32) -> impl Iterator<Item = u16> {
        (0..n).rev().map(move |i| (val >> i) as u16 & 1)
    }

    fn eeprom_write(gba: &mut Gba, port: u32, addr_bits: u32, block: u64, data: u64) {
        let bits: Vec<u16> =
            [1, 0].into_iter().chain(bits_of(block, addr_bits)).chain(bits_of(data, 64)).chain([0]).collect();
        send(gba, port, &bits);
        assert_eq!(gba.bus.read16(port) & 1, 1, "書き込みが終わらない");
    }

    fn eeprom_read(gba: &mut Gba, port: u32, addr_bits: u32, block: u64) -> u64 {
        let bits: Vec<u16> = [1, 1].into_iter().chain(bits_of(block, addr_bits)).chain([0]).collect();
        send(gba, port, &bits);
        dma3(gba, port, EWRAM + 0x1000, 68);
        (4..68).fold(0, |v, i| v << 1 | (gba.bus.read16(EWRAM + 0x1000 + i * 2) & 1) as u64)
    }

    #[test]
    fn detects_kind_from_id_string() {
        for (id, kind) in [
            (&b"EEPROM_V122"[..], SaveKind::Eeprom),
            (b"SRAM_V113", SaveKind::Sram),
            (b"SRAM_F_V103", SaveKind::Sram),
            (b"FLASH_V126", SaveKind::Flash64),
            (b"FLASH512_V131", SaveKind::Flash64),
            (b"FLASH1M_V103", SaveKind::Flash128),
            (b"", SaveKind::Sram),
        ] {
            assert_eq!(Gba::new(rom_with(id, 0x200), None).bus.backup.kind(), kind);
        }
    }

    #[test]
    fn changed_blocks_are_reported_once() {
        let mut gba = Gba::new(rom_with(b"FLASH1M_V103", 0x200), None);
        let command = |gba: &mut Gba, val| {
            gba.bus.write8(0x0E00_5555, 0xAA);
            gba.bus.write8(0x0E00_2AAA, 0x55);
            gba.bus.write8(0x0E00_5555, val);
        };
        command(&mut gba, 0xB0);
        gba.bus.write8(0x0E00_0000, 1); // 後半の 64KB
        command(&mut gba, 0xA0);
        gba.bus.write8(0x0E00_0201, 0x12);
        command(&mut gba, 0x80);
        gba.bus.write8(0x0E00_5555, 0xAA);
        gba.bus.write8(0x0E00_2AAA, 0x55);
        gba.bus.write8(0x0E00_F000, 0x30);
        let backup = &mut gba.bus.backup;
        let changed: Vec<_> = core::iter::from_fn(|| backup.take_changed()).collect();
        assert_eq!(changed, [&[0x81][..], &(0xF8..0x100).collect::<Vec<_>>()].concat());
        backup.mark_changed(3);
        assert_eq!((backup.take_changed(), backup.take_changed()), (Some(3), None));

        let mut gba = Gba::new(rom_with(b"SRAM_V113", 0x200), None);
        gba.bus.write8(0x0E00_0000, 0xFF);
        assert!(!gba.bus.backup.dirty);
        gba.bus.write8(0x0E00_7FFF, 0);
        assert_eq!(gba.bus.backup.take_changed(), Some(0x3F));
    }

    #[test]
    fn eeprom_round_trip() {
        // (アドレス幅, 容量, ROM の大きさ, ポート)
        for (addr_bits, size, rom_len, port) in [
            (6, 0x200, 0x200, 0x0D00_0000),
            (14, 0x2000, 0x200, 0x0D00_0000),
            (14, 0x2000, 0x200_0000, 0x0DFF_FF00),
        ] {
            let mut gba = Gba::new(rom_with(b"EEPROM_V124", rom_len), None);
            let last = size as u64 / 8 - 1;
            eeprom_write(&mut gba, port, addr_bits, 0, 0x0123_4567_89AB_CDEF);
            eeprom_write(&mut gba, port, addr_bits, last, 0xFEDC_BA98_7654_3210);
            assert!(gba.bus.backup.dirty);
            assert_eq!(eeprom_read(&mut gba, port, addr_bits, 0), 0x0123_4567_89AB_CDEF);
            assert_eq!(eeprom_read(&mut gba, port, addr_bits, last), 0xFEDC_BA98_7654_3210);
            assert_eq!(eeprom_read(&mut gba, port, addr_bits, 1), u64::MAX);

            let save = gba.bus.backup.data().to_vec();
            assert_eq!(save.len(), size);
            assert_eq!(save[..8], [0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF]);

            // 電源を入れ直してセーブを戻す
            let mut gba = Gba::new(rom_with(b"EEPROM_V124", rom_len), None);
            gba.bus.backup.load(&save);
            assert_eq!(eeprom_read(&mut gba, port, addr_bits, last), 0xFEDC_BA98_7654_3210);
            assert_eq!(gba.bus.read8(0x0E00_0000), 0xFF, "SRAM は載っていない");
        }
    }

    fn flash_command(gba: &mut Gba, command: u8) {
        for (addr, val) in [(0x5555, 0xAA), (0x2AAA, 0x55), (0x5555, command)] {
            gba.bus.write8(0x0E00_0000 + addr, val);
        }
    }

    #[test]
    fn flash_banks_survive_save_file() {
        let mut gba = Gba::new(rom_with(b"FLASH1M_V103", 0x200), None);
        for bank in 0..2 {
            flash_command(&mut gba, 0xB0);
            gba.bus.write8(0x0E00_0000, bank);
            flash_command(&mut gba, 0xA0);
            gba.bus.write8(0x0E00_1234, 0x50 + bank);
        }
        assert!(gba.bus.backup.dirty);
        let save = gba.bus.backup.data().to_vec();
        assert_eq!((save.len(), save[0x1234], save[0x1_1234]), (0x2_0000, 0x50, 0x51));

        let mut gba = Gba::new(rom_with(b"FLASH1M_V103", 0x200), None);
        gba.bus.backup.load(&save);
        assert_eq!(gba.bus.read8(0x0E00_1234), 0x50);
        flash_command(&mut gba, 0xB0);
        gba.bus.write8(0x0E00_0000, 1);
        assert_eq!(gba.bus.read8(0x0E00_1234), 0x51);
    }

    #[test]
    fn eeprom_ignores_overlong_stream() {
        let mut gba = Gba::new(rom_with(b"EEPROM_V124", 0x200), None);
        for _ in 0..200 {
            gba.bus.write16(0x0D00_0000, 0);
        }
        assert!(!gba.bus.backup.dirty);
        eeprom_write(&mut gba, 0x0D00_0000, 14, 3, 0x1122_3344_5566_7788);
        assert_eq!(eeprom_read(&mut gba, 0x0D00_0000, 14, 3), 0x1122_3344_5566_7788);
    }
}
