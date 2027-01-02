//! Thumb (16bit) 命令セットのデコードと実行。
//!
//! 上位 10bit (`op >> 6`, 1,024 エントリ = 1KB) の静的 LUT (`THUMB_LUT`) により、
//! 全 Thumb 命令を単一ジャンプテーブルへ一発ディスパッチする。

use super::{BRANCHED, Cpu, FLAG_C, FLAG_T, multiply_cycles, shift_by_register};
use crate::bus::Bus;
use crate::timing::Access;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThumbOp {
    LslImm,
    LsrImm,
    AsrImm,
    AddReg,
    SubReg,
    AddImm3,
    SubImm3,
    MovImm,
    CmpImm,
    AddImm8,
    SubImm8,
    AluAnd,
    AluEor,
    AluLsl,
    AluLsr,
    AluAsr,
    AluAdc,
    AluSbc,
    AluRor,
    AluTst,
    AluNeg,
    AluCmp,
    AluCmn,
    AluOrr,
    AluMul,
    AluBic,
    AluMvn,
    HiAdd,
    HiCmp,
    HiMov,
    HiBx,
    LdrPc,
    StrReg,
    StrhReg,
    StrbReg,
    LdsbReg,
    LdrReg,
    LdrhReg,
    LdrbReg,
    LdshReg,
    StrImm,
    LdrImm,
    StrbImm,
    LdrbImm,
    StrhImm,
    LdrhImm,
    StrSp,
    LdrSp,
    AddPc,
    AddSp,
    AddSpImm,
    Push,
    Pop,
    Stmia,
    Ldmia,
    Bcond,
    Swi,
    B,
    BlHi,
    BlLo,
    Nop,
}

const THUMB_LUT: [ThumbOp; 1024] = {
    let mut t = [ThumbOp::Nop; 1024];
    let mut i = 0usize;
    while i < 1024 {
        let op = (i as u32) << 6;
        t[i] = match op >> 12 {
            0x0 | 0x1 => match op >> 11 {
                0 => ThumbOp::LslImm,
                1 => ThumbOp::LsrImm,
                2 => ThumbOp::AsrImm,
                _ => match (op >> 9) & 3 {
                    0 => ThumbOp::AddReg,
                    1 => ThumbOp::SubReg,
                    2 => ThumbOp::AddImm3,
                    _ => ThumbOp::SubImm3,
                },
            },
            0x2 | 0x3 => match (op >> 11) & 3 {
                0 => ThumbOp::MovImm,
                1 => ThumbOp::CmpImm,
                2 => ThumbOp::AddImm8,
                _ => ThumbOp::SubImm8,
            },
            0x4 => {
                if op & 0xFC00 == 0x4000 {
                    match (op >> 6) & 0xF {
                        0x0 => ThumbOp::AluAnd,
                        0x1 => ThumbOp::AluEor,
                        0x2 => ThumbOp::AluLsl,
                        0x3 => ThumbOp::AluLsr,
                        0x4 => ThumbOp::AluAsr,
                        0x5 => ThumbOp::AluAdc,
                        0x6 => ThumbOp::AluSbc,
                        0x7 => ThumbOp::AluRor,
                        0x8 => ThumbOp::AluTst,
                        0x9 => ThumbOp::AluNeg,
                        0xA => ThumbOp::AluCmp,
                        0xB => ThumbOp::AluCmn,
                        0xC => ThumbOp::AluOrr,
                        0xD => ThumbOp::AluMul,
                        0xE => ThumbOp::AluBic,
                        _ => ThumbOp::AluMvn,
                    }
                } else if op & 0xFC00 == 0x4400 {
                    match (op >> 8) & 3 {
                        0 => ThumbOp::HiAdd,
                        1 => ThumbOp::HiCmp,
                        2 => ThumbOp::HiMov,
                        _ => ThumbOp::HiBx,
                    }
                } else {
                    ThumbOp::LdrPc
                }
            }
            0x5 => match (op >> 9) & 7 {
                0 => ThumbOp::StrReg,
                1 => ThumbOp::StrhReg,
                2 => ThumbOp::StrbReg,
                3 => ThumbOp::LdsbReg,
                4 => ThumbOp::LdrReg,
                5 => ThumbOp::LdrhReg,
                6 => ThumbOp::LdrbReg,
                _ => ThumbOp::LdshReg,
            },
            0x6 => {
                if op & (1 << 11) != 0 { ThumbOp::LdrImm } else { ThumbOp::StrImm }
            }
            0x7 => {
                if op & (1 << 11) != 0 { ThumbOp::LdrbImm } else { ThumbOp::StrbImm }
            }
            0x8 => {
                if op & (1 << 11) != 0 { ThumbOp::LdrhImm } else { ThumbOp::StrhImm }
            }
            0x9 => {
                if op & (1 << 11) != 0 { ThumbOp::LdrSp } else { ThumbOp::StrSp }
            }
            0xA => {
                if op & (1 << 11) != 0 { ThumbOp::AddSp } else { ThumbOp::AddPc }
            }
            0xB => {
                if op & 0xFF00 == 0xB000 {
                    ThumbOp::AddSpImm
                } else if op & 0xF600 == 0xB400 {
                    if op & (1 << 11) != 0 { ThumbOp::Pop } else { ThumbOp::Push }
                } else {
                    ThumbOp::Nop
                }
            }
            0xC => {
                if op & (1 << 11) != 0 { ThumbOp::Ldmia } else { ThumbOp::Stmia }
            }
            0xD => match (op >> 8) & 0xF {
                0xF => ThumbOp::Swi,
                0xE => ThumbOp::Nop,
                _ => ThumbOp::Bcond,
            },
            0xE => ThumbOp::B,
            _ => {
                if op & (1 << 11) == 0 { ThumbOp::BlHi } else { ThumbOp::BlLo }
            }
        };
        i += 1;
    }
    t
};

impl Cpu {
    #[inline(always)]
    pub(super) fn exec_thumb(&mut self, bus: &mut Bus, op16: u16) {
        let op = op16 as u32;
        match THUMB_LUT[(op16 >> 6) as usize] {
            ThumbOp::LslImm => {
                let rd = (op & 7) as usize;
                let val = self.regs[(op >> 3 & 7) as usize];
                let n = op >> 6 & 0x1F;
                let r = if n == 0 {
                    self.set_nz(val);
                    val
                } else {
                    let c = (val & (1 << (32 - n))) != 0;
                    let r = val << n;
                    self.set_nzc(r, c);
                    r
                };
                self.regs[rd] = r;
            }
            ThumbOp::LsrImm => {
                let rd = (op & 7) as usize;
                let val = self.regs[(op >> 3 & 7) as usize];
                let n = op >> 6 & 0x1F;
                let (r, c) = if n == 0 {
                    (0, (val & 0x8000_0000) != 0)
                } else {
                    (val >> n, (val & (1 << (n - 1))) != 0)
                };
                self.regs[rd] = r;
                self.set_nzc(r, c);
            }
            ThumbOp::AsrImm => {
                let rd = (op & 7) as usize;
                let val = self.regs[(op >> 3 & 7) as usize];
                let n = op >> 6 & 0x1F;
                let (r, c) = if n == 0 {
                    (((val as i32) >> 31) as u32, (val & 0x8000_0000) != 0)
                } else {
                    (((val as i32) >> n) as u32, (val & (1 << (n - 1))) != 0)
                };
                self.regs[rd] = r;
                self.set_nzc(r, c);
            }
            ThumbOp::AddReg => {
                let rd = (op & 7) as usize;
                let a = self.regs[(op >> 3 & 7) as usize];
                let b = self.regs[(op >> 6 & 7) as usize];
                self.regs[rd] = self.add_flags(a, b, true);
            }
            ThumbOp::SubReg => {
                let rd = (op & 7) as usize;
                let a = self.regs[(op >> 3 & 7) as usize];
                let b = self.regs[(op >> 6 & 7) as usize];
                self.regs[rd] = self.sub_flags(a, b, true);
            }
            ThumbOp::AddImm3 => {
                let rd = (op & 7) as usize;
                let a = self.regs[(op >> 3 & 7) as usize];
                let b = op >> 6 & 7;
                self.regs[rd] = self.add_flags(a, b, true);
            }
            ThumbOp::SubImm3 => {
                let rd = (op & 7) as usize;
                let a = self.regs[(op >> 3 & 7) as usize];
                let b = op >> 6 & 7;
                self.regs[rd] = self.sub_flags(a, b, true);
            }
            ThumbOp::MovImm => {
                let rd = (op >> 8 & 7) as usize;
                let imm = op & 0xFF;
                self.regs[rd] = imm;
                self.set_nz(imm);
            }
            ThumbOp::CmpImm => {
                let rd = (op >> 8 & 7) as usize;
                self.sub_flags(self.regs[rd], op & 0xFF, true);
            }
            ThumbOp::AddImm8 => {
                let rd = (op >> 8 & 7) as usize;
                self.regs[rd] = self.add_flags(self.regs[rd], op & 0xFF, true);
            }
            ThumbOp::SubImm8 => {
                let rd = (op >> 8 & 7) as usize;
                self.regs[rd] = self.sub_flags(self.regs[rd], op & 0xFF, true);
            }
            ThumbOp::AluAnd => {
                let rd = (op & 7) as usize;
                let r = self.regs[rd] & self.regs[(op >> 3 & 7) as usize];
                self.regs[rd] = r;
                self.set_nz(r);
            }
            ThumbOp::AluEor => {
                let rd = (op & 7) as usize;
                let r = self.regs[rd] ^ self.regs[(op >> 3 & 7) as usize];
                self.regs[rd] = r;
                self.set_nz(r);
            }
            ThumbOp::AluLsl => self.thumb_alu_shift(op, 0),
            ThumbOp::AluLsr => self.thumb_alu_shift(op, 1),
            ThumbOp::AluAsr => self.thumb_alu_shift(op, 2),
            ThumbOp::AluRor => self.thumb_alu_shift(op, 3),
            ThumbOp::AluAdc => {
                let rd = (op & 7) as usize;
                let b = self.regs[(op >> 3 & 7) as usize];
                self.regs[rd] = self.adc_flags(self.regs[rd], b, true);
            }
            ThumbOp::AluSbc => {
                let rd = (op & 7) as usize;
                let b = self.regs[(op >> 3 & 7) as usize];
                self.regs[rd] = self.sbc_flags(self.regs[rd], b, true);
            }
            ThumbOp::AluTst => {
                let a = self.regs[(op & 7) as usize];
                let b = self.regs[(op >> 3 & 7) as usize];
                self.set_nz(a & b);
            }
            ThumbOp::AluNeg => {
                let rd = (op & 7) as usize;
                let b = self.regs[(op >> 3 & 7) as usize];
                self.regs[rd] = self.sub_flags(0, b, true);
            }
            ThumbOp::AluCmp => {
                let a = self.regs[(op & 7) as usize];
                let b = self.regs[(op >> 3 & 7) as usize];
                self.sub_flags(a, b, true);
            }
            ThumbOp::AluCmn => {
                let a = self.regs[(op & 7) as usize];
                let b = self.regs[(op >> 3 & 7) as usize];
                self.add_flags(a, b, true);
            }
            ThumbOp::AluOrr => {
                let rd = (op & 7) as usize;
                let r = self.regs[rd] | self.regs[(op >> 3 & 7) as usize];
                self.regs[rd] = r;
                self.set_nz(r);
            }
            ThumbOp::AluMul => {
                let rd = (op & 7) as usize;
                let a = self.regs[rd];
                let r = a.wrapping_mul(self.regs[(op >> 3 & 7) as usize]);
                self.regs[rd] = r;
                self.set_nz(r);
                self.extra_cycles += multiply_cycles(a);
            }
            ThumbOp::AluBic => {
                let rd = (op & 7) as usize;
                let r = self.regs[rd] & !self.regs[(op >> 3 & 7) as usize];
                self.regs[rd] = r;
                self.set_nz(r);
            }
            ThumbOp::AluMvn => {
                let rd = (op & 7) as usize;
                let r = !self.regs[(op >> 3 & 7) as usize];
                self.regs[rd] = r;
                self.set_nz(r);
            }
            ThumbOp::HiAdd => {
                let rd = (op & 7 | op >> 4 & 8) as usize;
                let rs = (op >> 3 & 0xF) as usize;
                self.regs[rd] = self.regs[rd].wrapping_add(self.regs[rs]);
                if rd == 15 {
                    self.extra_cycles |= BRANCHED;
                }
            }
            ThumbOp::HiCmp => {
                let rd = (op & 7 | op >> 4 & 8) as usize;
                let rs = (op >> 3 & 0xF) as usize;
                self.sub_flags(self.regs[rd], self.regs[rs], true);
            }
            ThumbOp::HiMov => {
                let rd = (op & 7 | op >> 4 & 8) as usize;
                let rs = (op >> 3 & 0xF) as usize;
                self.regs[rd] = self.regs[rs];
                if rd == 15 {
                    self.extra_cycles |= BRANCHED;
                }
            }
            ThumbOp::HiBx => {
                let rs = (op >> 3 & 0xF) as usize;
                let v = self.regs[rs];
                if v & 1 != 0 {
                    self.regs[15] = v & !1;
                } else {
                    self.cpsr &= !FLAG_T;
                    self.regs[15] = v & !3;
                }
                self.extra_cycles |= BRANCHED;
            }
            ThumbOp::LdrPc => {
                let rd = (op >> 8 & 7) as usize;
                let addr = (self.regs[15] & !2).wrapping_add((op & 0xFF) * 4);
                self.regs[rd] = self.load32(bus, addr);
                self.extra_cycles += bus.timing.data(self.class, Access::Load32, addr);
            }
            ThumbOp::StrReg => {
                let addr = self.regs[(op >> 3 & 7) as usize]
                    .wrapping_add(self.regs[(op >> 6 & 7) as usize]);
                bus.write32(addr, self.regs[(op & 7) as usize]);
                self.extra_cycles += bus.timing.data(self.class, Access::Store32, addr);
            }
            ThumbOp::StrhReg => {
                let addr = self.regs[(op >> 3 & 7) as usize]
                    .wrapping_add(self.regs[(op >> 6 & 7) as usize]);
                bus.write16(addr, self.regs[(op & 7) as usize] as u16);
                self.extra_cycles += bus.timing.data(self.class, Access::Store16, addr);
            }
            ThumbOp::StrbReg => {
                let addr = self.regs[(op >> 3 & 7) as usize]
                    .wrapping_add(self.regs[(op >> 6 & 7) as usize]);
                bus.write8(addr, self.regs[(op & 7) as usize] as u8);
                self.extra_cycles += bus.timing.data(self.class, Access::Store16, addr);
            }
            ThumbOp::LdsbReg => {
                let addr = self.regs[(op >> 3 & 7) as usize]
                    .wrapping_add(self.regs[(op >> 6 & 7) as usize]);
                self.regs[(op & 7) as usize] = self.load8(bus, addr) as i8 as u32;
                self.extra_cycles += bus.timing.data(self.class, Access::Load16, addr);
            }
            ThumbOp::LdrReg => {
                let addr = self.regs[(op >> 3 & 7) as usize]
                    .wrapping_add(self.regs[(op >> 6 & 7) as usize]);
                self.regs[(op & 7) as usize] = self.load32(bus, addr).rotate_right(8 * (addr & 3));
                self.extra_cycles += bus.timing.data(self.class, Access::Load32, addr);
            }
            ThumbOp::LdrhReg => {
                let addr = self.regs[(op >> 3 & 7) as usize]
                    .wrapping_add(self.regs[(op >> 6 & 7) as usize]);
                self.regs[(op & 7) as usize] =
                    (self.load16(bus, addr) as u32).rotate_right(8 * (addr & 1));
                self.extra_cycles += bus.timing.data(self.class, Access::Load16, addr);
            }
            ThumbOp::LdrbReg => {
                let addr = self.regs[(op >> 3 & 7) as usize]
                    .wrapping_add(self.regs[(op >> 6 & 7) as usize]);
                self.regs[(op & 7) as usize] = self.load8(bus, addr) as u32;
                self.extra_cycles += bus.timing.data(self.class, Access::Load16, addr);
            }
            ThumbOp::LdshReg => {
                let addr = self.regs[(op >> 3 & 7) as usize]
                    .wrapping_add(self.regs[(op >> 6 & 7) as usize]);
                self.regs[(op & 7) as usize] = if addr & 1 != 0 {
                    self.load8(bus, addr) as i8 as u32
                } else {
                    self.load16(bus, addr) as i16 as u32
                };
                self.extra_cycles += bus.timing.data(self.class, Access::Load16, addr);
            }
            ThumbOp::StrImm => {
                let addr = self.regs[(op >> 3 & 7) as usize].wrapping_add((op >> 6 & 0x1F) * 4);
                bus.write32(addr, self.regs[(op & 7) as usize]);
                self.extra_cycles += bus.timing.data(self.class, Access::Store32, addr);
            }
            ThumbOp::LdrImm => {
                let addr = self.regs[(op >> 3 & 7) as usize].wrapping_add((op >> 6 & 0x1F) * 4);
                self.regs[(op & 7) as usize] = self.load32(bus, addr).rotate_right(8 * (addr & 3));
                self.extra_cycles += bus.timing.data(self.class, Access::Load32, addr);
            }
            ThumbOp::StrbImm => {
                let addr = self.regs[(op >> 3 & 7) as usize].wrapping_add(op >> 6 & 0x1F);
                bus.write8(addr, self.regs[(op & 7) as usize] as u8);
                self.extra_cycles += bus.timing.data(self.class, Access::Store16, addr);
            }
            ThumbOp::LdrbImm => {
                let addr = self.regs[(op >> 3 & 7) as usize].wrapping_add(op >> 6 & 0x1F);
                self.regs[(op & 7) as usize] = self.load8(bus, addr) as u32;
                self.extra_cycles += bus.timing.data(self.class, Access::Load16, addr);
            }
            ThumbOp::StrhImm => {
                let addr = self.regs[(op >> 3 & 7) as usize].wrapping_add((op >> 6 & 0x1F) * 2);
                bus.write16(addr, self.regs[(op & 7) as usize] as u16);
                self.extra_cycles += bus.timing.data(self.class, Access::Store16, addr);
            }
            ThumbOp::LdrhImm => {
                let addr = self.regs[(op >> 3 & 7) as usize].wrapping_add((op >> 6 & 0x1F) * 2);
                self.regs[(op & 7) as usize] =
                    (self.load16(bus, addr) as u32).rotate_right(8 * (addr & 1));
                self.extra_cycles += bus.timing.data(self.class, Access::Load16, addr);
            }
            ThumbOp::StrSp => {
                let addr = self.regs[13].wrapping_add((op & 0xFF) * 4);
                bus.write32(addr, self.regs[(op >> 8 & 7) as usize]);
                self.extra_cycles += bus.timing.data(self.class, Access::Store32, addr);
            }
            ThumbOp::LdrSp => {
                let addr = self.regs[13].wrapping_add((op & 0xFF) * 4);
                self.regs[(op >> 8 & 7) as usize] = self.load32(bus, addr).rotate_right(8 * (addr & 3));
                self.extra_cycles += bus.timing.data(self.class, Access::Load32, addr);
            }
            ThumbOp::AddPc => {
                let rd = (op >> 8 & 7) as usize;
                self.regs[rd] = (self.regs[15] & !2).wrapping_add((op & 0xFF) * 4);
            }
            ThumbOp::AddSp => {
                let rd = (op >> 8 & 7) as usize;
                self.regs[rd] = self.regs[13].wrapping_add((op & 0xFF) * 4);
            }
            ThumbOp::AddSpImm => {
                let off = (op & 0x7F) * 4;
                self.regs[13] = if op & 1 << 7 != 0 {
                    self.regs[13].wrapping_sub(off)
                } else {
                    self.regs[13].wrapping_add(off)
                };
            }
            ThumbOp::Push => self.thumb_push(bus, op),
            ThumbOp::Pop => self.thumb_pop(bus, op),
            ThumbOp::Stmia => self.thumb_stmia(bus, op),
            ThumbOp::Ldmia => self.thumb_ldmia(bus, op),
            ThumbOp::Bcond => {
                if self.check_cond(op >> 8 & 0xF) {
                    let off = (op as u8 as i8 as i32 * 2) as u32;
                    self.regs[15] = self.regs[15].wrapping_add(off);
                    self.extra_cycles |= BRANCHED;
                }
            }
            ThumbOp::Swi => self.do_swi(bus, op & 0xFF),
            ThumbOp::B => {
                let off = ((op as i32) << 21 >> 20) as u32;
                self.regs[15] = self.regs[15].wrapping_add(off);
                self.extra_cycles |= BRANCHED;
            }
            ThumbOp::BlHi => {
                let off = ((op as i32) << 21 >> 9) as u32;
                self.regs[14] = self.regs[15].wrapping_add(off);
            }
            ThumbOp::BlLo => {
                let ret = self.regs[15].wrapping_sub(2) | 1;
                self.regs[15] = self.regs[14].wrapping_add((op & 0x7FF) * 2);
                self.regs[14] = ret;
                self.extra_cycles |= BRANCHED;
            }
            ThumbOp::Nop => {}
        }
    }

    #[inline]
    fn thumb_alu_shift(&mut self, op: u32, ty: u32) {
        let rd = (op & 7) as usize;
        let a = self.regs[rd];
        let b = self.regs[(op >> 3 & 7) as usize];
        let mut carry = self.cpsr & FLAG_C != 0;
        let r = shift_by_register(a, ty, b & 0xFF, &mut carry);
        self.regs[rd] = r;
        self.set_nzc(r, carry);
        self.extra_cycles += 1;
    }

    #[inline]
    fn thumb_push(&mut self, bus: &mut Bus, op: u32) {
        let list = op & 0xFF;
        let extra = op & (1 << 8) != 0;
        let n = list.count_ones() + extra as u32;
        let mut addr = self.regs[13].wrapping_sub(4 * n);
        self.regs[13] = addr;
        if n == 0 {
            return;
        }
        let mut m = list;
        while m != 0 {
            let r = m.trailing_zeros() as usize;
            m &= m - 1;
            bus.write32(addr, self.regs[r]);
            addr = addr.wrapping_add(4);
        }
        if extra {
            bus.write32(addr, self.regs[14]);
        }
        self.extra_cycles += bus.timing.multiple(self.class, Access::Store32, self.regs[13], n);
    }

    #[inline]
    fn thumb_pop(&mut self, bus: &mut Bus, op: u32) {
        let list = op & 0xFF;
        let extra = op & (1 << 8) != 0;
        let n = list.count_ones() + extra as u32;
        if n == 0 {
            return;
        }
        let mut addr = self.regs[13];
        self.extra_cycles += bus.timing.multiple(self.class, Access::Load32, addr, n);
        let mut m = list;
        while m != 0 {
            let r = m.trailing_zeros() as usize;
            m &= m - 1;
            self.regs[r] = self.load32(bus, addr);
            addr = addr.wrapping_add(4);
        }
        if extra {
            self.regs[15] = self.load32(bus, addr) & !1;
            addr = addr.wrapping_add(4);
            self.extra_cycles |= BRANCHED;
        }
        self.regs[13] = addr;
    }

    fn thumb_ldmia(&mut self, bus: &mut Bus, op: u32) {
        let rb = (op >> 8 & 7) as usize;
        let list = op & 0xFF;
        let mut addr = self.regs[rb];
        if list == 0 {
            // ARM7TDMI 仕様: 空リストの LDMIA は PC をロードし、rb += 0x40
            self.regs[15] = self.load32(bus, addr) & !1;
            self.extra_cycles |= BRANCHED;
            self.regs[rb] = addr.wrapping_add(0x40);
            self.extra_cycles += bus.timing.data(self.class, Access::Load32, addr);
            return;
        }
        let n = list.count_ones();
        self.extra_cycles += bus.timing.multiple(self.class, Access::Load32, addr, n);
        // LDMIA: ライトバックはロード前（rb がリストにあればロード値が勝つ）
        self.regs[rb] = addr.wrapping_add(4 * n);
        let mut m = list;
        while m != 0 {
            let r = m.trailing_zeros() as usize;
            m &= m - 1;
            self.regs[r] = self.load32(bus, addr);
            addr = addr.wrapping_add(4);
        }
    }

    fn thumb_stmia(&mut self, bus: &mut Bus, op: u32) {
        let rb = (op >> 8 & 7) as usize;
        let list = op & 0xFF;
        let base = self.regs[rb];
        if list == 0 {
            // ARM7TDMI 仕様: 空リストの STMIA は PC+6 (= regs[15]+2) を格納し、rb += 0x40
            bus.write32(base, self.regs[15].wrapping_add(2));
            self.regs[rb] = base.wrapping_add(0x40);
            self.extra_cycles += bus.timing.data(self.class, Access::Store32, base);
            return;
        }
        let n = list.count_ones();
        let mut addr = base;
        let new_base = base.wrapping_add(4 * n);
        let first = list.trailing_zeros() as usize;
        let mut m = list;
        while m != 0 {
            let r = m.trailing_zeros() as usize;
            m &= m - 1;
            // rb 自身の格納値: リスト先頭なら旧値、以降なら書き戻し後の値
            let v = if r == rb && r != first { new_base } else { self.regs[r] };
            bus.write32(addr, v);
            addr = addr.wrapping_add(4);
        }
        self.regs[rb] = new_base;
        self.extra_cycles += bus.timing.multiple(self.class, Access::Store32, base, n);
    }
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use crate::cpu::{FLAG_C, FLAG_T, FLAG_Z};
    use crate::gba::Gba;
    use crate::test_util::{IWRAM, setup, step};

    #[test]
    fn bx_to_thumb_and_back() {
        // BX r1 (bit0=1) で Thumb へ。Thumb 側: MOV r0, #42 / BX r2 で ARM へ復帰
        let mut gba = setup(&[0xE12F_FF11]);
        gba.bus.write16(IWRAM + 0x100, 0x202A); // MOV r0, #42
        gba.bus.write16(IWRAM + 0x102, 0x4710); // BX r2
        gba.cpu.regs[1] = IWRAM + 0x101;
        gba.cpu.regs[2] = IWRAM + 0x10;
        step(&mut gba, 1);
        assert_ne!(gba.cpu.cpsr & FLAG_T, 0);
        assert_eq!(gba.cpu.regs[15], IWRAM + 0x100);
        step(&mut gba, 2);
        assert_eq!(gba.cpu.regs[0], 42);
        assert_eq!(gba.cpu.cpsr & FLAG_T, 0);
        assert_eq!(gba.cpu.regs[15], IWRAM + 0x10);
    }

    #[test]
    fn thumb_push_pop() {
        let mut gba = setup(&[]);
        gba.bus.write16(IWRAM, 0xB501); // PUSH {r0, lr}
        gba.bus.write16(IWRAM + 2, 0xBD02); // POP {r1, pc}
        gba.cpu.regs[15] = IWRAM;
        gba.cpu.cpsr |= FLAG_T;
        gba.cpu.regs[0] = 0x1234;
        gba.cpu.regs[14] = IWRAM + 0x21; // Thumb の戻り先
        let sp = gba.cpu.regs[13];
        step(&mut gba, 2);
        assert_eq!(gba.cpu.regs[1], 0x1234);
        assert_eq!(gba.cpu.regs[15], IWRAM + 0x20);
        assert_eq!(gba.cpu.regs[13], sp);
    }

    #[test]
    fn thumb_bl_pair() {
        let mut gba = setup(&[]);
        // BL +0x10: 前半 0xF000, 後半 0xF806 (offset 0x10 → 前半0, 後半 (0x10-4)/2 +? )
        // target = (pc+4) + 0 + (imm11 << 1)。pc=IWRAM: target = IWRAM+4+0xC = IWRAM+0x10
        gba.bus.write16(IWRAM, 0xF000);
        gba.bus.write16(IWRAM + 2, 0xF806);
        gba.cpu.regs[15] = IWRAM;
        gba.cpu.cpsr |= FLAG_T;
        step(&mut gba, 2);
        assert_eq!(gba.cpu.regs[15], IWRAM + 0x10);
        assert_eq!(gba.cpu.regs[14], (IWRAM + 4) | 1);
    }

    /// Thumb の命令列を IWRAM + `at` に置いて、そこから始める。
    fn thumb(at: u32, ops: &[u16]) -> Gba {
        let mut gba = setup(&[]);
        for (i, &op) in ops.iter().enumerate() {
            gba.bus.write16(IWRAM + at + i as u32 * 2, op);
        }
        gba.cpu.regs[15] = IWRAM + at;
        gba.cpu.cpsr |= FLAG_T;
        gba
    }

    #[test]
    fn thumb_shift_sets_carry_and_branches() {
        // LSL r0, r0, #1 / BEQ +0x10 / BNE 自分自身
        let mut gba = thumb(0, &[0x0040, 0xD006, 0xD1FE]);
        gba.cpu.regs[0] = 0x8000_0000;
        step(&mut gba, 2);
        assert_eq!(gba.cpu.regs[0], 0);
        assert_eq!(gba.cpu.cpsr & (FLAG_C | FLAG_Z), FLAG_C | FLAG_Z);
        assert_eq!(gba.cpu.regs[15], IWRAM + 2 + 4 + 12);

        let mut gba = thumb(0, &[0x0040, 0xD006, 0xD1FE]);
        gba.cpu.regs[0] = 1;
        step(&mut gba, 5);
        assert_eq!(gba.cpu.regs[15], IWRAM + 4);
    }

    #[test]
    fn thumb_pc_relative_load_is_word_aligned() {
        for at in [0, 2] {
            let mut gba = thumb(at, &[0x4801]); // LDR r0, [pc, #4]
            gba.bus.write32(IWRAM + 8, 0xCAFE_BABE);
            step(&mut gba, 1);
            assert_eq!(gba.cpu.regs[0], 0xCAFE_BABE, "+{at}");
        }
    }

    #[test]
    fn thumb_high_registers_and_sp_offset() {
        // ADD r8, r0 / MOV r1, r8 / ADD sp, #-16。どれもフラグを変えない
        let mut gba = thumb(0, &[0x4480, 0x4641, 0xB084]);
        gba.cpu.regs[0] = 0xFFFF_FFFF;
        gba.cpu.regs[8] = 1;
        let (sp, cpsr) = (gba.cpu.regs[13], gba.cpu.cpsr);
        step(&mut gba, 3);
        assert_eq!((gba.cpu.regs[8], gba.cpu.regs[1]), (0, 0));
        assert_eq!((gba.cpu.regs[13], gba.cpu.cpsr), (sp - 16, cpsr));
    }

    #[test]
    fn thumb_stmia_ldmia() {
        // STMIA r1!, {r0, r2} / SUB r1, #8 / LDMIA r1!, {r3, r4}
        let mut gba = thumb(0, &[0xC105, 0x3908, 0xC918]);
        gba.cpu.regs[0] = 0x11;
        gba.cpu.regs[1] = IWRAM + 0x100;
        gba.cpu.regs[2] = 0x22;
        step(&mut gba, 3);
        assert_eq!((gba.cpu.regs[3], gba.cpu.regs[4]), (0x11, 0x22));
        assert_eq!(gba.cpu.regs[1], IWRAM + 0x108);
    }
}
