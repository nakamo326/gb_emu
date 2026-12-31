//! メモリ上の FAT16 のカードで確かめる。

use super::*;
use core::cell::RefCell;
use core::convert::Infallible;
use std::rc::Rc;
use std::vec::Vec;
use std::{format, vec};

const PARTITION: usize = 64;
const FAT_BLOCKS: usize = 32;
const ROOT_BLOCKS: usize = 32;
const ROOT: usize = PARTITION + 1 + FAT_BLOCKS;
const DATA: usize = ROOT + ROOT_BLOCKS;
/// FAT16 とみなされる最小に近いクラスタ数。1 クラスタは 1 ブロック
const CLUSTERS: usize = 6000;

#[derive(Clone)]
struct Disk(Rc<RefCell<Vec<Block>>>);

impl BlockDevice for Disk {
    type Error = Infallible;
    fn read(&self, blocks: &mut [Block], start: BlockIdx) -> Result<(), Infallible> {
        blocks.clone_from_slice(&self.0.borrow()[start.0 as usize..][..blocks.len()]);
        Ok(())
    }
    fn write(&self, blocks: &[Block], start: BlockIdx) -> Result<(), Infallible> {
        self.0.borrow_mut()[start.0 as usize..][..blocks.len()].clone_from_slice(blocks);
        Ok(())
    }
    fn num_blocks(&self) -> Result<BlockCount, Infallible> {
        Ok(BlockCount(self.0.borrow().len() as u32))
    }
}

/// `(短い名前 11 文字, 長い名前, 中身)` のファイルを持つカードを作る。
fn disk(files: &[(&[u8; 11], &str, Vec<u8>)]) -> Disk {
    let mut raw = vec![0u8; (DATA + CLUSTERS) * 512];
    let blocks = (1 + FAT_BLOCKS + ROOT_BLOCKS + CLUSTERS) as u32;

    raw[446 + 4] = 0x06;
    raw[446 + 8..446 + 12].copy_from_slice(&(PARTITION as u32).to_le_bytes());
    raw[446 + 12..446 + 16].copy_from_slice(&blocks.to_le_bytes());
    raw[510..512].copy_from_slice(&[0x55, 0xAA]);

    let boot = &mut raw[PARTITION * 512..][..512];
    boot[11..13].copy_from_slice(&512u16.to_le_bytes());
    boot[13] = 1; // クラスタあたりのブロック
    boot[14..16].copy_from_slice(&1u16.to_le_bytes());
    boot[16] = 1; // FAT の数
    boot[17..19].copy_from_slice(&(ROOT_BLOCKS as u16 * 16).to_le_bytes());
    boot[19..21].copy_from_slice(&(blocks as u16).to_le_bytes());
    boot[22..24].copy_from_slice(&(FAT_BLOCKS as u16).to_le_bytes());
    boot[510..512].copy_from_slice(&[0x55, 0xAA]);

    let fat = (PARTITION + 1) * 512;
    raw[fat..fat + 4].copy_from_slice(&[0xF8, 0xFF, 0xFF, 0xFF]);
    let mut dir = ROOT * 512;
    let mut cluster = 2;
    for (short, long, data) in files {
        let sum = short.iter().fold(0u8, |sum, &c| sum.rotate_right(1).wrapping_add(c));
        let mut utf16: Vec<u16> = long.encode_utf16().collect();
        if !utf16.is_empty() && utf16.len() % 13 != 0 {
            utf16.push(0);
        }
        let parts = utf16.len().div_ceil(13);
        utf16.resize(parts * 13, 0xFFFF);
        for (i, part) in utf16.chunks(13).enumerate().rev() {
            let e = &mut raw[dir..dir + 32];
            e[0] = (i + 1) as u8 | if i + 1 == parts { 0x40 } else { 0 };
            e[11] = 0x0F;
            e[13] = sum;
            for (c, at) in part.iter().zip([1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30]) {
                e[at..at + 2].copy_from_slice(&c.to_le_bytes());
            }
            dir += 32;
        }
        let used = data.len().div_ceil(512);
        raw[dir..dir + 11].copy_from_slice(*short);
        raw[dir + 11] = 0x20;
        raw[dir + 26..dir + 28].copy_from_slice(&(if used > 0 { cluster as u16 } else { 0 }).to_le_bytes());
        raw[dir + 28..dir + 32].copy_from_slice(&(data.len() as u32).to_le_bytes());
        dir += 32;
        raw[(DATA + cluster - 2) * 512..][..data.len()].copy_from_slice(data);
        for i in 0..used {
            let next = if i + 1 == used { 0xFFFF } else { (cluster + 1) as u16 };
            raw[fat + cluster * 2..][..2].copy_from_slice(&next.to_le_bytes());
            cluster += 1;
        }
    }
    let blocks = raw.chunks(512).map(|c| Block { contents: c.try_into().unwrap() }).collect();
    Disk(Rc::new(RefCell::new(blocks)))
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 + i / 512 + seed) as u8).collect()
}

fn roms(card: &Card<Disk>) -> RomList {
    let mut list = RomList::new();
    card.list_roms(&mut list).unwrap();
    list
}

fn labels(list: &RomList) -> Vec<&str> {
    (0..list.len()).map(|i| list.get(i).unwrap().label()).collect()
}

#[test]
fn lists_roms_by_name() {
    let card = Card::open(disk(&[
        (b"ZEBRA   GBA", "", vec![1; 100]),
        (b"MYGAME~1GBA", "My Game (Japan) with a long name (Rev 1).gba", vec![2; 100]),
        (b"README  TXT", "", vec![3; 100]),
        (b"_MYGAM~1GBA", "._My Game.gba", vec![4; 100]),
        (b"GEMU~1  GBA", "ゲーム.gba", vec![5; 100]),
        (b"ANOTHE~1GBA", "another.GBA", vec![6; 100]),
    ]))
    .unwrap();
    let list = roms(&card);
    assert_eq!(labels(&list), ["another", "GEMU~1", "My Game (Japan) with a long name (Rev", "ZEBRA"]);
}

#[test]
fn stops_at_list_capacity() {
    let names: Vec<[u8; 11]> =
        (0..MAX_ROMS + 5).map(|i| format!("R{i:07}GBA").into_bytes().try_into().unwrap()).collect();
    let files: Vec<_> = names.iter().map(|name| (name, "", vec![])).collect();
    assert_eq!(roms(&Card::open(disk(&files)).unwrap()).len(), MAX_ROMS);
}

#[test]
fn loads_whole_rom() {
    let data = pattern(200_000, 0);
    let card = Card::open(disk(&[(b"OTHER   BIN", "", pattern(700, 9)), (b"GAME    GBA", "", data.clone())])).unwrap();
    let list = roms(&card);
    let mut buf = vec![0; 300_000];
    let mut last = 0;
    let len = card.load_rom(list.get(0).unwrap(), &mut buf, |n| last = n).unwrap();
    assert_eq!((len, last), (data.len(), data.len()));
    assert!(buf[..len] == data);
}

#[test]
fn save_survives_power_off() {
    let rom = pattern(1000, 1);
    let disk = disk(&[(b"GAME    GBA", "", rom.clone())]);
    let mut want = vec![0xFF; 0x2_0000];
    {
        let card = Card::open(disk.clone()).unwrap();
        let list = roms(&card);
        let file = card.open_save(list.get(0), &rom, &mut want).unwrap();
        for block in [255, 0, 100, 3] {
            let data = pattern(512, block);
            card.write_save(&file, block * 512, &data).unwrap();
            want[block * 512..][..512].copy_from_slice(&data);
        }
        // 閉じずに電源を切る
    }
    let card = Card::open(disk).unwrap();
    let mut save = vec![0xFF; 0x2_0000];
    card.open_save(roms(&card).get(0), &rom, &mut save).unwrap();
    assert!(save == want);

    // 中身の違う ROM は、名前が同じでも別のセーブになる
    let mut other = vec![0xFF; 0x8000];
    let card = Card::open(card.volumes.free().0).unwrap();
    card.open_save(roms(&card).get(0), b"another rom", &mut other).unwrap();
    assert!(other.iter().all(|&b| b == 0xFF));
}

#[test]
fn prefers_save_named_like_rom() {
    let saved = pattern(0x200, 5);
    let disk = disk(&[
        (b"LONGNA~1GBA", "Long Name Game.gba", vec![1; 100]),
        (b"LONGNA~2GBA", "Long Name Game 2.gba", vec![2; 100]),
        (b"LONGNA~1SAV", "Long Name Game 2.sav", pattern(0x200, 6)),
        (b"LONGNA~2SAV", "long name game.SAV", saved.clone()),
    ]);
    let card = Card::open(disk.clone()).unwrap();
    let mut save = vec![0xFF; 0x2000];
    let file = card.open_save(roms(&card).get(0), &[1; 100], &mut save).unwrap();
    // ほかのエミュレータが作った短いファイルは、足りない分を足す
    assert!(save[..0x200] == saved && save[0x200..].iter().all(|&b| b == 0xFF));
    card.write_save(&file, 0x1E00, &[7; 512]).unwrap();

    let card = Card::open(disk).unwrap();
    card.open_save(roms(&card).get(0), &[1; 100], &mut save).unwrap();
    assert!(save[..0x200] == saved && save[0x1E00..] == [7; 512]);
}

#[test]
fn crc_matches_standard_check_value() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}
