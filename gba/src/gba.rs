//! CPU・バス・周辺を束ねるトップレベル。
//!
//! GB 側と違いプラットフォームトレイトは持たず、ホストが
//! `run_frame()` → `framebuffer()` 描画 → `set_keys()` を毎フレーム回す。
//! タイミングは PPU のサイクルカウントが基準（1 フレーム = 280896 サイクル）。

#[cfg(feature = "alloc")]
use alloc::vec::Vec;

use crate::bus::{Batch, Bus};
#[cfg(not(feature = "alloc"))]
pub use crate::bus::GbaMemory;
use crate::cpu::Cpu;
use crate::ppu::{Ppu, PpuEvents, ScanlineSink};

pub const CYCLES_PER_FRAME: u32 = 280_896;
/// 16.777216 MHz
pub const CLOCK_HZ: u32 = 1 << 24;

pub struct Gba {
    pub cpu: Cpu,
    pub bus: Bus,
}

impl Gba {
    /// bios が None の場合は HLE BIOS で動作する（PC は ROM エントリから開始）。
    #[cfg(feature = "alloc")]
    pub fn new(rom: Vec<u8>, bios: Option<Vec<u8>>) -> Self {
        let hle = bios.is_none();
        let bus = Bus::new(rom, bios);
        Self::from_bus(bus, hle)
    }

    /// ヒープ割当なし (`--no-default-features`) で外部配置バッファ（DTCM/OCRAM2/PSRAM）から起動する。
    ///
    /// `bios` が `None` の場合は HLE BIOS で動作する。
    #[cfg(not(feature = "alloc"))]
    pub fn new_static(rom: &'static [u8], bios: Option<&'static [u8]>, mem: GbaMemory) -> Self {
        let hle = bios.is_none();
        let bus = Bus::new_static(rom, bios, mem);
        Self::from_bus(bus, hle)
    }

    fn from_bus(bus: Bus, hle: bool) -> Self {
        let mut cpu = Cpu::new();
        if hle {
            cpu.hle_bios = true;
            cpu.apply_post_bios_state();
        }
        Self { cpu, bus }
    }

    /// 1 命令（halt 中は数サイクル）進める。フレーム完成で true を返す。
    #[cfg(not(feature = "scanline-only"))]
    pub fn step(&mut self) -> bool {
        self.step_inner(|ppu, cycles| ppu.step(cycles))
    }

    /// 1 命令（halt 中は数サイクル）進め、可視スキャンラインを `sink` へ直出力する。
    pub fn step_with_sink<S: ScanlineSink>(&mut self, sink: &mut S) -> bool {
        self.step_inner(|ppu, cycles| ppu.step_with_sink(cycles, sink))
    }

    #[inline(always)]
    fn step_inner<F: FnMut(&mut Ppu, u32) -> PpuEvents>(&mut self, mut step_ppu: F) -> bool {
        self.poll_irq();
        let wait = self.take_wait();
        let cycles = if wait != 0 {
            wait
        } else if self.cpu.halted {
            16 // halt 中は割り込みチェック粒度だけ時間を進める
        } else {
            self.cpu.step(&mut self.bus)
        };
        self.advance(cycles, &mut step_ppu)
    }

    /// HALT の要求と割り込みを受ける。
    #[inline(always)]
    fn poll_irq(&mut self) {
        if self.bus.halt_request {
            self.bus.halt_request = false;
            self.cpu.halted = true;
        }
        // 割り込みがもう来ていれば、HALT はすぐに解ける
        if self.bus.ie & self.bus.if_ != 0 {
            self.cpu.halted = false;
            if self.bus.ime {
                self.cpu.irq(&mut self.bus);
            }
        }
    }

    /// CPU を動かさずに周辺だけを進める。フレーム完成で true を返す。
    #[inline(always)]
    fn advance<F: FnMut(&mut Ppu, u32) -> PpuEvents>(&mut self, cycles: u32, step_ppu: &mut F) -> bool {
        self.bus.apu.step(cycles);
        self.bus.step_timers(cycles);
        self.bus.dma_service();
        let ev = step_ppu(&mut self.bus.ppu, cycles);
        self.apply_ppu_events(ev)
    }

    fn cycles_to_next_event(&self) -> u32 {
        self.bus.ppu.cycles_to_next_event().min(self.bus.timers.cycles_to_next_overflow())
    }

    /// DMA と BIOS の関数に CPU を取られていれば、次のイベントまでに進める時間を返す。割り込みを受けた後に呼ぶ。
    #[inline(always)]
    fn take_wait(&mut self) -> u32 {
        if self.cpu.halted {
            // 止まっている CPU を、DMA がさらに待たせることはない
            self.bus.dma_stall = 0;
            return 0;
        }
        let next = self.cycles_to_next_event();
        let left = if self.bus.dma_stall != 0 {
            &mut self.bus.dma_stall
        } else if let Some(busy) = self.cpu.busy() {
            &mut busy.cycles
        } else {
            return 0;
        };
        let cycles = next.min(*left);
        *left -= cycles;
        cycles
    }

    /// PPU のイベントを割り込みと DMA へつなぐ。フレーム完成で true を返す。
    #[inline(always)]
    fn apply_ppu_events(&mut self, ev: PpuEvents) -> bool {
        self.bus.if_ |= ev.irq;
        if ev.vblank_dma {
            self.bus.dma_trigger(1);
        }
        if ev.hblank_dma {
            self.bus.dma_trigger(2);
        }
        self.bus.dma_service();
        ev.frame_done
    }

    /// イベント駆動バッチ実行で 1 フレーム分を進める（内部フレームバッファ描画）。
    ///
    /// PPU の次イベント（HBlank 開始 / ライン終端）およびタイマーの次オーバーフロー境界まで
    /// CPU を一括実行し、境界や状態変化時（DMA/Timer/IRQ/HALT）のみ周辺を更新する。
    /// 挙動は、音のレジスタが効く時刻（[`crate::apu`]）を除き、[`Gba::step`] の 1 命令刻み実行と一致する。
    #[cfg(not(feature = "scanline-only"))]
    pub fn run_frame(&mut self) {
        self.run_frame_inner(|ppu, cycles| ppu.step(cycles));
    }

    /// イベント駆動バッチ実行で 1 フレーム分を進め、可視スキャンラインごとに `sink` へ直出力する。
    ///
    /// 76.8KB 内部フレームバッファを経由せず 1 ライン (480B) 単位で LCD/DMA へ送出できる。
    pub fn run_frame_with_sink<S: ScanlineSink>(&mut self, sink: &mut S) {
        self.run_frame_inner(|ppu, cycles| ppu.step_with_sink(cycles, sink));
    }

    #[inline(always)]
    fn run_frame_inner<F: FnMut(&mut Ppu, u32) -> PpuEvents>(&mut self, mut step_ppu: F) {
        loop {
            // 1. HALT 要求・割り込みのチェックと、DMA や BIOS の関数の残り時間
            self.poll_irq();
            let wait = self.take_wait();
            if wait != 0 {
                if self.advance(wait, &mut step_ppu) {
                    return;
                }
                continue;
            }

            // 2. HALT 中: 16 サイクル刻みのイベント前区間を O(1) 一括ワープ
            if self.cpu.halted {
                let dist = self.cycles_to_next_event();
                if dist > 16 && self.bus.dma.pending_mask == 0 {
                    // step() の 16 サイクル刻みと同じ余りになるよう 16 の倍数で境界直前までワープ
                    let warp = ((dist - 1) >> 4) << 4;
                    self.bus.apu.step(warp);
                    self.bus.step_timers(warp);
                    self.bus.ppu.advance_no_event(warp);
                }
                // 境界を踏む 1 ステップ（16 サイクル）
                if self.advance(16, &mut step_ppu) {
                    return;
                }
                continue;
            }

            // 3. 保留中の DMA は 1 命令ごとに調べる。保留中の割り込みは I フラグで禁止されている間だけ
            //    残り、解けるときに CPU がバッチを止めるので、ここで分ける必要はない
            if self.bus.dma.pending_mask != 0 {
                let cycles = self.cpu.step(&mut self.bus);
                if self.advance(cycles, &mut step_ppu) {
                    return;
                }
                continue;
            }

            // 4. 通常ホットパス: 次イベント境界まで CPU をタイトに連続実行
            let budget = self.cycles_to_next_event();
            self.bus.batch = Batch::start(budget);
            self.cpu.run_batch(&mut self.bus, budget);

            // バッチ終了後に Timer / DMA / PPU を一括同期
            let elapsed = self.bus.batch.elapsed();
            self.bus.apu.step(elapsed);
            self.bus.flush_timers();
            self.bus.batch = Batch::default();
            self.bus.dma_service();
            let ev = step_ppu(&mut self.bus.ppu, elapsed);
            if self.apply_ppu_events(ev) {
                return;
            }
        }
    }

    /// 240x160 のフレームバッファ（デフォルトは RGB555、`rgb565-output` 有効時は RGB565）。
    #[cfg(not(feature = "scanline-only"))]
    pub fn framebuffer(&self) -> &[u16] {
        &self.bus.ppu.framebuffer[..]
    }

    /// 押下中キーのビットマスク (bit0:A 1:B 2:Select 3:Start 4:→ 5:← 6:↑ 7:↓ 8:R 9:L)
    pub fn set_keys(&mut self, keys: u16) {
        self.bus.set_keys(keys);
    }
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    #[cfg(feature = "scanline-only")]
    use crate::test_util::NullSink;
    use super::Gba;
    use crate::test_util::{IWRAM, setup, step_gba};

    #[test]
    fn ppu_vblank_irq_and_intr_wait() {
        // VBlankIntrWait がハンドラのフラグ書き込みで解除されるか
        let mut gba = setup(&[]);
        // メイン: SWI 5 (VBlankIntrWait) → 次命令で r5 = 1
        gba.bus.write32(IWRAM, 0xEF05_0000);
        gba.bus.write32(IWRAM + 4, 0xE3A0_5001); // MOV r5, #1
        gba.bus.write32(IWRAM + 8, 0xEAFF_FFFE); // B self
        // ハンドラ: BIOS フラグに VBlank を立て、IF を ack して復帰
        let handler = IWRAM + 0x100;
        gba.bus.write32(0x0300_7FFC, handler);
        // MOV r1, #0x04000000 / ADD r1, r1, #0x200 / MOV r2, #1 / STRH r2, [r1, #2]
        gba.bus.write32(handler, 0xE3A0_1301);
        gba.bus.write32(handler + 4, 0xE281_1C02);
        gba.bus.write32(handler + 8, 0xE3A0_2001);
        gba.bus.write32(handler + 12, 0xE1C1_20B2);
        // MOV r3, #0x03000000 / ORR r3, r3, #0x7F00 / ORR r3, r3, #0xF8 / STRH r2, [r3]
        gba.bus.write32(handler + 16, 0xE3A0_3403);
        gba.bus.write32(handler + 20, 0xE383_3C7F);
        gba.bus.write32(handler + 24, 0xE383_30F8);
        gba.bus.write32(handler + 28, 0xE1C3_20B0);
        gba.bus.write32(handler + 32, 0xE12F_FF1E); // BX lr
        // IE: VBlank, IME on, DISPSTAT: VBlank IRQ 有効
        gba.bus.write16(0x0400_0200, 0x0001);
        gba.bus.write16(0x0400_0208, 1);
        gba.bus.write16(0x0400_0004, 0x0008);

        #[cfg(not(feature = "scanline-only"))]
        gba.run_frame();
        #[cfg(feature = "scanline-only")]
        gba.run_frame_with_sink(&mut NullSink);
        // フレーム末尾の VBlank でハンドラが走り、IntrWait が解除されて r5 = 1
        for _ in 0..100 {
            step_gba(&mut gba);
        }
        assert_eq!(gba.cpu.regs[5], 1);
    }

    #[test]
    fn intr_wait_ignores_return_from_nested_irq() {
        // VBlank を待つ間に来た VCOUNT のハンドラが、多重割り込みを許して中で別の割り込みを受ける。
        // 内側から戻っても外側のハンドラを最後まで実行し、VBlank まで待ち続ける
        let mut gba = setup(&[
            0xEF05_0000, // swi VBlankIntrWait
            0xE3A0_5001, // mov r5, #1
            0xEAFF_FFFE,
        ]);
        let handler = [
            0xE59F_1040, // ldr r1, [pc, #0x40] (0x04000200)
            0xE1D1_20B2, // ldrh r2, [r1, #2]
            0xE1C1_20B2, // strh r2, [r1, #2] (IF を消す)
            0xE59F_3038, // ldr r3, [pc, #0x38] (0x03007FF8)
            0xE1C3_20B0, // strh r2, [r3]
            0xE312_0004, // tst r2, #4
            0x012F_FF1E, // bxeq lr
            0xE14F_0000, // mrs r0, spsr
            0xE92D_4001, // push {r0, lr}
            0xE3A0_009F, // mov r0, #0x9F
            0xE129_F000, // msr cpsr, r0 (SYS、禁止のまま)
            0xE3A0_001F, // mov r0, #0x1F
            0xE129_F000, // msr cpsr, r0 (許可)
            0xE286_6001, // add r6, #1
            0xE3A0_0092, // mov r0, #0x92
            0xE129_F000, // msr cpsr, r0 (IRQ に戻る)
            0xE8BD_4001, // pop {r0, lr}
            0xE12F_FF1E, // bx lr
            0x0400_0200,
            0x0300_7FF8,
        ];
        for (i, op) in handler.into_iter().enumerate() {
            gba.bus.write32(IWRAM + 0x100 + i as u32 * 4, op);
        }
        gba.bus.write32(0x0300_7FFC, IWRAM + 0x100);
        gba.bus.write16(0x0400_0004, 100 << 8 | 0x38); // VCOUNT 100、HBlank、VBlank
        gba.bus.write16(0x0400_0200, 0x0007);
        run_frame(&mut gba);
        assert_eq!((gba.cpu.regs[5], gba.cpu.regs[6]), (0, 1));
        run_frame(&mut gba);
        assert_eq!((gba.cpu.regs[5], gba.cpu.regs[6]), (1, 2));
    }

    #[test]
    fn halt_wakes_at_once_when_irq_is_pending() {
        // IME が 0 でも、IE と IF が重なれば HALT は解ける。ハンドラには飛ばない
        let mut gba = setup(&[
            0xE5C1_0301, // strb r0, [r1, #0x301] (HALTCNT)
            0xE1D2_30B0, // ldrh r3, [r2] (タイマー 0)
            0xEAFF_FFFE,
        ]);
        gba.cpu.regs[1] = 0x0400_0000;
        gba.cpu.regs[2] = 0x0400_0100;
        gba.bus.write16(0x0400_0200, 0x0008);
        gba.bus.if_ = 0x0008;
        gba.bus.write32(0x0400_0100, 0x0080_0000);
        let mut other = setup(&[0xE5C1_0301, 0xE1D2_30B0, 0xEAFF_FFFE]);
        other.cpu.regs = gba.cpu.regs;
        other.bus.write16(0x0400_0200, 0x0008);
        other.bus.if_ = 0x0008;
        other.bus.write32(0x0400_0100, 0x0080_0000);
        while !step_gba(&mut gba) {}
        run_frame(&mut other);
        for gba in [&gba, &other] {
            assert!((1..32).contains(&gba.cpu.regs[3]), "{} サイクル止まった", gba.cpu.regs[3]);
            assert_eq!(gba.cpu.regs[15], IWRAM + 8);
        }
    }

    #[test]
    fn halt_waits_for_enabled_irq() {
        // IE にない VBlank では起きず、VCOUNT 200 で起きる
        let mut gba = setup(&[0xE5C1_0301, 0xE1D1_30B6, 0xEAFF_FFFE]); // strb; ldrh r3, [r1, #6]
        gba.cpu.regs[1] = 0x0400_0000;
        gba.bus.write16(0x0400_0004, 200 << 8 | 0x28);
        gba.bus.write16(0x0400_0200, 0x0004);
        run_frame(&mut gba);
        assert!(gba.cpu.halted);
        assert_eq!(gba.bus.if_, 1);
        run_frame(&mut gba);
        assert_eq!(gba.cpu.regs[3], 200);
    }

    #[test]
    fn skipping_rendering_keeps_affine_lines_in_step() {
        // 1 フレーム目の描画を省いても、2 フレーム目の行ごとの回転拡縮は同じ位置から始まる
        struct Sink(bool, Vec<u16>);
        impl crate::ppu::ScanlineSink for Sink {
            fn on_scanline(&mut self, _y: usize, line: &[u16; crate::ppu::WIDTH]) {
                assert!(!self.0);
                self.1.extend(line);
            }
            fn skips_rendering(&self) -> bool {
                self.0
            }
        }
        let run = |skip| {
            let mut gba = setup(&[0xEAFF_FFFE]);
            gba.bus.write16(0x0400_0000, 0x0403); // モード 3、BG2
            gba.bus.write16(0x0400_0022, 0x0080); // PB: 1 行ごとに右へ 0.5 画素
            for i in 0..0x9600 {
                gba.bus.write16(0x0600_0000 + i * 2, (i * 7) as u16);
            }
            let mut sink = Sink(skip, vec![]);
            gba.run_frame_with_sink(&mut sink);
            sink = Sink(false, vec![]);
            gba.run_frame_with_sink(&mut sink);
            sink.1
        };
        assert_eq!(run(true).len(), 240 * 160);
        assert!(run(true) == run(false));
    }

    #[test]
    fn irq_runs_during_long_bios_function_and_dma() {
        // 1 フレームを超える CpuSet の間も VBlank のハンドラは走り、呼び出し元は終わるまで進まない
        let count_until_done = |code: &[u32]| {
            let mut gba = setup(code);
            let handler = [
                0xE280_1C02, // add r1, r0, #0x200
                0xE3A0_2001, // mov r2, #1
                0xE1C1_20B2, // strh r2, [r1, #2]
                0xE286_6001, // add r6, #1
                0xE12F_FF1E, // bx lr
            ];
            for (i, op) in handler.into_iter().enumerate() {
                gba.bus.write32(IWRAM + 0x100 + i as u32 * 4, op);
            }
            gba.bus.write32(0x0300_7FFC, IWRAM + 0x100);
            gba.bus.write16(0x0400_0004, 0x0008);
            gba.bus.write16(0x0400_0200, 1);
            gba.bus.write16(0x0400_0208, 1);
            gba.cpu.regs[0] = 0x0200_0000;
            gba.cpu.regs[1] = 0x0200_0000;
            gba.cpu.regs[2] = 0x0400_8000; // 32bit を 0x8000 個
            gba.cpu.regs[3] = 0x0400_00D4;
            gba.cpu.regs[4] = 0x8400_8000; // 同じ量の DMA3
            let mut frames = 0;
            while gba.cpu.regs[5] == 0 {
                run_frame(&mut gba);
                frames += 1;
                assert!(frames < 10);
            }
            (frames, gba.cpu.regs[6])
        };
        // 最初の `run_frame` は VBlank までの 160 行 (197,120 サイクル) で終わる。
        // (7 + 6 + 6) * 0x8000 = 622,592 サイクル = VBlank 2 回の後
        assert_eq!(count_until_done(&[0xEF0B_0000, 0xE3A0_5001, 0xEAFF_FFFE]), (3, 2));
        // 6 * 2 * 0x8000 = 393,216 サイクル = VBlank 1 回の後。その間 CPU は止まる
        let dma = [0xE583_0000, 0xE583_1004, 0xE583_4008, 0xE3A0_5001, 0xEAFF_FFFE];
        let (frames, _) = count_until_done(&dma);
        assert_eq!(frames, 2);
    }

    fn run_frame(gba: &mut Gba) {
        #[cfg(not(feature = "scanline-only"))]
        gba.run_frame();
        #[cfg(feature = "scanline-only")]
        gba.run_frame_with_sink(&mut NullSink);
    }
}
