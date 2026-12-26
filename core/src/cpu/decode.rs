//! オペコードを命令ユニット `Instr` に変換する純粋関数(実行はしない)。

use super::instr::{Instr, Op};
use super::operand::{Cond, Indirect, Operand, Reg8, Reg16};

// オペランド構築ショートハンド
const N: Operand = Operand::None;
const IMM: Operand = Operand::Imm;
const fn r(r: Reg8) -> Operand {
    Operand::Reg8(r)
}
const fn rr(r: Reg16) -> Operand {
    Operand::Reg16(r)
}
const fn ind(i: Indirect) -> Operand {
    Operand::Ind(i)
}
const fn cc(c: Cond) -> Operand {
    Operand::Cond(c)
}

const fn ld(dst: Operand, src: Operand) -> Instr {
    Instr::with(dst, src, Op::Ld8)
}
const fn alu(op: Op, src: Operand) -> Instr {
    Instr::with(N, src, op)
}

/// オペコード → 命令ユニット
const fn decode_one(opcode: u8) -> Instr {
    use Reg8::*;
    use Reg16::*;
    match opcode {
        0x00 => Instr::simple(Op::Nop),
        0x01 => Instr::with(rr(BC), N, Op::Ld16),
        0x02 => ld(ind(Indirect::BC), r(A)),
        0x03 => Instr::with(rr(BC), N, Op::Inc16),
        0x04 => Instr::with(r(B), N, Op::Inc8),
        0x05 => Instr::with(r(B), N, Op::Dec8),
        0x06 => ld(r(B), IMM),
        0x07 => Instr::simple(Op::Rlca),
        0x08 => Instr::simple(Op::LdNnSp),
        0x09 => alu(Op::AddHl, rr(BC)),
        0x0A => ld(r(A), ind(Indirect::BC)),
        0x0B => Instr::with(rr(BC), N, Op::Dec16),
        0x0C => Instr::with(r(C), N, Op::Inc8),
        0x0D => Instr::with(r(C), N, Op::Dec8),
        0x0E => ld(r(C), IMM),
        0x0F => Instr::simple(Op::Rrca),
        0x10 => Instr::simple(Op::Stop),
        0x11 => Instr::with(rr(DE), N, Op::Ld16),
        0x12 => ld(ind(Indirect::DE), r(A)),
        0x13 => Instr::with(rr(DE), N, Op::Inc16),
        0x14 => Instr::with(r(D), N, Op::Inc8),
        0x15 => Instr::with(r(D), N, Op::Dec8),
        0x16 => ld(r(D), IMM),
        0x17 => Instr::simple(Op::Rla),
        0x18 => Instr::with(N, N, Op::Jr),
        0x19 => alu(Op::AddHl, rr(DE)),
        0x1A => ld(r(A), ind(Indirect::DE)),
        0x1B => Instr::with(rr(DE), N, Op::Dec16),
        0x1C => Instr::with(r(E), N, Op::Inc8),
        0x1D => Instr::with(r(E), N, Op::Dec8),
        0x1E => ld(r(E), IMM),
        0x1F => Instr::simple(Op::Rra),
        0x20 => Instr::with(N, cc(Cond::NZ), Op::Jr),
        0x21 => Instr::with(rr(HL), N, Op::Ld16),
        0x22 => ld(ind(Indirect::HLI), r(A)),
        0x23 => Instr::with(rr(HL), N, Op::Inc16),
        0x24 => Instr::with(r(H), N, Op::Inc8),
        0x25 => Instr::with(r(H), N, Op::Dec8),
        0x26 => ld(r(H), IMM),
        0x27 => Instr::simple(Op::Daa),
        0x28 => Instr::with(N, cc(Cond::Z), Op::Jr),
        0x29 => alu(Op::AddHl, rr(HL)),
        0x2A => ld(r(A), ind(Indirect::HLI)),
        0x2B => Instr::with(rr(HL), N, Op::Dec16),
        0x2C => Instr::with(r(L), N, Op::Inc8),
        0x2D => Instr::with(r(L), N, Op::Dec8),
        0x2E => ld(r(L), IMM),
        0x2F => Instr::simple(Op::Cpl),
        0x30 => Instr::with(N, cc(Cond::NC), Op::Jr),
        0x31 => Instr::with(rr(SP), N, Op::Ld16),
        0x32 => ld(ind(Indirect::HLD), r(A)),
        0x33 => Instr::with(rr(SP), N, Op::Inc16),
        0x34 => Instr::with(ind(Indirect::HL), N, Op::Inc8),
        0x35 => Instr::with(ind(Indirect::HL), N, Op::Dec8),
        0x36 => ld(ind(Indirect::HL), IMM),
        0x37 => Instr::simple(Op::Scf),
        0x38 => Instr::with(N, cc(Cond::C), Op::Jr),
        0x39 => alu(Op::AddHl, rr(SP)),
        0x3A => ld(r(A), ind(Indirect::HLD)),
        0x3B => Instr::with(rr(SP), N, Op::Dec16),
        0x3C => Instr::with(r(A), N, Op::Inc8),
        0x3D => Instr::with(r(A), N, Op::Dec8),
        0x3E => ld(r(A), IMM),
        0x3F => Instr::simple(Op::Ccf),

        // LD r,r' (0x40-0x7F, 0x76 は HALT)
        0x40 => ld(r(B), r(B)),
        0x41 => ld(r(B), r(C)),
        0x42 => ld(r(B), r(D)),
        0x43 => ld(r(B), r(E)),
        0x44 => ld(r(B), r(H)),
        0x45 => ld(r(B), r(L)),
        0x46 => ld(r(B), ind(Indirect::HL)),
        0x47 => ld(r(B), r(A)),
        0x48 => ld(r(C), r(B)),
        0x49 => ld(r(C), r(C)),
        0x4A => ld(r(C), r(D)),
        0x4B => ld(r(C), r(E)),
        0x4C => ld(r(C), r(H)),
        0x4D => ld(r(C), r(L)),
        0x4E => ld(r(C), ind(Indirect::HL)),
        0x4F => ld(r(C), r(A)),
        0x50 => ld(r(D), r(B)),
        0x51 => ld(r(D), r(C)),
        0x52 => ld(r(D), r(D)),
        0x53 => ld(r(D), r(E)),
        0x54 => ld(r(D), r(H)),
        0x55 => ld(r(D), r(L)),
        0x56 => ld(r(D), ind(Indirect::HL)),
        0x57 => ld(r(D), r(A)),
        0x58 => ld(r(E), r(B)),
        0x59 => ld(r(E), r(C)),
        0x5A => ld(r(E), r(D)),
        0x5B => ld(r(E), r(E)),
        0x5C => ld(r(E), r(H)),
        0x5D => ld(r(E), r(L)),
        0x5E => ld(r(E), ind(Indirect::HL)),
        0x5F => ld(r(E), r(A)),
        0x60 => ld(r(H), r(B)),
        0x61 => ld(r(H), r(C)),
        0x62 => ld(r(H), r(D)),
        0x63 => ld(r(H), r(E)),
        0x64 => ld(r(H), r(H)),
        0x65 => ld(r(H), r(L)),
        0x66 => ld(r(H), ind(Indirect::HL)),
        0x67 => ld(r(H), r(A)),
        0x68 => ld(r(L), r(B)),
        0x69 => ld(r(L), r(C)),
        0x6A => ld(r(L), r(D)),
        0x6B => ld(r(L), r(E)),
        0x6C => ld(r(L), r(H)),
        0x6D => ld(r(L), r(L)),
        0x6E => ld(r(L), ind(Indirect::HL)),
        0x6F => ld(r(L), r(A)),
        0x70 => ld(ind(Indirect::HL), r(B)),
        0x71 => ld(ind(Indirect::HL), r(C)),
        0x72 => ld(ind(Indirect::HL), r(D)),
        0x73 => ld(ind(Indirect::HL), r(E)),
        0x74 => ld(ind(Indirect::HL), r(H)),
        0x75 => ld(ind(Indirect::HL), r(L)),
        0x76 => Instr::simple(Op::Halt),
        0x77 => ld(ind(Indirect::HL), r(A)),
        0x78 => ld(r(A), r(B)),
        0x79 => ld(r(A), r(C)),
        0x7A => ld(r(A), r(D)),
        0x7B => ld(r(A), r(E)),
        0x7C => ld(r(A), r(H)),
        0x7D => ld(r(A), r(L)),
        0x7E => ld(r(A), ind(Indirect::HL)),
        0x7F => ld(r(A), r(A)),

        // 8bit ALU A,r
        0x80 => alu(Op::Add, r(B)),
        0x81 => alu(Op::Add, r(C)),
        0x82 => alu(Op::Add, r(D)),
        0x83 => alu(Op::Add, r(E)),
        0x84 => alu(Op::Add, r(H)),
        0x85 => alu(Op::Add, r(L)),
        0x86 => alu(Op::Add, ind(Indirect::HL)),
        0x87 => alu(Op::Add, r(A)),
        0x88 => alu(Op::Adc, r(B)),
        0x89 => alu(Op::Adc, r(C)),
        0x8A => alu(Op::Adc, r(D)),
        0x8B => alu(Op::Adc, r(E)),
        0x8C => alu(Op::Adc, r(H)),
        0x8D => alu(Op::Adc, r(L)),
        0x8E => alu(Op::Adc, ind(Indirect::HL)),
        0x8F => alu(Op::Adc, r(A)),
        0x90 => alu(Op::Sub, r(B)),
        0x91 => alu(Op::Sub, r(C)),
        0x92 => alu(Op::Sub, r(D)),
        0x93 => alu(Op::Sub, r(E)),
        0x94 => alu(Op::Sub, r(H)),
        0x95 => alu(Op::Sub, r(L)),
        0x96 => alu(Op::Sub, ind(Indirect::HL)),
        0x97 => alu(Op::Sub, r(A)),
        0x98 => alu(Op::Sbc, r(B)),
        0x99 => alu(Op::Sbc, r(C)),
        0x9A => alu(Op::Sbc, r(D)),
        0x9B => alu(Op::Sbc, r(E)),
        0x9C => alu(Op::Sbc, r(H)),
        0x9D => alu(Op::Sbc, r(L)),
        0x9E => alu(Op::Sbc, ind(Indirect::HL)),
        0x9F => alu(Op::Sbc, r(A)),
        0xA0 => alu(Op::And, r(B)),
        0xA1 => alu(Op::And, r(C)),
        0xA2 => alu(Op::And, r(D)),
        0xA3 => alu(Op::And, r(E)),
        0xA4 => alu(Op::And, r(H)),
        0xA5 => alu(Op::And, r(L)),
        0xA6 => alu(Op::And, ind(Indirect::HL)),
        0xA7 => alu(Op::And, r(A)),
        0xA8 => alu(Op::Xor, r(B)),
        0xA9 => alu(Op::Xor, r(C)),
        0xAA => alu(Op::Xor, r(D)),
        0xAB => alu(Op::Xor, r(E)),
        0xAC => alu(Op::Xor, r(H)),
        0xAD => alu(Op::Xor, r(L)),
        0xAE => alu(Op::Xor, ind(Indirect::HL)),
        0xAF => alu(Op::Xor, r(A)),
        0xB0 => alu(Op::Or, r(B)),
        0xB1 => alu(Op::Or, r(C)),
        0xB2 => alu(Op::Or, r(D)),
        0xB3 => alu(Op::Or, r(E)),
        0xB4 => alu(Op::Or, r(H)),
        0xB5 => alu(Op::Or, r(L)),
        0xB6 => alu(Op::Or, ind(Indirect::HL)),
        0xB7 => alu(Op::Or, r(A)),
        0xB8 => alu(Op::Cp, r(B)),
        0xB9 => alu(Op::Cp, r(C)),
        0xBA => alu(Op::Cp, r(D)),
        0xBB => alu(Op::Cp, r(E)),
        0xBC => alu(Op::Cp, r(H)),
        0xBD => alu(Op::Cp, r(L)),
        0xBE => alu(Op::Cp, ind(Indirect::HL)),
        0xBF => alu(Op::Cp, r(A)),

        0xC0 => Instr::with(N, cc(Cond::NZ), Op::RetCc),
        0xC1 => Instr::with(rr(BC), N, Op::Pop),
        0xC2 => Instr::with(N, cc(Cond::NZ), Op::Jp),
        0xC3 => Instr::with(N, N, Op::Jp),
        0xC4 => Instr::with(N, cc(Cond::NZ), Op::Call),
        0xC5 => Instr::with(N, rr(BC), Op::Push),
        0xC6 => alu(Op::Add, IMM),
        0xC7 => Instr::with(Operand::Rst(0x00), N, Op::Rst),
        0xC8 => Instr::with(N, cc(Cond::Z), Op::RetCc),
        0xC9 => Instr::simple(Op::Ret),
        0xCA => Instr::with(N, cc(Cond::Z), Op::Jp),
        0xCB => Instr::simple(Op::CbPrefix),
        0xCC => Instr::with(N, cc(Cond::Z), Op::Call),
        0xCD => Instr::with(N, N, Op::Call),
        0xCE => alu(Op::Adc, IMM),
        0xCF => Instr::with(Operand::Rst(0x08), N, Op::Rst),
        0xD0 => Instr::with(N, cc(Cond::NC), Op::RetCc),
        0xD1 => Instr::with(rr(DE), N, Op::Pop),
        0xD2 => Instr::with(N, cc(Cond::NC), Op::Jp),
        0xD4 => Instr::with(N, cc(Cond::NC), Op::Call),
        0xD5 => Instr::with(N, rr(DE), Op::Push),
        0xD6 => alu(Op::Sub, IMM),
        0xD7 => Instr::with(Operand::Rst(0x10), N, Op::Rst),
        0xD8 => Instr::with(N, cc(Cond::C), Op::RetCc),
        0xD9 => Instr::simple(Op::Reti),
        0xDA => Instr::with(N, cc(Cond::C), Op::Jp),
        0xDC => Instr::with(N, cc(Cond::C), Op::Call),
        0xDE => alu(Op::Sbc, IMM),
        0xDF => Instr::with(Operand::Rst(0x18), N, Op::Rst),
        0xE0 => Instr::simple(Op::LdhNA),
        0xE1 => Instr::with(rr(HL), N, Op::Pop),
        0xE2 => ld(ind(Indirect::CFF), r(A)),
        0xE5 => Instr::with(N, rr(HL), Op::Push),
        0xE6 => alu(Op::And, IMM),
        0xE7 => Instr::with(Operand::Rst(0x20), N, Op::Rst),
        0xE8 => Instr::simple(Op::AddSp),
        0xE9 => Instr::simple(Op::JpHl),
        0xEA => Instr::simple(Op::LdAbsA),
        0xEE => alu(Op::Xor, IMM),
        0xEF => Instr::with(Operand::Rst(0x28), N, Op::Rst),
        0xF0 => Instr::simple(Op::LdhAN),
        0xF1 => Instr::with(rr(AF), N, Op::Pop),
        0xF2 => ld(r(A), ind(Indirect::CFF)),
        0xF3 => Instr::simple(Op::Di),
        0xF5 => Instr::with(N, rr(AF), Op::Push),
        0xF6 => alu(Op::Or, IMM),
        0xF7 => Instr::with(Operand::Rst(0x30), N, Op::Rst),
        0xF8 => Instr::simple(Op::Ldhl),
        0xF9 => Instr::simple(Op::LdSpHl),
        0xFA => Instr::simple(Op::LdAAbs),
        0xFB => Instr::simple(Op::Ei),
        0xFE => alu(Op::Cp, IMM),
        0xFF => Instr::with(Operand::Rst(0x38), N, Op::Rst),

        // 未定義オペコード: NOP として扱う
        _ => Instr::simple(Op::Nop),
    }
}

/// CB プリフィックス命令のデコード
const fn decode_cb_one(cb: u8) -> Instr {
    use Reg8::*;
    let target = match cb & 0x07 {
        0 => r(B),
        1 => r(C),
        2 => r(D),
        3 => r(E),
        4 => r(H),
        5 => r(L),
        6 => ind(Indirect::HL),
        7 => r(A),
        _ => unreachable!(),
    };
    let n = (cb >> 3) & 0x07;
    match cb >> 6 {
        0 => {
            let e: Op = match (cb >> 3) & 0x07 {
                0 => Op::CbRlc,
                1 => Op::CbRrc,
                2 => Op::CbRl,
                3 => Op::CbRr,
                4 => Op::CbSla,
                5 => Op::CbSra,
                6 => Op::CbSwap,
                7 => Op::CbSrl,
                _ => unreachable!(),
            };
            Instr::with(target, N, e)
        }
        1 => Instr::with(target, Operand::Bit(n), Op::CbBit),
        2 => Instr::with(target, Operand::Bit(n), Op::CbRes),
        3 => Instr::with(target, Operand::Bit(n), Op::CbSet),
        _ => unreachable!(),
    }
}

static DECODE_TABLE: [Instr; 256] = {
    let mut t = [Instr::nop(); 256];
    let mut i = 0usize;
    while i < 256 {
        t[i] = decode_one(i as u8);
        i += 1;
    }
    t
};

static DECODE_CB_TABLE: [Instr; 256] = {
    let mut t = [Instr::nop(); 256];
    let mut i = 0usize;
    while i < 256 {
        t[i] = decode_cb_one(i as u8);
        i += 1;
    }
    t
};

#[inline(always)]
pub(super) fn decode(opcode: u8) -> Instr {
    DECODE_TABLE[opcode as usize]
}

#[inline(always)]
pub(super) fn decode_cb(cb: u8) -> Instr {
    DECODE_CB_TABLE[cb as usize]
}
