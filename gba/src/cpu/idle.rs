//! 割り込みなどを待つだけのループを、次のイベントまで飛ばす。
//!
//! HALT を使わず、変数や I/O を読み続けて VBlank を待つゲームがある。バッチの中では周辺の状態が
//! 変わらないので、1 周して CPU の状態が元に戻り、メモリへの書き込みもなければ、残りも同じことの
//! 繰り返しになる。飛ばすのは周の整数倍なので、1 命令ずつ実行した結果と一致する。
//!
//! 命令の実行ループを遅くしないよう、調べるのはバッチの先頭だけにする。

use super::Cpu;
use crate::bus::Bus;

/// これより短いバッチでは、調べる手間のほうが大きい
const MIN_BUDGET: u32 = 100;
/// 待つだけのループとみなす最大の命令数
const MAX_LEN: u32 = 8;

impl Cpu {
    /// 待つだけのループにいれば、`budget` に届く直前まで飛ばす。進めたサイクル数を返す。
    #[inline(always)]
    pub(super) fn skip_idle_loop(&mut self, bus: &mut Bus, budget: u32) -> u32 {
        if budget < MIN_BUDGET {
            return 0;
        }
        match self.find_idle_loop(bus) {
            Some((head, tail)) => self.run_idle_loop(bus, budget, head, tail),
            None => 0,
        }
    }

    /// 今の PC を含む、読むだけの短いループの `(先頭, 末尾の分岐)` を探す。
    #[cold]
    #[inline(never)]
    fn find_idle_loop(&self, bus: &mut Bus) -> Option<(u32, u32)> {
        let thumb = self.thumb();
        let size = if thumb { 2 } else { 4 };
        let pc = self.regs[15] & !(size - 1);
        // 読むだけで状態が変わる領域は避ける
        if !matches!(pc >> 24, 0x2 | 0x3 | 0x8..=0xC) {
            return None;
        }
        let mut addr = pc;
        let head = loop {
            let op = if thumb { decode_thumb(bus.fetch16_fast(addr)) } else { decode_arm(bus.fetch32_fast(addr)) };
            match op {
                Op::Other => return None,
                Op::Branch(offset) => {
                    let head = addr.wrapping_add_signed(offset);
                    if head <= pc {
                        break head;
                    }
                }
                Op::Read => {}
            }
            addr += size;
            if addr - pc >= MAX_LEN * size {
                return None;
            }
        };
        if addr - head >= MAX_LEN * size {
            return None;
        }
        let mut before = head;
        while before < pc {
            let op = if thumb { decode_thumb(bus.fetch16_fast(before)) } else { decode_arm(bus.fetch32_fast(before)) };
            if op == Op::Other {
                return None;
            }
            before += size;
        }
        Some((head, addr))
    }

    #[cold]
    #[inline(never)]
    fn run_idle_loop(&mut self, bus: &mut Bus, budget: u32, head: u32, tail: u32) -> u32 {
        let timers_active = bus.timers.active_mask != 0;
        let mut elapsed = 0;
        let mut start = None;
        while elapsed < budget && (head..=tail).contains(&self.regs[15]) {
            if self.regs[15] == head {
                match start {
                    None => {
                        start = Some((self.regs, self.cpsr, elapsed));
                        bus.volatile_read = false;
                    }
                    Some((regs, cpsr, since)) => {
                        if regs == self.regs && cpsr == self.cpsr && !bus.volatile_read {
                            // 残りが 0 になる周は飛ばさず、普通に実行して同じ命令で止める
                            let lap = elapsed - since;
                            let skip = (budget - elapsed - 1) / lap * lap;
                            elapsed += skip;
                            if timers_active {
                                bus.pending_cycles += skip;
                            }
                        }
                        break;
                    }
                }
            }
            let cycles = self.step_outlined(bus);
            elapsed += cycles;
            if timers_active {
                bus.pending_cycles += cycles;
            }
        }
        elapsed
    }
}

impl Cpu {
    /// 命令の実装が 2 か所に展開されて、普段の実行ループの最適化が崩れるのを防ぐ
    #[cold]
    #[inline(never)]
    fn step_outlined(&mut self, bus: &mut Bus) -> u32 {
        self.step(bus)
    }
}

#[derive(PartialEq, Eq)]
enum Op {
    /// メモリや CPU のモードを変えない
    Read,
    /// [`Op::Read`] のうち、番地の決まった分岐。命令の番地から飛び先までの距離
    Branch(i32),
    Other,
}

fn decode_thumb(op: u16) -> Op {
    let load = op & 0x0800 != 0;
    let read = match op >> 12 {
        // 演算、即値、PC 相対ロード。BX は除く
        0x0..=0x4 => op >> 8 != 0x47,
        // レジスタ相対。0..=2 がストア
        0x5 => op >> 9 & 7 >= 3,
        0x6..=0x9 => load,
        // PC / SP からの番地の計算
        0xA => true,
        // 条件分岐。0xDE は未定義、0xDF は SWI
        0xD if op >> 8 & 0xF < 0xE => return Op::Branch((op as i8 as i32) * 2 + 4),
        0xE if !load => return Op::Branch(((op << 5) as i16 >> 4) as i32 + 4),
        _ => false,
    };
    if read { Op::Read } else { Op::Other }
}

fn decode_arm(op: u32) -> Op {
    let load = op & 1 << 20 != 0;
    let read = match op >> 25 & 7 {
        // 乗算・SWP・半語の転送。半語などのロードだけ認める
        0 if op & 0x90 == 0x90 => load && op & 0x60 != 0,
        // TST/TEQ/CMP/CMN の位置で S がないものは、MRS/MSR/BX
        0 | 1 => load || op >> 23 & 3 != 2,
        2 | 3 => load,
        5 if op & 1 << 24 == 0 => return Op::Branch(((op << 8) as i32 >> 6) + 8),
        _ => false,
    };
    if read { Op::Read } else { Op::Other }
}
