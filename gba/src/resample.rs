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

#[cfg(test)]
mod tests {
    use super::*;

    /// Teensy の SAI の実レート
    const OUT_RATE: u32 = 44_116;

    fn convert(resampler: &mut Resampler, samples: &[[i16; 2]]) -> Vec<[i16; 2]> {
        let mut out = Vec::new();
        resampler.push(samples, |s| out.push(s));
        out
    }

    #[test]
    fn output_length_follows_rate() {
        for rate in [OUT_RATE, SAMPLE_RATE, 16_000] {
            let n = convert(&mut Resampler::new(rate), &vec![[0; 2]; SAMPLE_RATE as usize]).len();
            assert!(n.abs_diff(rate as usize) <= 1, "{rate}Hz で {n} サンプル");
        }
    }

    #[test]
    fn splitting_input_changes_nothing() {
        let input: Vec<[i16; 2]> = (0..2000).map(|i| [(i * 7919) as i16, (i * 104_729) as i16]).collect();
        let whole = convert(&mut Resampler::new(OUT_RATE), &input);
        let mut resampler = Resampler::new(OUT_RATE);
        let parts: Vec<_> = input.chunks(549).flat_map(|c| convert(&mut resampler, c)).collect();
        assert_eq!(whole, parts);
    }

    #[test]
    fn interpolates_between_samples() {
        // 1 サンプルに 100 ずつ上がる坂は、出力でも一定の傾きになる。左右は混ざらない
        let input: Vec<[i16; 2]> = (1..=300).map(|i| [i * 100, -i * 100]).collect();
        let out = convert(&mut Resampler::new(OUT_RATE), &input);
        for (i, &[l, r]) in out.iter().enumerate() {
            let want = i as f64 * 100.0 * SAMPLE_RATE as f64 / OUT_RATE as f64;
            assert!((l as f64 - want).abs() < 2.0 && (r as f64 + want).abs() < 2.0, "{i}: {l} {r} {want}");
        }
    }

    #[test]
    fn full_swing_does_not_overflow() {
        let input: Vec<[i16; 2]> = (0..100).map(|i| if i % 2 == 0 { [i16::MIN, i16::MAX] } else { [i16::MAX, i16::MIN] }).collect();
        for w in convert(&mut Resampler::new(OUT_RATE * 4), &input)[8..].windows(2) {
            let step = (w[1][0] as i32 - w[0][0] as i32).abs();
            assert!(step < 0x1_0000 / 5, "1 サンプルで {step} 動いた: {w:?}"); // 入力 1 つを出力 5.4 個で進む
        }
    }
}
