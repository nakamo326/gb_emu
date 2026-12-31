//! APU の音を、出力先のレートへ直線補間で直す。

use crate::apu::SAMPLE_RATE;

pub struct Resampler {
    /// 出力 1 サンプルで進む入力の長さ (16.16 固定小数点)
    step: u32,
    /// 前回の最後のサンプル
    prev: [i16; 2],
    /// `prev` から次のサンプルまでの位置 (16.16 固定小数点)
    pos: u32,
}

impl Resampler {
    pub const fn new(out_rate: u32) -> Self {
        Self { step: ((SAMPLE_RATE as u64 * 65536) / out_rate as u64) as u32, prev: [0; 2], pos: 0 }
    }

    /// 続きのサンプルを渡し、直した結果を 1 つずつ `out` で受け取る。
    pub fn push(&mut self, samples: &[[i16; 2]], mut out: impl FnMut([i16; 2])) {
        for &next in samples {
            while self.pos < 0x1_0000 {
                let t = (self.pos >> 1) as i32;
                out([0, 1].map(|i| {
                    let (a, b) = (self.prev[i] as i32, next[i] as i32);
                    (a + ((b - a) * t >> 15)) as i16
                }));
                self.pos += self.step;
            }
            self.pos -= 0x1_0000;
            self.prev = next;
        }
    }
}
