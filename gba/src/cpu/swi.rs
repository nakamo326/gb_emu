//! HLE BIOS: 実 BIOS 非搭載時の SWI 実装。
//!
//! 未実装の SWI は no-op（SoundDriver 系、MultiBoot 等）。市販ゲームのサウンドドライバは
//! ROM 側にあり、BIOS の音の関数では SoundBias と MidiKey2Freq だけを使う。IntrWait 系は BIOS 割り込みフラグ (0x03007FF8) の
//! 規約に従う: ユーザーハンドラがフラグを立て、ここで照合・クリアする。

use super::{Cpu, IntrWait};
use crate::bus::Bus;
use core::f64::consts::{PI, TAU};

/// BIOS 割り込みフラグのミラーアドレス（IWRAM 終端 - 8）
pub const BIOS_IRQ_FLAGS: u32 = 0x0300_7FF8;

/// SWI の入口と出口にかかる時間 (mGBA の bios.c)
const SWI_CYCLES: u32 = 45;

pub(super) fn execute(cpu: &mut Cpu, bus: &mut Bus, num: u32) {
    match num {
        // 待つだけの関数と、戻らない関数
        0x00 => return soft_reset(cpu, bus),
        0x02 | 0x03 => {
            cpu.halted = true; // Halt / Stop
            bus.batch.stop();
            return;
        }
        0x04 => return intr_wait(cpu, bus, cpu.regs[0] != 0, cpu.regs[1] as u16),
        0x05 => return intr_wait(cpu, bus, true, 1), // VBlankIntrWait
        _ => {}
    }
    let cycles = run(cpu, bus, num);
    cpu.spend(bus, SWI_CYCLES + cycles);
}

/// 関数を実行し、かかる時間を返す。
///
/// 時間は概算。Div と LZ77 は mGBA の bios.c、CpuSet と CpuFastSet は hle-bios.s のループに合わせ、
/// ほかは同じ作りのループとして 1 単位あたりの命令数を見積もった。
fn run(cpu: &mut Cpu, bus: &mut Bus, num: u32) -> u32 {
    match num {
        0x01 => return register_ram_reset(cpu, bus),
        0x06 => return div(cpu, cpu.regs[0] as i32, cpu.regs[1] as i32),
        0x07 => return div(cpu, cpu.regs[1] as i32, cpu.regs[0] as i32), // DivArm
        0x0B => return cpu_set(cpu, bus),
        0x0C => return cpu_fast_set(cpu, bus),
        0x0E => return bg_affine_set(cpu, bus),
        0x0F => return obj_affine_set(cpu, bus),
        0x10 => return bit_unpack(cpu, bus),
        0x11 => return lz77(cpu, bus, false),
        0x12 => return lz77(cpu, bus, true),
        0x13 => return huff_uncomp(cpu, bus),
        0x14 => return rl_uncomp(cpu, bus, false),
        0x15 => return rl_uncomp(cpu, bus, true),
        0x16 => return diff8_unfilter(cpu, bus, false),
        0x17 => return diff8_unfilter(cpu, bus, true),
        0x18 => return diff16_unfilter(cpu, bus),
        0x08 => {
            cpu.regs[0] = isqrt(cpu.regs[0]);
            return 200;
        }
        0x09 => {
            // ArcTan: 入力 1.14 固定小数点、出力 ±0x4000 = ±π/2
            let t = cpu.regs[0] as i16 as f64 / 16384.0;
            cpu.regs[0] = (libm::atan(t) / PI * 32768.0) as i32 as u32 & 0xFFFF;
        }
        0x0A => {
            // ArcTan2: 出力 0..0xFFFF = 0..2π
            let x = cpu.regs[0] as i16 as f64;
            let y = cpu.regs[1] as i16 as f64;
            let theta = libm::atan2(y, x);
            cpu.regs[0] = ((theta / TAU * 65536.0) as i32 as u32) & 0xFFFF;
        }
        0x0D => cpu.regs[0] = 0xBAAE_187F, // GetBiosChecksum (AGB の既知値)
        0x19 => {
            // SoundBias: レベルだけを変え、上位ビット（分解能）は残す
            let level = if cpu.regs[0] != 0 { 0x200 } else { 0 };
            let val = bus.read16(0x0400_0088) & 0xFC00 | level;
            bus.write16(0x0400_0088, val);
        }
        0x1F => midi_key_to_freq(cpu, bus),
        _ => return 0,
    }
    // 決まった手順の短い計算
    50
}

fn soft_reset(cpu: &mut Cpu, bus: &mut Bus) {
    // リターンアドレスフラグ (0x03007FFA): 0 なら ROM、それ以外は EWRAM へ
    let flag = bus.read8(0x0300_7FFA);
    for a in (0x0300_7E00..0x0300_8000u32).step_by(4) {
        bus.write32(a, 0);
    }
    cpu.apply_post_bios_state();
    for r in 0..13 {
        cpu.regs[r] = 0;
    }
    cpu.regs[14] = 0;
    cpu.regs[15] = if flag == 0 { 0x0800_0000 } else { 0x0200_0000 };
    cpu.extra_cycles |= super::BRANCHED;
    bus.batch.stop();
}

fn register_ram_reset(cpu: &mut Cpu, bus: &mut Bus) -> u32 {
    let flags = cpu.regs[0];
    let mut cycles = 0;
    if flags & 0x01 != 0 {
        cycles += 0x1_0000 * (1 + bus.timing.sequential(4, 0x0200_0000));
        bus.ewram_mut().fill(0);
    }
    if flags & 0x02 != 0 {
        cycles += 0x1F80 * (1 + bus.timing.sequential(4, 0x0300_0000));
        // IWRAM はスタック等が使う終端 0x200 バイトを残してクリア
        let iwram = bus.iwram_mut();
        let end = iwram.len() - 0x200;
        iwram[..end].fill(0);
    }
    if flags & 0x04 != 0 {
        cycles += 0x100 * (1 + bus.timing.sequential(4, 0x0500_0000));
        bus.ppu.clear_palette();
    }
    if flags & 0x08 != 0 {
        cycles += 0x6000 * (1 + bus.timing.sequential(4, 0x0600_0000));
        bus.ppu.vram.fill(0);
    }
    if flags & 0x10 != 0 {
        cycles += 0x100 * (1 + bus.timing.sequential(4, 0x0700_0000));
        bus.ppu.oam.fill(0);
    }
    // SIO のリセット (bit5) は、SIO がないので何もしない
    const IO: u32 = 0x0400_0000;
    // DISPCNT はフラグによらず強制ブランクになる
    bus.write16(IO, 0x0080);
    if flags & 0x40 != 0 {
        for off in (0x60..0x86).step_by(2) {
            bus.write16(IO + off, 0);
        }
        bus.write16(IO + 0x88, 0x200);
    }
    if flags & 0x80 != 0 {
        for off in (0x04..0x56).chain(0xB0..0xE0).chain(0x100..0x110).step_by(2) {
            // 回転拡縮の PA と PD は等倍に戻る
            let val = if matches!(off, 0x20 | 0x26 | 0x30 | 0x36) { 0x100 } else { 0 };
            bus.write16(IO + off, val);
        }
        bus.write16(IO + 0x200, 0);
        bus.write16(IO + 0x202, 0xFFFF);
        bus.write16(IO + 0x204, 0);
        bus.write16(IO + 0x208, 0);
    }
    cycles
}

fn intr_wait(cpu: &mut Cpu, bus: &mut Bus, discard_old: bool, mask: u16) {
    // BIOS 実装と同じく IME を強制的に有効化する
    bus.ime = true;
    bus.batch.stop();
    let flags = bus.read16(BIOS_IRQ_FLAGS);
    if !discard_old && flags & mask != 0 {
        bus.write16(BIOS_IRQ_FLAGS, flags & !mask);
        return;
    }
    if discard_old {
        bus.write16(BIOS_IRQ_FLAGS, flags & !mask);
    }
    // ここではまだ、この命令の次の番地になっていない
    let size = if cpu.thumb() { 2 } else { 4 };
    cpu.intr_wait = Some(IntrWait { mask, resume: cpu.regs[15].wrapping_sub(size) });
    cpu.halted = true;
}

/// r0 = WaveData（+4 に基準の周波数）、r1 = キー、r2 = 半音の 1/256。
/// キー 180 で WaveData の値そのものになり、1 オクターブ下がるごとに半分になる
fn midi_key_to_freq(cpu: &mut Cpu, bus: &mut Bus) {
    let base = bus.read32(cpu.regs[0].wrapping_add(4)) as f64;
    let key = (cpu.regs[1] & 0xFF) as f64 + (cpu.regs[2] & 0xFF) as f64 / 256.0;
    cpu.regs[0] = (base * libm::exp2((key - 180.0) / 12.0)) as u32;
}

fn div(cpu: &mut Cpu, num: i32, den: i32) -> u32 {
    if den == 0 {
        // 実 BIOS はハング相当。ゼロ除算 panic を避けるだけの安全弁
        cpu.regs[0] = if num < 0 { u32::MAX } else { 1 };
        cpu.regs[1] = num as u32;
        cpu.regs[3] = 1;
        return 24;
    }
    let q = num.wrapping_div(den);
    cpu.regs[0] = q as u32;
    cpu.regs[1] = num.wrapping_rem(den) as u32;
    cpu.regs[3] = q.wrapping_abs() as u32;
    // 商の桁数だけ回る
    let loops = (den.unsigned_abs().leading_zeros() as i32 - num.unsigned_abs().leading_zeros() as i32).max(1);
    11 + 13 * loops as u32
}

fn isqrt(x: u32) -> u32 {
    let mut r = libm::sqrt(x as f64) as u32;
    while (r as u64) * (r as u64) > x as u64 {
        r -= 1;
    }
    while ((r + 1) as u64) * ((r + 1) as u64) <= x as u64 {
        r += 1;
    }
    r
}

fn cpu_set(cpu: &mut Cpu, bus: &mut Bus) -> u32 {
    let mut src = cpu.regs[0];
    let mut dst = cpu.regs[1];
    let cnt = cpu.regs[2];
    let count = cnt & 0x1F_FFFF;
    let fill = cnt & 1 << 24 != 0;
    let unit = if cnt & 1 << 26 != 0 { 4 } else { 2 };
    let load = if fill { 0 } else { 2 + bus.timing.first(unit, src) };
    let cycles = count * (5 + load + bus.timing.first(unit, dst));
    if unit == 4 {
        let fill_val = bus.read32(src);
        for _ in 0..count {
            let v = if fill {
                fill_val
            } else {
                let v = bus.read32(src);
                src = src.wrapping_add(4);
                v
            };
            bus.write32(dst, v);
            dst = dst.wrapping_add(4);
        }
    } else {
        let fill_val = bus.read16(src);
        for _ in 0..count {
            let v = if fill {
                fill_val
            } else {
                let v = bus.read16(src);
                src = src.wrapping_add(2);
                v
            };
            bus.write16(dst, v);
            dst = dst.wrapping_add(2);
        }
    }
    cycles
}

fn cpu_fast_set(cpu: &mut Cpu, bus: &mut Bus) -> u32 {
    let mut src = cpu.regs[0];
    let mut dst = cpu.regs[1];
    let cnt = cpu.regs[2];
    // 常に 32bit、8 ワード単位に切り上げ
    let count = (cnt & 0x1F_FFFF).next_multiple_of(8);
    let fill = cnt & 1 << 24 != 0;
    let load = if fill { 0 } else { 2 + bus.timing.sequential(4, src) * 8 };
    let cycles = count / 8 * (5 + load + bus.timing.sequential(4, dst) * 8);
    let fill_val = bus.read32(src);
    for _ in 0..count {
        let v = if fill {
            fill_val
        } else {
            let v = bus.read32(src);
            src = src.wrapping_add(4);
            v
        };
        bus.write32(dst, v);
        dst = dst.wrapping_add(4);
    }
    cycles
}

/// BgAffineSet: 回転拡縮パラメータを計算する。
/// pa=sx·cosθ, pb=-sx·sinθ, pc=sy·sinθ, pd=sy·cosθ、
/// 始点 = テクスチャ原点 - 行列×画面中心。
fn bg_affine_set(cpu: &mut Cpu, bus: &mut Bus) -> u32 {
    let mut src = cpu.regs[0];
    let mut dst = cpu.regs[1];
    for _ in 0..cpu.regs[2] {
        let ox = bus.read32(src) as i32 as f64 / 256.0;
        let oy = bus.read32(src.wrapping_add(4)) as i32 as f64 / 256.0;
        let cx = bus.read16(src.wrapping_add(8)) as i16 as f64;
        let cy = bus.read16(src.wrapping_add(10)) as i16 as f64;
        let sx = bus.read16(src.wrapping_add(12)) as i16 as f64 / 256.0;
        let sy = bus.read16(src.wrapping_add(14)) as i16 as f64 / 256.0;
        // 角度は上位 8bit のみ有効 (0..0xFFFF = 0..2π)
        let theta = (bus.read16(src.wrapping_add(16)) & 0xFF00) as f64 / 65536.0 * TAU;
        src = src.wrapping_add(20);
        let (sin, cos) = (libm::sin(theta), libm::cos(theta));
        let pa = sx * cos;
        let pb = -sx * sin;
        let pc = sy * sin;
        let pd = sy * cos;
        bus.write16(dst, (pa * 256.0) as i32 as u16);
        bus.write16(dst.wrapping_add(2), (pb * 256.0) as i32 as u16);
        bus.write16(dst.wrapping_add(4), (pc * 256.0) as i32 as u16);
        bus.write16(dst.wrapping_add(6), (pd * 256.0) as i32 as u16);
        bus.write32(dst.wrapping_add(8), ((ox - pa * cx - pb * cy) * 256.0) as i32 as u32);
        bus.write32(dst.wrapping_add(12), ((oy - pc * cx - pd * cy) * 256.0) as i32 as u32);
        dst = dst.wrapping_add(16);
    }
    cpu.regs[2] * 120
}

fn obj_affine_set(cpu: &mut Cpu, bus: &mut Bus) -> u32 {
    let mut src = cpu.regs[0];
    let mut dst = cpu.regs[1];
    let offset = cpu.regs[3];
    for _ in 0..cpu.regs[2] {
        let sx = bus.read16(src) as i16 as f64 / 256.0;
        let sy = bus.read16(src.wrapping_add(2)) as i16 as f64 / 256.0;
        let theta = (bus.read16(src.wrapping_add(4)) & 0xFF00) as f64 / 65536.0 * TAU;
        src = src.wrapping_add(8);
        let (sin, cos) = (libm::sin(theta), libm::cos(theta));
        bus.write16(dst, (sx * cos * 256.0) as i32 as u16);
        bus.write16(dst.wrapping_add(offset), (-sx * sin * 256.0) as i32 as u16);
        bus.write16(dst.wrapping_add(offset.wrapping_mul(2)), (sy * sin * 256.0) as i32 as u16);
        bus.write16(dst.wrapping_add(offset.wrapping_mul(3)), (sy * cos * 256.0) as i32 as u16);
        dst = dst.wrapping_add(offset.wrapping_mul(4));
    }
    cpu.regs[2] * 80
}

/// 伸長したバイト列をバスへ書き出す。
/// WRAM 用の関数は 1 バイトずつ書き、VRAM 用の関数は 8bit で書けない VRAM のために 2 バイトずつ書く。
struct ByteWriter {
    dst: u32,
    halfword: bool,
    pending: Option<u8>,
}

impl ByteWriter {
    #[inline]
    fn new(dst: u32, halfword: bool) -> Self {
        Self { dst, halfword, pending: None }
    }

    #[inline]
    fn push(&mut self, bus: &mut Bus, byte: u8) {
        if !self.halfword {
            bus.write8(self.dst, byte);
            self.dst = self.dst.wrapping_add(1);
        } else if let Some(lo) = self.pending.take() {
            let val = lo as u16 | ((byte as u16) << 8);
            bus.write16(self.dst, val);
            self.dst = self.dst.wrapping_add(2);
        } else {
            self.pending = Some(byte);
        }
    }

    #[inline]
    fn finish(self, bus: &mut Bus) {
        if let Some(lo) = self.pending {
            bus.write16(self.dst, lo as u16);
        }
    }
}

/// LZ77UnComp。4KB リングバッファでヒープ割当なしに伸長する。
fn lz77(cpu: &mut Cpu, bus: &mut Bus, halfword: bool) -> u32 {
    let src = cpu.regs[0];
    let dst = cpu.regs[1];
    let size = (bus.read32(src) >> 8) as usize;
    let mut window = [0u8; 4096];
    let mut writer = ByteWriter::new(dst, halfword);
    let mut written = 0usize;
    let load = bus.timing.first(2, src);
    let copy = 10 + bus.timing.first(2, dst) * 2 + if halfword { 4 } else { 0 };
    let store = bus.timing.first(2, dst);
    let mut cycles = 20;
    let mut sp = src.wrapping_add(4);
    while written < size {
        cycles += 14 + load;
        let flags = bus.read8(sp);
        sp = sp.wrapping_add(1);
        for bit in (0..8).rev() {
            if written >= size {
                break;
            }
            if flags & 1 << bit != 0 {
                let b0 = bus.read8(sp) as usize;
                let b1 = bus.read8(sp.wrapping_add(1)) as usize;
                sp = sp.wrapping_add(2);
                let len = (b0 >> 4) + 3;
                cycles += 32 + load * 2 + len as u32 * copy;
                let disp = ((b0 & 0xF) << 8 | b1) + 1;
                for _ in 0..len {
                    if written >= size {
                        break;
                    }
                    let v = if disp <= written { window[(written - disp) & 4095] } else { 0 };
                    window[written & 4095] = v;
                    writer.push(bus, v);
                    written += 1;
                }
            } else {
                cycles += 32 + load + store;
                let v = bus.read8(sp);
                sp = sp.wrapping_add(1);
                window[written & 4095] = v;
                writer.push(bus, v);
                written += 1;
            }
        }
    }
    writer.finish(bus);
    cycles
}

/// RLUnComp。ヒープ割当なしでストリーミング伸長する。
fn rl_uncomp(cpu: &mut Cpu, bus: &mut Bus, halfword: bool) -> u32 {
    let src = cpu.regs[0];
    let dst = cpu.regs[1];
    let size = (bus.read32(src) >> 8) as usize;
    let mut writer = ByteWriter::new(dst, halfword);
    let mut written = 0usize;
    let load = bus.timing.first(2, src);
    let store = 10 + bus.timing.first(2, dst);
    let mut cycles = 20;
    let mut sp = src.wrapping_add(4);
    while written < size {
        let f = bus.read8(sp);
        sp = sp.wrapping_add(1);
        if f & 0x80 != 0 {
            let len = ((f as usize & 0x7F) + 3).min(size - written);
            cycles += 20 + load * 2 + len as u32 * store;
            let v = bus.read8(sp);
            sp = sp.wrapping_add(1);
            for _ in 0..len {
                writer.push(bus, v);
            }
            written += len;
        } else {
            let len = ((f as usize & 0x7F) + 1).min(size - written);
            cycles += 20 + load + len as u32 * (load + store);
            for _ in 0..len {
                let v = bus.read8(sp);
                writer.push(bus, v);
                sp = sp.wrapping_add(1);
            }
            written += len;
        }
    }
    writer.finish(bus);
    cycles
}

/// BitUnPack。1/2/4/8bit の画素を、より広い画素に広げる（1bit のフォントを 4bpp タイルにするなど）。
fn bit_unpack(cpu: &mut Cpu, bus: &mut Bus) -> u32 {
    let src = cpu.regs[0];
    let mut dst = cpu.regs[1];
    let info = cpu.regs[2];
    let len = bus.read16(info) as u32;
    let src_bits = bus.read8(info.wrapping_add(2)) as u32;
    let dst_bits = bus.read8(info.wrapping_add(3)) as u32;
    if !matches!(src_bits, 1 | 2 | 4 | 8) || !matches!(dst_bits, 1 | 2 | 4 | 8 | 16 | 32) {
        return 0;
    }
    let offset = bus.read32(info.wrapping_add(4));
    let offset_zero = offset >> 31 != 0;
    let offset = offset & 0x7FFF_FFFF;
    let mask = (1u32 << src_bits) - 1;
    let mut out = 0u32;
    let mut out_bits = 0;
    for i in 0..len {
        let byte = bus.read8(src.wrapping_add(i)) as u32;
        for shift in (0..8).step_by(src_bits as usize) {
            let mut v = byte >> shift & mask;
            if v != 0 || offset_zero {
                v = v.wrapping_add(offset);
            }
            out |= v << out_bits;
            out_bits += dst_bits;
            if out_bits == 32 {
                bus.write32(dst, out);
                dst = dst.wrapping_add(4);
                out = 0;
                out_bits = 0;
            }
        }
    }
    len * (14 + bus.timing.first(2, src) + 8 / src_bits * 10)
}

/// HuffUnComp。4bit か 8bit の単位の Huffman 符号を、32bit ずつ書き出す。
fn huff_uncomp(cpu: &mut Cpu, bus: &mut Bus) -> u32 {
    let src = cpu.regs[0] & !3;
    let mut dst = cpu.regs[1];
    let header = bus.read32(src);
    let bits = header & 0xF;
    if !matches!(bits, 4 | 8) {
        return 0;
    }
    let node_cycles = 14 + bus.timing.first(2, src);
    let mut cycles = 20;
    let words = (header >> 8).div_ceil(4);
    let root = src.wrapping_add(5);
    let stream = src.wrapping_add(4 + (bus.read8(src.wrapping_add(4)) as u32 + 1) * 2);
    let mut sp = stream;
    let mut node_addr = root;
    let mut stream_word = 0u32;
    let mut stream_left = 0;
    for _ in 0..words {
        let mut out = 0u32;
        let mut out_bits = 0;
        while out_bits < 32 {
            if stream_left == 0 {
                stream_word = bus.read32(sp);
                sp = sp.wrapping_add(4);
                stream_left = 32;
            }
            cycles += node_cycles;
            let right = stream_word >> 31;
            stream_word <<= 1;
            stream_left -= 1;

            let node = bus.read8(node_addr) as u32;
            node_addr = (node_addr & !1).wrapping_add((node & 0x3F) * 2 + 2 + right);
            if node_addr >= stream {
                return cycles; // 木の外を指す壊れたデータ
            }
            // bit7: 左の子がデータ、bit6: 右の子がデータ
            if node & (0x80 >> right) != 0 {
                let data = bus.read8(node_addr) as u32 & ((1 << bits) - 1);
                out |= data << out_bits;
                out_bits += bits;
                node_addr = root;
            }
        }
        bus.write32(dst, out);
        dst = dst.wrapping_add(4);
    }
    cycles
}

/// Diff8bitUnFilter。隣との差で書かれたバイト列を元に戻す。
fn diff8_unfilter(cpu: &mut Cpu, bus: &mut Bus, halfword: bool) -> u32 {
    let src = cpu.regs[0] & !3;
    let size = bus.read32(src) >> 8;
    let mut writer = ByteWriter::new(cpu.regs[1], halfword);
    let mut v = 0u8;
    for i in 0..size {
        v = v.wrapping_add(bus.read8(src.wrapping_add(4 + i)));
        writer.push(bus, v);
    }
    writer.finish(bus);
    size * (10 + bus.timing.first(2, src) + bus.timing.first(2, cpu.regs[1]))
}

fn diff16_unfilter(cpu: &mut Cpu, bus: &mut Bus) -> u32 {
    let src = cpu.regs[0] & !3;
    let dst = cpu.regs[1];
    let size = bus.read32(src) >> 8;
    let mut v = 0u16;
    for i in (0..size).step_by(2) {
        v = v.wrapping_add(bus.read16(src.wrapping_add(4 + i)));
        bus.write16(dst.wrapping_add(i), v);
    }
    size / 2 * (10 + bus.timing.first(2, src) + bus.timing.first(2, dst))
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use crate::gba::Gba;
    use crate::test_util::{IWRAM, setup, step};

    const EWRAM: u32 = 0x0200_0000;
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

    #[test]
    fn hle_swi_div() {
        // SWI 0x06: r0/r1
        let mut gba = setup(&[0xEF06_0000]);
        gba.cpu.regs[0] = 0xFFFF_FFF9; // -7
        gba.cpu.regs[1] = 2;
        step(&mut gba, 1);
        assert_eq!(gba.cpu.regs[0] as i32, -3);
        assert_eq!(gba.cpu.regs[1] as i32, -1);
        assert_eq!(gba.cpu.regs[3], 3);
    }

    #[test]
    fn hle_swi_sqrt_cpuset() {
        let mut gba = setup(&[0xEF08_0000, 0xEF0B_0000]);
        gba.cpu.regs[0] = 1000000;
        step(&mut gba, 1);
        assert_eq!(gba.cpu.regs[0], 1000);
        // CpuSet: fill モードで 4 ワード
        gba.bus.write32(IWRAM + 0x500, 0xDEAD_BEEF);
        gba.cpu.regs[0] = IWRAM + 0x500;
        gba.cpu.regs[1] = IWRAM + 0x600;
        gba.cpu.regs[2] = 4 | 1 << 24 | 1 << 26;
        step(&mut gba, 1);
        for i in 0..4 {
            assert_eq!(gba.bus.read32(IWRAM + 0x600 + i * 4), 0xDEAD_BEEF);
        }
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

    #[test]
    fn arc_tangents() {
        // ArcTan: 1.14 固定小数点の傾き。ArcTan2 は (x, y) から 0-0xFFFF の一周
        for (tan, want) in [(0, 0), (0x4000, 0x2000), (-0x4000i32 as u32, 0xE000)] {
            let mut gba = setup(&[0xEF09_0000]);
            gba.cpu.regs[0] = tan;
            step(&mut gba, 1);
            assert_eq!(gba.cpu.regs[0], want);
        }
        for (x, y, want) in [(1, 0, 0), (1, 1, 0x2000), (0, 1, 0x4000), (-1, 0, 0x8000), (0, -1, 0xC000)] {
            let mut gba = setup(&[0xEF0A_0000]);
            gba.cpu.regs[0] = x as u32;
            gba.cpu.regs[1] = y as u32;
            step(&mut gba, 1);
            assert_eq!(gba.cpu.regs[0], want, "({x}, {y})");
        }
    }

    #[test]
    fn cpu_fast_set_rounds_up_to_eight_words() {
        let data: Vec<u8> = (1..=64).collect();
        let mut gba = swi(0x0C, &data, EWRAM, 9);
        assert_eq!(read(&mut gba, EWRAM, 64), data);
        assert_eq!(gba.bus.read32(EWRAM + 64), 0xEEEE_EEEE);
    }

    #[test]
    fn affine_sets() {
        // 等倍、中心 (120, 80) に模様の (10, 20) を置く。角度は 0 と 90 度
        for (angle, matrix, origin) in [
            (0, [0x100, 0, 0, 0x100], [10 - 120, 20 - 80]),
            (0x4000, [0, -0x100, 0x100, 0], [10 + 80, 20 - 120]),
        ] {
            let mut data = Vec::new();
            data.extend((10i32 << 8).to_le_bytes());
            data.extend((20i32 << 8).to_le_bytes());
            for v in [120, 80, 0x100, 0x100, angle] {
                data.extend((v as u16).to_le_bytes());
            }
            let mut gba = swi(0x0E, &data, EWRAM, 1);
            assert_eq!([0, 2, 4, 6].map(|i| gba.bus.read16(EWRAM + i) as i16), matrix);
            assert_eq!([8, 12].map(|i| gba.bus.read32(EWRAM + i) as i32), origin.map(|v: i32| v << 8));
        }
        // OAM に直接書くときは 8 バイトおき
        let mut gba = setup(&[0xEF0F_0000]);
        for (i, v) in [0x200, 0x80, 0x4000, 0].into_iter().enumerate() {
            gba.bus.write16(SRC + i as u32 * 2, v);
        }
        (gba.cpu.regs[0], gba.cpu.regs[1], gba.cpu.regs[2], gba.cpu.regs[3]) = (SRC, 0x0700_0006, 1, 8);
        step(&mut gba, 1);
        assert_eq!([6, 14, 22, 30].map(|i| gba.bus.read16(0x0700_0000 + i) as i16), [0, -0x200, 0x80, 0]);
    }

    #[test]
    fn intr_wait_uses_or_discards_old_flags() {
        for discard in [false, true] {
            let mut gba = setup(&[0xEF04_0000]);
            gba.bus.write16(super::BIOS_IRQ_FLAGS, 0x0009);
            gba.cpu.regs[0] = discard as u32;
            gba.cpu.regs[1] = 1;
            step(&mut gba, 1);
            assert_eq!(gba.cpu.halted, discard);
            assert_eq!(gba.bus.read16(super::BIOS_IRQ_FLAGS), 0x0008, "待つ割り込みの分だけ消す");
            assert!(gba.bus.ime);
        }
    }

    #[test]
    fn soft_reset_returns_to_rom_or_ewram() {
        for (flag, entry) in [(0, 0x0800_0000), (1, EWRAM)] {
            let mut gba = setup(&[0xEF00_0000]);
            gba.bus.write8(0x0300_7FFA, flag);
            gba.bus.write32(0x0300_7E00, 0x1234);
            gba.cpu.regs[4] = 0x5678;
            step(&mut gba, 1);
            assert_eq!((gba.cpu.regs[15], gba.cpu.regs[4], gba.cpu.regs[13]), (entry, 0, 0x0300_7F00));
            assert_eq!(gba.bus.read32(0x0300_7E00), 0);
        }
    }
}
