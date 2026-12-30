//! 待つだけのループを飛ばしても、1 命令ずつの実行と一致すること。
#![cfg(all(feature = "alloc", not(feature = "scanline-only")))]

use gba_core::gba::Gba;

const IWRAM: u32 = 0x0300_0000;
const IO: u32 = 0x0400_0000;

/// ARM の命令列を ROM の先頭から実行する。割り込みハンドラは IF を消し、IWRAM の先頭に数を足す
fn gba_with(rom: &[u32]) -> Gba {
    let mut gba = Gba::new(rom.iter().flat_map(|w| w.to_le_bytes()).collect(), None);
    let handler = [
        0xE28F_1010, // add r1, pc, #16
        0xE891_000E, // ldmia r1, {r1, r2, r3}
        0xE1C1_20B0, // strh r2, [r1]
        0xE593_0000, // ldr r0, [r3]
        0xE280_0001, // add r0, #1
        0xEA00_0002, // b +2
        IO + 0x202,
        0xFFFF,
        IWRAM,
        0xE583_0000, // str r0, [r3]
        0xE12F_FF1E, // bx lr
    ];
    for (i, w) in handler.into_iter().enumerate() {
        gba.bus.write32(IWRAM + 0x100 + i as u32 * 4, w);
    }
    gba.bus.write32(0x0300_7FFC, IWRAM + 0x100);
    gba.bus.write16(IO + 4, 0x0008); // VBlank
    gba.bus.write16(IO + 0x200, 0x0009);
    gba.bus.write16(IO + 0x208, 1);
    gba
}

/// 2 通りの実行を比べ、1 フレームごとの IWRAM 先頭の値を返す。
fn compare(name: &str, rom: &[u32], timer: u32) -> Vec<u32> {
    let [mut fast, mut slow] = [gba_with(rom), gba_with(rom)];
    for gba in [&mut fast, &mut slow] {
        gba.bus.write32(IO + 0x100, timer);
        // オーバーフローがタイマー 0 の変わり目と重ならない値にする
        gba.bus.write32(IO + 0x104, 0x0080_1234);
    }
    (0..6)
        .map(|frame| {
            fast.run_frame();
            while !slow.step() {}
            assert_eq!(fast.cpu.regs, slow.cpu.regs, "{name}: {frame} フレーム目のレジスタ");
            assert_eq!(fast.cpu.cpsr, slow.cpu.cpsr, "{name}");
            for addr in [IWRAM, IWRAM + 4, IWRAM + 8, IO + 0x100, IO + 0x200] {
                assert_eq!(fast.bus.read32(addr), slow.bus.read32(addr), "{name}: {addr:08X}");
            }
            fast.bus.read32(IWRAM)
        })
        .collect()
}

#[test]
fn skipping_matches_single_steps() {
    // r1 = IWRAM、r2 = IO、r4 = 回数。待ち終わるたびに r4 を増やして IWRAM + 4 に書く
    let arm = |body: &[u32]| {
        let mut rom = vec![0xE3A0_1403, 0xE3A0_2404, 0xE3A0_4000];
        let head = rom.len() as i32;
        rom.extend(body);
        rom.extend([0xE284_4001, 0xE581_4004]);
        let back = head - rom.len() as i32 - 2;
        rom.push(0xEA00_0000 | back as u32 & 0xFF_FFFF);
        rom
    };
    let loops = [
        // 割り込みの数が変わるまで待つ: ldr r5,[r1]; 1: ldr r0,[r1]; cmp r0,r5; beq 1b
        ("変数", arm(&[0xE591_5000, 0xE591_0000, 0xE150_0005, 0x0AFF_FFFC])),
        // VCOUNT が 100 になるまで待ち、101 になるまで待つ
        ("VCOUNT", arm(&[
            0xE1D2_00B6, 0xE350_0064, 0x1AFF_FFFC, // ldrh r0,[r2,#6]; cmp #100; bne
            0xE1D2_00B6, 0xE350_0064, 0x0AFF_FFFC,
        ])),
        // タイマーは読むたびに変わりうる: r3 = IO+0x100; 1: ldrh r0,[r3]; tst r0,#0x40; beq 1b;
        // 抜けた時刻をタイマー 1 から r7 に積む; 2: ...; bne 2b
        ("タイマー", arm(&[
            0xE282_3C01, 0xE1D3_00B0, 0xE310_0040, 0x0AFF_FFFC, 0xE1D3_60B4, 0xE087_7006,
            0xE1D3_00B0, 0xE310_0040, 0x1AFF_FFFC,
        ])),
        // メモリで数えながら待つ。レジスタは毎周同じになるが、飛ばせない:
        // 1: ldr r0,[r1,#8]; add r0,#1; str r0,[r1,#8]; ldr r0,[r1]; tst r0,#1; beq 1b; 2: ldr; tst; bne 2b
        ("書き込み", arm(&[
            0xE591_0008, 0xE280_0001, 0xE581_0008, 0xE591_0000, 0xE310_0001, 0x0AFF_FFF9,
            0xE591_0000, 0xE310_0001, 0x1AFF_FFFC,
        ])),
        // レジスタを数えるループ: mov r0,#0x400; 1: subs r0,#1; bne 1b
        ("回数", arm(&[0xE3A0_0B01, 0xE250_0001, 0x1AFF_FFFD])),
        // 抜けないループ
        ("無限", vec![0xEAFF_FFFE]),
        // Thumb: add r0,pc,#1; bx r0; mov r1,#3; lsl r1,#24; 0: ldr r2,[r1]; 1: ldr r0,[r1]; cmp r0,r2;
        // beq 1b; add r4,#1; str r4,[r1,#4]; b 0b
        ("Thumb", vec![
            0xE28F_0001, 0xE12F_FF10, 0x0609_2103, 0x6808_680A, 0xD0FC_4290, 0x604C_3401, 0x46C0_E7F8,
        ]),
    ];
    for (name, rom) in loops {
        // 止めたまま、1024 サイクルごと、1 サイクルごとに 0xFF00 から割り込みつき、など
        for timer in [0, 0x0083_0000, 0x0080_0000, 0x00C0_F000, 0x00C1_FFF0] {
            let counts = compare(name, &rom, timer);
            assert!(counts[5] >= 5, "{name}: 割り込みが来ない");
        }
    }
}
