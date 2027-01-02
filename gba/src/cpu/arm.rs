//! ARM (32bit) 命令セットのデコードと実行。
//!
//! bits [27:20] (8bit) と bits [7:4] (4bit) を結合した 12bit (4,096 エントリ = 4KB) の
//! 静的 LUT (`ARM_LUT`) により、従来の 13 段 if-else チェーンを排除し、
//! 最頻出のデータ処理・ロード/ストア・ブロック転送・分岐を特化ディスパッチする。

use super::{
    BRANCHED, Cpu, FLAG_C, FLAG_T, MODE_SVC, MODE_USR, multiply_cycles, shift_by_immediate,
    shift_by_register,
};
use crate::bus::Bus;
use crate::timing::Access;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArmOp {
    BxOrDp,
    Multiply,
    MultiplyLong,
    SwapOrHalfword,
    Halfword,
    MrsOrDp,
    MsrRegOrDp,
    MsrImmOrDp,
    // 即値データ処理 (I=1)
    AndImm,
    EorImm,
    SubImm,
    SubImmS,
    AddImm,
    AddImmS,
    TstImm,
    CmpImm,
    OrrImm,
    MovImm,
    MovImmS,
    // レジスタ即値シフトデータ処理 (I=0, bit4=0)
    AndReg,
    EorReg,
    SubReg,
    SubRegS,
    AddReg,
    AddRegS,
    TstReg,
    CmpReg,
    OrrReg,
    MovReg,
    // 汎用データ処理（その他オペコード / レジスタシフト / 論理 S=1 等）
    DpGeneric,
    // シングル転送
    LdrImm,
    StrImm,
    LdrbImm,
    StrbImm,
    SingleTransferReg,
    // ブロック転送 / 分岐 / SWI
    Ldm,
    Stm,
    B,
    Bl,
    Swi,
    Nop,
}

const ARM_LUT: [ArmOp; 4096] = {
    let mut t = [ArmOp::Nop; 4096];
    let mut idx = 0usize;
    while idx < 4096 {
        let b27_20 = (idx >> 4) as u32;
        let b7_4 = (idx & 0xF) as u32;
        t[idx] = if b27_20 == 0x12 && b7_4 == 0x1 {
            ArmOp::BxOrDp
        } else if (b27_20 & 0xFC) == 0x00 && b7_4 == 0x9 {
            ArmOp::Multiply
        } else if (b27_20 & 0xF8) == 0x08 && b7_4 == 0x9 {
            ArmOp::MultiplyLong
        } else if (b27_20 & 0xFB) == 0x10 && b7_4 == 0x9 {
            ArmOp::SwapOrHalfword
        } else if (b27_20 & 0xE0) == 0x00 && (b7_4 & 0x9) == 0x9 {
            ArmOp::Halfword
        } else if (b27_20 & 0xFB) == 0x10 && b7_4 == 0x0 {
            ArmOp::MrsOrDp
        } else if (b27_20 & 0xFB) == 0x12 && b7_4 == 0x0 {
            ArmOp::MsrRegOrDp
        } else if (b27_20 & 0xFB) == 0x32 {
            ArmOp::MsrImmOrDp
        } else if (b27_20 & 0xC0) == 0x00 {
            let imm = (b27_20 & 0x20) != 0;
            let opcode = (b27_20 >> 1) & 0xF;
            let s = (b27_20 & 1) != 0;
            if imm {
                match (opcode, s) {
                    (0x0, false) => ArmOp::AndImm,
                    (0x1, false) => ArmOp::EorImm,
                    (0x2, false) => ArmOp::SubImm,
                    (0x2, true) => ArmOp::SubImmS,
                    (0x4, false) => ArmOp::AddImm,
                    (0x4, true) => ArmOp::AddImmS,
                    (0x8, true) => ArmOp::TstImm,
                    (0xA, true) => ArmOp::CmpImm,
                    (0xC, false) => ArmOp::OrrImm,
                    (0xD, false) => ArmOp::MovImm,
                    (0xD, true) => ArmOp::MovImmS,
                    _ => ArmOp::DpGeneric,
                }
            } else if (b7_4 & 1) == 0 {
                match (opcode, s) {
                    (0x0, false) => ArmOp::AndReg,
                    (0x1, false) => ArmOp::EorReg,
                    (0x2, false) => ArmOp::SubReg,
                    (0x2, true) => ArmOp::SubRegS,
                    (0x4, false) => ArmOp::AddReg,
                    (0x4, true) => ArmOp::AddRegS,
                    (0x8, true) => ArmOp::TstReg,
                    (0xA, true) => ArmOp::CmpReg,
                    (0xC, false) => ArmOp::OrrReg,
                    (0xD, false) => ArmOp::MovReg,
                    _ => ArmOp::DpGeneric,
                }
            } else {
                ArmOp::DpGeneric
            }
        } else if (b27_20 & 0xC0) == 0x40 {
            let reg_off = (b27_20 & 0x20) != 0;
            let byte = (b27_20 & 0x04) != 0;
            let load = (b27_20 & 0x01) != 0;
            if reg_off {
                ArmOp::SingleTransferReg
            } else {
                match (load, byte) {
                    (true, false) => ArmOp::LdrImm,
                    (false, false) => ArmOp::StrImm,
                    (true, true) => ArmOp::LdrbImm,
                    (false, true) => ArmOp::StrbImm,
                }
            }
        } else if (b27_20 & 0xE0) == 0x80 {
            if (b27_20 & 0x01) != 0 { ArmOp::Ldm } else { ArmOp::Stm }
        } else if (b27_20 & 0xE0) == 0xA0 {
            if (b27_20 & 0x10) != 0 { ArmOp::Bl } else { ArmOp::B }
        } else if (b27_20 & 0xF0) == 0xF0 {
            ArmOp::Swi
        } else {
            ArmOp::Nop
        };
        idx += 1;
    }
    t
};

/// `S=0` / 算術命令用の即値シフト（キャリー出力不要）。
#[inline(always)]
fn shift_imm_no_carry(val: u32, op: u32, old_c: u32) -> u32 {
    let ty = (op >> 5) & 3;
    let amount = (op >> 7) & 0x1F;
    if (op & 0xFF0) == 0 {
        return val;
    }
    match ty {
        0 => val << amount,
        1 => if amount == 0 { 0 } else { val >> amount },
        2 => if amount == 0 { ((val as i32) >> 31) as u32 } else { ((val as i32) >> amount) as u32 },
        _ => if amount == 0 { (val >> 1) | (old_c << 31) } else { val.rotate_right(amount) },
    }
}

impl Cpu {
    #[inline(always)]
    pub(super) fn exec_arm(&mut self, bus: &mut Bus, op: u32) -> u32 {
        let mut extra = 0;
        let lut_idx = (((op >> 16) & 0xFF0) | ((op >> 4) & 0x0F)) as usize;
        match ARM_LUT[lut_idx] {
            ArmOp::AddImm => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = (op & 0xFF).rotate_right((op >> 8 & 0xF) * 2);
                self.regs[rd] = self.regs[rn].wrapping_add(op2);
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::AddImmS => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = (op & 0xFF).rotate_right((op >> 8 & 0xF) * 2);
                let r = self.add_flags(self.regs[rn], op2, true);
                self.regs[rd] = r;
                if rd == 15 {
                    extra |= BRANCHED;
                    self.restore_cpsr(bus);
                }
            }
            ArmOp::SubImm => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = (op & 0xFF).rotate_right((op >> 8 & 0xF) * 2);
                self.regs[rd] = self.regs[rn].wrapping_sub(op2);
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::SubImmS => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = (op & 0xFF).rotate_right((op >> 8 & 0xF) * 2);
                let r = self.sub_flags(self.regs[rn], op2, true);
                self.regs[rd] = r;
                if rd == 15 {
                    extra |= BRANCHED;
                    self.restore_cpsr(bus);
                }
            }
            ArmOp::MovImm => {
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = (op & 0xFF).rotate_right((op >> 8 & 0xF) * 2);
                self.regs[rd] = op2;
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::MovImmS => {
                let rd = (op >> 12 & 0xF) as usize;
                let rot = (op >> 8 & 0xF) * 2;
                let op2 = (op & 0xFF).rotate_right(rot);
                if rot != 0 {
                    self.set_nzc(op2, op2 >> 31 != 0);
                } else {
                    self.set_nz(op2);
                }
                self.regs[rd] = op2;
                if rd == 15 {
                    extra |= BRANCHED;
                    self.restore_cpsr(bus);
                }
            }
            ArmOp::AndImm => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = (op & 0xFF).rotate_right((op >> 8 & 0xF) * 2);
                self.regs[rd] = self.regs[rn] & op2;
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::EorImm => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = (op & 0xFF).rotate_right((op >> 8 & 0xF) * 2);
                self.regs[rd] = self.regs[rn] ^ op2;
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::OrrImm => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = (op & 0xFF).rotate_right((op >> 8 & 0xF) * 2);
                self.regs[rd] = self.regs[rn] | op2;
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::TstImm => {
                let rn = (op >> 16 & 0xF) as usize;
                let rot = (op >> 8 & 0xF) * 2;
                let op2 = (op & 0xFF).rotate_right(rot);
                let r = self.regs[rn] & op2;
                if rot != 0 {
                    self.set_nzc(r, op2 >> 31 != 0);
                } else {
                    self.set_nz(r);
                }
                if (op >> 12 & 0xF) == 15 {
                    self.restore_cpsr(bus);
                }
            }
            ArmOp::CmpImm => {
                let rn = (op >> 16 & 0xF) as usize;
                let op2 = (op & 0xFF).rotate_right((op >> 8 & 0xF) * 2);
                self.sub_flags(self.regs[rn], op2, true);
                if (op >> 12 & 0xF) == 15 {
                    self.restore_cpsr(bus);
                }
            }
            ArmOp::AddReg => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = shift_imm_no_carry(self.regs[(op & 0xF) as usize], op, (self.cpsr >> 29) & 1);
                self.regs[rd] = self.regs[rn].wrapping_add(op2);
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::AddRegS => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = shift_imm_no_carry(self.regs[(op & 0xF) as usize], op, (self.cpsr >> 29) & 1);
                let r = self.add_flags(self.regs[rn], op2, true);
                self.regs[rd] = r;
                if rd == 15 {
                    extra |= BRANCHED;
                    self.restore_cpsr(bus);
                }
            }
            ArmOp::SubReg => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = shift_imm_no_carry(self.regs[(op & 0xF) as usize], op, (self.cpsr >> 29) & 1);
                self.regs[rd] = self.regs[rn].wrapping_sub(op2);
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::SubRegS => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = shift_imm_no_carry(self.regs[(op & 0xF) as usize], op, (self.cpsr >> 29) & 1);
                let r = self.sub_flags(self.regs[rn], op2, true);
                self.regs[rd] = r;
                if rd == 15 {
                    extra |= BRANCHED;
                    self.restore_cpsr(bus);
                }
            }
            ArmOp::EorReg => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = shift_imm_no_carry(self.regs[(op & 0xF) as usize], op, (self.cpsr >> 29) & 1);
                self.regs[rd] = self.regs[rn] ^ op2;
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::AndReg => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = shift_imm_no_carry(self.regs[(op & 0xF) as usize], op, (self.cpsr >> 29) & 1);
                self.regs[rd] = self.regs[rn] & op2;
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::OrrReg => {
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = shift_imm_no_carry(self.regs[(op & 0xF) as usize], op, (self.cpsr >> 29) & 1);
                self.regs[rd] = self.regs[rn] | op2;
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::MovReg => {
                let rd = (op >> 12 & 0xF) as usize;
                let op2 = shift_imm_no_carry(self.regs[(op & 0xF) as usize], op, (self.cpsr >> 29) & 1);
                self.regs[rd] = op2;
                if rd == 15 {
                    extra |= BRANCHED;
                }
            }
            ArmOp::TstReg => {
                let rn = (op >> 16 & 0xF) as usize;
                let mut carry = self.cpsr & FLAG_C != 0;
                let op2 = shift_by_immediate(
                    self.regs[(op & 0xF) as usize],
                    op >> 5 & 3,
                    op >> 7 & 0x1F,
                    &mut carry,
                );
                self.set_nzc(self.regs[rn] & op2, carry);
                if (op >> 12 & 0xF) == 15 {
                    self.restore_cpsr(bus);
                }
            }
            ArmOp::CmpReg => {
                let rn = (op >> 16 & 0xF) as usize;
                let op2 = shift_imm_no_carry(self.regs[(op & 0xF) as usize], op, (self.cpsr >> 29) & 1);
                self.sub_flags(self.regs[rn], op2, true);
                if (op >> 12 & 0xF) == 15 {
                    self.restore_cpsr(bus);
                }
            }
            ArmOp::DpGeneric => extra = self.arm_data_processing(bus, op),
            ArmOp::LdrImm => {
                let pre = op & (1 << 24) != 0;
                let up = op & (1 << 23) != 0;
                let wb = op & (1 << 21) != 0;
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let off = op & 0xFFF;
                let base = self.regs[rn];
                let target = if up { base.wrapping_add(off) } else { base.wrapping_sub(off) };
                let addr = if pre { target } else { base };
                let v = self.load32(bus, addr).rotate_right(8 * (addr & 3));
                if (!pre || wb) && rn != rd {
                    self.regs[rn] = target;
                }
                self.regs[rd] = v;
                if rd == 15 {
                    extra |= BRANCHED;
                }
                extra += bus.timing.data(self.class, Access::Load32, addr);
            }
            ArmOp::StrImm => {
                let pre = op & (1 << 24) != 0;
                let up = op & (1 << 23) != 0;
                let wb = op & (1 << 21) != 0;
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let off = op & 0xFFF;
                let base = self.regs[rn];
                let target = if up { base.wrapping_add(off) } else { base.wrapping_sub(off) };
                let addr = if pre { target } else { base };
                let v = self.regs[rd].wrapping_add(if rd == 15 { 4 } else { 0 });
                bus.write32(addr, v);
                if !pre || wb {
                    self.regs[rn] = target;
                }
                extra += bus.timing.data(self.class, Access::Store32, addr);
            }
            ArmOp::LdrbImm => {
                let pre = op & (1 << 24) != 0;
                let up = op & (1 << 23) != 0;
                let wb = op & (1 << 21) != 0;
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let off = op & 0xFFF;
                let base = self.regs[rn];
                let target = if up { base.wrapping_add(off) } else { base.wrapping_sub(off) };
                let addr = if pre { target } else { base };
                let v = self.load8(bus, addr) as u32;
                if (!pre || wb) && rn != rd {
                    self.regs[rn] = target;
                }
                self.regs[rd] = v;
                if rd == 15 {
                    extra |= BRANCHED;
                }
                extra += bus.timing.data(self.class, Access::Load16, addr);
            }
            ArmOp::StrbImm => {
                let pre = op & (1 << 24) != 0;
                let up = op & (1 << 23) != 0;
                let wb = op & (1 << 21) != 0;
                let rn = (op >> 16 & 0xF) as usize;
                let rd = (op >> 12 & 0xF) as usize;
                let off = op & 0xFFF;
                let base = self.regs[rn];
                let target = if up { base.wrapping_add(off) } else { base.wrapping_sub(off) };
                let addr = if pre { target } else { base };
                let v = self.regs[rd].wrapping_add(if rd == 15 { 4 } else { 0 });
                bus.write8(addr, v as u8);
                if !pre || wb {
                    self.regs[rn] = target;
                }
                extra += bus.timing.data(self.class, Access::Store16, addr);
            }
            ArmOp::SingleTransferReg => extra = self.arm_single_transfer(bus, op),
            ArmOp::Ldm => extra = self.arm_ldm(bus, op),
            ArmOp::Stm => extra = self.arm_stm(bus, op),
            ArmOp::B => {
                let off = ((op as i32) << 8 >> 6) as u32;
                self.regs[15] = self.regs[15].wrapping_add(off);
                extra |= BRANCHED;
            }
            ArmOp::Bl => {
                let off = ((op as i32) << 8 >> 6) as u32;
                self.regs[14] = self.regs[15].wrapping_sub(4);
                self.regs[15] = self.regs[15].wrapping_add(off);
                extra |= BRANCHED;
            }
            ArmOp::Multiply => extra = self.arm_multiply(op),
            ArmOp::MultiplyLong => extra = self.arm_multiply_long(op),
            ArmOp::Halfword => extra = self.arm_halfword(bus, op),
            ArmOp::BxOrDp => {
                if op & 0x0FFF_FFF0 == 0x012F_FF10 {
                    extra = self.arm_bx(op);
                } else {
                    extra = self.arm_data_processing(bus, op);
                }
            }
            ArmOp::SwapOrHalfword => {
                if op & 0x0FB0_0FF0 == 0x0100_0090 {
                    extra = self.arm_swap(bus, op);
                } else {
                    extra = self.arm_halfword(bus, op);
                }
            }
            ArmOp::MrsOrDp => {
                if op & 0x0FBF_0FFF == 0x010F_0000 {
                    self.arm_mrs(op);
                } else {
                    extra = self.arm_data_processing(bus, op);
                }
            }
            ArmOp::MsrRegOrDp => {
                if op & 0x0FB0_FFF0 == 0x0120_F000 {
                    self.arm_msr(bus, op, false);
                } else {
                    extra = self.arm_data_processing(bus, op);
                }
            }
            ArmOp::MsrImmOrDp => {
                if op & 0x0FB0_F000 == 0x0320_F000 {
                    self.arm_msr(bus, op, true);
                } else {
                    extra = self.arm_data_processing(bus, op);
                }
            }
            ArmOp::Swi => extra = self.do_swi(bus, op >> 16 & 0xFF),
            ArmOp::Nop => {}
        }
        extra
    }

    fn arm_bx(&mut self, op: u32) -> u32 {
        let v = self.regs[(op & 0xF) as usize];
        if v & 1 != 0 {
            self.cpsr |= FLAG_T;
            self.regs[15] = v & !1;
        } else {
            self.cpsr &= !FLAG_T;
            self.regs[15] = v & !3;
        }
        BRANCHED
    }

    /// オペランド 2 のレジスタシフト形。シフト量レジスタ指定時は r15 が +12 で読める。
    fn shifted_register(&mut self, op: u32, carry: &mut bool) -> u32 {
        let rm = (op & 0xF) as usize;
        let ty = op >> 5 & 3;
        if op & 1 << 4 != 0 {
            let amount = self.regs[(op >> 8 & 0xF) as usize] & 0xFF;
            let mut val = self.regs[rm];
            if rm == 15 {
                val = val.wrapping_add(4);
            }
            shift_by_register(val, ty, amount, carry)
        } else {
            shift_by_immediate(self.regs[rm], ty, op >> 7 & 0x1F, carry)
        }
    }

    fn arm_data_processing(&mut self, bus: &mut Bus, op: u32) -> u32 {
        let opcode = op >> 21 & 0xF;
        let s = op & 1 << 20 != 0;
        let rn = (op >> 16 & 0xF) as usize;
        let rd = (op >> 12 & 0xF) as usize;
        let mut carry = self.cpsr & FLAG_C != 0;
        let reg_shift = op & 1 << 25 == 0 && op & 1 << 4 != 0;
        let mut extra = reg_shift as u32;

        let op2 = if op & 1 << 25 != 0 {
            let rot = (op >> 8 & 0xF) * 2;
            let v = (op & 0xFF).rotate_right(rot);
            if rot != 0 {
                carry = v >> 31 != 0;
            }
            v
        } else {
            self.shifted_register(op, &mut carry)
        };
        let mut a = self.regs[rn];
        if rn == 15 && reg_shift {
            a = a.wrapping_add(4);
        }

        let result = match opcode {
            0x0 | 0x8 => a & op2,                       // AND / TST
            0x1 | 0x9 => a ^ op2,                       // EOR / TEQ
            0x2 | 0xA => self.sub_flags(a, op2, s),     // SUB / CMP
            0x3 => self.sub_flags(op2, a, s),           // RSB
            0x4 | 0xB => self.add_flags(a, op2, s),     // ADD / CMN
            0x5 => self.adc_flags(a, op2, s),           // ADC
            0x6 => self.sbc_flags(a, op2, s),           // SBC
            0x7 => self.sbc_flags(op2, a, s),           // RSC
            0xC => a | op2,                             // ORR
            0xD => op2,                                 // MOV
            0xE => a & !op2,                            // BIC
            _ => !op2,                                  // MVN
        };
        if s && matches!(opcode, 0x0 | 0x1 | 0x8 | 0x9 | 0xC | 0xD | 0xE | 0xF) {
            self.set_nzc(result, carry);
        }
        if !(0x8..=0xB).contains(&opcode) {
            self.regs[rd] = result;
            if rd == 15 {
                extra |= BRANCHED;
                if s {
                    self.restore_cpsr(bus);
                }
            }
        } else if rd == 15 && s {
            self.restore_cpsr(bus);
        }
        extra
    }

    #[inline]
    fn arm_multiply(&mut self, op: u32) -> u32 {
        let rd = (op >> 16 & 0xF) as usize;
        let rn = (op >> 12 & 0xF) as usize;
        let rs = (op >> 8 & 0xF) as usize;
        let rm = (op & 0xF) as usize;
        let rs_val = self.regs[rs];
        let mut r = self.regs[rm].wrapping_mul(rs_val);
        if op & 1 << 21 != 0 {
            r = r.wrapping_add(self.regs[rn]);
        }
        self.regs[rd] = r;
        if op & 1 << 20 != 0 {
            self.set_nz(r);
        }
        multiply_cycles(rs_val) + (op >> 21 & 1)
    }

    fn arm_multiply_long(&mut self, op: u32) -> u32 {
        let rdhi = (op >> 16 & 0xF) as usize;
        let rdlo = (op >> 12 & 0xF) as usize;
        let rs = (op >> 8 & 0xF) as usize;
        let rm = (op & 0xF) as usize;
        let rs_val = self.regs[rs];
        let mut r = if op & 1 << 22 != 0 {
            (self.regs[rm] as i32 as i64).wrapping_mul(self.regs[rs] as i32 as i64) as u64
        } else {
            self.regs[rm] as u64 * self.regs[rs] as u64
        };
        if op & 1 << 21 != 0 {
            r = r.wrapping_add((self.regs[rdhi] as u64) << 32 | self.regs[rdlo] as u64);
        }
        self.regs[rdhi] = (r >> 32) as u32;
        self.regs[rdlo] = r as u32;
        if op & 1 << 20 != 0 {
            self.cpsr = self.cpsr & !(super::FLAG_N | super::FLAG_Z)
                | if r == 0 { super::FLAG_Z } else { 0 }
                | ((r >> 32) as u32 & super::FLAG_N);
        }
        multiply_cycles(rs_val) + 1 + (op >> 21 & 1)
    }

    fn arm_swap(&mut self, bus: &mut Bus, op: u32) -> u32 {
        let rn = (op >> 16 & 0xF) as usize;
        let rd = (op >> 12 & 0xF) as usize;
        let rm = (op & 0xF) as usize;
        let addr = self.regs[rn];
        if op & 1 << 22 != 0 {
            let v = self.load8(bus, addr);
            bus.write8(addr, self.regs[rm] as u8);
            self.regs[rd] = v as u32;
        } else {
            let v = self.load32(bus, addr).rotate_right(8 * (addr & 3));
            bus.write32(addr, self.regs[rm]);
            self.regs[rd] = v;
        }
        bus.timing.data(self.class, Access::Load32, addr) + bus.timing.data(self.class, Access::Store32, addr)
    }

    fn arm_mrs(&mut self, op: u32) {
        let rd = (op >> 12 & 0xF) as usize;
        self.regs[rd] = if op & 1 << 22 != 0 { self.spsr() } else { self.cpsr };
    }

    fn arm_msr(&mut self, bus: &mut Bus, op: u32, imm: bool) {
        let val = if imm {
            (op & 0xFF).rotate_right((op >> 8 & 0xF) * 2)
        } else {
            self.regs[(op & 0xF) as usize]
        };
        let mut mask = 0u32;
        for (bit, m) in [(16, 0xFFu32), (17, 0xFF00), (18, 0xFF_0000), (19, 0xFF00_0000)] {
            if op & 1 << bit != 0 {
                mask |= m;
            }
        }
        if op & 1 << 22 != 0 {
            self.set_spsr(self.spsr() & !mask | val & mask);
        } else {
            if self.mode() == MODE_USR {
                mask &= 0xFF00_0000; // ユーザーモードは制御ビット変更不可
            }
            if mask & 0x1F != 0 {
                self.set_mode(val & 0x1F);
            }
            // T ビットは MSR で変更できない
            let mask = mask & !FLAG_T;
            self.cpsr = self.cpsr & !mask | val & mask;
            bus.batch.stop();
        }
    }

    fn arm_halfword(&mut self, bus: &mut Bus, op: u32) -> u32 {
        let mut extra = 0;
        let pre = op & 1 << 24 != 0;
        let up = op & 1 << 23 != 0;
        let wb = op & 1 << 21 != 0;
        let load = op & 1 << 20 != 0;
        let rn = (op >> 16 & 0xF) as usize;
        let rd = (op >> 12 & 0xF) as usize;
        let off = if op & 1 << 22 != 0 {
            op >> 4 & 0xF0 | op & 0xF
        } else {
            self.regs[(op & 0xF) as usize]
        };
        let base = self.regs[rn];
        let target = if up { base.wrapping_add(off) } else { base.wrapping_sub(off) };
        let addr = if pre { target } else { base };

        if load {
            let v = match op >> 5 & 3 {
                // LDRH: 奇数アドレスはローテートして読める (ARM7 の挙動)
                1 => (self.load16(bus, addr) as u32).rotate_right(8 * (addr & 1)),
                2 => self.load8(bus, addr) as i8 as u32,
                // LDRSH: 奇数アドレスは LDRSB 相当
                _ => {
                    if addr & 1 != 0 {
                        self.load8(bus, addr) as i8 as u32
                    } else {
                        self.load16(bus, addr) as i16 as u32
                    }
                }
            };
            if (!pre || wb) && rn != rd {
                self.regs[rn] = target;
            }
            self.regs[rd] = v;
            if rd == 15 {
                extra |= BRANCHED;
            }
        } else {
            // STRH のみ（SH=2,3 のストアは ARMv4 では未定義）
            let v = self.regs[rd].wrapping_add(if rd == 15 { 4 } else { 0 });
            bus.write16(addr, v as u16);
            if !pre || wb {
                self.regs[rn] = target;
            }
        }
        let access = if load { Access::Load16 } else { Access::Store16 };
        extra + bus.timing.data(self.class, access, addr)
    }

    fn arm_single_transfer(&mut self, bus: &mut Bus, op: u32) -> u32 {
        let mut extra = 0;
        let pre = op & 1 << 24 != 0;
        let up = op & 1 << 23 != 0;
        let byte = op & 1 << 22 != 0;
        let wb = op & 1 << 21 != 0;
        let load = op & 1 << 20 != 0;
        let rn = (op >> 16 & 0xF) as usize;
        let rd = (op >> 12 & 0xF) as usize;
        let off = if op & 1 << 25 != 0 {
            // レジスタオフセットは即値シフト形のみ（キャリーは捨てる）
            shift_imm_no_carry(self.regs[(op & 0xF) as usize], op, (self.cpsr >> 29) & 1)
        } else {
            op & 0xFFF
        };
        let base = self.regs[rn];
        let target = if up { base.wrapping_add(off) } else { base.wrapping_sub(off) };
        let addr = if pre { target } else { base };

        if load {
            let v = if byte {
                self.load8(bus, addr) as u32
            } else {
                // 非アラインロードはローテートして読める
                self.load32(bus, addr).rotate_right(8 * (addr & 3))
            };
            if (!pre || wb) && rn != rd {
                self.regs[rn] = target;
            }
            self.regs[rd] = v;
            if rd == 15 {
                extra |= BRANCHED;
            }
        } else {
            // STR r15 は PC+12 を格納する
            let v = self.regs[rd].wrapping_add(if rd == 15 { 4 } else { 0 });
            if byte {
                bus.write8(addr, v as u8);
            } else {
                bus.write32(addr, v);
            }
            if !pre || wb {
                self.regs[rn] = target;
            }
        }
        let access = match (load, byte) {
            (true, true) => Access::Load16,
            (true, false) => Access::Load32,
            (false, true) => Access::Store16,
            (false, false) => Access::Store32,
        };
        extra + bus.timing.data(self.class, access, addr)
    }

    #[inline]
    fn arm_ldm(&mut self, bus: &mut Bus, op: u32) -> u32 {
        let pre = op & 1 << 24 != 0;
        let up = op & 1 << 23 != 0;
        let s = op & 1 << 22 != 0;
        let wb = op & 1 << 21 != 0;
        let rn = (op >> 16 & 0xF) as usize;
        let list = op & 0xFFFF;
        let base = self.regs[rn];
        if list == 0 {
            // ARM7TDMI 仕様: 空リストの LDM は PC をロードし、wb 時は rn ± 0x40
            let (addr, new_base) = if up {
                (if pre { base.wrapping_add(4) } else { base }, base.wrapping_add(0x40))
            } else {
                let low = base.wrapping_sub(0x40);
                (if pre { low } else { low.wrapping_add(4) }, low)
            };
            self.regs[15] = self.load32(bus, addr);
            if s {
                self.restore_cpsr(bus);
            }
            if wb {
                self.regs[rn] = new_base;
            }
            return BRANCHED | bus.timing.data(self.class, Access::Load32, addr);
        }
        let mut extra = 0;
        let n = list.count_ones();
        let (mut addr, new_base) = if up {
            (if pre { base.wrapping_add(4) } else { base }, base.wrapping_add(4 * n))
        } else {
            let low = base.wrapping_sub(4 * n);
            (if pre { low } else { low.wrapping_add(4) }, low)
        };
        let user_bank = s && list & 0x8000 == 0;
        if wb && list & 1 << rn == 0 {
            self.regs[rn] = new_base;
        }
        if !user_bank {
            self.load_multiple(bus, list, addr, n);
            if list & 0x8000 != 0 {
                extra |= BRANCHED;
                if s {
                    self.restore_cpsr(bus);
                }
            }
        } else {
            let mut m = list;
            while m != 0 {
                let r = m.trailing_zeros() as usize;
                m &= m - 1;
                let v = self.load32(bus, addr);
                addr = addr.wrapping_add(4);
                self.set_user_reg(r, v);
            }
        }
        extra + bus.timing.multiple(self.class, Access::Load32, base, n)
    }

    #[inline]
    fn arm_stm(&mut self, bus: &mut Bus, op: u32) -> u32 {
        let pre = op & 1 << 24 != 0;
        let up = op & 1 << 23 != 0;
        let s = op & 1 << 22 != 0;
        let wb = op & 1 << 21 != 0;
        let rn = (op >> 16 & 0xF) as usize;
        let list = op & 0xFFFF;
        let base = self.regs[rn];
        if list == 0 {
            // ARM7TDMI 仕様: 空リストの STM は PC+12 (= regs[15]+4) を格納し、wb 時は rn ± 0x40
            let (addr, new_base) = if up {
                (if pre { base.wrapping_add(4) } else { base }, base.wrapping_add(0x40))
            } else {
                let low = base.wrapping_sub(0x40);
                (if pre { low } else { low.wrapping_add(4) }, low)
            };
            bus.write32(addr, self.regs[15].wrapping_add(4));
            if wb {
                self.regs[rn] = new_base;
            }
            return bus.timing.data(self.class, Access::Store32, addr);
        }
        let n = list.count_ones();
        let (mut addr, new_base) = if up {
            (if pre { base.wrapping_add(4) } else { base }, base.wrapping_add(4 * n))
        } else {
            let low = base.wrapping_sub(4 * n);
            (if pre { low } else { low.wrapping_add(4) }, low)
        };
        let first = list.trailing_zeros() as usize;
        if !s && list & 0x8000 == 0 {
            // ベースもリストにあれば、先頭なら旧値、それ以外は書き戻し後の値を格納する
            if wb && rn != first {
                self.regs[rn] = new_base;
            }
            self.store_multiple(bus, list, addr, n);
        } else {
            let mut m = list;
            while m != 0 {
                let r = m.trailing_zeros() as usize;
                m &= m - 1;
                let v = if r == 15 {
                    self.regs[15].wrapping_add(4) // PC+12
                } else if r == rn && !s {
                    if r == first || !wb { base } else { new_base }
                } else if s {
                    self.user_reg(r)
                } else {
                    self.regs[r]
                };
                bus.write32(addr, v);
                addr = addr.wrapping_add(4);
            }
        }
        if wb {
            self.regs[rn] = new_base;
        }
        bus.timing.multiple(self.class, Access::Store32, base, n)
    }

    pub(super) fn do_swi(&mut self, bus: &mut Bus, num: u32) -> u32 {
        self.swi_extra = 0;
        if self.hle_bios {
            super::swi::execute(self, bus, num);
            self.bios_bus = super::bios_bus::SWI;
        } else {
            let lr = self.regs[15].wrapping_sub(if self.thumb() { 2 } else { 4 });
            self.exception(MODE_SVC, 0x08, lr);
        }
        self.swi_extra
    }
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use crate::cpu::{FLAG_C, FLAG_N, FLAG_V, FLAG_Z, MODE_IRQ, MODE_SYS};
    use crate::test_util::{IWRAM, setup, step};

    #[test]
    fn arm_mov_imm_flags() {
        // MOVS r0, #0 / MOV r1, #0xFF000000 (0xFF ror 8)
        let mut gba = setup(&[0xE3B0_0000, 0xE3A0_14FF]);
        step(&mut gba, 2);
        assert_eq!(gba.cpu.regs[0], 0);
        assert_ne!(gba.cpu.cpsr & FLAG_Z, 0);
        assert_eq!(gba.cpu.regs[1], 0xFF00_0000);
    }

    #[test]
    fn ldm_stm_wrap_at_the_end_of_iwram() {
        // 2 語目から、IWRAM の先頭へ折り返す
        let mut gba = setup(&[]);
        gba.cpu.regs[..4].copy_from_slice(&[0x11, IWRAM + 0x7FFC, IWRAM + 0x8008, 0x33]);
        gba.cpu.regs[15] = IWRAM + 0x100;
        gba.bus.write32(IWRAM + 0x100, 0xE8A1_000D); // stmia r1!, {r0, r2, r3}
        gba.bus.write32(IWRAM + 0x104, 0xE932_0070); // ldmdb r2!, {r4-r6}
        step(&mut gba, 2);
        assert_eq!(gba.cpu.regs[4..7], [0x11, IWRAM + 0x8008, 0x33]);
        assert_eq!(gba.cpu.regs[1..3], [IWRAM + 0x8008, IWRAM + 0x7FFC]);
        assert_eq!(gba.bus.read32(IWRAM), IWRAM + 0x8008);
    }

    #[test]
    fn arm_add_sub_flags() {
        // ADDS r1, r0, r0 (r0=0xFF000000): C=1, N=1, V=0
        let mut gba = setup(&[0xE090_1000, 0xE150_0000]); // ADDS / CMP r0, r0
        gba.cpu.regs[0] = 0xFF00_0000;
        step(&mut gba, 1);
        assert_eq!(gba.cpu.regs[1], 0xFE00_0000);
        assert_ne!(gba.cpu.cpsr & FLAG_C, 0);
        assert_ne!(gba.cpu.cpsr & FLAG_N, 0);
        assert_eq!(gba.cpu.cpsr & FLAG_V, 0);
        step(&mut gba, 1); // CMP r0, r0: Z=1, C=1 (ボローなし)
        assert_ne!(gba.cpu.cpsr & FLAG_Z, 0);
        assert_ne!(gba.cpu.cpsr & FLAG_C, 0);
    }

    #[test]
    fn arm_overflow_flag() {
        // ADDS r2, r0, r1 (0x7FFFFFFF + 1): V=1
        let mut gba = setup(&[0xE090_2001]);
        gba.cpu.regs[0] = 0x7FFF_FFFF;
        gba.cpu.regs[1] = 1;
        step(&mut gba, 1);
        assert_eq!(gba.cpu.regs[2], 0x8000_0000);
        assert_ne!(gba.cpu.cpsr & FLAG_V, 0);
        assert_eq!(gba.cpu.cpsr & FLAG_C, 0);
    }

    #[test]
    fn arm_shifter_lsr32() {
        // MOVS r1, r0, LSR #0 は LSR #32: 結果 0、C = bit31
        let mut gba = setup(&[0xE1B0_1020]);
        gba.cpu.regs[0] = 0x8000_0000;
        step(&mut gba, 1);
        assert_eq!(gba.cpu.regs[1], 0);
        assert_ne!(gba.cpu.cpsr & FLAG_Z, 0);
        assert_ne!(gba.cpu.cpsr & FLAG_C, 0);
    }

    #[test]
    fn arm_ldr_unaligned_rotate() {
        // LDR r0, [r1] (r1 = +1 の非アライン): ワードが右ローテートされて読める
        let mut gba = setup(&[0xE591_0000]);
        gba.bus.write32(IWRAM + 0x100, 0x1122_3344);
        gba.cpu.regs[1] = IWRAM + 0x101;
        step(&mut gba, 1);
        assert_eq!(gba.cpu.regs[0], 0x4411_2233);
    }

    #[test]
    fn arm_str_ldrb() {
        // STR r0, [r1, #4]! / LDRB r2, [r1], #1
        let mut gba = setup(&[0xE5A1_0004, 0xE4D1_2001]);
        gba.cpu.regs[0] = 0xAABB_CCDD;
        gba.cpu.regs[1] = IWRAM + 0x200;
        step(&mut gba, 2);
        assert_eq!(gba.bus.read32(IWRAM + 0x204), 0xAABB_CCDD);
        assert_eq!(gba.cpu.regs[2], 0xDD);
        assert_eq!(gba.cpu.regs[1], IWRAM + 0x205); // ポストインクリメント
    }

    #[test]
    fn arm_ldrh_ldrsb() {
        // LDRH r0, [r1] / LDRSB r2, [r1]
        let mut gba = setup(&[0xE1D1_00B0, 0xE1D1_20D0]);
        gba.bus.write16(IWRAM + 0x300, 0x80FE);
        gba.cpu.regs[1] = IWRAM + 0x300;
        step(&mut gba, 2);
        assert_eq!(gba.cpu.regs[0], 0x80FE);
        assert_eq!(gba.cpu.regs[2], 0xFFFF_FFFE); // 0xFE の符号拡張
    }

    #[test]
    fn arm_stm_ldm() {
        // STMIA r4!, {r0-r3} → LDMDB r4!, {r5-r8}
        let mut gba = setup(&[0xE8A4_000F, 0xE934_01E0]);
        for r in 0..4 {
            gba.cpu.regs[r] = 0x10 + r as u32;
        }
        gba.cpu.regs[4] = IWRAM + 0x400;
        step(&mut gba, 1);
        assert_eq!(gba.cpu.regs[4], IWRAM + 0x410);
        assert_eq!(gba.bus.read32(IWRAM + 0x400), 0x10);
        assert_eq!(gba.bus.read32(IWRAM + 0x40C), 0x13);
        step(&mut gba, 1);
        assert_eq!(gba.cpu.regs[4], IWRAM + 0x400); // ライトバック
        assert_eq!(gba.cpu.regs[5], 0x10);
        assert_eq!(gba.cpu.regs[8], 0x13);
    }

    #[test]
    fn arm_stm_with_base_in_list() {
        // STMIA r4, {r0, r4} は書き戻さないので、格納される r4 も元の値
        // STMIA r4!, {r0, r4} は r4 がリスト先頭でないので、書き戻し後の値
        for (op, stored) in [(0xE884_0011, 0x400), (0xE8A4_0011, 0x408)] {
            let mut gba = setup(&[op]);
            gba.cpu.regs[4] = IWRAM + 0x400;
            step(&mut gba, 1);
            assert_eq!(gba.bus.read32(IWRAM + 0x404), IWRAM + stored);
            assert_eq!(gba.cpu.regs[4], IWRAM + stored);
        }
    }

    #[test]
    fn arm_branch_link() {
        // BL +4 (0x03000000 → 0x0300000C)
        let mut gba = setup(&[0xEB00_0001]);
        step(&mut gba, 1);
        assert_eq!(gba.cpu.regs[15], IWRAM + 0xC);
        assert_eq!(gba.cpu.regs[14], IWRAM + 4);
    }

    #[test]
    fn arm_mul_umull() {
        // MUL r0, r1, r2 / UMULL r3, r4, r1, r2
        let mut gba = setup(&[0xE000_0291, 0xE084_3291]);
        gba.cpu.regs[1] = 0xFFFF_FFFF;
        gba.cpu.regs[2] = 2;
        step(&mut gba, 2);
        assert_eq!(gba.cpu.regs[0], 0xFFFF_FFFE);
        assert_eq!(gba.cpu.regs[3], 0xFFFF_FFFE); // 下位
        assert_eq!(gba.cpu.regs[4], 1); // 上位
    }

    #[test]
    fn arm_msr_mode_switch() {
        // MSR cpsr_c, #0x12: IRQ モードへ切り替え → r13 が IRQ バンクに変わる
        let mut gba = setup(&[0xE321_F012]);
        let sys_sp = gba.cpu.regs[13];
        step(&mut gba, 1);
        assert_eq!(gba.cpu.cpsr & 0x1F, MODE_IRQ);
        assert_eq!(gba.cpu.regs[13], 0x0300_7FA0); // HLE BIOS 初期化の sp_irq
        assert_ne!(gba.cpu.regs[13], sys_sp);
    }

    #[test]
    fn arm_condition_codes() {
        // 条件ごとに、NZCV (bit3-0) の 16 通りのうち成り立つもの
        let holds: [fn(bool, bool, bool, bool) -> bool; 15] = [
            |_, z, _, _| z,
            |_, z, _, _| !z,
            |_, _, c, _| c,
            |_, _, c, _| !c,
            |n, _, _, _| n,
            |n, _, _, _| !n,
            |_, _, _, v| v,
            |_, _, _, v| !v,
            |_, z, c, _| c && !z,
            |_, z, c, _| !c || z,
            |n, _, _, v| n == v,
            |n, _, _, v| n != v,
            |n, z, _, v| !z && n == v,
            |n, z, _, v| z || n != v,
            |_, _, _, _| true,
        ];
        for (cond, holds) in holds.iter().enumerate() {
            for nzcv in 0..16u32 {
                let mut gba = setup(&[(cond as u32) << 28 | 0x03A0_0001]); // MOV{cond} r0, #1
                gba.cpu.cpsr = gba.cpu.cpsr & 0x0FFF_FFFF | nzcv << 28;
                step(&mut gba, 1);
                let want = holds(nzcv & 8 != 0, nzcv & 4 != 0, nzcv & 2 != 0, nzcv & 1 != 0);
                assert_eq!(gba.cpu.regs[0] == 1, want, "条件 {cond:X} NZCV {nzcv:04b}");
            }
        }
    }

    #[test]
    fn arm_adc_sbc_rrx_use_carry() {
        // (命令, r1, r2, 入る C, 結果, 出る C)
        for (op, a, b, carry, want, out) in [
            (0xE0B1_0002, 0xFFFF_FFFF, 0, true, 0, true),  // ADCS r0, r1, r2
            (0xE0B1_0002, 1, 2, false, 3, false),
            (0xE0D1_0002, 5, 3, true, 2, true),            // SBCS r0, r1, r2
            (0xE0D1_0002, 5, 5, false, 0xFFFF_FFFF, false),
            (0xE1B0_0061, 0x0000_0003, 0, true, 0x8000_0001, true), // MOVS r0, r1, RRX
            (0xE1B0_0061, 0x0000_0002, 0, false, 1, false),
        ] {
            let mut gba = setup(&[op]);
            gba.cpu.regs[1] = a;
            gba.cpu.regs[2] = b;
            gba.cpu.cpsr = gba.cpu.cpsr & !FLAG_C | if carry { FLAG_C } else { 0 };
            step(&mut gba, 1);
            assert_eq!((gba.cpu.regs[0], gba.cpu.cpsr & FLAG_C != 0), (want, out), "{op:08X} {a:X} {b:X}");
        }
    }

    #[test]
    fn arm_swp() {
        // SWP r0, r2, [r1] / SWPB r3, r2, [r1]
        let mut gba = setup(&[0xE101_0092, 0xE141_3092]);
        gba.bus.write32(IWRAM + 0x100, 0x1122_3344);
        gba.cpu.regs[1] = IWRAM + 0x100;
        gba.cpu.regs[2] = 0xAABB_CCDD;
        step(&mut gba, 1);
        assert_eq!((gba.cpu.regs[0], gba.bus.read32(IWRAM + 0x100)), (0x1122_3344, 0xAABB_CCDD));
        gba.cpu.regs[2] = 0x55;
        step(&mut gba, 1);
        assert_eq!((gba.cpu.regs[3], gba.bus.read32(IWRAM + 0x100)), (0xDD, 0xAABB_CC55));
    }

    #[test]
    fn arm_exception_return_restores_cpsr_and_bank() {
        // MSR cpsr_c, #0x12 / MSR spsr_fc, r0 / MOVS pc, lr
        let mut gba = setup(&[0xE321_F012, 0xE169_F000, 0xE1B0_F00E]);
        let sys_sp = gba.cpu.regs[13];
        gba.cpu.regs[0] = MODE_SYS | FLAG_Z | FLAG_V;
        step(&mut gba, 1);
        gba.cpu.regs[14] = IWRAM + 0x40;
        step(&mut gba, 2);
        assert_eq!(gba.cpu.cpsr, MODE_SYS | FLAG_Z | FLAG_V);
        assert_eq!((gba.cpu.regs[13], gba.cpu.regs[15]), (sys_sp, IWRAM + 0x40));
    }
}
