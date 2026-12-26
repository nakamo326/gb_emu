use crate::cpu::Cpu;
use crate::input::InputSource;
use crate::mmu::Mmu;
use crate::platform::{AudioSink, CartridgeBus, Display};

pub const CPU_CLOCK_HZ: u32 = 4_194_304;
pub const M_CYCLE_CLOCK: u32 = 4;

/// 1 M-cycle 進めた結果のイベント通知。
#[derive(Default, Clone, Copy)]
pub struct StepResult {
    /// このサイクルでフレームが完成し、display へ draw 済み
    pub frame_ready: bool,
    /// 終了要求（入力の quit が立った）
    pub quit: bool,
    /// CGB ダブルスピードモードで動作中（メインループのタイミング調整に使用）
    pub double_speed: bool,
}

/// CPU・MMU と各プラットフォーム実装（表示・音声・入力・カート）を束ねる。
///
/// タイミング駆動（M-cycle 周期のスリープ等）は行わず、[`GameBoy::step`] を
/// 各プラットフォームの main ループが必要なペースで呼ぶ。
pub struct GameBoy<C: CartridgeBus, D: Display, A: AudioSink, I: InputSource> {
    cpu: Cpu,
    mmu: Mmu<C>,
    display: D,
    audio: A,
    input: I,
    /// CGB ダブルスピード時に PPU/APU を 1 step おきに進めるための位相フラグ。
    av_phase: bool,
}

impl<C: CartridgeBus, D: Display, A: AudioSink, I: InputSource> GameBoy<C, D, A, I> {
    pub fn new(mut mmu: Mmu<C>, display: D, audio: A, input: I) -> Self {
        let mut cpu = Cpu::new();
        // BootROM の有無にかかわらず ROM ヘッダで CGB モードを決定する。
        // DMG BootROM は CGB レジスタを初期化しないため、BootROM あり CGB ROM でも
        // cgb_mode だけは先に確定させる必要がある。
        let cgb_flag = mmu.cart.read(0x0143);
        let cgb_mode = cgb_flag == 0x80 || cgb_flag == 0xC0;
        mmu.set_cgb_mode(cgb_mode);
        if !mmu.bootrom.is_active() {
            // BootROM なし: ソフトウェアで起動直後のハードウェア状態を再現する
            if cgb_mode {
                cpu.apply_cgb_init();
                mmu.apply_cgb_init();
            } else {
                cpu.apply_dmg_init();
                mmu.apply_dmg_init();
            }
        }
        Self { cpu, mmu, display, audio, input, av_phase: false }
    }

    /// MMU への不変参照（test-harness の出力監視等に使用）。
    pub fn mmu(&self) -> &Mmu<C> {
        &self.mmu
    }

    /// display への可変参照（プラットフォーム側の統計表示・計測に使用）。
    pub fn display_mut(&mut self) -> &mut D {
        &mut self.display
    }

    /// デバッグ用: CPU の (PC, HALT 中か, IME)。
    pub fn debug_cpu(&self) -> (u16, bool, bool) {
        self.cpu.debug_state()
    }

    /// デバッグ用: CPU の (A, HL, SP)。
    pub fn debug_regs(&self) -> (u8, u16, u16) {
        self.cpu.debug_regs()
    }

    /// `cpu_cycles` CPU M-cycle 分だけ Timer と PPU を一括進行し、経過した AV サイクル数と
    /// フレーム完成・終了フラグを返す。
    /// `cpu_cycles` は次の Timer IRQ および次の PPU モード遷移を超えない値であること。
    #[inline(always)]
    fn advance_timer_ppu(
        &mut self,
        cpu_cycles: u32,
        ds: bool,
        pending_apu: &mut u32,
    ) -> (bool, bool) {
        if self.mmu.timer.advance(cpu_cycles) {
            self.mmu.if_ |= 0x04;
        }

        let av_cycles = if ds {
            let av = if self.av_phase {
                (cpu_cycles + 1) >> 1
            } else {
                cpu_cycles >> 1
            };
            self.av_phase ^= (cpu_cycles & 1) != 0;
            av
        } else {
            self.av_phase ^= (cpu_cycles & 1) != 0;
            cpu_cycles
        };

        if av_cycles == 0 {
            return (false, false);
        }

        *pending_apu += av_cycles;

        self.mmu.ppu.hblank_trigger = false;
        let mut frame_ready = false;
        let mut quit = false;
        if self.mmu.ppu.advance(av_cycles) {
            if *pending_apu > 0 {
                self.mmu.apu.advance(*pending_apu, &mut self.audio);
                *pending_apu = 0;
            }
            self.display.draw(self.mmu.ppu.pixel_buffer());
            let btn = self.input.poll();
            if btn.quit {
                quit = true;
            }
            self.mmu.update_joypad(&btn);
            frame_ready = true;
        }
        if self.mmu.ppu.vblank_irq {
            self.mmu.ppu.vblank_irq = false;
            self.mmu.if_ |= 0x01;
        }
        if self.mmu.ppu.stat_irq {
            self.mmu.ppu.stat_irq = false;
            self.mmu.if_ |= 0x02;
        }
        if self.mmu.ppu.hblank_trigger {
            self.mmu.step_hblank_dma();
        }
        if *pending_apu >= 64 {
            self.mmu.apu.advance(*pending_apu, &mut self.audio);
            *pending_apu = 0;
        }
        (frame_ready, quit)
    }

    /// 次の Timer / PPU イベントまでの CPU M-cycle 数を返す。
    #[inline(always)]
    fn cycles_to_next_event(&self, ds: bool) -> u32 {
        let to_timer = self.mmu.timer.cycles_to_irq();
        let ppu_av = self.mmu.ppu.cycles_to_next_event();
        let to_ppu = if ppu_av == u32::MAX {
            u32::MAX
        } else if ds {
            if self.av_phase {
                ppu_av * 2 - 1
            } else {
                ppu_av * 2
            }
        } else {
            ppu_av
        };
        to_timer.min(to_ppu)
    }

    /// 1 フレーム完成するまで進める高速実行ループ。
    /// - HALT 中は次の PPU/Timer イベントまで丸ごと一括スキップ
    /// - 通常実行中は次の Timer/PPU イベントまでを予算として `Cpu::run_fast()` で
    ///   非 I/O 命令を一括直接実行し、Timer/PPU をまとめて進行
    /// - I/O アクセスやイベント境界・特殊命令時のみ APU を即時同期して 1 M-cycle 厳密実行へ
    ///   フォールバックすることで、`step()` と 100% サイクル一致する精度を保つ。
    pub fn run_frame(&mut self) -> StepResult {
        let mut pending_apu: u32 = 0;

        loop {
            let ds = self.mmu.double_speed();
            let pending = self.mmu.ie & self.mmu.if_ & 0x1F;

            // 1. HALT 中かつ割り込み未発生: 次の PPU/Timer イベントまで丸ごとスキップ
            if self.cpu.is_halted() && self.cpu.is_done() && pending == 0 {
                let skip = self.cycles_to_next_event(ds).min(256).max(1);
                let (frame_ready, quit) = self.advance_timer_ppu(skip, ds, &mut pending_apu);
                if frame_ready || quit {
                    return StepResult {
                        frame_ready,
                        quit,
                        double_speed: self.mmu.double_speed(),
                    };
                }
                continue;
            }

            // 2. 命令単位の高速一括実行: 次の Timer/PPU イベントまで I/O 外の命令を一気に進める
            if self.cpu.can_run_fast(pending) {
                let budget = self.cycles_to_next_event(ds).min(256);
                if budget > 0 {
                    let spent = self.cpu.run_fast(&mut self.mmu, budget);
                    if spent > 0 {
                        let (frame_ready, quit) =
                            self.advance_timer_ppu(spent, ds, &mut pending_apu);
                        if frame_ready || quit {
                            return StepResult {
                                frame_ready,
                                quit,
                                double_speed: self.mmu.double_speed(),
                            };
                        }
                        continue;
                    }
                }
            }

            // 3. 1 M-cycle 厳密フォールバック (I/O アクセス・境界またぎ・割り込み・特殊命令)
            // I/O アクセス前に APU も完全同期する（NR52 読出やレジスタ書込の厳密性保証）
            if pending_apu > 0 {
                self.mmu.apu.advance(pending_apu, &mut self.audio);
                pending_apu = 0;
            }

            self.cpu.emulate_cycle(&mut self.mmu);

            if self.mmu.timer.emulate_cycle() {
                self.mmu.if_ |= 0x04;
            }

            self.av_phase = !self.av_phase;
            if self.mmu.double_speed() && self.av_phase {
                continue;
            }

            pending_apu += 1;

            self.mmu.ppu.hblank_trigger = false;
            if self.mmu.ppu.emulate_cycle() {
                self.mmu.apu.advance(pending_apu, &mut self.audio);
                self.display.draw(self.mmu.ppu.pixel_buffer());
                let btn = self.input.poll();
                let quit = btn.quit;
                self.mmu.update_joypad(&btn);
                if self.mmu.ppu.vblank_irq {
                    self.mmu.ppu.vblank_irq = false;
                    self.mmu.if_ |= 0x01;
                }
                if self.mmu.ppu.stat_irq {
                    self.mmu.ppu.stat_irq = false;
                    self.mmu.if_ |= 0x02;
                }
                if self.mmu.ppu.hblank_trigger {
                    self.mmu.step_hblank_dma();
                }
                return StepResult {
                    frame_ready: true,
                    quit,
                    double_speed: self.mmu.double_speed(),
                };
            }
            if self.mmu.ppu.vblank_irq {
                self.mmu.ppu.vblank_irq = false;
                self.mmu.if_ |= 0x01;
            }
            if self.mmu.ppu.stat_irq {
                self.mmu.ppu.stat_irq = false;
                self.mmu.if_ |= 0x02;
            }
            if self.mmu.ppu.hblank_trigger {
                self.mmu.step_hblank_dma();
            }
        }
    }

    /// 1 M-cycle 進める。フレーム完成時に display へ draw し、入力をポーリングする。
    #[inline(always)]
    pub fn step(&mut self) -> StepResult {
        let mut result = StepResult::default();

        self.cpu.emulate_cycle(&mut self.mmu);

        // タイマー割り込み (タイマーは CPU クロック同期なので毎 step 進める。
        // ダブルスピード時は実時間比 2 倍になり実機と一致する)
        if self.mmu.timer.emulate_cycle() {
            self.mmu.if_ |= 0x04;
        }

        // PPU/APU のクロックは実機ではダブルスピード切替の影響を受けない。
        // ダブルスピード時の 1 step は実時間で半 M-cycle 相当なので、1 step おきに進める。
        self.av_phase = !self.av_phase;
        if self.mmu.double_speed() && self.av_phase {
            result.double_speed = true;
            return result;
        }

        // APU サンプル生成
        if let Some((l, r)) = self.mmu.apu.emulate_cycle() {
            self.audio.push(l, r);
        }

        self.mmu.ppu.hblank_trigger = false;

        // PPU: フレーム完成で描画 & 入力ポーリング
        if self.mmu.ppu.emulate_cycle() {
            self.display.draw(self.mmu.ppu.pixel_buffer());
            let btn = self.input.poll();
            if btn.quit {
                result.quit = true;
            }
            self.mmu.update_joypad(&btn);
            result.frame_ready = true;
        }
        if self.mmu.ppu.vblank_irq {
            self.mmu.ppu.vblank_irq = false;
            self.mmu.if_ |= 0x01;
        }
        if self.mmu.ppu.stat_irq {
            self.mmu.ppu.stat_irq = false;
            self.mmu.if_ |= 0x02;
        }

        // HBlank DMA の 16 バイトブロック転送（PPU が HBlank に入ったタイミング）
        if self.mmu.ppu.hblank_trigger {
            self.mmu.step_hblank_dma();
        }

        result.double_speed = self.mmu.double_speed();
        result
    }
}
