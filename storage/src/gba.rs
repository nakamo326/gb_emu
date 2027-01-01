//! GBA の ROM を、CPU から直接読める外付けの PSRAM へ読み込む。

use core::fmt::Write as _;

use crate::card::{Card, CardError, FileKind, Path};
use crate::menu::{Console, Line, Ui};

pub const FILES: FileKind = FileKind { extensions: &["gba"], title: 0xA0..0xAC, none_found: "NO GBA FILES" };

/// 1 度に読む大きさ。読むたびに進み具合を見せる
const CHUNK: usize = 0x10_0000;

pub struct Gba<'a> {
    /// ROM を置くメモリ。付いていなければ `None`
    pub memory: Option<&'a mut [u8]>,
    /// 読み込んだ ROM のパスと大きさ
    pub selected: Option<(Path, usize)>,
}

impl Console for Gba<'_> {
    fn files(&self) -> &'static FileKind {
        &FILES
    }

    fn last(&self) -> Option<Path> {
        None
    }

    fn has_builtin_rom(&self) -> bool {
        true
    }

    fn load(&mut self, ui: &mut Ui, card: &Card, path: &Path) -> bool {
        match self.read(ui, card, path) {
            Ok(len) => {
                self.selected = Some((path.clone(), len));
                true
            }
            Err(reason) => {
                ui.message(reason, "A: BACK");
                ui.wait_key();
                false
            }
        }
    }
}

impl Gba<'_> {
    fn read(&mut self, ui: &mut Ui, card: &Card, path: &Path) -> Result<usize, &'static str> {
        ui.clear("LOADING");
        let size = card.stamp(path).map_err(CardError::message)?.size as usize;
        let rom = self
            .memory
            .as_deref_mut()
            .ok_or("PSRAM NOT FOUND")?
            .get_mut(..size)
            .ok_or("ROM TOO LARGE")?;
        let mut file = card.open(path).map_err(CardError::message)?;
        for (i, chunk) in rom.chunks_mut(CHUNK).enumerate() {
            let mut line = Line::new();
            let _ = write!(line, "{}%", (i * CHUNK) as u64 * 100 / size as u64);
            ui.screen.text_line(2, &line, false);
            ui.screen.show();
            file.read_exact(chunk).map_err(CardError::message)?;
        }
        Ok(size)
    }
}

/// 埋め込み ROM のセーブに使う名前。ファイル名がないので、中身の CRC32 で見分ける。
pub fn builtin_save_name(rom: &[u8]) -> Path {
    let mut name = Path::new();
    let _ = write!(name, "{:08X}.SAV", crc32(rom));
    name
}

/// zip や PNG と同じ CRC-32。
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
mod tests {
    use super::*;
    use crate::browser::Entry;
    use crate::menu::Menu;
    use crate::test_util::{FatKind, RamDisk, Screen, Script};

    fn run(disk: &mut RamDisk, memory: &mut [u8], keys: &str) -> (Option<(Path, usize)>, Screen) {
        let mut screen = Screen::new(40, 16);
        let mut gba = Gba { memory: (!memory.is_empty()).then_some(memory), selected: None };
        let started = Menu {
            ui: Ui {
                screen: &mut screen,
                input: &mut Script::new(keys),
                wait_frame: &mut || {},
                keys: Default::default(),
            },
            entries: &mut vec![Entry::EMPTY; 64],
        }
        .run(disk, &mut gba);
        assert_eq!(started, gba.selected.is_some());
        (gba.selected, screen)
    }

    fn rom(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i / 3) as u8).collect()
    }

    #[test]
    fn a_single_rom_starts_without_asking() {
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        let data = rom(CHUNK + 700);
        disk.add("Advance (Japan).gba", &data);
        disk.add("old.gb", b"x");
        let mut memory = vec![0; 2 * CHUNK];
        let (selected, screen) = run(&mut disk, &mut memory, "");
        assert_eq!(selected, Some((Path::try_from("Advance (Japan).gba").unwrap(), data.len())));
        assert!(memory[..data.len()] == data);
        assert!(screen.messages.iter().any(|s| s == "99%"), "{:?}", screen.messages);
    }

    #[test]
    fn chooses_from_folders_and_rejects_what_does_not_fit() {
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        disk.add("sub/big.gba", &rom(3000));
        disk.add("sub/small.gba", &rom(1000));
        disk.add("z.gba", &rom(10));
        // フォルダー → big → 大きすぎる → 戻る → small
        let (selected, screen) = run(&mut disk, &mut [0; 2000], "aaada");
        assert_eq!(selected.unwrap().0, "sub/small.gba");
        assert!(screen.messages.iter().any(|s| s == "ROM TOO LARGE"));
    }

    #[test]
    fn falls_back_to_the_built_in_rom() {
        // ROM がなければ聞かずに始める
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        assert_eq!(run(&mut disk, &mut [], "").0, None);
        // カードがないときは、挿し直すか選べる
        disk.missing = true;
        let (selected, screen) = run(&mut disk, &mut [], "b");
        assert_eq!(selected, None);
        assert!(screen.messages.iter().any(|s| s == "NO SD CARD"));
        // 一覧からも選べる
        disk.add("a.gba", b"x");
        disk.add("b.gba", b"x");
        assert_eq!(run(&mut disk, &mut [0; 9], "b").0, None);
        // メモリが付いていなければ、ROM を選んでも始められない
        let (selected, screen) = run(&mut disk, &mut [], "aab");
        assert_eq!(selected, None);
        assert!(screen.messages.iter().any(|s| s == "PSRAM NOT FOUND"));
    }

    #[test]
    fn save_keeps_the_unwritten_state_where_the_file_has_nothing() {
        let mut disk = RamDisk::formatted(FatKind::Fat32);
        disk.add("sub/old.sav", &[7; 600]);
        {
            let card = Card::mount(&mut disk).unwrap();
            let mut save = [0xFF; 1024];
            let (map, _) = card.open_save("sub/old.gba", &mut save, 0xFF, false).unwrap();
            assert_eq!(map.lbas().len(), 2);
            assert!(save[..600].iter().all(|&b| b == 7) && save[600..].iter().all(|&b| b == 0xFF));
            card.open_save(&builtin_save_name(b"123456789"), &mut save, 0xFF, false).unwrap();
            card.unmount().unwrap();
        }
        assert_eq!(disk.contents("sub/old.sav")[590..620], [[7; 10].as_slice(), &[0xFF; 20]].concat());
        assert_eq!(disk.contents("CBF43926.sav"), [0xFF; 1024]);
    }
}
