use crate::platform::AudioSink;

/// Game Boy APU (Audio Processing Unit)
///
/// 4チャンネル構成:
///   CH1: 矩形波 + Sweep (0xFF10-0xFF14)
///   CH2: 矩形波       (0xFF16-0xFF19)
///   CH3: Wave RAM     (0xFF1A-0xFF1E, 0xFF30-0xFF3F)
///   CH4: ノイズ(LFSR) (0xFF20-0xFF23)
///
/// マスター制御: NR50(0xFF24), NR51(0xFF25), NR52(0xFF26)
/// Frame Sequencer: 512 Hz（2048 M-cycle ごと）

// デューティ波形ビットマスク (CH1/CH2): bit `pos` (0..=7) が波形出力 (0 or 1)
//   0: 12.5% [0,0,0,0,0,0,0,1] = 0x80
//   1: 25%   [1,0,0,0,0,0,0,1] = 0x81
//   2: 50%   [1,0,0,0,0,1,1,1] = 0xE1
//   3: 75%   [0,1,1,1,1,1,1,0] = 0x7E
const DUTY_MASKS: [u8; 4] = [0x80, 0x81, 0xE1, 0x7E];

// サンプリング: CPU 4.194304 MHz / 4 = 1,048,576 M-cycles/sec
// 44100 Hz → 1サンプル ≒ 23.78 M-cycles
// 分数カウンタ: sample_frac += 44100; if >= 1_048_576 { generate }
const CPU_M_CYCLES_PER_SEC: u32 = 1_048_576;
const SAMPLE_RATE: u32 = 44100;

// ─── 共通サブ構造体 ───────────────────────────────────────────

struct LengthCounter {
    enabled: bool,
    counter: u16,
    max: u16, // CH3は256、他は64
}

impl LengthCounter {
    fn new(max: u16) -> Self {
        Self { enabled: false, counter: max, max }
    }

    /// NRx1 の長さ設定。カウンタは減算方式なので `max - n` を入れる。
    fn load(&mut self, n: u8) {
        self.counter = self.max - n as u16;
    }

    /// NRx4 への書き込み。true を返したらチャンネルを無効化すること。
    ///
    /// `extra_clock` は Frame Sequencer の次のステップが Length をクロックしないとき true。
    /// その半周期に有効化すると、実機では余分に 1 回クロックされる。
    fn write_control(&mut self, val: u8, extra_clock: bool) -> bool {
        let trigger = val & 0x80 != 0;
        let enable = val & 0x40 != 0;
        let mut expired = false;
        if extra_clock && enable && !self.enabled && self.counter > 0 {
            self.counter -= 1;
            expired = self.counter == 0 && !trigger;
        }
        self.enabled = enable;
        if trigger && self.counter == 0 {
            self.counter = self.max - (extra_clock && enable) as u16;
        }
        expired
    }

    /// Length Counter をクロック。true を返したらチャンネルを無効化すること。
    fn clock(&mut self) -> bool {
        if self.enabled && self.counter > 0 {
            self.counter -= 1;
            if self.counter == 0 {
                return true;
            }
        }
        false
    }
}

struct VolumeEnvelope {
    initial_vol: u8,
    current_vol: u8,
    add: bool, // true = 音量増加
    pace: u8,
    timer: u8,
}

impl VolumeEnvelope {
    fn new() -> Self {
        Self { initial_vol: 0, current_vol: 0, add: false, pace: 0, timer: 0 }
    }

    fn reload(&mut self, next_is_envelope: bool) {
        self.current_vol = self.initial_vol;
        let base = if self.pace == 0 { 8 } else { self.pace };
        // 次の DIV-APU ステップが Envelope クロック (step 7) のときにトリガーするとタイマーが +1 される
        self.timer = base + next_is_envelope as u8;
    }

    /// Envelope をクロック（Frame Sequencer Step 7 で呼ぶ）
    fn clock(&mut self) {
        if self.pace == 0 {
            return;
        }
        if self.timer > 0 {
            self.timer -= 1;
        }
        if self.timer == 0 {
            self.timer = self.pace;
            if self.add && self.current_vol < 15 {
                self.current_vol += 1;
            } else if !self.add && self.current_vol > 0 {
                self.current_vol -= 1;
            }
        }
    }

    /// DAC が有効かどうか（envelope initial_vol > 0、または add=true）
    fn dac_enabled(&self) -> bool {
        self.initial_vol > 0 || self.add
    }
}

// ─── Channel 1: 矩形波 + Sweep ────────────────────────────────

struct Channel1 {
    // レジスタ
    nr10: u8, // Sweep
    nr11: u8, // Duty / Length load
    nr12: u8, // Envelope
    nr13: u8, // Freq low (write-only)
    nr14: u8, // Freq high + trigger + length enable

    // 内部状態
    enabled: bool,
    /// bit 2..0 = デューティ位相 (0..=7)、bit 7 = 出力ラッチ (0 or 1)。
    /// 出力ラッチは周波数タイマーが位相を進めたときだけ更新され、電源 ON 直後は 0 となる。
    duty_pos: u8,
    duty_mask: u8,
    freq_timer: u16,
    period: u16,
    out: u32,

    // サブコンポーネント
    length: LengthCounter,
    envelope: VolumeEnvelope,

    // Sweep
    sweep_timer: u8,
    sweep_enabled: bool,
    sweep_shadow: u16, // 周波数シャドウレジスタ
    sweep_negate_used: bool,
    /// Sweep クロックによるオーバーフロー無効化までの残り通常 M-cycle 数（0 = 待機なし）。
    /// 実機では DIV-APU の Sweep クロックから 1 M-cycle 遅れてオーバーフローが反映される。
    sweep_overflow_delay: u8,
}

impl Channel1 {
    fn new() -> Self {
        Self {
            nr10: 0,
            nr11: 0,
            nr12: 0,
            nr13: 0,
            nr14: 0,
            enabled: false,
            duty_pos: 0,
            duty_mask: DUTY_MASKS[0],
            freq_timer: 0,
            period: 2048,
            out: 0,
            length: LengthCounter::new(64),
            envelope: VolumeEnvelope::new(),
            sweep_timer: 0,
            sweep_enabled: false,
            sweep_shadow: 0,
            sweep_negate_used: false,
            sweep_overflow_delay: 0,
        }
    }

    #[inline(always)]
    fn freq_val(&self) -> u16 {
        self.nr13 as u16 | ((self.nr14 as u16 & 0x07) << 8)
    }

    #[inline(always)]
    fn set_freq(&mut self, freq: u16) {
        self.nr13 = freq as u8;
        self.nr14 = (self.nr14 & 0xF8) | ((freq >> 8) as u8 & 0x07);
        self.period = 2048 - freq;
    }

    #[inline(always)]
    fn update_out(&mut self) {
        self.out = if self.enabled && (self.duty_pos & 0x80) != 0 {
            self.envelope.current_vol as u32
        } else {
            0
        };
    }

    /// M-cycle ごとに周波数タイマーを進める。出力キャッシュが変化したら true を返す。
    #[inline(always)]
    fn tick(&mut self) -> bool {
        // 停止中は duty_pos を進めない。trigger() は duty_pos をリセットしないため、
        // ここで進めると停止中チャンネルを丸ごと飛ばす advance() と再発音時の位相がずれる。
        if !self.enabled {
            return false;
        }
        if self.sweep_overflow_delay > 0 {
            self.sweep_overflow_delay -= 1;
            if self.sweep_overflow_delay == 0 {
                self.enabled = false;
                let changed = self.out != 0;
                self.out = 0;
                return changed;
            }
        }
        if self.freq_timer > 1 {
            self.freq_timer -= 1;
            return false;
        }
        self.freq_timer = self.period;
        let pos = (self.duty_pos + 1) & 7;
        let high = (self.duty_mask >> pos) & 1;
        self.duty_pos = pos | (high << 7);
        let new_out = if high != 0 {
            self.envelope.current_vol as u32
        } else {
            0
        };
        if new_out != self.out {
            self.out = new_out;
            return true;
        }
        false
    }

    /// Trigger (NR14 bit7 書き込み)
    fn trigger(&mut self, next_is_envelope: bool, sweep_clocked_soon: bool) {
        self.enabled = self.envelope.dac_enabled();
        self.sweep_overflow_delay = 0;
        // 実機のトリガー後の初回ステップ遅延（+1 M-cycle）と、同一 M-cycle 末尾で tick が走る分（+1）を合わせて +2
        self.freq_timer = self.period + 2;
        self.envelope.reload(next_is_envelope);
        // Sweep 初期化
        self.sweep_shadow = self.freq_val();
        let sweep_pace = (self.nr10 >> 4) & 0x07;
        let sweep_step = self.nr10 & 0x07;
        let base = if sweep_pace == 0 { 8 } else { sweep_pace };
        // 実機では同じ M-cycle 前半の Sweep クロックより後に NR14 書き込みが走り、
        // CGB ではさらに 1 M-cycle 前のトリガーでもリスタートホールドにより次エッジの減算が抑止される。
        // 該当する Sweep クロック 1 回分の減算を +1 で相殺する。
        self.sweep_timer = base + sweep_clocked_soon as u8;
        self.sweep_enabled = sweep_pace > 0 || sweep_step > 0;
        self.sweep_negate_used = false;
        // Sweep step != 0 なら即座にオーバーフローチェック
        if sweep_step > 0 {
            self.sweep_calc_and_check();
        }
        self.update_out();
    }

    /// Sweep 計算。オーバーフロー（> 2047）なら false を返す。
    fn sweep_calc_and_check(&mut self) -> bool {
        let step = self.nr10 & 0x07;
        let negate = self.nr10 & 0x08 != 0;
        let delta = self.sweep_shadow >> step;
        let new_freq = if negate {
            self.sweep_negate_used = true;
            self.sweep_shadow.wrapping_sub(delta)
        } else {
            self.sweep_shadow + delta
        };
        if new_freq > 2047 {
            self.enabled = false;
            self.out = 0;
            return false;
        }
        true
    }

    /// Sweep クロック（Frame Sequencer Step 2, 6 で呼ぶ）
    fn clock_sweep(&mut self) {
        if self.sweep_timer > 0 {
            self.sweep_timer -= 1;
        }
        if self.sweep_timer == 0 {
            let sweep_pace = (self.nr10 >> 4) & 0x07;
            self.sweep_timer = if sweep_pace == 0 { 8 } else { sweep_pace };
            if self.sweep_enabled && sweep_pace > 0 {
                let step = self.nr10 & 0x07;
                let negate = self.nr10 & 0x08 != 0;
                let delta = self.sweep_shadow >> step;
                let new_freq = if negate {
                    self.sweep_negate_used = true;
                    self.sweep_shadow.wrapping_sub(delta)
                } else {
                    self.sweep_shadow + delta
                };
                if new_freq > 2047 {
                    // 実機の Sweep 計算遅延（+1 M-cycle）と同一 M-cycle 末尾の tick 分（+1）を合わせて 2
                    if self.enabled && self.sweep_overflow_delay == 0 {
                        self.sweep_overflow_delay = 2;
                    }
                    return;
                }
                if step > 0 {
                    self.sweep_shadow = new_freq;
                    self.set_freq(new_freq);
                    // 再オーバーフローチェック
                    let delta2 = self.sweep_shadow >> step;
                    let new_freq2 = if negate {
                        self.sweep_negate_used = true;
                        self.sweep_shadow.wrapping_sub(delta2)
                    } else {
                        self.sweep_shadow + delta2
                    };
                    if new_freq2 > 2047 && self.enabled && self.sweep_overflow_delay == 0 {
                        self.sweep_overflow_delay = 2;
                    }
                }
            }
        }
    }

    /// Length カウンターのクロック（Frame Sequencer Step 0,2,4,6 で呼ぶ）
    fn clock_length(&mut self) {
        if self.length.clock() {
            self.enabled = false;
            self.sweep_overflow_delay = 0;
            self.out = 0;
        }
    }

    fn write(
        &mut self,
        addr: u16,
        val: u8,
        extra_length_clock: bool,
        next_is_envelope: bool,
        sweep_clocked_soon: bool,
    ) {
        match addr {
            0xFF10 => {
                // 減算スイープ計算後に negate ビットをクリアすると即座にチャンネル無効化（実機仕様）
                if self.sweep_negate_used && (val & 0x08 == 0) {
                    self.enabled = false;
                    self.sweep_overflow_delay = 0;
                }
                self.nr10 = val & 0x7F;
            }
            0xFF11 => {
                self.nr11 = val;
                self.duty_mask = DUTY_MASKS[(val >> 6) as usize];
                self.length.load(val & 0x3F);
            }
            0xFF12 => {
                self.nr12 = val;
                self.envelope.initial_vol = val >> 4;
                self.envelope.add = val & 0x08 != 0;
                self.envelope.pace = val & 0x07;
                if !self.envelope.dac_enabled() {
                    self.enabled = false;
                    self.sweep_overflow_delay = 0;
                }
            }
            0xFF13 => {
                self.nr13 = val;
                self.period = 2048 - self.freq_val();
            }
            0xFF14 => {
                self.nr14 = val;
                self.period = 2048 - self.freq_val();
                if self.length.write_control(val, extra_length_clock) {
                    self.enabled = false;
                    self.sweep_overflow_delay = 0;
                }
                if val & 0x80 != 0 {
                    self.trigger(next_is_envelope, sweep_clocked_soon);
                }
            }
            _ => {}
        }
        self.update_out();
    }

    fn read(&self, addr: u16) -> u8 {
        match addr {
            0xFF10 => self.nr10 | 0x80,
            0xFF11 => self.nr11 | 0x3F,
            0xFF12 => self.nr12,
            0xFF13 => 0xFF, // 書き込み専用
            0xFF14 => self.nr14 | 0xBF,
            _ => 0xFF,
        }
    }

    fn reset(&mut self) {
        self.nr10 = 0; self.nr11 = 0; self.nr12 = 0; self.nr13 = 0; self.nr14 = 0;
        self.enabled = false;
        self.duty_pos = 0; self.duty_mask = DUTY_MASKS[0]; self.freq_timer = 0;
        self.period = 2048; self.out = 0;
        self.length = LengthCounter::new(64);
        self.envelope = VolumeEnvelope::new();
        self.sweep_timer = 0; self.sweep_enabled = false; self.sweep_shadow = 0;
        self.sweep_negate_used = false;
        self.sweep_overflow_delay = 0;
    }
}

// ─── Channel 2: 矩形波（Sweep なし）─────────────────────────────

struct Channel2 {
    nr21: u8,
    nr22: u8,
    nr23: u8,
    nr24: u8,
    enabled: bool,
    /// bit 2..0 = デューティ位相 (0..=7)、bit 7 = 出力ラッチ (0 or 1)
    duty_pos: u8,
    duty_mask: u8,
    freq_timer: u16,
    period: u16,
    out: u32,
    length: LengthCounter,
    envelope: VolumeEnvelope,
}

impl Channel2 {
    fn new() -> Self {
        Self {
            nr21: 0, nr22: 0, nr23: 0, nr24: 0,
            enabled: false, duty_pos: 0, duty_mask: DUTY_MASKS[0],
            freq_timer: 0, period: 2048, out: 0,
            length: LengthCounter::new(64),
            envelope: VolumeEnvelope::new(),
        }
    }

    #[inline(always)]
    fn freq_val(&self) -> u16 {
        self.nr23 as u16 | ((self.nr24 as u16 & 0x07) << 8)
    }

    #[inline(always)]
    fn update_out(&mut self) {
        self.out = if self.enabled && (self.duty_pos & 0x80) != 0 {
            self.envelope.current_vol as u32
        } else {
            0
        };
    }

    #[inline(always)]
    fn tick(&mut self) -> bool {
        // 停止中は duty_pos を進めない。trigger() は duty_pos をリセットしないため、
        // ここで進めると停止中チャンネルを丸ごと飛ばす advance() と再発音時の位相がずれる。
        if !self.enabled {
            return false;
        }
        if self.freq_timer > 1 {
            self.freq_timer -= 1;
            return false;
        }
        self.freq_timer = self.period;
        let pos = (self.duty_pos + 1) & 7;
        let high = (self.duty_mask >> pos) & 1;
        self.duty_pos = pos | (high << 7);
        let new_out = if high != 0 {
            self.envelope.current_vol as u32
        } else {
            0
        };
        if new_out != self.out {
            self.out = new_out;
            return true;
        }
        false
    }

    fn trigger(&mut self, next_is_envelope: bool) {
        self.enabled = self.envelope.dac_enabled();
        self.freq_timer = self.period + 2;
        self.envelope.reload(next_is_envelope);
        self.update_out();
    }

    fn clock_length(&mut self) {
        if self.length.clock() {
            self.enabled = false;
            self.out = 0;
        }
    }

    fn write(&mut self, addr: u16, val: u8, extra_length_clock: bool, next_is_envelope: bool) {
        match addr {
            0xFF16 => {
                self.nr21 = val;
                self.duty_mask = DUTY_MASKS[(val >> 6) as usize];
                self.length.load(val & 0x3F);
            }
            0xFF17 => {
                self.nr22 = val;
                self.envelope.initial_vol = val >> 4;
                self.envelope.add = val & 0x08 != 0;
                self.envelope.pace = val & 0x07;
                if !self.envelope.dac_enabled() {
                    self.enabled = false;
                }
            }
            0xFF18 => {
                self.nr23 = val;
                self.period = 2048 - self.freq_val();
            }
            0xFF19 => {
                self.nr24 = val;
                self.period = 2048 - self.freq_val();
                if self.length.write_control(val, extra_length_clock) {
                    self.enabled = false;
                }
                if val & 0x80 != 0 {
                    self.trigger(next_is_envelope);
                }
            }
            _ => {}
        }
        self.update_out();
    }

    fn read(&self, addr: u16) -> u8 {
        match addr {
            0xFF16 => self.nr21 | 0x3F,
            0xFF17 => self.nr22,
            0xFF18 => 0xFF,
            0xFF19 => self.nr24 | 0xBF,
            _ => 0xFF,
        }
    }

    fn reset(&mut self) {
        self.nr21 = 0; self.nr22 = 0; self.nr23 = 0; self.nr24 = 0;
        self.enabled = false; self.duty_pos = 0; self.duty_mask = DUTY_MASKS[0];
        self.freq_timer = 0; self.period = 2048; self.out = 0;
        self.length = LengthCounter::new(64);
        self.envelope = VolumeEnvelope::new();
    }
}

// ─── Channel 3: Wave RAM ─────────────────────────────────────

struct Channel3 {
    nr30: u8,
    nr31: u8,
    nr32: u8,
    nr33: u8,
    nr34: u8,
    enabled: bool,
    wave_pos: u8, // 0-31
    /// 直前の M-cycle 後半（実機の CPU アクセスと重なる 2 T-cycle）に Wave RAM を読んだか。
    /// DMG では CH3 有効中の Wave RAM 読み書きがこのタイミングでのみ成立する。
    wave_just_read: bool,
    vol_shift: u8, // 4=mute, 0=100%, 1=50%, 2=25%
    freq_timer: u16,
    period: u16,
    out: u32,
    length: LengthCounter,
    wave_ram: [u8; 16], // 0xFF30-0xFF3F: 32個の4ビットサンプル
    /// `wave_ram` の各ニブルへ `vol_shift` を適用した 32 要素展開キャッシュ（毎 tick の分岐・シフト排除）
    wave_out: [u8; 32],
}

impl Channel3 {
    fn new() -> Self {
        Self {
            nr30: 0, nr31: 0, nr32: 0, nr33: 0, nr34: 0,
            enabled: false, wave_pos: 0, wave_just_read: false, vol_shift: 4,
            freq_timer: 0, period: 2048, out: 0,
            length: LengthCounter::new(256),
            wave_ram: [0; 16],
            wave_out: [0; 32],
        }
    }

    #[inline(always)]
    fn freq_val(&self) -> u16 {
        self.nr33 as u16 | ((self.nr34 as u16 & 0x07) << 8)
    }

    #[inline(always)]
    fn dac_enabled(&self) -> bool {
        self.nr30 & 0x80 != 0
    }

    fn rebuild_wave_out(&mut self) {
        let shift = self.vol_shift;
        for i in 0..16 {
            let b = self.wave_ram[i];
            self.wave_out[i * 2] = (b >> 4) >> shift;
            self.wave_out[i * 2 + 1] = (b & 0x0F) >> shift;
        }
    }

    #[inline(always)]
    fn calc_out_enabled(&self) -> u32 {
        self.wave_out[(self.wave_pos & 31) as usize] as u32
    }

    #[inline(always)]
    fn update_out(&mut self) {
        self.out = if self.enabled { self.calc_out_enabled() } else { 0 };
    }

    #[inline(always)]
    fn tick(&mut self) -> bool {
        self.wave_just_read = false;
        if !self.enabled {
            return false;
        }
        // CH3 の周期は (2048 - freq_val) * 2 T-cycles。
        // 1 M-cycle = 4 T-cycles なので、1 M-cycle あたり 2 回 (各 2 T-cycles) 進めることで
        // 実機と同じ周波数 (65,536 / (2048 - freq_val) Hz) を再現する。
        if self.freq_timer > 2 {
            self.freq_timer -= 2;
            return false;
        }
        let mut stepped = false;
        for i in 0..2 {
            if self.freq_timer > 0 {
                self.freq_timer -= 1;
            }
            if self.freq_timer == 0 {
                self.freq_timer = self.period;
                self.wave_pos = (self.wave_pos + 1) & 31;
                stepped = true;
                if i == 1 {
                    self.wave_just_read = true;
                }
            }
        }
        if stepped {
            let new_out = self.calc_out_enabled();
            if new_out != self.out {
                self.out = new_out;
                return true;
            }
        }
        false
    }

    /// DMG で CH3 動作中に Wave RAM 読み出しと重なって再トリガーしたときの Wave RAM 破損を再現する。
    /// 参照バイトが 0..4 なら先頭 1 バイトをそのバイトで上書きし、4..16 なら属する 4 バイト境界ブロックを先頭 4 バイトへコピーする。
    fn corrupt_wave_ram(&mut self, pos: u8) {
        let byte_idx = (pos >> 1) as usize;
        if byte_idx < 4 {
            self.wave_ram[0] = self.wave_ram[byte_idx];
        } else {
            let base = byte_idx & !3;
            self.wave_ram.copy_within(base..base + 4, 0);
        }
        self.rebuild_wave_out();
    }

    fn trigger(&mut self, cgb_mode: bool) {
        // DMG では、CH3 が有効で次の 2 T-cycle に Wave RAM を読むタイミングで再トリガーすると Wave RAM が破損する
        if !cgb_mode && self.enabled && self.freq_timer == 1 {
            let next_pos = (self.wave_pos + 1) & 31;
            self.corrupt_wave_ram(next_pos);
        }
        self.enabled = self.dac_enabled();
        // 実機ではトリガーから最初のサンプルを読むまでに 6 T-cycle 余分にかかる
        self.freq_timer = self.period + 3;
        self.wave_pos = 0;
        self.wave_just_read = false;
        self.update_out();
    }

    fn clock_length(&mut self) {
        if self.length.clock() {
            self.enabled = false;
            self.out = 0;
        }
    }

    fn write(&mut self, addr: u16, val: u8, extra_length_clock: bool, cgb_mode: bool) {
        match addr {
            0xFF1A => {
                self.nr30 = val & 0x80;
                if !self.dac_enabled() {
                    self.enabled = false;
                }
            }
            0xFF1B => {
                self.nr31 = val;
                self.length.load(val);
            }
            0xFF1C => {
                self.nr32 = val & 0x60;
                self.vol_shift = match (val >> 5) & 0x03 {
                    0 => 4,
                    1 => 0,
                    2 => 1,
                    _ => 2,
                };
                self.rebuild_wave_out();
            }
            0xFF1D => {
                self.nr33 = val;
                self.period = 2048 - self.freq_val();
            }
            0xFF1E => {
                self.nr34 = val;
                self.period = 2048 - self.freq_val();
                if self.length.write_control(val, extra_length_clock) {
                    self.enabled = false;
                }
                if val & 0x80 != 0 {
                    self.trigger(cgb_mode);
                }
            }
            0xFF30..=0xFF3F => {
                // CH3 有効時: wave_pos/2 のバイトにアクセスが向く。
                // DMG では CH3 が Wave RAM を読んだ直後のサイクルのみ書き込みが通り、それ以外は無視される。
                let idx = if self.enabled {
                    if !cgb_mode && !self.wave_just_read {
                        return;
                    }
                    (self.wave_pos >> 1) as usize
                } else {
                    (addr - 0xFF30) as usize
                };
                self.wave_ram[idx] = val;
                let shift = self.vol_shift;
                self.wave_out[idx * 2] = (val >> 4) >> shift;
                self.wave_out[idx * 2 + 1] = (val & 0x0F) >> shift;
            }
            _ => {}
        }
        self.update_out();
    }

    fn read(&self, addr: u16, cgb_mode: bool) -> u8 {
        match addr {
            0xFF1A => self.nr30 | 0x7F,
            0xFF1B => 0xFF, // 書き込み専用
            0xFF1C => self.nr32 | 0x9F,
            0xFF1D => 0xFF,
            0xFF1E => self.nr34 | 0xBF,
            0xFF30..=0xFF3F => {
                if self.enabled {
                    if cgb_mode || self.wave_just_read {
                        self.wave_ram[(self.wave_pos >> 1) as usize]
                    } else {
                        0xFF
                    }
                } else {
                    self.wave_ram[(addr - 0xFF30) as usize]
                }
            }
            _ => 0xFF,
        }
    }

    fn reset(&mut self) {
        self.nr30 = 0; self.nr31 = 0; self.nr32 = 0; self.nr33 = 0; self.nr34 = 0;
        self.enabled = false; self.wave_pos = 0; self.wave_just_read = false; self.vol_shift = 4;
        self.freq_timer = 0; self.period = 2048; self.out = 0;
        self.length = LengthCounter::new(256);
        self.wave_out = [0; 32];
        // Wave RAM はリセットしない（電源 OFF でも保持）
    }
}

// ─── Channel 4: ノイズ (LFSR) ────────────────────────────────

struct Channel4 {
    nr41: u8,
    nr42: u8,
    nr43: u8,
    nr44: u8,
    enabled: bool,
    lfsr: u16, // 15ビット
    freq_timer: u32,
    period: u32,
    out: u32,
    length: LengthCounter,
    envelope: VolumeEnvelope,
}

impl Channel4 {
    fn new() -> Self {
        Self {
            nr41: 0, nr42: 0, nr43: 0, nr44: 0,
            enabled: false, lfsr: 0x7FFF, freq_timer: 0, period: 2, out: 0,
            length: LengthCounter::new(64),
            envelope: VolumeEnvelope::new(),
        }
    }

    fn calc_timer_period(nr43: u8) -> u32 {
        // T-cycle 単位では (r==0 ? 8 : r*16) << s。
        // tick() は M-cycle (4 T-cycles) ごとに呼ばれるため 1/4 した値を返す。
        let divisor_code = nr43 & 0x07;
        let clock_shift = (nr43 >> 4) as u32;
        let divisor: u32 = if divisor_code == 0 { 2 } else { divisor_code as u32 * 4 };
        divisor << clock_shift
    }

    #[inline(always)]
    fn update_out(&mut self) {
        if !self.enabled || (self.lfsr & 1) != 0 {
            self.out = 0;
        } else {
            self.out = self.envelope.current_vol as u32;
        }
    }

    #[inline(always)]
    fn tick(&mut self) -> bool {
        // clock_shift が 14 または 15 のときは LFSR はクロックされない（実機仕様）
        if (self.nr43 >> 4) >= 14 {
            return false;
        }
        if self.freq_timer > 1 {
            self.freq_timer -= 1;
            return false;
        }
        self.freq_timer = self.period;
        // LFSR: XOR bit0 と bit1
        let xor_bit = (self.lfsr & 1) ^ ((self.lfsr >> 1) & 1);
        self.lfsr >>= 1;
        self.lfsr |= xor_bit << 14;
        // 7ビットモード
        if self.nr43 & 0x08 != 0 {
            self.lfsr = (self.lfsr & !0x40) | (xor_bit << 6);
        }
        if !self.enabled {
            return false;
        }
        let new_out = if (self.lfsr & 1) == 0 {
            self.envelope.current_vol as u32
        } else {
            0
        };
        if new_out != self.out {
            self.out = new_out;
            return true;
        }
        false
    }

    fn trigger(&mut self, next_is_envelope: bool) {
        self.enabled = self.envelope.dac_enabled();
        self.lfsr = 0x7FFF;
        self.freq_timer = self.period;
        self.envelope.reload(next_is_envelope);
        self.update_out();
    }

    fn clock_length(&mut self) {
        if self.length.clock() {
            self.enabled = false;
            self.out = 0;
        }
    }

    fn write(&mut self, addr: u16, val: u8, extra_length_clock: bool, next_is_envelope: bool) {
        match addr {
            0xFF20 => {
                self.nr41 = val & 0x3F;
                self.length.load(val & 0x3F);
            }
            0xFF21 => {
                self.nr42 = val;
                self.envelope.initial_vol = val >> 4;
                self.envelope.add = val & 0x08 != 0;
                self.envelope.pace = val & 0x07;
                if !self.envelope.dac_enabled() {
                    self.enabled = false;
                }
            }
            0xFF22 => {
                self.nr43 = val;
                self.period = Self::calc_timer_period(val);
            }
            0xFF23 => {
                self.nr44 = val;
                if self.length.write_control(val, extra_length_clock) {
                    self.enabled = false;
                }
                if val & 0x80 != 0 {
                    self.trigger(next_is_envelope);
                }
            }
            _ => {}
        }
        self.update_out();
    }

    fn read(&self, addr: u16) -> u8 {
        match addr {
            0xFF20 => 0xFF,
            0xFF21 => self.nr42,
            0xFF22 => self.nr43,
            0xFF23 => self.nr44 | 0xBF,
            _ => 0xFF,
        }
    }

    fn reset(&mut self) {
        self.nr41 = 0; self.nr42 = 0; self.nr43 = 0; self.nr44 = 0;
        self.enabled = false; self.lfsr = 0x7FFF; self.freq_timer = 0;
        self.period = 2; self.out = 0;
        self.length = LengthCounter::new(64);
        self.envelope = VolumeEnvelope::new();
    }
}

// ─── APU メイン構造体 ─────────────────────────────────────────

pub struct Apu {
    ch1: Channel1,
    ch2: Channel2,
    ch3: Channel3,
    ch4: Channel4,

    nr50: u8, // マスターボリューム / VIN (0xFF24)
    nr51: u8, // チャンネルパンニング (0xFF25)
    /// NR50/NR51 から事前計算したチャンネル別 L/R ゲイン（下位16bit=L, 上位16bit=R、各 0..=7）
    gain_lr: [u32; 4],

    powered: bool, // NR52 bit7
    /// CGB として動作しているか（電源 OFF 時の Length カウンターの扱いが違う）
    pub cgb_mode: bool,

    // Frame Sequencer（DIV の bit 4 / 倍速 bit 5 立ち下がりエッジで外部から進める）
    fs_step: u8,

    // サンプリング（分数カウンタ方式）
    /// 次のサンプル境界に到達した時点の分数カウンタ値 (0..SAMPLE_RATE)。
    /// `sample_rem` の減算中は不変なため、サンプル境界以外での更新や乗算が不要になる。
    sample_next_frac: u32,
    /// 次のサンプル送出までの残り通常 M-cycle 数 (常に 1..=24。除算なしでイベント境界を算出)
    sample_rem: u32,

    // ダウンサンプリング用のボックスフィルタ累積（下位16bit=L, 上位16bit=R）。
    // 1 サンプルは最大 24 M-cycle、1 M-cycle の出力は最大 420 なので累積値は最大 10,080 < 65,536。
    // 下位から上位へ桁上げしないため、1 本の u32 で左右同時に乗算・積算できる。
    acc_lr: u32,
    acc_n: u32,
    /// 現在のステレオ出力キャッシュ（下位16bit=L, 上位16bit=R、各 0..=420）
    cur_lr: u32,
}

/// [`Apu::advance`] の間だけ使う、各チャンネルタイマーの次回発火時刻（ループ開始からの M-cycle 数）。
/// 停止中チャンネルは [`IDLE`] とし、有効判定なしで一律に最小値・一致比較できるようにする。
struct EventTimers {
    ch1: u32,
    ch2: u32,
    ch3: u32,
    /// CH3 のタイマーは半 M-cycle 単位なので、`ch3` へ切り上げた端数 (0/1) を別に持つ
    ch3_odd: u32,
    ch4: u32,
}

/// 1 回の `advance` では届かない発火時刻。
const IDLE: u32 = 1 << 30;

impl Apu {
    pub fn new() -> Self {
        Self {
            ch1: Channel1::new(),
            ch2: Channel2::new(),
            ch3: Channel3::new(),
            ch4: Channel4::new(),
            nr50: 0,
            nr51: 0,
            gain_lr: [0; 4],
            powered: false,
            cgb_mode: false,
            fs_step: 0,
            sample_next_frac: Self::STEP24_ADD,
            sample_rem: 24,
            acc_lr: 0,
            acc_n: 0,
            cur_lr: 0,
        }
    }

    fn update_gains(&mut self) {
        // NR50: bits 6-4 = 左ボリューム(0-7), bits 2-0 = 右ボリューム(0-7)
        // NR51: bit7..4 = CH4..1 左, bit3..0 = CH4..1 右
        let lv = ((self.nr50 >> 4) & 0x07) as u32;
        let rv = (self.nr50 & 0x07) as u32;
        let nr51 = self.nr51;
        for i in 0..4 {
            let l = if (nr51 & (0x10 << i)) != 0 { lv } else { 0 };
            let r = if (nr51 & (0x01 << i)) != 0 { rv } else { 0 };
            self.gain_lr[i] = l | (r << 16);
        }
    }

    #[inline(always)]
    fn refresh_mix(&mut self) {
        let c1 = self.ch1.out;
        let c2 = self.ch2.out;
        let c3 = self.ch3.out;
        let c4 = self.ch4.out;
        self.cur_lr = c1 * self.gain_lr[0]
            + c2 * self.gain_lr[1]
            + c3 * self.gain_lr[2]
            + c4 * self.gain_lr[3];
    }

    /// 1_048_576 - 23 * 44_100 = 34_276: ラップ直後の sample_frac がこれ以上なら次サンプルは 23 サイクル後。
    const STEP23_SUB: u32 = CPU_M_CYCLES_PER_SEC - 23 * SAMPLE_RATE;
    /// 24 * 44_100 - 1_048_576 = 9_824: 24 サイクル後のラップ時加算値。
    const STEP24_ADD: u32 = 24 * SAMPLE_RATE - CPU_M_CYCLES_PER_SEC;

    #[cfg(test)]
    #[inline(always)]
    fn next_sample_rem(sample_frac: u32) -> u32 {
        // 1_048_576 / 44_100 = 23.777... → ラップ直後は必ず 23 または 24 サイクル後
        if sample_frac >= Self::STEP23_SUB {
            23
        } else {
            24
        }
    }

    /// サンプル境界到達時に次のサンプル境界までの M-cycle 数 (23/24) を返し、`next_frac` を次の境界値へ進める。
    #[inline(always)]
    fn step_sample_boundary(next_frac: &mut u32) -> u32 {
        let f = *next_frac;
        if f >= Self::STEP23_SUB {
            *next_frac = f - Self::STEP23_SUB;
            23
        } else {
            *next_frac = f + Self::STEP24_ADD;
            24
        }
    }

    /// `x / 44_100` を乗算シフトのみで厳密計算する (`0 <= x <= 1_092_675` で全値一致)。
    /// `ceil(2^36 / 44_100) = 1_558_265`。
    #[inline(always)]
    const fn div_44100(x: u32) -> u32 {
        (((x as u64) * 1_558_265) >> 36) as u32
    }

    /// ラップ直後 (`sample_frac < SAMPLE_RATE`) から `rem` M-cycle 進めたときの
    /// `(生成サンプル数, 新 sample_frac, 新 sample_rem, 最終サンプル境界後の残りサイクル)`
    /// を O(1)・除算なしで厳密計算する（`CPU_M_CYCLES_PER_SEC == 1 << 20` を活用）。
    #[inline(always)]
    fn advance_sample_span(sample_frac: u32, rem: u32) -> (u32, u32, u32, u32) {
        let total = (sample_frac as u64) + (SAMPLE_RATE as u64) * (rem as u64);
        let count = (total >> 20) as u32;
        let new_frac = (total as u32) & (CPU_M_CYCLES_PER_SEC - 1);
        let rem_left = Self::div_44100(new_frac);
        let new_rem = Self::div_44100(CPU_M_CYCLES_PER_SEC - new_frac + (SAMPLE_RATE - 1));
        (count, new_frac, new_rem, rem_left)
    }

    #[cold]
    #[inline(never)]
    fn advance_sample_span_next(cur_frac: u32, rem: u32) -> (u32, u32, u32, u32) {
        let (count, mid_frac, new_rem, rem_left) = Self::advance_sample_span(cur_frac, rem);
        let new_next_frac = mid_frac + SAMPLE_RATE * new_rem - CPU_M_CYCLES_PER_SEC;
        (count, new_next_frac, new_rem, rem_left)
    }

    #[cold]
    #[inline(never)]
    fn advance_powered_off<A: AudioSink>(&mut self, mut n: u32, audio: &mut A) {
        self.ch3.wave_just_read = false;
        self.acc_lr = 0;
        self.acc_n = 0;
        let sample_rem = self.sample_rem;
        if n < sample_rem {
            self.sample_rem = sample_rem - n;
            return;
        }
        n -= sample_rem;
        let wrapped = self.sample_next_frac;
        let (extra, new_next_frac, new_rem, _) = Self::advance_sample_span_next(wrapped, n);
        self.sample_next_frac = new_next_frac;
        self.sample_rem = new_rem;
        audio.push_raw_const(0, 0, 1 + extra);
    }

    #[cold]
    #[inline(never)]
    fn advance_silent<A: AudioSink>(&mut self, mut n: u32, audio: &mut A) {
        self.ch3.wave_just_read = false;

        let sample_rem = self.sample_rem;
        if n < sample_rem {
            self.acc_n += n;
            self.sample_rem = sample_rem - n;
            return;
        }
        n -= sample_rem;
        let wrapped = self.sample_next_frac;
        let first_acc_n = self.acc_n + sample_rem;

        let mut zero_count = 0u32;
        if self.acc_lr != 0 {
            audio.push_raw(self.acc_lr & 0xFFFF, self.acc_lr >> 16, first_acc_n);
            self.acc_lr = 0;
        } else {
            zero_count = 1;
        }
        let (extra, new_next_frac, new_rem, rem_left) =
            Self::advance_sample_span_next(wrapped, n);
        zero_count += extra;
        self.acc_n = rem_left;
        self.sample_next_frac = new_next_frac;
        self.sample_rem = new_rem;
        if zero_count > 0 {
            audio.push_raw_const(0, 0, zero_count);
        }
    }

    #[cold]
    #[inline(never)]
    fn drain_sweep_delay<A: AudioSink>(&mut self, mut n: u32, audio: &mut A) -> u32 {
        while self.ch1.sweep_overflow_delay > 0 && n > 0 {
            if let Some((l, r, cnt)) = self.emulate_cycle_raw() {
                audio.push_raw(l, r, cnt);
            }
            n -= 1;
        }
        n
    }

    /// `n` 通常 M-cycle まとめて進め、生成されたサンプルを `audio` へ送出する。
    /// イベント（Frame Sequencer / 有効チャンネルのタイマー / サンプル境界）間を一括スキップすることで
    /// `emulate_cycle()` と 100% 同一の出力を保ちつつ呼び出しコストを大幅に削減する。
    pub fn advance<A: AudioSink>(&mut self, mut n: u32, audio: &mut A) {
        if n == 0 {
            return;
        }
        if !self.powered {
            self.advance_powered_off(n, audio);
            return;
        }

        // 全チャンネル無効（無音）時は O(1) 乗算シフト＋単発 `push_raw_const(0, 0, count)` で一括処理する。
        if !self.ch1.enabled && !self.ch2.enabled && !self.ch3.enabled && !self.ch4.enabled {
            self.advance_silent(n, audio);
            return;
        }

        // CH1 Sweep オーバーフローの遅延無効化が進行中（最大 2 M-cycle）なら 1 サイクルずつ消化する
        if self.ch1.sweep_overflow_delay > 0 {
            n = self.drain_sweep_delay(n, audio);
            if n == 0 {
                return;
            }
        }

        let mut t = self.load_timers();
        let mut next_frac = self.sample_next_frac;
        let mut sample_rem = self.sample_rem;
        let mut acc_lr = self.acc_lr;
        let mut acc_n = self.acc_n;
        let mut cur_lr = self.cur_lr;
        let end = n;
        let mut now = 0u32;
        self.ch3.wave_just_read = false;

        loop {
            // 次の発火サイクルの手前まで出力は一定。絶対時刻 `now` を使うことで
            // 各タイマーからの毎周回減算を省く。
            let next_ev = end.min(t.ch1.min(t.ch2).min(t.ch3).min(t.ch4));
            let mut rem = next_ev - now;
            if rem < sample_rem {
                acc_lr += cur_lr * rem;
                acc_n += rem;
                sample_rem -= rem;
            } else {
                acc_lr += cur_lr * sample_rem;
                acc_n += sample_rem;
                rem -= sample_rem;
                audio.push_raw(acc_lr & 0xFFFF, acc_lr >> 16, acc_n);

                if rem >= 46 && (A::BATCH_CONST_SAMPLES || cur_lr == 0) {
                    let (count, new_next_frac, new_rem, rem_left) =
                        Self::advance_sample_span_next(next_frac, rem);
                    audio.push_raw_const(cur_lr & 0xFFFF, cur_lr >> 16, count);
                    acc_lr = cur_lr * rem_left;
                    acc_n = rem_left;
                    next_frac = new_next_frac;
                    sample_rem = new_rem;
                } else {
                    let mut sr = Self::step_sample_boundary(&mut next_frac);
                    if rem < sr {
                        acc_lr = cur_lr * rem;
                        acc_n = rem;
                        sample_rem = sr - rem;
                    } else if A::BATCH_CONST_SAMPLES || cur_lr == 0 {
                        // rem < 46 かつ sr >= 23 なので残余は必ず 23 未満（追加サンプルはちょうど 1 回）
                        rem -= sr;
                        sr = Self::step_sample_boundary(&mut next_frac);
                        audio.push_raw_const(cur_lr & 0xFFFF, cur_lr >> 16, 1);
                        acc_lr = cur_lr * rem;
                        acc_n = rem;
                        sample_rem = sr - rem;
                    } else {
                        loop {
                            let s = sr;
                            rem -= s;
                            let prod = cur_lr * s;
                            audio.push_raw(prod & 0xFFFF, prod >> 16, s);
                            sr = Self::step_sample_boundary(&mut next_frac);
                            if rem < sr {
                                break;
                            }
                        }
                        acc_lr = cur_lr * rem;
                        acc_n = rem;
                        sample_rem = sr - rem;
                    }
                }
            }
            now = next_ev;
            if now == end {
                break;
            }

            // 発火処理: 4ch タイマー。単一チャンネルの出力変化は差分加算で mix を更新する。
            // 下位16bit(L)・上位16bit(R) とも結果は 0..=420 に収まるため、2の補数差分との
            // wrapping_mul / wrapping_add で左右を 1 演算で厳密に同時更新できる。
            if t.ch1 == now {
                let ch = &mut self.ch1;
                t.ch1 = now + ch.period as u32;
                let old = ch.duty_pos;
                let pos = (old + 1) & 7;
                let high = (ch.duty_mask >> pos) & 1;
                ch.duty_pos = pos | (high << 7);
                if (old >> 7) != high {
                    let vol = ch.envelope.current_vol as u32;
                    let delta = vol.wrapping_mul(self.gain_lr[0]);
                    if high != 0 {
                        ch.out = vol;
                        cur_lr = cur_lr.wrapping_add(delta);
                    } else {
                        ch.out = 0;
                        cur_lr = cur_lr.wrapping_sub(delta);
                    }
                }
            }
            if t.ch2 == now {
                let ch = &mut self.ch2;
                t.ch2 = now + ch.period as u32;
                let old = ch.duty_pos;
                let pos = (old + 1) & 7;
                let high = (ch.duty_mask >> pos) & 1;
                ch.duty_pos = pos | (high << 7);
                if (old >> 7) != high {
                    let vol = ch.envelope.current_vol as u32;
                    let delta = vol.wrapping_mul(self.gain_lr[1]);
                    if high != 0 {
                        ch.out = vol;
                        cur_lr = cur_lr.wrapping_add(delta);
                    } else {
                        ch.out = 0;
                        cur_lr = cur_lr.wrapping_sub(delta);
                    }
                }
            }
            if t.ch3 == now {
                let ch = &mut self.ch3;
                let period = ch.period as u32;
                let odd = t.ch3_odd;
                if end - now == 1 && (odd == 0 || period == 1) {
                    ch.wave_just_read = true;
                }
                let half = if period > 1 {
                    ch.wave_pos = (ch.wave_pos + 1) & 31;
                    period - odd
                } else {
                    ch.wave_pos = (ch.wave_pos + 1 + odd as u8) & 31;
                    1
                };
                t.ch3 = now + ((half + 1) >> 1);
                t.ch3_odd = half & 1;
                let out = ch.calc_out_enabled();
                if out != ch.out {
                    let delta = out.wrapping_sub(ch.out);
                    ch.out = out;
                    cur_lr = cur_lr.wrapping_add(delta.wrapping_mul(self.gain_lr[2]));
                }
            }
            if t.ch4 == now {
                let ch = &mut self.ch4;
                t.ch4 = now + ch.period;
                let old = ch.lfsr;
                let xor_bit = (old ^ (old >> 1)) & 1;
                let mut next = (old >> 1) | (xor_bit << 14);
                if ch.nr43 & 0x08 != 0 {
                    next = (next & !0x40) | (xor_bit << 6);
                }
                ch.lfsr = next;
                // シフト後の bit0 = old の bit1。xor_bit == 1 のときのみ出力ビットが反転する。
                if xor_bit != 0 {
                    let vol = ch.envelope.current_vol as u32;
                    let delta = vol.wrapping_mul(self.gain_lr[3]);
                    if next & 1 == 0 {
                        ch.out = vol;
                        cur_lr = cur_lr.wrapping_add(delta);
                    } else {
                        ch.out = 0;
                        cur_lr = cur_lr.wrapping_sub(delta);
                    }
                }
            }
        }

        self.store_timers(&t, end);
        self.cur_lr = cur_lr;
        self.sample_next_frac = next_frac;
        self.sample_rem = sample_rem;
        self.acc_lr = acc_lr;
        self.acc_n = acc_n;
    }

    /// 各チャンネルタイマーの次回発火時刻（ループ開始からの相対時刻で発火直前のサイクル数）を構築する。
    #[inline(always)]
    fn load_timers(&self) -> EventTimers {
        let on = |enabled: bool, cycles: u32| if enabled { cycles.max(1) - 1 } else { IDLE };
        EventTimers {
            ch1: on(self.ch1.enabled, self.ch1.freq_timer as u32),
            ch2: on(self.ch2.enabled, self.ch2.freq_timer as u32),
            ch3: on(self.ch3.enabled, (self.ch3.freq_timer as u32 + 1) >> 1),
            ch3_odd: self.ch3.freq_timer as u32 & 1,
            // clock_shift が 14 / 15 のときは LFSR がクロックされない
            ch4: on(self.ch4.enabled && (self.ch4.nr43 >> 4) < 14, self.ch4.freq_timer),
        }
    }

    #[inline(always)]
    fn store_timers(&mut self, t: &EventTimers, now: u32) {
        // 停止中チャンネルの値 (IDLE) は書き戻さない
        if t.ch1 < IDLE / 2 {
            self.ch1.freq_timer = (t.ch1 - now + 1) as u16;
        }
        if t.ch2 < IDLE / 2 {
            self.ch2.freq_timer = (t.ch2 - now + 1) as u16;
        }
        if t.ch3 < IDLE / 2 {
            self.ch3.freq_timer = ((t.ch3 - now + 1) * 2 - t.ch3_odd) as u16;
        }
        if t.ch4 < IDLE / 2 {
            self.ch4.freq_timer = t.ch4 - now + 1;
        }
    }

    /// 1 M-cycle 進め、サンプリングタイミングなら整数積算値 `(acc_l, acc_r, acc_n)` を返す。
    #[inline(always)]
    fn emulate_cycle_raw(&mut self) -> Option<(u32, u32, u32)> {
        if !self.powered {
            self.ch3.wave_just_read = false;
            // 無音サンプルでカウンタを回す
            self.acc_lr = 0;
            self.acc_n = 0;
            self.sample_rem -= 1;
            if self.sample_rem == 0 {
                self.sample_rem = Self::step_sample_boundary(&mut self.sample_next_frac);
                return Some((0, 0, 24));
            }
            return None;
        }

        // 1. 各チャンネルの周波数タイマーを進める（キャッシュ済み出力が変わった場合のみ dirty）
        let mut dirty = false;
        dirty |= self.ch1.tick();
        dirty |= self.ch2.tick();
        dirty |= self.ch3.tick();
        dirty |= self.ch4.tick();

        // 2. 出力が変化したサイクルだけステレオ合算を再計算し、毎サイクル整数積算
        if dirty {
            self.refresh_mix();
        }
        self.acc_lr += self.cur_lr;
        self.acc_n += 1;

        // 3. サンプリング判定: 前回サンプル以降の積算値を出力する
        //    cur_l / cur_r の最大値は 4ch(各0..15) * vol(0..7) = 420。
        self.sample_rem -= 1;
        if self.sample_rem == 0 {
            self.sample_rem = Self::step_sample_boundary(&mut self.sample_next_frac);
            let out = (self.acc_lr & 0xFFFF, self.acc_lr >> 16, self.acc_n);
            self.acc_lr = 0;
            self.acc_n = 0;
            return Some(out);
        }
        None
    }

    /// 1 M-cycle 進める。サンプリングタイミングなら `Some((left, right))` を返す。
    #[inline(always)]
    pub fn emulate_cycle(&mut self) -> Option<(f32, f32)> {
        let (acc_l, acc_r, acc_n) = self.emulate_cycle_raw()?;
        if acc_l == 0 && acc_r == 0 {
            return Some((0.0, 0.0));
        }
        let inv = match acc_n {
            23 => 1.0 / (840.0 * 23.0),
            24 => 1.0 / (840.0 * 24.0),
            n => 1.0 / (840.0 * n as f32),
        };
        Some((acc_l as f32 * inv, acc_r as f32 * inv))
    }

    /// 電源 ON 時に DIV-APU ビットが 1 だった場合の「初回イベントスキップ待ち」フラグ。
    const FS_SKIP: u8 = 0x80;
    /// 初回イベントをスキップ済みで、次のイベントから step 0 を実行する待ちフラグ。
    const FS_SKIPPED: u8 = 0x40;

    /// DIV-APU（DIV の bit 4、倍速時は bit 5 の立ち下がりエッジ）により Frame Sequencer を 1 ステップ進める。
    #[inline(never)]
    pub fn clock_frame_sequencer(&mut self) {
        if !self.powered {
            return;
        }
        if self.fs_step & Self::FS_SKIP != 0 {
            // DIV-APU ビットが 1 のときに電源 ON した直後の最初のイベントはスキップされる
            // （extra length clock 用の bit 0 は 1 のまま保つ）
            self.fs_step = Self::FS_SKIPPED | 1;
            return;
        }
        if self.fs_step & Self::FS_SKIPPED != 0 {
            self.fs_step = 0;
        }
        match self.fs_step {
            0 | 4 => {
                // Length カウンター
                self.ch1.clock_length();
                self.ch2.clock_length();
                self.ch3.clock_length();
                self.ch4.clock_length();
            }
            2 | 6 => {
                // Length カウンター + Sweep
                self.ch1.clock_length();
                self.ch2.clock_length();
                self.ch3.clock_length();
                self.ch4.clock_length();
                self.ch1.clock_sweep();
            }
            7 => {
                // Envelope
                self.ch1.envelope.clock();
                self.ch1.update_out();
                self.ch2.envelope.clock();
                self.ch2.update_out();
                self.ch4.envelope.clock();
                self.ch4.update_out();
            }
            _ => {}
        }
        self.fs_step = (self.fs_step + 1) & 7;
        self.refresh_mix();
    }

    pub fn read(&self, addr: u16) -> u8 {
        match addr {
            // CH1
            0xFF10 => self.ch1.read(addr),
            0xFF11 => self.ch1.read(addr),
            0xFF12 => self.ch1.read(addr),
            0xFF13 => 0xFF,
            0xFF14 => self.ch1.read(addr),
            // CH2
            0xFF15 => 0xFF, // 未使用
            0xFF16 => self.ch2.read(addr),
            0xFF17 => self.ch2.read(addr),
            0xFF18 => 0xFF,
            0xFF19 => self.ch2.read(addr),
            // CH3
            0xFF1A => self.ch3.read(addr, self.cgb_mode),
            0xFF1B => 0xFF,
            0xFF1C => self.ch3.read(addr, self.cgb_mode),
            0xFF1D => 0xFF,
            0xFF1E => self.ch3.read(addr, self.cgb_mode),
            // CH4
            0xFF1F => 0xFF, // 未使用
            0xFF20 => 0xFF,
            0xFF21 => self.ch4.read(addr),
            0xFF22 => self.ch4.read(addr),
            0xFF23 => self.ch4.read(addr),
            // マスター
            0xFF24 => self.nr50,
            0xFF25 => self.nr51,
            0xFF26 => {
                let powered_bit = if self.powered { 0x80 } else { 0x00 };
                let ch1_bit = if self.ch1.enabled { 0x01 } else { 0x00 };
                let ch2_bit = if self.ch2.enabled { 0x02 } else { 0x00 };
                let ch3_bit = if self.ch3.enabled { 0x04 } else { 0x00 };
                let ch4_bit = if self.ch4.enabled { 0x08 } else { 0x00 };
                powered_bit | ch1_bit | ch2_bit | ch3_bit | ch4_bit | 0x70
            }
            // Wave RAM
            0xFF30..=0xFF3F => self.ch3.read(addr, self.cgb_mode),
            _ => 0xFF,
        }
    }

    fn length_counters(&mut self) -> [&mut LengthCounter; 4] {
        [&mut self.ch1.length, &mut self.ch2.length, &mut self.ch3.length, &mut self.ch4.length]
    }

    /// NR52 (0xFF26) への書き込み。`div_apu_high` は現在の DIV-APU ビット（通常 DIV bit 4 / 倍速 bit 5）。
    pub fn write_nr52(&mut self, val: u8, div_apu_high: bool) {
        let was_powered = self.powered;
        self.powered = val & 0x80 != 0;
        if was_powered && !self.powered {
            // 電源 OFF: 0xFF10-0xFF25 をリセット
            let lengths = self.length_counters().map(|l| l.counter);
            self.ch1.reset();
            self.ch2.reset();
            self.ch3.reset();
            self.ch4.reset();
            if !self.cgb_mode {
                // DMG の Length カウンターは電源を切っても保持される
                for (l, counter) in self.length_counters().into_iter().zip(lengths) {
                    l.counter = counter;
                }
            }
            self.nr50 = 0;
            self.nr51 = 0;
            self.gain_lr = [0; 4];
            self.cur_lr = 0;
        } else if !was_powered && self.powered {
            // 電源 ON: 次のステップが 0 になるよう Frame Sequencer をリセット（DIV 位相は保持）。
            // ただし DIV-APU ビットが 1 の間に電源 ON すると最初のイベントがスキップされ、
            // その間の extra length clock も有効になる。
            self.fs_step = if div_apu_high { Self::FS_SKIP | 1 } else { 0 };
            self.update_gains();
            self.refresh_mix();
        }
    }

    /// Boot ROM 完了時点 (PC = 0x0100) の APU 状態を設定する。
    ///
    /// 実機の DMG / CGB Boot ROM は起動チャイムとして CH1 に
    /// `NR11 = 0x80` (Duty 50%)・`NR12 = 0xF3`・`NR13 = 0xC1`・`NR14 = 0x87` (freq = 0x7C1, period = 63, Length 無効)
    /// を書き込み、チャイム減衰後にゲームへ遷移する。
    /// この時点で CH1 は有効のまま音量が 0 まで減衰しており、CH2/CH3/CH4 は未使用のまま。
    pub fn apply_boot_state(&mut self, cgb_mode: bool) {
        self.cgb_mode = cgb_mode;
        // Boot ROM 完了時点で既に電源 ON 済みなので初回 DIV-APU スキップは起こさない
        self.write_nr52(0x80, false);
        self.write(0xFF25, 0xF3); // NR51
        self.write(0xFF24, 0x77); // NR50
        self.write(0xFF10, 0x80); // NR10
        self.write(0xFF11, 0x80); // NR11: Duty 50%, Length = 0 (読み出し時は | 0x3F で 0xBF)
        self.write(0xFF12, 0xF3); // NR12: Envelope 初期値 15, 減衰, pace 3
        self.write(0xFF13, 0xC1); // NR13: チャイム最終音 (freq = 0x7C1, period = 63)
        self.write(0xFF14, 0x87); // NR14: Trigger, Length 無効 (読み出し時は | 0xBF で 0xBF)
        // Boot ROM 待機中にエンベロープが減衰し切っている
        self.ch1.envelope.current_vol = 0;
        // 起動完了時点の CH1 波形位相・タイマー・Frame Sequencer ステップ（gambatte 検証 ROM に合わせた）
        if cgb_mode {
            self.ch1.duty_pos = 0x80 | 6;
            self.ch1.freq_timer = 37;
            self.fs_step = 0;
        } else {
            self.ch1.duty_pos = 2;
            self.ch1.freq_timer = 6;
            self.fs_step = 1;
        }
        self.ch1.update_out();
        self.refresh_mix();
    }

    pub fn write(&mut self, addr: u16, val: u8) {
        self.write_with_div_edge(addr, val, false, false);
    }

    /// APU レジスタへの書き込み。
    /// `div_apu_edge` はこの M-cycle 末尾、`div_apu_edge_next` は次の通常 M-cycle 末尾で
    /// DIV-APU 立ち下がりエッジが起きるとき true。
    pub fn write_with_div_edge(
        &mut self,
        addr: u16,
        val: u8,
        div_apu_edge: bool,
        div_apu_edge_next: bool,
    ) {
        // NR52 と Wave RAM は電源 OFF でも書き込み可
        match addr {
            0xFF26 => {
                self.write_nr52(val, false);
                return;
            }
            0xFF30..=0xFF3F => {
                self.ch3.write(addr, val, false, self.cgb_mode);
                if self.powered {
                    self.refresh_mix();
                }
                return;
            }
            _ => {}
        }

        if !self.powered {
            // 電源 OFF 中はほかへの書き込みを無視する。DMG だけは NRx1 の長さ設定が届く
            if !self.cgb_mode {
                match addr {
                    0xFF11 => self.ch1.length.load(val & 0x3F),
                    0xFF16 => self.ch2.length.load(val & 0x3F),
                    0xFF1B => self.ch3.length.load(val),
                    0xFF20 => self.ch4.length.load(val & 0x3F),
                    _ => {}
                }
            }
            return;
        }

        // Length をクロックするのは偶数ステップ、Envelope はステップ 7、Sweep はステップ 2・6。
        // 実機では CPU の書き込みは M-cycle 後半に起きるため、同じ M-cycle で DIV-APU 立ち下がりエッジが
        // 起きるときはエッジ処理後のステップでトリガーされたものとして扱う。
        // さらに CGB では CH1 のリスタートホールドが 1 M-cycle 長く、次の通常 M-cycle 末尾の Sweep クロックも
        // カウンタ減算が抑止される。
        let extra_length_clock = self.fs_step & 1 != 0;
        let next_is_envelope = self.fs_step == 7 || (div_apu_edge && self.fs_step == 6);
        let sweep_clocked_soon =
            (div_apu_edge || (self.cgb_mode && div_apu_edge_next))
                && (self.fs_step == 2 || self.fs_step == 6);
        match addr {
            0xFF10..=0xFF14 => self.ch1.write(
                addr,
                val,
                extra_length_clock,
                next_is_envelope,
                sweep_clocked_soon,
            ),
            0xFF15 => {}
            0xFF16..=0xFF19 => self.ch2.write(addr, val, extra_length_clock, next_is_envelope),
            0xFF1A..=0xFF1E => self.ch3.write(addr, val, extra_length_clock, self.cgb_mode),
            0xFF1F => {}
            0xFF20..=0xFF23 => self.ch4.write(addr, val, extra_length_clock, next_is_envelope),
            0xFF24 => {
                self.nr50 = val;
                self.update_gains();
            }
            0xFF25 => {
                self.nr51 = val;
                self.update_gains();
            }
            _ => return,
        }
        self.refresh_mix();
    }
}

#[cold]
#[inline(never)]
fn raw_acc_to_i16_slow<const VOL_PCT: u32>(acc: u32, n: u32) -> i16 {
    if acc == 0 || n == 0 {
        return 0;
    }
    let v = (acc as u64 * VOL_PCT as u64 * 32_767) / (84_000 * n as u64);
    v.min(32_767) as i16
}

/// APU の整数積算値 `(acc, acc_n)` を、浮動小数点を使わずに `i16` PCM サンプルへ直接変換する。
///
/// `VOL_PCT` は出力音量（0..=100、例: 20 = 0.2）。
/// 通常経路 (`acc_n == 23` / `24`) はコンパイル時定数 Q16 スケール係数との整数乗算＋シフト 1 回で完了する。
/// 従来式 `((acc / (840.0 * acc_n)) * (VOL_PCT / 100.0)).clamp(-1.0, 1.0) * 32767.0` と ±1 LSB 以内で一致する。
#[inline(always)]
pub fn raw_acc_to_i16<const VOL_PCT: u32>(acc: u32, acc_n: u32) -> i16 {
    const {
        assert!(VOL_PCT <= 100, "VOL_PCT must be <= 100");
    }
    let scale_23 = const { ((VOL_PCT as u64 * 32_767 * 65_536 + 42_000 * 23) / (84_000 * 23)) as u32 };
    let scale_24 = const { ((VOL_PCT as u64 * 32_767 * 65_536 + 42_000 * 24) / (84_000 * 24)) as u32 };
    let scale = if acc_n == 24 {
        scale_24
    } else if acc_n == 23 {
        scale_23
    } else {
        return raw_acc_to_i16_slow::<VOL_PCT>(acc, acc_n);
    };
    // acc <= 420 * 24 = 10_080, scale <= 111_179 なので積は最大 1.12e9 < 2^31（u32 に収まる）
    ((acc.wrapping_mul(scale).wrapping_add(32_768) >> 16).min(32_767)) as i16
}

/// 一定出力スパンにおける 1 M-cycle あたりの整数出力値 `cur` (0..=420) を
/// 浮動小数点なしで直接 `i16` PCM サンプルへ変換する（乗算 1 回＋シフト 1 回）。
#[inline(always)]
pub fn raw_const_to_i16<const VOL_PCT: u32>(cur: u32) -> i16 {
    const {
        assert!(VOL_PCT <= 100, "VOL_PCT must be <= 100");
    }
    let scale = const { ((VOL_PCT as u64 * 32_767 * 65_536 + 42_000) / 84_000) as u32 };
    // cur <= 420, scale <= 2_556_987 なので積は最大 1.07e9 < 2^31（u32 に収まる）
    ((cur.wrapping_mul(scale).wrapping_add(32_768) >> 16).min(32_767)) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 停止中のパルスチャンネルは duty_pos を進めず、再発音後も `advance()` と位相が揃う。
    #[test]
    fn duty_phase_is_frozen_while_pulse_channel_is_disabled() {
        for (env, freq_lo, freq_hi) in [(0xFF12, 0xFF13, 0xFF14), (0xFF17, 0xFF18, 0xFF19)] {
            let mut apu = Apu::new();
            for (reg, val) in [(0xFF26, 0x80), (0xFF24, 0x77), (0xFF25, 0xFF), (freq_lo, 0x00)] {
                apu.write(reg, val);
            }
            // 未トリガー (停止中) で 3 周期分進めてから発音
            for _ in 0..3 * 2048 {
                apu.emulate_cycle();
            }
            apu.write(env, 0xF0);
            apu.write(freq_hi, 0x87);
            assert_eq!((apu.ch1.duty_pos, apu.ch2.duty_pos), (0, 0));
        }
    }


    /// `raw_const_to_i16` が全有効範囲 `cur ∈ 0..=420` について `f32` パイプラインと ±1 LSB 以内で一致することを検証する。
    #[test]
    fn raw_const_to_i16_matches_f32_within_1_lsb() {
        for cur in 0u32..=420 {
            let f20 = (((cur as f32 / 840.0) * 0.2).clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            let i20 = raw_const_to_i16::<20>(cur);
            assert!((f20 as i32 - i20 as i32).abs() <= 1, "vol20 cur={cur}: f32={f20} int={i20}");

            let f100 = ((cur as f32 / 840.0).clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            let i100 = raw_const_to_i16::<100>(cur);
            assert!((f100 as i32 - i100 as i32).abs() <= 1, "vol100 cur={cur}: f32={f100} int={i100}");
        }
    }

    /// `raw_acc_to_i16::<20>` が全有効範囲 (`acc_n ∈ 1..=25`, `acc ∈ 0..=420*acc_n`) で
    /// 従来の `f32` パイプラインと ±1 LSB 以内で一致することを網羅検証する。
    #[test]
    fn raw_acc_to_i16_matches_f32_pipeline_within_1_lsb() {
        const VOL: f32 = 0.2;
        for acc_n in 1u32..=25 {
            let max_acc = 420 * acc_n;
            let inv = 1.0f32 / (840.0 * acc_n as f32);
            for acc in 0..=max_acc {
                let f32_sample = ((acc as f32 * inv * VOL).clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                let int_sample = raw_acc_to_i16::<20>(acc, acc_n);
                let diff = (f32_sample as i32 - int_sample as i32).abs();
                assert!(
                    diff <= 1,
                    "acc={acc} acc_n={acc_n}: f32={f32_sample} int={int_sample} diff={diff}"
                );
            }
        }
    }

    #[test]
    fn raw_acc_to_i16_handles_zero_and_full_volume() {
        assert_eq!(raw_acc_to_i16::<20>(0, 24), 0);
        assert_eq!(raw_acc_to_i16::<20>(100, 0), 0);
        // 音量 100% 時でも 4ch 最大 (420*24 → 正規化 0.5) が i16 内に安全に収まること
        let v = raw_acc_to_i16::<100>(420 * 24, 24);
        assert!((v - 16_384).abs() <= 1, "unexpected full-vol value: {v}");
    }

    /// 4ch 発音・Length 自動消音・全チャンネル無音区間・再トリガを含む長い区間で、
    /// `Apu::advance()`（バッチ進行）と `Apu::emulate_cycle()`（1 M-cycle 進行）の
    /// 出力サンプル列が 1 ビットも違わず完全一致することを検証する。
    #[test]
    fn apu_advance_matches_emulate_cycle_across_active_and_silent_phases() {
        struct Collect(Vec<(f32, f32)>);
        impl AudioSink for Collect {
            fn push(&mut self, l: f32, r: f32) {
                self.0.push((l, r));
            }
        }

        let mut ref_apu = Apu::new();
        let mut batch_apu = Apu::new();
        let mut ref_out = Vec::new();
        let mut batch_out = Collect(Vec::new());

        let write_both = |a: &mut Apu, b: &mut Apu, addr: u16, val: u8| {
            a.write(addr, val);
            b.write(addr, val);
        };

        // 電源 ON・全チャンネル設定（短い Length カウンタ付きで途中自動消音させる）
        write_both(&mut ref_apu, &mut batch_apu, 0xFF26, 0x80);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF24, 0x77);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF25, 0xFF);
        // CH1: Length 有効 (64-60 = 4 step → 16384 M-cycle 後に自動停止)
        write_both(&mut ref_apu, &mut batch_apu, 0xFF10, 0x11);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF11, 0x80 | 60);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF12, 0xF1);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF13, 0x40);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF14, 0xC7);
        // CH2, CH3, CH4 も短い Length で起動
        write_both(&mut ref_apu, &mut batch_apu, 0xFF16, 0x40 | 62);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF17, 0xE2);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF18, 0x90);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF19, 0xC6);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF1A, 0x80);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF1B, 252);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF1C, 0x20);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF1E, 0xC7);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF20, 61);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF21, 0xC1);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF22, 0x35);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF23, 0xC0);

        // フェーズ 1: 発音中 → 全チャンネル自動消音 → 無音区間 (40,000 M-cycles)
        let chunks = [1u32, 7, 23, 64, 113, 256, 512, 1000];
        let mut remaining = 40_000u32;
        let mut idx = 0usize;
        let mut div_rem = 2048u32;
        while remaining > 0 {
            let n = chunks[idx % chunks.len()].min(remaining).min(div_rem);
            idx += 1;
            remaining -= n;
            div_rem -= n;
            for _ in 0..n {
                if let Some(s) = ref_apu.emulate_cycle() {
                    ref_out.push(s);
                }
            }
            batch_apu.advance(n, &mut batch_out);
            if div_rem == 0 {
                ref_apu.clock_frame_sequencer();
                batch_apu.clock_frame_sequencer();
                div_rem = 2048;
            }
        }
        // 全チャンネルが Length 切れで無音化していることを確認
        assert_eq!(ref_apu.read(0xFF26) & 0x0F, 0);

        // フェーズ 2: 無音区間から CH1 再トリガ + NR50/NR51/NR32/WaveRAM 途中書換 (10,000 M-cycles)
        write_both(&mut ref_apu, &mut batch_apu, 0xFF30, 0xF8);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF31, 0x42);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF1A, 0x80);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF1C, 0x40); // 50%
        write_both(&mut ref_apu, &mut batch_apu, 0xFF1E, 0x87);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF14, 0x87);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF24, 0x53); // 左右異音量
        write_both(&mut ref_apu, &mut batch_apu, 0xFF25, 0xA5); // パンニング変更
        for _ in 0..5_000 {
            if let Some(s) = ref_apu.emulate_cycle() {
                ref_out.push(s);
            }
        }
        batch_apu.advance(5_000, &mut batch_out);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF1C, 0x60); // 25%
        write_both(&mut ref_apu, &mut batch_apu, 0xFF24, 0x77);
        write_both(&mut ref_apu, &mut batch_apu, 0xFF25, 0xFF);
        for _ in 0..5_000 {
            if let Some(s) = ref_apu.emulate_cycle() {
                ref_out.push(s);
            }
        }
        batch_apu.advance(5_000, &mut batch_out);

        assert_eq!(batch_out.0.len(), ref_out.len());
        assert_eq!(batch_out.0, ref_out);
    }

    #[test]
    fn duty_masks_match_hardware_table() {
        const EXPECTED: [[u8; 8]; 4] = [
            [0, 0, 0, 0, 0, 0, 0, 1],
            [1, 0, 0, 0, 0, 0, 0, 1],
            [1, 0, 0, 0, 0, 1, 1, 1],
            [0, 1, 1, 1, 1, 1, 1, 0],
        ];
        for (d, row) in EXPECTED.iter().enumerate() {
            for (pos, &bit) in row.iter().enumerate() {
                assert_eq!((DUTY_MASKS[d] >> pos) & 1, bit, "duty={d} pos={pos}");
            }
        }
    }

    /// `BATCH_CONST_SAMPLES = true` (`push_raw_const` 経路) で、電源 OFF・4ch 発音・
    /// 無音遷移を含む全サンプル列がサンプル数完全一致かつ `emulate_cycle()` の `f32→i16` と
    /// ±1 LSB 以内で一致することを検証する。
    #[test]
    fn apu_batch_const_pcm16_matches_emulate_cycle_within_1_lsb() {
        struct PcmCollect(Vec<(i16, i16)>);
        impl AudioSink for PcmCollect {
            const BATCH_CONST_SAMPLES: bool = true;
            fn push(&mut self, l: f32, r: f32) {
                let li = ((l * 0.2).clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                let ri = ((r * 0.2).clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                self.0.push((li, ri));
            }
            fn push_raw(&mut self, left_acc: u32, right_acc: u32, acc_n: u32) {
                self.0.push((
                    raw_acc_to_i16::<20>(left_acc, acc_n),
                    raw_acc_to_i16::<20>(right_acc, acc_n),
                ));
            }
            fn push_raw_const(&mut self, cur_l: u32, cur_r: u32, count: u32) {
                let l = raw_const_to_i16::<20>(cur_l);
                let r = raw_const_to_i16::<20>(cur_r);
                for _ in 0..count {
                    self.0.push((l, r));
                }
            }
        }

        let mut ref_apu = Apu::new();
        let mut fast_apu = Apu::new();
        let mut ref_out = Vec::new();
        let mut fast_out = PcmCollect(Vec::new());

        // 1. 電源 OFF 区間 (2,000 M-cycles)
        for _ in 0..2_000 {
            if let Some((l, r)) = ref_apu.emulate_cycle() {
                ref_out.push((
                    ((l * 0.2).clamp(-1.0, 1.0) * i16::MAX as f32) as i16,
                    ((r * 0.2).clamp(-1.0, 1.0) * i16::MAX as f32) as i16,
                ));
            }
        }
        fast_apu.advance(2_000, &mut fast_out);

        // 2. 電源 ON + 低周波 CH1/CH2（長い一定出力スパンを発生させる）+ 短い Length で途中無音化
        for &(addr, val) in &[
            (0xFF26u16, 0x80u8),
            (0xFF24, 0x77),
            (0xFF25, 0xFF),
            (0xFF11, 0x80 | 61),
            (0xFF12, 0xF0),
            (0xFF13, 0x00),
            (0xFF14, 0xC4), // period = 1024 → 一定出力スパンが約 43 サンプル連続
            (0xFF16, 0x40 | 62),
            (0xFF17, 0xC0),
            (0xFF18, 0x80),
            (0xFF19, 0xC5),
        ] {
            ref_apu.write(addr, val);
            fast_apu.write(addr, val);
        }

        let mut div_rem = 2048u32;
        for mut step in [17u32, 64, 256, 1024, 2048, 4096, 10_000, 10_000] {
            while step > 0 {
                let n = step.min(div_rem);
                step -= n;
                div_rem -= n;
                for _ in 0..n {
                    if let Some((l, r)) = ref_apu.emulate_cycle() {
                        ref_out.push((
                            ((l * 0.2).clamp(-1.0, 1.0) * i16::MAX as f32) as i16,
                            ((r * 0.2).clamp(-1.0, 1.0) * i16::MAX as f32) as i16,
                        ));
                    }
                }
                fast_apu.advance(n, &mut fast_out);
                if div_rem == 0 {
                    ref_apu.clock_frame_sequencer();
                    fast_apu.clock_frame_sequencer();
                    div_rem = 2048;
                }
            }
        }

        assert_eq!(fast_out.0.len(), ref_out.len());
        for (idx, (&(fl, fr), &(rl, rr))) in fast_out.0.iter().zip(ref_out.iter()).enumerate() {
            assert!(
                (fl as i32 - rl as i32).abs() <= 1 && (fr as i32 - rr as i32).abs() <= 1,
                "sample {idx}: fast=({fl},{fr}) ref=({rl},{rr})"
            );
        }
    }

    #[test]
    fn div_44100_and_advance_sample_span_exact() {
        for x in 0u32..=(CPU_M_CYCLES_PER_SEC + SAMPLE_RATE - 1) {
            assert_eq!(Apu::div_44100(x), x / SAMPLE_RATE, "div_44100 mismatch at x={x}");
        }
        // ラップ直後の境界代表値と全 0..=2048 サイクルで逐次ループと完全一致を検証
        for &f0 in &[0u32, 1, 9_824, 34_275, 34_276, 44_099] {
            let mut ref_frac = f0;
            let mut ref_rem = Apu::next_sample_rem(f0);
            let mut ref_count = 0u32;
            let mut ref_left = 0u32;
            for rem in 0u32..=2048 {
                let (c, f, r, left) = Apu::advance_sample_span(f0, rem);
                assert_eq!(
                    (c, f, r, left),
                    (ref_count, ref_frac, ref_rem, ref_left),
                    "mismatch at f0={f0}, rem={rem}"
                );
                ref_frac += SAMPLE_RATE;
                ref_rem -= 1;
                ref_left += 1;
                if ref_rem == 0 {
                    ref_frac -= CPU_M_CYCLES_PER_SEC;
                    ref_rem = Apu::next_sample_rem(ref_frac);
                    ref_count += 1;
                    ref_left = 0;
                }
            }
        }
    }

    #[test]
    fn ch3_wave_out_cache_matches_wave_ram_across_vol_and_reset() {
        let mut ch3 = Channel3::new();
        for i in 0u16..16 {
            ch3.write(0xFF30 + i, ((i as u8) << 4) | (15 - i as u8), false, false);
        }
        for &nr32 in &[0x00u8, 0x20, 0x40, 0x60] {
            ch3.write(0xFF1C, nr32, false, false);
            let shift = match (nr32 >> 5) & 3 {
                0 => 4,
                1 => 0,
                2 => 1,
                _ => 2,
            };
            for pos in 0u8..32 {
                ch3.wave_pos = pos;
                let byte = ch3.wave_ram[(pos >> 1) as usize];
                let nibble = if (pos & 1) == 0 { byte >> 4 } else { byte & 0x0F };
                assert_eq!(ch3.calc_out_enabled(), (nibble >> shift) as u32);
            }
        }
        // 電源 OFF リセット後も wave_ram は保持され、NR32 再設定で復元されること
        ch3.reset();
        for pos in 0u8..32 {
            ch3.wave_pos = pos;
            assert_eq!(ch3.calc_out_enabled(), 0);
        }
        ch3.write(0xFF1C, 0x20, false, false); // 100%
        for pos in 0u8..32 {
            ch3.wave_pos = pos;
            let byte = ch3.wave_ram[(pos >> 1) as usize];
            let nibble = if (pos & 1) == 0 { byte >> 4 } else { byte & 0x0F };
            assert_eq!(ch3.calc_out_enabled(), nibble as u32);
        }
    }

    /// CH2 の長さ設定・有効化・トリガーを `fs_step` の偶奇ごとに行い、CH2 が止まるまでの Length クロック数を返す。
    fn length_clocks_until_stop(fs_step: u8, writes: &[(u16, u8)]) -> u32 {
        let mut apu = Apu::new();
        apu.write(0xFF26, 0x80);
        apu.write(0xFF17, 0xF0);
        apu.fs_step = fs_step;
        for &(addr, val) in writes {
            apu.write(addr, val);
        }
        let mut clocks = 0;
        while apu.read(0xFF26) & 0x02 != 0 {
            if apu.fs_step & 1 == 0 {
                clocks += 1;
            }
            apu.clock_frame_sequencer();
        }
        clocks
    }

    #[test]
    fn enabling_length_in_first_half_clocks_it_once_more() {
        // 長さ 4 で発音してから Length を有効にする
        let enable_after = [(0xFF16, 60), (0xFF19, 0x80), (0xFF19, 0x40)];
        assert_eq!(length_clocks_until_stop(0, &enable_after), 4);
        assert_eq!(length_clocks_until_stop(1, &enable_after), 3);
        // 残り 1 なら、有効化しただけでその場で止まる
        let last = [(0xFF16, 63), (0xFF19, 0x80), (0xFF19, 0x40)];
        assert_eq!(length_clocks_until_stop(1, &last), 0);
        // 使い切ったカウンタは再トリガーで最大値になり、そこにも余分なクロックがかかる
        let retrigger = [(0xFF16, 63), (0xFF19, 0x80), (0xFF19, 0x40), (0xFF19, 0xC0)];
        assert_eq!(length_clocks_until_stop(0, &[(0xFF19, 0xC0)]), 64);
        assert_eq!(length_clocks_until_stop(1, &retrigger), 63);
    }

    #[test]
    fn length_counters_survive_power_off_only_on_dmg() {
        for (cgb_mode, expected) in [(false, 10), (true, 64)] {
            let mut apu = Apu::new();
            apu.cgb_mode = cgb_mode;
            apu.write(0xFF26, 0x80);
            apu.write(0xFF26, 0x00);
            apu.write(0xFF16, 64 - 10); // 電源 OFF 中の書き込み
            apu.write(0xFF26, 0x80);
            assert_eq!(apu.ch2.length.counter, expected, "cgb={cgb_mode}");
        }
    }

    #[test]
    fn dmg_wave_ram_access_while_on_requires_same_cycle_read() {
        let setup = |cgb_mode: bool| {
            let mut apu = Apu::new();
            apu.cgb_mode = cgb_mode;
            apu.write(0xFF26, 0x80);
            for i in 0u16..16 {
                apu.write(0xFF30 + i, (i as u8) * 0x11 + 0x10);
            }
            // freq = 0x7FD -> period = 3 (6 T-cycles):
            // trigger 後 M=0..2 で timer 6->4->2->(1->0: pos=1, 2nd half read!)
            apu.write(0xFF1A, 0x80);
            apu.write(0xFF1D, 0xFD);
            apu.write(0xFF1E, 0x87);
            apu
        };

        let mut dmg = setup(false);
        let mut cgb = setup(true);
        let mut dmg_reads = Vec::new();
        let mut cgb_reads = Vec::new();
        for _ in 0..6 {
            dmg.emulate_cycle();
            cgb.emulate_cycle();
            dmg_reads.push(dmg.read(0xFF30));
            cgb_reads.push(cgb.read(0xFF30));
        }
        // M=2 終了時 (index 2): 2nd half で pos=1 (byte 0 = 0x10) を読む -> DMG=0x10
        // M=3 終了時 (index 3): 読みなし -> DMG=0xFF, CGB=0x10
        // M=4 終了時 (index 4): 1st half で pos=2 (byte 1 = 0x21) を読む -> DMG=0xFF, CGB=0x21
        // M=5 終了時 (index 5): 2nd half で pos=3 (byte 1 = 0x21) を読む -> DMG=0x21, CGB=0x21
        assert_eq!(dmg_reads, [0xFF, 0xFF, 0x10, 0xFF, 0xFF, 0x21]);
        assert_eq!(cgb_reads, [0x10, 0x10, 0x10, 0x10, 0x21, 0x21]);

        // 書き込み: DMG は wave_just_read でないとき無視、CGB は現在位置のバイトへ書く
        let mut dmg_w = setup(false);
        let mut cgb_w = setup(true);
        for _ in 0..5 {
            dmg_w.emulate_cycle();
            cgb_w.emulate_cycle();
        }
        // index 4 (1st half で pos=2 = byte 1): DMG は無視、CGB は byte 1 を上書き
        dmg_w.write(0xFF30, 0x99);
        cgb_w.write(0xFF30, 0x99);
        dmg_w.write(0xFF1A, 0x00);
        cgb_w.write(0xFF1A, 0x00);
        assert_eq!(dmg_w.read(0xFF31), 0x21);
        assert_eq!(cgb_w.read(0xFF31), 0x99);
    }

    #[test]
    fn dmg_wave_retrigger_corrupts_wave_ram_only_on_dmg() {
        let run = |cgb_mode: bool, pos: u8, timer: u16| {
            let mut apu = Apu::new();
            apu.cgb_mode = cgb_mode;
            apu.write(0xFF26, 0x80);
            for i in 0u16..16 {
                apu.write(0xFF30 + i, (i as u8) * 0x11);
            }
            apu.write(0xFF1A, 0x80);
            apu.write(0xFF1D, 0xFE);
            apu.write(0xFF1E, 0x87);
            apu.ch3.wave_pos = pos;
            apu.ch3.freq_timer = timer;
            // 再トリガー
            apu.write(0xFF1E, 0x87);
            apu.write(0xFF1A, 0x00);
            (0u16..16).map(|i| apu.read(0xFF30 + i)).collect::<Vec<_>>()
        };

        let intact: Vec<u8> = (0u8..16).map(|i| i * 0x11).collect();

        // byte_idx < 4 (next_pos = 5 -> byte 2 = 0x22): 先頭 1 バイトのみ上書き
        let mut expect_low = intact.clone();
        expect_low[0] = 0x22;
        assert_eq!(run(false, 4, 1), expect_low);

        // byte_idx >= 4 (next_pos = 18 -> byte 9 -> ブロック 8..12 = 0x88..0xBB): 先頭 4 バイトを上書き
        let mut expect_high = intact.clone();
        expect_high[0..4].copy_from_slice(&[0x88, 0x99, 0xAA, 0xBB]);
        assert_eq!(run(false, 17, 1), expect_high);

        // freq_timer != 1 や CGB では破損しない
        assert_eq!(run(false, 17, 2), intact);
        assert_eq!(run(true, 17, 1), intact);
    }

    #[test]
    fn apu_advance_matches_emulate_cycle_for_dmg_wave_just_read() {
        struct NullSink;
        impl AudioSink for NullSink {
            fn push(&mut self, _l: f32, _r: f32) {}
        }
        for nr33 in [0xFFu8, 0xFE, 0xFD, 0xFC, 0xFB] {
            for step_chunk in [1u32, 2, 3, 5, 7] {
                let mut slow = Apu::new();
                let mut fast = Apu::new();
                for a in [&mut slow, &mut fast] {
                    a.write(0xFF26, 0x80);
                    for i in 0u16..16 {
                        a.write(0xFF30 + i, (i as u8) * 0x11 + 1);
                    }
                    a.write(0xFF1A, 0x80);
                    a.write(0xFF1D, nr33);
                    a.write(0xFF1E, 0x87);
                }
                for _ in 0..40 {
                    for _ in 0..step_chunk {
                        slow.emulate_cycle();
                    }
                    fast.advance(step_chunk, &mut NullSink);
                    assert_eq!(
                        (fast.read(0xFF30), fast.ch3.wave_pos, fast.ch3.freq_timer, fast.ch3.wave_just_read),
                        (slow.read(0xFF30), slow.ch3.wave_pos, slow.ch3.freq_timer, slow.ch3.wave_just_read),
                        "nr33={nr33:#x} chunk={step_chunk}"
                    );
                }
            }
        }
    }

    #[test]
    fn pulse_duty_output_starts_low_after_power_on_and_latches_on_clock() {
        let mut apu = Apu::new();
        apu.write(0xFF26, 0x80);
        // Duty 2 (50% = 10000111, bit0 = 1) で初回トリガー
        apu.write(0xFF11, 0x80);
        apu.write(0xFF12, 0xF0);
        apu.write(0xFF13, 0xFC); // period = 4
        apu.write(0xFF14, 0x87);
        // 電源 ON 直後の初回ステップは bit0=1 でも 0 出力
        assert_eq!(apu.ch1.out, 0);

        // 最初のクロック（period + 2 = 6 M-cycle）で pos=1 (bit1=0) へ進む
        for _ in 0..6 {
            apu.emulate_cycle();
        }
        assert_eq!((apu.ch1.duty_pos & 7, apu.ch1.out), (1, 0));

        // ステップ途中で Duty 3 (bit1=1) に書き換えても、次のクロックまで出力は変わらない
        apu.write(0xFF11, 0xC0);
        assert_eq!(apu.ch1.out, 0);

        // 次の 4 M-cycle で pos=2 に進み、Duty 3 の bit2=1 がラッチされる
        for _ in 0..4 {
            apu.emulate_cycle();
        }
        assert_eq!((apu.ch1.duty_pos & 7, apu.ch1.out), (2, 15));

        // Duty 2 に戻して 1 周させ、pos=0 に戻ったときは bit0=1 が出力される
        apu.write(0xFF11, 0x80);
        for _ in 0..6 * 4 {
            apu.emulate_cycle();
        }
        assert_eq!((apu.ch1.duty_pos & 7, apu.ch1.out), (0, 15));
    }

    #[test]
    fn nr52_power_on_while_div_apu_high_skips_first_event() {
        let mut apu = Apu::new();
        // DIV-APU ビットが 1 の状態で電源 ON → extra_length_clock=true、最初のイベントはスキップ
        apu.write_nr52(0x80, true);
        apu.write(0xFF16, 61); // CH2 length = 3
        apu.write(0xFF17, 0xF0);
        apu.write(0xFF19, 0xC0); // extra clock で 3 -> 2
        assert_eq!(apu.ch2.length.counter, 2);
        assert_eq!(apu.read(0xFF26) & 0x02, 0x02);

        // 1 回目の DIV-APU イベントはスキップされ length が減らない
        apu.clock_frame_sequencer();
        assert_eq!(apu.ch2.length.counter, 2);

        // 2 回目で step 0 (Length: 2 -> 1)、3 回目は step 1 (なし)、4 回目で step 2 (Length: 1 -> 0)
        apu.clock_frame_sequencer();
        assert_eq!(apu.ch2.length.counter, 1);
        apu.clock_frame_sequencer();
        assert_eq!(apu.ch2.length.counter, 1);
        apu.clock_frame_sequencer();
        assert_eq!(apu.ch2.length.counter, 0);
        assert_eq!(apu.read(0xFF26) & 0x02, 0x00);
    }

    #[test]
    fn envelope_trigger_before_step_7_adds_one_to_timer() {
        let run = |advance_steps: u8, div_edge: bool| {
            let mut apu = Apu::new();
            apu.write_nr52(0x80, false);
            for _ in 0..advance_steps {
                apu.clock_frame_sequencer();
            }
            apu.write(0xFF17, 0x09); // vol=0, add=true, pace=1
            apu.write_with_div_edge(0xFF19, 0x87, div_edge, false);
            if div_edge {
                apu.clock_frame_sequencer();
            }
            // 次の step 7 まで進める
            while apu.fs_step != 7 {
                apu.clock_frame_sequencer();
            }
            apu.clock_frame_sequencer(); // 1 回目の step 7
            let after_first = apu.ch2.envelope.current_vol;
            for _ in 0..8 {
                apu.clock_frame_sequencer();
            }
            let after_second = apu.ch2.envelope.current_vol;
            (after_first, after_second)
        };

        // step 6 (非エッジ) のトリガーは通常どおり 1 回目の step 7 で音量が増える
        assert_eq!(run(6, false), (1, 2));
        // step 7 直前でのトリガーは timer = pace + 1 となり、2 回目の step 7 で初めて音量が増える
        assert_eq!(run(7, false), (0, 1));
        // 同一 M-cycle 末尾に step 6 エッジが来るトリガーも実機どおり +1 となる
        assert_eq!(run(6, true), (0, 1));
    }

    #[test]
    fn ch1_trigger_on_sweep_div_edge_and_overflow_delay() {
        let run = |cgb_mode: bool, div_edge: bool, div_edge_next: bool| {
            let mut apu = Apu::new();
            apu.cgb_mode = cgb_mode;
            apu.write_nr52(0x80, false);
            // step 2 (Sweep) の手前まで進める
            apu.clock_frame_sequencer(); // 0 -> 1
            apu.clock_frame_sequencer(); // 1 -> 2
            apu.write(0xFF10, 0x20); // pace=2, shift=0
            apu.write(0xFF12, 0xF0);
            apu.write(0xFF13, 0x00);
            apu.write_with_div_edge(0xFF14, 0x87, div_edge, div_edge_next);
            apu.clock_frame_sequencer(); // step 2
            for _ in 0..4 {
                apu.clock_frame_sequencer(); // step 6
            }
            let active_at_step6_end = {
                apu.emulate_cycle();
                apu.emulate_cycle();
                apu.ch1.enabled
            };
            for _ in 0..4 {
                apu.clock_frame_sequencer(); // 次の step 2
            }
            // Sweep クロック直後と 1 tick 目（同一 M-cycle 末尾）はまだ有効、2 tick 目（1 M-cycle 後）で無効化
            let active_immediately = apu.ch1.enabled;
            apu.emulate_cycle();
            let active_after_1 = apu.ch1.enabled;
            apu.emulate_cycle();
            let active_after_2 = apu.ch1.enabled;
            (active_at_step6_end, active_immediately, active_after_1, active_after_2)
        };

        // DMG/CGB ともに同一 M-cycle エッジは次エッジへ送られ、2 回目の Sweep の 1 M-cycle 後に無効化
        assert_eq!(run(false, true, false), (true, true, true, false));
        // CGB は 1 M-cycle 前のエッジでも同様にホールドされ、DMG はそのまま step 6 で無効化される
        assert_eq!(run(true, false, true), (true, true, true, false));
        assert_eq!(run(false, false, true).0, false);
    }

    #[test]
    fn apply_boot_state_sets_ch1_registers_decayed_volume_and_readback() {
        for cgb_mode in [false, true] {
            let mut apu = Apu::new();
            apu.apply_boot_state(cgb_mode);
            assert_eq!(apu.read(0xFF10), 0x80);
            assert_eq!(apu.read(0xFF11), 0xBF);
            assert_eq!(apu.read(0xFF12), 0xF3);
            assert_eq!(apu.read(0xFF13), 0xFF);
            assert_eq!(apu.read(0xFF14), 0xBF);
            assert_eq!(apu.read(0xFF24), 0x77);
            assert_eq!(apu.read(0xFF25), 0xF3);
            assert_eq!(apu.read(0xFF26), 0xF1);
            assert!(apu.ch1.enabled);
            assert!(!apu.ch1.length.enabled);
            assert_eq!(apu.ch1.period, 63);
            assert_eq!(apu.ch1.envelope.current_vol, 0);
            assert_eq!(apu.ch1.out, 0);
        }
    }
}
