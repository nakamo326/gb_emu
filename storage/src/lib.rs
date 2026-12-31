//! SD カードの FAT から GBA の ROM とセーブを読み書きする。
//!
//! カードの電気的な制御は [`BlockDevice`] として受け取るので、ホストでもテストできる。
//!
//! - ROM はルートディレクトリの `.gba` ファイル。
//! - セーブは、ROM と同じ名前の `.sav` があればそれを使う。なければ ROM の CRC32 を名前にして作る。
//!   FAT のライブラリが長い名前のファイルを作れず、短い名前 (`POKEMO~1`) は、カードに書き込む順番で
//!   別のゲームを指すことがあるため。
//! - カードは MBR 付きの FAT16 / FAT32 に限る。exFAT (SDXC の出荷時の形式) は読めない。
#![no_std]

#[cfg(test)]
extern crate std;

pub use embedded_sdmmc::{Block, BlockCount, BlockDevice, BlockIdx, Error};
use embedded_sdmmc::{
    DirEntry, LfnBuffer, Mode, RawDirectory, RawFile, ShortFileName, TimeSource, Timestamp, VolumeIdx, VolumeManager,
};

use core::fmt::Write;
use core::ops::ControlFlow;

/// 長い名前の最大 (255 文字 × UTF-8 の 3 バイト)
const LFN_BYTES: usize = 765;
/// 一覧に出す ROM の数の上限
pub const MAX_ROMS: usize = 100;
/// 一覧に出す名前の長さの上限
pub const LABEL_LEN: usize = 37;

/// ファイルの日付は使わないので、決まった値を書く
pub struct NoClock;

impl TimeSource for NoClock {
    fn get_timestamp(&self) -> Timestamp {
        Timestamp { year_since_1970: 56, zero_indexed_month: 0, zero_indexed_day: 0, hours: 0, minutes: 0, seconds: 0 }
    }
}

/// 長さに上限のある文字列。あふれた分は捨てる
#[derive(Clone, Copy)]
struct Text<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Text<N> {
    const EMPTY: Self = Self { bytes: [0; N], len: 0 };

    fn as_str(&self) -> &str {
        str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> Write for Text<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for c in s.chars() {
            let mut utf8 = [0; 4];
            let c = c.encode_utf8(&mut utf8).as_bytes();
            let Some(dst) = self.bytes.get_mut(self.len..self.len + c.len()) else {
                return Err(core::fmt::Error);
            };
            dst.copy_from_slice(c);
            self.len += c.len();
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct RomEntry {
    name: ShortFileName,
    label: Text<LABEL_LEN>,
    pub size: u32,
}

impl RomEntry {
    /// 画面に出す名前。ASCII だけで、拡張子は付かない
    pub fn label(&self) -> &str {
        self.label.as_str()
    }
}

/// ROM の一覧。名前順に並ぶ
pub struct RomList {
    roms: [Option<RomEntry>; MAX_ROMS],
    len: usize,
}

impl RomList {
    pub const fn new() -> Self {
        Self { roms: [None; MAX_ROMS], len: 0 }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, i: usize) -> Option<&RomEntry> {
        self.roms[..self.len].get(i)?.as_ref()
    }

    fn insert(&mut self, rom: RomEntry) {
        if self.len == MAX_ROMS {
            return;
        }
        let order = |a: &RomEntry, b: &RomEntry| {
            let lower = |rom: &RomEntry| rom.label.bytes.map(|c| c.to_ascii_lowercase());
            lower(a).cmp(&lower(b))
        };
        let at = self.roms[..self.len].partition_point(|r| r.as_ref().is_some_and(|r| order(r, &rom).is_lt()));
        self.roms.copy_within(at..self.len, at + 1);
        self.roms[at] = Some(rom);
        self.len += 1;
    }
}

impl Default for RomList {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Card<D: BlockDevice> {
    volumes: VolumeManager<D, NoClock, 1, 1, 1>,
    root: RawDirectory,
}

/// 開いたままにするセーブファイル。長さは変わらないので、書くたびにカードの内容が確定する
pub struct SaveFile(RawFile);

impl<D: BlockDevice> Card<D> {
    pub fn open(device: D) -> Result<Self, Error<D::Error>> {
        let volumes = VolumeManager::new_with_limits(device, NoClock, 0);
        let volume = volumes.open_raw_volume(VolumeIdx(0))?;
        let root = volumes.open_root_dir(volume)?;
        Ok(Self { volumes, root })
    }

    /// ルートのファイルを `func` に渡す。名前は、長い名前があればそれ、なければ短い名前。
    fn each_file(&self, mut func: impl FnMut(&DirEntry, &str)) -> Result<(), Error<D::Error>> {
        let mut storage = [0; LFN_BYTES];
        let mut lfn = LfnBuffer::new(&mut storage);
        self.volumes.iterate_dir_lfn(self.root, &mut lfn, |entry, long| {
            if !entry.attributes.is_directory() && !entry.attributes.is_volume() {
                let short = short_name(entry);
                func(entry, long.filter(|name| !name.is_empty()).unwrap_or(short.as_str()));
            }
            ControlFlow::Continue(())
        })
    }

    pub fn list_roms(&self, list: &mut RomList) -> Result<(), Error<D::Error>> {
        list.len = 0;
        self.each_file(|entry, name| {
            // macOS は、ファイルごとに "._" で始まる付属ファイルを作る
            let Some(stem) = strip_extension(name, ".gba").filter(|stem| !stem.starts_with("._")) else {
                return;
            };
            let mut label = Text::EMPTY;
            if stem.is_ascii() {
                let _ = label.write_str(stem);
            } else {
                // フォントにない文字を含む名前は、短い名前で見せる
                let short = short_name(entry);
                let _ = label.write_str(strip_extension(short.as_str(), ".gba").unwrap_or(short.as_str()));
            }
            list.insert(RomEntry { name: entry.name, label, size: entry.size });
        })
    }

    /// ROM を `dst` に読む。長さを返す。`progress` には読んだバイト数を渡す。
    pub fn load_rom(
        &self,
        rom: &RomEntry,
        dst: &mut [u8],
        mut progress: impl FnMut(usize),
    ) -> Result<usize, Error<D::Error>> {
        let file = self.volumes.open_file_in_dir(self.root, rom.name, Mode::ReadOnly)?;
        let mut len = 0;
        let result = loop {
            let end = (len + 0x1_0000).min(dst.len());
            match self.volumes.read(file, &mut dst[len..end]) {
                Ok(0) => break Ok(len),
                Ok(n) => len += n,
                Err(e) => break Err(e),
            }
            progress(len);
        };
        self.volumes.close_file(file)?;
        result
    }

    /// `rom` のセーブファイルを開いて `save` に読む。なければ `save` の中身で作る。
    /// `entry` は、カードから読んだ ROM のとき。
    pub fn open_save(
        &self,
        entry: Option<&RomEntry>,
        rom: &[u8],
        save: &mut [u8],
    ) -> Result<SaveFile, Error<D::Error>> {
        let named = match entry {
            Some(entry) => self.find_named_save(entry)?,
            None => None,
        };
        let file = match named {
            Some(name) => self.volumes.open_file_in_dir(self.root, name, Mode::ReadWriteAppend)?,
            None => {
                let mut name = Text::<12>::EMPTY;
                let _ = write!(name, "{:08X}.SAV", crc32(rom));
                self.volumes.open_file_in_dir(self.root, name.as_str(), Mode::ReadWriteCreateOrAppend)?
            }
        };
        let len = (self.volumes.file_length(file)? as usize).min(save.len());
        self.volumes.file_seek_from_start(file, 0)?;
        let mut read = 0;
        while read < len {
            match self.volumes.read(file, &mut save[read..len])? {
                0 => break,
                n => read += n,
            }
        }
        // 途中の番地に書けるように、先に全体の長さを確保しておく
        if len < save.len() {
            self.volumes.write(file, &save[len..])?;
            self.volumes.flush_file(file)?;
        }
        Ok(SaveFile(file))
    }

    /// セーブの `offset` バイト目からを書き換える。
    pub fn write_save(&self, file: &SaveFile, offset: usize, data: &[u8]) -> Result<(), Error<D::Error>> {
        self.volumes.file_seek_from_start(file.0, offset as u32)?;
        self.volumes.write(file.0, data)
    }

    /// ROM と同じ名前の `.sav` を探す。
    fn find_named_save(&self, rom: &RomEntry) -> Result<Option<ShortFileName>, Error<D::Error>> {
        let mut stem = Text::<LFN_BYTES>::EMPTY;
        self.each_file(|entry, name| {
            if entry.name == rom.name {
                stem = Text::EMPTY;
                let _ = stem.write_str(strip_extension(name, ".gba").unwrap_or(name));
            }
        })?;
        let mut found = None;
        self.each_file(|entry, name| {
            if strip_extension(name, ".sav").is_some_and(|s| s.eq_ignore_ascii_case(stem.as_str())) {
                found = Some(entry.name);
            }
        })?;
        Ok(found)
    }
}

fn short_name(entry: &DirEntry) -> Text<12> {
    let mut name = Text::EMPTY;
    let _ = write!(name, "{}", entry.name);
    name
}

fn strip_extension<'a>(name: &'a str, extension: &str) -> Option<&'a str> {
    let at = name.len().checked_sub(extension.len())?;
    let (stem, ext) = name.split_at_checked(at)?;
    ext.eq_ignore_ascii_case(extension).then_some(stem)
}

/// zip や PNG と同じ CRC-32。32MB まで読むので、1 バイトずつ表を引く
fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut crc = i as u32;
            let mut bit = 0;
            while bit < 8 {
                crc = crc >> 1 ^ if crc & 1 != 0 { 0xEDB8_8320 } else { 0 };
                bit += 1;
            }
            table[i] = crc;
            i += 1;
        }
        table
    };
    !data.iter().fold(!0, |crc, &b| crc >> 8 ^ TABLE[(crc as u8 ^ b) as usize])
}

#[cfg(test)]
mod tests;
