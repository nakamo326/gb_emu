//! APU。GB 由来の PSG 4 音と、DMA で波形を送る Direct Sound 2 音を 32768Hz で合成する。
//!
//! 32768Hz は SOUNDBIAS の既定値で実機が DAC へ出すレートで、1 サンプルは 512 サイクルになる。
//! ほかのレートを選んでも 32768Hz で出す。
//!
//! 時間は CPU の命令の束の境目でまとめて進むので、レジスタへの書き込みが効く時刻は
//! 最大で束の長さ（1000 サイクルほど = 2 サンプル）ずれる。Direct Sound の再生は
//! タイマーのオーバーフローが束の境目になるので、ずれない。

use core::mem::replace;

pub const SAMPLE_RATE: u32 = 32_768;
const CYCLES_PER_SAMPLE: u32 = crate::gba::CLOCK_HZ / SAMPLE_RATE;
/// 溜めておけるサンプル数。1 フレームは約 549 サンプル
const BUFFER_LEN: usize = 1024;
/// 長さ・エンベロープ・スイープを数える 512Hz のフレームシーケンサの周期
const SAMPLES_PER_SEQUENCER_STEP: u32 = SAMPLE_RATE / 512;

/// 合成の途中で小数を残すための倍率
const PSG_SCALE: i32 = 16;

/// デューティ比ごとの 8 ステップの波形
const DUTY: [u8; 4] = [0b0000_0001, 0b0000_0011, 0b0000_1111, 0b0011_1111];

#[derive(Default, Clone, Copy)]
struct Length {
    remaining: u16,
    enabled: bool,
}

impl Length {
    /// 256Hz ごとに呼ぶ。鳴り終わったら true を返す。
    fn tick(&mut self) -> bool {
        if !self.enabled || self.remaining == 0 {
            return false;
        }
        self.remaining -= 1;
        self.remaining == 0
    }

    fn trigger(&mut self, max: u16) {
        if self.remaining == 0 {
            self.remaining = max;
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Envelope {
    /// NRx2 (bit0-2: 周期、bit3: 増加、bit4-7: 初期音量)
    reg: u8,
    volume: u8,
    timer: u8,
}

impl Envelope {
    fn dac_on(&self) -> bool {
        self.reg & 0xF8 != 0
    }

    fn trigger(&mut self) {
        self.volume = self.reg >> 4;
        self.timer = self.reg & 7;
    }

    /// 64Hz ごとに呼ぶ。
    fn tick(&mut self) {
        if self.timer == 0 {
            return;
        }
        self.timer -= 1;
        if self.timer == 0 {
            if self.reg & 8 != 0 {
                self.volume = (self.volume + 1).min(15);
            } else {
                self.volume = self.volume.saturating_sub(1);
            }
            self.timer = self.reg & 7;
        }
    }
}

/// 一定の周期で値が変わる音源の位相
#[derive(Default, Clone, Copy)]
struct Phase {
    /// 次に値が変わるまでのサイクル数
    left: u32,
}

impl Phase {
    /// 1 サンプルの間の平均を [`PSG_SCALE`] 倍で返す。`level` は今の値を返し、`next` は次の値へ進める。
    /// 平均にするのは、サンプルの途中の変化を丸めて高い音に雑音が乗るのを防ぐため。
    #[inline]
    fn average<S>(
        &mut self,
        period: u32,
        state: &mut S,
        level: impl Fn(&S) -> i32,
        next: impl Fn(&mut S),
    ) -> i32 {
        let mut rest = CYCLES_PER_SAMPLE;
        let mut sum = 0;
        while self.left <= rest {
            sum += level(state) * self.left as i32;
            rest -= self.left;
            self.left = period;
            next(state);
        }
        sum += level(state) * rest as i32;
        self.left -= rest;
        sum / (CYCLES_PER_SAMPLE as i32 / PSG_SCALE)
    }
}

#[derive(Default, Clone, Copy)]
struct Square {
    on: bool,
    duty: u8,
    step: u8,
    freq: u16,
    phase: Phase,
    length: Length,
    env: Envelope,
}

impl Square {
    fn period(&self) -> u32 {
        (2048 - self.freq as u32) * 16
    }

    fn trigger(&mut self) {
        self.length.trigger(64);
        self.env.trigger();
        self.phase.left = self.period();
        self.on = self.env.dac_on();
    }

    /// `±15 * PSG_SCALE`
    fn sample(&mut self) -> i32 {
        if !self.on {
            return 0;
        }
        let volume = self.env.volume as i32;
        let wave = DUTY[self.duty as usize];
        self.phase.average(
            self.period(),
            &mut self.step,
            |&step| if wave >> step & 1 != 0 { volume } else { -volume },
            |step| *step = (*step + 1) & 7,
        )
    }
}

/// CH1 の周波数スイープ
#[derive(Default, Clone, Copy)]
struct Sweep {
    /// NR10 (bit0-2: シフト量、bit3: 減少、bit4-6: 周期)
    reg: u8,
    timer: u8,
    enabled: bool,
    shadow: u16,
}

impl Sweep {
    fn period(&self) -> u8 {
        match self.reg >> 4 & 7 {
            0 => 8,
            n => n,
        }
    }

    /// 次の周波数。2047 を超えたら `None`
    fn next_freq(&self) -> Option<u16> {
        let delta = self.shadow >> (self.reg & 7);
        let freq = if self.reg & 8 != 0 { self.shadow - delta } else { self.shadow + delta };
        (freq < 2048).then_some(freq)
    }

    /// 音を止めるべきなら false を返す。
    fn trigger(&mut self, freq: u16) -> bool {
        self.shadow = freq;
        self.timer = self.period();
        self.enabled = self.reg & 0x77 != 0;
        self.reg & 7 == 0 || self.next_freq().is_some()
    }
}

#[derive(Default, Clone, Copy)]
struct Wave {
    on: bool,
    /// NR30 (bit5: 2 バンク続けて鳴らす、bit6: バンク、bit7: 再生)
    ctrl: u8,
    /// NR32 (bit5-6: 音量、bit7: 75% に固定)
    volume: u8,
    /// 次に鳴らす桁 (0..64)。bit5 はバンクを表す
    pos: u8,
    freq: u16,
    phase: Phase,
    length: Length,
    ram: [[u8; 16]; 2],
}

impl Wave {
    fn trigger(&mut self) {
        self.length.trigger(256);
        self.phase.left = (2048 - self.freq as u32) * 8;
        self.pos = self.first_pos();
        self.on = self.ctrl & 0x80 != 0;
    }

    fn first_pos(&self) -> u8 {
        (self.ctrl >> 6 & 1) << 5
    }

    /// CPU から見えるのは、再生に選んでいないほうのバンク
    fn cpu_bank(&mut self) -> &mut [u8; 16] {
        &mut self.ram[(!self.ctrl >> 6 & 1) as usize]
    }

    /// `±15 * PSG_SCALE`
    fn sample(&mut self) -> i32 {
        if !self.on {
            return 0;
        }
        // 4 分率の音量
        let volume = if self.volume & 0x80 != 0 { 3 } else { [0, 4, 2, 1][(self.volume >> 5 & 3) as usize] };
        if volume == 0 {
            return 0;
        }
        let ram = &self.ram;
        let step_mask = if self.ctrl & 0x20 != 0 { 63 } else { 31 };
        let avg = self.phase.average(
            (2048 - self.freq as u32) * 8,
            &mut self.pos,
            |&pos| {
                let byte = ram[(pos >> 5) as usize][(pos as usize & 31) >> 1];
                let digit = if pos & 1 == 0 { byte >> 4 } else { byte & 0xF };
                digit as i32 * 2 - 15
            },
            |pos| *pos = *pos & !step_mask | (*pos + 1) & step_mask,
        );
        avg * volume / 4
    }
}

#[derive(Default, Clone, Copy)]
struct Noise {
    on: bool,
    /// NR43 (bit0-2: 分周比、bit3: 7bit 幅、bit4-7: シフト量)
    ctrl: u8,
    lfsr: u16,
    phase: Phase,
    length: Length,
    env: Envelope,
}

impl Noise {
    fn period(&self) -> u32 {
        let ratio = match self.ctrl & 7 {
            0 => 32,
            r => r as u32 * 64,
        };
        ratio << (self.ctrl >> 4)
    }

    fn trigger(&mut self) {
        self.length.trigger(64);
        self.env.trigger();
        self.lfsr = if self.ctrl & 8 != 0 { 0x40 } else { 0x4000 };
        self.phase.left = self.period();
        self.on = self.env.dac_on();
    }

    /// `±15 * PSG_SCALE`
    fn sample(&mut self) -> i32 {
        if !self.on {
            return 0;
        }
        let volume = self.env.volume as i32;
        let tap = if self.ctrl & 8 != 0 { 0x60 } else { 0x6000 };
        self.phase.average(
            self.period(),
            &mut self.lfsr,
            |&x| if x & 1 != 0 { volume } else { -volume },
            |x| {
                let carry = *x & 1 != 0;
                *x >>= 1;
                if carry {
                    *x ^= tap;
                }
            },
        )
    }
}

/// Direct Sound の 32 バイトの FIFO
#[derive(Default, Clone, Copy)]
struct Fifo {
    data: [i8; 32],
    head: u8,
    len: u8,
    /// 今出している値。空になっても最後の値を保つ
    current: i8,
}

impl Fifo {
    fn push(&mut self, val: u8) {
        if self.len < 32 {
            self.data[(self.head + self.len) as usize & 31] = val as i8;
            self.len += 1;
        }
    }

    /// 1 サンプル進め、補充が要れば true を返す。
    fn pop(&mut self) -> bool {
        if self.len > 0 {
            self.current = self.data[self.head as usize];
            self.head = (self.head + 1) & 31;
            self.len -= 1;
        }
        self.len <= 16
    }

    fn reset(&mut self) {
        self.head = 0;
        self.len = 0;
    }
}

pub struct Apu {
    master_on: bool,
    ch1: Square,
    sweep: Sweep,
    ch2: Square,
    ch3: Wave,
    ch4: Noise,
    fifo: [Fifo; 2],
    /// SOUNDCNT_L (PSG の左右の音量と出力先)
    psg_mix: u16,
    /// SOUNDCNT_H (PSG と Direct Sound の音量、Direct Sound の出力先とタイマー)
    dma_mix: u16,
    bias: u16,

    cycles: u32,
    sequencer_left: u32,
    sequencer_step: u8,

    buffer: [[i16; 2]; BUFFER_LEN],
    buffered: usize,
}

impl Apu {
    pub(crate) fn new() -> Self {
        Self {
            master_on: false,
            ch1: Square::default(),
            sweep: Sweep::default(),
            ch2: Square::default(),
            ch3: Wave::default(),
            ch4: Noise::default(),
            fifo: [Fifo::default(); 2],
            psg_mix: 0,
            dma_mix: 0,
            bias: 0x200,
            cycles: 0,
            sequencer_left: SAMPLES_PER_SEQUENCER_STEP,
            sequencer_step: 0,
            buffer: [[0; 2]; BUFFER_LEN],
            buffered: 0,
        }
    }

    /// 溜まった `[左, 右]` のサンプル ([`SAMPLE_RATE`])。使ったら [`Apu::clear_samples`] を呼ぶ
    pub fn samples(&self) -> &[[i16; 2]] {
        &self.buffer[..self.buffered]
    }

    pub fn clear_samples(&mut self) {
        self.buffered = 0;
    }

    #[inline]
    pub(crate) fn step(&mut self, cycles: u32) {
        self.cycles += cycles;
        while self.cycles >= CYCLES_PER_SAMPLE {
            self.cycles -= CYCLES_PER_SAMPLE;
            self.emit_sample();
        }
    }

    fn emit_sample(&mut self) {
        let out = if self.master_on {
            self.sequencer_left -= 1;
            if self.sequencer_left == 0 {
                self.sequencer_left = SAMPLES_PER_SEQUENCER_STEP;
                self.tick_sequencer();
            }
            self.mix()
        } else {
            [0; 2]
        };
        // ホストが取り出さなければ、あふれた分は捨てる
        if let Some(slot) = self.buffer.get_mut(self.buffered) {
            *slot = out;
            self.buffered += 1;
        }
    }

    fn mix(&mut self) -> [i16; 2] {
        let psg = [self.ch1.sample(), self.ch2.sample(), self.ch3.sample(), self.ch4.sample()];
        // 0: 25%、1: 50%、2: 100%
        let psg_shift = 2 - (self.dma_mix & 3).min(2) as u32;
        let direct = [0, 1].map(|i| {
            let full = self.dma_mix & 4 << i != 0;
            self.fifo[i].current as i32 * PSG_SCALE * if full { 4 } else { 2 }
        });
        let (psg_mix, dma_mix) = (self.psg_mix as i32, self.dma_mix as i32);
        // SOUNDCNT_L と SOUNDCNT_H は、どちらも下位が右、上位が左
        let side = |volume_shift: u32, enable_shift: u32, direct_shift: u32| {
            let on = |mix: i32, bit: u32, v: i32| (mix >> bit & 1) * v;
            let sum = on(psg_mix, enable_shift, psg[0])
                + on(psg_mix, enable_shift + 1, psg[1])
                + on(psg_mix, enable_shift + 2, psg[2])
                + on(psg_mix, enable_shift + 3, psg[3]);
            // PSG は 1 音で最大 ±0x80、Direct Sound は ±0x200
            let volume = (psg_mix >> volume_shift & 7) + 1;
            let sum = (sum * volume >> psg_shift)
                + on(dma_mix, direct_shift, direct[0])
                + on(dma_mix, direct_shift + 4, direct[1]);
            // DAC は 10bit で、はみ出すと頭打ちになる
            (sum.clamp(-0x200 * PSG_SCALE, 0x200 * PSG_SCALE - 1) * (64 / PSG_SCALE)) as i16
        };
        [side(4, 12, 9), side(0, 8, 8)]
    }

    /// 512Hz ごとに呼ぶ。
    fn tick_sequencer(&mut self) {
        let step = self.sequencer_step;
        self.sequencer_step = (step + 1) & 7;
        if step & 1 == 0 {
            self.ch1.on &= !self.ch1.length.tick();
            self.ch2.on &= !self.ch2.length.tick();
            self.ch3.on &= !self.ch3.length.tick();
            self.ch4.on &= !self.ch4.length.tick();
        }
        if step & 3 == 2 {
            self.tick_sweep();
        }
        if step == 7 {
            self.ch1.env.tick();
            self.ch2.env.tick();
            self.ch4.env.tick();
        }
    }

    fn tick_sweep(&mut self) {
        if !self.sweep.enabled {
            return;
        }
        self.sweep.timer -= 1;
        if self.sweep.timer != 0 {
            return;
        }
        self.sweep.timer = self.sweep.period();
        if self.sweep.reg & 0x70 == 0 {
            return;
        }
        match self.sweep.next_freq() {
            Some(freq) if self.sweep.reg & 7 != 0 => {
                self.sweep.shadow = freq;
                self.ch1.freq = freq;
                self.ch1.on &= self.sweep.next_freq().is_some();
            }
            Some(_) => {}
            None => self.ch1.on = false,
        }
    }

    /// タイマー 0 か 1 のオーバーフロー。DMA で補充すべき FIFO のビットマスクを返す。
    pub(crate) fn timer_overflow(&mut self, timer: usize) -> u8 {
        let mut refill = 0;
        if self.master_on {
            for (i, fifo) in self.fifo.iter_mut().enumerate() {
                if (self.dma_mix >> (10 + i * 4) & 1) as usize == timer && fifo.pop() {
                    refill |= 1 << i;
                }
            }
        }
        refill
    }

    pub(crate) fn read_io(&mut self, off: usize) -> u16 {
        // 周波数や長さなど、書き込み専用のビットは 0 で読める
        match off {
            0x60 => self.sweep.reg as u16,
            0x62 => (self.ch1.duty as u16) << 6 | (self.ch1.env.reg as u16) << 8,
            0x64 => (self.ch1.length.enabled as u16) << 14,
            0x68 => (self.ch2.duty as u16) << 6 | (self.ch2.env.reg as u16) << 8,
            0x6C => (self.ch2.length.enabled as u16) << 14,
            0x70 => self.ch3.ctrl as u16,
            0x72 => (self.ch3.volume as u16) << 8,
            0x74 => (self.ch3.length.enabled as u16) << 14,
            0x78 => (self.ch4.env.reg as u16) << 8,
            0x7C => self.ch4.ctrl as u16 | (self.ch4.length.enabled as u16) << 14,
            0x80 => self.psg_mix,
            0x82 => self.dma_mix,
            0x84 => {
                (self.master_on as u16) << 7
                    | (self.ch4.on as u16) << 3
                    | (self.ch3.on as u16) << 2
                    | (self.ch2.on as u16) << 1
                    | self.ch1.on as u16
            }
            0x88 => self.bias,
            0x90..=0x9E => {
                let bank = self.ch3.cpu_bank();
                u16::from_le_bytes([bank[off - 0x90], bank[off - 0x8F]])
            }
            _ => 0,
        }
    }

    pub(crate) fn write_io(&mut self, off: usize, val: u16, mask: u16) {
        let [lo, hi] = val.to_le_bytes();
        if mask & 0x00FF != 0 {
            self.write_byte(off, lo);
        }
        if mask & 0xFF00 != 0 {
            self.write_byte(off + 1, hi);
        }
    }

    /// DMA から `fifo` (0: A、1: B) へ 1 語を積む。
    #[inline]
    pub(crate) fn push_fifo(&mut self, fifo: usize, word: u32) {
        for val in word.to_le_bytes() {
            self.fifo[fifo].push(val);
        }
    }

    fn write_byte(&mut self, off: usize, val: u8) {
        if !self.master_on && off < 0x82 {
            return; // 電源が切れている間、PSG のレジスタは書けない
        }
        let low = |freq: u16| freq & 0x700 | val as u16;
        let high = |freq: u16| freq & 0xFF | (val as u16 & 7) << 8;
        let trigger = val & 0x80 != 0;
        let length_enabled = val & 0x40 != 0;
        match off {
            0x60 => self.sweep.reg = val & 0x7F,
            0x62 | 0x68 => {
                let ch = if off == 0x62 { &mut self.ch1 } else { &mut self.ch2 };
                ch.duty = val >> 6;
                ch.length.remaining = 64 - (val as u16 & 63);
            }
            0x63 | 0x69 => {
                let ch = if off == 0x63 { &mut self.ch1 } else { &mut self.ch2 };
                ch.env.reg = val;
                ch.on &= ch.env.dac_on();
            }
            0x64 => self.ch1.freq = low(self.ch1.freq),
            0x65 => {
                self.ch1.freq = high(self.ch1.freq);
                self.ch1.length.enabled = length_enabled;
                if trigger {
                    self.ch1.trigger();
                    self.ch1.on &= self.sweep.trigger(self.ch1.freq);
                }
            }
            0x6C => self.ch2.freq = low(self.ch2.freq),
            0x6D => {
                self.ch2.freq = high(self.ch2.freq);
                self.ch2.length.enabled = length_enabled;
                if trigger {
                    self.ch2.trigger();
                }
            }
            0x70 => {
                let old = replace(&mut self.ch3.ctrl, val & 0xE0);
                if (old ^ val) & 0x40 != 0 {
                    // 鳴らしている間にバンクを替えて、次の波形へ切り替える
                    self.ch3.pos ^= 0x20;
                }
                self.ch3.on &= val & 0x80 != 0;
            }
            0x72 => self.ch3.length.remaining = 256 - val as u16,
            0x73 => self.ch3.volume = val & 0xE0,
            0x74 => self.ch3.freq = low(self.ch3.freq),
            0x75 => {
                self.ch3.freq = high(self.ch3.freq);
                self.ch3.length.enabled = length_enabled;
                if trigger {
                    self.ch3.trigger();
                }
            }
            0x78 => self.ch4.length.remaining = 64 - (val as u16 & 63),
            0x79 => {
                self.ch4.env.reg = val;
                self.ch4.on &= self.ch4.env.dac_on();
            }
            0x7C => self.ch4.ctrl = val,
            0x7D => {
                self.ch4.length.enabled = length_enabled;
                if trigger {
                    self.ch4.trigger();
                }
            }
            0x80 => self.psg_mix = self.psg_mix & 0xFF00 | (val & 0x77) as u16,
            0x81 => self.psg_mix = self.psg_mix & 0x00FF | (val as u16) << 8,
            0x82 => self.dma_mix = self.dma_mix & 0xFF00 | (val & 0x0F) as u16,
            0x83 => {
                self.dma_mix = self.dma_mix & 0x00FF | (val as u16 & 0x77) << 8;
                if val & 0x08 != 0 {
                    self.fifo[0].reset();
                }
                if val & 0x80 != 0 {
                    self.fifo[1].reset();
                }
            }
            0x84 => {
                let on = val & 0x80 != 0;
                if self.master_on && !on {
                    self.power_off();
                }
                self.master_on = on;
            }
            0x88 => self.bias = self.bias & 0xFF00 | (val & 0xFE) as u16,
            0x89 => self.bias = self.bias & 0x00FF | (val as u16 & 0xC3) << 8,
            0x90..=0x9F => self.ch3.cpu_bank()[off - 0x90] = val,
            0xA0..=0xA3 => self.fifo[0].push(val),
            0xA4..=0xA7 => self.fifo[1].push(val),
            _ => {}
        }
    }

    /// 電源を切ると PSG のレジスタは 0 に戻る。波形 RAM と SOUNDCNT_H は残る。
    fn power_off(&mut self) {
        let ram = self.ch3.ram;
        self.ch1 = Square::default();
        self.sweep = Sweep::default();
        self.ch2 = Square::default();
        self.ch3 = Wave { ram, ..Wave::default() };
        self.ch4 = Noise::default();
        self.fifo = [Fifo::default(); 2];
        self.psg_mix = 0;
        self.sequencer_step = 0;
        self.sequencer_left = SAMPLES_PER_SEQUENCER_STEP;
    }
}

#[cfg(all(test, feature = "alloc", not(feature = "scanline-only")))]
mod tests {
    use crate::apu::SAMPLE_RATE;
    use crate::gba::Gba;

    const EWRAM: u32 = 0x0200_0000;
    const IO: u32 = 0x0400_0000;

    /// CPU は無限ループのまま、音の電源を入れて PSG を左右から最大で出す。
    fn sound_gba() -> Gba {
        let mut gba = Gba::new(0xEAFF_FFFEu32.to_le_bytes().to_vec(), None);
        gba.bus.write16(IO + 0x84, 0x0080);
        gba.bus.write16(IO + 0x80, 0xFF77);
        gba.bus.write16(IO + 0x82, 0x0002);
        gba
    }

    fn record(gba: &mut Gba, seconds: f32) -> Vec<[i16; 2]> {
        let len = (SAMPLE_RATE as f32 * seconds) as usize;
        let mut out = Vec::new();
        while out.len() < len {
            gba.run_frame();
            out.extend_from_slice(gba.bus.apu.samples());
            gba.bus.apu.clear_samples();
        }
        out.truncate(len);
        out
    }

    /// 負から正へ変わった回数。1 秒ぶんなら周波数になる
    fn rising_edges(samples: &[[i16; 2]]) -> usize {
        samples.windows(2).filter(|w| w[0][0] <= 0 && w[1][0] > 0).count()
    }

    fn peak(samples: &[[i16; 2]]) -> i16 {
        samples.iter().map(|s| s[0].max(s[1])).max().unwrap()
    }

    #[test]
    fn one_frame_yields_549_samples() {
        let mut gba = sound_gba();
        let n = record(&mut gba, 1.0).len();
        assert_eq!(n, SAMPLE_RATE as usize);
        gba.run_frame();
        assert!((548..=550).contains(&gba.bus.apu.samples().len()));
    }

    #[test]
    fn square_frequency_volume_and_panning() {
        for (cnt, freq_reg, enable) in [(0x62, 0x64, 0x1000), (0x68, 0x6C, 0x2000)] {
            let mut gba = sound_gba();
            gba.bus.write16(IO + 0x80, enable | 0x77); // 左だけ
            gba.bus.write16(IO + cnt, 0xF080); // 音量 15、50%
            gba.bus.write16(IO + freq_reg, 0x8000 | (2048 - 298)); // 131072 / 298 = 439.8Hz
            let s = record(&mut gba, 1.0);
            assert!((439..=440).contains(&rising_edges(&s)), "{}", rising_edges(&s));
            assert_eq!(peak(&s), 15 * 8 * 64);
            assert!(s.iter().all(|s| s[1] == 0));
        }
    }

    #[test]
    fn length_envelope_and_sweep_stop_the_sound() {
        // 長さ 64/256 秒
        let mut gba = sound_gba();
        gba.bus.write16(IO + 0x68, 0xF080);
        gba.bus.write16(IO + 0x6C, 0xC400);
        assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 2);
        record(&mut gba, 0.24);
        assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 2);
        record(&mut gba, 0.03);
        assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 0);

        // 1/64 秒ごとに音量が 1 下がり、15/64 秒で消える。鳴っている扱いは続く
        let mut gba = sound_gba();
        gba.bus.write16(IO + 0x68, 0xF180);
        gba.bus.write16(IO + 0x6C, 0x8400);
        let s = record(&mut gba, 0.5);
        let at = |t: f32| (SAMPLE_RATE as f32 * t) as usize;
        assert_eq!(peak(&s[..at(0.01)]), 15 * 512);
        assert!((6..=8).contains(&(peak(&s[at(0.12)..at(0.13)]) / 512)));
        assert_eq!(peak(&s[at(0.25)..]), 0);
        assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 2);

        // 上昇スイープが 2047 を超えると止まる
        let mut gba = sound_gba();
        gba.bus.write16(IO + 0x60, 0x0011);
        gba.bus.write16(IO + 0x62, 0xF080);
        gba.bus.write16(IO + 0x64, 0x8400);
        assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 1);
        record(&mut gba, 0.05);
        assert_eq!(gba.bus.read16(IO + 0x84) & 0xF, 0);
    }

    #[test]
    fn wave_plays_selected_bank() {
        let mut gba = sound_gba();
        // バンク 1 を選んでいる間は、バンク 0 に書かれる
        gba.bus.write16(IO + 0x70, 0x0040);
        for i in 0..8 {
            gba.bus.write16(IO + 0x90 + i * 2, if i < 4 { 0xFFFF } else { 0 });
        }
        gba.bus.write16(IO + 0x70, 0x0000);
        for i in 0..8 {
            gba.bus.write16(IO + 0x90 + i * 2, 0x7777);
        }
        gba.bus.write16(IO + 0x70, 0x0080);
        gba.bus.write16(IO + 0x72, 0x2000);
        gba.bus.write16(IO + 0x74, 0x8000 | (2048 - 128)); // 65536 / 128 = 512Hz
        let s = record(&mut gba, 1.0);
        assert!((511..=512).contains(&rising_edges(&s)));
        assert_eq!(peak(&s), 15 * 512);

        gba.bus.write16(IO + 0x70, 0x00C0);
        let s = record(&mut gba, 0.1);
        assert!(s[1000..].iter().all(|s| s[0] == -512), "バンク 1 は一定値 7");
    }

    #[test]
    fn noise_7bit_repeats_after_127_steps() {
        let mut gba = sound_gba();
        gba.bus.write16(IO + 0x78, 0xF000);
        // 524288 / 1 / 2^(3+1) = 32768Hz。1 サンプルで 1 ステップ
        gba.bus.write16(IO + 0x7C, 0x8039);
        let s = record(&mut gba, 0.1);
        let tail = &s[1000..];
        assert_eq!(tail[..127], tail[127..254]);
        assert!(tail[..127].iter().any(|s| s[0] > 0) && tail[..127].iter().any(|s| s[0] < 0));
        assert_ne!(tail[..64], tail[64..128]);
    }

    #[test]
    fn direct_sound_streams_by_dma() {
        let mut gba = sound_gba();
        for i in 0..0x1_0000 {
            gba.bus.write8(EWRAM + i, (i % 251) as u8);
        }
        gba.bus.write16(IO + 0x82, 0x0B04); // A: 100%、左右、タイマー 0、FIFO を空に
        gba.bus.write32(IO + 0xBC, EWRAM);
        gba.bus.write32(IO + 0xC0, IO + 0xA0);
        gba.bus.write32(IO + 0xC4, 0xB640_0000); // 32bit、FIFO、リピート。語数は無視される
        gba.bus.write16(IO + 0x100, (0x1_0000 - 1024) as u16); // 16384Hz = 2 サンプルごと
        gba.bus.write16(IO + 0x102, 0x0080);
        let s = record(&mut gba, 0.5);

        let start = s.iter().position(|s| s[0] == 256).expect("音が出ない"); // 値 1
        for i in 0..4000 {
            let want = ((1 + i) % 251) as u8 as i8 as i16 * 256;
            assert_eq!(s[start + i * 2], [want, want], "{i} 番目");
            assert_eq!(s[start + i * 2 + 1], [want, want]);
        }
        assert_ne!(gba.bus.read16(IO + 0xC6) & 0x8000, 0, "リピートの DMA は有効なまま");
    }

    #[test]
    fn power_off_silences_and_resets_psg() {
        let mut gba = sound_gba();
        gba.bus.write16(IO + 0x68, 0xF080);
        gba.bus.write16(IO + 0x6C, 0x8400);
        gba.bus.write16(IO + 0x84, 0);
        assert_eq!(gba.bus.read16(IO + 0x68), 0);
        assert_eq!(gba.bus.read16(IO + 0x82), 2);
        gba.bus.write16(IO + 0x68, 0xF080); // 切れている間は書けない
        assert_eq!(gba.bus.read16(IO + 0x68), 0);
        assert_eq!(peak(&record(&mut gba, 0.05)), 0);
    }
}
