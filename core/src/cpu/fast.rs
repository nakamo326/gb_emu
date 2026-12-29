//! 命令単位の高速直接実行パス (`Cpu::run_fast`)。
//!
//! 次の Timer / PPU イベントまでの予算 `max_cycles` 内で、I/O 領域 (`0xFF00..=0xFF7F`, `0xFFFF`) を
//! 触らない高頻度命令をステートマシン (`self.instr.step`) を経由せずに一括実行する。
//! I/O アクセス・イベント境界またぎ・稀な命令（HALT/STOP/EI/RETI 等）に遭遇した時点で即座に中断し、
//! 呼び出し側 (`GameBoy::run_frame`) が周辺回路を同期したうえで 1 M-cycle 厳密実行へフォールバックする。
//! これにより `blargg` 系のサイクル厳密精度を 100% 保ったまま、ディスパッチと周辺回路の呼び出し回数を大幅に削減する。

use super::Cpu;
use crate::mmu::MemoryBus;

/// Timer / PPU I/O / APU / IF / IE を含まない安全なアドレスか（読み書き両用）。
/// - `0x0000..=0xFEFF` (ROM / VRAM / SRAM / WRAM / OAM): PPU モードはイベント境界まで不変のため安全
/// - `0xFF80..=0xFFFE` (HRAM): 周辺回路非依存のため安全
/// - `0xFF00..=0xFF7F` (I/O) と `0xFFFF` (IE): 周辺回路同期が必要なため除外
#[inline(always)]
fn is_non_io(addr: u16) -> bool {
    addr < 0xFF00 || addr.wrapping_sub(0xFF80) < 0x7F
}

/// 予算内で不変かつ読み出し副作用のない安全な読み出しアドレスか。
/// `is_non_io(addr)` に加え、`0xFF40..=0xFF4B` (PPU の LCDC/STAT/SCY/SCX/LY/LYC/BGP/OBP/WY/WX)
/// を許可する。PPU モード遷移・LY 更新は `cycles_to_next_event` 境界でのみ発生するため、
/// `run_fast` の予算内では値が不変であり、LY/STAT ポーリングループを厳密パスへ落とさず高速実行できる。
#[inline(always)]
fn is_safe_read(addr: u16) -> bool {
    is_non_io(addr) || addr.wrapping_sub(0xFF40) <= 0x0B
}

/// PPU モード遷移・LY/STAT 更新・Timer 割り込みに一切影響されない読み出し/フェッチ先か (ROM / WRAM / HRAM)。
#[inline(always)]
fn is_ppu_independent_read(addr: u16) -> bool {
    addr < 0x8000 || addr.wrapping_sub(0xC000) < 0x3E00 || addr.wrapping_sub(0xFF80) < 0x7F
}

/// PPU モード遷移・Cartridge MBC に一切影響しない書き込み先か (WRAM / Echo RAM / HRAM)。
#[inline(always)]
fn is_ppu_independent_write(addr: u16) -> bool {
    addr.wrapping_sub(0xC000) < 0x3E00 || addr.wrapping_sub(0xFF80) < 0x7F
}

/// 予算内のイベントタイミングに影響しない描画パラメータ系 PPU レジスタ下位バイトか。
/// SCY(0x42) / SCX(0x43) / BGP(0x47) / OBP0(0x48) / OBP1(0x49) / WY(0x4A) / WX(0x4B) は
/// Mode::Drawing 終了時の描画で参照されるだけで、モード遷移・割り込み・DMA を変えない。
#[inline(always)]
fn is_safe_ppu_write_lo(lo: u8) -> bool {
    lo == 0x42 || lo == 0x43 || lo.wrapping_sub(0x47) <= 0x04
}

/// 命令オペランド読出 (最大 +2 バイト) と次 fetch がすべて非 I/O 域に収まる PC か。
#[inline(always)]
fn is_safe_pc(pc: u16) -> bool {
    pc < 0xFEFD || pc.wrapping_sub(0xFF80) <= 0x7B
}

/// 1 バイト即値読み出し（`in_rom` 時は `Mmu::read` の 4 段分岐をバイパスし ROM 直通）。
#[inline(always)]
fn read_imm<B: MemoryBus>(bus: &B, addr: u16, in_rom: bool) -> u8 {
    if in_rom {
        bus.read_rom(addr)
    } else {
        bus.read(addr)
    }
}

/// 2 バイト即値（リトルエンディアン）読み出し（`in_rom` 時は ROM 直通）。
#[inline(always)]
fn read_imm16<B: MemoryBus>(bus: &B, pc: u16, in_rom: bool) -> u16 {
    if in_rom {
        (bus.read_rom(pc) as u16) | ((bus.read_rom(pc.wrapping_add(1)) as u16) << 8)
    } else {
        (bus.read(pc) as u16) | ((bus.read(pc.wrapping_add(1)) as u16) << 8)
    }
}

/// スタックへの 16bit 書込（WRAM/Echo 域なら `Mmu::write` 2 回をバイパスして WRAM へ直通）。
/// `sp2` は減算後の SP (`SP - 2`) で、`sp2` と `sp2 + 1` は呼び出し側で非 I/O 域と検証済み。
#[inline(always)]
fn write_stack16<B: MemoryBus>(bus: &mut B, sp2: u16, val: u16) {
    if sp2.wrapping_sub(0xC000) < 0x3DFF {
        bus.write_wram16(sp2, val);
    } else {
        write_stack16_slow(bus, sp2, val);
    }
}

#[cold]
#[inline(never)]
fn write_stack16_slow<B: MemoryBus>(bus: &mut B, sp2: u16, val: u16) {
    bus.write(sp2.wrapping_add(1), (val >> 8) as u8);
    bus.write(sp2, val as u8);
}

/// スタックからの 16bit 読出（WRAM/Echo 域なら `Mmu::read` 2 回をバイパスして WRAM へ直通）。
/// `sp0` は現在の SP で、`sp0` と `sp0 + 1` は呼び出し側で非 I/O 域と検証済み。
#[inline(always)]
fn read_stack16<B: MemoryBus>(bus: &B, sp0: u16) -> u16 {
    if sp0.wrapping_sub(0xC000) < 0x3DFF {
        bus.read_wram16(sp0)
    } else {
        read_stack16_slow(bus, sp0)
    }
}

#[cold]
#[inline(never)]
fn read_stack16_slow<B: MemoryBus>(bus: &B, sp0: u16) -> u16 {
    (bus.read(sp0) as u16) | ((bus.read(sp0.wrapping_add(1)) as u16) << 8)
}

/// `0xFF00 + lo` へのアクセスが APU レジスタを読み書きしうるか。
/// OAM DMA (0x46) と HDMA5 (0x55) は、転送元に I/O 域を指定されると APU を読むため含める。
#[inline(always)]
fn may_touch_apu(lo: u8) -> bool {
    matches!(lo, 0x10..=0x3F | 0x46 | 0x55)
}

/// ポーリングワープ用の高速除算。
/// `loop_cyc == 8` は右シフト、`loop_cyc == 6` は 32bit 乗算シフトで `udiv` を回避する。
/// `(avail * 0xAAAB) >> 18` は `avail <= 98_301` でオーバーフローせず `avail / 6` と完全一致する
/// （`run_fast` の `max_cycles <= 1024` なので常に正確）。
#[inline(always)]
fn fast_div_poll(avail: u32, loop_cyc: u32) -> u32 {
    if avail < loop_cyc {
        0
    } else if loop_cyc == 8 {
        avail >> 3
    } else if loop_cyc == 6 {
        avail.wrapping_mul(0xAAAB) >> 18
    } else {
        avail / loop_cyc
    }
}

/// 条件コード `cc` (0=NZ, 1=Z, 2=NC, 3=C) に対応するフラグマスク。
const COND_FLAG_MASK: [u8; 4] = [0x80, 0x80, 0x10, 0x10];

impl Cpu {
    #[inline(always)]
    fn fast_get_r8(&self, idx: u8) -> u8 {
        self.regs.r8(idx)
    }

    #[inline(always)]
    fn fast_set_r8(&mut self, idx: u8, v: u8) {
        self.regs.set_r8(idx, v);
    }

    #[inline(always)]
    fn fast_cond(&self, cc: u8) -> bool {
        ((self.regs.f() & COND_FLAG_MASK[cc as usize]) != 0) == ((cc & 1) != 0)
    }

    #[inline(always)]
    fn fast_alu(&mut self, op: u8, v: u8) {
        match op {
            0 => self.alu_add(v),
            1 => self.alu_adc(v),
            2 => self.alu_sub(v),
            3 => self.alu_sbc(v),
            4 => self.alu_and(v),
            5 => self.alu_xor(v),
            6 => self.alu_or(v),
            _ => self.alu_cp(v),
        }
    }

    /// 次の Timer/PPU イベントまで最大 `max_cycles` M-cycle 分だけ高頻度命令を一括実行し、
    /// 実際に消費した M-cycle 数を返す。
    ///
    /// `allow_overshoot` が true の場合、VSync・HBlank DMA・Timer 二重オーバーフローの恐れがない
    /// 境界に限り、PPU/Timer 非依存命令が最後の 1 命令だけ `max_cycles` を安全にまたぐことを許可し、
    /// 厳密 1 サイクルフォールバックの呼び出し回数を大幅に削減する。
    ///
    /// 前提: `self.can_run_fast(pending)` が true であること。
    pub fn run_fast<B: MemoryBus>(
        &mut self,
        bus: &mut B,
        max_cycles: u32,
        allow_overshoot: bool,
    ) -> u32 {
        let mut spent: u32 = 0;
        let mut pc = self.regs.pc;
        let mut op = self.opcode;
        // run_fast 中は I/O 書込 (0xFF50) が起きないため BootROM 状態はループ不変。
        let no_bootrom = !bus.bootrom_active();
        // 予算内不変ポーリングループ（LY/STAT/HRAM フラグ待ち等）の検出状態。
        // - 0: 未追跡
        // - 1..=31: A ロード命令で開始（純粋テスト ALU/BIT 命令をチェイン可能）
        // - 0x100 | cyc: BIT b,(HL) で開始（直後の条件分岐のみ許可）
        let mut poll_start: u16 = 0;
        let mut poll_cyc: u32 = 0;

        while spent < max_cycles {
            let rem = max_cycles - spent;
            // BootROM 無効かつ pc < 0x7FFE なら pc / pc+1 / 次 opcode すべて ROM 域 (< 0x8000) かつ安全 PC。
            let in_rom = no_bootrom && pc < 0x7FFE;
            if !in_rom && !is_safe_pc(pc) {
                break;
            }
            let can_cross = allow_overshoot && in_rom;
            let prev_poll_cyc = poll_cyc;
            poll_cyc = 0;

            let cyc: u32 = match op {
                // NOP
                0x00 => {
                    if prev_poll_cyc != 0 && prev_poll_cyc < 32 {
                        poll_cyc = prev_poll_cyc + 1;
                    }
                    1
                }

                // LD r, r' / LD r, (HL) / LD (HL), r (0x76 = HALT は除外)
                0x40..=0x75 | 0x77..=0x7F => {
                    let dst = (op >> 3) & 7;
                    let src = op & 7;
                    if src == 6 {
                        if rem < 2 && !can_cross {
                            break;
                        }
                        let hl = self.regs.hl();
                        if !is_safe_read(hl) {
                            break;
                        }
                        let v = bus.read(hl);
                        self.fast_set_r8(dst, v);
                        if dst == 7 {
                            poll_start = pc.wrapping_sub(1);
                            poll_cyc = 2;
                        }
                        2
                    } else if dst == 6 {
                        let hl = self.regs.hl();
                        if rem < 2 {
                            if !can_cross || !is_ppu_independent_write(hl) {
                                break;
                            }
                        } else if !is_non_io(hl) {
                            break;
                        }
                        let v = self.fast_get_r8(src);
                        bus.write(hl, v);
                        2
                    } else {
                        let v = self.fast_get_r8(src);
                        self.fast_set_r8(dst, v);
                        1
                    }
                }

                // 8bit ALU: ADD/ADC/SUB/SBC/AND/XOR/OR/CP r / (HL)
                0x80..=0xBF => {
                    let alu_op = (op >> 3) & 7;
                    let src = op & 7;
                    if src == 6 {
                        if rem < 2 && !can_cross {
                            break;
                        }
                        let hl = self.regs.hl();
                        if !is_safe_read(hl) {
                            break;
                        }
                        let v = bus.read(hl);
                        self.fast_alu(alu_op, v);
                        2
                    } else {
                        let v = self.fast_get_r8(src);
                        self.fast_alu(alu_op, v);
                        if prev_poll_cyc != 0 && prev_poll_cyc < 32 && alu_op != 1 && alu_op != 3 {
                            poll_cyc = prev_poll_cyc + 1;
                        }
                        1
                    }
                }

                // 8bit ALU imm8: ADD/ADC/SUB/SBC/AND/XOR/OR/CP d8
                0xC6 | 0xCE | 0xD6 | 0xDE | 0xE6 | 0xEE | 0xF6 | 0xFE => {
                    if rem < 2 && !can_cross {
                        break;
                    }
                    let v = read_imm(bus, pc, in_rom);
                    pc = pc.wrapping_add(1);
                    let alu_op = (op >> 3) & 7;
                    self.fast_alu(alu_op, v);
                    if prev_poll_cyc != 0 && prev_poll_cyc < 32 && alu_op != 1 && alu_op != 3 {
                        poll_cyc = prev_poll_cyc + 2;
                    }
                    2
                }

                // LD r, d8 / LD (HL), d8
                0x06 | 0x0E | 0x16 | 0x1E | 0x26 | 0x2E | 0x36 | 0x3E => {
                    let dst = (op >> 3) & 7;
                    if dst == 6 {
                        let hl = self.regs.hl();
                        if rem < 3 {
                            if !can_cross || !is_ppu_independent_write(hl) {
                                break;
                            }
                        } else if !is_non_io(hl) {
                            break;
                        }
                        let v = read_imm(bus, pc, in_rom);
                        pc = pc.wrapping_add(1);
                        bus.write(hl, v);
                        3
                    } else {
                        if rem < 2 && !can_cross {
                            break;
                        }
                        let v = read_imm(bus, pc, in_rom);
                        pc = pc.wrapping_add(1);
                        self.fast_set_r8(dst, v);
                        2
                    }
                }

                // INC r / INC (HL)
                0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C => {
                    let dst = (op >> 3) & 7;
                    if dst == 6 {
                        let hl = self.regs.hl();
                        if rem < 3 {
                            if !can_cross || !is_ppu_independent_write(hl) {
                                break;
                            }
                        } else if !is_non_io(hl) {
                            break;
                        }
                        let v = bus.read(hl);
                        let nv = self.inc8_val(v);
                        bus.write(hl, nv);
                        3
                    } else {
                        let v = self.fast_get_r8(dst);
                        let nv = self.inc8_val(v);
                        self.fast_set_r8(dst, nv);
                        1
                    }
                }

                // DEC r / DEC (HL)
                0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x35 | 0x3D => {
                    let dst = (op >> 3) & 7;
                    if dst == 6 {
                        let hl = self.regs.hl();
                        if rem < 3 {
                            if !can_cross || !is_ppu_independent_write(hl) {
                                break;
                            }
                        } else if !is_non_io(hl) {
                            break;
                        }
                        let v = bus.read(hl);
                        let nv = self.dec8_val(v);
                        bus.write(hl, nv);
                        3
                    } else {
                        let v = self.fast_get_r8(dst);
                        let nv = self.dec8_val(v);
                        self.fast_set_r8(dst, nv);
                        1
                    }
                }

                // LD rr, d16
                0x01 | 0x11 | 0x21 | 0x31 => {
                    if rem < 3 && !can_cross {
                        break;
                    }
                    let val = read_imm16(bus, pc, in_rom);
                    pc = pc.wrapping_add(2);
                    match (op >> 4) & 3 {
                        0 => self.regs.write_bc(val),
                        1 => self.regs.write_de(val),
                        2 => self.regs.write_hl(val),
                        _ => self.regs.sp = val,
                    }
                    3
                }

                // INC rr / DEC rr
                0x03 | 0x13 | 0x23 | 0x33 => {
                    if rem < 2 && !can_cross {
                        break;
                    }
                    match (op >> 4) & 3 {
                        0 => self.regs.write_bc(self.regs.bc().wrapping_add(1)),
                        1 => self.regs.write_de(self.regs.de().wrapping_add(1)),
                        2 => self.regs.write_hl(self.regs.hl().wrapping_add(1)),
                        _ => self.regs.sp = self.regs.sp.wrapping_add(1),
                    }
                    2
                }
                0x0B | 0x1B | 0x2B | 0x3B => {
                    if rem < 2 && !can_cross {
                        break;
                    }
                    match (op >> 4) & 3 {
                        0 => self.regs.write_bc(self.regs.bc().wrapping_sub(1)),
                        1 => self.regs.write_de(self.regs.de().wrapping_sub(1)),
                        2 => self.regs.write_hl(self.regs.hl().wrapping_sub(1)),
                        _ => self.regs.sp = self.regs.sp.wrapping_sub(1),
                    }
                    2
                }

                // ADD HL, rr
                0x09 | 0x19 | 0x29 | 0x39 => {
                    if rem < 2 && !can_cross {
                        break;
                    }
                    let v = match (op >> 4) & 3 {
                        0 => self.regs.bc(),
                        1 => self.regs.de(),
                        2 => self.regs.hl(),
                        _ => self.regs.sp,
                    };
                    let hl = self.regs.hl();
                    let (r, c) = hl.overflowing_add(v);
                    self.regs.set_nf(false);
                    self.regs.set_hf((hl & 0x0FFF) + (v & 0x0FFF) > 0x0FFF);
                    self.regs.set_cf(c);
                    self.regs.write_hl(r);
                    2
                }

                // LD (BC/DE/HL+/HL-), A
                0x02 | 0x12 | 0x22 | 0x32 => {
                    let addr = match op {
                        0x02 => self.regs.bc(),
                        0x12 => self.regs.de(),
                        _ => self.regs.hl(),
                    };
                    if rem < 2 {
                        if !can_cross || !is_ppu_independent_write(addr) {
                            break;
                        }
                    } else if !is_non_io(addr) {
                        break;
                    }
                    if op == 0x22 {
                        self.regs.write_hl(addr.wrapping_add(1));
                    } else if op == 0x32 {
                        self.regs.write_hl(addr.wrapping_sub(1));
                    }
                    bus.write(addr, self.regs.a());
                    2
                }

                // LD A, (BC/DE/HL+/HL-)
                0x0A | 0x1A | 0x2A | 0x3A => {
                    if rem < 2 && !can_cross {
                        break;
                    }
                    let addr = match op {
                        0x0A => self.regs.bc(),
                        0x1A => self.regs.de(),
                        _ => self.regs.hl(),
                    };
                    if !is_safe_read(addr) {
                        break;
                    }
                    if op == 0x2A {
                        self.regs.write_hl(addr.wrapping_add(1));
                    } else if op == 0x3A {
                        self.regs.write_hl(addr.wrapping_sub(1));
                    }
                    self.regs.set_a(bus.read(addr));
                    2
                }

                // LDH (a8), A / LDH A, (a8) — 書込は HRAM 直通 + タイミング非依存 PPU レジスタ、読出は HRAM + PPU 直通
                0xE0 => {
                    if rem < 3 && !can_cross {
                        break;
                    }
                    let a8 = read_imm(bus, pc, in_rom);
                    if a8.wrapping_sub(0x80) < 0x7F {
                        pc = pc.wrapping_add(1);
                        bus.write_hram(a8, self.regs.a());
                    } else if rem >= 3 && is_safe_ppu_write_lo(a8) {
                        pc = pc.wrapping_add(1);
                        bus.write_ppu_reg(a8, self.regs.a());
                    } else {
                        break;
                    }
                    3
                }
                0xF0 => {
                    if rem < 3 && !can_cross {
                        break;
                    }
                    let a8 = read_imm(bus, pc, in_rom);
                    let v = if a8.wrapping_sub(0x80) < 0x7F {
                        bus.read_hram(a8)
                    } else if a8.wrapping_sub(0x40) <= 0x0B && rem >= 2 {
                        // PPU 読出は 2 サイクル目に完了し 3 サイクル目は ROM フェッチのみのため rem==2 でも安全
                        bus.read_ppu_reg(a8)
                    } else {
                        break;
                    };
                    poll_start = pc.wrapping_sub(1);
                    poll_cyc = 3;
                    pc = pc.wrapping_add(1);
                    self.regs.set_a(v);
                    3
                }

                // LD (a16), A / LD A, (a16)
                0xEA => {
                    if rem < 4 && !can_cross {
                        break;
                    }
                    let addr = read_imm16(bus, pc, in_rom);
                    if rem < 4 {
                        if !is_ppu_independent_write(addr) {
                            break;
                        }
                    } else if !is_non_io(addr) {
                        break;
                    }
                    pc = pc.wrapping_add(2);
                    bus.write(addr, self.regs.a());
                    4
                }
                0xFA => {
                    if rem < 4 && !can_cross {
                        break;
                    }
                    let addr = read_imm16(bus, pc, in_rom);
                    if rem < 4 {
                        if !is_ppu_independent_read(addr) {
                            break;
                        }
                    } else if !is_safe_read(addr) {
                        break;
                    }
                    poll_start = pc.wrapping_sub(1);
                    poll_cyc = 4;
                    pc = pc.wrapping_add(2);
                    self.regs.set_a(bus.read(addr));
                    4
                }

                // LD ($FF00+C), A / LD A, ($FF00+C) — 書込は HRAM + 安全 PPU 直通、読出は HRAM + PPU 直通
                0xE2 => {
                    if rem < 2 && !can_cross {
                        break;
                    }
                    let c = self.regs.c();
                    if c.wrapping_sub(0x80) < 0x7F {
                        bus.write_hram(c, self.regs.a());
                    } else if rem >= 2 && is_safe_ppu_write_lo(c) {
                        bus.write_ppu_reg(c, self.regs.a());
                    } else {
                        break;
                    }
                    2
                }
                0xF2 => {
                    if rem < 2 && !can_cross {
                        break;
                    }
                    let c = self.regs.c();
                    let v = if c.wrapping_sub(0x80) < 0x7F {
                        bus.read_hram(c)
                    } else if c.wrapping_sub(0x40) <= 0x0B {
                        bus.read_ppu_reg(c)
                    } else {
                        break;
                    };
                    poll_start = pc.wrapping_sub(1);
                    poll_cyc = 2;
                    self.regs.set_a(v);
                    2
                }

                // LD (a16), SP
                0x08 => {
                    if rem < 5 {
                        break;
                    }
                    let addr = read_imm16(bus, pc, in_rom);
                    let addr1 = addr.wrapping_add(1);
                    if !is_non_io(addr) || !is_non_io(addr1) {
                        break;
                    }
                    pc = pc.wrapping_add(2);
                    bus.write(addr, self.regs.sp as u8);
                    bus.write(addr1, (self.regs.sp >> 8) as u8);
                    5
                }

                // ADD SP, e8 / LD HL, SP+e8
                0xE8 => {
                    if rem < 4 && !can_cross {
                        break;
                    }
                    let e = read_imm(bus, pc, in_rom) as i8 as i16 as u16;
                    let sp = self.regs.sp;
                    pc = pc.wrapping_add(1);
                    self.regs.set_f(
                        ((((sp & 0x000F) + (e & 0x000F) > 0x000F) as u8) << 5)
                            | ((((sp & 0x00FF) + (e & 0x00FF) > 0x00FF) as u8) << 4),
                    );
                    self.regs.sp = sp.wrapping_add(e);
                    4
                }
                0xF8 => {
                    if rem < 3 && !can_cross {
                        break;
                    }
                    let e = read_imm(bus, pc, in_rom) as i8 as i16 as u16;
                    let sp = self.regs.sp;
                    pc = pc.wrapping_add(1);
                    self.regs.set_f(
                        ((((sp & 0x000F) + (e & 0x000F) > 0x000F) as u8) << 5)
                            | ((((sp & 0x00FF) + (e & 0x00FF) > 0x00FF) as u8) << 4),
                    );
                    self.regs.write_hl(sp.wrapping_add(e));
                    3
                }

                // DAA
                0x27 => {
                    let mut a = self.regs.a();
                    let mut cf = self.regs.cf();
                    if !self.regs.nf() {
                        if cf || a > 0x99 {
                            a = a.wrapping_add(0x60);
                            cf = true;
                        }
                        if self.regs.hf() || (a & 0x0F) > 0x09 {
                            a = a.wrapping_add(0x06);
                        }
                    } else {
                        if cf {
                            a = a.wrapping_sub(0x60);
                        }
                        if self.regs.hf() {
                            a = a.wrapping_sub(0x06);
                        }
                    }
                    self.regs.set_a(a);
                    self.regs.set_f(
                        (self.regs.f() & 0x40) | (((a == 0) as u8) << 7) | ((cf as u8) << 4),
                    );
                    1
                }

                // LD SP, HL
                0xF9 => {
                    if rem < 2 && !can_cross {
                        break;
                    }
                    self.regs.sp = self.regs.hl();
                    2
                }

                // ローテート・フラグ操作・DI
                0x07 => {
                    let a = self.regs.a();
                    let c = a & 0x80 != 0;
                    self.regs.set_a((a << 1) | c as u8);
                    self.regs.set_f(if c { 0x10 } else { 0x00 });
                    1
                }
                0x0F => {
                    let a = self.regs.a();
                    let c = a & 0x01 != 0;
                    self.regs.set_a((a >> 1) | ((c as u8) << 7));
                    self.regs.set_f(if c { 0x10 } else { 0x00 });
                    1
                }
                0x17 => {
                    let a = self.regs.a();
                    let oc = self.regs.cf() as u8;
                    let nc = a & 0x80 != 0;
                    self.regs.set_a((a << 1) | oc);
                    self.regs.set_f(if nc { 0x10 } else { 0x00 });
                    1
                }
                0x1F => {
                    let a = self.regs.a();
                    let oc = self.regs.cf() as u8;
                    let nc = a & 0x01 != 0;
                    self.regs.set_a((a >> 1) | (oc << 7));
                    self.regs.set_f(if nc { 0x10 } else { 0x00 });
                    1
                }
                0x2F => {
                    self.regs.set_a(!self.regs.a());
                    self.regs.set_nf(true);
                    self.regs.set_hf(true);
                    1
                }
                0x37 => {
                    self.regs.set_nf(false);
                    self.regs.set_hf(false);
                    self.regs.set_cf(true);
                    1
                }
                0x3F => {
                    let c = self.regs.cf();
                    self.regs.set_nf(false);
                    self.regs.set_hf(false);
                    self.regs.set_cf(!c);
                    1
                }
                0xF3 => {
                    self.ime = false;
                    self.ei_delay = false;
                    1
                }

                // JR e8 / JR cc, e8
                0x18 => {
                    if rem < 3 && !can_cross {
                        break;
                    }
                    let off = read_imm(bus, pc, in_rom) as i8 as u16;
                    let target = pc.wrapping_add(1).wrapping_add(off);
                    if rem < 3 {
                        if !is_ppu_independent_read(target) {
                            break;
                        }
                    } else if !is_non_io(target) {
                        break;
                    }
                    pc = target;
                    3
                }
                0x20 | 0x28 | 0x30 | 0x38 => {
                    let take = self.fast_cond((op >> 3) & 3);
                    if take {
                        if rem < 3 && !can_cross {
                            break;
                        }
                        let off = read_imm(bus, pc, in_rom) as i8 as u16;
                        let target = pc.wrapping_add(1).wrapping_add(off);
                        if rem < 3 {
                            if !is_ppu_independent_read(target) {
                                break;
                            }
                        } else if !is_non_io(target) {
                            break;
                        }
                        pc = target;
                        if rem >= 3 && prev_poll_cyc != 0 && target == poll_start {
                            let loop_cyc = (prev_poll_cyc & 0xFF) + 3;
                            let extra = fast_div_poll(rem - 3, loop_cyc);
                            3 + extra * loop_cyc
                        } else {
                            3
                        }
                    } else {
                        if rem < 2 && !can_cross {
                            break;
                        }
                        pc = pc.wrapping_add(1);
                        2
                    }
                }

                // JP nn / JP cc, nn / JP HL
                0xC3 => {
                    if rem < 4 && !can_cross {
                        break;
                    }
                    let target = read_imm16(bus, pc, in_rom);
                    if rem < 4 {
                        if !is_ppu_independent_read(target) {
                            break;
                        }
                    } else if !is_non_io(target) {
                        break;
                    }
                    pc = target;
                    4
                }
                0xC2 | 0xCA | 0xD2 | 0xDA => {
                    let take = self.fast_cond((op >> 3) & 3);
                    if take {
                        if rem < 4 && !can_cross {
                            break;
                        }
                        let target = read_imm16(bus, pc, in_rom);
                        if rem < 4 {
                            if !is_ppu_independent_read(target) {
                                break;
                            }
                        } else if !is_non_io(target) {
                            break;
                        }
                        pc = target;
                        if rem >= 4 && prev_poll_cyc != 0 && target == poll_start {
                            let loop_cyc = (prev_poll_cyc & 0xFF) + 4;
                            let extra = fast_div_poll(rem - 4, loop_cyc);
                            4 + extra * loop_cyc
                        } else {
                            4
                        }
                    } else {
                        if rem < 3 && !can_cross {
                            break;
                        }
                        pc = pc.wrapping_add(2);
                        3
                    }
                }
                0xE9 => {
                    let target = self.regs.hl();
                    if !is_non_io(target) {
                        break;
                    }
                    pc = target;
                    1
                }

                // CALL nn / CALL cc, nn
                0xCD => {
                    if rem < 6 && !can_cross {
                        break;
                    }
                    let sp1 = self.regs.sp.wrapping_sub(1);
                    let sp2 = self.regs.sp.wrapping_sub(2);
                    let target = read_imm16(bus, pc, in_rom);
                    if rem < 6 {
                        if !is_ppu_independent_write(sp1)
                            || !is_ppu_independent_write(sp2)
                            || !is_ppu_independent_read(target)
                        {
                            break;
                        }
                    } else if !is_non_io(sp1) || !is_non_io(sp2) || !is_non_io(target) {
                        break;
                    }
                    let ret = pc.wrapping_add(2);
                    write_stack16(bus, sp2, ret);
                    self.regs.sp = sp2;
                    pc = target;
                    6
                }
                0xC4 | 0xCC | 0xD4 | 0xDC => {
                    let take = self.fast_cond((op >> 3) & 3);
                    if take {
                        if rem < 6 && !can_cross {
                            break;
                        }
                        let sp1 = self.regs.sp.wrapping_sub(1);
                        let sp2 = self.regs.sp.wrapping_sub(2);
                        let target = read_imm16(bus, pc, in_rom);
                        if rem < 6 {
                            if !is_ppu_independent_write(sp1)
                                || !is_ppu_independent_write(sp2)
                                || !is_ppu_independent_read(target)
                            {
                                break;
                            }
                        } else if !is_non_io(sp1) || !is_non_io(sp2) || !is_non_io(target) {
                            break;
                        }
                        let ret = pc.wrapping_add(2);
                        write_stack16(bus, sp2, ret);
                        self.regs.sp = sp2;
                        pc = target;
                        6
                    } else {
                        if rem < 3 && !can_cross {
                            break;
                        }
                        pc = pc.wrapping_add(2);
                        3
                    }
                }

                // RET / RETI / RET cc
                0xC9 => {
                    if rem < 4 && !can_cross {
                        break;
                    }
                    let sp0 = self.regs.sp;
                    let sp1 = sp0.wrapping_add(1);
                    if rem < 4 {
                        if !is_ppu_independent_read(sp0) || !is_ppu_independent_read(sp1) {
                            break;
                        }
                    } else if !is_non_io(sp0) || !is_non_io(sp1) {
                        break;
                    }
                    let target = read_stack16(bus, sp0);
                    if rem < 4 {
                        if !is_ppu_independent_read(target) {
                            break;
                        }
                    } else if !is_non_io(target) {
                        break;
                    }
                    self.regs.sp = sp0.wrapping_add(2);
                    pc = target;
                    4
                }
                0xD9 => {
                    if rem < 4 && !can_cross {
                        break;
                    }
                    let sp0 = self.regs.sp;
                    let sp1 = sp0.wrapping_add(1);
                    if rem < 4 {
                        if !is_ppu_independent_read(sp0) || !is_ppu_independent_read(sp1) {
                            break;
                        }
                    } else if !is_non_io(sp0) || !is_non_io(sp1) {
                        break;
                    }
                    let target = read_stack16(bus, sp0);
                    if rem < 4 {
                        if !is_ppu_independent_read(target) {
                            break;
                        }
                    } else if !is_non_io(target) {
                        break;
                    }
                    self.regs.sp = sp0.wrapping_add(2);
                    self.ime = true;
                    // 次命令のオーバーラップ fetch 後、ペンディング割り込みがあれば即座に厳密パスへ渡す
                    op = if no_bootrom && target < 0x8000 {
                        bus.read_rom(target)
                    } else {
                        bus.read(target)
                    };
                    pc = target.wrapping_add(1);
                    spent += 4;
                    if (bus.ie() & bus.if_() & 0x1F) != 0 {
                        break;
                    }
                    continue;
                }
                0xC0 | 0xC8 | 0xD0 | 0xD8 => {
                    let take = self.fast_cond((op >> 3) & 3);
                    if take {
                        if rem < 5 && !can_cross {
                            break;
                        }
                        let sp0 = self.regs.sp;
                        let sp1 = sp0.wrapping_add(1);
                        if rem < 5 {
                            if !is_ppu_independent_read(sp0) || !is_ppu_independent_read(sp1) {
                                break;
                            }
                        } else if !is_non_io(sp0) || !is_non_io(sp1) {
                            break;
                        }
                        let target = read_stack16(bus, sp0);
                        if rem < 5 {
                            if !is_ppu_independent_read(target) {
                                break;
                            }
                        } else if !is_non_io(target) {
                            break;
                        }
                        self.regs.sp = sp0.wrapping_add(2);
                        pc = target;
                        5
                    } else {
                        if rem < 2 && !can_cross {
                            break;
                        }
                        2
                    }
                }

                // RST n
                0xC7 | 0xCF | 0xD7 | 0xDF | 0xE7 | 0xEF | 0xF7 | 0xFF => {
                    if rem < 4 && !can_cross {
                        break;
                    }
                    let sp1 = self.regs.sp.wrapping_sub(1);
                    let sp2 = self.regs.sp.wrapping_sub(2);
                    if rem < 4 {
                        if !is_ppu_independent_write(sp1) || !is_ppu_independent_write(sp2) {
                            break;
                        }
                    } else if !is_non_io(sp1) || !is_non_io(sp2) {
                        break;
                    }
                    write_stack16(bus, sp2, pc);
                    self.regs.sp = sp2;
                    pc = (op & 0x38) as u16;
                    4
                }

                // PUSH rr
                0xC5 | 0xD5 | 0xE5 | 0xF5 => {
                    if rem < 4 && !can_cross {
                        break;
                    }
                    let sp1 = self.regs.sp.wrapping_sub(1);
                    let sp2 = self.regs.sp.wrapping_sub(2);
                    if rem < 4 {
                        if !is_ppu_independent_write(sp1) || !is_ppu_independent_write(sp2) {
                            break;
                        }
                    } else if !is_non_io(sp1) || !is_non_io(sp2) {
                        break;
                    }
                    let val = match (op >> 4) & 3 {
                        0 => self.regs.bc(),
                        1 => self.regs.de(),
                        2 => self.regs.hl(),
                        _ => self.regs.af(),
                    };
                    write_stack16(bus, sp2, val);
                    self.regs.sp = sp2;
                    4
                }

                // POP rr
                0xC1 | 0xD1 | 0xE1 | 0xF1 => {
                    if rem < 3 && !can_cross {
                        break;
                    }
                    let sp0 = self.regs.sp;
                    let sp1 = sp0.wrapping_add(1);
                    if rem < 3 {
                        if !is_ppu_independent_read(sp0) || !is_ppu_independent_read(sp1) {
                            break;
                        }
                    } else if !is_non_io(sp0) || !is_non_io(sp1) {
                        break;
                    }
                    let val = read_stack16(bus, sp0);
                    self.regs.sp = sp0.wrapping_add(2);
                    match (op >> 4) & 3 {
                        0 => self.regs.write_bc(val),
                        1 => self.regs.write_de(val),
                        2 => self.regs.write_hl(val),
                        _ => self.regs.write_af(val),
                    }
                    3
                }

                // CB プリフィックス（レジスタ対象 2 サイクル、および (HL) の BIT 3 / RMW 4 サイクル）
                0xCB => {
                    let cb = read_imm(bus, pc, in_rom);
                    let r = cb & 7;
                    let kind = cb >> 6;
                    let bit = (cb >> 3) & 7;
                    if r != 6 {
                        if rem < 2 && !can_cross {
                            break;
                        }
                        pc = pc.wrapping_add(1);
                        let v = self.fast_get_r8(r);
                        match kind {
                            0 => {
                                let nv = match bit {
                                    0 => self.rlc_t(v),
                                    1 => self.rrc_t(v),
                                    2 => self.rl_t(v),
                                    3 => self.rr_t(v),
                                    4 => self.sla_t(v),
                                    5 => self.sra_t(v),
                                    6 => self.swap_t(v),
                                    _ => self.srl_t(v),
                                };
                                self.fast_set_r8(r, nv);
                            }
                            1 => {
                                self.bit_test(v, bit);
                                if r == 7 && prev_poll_cyc != 0 && prev_poll_cyc < 32 {
                                    poll_cyc = prev_poll_cyc + 2;
                                }
                            }
                            2 => self.fast_set_r8(r, v & !(1 << bit)),
                            _ => self.fast_set_r8(r, v | (1 << bit)),
                        }
                        2
                    } else {
                        let hl = self.regs.hl();
                        if kind == 1 {
                            if rem < 3 {
                                // BIT b,(HL) は 2 サイクル目に読出完了・3 サイクル目は ROM フェッチのみ
                                if !can_cross
                                    || !(is_ppu_independent_read(hl)
                                        || (rem >= 2 && is_safe_read(hl)))
                                {
                                    break;
                                }
                            } else if !is_safe_read(hl) {
                                break;
                            }
                            poll_start = pc.wrapping_sub(1);
                            poll_cyc = 0x100 | 3;
                            pc = pc.wrapping_add(1);
                            let v = bus.read(hl);
                            self.bit_test(v, bit);
                            3
                        } else {
                            if rem < 4 {
                                if !can_cross || !is_ppu_independent_write(hl) {
                                    break;
                                }
                            } else if !is_non_io(hl) {
                                break;
                            }
                            pc = pc.wrapping_add(1);
                            let v = bus.read(hl);
                            let nv = match kind {
                                0 => match bit {
                                    0 => self.rlc_t(v),
                                    1 => self.rrc_t(v),
                                    2 => self.rl_t(v),
                                    3 => self.rr_t(v),
                                    4 => self.sla_t(v),
                                    5 => self.sra_t(v),
                                    6 => self.swap_t(v),
                                    _ => self.srl_t(v),
                                },
                                2 => v & !(1 << bit),
                                _ => v | (1 << bit),
                            };
                            bus.write(hl, nv);
                            4
                        }
                    }
                }

                // HALT / STOP / EI 等は厳密パスへ
                _ => break,
            };

            // 次命令のオーバーラップ fetch (halt_bug == false は前提)
            op = if no_bootrom && pc < 0x8000 {
                bus.read_rom(pc)
            } else {
                bus.read(pc)
            };
            pc = pc.wrapping_add(1);
            spent += cyc;
        }

        self.regs.pc = pc;
        self.opcode = op;
        spent
    }

    /// 割り込みディスパッチ（5 M-cycle）を一括高速実行する。
    /// 前提: `self.can_dispatch_interrupt_fast(pending)` かつ `cycles_to_next_event >= 5`。
    /// SP が非 I/O 域にあり正常にディスパッチ完了したら `true` を返す。
    #[inline(always)]
    pub fn dispatch_interrupt_fast<B: MemoryBus>(&mut self, bus: &mut B) -> bool {
        let sp1 = self.regs.sp.wrapping_sub(1);
        let sp2 = self.regs.sp.wrapping_sub(2);
        if !is_non_io(sp1) || !is_non_io(sp2) {
            return false;
        }
        let pending = bus.ie() & bus.if_() & 0x1F;
        if pending == 0 {
            return false;
        }
        let bit = pending.trailing_zeros() as u8;
        let vector = 0x0040u16 + (bit as u16) * 0x08;
        self.halted = false;
        self.ime = false;
        bus.set_if(bus.if_() & !(1 << bit));
        let ret = self.regs.pc.wrapping_sub(1);
        write_stack16(bus, sp2, ret);
        self.regs.sp = sp2;
        self.opcode = if !bus.bootrom_active() {
            bus.read_rom(vector)
        } else {
            bus.read(vector)
        };
        self.regs.pc = vector.wrapping_add(1);
        true
    }

    /// これから厳密実行する 1 命令が APU レジスタ域 (`0xFF10..=0xFF3F`) へアクセスしうるか判定する。
    /// false の場合、毎サイクルの APU 強制フラッシュを省略し 256 サイクルバッチを維持できる。
    #[inline(always)]
    pub fn strict_step_needs_apu_sync<B: MemoryBus>(&self, bus: &B) -> bool {
        // VRAM / OAM 上のコードは、オペランドを読むまでに PPU モードが変わると読み出し値も変わり、
        // ここでの先読み判定が当てにならないため常に同期する。
        let pc = self.regs.pc;
        if !self.done || pc.wrapping_sub(0x7FFE) < 0x2002 || pc >= 0xFDFE {
            return true;
        }
        let pending = bus.ie() & bus.if_() & 0x1F;
        if self.halted && pending == 0 {
            return false;
        }
        if self.ime && pending != 0 && !self.ei_delay {
            return self.regs.sp >= 0xFF00;
        }
        match self.opcode {
            // LDH (a8), A / LDH A, (a8)
            0xE0 | 0xF0 => {
                let a8 = if !bus.bootrom_active() && self.regs.pc < 0x8000 {
                    bus.read_rom(self.regs.pc)
                } else {
                    bus.read(self.regs.pc)
                };
                may_touch_apu(a8)
            }
            // LD ($FF00+C), A / LD A, ($FF00+C)
            0xE2 | 0xF2 => may_touch_apu(self.regs.c()),
            // LD (a16), A / LD A, (a16) / LD (a16), SP
            0xEA | 0xFA | 0x08 => {
                let hi_addr = self.regs.pc.wrapping_add(1);
                let hi = if !bus.bootrom_active() && hi_addr < 0x8000 {
                    bus.read_rom(hi_addr)
                } else {
                    bus.read(hi_addr)
                };
                hi == 0xFF
            }
            // BC / DE 間接アクセス
            0x02 | 0x0A => self.regs.b() == 0xFF,
            0x12 | 0x1A => self.regs.d() == 0xFF,
            // HL 間接アクセスがありうる命令（CB (HL) 含む）
            0x22 | 0x2A | 0x32 | 0x3A | 0x34 | 0x35 | 0x36 | 0x46 | 0x4E | 0x56 | 0x5E | 0x66
            | 0x6E | 0x70..=0x75 | 0x77 | 0x7E | 0x86 | 0x8E | 0x96 | 0x9E | 0xA6 | 0xAE | 0xB6
            | 0xBE | 0xCB => self.regs.h() == 0xFF,
            // スタック操作命令
            0xC0 | 0xC1 | 0xC4 | 0xC5 | 0xC7 | 0xC8 | 0xC9 | 0xCC | 0xCD | 0xCF | 0xD0 | 0xD1
            | 0xD4 | 0xD5 | 0xD7 | 0xD8 | 0xD9 | 0xDC | 0xDF | 0xE1 | 0xE5 | 0xE7 | 0xEF | 0xF1
            | 0xF5 | 0xF7 | 0xFF => self.regs.sp >= 0xFF00,
            // それ以外のレジスタ・即値・分岐・制御命令はメモリ I/O を一切行わない
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_div_poll_matches_exact_division() {
        for &loop_cyc in &[5u32, 6, 7, 8, 9, 10, 12] {
            for avail in 0u32..=2048 {
                assert_eq!(
                    fast_div_poll(avail, loop_cyc),
                    avail / loop_cyc,
                    "mismatch at avail={avail}, loop_cyc={loop_cyc}"
                );
            }
        }
    }
}
