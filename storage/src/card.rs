//! FAT でフォーマットした SD カード上の、ROM とセーブのファイル。

use core::fmt::Write as _;
use core::ops::Range;

use gb_core::cartridge::{ClockKind, ClockState, Huc3State, RtcState};
use heapless::String;
use lamfat::{FileSystem, FsOptions, LossyOemCpConverter, NullTimeProvider, Read, Seek, SeekFrom, Write};

use crate::block::{BLOCK_SIZE, Block, BlockDevice, DeviceError, Stream, StreamError};
use crate::browser::Entry;

/// 外部 RAM の最大 128KB と、時計の 1 ブロック。
pub const MAX_SAVE_BLOCKS: usize = 257;
/// MBC3 の時計の長さ。VBA や mGBA と同じ形式。
const MBC3_FOOTER_LEN: usize = 48;
/// 時刻が 32bit だった古い形式の長さ。
const OLD_MBC3_FOOTER_LEN: usize = 44;
/// HuC3 の時計の長さ。mGBA と同じ形式で、時計のメモリを 1 バイトに 2 桁ずつ並べ、時刻を続ける。
const HUC3_FOOTER_LEN: usize = 136;

/// ルートからの、`/` 区切りのパス。ルート自身は空文字列。
pub type Path = String<1024>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardError {
    Device,
    /// FAT のパーティションがない
    NotFat,
    /// exFAT か NTFS でフォーマットされている
    ExFat,
    NotFound,
    PathTooLong,
    Full,
    Corrupt,
}

impl CardError {
    /// 画面に出す説明。フォントにある文字だけを使う。
    pub fn message(self) -> &'static str {
        match self {
            Self::Device => "SD CARD ERROR",
            Self::NotFat => "NO FAT PARTITION",
            Self::ExFat => "FORMAT AS FAT32",
            Self::NotFound => "FILE NOT FOUND",
            Self::PathTooLong => "NAME TOO LONG",
            Self::Full => "SD CARD FULL",
            Self::Corrupt => "FAT IS BROKEN",
        }
    }
}

impl From<DeviceError> for CardError {
    fn from(_: DeviceError) -> Self {
        Self::Device
    }
}

impl From<lamfat::Error<StreamError>> for CardError {
    fn from(e: lamfat::Error<StreamError>) -> Self {
        use lamfat::Error;
        match e {
            Error::Io(StreamError::Device) => Self::Device,
            Error::NotFound | Error::InvalidInput => Self::NotFound,
            Error::NotEnoughSpace => Self::Full,
            Error::InvalidFileNameLength | Error::UnsupportedFileNameCharacter => Self::PathTooLong,
            _ => Self::Corrupt,
        }
    }
}

type Fs<'d> = FileSystem<Stream<'d>, NullTimeProvider, LossyOemCpConverter>;
type FatDir<'a, 'd> = lamfat::Dir<'a, Stream<'d>, NullTimeProvider, LossyOemCpConverter>;
type FatFile<'a, 'd> = lamfat::File<'a, Stream<'d>, NullTimeProvider, LossyOemCpConverter>;
type FatEntry<'a, 'd> = lamfat::DirEntry<'a, Stream<'d>, NullTimeProvider, LossyOemCpConverter>;

/// 一覧に出すファイルの種類。
pub struct FileKind {
    pub extensions: &'static [&'static str],
    /// ヘッダの中の、タイトルがある場所
    pub title: Range<u32>,
    /// 1 つもないときに出す文
    pub none_found: &'static str,
}

impl FileKind {
    fn matches(&self, name: &str) -> bool {
        name.rsplit_once('.').is_some_and(|(_, ext)| self.extensions.iter().any(|e| ext.eq_ignore_ascii_case(e)))
    }
}

/// ファイルが前回と同じものかを見分ける値。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub size: u32,
    /// FAT の更新日時を 1 つの数にまとめたもの
    pub modified: u32,
}

/// セーブファイルに残した時計と、そのときの時刻 (Unix 時間)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedClock {
    pub state: ClockState,
    pub unix_time: u64,
}

impl SavedClock {
    /// セーブファイルの末尾に付ける長さ。
    pub fn footer_len(kind: ClockKind) -> usize {
        match kind {
            ClockKind::Mbc3 => MBC3_FOOTER_LEN,
            ClockKind::Huc3 => HUC3_FOOTER_LEN,
        }
    }

    /// 末尾の 1 ブロックに書く内容。[`SavedClock::footer_len`] より後ろは 0。
    pub fn encode(&self) -> Block {
        let mut out = [0; BLOCK_SIZE];
        match &self.state {
            ClockState::Mbc3(state) => {
                let regs = state.regs.iter().chain(&state.latched);
                for (word, &reg) in out.chunks_exact_mut(4).zip(regs) {
                    word[0] = reg;
                }
                out[40..MBC3_FOOTER_LEN].copy_from_slice(&self.unix_time.to_le_bytes());
            }
            ClockState::Huc3(state) => {
                for (byte, pair) in out.iter_mut().zip(state.memory.chunks_exact(2)) {
                    *byte = pair[0] & 0x0F | pair[1] << 4;
                }
                // 秒を入れる場所はないので、最後に分が変わった時刻を残す
                let minute_start = self.unix_time.saturating_sub(state.seconds as u64);
                out[128..HUC3_FOOTER_LEN].copy_from_slice(&minute_start.to_le_bytes());
            }
        }
        out
    }

    /// 時刻が 0 のものは、ファイルを作ったときに埋めただけなので `None` とする。
    fn decode(kind: ClockKind, bytes: &[u8]) -> Option<Self> {
        let (state, unix_time) = match kind {
            ClockKind::Mbc3 => {
                if bytes.len() < OLD_MBC3_FOOTER_LEN {
                    return None;
                }
                let mut time = [0; 8];
                let n = if bytes.len() >= MBC3_FOOTER_LEN { 8 } else { 4 };
                time[..n].copy_from_slice(&bytes[40..40 + n]);
                let state = RtcState {
                    regs: core::array::from_fn(|i| bytes[i * 4]),
                    latched: core::array::from_fn(|i| bytes[20 + i * 4]),
                };
                (ClockState::Mbc3(state), u64::from_le_bytes(time))
            }
            ClockKind::Huc3 => {
                let (packed, time) = bytes.get(..HUC3_FOOTER_LEN)?.split_at(128);
                let memory = core::array::from_fn(|i| packed[i / 2] >> (i % 2 * 4) & 0x0F);
                let time = u64::from_le_bytes(time.try_into().ok()?);
                (ClockState::Huc3(Huc3State { memory, seconds: 0 }), time)
            }
        };
        (unix_time != 0).then_some(Self { state, unix_time })
    }
}

/// セーブファイルの各ブロックが、カードのどこにあるか。
pub struct SaveMap {
    lbas: [u32; MAX_SAVE_BLOCKS],
    len: usize,
}

impl SaveMap {
    pub fn lbas(&self) -> &[u32] {
        &self.lbas[..self.len]
    }

    #[cfg(test)]
    pub fn from_lbas(from: &[u32]) -> Self {
        let mut lbas = [0; MAX_SAVE_BLOCKS];
        lbas[..from.len()].copy_from_slice(from);
        Self { lbas, len: from.len() }
    }
}

pub struct Card<'d> {
    fs: Fs<'d>,
    first_lba: u32,
}

impl<'d> Card<'d> {
    pub fn mount(device: &'d mut dyn BlockDevice) -> Result<Self, CardError> {
        let first_lba = find_partition(device)?;
        let options = FsOptions::new().time_provider(NullTimeProvider::new()).strict(false);
        let fs = FileSystem::new(Stream::new(device, first_lba), options)?;
        Ok(Self { fs, first_lba })
    }

    /// 書きかけの内容を書き出して閉じる。
    pub fn unmount(self) -> Result<(), CardError> {
        Ok(self.fs.unmount()?)
    }

    fn dir(&self, path: &str) -> Result<FatDir<'_, 'd>, CardError> {
        let root = self.fs.root_dir();
        Ok(if path.is_empty() { root } else { root.open_dir(path)? })
    }

    /// `dir` にあるフォルダーと `files` を、フォルダー、名前の順に並べて `out` へ入れ、その数を返す。
    /// 入りきらない分は捨てる。
    pub fn list(&self, dir: &str, files: &FileKind, out: &mut [Entry]) -> Result<usize, CardError> {
        let mut n = 0;
        for (ordinal, entry) in self.dir(dir)?.iter().enumerate() {
            let entry = entry?;
            let Ok(ordinal) = u16::try_from(ordinal) else { break };
            if n == out.len() {
                break;
            }
            let hidden = lamfat::FileAttributes::HIDDEN | lamfat::FileAttributes::SYSTEM;
            if entry.attributes().intersects(hidden) {
                continue;
            }
            let mut name = Path::new();
            // 「.」で始まるものは、親フォルダーか、macOS が作る管理用のファイル
            if push_name(&mut name, &entry).is_err() || name.starts_with('.') {
                continue;
            }
            if entry.is_dir() || files.matches(&name) {
                out[n] = Entry::new(ordinal, entry.is_dir(), &label(&entry, &name, files)?);
                n += 1;
            }
        }
        out[..n].sort_unstable_by(Entry::compare);
        Ok(n)
    }

    /// [`Card::list`] で得た項目のパス。
    pub fn path_of(&self, dir: &str, entry: &Entry) -> Result<Path, CardError> {
        let found = self.dir(dir)?.iter().nth(entry.ordinal() as usize).ok_or(CardError::NotFound)??;
        let mut path = Path::new();
        if !dir.is_empty() {
            write!(path, "{dir}/").map_err(|_| CardError::PathTooLong)?;
        }
        push_name(&mut path, &found)?;
        Ok(path)
    }

    /// `dir` にある `name` の、[`Entry::ordinal`] と同じ番号。
    pub fn ordinal_of(&self, dir: &str, name: &str) -> Result<Option<u16>, CardError> {
        for (ordinal, entry) in self.dir(dir)?.iter().enumerate() {
            let mut found = Path::new();
            if push_name(&mut found, &entry?).is_ok() && found == name {
                return Ok(u16::try_from(ordinal).ok());
            }
        }
        Ok(None)
    }

    pub fn stamp(&self, path: &str) -> Result<Stamp, CardError> {
        let (dir, name) = split(path);
        for entry in self.dir(dir)?.iter() {
            let entry = entry?;
            let mut found = Path::new();
            if entry.is_file() && push_name(&mut found, &entry).is_ok() && found == name {
                let (d, t) = (entry.modified().date, entry.modified().time);
                let date = (d.year.wrapping_sub(1980) as u32) << 9 | (d.month as u32) << 5 | d.day as u32;
                let time = (t.hour as u32) << 11 | (t.min as u32) << 5 | t.sec as u32 / 2;
                return Ok(Stamp { size: entry.len() as u32, modified: date << 16 | time });
            }
        }
        Err(CardError::NotFound)
    }

    /// ファイルを先頭から順に読む。
    pub fn open(&self, path: &str) -> Result<Reader<'_, 'd>, CardError> {
        Ok(Reader(self.fs.root_dir().open_file(path)?))
    }

    /// `rom_path` のセーブを `ram` へ読み、書き戻し先を調べる。
    ///
    /// なければ作り、短ければ `blank` (時計は 0) で埋めて延ばす。ゲーム中に大きさを変えなくて済むようにするため。
    pub fn open_save(
        &self,
        rom_path: &str,
        ram: &mut [u8],
        blank: u8,
        clock_kind: Option<ClockKind>,
    ) -> Result<(SaveMap, Option<SavedClock>), CardError> {
        let path = save_path(rom_path)?;
        let mut file = self.fs.root_dir().create_file(&path)?;
        let size = file.seek(SeekFrom::End(0))? as usize;
        file.seek(SeekFrom::Start(0))?;

        let from_file = size.min(ram.len());
        file.read_exact(&mut ram[..from_file])?;
        ram[from_file..].fill(blank);

        let mut clock = None;
        if let Some(kind) = clock_kind {
            let mut footer = [0; BLOCK_SIZE];
            let n = (size - from_file).min(SavedClock::footer_len(kind));
            file.read_exact(&mut footer[..n])?;
            clock = SavedClock::decode(kind, &footer[..n]);
        }

        let wanted = ram.len() + clock_kind.map_or(0, SavedClock::footer_len);
        file.seek(SeekFrom::Start(size as u64))?;
        for (end, value) in [(ram.len(), blank), (wanted, 0)] {
            let from = file.seek(SeekFrom::Current(0))? as usize;
            let mut missing = end.saturating_sub(from);
            while missing > 0 {
                let n = missing.min(BLOCK_SIZE);
                file.write_all(&[value; BLOCK_SIZE][..n])?;
                missing -= n;
            }
        }
        file.flush()?;

        let mut map = SaveMap { lbas: [0; MAX_SAVE_BLOCKS], len: 0 };
        let blocks = wanted.div_ceil(BLOCK_SIZE);
        for extent in file.extents() {
            let extent = extent?;
            let first = self.first_lba + (extent.offset / BLOCK_SIZE as u64) as u32;
            for i in 0..extent.size.div_ceil(BLOCK_SIZE as u32) {
                if map.len < blocks {
                    *map.lbas.get_mut(map.len).ok_or(CardError::Corrupt)? = first + i;
                    map.len += 1;
                }
            }
        }
        if map.len == blocks { Ok((map, clock)) } else { Err(CardError::Corrupt) }
    }
}

pub struct Reader<'a, 'd>(FatFile<'a, 'd>);

impl Reader<'_, '_> {
    pub fn read_exact(&mut self, buf: &mut [u8]) -> Result<(), CardError> {
        Ok(self.0.read_exact(buf)?)
    }
}

/// 先頭の FAT パーティションが始まるブロック番号。
fn find_partition(device: &mut dyn BlockDevice) -> Result<u32, CardError> {
    let mut block: Block = [0; BLOCK_SIZE];
    device.read_block(0, &mut block)?;
    if block[510..] != [0x55, 0xAA] {
        return Err(CardError::NotFat);
    }
    // パーティションに分けず、カード全体をフォーマットしたもの
    if &block[0x36..0x39] == b"FAT" || &block[0x52..0x55] == b"FAT" {
        return Ok(0);
    }
    if &block[3..8] == b"EXFAT" {
        return Err(CardError::ExFat);
    }
    let mut error = CardError::NotFat;
    for entry in block[446..510].chunks_exact(16) {
        match entry[4] {
            0x01 | 0x04 | 0x06 | 0x0B | 0x0C | 0x0E => {
                return Ok(u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]));
            }
            0x07 => error = CardError::ExFat,
            _ => {}
        }
    }
    Err(error)
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

/// 拡張子を `.sav` に替えたパス。
fn save_path(rom_path: &str) -> Result<Path, CardError> {
    let stem = rom_path.rsplit_once('.').map_or(rom_path, |(stem, _)| stem);
    let mut path = Path::new();
    write!(path, "{stem}.sav").map_err(|_| CardError::PathTooLong)?;
    Ok(path)
}

fn push_name(path: &mut Path, entry: &FatEntry<'_, '_>) -> Result<(), CardError> {
    let mut push = |c| path.push(c).map_err(|_| CardError::PathTooLong);
    match entry.long_file_name_as_ucs2_units() {
        Some(units) => {
            for c in char::decode_utf16(units.iter().copied()) {
                push(c.map_err(|_| CardError::Corrupt)?)?;
            }
        }
        None => {
            for &b in entry.short_file_name_as_bytes() {
                push(if b.is_ascii() { b as char } else { return Err(CardError::Corrupt) })?;
            }
        }
    }
    Ok(())
}

/// 画面に出す名前。フォントには ASCII しかないので、それ以外を含む ROM はヘッダのタイトルで表す。
fn label(
    entry: &FatEntry<'_, '_>,
    name: &str,
    files: &FileKind,
) -> Result<String<{ Entry::MAX_LABEL }>, CardError> {
    let mut label = String::new();
    if name.is_ascii() {
        let stem = if entry.is_dir() { name } else { name.rsplit_once('.').map_or(name, |(stem, _)| stem) };
        for c in stem.chars() {
            if label.push(c).is_err() {
                break;
            }
        }
        return Ok(label);
    }
    let mut title = [0; 16];
    let title = &mut title[..files.title.len()];
    if entry.is_file() && entry.len() >= files.title.end as u64 {
        let mut file = entry.to_file();
        file.seek(SeekFrom::Start(files.title.start as u64))?;
        file.read_exact(title)?;
    }
    let title = title.iter().take_while(|b| (0x20..0x7F).contains(*b));
    for &b in title {
        let _ = label.push(b as char);
    }
    if label.trim().is_empty() {
        label.clear();
        for &b in entry.short_file_name_as_bytes() {
            let _ = label.push(if b.is_ascii_graphic() { b as char } else { '?' });
        }
    }
    Ok(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gb::FILES;
    use crate::test_util::{FatKind, RamDisk, rom_with_title};

    const KINDS: [FatKind; 3] = [FatKind::Fat16, FatKind::Fat32, FatKind::WholeDisk];

    fn list(card: &Card, dir: &str) -> Vec<(bool, std::string::String)> {
        let mut entries = vec![Entry::EMPTY; 64];
        let n = card.list(dir, &FILES, &mut entries).unwrap();
        entries[..n].iter().map(|e| (e.is_dir(), e.label().to_string())).collect()
    }

    #[test]
    fn lists_roms_and_folders_in_order() {
        for kind in KINDS {
            let mut disk = RamDisk::formatted(kind);
            disk.add("zelda.gb", &[0; 0x200]);
            disk.add("Pokemon - Crystal Version (USA).gbc", &[0; 0x200]);
            disk.add("readme.txt", b"x");
            disk.add("zelda.sav", b"x");
            disk.add("._zelda.gb", b"x");
            disk.add("ポケット.gb", &rom_with_title("POCKET MON"));
            disk.add("sub/Game.GB", &[1; 0x200]);
            let card = Card::mount(&mut disk).unwrap();
            let expected = [(true, "sub"), (false, "POCKET MON"), (false, "Pokemon - Crystal Version (USA)"), (false, "zelda")];
            assert_eq!(list(&card, ""), expected.map(|(d, n)| (d, n.to_string())), "{kind:?}");
            assert_eq!(list(&card, "sub"), [(false, "Game".to_string())]);
        }
    }

    #[test]
    fn list_drops_what_does_not_fit() {
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        for i in 0..5 {
            disk.add(&format!("{i}.gb"), b"x");
        }
        let card = Card::mount(&mut disk).unwrap();
        assert_eq!(card.list("", &FILES, &mut [Entry::EMPTY; 3]).unwrap(), 3);
    }

    #[test]
    fn path_and_contents_of_a_listed_entry() {
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        let data: Vec<u8> = (0..70_000u32).map(|i| (i * 7 / 3) as u8).collect();
        disk.add("フォルダ/ゲーム 1.gb", &data);
        let card = Card::mount(&mut disk).unwrap();
        let mut entries = [Entry::EMPTY; 4];
        assert_eq!(card.list("", &FILES, &mut entries).unwrap(), 1);
        let dir = card.path_of("", &entries[0]).unwrap();
        assert_eq!(card.list(&dir, &FILES, &mut entries).unwrap(), 1);
        let path = card.path_of(&dir, &entries[0]).unwrap();
        assert_eq!(path, "フォルダ/ゲーム 1.gb");
        assert_eq!(card.ordinal_of(&dir, "ゲーム 1.gb").unwrap(), Some(entries[0].ordinal()));
        assert_eq!(card.ordinal_of(&dir, "ない.gb").unwrap(), None);
        assert_eq!(card.stamp(&path).unwrap().size, 70_000);
        let mut read = vec![0; data.len()];
        card.open(&path).unwrap().read_exact(&mut read).unwrap();
        assert!(read == data);
        assert_eq!(card.stamp("no.gb"), Err(CardError::NotFound));
    }

    #[test]
    fn creates_save_and_maps_every_block() {
        for kind in KINDS {
            let mut disk = RamDisk::formatted(kind);
            disk.add("dir/Game A.gb", b"x");
            let card = Card::mount(&mut disk).unwrap();
            let mut ram = vec![0xEE; 0x8000];
            let (map, clock) = card.open_save("dir/Game A.gb", &mut ram, 0, Some(ClockKind::Mbc3)).unwrap();
            card.unmount().unwrap();
            assert!(clock.is_none());
            assert!(ram.iter().all(|&b| b == 0));
            assert_eq!(map.lbas().len(), 65);

            // ブロックへ直接書いたものが、ファイルとして読めること
            for (i, &lba) in map.lbas().iter().enumerate() {
                disk.write_block(lba, &[i as u8; BLOCK_SIZE]).unwrap();
            }
            let file = disk.contents("dir/Game A.sav");
            assert_eq!(file.len(), 0x8000 + MBC3_FOOTER_LEN);
            assert!(file.iter().enumerate().all(|(i, &b)| b == (i / BLOCK_SIZE) as u8), "{kind:?}");
        }
    }

    #[test]
    fn reads_saves_from_other_emulators() {
        let saved = SavedClock {
            state: ClockState::Mbc3(RtcState { regs: [1, 2, 3, 4, 1], latched: [5, 6, 7, 8, 0] }),
            unix_time: 1_700_000_000,
        };
        for (footer_len, expected) in [(0, None), (44, Some(saved)), (48, Some(saved))] {
            let mut save = vec![0x5A; 0x2000];
            save.extend_from_slice(&saved.encode()[..footer_len]);
            let mut disk = RamDisk::formatted(FatKind::Fat32);
            disk.add("g.sav", &save);
            let card = Card::mount(&mut disk).unwrap();
            let mut ram = vec![0; 0x2000];
            let (map, clock) = card.open_save("g.gbc", &mut ram, 0, Some(ClockKind::Mbc3)).unwrap();
            assert_eq!((clock, map.lbas().len()), (expected, 17), "footer={footer_len}");
            assert!(ram.iter().all(|&b| b == 0x5A));
            card.unmount().unwrap();
            assert_eq!(disk.contents("g.sav")[..save.len()], save, "既存の内容を変えない");
        }
    }

    /// 桁の並びと時刻の位置が mGBA の `GBMBCHuC3SaveBuffer` と同じで、読み戻しても時刻がずれないこと。
    #[test]
    fn huc3_clock_uses_the_mgba_format() {
        let mut memory = [0; 256];
        (memory[0x10], memory[0x11], memory[0xFF]) = (0x3, 0xA, 0x7);
        let saved = SavedClock { state: ClockState::Huc3(Huc3State { memory, seconds: 20 }), unix_time: 1_700_000_050 };
        let mut footer = [0; HUC3_FOOTER_LEN];
        (footer[0x08], footer[0x7F]) = (0xA3, 0x70);
        footer[128..].copy_from_slice(&1_700_000_030u64.to_le_bytes());
        assert_eq!(saved.encode()[..HUC3_FOOTER_LEN], footer);

        let expected = SavedClock { state: ClockState::Huc3(Huc3State { memory, seconds: 0 }), unix_time: 1_700_000_030 };
        for (footer_len, expected) in [(0, None), (17, None), (HUC3_FOOTER_LEN, Some(expected))] {
            let mut save = vec![0x5A; 0x8000];
            save.extend_from_slice(&footer[..footer_len]);
            let mut disk = RamDisk::formatted(FatKind::Fat32);
            disk.add("g.sav", &save);
            let card = Card::mount(&mut disk).unwrap();
            let mut ram = vec![0; 0x8000];
            let (map, clock) = card.open_save("g.gb", &mut ram, 0, Some(ClockKind::Huc3)).unwrap();
            assert_eq!((clock, map.lbas().len()), (expected, 65), "footer={footer_len}");
            card.unmount().unwrap();
            assert_eq!(disk.contents("g.sav").len(), 0x8000 + HUC3_FOOTER_LEN);
        }
    }

    #[test]
    fn short_save_is_extended_and_long_save_is_kept() {
        for len in [100, 0x2000, 0x9000] {
            let mut disk = RamDisk::formatted(FatKind::Fat16);
            disk.add("g.sav", &vec![7; len]);
            let card = Card::mount(&mut disk).unwrap();
            let mut ram = vec![0xEE; 0x2000];
            let (map, _) = card.open_save("g.gb", &mut ram, 0, None).unwrap();
            card.unmount().unwrap();
            assert_eq!(map.lbas().len(), 16);
            let n = len.min(0x2000);
            assert!(ram[..n].iter().all(|&b| b == 7) && ram[n..].iter().all(|&b| b == 0));
            assert_eq!(disk.contents("g.sav").len(), len.max(0x2000));
        }
    }

    #[test]
    fn reports_unusable_cards() {
        let mount = |disk: &mut RamDisk| Card::mount(disk).err();
        assert_eq!(mount(&mut RamDisk::blank()), Some(CardError::NotFat));
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        disk.set_partition_type(0x07);
        assert_eq!(mount(&mut disk), Some(CardError::ExFat));
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        disk.fail_reads = true;
        assert_eq!(mount(&mut disk), Some(CardError::Device));
    }

    #[test]
    fn full_card_is_reported() {
        let mut disk = RamDisk::formatted(FatKind::Fat16);
        disk.fill();
        let card = Card::mount(&mut disk).unwrap();
        assert_eq!(card.open_save("g.gb", &mut [0; 0x2000], 0, None).err(), Some(CardError::Full));
    }

    #[test]
    fn unmounting_clears_the_in_use_mark() {
        for kind in KINDS {
            let mut disk = RamDisk::formatted(kind);
            let card = Card::mount(&mut disk).unwrap();
            card.open_save("g.gb", &mut [0; 0x2000], 0, None).unwrap();
            card.unmount().unwrap();
            assert!(!disk.is_marked_in_use(), "{kind:?}");
        }
    }
}
