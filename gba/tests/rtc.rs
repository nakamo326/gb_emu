//! カートリッジの時計を、ゲームのライブラリと同じ手順で GPIO から読み書きする。
#![cfg(feature = "alloc")]

use gba_core::gba::Gba;

const DATA: u32 = 0x0800_00C4;
const DIR: u32 = 0x0800_00C6;
const CTRL: u32 = 0x0800_00C8;

fn gba_with(id: &[u8]) -> Gba {
    let mut rom = vec![0; 0x200];
    rom[0x100..0x100 + id.len()].copy_from_slice(id);
    Gba::new(rom, None)
}

fn begin(gba: &mut Gba, command: u8) {
    gba.bus.write16(DATA, 1);
    gba.bus.write16(DATA, 5);
    gba.bus.write16(DIR, 7);
    for i in (0..8).rev() {
        send_bit(gba, command >> i & 1);
    }
}

fn send_bit(gba: &mut Gba, bit: u8) {
    gba.bus.write16(DATA, 4 | (bit as u16) << 1);
    gba.bus.write16(DATA, 5 | (bit as u16) << 1);
}

fn end(gba: &mut Gba) {
    gba.bus.write16(DATA, 1);
    gba.bus.write16(DATA, 1);
}

fn read(gba: &mut Gba, command: u8, len: usize) -> Vec<u8> {
    begin(gba, command);
    gba.bus.write16(DIR, 5);
    let out = (0..len)
        .map(|_| {
            (0..8).fold(0, |byte, i| {
                gba.bus.write16(DATA, 4);
                gba.bus.write16(DATA, 5);
                byte | ((gba.bus.read16(DATA) >> 1 & 1) as u8) << i
            })
        })
        .collect();
    end(gba);
    out
}

fn write(gba: &mut Gba, command: u8, val: u8) {
    begin(gba, command);
    for i in 0..8 {
        send_bit(gba, val >> i & 1);
    }
    end(gba);
}

#[test]
fn reads_host_clock() {
    let mut gba = gba_with(b"SIIRTC_V001");
    gba.bus.write16(CTRL, 1);
    assert_eq!(read(&mut gba, 0x63, 1), [0x40], "24 時間制で、電池は切れていない");

    let rtc = gba.bus.rtc.as_mut().unwrap();
    rtc.set_clock(1_709_214_599); // 2024-02-29 (木) 13:49:59
    let want = [0x24, 0x02, 0x29, 4, 0x93, 0x49, 0x59];
    assert_eq!(read(&mut gba, 0x65, 7), want);
    assert_eq!(read(&mut gba, 0x67, 3), want[4..]);

    write(&mut gba, 0x62, 0); // 12 時間制
    assert_eq!(read(&mut gba, 0x63, 1), [0]);
    assert_eq!(read(&mut gba, 0x67, 1), [0x81]);

    for (secs, date) in [
        (946_684_800, [0x00, 0x01, 0x01, 6]),
        (1_798_675_200, [0x26, 0x12, 0x31, 4]),
        (1_740_787_200, [0x25, 0x03, 0x01, 6]),
    ] {
        gba.bus.rtc.as_mut().unwrap().set_clock(secs);
        assert_eq!(read(&mut gba, 0x65, 4), date);
    }
}

#[test]
fn gpio_is_visible_only_when_enabled() {
    let mut gba = gba_with(b"SIIRTC_V001");
    gba.bus.write16(DIR, 7);
    gba.bus.write16(DATA, 5);
    assert_eq!(gba.bus.read16(DATA), 0);
    gba.bus.write16(CTRL, 1);
    assert_eq!((gba.bus.read16(DATA), gba.bus.read16(DIR), gba.bus.read16(CTRL)), (5, 7, 1));

    // 時計のない ROM では、ROM への書き込みは無視される
    let mut gba = gba_with(b"");
    assert!(gba.bus.rtc.is_none());
    gba.bus.write16(CTRL, 1);
    assert_eq!(gba.bus.read16(CTRL), 0);
}
