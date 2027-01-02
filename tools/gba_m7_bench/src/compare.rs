//! Cortex-M7 だけで使うアセンブリの結果が、Rust で書いた実装と一致することを QEMU で確かめる。
//!
//! 使い方: `cd tools/gba_m7_bench && cargo run --release --bin compare`
//!
//! - CPU: 乱数で作った命令列を、アセンブリの解釈器を使う `run_frame_with_sink` と、使わない
//!   `step_with_sink` で実行し、レジスタとメモリが同じになること。
//! - 描画: 乱数で作った画面のハッシュが、PC での描画と同じ値になること。
#![no_std]
#![no_main]

use core::ptr::addr_of_mut;
use cortex_m_rt::entry;
use cortex_m_semihosting::{debug, hprintln};
use panic_semihosting as _;

use gba_core::bus::{EWRAM_SIZE, GbaMemory, IWRAM_SIZE, SAVE_SIZE};
use gba_core::gba::Gba;
use gba_core::ppu::{OAM_SIZE, PALETTE_SIZE, ScanlineSink, VRAM_SIZE, WIDTH};

mod scenes;
use scenes::Rng;

const SEEDS: u64 = 300;
const FRAMES: usize = 2;
const MAX_ROM: usize = 0x1000;

/// 後ろに余白を置き、はみ出した読み書きが隣のメモリと紛れないようにする
#[repr(C, align(4))]
struct Guarded<const N: usize> {
    data: [u8; N],
    guard: [u8; 64],
}

impl<const N: usize> Guarded<N> {
    const fn new() -> Self {
        Self { data: [0; N], guard: [GUARD; 64] }
    }
}

const GUARD: u8 = 0xA5;

static mut IWRAM: Guarded<IWRAM_SIZE> = Guarded::new();
static mut VRAM: Guarded<VRAM_SIZE> = Guarded::new();
static mut EWRAM: Guarded<EWRAM_SIZE> = Guarded::new();
static mut PALETTE: [u8; PALETTE_SIZE] = [0; PALETTE_SIZE];
static mut OAM: [u8; OAM_SIZE] = [0; OAM_SIZE];
static mut SAVE: [u8; SAVE_SIZE] = [0xFF; SAVE_SIZE];
static mut ROM: [u8; MAX_ROM] = [0; MAX_ROM];

/// 描画を省き、CPU だけを比べる
struct NoScreen;

impl ScanlineSink for NoScreen {
    fn on_scanline(&mut self, _y: usize, _line: &[u16; WIDTH]) {}

    fn skips_rendering(&self) -> bool {
        true
    }
}

struct Code<'a> {
    buf: &'a mut [u8; MAX_ROM],
    len: usize,
}

impl Code<'_> {
    fn arm(&mut self, op: u32) {
        self.buf[self.len..][..4].copy_from_slice(&op.to_le_bytes());
        self.len += 4;
    }

    fn thumb(&mut self, op: u32) {
        self.buf[self.len..][..2].copy_from_slice(&(op as u16).to_le_bytes());
        self.len += 2;
    }
}

/// 命令列を作る。命令の前後関係を崩さないよう、短い組にして並べる
struct Program<'a> {
    rng: &'a mut Rng,
    out: Code<'a>,
}

impl Program<'_> {
    /// 読み書きの相手にする領域の、番地の上位 8 ビット
    fn region(&mut self) -> u32 {
        [2, 3, 3, 3, 6, 8, 9, 5, 7][self.rng.below(9) as usize]
    }

    /// 分岐の先がいつも命令の初めになるよう、組の終わりまで nop で埋める
    fn pad_arm(&mut self, start: usize, words: usize) {
        while self.out.len < start + words * 4 {
            self.out.arm(0xE1A0_0000);
        }
    }

    fn arm_group(&mut self) {
        let cond = if self.rng.one_in(3) { self.rng.below(16) } else { 14 } << 28;
        let bits = self.rng.next();
        // r15 と r13 へは書かない
        let rd = self.rng.below(13) << 12;
        let start = self.out.len;
        match self.rng.below(16) {
            // 番地を作り、ときどき端数を付ける
            0..=2 => {
                let (r, region) = (self.rng.below(13), self.region());
                self.out.arm(0xE3A0_0400 | r << 12 | region);
                let offset = [0, 0x40, 0xFC, 0x3F0, 0xFF][self.rng.below(5) as usize];
                let op = match self.rng.below(3) {
                    0 => 0xE280_0000 | r << 16 | r << 12 | offset & 0xFF,
                    // 領域の終わりの手前
                    1 => 0xE240_0000 | r << 16 | r << 12 | self.rng.below(0x80),
                    _ => 0xE280_0C00 | r << 16 | r << 12 | self.rng.below(0x7F),
                };
                self.out.arm(op);
            }
            // データ処理。比較でないのに S のない 8..=11 は別の命令なので避ける
            3..=8 => {
                let op = bits >> 21 & 15;
                let s = if (8..12).contains(&op) { 1 } else { bits >> 20 & 1 };
                let operand = match self.rng.below(4) {
                    0 | 1 => 1 << 25 | bits & 0xFFF,
                    // 量 0 は、32 や RRX を表す特別な形になる
                    2 => bits & if self.rng.one_in(3) { 0x06F } else { 0xFEF },
                    // 量をレジスタで指定する形
                    _ => bits & 0xF6F | 0x10,
                };
                self.out.arm(cond | op << 21 | s << 20 | bits & 0xF_0000 | rd | operand);
            }
            9 => {
                // 乗算。結果のレジスタは r0-r12 に限る
                let long = self.rng.below(2);
                let (hi, lo) = (self.rng.below(13), self.rng.below(13));
                let kind = if long != 0 { 0x0080_0000 | bits & 0x0070_0000 } else { bits & 0x0030_0000 };
                let hi = if hi == lo { (hi + 1) % 13 } else { hi };
                self.out.arm(cond | kind | hi << 16 | lo << 12 | bits & 0xF00 | 0x90 | self.rng.below(13));
            }
            10 | 11 => {
                // 1 語かバイトの転送。土台は r0-r12
                let base = self.rng.below(13) << 16;
                let offset = if self.rng.one_in(2) { bits & 0x7F } else { 1 << 25 | self.rng.below(8) << 7 | self.rng.below(13) };
                self.out.arm(cond | 0x0400_0000 | bits & 0x01F0_0000 | base | rd | offset);
            }
            12 => {
                // 半語と符号つき
                let base = self.rng.below(13) << 16;
                let kind = 0x90 | (1 + self.rng.below(3)) << 5;
                let offset = if self.rng.one_in(2) { 1 << 22 | bits & 0x30F } else { self.rng.below(13) };
                self.out.arm(cond | bits & 0x01B0_0000 | base | rd | offset | kind);
            }
            13 | 14 => {
                // LDM と STM。r13 と r15 は読み込まず、ユーザーバンクは使わない
                let base = self.rng.below(13) << 16;
                if self.rng.one_in(2) {
                    // 転送の途中で領域の境目を越えさせる
                    let region = self.region();
                    self.out.arm(0xE3A0_0400 | base >> 4 | region);
                    let op = if self.rng.one_in(2) { 0xE240_0000 } else { 0xE280_0000 };
                    self.out.arm(op | base | base >> 4 | self.rng.below(12) * 4);
                }
                let list = bits & if self.rng.one_in(2) { 0x5FFF } else { 0x5FF0 >> self.rng.below(8) };
                self.out.arm(cond | 0x0800_0000 | bits & 0x01B0_0000 | base | list);
            }
            _ => match self.rng.below(5) {
                // 前へ飛ぶ b と bl
                0 | 1 => {
                    self.out.arm(cond | 0x0A00_0000 | self.rng.below(2) << 24 | self.rng.below(2));
                    self.pad_arm(start, 4);
                }
                // add pc, pc, #n
                2 => {
                    self.out.arm(cond | 0x028F_F000 | self.rng.below(2) * 4);
                    self.pad_arm(start, 4);
                }
                // 積んだ番地へ、LDM で分岐する
                3 => {
                    self.out.arm(0xE28F_0004); // add r0, pc, #4
                    self.out.arm(0xE52D_0004); // str r0, [sp, #-4]!
                    self.out.arm(0xE8BD_8000); // ldm sp!, {pc}
                }
                // Thumb へ移って戻る
                _ => {
                    self.out.arm(0xE28F_0001); // add r0, pc, #1
                    self.out.arm(0xE12F_FF10); // bx r0
                    self.out.thumb(0x4678); // mov r0, pc
                    self.out.thumb(0x4700); // bx r0
                    self.out.thumb(0x46C0);
                    self.out.thumb(0x46C0);
                }
            },
        }
    }

    /// r13 を IWRAM の中ほどに戻す
    fn thumb_stack(&mut self) {
        self.out.thumb(0x2003); // mov r0, #3
        self.out.thumb(0x0600); // lsl r0, #24
        self.out.thumb(0x2140); // mov r1, #0x40
        self.out.thumb(0x0209); // lsl r1, #8
        self.out.thumb(0x1840); // add r0, r0, r1
        self.out.thumb(0x4685); // mov sp, r0
    }

    fn thumb_group(&mut self) {
        let bits = self.rng.next();
        match self.rng.below(16) {
            0..=3 => {
                // mov r, #領域; lsl r, #24; add / sub r, #n
                let (r, region) = (self.rng.below(8), self.region());
                self.out.thumb(0x2000 | r << 8 | region);
                self.out.thumb(0x0600 | r << 3 | r);
                self.out.thumb(0x3000 | self.rng.below(2) << 11 | r << 8 | bits & if self.rng.one_in(2) { 0xFC } else { 0xFF });
            }
            // シフト、足し算、即値
            4..=6 => self.out.thumb(bits & 0x3FFF),
            7 => self.out.thumb(0x4000 | bits & 0x3FF),
            // 上のレジスタ。r13 と r15 へは書かない
            8 => match (bits >> 8 & 3, bits & 0x87) {
                (3, _) | (_, 0x85 | 0x87) => self.out.thumb(0x4685 & !5 | bits & 0x40),
                _ => self.out.thumb(0x4400 | bits & 0x3FF),
            },
            9 => self.out.thumb(0x4800 | bits & 0x73F),
            10 => self.out.thumb(0x5000 | bits & 0xFFF),
            11 => self.out.thumb([0x6000, 0x7000, 0x8000][self.rng.below(3) as usize] | bits & 0xFFF),
            // スタック相対と番地の計算
            12 => self.out.thumb([0x9000, 0xA000][self.rng.below(2) as usize] | bits & 0xF3F),
            13 => match self.rng.below(5) {
                0 => self.out.thumb(0xB000 | bits & 0x83),
                1 => self.out.thumb(0xB400 | bits & 0x1FF),
                2 => self.out.thumb(0xBC00 | bits & 0xFF),
                3 => {
                    // 領域の境目の近くで push と pop をしてから、r13 を戻す
                    self.out.thumb(0x2000 | 2 + self.rng.below(2)); // mov r0, #領域
                    self.out.thumb(0x0600); // lsl r0, #24
                    self.out.thumb(0x3000 | self.rng.below(2) << 11 | self.rng.below(10) * 4); // add / sub r0, #n
                    self.out.thumb(0x4685); // mov sp, r0
                    self.out.thumb(0xB400 | self.rng.below(2) << 11 | bits & 0xFF);
                    self.thumb_stack();
                }
                _ => {
                    // 関数から戻る形の pop
                    self.out.thumb(0x4678); // mov r0, pc
                    self.out.thumb(0x3005); // add r0, #5
                    self.out.thumb(0xB401); // push {r0}
                    self.out.thumb(0xBD00); // pop {pc}
                }
            },
            14 => {
                let r = bits >> 8 & 7;
                if self.rng.one_in(2) {
                    // 転送の途中で領域の終わりを越えさせる
                    let region = self.region();
                    self.out.thumb(0x2000 | r << 8 | region);
                    self.out.thumb(0x0600 | r << 3 | r);
                    self.out.thumb(0x3800 | r << 8 | self.rng.below(8) * 4);
                }
                self.out.thumb(0xC000 | bits & 0xFFF);
            }
            _ => {
                match self.rng.below(4) {
                    0 | 1 => self.out.thumb(0xD000 | self.rng.below(14) << 8 | self.rng.below(3)),
                    2 => self.out.thumb(0xE000 | self.rng.below(3)),
                    _ => {
                        self.out.thumb(0xF000);
                        self.out.thumb(0xF800 | self.rng.below(3));
                    }
                }
                (0..4).for_each(|_| self.out.thumb(0x46C0));
            }
        }
    }
}

/// r13 を IWRAM の中ほどに戻してから、`groups` 組の命令を繰り返すプログラム。大きさを返す
fn build(rng: &mut Rng, code: &mut [u8; MAX_ROM]) -> usize {
    let thumb = rng.one_in(2);
    let groups = 8 + rng.below(90);
    let mut p = Program { rng, out: Code { buf: code, len: 0 } };
    if thumb {
        p.out.arm(0xE28F_0001); // add r0, pc, #1
        p.out.arm(0xE12F_FF10); // bx r0
    }
    let top = p.out.len;
    if thumb {
        p.thumb_stack();
    } else {
        p.out.arm(0xE3A0_D403); // mov sp, #0x03000000
        p.out.arm(0xE28D_D901); // add sp, sp, #0x4000
    }
    for _ in 0..groups {
        if thumb { p.thumb_group() } else { p.arm_group() }
    }
    // 大きさちょうどの ROM にして、終わりを越えて取り込まないことも確かめる
    if thumb {
        let back = (top as i32 - p.out.len as i32 - 4) >> 1;
        p.out.thumb(0xE000 | back as u32 & 0x7FF);
        if p.out.len & 2 != 0 {
            p.out.thumb(0);
        }
    } else {
        let back = (top as i32 - p.out.len as i32 - 8) >> 2;
        p.out.arm(0xEA00_0000 | back as u32 & 0xFF_FFFF);
    }
    p.out.len
}

fn fresh_gba(rom: &'static [u8], rng: &mut Rng) -> Gba {
    // SAFETY: 前に作った `Gba` は、次を作る前に捨てている
    let mem = unsafe {
        GbaMemory {
            iwram: &mut (*addr_of_mut!(IWRAM)).data,
            vram: &mut (*addr_of_mut!(VRAM)).data,
            palette: &mut *addr_of_mut!(PALETTE),
            oam: &mut *addr_of_mut!(OAM),
            ewram: &mut (*addr_of_mut!(EWRAM)).data,
            save: &mut *addr_of_mut!(SAVE),
        }
    };
    for ram in [&mut mem.iwram[..], &mut mem.ewram[..], &mut mem.vram[..]] {
        for word in ram.chunks_exact_mut(4) {
            word.copy_from_slice(&rng.next().to_le_bytes());
        }
    }
    mem.palette.fill(0);
    mem.oam.fill(0);
    mem.save.fill(0xFF);
    Gba::new_static(rom, None, mem)
}

/// 比べる状態
#[derive(PartialEq, Eq, Debug)]
struct State {
    regs: [u32; 16],
    cpsr: u32,
    memory: u32,
    timer: u32,
}

fn state(gba: &mut Gba) -> State {
    let bus = &mut gba.bus;
    let mut memory = 0x811C_9DC5u32;
    let areas = [(2, EWRAM_SIZE), (3, IWRAM_SIZE), (5, PALETTE_SIZE), (6, VRAM_SIZE), (7, OAM_SIZE)];
    for (region, size) in areas {
        for offset in (0..size as u32).step_by(4) {
            memory = (memory ^ bus.read32(region << 24 | offset)).wrapping_mul(0x0100_0193);
        }
    }
    State { regs: gba.cpu.regs, cpsr: gba.cpu.cpsr, memory, timer: bus.read32(0x0400_0100) }
}

/// 1 命令ずつの実行と、まとめての実行が一致すれば `true`
fn compare_cpu(seed: u64) -> bool {
    let mut results: [[Option<State>; FRAMES]; 2] = Default::default();
    for (fast, results) in results.iter_mut().enumerate() {
        let mut rng = Rng((seed + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        // SAFETY: 前の `Gba` はもう使わない
        let len = build(&mut rng, unsafe { &mut *addr_of_mut!(ROM) });
        let rom = unsafe { core::slice::from_raw_parts(addr_of_mut!(ROM).cast::<u8>(), len) };
        let mut gba = fresh_gba(rom, &mut rng);
        // まとめて実行する長さが変わるよう、半端な周期でタイマーを回す
        gba.bus.write32(0x0400_0100, 0x0080_0000 | 0xF000 + rng.below(0xFC0));
        if rng.one_in(2) {
            gba.bus.write16(0x0400_0204, rng.next() as u16 & 0x5FFF);
        }
        for r in 0..13 {
            gba.cpu.regs[r] = rng.next();
        }
        // EWRAM か IWRAM の終わりに置いて動かす。自分を書き換えることもある
        if rng.one_in(4) {
            let base = if rng.one_in(2) { 0x0204_0000 } else { 0x0300_8000 } - len as u32;
            for (i, word) in rom.chunks_exact(4).enumerate() {
                gba.bus.write32(base + i as u32 * 4, u32::from_le_bytes(word.try_into().unwrap()));
            }
            gba.cpu.regs[15] = base;
        }
        for result in results {
            if fast == 1 {
                gba.run_frame_with_sink(&mut NoScreen);
            } else {
                while !gba.step_with_sink(&mut NoScreen) {}
            }
            gba.bus.apu.clear_samples();
            *result = Some(state(&mut gba));
        }
    }
    // SAFETY: 上で作った `Gba` はもう使わない
    let guards = unsafe { [(*addr_of_mut!(IWRAM)).guard, (*addr_of_mut!(VRAM)).guard, (*addr_of_mut!(EWRAM)).guard] };
    if guards != [[GUARD; 64]; 3] {
        hprintln!("NG: CPU の seed {} で、RAM の外へ書いた", seed);
        return false;
    }
    let [slow, fast] = &results;
    for (frame, (slow, fast)) in slow.iter().zip(fast).enumerate() {
        if slow != fast {
            hprintln!("NG: CPU の seed {}、{} フレーム目\n  Rust {:x?}\n  asm  {:x?}", seed, frame, slow, fast);
            return false;
        }
    }
    true
}

fn compare_render() -> bool {
    // SAFETY: 前の `Gba` はもう使わない
    let rom = unsafe { &mut *addr_of_mut!(ROM) };
    rom[..4].copy_from_slice(&0xEAFF_FFFEu32.to_le_bytes()); // b .
    let digest = scenes::digest(&mut fresh_gba(&rom[..4], &mut Rng(1)));
    if digest != scenes::DIGEST {
        hprintln!("NG: 描画のハッシュ {:#010x}", digest);
    }
    digest == scenes::DIGEST
}

#[entry]
fn main() -> ! {
    let failed = (0..SEEDS).filter(|&seed| !compare_cpu(seed)).take(3).count();
    hprintln!("CPU: {} 本のプログラムのうち、不一致 {}", SEEDS, failed);
    let render = compare_render();
    debug::exit(if failed == 0 && render { debug::EXIT_SUCCESS } else { debug::EXIT_FAILURE });
    loop {}
}
