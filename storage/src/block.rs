//! 512 バイト単位のデバイスを、FAT ライブラリが求めるバイト列として見せる。

use lamfat::{IoBase, IoError, Read, Seek, SeekFrom, Write};

pub const BLOCK_SIZE: usize = 512;
pub type Block = [u8; BLOCK_SIZE];

/// デバイスの読み書きに失敗した。原因はドライバが記録する。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceError;

pub trait BlockDevice {
    fn read_block(&mut self, lba: u32, block: &mut Block) -> Result<(), DeviceError>;
    fn write_block(&mut self, lba: u32, block: &Block) -> Result<(), DeviceError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamError {
    Device,
    UnexpectedEof,
    WriteZero,
    BadSeek,
}

impl From<DeviceError> for StreamError {
    fn from(_: DeviceError) -> Self {
        Self::Device
    }
}

impl IoError for StreamError {
    fn is_interrupted(&self) -> bool {
        false
    }
    fn new_unexpected_eof_error() -> Self {
        Self::UnexpectedEof
    }
    fn new_write_zero_error() -> Self {
        Self::WriteZero
    }
}

/// パーティションの先頭を 0 とするバイト列。
///
/// デバイスを型引数にしないのは、FAT ライブラリをこのクレートの中で実体化させ、Teensy でサイズ優先に
/// コンパイルするため。
///
/// 1 ブロックだけキャッシュし、別のブロックへ移るときに書き戻す。
pub struct Stream<'d> {
    device: &'d mut dyn BlockDevice,
    first_lba: u32,
    position: u64,
    cached: Option<u32>,
    dirty: bool,
    cache: Block,
}

impl<'d> Stream<'d> {
    pub fn new(device: &'d mut dyn BlockDevice, first_lba: u32) -> Self {
        Self { device, first_lba, position: 0, cached: None, dirty: false, cache: [0; BLOCK_SIZE] }
    }

    fn lba(&self) -> Result<u32, StreamError> {
        u32::try_from(self.position / BLOCK_SIZE as u64)
            .ok()
            .and_then(|block| self.first_lba.checked_add(block))
            .ok_or(StreamError::BadSeek)
    }

    fn write_back(&mut self) -> Result<(), StreamError> {
        if let Some(lba) = self.cached
            && self.dirty
        {
            self.device.write_block(lba, &self.cache)?;
            self.dirty = false;
        }
        Ok(())
    }

    /// `lba` をキャッシュに載せる。`load` が false なら、直後に全体を上書きするので読まない。
    fn select(&mut self, lba: u32, load: bool) -> Result<(), StreamError> {
        if self.cached == Some(lba) {
            return Ok(());
        }
        self.write_back()?;
        self.cached = None;
        if load {
            self.device.read_block(lba, &mut self.cache)?;
        }
        self.cached = Some(lba);
        Ok(())
    }
}

impl IoBase for Stream<'_> {
    type Error = StreamError;
}

impl Read for Stream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, StreamError> {
        if buf.is_empty() {
            return Ok(0);
        }
        let (lba, start) = (self.lba()?, self.position as usize % BLOCK_SIZE);
        let n = buf.len().min(BLOCK_SIZE - start);
        self.select(lba, true)?;
        buf[..n].copy_from_slice(&self.cache[start..start + n]);
        self.position += n as u64;
        Ok(n)
    }
}

impl Write for Stream<'_> {
    fn write(&mut self, buf: &[u8]) -> Result<usize, StreamError> {
        if buf.is_empty() {
            return Ok(0);
        }
        let (lba, start) = (self.lba()?, self.position as usize % BLOCK_SIZE);
        let n = buf.len().min(BLOCK_SIZE - start);
        self.select(lba, n < BLOCK_SIZE)?;
        self.cache[start..start + n].copy_from_slice(&buf[..n]);
        self.dirty = true;
        self.position += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> Result<(), StreamError> {
        self.write_back()
    }
}

impl Seek for Stream<'_> {
    fn seek(&mut self, pos: SeekFrom) -> Result<u64, StreamError> {
        self.position = match pos {
            SeekFrom::Start(n) => n,
            SeekFrom::Current(n) => {
                self.position.checked_add_signed(n).ok_or(StreamError::BadSeek)?
            }
            // 末尾の位置は知らない。FAT ライブラリは、フォーマットのときにしか使わない
            SeekFrom::End(_) => return Err(StreamError::BadSeek),
        };
        Ok(self.position)
    }
}
