//! よく使う命令だけを速く実行する、Cortex-M7 用の解釈器 (`interpreter.s`) の入口。
//!
//! Rust の解釈器は 1 命令に約 50 命令かかり、半分は取り込みと振り分けに使う。アセンブリでは
//! 残り時間と命令の位置をレジスタに置いたまま、次の命令の処理へ直接移れる。
//!
//! 動作の正しさは Rust の解釈器を基準にする。扱わない命令 (SWI、MSR、ARM と Thumb の切り替えなど) と
//! 番地 (I/O、パレット、SRAM など) に当たったら、その命令の前の状態で戻り、[`Cpu::step`] と同じ処理で
//! 1 命令進める。一致は `tools/gba_m7_bench` が QEMU で確かめる。

use super::thumb::{THUMB_LUT, ThumbOp};
use super::{COND_LUT, Cpu};
use crate::bus::Bus;
use core::mem::offset_of;
use core::ptr::null;

core::arch::global_asm!(include_str!("interpreter.s"), options(raw));

/// 領域 1 つの、ホスト側の置き場所。番地に `mask` を掛けて `limit` を超えるものは扱わない。
/// `mask` は番地の上位 4 ビットも残すので、どの領域でもない番地も `limit` で落ちる。
#[repr(C)]
#[derive(Clone, Copy)]
struct Region {
    base: *const u8,
    /// `mask` を 2 ビット右へ回したもの。4 の倍数でない番地は上位のビットが立ち、`word_limit` で落ちる
    word_mask: u32,
    word_limit: u32,
    mask: u32,
}

impl Region {
    const NONE: Self = Self { base: null(), word_mask: 0, word_limit: 0, mask: 0 };

    const fn new(base: *const u8, mask: u32, limit: usize) -> Self {
        let mask = mask | 0xF000_0000;
        Self { base, word_mask: mask.rotate_right(2), word_limit: limit as u32 / 4, mask }
    }
}

/// アセンブリと受け渡す値。[`Cpu`] の `regs` のすぐ後ろに置く。
#[repr(C)]
pub(super) struct Context {
    /// 実行しているコードの領域と、残りの大きさ
    code_base: *const u8,
    code_size: u32,
    /// 分岐した先でパイプラインを満たし直す時間
    refill: u32,
    /// コードの終わりを読み越さないよう、`left` から除いてある時間
    rest: i32,
    left: i32,
    flags: u32,
    delta: u32,
    fetch: u32,
    /// [`crate::timing::Timing::data`] の、今のコードの行
    data: *const u8,
    /// 続きの 32bit のアクセス時間
    seq: *const u8,
    next_op: *const u8,
    _pad: u32,
    loads: [Region; 16],
    stores: [Region; 16],
}

const _: () = {
    assert!(offset_of!(Cpu, regs) == 0 && offset_of!(Cpu, fast) == 64);
    assert!(offset_of!(Context, next_op) == 104 - 64);
    assert!(offset_of!(Context, loads) == 112 - 64 && offset_of!(Context, stores) == 368 - 64);
};

impl Context {
    pub(super) const fn new() -> Self {
        Self {
            code_base: null(),
            code_size: 0,
            refill: 0,
            rest: 0,
            left: 0,
            flags: 0,
            delta: 0,
            fetch: 0,
            data: null(),
            seq: null(),
            next_op: null(),
            _pad: 0,
            loads: [Region::NONE; 16],
            stores: [Region::NONE; 16],
        }
    }
}

// SAFETY: ポインタは `Cpu::run_fast` の中でだけ使い、使う前に必ず `map_memory` で今の `Bus` から作り直す
unsafe impl Send for Context {}

unsafe extern "C" {
    fn gba_fast_run(cpu: *mut u8, thumb: u32) -> u32;
}

impl Cpu {
    /// アセンブリが直接読み書きするメモリの場所を調べる。[`Cpu::run_fast`] の前に、バッチごとに呼ぶ。
    #[inline(always)]
    pub(super) fn map_memory(&mut self, bus: &mut Bus) {
        // どれも同じ所に置かれたままなので、表を作り直すのは初めの 1 回だけになる
        let (rom, vram) = (bus.rom.as_ptr(), bus.ppu.vram.as_ptr());
        let (ewram, iwram) = bus.work_ram_mut();
        let (ewram, iwram) = (ewram.as_ptr(), iwram.as_ptr());
        let loads = &self.fast.loads;
        let moved = [loads[2].base, loads[3].base, loads[6].base, loads[8].base] != [ewram, iwram, vram, rom];
        if moved || loads[8].word_limit != bus.rom.len() as u32 / 4 {
            self.build_memory_map(bus);
        }
    }

    #[cold]
    #[inline(never)]
    fn build_memory_map(&mut self, bus: &mut Bus) {
        let rom = Region::new(bus.rom.as_ptr(), 0x1FF_FFFF, bus.rom.len());
        self.fast.loads[0x8..0xE].fill(rom);
        let vram = Region::new(bus.ppu.vram.as_mut_ptr(), 0x1_FFFF, bus.ppu.vram.len());
        let (ewram, iwram) = bus.work_ram_mut();
        let ewram = Region::new(ewram.as_mut_ptr(), ewram.len() as u32 - 1, ewram.len());
        let iwram = Region::new(iwram.as_mut_ptr(), iwram.len() as u32 - 1, iwram.len());
        for map in [&mut self.fast.loads, &mut self.fast.stores] {
            map[2] = ewram;
            map[3] = iwram;
            map[6] = vram;
        }
    }

    /// 扱えない命令に当たるか、`bus.batch.left` がなくなるまで実行する。`regs[15]` は次の命令を指す。
    pub(super) fn run_fast(&mut self, bus: &mut Bus) {
        let thumb = self.thumb();
        let size = if thumb { 2 } else { 4 };
        let pc = self.regs[15] & !(size - 1);
        let region = self.fast.loads[(pc >> 24 & 0xF) as usize];
        let (at, code_size) = (pc & region.mask, region.word_limit * 4);
        if at >= code_size || pc >> 24 == 6 {
            return;
        }
        let code = bus.timing.code(pc, thumb);
        let left = bus.batch.left;
        // 1 命令に 1 サイクル以上かかるので、残りの命令の数までに抑えれば終わりを越えない
        let limited = left.min(((code_size - at) / size) as i32);
        let fast = &mut self.fast;
        fast.code_base = region.base;
        fast.code_size = code_size;
        fast.refill = code.refill as u32;
        fast.rest = left - limited;
        fast.left = limited;
        fast.flags = self.cpsr;
        fast.next_op = region.base.wrapping_add(at as usize);
        fast.delta = pc.wrapping_sub(fast.next_op as u32).wrapping_add(size);
        fast.fetch = code.fetch as u32;
        (fast.data, fast.seq) = bus.timing.tables(code.class);
        // SAFETY: `map_memory` が今の `bus` から求めた範囲の中だけを読み書きする。`self` と `bus` は
        // 可変で借りているので、ほかからは見えない。レジスタは AAPCS のとおりに保たれる
        let branched = unsafe { gba_fast_run((&raw mut *self).cast(), thumb as u32) } != 0;
        bus.batch.left = self.fast.left + self.fast.rest;
        self.cpsr = self.cpsr & 0x0FFF_FFFF | self.fast.flags & 0xF000_0000;
        if branched {
            bus.batch.left -= bus.timing.code(self.regs[15], thumb).refill as i32;
        }
    }
}

type Handler = unsafe extern "C" fn();

macro_rules! handlers {
    ($($name:ident)*) => { unsafe extern "C" { $(fn $name();)* } };
}

handlers! {
    thumb_slow arm_slow
    gba_t_lsl_imm gba_t_lsr_imm gba_t_lsr_32 gba_t_asr_imm gba_t_asr_32
    gba_t_add_reg gba_t_add_imm3 gba_t_sub_reg gba_t_sub_imm3
    gba_t_mov_imm_0 gba_t_mov_imm_1 gba_t_mov_imm_2 gba_t_mov_imm_3
    gba_t_mov_imm_4 gba_t_mov_imm_5 gba_t_mov_imm_6 gba_t_mov_imm_7
    gba_t_cmp_imm_0 gba_t_cmp_imm_1 gba_t_cmp_imm_2 gba_t_cmp_imm_3
    gba_t_cmp_imm_4 gba_t_cmp_imm_5 gba_t_cmp_imm_6 gba_t_cmp_imm_7
    gba_t_add_imm_0 gba_t_add_imm_1 gba_t_add_imm_2 gba_t_add_imm_3
    gba_t_add_imm_4 gba_t_add_imm_5 gba_t_add_imm_6 gba_t_add_imm_7
    gba_t_sub_imm_0 gba_t_sub_imm_1 gba_t_sub_imm_2 gba_t_sub_imm_3
    gba_t_sub_imm_4 gba_t_sub_imm_5 gba_t_sub_imm_6 gba_t_sub_imm_7
    gba_t_and gba_t_eor gba_t_alu_lsl gba_t_alu_lsr gba_t_alu_asr gba_t_adc gba_t_sbc gba_t_alu_ror
    gba_t_tst gba_t_neg gba_t_cmp gba_t_cmn gba_t_orr gba_t_mul gba_t_bic gba_t_mvn
    gba_t_hi_add gba_t_hi_cmp gba_t_hi_mov gba_t_bx gba_t_ldr_pc
    gba_t_str_reg gba_t_strh_reg gba_t_strb_reg gba_t_ldsb_reg
    gba_t_ldr_reg gba_t_ldrh_reg gba_t_ldrb_reg gba_t_ldsh_reg
    gba_t_str_imm gba_t_ldr_imm gba_t_strb_imm gba_t_ldrb_imm gba_t_strh_imm gba_t_ldrh_imm
    gba_t_str_sp gba_t_ldr_sp gba_t_add_pc gba_t_add_sp gba_t_add_sp_imm
    gba_t_push gba_t_push_lr gba_t_pop gba_t_pop_pc gba_t_stmia gba_t_ldmia
    gba_t_beq gba_t_bne gba_t_bcs gba_t_bcc gba_t_bmi gba_t_bpl gba_t_bvs gba_t_bvc
    gba_t_bhi gba_t_bls gba_t_bge gba_t_blt gba_t_bgt gba_t_ble
    gba_t_b gba_t_bl_hi gba_t_bl_lo gba_t_nop

    gba_a_misc gba_a_bx gba_a_b gba_a_bl
}

const fn thumb_handler(index: usize) -> Handler {
    // bit8-10 のレジスタと、bit8-11 の条件は、表の番号に含まれる
    let rd = index >> 2 & 7;
    match THUMB_LUT[index] {
        ThumbOp::LslImm => gba_t_lsl_imm,
        ThumbOp::LsrImm if index & 0x1F == 0 => gba_t_lsr_32,
        ThumbOp::LsrImm => gba_t_lsr_imm,
        ThumbOp::AsrImm if index & 0x1F == 0 => gba_t_asr_32,
        ThumbOp::AsrImm => gba_t_asr_imm,
        ThumbOp::AddReg => gba_t_add_reg,
        ThumbOp::SubReg => gba_t_sub_reg,
        ThumbOp::AddImm3 => gba_t_add_imm3,
        ThumbOp::SubImm3 => gba_t_sub_imm3,
        ThumbOp::MovImm => [
            gba_t_mov_imm_0, gba_t_mov_imm_1, gba_t_mov_imm_2, gba_t_mov_imm_3,
            gba_t_mov_imm_4, gba_t_mov_imm_5, gba_t_mov_imm_6, gba_t_mov_imm_7 as Handler,
        ][rd],
        ThumbOp::CmpImm => [
            gba_t_cmp_imm_0, gba_t_cmp_imm_1, gba_t_cmp_imm_2, gba_t_cmp_imm_3,
            gba_t_cmp_imm_4, gba_t_cmp_imm_5, gba_t_cmp_imm_6, gba_t_cmp_imm_7 as Handler,
        ][rd],
        ThumbOp::AddImm8 => [
            gba_t_add_imm_0, gba_t_add_imm_1, gba_t_add_imm_2, gba_t_add_imm_3,
            gba_t_add_imm_4, gba_t_add_imm_5, gba_t_add_imm_6, gba_t_add_imm_7 as Handler,
        ][rd],
        ThumbOp::SubImm8 => [
            gba_t_sub_imm_0, gba_t_sub_imm_1, gba_t_sub_imm_2, gba_t_sub_imm_3,
            gba_t_sub_imm_4, gba_t_sub_imm_5, gba_t_sub_imm_6, gba_t_sub_imm_7 as Handler,
        ][rd],
        ThumbOp::AluAnd => gba_t_and,
        ThumbOp::AluEor => gba_t_eor,
        ThumbOp::AluLsl => gba_t_alu_lsl,
        ThumbOp::AluLsr => gba_t_alu_lsr,
        ThumbOp::AluAsr => gba_t_alu_asr,
        ThumbOp::AluAdc => gba_t_adc,
        ThumbOp::AluSbc => gba_t_sbc,
        ThumbOp::AluRor => gba_t_alu_ror,
        ThumbOp::AluTst => gba_t_tst,
        ThumbOp::AluNeg => gba_t_neg,
        ThumbOp::AluCmp => gba_t_cmp,
        ThumbOp::AluCmn => gba_t_cmn,
        ThumbOp::AluOrr => gba_t_orr,
        ThumbOp::AluMul => gba_t_mul,
        ThumbOp::AluBic => gba_t_bic,
        ThumbOp::AluMvn => gba_t_mvn,
        ThumbOp::HiAdd => gba_t_hi_add,
        ThumbOp::HiCmp => gba_t_hi_cmp,
        ThumbOp::HiMov => gba_t_hi_mov,
        ThumbOp::HiBx => gba_t_bx,
        ThumbOp::LdrPc => gba_t_ldr_pc,
        ThumbOp::StrReg => gba_t_str_reg,
        ThumbOp::StrhReg => gba_t_strh_reg,
        ThumbOp::StrbReg => gba_t_strb_reg,
        ThumbOp::LdsbReg => gba_t_ldsb_reg,
        ThumbOp::LdrReg => gba_t_ldr_reg,
        ThumbOp::LdrhReg => gba_t_ldrh_reg,
        ThumbOp::LdrbReg => gba_t_ldrb_reg,
        ThumbOp::LdshReg => gba_t_ldsh_reg,
        ThumbOp::StrImm => gba_t_str_imm,
        ThumbOp::LdrImm => gba_t_ldr_imm,
        ThumbOp::StrbImm => gba_t_strb_imm,
        ThumbOp::LdrbImm => gba_t_ldrb_imm,
        ThumbOp::StrhImm => gba_t_strh_imm,
        ThumbOp::LdrhImm => gba_t_ldrh_imm,
        ThumbOp::StrSp => gba_t_str_sp,
        ThumbOp::LdrSp => gba_t_ldr_sp,
        ThumbOp::AddPc => gba_t_add_pc,
        ThumbOp::AddSp => gba_t_add_sp,
        ThumbOp::AddSpImm => gba_t_add_sp_imm,
        // bit8 が LR と PC
        ThumbOp::Push if index & 4 != 0 => gba_t_push_lr,
        ThumbOp::Push => gba_t_push,
        ThumbOp::Pop if index & 4 != 0 => gba_t_pop_pc,
        ThumbOp::Pop => gba_t_pop,
        ThumbOp::Stmia => gba_t_stmia,
        ThumbOp::Ldmia => gba_t_ldmia,
        ThumbOp::Bcond => [
            gba_t_beq, gba_t_bne, gba_t_bcs, gba_t_bcc, gba_t_bmi, gba_t_bpl, gba_t_bvs, gba_t_bvc,
            gba_t_bhi, gba_t_bls, gba_t_bge, gba_t_blt, gba_t_bgt, gba_t_ble as Handler, thumb_slow, thumb_slow,
        ][index >> 2 & 15],
        ThumbOp::Swi => thumb_slow,
        ThumbOp::B => gba_t_b,
        ThumbOp::BlHi => gba_t_bl_hi,
        ThumbOp::BlLo => gba_t_bl_lo,
        ThumbOp::Nop => gba_t_nop,
    }
}

/// 命令の bit6-15 で引く
#[unsafe(no_mangle)]
static gba_fast_thumb_table: [Handler; 1024] = {
    let mut table: [Handler; 1024] = [thumb_slow; 1024];
    let mut i = 0;
    while i < 1024 {
        table[i] = thumb_handler(i);
        i += 1;
    }
    table
};

/// アセンブリは `r8` からの距離で続きの表も引くので、並びを変えない
#[repr(C)]
struct ArmTables {
    /// 命令の bit20-27 で引く
    op: [Handler; 256],
    /// データ処理の、シフトを済ませた後の続き。bit20-24 で引く
    ready: [Handler; 32],
    cond: [u16; 16],
}

const _: () = assert!(offset_of!(ArmTables, ready) == 1024 && offset_of!(ArmTables, cond) == 1152);

/// データ処理の命令を、bit20-24 の番号の順に並べる。`[即値, レジスタ, シフト済み]`
macro_rules! data_processing {
    ($($i:literal $imm:ident $reg:ident $ready:ident)*) => {
        handlers! { $($imm $reg $ready)* }
        const DATA_PROCESSING: [[Handler; 3]; 32] = {
            let mut t: [[Handler; 3]; 32] = [[arm_slow; 3]; 32];
            $(t[$i] = [$imm, $reg, $ready];)*
            t
        };
    };
}

data_processing! {
    0 gba_a_and_imm gba_a_and_reg gba_a_and_ready
    1 gba_a_ands_imm gba_a_ands_reg gba_a_ands_ready
    2 gba_a_eor_imm gba_a_eor_reg gba_a_eor_ready
    3 gba_a_eors_imm gba_a_eors_reg gba_a_eors_ready
    4 gba_a_sub_imm gba_a_sub_reg gba_a_sub_ready
    5 gba_a_subs_imm gba_a_subs_reg gba_a_subs_ready
    6 gba_a_rsb_imm gba_a_rsb_reg gba_a_rsb_ready
    7 gba_a_rsbs_imm gba_a_rsbs_reg gba_a_rsbs_ready
    8 gba_a_add_imm gba_a_add_reg gba_a_add_ready
    9 gba_a_adds_imm gba_a_adds_reg gba_a_adds_ready
    10 gba_a_adc_imm gba_a_adc_reg gba_a_adc_ready
    11 gba_a_adcs_imm gba_a_adcs_reg gba_a_adcs_ready
    12 gba_a_sbc_imm gba_a_sbc_reg gba_a_sbc_ready
    13 gba_a_sbcs_imm gba_a_sbcs_reg gba_a_sbcs_ready
    17 gba_a_tst_imm gba_a_tst_reg gba_a_tst_ready
    19 gba_a_teq_imm gba_a_teq_reg gba_a_teq_ready
    21 gba_a_cmp_imm gba_a_cmp_reg gba_a_cmp_ready
    23 gba_a_cmn_imm gba_a_cmn_reg gba_a_cmn_ready
    24 gba_a_orr_imm gba_a_orr_reg gba_a_orr_ready
    25 gba_a_orrs_imm gba_a_orrs_reg gba_a_orrs_ready
    26 gba_a_mov_imm gba_a_mov_reg gba_a_mov_ready
    27 gba_a_movs_imm gba_a_movs_reg gba_a_movs_ready
    28 gba_a_bic_imm gba_a_bic_reg gba_a_bic_ready
    29 gba_a_bics_imm gba_a_bics_reg gba_a_bics_ready
    30 gba_a_mvn_imm gba_a_mvn_reg gba_a_mvn_ready
    31 gba_a_mvns_imm gba_a_mvns_reg gba_a_mvns_ready
}

/// 1 語か 1 バイトの転送。`[即値, レジスタ]` を、番地の決め方の順に並べる
macro_rules! transfers {
    ($table:ident: $($imm:ident $reg:ident)*) => {
        handlers! { $($imm $reg)* }
        const $table: [[Handler; 2]; 6] = [$([$imm, $reg]),*];
    };
}

transfers! { LDR:
    gba_a_ldr_da_imm gba_a_ldr_da_reg gba_a_ldr_ia_imm gba_a_ldr_ia_reg
    gba_a_ldr_db_imm gba_a_ldr_db_reg gba_a_ldr_dbw_imm gba_a_ldr_dbw_reg
    gba_a_ldr_ib_imm gba_a_ldr_ib_reg gba_a_ldr_ibw_imm gba_a_ldr_ibw_reg }
transfers! { STR:
    gba_a_str_da_imm gba_a_str_da_reg gba_a_str_ia_imm gba_a_str_ia_reg
    gba_a_str_db_imm gba_a_str_db_reg gba_a_str_dbw_imm gba_a_str_dbw_reg
    gba_a_str_ib_imm gba_a_str_ib_reg gba_a_str_ibw_imm gba_a_str_ibw_reg }
transfers! { LDRB:
    gba_a_ldrb_da_imm gba_a_ldrb_da_reg gba_a_ldrb_ia_imm gba_a_ldrb_ia_reg
    gba_a_ldrb_db_imm gba_a_ldrb_db_reg gba_a_ldrb_dbw_imm gba_a_ldrb_dbw_reg
    gba_a_ldrb_ib_imm gba_a_ldrb_ib_reg gba_a_ldrb_ibw_imm gba_a_ldrb_ibw_reg }
transfers! { STRB:
    gba_a_strb_da_imm gba_a_strb_da_reg gba_a_strb_ia_imm gba_a_strb_ia_reg
    gba_a_strb_db_imm gba_a_strb_db_reg gba_a_strb_dbw_imm gba_a_strb_dbw_reg
    gba_a_strb_ib_imm gba_a_strb_ib_reg gba_a_strb_ibw_imm gba_a_strb_ibw_reg }

handlers! {
    gba_a_ldm_da gba_a_ldm_daw gba_a_ldm_ia gba_a_ldm_iaw gba_a_ldm_db gba_a_ldm_dbw gba_a_ldm_ib gba_a_ldm_ibw
    gba_a_stm_da gba_a_stm_daw gba_a_stm_ia gba_a_stm_iaw gba_a_stm_db gba_a_stm_dbw gba_a_stm_ib gba_a_stm_ibw
}

const fn arm_handler(row: usize) -> Handler {
    // 下から L、W、B か S、U、P
    let (load, wb, bit22) = (row & 1 != 0, row >> 1 & 1, row & 4 != 0);
    let (up, pre) = (row >> 3 & 1, row >> 4 & 1);
    match row >> 5 {
        0 | 1 if row & 0x19 == 0x10 => match row {
            0x12 => gba_a_bx,
            0x10..0x17 => gba_a_misc,
            _ => arm_slow,
        },
        0 if row & 0x1E == 0xE => gba_a_misc,
        0 => DATA_PROCESSING[row & 0x1F][1],
        1 => DATA_PROCESSING[row & 0x1F][0],
        group @ (2 | 3) => {
            let form = if pre == 0 { up } else { 2 + up * 2 + wb };
            let table = match (load, bit22) {
                (true, false) => &LDR,
                (false, false) => &STR,
                (true, true) => &LDRB,
                (false, true) => &STRB,
            };
            table[form][group - 2]
        }
        // S ビットの付く形は、ユーザーモードのレジスタか CPSR に触れる
        4 if bit22 => arm_slow,
        4 => {
            let form = pre * 4 + up * 2 + wb;
            if load {
                [
                    gba_a_ldm_da, gba_a_ldm_daw, gba_a_ldm_ia, gba_a_ldm_iaw,
                    gba_a_ldm_db, gba_a_ldm_dbw, gba_a_ldm_ib, gba_a_ldm_ibw as Handler,
                ][form]
            } else {
                [
                    gba_a_stm_da, gba_a_stm_daw, gba_a_stm_ia, gba_a_stm_iaw,
                    gba_a_stm_db, gba_a_stm_dbw, gba_a_stm_ib, gba_a_stm_ibw as Handler,
                ][form]
            }
        }
        5 if pre != 0 => gba_a_bl,
        5 => gba_a_b,
        _ => arm_slow,
    }
}

#[unsafe(no_mangle)]
static gba_fast_arm_table: ArmTables = {
    let mut t = ArmTables { op: [arm_slow; 256], ready: [arm_slow; 32], cond: COND_LUT };
    let mut i = 0;
    while i < 256 {
        t.op[i] = arm_handler(i);
        i += 1;
    }
    i = 0;
    while i < 32 {
        t.ready[i] = DATA_PROCESSING[i][2];
        i += 1;
    }
    t
};
