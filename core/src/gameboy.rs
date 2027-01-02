use crate::compat_colors::CompatColors;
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
///
/// 毎命令触れる `cpu` と `mmu` の先頭部が即値オフセットで届くよう、この順に固定する（[`Mmu`] と同じ理由）。
#[repr(C)]
pub struct GameBoy<C: CartridgeBus, D: Display, A: AudioSink, I: InputSource> {
    cpu: Cpu,
    mmu: Mmu<C>,
    input: I,
    audio: A,
    display: D,
}

impl<C: CartridgeBus, D: Display, A: AudioSink, I: InputSource> GameBoy<C, D, A, I> {
    pub fn new(mmu: Mmu<C>, display: D, audio: A, input: I) -> Self {
        let mut gb = Self {
            cpu: Cpu::new(),
            mmu,
            display,
            audio,
            input,
        };
        gb.init_hardware();
        gb
    }

    /// スタック上に約 97KB の一時コピーを作らず、`slot` 内に直接 `GameBoy` を初期化する。
    /// Teensy 4.1 の DTCM スタック節約や RP2350B の SRAM 節約に有効。
    pub fn init_in_place<'a>(
        slot: &'a mut core::mem::MaybeUninit<Self>,
        bootrom: crate::bootrom::Bootrom,
        cart: C,
        display: D,
        audio: A,
        input: I,
    ) -> &'a mut Self {
        let ptr = slot.as_mut_ptr();
        unsafe {
            core::ptr::addr_of_mut!((*ptr).cpu).write(Cpu::new());
            Mmu::init_in_place(core::ptr::addr_of_mut!((*ptr).mmu), bootrom, cart);
            core::ptr::addr_of_mut!((*ptr).display).write(display);
            core::ptr::addr_of_mut!((*ptr).audio).write(audio);
            core::ptr::addr_of_mut!((*ptr).input).write(input);
            let gb = slot.assume_init_mut();
            gb.init_hardware();
            gb
        }
    }

    fn init_hardware(&mut self) {
        // BootROM の有無にかかわらず ROM ヘッダで CGB モードを決定する。
        // DMG BootROM は CGB レジスタを初期化しないため、BootROM あり CGB ROM でも
        // cgb_mode だけは先に確定させる必要がある。
        let cgb_flag = self.mmu.cart.read(0x0143);
        let cgb_mode = cgb_flag == 0x80 || cgb_flag == 0xC0;
        self.mmu.set_cgb_mode(cgb_mode);
        if !self.mmu.bootrom.is_active() {
            // BootROM なし: ソフトウェアで起動直後のハードウェア状態を再現する
            if cgb_mode {
                self.cpu.apply_cgb_init();
                self.mmu.apply_cgb_init();
            } else {
                self.cpu.apply_dmg_init();
                self.mmu.apply_dmg_init();
            }
        }
    }

    /// GB 専用カセットの画面に、GBC と同じ規則で選んだ色を付ける。起動直後に 1 度呼ぶ。
    /// 変わるのは画面の色だけで、ゲームは GB で動くまま。GBC 対応のカセットでは何もしない。
    pub fn colorize_gb_cart(&mut self) {
        if !self.mmu.cgb_mode {
            let colors = CompatColors::for_cart(&self.mmu.cart);
            self.mmu.cancel_cart_prefetch();
            self.mmu.ppu.set_compat_colors(&colors);
        }
    }

    #[cfg(all(test, not(feature = "rgb565-output")))]
    pub(crate) fn mmu_mut(&mut self) -> &mut Mmu<C> {
        &mut self.mmu
    }

    /// MMU への不変参照（test-harness の出力監視等に使用）。
    pub fn mmu(&self) -> &Mmu<C> {
        &self.mmu
    }

    /// カートリッジと display への可変参照（フレームの合間に、電池で保つ内容を保存するために使う）。
    pub fn cart_and_display_mut(&mut self) -> (&mut C, &mut D) {
        (&mut self.mmu.cart, &mut self.display)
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

    #[cfg(test)]
    pub(crate) fn audio_mut(&mut self) -> &mut A {
        &mut self.audio
    }

    #[cfg(test)]
    pub(crate) fn cpu_snapshot(&self) -> [u16; 6] {
        self.cpu.snapshot()
    }

    /// `cpu_cycles` CPU M-cycle 分だけ Timer・Serial・OAM DMA・PPU を一括進行し、経過した AV サイクル数と
    /// フレーム完成・終了フラグを返す。
    /// `cpu_cycles` は [`Self::cycles_to_next_event`] を超えない値であること。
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
        if self.mmu.serial.advance(cpu_cycles) {
            self.mmu.if_ |= 0x08;
        }

        let (av_cycles, div_mask) = if ds {
            let av = if self.mmu.ppu.half_elapsed {
                (cpu_cycles + 1) >> 1
            } else {
                cpu_cycles >> 1
            };
            self.mmu.ppu.half_elapsed ^= (cpu_cycles & 1) != 0;
            (av, 0xFFFu32)
        } else {
            (cpu_cycles, 0x7FFu32)
        };

        self.mmu.advance_oam_dma(cpu_cycles);

        // cpu_cycles <= 2048 なので、DIV-APU 周期 (2048 / 倍速 4096) 境界の通過は余り比較 1 回で判定できる
        let div_rem = self.mmu.timer.counter() & div_mask;
        if div_rem < cpu_cycles {
            self.advance_apu_across_div_edges(div_rem, cpu_cycles, av_cycles, ds, pending_apu);
        } else {
            *pending_apu += av_cycles;
        }

        if av_cycles == 0 {
            return (false, false);
        }

        self.mmu.cart.advance_clock(av_cycles);

        let mut frame_ready = false;
        let mut quit = false;
        if av_cycles < self.mmu.ppu.cycles_to_next_event() {
            self.mmu.ppu.advance(av_cycles);
        } else {
            self.mmu.ppu.hblank_trigger = false;
            if self.mmu.ppu.advance(av_cycles) {
                quit = self.finish_vsync(pending_apu);
                frame_ready = true;
            }
            self.mmu.if_ |= self.mmu.ppu.take_irqs(self.cpu.is_halted());
            if self.mmu.ppu.hblank_trigger {
                self.mmu.run_hblank_dma();
            }
        }
        if *pending_apu >= 1024 {
            // AudioSink::push が WFI スリープに入りうるため、実カートの先行 /RD=L を解除する。
            self.mmu.cancel_cart_prefetch();
            self.mmu.apu.advance(*pending_apu, &mut self.audio);
            *pending_apu = 0;
        }
        (frame_ready, quit)
    }

    /// `cpu_cycles` の途中で DIV-APU の立ち下がりエッジをまたいだとき、エッジの正確なサイクル位置で
    /// APU を同期してから `clock_frame_sequencer` を呼び、残りの `av_cycles` を `pending_apu` に積む。
    #[cold]
    #[inline(never)]
    fn advance_apu_across_div_edges(
        &mut self,
        div_rem: u32,
        cpu_cycles: u32,
        av_cycles: u32,
        ds: bool,
        pending_apu: &mut u32,
    ) {
        let period = 2048u32 << (ds as u32);
        let old_av_phase = ds && (self.mmu.ppu.half_elapsed ^ ((cpu_cycles & 1) != 0));
        // 最後のエッジは cpu_cycles - div_rem サイクル目。cpu_cycles <= period なのでエッジは高々 1 回。
        let mut next_edge = cpu_cycles - div_rem;
        while next_edge > period {
            next_edge -= period;
        }
        let mut done_av = 0u32;
        while next_edge <= cpu_cycles {
            let pre_cpu = next_edge - 1;
            let pre_av = if ds {
                if old_av_phase { (pre_cpu + 1) >> 1 } else { pre_cpu >> 1 }
            } else {
                pre_cpu
            };
            *pending_apu += pre_av - done_av;
            done_av = pre_av;
            if *pending_apu > 0 {
                self.mmu.cancel_cart_prefetch();
                self.mmu.apu.advance(*pending_apu, &mut self.audio);
                *pending_apu = 0;
            }
            self.mmu.apu.clock_frame_sequencer();
            next_edge += period;
        }
        *pending_apu += av_cycles - done_av;
    }

    /// VSync (フレーム完成・60Hz) 時の APU フラッシュ・画面描画・入力ポーリング。
    /// `run_frame` 内でのコード重複を避けるため `#[cold] #[inline(never)]` に分離する。
    #[cold]
    #[inline(never)]
    fn finish_vsync(&mut self, pending_apu: &mut u32) -> bool {
        self.mmu.cancel_cart_prefetch();
        if *pending_apu > 0 {
            self.mmu.apu.advance(*pending_apu, &mut self.audio);
            *pending_apu = 0;
        }
        self.display.draw(self.mmu.ppu.pixel_buffer());
        let btn = self.input.poll();
        let quit = btn.quit;
        self.mmu.update_joypad(&btn);
        quit
    }

    /// 厳密 1 命令フォールバック (I/O アクセス・境界またぎ・特殊命令・稀な割り込み境界)。
    /// `Cpu::emulate_cycle` の命令ディスパッチ全体が `run_frame` のホットループにインライン展開され
    /// ITCM / I-cache を圧迫するのを防ぐため `#[cold] #[inline(never)]` に分離する。
    #[cold]
    #[inline(never)]
    fn step_strict_instruction(&mut self, pending_apu: &mut u32) -> Option<StepResult> {
        // APU レジスタ域 (0xFF10..=0xFF3F) に触りうる命令のときだけ毎サイクル APU を同期する。
        let sync_apu = self.cpu.strict_step_needs_apu_sync(&self.mmu);
        loop {
            if sync_apu && *pending_apu > 0 {
                self.mmu.apu.advance(*pending_apu, &mut self.audio);
                *pending_apu = 0;
            }

            self.cpu.emulate_cycle(&mut self.mmu);

            if self.mmu.timer.emulate_cycle() {
                self.mmu.if_ |= 0x04;
            }
            let ds = self.mmu.double_speed();
            if self.mmu.timer.counter() & ((2048u32 << ds as u32) - 1) == 0 {
                if *pending_apu > 0 {
                    self.mmu.apu.advance(*pending_apu, &mut self.audio);
                    *pending_apu = 0;
                }
                self.mmu.apu.clock_frame_sequencer();
            }
            if self.mmu.serial.advance(1) {
                self.mmu.if_ |= 0x08;
            }

            self.mmu.ppu.half_elapsed = ds && !self.mmu.ppu.half_elapsed;
            self.mmu.advance_oam_dma(1);
            if !self.mmu.ppu.half_elapsed {
                *pending_apu += 1;
                self.mmu.cart.advance_clock(1);

                self.mmu.ppu.hblank_trigger = false;
                if self.mmu.ppu.emulate_cycle() {
                    let quit = self.finish_vsync(pending_apu);
                    self.mmu.if_ |= self.mmu.ppu.take_irqs(self.cpu.is_halted());
                    if self.mmu.ppu.hblank_trigger {
                        self.mmu.run_hblank_dma();
                    }
                    return Some(StepResult {
                        frame_ready: true,
                        quit,
                        double_speed: self.mmu.double_speed(),
                    });
                }
                self.mmu.if_ |= self.mmu.ppu.take_irqs(self.cpu.is_halted());
                if self.mmu.ppu.hblank_trigger {
                    self.mmu.run_hblank_dma();
                }
                if *pending_apu >= 1024 {
                    self.mmu.apu.advance(*pending_apu, &mut self.audio);
                    *pending_apu = 0;
                }
            }

            if self.cpu.is_done() {
                return None;
            }
        }
    }

    /// HDMA による停止を、終わるか次のイベントに達するまで進める。
    #[cold]
    #[inline(never)]
    fn skip_hdma_stall(&mut self, pending_apu: &mut u32) -> Option<StepResult> {
        self.mmu.cancel_cart_prefetch();
        let ds = self.mmu.double_speed();
        let skip = self.cycles_to_next_event(ds).min(self.mmu.hdma_stall);
        self.mmu.hdma_stall -= skip;
        let (frame_ready, quit) = self.advance_timer_ppu(skip, ds, pending_apu);
        (frame_ready || quit).then_some(StepResult { frame_ready, quit, double_speed: ds })
    }

    /// 次の Timer / Serial / OAM DMA / PPU イベントまでの CPU M-cycle 数を返す。
    #[inline(always)]
    fn cycles_to_next_event(&self, ds: bool) -> u32 {
        let to_cpu_clocked = self
            .mmu
            .timer
            .cycles_to_next_event()
            .min(self.mmu.serial.cycles_to_next_event())
            .min(self.mmu.oam_dma.cycles_to_next_event());
        let ppu_av = self.mmu.ppu.cycles_to_next_event();
        let to_ppu = if ds {
            if self.mmu.ppu.half_elapsed {
                ppu_av * 2 - 1
            } else {
                ppu_av * 2
            }
        } else {
            ppu_av
        };
        to_cpu_clocked.min(to_ppu)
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

            // 0. HDMA が CPU を止めている間は、周辺回路だけを進める
            if self.hdma_stops_cpu() {
                if let Some(res) = self.skip_hdma_stall(&mut pending_apu) {
                    return res;
                }
                continue;
            }

            let pending = self.mmu.ie & self.mmu.if_ & 0x1F;

            // 1. HALT 中かつ割り込み未発生: 次の PPU/Timer イベントまで丸ごとスキップ
            if self.cpu.is_halted() && self.cpu.is_done() && pending == 0 && self.cpu.halt_remaining() > 0 {
                self.mmu.cancel_cart_prefetch();
                let skip = self.cycles_to_next_event(ds).min(2048).min(self.cpu.halt_remaining()).max(1);
                self.cpu.advance_halt(skip);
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

            // 2. 割り込みディスパッチ (5 M-cycle) の一括高速実行
            if self.cpu.can_dispatch_interrupt_fast(pending) && self.cycles_to_next_event(ds) >= 5 {
                if self.cpu.dispatch_interrupt_fast(&mut self.mmu) {
                    let (frame_ready, quit) = self.advance_timer_ppu(5, ds, &mut pending_apu);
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

            // 3. 命令単位の高速一括実行: 次の Timer/PPU イベントまで I/O 外の命令を一気に進める
            if self.cpu.can_run_fast(pending) {
                let budget = self.cycles_to_next_event(ds).min(1024);
                // CPU から見える LY はイベントの 1 M-cycle 前に変わるので、そこを次の回に分ける。
                // 残り 1 M-cycle の回では、VRAM・OAM・STAT に触る命令はイベントをまたぐため厳密実行になる
                let budget = if ds || budget == 1 { budget } else { budget - 1 };
                if budget > 0 {
                    let allow_overshoot = !self.mmu.ppu.next_event_is_exact()
                        && !self.mmu.has_pending_hblank_dma()
                        // またいだ命令が転送元を書き換えると、コピーする内容が変わる
                        && !self.mmu.oam_dma.is_starting()
                        && self.mmu.timer.tma != 0xFF;
                    let spent = self.cpu.run_fast(&mut self.mmu, budget, allow_overshoot);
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
                        let new_pending = self.mmu.ie & self.mmu.if_ & 0x1F;
                        if spent >= budget
                            || self.mmu.hdma_stall > 0
                            || (self.cpu.ime && new_pending != 0)
                        {
                            continue;
                        }
                    }
                }
            }

            // 4. 厳密 1 命令フォールバック
            if let Some(res) = self.step_strict_instruction(&mut pending_apu) {
                return res;
            }
        }
    }

    /// HDMA のために、CPU が命令の境界で止まるか。
    #[inline(always)]
    fn hdma_stops_cpu(&self) -> bool {
        self.mmu.hdma_stall > 0 && self.cpu.is_done()
    }

    /// 1 M-cycle 進める。フレーム完成時に display へ draw し、入力をポーリングする。
    #[inline(always)]
    pub fn step(&mut self) -> StepResult {
        let mut result = StepResult::default();

        // HBlank DMA は命令の途中でも始まるが、CPU が止まるのは命令の境界とする
        if self.hdma_stops_cpu() {
            self.mmu.hdma_stall -= 1;
        } else {
            self.cpu.emulate_cycle(&mut self.mmu);
        }

        // タイマー割り込み (タイマーは CPU クロック同期なので毎 step 進める。
        // ダブルスピード時は実時間比 2 倍になり実機と一致する)
        if self.mmu.timer.emulate_cycle() {
            self.mmu.if_ |= 0x04;
        }
        let ds = self.mmu.double_speed();
        if self.mmu.timer.counter() & ((2048u32 << ds as u32) - 1) == 0 {
            self.mmu.apu.clock_frame_sequencer();
        }
        if self.mmu.serial.advance(1) {
            self.mmu.if_ |= 0x08;
        }

        // PPU/APU のクロックは実機ではダブルスピード切替の影響を受けない。
        // ダブルスピード時の 1 step は実時間で半 M-cycle 相当なので、1 step おきに進める。
        self.mmu.ppu.half_elapsed = ds && !self.mmu.ppu.half_elapsed;
        self.mmu.advance_oam_dma(1);
        if self.mmu.ppu.half_elapsed {
            result.double_speed = true;
            return result;
        }

        self.mmu.cart.advance_clock(1);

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
        self.mmu.if_ |= self.mmu.ppu.take_irqs(self.cpu.is_halted());

        if self.mmu.ppu.hblank_trigger {
            self.mmu.run_hblank_dma();
        }

        result.double_speed = self.mmu.double_speed();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bootrom::Bootrom;
    use crate::input::NullInput;

    struct VecCart(Vec<u8>);
    impl CartridgeBus for VecCart {
        fn read(&self, addr: u16) -> u8 {
            self.0.get(addr as usize).copied().unwrap_or(0xFF)
        }
        fn write(&mut self, _addr: u16, _val: u8) {}
    }

    struct CaptureDisplay {
        frames: Vec<Vec<u16>>,
    }
    impl Display for CaptureDisplay {
        fn draw(&mut self, buffer: &[u16]) {
            self.frames.push(buffer.to_vec());
        }
    }

    struct CaptureAudio {
        samples: Vec<(f32, f32)>,
    }
    impl AudioSink for CaptureAudio {
        fn push(&mut self, left: f32, right: f32) {
            self.samples.push((left, right));
        }
    }

    fn acid2_after_20_frames(rom: &[u8], colorize: bool) -> (Vec<u16>, (u8, u16, u16)) {
        let mut gb = GameBoy::new(
            Mmu::new(Bootrom::disabled(), VecCart(rom.to_vec())),
            CaptureDisplay { frames: Vec::new() },
            CaptureAudio { samples: Vec::new() },
            NullInput,
        );
        if colorize {
            gb.colorize_gb_cart();
        }
        while gb.display.frames.len() < 20 {
            gb.run_frame();
        }
        (gb.display.frames.pop().unwrap(), gb.debug_regs())
    }

    #[test]
    fn colorizing_changes_only_the_colors_of_gb_carts() {
        let rom = include_bytes!("../testdata/acid2/dmg-acid2.gb");
        let (green, green_regs) = acid2_after_20_frames(rom, false);
        let (color, color_regs) = acid2_after_20_frames(rom, true);
        assert_eq!(green_regs, color_regs);
        // 標準の配色では、緑の 1 色が BG とスプライトで 2 色までに分かれ、色からは元の緑が 1 つに決まる
        let pairs: std::collections::BTreeSet<_> = green.into_iter().zip(color).collect();
        let colors = |shade| pairs.iter().filter(|p| p.0 == shade).count();
        assert!(pairs.iter().all(|p| (1..=2).contains(&colors(p.0))), "{pairs:x?}");
        let seen: std::collections::BTreeSet<_> = pairs.iter().map(|p| p.1).collect();
        assert_eq!(seen.len(), pairs.len(), "{pairs:x?}");

        let rom = include_bytes!("../testdata/acid2/cgb-acid2.gbc");
        assert_eq!(acid2_after_20_frames(rom, false), acid2_after_20_frames(rom, true));
    }

    /// 合成 ROM で `step()`（1 M-cycle 厳密実行）と `run_frame()`（高速実行）を
    /// 複数フレーム実行し、フレームバッファ・音声サンプル・CPU/メモリ状態が
    /// 1 ビットの違いもなく完全一致することを検証する。
    fn assert_step_and_run_frame_identical(rom: &[u8], frames: usize, expect_double_speed: bool) {
        let mut gb_ref = GameBoy::new(
            Mmu::new(Bootrom::disabled(), VecCart(rom.to_vec())),
            CaptureDisplay { frames: Vec::new() },
            CaptureAudio { samples: Vec::new() },
            NullInput,
        );
        let mut gb_fast = GameBoy::new(
            Mmu::new(Bootrom::disabled(), VecCart(rom.to_vec())),
            CaptureDisplay { frames: Vec::new() },
            CaptureAudio { samples: Vec::new() },
            NullInput,
        );

        let mut ds_ref = false;
        for _ in 0..frames {
            loop {
                let r = gb_ref.step();
                ds_ref = r.double_speed;
                if r.frame_ready {
                    break;
                }
            }
        }

        let mut ds_fast = false;
        for _ in 0..frames {
            let r = gb_fast.run_frame();
            assert!(r.frame_ready);
            ds_fast = r.double_speed;
        }

        assert_eq!(ds_ref, expect_double_speed, "unexpected double_speed state");
        assert_eq!(ds_fast, ds_ref, "double_speed mismatch");
        assert_eq!(gb_fast.debug_cpu(), gb_ref.debug_cpu(), "CPU state mismatch");
        assert_eq!(gb_fast.debug_regs(), gb_ref.debug_regs(), "CPU regs mismatch");
        assert_eq!(gb_fast.display.frames.len(), frames);
        assert_eq!(gb_fast.display.frames, gb_ref.display.frames, "framebuffer mismatch");
        assert_eq!(gb_fast.audio.samples.len(), gb_ref.audio.samples.len(), "audio sample count mismatch");
        assert_eq!(gb_fast.audio.samples, gb_ref.audio.samples, "audio samples mismatch");

        // HRAM / WRAM カウンタの一致確認
        for addr in [0xC000u16, 0xC001, 0xC002, 0xFF80, 0xFF81, 0xFF82] {
            assert_eq!(
                gb_fast.mmu().read(addr),
                gb_ref.mmu().read(addr),
                "memory mismatch at {addr:#06x}"
            );
        }
        // 実際にテストプログラムが進行していることも確認（VBlank/Timer カウンタ非ゼロ）
        assert!(gb_ref.mmu().read(0xFF80) > 0, "VBlank ISR counter should advance");
        assert!(gb_ref.mmu().read(0xFF81) > 0, "Timer ISR counter should advance");
        assert!(gb_ref.mmu().read(0xC000) > 0, "main loop counter should advance");
    }

    fn build_polling_rom(cgb_double_speed: bool) -> Vec<u8> {
        let mut rom = vec![0x00u8; 0x8000];
        if cgb_double_speed {
            rom[0x0143] = 0x80; // CGB 対応フラグ
        }

        // 0x0040: VBlank ISR: HRAM[0x80] += 1; RETI
        let vblank_isr: &[u8] = &[
            0xF5,             // PUSH AF
            0xF0, 0x80,       // LDH A, ($80)
            0x3C,             // INC A
            0xE0, 0x80,       // LDH ($80), A
            0xF1,             // POP AF
            0xD9,             // RETI
        ];
        rom[0x0040..0x0040 + vblank_isr.len()].copy_from_slice(vblank_isr);

        // 0x0050: Timer ISR: HRAM[0x81] += 1; RETI
        let timer_isr: &[u8] = &[
            0xF5,             // PUSH AF
            0xF0, 0x81,       // LDH A, ($81)
            0x3C,             // INC A
            0xE0, 0x81,       // LDH ($81), A
            0xF1,             // POP AF
            0xD9,             // RETI
        ];
        rom[0x0050..0x0050 + timer_isr.len()].copy_from_slice(timer_isr);

        // 0x0100: エントリポイント → JP $0150 (0x0104..=0x014F のヘッダ領域を保護)
        rom[0x0100..0x0103].copy_from_slice(&[0xC3, 0x50, 0x01]);

        let mut p = 0x0150usize;
        fn emit(rom: &mut [u8], p: &mut usize, bytes: &[u8]) {
            rom[*p..*p + bytes.len()].copy_from_slice(bytes);
            *p += bytes.len();
        }

        // 初期化: SP 設定、カウンタ 0 クリア
        emit(&mut rom, &mut p, &[0x31, 0x00, 0xD0]); // LD SP, $D000
        emit(&mut rom, &mut p, &[0xAF]);             // XOR A
        emit(&mut rom, &mut p, &[0xE0, 0x80]);       // LDH ($80), A
        emit(&mut rom, &mut p, &[0xE0, 0x81]);       // LDH ($81), A
        emit(&mut rom, &mut p, &[0xEA, 0x00, 0xC0]); // LD ($C000), A

        // CGB ダブルスピード切替 (KEY1=0x01 → STOP)
        if cgb_double_speed {
            emit(&mut rom, &mut p, &[0x3E, 0x01]);   // LD A, $01
            emit(&mut rom, &mut p, &[0xE0, 0x4D]);   // LDH ($4D), A
            emit(&mut rom, &mut p, &[0x10, 0x00]);   // STOP 0
        }

        // タイマー起動 (TMA=$80, TAC=$05 = 262144Hz), APU CH1 発音, VBlank+Timer 割り込み許可
        emit(&mut rom, &mut p, &[0x3E, 0x80, 0xE0, 0x06]); // LD A, $80; LDH (TMA), A
        emit(&mut rom, &mut p, &[0x3E, 0x05, 0xE0, 0x07]); // LD A, $05; LDH (TAC), A
        emit(&mut rom, &mut p, &[0x3E, 0x80, 0xE0, 0x11]); // NR11
        emit(&mut rom, &mut p, &[0x3E, 0xF3, 0xE0, 0x12]); // NR12
        emit(&mut rom, &mut p, &[0x3E, 0x00, 0xE0, 0x13]); // NR13
        emit(&mut rom, &mut p, &[0x3E, 0x87, 0xE0, 0x14]); // NR14 trigger
        emit(&mut rom, &mut p, &[0x3E, 0x05, 0xE0, 0xFF]); // LD A, $05; LDH (IE), A
        emit(&mut rom, &mut p, &[0xFB]);                   // EI

        // メインループ:
        // 1) LDH A, ($41) で STAT モード 0 (HBlank) をポーリング
        let loop_start = p;
        let wait_hblank = p;
        emit(&mut rom, &mut p, &[0xF0, 0x41]);       // LDH A, ($41) (STAT)
        emit(&mut rom, &mut p, &[0xE6, 0x03]);       // AND $03
        let rel = (wait_hblank as isize - (p as isize + 2)) as u8;
        emit(&mut rom, &mut p, &[0x20, rel]);        // JR NZ, wait_hblank

        // 2) BIT 1, (HL) (HL=$FF41) で STAT bit1==0 をポーリング
        emit(&mut rom, &mut p, &[0x21, 0x41, 0xFF]); // LD HL, $FF41
        let wait_stat_bit = p;
        emit(&mut rom, &mut p, &[0xCB, 0x4E]);       // BIT 1, (HL)
        let rel = (wait_stat_bit as isize - (p as isize + 2)) as u8;
        emit(&mut rom, &mut p, &[0x20, rel]);        // JR NZ, wait_stat_bit

        // 3) LDH A, ($41); AND $03; CP $02; JP NZ, wait_mode2 (2段チェイン + JP cc ポーリング)
        let wait_mode2 = p;
        emit(&mut rom, &mut p, &[0xF0, 0x41]);       // LDH A, ($41) (STAT)
        emit(&mut rom, &mut p, &[0xE6, 0x03]);       // AND $03
        emit(&mut rom, &mut p, &[0xFE, 0x02]);       // CP $02
        emit(
            &mut rom,
            &mut p,
            &[0xC2, (wait_mode2 & 0xFF) as u8, (wait_mode2 >> 8) as u8],
        ); // JP NZ, wait_mode2

        // 4) LDH A, ($44) で LY >= 144 (VBlank) をポーリング
        let wait_vblank = p;
        emit(&mut rom, &mut p, &[0xF0, 0x44]);       // LDH A, ($44) (LY)
        emit(&mut rom, &mut p, &[0xFE, 0x90]);       // CP $90
        let rel = (wait_vblank as isize - (p as isize + 2)) as u8;
        emit(&mut rom, &mut p, &[0x38, rel]);        // JR C, wait_vblank

        // 5) HRAM フラグ待ち (VBlank ISR が HRAM[$80] を進めるまでスピン待機)
        emit(&mut rom, &mut p, &[0xF0, 0x80]);       // LDH A, ($80)
        emit(&mut rom, &mut p, &[0x47]);             // LD B, A
        let wait_hram = p;
        emit(&mut rom, &mut p, &[0xF0, 0x80]);       // LDH A, ($80)
        emit(&mut rom, &mut p, &[0xB8]);             // CP B
        let rel = (wait_hram as isize - (p as isize + 2)) as u8;
        emit(&mut rom, &mut p, &[0x28, rel]);        // JR Z, wait_hram

        // 6) LD A, ($FF44) + LD A, ($FF00+C) + LD A, (BC) の読み出し・WRAM/SCX 更新 + HALT
        emit(&mut rom, &mut p, &[0xFA, 0x44, 0xFF]); // LD A, ($FF44)
        emit(&mut rom, &mut p, &[0xEA, 0x01, 0xC0]); // LD ($C001), A
        emit(&mut rom, &mut p, &[0x0E, 0x44]);       // LD C, $44
        emit(&mut rom, &mut p, &[0xF2]);             // LD A, ($FF00+C)
        emit(&mut rom, &mut p, &[0x01, 0x44, 0xFF]); // LD BC, $FF44
        emit(&mut rom, &mut p, &[0x0A]);             // LD A, (BC)
        emit(&mut rom, &mut p, &[0xEA, 0x02, 0xC0]); // LD ($C002), A
        emit(&mut rom, &mut p, &[0xFA, 0x00, 0xC0]); // LD A, ($C000)
        emit(&mut rom, &mut p, &[0x3C]);             // INC A
        emit(&mut rom, &mut p, &[0xEA, 0x00, 0xC0]); // LD ($C000), A
        emit(&mut rom, &mut p, &[0xE0, 0x43]);       // LDH (SCX), A (安全 PPU 直通書込)
        emit(&mut rom, &mut p, &[0xE0, 0x13]);       // LDH (NR13), A (APU 同期書込)
        emit(&mut rom, &mut p, &[0xF0, 0x26]);       // LDH A, (NR52) (APU 同期読出)
        emit(&mut rom, &mut p, &[0xE0, 0x82]);       // LDH ($82), A
        emit(&mut rom, &mut p, &[0x76]);             // HALT (割り込みで復帰)

        // ループ先頭へジャンプ
        emit(&mut rom, &mut p, &[0xC3, (loop_start & 0xFF) as u8, (loop_start >> 8) as u8]);
        rom
    }

    #[test]
    fn run_frame_matches_step_exactly_dmg_with_io_polling_and_halt() {
        let rom = build_polling_rom(false);
        assert_step_and_run_frame_identical(&rom, 4, false);
    }

    #[test]
    fn run_frame_matches_step_exactly_cgb_double_speed() {
        let rom = build_polling_rom(true);
        assert_step_and_run_frame_identical(&rom, 3, true);
    }

    /// 速度の切り替えは、切り替え後の速度で 0x8001 M-cycle かかる。その間も DIV は 0 から進み、
    /// 割り込みがあれば早く終わる。
    #[test]
    fn speed_switch_halts_cpu_until_done_or_interrupted() {
        for (from_double, irq_at, halted) in [(false, None, 0x8001), (true, None, 0x8001), (true, Some(100), 100)] {
            let mut rom = vec![0; 0x8000];
            rom[0x143] = 0x80;
            rom[0x100..0x103].copy_from_slice(&[0x10, 0x04, 0x0C]); // STOP; INC C
            let mut gb = GameBoy::new(
                Mmu::new(Bootrom::disabled(), VecCart(rom)),
                CaptureDisplay { frames: Vec::new() },
                CaptureAudio { samples: Vec::new() },
                NullInput,
            );
            if from_double {
                gb.mmu.write(0xFF4D, 1);
                crate::mmu::MemoryBus::perform_speed_switch(&mut gb.mmu);
            }
            gb.mmu.write(0xFF4D, 1);
            gb.mmu.if_ = 0;
            while !gb.debug_cpu().1 {
                gb.step();
            }
            assert_eq!(gb.mmu.double_speed(), !from_double);
            assert_eq!(gb.mmu.timer.counter(), 1);
            let mut cycles = 0;
            while gb.debug_cpu().1 {
                if irq_at == Some(cycles) {
                    (gb.mmu.ie, gb.mmu.if_) = (4, 4);
                }
                gb.step();
                cycles += 1;
            }
            assert_eq!(cycles - 1, halted, "最後の 1 回は次の INC C");
            assert_eq!(gb.mmu.timer.counter(), halted + 2);
            // オペランドの 0x04 (INC B) は実行しない
            assert_eq!(gb.cpu_snapshot()[1], 0x0001);
        }
    }

    /// PPU を進める位相は、倍速に入るまでに実行したサイクル数の偶奇によらない。
    #[test]
    fn double_speed_phase_does_not_depend_on_elapsed_cycles() {
        let phases = [0, 1].map(|cycles| {
            let mut gb = GameBoy::new(
                Mmu::new(Bootrom::disabled(), VecCart([vec![0; 0x143], vec![0x80], vec![0; 0x7000]].concat())),
                CaptureDisplay { frames: Vec::new() },
                CaptureAudio { samples: Vec::new() },
                NullInput,
            );
            (0..cycles).for_each(|_| _ = gb.step());
            gb.mmu.write(0xFF4D, 1);
            crate::mmu::MemoryBus::perform_speed_switch(&mut gb.mmu);
            let before = gb.mmu.ppu.cycles_to_next_event();
            gb.step();
            before - gb.mmu.ppu.cycles_to_next_event()
        });
        assert_eq!(phases[0], phases[1]);
    }

    /// 汎用 DMA の転送中は CPU が止まり、その間も DIV は進む。
    #[test]
    fn general_dma_stalls_cpu_for_8_normal_cycles_per_block_and_2_more() {
        for (double_speed, blocks, expected) in [(false, 1u8, 10), (false, 128, 1026), (true, 4, 66)] {
            let mut rom = vec![0; 0x8000];
            rom[0x143] = 0x80;
            let mut gb = GameBoy::new(
                Mmu::new(Bootrom::disabled(), VecCart(rom)),
                CaptureDisplay { frames: Vec::new() },
                CaptureAudio { samples: Vec::new() },
                NullInput,
            );
            if double_speed {
                gb.mmu.write(0xFF4D, 1);
                crate::mmu::MemoryBus::perform_speed_switch(&mut gb.mmu);
            }
            gb.mmu.write(0xFF55, blocks - 1);
            let (pc, div) = (gb.debug_cpu().0, gb.mmu.timer.counter());
            let mut stalled = 0;
            while gb.debug_cpu().0 == pc {
                gb.step();
                stalled += 1;
            }
            assert_eq!(stalled - 1, expected, "最後の 1 回は次の NOP");
            assert_eq!(gb.mmu.timer.counter() - div, expected + 1);
        }
    }

    #[test]
    fn polling_warp_reduces_rom_reads_while_matching_step() {
        use core::cell::Cell;
        struct CountingCart {
            rom: Vec<u8>,
            reads: Cell<usize>,
        }
        impl CartridgeBus for CountingCart {
            fn read(&self, addr: u16) -> u8 {
                self.reads.set(self.reads.get() + 1);
                self.rom.get(addr as usize).copied().unwrap_or(0xFF)
            }
            fn write(&mut self, _addr: u16, _val: u8) {}
        }

        let rom = build_polling_rom(false);
        let mut gb_ref = GameBoy::new(
            Mmu::new(
                Bootrom::disabled(),
                CountingCart { rom: rom.clone(), reads: Cell::new(0) },
            ),
            CaptureDisplay { frames: Vec::new() },
            CaptureAudio { samples: Vec::new() },
            NullInput,
        );
        let mut gb_fast = GameBoy::new(
            Mmu::new(
                Bootrom::disabled(),
                CountingCart { rom, reads: Cell::new(0) },
            ),
            CaptureDisplay { frames: Vec::new() },
            CaptureAudio { samples: Vec::new() },
            NullInput,
        );

        for _ in 0..2 {
            while !gb_ref.step().frame_ready {}
            assert!(gb_fast.run_frame().frame_ready);
        }

        let ref_reads = gb_ref.mmu().cart.reads.get();
        let fast_reads = gb_fast.mmu().cart.reads.get();
        assert_eq!(gb_fast.debug_cpu(), gb_ref.debug_cpu());
        assert_eq!(gb_fast.debug_regs(), gb_ref.debug_regs());
        assert_eq!(gb_fast.display.frames, gb_ref.display.frames);
        assert_eq!(gb_fast.audio.samples, gb_ref.audio.samples);
        // ポーリング待機ループのワープにより冗長な ROM フェッチが大幅に削減されていること
        assert!(
            fast_reads * 2 < ref_reads,
            "expected polling warp to cut ROM reads by >50%, ref={ref_reads} fast={fast_reads}"
        );
    }

    #[test]
    fn bootrom_and_rom_boundary_match_step() {
        // BootROM 有効時の 0x0000..=0x00FF 実行 → 0xFF50 解除 → 0x7FFD..=0x7FFF 境界実行が
        // step() と run_frame() で完全一致することを検証する。
        let mut boot = [0x00u8; 0x100];
        // BootROM: 0x0000 で初期設定し、実機同様に 0x00FE の LDH ($50), A で自身を解除して 0x0100 へ抜ける
        let boot_code: &[u8] = &[
            0x31, 0x00, 0xD0, // LD SP, $D000
            0x3E, 0x91,       // LD A, $91
            0xE0, 0x40,       // LDH (LCDC), A
            0x3E, 0x42,       // LD A, $42
            0xE0, 0x80,       // LDH ($80), A
            0xC3, 0xFC, 0x00, // JP $00FC
        ];
        boot[0..boot_code.len()].copy_from_slice(boot_code);
        boot[0xFC..0x100].copy_from_slice(&[
            0x3E, 0x01, // LD A, $01
            0xE0, 0x50, // LDH ($50), A (BootROM 無効化 → 次命令は 0x0100)
        ]);

        // カート ROM: 0x0000 側は BootROM と異なるバイトで埋めて誤読を即検出可能にする
        let mut rom = vec![0xFFu8; 0x8000];
        rom[0x0100..0x0103].copy_from_slice(&[0xC3, 0xFB, 0x7F]); // JP $7FFB
        rom[0x0143] = 0x00; // DMG
        // 0x7FFB..=0x7FFF: in_rom (pc < 0x7FFE) から非 in_rom (pc >= 0x7FFE) への境界通過
        rom[0x7FFB] = 0x3E; // LD A, $11
        rom[0x7FFC] = 0x11;
        rom[0x7FFD] = 0xC3; // JP $0150 (オペランドが 0x7FFE..=0x7FFF)
        rom[0x7FFE] = 0x50;
        rom[0x7FFF] = 0x01;

        // 0x0150: HRAM[$81]=A, 無限 NOP ループ
        rom[0x0150] = 0xE0; // LDH ($81), A
        rom[0x0151] = 0x81;
        rom[0x0152] = 0x18; // JR -2
        rom[0x0153] = 0xFE;

        let mut gb_ref = GameBoy::new(
            Mmu::new(Bootrom::from_bytes(boot), VecCart(rom.clone())),
            CaptureDisplay { frames: Vec::new() },
            CaptureAudio { samples: Vec::new() },
            NullInput,
        );
        let mut gb_fast = GameBoy::new(
            Mmu::new(Bootrom::from_bytes(boot), VecCart(rom)),
            CaptureDisplay { frames: Vec::new() },
            CaptureAudio { samples: Vec::new() },
            NullInput,
        );

        for _ in 0..2 {
            while !gb_ref.step().frame_ready {}
            assert!(gb_fast.run_frame().frame_ready);
        }

        assert_eq!(gb_ref.mmu().read(0xFF80), 0x42);
        assert_eq!(gb_ref.mmu().read(0xFF81), 0x11);
        assert_eq!(gb_fast.mmu().read(0xFF80), 0x42);
        assert_eq!(gb_fast.mmu().read(0xFF81), 0x11);
        assert_eq!(gb_fast.debug_cpu(), gb_ref.debug_cpu());
        assert_eq!(gb_fast.debug_regs(), gb_ref.debug_regs());
        assert_eq!(gb_fast.display.frames, gb_ref.display.frames);
        assert_eq!(gb_fast.audio.samples, gb_ref.audio.samples);
    }

    #[test]
    fn init_in_place_matches_new_on_dirty_memory() {
        for cgb in [false, true] {
            let rom = build_polling_rom(cgb);
            let mut gb_new = GameBoy::new(
                Mmu::new(Bootrom::disabled(), VecCart(rom.clone())),
                CaptureDisplay { frames: Vec::new() },
                CaptureAudio { samples: Vec::new() },
                NullInput,
            );
            // ゴミ値 (0xA5) で埋めた未初期化領域を直接初期化し、未初期化フィールド漏れを検出する
            let mut slot = core::mem::MaybeUninit::<
                GameBoy<VecCart, CaptureDisplay, CaptureAudio, NullInput>,
            >::uninit();
            unsafe {
                core::ptr::write_bytes(slot.as_mut_ptr(), 0xA5, 1);
            }
            let gb_ip = GameBoy::init_in_place(
                &mut slot,
                Bootrom::disabled(),
                VecCart(rom),
                CaptureDisplay { frames: Vec::new() },
                CaptureAudio { samples: Vec::new() },
                NullInput,
            );

            for _ in 0..2 {
                assert!(gb_new.run_frame().frame_ready);
                assert!(gb_ip.run_frame().frame_ready);
            }

            assert_eq!(gb_ip.debug_cpu(), gb_new.debug_cpu());
            assert_eq!(gb_ip.debug_regs(), gb_new.debug_regs());
            assert_eq!(gb_ip.display.frames, gb_new.display.frames);
            assert_eq!(gb_ip.audio.samples, gb_new.audio.samples);

            unsafe {
                slot.assume_init_drop();
            }
        }
    }

    /// `run_fast` の安全な境界またぎ（`allow_overshoot`）が、CALL/PUSH/POP/RET/LDH/BIT の
    /// 連続実行や高速 Timer (`TMA=0xFE` またぎ有効 / `TMA=0xFF` またぎ抑止)・VSync 境界を
    /// 含む DMG / CGB 2x 両方で `GameBoy::step()` と 100% ビット完全一致することを検証する。
    #[test]
    fn boundary_overshoot_and_tma_ff_match_step_exactly() {
        for cgb in [false, true] {
            for tma in [0xFEu8, 0xFFu8] {
                let mut rom = vec![0x00u8; 0x8000];
                if cgb {
                    rom[0x0143] = 0x80;
                }
                // Timer ISR (0x0050): PUSH AF; LDH A,($81); INC A; LDH ($81),A; POP AF; RETI
                let timer_isr: &[u8] = &[0xF5, 0xF0, 0x81, 0x3C, 0xE0, 0x81, 0xF1, 0xD9];
                rom[0x0050..0x0050 + timer_isr.len()].copy_from_slice(timer_isr);
                // Subroutine (0x0200): PUSH BC; INC BC; POP BC; RET
                let sub: &[u8] = &[0xC5, 0x03, 0xC1, 0xC9];
                rom[0x0200..0x0200 + sub.len()].copy_from_slice(sub);

                rom[0x0100..0x0103].copy_from_slice(&[0xC3, 0x50, 0x01]);
                let mut p = 0x0150usize;
                fn emit(rom: &mut [u8], p: &mut usize, bytes: &[u8]) {
                    rom[*p..*p + bytes.len()].copy_from_slice(bytes);
                    *p += bytes.len();
                }
                emit(&mut rom, &mut p, &[0x31, 0x00, 0xD0]); // LD SP, $D000
                if cgb {
                    emit(&mut rom, &mut p, &[0x3E, 0x01, 0xE0, 0x4D, 0x10, 0x00]); // KEY1=1; STOP (2x)
                }
                // Timer (262144Hz, TMA=0xFE or 0xFF) + Timer IRQ 有効
                emit(&mut rom, &mut p, &[0x3E, tma, 0xE0, 0x06, 0x3E, 0x05, 0xE0, 0x07]);
                emit(&mut rom, &mut p, &[0x3E, 0x04, 0xE0, 0xFF, 0xFB]);
                emit(&mut rom, &mut p, &[0x21, 0x41, 0xFF]); // HL = STAT

                // ループ: 6M CALL + 3M LDH A,(LY) + 3M BIT 1,(HL) + 2M CP + 3M JR で全オフセットをまたぐ
                let loop_addr = p;
                emit(&mut rom, &mut p, &[0xCD, 0x00, 0x02]); // CALL $0200 (6M)
                emit(&mut rom, &mut p, &[0xF0, 0x44]);       // LDH A, ($44) (3M)
                emit(&mut rom, &mut p, &[0xCB, 0x4E]);       // BIT 1, (HL) (3M)
                emit(&mut rom, &mut p, &[0xFE, 0x90]);       // CP $90 (2M)
                emit(&mut rom, &mut p, &[0xE0, 0x80]);       // LDH ($80), A (3M HRAM)
                let rel = (loop_addr as isize - (p as isize + 2)) as u8;
                emit(&mut rom, &mut p, &[0x18, rel]);        // JR loop_addr (3M)

                let mut gb_ref = GameBoy::new(
                    Mmu::new(Bootrom::disabled(), VecCart(rom.clone())),
                    CaptureDisplay { frames: Vec::new() },
                    CaptureAudio { samples: Vec::new() },
                    NullInput,
                );
                let mut gb_fast = GameBoy::new(
                    Mmu::new(Bootrom::disabled(), VecCart(rom)),
                    CaptureDisplay { frames: Vec::new() },
                    CaptureAudio { samples: Vec::new() },
                    NullInput,
                );

                for frame in 0..2 {
                    while !gb_ref.step().frame_ready {}
                    assert!(gb_fast.run_frame().frame_ready);
                    assert_eq!(
                        gb_fast.debug_cpu(),
                        gb_ref.debug_cpu(),
                        "cpu mismatch cgb={cgb} tma={tma:#04x} frame={frame}"
                    );
                    assert_eq!(
                        gb_fast.debug_regs(),
                        gb_ref.debug_regs(),
                        "regs mismatch cgb={cgb} tma={tma:#04x} frame={frame}"
                    );
                    assert_eq!(
                        gb_fast.mmu().read(0xFF80),
                        gb_ref.mmu().read(0xFF80),
                        "hram80 mismatch cgb={cgb} tma={tma:#04x} frame={frame}"
                    );
                    assert_eq!(
                        gb_fast.mmu().read(0xFF81),
                        gb_ref.mmu().read(0xFF81),
                        "hram81 mismatch cgb={cgb} tma={tma:#04x} frame={frame}"
                    );
                    assert_eq!(
                        gb_fast.mmu().read(0xFF04),
                        gb_ref.mmu().read(0xFF04),
                        "DIV mismatch cgb={cgb} tma={tma:#04x} frame={frame}"
                    );
                    assert_eq!(
                        gb_fast.mmu().read(0xFF05),
                        gb_ref.mmu().read(0xFF05),
                        "TIMA mismatch cgb={cgb} tma={tma:#04x} frame={frame}"
                    );
                }
                assert_eq!(gb_fast.display.frames, gb_ref.display.frames);
                assert_eq!(gb_fast.audio.samples, gb_ref.audio.samples);
            }
        }
    }

    #[test]
    fn pipelined_prefetch_cart_matches_step_and_handles_bank_switch() {
        use core::cell::Cell;

        struct BankCart {
            rom: Vec<u8>,
            ram: Vec<u8>,
            bank: u8,
        }
        impl BankCart {
            fn raw_rom(&self, addr: u16) -> u8 {
                if addr < 0x4000 {
                    self.rom[addr as usize]
                } else {
                    let off = (self.bank as usize) * 0x4000 + (addr as usize - 0x4000);
                    self.rom[off % self.rom.len()]
                }
            }
        }
        impl CartridgeBus for BankCart {
            fn read(&self, addr: u16) -> u8 {
                if addr < 0x8000 {
                    self.raw_rom(addr)
                } else if (0xA000..=0xBFFF).contains(&addr) {
                    self.ram[(addr - 0xA000) as usize]
                } else {
                    0xFF
                }
            }
            fn write(&mut self, addr: u16, val: u8) {
                if (0x2000..=0x3FFF).contains(&addr) {
                    let b = val & 0x1F;
                    self.bank = if b == 0 { 1 } else { b };
                } else if (0xA000..=0xBFFF).contains(&addr) {
                    self.ram[(addr - 0xA000) as usize] = val;
                }
            }
        }

        /// Teensy `GpioCart` の 1 バイト先行アドレス発行パイプラインを忠実に模擬するモック。
        /// バンク切替や SRAM 書込前に `/RD=L` を解除しなければ旧バンクのラッチ値が返って失敗する。
        struct PipelinedBankCart {
            inner: BankCart,
            prefetch_addr: Cell<Option<u16>>,
            latched_val: Cell<u8>,
            rd_low: Cell<bool>,
            hits: Cell<u32>,
            misses: Cell<u32>,
            cancels: Cell<u32>,
        }
        impl PipelinedBankCart {
            fn new(rom: Vec<u8>) -> Self {
                Self {
                    inner: BankCart {
                        rom,
                        ram: vec![0xA5; 0x2000],
                        bank: 1,
                    },
                    prefetch_addr: Cell::new(None),
                    latched_val: Cell::new(0),
                    rd_low: Cell::new(false),
                    hits: Cell::new(0),
                    misses: Cell::new(0),
                    cancels: Cell::new(0),
                }
            }
            fn disarm(&self) {
                self.prefetch_addr.set(None);
                self.rd_low.set(false);
            }
            fn issue(&self, addr: u16) {
                assert!(addr < 0x8000, "must never prefetch outside ROM: {addr:#06x}");
                self.prefetch_addr.set(Some(addr));
                self.latched_val.set(self.inner.raw_rom(addr));
                self.rd_low.set(true);
            }
        }
        impl CartridgeBus for PipelinedBankCart {
            fn read_rom(&self, addr: u16) -> u8 {
                let val = if self.prefetch_addr.get() == Some(addr) {
                    self.hits.set(self.hits.get() + 1);
                    self.latched_val.get()
                } else {
                    self.misses.set(self.misses.get() + 1);
                    self.disarm();
                    self.inner.raw_rom(addr)
                };
                let next = addr.wrapping_add(1);
                if next < 0x8000 {
                    self.issue(next);
                } else {
                    self.disarm();
                }
                val
            }
            fn read(&self, addr: u16) -> u8 {
                if addr < 0x8000 {
                    return self.read_rom(addr);
                }
                self.disarm();
                self.inner.read(addr)
            }
            fn cancel_prefetch(&self) {
                self.cancels.set(self.cancels.get() + 1);
                self.disarm();
            }
            fn write(&mut self, addr: u16, val: u8) {
                // 書き込み時は必ず /RD=H へ戻し先行発行を無効化してから実行
                self.disarm();
                assert!(!self.rd_low.get());
                self.inner.write(addr, val);
            }
        }

        let mut rom = vec![0x00u8; 0x1_0000]; // 64KB = 4 バンク
        // Bank 1 / Bank 2 / Bank 3 に異なるテストデータと 0x7FFF 境界データ
        rom[0x4000] = 0x11;
        rom[0x4001] = 0x22;
        rom[0x7FFF] = 0x71;
        rom[0x8000] = 0x33; // Bank 2 @ 0x4000
        rom[0x8001] = 0x44; // Bank 2 @ 0x4001
        rom[0xBFFF] = 0x72; // Bank 2 @ 0x7FFF

        // VBlank ISR: HRAM[0x80]++
        rom[0x0040..0x0048].copy_from_slice(&[0xF5, 0xF0, 0x80, 0x3C, 0xE0, 0x80, 0xF1, 0xD9]);
        rom[0x0100..0x0103].copy_from_slice(&[0xC3, 0x50, 0x01]);

        let mut p = 0x0150usize;
        fn emit(rom: &mut [u8], p: &mut usize, bytes: &[u8]) {
            rom[*p..*p + bytes.len()].copy_from_slice(bytes);
            *p += bytes.len();
        }
        emit(&mut rom, &mut p, &[0x31, 0x00, 0xD0]); // LD SP, $D000
        emit(&mut rom, &mut p, &[0x3E, 0x01, 0xE0, 0xFF, 0xFB]); // IE=VBlank, EI
        let loop_addr = p;
        // 1. Bank 1 選択 -> 0x4000 読出（直後に 0x4001 が Bank 1 でプリフェッチされる）
        emit(&mut rom, &mut p, &[0x3E, 0x01, 0xEA, 0x00, 0x20]); // LD ($2000), 1
        emit(&mut rom, &mut p, &[0x21, 0x00, 0x40, 0x2A]);       // LD HL,$4000; LD A,(HL+)
        emit(&mut rom, &mut p, &[0xE0, 0x82]);                   // LDH ($82), A (=0x11)
        // 2. 直後に Bank 2 へ切替 -> 0x4001 読出（プリフェッチ無効化されていれば 0x44 が返る）
        emit(&mut rom, &mut p, &[0x3E, 0x02, 0xEA, 0x00, 0x20]); // LD ($2000), 2
        emit(&mut rom, &mut p, &[0x7E, 0xE0, 0x83]);             // LD A,(HL); LDH ($83), A (=0x44)
        // 3. 0x7FFF 境界読出（0x8000 をプリフェッチしないこと）
        emit(&mut rom, &mut p, &[0xFA, 0xFF, 0x7F, 0xE0, 0x84]); // LD A,($7FFF); LDH ($84), A (=0x72)
        // 4. 外部 RAM (0xA000) 書込・読出
        emit(&mut rom, &mut p, &[0x3E, 0x5C, 0xEA, 0x00, 0xA0]); // LD ($A000), 0x5C
        emit(&mut rom, &mut p, &[0xFA, 0x00, 0xA0, 0xE0, 0x85]); // LD A,($A000); LDH ($85), A
        // 5. HALT で VBlank 待ち
        emit(&mut rom, &mut p, &[0x76]);
        let rel = (loop_addr as isize - (p as isize + 2)) as u8;
        emit(&mut rom, &mut p, &[0x18, rel]);

        let mut gb_ref = GameBoy::new(
            Mmu::new(
                Bootrom::disabled(),
                BankCart {
                    rom: rom.clone(),
                    ram: vec![0xA5; 0x2000],
                    bank: 1,
                },
            ),
            CaptureDisplay { frames: Vec::new() },
            CaptureAudio { samples: Vec::new() },
            NullInput,
        );
        let mut gb_pipe = GameBoy::new(
            Mmu::new(Bootrom::disabled(), PipelinedBankCart::new(rom)),
            CaptureDisplay { frames: Vec::new() },
            CaptureAudio { samples: Vec::new() },
            NullInput,
        );

        for _ in 0..3 {
            while !gb_ref.step().frame_ready {}
            assert!(gb_pipe.run_frame().frame_ready);
            // フレーム完了後は /RD=H（アイドル）に戻っていること
            assert!(!gb_pipe.mmu().cart.rd_low.get());
            assert_eq!(gb_pipe.debug_cpu(), gb_ref.debug_cpu());
            assert_eq!(gb_pipe.debug_regs(), gb_ref.debug_regs());
            for addr in 0xFF80..=0xFF85 {
                assert_eq!(gb_pipe.mmu().read(addr), gb_ref.mmu().read(addr));
            }
        }
        assert_eq!(gb_pipe.mmu().read(0xFF82), 0x11);
        assert_eq!(gb_pipe.mmu().read(0xFF83), 0x44);
        assert_eq!(gb_pipe.mmu().read(0xFF84), 0x72);
        assert_eq!(gb_pipe.mmu().read(0xFF85), 0x5C);
        assert!(gb_pipe.mmu().cart.hits.get() > gb_pipe.mmu().cart.misses.get());
        assert!(gb_pipe.mmu().cart.cancels.get() > 0);
        assert_eq!(gb_pipe.display.frames, gb_ref.display.frames);
        assert_eq!(gb_pipe.audio.samples, gb_ref.audio.samples);
    }
}
