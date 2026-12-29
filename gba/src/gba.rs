//! CPU・バス・周辺を束ねるトップレベル。
//!
//! GB 側と違いプラットフォームトレイトは持たず、ホストが
//! `run_frame()` → `framebuffer()` 描画 → `set_keys()` を毎フレーム回す。
//! タイミングは PPU のサイクルカウントが基準（1 フレーム = 280896 サイクル）。

use alloc::vec::Vec;

use crate::bus::Bus;
use crate::cpu::Cpu;
use crate::cpu::swi::BIOS_IRQ_FLAGS;

pub const CYCLES_PER_FRAME: u32 = 280_896;
/// 16.777216 MHz
pub const CLOCK_HZ: u32 = 1 << 24;

pub struct Gba {
    pub cpu: Cpu,
    pub bus: Bus,
}

impl Gba {
    /// bios が None の場合は HLE BIOS で動作する（PC は ROM エントリから開始）。
    pub fn new(rom: Vec<u8>, bios: Option<Vec<u8>>) -> Self {
        let hle = bios.is_none();
        let mut cpu = Cpu::new();
        let bus = Bus::new(rom, bios);
        if hle {
            cpu.hle_bios = true;
            cpu.apply_post_bios_state();
        }
        Self { cpu, bus }
    }

    /// 1 命令（halt 中は数サイクル）進める。フレーム完成で true を返す。
    pub fn step(&mut self) -> bool {
        let pending = self.bus.ie & self.bus.if_ != 0;
        if pending {
            self.cpu.halted = false;
            if self.bus.ime {
                self.cpu.irq(&mut self.bus);
            }
        }
        // HLE IntrWait: ユーザーハンドラが BIOS フラグを立てたら待機解除
        if let Some(mask) = self.cpu.intr_wait_mask {
            let flags = self.bus.read16(BIOS_IRQ_FLAGS);
            if flags & mask != 0 {
                self.bus.write16(BIOS_IRQ_FLAGS, flags & !mask);
                self.cpu.intr_wait_mask = None;
                self.cpu.halted = false;
            }
        }
        if self.bus.halt_request {
            self.bus.halt_request = false;
            self.cpu.halted = true;
        }

        let cycles = if self.cpu.halted {
            16 // halt 中は割り込みチェック粒度だけ時間を進める
        } else {
            self.cpu.step(&mut self.bus)
        };

        self.bus.dma_service();
        self.bus.if_ |= self.bus.timers.step(cycles);
        let ev = self.bus.ppu.step(cycles);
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

    /// イベント駆動バッチ実行で 1 フレーム分を進める。
    ///
    /// PPU の次イベント（HBlank 開始 / ライン終端）およびタイマーの次オーバーフロー境界まで
    /// CPU を一括実行し、境界や状態変化時（DMA/Timer/IRQ/HALT）のみ周辺を更新する。
    /// 挙動は [`Gba::step`] の 1 命令刻み実行と完全一致する。
    pub fn run_frame(&mut self) {
        loop {
            // 1. 割り込み・IntrWait・HALT 要求・保留 DMA のチェック
            let pending_irq = self.bus.ie & self.bus.if_ != 0;
            if pending_irq {
                self.cpu.halted = false;
                if self.bus.ime {
                    self.cpu.irq(&mut self.bus);
                }
            }
            if let Some(mask) = self.cpu.intr_wait_mask {
                let flags = self.bus.read16(BIOS_IRQ_FLAGS);
                if flags & mask != 0 {
                    self.bus.write16(BIOS_IRQ_FLAGS, flags & !mask);
                    self.cpu.intr_wait_mask = None;
                    self.cpu.halted = false;
                }
            }
            if self.bus.halt_request {
                self.bus.halt_request = false;
                self.cpu.halted = true;
            }

            // 2. HALT 中: 16 サイクル刻みのイベント前区間を O(1) 一括ワープ
            if self.cpu.halted {
                if self.bus.dma.pending_mask != 0 {
                    self.bus.dma_service();
                }
                let dist = self
                    .bus
                    .ppu
                    .cycles_to_next_event()
                    .min(self.bus.timers.cycles_to_next_overflow());
                if dist > 16 {
                    // step() の 16 サイクル刻みと同じ余りになるよう 16 の倍数で境界直前までワープ
                    let warp = ((dist - 1) >> 4) << 4;
                    self.bus.if_ |= self.bus.timers.step(warp);
                    self.bus.ppu.advance_no_event(warp);
                }
                // 境界を踏む 1 ステップ（16 サイクル）
                self.bus.if_ |= self.bus.timers.step(16);
                let ev = self.bus.ppu.step(16);
                self.bus.if_ |= ev.irq;
                if ev.vblank_dma {
                    self.bus.dma_trigger(1);
                }
                if ev.hblank_dma {
                    self.bus.dma_trigger(2);
                }
                self.bus.dma_service();
                if ev.frame_done {
                    return;
                }
                continue;
            }

            // 3. 特殊状態（IntrWait ハンドラ実行中 / I フラグでマスク中の保留 IRQ / 保留 DMA）は
            //    1 命令単位の厳密ステップにフォールバック
            if self.cpu.intr_wait_mask.is_some()
                || (pending_irq && self.bus.ime)
                || self.bus.dma.pending_mask != 0
            {
                let cycles = self.cpu.step(&mut self.bus);
                self.bus.dma_service();
                self.bus.if_ |= self.bus.timers.step(cycles);
                let ev = self.bus.ppu.step(cycles);
                self.bus.if_ |= ev.irq;
                if ev.vblank_dma {
                    self.bus.dma_trigger(1);
                }
                if ev.hblank_dma {
                    self.bus.dma_trigger(2);
                }
                self.bus.dma_service();
                if ev.frame_done {
                    return;
                }
                continue;
            }

            // 4. 通常ホットパス: 次イベント境界まで CPU をタイトに連続実行
            let budget = self
                .bus
                .ppu
                .cycles_to_next_event()
                .min(self.bus.timers.cycles_to_next_overflow());
            self.bus.batch_break = false;
            self.bus.pending_cycles = 0;

            let mut elapsed = 0u32;
            while elapsed < budget {
                let c = self.cpu.step(&mut self.bus);
                elapsed += c;
                self.bus.pending_cycles += c;
                if self.bus.batch_break || self.cpu.halted {
                    break;
                }
            }

            // バッチ終了後に DMA / Timer / PPU を一括同期
            self.bus.dma_service();
            self.bus.flush_timers();
            let ev = self.bus.ppu.step(elapsed);
            self.bus.if_ |= ev.irq;
            if ev.vblank_dma {
                self.bus.dma_trigger(1);
            }
            if ev.hblank_dma {
                self.bus.dma_trigger(2);
            }
            self.bus.dma_service();
            if ev.frame_done {
                return;
            }
        }
    }

    /// 240x160 の RGB555 フレームバッファ。
    pub fn framebuffer(&self) -> &[u16] {
        &self.bus.ppu.framebuffer
    }

    /// 押下中キーのビットマスク (bit0:A 1:B 2:Select 3:Start 4:→ 5:← 6:↑ 7:↓ 8:R 9:L)
    pub fn set_keys(&mut self, keys: u16) {
        self.bus.set_keys(keys);
    }
}
