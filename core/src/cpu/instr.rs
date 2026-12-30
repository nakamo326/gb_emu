use super::Cpu;
use super::exec;
use super::operand::Operand;
use crate::mmu::MemoryBus;

/// 命令実行ハンドラ識別子。関数ポインタ + `&mut dyn MemoryBus` を避け、
/// 静的ディスパッチで `Mmu::read` / `write` を直接インライン化するためのタグ。
#[repr(u8)]
#[derive(Clone, Copy)]
pub enum Op {
    Nop,
    Ld8,
    LdAAbs,
    LdAbsA,
    LdhAN,
    LdhNA,
    Ld16,
    LdNnSp,
    LdSpHl,
    Ldhl,
    Add,
    Adc,
    Sub,
    Sbc,
    And,
    Or,
    Xor,
    Cp,
    Inc8,
    Dec8,
    Inc16,
    Dec16,
    AddHl,
    AddSp,
    Daa,
    Cpl,
    Scf,
    Ccf,
    Rlca,
    Rrca,
    Rla,
    Rra,
    CbPrefix,
    CbRlc,
    CbRrc,
    CbRl,
    CbRr,
    CbSla,
    CbSra,
    CbSwap,
    CbSrl,
    CbBit,
    CbRes,
    CbSet,
    Jp,
    JpHl,
    Jr,
    Call,
    Ret,
    Reti,
    RetCc,
    Rst,
    Push,
    Pop,
    Halt,
    Stop,
    Di,
    Ei,
    Interrupt,
    /// 未定義命令。終わらないので、次の命令にも割り込みにも進まない
    Lock,
}

impl Op {
    #[inline(always)]
    pub fn dispatch<B: MemoryBus>(self, cpu: &mut Cpu, bus: &mut B) -> bool {
        match self {
            Op::Nop => exec::exec_nop(cpu, bus),
            Op::Ld8 => exec::exec_ld8(cpu, bus),
            Op::LdAAbs => exec::exec_ld_a_abs(cpu, bus),
            Op::LdAbsA => exec::exec_ld_abs_a(cpu, bus),
            Op::LdhAN => exec::exec_ldh_a_n(cpu, bus),
            Op::LdhNA => exec::exec_ldh_n_a(cpu, bus),
            Op::Ld16 => exec::exec_ld16(cpu, bus),
            Op::LdNnSp => exec::exec_ld_nn_sp(cpu, bus),
            Op::LdSpHl => exec::exec_ld_sp_hl(cpu, bus),
            Op::Ldhl => exec::exec_ldhl(cpu, bus),
            Op::Add => exec::exec_add(cpu, bus),
            Op::Adc => exec::exec_adc(cpu, bus),
            Op::Sub => exec::exec_sub(cpu, bus),
            Op::Sbc => exec::exec_sbc(cpu, bus),
            Op::And => exec::exec_and(cpu, bus),
            Op::Or => exec::exec_or(cpu, bus),
            Op::Xor => exec::exec_xor(cpu, bus),
            Op::Cp => exec::exec_cp(cpu, bus),
            Op::Inc8 => exec::exec_inc8(cpu, bus),
            Op::Dec8 => exec::exec_dec8(cpu, bus),
            Op::Inc16 => exec::exec_inc16(cpu, bus),
            Op::Dec16 => exec::exec_dec16(cpu, bus),
            Op::AddHl => exec::exec_add_hl(cpu, bus),
            Op::AddSp => exec::exec_add_sp(cpu, bus),
            Op::Daa => exec::exec_daa(cpu, bus),
            Op::Cpl => exec::exec_cpl(cpu, bus),
            Op::Scf => exec::exec_scf(cpu, bus),
            Op::Ccf => exec::exec_ccf(cpu, bus),
            Op::Rlca => exec::exec_rlca(cpu, bus),
            Op::Rrca => exec::exec_rrca(cpu, bus),
            Op::Rla => exec::exec_rla(cpu, bus),
            Op::Rra => exec::exec_rra(cpu, bus),
            Op::CbPrefix => exec::exec_cb_prefix(cpu, bus),
            Op::CbRlc => exec::exec_cb_rlc(cpu, bus),
            Op::CbRrc => exec::exec_cb_rrc(cpu, bus),
            Op::CbRl => exec::exec_cb_rl(cpu, bus),
            Op::CbRr => exec::exec_cb_rr(cpu, bus),
            Op::CbSla => exec::exec_cb_sla(cpu, bus),
            Op::CbSra => exec::exec_cb_sra(cpu, bus),
            Op::CbSwap => exec::exec_cb_swap(cpu, bus),
            Op::CbSrl => exec::exec_cb_srl(cpu, bus),
            Op::CbBit => exec::exec_cb_bit(cpu, bus),
            Op::CbRes => exec::exec_cb_res(cpu, bus),
            Op::CbSet => exec::exec_cb_set(cpu, bus),
            Op::Jp => exec::exec_jp(cpu, bus),
            Op::JpHl => exec::exec_jp_hl(cpu, bus),
            Op::Jr => exec::exec_jr(cpu, bus),
            Op::Call => exec::exec_call(cpu, bus),
            Op::Ret => exec::exec_ret(cpu, bus),
            Op::Reti => exec::exec_reti(cpu, bus),
            Op::RetCc => exec::exec_ret_cc(cpu, bus),
            Op::Rst => exec::exec_rst(cpu, bus),
            Op::Push => exec::exec_push(cpu, bus),
            Op::Pop => exec::exec_pop(cpu, bus),
            Op::Halt => exec::exec_halt(cpu, bus),
            Op::Stop => exec::exec_stop(cpu, bus),
            Op::Di => exec::exec_di(cpu, bus),
            Op::Ei => exec::exec_ei(cpu, bus),
            Op::Interrupt => exec::exec_interrupt(cpu, bus),
            Op::Lock => false,
        }
    }
}

/// 自己完結した命令実行ユニット。
#[derive(Clone, Copy)]
pub struct Instr {
    /// 現在のマイクロステップ(命令自身の状態)
    pub step: u8,
    /// 書き込み先オペランド
    pub dst: Operand,
    /// 読み出し元オペランド / 補助オペランド(条件・ビット番号など)
    pub src: Operand,
    /// 命令ハンドラタグ
    pub op: Op,
}

impl Instr {
    /// オペランドなしの命令(NOP / フラグ操作 / 制御命令など)
    pub const fn simple(op: Op) -> Self {
        Self { step: 0, dst: Operand::None, src: Operand::None, op }
    }
    /// dst/src を伴う命令
    pub const fn with(dst: Operand, src: Operand, op: Op) -> Self {
        Self { step: 0, dst, src, op }
    }
    /// 割り込みディスパッチ(疑似命令)
    pub const fn interrupt() -> Self {
        Self::simple(Op::Interrupt)
    }
    /// 初期値(最初の emulate_cycle で decode により上書きされる)
    pub const fn nop() -> Self {
        Self::simple(Op::Nop)
    }
}
