//! メモリ上の SD カードと Flash。

use gb_core::input::{ButtonState, InputSource};
use lamfat::{FatType, FormatVolumeOptions, FsOptions, NullTimeProvider, Write};

use crate::block::{BLOCK_SIZE, Block, BlockDevice, DeviceError, Stream};
use crate::card::Card;
use crate::menu::{CardSlot, TextScreen};
use crate::rom_store::{ERASE_SIZE, PAGE_SIZE, RomFlash};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FatKind {
    Fat16,
    Fat32,
    /// パーティションに分けない FAT32
    WholeDisk,
}

const FIRST_LBA: u32 = 2048;

pub struct RamDisk {
    blocks: Vec<Block>,
    pub fail_reads: bool,
    pub missing: bool,
}

impl BlockDevice for RamDisk {
    fn read_block(&mut self, lba: u32, block: &mut Block) -> Result<(), DeviceError> {
        if self.fail_reads {
            return Err(DeviceError);
        }
        *block = *self.blocks.get(lba as usize).ok_or(DeviceError)?;
        Ok(())
    }
    fn write_block(&mut self, lba: u32, block: &Block) -> Result<(), DeviceError> {
        *self.blocks.get_mut(lba as usize).ok_or(DeviceError)? = *block;
        Ok(())
    }
}

impl RamDisk {
    pub fn blank() -> Self {
        Self { blocks: vec![[0; BLOCK_SIZE]; 80_000], fail_reads: false, missing: false }
    }

    pub fn formatted(kind: FatKind) -> Self {
        let mut disk = Self::blank();
        let first = if kind == FatKind::WholeDisk { 0 } else { FIRST_LBA };
        let sectors = disk.blocks.len() as u32 - first;
        let fat_type = if kind == FatKind::Fat16 { FatType::Fat16 } else { FatType::Fat32 };
        // クラスタを小さくして、セーブが複数のクラスタに分かれるようにする
        let cluster = if kind == FatKind::Fat16 { 2048 } else { 512 };
        let options = FormatVolumeOptions::new()
            .fat_type(fat_type)
            .bytes_per_cluster(cluster)
            .bytes_per_sector(512)
            .total_sectors(sectors);
        let mut stream = Stream::new(&mut disk, first);
        lamfat::format_volume(&mut stream, options).unwrap();
        stream.flush().unwrap();
        drop(stream);
        if first != 0 {
            let mbr = &mut disk.blocks[0];
            mbr[446 + 4] = 0x0C;
            mbr[446 + 8..446 + 12].copy_from_slice(&first.to_le_bytes());
            mbr[510..].copy_from_slice(&[0x55, 0xAA]);
        }
        disk
    }

    /// 使い終わった後に消えているはずの、「使用中」の印。
    pub fn is_marked_in_use(&self) -> bool {
        let first = if self.blocks[0][0x52..0x55] == *b"FAT" { 0 } else { FIRST_LBA };
        let boot = &self.blocks[first as usize];
        let flags = if boot[0x52..0x55] == *b"FAT" { boot[0x41] } else { boot[0x25] };
        flags & 1 != 0
    }

    pub fn set_partition_type(&mut self, kind: u8) {
        self.blocks[0][446 + 4] = kind;
    }

    fn with_root(&mut self, f: impl FnOnce(&lamfat::Dir<Stream, NullTimeProvider, lamfat::LossyOemCpConverter>)) {
        let first = if self.blocks[0][0x52..0x55] == *b"FAT" { 0 } else { FIRST_LBA };
        let options = FsOptions::new().time_provider(NullTimeProvider::new());
        let fs = lamfat::FileSystem::new(Stream::new(self, first), options).unwrap();
        f(&fs.root_dir());
        fs.unmount().unwrap();
    }

    /// ファイルを置く。途中のフォルダーは作る。
    pub fn add(&mut self, path: &str, data: &[u8]) {
        self.with_root(|root| {
            if let Some((dir, _)) = path.rsplit_once('/') {
                root.create_dir(dir).unwrap();
            }
            let mut file = root.create_file(path).unwrap();
            file.truncate().unwrap();
            file.write_all(data).unwrap();
        });
    }

    /// 空きがなくなるまで書く。
    pub fn fill(&mut self) {
        self.with_root(|root| {
            let mut file = root.create_file("fill").unwrap();
            while file.write_all(&[0; 4096]).is_ok() {}
        });
    }

    pub fn contents(&mut self, path: &str) -> Vec<u8> {
        let card = Card::mount(self).unwrap();
        let mut data = vec![0; card.stamp(path).unwrap().size as usize];
        card.open(path).unwrap().read_exact(&mut data).unwrap();
        data
    }
}

/// 消した後でないと正しく書けない Flash。
pub struct RamFlash {
    rom: Vec<u8>,
    record: Vec<u8>,
    pub erases: usize,
    /// この回数だけ ROM のページを書いた後は、書き込みに失敗する
    pub fail_after: Option<usize>,
}

impl RamFlash {
    pub fn new(blocks: usize) -> Self {
        Self { rom: vec![0; blocks * ERASE_SIZE], record: vec![0; 4096], erases: 0, fail_after: None }
    }
}

fn program(to: &mut [u8], page: &[u8; PAGE_SIZE]) {
    for (to, from) in to.iter_mut().zip(page) {
        *to &= from;
    }
}

impl RomFlash for RamFlash {
    fn capacity(&self) -> usize {
        self.rom.len()
    }
    fn rom(&self) -> &[u8] {
        &self.rom
    }
    fn record(&self) -> &[u8] {
        &self.record
    }
    fn erase_rom(&mut self, offset: usize) -> Result<(), DeviceError> {
        assert_eq!(offset % ERASE_SIZE, 0);
        self.erases += 1;
        self.rom[offset..offset + ERASE_SIZE].fill(0xFF);
        Ok(())
    }
    fn program_rom(&mut self, offset: usize, page: &[u8; PAGE_SIZE]) -> Result<(), DeviceError> {
        if let Some(left) = &mut self.fail_after {
            *left = left.checked_sub(1).ok_or(DeviceError)?;
        }
        program(&mut self.rom[offset..offset + PAGE_SIZE], page);
        Ok(())
    }
    fn erase_record(&mut self) -> Result<(), DeviceError> {
        self.record.fill(0xFF);
        Ok(())
    }
    fn program_record(&mut self, offset: usize, page: &[u8; PAGE_SIZE]) -> Result<(), DeviceError> {
        if self.fail_after == Some(0) {
            return Err(DeviceError);
        }
        program(&mut self.record[offset..offset + PAGE_SIZE], page);
        Ok(())
    }
}

/// ヘッダのチェックサムが合った ROM。
pub fn rom_with_title(title: &str) -> Vec<u8> {
    let mut rom = vec![0; 0x200];
    rom[0x134..0x134 + title.len()].copy_from_slice(title.as_bytes());
    rom[0x14D] = rom[0x134..=0x14C].iter().fold(0u8, |x, &b| x.wrapping_sub(b).wrapping_sub(1));
    rom
}

pub struct Screen {
    rows: Vec<(String, bool)>,
    columns: usize,
    /// これまでに選択中だった項目
    pub history: Vec<String>,
    /// これまでに出たエラーと進み具合（一覧の 2 行目も混ざる）
    pub messages: Vec<String>,
}

impl Screen {
    pub fn new(columns: usize, rows: usize) -> Self {
        Self { rows: vec![Default::default(); rows], columns, history: Vec::new(), messages: Vec::new() }
    }
}

impl TextScreen for Screen {
    fn size(&self) -> (usize, usize) {
        (self.columns, self.rows.len())
    }

    fn text_line(&mut self, row: usize, text: &str, inverted: bool) {
        self.rows[row] = (text.to_string(), inverted);
        if inverted {
            self.history.push(text.to_string());
        } else if row == 2 {
            self.messages.push(text.to_string());
        }
    }
}

/// 1 文字を 1 回の操作とみなし、押しては離す。
pub struct Script(Vec<ButtonState>);

impl Script {
    pub fn new(keys: &str) -> Self {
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
