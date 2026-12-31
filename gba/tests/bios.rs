//! HLE BIOS の伸長関数とリセット関数。
#![cfg(feature = "alloc")]

use gba_core::gba::Gba;

const EWRAM: u32 = 0x0200_0000;
const IWRAM: u32 = 0x0300_0000;
const VRAM: u32 = 0x0600_0000;
const SRC: u32 = EWRAM + 0x1000;

/// `data` を SRC に置き、r0 = SRC、r1 = dst、r2 = `r2` で SWI を呼ぶ。
fn swi(num: u32, data: &[u8], dst: u32, r2: u32) -> Gba {
    let mut gba = Gba::new(vec![], None);
    for i in 0..0x40 {
        gba.bus.write16(dst & !1 | i * 2, 0xEEEE);
    }
    for (i, &b) in data.iter().enumerate() {
        gba.bus.write8(SRC + i as u32, b);
    }
    gba.bus.write32(IWRAM, 0xEF00_0000 | num << 16);
    gba.cpu.regs[15] = IWRAM;
    gba.cpu.regs[0] = SRC;
    gba.cpu.regs[1] = dst;
    gba.cpu.regs[2] = r2;
    gba.cpu.step(&mut gba.bus);
    gba
}

fn read(gba: &mut Gba, addr: u32, len: u32) -> Vec<u8> {
    (0..len).map(|i| gba.bus.read8(addr + i)).collect()
}

#[test]
fn bit_unpack_1bpp_font_to_4bpp() {
    // 2 バイトの 1bpp を 4bpp へ。0 でない画素だけに 4 を足す。続けて UnPack Info
    let mut data = vec![0b1000_0001, 0b0000_1111, 0, 0];
    data.extend([2, 0, 1, 4]);
    data.extend(4u32.to_le_bytes());
    let mut gba = swi(0x10, &data, VRAM, SRC + 4);
    assert_eq!(gba.bus.read32(VRAM), 0x5000_0005);
    assert_eq!(gba.bus.read32(VRAM + 4), 0x0000_5555);
    assert_eq!(gba.bus.read16(VRAM + 8), 0xEEEE);

    // bit31 が立っていれば 0 の画素にも足す
    data[8 + 3] = 0x80;
    let mut gba = swi(0x10, &data, VRAM, SRC + 4);
    assert_eq!(gba.bus.read32(VRAM), 0x5444_4445);
}

#[test]
fn huffman_8bit_and_4bit() {
    // GBATEK の例 "Huff": f = 0, H = 10, u = 11
    let data = [0x28, 4, 0, 0, 3, 0x80, b'f', 0xC0, b'H', b'u', 0, 0, 0, 0, 0, 0b1011_0000];
    let mut gba = swi(0x13, &data, VRAM, 0);
    assert_eq!(read(&mut gba, VRAM, 5), *b"Huff\xEE");

    // 4bit 単位は下位側から詰める。0 = 0xA, 1 = 0x5
    let data = [0x24, 4, 0, 0, 1, 0xC0, 0xA, 0x5, 0, 0, 0, 0b0101_0011];
    let mut gba = swi(0x13, &data, VRAM, 0);
    assert_eq!(gba.bus.read32(VRAM), 0x55AA_5A5A);
}

#[test]
fn diff_unfilters() {
    let data = [0x81, 5, 0, 0, 10, 1, 1, 0xFF, 2];
    let mut gba = swi(0x16, &data, EWRAM + 1, 0);
    assert_eq!(read(&mut gba, EWRAM, 7), [0xEE, 10, 11, 12, 11, 13, 0xEE]);
    let mut gba = swi(0x17, &data, VRAM, 0);
    assert_eq!(read(&mut gba, VRAM, 6), [10, 11, 12, 11, 13, 0]);

    let data = [0x82, 6, 0, 0, 0x00, 0x10, 0x01, 0x00, 0xFF, 0xFF];
    let mut gba = swi(0x18, &data, VRAM, 0);
    assert_eq!(gba.bus.read32(VRAM), 0x1001_1000);
    assert_eq!(gba.bus.read32(VRAM + 4), 0xEEEE_1000);
}

/// WRAM 用の LZ77 と RL は、奇数の番地と長さでも前後のバイトを壊さない。
#[test]
fn wram_variants_write_exact_bytes() {
    // リテラル 'a' 'b' 'c' の後、3 つ前から 4 バイトをコピー
    let lz = [0x10, 7, 0, 0, 0b0001_0000, b'a', b'b', b'c', 0x10, 0x02];
    let mut gba = swi(0x11, &lz, EWRAM + 1, 0);
    assert_eq!(read(&mut gba, EWRAM, 9), *b"\xEEabcabca\xEE");

    let rl = [0x30, 5, 0, 0, 0x01, b'x', b'y', 0x80, b'z'];
    let mut gba = swi(0x14, &rl, EWRAM + 1, 0);
    assert_eq!(read(&mut gba, EWRAM, 7), *b"\xEExyzzz\xEE");
}

#[test]
fn register_ram_reset_clears_io() {
    let mut gba = Gba::new(vec![], None);
    gba.bus.write16(0x0400_0000, 0x1F40);
    gba.bus.write16(0x0400_0008, 0x1234);
    gba.bus.write16(0x0400_0050, 0x00FF);
    gba.bus.write16(0x0400_0102, 0x0080);
    gba.bus.write16(0x0400_00BA, 0xA000);
    gba.bus.write16(0x0400_0200, 0x0001);
    let call = |gba: &mut Gba, flags| {
        gba.bus.write32(IWRAM + 0x7F00, 0xEF01_0000);
        gba.cpu.regs[15] = IWRAM + 0x7F00;
        gba.cpu.regs[0] = flags;
        gba.cpu.step(&mut gba.bus);
    };
    call(&mut gba, 0);
    assert_eq!(gba.bus.read16(0x0400_0000), 0x0080, "フラグによらず強制ブランク");
    assert_eq!(gba.bus.read16(0x0400_0008), 0x1234);
    call(&mut gba, 0x80);
    for reg in [0x008, 0x050, 0x102, 0x0BA, 0x200] {
        assert_eq!(gba.bus.read16(0x0400_0000 + reg), 0, "{reg:03X}");
    }
}

#[test]
fn midi_key_to_freq_halves_per_octave() {
    let data = [0, 0, 0, 0, 0, 0, 0, 0x40];
    for (key, fine, want) in [(180, 0, 0x4000_0000), (168, 0, 0x2000_0000), (60, 0, 0x10_0000)] {
        assert_eq!(swi(0x1F, &data, key, fine).cpu.regs[0], want);
    }
    // 半音の半分 (128/256) だけ上げる: 2^20 * 2^(0.5/12)
    let got = swi(0x1F, &data, 60, 128).cpu.regs[0];
    assert_eq!(got, (1048576.0 * 2f64.powf(0.5 / 12.0)) as u32);
}

#[test]
fn sound_bias_keeps_resolution_bits() {
    let mut gba = Gba::new(vec![], None);
    gba.bus.write16(0x0400_0088, 0x4000);
    gba.bus.write32(IWRAM, 0xEF19_0000);
    gba.bus.write32(IWRAM + 4, 0xEF19_0000);
    gba.cpu.regs[15] = IWRAM;
    gba.cpu.regs[0] = 1;
    gba.cpu.step(&mut gba.bus);
    assert_eq!(gba.bus.read16(0x0400_0088), 0x4200);
    gba.cpu.regs[0] = 0;
    gba.cpu.step(&mut gba.bus);
    assert_eq!(gba.bus.read16(0x0400_0088), 0x4000);
}
