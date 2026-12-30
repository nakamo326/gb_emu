//! セーブメモリの種類の判定と EEPROM の通信。Flash は `suite.rs` の検証 ROM が確かめる。
#![cfg(feature = "alloc")]

use gba_core::gba::Gba;
use gba_core::save::SaveKind;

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
