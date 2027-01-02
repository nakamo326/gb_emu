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
    /// 続いたブロックをまとめて読む。
    fn read_blocks(&mut self, lba: u32, blocks: &mut [Block]) -> Result<(), DeviceError> {
        for (block, lba) in blocks.iter_mut().zip(lba..) {
            self.read_block(lba, block)?;
        }
        Ok(())
    }
}

/// 続きを読んでいるときに、1 度に先まで読むブロック数。
const AHEAD: usize = 16;

/// 先読みしたブロック。FAT ライブラリは少しずつ読むので、続きの番地ならまとめて読んでおく。
struct Ahead {
    blocks: [Block; AHEAD],
    first: u32,
    len: u32,
    /// 次に読まれたら、続きを読んでいるとみなす番地
    next: Option<u32>,
}

impl Ahead {
    fn read(&mut self, device: &mut dyn BlockDevice, lba: u32, to: &mut Block) -> Result<(), DeviceError> {
        let held = lba.wrapping_sub(self.first) < self.len;
        // カードの末尾を超えると失敗するので、そのときは 1 ブロックだけ読む
        if !held && self.next == Some(lba) && device.read_blocks(lba, &mut self.blocks).is_ok() {
            (self.first, self.len) = (lba, AHEAD as u32);
        } else if !held {
            self.len = 0;
            device.read_block(lba, &mut self.blocks[0])?;
            (self.first, self.len) = (lba, 1);
        }
        self.next = lba.checked_add(1);
        *to = self.blocks[(lba - self.first) as usize];
        Ok(())
    }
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
    ahead: Ahead,
}

impl<'d> Stream<'d> {
    pub fn new(device: &'d mut dyn BlockDevice, first_lba: u32) -> Self {
        Self {
            device,
            first_lba,
            position: 0,
            cached: None,
            dirty: false,
            cache: [0; BLOCK_SIZE],
            ahead: Ahead { blocks: [[0; BLOCK_SIZE]; AHEAD], first: 0, len: 0, next: None },
        }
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
            // 先読みした中に、書く前の内容が残らないようにする
            self.ahead.len = 0;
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
            self.ahead.read(self.device, lba, &mut self.cache)?;
        }
        self.cached = Some(lba);
        Ok(())
    }
}

/// FAT ライブラリは、閉じるときの最後の書き込みの後に `flush` を呼ばない。
impl Drop for Stream<'_> {
    fn drop(&mut self) {
        let _ = self.write_back();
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 読み込みの番地と長さを記録するカード。
    struct Log {
        blocks: Vec<Block>,
        reads: Vec<(u32, usize)>,
    }

    impl BlockDevice for Log {
        fn read_block(&mut self, lba: u32, block: &mut Block) -> Result<(), DeviceError> {
            self.reads.push((lba, 1));
            *block = *self.blocks.get(lba as usize).ok_or(DeviceError)?;
            Ok(())
        }
        fn read_blocks(&mut self, lba: u32, blocks: &mut [Block]) -> Result<(), DeviceError> {
            // 失敗しても、途中まで書き換わる
            blocks.fill([0xEE; BLOCK_SIZE]);
            let from = self.blocks.get(lba as usize..lba as usize + blocks.len()).ok_or(DeviceError)?;
            self.reads.push((lba, blocks.len()));
            blocks.copy_from_slice(from);
            Ok(())
        }
        fn write_block(&mut self, lba: u32, block: &Block) -> Result<(), DeviceError> {
            self.blocks[lba as usize] = *block;
            Ok(())
        }
    }

    fn card(len: u8) -> Log {
        Log { blocks: (0..len).map(|i| [i; BLOCK_SIZE]).collect(), reads: Vec::new() }
    }

    fn read(stream: &mut Stream, block: u64) -> u8 {
        stream.seek(SeekFrom::Start(block * BLOCK_SIZE as u64)).unwrap();
        let mut data = [0; BLOCK_SIZE];
        stream.read_exact(&mut data).unwrap();
        assert!(data.iter().all(|&b| b == data[0]));
        data[0]
    }

    #[test]
    fn sequential_reads_are_batched_up_to_the_end_of_the_card() {
        let mut card = card(20);
        let mut stream = Stream::new(&mut card, 0);
        for i in 0..20 {
            assert_eq!(read(&mut stream, i), i as u8);
        }
        drop(stream);
        assert_eq!(card.reads, [(0, 1), (1, 16), (17, 1), (18, 1), (19, 1)]);
    }

    #[test]
    fn scattered_reads_are_not_batched() {
        let mut card = card(40);
        let mut stream = Stream::new(&mut card, 0);
        for i in [0, 9, 3, 30] {
            assert_eq!(read(&mut stream, i), i as u8);
        }
        drop(stream);
        assert!(card.reads.iter().all(|&(_, n)| n == 1));
    }

    #[test]
    fn a_write_is_seen_by_the_following_read() {
        let mut card = card(40);
        let mut stream = Stream::new(&mut card, 0);
        read(&mut stream, 0);
        read(&mut stream, 1);
        stream.seek(SeekFrom::Start(5 * BLOCK_SIZE as u64)).unwrap();
        stream.write_all(&[0xAB; BLOCK_SIZE]).unwrap();
        assert_eq!(read(&mut stream, 6), 6);
        assert_eq!(read(&mut stream, 5), 0xAB);
    }
}
