//! SD カードの ROM を、CPU から直接読める内蔵 Flash へ写す。
//!
//! 内蔵 RAM には 1MB を超える ROM が入らず、必要なバンクだけをその都度カードから読むと、切替のたびに
//! 映像と音が途切れる。Flash へ写しておけば、ゲーム中は今までの埋め込み ROM と同じ速さで読める。

use crate::block::DeviceError;
use crate::card::{Card, CardError, Path, Stamp};

/// 1 度に消せる大きさ。
pub const ERASE_SIZE: usize = 0x1_0000;
/// 1 度に書ける大きさ。
pub const PAGE_SIZE: usize = 256;

const CHUNK: usize = 2 * PAGE_SIZE;
const MAGIC: [u8; 8] = *b"GBROM\0\0\x01";
/// 目印、大きさ、更新日時、パスの長さ
const RECORD_HEADER: usize = 18;

/// ROM と、それがどのファイルかの記録を置く Flash の領域。
///
/// 書いた内容は、メソッドから戻ったときには `rom()` や `record()` から見えること。
pub trait RomFlash {
    /// ROM に使える大きさ。[`ERASE_SIZE`] の倍数
    fn capacity(&self) -> usize;
    fn rom(&self) -> &[u8];
    fn record(&self) -> &[u8];
    /// `offset` から [`ERASE_SIZE`] を消す。
    fn erase_rom(&mut self, offset: usize) -> Result<(), DeviceError>;
    fn program_rom(&mut self, offset: usize, page: &[u8; PAGE_SIZE]) -> Result<(), DeviceError>;
    fn erase_record(&mut self) -> Result<(), DeviceError>;
    fn program_record(&mut self, offset: usize, page: &[u8; PAGE_SIZE]) -> Result<(), DeviceError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    Card(CardError),
    TooLarge,
    /// ヘッダのチェックサムが合わない
    NotRom,
    Flash,
}

impl LoadError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Card(e) => e.message(),
            Self::TooLarge => "ROM TOO LARGE",
            Self::NotRom => "NOT A GB ROM",
            Self::Flash => "FLASH WRITE ERROR",
        }
    }
}

impl From<CardError> for LoadError {
    fn from(e: CardError) -> Self {
        Self::Card(e)
    }
}

impl From<DeviceError> for LoadError {
    fn from(_: DeviceError) -> Self {
        Self::Flash
    }
}

/// Flash にある ROM の、カードでのパスと見分ける値。
pub fn stored(flash: &dyn RomFlash) -> Option<(&str, Stamp)> {
    let record = flash.record();
    let u32_at = |i: usize| u32::from_le_bytes([record[i], record[i + 1], record[i + 2], record[i + 3]]);
    if record.len() < RECORD_HEADER || record[..8] != MAGIC {
        return None;
    }
    let len = u16::from_le_bytes([record[16], record[17]]) as usize;
    let path = record.get(RECORD_HEADER..RECORD_HEADER + len)?;
    Some((core::str::from_utf8(path).ok()?, Stamp { size: u32_at(8), modified: u32_at(12) }))
}

/// `path` の ROM を Flash に置き、その大きさを返す。`progress` には 0–100 を渡す。
pub fn load(
    card: &Card,
    path: &Path,
    flash: &mut dyn RomFlash,
    progress: &mut dyn FnMut(u32),
) -> Result<usize, LoadError> {
    let stamp = card.stamp(path)?;
    let size = stamp.size as usize;
    if size > flash.capacity() {
        return Err(LoadError::TooLarge);
    }
    if stored(flash) == Some((path.as_str(), stamp)) {
        return Ok(size);
    }

    let mut header = [0; 0x150];
    if size < header.len() {
        return Err(LoadError::NotRom);
    }
    card.open(path)?.read_exact(&mut header)?;
    if !header_checksum_ok(&header) {
        return Err(LoadError::NotRom);
    }

    // 途中で電源が切れたときに、書きかけの ROM を正しいものと間違えないよう、記録は先に消して最後に書く
    flash.erase_record()?;
    let mut file = card.open(path)?;
    let mut chunk = [0; CHUNK];
    for offset in (0..size).step_by(CHUNK) {
        if offset % ERASE_SIZE == 0 {
            progress((offset as u64 * 100 / size as u64) as u32);
            flash.erase_rom(offset)?;
        }
        let n = CHUNK.min(size - offset);
        chunk[n..].fill(0xFF);
        file.read_exact(&mut chunk[..n])?;
        for (i, page) in chunk.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
            flash.program_rom(offset + i * PAGE_SIZE, page)?;
        }
        if flash.rom()[offset..offset + n] != chunk[..n] {
            return Err(LoadError::Flash);
        }
    }

    let mut record = [0xFF; RECORD_HEADER + 1024];
    record[..8].copy_from_slice(&MAGIC);
    record[8..12].copy_from_slice(&stamp.size.to_le_bytes());
    record[12..16].copy_from_slice(&stamp.modified.to_le_bytes());
    record[16..18].copy_from_slice(&(path.len() as u16).to_le_bytes());
    record[RECORD_HEADER..RECORD_HEADER + path.len()].copy_from_slice(path.as_bytes());
    // 目印のある最初のページを最後に書く
    for (i, bytes) in record[..RECORD_HEADER + path.len()].chunks(PAGE_SIZE).enumerate().rev() {
        let mut page = [0xFF; PAGE_SIZE];
        page[..bytes.len()].copy_from_slice(bytes);
        flash.program_record(i * PAGE_SIZE, &page)?;
    }
    progress(100);
    if stored(flash) == Some((path.as_str(), stamp)) { Ok(size) } else { Err(LoadError::Flash) }
}

fn header_checksum_ok(header: &[u8; 0x150]) -> bool {
    let sum = header[0x134..=0x14C].iter().fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    sum == header[0x14D]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{FatKind, RamDisk, RamFlash, rom_with_title};

    fn rom(len: usize, seed: u8) -> Vec<u8> {
        let mut rom = rom_with_title("TEST");
        rom.resize(len, 0);
        for (i, b) in rom.iter_mut().enumerate().skip(0x150) {
            *b = (i / 251) as u8 ^ i as u8 ^ seed;
        }
        rom
    }

    fn load_path(disk: &mut RamDisk, flash: &mut RamFlash, path: &str) -> Result<usize, LoadError> {
        let card = Card::mount(disk).unwrap();
        load(&card, &path.try_into().unwrap(), flash, &mut |_| {})
    }

    #[test]
    fn copies_once_and_again_when_the_file_changes() {
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        let (a, b) = (rom(0x2_0000, 0), rom(0x1_8000 + 100, 9));
        disk.add("A.gb", &a);
        disk.add("dir/ビー.gbc", &b);
        let mut flash = RamFlash::new(4);
        assert_eq!(load_path(&mut disk, &mut flash, "A.gb"), Ok(a.len()));
        assert!(flash.rom()[..a.len()] == a);
        let erased = flash.erases;
        assert_eq!(load_path(&mut disk, &mut flash, "A.gb"), Ok(a.len()));
        assert_eq!(flash.erases, erased, "同じ ROM は写さない");
        assert_eq!(load_path(&mut disk, &mut flash, "dir/ビー.gbc"), Ok(b.len()));
        assert!(flash.rom()[..b.len()] == b);
        assert_eq!(stored(&flash).unwrap().0, "dir/ビー.gbc");

        disk.add("dir/ビー.gbc", &a);
        assert_eq!(load_path(&mut disk, &mut flash, "dir/ビー.gbc"), Ok(a.len()));
        assert!(flash.rom()[..a.len()] == a);
    }

    #[test]
    fn interrupted_copy_is_not_trusted() {
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        let a = rom(0x2_0000, 0);
        disk.add("A.gb", &a);
        disk.add("B.gb", &rom(0x2_0000, 5));
        for writes in [0, 1, 300, 511, 512] {
            let mut flash = RamFlash::new(4);
            load_path(&mut disk, &mut flash, "A.gb").unwrap();
            flash.fail_after = Some(writes);
            assert_eq!(load_path(&mut disk, &mut flash, "B.gb"), Err(LoadError::Flash), "{writes}");
            flash.fail_after = None;
            assert!(stored(&flash).is_none());
            load_path(&mut disk, &mut flash, "A.gb").unwrap();
            assert!(flash.rom()[..a.len()] == a);
        }
    }

    #[test]
    fn rejects_what_cannot_run_without_touching_flash() {
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        disk.add("big.gb", &rom(0x5_0000, 0));
        disk.add("bad.gb", &[1; 0x8000]);
        disk.add("tiny.gb", b"x");
        let mut flash = RamFlash::new(4);
        for (path, error) in [
            ("big.gb", LoadError::TooLarge),
            ("bad.gb", LoadError::NotRom),
            ("tiny.gb", LoadError::NotRom),
            ("none.gb", LoadError::Card(CardError::NotFound)),
        ] {
            assert_eq!(load_path(&mut disk, &mut flash, path), Err(error));
        }
        assert_eq!(flash.erases, 0);
    }
}
