//! Cortex-M7 (QEMU mps2-an500) 上で `gba-core` の 1 フレームあたり実行命令数を測る。
//!
//! 使い方: `cd tools/gba_m7_bench && cargo run --release`
//!
//! Teensy 4.1 と同じ `thumbv7em-none-eabihf` + `-C target-cpu=cortex-m7` +
//! `--no-default-features --features "rgb565-output,scanline-only"` 構成のコード生成を
//! QEMU `-icount shift=0` で決定論的に計測する。
//! 測れるのは実行命令数（デュアルイシュー・分岐予測ミス・キャッシュ/PSRAM 待ちは含まない）で、
//! Teensy 4.1 @ 600 MHz の 1 フレーム予算 (10,045,624 cycles @ 59.7275 Hz) との比較および
//! 最適化前後の相対比較に使う。命令数がシナリオごとの上限を超えるか、映像・CPU のハッシュが
//! 変わると失敗で終わる。
#![no_std]
#![no_main]

use core::hint::black_box;
use core::ptr::addr_of_mut;
use cortex_m::peripheral::{SYST, syst::SystClkSource};
use cortex_m_rt::{entry, exception};
use cortex_m_semihosting::{debug, hprintln};
use panic_semihosting as _;

use gba_core::bus::{EWRAM_SIZE, GbaMemory, IWRAM_SIZE, SAVE_SIZE};
use gba_core::gba::Gba;
use gba_core::ppu::{OAM_SIZE, PALETTE_SIZE, Ppu, ScanlineSink, VRAM_SIZE, WIDTH};

const IWRAM_ADDR: u32 = 0x0300_0000;
const ROM_CAP: usize = 1024;

// 静的メモリバッファ（Teensy 4.1 実機では DTCM / OCRAM2 に分離配置する領域）
static mut IWRAM: [u8; IWRAM_SIZE] = [0; IWRAM_SIZE];
static mut VRAM: [u8; VRAM_SIZE] = [0; VRAM_SIZE];
static mut PALETTE: [u8; PALETTE_SIZE] = [0; PALETTE_SIZE];
static mut OAM: [u8; OAM_SIZE] = [0; OAM_SIZE];
static mut EWRAM: [u8; EWRAM_SIZE] = [0; EWRAM_SIZE];
static mut SAVE: [u8; SAVE_SIZE] = [0xFF; SAVE_SIZE];
static mut ROM: [u8; ROM_CAP] = [0; ROM_CAP];

static mut SYST_WRAPS: u32 = 0;
const SYST_RELOAD: u32 = 0x00FF_FFFF;
/// SysTick は 25 MHz、`-icount shift=0` では 1 命令 = 1 ns なので 1 tick = 40 命令。
const INSNS_PER_TICK: u64 = 40;
/// Teensy 4.1 @ 600 MHz における 1 GBA フレーム (59.7275 Hz) のサイクル予算。
const TEENSY_CYCLES_PER_FRAME: u64 = 10_045_624;

#[exception]
fn SysTick() {
    unsafe { SYST_WRAPS += 1 };
}

fn ticks() -> u64 {
    let wraps = unsafe { addr_of_mut!(SYST_WRAPS).read_volatile() } as u64;
    wraps * (SYST_RELOAD as u64 + 1) + (SYST_RELOAD - SYST::get_current()) as u64
}

const FNV_OFFSET: u32 = 0x811C_9DC5;
const FNV_PRIME: u32 = 0x0100_0193;

struct HashSink {
    enabled: bool,
    hash: u32,
}

impl ScanlineSink for HashSink {
    #[inline]
    fn on_scanline(&mut self, _y: usize, line: &[u16; WIDTH]) {
        if self.enabled {
            let mut h = self.hash;
            for &px in line.iter() {
                h = (h ^ px as u32).wrapping_mul(FNV_PRIME);
            }
            self.hash = h;
        } else {
            black_box(line.as_ptr());
        }
    }
}

// ---- Thumb エンコーダ（no_std 固定バッファ版） ----

struct RomWriter<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl<'a> RomWriter<'a> {
    fn new(buf: &'a mut [u8]) -> Self {
        buf.fill(0);
        Self { buf, len: 0 }
    }
    fn emit_u16(&mut self, v: u16) {
        let b = v.to_le_bytes();
        self.buf[self.len] = b[0];
        self.buf[self.len + 1] = b[1];
        self.len += 2;
    }
    fn emit_u32(&mut self, v: u32) {
        let b = v.to_le_bytes();
        self.buf[self.len..self.len + 4].copy_from_slice(&b);
        self.len += 4;
    }
}

#[inline]
fn t_lsl_imm(rd: u16, rs: u16, imm5: u16) -> u16 {
    ((imm5 & 31) << 6) | ((rs & 7) << 3) | (rd & 7)
}
#[inline]
fn t_lsr_imm(rd: u16, rs: u16, imm5: u16) -> u16 {
    0x0800 | ((imm5 & 31) << 6) | ((rs & 7) << 3) | (rd & 7)
}
#[inline]
fn t_add_reg(rd: u16, rs: u16, rn: u16) -> u16 {
    0x1800 | ((rn & 7) << 6) | ((rs & 7) << 3) | (rd & 7)
}
#[inline]
fn t_sub_imm3(rd: u16, rs: u16, imm3: u16) -> u16 {
    0x1E00 | ((imm3 & 7) << 6) | ((rs & 7) << 3) | (rd & 7)
}
#[inline]
fn t_mov_imm(rd: u16, imm8: u16) -> u16 {
    0x2000 | ((rd & 7) << 8) | (imm8 & 0xFF)
}
#[inline]
fn t_add_imm8(rd: u16, imm8: u16) -> u16 {
    0x3000 | ((rd & 7) << 8) | (imm8 & 0xFF)
}
#[inline]
fn t_alu(op: u16, rd: u16, rs: u16) -> u16 {
    0x4000 | ((op & 0xF) << 6) | ((rs & 7) << 3) | (rd & 7)
}
#[inline]
fn t_ldr_pc(rd: u16, word_off: u16) -> u16 {
    0x4800 | ((rd & 7) << 8) | (word_off & 0xFF)
}
#[inline]
fn t_str_reg(rd: u16, rb: u16, ro: u16) -> u16 {
    0x5000 | ((ro & 7) << 6) | ((rb & 7) << 3) | (rd & 7)
}
#[inline]
fn t_ldr_reg(rd: u16, rb: u16, ro: u16) -> u16 {
    0x5800 | ((ro & 7) << 6) | ((rb & 7) << 3) | (rd & 7)
}
#[inline]
fn t_strh_imm(rd: u16, rb: u16, half_off: u16) -> u16 {
    0x8000 | ((half_off & 31) << 6) | ((rb & 7) << 3) | (rd & 7)
}
#[inline]
fn t_bcond(cond: u16, cur_pc: usize, target: usize) -> u16 {
    let diff = (target as isize - (cur_pc as isize + 4)) / 2;
    0xD000 | ((cond & 0xF) << 8) | ((diff as i8) as u8 as u16)
}
#[inline]
fn t_b(cur_pc: usize, target: usize) -> u16 {
    let diff = (target as isize - (cur_pc as isize + 4)) / 2;
    0xE000 | ((diff as u16) & 0x07FF)
}
#[inline]
fn t_swi(num: u8) -> u16 {
    0xDF00 | num as u16
}

fn build_thumb_rom(buf: &mut [u8], with_halt: bool) -> usize {
    let mut w = RomWriter::new(buf);
    w.emit_u32(0xE28F_0001); // ADD r0, pc, #1
    w.emit_u32(0xE12F_FF10); // BX r0 (Thumb へ)

    let ldr_iwram = w.len;
    w.emit_u16(0);
    let ldr_io = w.len;
    w.emit_u16(0);
    w.emit_u16(t_mov_imm(6, 1));

    let frame_loop = w.len;
    w.emit_u16(t_mov_imm(3, 250));
    w.emit_u16(t_mov_imm(7, 0));
    let logic_loop = w.len;
    w.emit_u16(t_ldr_reg(0, 4, 7));
    w.emit_u16(t_add_reg(0, 0, 6));
    w.emit_u16(t_lsl_imm(1, 0, 2));
    w.emit_u16(t_lsr_imm(2, 0, 3));
    w.emit_u16(t_alu(0x1, 0, 1));
    w.emit_u16(t_alu(0x1, 0, 2));
    w.emit_u16(t_str_reg(0, 4, 7));
    w.emit_u16(t_add_imm8(7, 4));
    w.emit_u16(t_mov_imm(1, 0x3C));
    w.emit_u16(t_alu(0x0, 7, 1));
    w.emit_u16(t_sub_imm3(3, 3, 1));
    let bne_logic = w.len;
    w.emit_u16(t_bcond(0x1, bne_logic, logic_loop));

    w.emit_u16(t_add_imm8(6, 1));
    w.emit_u16(t_strh_imm(6, 5, 8)); // BG0HOFS
    if with_halt {
        w.emit_u16(t_swi(0x05)); // VBlankIntrWait
    }
    let b_frame = w.len;
    w.emit_u16(t_b(b_frame, frame_loop));

    while w.len & 3 != 0 {
        w.emit_u16(0x46C0);
    }
    let pool_iwram = w.len;
    w.emit_u32(IWRAM_ADDR + 0x200);
    let pool_io = w.len;
    w.emit_u32(0x0400_0000);
    let total_len = w.len;

    let patch_ldr_pc = |buf: &mut [u8], instr_pos: usize, rd: u16, target: usize| {
        let base = (instr_pos + 4) & !2;
        let word_off = ((target - base) / 4) as u16;
        let op = t_ldr_pc(rd, word_off);
        buf[instr_pos..instr_pos + 2].copy_from_slice(&op.to_le_bytes());
    };
    patch_ldr_pc(w.buf, ldr_iwram, 4, pool_iwram);
    patch_ldr_pc(w.buf, ldr_io, 5, pool_io);
    total_len
}

fn install_hle_irq_handler(gba: &mut Gba) {
    let handler = IWRAM_ADDR + 0x100;
    gba.bus.write32(0x0300_7FFC, handler);
    let code: &[u32] = &[
        0xE280_1C02, // ADD r1, r0, #0x200
        0xE1D1_20B2, // LDRH r2, [r1, #2]
        0xE1C1_20B2, // STRH r2, [r1, #2]
        0xE3A0_3403, // MOV r3, #0x03000000
        0xE383_3C7F, // ORR r3, r3, #0x7F00
        0xE383_30F8, // ORR r3, r3, #0xF8
        0xE1D3_C0B0, // LDRH r12, [r3]
        0xE18C_C002, // ORR r12, r12, r2
        0xE1C3_C0B0, // STRH r12, [r3]
        0xE3A0_3403, // MOV r3, #0x03000000
        0xE593_C180, // LDR r12, [r3, #0x180]
        0xE28C_C001, // ADD r12, r12, #1
        0xE583_C180, // STR r12, [r3, #0x180]
        0xE12F_FF1E, // BX lr
    ];
    for (i, &op) in code.iter().enumerate() {
        gba.bus.write32(handler + (i as u32) * 4, op);
    }
}

fn install_arm_iwram_kernel(gba: &mut Gba) {
    let code: &[u32] = &[
        0xE3A0_0403, 0xE280_0C02, 0xE280_1C01, 0xE3A0_2037, 0xE3A0_901D,
        0xE3A0_3010, 0xE1A0_A000, 0xE1A0_B001, 0xE8BA_00F0, 0xE084_4185,
        0xE026_62A7, 0xE022_2994, 0xE085_5002, 0xE027_7006, 0xE312_0001,
        0x1284_400D, 0x0245_5007, 0xE8AB_00F0, 0xE59A_8000, 0xE082_2008,
        0xE58B_2000, 0xE253_3001, 0x1AFF_FFF0, 0xE580_2000, 0xEAFF_FFEB,
    ];
    for (i, &op) in code.iter().enumerate() {
        gba.bus.write32(IWRAM_ADDR + (i as u32) * 4, op);
    }
    for i in 0..80u32 {
        gba.bus.write32(
            IWRAM_ADDR + 0x200 + i * 4,
            0x1020_3040u32.wrapping_add(i.wrapping_mul(0x0103_0507)),
        );
    }
}

fn populate_ppu_tiles(ppu: &mut Ppu) {
    for i in 0..512usize {
        let color = if i == 0 {
            0x1482u16
        } else {
            let r = ((i * 7) & 31) as u16;
            let g = ((i * 13 + 5) & 31) as u16;
            let b = ((i * 19 + 11) & 31) as u16;
            r | (g << 5) | (b << 10)
        };
        ppu.write_palette16(i * 2, color);
    }
    for tile in 1..16usize {
        for y in 0..8usize {
            for xb in 0..4usize {
                let p0 = ((tile + y + xb * 2) % 15 + 1) as u8;
                let p1 = ((tile + y + xb * 2 + 1) % 15 + 1) as u8;
                ppu.vram[tile * 32 + y * 4 + xb] = p0 | (p1 << 4);
            }
        }
    }
    for tile in 1..32usize {
        for y in 0..8usize {
            for x in 0..8usize {
                ppu.vram[0x4000 + tile * 64 + y * 8 + x] =
                    ((tile * 7 + y * 5 + x * 3) % 255 + 1) as u8;
            }
        }
    }
    for bg in 0..4usize {
        let base = (24 + bg) * 0x800;
        for ty in 0..32usize {
            for tx in 0..32usize {
                let idx = ty * 32 + tx;
                let tile = if bg == 0 {
                    if (tx + ty) & 1 == 0 { ((tx + ty) % 15) + 1 } else { 0 }
                } else {
                    ((tx + ty * 3 + bg * 5) % 15) + 1
                };
                let pal = ((tx + bg * 3) & 15) as u16;
                let hflip = if (tx ^ ty) & 2 != 0 { 0x0400 } else { 0 };
                let vflip = if (tx + ty) & 4 != 0 { 0x0800 } else { 0 };
                let entry = (tile as u16) | hflip | vflip | (pal << 12);
                ppu.vram[base + idx * 2] = entry as u8;
                ppu.vram[base + idx * 2 + 1] = (entry >> 8) as u8;
            }
        }
    }
    for bg in 0..2usize {
        let base = (28 + bg) * 0x800;
        for ty in 0..32usize {
            for tx in 0..32usize {
                ppu.vram[base + ty * 32 + tx] =
                    if (tx + ty + bg) % 5 == 0 { 0 } else { ((tx * 3 + ty + bg * 7) % 31 + 1) as u8 };
            }
        }
    }
    for tile in 1..=16usize {
        for y in 0..8usize {
            for xb in 0..4usize {
                let px0 = xb * 2;
                let px1 = xb * 2 + 1;
                let c0 = if (px0 as isize - 3).abs() + (y as isize - 3).abs() <= 4 {
                    ((tile + y + px0) % 15 + 1) as u8
                } else {
                    0
                };
                let c1 = if (px1 as isize - 3).abs() + (y as isize - 3).abs() <= 4 {
                    ((tile + y + px1) % 15 + 1) as u8
                } else {
                    0
                };
                ppu.vram[0x1_0000 + tile * 32 + y * 4 + xb] = c0 | (c1 << 4);
            }
        }
    }
}

fn populate_oam(ppu: &mut Ppu, count: usize, affine_count: usize, semi: bool) {
    for i in 0..128usize {
        ppu.oam[i * 8] = 0;
        ppu.oam[i * 8 + 1] = 0x02;
    }
    let mats: [(i16, i16, i16, i16); 4] = [
        (0x00E0, 0x0060, -0x0060, 0x00E0),
        (0x00C0, 0x0000, 0x0000, 0x00C0),
        (0x0140, -0x0040, 0x0040, 0x0140),
        (0x0100, 0x0030, -0x0030, 0x0100),
    ];
    for (g, &(pa, pb, pc, pd)) in mats.iter().enumerate() {
        for (k, v) in [pa, pb, pc, pd].into_iter().enumerate() {
            let off = g * 32 + k * 8 + 6;
            let raw = v as u16;
            ppu.oam[off] = raw as u8;
            ppu.oam[off + 1] = (raw >> 8) as u8;
        }
    }
    for i in 0..count.min(128) {
        let is_affine = i < affine_count;
        let y = ((i * 11) % 148) as u16;
        let x = ((i * 23) % 224) as u16;
        let mode_bits = if semi && (i & 3 == 0) { 1 << 10 } else { 0 };
        let attr0 = y | if is_affine { 0x0300 } else { 0 } | mode_bits;
        let attr1 = if is_affine {
            x | (((i & 3) as u16) << 9) | (1 << 14)
        } else {
            x | if i & 1 != 0 { 0x1000 } else { 0 } | (1 << 14)
        };
        let attr2 = ((i % 12 + 1) as u16) | (((i & 3) as u16) << 10) | (((i & 15) as u16) << 12);
        let base = i * 8;
        ppu.oam[base] = attr0 as u8;
        ppu.oam[base + 1] = (attr0 >> 8) as u8;
        ppu.oam[base + 2] = attr1 as u8;
        ppu.oam[base + 3] = (attr1 >> 8) as u8;
        ppu.oam[base + 4] = attr2 as u8;
        ppu.oam[base + 5] = (attr2 >> 8) as u8;
    }
}

/// 静的メモリをゼロ初期化して新しい `Gba` インスタンスを返す。
/// `black_box` を通すことで、実機同様ポインタが実行時値として扱われるようにする。
unsafe fn fresh_gba(rom: &'static [u8]) -> Gba {
    unsafe {
        (*addr_of_mut!(IWRAM)).fill(0);
        (*addr_of_mut!(VRAM)).fill(0);
        (*addr_of_mut!(PALETTE)).fill(0);
        (*addr_of_mut!(OAM)).fill(0);
        (*addr_of_mut!(EWRAM)).fill(0);
        (*addr_of_mut!(SAVE)).fill(0xFF);
        let mem = GbaMemory {
            iwram: black_box(&mut *addr_of_mut!(IWRAM)),
            vram: black_box(&mut *addr_of_mut!(VRAM)),
            palette: black_box(&mut *addr_of_mut!(PALETTE)),
            oam: black_box(&mut *addr_of_mut!(OAM)),
            ewram: black_box(&mut *addr_of_mut!(EWRAM)),
            save: black_box(&mut *addr_of_mut!(SAVE)),
        };
        Gba::new_static(black_box(rom), None, mem)
    }
}

const WARMUP_FRAMES: usize = 5;
const MEASURE_FRAMES: usize = 20;
const HASH_FRAMES: usize = 4;

/// `max_insns` は実測に約 3% の余裕を足した値。速くしたときは、元に戻ったことに気づけるよう下げる。
struct Expected {
    max_insns: u64,
    video: u32,
    cpu: u32,
    audio: u32,
}

/// 無音のまま測ったときの音のハッシュ
const SILENCE: u32 = 0xd365_ef0d;

/// 溜まった音を取り出し、`hash` に混ぜる
fn drain_audio(gba: &mut Gba, mut hash: u32) -> u32 {
    for &[l, r] in gba.bus.apu.samples() {
        hash = (hash ^ (l as u16 as u32 | (r as u16 as u32) << 16)).wrapping_mul(FNV_PRIME);
    }
    gba.bus.apu.clear_samples();
    hash
}

/// 期待どおりなら `true`。
fn measure_scenario(name: &str, gba: &mut Gba, expected: Expected) -> bool {
    let mut sink = HashSink { enabled: false, hash: FNV_OFFSET };
    for _ in 0..WARMUP_FRAMES {
        gba.run_frame_with_sink(&mut sink);
        gba.bus.apu.clear_samples();
    }
    let t0 = ticks();
    for _ in 0..MEASURE_FRAMES {
        gba.run_frame_with_sink(&mut sink);
        gba.bus.apu.clear_samples();
    }
    let insns_per_frame = (ticks() - t0) * INSNS_PER_TICK / MEASURE_FRAMES as u64;

    sink.enabled = true;
    let mut audio_hash = FNV_OFFSET;
    for _ in 0..HASH_FRAMES {
        gba.run_frame_with_sink(&mut sink);
        audio_hash = drain_audio(gba, audio_hash);
    }
    let mut cpu_hash = FNV_OFFSET;
    for &r in &gba.cpu.regs {
        cpu_hash = (cpu_hash ^ r).wrapping_mul(FNV_PRIME);
    }
    // IPC=1.0 と仮定したときの Teensy 4.1 @ 600MHz フレーム予算比 (0.1% 単位)
    let budget_permille = insns_per_frame * 1000 / TEENSY_CYCLES_PER_FRAME;
    let est_fps_x10 = (600_000_000u64 * 10) / insns_per_frame.max(1);
    hprintln!(
        "{:<36} | {:>10} insns/f | {:>3}.{}% @600M(IPC=1) | ~{:>3}.{} fps | vid {:08x} cpu {:08x} aud {:08x}",
        name,
        insns_per_frame,
        budget_permille / 10,
        budget_permille % 10,
        est_fps_x10 / 10,
        est_fps_x10 % 10,
        sink.hash,
        cpu_hash,
        audio_hash
    );
    let slow = insns_per_frame > expected.max_insns;
    if slow {
        hprintln!("NG: 命令数が上限 {} を超えた", expected.max_insns);
    }
    let changed = (sink.hash, cpu_hash, audio_hash) != (expected.video, expected.cpu, expected.audio);
    if changed {
        hprintln!("NG: 映像か音か CPU の状態が変わった。意図した変更なら期待値のハッシュを更新する");
    }
    !slow && !changed
}

#[entry]
fn main() -> ! {
    let mut cp = cortex_m::Peripherals::take().unwrap();
    cp.SYST.set_clock_source(SystClkSource::Core);
    cp.SYST.set_reload(SYST_RELOAD);
    cp.SYST.clear_current();
    cp.SYST.enable_counter();
    cp.SYST.enable_interrupt();

    hprintln!(
        "=== gba-core Cortex-M7 (QEMU -icount) Benchmark (Gba={}B, Ppu={}B, Cpu={}B) ===",
        core::mem::size_of::<Gba>(),
        core::mem::size_of::<Ppu>(),
        core::mem::size_of::<gba_core::cpu::Cpu>(),
    );
    hprintln!("1 GBA frame @ Teensy 4.1 600MHz = {} cycles (59.73 Hz)", TEENSY_CYCLES_PER_FRAME);

    let mut ok = true;

    // 1. 典型ゲーム: Thumb ROM + HALT + VBlank/Timer IRQ + HBlank DMA + Mode0 2BG + 32 OBJ
    {
        let rom_len = build_thumb_rom(unsafe { &mut *addr_of_mut!(ROM) }, true);
        let rom = unsafe { core::slice::from_raw_parts(addr_of_mut!(ROM).cast::<u8>(), rom_len) };
        let mut gba = unsafe { fresh_gba(rom) };
        populate_ppu_tiles(&mut gba.bus.ppu);
        populate_oam(&mut gba.bus.ppu, 32, 0, false);
        gba.bus.write16(0x0400_0000, 0x1340);
        gba.bus.write16(0x0400_0008, 24 << 8);
        gba.bus.write16(0x0400_000A, 1 | (25 << 8));
        gba.bus.write16(0x0400_0014, 7);
        install_hle_irq_handler(&mut gba);
        gba.bus.write16(0x0400_0004, 0x0008);
        gba.bus.write16(0x0400_0100, 0xF000);
        gba.bus.write16(0x0400_0102, 0x00C1);
        gba.bus.write16(IWRAM_ADDR + 0x400, 11);
        gba.bus.write32(0x0400_00B0, IWRAM_ADDR + 0x400);
        gba.bus.write32(0x0400_00B4, 0x0400_0014);
        gba.bus.write16(0x0400_00B8, 1);
        gba.bus.write16(0x0400_00BA, 0xA240);
        gba.bus.write16(0x0400_0200, 0x0009);
        gba.bus.write16(0x0400_0208, 1);
        ok &= measure_scenario(
            "1. Thumb+Mode0 (HALT+IRQ+DMA, 2BG)",
            &mut gba,
            Expected { max_insns: 3_250_000, video: 0x1e36_1e04, cpu: 0xc4c0_fe56, audio: SILENCE },
        );
    }

    // 2. PPU フルエフェクト: Thumb HALT + 4BG + 32 OBJ (半透明) + αブレンド + 3 ウィンドウ
    {
        let rom_len = build_thumb_rom(unsafe { &mut *addr_of_mut!(ROM) }, true);
        let rom = unsafe { core::slice::from_raw_parts(addr_of_mut!(ROM).cast::<u8>(), rom_len) };
        let mut gba = unsafe { fresh_gba(rom) };
        populate_ppu_tiles(&mut gba.bus.ppu);
        populate_oam(&mut gba.bus.ppu, 32, 0, true);
        gba.bus.write16(0x0400_0000, 0xFF40);
        gba.bus.write16(0x0400_0008, 24 << 8);
        gba.bus.write16(0x0400_000A, 1 | (25 << 8));
        gba.bus.write16(0x0400_000C, 2 | (26 << 8));
        gba.bus.write16(0x0400_000E, 3 | (27 << 8));
        gba.bus.write16(0x0400_0040, (20 << 8) | 220);
        gba.bus.write16(0x0400_0044, (10 << 8) | 150);
        gba.bus.write16(0x0400_0042, (60 << 8) | 180);
        gba.bus.write16(0x0400_0046, (30 << 8) | 130);
        gba.bus.write16(0x0400_0048, 0x3D3F);
        gba.bus.write16(0x0400_004A, 0x3F1F);
        gba.bus.write16(0x0400_0050, 0x0053 | 0x2C00);
        gba.bus.write16(0x0400_0052, 0x0808);
        install_hle_irq_handler(&mut gba);
        gba.bus.write16(0x0400_0004, 0x0008);
        gba.bus.write16(0x0400_0200, 0x0001);
        gba.bus.write16(0x0400_0208, 1);
        ok &= measure_scenario(
            "2. Thumb+Mode0 (HALT, 4BG+Win+Bld)",
            &mut gba,
            Expected { max_insns: 6_220_000, video: 0xdfc9_0ab8, cpu: 0xc4c0_fe56, audio: SILENCE },
        );
    }

    // 3. CPU 100% ビジー (Thumb ROM + Mode0 2BG + 32 OBJ)
    {
        let rom_len = build_thumb_rom(unsafe { &mut *addr_of_mut!(ROM) }, false);
        let rom = unsafe { core::slice::from_raw_parts(addr_of_mut!(ROM).cast::<u8>(), rom_len) };
        let mut gba = unsafe { fresh_gba(rom) };
        populate_ppu_tiles(&mut gba.bus.ppu);
        populate_oam(&mut gba.bus.ppu, 32, 0, false);
        gba.bus.write16(0x0400_0000, 0x1340);
        gba.bus.write16(0x0400_0008, 24 << 8);
        gba.bus.write16(0x0400_000A, 1 | (25 << 8));
        gba.bus.write16(0x0400_0014, 7);
        ok &= measure_scenario(
            "3. Thumb+Mode0 (100% busy CPU)",
            &mut gba,
            Expected { max_insns: 6_760_000, video: 0xf864_b9d2, cpu: 0x86e7_6233, audio: SILENCE },
        );
    }

    // 4. ワーストケース: ARM IWRAM 100% ビジー + Mode2 2 Affine BG + 16 OBJ (4 Affine)
    {
        let mut gba = unsafe { fresh_gba(&[]) };
        install_arm_iwram_kernel(&mut gba);
        gba.cpu.regs[15] = IWRAM_ADDR;
        populate_ppu_tiles(&mut gba.bus.ppu);
        populate_oam(&mut gba.bus.ppu, 16, 4, false);
        gba.bus.write16(0x0400_0000, 0x1C42);
        gba.bus.write16(0x0400_000C, 0x6004 | (28 << 8));
        gba.bus.write16(0x0400_000E, 0x4005 | (29 << 8));
        gba.bus.write16(0x0400_0020, 0x00E0);
        gba.bus.write16(0x0400_0022, 0x0060);
        gba.bus.write16(0x0400_0024, (-0x0060i16) as u16);
        gba.bus.write16(0x0400_0026, 0x00E0);
        gba.bus.write16(0x0400_0030, 0x0120);
        gba.bus.write16(0x0400_0032, (-0x0040i16) as u16);
        gba.bus.write16(0x0400_0034, 0x0040);
        gba.bus.write16(0x0400_0036, 0x0120);
        ok &= measure_scenario(
            "4. ARM+Mode2 Affine (100% busy CPU)",
            &mut gba,
            Expected { max_insns: 13_670_000, video: 0x48e7_06e5, cpu: 0xc254_ef73, audio: SILENCE },
        );
    }

    // 5. シナリオ 1 の画面で音をすべて鳴らす: PSG 4 音 + 32768Hz の Direct Sound 2 音
    {
        let rom_len = build_thumb_rom(unsafe { &mut *addr_of_mut!(ROM) }, true);
        let rom = unsafe { core::slice::from_raw_parts(addr_of_mut!(ROM).cast::<u8>(), rom_len) };
        let mut gba = unsafe { fresh_gba(rom) };
        populate_ppu_tiles(&mut gba.bus.ppu);
        populate_oam(&mut gba.bus.ppu, 32, 0, false);
        gba.bus.write16(0x0400_0000, 0x1340);
        gba.bus.write16(0x0400_0008, 24 << 8);
        gba.bus.write16(0x0400_000A, 1 | (25 << 8));
        install_hle_irq_handler(&mut gba);
        gba.bus.write16(0x0400_0004, 0x0008);
        gba.bus.write16(0x0400_0200, 0x0001);
        gba.bus.write16(0x0400_0208, 1);

        for i in 0..0x1_0000 {
            gba.bus.write8(0x0200_0000 + i, (i * 7) as u8);
        }
        gba.bus.write16(0x0400_0084, 0x0080);
        gba.bus.write16(0x0400_0080, 0xFF77);
        gba.bus.write16(0x0400_0082, 0x3302);
        gba.bus.write16(0x0400_0062, 0x8080);
        gba.bus.write16(0x0400_0064, 0x8700);
        gba.bus.write16(0x0400_0068, 0x8080);
        gba.bus.write16(0x0400_006C, 0x8780);
        for i in 0..8 {
            gba.bus.write16(0x0400_0090 + i * 2, 0x1357 * (i as u16 + 1));
        }
        gba.bus.write16(0x0400_0070, 0x00C0);
        gba.bus.write16(0x0400_0072, 0x2000);
        gba.bus.write16(0x0400_0074, 0x8700);
        gba.bus.write16(0x0400_0078, 0x8000);
        gba.bus.write16(0x0400_007C, 0x8011);
        for (ch, fifo) in [(0x0400_00BC, 0x0400_00A0), (0x0400_00C8, 0x0400_00A4)] {
            gba.bus.write32(ch, 0x0200_0000);
            gba.bus.write32(ch + 4, fifo);
            gba.bus.write32(ch + 8, 0xB640_0000);
        }
        gba.bus.write16(0x0400_0100, 0xFE00);
        gba.bus.write16(0x0400_0102, 0x0080);
        ok &= measure_scenario(
            "5. Thumb+Mode0 (HALT, 4PSG+2FIFO)",
            &mut gba,
            Expected { max_insns: 3_730_000, video: 0x1e36_1e04, cpu: 0xc4c0_fe56, audio: 0x2e4e_eb1d },
        );
    }

    // 6. HALT を使わず、変数を読み続けて VBlank を待つゲーム (画面はシナリオ 1 と同じ)
    {
        const WAIT_ROM: [u32; 7] = [
            0xE3A0_1403, // mov r1, #0x03000000
            0xE591_2180, // 0: ldr r2, [r1, #0x180] (割り込みの回数)
            0xE591_0180, // 1: ldr r0, [r1, #0x180]
            0xE150_0002, // cmp r0, r2
            0x0AFF_FFFC, // beq 1b
            0xE581_0004, // str r0, [r1, #4]
            0xEAFF_FFF9, // b 0b
        ];
        let buf = unsafe { &mut *addr_of_mut!(ROM) };
        for (dst, op) in buf.chunks_exact_mut(4).zip(WAIT_ROM) {
            dst.copy_from_slice(&op.to_le_bytes());
        }
        let rom = unsafe { core::slice::from_raw_parts(addr_of_mut!(ROM).cast::<u8>(), 28) };
        let mut gba = unsafe { fresh_gba(rom) };
        populate_ppu_tiles(&mut gba.bus.ppu);
        populate_oam(&mut gba.bus.ppu, 32, 0, false);
        gba.bus.write16(0x0400_0000, 0x1340);
        gba.bus.write16(0x0400_0008, 24 << 8);
        gba.bus.write16(0x0400_000A, 1 | (25 << 8));
        install_hle_irq_handler(&mut gba);
        gba.bus.write16(0x0400_0004, 0x0008);
        gba.bus.write16(0x0400_0200, 0x0001);
        gba.bus.write16(0x0400_0208, 1);
        ok &= measure_scenario(
            "6. ARM+Mode0 (busy-wait for VBlank)",
            &mut gba,
            Expected { max_insns: 3_560_000, video: 0xa32e_f73d, cpu: 0x3a81_c26d, audio: SILENCE },
        );
    }

    debug::exit(if ok { debug::EXIT_SUCCESS } else { debug::EXIT_FAILURE });
    loop {}
}
