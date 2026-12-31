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

/// 待つだけのループを飛ばしても、1 命令ずつの実行と一致すること。
#[cfg(all(test, feature = "alloc", not(feature = "scanline-only")))]
mod tests {
    use crate::gba::Gba;

    const IWRAM: u32 = 0x0300_0000;
    const IO: u32 = 0x0400_0000;

    /// ARM の命令列を ROM の先頭から実行する。割り込みハンドラは IF を消し、IWRAM の先頭に数を足す
    fn gba_with(rom: &[u32]) -> Gba {
        let mut gba = Gba::new(rom.iter().flat_map(|w| w.to_le_bytes()).collect(), None);
        let handler = [
            0xE28F_1010, // add r1, pc, #16
            0xE891_000E, // ldmia r1, {r1, r2, r3}
            0xE1C1_20B0, // strh r2, [r1]
            0xE593_0000, // ldr r0, [r3]
            0xE280_0001, // add r0, #1
            0xEA00_0002, // b +2
            IO + 0x202,
            0xFFFF,
            IWRAM,
            0xE583_0000, // str r0, [r3]
            0xE12F_FF1E, // bx lr
        ];
        for (i, w) in handler.into_iter().enumerate() {
            gba.bus.write32(IWRAM + 0x100 + i as u32 * 4, w);
        }
        gba.bus.write32(0x0300_7FFC, IWRAM + 0x100);
        gba.bus.write16(IO + 4, 0x0008); // VBlank
        gba.bus.write16(IO + 0x200, 0x0009);
        gba.bus.write16(IO + 0x208, 1);
        gba
    }

    /// 2 通りの実行を比べ、1 フレームごとの IWRAM 先頭の値を返す。
    fn compare(name: &str, rom: &[u32], timer: u32) -> Vec<u32> {
        let [mut fast, mut slow] = [gba_with(rom), gba_with(rom)];
        for gba in [&mut fast, &mut slow] {
            gba.bus.write32(IO + 0x100, timer);
            // オーバーフローがタイマー 0 の変わり目と重ならない値にする
            gba.bus.write32(IO + 0x104, 0x0080_1234);
        }
        (0..6)
            .map(|frame| {
                fast.run_frame();
                while !slow.step() {}
                assert_eq!(fast.cpu.regs, slow.cpu.regs, "{name}: {frame} フレーム目のレジスタ");
                assert_eq!(fast.cpu.cpsr, slow.cpu.cpsr, "{name}");
                for addr in [IWRAM, IWRAM + 4, IWRAM + 8, IO + 0x100, IO + 0x200] {
                    assert_eq!(fast.bus.read32(addr), slow.bus.read32(addr), "{name}: {addr:08X}");
                }
                fast.bus.read32(IWRAM)
            })
            .collect()
    }

    #[test]
    fn skipping_matches_single_steps() {
        // r1 = IWRAM、r2 = IO、r4 = 回数。待ち終わるたびに r4 を増やして IWRAM + 4 に書く
        let arm = |body: &[u32]| {
            let mut rom = vec![0xE3A0_1403, 0xE3A0_2404, 0xE3A0_4000];
            let head = rom.len() as i32;
            rom.extend(body);
            rom.extend([0xE284_4001, 0xE581_4004]);
            let back = head - rom.len() as i32 - 2;
            rom.push(0xEA00_0000 | back as u32 & 0xFF_FFFF);
            rom
        };
        let loops = [
            // 割り込みの数が変わるまで待つ: ldr r5,[r1]; 1: ldr r0,[r1]; cmp r0,r5; beq 1b
            ("変数", arm(&[0xE591_5000, 0xE591_0000, 0xE150_0005, 0x0AFF_FFFC])),
            // VCOUNT が 100 になるまで待ち、101 になるまで待つ
            ("VCOUNT", arm(&[
                0xE1D2_00B6, 0xE350_0064, 0x1AFF_FFFC, // ldrh r0,[r2,#6]; cmp #100; bne
                0xE1D2_00B6, 0xE350_0064, 0x0AFF_FFFC,
            ])),
            // タイマーは読むたびに変わりうる: r3 = IO+0x100; 1: ldrh r0,[r3]; tst r0,#0x40; beq 1b;
            // 抜けた時刻をタイマー 1 から r7 に積む; 2: ...; bne 2b
            ("タイマー", arm(&[
                0xE282_3C01, 0xE1D3_00B0, 0xE310_0040, 0x0AFF_FFFC, 0xE1D3_60B4, 0xE087_7006,
                0xE1D3_00B0, 0xE310_0040, 0x1AFF_FFFC,
            ])),
            // メモリで数えながら待つ。レジスタは毎周同じになるが、飛ばせない:
            // 1: ldr r0,[r1,#8]; add r0,#1; str r0,[r1,#8]; ldr r0,[r1]; tst r0,#1; beq 1b; 2: ldr; tst; bne 2b
            ("書き込み", arm(&[
                0xE591_0008, 0xE280_0001, 0xE581_0008, 0xE591_0000, 0xE310_0001, 0x0AFF_FFF9,
                0xE591_0000, 0xE310_0001, 0x1AFF_FFFC,
            ])),
            // レジスタを数えるループ: mov r0,#0x400; 1: subs r0,#1; bne 1b
            ("回数", arm(&[0xE3A0_0B01, 0xE250_0001, 0x1AFF_FFFD])),
            // 抜けないループ
            ("無限", vec![0xEAFF_FFFE]),
            // Thumb: add r0,pc,#1; bx r0; mov r1,#3; lsl r1,#24; 0: ldr r2,[r1]; 1: ldr r0,[r1]; cmp r0,r2;
            // beq 1b; add r4,#1; str r4,[r1,#4]; b 0b
            ("Thumb", vec![
                0xE28F_0001, 0xE12F_FF10, 0x0609_2103, 0x6808_680A, 0xD0FC_4290, 0x604C_3401, 0x46C0_E7F8,
            ]),
        ];
        for (name, rom) in loops {
            // 止めたまま、1024 サイクルごと、1 サイクルごとに 0xFF00 から割り込みつき、など
            for timer in [0, 0x0083_0000, 0x0080_0000, 0x00C0_F000, 0x00C1_FFF0] {
                let counts = compare(name, &rom, timer);
                assert!(counts[5] >= 5, "{name}: 割り込みが来ない");
            }
        }
    }
}
