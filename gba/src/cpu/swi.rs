//! HLE BIOS: 実 BIOS 非搭載時の SWI 実装。
//!
//! 未実装の SWI は no-op（SoundDriver 系、MultiBoot 等）。市販ゲームのサウンドドライバは
//! ROM 側にあり、BIOS の音の関数では SoundBias と MidiKey2Freq だけを使う。IntrWait 系は BIOS 割り込みフラグ (0x03007FF8) の
//! 規約に従う: ユーザーハンドラがフラグを立て、ここで照合・クリアする。

use super::Cpu;
use crate::bus::Bus;
use core::f64::consts::{PI, TAU};

/// BIOS 割り込みフラグのミラーアドレス（IWRAM 終端 - 8）
pub const BIOS_IRQ_FLAGS: u32 = 0x0300_7FF8;

pub(super) fn execute(cpu: &mut Cpu, bus: &mut Bus, num: u32) {
    match num {
        0x00 => soft_reset(cpu, bus),
        0x01 => register_ram_reset(cpu, bus),
        0x02 | 0x03 => cpu.halted = true, // Halt / Stop
        0x04 => intr_wait(cpu, bus, cpu.regs[0] != 0, cpu.regs[1] as u16),
        0x05 => intr_wait(cpu, bus, true, 1), // VBlankIntrWait
        0x06 => div(cpu, cpu.regs[0] as i32, cpu.regs[1] as i32),
        0x07 => div(cpu, cpu.regs[1] as i32, cpu.regs[0] as i32), // DivArm
        0x08 => cpu.regs[0] = isqrt(cpu.regs[0]),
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
        0x0B => cpu_set(cpu, bus),
        0x0C => cpu_fast_set(cpu, bus),
        0x0D => cpu.regs[0] = 0xBAAE_187F, // GetBiosChecksum (AGB の既知値)
        0x0E => bg_affine_set(cpu, bus),
        0x0F => obj_affine_set(cpu, bus),
        0x10 => bit_unpack(cpu, bus),
        0x11 => lz77(cpu, bus, false),
        0x12 => lz77(cpu, bus, true),
        0x13 => huff_uncomp(cpu, bus),
        0x14 => rl_uncomp(cpu, bus, false),
        0x15 => rl_uncomp(cpu, bus, true),
        0x16 => diff8_unfilter(cpu, bus, false),
        0x17 => diff8_unfilter(cpu, bus, true),
        0x18 => diff16_unfilter(cpu, bus),
        0x19 => {
            // SoundBias: レベルだけを変え、上位ビット（分解能）は残す
            let level = if cpu.regs[0] != 0 { 0x200 } else { 0 };
            let val = bus.read16(0x0400_0088) & 0xFC00 | level;
            bus.write16(0x0400_0088, val);
        }
        0x1F => midi_key_to_freq(cpu, bus),
        _ => {}
    }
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
}

fn register_ram_reset(cpu: &mut Cpu, bus: &mut Bus) {
    let flags = cpu.regs[0];
    if flags & 0x01 != 0 {
        bus.ewram_mut().fill(0);
    }
    if flags & 0x02 != 0 {
        // IWRAM はスタック等が使う終端 0x200 バイトを残してクリア
        let iwram = bus.iwram_mut();
        let end = iwram.len() - 0x200;
        iwram[..end].fill(0);
    }
    if flags & 0x04 != 0 {
        bus.ppu.clear_palette();
    }
    if flags & 0x08 != 0 {
        bus.ppu.vram.fill(0);
    }
    if flags & 0x10 != 0 {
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
}

fn intr_wait(cpu: &mut Cpu, bus: &mut Bus, discard_old: bool, mask: u16) {
    // BIOS 実装と同じく IME を強制的に有効化する
    bus.ime = true;
    bus.batch_break = true;
    let flags = bus.read16(BIOS_IRQ_FLAGS);
    if !discard_old && flags & mask != 0 {
        bus.write16(BIOS_IRQ_FLAGS, flags & !mask);
        return;
    }
    if discard_old {
        bus.write16(BIOS_IRQ_FLAGS, flags & !mask);
    }
    cpu.intr_wait_mask = Some(mask);
    cpu.halted = true;
}

/// r0 = WaveData（+4 に基準の周波数）、r1 = キー、r2 = 半音の 1/256。
/// キー 180 で WaveData の値そのものになり、1 オクターブ下がるごとに半分になる
fn midi_key_to_freq(cpu: &mut Cpu, bus: &mut Bus) {
    let base = bus.read32(cpu.regs[0].wrapping_add(4)) as f64;
    let key = (cpu.regs[1] & 0xFF) as f64 + (cpu.regs[2] & 0xFF) as f64 / 256.0;
    cpu.regs[0] = (base * libm::exp2((key - 180.0) / 12.0)) as u32;
}

fn div(cpu: &mut Cpu, num: i32, den: i32) {
    if den == 0 {
        // 実 BIOS はハング相当。ゼロ除算 panic を避けるだけの安全弁
        cpu.regs[0] = if num < 0 { u32::MAX } else { 1 };
        cpu.regs[1] = num as u32;
        cpu.regs[3] = 1;
        return;
    }
    let q = num.wrapping_div(den);
    cpu.regs[0] = q as u32;
    cpu.regs[1] = num.wrapping_rem(den) as u32;
    cpu.regs[3] = q.wrapping_abs() as u32;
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

fn cpu_set(cpu: &mut Cpu, bus: &mut Bus) {
    let mut src = cpu.regs[0];
    let mut dst = cpu.regs[1];
    let cnt = cpu.regs[2];
    let count = cnt & 0x1F_FFFF;
    let fill = cnt & 1 << 24 != 0;
    if cnt & 1 << 26 != 0 {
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
}

fn cpu_fast_set(cpu: &mut Cpu, bus: &mut Bus) {
    let mut src = cpu.regs[0];
    let mut dst = cpu.regs[1];
    let cnt = cpu.regs[2];
    // 常に 32bit、8 ワード単位に切り上げ
    let count = (cnt & 0x1F_FFFF).next_multiple_of(8);
    let fill = cnt & 1 << 24 != 0;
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
}

/// BgAffineSet: 回転拡縮パラメータを計算する。
/// pa=sx·cosθ, pb=-sx·sinθ, pc=sy·sinθ, pd=sy·cosθ、
/// 始点 = テクスチャ原点 - 行列×画面中心。
fn bg_affine_set(cpu: &mut Cpu, bus: &mut Bus) {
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
}

fn obj_affine_set(cpu: &mut Cpu, bus: &mut Bus) {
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
fn lz77(cpu: &mut Cpu, bus: &mut Bus, halfword: bool) {
    let src = cpu.regs[0];
    let dst = cpu.regs[1];
    let size = (bus.read32(src) >> 8) as usize;
    let mut window = [0u8; 4096];
    let mut writer = ByteWriter::new(dst, halfword);
    let mut written = 0usize;
    let mut sp = src.wrapping_add(4);
    while written < size {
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
                let v = bus.read8(sp);
                sp = sp.wrapping_add(1);
                window[written & 4095] = v;
                writer.push(bus, v);
                written += 1;
            }
        }
    }
    writer.finish(bus);
}

/// RLUnComp。ヒープ割当なしでストリーミング伸長する。
fn rl_uncomp(cpu: &mut Cpu, bus: &mut Bus, halfword: bool) {
    let src = cpu.regs[0];
    let dst = cpu.regs[1];
    let size = (bus.read32(src) >> 8) as usize;
    let mut writer = ByteWriter::new(dst, halfword);
    let mut written = 0usize;
    let mut sp = src.wrapping_add(4);
    while written < size {
        let f = bus.read8(sp);
        sp = sp.wrapping_add(1);
        if f & 0x80 != 0 {
            let len = ((f as usize & 0x7F) + 3).min(size - written);
            let v = bus.read8(sp);
            sp = sp.wrapping_add(1);
            for _ in 0..len {
                writer.push(bus, v);
            }
            written += len;
        } else {
            let len = ((f as usize & 0x7F) + 1).min(size - written);
            for _ in 0..len {
                let v = bus.read8(sp);
                writer.push(bus, v);
                sp = sp.wrapping_add(1);
            }
            written += len;
        }
    }
    writer.finish(bus);
}

/// BitUnPack。1/2/4/8bit の画素を、より広い画素に広げる（1bit のフォントを 4bpp タイルにするなど）。
fn bit_unpack(cpu: &mut Cpu, bus: &mut Bus) {
    let src = cpu.regs[0];
    let mut dst = cpu.regs[1];
    let info = cpu.regs[2];
    let len = bus.read16(info) as u32;
    let src_bits = bus.read8(info.wrapping_add(2)) as u32;
    let dst_bits = bus.read8(info.wrapping_add(3)) as u32;
    if !matches!(src_bits, 1 | 2 | 4 | 8) || !matches!(dst_bits, 1 | 2 | 4 | 8 | 16 | 32) {
        return;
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
}

/// HuffUnComp。4bit か 8bit の単位の Huffman 符号を、32bit ずつ書き出す。
fn huff_uncomp(cpu: &mut Cpu, bus: &mut Bus) {
    let src = cpu.regs[0] & !3;
    let mut dst = cpu.regs[1];
    let header = bus.read32(src);
    let bits = header & 0xF;
    if !matches!(bits, 4 | 8) {
        return;
    }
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
            let right = stream_word >> 31;
            stream_word <<= 1;
            stream_left -= 1;

            let node = bus.read8(node_addr) as u32;
            node_addr = (node_addr & !1).wrapping_add((node & 0x3F) * 2 + 2 + right);
            if node_addr >= stream {
                return; // 木の外を指す壊れたデータ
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
}

/// Diff8bitUnFilter。隣との差で書かれたバイト列を元に戻す。
fn diff8_unfilter(cpu: &mut Cpu, bus: &mut Bus, halfword: bool) {
    let src = cpu.regs[0] & !3;
    let size = bus.read32(src) >> 8;
    let mut writer = ByteWriter::new(cpu.regs[1], halfword);
    let mut v = 0u8;
    for i in 0..size {
        v = v.wrapping_add(bus.read8(src.wrapping_add(4 + i)));
        writer.push(bus, v);
    }
    writer.finish(bus);
}

fn diff16_unfilter(cpu: &mut Cpu, bus: &mut Bus) {
    let src = cpu.regs[0] & !3;
    let dst = cpu.regs[1];
    let size = bus.read32(src) >> 8;
    let mut v = 0u16;
    for i in (0..size).step_by(2) {
        v = v.wrapping_add(bus.read16(src.wrapping_add(4 + i)));
        bus.write16(dst.wrapping_add(i), v);
    }
}
