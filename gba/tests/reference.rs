//! 最適化前後での完全一致を保証するリファレンス検証テストスイート。
//!
//! - `Gba::step()`（1 命令単位のリファレンス）と `Gba::run_frame()`（高速パス）の
//!   全レジスタ・メモリ・I/O・フレームバッファ完全一致テスト
//! - メモリバス境界（ミラー・非アライン・VRAM/Palette/OAM バイト書込・オープンバス・DMA）テスト
//! - PPU 全モード（Mode 0〜5・4bpp/8bpp・512x512・アフィン・OBJ・ウィンドウ・ブレンド）の
//!   決定論的フレームバッファ検証テスト
#![cfg(feature = "alloc")]

use gba_core::gba::Gba;
use gba_core::ppu::{HEIGHT, Ppu, ScanlineSink, WIDTH, encode_color};

const IWRAM: u32 = 0x0300_0000;
const EWRAM: u32 = 0x0200_0000;

const FNV_OFFSET: u64 = 0xCBF2_9CE4_8422_2325;

fn fnv1a_u16(mut hash: u64, data: &[u16]) -> u64 {
    for &v in data {
        hash ^= v as u64;
        hash = hash.wrapping_mul(0x1000_0000_01B3);
    }
    hash
}

/// 参照用 RGB555 -> RGB565 変換（`core::ppu::encode_color` と同一式）。
#[cfg(not(feature = "rgb565-output"))]
const fn ref_rgb555_to_rgb565(rgb555: u16) -> u16 {
    let r = rgb555 << 11;
    let g = ((rgb555 & 0x03E0) << 1) | ((rgb555 >> 4) & 0x0020);
    let b = (rgb555 >> 10) & 0x001F;
    r | g | b
}

struct FrameCollector {
    fb: Vec<u16>,
    expected_y: usize,
}

impl FrameCollector {
    fn new() -> Self {
        Self { fb: vec![0; WIDTH * HEIGHT], expected_y: 0 }
    }
    #[cfg(not(feature = "scanline-only"))]
    fn reset(&mut self) {
        self.expected_y = 0;
    }
}

impl ScanlineSink for FrameCollector {
    fn on_scanline(&mut self, y: usize, line: &[u16; WIDTH]) {
        assert_eq!(y, self.expected_y, "ScanlineSink received lines out of order");
        self.fb[y * WIDTH..y * WIDTH + WIDTH].copy_from_slice(line);
        self.expected_y += 1;
    }
}

/// 1 命令単位のリファレンス実行で 1 フレーム進め、出力 38,400 px を返す。
fn run_frame_by_step(gba: &mut Gba) -> Vec<u16> {
    #[cfg(not(feature = "scanline-only"))]
    {
        while !gba.step() {}
        gba.framebuffer().to_vec()
    }
    #[cfg(feature = "scanline-only")]
    {
        let mut sink = FrameCollector::new();
        while !gba.step_with_sink(&mut sink) {}
        assert_eq!(sink.expected_y, HEIGHT);
        sink.fb
    }
}

/// バッチ実行で 1 フレーム進め、出力 38,400 px を返す。
fn run_frame_fast(gba: &mut Gba) -> Vec<u16> {
    #[cfg(not(feature = "scanline-only"))]
    {
        gba.run_frame();
        gba.framebuffer().to_vec()
    }
    #[cfg(feature = "scanline-only")]
    {
        let mut sink = FrameCollector::new();
        gba.run_frame_with_sink(&mut sink);
        assert_eq!(sink.expected_y, HEIGHT);
        sink.fb
    }
}

/// 2 つの `Gba` インスタンスの全観測可能状態が完全一致することを検証する。
fn assert_gba_state_eq(a: &mut Gba, fb_a: &[u16], b: &mut Gba, fb_b: &[u16], context: &str) {
    assert_eq!(a.cpu.regs, b.cpu.regs, "{context}: cpu.regs mismatch");
    assert_eq!(a.cpu.cpsr, b.cpu.cpsr, "{context}: cpu.cpsr mismatch");
    assert_eq!(a.cpu.halted, b.cpu.halted, "{context}: cpu.halted mismatch");
    assert_eq!(
        a.cpu.intr_wait_mask, b.cpu.intr_wait_mask,
        "{context}: cpu.intr_wait_mask mismatch"
    );
    assert_eq!(a.bus.ie, b.bus.ie, "{context}: bus.ie mismatch");
    assert_eq!(a.bus.if_, b.bus.if_, "{context}: bus.if_ mismatch");
    assert_eq!(a.bus.ime, b.bus.ime, "{context}: bus.ime mismatch");
    assert_eq!(
        a.bus.halt_request, b.bus.halt_request,
        "{context}: bus.halt_request mismatch"
    );

    // PPU / Timer / DMA 公開 I/O レジスタ比較
    for &off in &[
        0x000u32, 0x004, 0x006, 0x008, 0x00A, 0x00C, 0x00E, 0x048, 0x04A, 0x050, 0x052, 0x0BA,
        0x0C6, 0x0D2, 0x0DE, 0x100, 0x102, 0x104, 0x106, 0x108, 0x10A, 0x10C, 0x10E,
    ] {
        assert_eq!(
            a.bus.read16(0x0400_0000 + off),
            b.bus.read16(0x0400_0000 + off),
            "{context}: IO reg 0x{off:03X} mismatch"
        );
    }

    // フレームバッファ全 38,400 px
    assert_eq!(fb_a, fb_b, "{context}: framebuffer mismatch");

    // VRAM / Palette / OAM 全領域
    assert_eq!(&*a.bus.ppu.vram, &*b.bus.ppu.vram, "{context}: VRAM mismatch");
    assert_eq!(
        &*a.bus.ppu.palette, &*b.bus.ppu.palette,
        "{context}: Palette mismatch"
    );
    assert_eq!(&*a.bus.ppu.oam, &*b.bus.ppu.oam, "{context}: OAM mismatch");

    // IWRAM 全 32KB
    for off in (0..0x8000u32).step_by(4) {
        let va = a.bus.read32(IWRAM + off);
        let vb = b.bus.read32(IWRAM + off);
        assert_eq!(va, vb, "{context}: IWRAM mismatch at 0x{off:04X}");
    }
    // EWRAM 先頭 16KB（テスト使用域）
    for off in (0..0x4000u32).step_by(4) {
        let va = a.bus.read32(EWRAM + off);
        let vb = b.bus.read32(EWRAM + off);
        assert_eq!(va, vb, "{context}: EWRAM mismatch at 0x{off:04X}");
    }
}

// ---- Thumb エンコーダ ----

fn emit_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}
fn emit_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}
fn t_lsl_imm(rd: u16, rs: u16, imm5: u16) -> u16 {
    ((imm5 & 31) << 6) | ((rs & 7) << 3) | (rd & 7)
}
fn t_lsr_imm(rd: u16, rs: u16, imm5: u16) -> u16 {
    0x0800 | ((imm5 & 31) << 6) | ((rs & 7) << 3) | (rd & 7)
}
fn t_add_reg(rd: u16, rs: u16, rn: u16) -> u16 {
    0x1800 | ((rn & 7) << 6) | ((rs & 7) << 3) | (rd & 7)
}
fn t_sub_imm3(rd: u16, rs: u16, imm3: u16) -> u16 {
    0x1E00 | ((imm3 & 7) << 6) | ((rs & 7) << 3) | (rd & 7)
}
fn t_mov_imm(rd: u16, imm8: u16) -> u16 {
    0x2000 | ((rd & 7) << 8) | (imm8 & 0xFF)
}
fn t_add_imm8(rd: u16, imm8: u16) -> u16 {
    0x3000 | ((rd & 7) << 8) | (imm8 & 0xFF)
}
fn t_alu(op: u16, rd: u16, rs: u16) -> u16 {
    0x4000 | ((op & 0xF) << 6) | ((rs & 7) << 3) | (rd & 7)
}
fn t_ldr_pc(rd: u16, word_off: u16) -> u16 {
    0x4800 | ((rd & 7) << 8) | (word_off & 0xFF)
}
fn t_str_reg(rd: u16, rb: u16, ro: u16) -> u16 {
    0x5000 | ((ro & 7) << 6) | ((rb & 7) << 3) | (rd & 7)
}
fn t_ldr_reg(rd: u16, rb: u16, ro: u16) -> u16 {
    0x5800 | ((ro & 7) << 6) | ((rb & 7) << 3) | (rd & 7)
}
fn t_strh_imm(rd: u16, rb: u16, half_off: u16) -> u16 {
    0x8000 | ((half_off & 31) << 6) | ((rb & 7) << 3) | (rd & 7)
}
fn t_ldrh_imm(rd: u16, rb: u16, half_off: u16) -> u16 {
    0x8800 | ((half_off & 31) << 6) | ((rb & 7) << 3) | (rd & 7)
}
fn t_bcond(cond: u16, cur_pc: usize, target: usize) -> u16 {
    let diff = (target as isize - (cur_pc as isize + 4)) / 2;
    0xD000 | ((cond & 0xF) << 8) | ((diff as i8) as u8 as u16)
}
fn t_b(cur_pc: usize, target: usize) -> u16 {
    let diff = (target as isize - (cur_pc as isize + 4)) / 2;
    0xE000 | ((diff as u16) & 0x07FF)
}
fn t_swi(num: u8) -> u16 {
    0xDF00 | num as u16
}

fn setup_basic_ppu_scene(ppu: &mut Ppu) {
    for i in 0..512usize {
        let color = if i == 0 {
            0x0842u16
        } else {
            (((i * 9) & 31) | (((i * 5 + 3) & 31) << 5) | (((i * 11 + 7) & 31) << 10)) as u16
        };
        ppu.write_palette16(i * 2, color);
    }
    for tile in 1..16usize {
        for y in 0..8usize {
            for xb in 0..4usize {
                let p0 = ((tile + y + xb * 2) % 15 + 1) as u8;
                let p1 = ((tile + y + xb * 2 + 1) % 15 + 1) as u8;
                ppu.vram[tile * 32 + y * 4 + xb] = p0 | (p1 << 4);
                ppu.vram[0x1_0000 + tile * 32 + y * 4 + xb] = p0 | (p1 << 4);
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
                let tile = if (tx + ty + bg) & 1 == 0 {
                    ((tx + ty * 3 + bg) % 15) + 1
                } else {
                    0
                };
                let pal = ((tx + bg * 3) & 15) as u16;
                let flip = (((tx ^ ty) & 3) as u16) << 10;
                let entry = (tile as u16) | flip | (pal << 12);
                let off = base + (ty * 32 + tx) * 2;
                ppu.vram[off] = entry as u8;
                ppu.vram[off + 1] = (entry >> 8) as u8;
            }
        }
    }
    for bg in 0..2usize {
        let base = (28 + bg) * 0x800;
        for ty in 0..32usize {
            for tx in 0..32usize {
                ppu.vram[base + ty * 32 + tx] =
                    if (tx + ty + bg) % 4 == 0 { 0 } else { ((tx * 3 + ty + bg * 5) % 31 + 1) as u8 };
            }
        }
    }
    // OAM 初期化（非表示）+ 16 枚配置
    for i in 0..128usize {
        ppu.oam[i * 8 + 1] = 0x02;
    }
    let mats: [(i16, i16, i16, i16); 2] = [
        (0x00E0, 0x0060, -0x0060, 0x00E0),
        (0x0130, -0x0030, 0x0030, 0x0130),
    ];
    for (g, &(pa, pb, pc, pd)) in mats.iter().enumerate() {
        for (k, v) in [pa, pb, pc, pd].into_iter().enumerate() {
            let off = g * 32 + k * 8 + 6;
            let raw = v as u16;
            ppu.oam[off] = raw as u8;
            ppu.oam[off + 1] = (raw >> 8) as u8;
        }
    }
    for i in 0..16usize {
        let aff = i < 4;
        let y = ((i * 13) % 144) as u16;
        let x = ((i * 19 + 4) % 224) as u16;
        let mode_bits = if i == 5 { 1 << 10 } else if i == 6 { 2 << 10 } else { 0 };
        let attr0 = y | if aff { 0x0300 } else { 0 } | mode_bits;
        let attr1 = if aff {
            x | (((i & 1) as u16) << 9) | (1 << 14)
        } else {
            x | if i & 1 != 0 { 0x1000 } else { 0 }
                | if i & 2 != 0 { 0x2000 } else { 0 }
                | (1 << 14)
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

fn install_irq_handler(gba: &mut Gba) {
    let handler = IWRAM + 0x100;
    gba.bus.write32(0x0300_7FFC, handler);
    let code: &[u32] = &[
        0xE280_1C02, // ADD r1, r0, #0x200
        0xE1D1_20B2, // LDRH r2, [r1, #2] (IF)
        0xE1C1_20B2, // STRH r2, [r1, #2] (ack)
        0xE3A0_3403, // MOV r3, #0x0300_0000
        0xE383_3C7F, // ORR r3, r3, #0x7F00
        0xE383_30F8, // ORR r3, r3, #0xF8
        0xE1D3_C0B0, // LDRH r12, [r3]
        0xE18C_C002, // ORR r12, r12, r2
        0xE1C3_C0B0, // STRH r12, [r3]
        0xE3A0_3403, // MOV r3, #0x0300_0000
        0xE593_C180, // LDR r12, [r3, #0x180]
        0xE28C_C001, // ADD r12, r12, #1
        0xE583_C180, // STR r12, [r3, #0x180]
        0xE12F_FF1E, // BX lr
    ];
    for (i, &op) in code.iter().enumerate() {
        gba.bus.write32(handler + (i as u32) * 4, op);
    }
}

/// シナリオ 1: Thumb ROM + Mode 0 + VBlank/Timer0 IRQ + HBlank DMA + VBlankIntrWait (HALT)
fn make_thumb_halt_irq_dma_gba() -> Gba {
    let mut rom = Vec::new();
    emit_u32(&mut rom, 0xE28F_0001); // ADD r0, pc, #1
    emit_u32(&mut rom, 0xE12F_FF10); // BX r0
    let ldr_iwram = rom.len();
    emit_u16(&mut rom, 0);
    let ldr_io = rom.len();
    emit_u16(&mut rom, 0);
    emit_u16(&mut rom, t_mov_imm(6, 1));

    let frame_loop = rom.len();
    emit_u16(&mut rom, t_mov_imm(3, 60));
    emit_u16(&mut rom, t_mov_imm(7, 0));
    let logic_loop = rom.len();
    emit_u16(&mut rom, t_ldr_reg(0, 4, 7));
    emit_u16(&mut rom, t_add_reg(0, 0, 6));
    emit_u16(&mut rom, t_lsl_imm(1, 0, 2));
    emit_u16(&mut rom, t_lsr_imm(2, 0, 3));
    emit_u16(&mut rom, t_alu(0x1, 0, 1));
    emit_u16(&mut rom, t_alu(0x1, 0, 2));
    emit_u16(&mut rom, t_str_reg(0, 4, 7));
    emit_u16(&mut rom, t_add_imm8(7, 4));
    emit_u16(&mut rom, t_mov_imm(1, 0x3C));
    emit_u16(&mut rom, t_alu(0x0, 7, 1));
    emit_u16(&mut rom, t_sub_imm3(3, 3, 1));
    let bne_pos = rom.len();
    emit_u16(&mut rom, t_bcond(0x1, bne_pos, logic_loop));

    // VCOUNT / DISPSTAT を読んで IWRAM へ記録（IO 読み取り同期の検証）
    emit_u16(&mut rom, t_ldrh_imm(0, 5, 2)); // DISPSTAT (0x04)
    emit_u16(&mut rom, t_ldrh_imm(1, 5, 3)); // VCOUNT (0x06)
    emit_u16(&mut rom, t_add_reg(0, 0, 1));
    emit_u16(&mut rom, t_strh_imm(0, 4, 0));
    emit_u16(&mut rom, t_add_imm8(6, 1));
    emit_u16(&mut rom, t_strh_imm(6, 5, 8)); // BG0HOFS
    emit_u16(&mut rom, t_swi(0x05)); // VBlankIntrWait
    let b_pos = rom.len();
    emit_u16(&mut rom, t_b(b_pos, frame_loop));

    while rom.len() & 3 != 0 {
        emit_u16(&mut rom, 0x46C0);
    }
    let pool_iwram = rom.len();
    emit_u32(&mut rom, IWRAM + 0x200);
    let pool_io = rom.len();
    emit_u32(&mut rom, 0x0400_0000);

    let patch = |rom: &mut [u8], pos: usize, rd: u16, target: usize| {
        let off = ((target - ((pos + 4) & !2)) / 4) as u16;
        rom[pos..pos + 2].copy_from_slice(&t_ldr_pc(rd, off).to_le_bytes());
    };
    patch(&mut rom, ldr_iwram, 4, pool_iwram);
    patch(&mut rom, ldr_io, 5, pool_io);

    let mut gba = Gba::new(rom, None);
    setup_basic_ppu_scene(&mut gba.bus.ppu);
    gba.bus.write16(0x0400_0000, 0x1340);
    gba.bus.write16(0x0400_0008, 24 << 8);
    gba.bus.write16(0x0400_000A, 1 | (25 << 8));
    install_irq_handler(&mut gba);
    gba.bus.write16(0x0400_0004, 0x0008 | (80 << 8) | 0x0020); // VBlank + VCount(80) IRQ
    gba.bus.write16(0x0400_0100, 0xF800); // Timer0 prescaler 64
    gba.bus.write16(0x0400_0102, 0x00C1);
    gba.bus.write16(0x0400_0104, 0xFFFE); // Timer1 cascade on Timer0
    gba.bus.write16(0x0400_0106, 0x00C4);
    // HBlank DMA0
    gba.bus.write16(IWRAM + 0x400, 17);
    gba.bus.write32(0x0400_00B0, IWRAM + 0x400);
    gba.bus.write32(0x0400_00B4, 0x0400_0014);
    gba.bus.write16(0x0400_00B8, 1);
    gba.bus.write16(0x0400_00BA, 0xA240);
    // VBlank DMA1: EWRAM -> IWRAM (4 words)
    for i in 0..4u32 {
        gba.bus.write32(EWRAM + 0x100 + i * 4, 0xCAFE_0000 + i);
    }
    gba.bus.write32(0x0400_00BC, EWRAM + 0x100);
    gba.bus.write32(0x0400_00C0, IWRAM + 0x500);
    gba.bus.write16(0x0400_00C4, 4);
    gba.bus.write16(0x0400_00C6, 0x9600); // Enable + VBlank(1) + Repeat + 32bit
    // IE: VBlank + VCount + Timer0 + Timer1
    gba.bus.write16(0x0400_0200, 0x001D);
    gba.bus.write16(0x0400_0208, 1);
    gba
}

/// シナリオ 2: Thumb ROM 100% ビジー + IO ポーリング (VCOUNT/DISPSTAT/TM0CNT_L) + 即時 DMA
fn make_thumb_busy_polling_gba() -> Gba {
    let mut rom = Vec::new();
    emit_u32(&mut rom, 0xE28F_0001);
    emit_u32(&mut rom, 0xE12F_FF10);
    let ldr_iwram = rom.len();
    emit_u16(&mut rom, 0);
    let ldr_io = rom.len();
    emit_u16(&mut rom, 0);
    let ldr_tm = rom.len();
    emit_u16(&mut rom, 0);
    emit_u16(&mut rom, t_mov_imm(6, 0));

    let main_loop = rom.len();
    // VCOUNT + DISPSTAT + TM0CNT_L を読み取ってハッシュ合成し IWRAM へ書く
    emit_u16(&mut rom, t_ldrh_imm(0, 5, 2)); // DISPSTAT
    emit_u16(&mut rom, t_ldrh_imm(1, 5, 3)); // VCOUNT
    emit_u16(&mut rom, t_ldrh_imm(2, 7, 0)); // TM0CNT_L (0x0400_0100)
    emit_u16(&mut rom, t_add_reg(0, 0, 1));
    emit_u16(&mut rom, t_alu(0x1, 0, 2));
    emit_u16(&mut rom, t_add_reg(6, 6, 0));
    emit_u16(&mut rom, t_strh_imm(6, 4, 0));
    emit_u16(&mut rom, t_strh_imm(6, 5, 8)); // BG0HOFS 更新
    let b_pos = rom.len();
    emit_u16(&mut rom, t_b(b_pos, main_loop));

    while rom.len() & 3 != 0 {
        emit_u16(&mut rom, 0x46C0);
    }
    let pool_iwram = rom.len();
    emit_u32(&mut rom, IWRAM + 0x200);
    let pool_io = rom.len();
    emit_u32(&mut rom, 0x0400_0000);
    let pool_tm = rom.len();
    emit_u32(&mut rom, 0x0400_0100);

    let patch = |rom: &mut [u8], pos: usize, rd: u16, target: usize| {
        let off = ((target - ((pos + 4) & !2)) / 4) as u16;
        rom[pos..pos + 2].copy_from_slice(&t_ldr_pc(rd, off).to_le_bytes());
    };
    patch(&mut rom, ldr_iwram, 4, pool_iwram);
    patch(&mut rom, ldr_io, 5, pool_io);
    patch(&mut rom, ldr_tm, 7, pool_tm);

    let mut gba = Gba::new(rom, None);
    setup_basic_ppu_scene(&mut gba.bus.ppu);
    gba.bus.write16(0x0400_0000, 0x1340);
    gba.bus.write16(0x0400_0008, 24 << 8);
    gba.bus.write16(0x0400_000A, 1 | (25 << 8));
    // Timer0: プリスケーラ 1 (毎サイクルインクリメント)
    gba.bus.write16(0x0400_0100, 0xFF00);
    gba.bus.write16(0x0400_0102, 0x0080);
    gba
}

/// シナリオ 3: ARM IWRAM + Mode 2 アフィン + アフィン OBJ + 各種 ARM 命令
fn make_arm_mode2_gba() -> Gba {
    let mut gba = Gba::new(vec![], None);
    let code: &[u32] = &[
        0xE3A0_0403, // MOV r0, #0x0300_0000
        0xE280_0C02, // ADD r0, r0, #0x200
        0xE280_1C01, // ADD r1, r0, #0x100
        0xE3A0_2037, // MOV r2, #0x37
        0xE3A0_901D, // MOV r9, #29
        // outer (0x14)
        0xE3A0_3008, // MOV r3, #8
        0xE1A0_A000, // MOV r10, r0
        0xE1A0_B001, // MOV r11, r1
        // inner (0x20)
        0xE8BA_00F0, // LDMIA r10!, {r4-r7}
        0xE084_4185, // ADD r4, r4, r5, LSL #3
        0xE026_62A7, // EOR r6, r6, r7, LSR #5
        0xE022_2994, // MLA r2, r4, r9, r2
        0xE085_5002, // ADD r5, r5, r2
        0xE027_7006, // EOR r7, r7, r6
        0xE312_0001, // TST r2, #1
        0x1284_400D, // ADDNE r4, r4, #13
        0x0245_5007, // SUBEQ r5, r5, #7
        0xE8AB_00F0, // STMIA r11!, {r4-r7}
        0xE253_3001, // SUBS r3, r3, #1
        0x1AFF_FFF3, // BNE inner (pc=0x54 -> 0x20: -13 words = 0xFFFFF3)
        0xE580_2000, // STR r2, [r0]
        0xEAFF_FFEE, // B outer (pc=0x5C -> 0x14: -18 words = 0xFFFFEE)
    ];
    for (i, &op) in code.iter().enumerate() {
        gba.bus.write32(IWRAM + (i as u32) * 4, op);
    }
    for i in 0..40u32 {
        gba.bus.write32(IWRAM + 0x200 + i * 4, 0x1020_3040u32.wrapping_add(i * 0x0103_0507));
    }
    gba.cpu.regs[15] = IWRAM;

    setup_basic_ppu_scene(&mut gba.bus.ppu);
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
    gba
}

#[test]
fn step_vs_run_frame_thumb_halt_irq_dma_timer() {
    let mut g_ref = make_thumb_halt_irq_dma_gba();
    let mut g_fast = make_thumb_halt_irq_dma_gba();
    for f in 0..4 {
        let fb_ref = run_frame_by_step(&mut g_ref);
        let fb_fast = run_frame_fast(&mut g_fast);
        assert_gba_state_eq(&mut g_ref, &fb_ref, &mut g_fast, &fb_fast, &format!("halt_irq_dma frame {f}"));
    }
    assert!(g_fast.bus.read32(IWRAM + 0x180) >= 8, "IRQs should have fired");
    assert_eq!(g_fast.bus.read32(IWRAM + 0x50C), 0xCAFE_0003, "VBlank DMA1 should have copied");
}

#[test]
fn step_vs_run_frame_thumb_busy_io_polling() {
    let mut g_ref = make_thumb_busy_polling_gba();
    let mut g_fast = make_thumb_busy_polling_gba();
    for f in 0..3 {
        let fb_ref = run_frame_by_step(&mut g_ref);
        let fb_fast = run_frame_fast(&mut g_fast);
        assert_gba_state_eq(&mut g_ref, &fb_ref, &mut g_fast, &fb_fast, &format!("busy_io_polling frame {f}"));
    }
}

#[test]
fn step_vs_run_frame_arm_mode2_affine() {
    let mut g_ref = make_arm_mode2_gba();
    let mut g_fast = make_arm_mode2_gba();
    for f in 0..3 {
        let fb_ref = run_frame_by_step(&mut g_ref);
        let fb_fast = run_frame_fast(&mut g_fast);
        assert_gba_state_eq(&mut g_ref, &fb_ref, &mut g_fast, &fb_fast, &format!("arm_mode2 frame {f}"));
    }
}

#[cfg(not(feature = "scanline-only"))]
#[test]
fn scanline_sink_matches_framebuffer_across_scenarios() {
    let builders: [(&str, fn() -> Gba); 3] = [
        ("halt_irq_dma", make_thumb_halt_irq_dma_gba),
        ("busy_io_polling", make_thumb_busy_polling_gba),
        ("arm_mode2", make_arm_mode2_gba),
    ];
    for (name, build) in builders {
        let mut g_fb = build();
        let mut g_sink = build();
        let mut collector = FrameCollector::new();
        for f in 0..2 {
            g_fb.run_frame();
            collector.reset();
            g_sink.run_frame_with_sink(&mut collector);
            assert_eq!(collector.expected_y, HEIGHT, "{name} frame {f}: missing scanlines");
            let fb_a = g_fb.framebuffer().to_vec();
            assert_gba_state_eq(
                &mut g_fb,
                &fb_a,
                &mut g_sink,
                &collector.fb,
                &format!("{name} sink vs fb frame {f}"),
            );
        }
    }
}

// ---- メモリバス境界・特殊アクセス検証テスト ----

#[test]
fn bus_native_width_mirrors_alignment_and_special_writes() {
    // 0x202 バイト長にすることで 0x0800_0200 の read32 が ROM 末尾をまたぐ境界ケースを検証
    let rom: Vec<u8> = (0..0x202u32).map(|i| (i * 37 + 13) as u8).collect();
    let mut gba = Gba::new(rom, None);

    // 1. EWRAM / IWRAM の 8/16/32bit 読み書き・非アライン切り下げ・ミラー確認
    gba.bus.write32(EWRAM + 0x3_FFFC, 0x1122_3344);
    assert_eq!(gba.bus.read32(EWRAM + 0x3_FFFC), 0x1122_3344);
    assert_eq!(gba.bus.read32(EWRAM + 0x3_FFFF), 0x1122_3344); // align & !3
    assert_eq!(gba.bus.read32(EWRAM + 0x7_FFFC), 0x1122_3344); // 256KB ミラー
    assert_eq!(gba.bus.read16(EWRAM + 0x3_FFFD), 0x3344); // align & !1
    assert_eq!(gba.bus.read16(EWRAM + 0x3_FFFE), 0x1122);
    assert_eq!(gba.bus.read8(EWRAM + 0x3_FFFD), 0x33);

    gba.bus.write32(IWRAM + 0x7FFC, 0xAABB_CCDD);
    assert_eq!(gba.bus.read32(IWRAM + 0xFFFC), 0xAABB_CCDD); // 32KB ミラー
    gba.bus.write16(IWRAM + 0x7FFD, 0x1234); // 切り下げ -> 0x7FFC
    assert_eq!(gba.bus.read32(IWRAM + 0x7FFC), 0xAABB_1234);

    // 2. Palette バイト書き込み複製 & 16/32bit
    gba.bus.write8(0x0500_0005, 0x5A);
    assert_eq!(gba.bus.read16(0x0500_0004), 0x5A5A);
    gba.bus.write32(0x0500_0400, 0xDEAD_BEEF); // 1KB ミラー -> 0x0000
    assert_eq!(gba.bus.read32(0x0500_0000), 0xDEAD_BEEF);

    // 3. VRAM 64K+32K+32K ミラー & バイト書き込み境界 (タイル vs ビットマップ)
    gba.bus.write16(0x0400_0000, 0x0000); // Mode 0 (OBJ start = 0x10000)
    gba.bus.write8(0x0600_FFFE, 0x77);
    assert_eq!(gba.bus.read16(0x0600_FFFE), 0x7777);
    gba.bus.write16(0x0601_0000, 0x1234);
    gba.bus.write8(0x0601_0000, 0x99); // OBJ 領域はバイト書込無視
    assert_eq!(gba.bus.read16(0x0601_0000), 0x1234);
    assert_eq!(gba.bus.read16(0x0601_8000), 0x1234); // 後半 32KB ミラー

    gba.bus.write16(0x0400_0000, 0x0003); // Mode 3 (OBJ start = 0x14000)
    gba.bus.write8(0x0601_2001, 0xAB);
    assert_eq!(gba.bus.read16(0x0601_2000), 0xABAB);
    gba.bus.write16(0x0601_4000, 0x5678);
    gba.bus.write8(0x0601_4000, 0xCD); // OBJ 領域無視
    assert_eq!(gba.bus.read16(0x0601_4000), 0x5678);

    // 4. OAM バイト書き込み無視 & 16/32bit 書込 & ミラー
    gba.bus.write32(0x0700_0000, 0x1357_2468);
    gba.bus.write8(0x0700_0000, 0xFF);
    assert_eq!(gba.bus.read32(0x0700_0400), 0x1357_2468);

    // 5. ROM 通常読出 & 範囲外オープンバス (8/16/32bit)
    let r0 = gba.bus.read32(0x0800_0004);
    assert_eq!(
        r0,
        u32::from_le_bytes([
            gba.bus.rom[4],
            gba.bus.rom[5],
            gba.bus.rom[6],
            gba.bus.rom[7]
        ])
    );
    // 0x0800_0204 は完全範囲外 (rom.len() == 0x202)
    // addr >> 1 = 0x0400_0102 -> low halfword = 0x0102, +2 -> 0x0103
    assert_eq!(gba.bus.read16(0x0800_0204), 0x0102);
    assert_eq!(gba.bus.read32(0x0800_0204), 0x0103_0102);
    // 境界またぎ: 0x0800_0200 (rom 内 2B [0x200..0x202] + 範囲外 2B [0x202 -> halfword 0x0101])
    let b0 = gba.bus.rom[0x200] as u32;
    let b1 = gba.bus.rom[0x201] as u32;
    assert_eq!(gba.bus.read32(0x0800_0200), b0 | (b1 << 8) | (0x0101 << 16));

    // 6. SRAM 8bit バス (16/32bit 読出は 1 バイト複製、16/32bit 書込は回転した 1 バイトのみ) & dirty フラグ
    assert!(!gba.bus.backup.dirty);
    gba.bus.write32(0x0E00_0010, 0x0102_0304);
    assert!(gba.bus.backup.dirty);
    assert_eq!(gba.bus.read8(0x0E01_0010), 0x04);
    assert_eq!(gba.bus.read8(0x0E01_0011), 0xFF);
    assert_eq!(gba.bus.read16(0x0E01_0010), 0x0404);
    assert_eq!(gba.bus.read32(0x0E01_0010), 0x0404_0404);
    gba.bus.write32(0x0E00_0011, 0x0102_0304);
    assert_eq!(gba.bus.read8(0x0E00_0011), 0x03);
    gba.bus.write16(0x0E00_0013, 0xAABB);
    assert_eq!(gba.bus.read8(0x0E00_0013), 0xAA);
}

#[test]
fn dma_modes_inc_dec_fixed_and_bulk() {
    let rom: Vec<u8> = (0..0x400u32).map(|i| (i & 0xFF) as u8).collect();
    let mut gba = Gba::new(rom, None);

    // DMA3: ROM -> VRAM 32bit inc (64 words = 256 bytes)
    gba.bus.write32(0x0400_00D4, 0x0800_0020);
    gba.bus.write32(0x0400_00D8, 0x0600_0100);
    gba.bus.write16(0x0400_00DC, 64);
    gba.bus.write16(0x0400_00DE, 0x8400);
    gba.bus.dma_service();
    for i in 0..64u32 {
        assert_eq!(
            gba.bus.read32(0x0600_0100 + i * 4),
            gba.bus.read32(0x0800_0020 + i * 4)
        );
    }

    // DMA3: IWRAM -> EWRAM 16bit fixed src (fill 16 halfwords)
    gba.bus.write16(IWRAM + 0x10, 0x5AA5);
    gba.bus.write32(0x0400_00D4, IWRAM + 0x10);
    gba.bus.write32(0x0400_00D8, EWRAM + 0x200);
    gba.bus.write16(0x0400_00DC, 16);
    gba.bus.write16(0x0400_00DE, 0x8100); // src=fixed(2<<7=0x100), 16bit, immediate
    gba.bus.dma_service();
    for i in 0..16u32 {
        assert_eq!(gba.bus.read16(EWRAM + 0x200 + i * 2), 0x5AA5);
    }

    // DMA3: decrementing src & dst (4 words)
    for i in 0..4u32 {
        gba.bus.write32(IWRAM + 0x100 + i * 4, 0xA000_0000 + i);
    }
    gba.bus.write32(0x0400_00D4, IWRAM + 0x10C);
    gba.bus.write32(0x0400_00D8, IWRAM + 0x20C);
    gba.bus.write16(0x0400_00DC, 4);
    gba.bus.write16(0x0400_00DE, 0x84A0); // dst=dec(1<<5), src=dec(1<<7), 32bit
    gba.bus.dma_service();
    for i in 0..4u32 {
        assert_eq!(gba.bus.read32(IWRAM + 0x200 + i * 4), 0xA000_0000 + i);
    }
}

// ---- PPU 全モード＆エフェクト ゴールデンフレームハッシュ検証 ----

fn render_one_frame_fb(ppu: &mut Ppu) -> Vec<u16> {
    #[cfg(not(feature = "scanline-only"))]
    {
        loop {
            if ppu.step(16).frame_done {
                break;
            }
        }
        ppu.framebuffer.to_vec()
    }
    #[cfg(feature = "scanline-only")]
    {
        let mut sink = FrameCollector::new();
        loop {
            if ppu.step_with_sink(16, &mut sink).frame_done {
                break;
            }
        }
        assert_eq!(sink.expected_y, HEIGHT);
        sink.fb
    }
}

fn render_one_frame_hash(ppu: &mut Ppu) -> (u64, u64) {
    let fb = render_one_frame_fb(ppu);
    let h = fnv1a_u16(FNV_OFFSET, &fb);
    #[cfg(not(feature = "rgb565-output"))]
    let h565 = {
        let converted: Vec<u16> = fb.iter().map(|&c| ref_rgb555_to_rgb565(c)).collect();
        fnv1a_u16(FNV_OFFSET, &converted)
    };
    #[cfg(feature = "rgb565-output")]
    let h565 = h;
    (h, h565)
}

#[test]
fn encode_color_values() {
    #[cfg(not(feature = "rgb565-output"))]
    {
        assert_eq!(encode_color(0x0000), 0x0000);
        assert_eq!(encode_color(0x001F), 0x001F);
        assert_eq!(encode_color(0x03E0), 0x03E0);
        assert_eq!(encode_color(0x7C00), 0x7C00);
        assert_eq!(encode_color(0x7FFF), 0x7FFF);
    }
    #[cfg(feature = "rgb565-output")]
    {
        assert_eq!(encode_color(0x0000), 0x0000); // 黒
        assert_eq!(encode_color(0x001F), 0xF800); // 赤 (R=31)
        assert_eq!(encode_color(0x03E0), 0x07E0); // 緑 (G=31 -> 6bit 63)
        assert_eq!(encode_color(0x7C00), 0x001F); // 青 (B=31)
        assert_eq!(encode_color(0x7FFF), 0xFFFF); // 白
        // 中間色: R=16(10000), G=16(10000 -> 100001), B=8(01000)
        assert_eq!(encode_color(16 | (16 << 5) | (8 << 10)), (16 << 11) | (33 << 5) | 8);
    }
}

#[test]
fn ppu_golden_hashes_all_modes_and_effects() {
    // 1. Mode 0: 4bpp + 8bpp 混在、512x512 マップ、全 4BG、OBJ、エフェクトなし
    let h_m0_nofx = {
        let mut ppu = Ppu::new();
        setup_basic_ppu_scene(&mut ppu);
        ppu.write_io(0x00, 0x1F40, 0xFFFF); // Mode 0 + BG0-3 + OBJ
        ppu.write_io(0x08, 0xC000 | (24 << 8), 0xFFFF); // BG0: 4bpp 512x512 prio 0
        ppu.write_io(0x0A, 0x4081 | (1 << 2) | (25 << 8), 0xFFFF); // BG1: 8bpp 512x256 prio 1
        ppu.write_io(0x0C, 0x8002 | (26 << 8), 0xFFFF); // BG2: 4bpp 256x512 prio 2
        ppu.write_io(0x0E, 0x0003 | (27 << 8), 0xFFFF); // BG3: 4bpp 256x256 prio 3
        ppu.write_io(0x10, 263, 0xFFFF); // BG0HOFS (256 境界またぎ)
        ppu.write_io(0x12, 271, 0xFFFF); // BG0VOFS
        ppu.write_io(0x14, 15, 0xFFFF);
        ppu.write_io(0x16, 9, 0xFFFF);
        render_one_frame_hash(&mut ppu)
    };

    // 2. Mode 0 + WIN0 (ラップアラウンド) + WIN1 + OBJWIN + αブレンド
    let h_m0_alpha_win = {
        let mut ppu = Ppu::new();
        setup_basic_ppu_scene(&mut ppu);
        ppu.write_io(0x00, 0xFF40, 0xFFFF); // Mode 0 + BG0-3 + OBJ + WIN0/1/OBJWIN
        ppu.write_io(0x08, 24 << 8, 0xFFFF);
        ppu.write_io(0x0A, 1 | (25 << 8), 0xFFFF);
        ppu.write_io(0x0C, 2 | (26 << 8), 0xFFFF);
        ppu.write_io(0x0E, 3 | (27 << 8), 0xFFFF);
        ppu.write_io(0x40, (200 << 8) | 40, 0xFFFF); // WIN0H wraparound
        ppu.write_io(0x44, (10 << 8) | 150, 0xFFFF);
        ppu.write_io(0x42, (60 << 8) | 180, 0xFFFF);
        ppu.write_io(0x46, (30 << 8) | 130, 0xFFFF);
        ppu.write_io(0x48, 0x3D3F, 0xFFFF); // WIN0=全+blend, WIN1=BG1 除外+blend
        ppu.write_io(0x4A, 0x3F1F, 0xFFFF); // OBJWIN=全+blend, OUT=blendなし
        ppu.write_io(0x50, 0x0053 | 0x2C00, 0xFFFF); // Alpha: 1st=BG0|1|OBJ, 2nd=BG2|3|BD
        ppu.write_io(0x52, 0x090B, 0xFFFF); // EVA=11, EVB=9
        render_one_frame_hash(&mut ppu)
    };

    // 3. Mode 0 + 白フェード / 黒フェード
    let h_m0_fade_white = {
        let mut ppu = Ppu::new();
        setup_basic_ppu_scene(&mut ppu);
        ppu.write_io(0x00, 0x1340, 0xFFFF);
        ppu.write_io(0x08, 24 << 8, 0xFFFF);
        ppu.write_io(0x0A, 1 | (25 << 8), 0xFFFF);
        ppu.write_io(0x50, 0x00B1, 0xFFFF); // mode 2 (white fade), 1st=BG0|OBJ|BD
        ppu.write_io(0x54, 7, 0xFFFF); // EVY=7
        render_one_frame_hash(&mut ppu)
    };
    let h_m0_fade_black = {
        let mut ppu = Ppu::new();
        setup_basic_ppu_scene(&mut ppu);
        ppu.write_io(0x00, 0x1340, 0xFFFF);
        ppu.write_io(0x08, 24 << 8, 0xFFFF);
        ppu.write_io(0x0A, 1 | (25 << 8), 0xFFFF);
        ppu.write_io(0x50, 0x00F3, 0xFFFF); // mode 3 (black fade), 1st=BG0|1|OBJ|BD
        ppu.write_io(0x54, 10, 0xFFFF); // EVY=10
        render_one_frame_hash(&mut ppu)
    };

    // 4. Mode 1 (Text BG0/1 + Affine BG2) & Mode 2 (Affine BG2 wrap=1 + BG3 wrap=0 + 2D OBJ)
    let h_m1 = {
        let mut ppu = Ppu::new();
        setup_basic_ppu_scene(&mut ppu);
        ppu.write_io(0x00, 0x1701, 0xFFFF); // Mode 1, 2D OBJ mapping
        ppu.write_io(0x08, 24 << 8, 0xFFFF);
        ppu.write_io(0x0A, 1 | (25 << 8), 0xFFFF);
        ppu.write_io(0x0C, 0x6006 | (28 << 8), 0xFFFF);
        ppu.write_io(0x20, 0x00E0, 0xFFFF);
        ppu.write_io(0x22, 0x0040, 0xFFFF);
        ppu.write_io(0x24, (-0x0040i16) as u16, 0xFFFF);
        ppu.write_io(0x26, 0x00E0, 0xFFFF);
        render_one_frame_hash(&mut ppu)
    };
    let h_m2 = {
        let mut ppu = Ppu::new();
        setup_basic_ppu_scene(&mut ppu);
        ppu.write_io(0x00, 0x1C42, 0xFFFF);
        ppu.write_io(0x0C, 0x6004 | (28 << 8), 0xFFFF);
        ppu.write_io(0x0E, 0x4005 | (29 << 8), 0xFFFF);
        ppu.write_io(0x20, 0x00E0, 0xFFFF);
        ppu.write_io(0x22, 0x0060, 0xFFFF);
        ppu.write_io(0x24, (-0x0060i16) as u16, 0xFFFF);
        ppu.write_io(0x26, 0x00E0, 0xFFFF);
        ppu.write_io(0x30, 0x0120, 0xFFFF);
        ppu.write_io(0x32, (-0x0040i16) as u16, 0xFFFF);
        ppu.write_io(0x34, 0x0040, 0xFFFF);
        ppu.write_io(0x36, 0x0120, 0xFFFF);
        render_one_frame_hash(&mut ppu)
    };

    // 5. Mode 3 / Mode 4 (page 1) / Mode 5 (page 1) + Forced Blank
    let h_m3 = {
        let mut ppu = Ppu::new();
        setup_basic_ppu_scene(&mut ppu);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let c = ((x & 31) | ((y & 31) << 5) | (((x ^ y) & 31) << 10)) as u16;
                let off = (y * WIDTH + x) * 2;
                ppu.vram[off] = c as u8;
                ppu.vram[off + 1] = (c >> 8) as u8;
            }
        }
        ppu.write_io(0x00, 0x1443, 0xFFFF);
        render_one_frame_hash(&mut ppu)
    };
    let h_m4_p1 = {
        let mut ppu = Ppu::new();
        setup_basic_ppu_scene(&mut ppu);
        for i in 0..(WIDTH * HEIGHT) {
            ppu.vram[0xA000 + i] = ((i * 7) % 256) as u8;
        }
        ppu.write_io(0x00, 0x1454, 0xFFFF); // Mode 4, frame page 1, BG2+OBJ
        render_one_frame_hash(&mut ppu)
    };
    let h_m5_p1 = {
        let mut ppu = Ppu::new();
        setup_basic_ppu_scene(&mut ppu);
        for i in 0..(160 * 128) {
            let c = ((i * 13) & 0x7FFF) as u16;
            ppu.vram[0xA000 + i * 2] = c as u8;
            ppu.vram[0xA000 + i * 2 + 1] = (c >> 8) as u8;
        }
        ppu.write_io(0x00, 0x0455, 0xFFFF); // Mode 5, frame page 1, BG2
        render_one_frame_hash(&mut ppu)
    };
    let h_blank = {
        let mut ppu = Ppu::new();
        ppu.write_io(0x00, 0x0080, 0xFFFF); // Forced blank -> all white
        let fb = render_one_frame_fb(&mut ppu);
        let expected_white = encode_color(0x7FFF);
        assert!(fb.iter().all(|&p| p == expected_white));
        let h = fnv1a_u16(FNV_OFFSET, &fb);
        #[cfg(not(feature = "rgb565-output"))]
        let h565 = {
            let converted: Vec<u16> = fb.iter().map(|&c| ref_rgb555_to_rgb565(c)).collect();
            fnv1a_u16(FNV_OFFSET, &converted)
        };
        #[cfg(feature = "rgb565-output")]
        let h565 = h;
        (h, h565)
    };

    #[cfg(not(feature = "rgb565-output"))]
    {
        // リファレンス実装 (#0 Baseline) で確定した全 38,400 px の RGB555 FNV-1a ハッシュ
        assert_eq!(h_m0_nofx.0, 0x5db0_27bd_25d1_6dc6, "Mode0 nofx mismatch");
        assert_eq!(h_m0_alpha_win.0, 0x4947_c505_4467_41f1, "Mode0 alpha+win mismatch");
        assert_eq!(h_m0_fade_white.0, 0x5462_3a29_2de1_b72d, "Mode0 fade white mismatch");
        assert_eq!(h_m0_fade_black.0, 0x8283_b082_a356_02ef, "Mode0 fade black mismatch");
        assert_eq!(h_m1.0, 0xbec9_e531_7a50_5b89, "Mode1 mismatch");
        assert_eq!(h_m2.0, 0x572f_264b_e804_a92b, "Mode2 mismatch");
        assert_eq!(h_m3.0, 0x85f6_c4b8_2c54_6125, "Mode3 mismatch");
        assert_eq!(h_m4_p1.0, 0x7d69_98e6_c04e_e425, "Mode4 page1 mismatch");
        assert_eq!(h_m5_p1.0, 0x36bf_a67f_fa64_1325, "Mode5 page1 mismatch");
        assert_eq!(h_blank.0, 0xa680_da2a_89bb_8525, "Forced blank mismatch");
    }

    // RGB555 厳密描画を事後変換したハッシュ（デフォルト時）と rgb565-output 直接生成ハッシュの一致を検証
    assert_eq!(h_m0_nofx.1, 0xafbf_4ab6_c46b_973a, "Mode0 nofx RGB565 mismatch");
    assert_eq!(h_m0_alpha_win.1, 0xab31_a3d7_fd13_0623, "Mode0 alpha+win RGB565 mismatch");
    assert_eq!(h_m0_fade_white.1, 0x3295_f480_e8e1_e7f3, "Mode0 fade white RGB565 mismatch");
    assert_eq!(h_m0_fade_black.1, 0xf648_bb9b_7140_a905, "Mode0 fade black RGB565 mismatch");
    assert_eq!(h_m1.1, 0x5b9c_afb4_3194_2ae9, "Mode1 RGB565 mismatch");
    assert_eq!(h_m2.1, 0x61a9_638e_c61d_8ee9, "Mode2 RGB565 mismatch");
    assert_eq!(h_m3.1, 0x846f_6175_6f67_01a5, "Mode3 RGB565 mismatch");
    assert_eq!(h_m4_p1.1, 0x09db_55a8_304f_4625, "Mode4 page1 RGB565 mismatch");
    assert_eq!(h_m5_p1.1, 0x0bbf_33cb_0dc0_a585, "Mode5 page1 RGB565 mismatch");
    assert_eq!(h_blank.1, 0x7fdc_5b7a_b6c2_8525, "Forced blank RGB565 mismatch");
}

#[test]
fn swi_lz77_and_rl_zero_alloc_streaming() {
    // テスト用 LZ77 ストリームを構築:
    // 1) 0..4100 のうち先頭 4096 バイトは 1 バイトずつリテラル（リングバッファ全体を満たす）
    // 2) 続く 16 バイトは disp=4096（リング折り返し最大距離）で先頭 16 バイトを再参照
    // 3) 続く 10 バイトは disp=1（RLE オーバーラップ）で直前バイトを 10 回繰り返し
    // 4) 最後の 1 バイトはリテラル 0xEE（合計 4123 バイト = 奇数長）
    let mut expected_lz = Vec::new();
    for i in 0..4096usize {
        expected_lz.push(((i * 37 + 11) & 0xFF) as u8);
    }
    for i in 0..16usize {
        expected_lz.push(expected_lz[i]);
    }
    let last_byte = *expected_lz.last().unwrap();
    for _ in 0..10 {
        expected_lz.push(last_byte);
    }
    expected_lz.push(0xEE);
    assert_eq!(expected_lz.len(), 4123);

    let mut lz_stream = Vec::new();
    let hdr = 0x10u32 | ((expected_lz.len() as u32) << 8);
    lz_stream.extend_from_slice(&hdr.to_le_bytes());
    // 4096 リテラル = 512 ブロック × (flags=0x00 + 8 bytes)
    for chunk in expected_lz[..4096].chunks_exact(8) {
        lz_stream.push(0x00);
        lz_stream.extend_from_slice(chunk);
    }
    // 最後のフラグバイト:
    // bit7=1 (compressed: len=16 -> n=13, disp=4096 -> d=4095=0xFFF)
    // bit6=1 (compressed: len=10 -> n=7, disp=1 -> d=0=0x000)
    // bit5=0 (literal 0xEE)
    lz_stream.push(0xC0);
    lz_stream.push((13 << 4) | 0x0F);
    lz_stream.push(0xFF);
    lz_stream.push((7 << 4) | 0x00);
    lz_stream.push(0x00);
    lz_stream.push(0xEE);

    // テスト用 RL ストリームを構築（合計 19 バイト = 奇数長）:
    // - 非圧縮 4 バイト: [0x11, 0x22, 0x33, 0x44]
    // - 圧縮 12 バイト: 0xAA × 12 (flag = 0x80 | (12 - 3) = 0x89)
    // - 非圧縮 3 バイト: [0x55, 0x66, 0x77]
    let expected_rl: Vec<u8> = vec![
        0x11, 0x22, 0x33, 0x44, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA,
        0xAA, 0x55, 0x66, 0x77,
    ];
    let mut rl_stream = Vec::new();
    let rl_hdr = 0x30u32 | ((expected_rl.len() as u32) << 8);
    rl_stream.extend_from_slice(&rl_hdr.to_le_bytes());
    rl_stream.push(3); // 4 literals
    rl_stream.extend_from_slice(&[0x11, 0x22, 0x33, 0x44]);
    rl_stream.push(0x80 | 9); // 12 repeated 0xAA
    rl_stream.push(0xAA);
    rl_stream.push(2); // 3 literals
    rl_stream.extend_from_slice(&[0x55, 0x66, 0x77]);

    let mut rom = vec![0u8; 0x4000];
    rom[0x100..0x100 + lz_stream.len()].copy_from_slice(&lz_stream);
    rom[0x2000..0x2000 + rl_stream.len()].copy_from_slice(&rl_stream);

    let mut gba = Gba::new(rom, None);
    // VRAM (0x0600_0000) へ LZ77UnCompVram (SWI 0x12) で伸長し、16bit 書込安全性と内容を検証
    gba.bus.write32(IWRAM, 0xEF12_0000); // SWI 0x12 (ARM)
    gba.bus.write32(IWRAM + 4, 0xEF15_0000); // SWI 0x15 (RLUnCompVram)
    gba.cpu.regs[15] = IWRAM;
    gba.cpu.regs[0] = 0x0800_0100;
    gba.cpu.regs[1] = 0x0600_0000;
    gba.cpu.step(&mut gba.bus);

    assert_eq!(&gba.bus.ppu.vram[..expected_lz.len()], &expected_lz[..]);
    // 奇数末尾のパディング上位バイトは 0
    assert_eq!(gba.bus.ppu.vram[expected_lz.len()], 0);

    // 続けて VRAM + 0x2000 へ RLUnCompVram (SWI 0x15)
    gba.cpu.regs[0] = 0x0800_2000;
    gba.cpu.regs[1] = 0x0600_2000;
    gba.cpu.step(&mut gba.bus);
    assert_eq!(
        &gba.bus.ppu.vram[0x2000..0x2000 + expected_rl.len()],
        &expected_rl[..]
    );
    assert_eq!(gba.bus.ppu.vram[0x2000 + expected_rl.len()], 0);
}
