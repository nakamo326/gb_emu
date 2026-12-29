//! `gba-core` のヘッドレス性能ベンチマーク（外部 ROM 不要）。
//!
//! 使い方:
//!   cargo run -p gba-core --release --example perf_bench [rounds]
//!
//! 構造体サイズ・メモリ占有量および代表的なワークロード
//! （CPU Thumb / ARM 単体、PPU Mode 0 / Mode 2 アフィン / Mode 3 単体、
//! フルフレーム統合: HALT+IRQ+DMA / Thumb フル稼働 / ARM+アフィン フル稼働）の
//! 処理時間中央値・FPS・チェックサムを出力する。

use gba_core::bus::Bus;
use gba_core::cpu::{Cpu, FLAG_T};
use gba_core::gba::{CYCLES_PER_FRAME, Gba};
use gba_core::ppu::{HEIGHT, Ppu, WIDTH};
use std::hint::black_box;
use std::time::Instant;

const IWRAM: u32 = 0x0300_0000;

/// FNV-1a 64bit ハッシュ（結果の一致検証・最適化防止用）
#[inline]
fn fnv1a_u16(mut hash: u64, data: &[u16]) -> u64 {
    for &v in data {
        hash ^= v as u64;
        hash = hash.wrapping_mul(0x1000_0000_01B3);
    }
    hash
}

#[inline]
fn fnv1a_u32(mut hash: u64, data: &[u32]) -> u64 {
    for &v in data {
        hash ^= v as u64;
        hash = hash.wrapping_mul(0x1000_0000_01B3);
    }
    hash
}

const FNV_OFFSET: u64 = 0xCBF2_9CE4_8422_2325;

// ---- Thumb 命令エンコーダ ----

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
fn t_str_imm(rd: u16, rb: u16, word_off: u16) -> u16 {
    0x6000 | ((word_off & 31) << 6) | ((rb & 7) << 3) | (rd & 7)
}
#[inline]
fn t_ldr_imm(rd: u16, rb: u16, word_off: u16) -> u16 {
    0x6800 | ((word_off & 31) << 6) | ((rb & 7) << 3) | (rd & 7)
}
#[inline]
fn t_strh_imm(rd: u16, rb: u16, half_off: u16) -> u16 {
    0x8000 | ((half_off & 31) << 6) | ((rb & 7) << 3) | (rd & 7)
}
#[inline]
fn t_push(list: u8, lr: bool) -> u16 {
    0xB400 | ((lr as u16) << 8) | list as u16
}
#[inline]
fn t_pop(list: u8, pc: bool) -> u16 {
    0xBC00 | ((pc as u16) << 8) | list as u16
}
/// 条件分岐: `cur_pc` はこの命令のアドレス、`target` は分岐先アドレス
fn t_bcond(cond: u16, cur_pc: usize, target: usize) -> u16 {
    let diff = (target as isize - (cur_pc as isize + 4)) / 2;
    assert!((-128..=127).contains(&diff), "Thumb Bcond out of range: {diff}");
    0xD000 | ((cond & 0xF) << 8) | ((diff as i8) as u8 as u16)
}
fn t_b(cur_pc: usize, target: usize) -> u16 {
    let diff = (target as isize - (cur_pc as isize + 4)) / 2;
    assert!((-1024..=1023).contains(&diff), "Thumb B out of range: {diff}");
    0xE000 | ((diff as u16) & 0x07FF)
}
fn t_bl(cur_pc: usize, target: usize) -> [u16; 2] {
    let diff = target as isize - (cur_pc as isize + 4);
    let hi = ((diff >> 12) as u16) & 0x07FF;
    let lo = ((diff >> 1) as u16) & 0x07FF;
    [0xF000 | hi, 0xF800 | lo]
}
#[inline]
fn t_swi(num: u8) -> u16 {
    0xDF00 | num as u16
}

fn emit_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}
fn emit_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}

// ---- PPU シーン構築ヘルパー ----

/// パレット（BG 256 色 + OBJ 256 色）とタイルデータを VRAM に書き込む。
fn populate_ppu_tiles(ppu: &mut Ppu, solid_ratio_75: bool) {
    // BG / OBJ パレットに鮮やかなグラデーションを設定
    for i in 0..512usize {
        let color = if i == 0 {
            0x1482u16 // 暗い青バックドロップ
        } else {
            let r = ((i * 7) & 31) as u16;
            let g = ((i * 13 + 5) & 31) as u16;
            let b = ((i * 19 + 11) & 31) as u16;
            r | (g << 5) | (b << 10)
        };
        ppu.palette[i * 2] = color as u8;
        ppu.palette[i * 2 + 1] = (color >> 8) as u8;
    }

    // 4bpp BG タイル (char_base = 0x0000):
    // タイル 0 = 全透明、タイル 1..=15 = 柄付き
    for tile in 1..16usize {
        for y in 0..8usize {
            for xb in 0..4usize {
                let p0 = ((tile + y + xb * 2) % 15 + 1) as u8;
                let p1 = ((tile + y + xb * 2 + 1) % 15 + 1) as u8;
                ppu.vram[tile * 32 + y * 4 + xb] = p0 | (p1 << 4);
            }
        }
    }

    // 8bpp BG タイル (char_base = 0x4000, アフィン用):
    // タイル 0 = 全透明、タイル 1..=31 = 8bpp 柄
    for tile in 1..32usize {
        for y in 0..8usize {
            for x in 0..8usize {
                let c = ((tile * 7 + y * 5 + x * 3) % 255 + 1) as u8;
                ppu.vram[0x4000 + tile * 64 + y * 8 + x] = c;
            }
        }
    }

    // Screen base 24..27 (0xC000, 0xC800, 0xD000, 0xD800): テキスト BG マップ (4bpp)
    for bg in 0..4usize {
        let base = (24 + bg) * 0x800;
        for ty in 0..32usize {
            for tx in 0..32usize {
                let idx = ty * 32 + tx;
                let tile = if solid_ratio_75 {
                    if (tx + ty + bg) & 3 == 0 { ((tx ^ ty) & 7) + 1 } else { 0 }
                } else if bg == 0 {
                    // BG0 は前面レイヤーとして 50% 透明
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

    // Screen base 28..29 (0xE000, 0xE800): アフィン BG マップ (32x32 タイル = 256x256 px)
    for bg in 0..2usize {
        let base = (28 + bg) * 0x800;
        for ty in 0..32usize {
            for tx in 0..32usize {
                let tile = if (tx + ty + bg) % 5 == 0 { 0 } else { ((tx * 3 + ty + bg * 7) % 31 + 1) as u8 };
                ppu.vram[base + ty * 32 + tx] = tile;
            }
        }
    }

    // OBJ タイル (0x10000.., 4bpp): タイル 1..=16 に円形っぽい不透明パターン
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

/// OAM に通常 OBJ およびアフィン OBJ を配置する。
fn populate_oam(ppu: &mut Ppu, count: usize, affine_count: usize, semi_transparent: bool) {
    // まず全 128 個を非表示 (attr0 bit9 = 1, bit8 = 0) に初期化
    for i in 0..128usize {
        ppu.oam[i * 8] = 0;
        ppu.oam[i * 8 + 1] = 0x02;
    }

    // アフィン行列パラメータ 0..3 (回転・拡縮)
    let mats: [(i16, i16, i16, i16); 4] = [
        (0x00E0, 0x0060, -0x0060, 0x00E0), // 回転
        (0x00C0, 0x0000, 0x0000, 0x00C0),  // 拡大
        (0x0140, -0x0040, 0x0040, 0x0140), // 縮小+回転
        (0x0100, 0x0030, -0x0030, 0x0100), // 軽回転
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
        let mode_bits = if semi_transparent && (i & 3 == 0) { 1 << 10 } else { 0 };
        // 正方形 16x16 (shape=0, size=1)
        let attr0 = y | if is_affine { 0x0300 } else { 0 } | mode_bits;
        let attr1 = if is_affine {
            x | (((i & 3) as u16) << 9) | (1 << 14)
        } else {
            x | if i & 1 != 0 { 0x1000 } else { 0 } | (1 << 14)
        };
        let prio = ((i & 3) as u16) << 10;
        let pal = ((i & 15) as u16) << 12;
        let attr2 = ((i % 12 + 1) as u16) | prio | pal;

        let base = i * 8;
        ppu.oam[base] = attr0 as u8;
        ppu.oam[base + 1] = (attr0 >> 8) as u8;
        ppu.oam[base + 2] = attr1 as u8;
        ppu.oam[base + 3] = (attr1 >> 8) as u8;
        ppu.oam[base + 4] = attr2 as u8;
        ppu.oam[base + 5] = (attr2 >> 8) as u8;
    }
}

/// PPU 1 フレームを実行（16 サイクル刻みで step を呼び、現在の Gba::step 相当で駆動）
fn step_ppu_frames(ppu: &mut Ppu, frames: usize, step_cycles: u32) -> u64 {
    let mut hash = FNV_OFFSET;
    for f in 0..frames {
        // 毎フレーム BG0 スクロールを 1px ずつ進める
        ppu.write_io(0x10, (f & 0x1FF) as u16, 0xFFFF);
        loop {
            if ppu.step(step_cycles).frame_done {
                break;
            }
        }
        // 毎フレーム代表ピクセルを軽くハッシュ（ウィンドウ内側も含む）
        hash = fnv1a_u16(
            hash,
            &[
                ppu.framebuffer[0],
                ppu.framebuffer[WIDTH * 50 + 80],
                ppu.framebuffer[WIDTH * 80 + 120],
                ppu.framebuffer[WIDTH * 159 + 239],
            ],
        );
    }
    // 最終フレームは全 240x160 ピクセルをハッシュして完全一致を保証
    fnv1a_u16(hash, &ppu.framebuffer)
}

fn bench_ppu_mode0(
    num_bgs: usize,
    obj_count: usize,
    with_blend_win: bool,
    solid_ratio_75: bool,
    frames: usize,
) -> u64 {
    let mut ppu = Ppu::new();
    populate_ppu_tiles(&mut ppu, solid_ratio_75);
    if obj_count > 0 {
        populate_oam(&mut ppu, obj_count, 0, with_blend_win);
    }

    let mut dispcnt = 0x0040u16; // Mode 0, 1D OBJ mapping
    for bg in 0..num_bgs {
        dispcnt |= 0x0100 << bg;
        // prio = bg, char_base = 0, screen_base = 24 + bg, 4bpp, 256x256
        ppu.write_io(0x08 + bg * 2, (bg as u16) | (((24 + bg) as u16) << 8), 0xFFFF);
        ppu.write_io(0x10 + bg * 4, (bg * 13 + 3) as u16, 0xFFFF);
        ppu.write_io(0x12 + bg * 4, (bg * 7 + 5) as u16, 0xFFFF);
    }
    if obj_count > 0 {
        dispcnt |= 0x1000;
    }
    if with_blend_win {
        dispcnt |= 0x6000; // WIN0 + WIN1
        ppu.write_io(0x40, (20 << 8) | 220, 0xFFFF); // WIN0H
        ppu.write_io(0x44, (16 << 8) | 144, 0xFFFF); // WIN0V
        ppu.write_io(0x42, (60 << 8) | 180, 0xFFFF); // WIN1H
        ppu.write_io(0x46, (40 << 8) | 120, 0xFFFF); // WIN1V
        ppu.write_io(0x48, 0x3F3F, 0xFFFF); // WININ: 全レイヤー + ブレンド有効
        ppu.write_io(0x4A, 0x001F, 0xFFFF); // WINOUT: ブレンドなし
        // BLDCNT: alpha blend (mode 1), 1st=BG0|BG1|OBJ, 2nd=BG2|BG3|BD
        ppu.write_io(0x50, 0x0053 | 0x2C00, 0xFFFF);
        ppu.write_io(0x52, 0x080A, 0xFFFF); // EVA=10, EVB=8
    }
    ppu.write_io(0x00, dispcnt, 0xFFFF);
    step_ppu_frames(&mut ppu, frames, 16)
}

fn bench_ppu_mode2_affine(frames: usize) -> u64 {
    let mut ppu = Ppu::new();
    populate_ppu_tiles(&mut ppu, false);
    populate_oam(&mut ppu, 16, 4, false);

    // Mode 2 + BG2 + BG3 + OBJ (1D mapping)
    ppu.write_io(0x00, 0x1C42, 0xFFFF);
    // BG2: prio=0, char_base=1 (0x4000), screen_base=28, wrap=1, size=1 (256x256)
    ppu.write_io(0x0C, 0x6004 | (28 << 8), 0xFFFF);
    // BG3: prio=1, char_base=1 (0x4000), screen_base=29, wrap=0, size=1 (256x256)
    ppu.write_io(0x0E, 0x4005 | (29 << 8), 0xFFFF);

    // BG2 アフィンパラメータ (回転 + 拡縮)
    ppu.write_io(0x20, 0x00E0, 0xFFFF); // PA
    ppu.write_io(0x22, 0x0060, 0xFFFF); // PB
    ppu.write_io(0x24, (-0x0060i16) as u16, 0xFFFF); // PC
    ppu.write_io(0x26, 0x00E0, 0xFFFF); // PD
    ppu.write_io(0x28, 0x2000, 0xFFFF); // X_L
    ppu.write_io(0x2A, 0x0000, 0xFFFF); // X_H
    ppu.write_io(0x2C, 0x1000, 0xFFFF); // Y_L
    ppu.write_io(0x2E, 0x0000, 0xFFFF); // Y_H

    // BG3 アフィンパラメータ
    ppu.write_io(0x30, 0x0120, 0xFFFF);
    ppu.write_io(0x32, (-0x0040i16) as u16, 0xFFFF);
    ppu.write_io(0x34, 0x0040, 0xFFFF);
    ppu.write_io(0x36, 0x0120, 0xFFFF);
    ppu.write_io(0x38, 0x0000, 0xFFFF);
    ppu.write_io(0x3A, 0x0000, 0xFFFF);
    ppu.write_io(0x3C, 0x0000, 0xFFFF);
    ppu.write_io(0x3E, 0x0000, 0xFFFF);

    step_ppu_frames(&mut ppu, frames, 16)
}

fn bench_ppu_mode3(obj_count: usize, frames: usize) -> u64 {
    let mut ppu = Ppu::new();
    populate_ppu_tiles(&mut ppu, false);
    // 240x160 RGB555 ビットマップで VRAM を埋める
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let r = (x * 31 / WIDTH) as u16;
            let g = (y * 31 / HEIGHT) as u16;
            let b = (((x + y) * 31) / (WIDTH + HEIGHT)) as u16;
            let c = r | (g << 5) | (b << 10);
            let off = (y * WIDTH + x) * 2;
            ppu.vram[off] = c as u8;
            ppu.vram[off + 1] = (c >> 8) as u8;
        }
    }
    if obj_count > 0 {
        populate_oam(&mut ppu, obj_count, 0, false);
    }
    let dispcnt = 0x0443 | if obj_count > 0 { 0x1000 } else { 0 };
    ppu.write_io(0x00, dispcnt, 0xFFFF);
    step_ppu_frames(&mut ppu, frames, 16)
}

// ---- CPU 単体ワークロード ----

/// Thumb ROM ワークロードを構築:
/// サブルーチン呼び出し (BL/PUSH/POP) + IWRAM 配列読み書き (LDR/STR) + ALU/シフト + 条件分岐
fn build_thumb_cpu_rom() -> Vec<u8> {
    let mut rom = Vec::with_capacity(0x400);
    // 0x0800_0000: ARM -> Thumb トランポリン
    // ADD r0, pc, #1 -> r0 = 0x0800_0009; BX r0
    emit_u32(&mut rom, 0xE28F_0001);
    emit_u32(&mut rom, 0xE12F_FF10);

    // 0x0800_0008 (Thumb): 初期化
    // r4 = IWRAM (0x0300_0000), r5 = seed (0x1234_5678), r6 = index mask (0x3C)
    let ldr_iwram_pos = rom.len();
    emit_u16(&mut rom, 0); // placeholder: LDR r4, [pc, #...]
    let ldr_seed_pos = rom.len();
    emit_u16(&mut rom, 0); // placeholder: LDR r5, [pc, #...]
    emit_u16(&mut rom, t_mov_imm(6, 0x3C)); // r6 = 60 (16 words byte mask)
    emit_u16(&mut rom, t_mov_imm(7, 0)); // r7 = offset = 0

    // main_loop:
    let main_loop = rom.len();
    // 16 回の内ループ: ALU + IWRAM 配列読み書き + シフト + 乗算
    emit_u16(&mut rom, t_mov_imm(3, 16));
    let inner_loop = rom.len();
    emit_u16(&mut rom, t_ldr_reg(0, 4, 7)); // r0 = iwram[r7]
    emit_u16(&mut rom, t_add_reg(0, 0, 5)); // r0 += r5
    emit_u16(&mut rom, t_lsl_imm(1, 0, 3)); // r1 = r0 << 3
    emit_u16(&mut rom, t_lsr_imm(2, 0, 5)); // r2 = r0 >> 5
    emit_u16(&mut rom, t_alu(0x1, 1, 2)); // r1 ^= r2
    emit_u16(&mut rom, t_add_imm8(1, 0x5B)); // r1 += 0x5B
    emit_u16(&mut rom, t_alu(0x1, 5, 1)); // r5 ^= r1
    emit_u16(&mut rom, t_str_reg(5, 4, 7)); // iwram[r7] = r5
    emit_u16(&mut rom, t_add_imm8(7, 4)); // r7 += 4
    emit_u16(&mut rom, t_alu(0x0, 7, 6)); // r7 &= 0x3C
    emit_u16(&mut rom, t_sub_imm3(3, 3, 1)); // r3 -= 1
    let bne_pos = rom.len();
    emit_u16(&mut rom, t_bcond(0x1, bne_pos, inner_loop)); // BNE inner_loop

    // サブルーチン呼び出し (BL helper)
    let bl_pos = rom.len();
    emit_u16(&mut rom, 0);
    emit_u16(&mut rom, 0);
    // B main_loop
    let b_pos = rom.len();
    emit_u16(&mut rom, t_b(b_pos, main_loop));

    // helper (Thumb): PUSH {r1-r3, lr}; MUL/EOR/ADD; POP {r1-r3, pc}
    let helper_pos = rom.len();
    emit_u16(&mut rom, t_push(0b0000_1110, true));
    emit_u16(&mut rom, t_ldr_imm(1, 4, 0)); // r1 = iwram[0]
    emit_u16(&mut rom, t_ldr_imm(2, 4, 1)); // r2 = iwram[4]
    emit_u16(&mut rom, t_add_imm8(1, 13));
    emit_u16(&mut rom, t_alu(0xD, 1, 2)); // MUL r1, r2
    emit_u16(&mut rom, t_alu(0x1, 5, 1)); // EOR r5, r1
    emit_u16(&mut rom, t_str_imm(5, 4, 2)); // iwram[8] = r5
    emit_u16(&mut rom, t_pop(0b0000_1110, true));

    // リテラルプール (4 バイトアライン)
    while rom.len() & 3 != 0 {
        emit_u16(&mut rom, 0x46C0); // NOP (MOV r8, r8)
    }
    let pool_iwram = rom.len();
    emit_u32(&mut rom, IWRAM + 0x100);
    let pool_seed = rom.len();
    emit_u32(&mut rom, 0x1234_5678);

    // パッチ適用
    let patch_ldr_pc = |rom: &mut [u8], instr_pos: usize, rd: u16, target: usize| {
        let base = (instr_pos + 4) & !2;
        let word_off = ((target - base) / 4) as u16;
        let op = t_ldr_pc(rd, word_off);
        rom[instr_pos..instr_pos + 2].copy_from_slice(&op.to_le_bytes());
    };
    patch_ldr_pc(&mut rom, ldr_iwram_pos, 4, pool_iwram);
    patch_ldr_pc(&mut rom, ldr_seed_pos, 5, pool_seed);

    let bl_ops = t_bl(bl_pos, helper_pos);
    rom[bl_pos..bl_pos + 2].copy_from_slice(&bl_ops[0].to_le_bytes());
    rom[bl_pos + 2..bl_pos + 4].copy_from_slice(&bl_ops[1].to_le_bytes());

    rom
}

/// ARM IWRAM ワークロードを IWRAM に書き込む:
/// データ処理 (シフト付), MUL/MLA, LDR/STR, LDMIA/STMIA, 条件実行, B
fn install_arm_iwram_kernel(bus: &mut Bus, base: u32) {
    // r0 = src (IWRAM + 0x200), r1 = dst (IWRAM + 0x300), r2 = acc, r3 = counter
    let code: &[u32] = &[
        // 初期化:
        0xE3A0_0403, // 0x00: MOV r0, #0x03000000
        0xE280_0C02, // 0x04: ADD r0, r0, #0x200 (src)
        0xE280_1C01, // 0x08: ADD r1, r0, #0x100 (dst)
        0xE3A0_2037, // 0x0C: MOV r2, #0x37 (acc)
        0xE3A0_901D, // 0x10: MOV r9, #29 (乗算係数)
        // outer_loop (offset 0x14):
        0xE3A0_3010, // 0x14: MOV r3, #16
        0xE1A0_A000, // 0x18: MOV r10, r0 (cur_src)
        0xE1A0_B001, // 0x1C: MOV r11, r1 (cur_dst)
        // inner_loop (offset 0x20):
        0xE8BA_00F0, // 0x20: LDMIA r10!, {r4-r7}
        0xE084_4185, // 0x24: ADD r4, r4, r5, LSL #3
        0xE026_62A7, // 0x28: EOR r6, r6, r7, LSR #5
        0xE022_2994, // 0x2C: MLA r2, r4, r9, r2
        0xE085_5002, // 0x30: ADD r5, r5, r2
        0xE027_7006, // 0x34: EOR r7, r7, r6
        0xE312_0001, // 0x38: TST r2, #1
        0x1284_400D, // 0x3C: ADDNE r4, r4, #13 (条件実行: 非成立あり)
        0x0245_5007, // 0x40: SUBEQ r5, r5, #7  (条件実行)
        0xE8AB_00F0, // 0x44: STMIA r11!, {r4-r7}
        0xE59A_8000, // 0x48: LDR r8, [r10]
        0xE082_2008, // 0x4C: ADD r2, r2, r8
        0xE58B_2000, // 0x50: STR r2, [r11]
        0xE253_3001, // 0x54: SUBS r3, r3, #1
        0x1AFF_FFF0, // 0x58: BNE inner_loop (pc=0x60 -> target=0x20: diff=-0x40 = -16 words = 0xFFFFF0)
        // src と dst を少し混ぜて outer_loop へ戻る
        0xE580_2000, // 0x5C: STR r2, [r0]
        0xEAFF_FFEB, // 0x60: B outer_loop (pc=0x68 -> target=0x14: diff=-0x54 = -21 words = 0xFFFFEB)
    ];
    for (i, &op) in code.iter().enumerate() {
        bus.write32(base + (i as u32) * 4, op);
    }
    // src バッファ初期化
    for i in 0..80u32 {
        bus.write32(IWRAM + 0x200 + i * 4, 0x1020_3040u32.wrapping_add(i.wrapping_mul(0x0103_0507)));
    }
}

fn bench_cpu_thumb_only(cycles_budget: u32) -> (u64, u64) {
    let rom = build_thumb_cpu_rom();
    let mut cpu = Cpu::new();
    let mut bus = Bus::new(rom, None);
    cpu.hle_bios = true;
    cpu.apply_post_bios_state();
    // 最初の 2 命令 (ARM->Thumb 切替) を済ませる
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    debug_assert!(cpu.thumb());

    let mut total_cycles = 0u32;
    let mut insns = 0u64;
    while total_cycles < cycles_budget {
        total_cycles += cpu.step(&mut bus);
        insns += 1;
    }
    let mut h = fnv1a_u32(FNV_OFFSET, &cpu.regs);
    h = fnv1a_u32(h, &[cpu.cpsr, bus.read32(IWRAM + 0x100), bus.read32(IWRAM + 0x108)]);
    (h, insns)
}

fn bench_cpu_arm_only(cycles_budget: u32) -> (u64, u64) {
    let mut cpu = Cpu::new();
    let mut bus = Bus::new(vec![], None);
    cpu.hle_bios = true;
    cpu.apply_post_bios_state();
    install_arm_iwram_kernel(&mut bus, IWRAM);
    cpu.regs[15] = IWRAM;
    cpu.cpsr &= !FLAG_T;

    let mut total_cycles = 0u32;
    let mut insns = 0u64;
    while total_cycles < cycles_budget {
        total_cycles += cpu.step(&mut bus);
        insns += 1;
    }
    let mut h = fnv1a_u32(FNV_OFFSET, &cpu.regs);
    h = fnv1a_u32(h, &[cpu.cpsr, bus.read32(IWRAM + 0x300), bus.read32(IWRAM + 0x310)]);
    (h, insns)
}

// ---- フルフレーム統合ワークロード ----

/// 実ゲーム風のフルフレーム ROM:
/// - Thumb ROM で毎フレーム一定量のゲームロジック（ALU + IWRAM 配列更新 + OAM X 更新）を実行
/// - `with_halt == true` の場合: ロジック完了後に `SWI 5 (VBlankIntrWait)` で待機
///   （HLE VBlank IRQ ハンドラが IF ack + BIOS_IRQ_FLAGS 設定 + フレームカウンタ加算）
/// - `with_halt == false` の場合: HALT せずフル稼働でループし続ける
fn build_full_frame_thumb_rom(with_halt: bool) -> Vec<u8> {
    let mut rom = Vec::with_capacity(0x400);
    // 0x0800_0000: ARM -> Thumb トランポリン
    emit_u32(&mut rom, 0xE28F_0001);
    emit_u32(&mut rom, 0xE12F_FF10);

    // Thumb 初期化
    let ldr_iwram = rom.len();
    emit_u16(&mut rom, 0); // LDR r4, [pc, ...] -> IWRAM + 0x200
    let ldr_io = rom.len();
    emit_u16(&mut rom, 0); // LDR r5, [pc, ...] -> 0x0400_0000
    emit_u16(&mut rom, t_mov_imm(6, 1)); // r6 = frame scroll counter

    // frame_loop:
    let frame_loop = rom.len();
    // 毎フレーム約 400 イテレーション (~5,000 命令 ≈ 20,000 サイクル) のゲームロジック模擬
    emit_u16(&mut rom, t_mov_imm(3, 250));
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
    let bne_logic = rom.len();
    emit_u16(&mut rom, t_bcond(0x1, bne_logic, logic_loop));

    // BG0HOFS (0x0400_0010) を更新
    emit_u16(&mut rom, t_add_imm8(6, 1));
    emit_u16(&mut rom, t_strh_imm(6, 5, 8)); // [0x0400_0000 + 16] = r6

    if with_halt {
        // SWI 5 (VBlankIntrWait)
        emit_u16(&mut rom, t_swi(0x05));
    }
    let b_frame = rom.len();
    emit_u16(&mut rom, t_b(b_frame, frame_loop));

    while rom.len() & 3 != 0 {
        emit_u16(&mut rom, 0x46C0);
    }
    let pool_iwram = rom.len();
    emit_u32(&mut rom, IWRAM + 0x200);
    let pool_io = rom.len();
    emit_u32(&mut rom, 0x0400_0000);

    let patch_ldr_pc = |rom: &mut [u8], instr_pos: usize, rd: u16, target: usize| {
        let base = (instr_pos + 4) & !2;
        let word_off = ((target - base) / 4) as u16;
        let op = t_ldr_pc(rd, word_off);
        rom[instr_pos..instr_pos + 2].copy_from_slice(&op.to_le_bytes());
    };
    patch_ldr_pc(&mut rom, ldr_iwram, 4, pool_iwram);
    patch_ldr_pc(&mut rom, ldr_io, 5, pool_io);
    rom
}

/// HLE IRQ ハンドラ (ARM コード) を IWRAM に配置して `[0x0300_7FFC]` に登録する。
/// VBlank / Timer0 割り込みを受け取り、IF ack + BIOS_IRQ_FLAGS |= flags + カウンタ加算を行う。
fn install_hle_irq_handler(gba: &mut Gba) {
    let handler = IWRAM + 0x100;
    gba.bus.write32(0x0300_7FFC, handler);
    // r0 = 0x0400_0000 (HLE BIOS 呼び出し規約)
    let code: &[u32] = &[
        0xE280_1C02, // ADD r1, r0, #0x200 (0x0400_0200)
        0xE1D1_20B2, // LDRH r2, [r1, #2]  (IF)
        0xE1C1_20B2, // STRH r2, [r1, #2]  (IF ack)
        0xE3A0_3403, // MOV r3, #0x0300_0000
        0xE383_3C7F, // ORR r3, r3, #0x7F00
        0xE383_30F8, // ORR r3, r3, #0xF8  (0x0300_7FF8 = BIOS_IRQ_FLAGS)
        0xE1D3_C0B0, // LDRH r12, [r3]
        0xE18C_C002, // ORR r12, r12, r2
        0xE1C3_C0B0, // STRH r12, [r3]
        // ハンドラ呼び出しカウンタ (IWRAM + 0x180)++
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

fn bench_full_thumb_mode0(with_halt: bool, frames: usize) -> u64 {
    let rom = build_full_frame_thumb_rom(with_halt);
    let mut gba = Gba::new(rom, None);
    populate_ppu_tiles(&mut gba.bus.ppu, false);
    populate_oam(&mut gba.bus.ppu, 32, 0, false);

    // Mode 0 + BG0 + BG1 + OBJ (1D)
    gba.bus.write16(0x0400_0000, 0x1340);
    gba.bus.write16(0x0400_0008, 24 << 8); // BG0
    gba.bus.write16(0x0400_000A, 1 | (25 << 8)); // BG1
    gba.bus.write16(0x0400_0014, 7); // BG1HOFS

    if with_halt {
        install_hle_irq_handler(&mut gba);
        // DISPSTAT: VBlank IRQ 有効
        gba.bus.write16(0x0400_0004, 0x0008);
        // Timer0: プリスケーラ 64, リロード 0xF000 (約 262,144 サイクルに 1 回 IRQ)
        gba.bus.write16(0x0400_0100, 0xF000);
        gba.bus.write16(0x0400_0102, 0x00C1);
        // HBlank DMA (DMA0: IWRAM+0x400 の 1 halfword を BG1HOFS へ毎 HBlank 転送)
        gba.bus.write16(IWRAM + 0x400, 11);
        gba.bus.write32(0x0400_00B0, IWRAM + 0x400); // SAD
        gba.bus.write32(0x0400_00B4, 0x0400_0014); // DAD = BG1HOFS
        gba.bus.write16(0x0400_00B8, 1); // count = 1
        gba.bus.write16(0x0400_00BA, 0xA240); // Enable + HBlank(2) + Repeat + dst=fixed + 16bit
        // IE: VBlank (0x01) + Timer0 (0x08), IME = 1
        gba.bus.write16(0x0400_0200, 0x0009);
        gba.bus.write16(0x0400_0208, 1);
    }

    for _ in 0..frames {
        gba.run_frame();
    }

    let irq_count = gba.bus.read32(IWRAM + 0x180);
    if with_halt {
        assert!(
            irq_count >= frames as u32,
            "expected VBlank+Timer IRQs (>= {frames}), got {irq_count}"
        );
    }
    let mut hash = fnv1a_u16(FNV_OFFSET, gba.framebuffer());
    hash = fnv1a_u32(hash, &gba.cpu.regs);
    hash = fnv1a_u32(hash, &[irq_count, gba.bus.read32(IWRAM + 0x200)]);
    hash
}

fn bench_full_arm_mode2_busy(frames: usize) -> u64 {
    let mut gba = Gba::new(vec![], None);
    install_arm_iwram_kernel(&mut gba.bus, IWRAM);
    gba.cpu.regs[15] = IWRAM;

    populate_ppu_tiles(&mut gba.bus.ppu, false);
    populate_oam(&mut gba.bus.ppu, 16, 4, false);
    gba.bus.write16(0x0400_0000, 0x1C42); // Mode 2 + BG2 + BG3 + OBJ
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

    for _ in 0..frames {
        gba.run_frame();
    }

    let mut hash = fnv1a_u16(FNV_OFFSET, gba.framebuffer());
    hash = fnv1a_u32(hash, &gba.cpu.regs);
    hash = fnv1a_u32(hash, &[gba.bus.read32(IWRAM + 0x300)]);
    hash
}

fn run_bench<F: FnMut() -> u64>(label: &str, frames: usize, rounds: usize, mut f: F) {
    // ウォームアップ + チェックサム取得
    let checksum = black_box(f());
    let mut ts = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let t0 = Instant::now();
        let h = black_box(f());
        debug_assert_eq!(h, checksum, "non-deterministic benchmark output for {label}");
        ts.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    ts.sort_by(|a, b| a.total_cmp(b));
    let med_ms = ts[rounds / 2];
    let fps = frames as f64 / (med_ms / 1000.0);
    println!("{label:<48} | {med_ms:8.2} ms | {fps:8.1} fps | {checksum:016x}");
}

fn run_cpu_bench<F: FnMut() -> (u64, u64)>(
    label: &str,
    frames_eq: usize,
    rounds: usize,
    mut f: F,
) {
    let (checksum, insns) = black_box(f());
    let mut ts = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let t0 = Instant::now();
        let (h, _) = black_box(f());
        debug_assert_eq!(h, checksum, "non-deterministic CPU benchmark output for {label}");
        ts.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    ts.sort_by(|a, b| a.total_cmp(b));
    let med_ms = ts[rounds / 2];
    let fps = frames_eq as f64 / (med_ms / 1000.0);
    let mips = (insns as f64 / 1e6) / (med_ms / 1000.0);
    println!(
        "{label:<48} | {med_ms:8.2} ms | {fps:8.1} fps | {mips:5.1} MIPS | {checksum:016x}"
    );
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(7)
        .max(1);

    println!("=== Struct Sizes (stack footprint, excluding heap Box/Vec) ===");
    println!("Cpu : {:5} B", std::mem::size_of::<Cpu>());
    println!("Ppu : {:5} B  (heap: VRAM 96KB + Pal 1KB + OAM 1KB + FB 76.8KB = 174.8KB)", std::mem::size_of::<Ppu>());
    println!("Bus : {:5} B  (heap: EWRAM 256KB + IWRAM 32KB + SRAM 64KB + Ppu = 526.8KB + ROM)", std::mem::size_of::<Bus>());
    println!("Gba : {:5} B", std::mem::size_of::<Gba>());
    println!();

    println!("=== CPU Benchmarks (median of {rounds} rounds, 1 frame = {CYCLES_PER_FRAME} cyc) ===");
    run_cpu_bench("CPU Thumb ROM (ALU+IWRAM+BL, 200f eq)", 200, rounds, || {
        bench_cpu_thumb_only(CYCLES_PER_FRAME * 200)
    });
    run_cpu_bench("CPU ARM IWRAM (ALU+MUL+LDM/STM, 200f eq)", 200, rounds, || {
        bench_cpu_arm_only(CYCLES_PER_FRAME * 200)
    });
    println!();

    println!("=== PPU Benchmarks (median of {rounds} rounds) ===");
    run_bench("PPU Mode0 (2BG, 75% empty, 0 OBJ, 300f)", 300, rounds, || {
        bench_ppu_mode0(2, 0, false, true, 300)
    });
    run_bench("PPU Mode0 (2BG, dense, 32 OBJ, no fx, 300f)", 300, rounds, || {
        bench_ppu_mode0(2, 32, false, false, 300)
    });
    run_bench("PPU Mode0 (4BG, dense, 32 OBJ, blend+win, 300f)", 300, rounds, || {
        bench_ppu_mode0(4, 32, true, false, 300)
    });
    run_bench("PPU Mode2 (2 Affine BG + 16 OBJ/4 aff, 300f)", 300, rounds, || {
        bench_ppu_mode2_affine(300)
    });
    run_bench("PPU Mode3 (240x160 16bpp + 16 OBJ, 300f)", 300, rounds, || {
        bench_ppu_mode3(16, 300)
    });
    println!();

    println!("=== Full Frame Benchmarks (median of {rounds} rounds) ===");
    run_bench("Full Thumb+Mode0 (HALT+IRQ+DMA+Timer, 300f)", 300, rounds, || {
        bench_full_thumb_mode0(true, 300)
    });
    run_bench("Full Thumb+Mode0 (100% busy CPU, 200f)", 200, rounds, || {
        bench_full_thumb_mode0(false, 200)
    });
    run_bench("Full ARM+Mode2 Affine (100% busy CPU, 200f)", 200, rounds, || {
        bench_full_arm_mode2_busy(200)
    });
}
