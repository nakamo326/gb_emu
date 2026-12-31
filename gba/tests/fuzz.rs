//! 乱数で作ったプログラムを、1 命令ずつとまとめての 2 通りで実行し、状態が一致することを確かめる。
//! メモリや I/O への無茶な読み書きと BIOS 呼び出しで、パニックしないことの確認も兼ねる。
#![cfg(all(feature = "alloc", not(feature = "scanline-only")))]

use gba_core::gba::Gba;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }

    fn one_in(&mut self, n: u32) -> bool {
        self.below(n) == 0
    }
}

/// 読み書きの相手にする番地
fn address(rng: &mut Rng) -> u32 {
    let near = rng.below(0x400);
    match rng.below(12) {
        // 音の状態 (0x60-0x8F) は、まとめて実行すると見える時刻がずれるので触らない
        0 => 0x0400_0000 + rng.below(0x58),
        1 => 0x0400_00B0 + rng.below(0x30),
        2 => 0x0400_0100 + rng.below(0x10),
        3 => 0x0400_0200 + rng.below(0xA),
        4 => 0x0500_0000 + near,
        5 => 0x0600_0000 + rng.below(0x2_0000),
        6 => 0x0700_0000 + near,
        7 => 0x0800_0000 + rng.below(0x3000),
        8 => 0x0E00_0000 + rng.below(0x1_0000),
        9 => 0x0200_0000 + rng.below(0x4_0000),
        // スタックと割り込みハンドラの番地は残す
        _ => 0x0300_0000 + rng.below(0x7000),
    }
}

/// r0-r3 を値、r4-r7 を番地に使う。r8 は繰り返しの回数
fn program(rng: &mut Rng) -> Vec<u32> {
    // 割り込みハンドラ (0x08000000 + HANDLER): IF を消して戻る
    let mut rom = vec![
        0xEA00_0006,
        0xE280_1C02, // add r1, r0, #0x200
        0xE1D1_20B2, // ldrh r2, [r1, #2]
        0xE1C1_20B2, // strh r2, [r1, #2]
        0xE59F_3004, // ldr r3, [pc, #4]
        0xE1C3_20B0, // strh r2, [r3]
        0xE12F_FF1E, // bx lr
        0x0300_7FF8,
    ];
    let start = rom.len();
    let ldr_literal = |rom: &mut Vec<u32>, reg: u32, val: u32| {
        rom.extend([0xE59F_0000 | reg << 12, 0xEA00_0000, val]); // ldr reg, [pc]; b +0; 値
    };
    let len = 20 + rng.below(60);
    for _ in 0..len {
        let (value, addr) = (rng.below(4), 4 + rng.below(4));
        match rng.below(16) {
            0..=2 => {
                let to = address(rng);
                ldr_literal(&mut rom, addr, to);
            }
            3 => {
                // DMA の転送元、語数、制御を続けて書く
                let ch = 0x0400_00B0 + rng.below(4) * 12;
                ldr_literal(&mut rom, 4, ch);
                let [src, dst] = [address(rng), address(rng)];
                ldr_literal(&mut rom, 0, src);
                ldr_literal(&mut rom, 1, dst);
                let timing = if rng.one_in(4) { rng.below(4) << 28 } else { rng.below(3) << 28 };
                let count = if rng.one_in(8) { 1 + rng.below(0x1000) } else { 1 + rng.below(0x40) };
                let cnt = 0x8000_0000 | timing | (rng.next() & 0x47E0_0000) | count;
                ldr_literal(&mut rom, 2, cnt);
                rom.push(0xE884_0007); // stmia r4, {r0-r2}
            }
            4 => {
                let timer = 0x0400_0100 + rng.below(4) * 4;
                ldr_literal(&mut rom, 4, timer);
                let ctrl = 0x0080_0000 | (rng.next() & 0x0047_0000) | 0xC000 | rng.below(0x4000);
                ldr_literal(&mut rom, 0, ctrl);
                rom.push(0xE584_0000);
            }
            5 => {
                let val = rng.next();
                ldr_literal(&mut rom, value, val);
            }
            6 | 7 => {
                // STR/STRB/LDR/LDRB
                let kind = [0, 1 << 22, 1 << 20, 1 << 20 | 1 << 22][rng.below(4) as usize];
                rom.push(0xE580_0000 | kind | addr << 16 | value << 12 | rng.below(16));
            }
            8 | 9 => {
                // STRH/LDRH/LDRSB/LDRSH
                let kind = [0xB0, 1 << 20 | 0xB0, 1 << 20 | 0xD0, 1 << 20 | 0xF0][rng.below(4) as usize];
                rom.push(0xE1C0_0000 | kind | addr << 16 | value << 12 | rng.below(16));
            }
            10 | 11 => {
                // 即値シフト付きの演算
                let op = rng.below(16);
                let s = if (8..12).contains(&op) { 1 } else { rng.below(2) };
                let cond = if rng.one_in(3) { rng.below(15) } else { 14 };
                let shift = rng.below(32) << 7 | rng.below(4) << 5;
                rom.push(cond << 28 | op << 21 | s << 20 | rng.below(4) << 16 | value << 12 | shift | rng.below(4));
            }
            12 => {
                // 短い繰り返し: mov r8, #n; 1: ldr/str; subs r8, #1; bne 1b
                rom.push(0xE3A0_8000 | 1 + rng.below(200));
                rom.push(if rng.one_in(2) { 0xE594_0000 } else { 0xE584_0000 });
                rom.extend([0xE258_8001, 0x1AFF_FFFC]);
            }
            13 => {
                // VCOUNT か、割り込みで変わる変数を待つ: 1: ldrh r0, [r4]; cmp r0, r1; beq/bne 1b
                let at = if rng.one_in(2) { 0x0400_0006 } else { 0x0300_7FF8 };
                ldr_literal(&mut rom, 4, at);
                rom.extend([0xE1D4_10B0, 0xE1D4_00B0, 0xE150_0001, 0x0AFF_FFFC]);
            }
            14 => {
                // メモリを壊しすぎない範囲で BIOS を呼ぶ
                let num = [0x02, 0x04, 0x05, 0x06, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0E, 0x0F, 0x10, 0x11, 0x12,
                    0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1F][rng.below(22) as usize];
                let args = match num {
                    0x04 => [rng.below(2), 1, 0],
                    0x06..=0x0A => [rng.next(), rng.next(), 0],
                    0x0B | 0x0C => [address(rng), address(rng), rng.below(0x100) | rng.below(8) << 24],
                    0x0E | 0x0F => [address(rng), address(rng), rng.below(0x20)],
                    // 伸長する大きさが決まっている、ROM の後半の乱数を渡す
                    _ => [0x0800_1800 + rng.below(0x400) * 4, address(rng), 0x0800_1800],
                };
                for (reg, val) in args.into_iter().enumerate() {
                    ldr_literal(&mut rom, reg as u32, val);
                }
                rom.push(0xEF00_0000 | num << 16);
            }
            _ => {
                // 割り込みを有効にし直す
                ldr_literal(&mut rom, 4, 0x0400_0200);
                let ie = rng.next() & 0x3F7F | 1;
                ldr_literal(&mut rom, 0, ie);
                rom.extend([0xE1C4_00B0, 0xE3A0_1001, 0xE1C4_10B8]); // strh r0,[r4]; mov r1,#1; strh r1,[r4,#8]
            }
        }
    }
    let back = start as i32 - rom.len() as i32 - 2;
    rom.push(0xEA00_0000 | back as u32 & 0xFF_FFFF);
    rom
}

fn assert_same(a: &mut Gba, b: &mut Gba, seed: u64, frame: u32) {
    let at = format!("seed {seed}, {frame} フレーム目");
    assert_eq!(a.cpu.regs, b.cpu.regs, "{at}: レジスタ");
    assert_eq!((a.cpu.cpsr, a.cpu.halted), (b.cpu.cpsr, b.cpu.halted), "{at}");
    assert_eq!((a.bus.ie, a.bus.if_, a.bus.ime), (b.bus.ie, b.bus.if_, b.bus.ime), "{at}: 割り込み");
    assert!(a.framebuffer() == b.framebuffer(), "{at}: 画面");
    assert!(a.bus.ppu.vram == b.bus.ppu.vram, "{at}: VRAM");
    assert!(a.bus.ppu.palette == b.bus.ppu.palette, "{at}: パレット");
    assert!(a.bus.ppu.oam == b.bus.ppu.oam, "{at}: OAM");
    for (base, len) in [(0x0200_0000, 0x4_0000), (0x0300_0000, 0x8000), (0x0400_00B0, 0x60), (0x0E00_0000, 0x1000)] {
        for addr in (base..base + len).step_by(4) {
            assert_eq!(a.bus.read32(addr), b.bus.read32(addr), "{at}: {addr:08X}");
        }
    }
}

fn run_seed(seed: u64) {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut rom: Vec<u8> = program(&mut rng).into_iter().flat_map(u32::to_le_bytes).collect();
    // 残りは乱数。伸長関数に渡したときの大きさ (bit8-31) は 4KB までにする
    while rom.len() < 0x3000 {
        rom.extend((rng.next() & 0x000F_FFFF).to_le_bytes());
    }
    let make = || {
        let mut gba = Gba::new(rom.clone(), None);
        gba.bus.write32(0x0300_7FFC, 0x0800_0004);
        gba.bus.write16(0x0400_0004, 0x0038);
        gba.bus.write16(0x0400_0200, 0x0001);
        gba.bus.write16(0x0400_0208, 1);
        gba
    };
    let (mut fast, mut slow) = (make(), make());
    for frame in 0..3 {
        while !slow.step() {
            // BIOS の領域へ飛んだら打ち切る。HLE の割り込みの戻り先を、分岐せずに踏みうるため
            if (1..0x138).contains(&slow.cpu.regs[15]) {
                return;
            }
        }
        fast.run_frame();
        assert_same(&mut fast, &mut slow, seed, frame);
    }
}

/// `SEED=43 FUZZ=1` のように、最初の番号と個数を環境変数で変えられる
#[test]
fn random_programs_match_single_steps() {
    let var = |name, default: u64| std::env::var(name).map_or(default, |s| s.parse().unwrap());
    let (first, count) = (var("SEED", 1), var("FUZZ", 300));
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()) as u64;
    std::thread::scope(|scope| {
        for t in 0..threads {
            scope.spawn(move || (first + t..first + count).step_by(threads as usize).for_each(run_seed));
        }
    });
}
