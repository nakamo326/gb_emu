//! 命令カテゴリ別の実行関数 `exec_*` と共通ヘルパー。
//! 各 exec は `cpu.instr.step` を見て分岐し、1 M-cycle分の処理を行い、命令完了で `true` を返す。
//! メモリアクセスは1ステップ(=1 M-cycle)を消費し、レジスタアクセスは0サイクル(同ステップで連鎖)。

use super::Cpu;
use super::decode;
use super::operand::{Cond, Indirect, Operand, Reg8, Reg16};
use crate::mmu::MemoryBus;

// ──────────────────────────────────────────────
// Cpu ヘルパー(オペランドアクセス・演算)
// ──────────────────────────────────────────────
impl Cpu {
    fn read_reg8(&self, r: Reg8) -> u8 {
        match r {
            Reg8::A => self.regs.a(),
            Reg8::B => self.regs.b(),
            Reg8::C => self.regs.c(),
            Reg8::D => self.regs.d(),
            Reg8::E => self.regs.e(),
            Reg8::H => self.regs.h(),
            Reg8::L => self.regs.l(),
        }
    }
    fn write_reg8(&mut self, r: Reg8, v: u8) {
        match r {
            Reg8::A => self.regs.set_a(v),
            Reg8::B => self.regs.set_b(v),
            Reg8::C => self.regs.set_c(v),
            Reg8::D => self.regs.set_d(v),
            Reg8::E => self.regs.set_e(v),
            Reg8::H => self.regs.set_h(v),
            Reg8::L => self.regs.set_l(v),
        }
    }
    fn read_reg16(&self, r: Reg16) -> u16 {
        match r {
            Reg16::AF => self.regs.af(),
            Reg16::BC => self.regs.bc(),
            Reg16::DE => self.regs.de(),
            Reg16::HL => self.regs.hl(),
            Reg16::SP => self.regs.sp,
        }
    }
    fn write_reg16(&mut self, r: Reg16, v: u16) {
        match r {
            Reg16::AF => self.regs.write_af(v),
            Reg16::BC => self.regs.write_bc(v),
            Reg16::DE => self.regs.write_de(v),
            Reg16::HL => self.regs.write_hl(v),
            Reg16::SP => self.regs.sp = v,
        }
    }
    /// 間接アドレスを返す。HLI/HLD は HL を増減する副作用を伴う(呼び出しは1アクセスにつき1回)。
    fn ind_addr(&mut self, i: Indirect) -> u16 {
        match i {
            Indirect::BC => self.regs.bc(),
            Indirect::DE => self.regs.de(),
            Indirect::HL => self.regs.hl(),
            Indirect::HLI => {
                let a = self.regs.hl();
                self.regs.write_hl(a.wrapping_add(1));
                a
            }
            Indirect::HLD => {
                let a = self.regs.hl();
                self.regs.write_hl(a.wrapping_sub(1));
                a
            }
            Indirect::CFF => 0xFF00 | self.regs.c() as u16,
        }
    }
    fn cond(&self, c: Cond) -> bool {
        match c {
            Cond::NZ => !self.regs.zf(),
            Cond::Z => self.regs.zf(),
            Cond::NC => !self.regs.cf(),
            Cond::C => self.regs.cf(),
        }
    }
    /// PC から1バイト読み、PC を進める
    fn imm8<B: MemoryBus>(&mut self, bus: &B) -> u8 {
        let v = bus.read(self.regs.pc);
        self.regs.pc = self.regs.pc.wrapping_add(1);
        v
    }

    // ── 8bit ALU(A レジスタ対象) ──
    #[inline(always)]
    pub(super) fn alu_add(&mut self, v: u8) {
        let (a, v) = (self.regs.a() as u32, v as u32);
        let r = a + v;
        self.regs.set_f(arith_flags(a, v, r));
        self.regs.set_a(r as u8);
    }
    #[inline(always)]
    pub(super) fn alu_adc(&mut self, v: u8) {
        let (a, v) = (self.regs.a() as u32, v as u32);
        let r = a + v + self.regs.cf() as u32;
        self.regs.set_f(arith_flags(a, v, r));
        self.regs.set_a(r as u8);
    }
    #[inline(always)]
    pub(super) fn alu_sub(&mut self, v: u8) {
        let (a, v) = (self.regs.a() as u32, v as u32);
        let r = a.wrapping_sub(v);
        self.regs.set_f(0x40 | arith_flags(a, v, r));
        self.regs.set_a(r as u8);
    }
    #[inline(always)]
    pub(super) fn alu_sbc(&mut self, v: u8) {
        let (a, v) = (self.regs.a() as u32, v as u32);
        let r = a.wrapping_sub(v).wrapping_sub(self.regs.cf() as u32);
        self.regs.set_f(0x40 | arith_flags(a, v, r));
        self.regs.set_a(r as u8);
    }
    #[inline(always)]
    pub(super) fn alu_and(&mut self, v: u8) {
        let r = self.regs.a() & v;
        self.regs.set_a(r);
        self.regs.set_f(if r == 0 { 0xA0 } else { 0x20 });
    }
    #[inline(always)]
    pub(super) fn alu_or(&mut self, v: u8) {
        let r = self.regs.a() | v;
        self.regs.set_a(r);
        self.regs.set_f(if r == 0 { 0x80 } else { 0x00 });
    }
    #[inline(always)]
    pub(super) fn alu_xor(&mut self, v: u8) {
        let r = self.regs.a() ^ v;
        self.regs.set_a(r);
        self.regs.set_f(if r == 0 { 0x80 } else { 0x00 });
    }
    #[inline(always)]
    pub(super) fn alu_cp(&mut self, v: u8) {
        let (a, v) = (self.regs.a() as u32, v as u32);
        self.regs.set_f(0x40 | arith_flags(a, v, a.wrapping_sub(v)));
    }
    #[inline(always)]
    pub(super) fn inc8_val(&mut self, v: u8) -> u8 {
        let r = v.wrapping_add(1);
        self.regs
            .set_f((self.regs.f() & 0x10) | zero_flag(r) | (((v ^ r) & 0x10) << 1));
        r
    }
    #[inline(always)]
    pub(super) fn dec8_val(&mut self, v: u8) -> u8 {
        let r = v.wrapping_sub(1);
        self.regs
            .set_f((self.regs.f() & 0x10) | 0x40 | zero_flag(r) | (((v ^ r) & 0x10) << 1));
        r
    }

    // ── CB ローテート/シフト変換(フラグ設定込み) ──
    #[inline(always)]
    pub(super) fn rlc_t(&mut self, v: u8) -> u8 {
        let c = v & 0x80 != 0;
        let r = (v << 1) | c as u8;
        self.set_logic_flags(r, c);
        r
    }
    #[inline(always)]
    pub(super) fn rrc_t(&mut self, v: u8) -> u8 {
        let c = v & 0x01 != 0;
        let r = (v >> 1) | ((c as u8) << 7);
        self.set_logic_flags(r, c);
        r
    }
    #[inline(always)]
    pub(super) fn rl_t(&mut self, v: u8) -> u8 {
        let r = (v << 1) | self.regs.cf() as u8;
        self.set_logic_flags(r, v & 0x80 != 0);
        r
    }
    #[inline(always)]
    pub(super) fn rr_t(&mut self, v: u8) -> u8 {
        let oc = self.regs.cf() as u8;
        let nc = v & 0x01 != 0;
        let r = (v >> 1) | (oc << 7);
        self.set_logic_flags(r, nc);
        r
    }
    #[inline(always)]
    pub(super) fn sla_t(&mut self, v: u8) -> u8 {
        let c = v & 0x80 != 0;
        let r = v << 1;
        self.set_logic_flags(r, c);
        r
    }
    #[inline(always)]
    pub(super) fn sra_t(&mut self, v: u8) -> u8 {
        let c = v & 0x01 != 0;
        let r = (v >> 1) | (v & 0x80);
        self.set_logic_flags(r, c);
        r
    }
    #[inline(always)]
    pub(super) fn swap_t(&mut self, v: u8) -> u8 {
        let r = v.rotate_left(4); // 上位/下位ニブル入れ替え
        self.regs.set_f(if r == 0 { 0x80 } else { 0x00 });
        r
    }
    #[inline(always)]
    pub(super) fn srl_t(&mut self, v: u8) -> u8 {
        let c = v & 0x01 != 0;
        let r = v >> 1;
        self.set_logic_flags(r, c);
        r
    }
    /// ローテート/シフト系の共通フラグ(Z=結果0, N=0, H=0, C=carry)
    #[inline(always)]
    fn set_logic_flags(&mut self, r: u8, carry: bool) {
        self.regs
            .set_f((((r == 0) as u8) << 7) | ((carry as u8) << 4));
    }
    #[inline(always)]
    pub(super) fn bit_test(&mut self, v: u8, n: u8) {
        self.regs
            .set_f((self.regs.f() & 0x10) | 0x20 | ((((v & (1 << n)) == 0) as u8) << 7));
    }
}

#[inline(always)]
fn zero_flag(r: u8) -> u8 {
    ((r == 0) as u8) << 7
}

/// 8bit 加減算 `r = a ± v (± C)` の Z/H/C。`r` は 32bit のまま（借りは上位ビットへ符号拡張）渡す。
/// `a ^ v ^ r` の bit4 が下位ニブルからの桁上がり／借り、`r` の bit8 が全体の桁上がり／借りになる。
#[inline(always)]
fn arith_flags(a: u32, v: u32, r: u32) -> u8 {
    zero_flag(r as u8) | ((((a ^ v ^ r) & 0x10) << 1) | ((r >> 4) & 0x10)) as u8
}

/// src オペランドの値を `cpu.wz` に読み込む。
/// レジスタなら0サイクルで `true`、Imm/Ind なら1サイクル消費して `false` を返す。
fn load_src8<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.src {
        Operand::Reg8(r) => {
            cpu.wz = cpu.read_reg8(r) as u16;
            true
        }
        Operand::Imm => {
            cpu.wz = cpu.imm8(bus) as u16;
            false
        }
        Operand::Ind(i) => {
            let a = cpu.ind_addr(i);
            cpu.wz = bus.read(a) as u16;
            false
        }
        _ => unreachable!(),
    }
}

// ──────────────────────────────────────────────
// LD
// ──────────────────────────────────────────────
pub(crate) fn exec_nop<B: MemoryBus>(_cpu: &mut Cpu, _bus: &mut B) -> bool {
    true
}

/// LD 8bit: r,r / r,n / r,(ind) / (ind),r / (ind),n / A,(C) / (C),A
pub(crate) fn exec_ld8<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    loop {
        match cpu.instr.step {
            0 => match cpu.instr.src {
                Operand::Reg8(r) => {
                    cpu.wz = cpu.read_reg8(r) as u16;
                    cpu.instr.step = 1;
                }
                Operand::Imm => {
                    cpu.wz = cpu.imm8(bus) as u16;
                    cpu.instr.step = 1;
                    return false;
                }
                Operand::Ind(i) => {
                    let a = cpu.ind_addr(i);
                    cpu.wz = bus.read(a) as u16;
                    cpu.instr.step = 1;
                    return false;
                }
                _ => unreachable!(),
            },
            1 => match cpu.instr.dst {
                Operand::Reg8(r) => {
                    cpu.write_reg8(r, cpu.wz as u8);
                    return true;
                }
                Operand::Ind(i) => {
                    let a = cpu.ind_addr(i);
                    bus.write(a, cpu.wz as u8);
                    cpu.instr.step = 2;
                    return false;
                }
                _ => unreachable!(),
            },
            2 => return true,
            _ => unreachable!(),
        }
    }
}

/// LD A,(a16) (0xFA)
pub(crate) fn exec_ld_a_abs<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = cpu.imm8(bus) as u16;
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.wz |= (cpu.imm8(bus) as u16) << 8;
            cpu.instr.step = 2;
            false
        }
        2 => {
            cpu.regs.set_a(bus.read(cpu.wz));
            cpu.instr.step = 3;
            false
        }
        3 => true,
        _ => unreachable!(),
    }
}

/// LD (a16),A (0xEA)
pub(crate) fn exec_ld_abs_a<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = cpu.imm8(bus) as u16;
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.wz |= (cpu.imm8(bus) as u16) << 8;
            cpu.instr.step = 2;
            false
        }
        2 => {
            bus.write(cpu.wz, cpu.regs.a());
            cpu.instr.step = 3;
            false
        }
        3 => true,
        _ => unreachable!(),
    }
}

/// LDH A,(a8) (0xF0)
pub(crate) fn exec_ldh_a_n<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = 0xFF00 | cpu.imm8(bus) as u16;
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.regs.set_a(bus.read(cpu.wz));
            cpu.instr.step = 2;
            false
        }
        2 => true,
        _ => unreachable!(),
    }
}

/// LDH (a8),A (0xE0)
pub(crate) fn exec_ldh_n_a<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = 0xFF00 | cpu.imm8(bus) as u16;
            cpu.instr.step = 1;
            false
        }
        1 => {
            bus.write(cpu.wz, cpu.regs.a());
            cpu.instr.step = 2;
            false
        }
        2 => true,
        _ => unreachable!(),
    }
}

/// LD rr,d16
pub(crate) fn exec_ld16<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = cpu.imm8(bus) as u16;
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.wz |= (cpu.imm8(bus) as u16) << 8;
            cpu.instr.step = 2;
            false
        }
        2 => {
            cpu.write_reg16(cpu.instr.dst.reg16(), cpu.wz);
            true
        }
        _ => unreachable!(),
    }
}

/// LD (a16),SP (0x08)
pub(crate) fn exec_ld_nn_sp<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = cpu.imm8(bus) as u16;
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.wz |= (cpu.imm8(bus) as u16) << 8;
            cpu.instr.step = 2;
            false
        }
        2 => {
            bus.write(cpu.wz, cpu.regs.sp as u8);
            cpu.instr.step = 3;
            false
        }
        3 => {
            bus.write(cpu.wz.wrapping_add(1), (cpu.regs.sp >> 8) as u8);
            cpu.instr.step = 4;
            false
        }
        4 => true,
        _ => unreachable!(),
    }
}

/// LD SP,HL (0xF9)
pub(crate) fn exec_ld_sp_hl<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.regs.sp = cpu.regs.hl();
            cpu.instr.step = 1;
            false
        }
        1 => true,
        _ => unreachable!(),
    }
}

/// LD HL,SP+e8 (0xF8)
pub(crate) fn exec_ldhl<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            let e = cpu.imm8(bus) as i8 as i16 as u16;
            let sp = cpu.regs.sp;
            cpu.regs.set_zf(false);
            cpu.regs.set_nf(false);
            cpu.regs.set_hf((sp & 0x000F) + (e & 0x000F) > 0x000F);
            cpu.regs.set_cf((sp & 0x00FF) + (e & 0x00FF) > 0x00FF);
            cpu.regs.write_hl(sp.wrapping_add(e));
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.instr.step = 2;
            false
        }
        2 => true,
        _ => unreachable!(),
    }
}

// ──────────────────────────────────────────────
// 8bit ALU
// ──────────────────────────────────────────────
macro_rules! alu_exec {
    ($name:ident, $op:ident) => {
        pub(crate) fn $name<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
            match cpu.instr.step {
                0 => {
                    if load_src8(cpu, bus) {
                        cpu.$op(cpu.wz as u8);
                        true
                    } else {
                        cpu.instr.step = 1;
                        false
                    }
                }
                1 => {
                    cpu.$op(cpu.wz as u8);
                    true
                }
                _ => unreachable!(),
            }
        }
    };
}
alu_exec!(exec_add, alu_add);
alu_exec!(exec_adc, alu_adc);
alu_exec!(exec_sub, alu_sub);
alu_exec!(exec_sbc, alu_sbc);
alu_exec!(exec_and, alu_and);
alu_exec!(exec_or, alu_or);
alu_exec!(exec_xor, alu_xor);
alu_exec!(exec_cp, alu_cp);

/// INC r / INC (HL)
pub(crate) fn exec_inc8<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => match cpu.instr.dst {
            Operand::Reg8(r) => {
                let v = cpu.read_reg8(r);
                let nv = cpu.inc8_val(v);
                cpu.write_reg8(r, nv);
                true
            }
            Operand::Ind(i) => {
                let a = cpu.ind_addr(i);
                cpu.wz = bus.read(a) as u16;
                cpu.instr.step = 1;
                false
            }
            _ => unreachable!(),
        },
        1 => {
            let nv = cpu.inc8_val(cpu.wz as u8);
            let a = cpu.ind_addr(cpu.instr.dst.ind());
            bus.write(a, nv);
            cpu.instr.step = 2;
            false
        }
        2 => true,
        _ => unreachable!(),
    }
}

/// DEC r / DEC (HL)
pub(crate) fn exec_dec8<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => match cpu.instr.dst {
            Operand::Reg8(r) => {
                let v = cpu.read_reg8(r);
                let nv = cpu.dec8_val(v);
                cpu.write_reg8(r, nv);
                true
            }
            Operand::Ind(i) => {
                let a = cpu.ind_addr(i);
                cpu.wz = bus.read(a) as u16;
                cpu.instr.step = 1;
                false
            }
            _ => unreachable!(),
        },
        1 => {
            let nv = cpu.dec8_val(cpu.wz as u8);
            let a = cpu.ind_addr(cpu.instr.dst.ind());
            bus.write(a, nv);
            cpu.instr.step = 2;
            false
        }
        2 => true,
        _ => unreachable!(),
    }
}

/// INC rr (2 M-cycle)
pub(crate) fn exec_inc16<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            let r = cpu.instr.dst.reg16();
            let v = cpu.read_reg16(r);
            cpu.write_reg16(r, v.wrapping_add(1));
            cpu.instr.step = 1;
            false
        }
        1 => true,
        _ => unreachable!(),
    }
}

/// DEC rr (2 M-cycle)
pub(crate) fn exec_dec16<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            let r = cpu.instr.dst.reg16();
            let v = cpu.read_reg16(r);
            cpu.write_reg16(r, v.wrapping_sub(1));
            cpu.instr.step = 1;
            false
        }
        1 => true,
        _ => unreachable!(),
    }
}

/// ADD HL,rr (2 M-cycle)
pub(crate) fn exec_add_hl<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            let v = cpu.read_reg16(cpu.instr.src.reg16());
            let hl = cpu.regs.hl();
            let (r, c) = hl.overflowing_add(v);
            cpu.regs.set_nf(false);
            cpu.regs.set_hf((hl & 0x0FFF) + (v & 0x0FFF) > 0x0FFF);
            cpu.regs.set_cf(c);
            cpu.regs.write_hl(r);
            cpu.instr.step = 1;
            false
        }
        1 => true,
        _ => unreachable!(),
    }
}

/// ADD SP,e8 (4 M-cycle)
pub(crate) fn exec_add_sp<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            let e = cpu.imm8(bus) as i8 as i16 as u16;
            let sp = cpu.regs.sp;
            cpu.regs.set_zf(false);
            cpu.regs.set_nf(false);
            cpu.regs.set_hf((sp & 0x000F) + (e & 0x000F) > 0x000F);
            cpu.regs.set_cf((sp & 0x00FF) + (e & 0x00FF) > 0x00FF);
            cpu.regs.sp = sp.wrapping_add(e);
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.instr.step = 2;
            false
        }
        2 => {
            cpu.instr.step = 3;
            false
        }
        3 => true,
        _ => unreachable!(),
    }
}

// ──────────────────────────────────────────────
// フラグ操作・A ローテート(各1 M-cycle)
// ──────────────────────────────────────────────
pub(crate) fn exec_daa<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    let mut a = cpu.regs.a();
    if !cpu.regs.nf() {
        if cpu.regs.cf() || a > 0x99 {
            a = a.wrapping_add(0x60);
            cpu.regs.set_cf(true);
        }
        if cpu.regs.hf() || (a & 0x0F) > 0x09 {
            a = a.wrapping_add(0x06);
        }
    } else {
        if cpu.regs.cf() {
            a = a.wrapping_sub(0x60);
        }
        if cpu.regs.hf() {
            a = a.wrapping_sub(0x06);
        }
    }
    cpu.regs.set_zf(a == 0);
    cpu.regs.set_hf(false);
    cpu.regs.set_a(a);
    true
}

pub(crate) fn exec_cpl<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    cpu.regs.set_a(!cpu.regs.a());
    cpu.regs.set_nf(true);
    cpu.regs.set_hf(true);
    true
}

pub(crate) fn exec_scf<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    cpu.regs.set_nf(false);
    cpu.regs.set_hf(false);
    cpu.regs.set_cf(true);
    true
}

pub(crate) fn exec_ccf<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    let c = cpu.regs.cf();
    cpu.regs.set_nf(false);
    cpu.regs.set_hf(false);
    cpu.regs.set_cf(!c);
    true
}

pub(crate) fn exec_rlca<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    let a = cpu.regs.a();
    let c = a & 0x80 != 0;
    cpu.regs.set_a((a << 1) | c as u8);
    cpu.regs.set_zf(false);
    cpu.regs.set_nf(false);
    cpu.regs.set_hf(false);
    cpu.regs.set_cf(c);
    true
}

pub(crate) fn exec_rrca<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    let a = cpu.regs.a();
    let c = a & 0x01 != 0;
    cpu.regs.set_a((a >> 1) | ((c as u8) << 7));
    cpu.regs.set_zf(false);
    cpu.regs.set_nf(false);
    cpu.regs.set_hf(false);
    cpu.regs.set_cf(c);
    true
}

pub(crate) fn exec_rla<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    let a = cpu.regs.a();
    let oc = cpu.regs.cf() as u8;
    let nc = a & 0x80 != 0;
    cpu.regs.set_a((a << 1) | oc);
    cpu.regs.set_zf(false);
    cpu.regs.set_nf(false);
    cpu.regs.set_hf(false);
    cpu.regs.set_cf(nc);
    true
}

pub(crate) fn exec_rra<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    let a = cpu.regs.a();
    let oc = cpu.regs.cf() as u8;
    let nc = a & 0x01 != 0;
    cpu.regs.set_a((a >> 1) | (oc << 7));
    cpu.regs.set_zf(false);
    cpu.regs.set_nf(false);
    cpu.regs.set_hf(false);
    cpu.regs.set_cf(nc);
    true
}

// ──────────────────────────────────────────────
// CB プリフィックス
// ──────────────────────────────────────────────
/// CB プリフィックス: 次バイトを読んで本来の CB 命令へ差し替える(1 M-cycle)
pub(crate) fn exec_cb_prefix<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    let cb = cpu.imm8(bus);
    cpu.instr = decode::decode_cb(cb);
    false
}

/// CB ローテート/シフト系の read-modify-write 共通処理
fn cb_rmw<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B, f: fn(&mut Cpu, u8) -> u8) -> bool {
    match cpu.instr.step {
        0 => match cpu.instr.dst {
            Operand::Reg8(r) => {
                let v = cpu.read_reg8(r);
                let nv = f(cpu, v);
                cpu.write_reg8(r, nv);
                true
            }
            Operand::Ind(i) => {
                let a = cpu.ind_addr(i);
                cpu.wz = bus.read(a) as u16;
                cpu.instr.step = 1;
                false
            }
            _ => unreachable!(),
        },
        1 => {
            let nv = f(cpu, cpu.wz as u8);
            let a = cpu.ind_addr(cpu.instr.dst.ind());
            bus.write(a, nv);
            cpu.instr.step = 2;
            false
        }
        2 => true,
        _ => unreachable!(),
    }
}

macro_rules! cb_exec {
    ($name:ident, $t:ident) => {
        pub(crate) fn $name<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
            cb_rmw(cpu, bus, Cpu::$t)
        }
    };
}
cb_exec!(exec_cb_rlc, rlc_t);
cb_exec!(exec_cb_rrc, rrc_t);
cb_exec!(exec_cb_rl, rl_t);
cb_exec!(exec_cb_rr, rr_t);
cb_exec!(exec_cb_sla, sla_t);
cb_exec!(exec_cb_sra, sra_t);
cb_exec!(exec_cb_swap, swap_t);
cb_exec!(exec_cb_srl, srl_t);

/// BIT n,r / BIT n,(HL)
pub(crate) fn exec_cb_bit<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    let n = cpu.instr.src.bit();
    match cpu.instr.step {
        0 => match cpu.instr.dst {
            Operand::Reg8(r) => {
                let v = cpu.read_reg8(r);
                cpu.bit_test(v, n);
                true
            }
            Operand::Ind(i) => {
                let a = cpu.ind_addr(i);
                cpu.wz = bus.read(a) as u16;
                cpu.instr.step = 1;
                false
            }
            _ => unreachable!(),
        },
        1 => {
            cpu.bit_test(cpu.wz as u8, n);
            true
        }
        _ => unreachable!(),
    }
}

/// RES/SET n の共通処理
fn cb_setres<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B, set: bool) -> bool {
    let n = cpu.instr.src.bit();
    let apply = |v: u8| if set { v | (1 << n) } else { v & !(1 << n) };
    match cpu.instr.step {
        0 => match cpu.instr.dst {
            Operand::Reg8(r) => {
                let v = cpu.read_reg8(r);
                cpu.write_reg8(r, apply(v));
                true
            }
            Operand::Ind(i) => {
                let a = cpu.ind_addr(i);
                cpu.wz = bus.read(a) as u16;
                cpu.instr.step = 1;
                false
            }
            _ => unreachable!(),
        },
        1 => {
            let nv = apply(cpu.wz as u8);
            let a = cpu.ind_addr(cpu.instr.dst.ind());
            bus.write(a, nv);
            cpu.instr.step = 2;
            false
        }
        2 => true,
        _ => unreachable!(),
    }
}
pub(crate) fn exec_cb_res<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    cb_setres(cpu, bus, false)
}
pub(crate) fn exec_cb_set<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    cb_setres(cpu, bus, true)
}

// ──────────────────────────────────────────────
// ジャンプ・コール・リターン
// ──────────────────────────────────────────────
fn taken(cpu: &Cpu) -> bool {
    match cpu.instr.src.cond() {
        Some(c) => cpu.cond(c),
        None => true,
    }
}

/// JP nn / JP cc,nn
pub(crate) fn exec_jp<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = cpu.imm8(bus) as u16;
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.wz |= (cpu.imm8(bus) as u16) << 8;
            cpu.instr.step = if taken(cpu) { 2 } else { 3 };
            false
        }
        2 => {
            cpu.regs.pc = cpu.wz;
            cpu.instr.step = 3;
            false
        }
        3 => true,
        _ => unreachable!(),
    }
}

/// JP HL (1 M-cycle)
pub(crate) fn exec_jp_hl<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    cpu.regs.pc = cpu.regs.hl();
    true
}

/// JR e / JR cc,e
pub(crate) fn exec_jr<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = cpu.imm8(bus) as i8 as u16;
            cpu.instr.step = if taken(cpu) { 1 } else { 2 };
            false
        }
        1 => {
            cpu.regs.pc = cpu.regs.pc.wrapping_add(cpu.wz);
            cpu.instr.step = 2;
            false
        }
        2 => true,
        _ => unreachable!(),
    }
}

/// CALL nn / CALL cc,nn
pub(crate) fn exec_call<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = cpu.imm8(bus) as u16;
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.wz |= (cpu.imm8(bus) as u16) << 8;
            cpu.instr.step = if taken(cpu) { 2 } else { 5 };
            false
        }
        2 => {
            cpu.instr.step = 3;
            false
        }
        3 => {
            cpu.regs.sp = cpu.regs.sp.wrapping_sub(1);
            bus.write(cpu.regs.sp, (cpu.regs.pc >> 8) as u8);
            cpu.instr.step = 4;
            false
        }
        4 => {
            cpu.regs.sp = cpu.regs.sp.wrapping_sub(1);
            bus.write(cpu.regs.sp, cpu.regs.pc as u8);
            cpu.regs.pc = cpu.wz;
            cpu.instr.step = 5;
            false
        }
        5 => true,
        _ => unreachable!(),
    }
}

/// RET (4 M-cycle)
pub(crate) fn exec_ret<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = bus.read(cpu.regs.sp) as u16;
            cpu.regs.sp = cpu.regs.sp.wrapping_add(1);
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.wz |= (bus.read(cpu.regs.sp) as u16) << 8;
            cpu.regs.sp = cpu.regs.sp.wrapping_add(1);
            cpu.instr.step = 2;
            false
        }
        2 => {
            cpu.instr.step = 3;
            false
        }
        3 => {
            cpu.regs.pc = cpu.wz;
            true
        }
        _ => unreachable!(),
    }
}

/// RETI (4 M-cycle)
pub(crate) fn exec_reti<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = bus.read(cpu.regs.sp) as u16;
            cpu.regs.sp = cpu.regs.sp.wrapping_add(1);
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.wz |= (bus.read(cpu.regs.sp) as u16) << 8;
            cpu.regs.sp = cpu.regs.sp.wrapping_add(1);
            cpu.instr.step = 2;
            false
        }
        2 => {
            cpu.instr.step = 3;
            false
        }
        3 => {
            cpu.regs.pc = cpu.wz;
            cpu.ime = true;
            true
        }
        _ => unreachable!(),
    }
}

/// RET cc (条件付き)
pub(crate) fn exec_ret_cc<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.instr.step = if taken(cpu) { 1 } else { 5 };
            false
        }
        1 => {
            cpu.wz = bus.read(cpu.regs.sp) as u16;
            cpu.regs.sp = cpu.regs.sp.wrapping_add(1);
            cpu.instr.step = 2;
            false
        }
        2 => {
            cpu.wz |= (bus.read(cpu.regs.sp) as u16) << 8;
            cpu.regs.sp = cpu.regs.sp.wrapping_add(1);
            cpu.instr.step = 3;
            false
        }
        3 => {
            cpu.instr.step = 4;
            false
        }
        4 => {
            cpu.regs.pc = cpu.wz;
            true
        }
        5 => true,
        _ => unreachable!(),
    }
}

/// RST n (4 M-cycle)
pub(crate) fn exec_rst<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.regs.sp = cpu.regs.sp.wrapping_sub(1);
            bus.write(cpu.regs.sp, (cpu.regs.pc >> 8) as u8);
            cpu.instr.step = 2;
            false
        }
        2 => {
            cpu.regs.sp = cpu.regs.sp.wrapping_sub(1);
            bus.write(cpu.regs.sp, cpu.regs.pc as u8);
            cpu.regs.pc = cpu.instr.dst.rst() as u16;
            cpu.instr.step = 3;
            false
        }
        3 => true,
        _ => unreachable!(),
    }
}

// ──────────────────────────────────────────────
// スタック
// ──────────────────────────────────────────────
/// PUSH rr (4 M-cycle)
pub(crate) fn exec_push<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = cpu.read_reg16(cpu.instr.src.reg16());
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.regs.sp = cpu.regs.sp.wrapping_sub(1);
            bus.write(cpu.regs.sp, (cpu.wz >> 8) as u8);
            cpu.instr.step = 2;
            false
        }
        2 => {
            cpu.regs.sp = cpu.regs.sp.wrapping_sub(1);
            bus.write(cpu.regs.sp, cpu.wz as u8);
            cpu.instr.step = 3;
            false
        }
        3 => true,
        _ => unreachable!(),
    }
}

/// POP rr (3 M-cycle)
pub(crate) fn exec_pop<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.wz = bus.read(cpu.regs.sp) as u16;
            cpu.regs.sp = cpu.regs.sp.wrapping_add(1);
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.wz |= (bus.read(cpu.regs.sp) as u16) << 8;
            cpu.regs.sp = cpu.regs.sp.wrapping_add(1);
            cpu.instr.step = 2;
            false
        }
        2 => {
            cpu.write_reg16(cpu.instr.dst.reg16(), cpu.wz);
            true
        }
        _ => unreachable!(),
    }
}

// ──────────────────────────────────────────────
// 制御・割り込み
// ──────────────────────────────────────────────
pub(crate) fn exec_halt<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    // IF に見えていれば、まだ受け付けられない割り込みでも HALT に入らない（gambatte の `late_m0irq_halt_dec` による推定）
    let pending = bus.ie() & bus.read(0xFF0F) & 0x1F;
    if cpu.ime && pending != 0 {
        // EI の直後だけ起こる。HALT に入る前に割り込みが受け付けられ、戻り先は HALT 自身になる
        cpu.regs.pc = cpu.regs.pc.wrapping_sub(1);
    } else if pending != 0 {
        // HALT バグ: HALT に入らず、次の fetch で PC をインクリメントしない
        cpu.halt_bug = true;
    } else {
        cpu.enter_halt(bus, u32::MAX);
    }
    true
}

/// 速度の切り替えにかかる M-cycle 数（切り替え後の速度で数える）。通常速度なら約 31 ms、倍速なら約 16 ms。
const SPEED_SWITCH_CYCLES: u32 = 0x8001;

/// STOP。速度の切り替え（KEY1 bit0 が立っている CGB）以外は再現せず、何もしない。
///
/// 切り替えの間、CPU は HALT と同じく割り込みを待ち、PPU や Timer は動き続ける。
pub(crate) fn exec_stop<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    if cpu.instr.step == 0 {
        if !bus.speed_switch_requested() {
            return true;
        }
        if bus.ie() & bus.if_() & 0x1F != 0 {
            // 待たずに切り替わり、オペランドは次の命令として実行される
            bus.perform_speed_switch();
            return true;
        }
        cpu.regs.pc = cpu.regs.pc.wrapping_add(1);
        cpu.instr.step = 1;
        return false;
    }
    bus.perform_speed_switch();
    cpu.enter_halt(bus, SPEED_SWITCH_CYCLES);
    true
}

pub(crate) fn exec_di<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    cpu.ime = false;
    cpu.ei_delay = false;
    true
}

pub(crate) fn exec_ei<B: MemoryBus>(cpu: &mut Cpu, _bus: &mut B) -> bool {
    // IME は次の命令終了後に有効化。すでに有効なら、続く EI が受け付けをさらに遅らせることはない
    cpu.ei_delay = !cpu.ime;
    true
}

/// 割り込みディスパッチ（実機に合わせ5 M-cycle）
/// M1: 内部NOP (IMEクリア)
/// M2: 内部NOP
/// M3: PCH プッシュ
/// M4: ベクタ確定・PCL プッシュ・IFビットクリア
/// M5: PC ← ベクタ
pub(crate) fn exec_interrupt<B: MemoryBus>(cpu: &mut Cpu, bus: &mut B) -> bool {
    match cpu.instr.step {
        0 => {
            cpu.ime = false;
            cpu.instr.step = 1;
            false
        }
        1 => {
            cpu.instr.step = 2;
            false
        }
        2 => {
            // fetch 済みのため戻るべき命令アドレスは PC - 1
            let ret = cpu.regs.pc.wrapping_sub(1);
            cpu.regs.sp = cpu.regs.sp.wrapping_sub(1);
            bus.write(cpu.regs.sp, (ret >> 8) as u8);
            cpu.instr.step = 3;
            false
        }
        3 => {
            // どの割り込みに応じるかは PCH プッシュの後に決まる。プッシュが IE (0xFFFF) を書き換えて
            // 要求がなくなった場合、実機は 0x0000 へ飛ぶ。IF に見えるだけの要求も、優先順位に従って選ばれる
            // （gambatte の `late_m0irq_vs_tima` による推定）
            let pending = bus.ie() & bus.read(0xFF0F) & 0x1F;
            let ret = cpu.regs.pc.wrapping_sub(1);
            cpu.regs.sp = cpu.regs.sp.wrapping_sub(1);
            bus.write(cpu.regs.sp, ret as u8);
            if pending == 0 {
                cpu.wz = 0x0000;
            } else {
                let bit = pending.trailing_zeros() as u16;
                bus.acknowledge_irq(bit as u8);
                cpu.wz = 0x0040 + bit * 0x08;
            }
            cpu.instr.step = 4;
            false
        }
        4 => {
            if cpu.wz != 0x0000 {
                bus.finish_acknowledging_irq(((cpu.wz - 0x0040) / 0x08) as u8);
            }
            cpu.regs.pc = cpu.wz;
            true
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 8bit 加減算と INC/DEC の結果・フラグが、全オペランド × C 入力で仕様どおりの定義と一致すること。
    /// 厳密モデルと高速パスが同じ関数を使うため、両者の突き合わせでは誤りを検出できない。
    #[test]
    fn alu_flags_match_definition_exhaustive() {
        let flags = |z: bool, n: bool, h: bool, c: bool| {
            (z as u8) << 7 | (n as u8) << 6 | (h as u8) << 5 | (c as u8) << 4
        };
        let mut cpu = Cpu::new();
        for a in 0..=255u8 {
            for v in 0..=255u8 {
                for c in [0u8, 1] {
                    let mut run = |f: fn(&mut Cpu, u8)| {
                        cpu.regs.set_a(a);
                        cpu.regs.set_f(c << 4);
                        f(&mut cpu, v);
                        (cpu.regs.a(), cpu.regs.f())
                    };
                    let add = |c: u8| {
                        let r = a.wrapping_add(v).wrapping_add(c);
                        let half = (a & 15) + (v & 15) + c > 15;
                        (r, flags(r == 0, false, half, a as u16 + v as u16 + c as u16 > 255))
                    };
                    let sub = |c: u8| {
                        let r = a.wrapping_sub(v).wrapping_sub(c);
                        let half = (a & 15) < (v & 15) + c;
                        (r, flags(r == 0, true, half, (a as u16) < v as u16 + c as u16))
                    };
                    let ctx = format!("a={a:#04x} v={v:#04x} c={c}");
                    assert_eq!(run(Cpu::alu_add), add(0), "ADD {ctx}");
                    assert_eq!(run(Cpu::alu_adc), add(c), "ADC {ctx}");
                    assert_eq!(run(Cpu::alu_sub), sub(0), "SUB {ctx}");
                    assert_eq!(run(Cpu::alu_sbc), sub(c), "SBC {ctx}");
                    assert_eq!(run(Cpu::alu_cp), (a, sub(0).1), "CP {ctx}");
                }
            }
            for c in [false, true] {
                cpu.regs.set_f((c as u8) << 4);
                let r = cpu.inc8_val(a);
                let expected = (a.wrapping_add(1), flags(a == 0xFF, false, a & 15 == 15, c));
                assert_eq!((r, cpu.regs.f()), expected, "INC {a:#04x}");
                cpu.regs.set_f((c as u8) << 4);
                let r = cpu.dec8_val(a);
                let expected = (a.wrapping_sub(1), flags(a == 1, true, a & 15 == 0, c));
                assert_eq!((r, cpu.regs.f()), expected, "DEC {a:#04x}");
            }
        }
    }
}
