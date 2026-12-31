//! タイマー 4 本（プリスケーラ / カスケード / IRQ）。
//! タイマー 0 と 1 のオーバーフローは Direct Sound の再生も進める。

#[derive(Default, Clone, Copy)]
struct Timer {
    reload: u16,
    counter: u16,
    ctrl: u16,
    /// プリスケーラの端数サイクル
    acc: u32,
}

const PRESCALE_SHIFT: [u32; 4] = [0, 6, 8, 10];

pub struct Timers {
    t: [Timer; 4],
    /// 有効なタイマーのビットマスク (bit0..3)。全停止時は O(1) スキップする
    pub active_mask: u8,
    /// タイマー 0 と 1 がオーバーフローした回数。APU へ渡したら 0 に戻す
    pub(crate) overflows: [u32; 2],
}

impl Timers {
    pub fn new() -> Self {
        Self { t: [Timer::default(); 4], active_mask: 0, overflows: [0; 2] }
    }

    /// 次のタイマーオーバーフロー（IRQ またはカスケード発火）までの残りサイクル数を返す。
    /// 有効な非カスケードタイマーが無ければ `u32::MAX`。
    #[inline]
    pub fn cycles_to_next_overflow(&self) -> u32 {
        if self.active_mask == 0 {
            return u32::MAX;
        }
        let mut min_cyc = u32::MAX;
        for i in 0..4 {
            if self.active_mask & (1 << i) == 0 {
                continue;
            }
            let t = &self.t[i];
            if i > 0 && t.ctrl & 0x04 != 0 {
                continue; // カスケードは前段オーバーフローで駆動
            }
            let shift = PRESCALE_SHIFT[(t.ctrl & 3) as usize];
            let space = 0x1_0000u32 - t.counter as u32;
            let cyc = (space << shift) - t.acc;
            if cyc < min_cyc {
                min_cyc = cyc;
            }
        }
        min_cyc
    }

    /// cycles 分進め、発生した IRQ の IF ビット（bit3-6）を返す。
    #[inline]
    pub fn step(&mut self, cycles: u32) -> u16 {
        if self.active_mask == 0 {
            return 0;
        }
        self.step_active(cycles)
    }

    fn step_active(&mut self, cycles: u32) -> u16 {
        let mut irq = 0u16;
        let mut prev_overflows = 0u32;
        for i in 0..4 {
            let t = &mut self.t[i];
            if t.ctrl & 0x80 == 0 {
                prev_overflows = 0;
                continue;
            }
            let ticks = if t.ctrl & 0x04 != 0 && i > 0 {
                prev_overflows
            } else {
                let shift = PRESCALE_SHIFT[(t.ctrl & 3) as usize];
                t.acc += cycles;
                let n = t.acc >> shift;
                t.acc -= n << shift;
                n
            };
            let mut overflows = 0u32;
            if ticks > 0 {
                let space = 0x1_0000 - t.counter as u32;
                if ticks >= space {
                    let period = 0x1_0000 - t.reload as u32;
                    overflows = 1 + (ticks - space) / period;
                    t.counter = (t.reload as u32 + (ticks - space) % period) as u16;
                    if t.ctrl & 0x40 != 0 {
                        irq |= 0x08 << i;
                    }
                } else {
                    t.counter += ticks as u16;
                }
            }
            prev_overflows = overflows;
            if let Some(n) = self.overflows.get_mut(i) {
                *n += overflows;
            }
        }
        irq
    }

    pub fn read_io(&self, off: usize) -> u16 {
        let idx = (off - 0x100) / 4;
        if (off - 0x100) % 4 == 0 { self.t[idx].counter } else { self.t[idx].ctrl }
    }

    pub fn write_io(&mut self, off: usize, val: u16, mask: u16) {
        let idx = (off - 0x100) / 4;
        let t = &mut self.t[idx];
        if (off - 0x100) % 4 == 0 {
            t.reload = t.reload & !mask | val & mask;
        } else {
            let old = t.ctrl;
            t.ctrl = t.ctrl & !mask | val & mask;
            // 有効化の立ち上がりでリロード
            if old & 0x80 == 0 && t.ctrl & 0x80 != 0 {
                t.counter = t.reload;
                t.acc = 0;
            }
            // 動いたまま分周比を下げても、端数が 1 カウントを超えないようにする
            t.acc &= (1 << PRESCALE_SHIFT[(t.ctrl & 3) as usize]) - 1;
            if t.ctrl & 0x80 != 0 {
                self.active_mask |= 1 << idx;
            } else {
                self.active_mask &= !(1 << idx);
            }
        }
    }
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use super::Timers;
    use crate::test_util::{setup, step_gba};

    #[test]
    fn timer_overflow_irq() {
        let mut gba = setup(&[0xE1A0_0000; 64]);
        // タイマー0: リロード 0xFFF0、プリスケーラ 1、IRQ 有効
        gba.bus.write16(0x0400_0100, 0xFFF0);
        gba.bus.write16(0x0400_0102, 0x00C0);
        // 0x10 = 16 サイクルでオーバーフロー
        for _ in 0..16 {
            step_gba(&mut gba);
        }
        assert_ne!(gba.bus.if_ & 0x08, 0);
    }

    fn timers(regs: &[(usize, u16, u16)]) -> Timers {
        let mut timers = Timers::new();
        for &(n, reload, ctrl) in regs {
            timers.write_io(0x100 + n * 4, reload, 0xFFFF);
            timers.write_io(0x102 + n * 4, ctrl, 0xFFFF);
        }
        timers
    }

    fn counter(timers: &Timers, n: usize) -> u16 {
        timers.read_io(0x100 + n * 4)
    }

    #[test]
    fn prescalers_divide_the_clock() {
        for (select, cycles) in [(0, 1), (1, 64), (2, 256), (3, 1024)] {
            let mut t = timers(&[(0, 0, 0x80 | select)]);
            t.step(cycles * 5 - 1);
            assert_eq!(counter(&t, 0), 4, "分周 {cycles}");
            t.step(1);
            assert_eq!(counter(&t, 0), 5, "分周 {cycles}");
        }
    }

    #[test]
    fn overflow_reloads_and_drives_cascade() {
        // タイマー 0 は 16 カウントごと、タイマー 1 はその 3 回ごとにあふれる
        let mut t = timers(&[(0, 0xFFF0, 0x80), (1, 0xFFFD, 0xC4)]);
        assert_eq!(t.step(16 * 2 + 5), 0);
        assert_eq!([counter(&t, 0), counter(&t, 1)], [0xFFF5, 0xFFFF]);
        assert_eq!(t.step(11), 0x10, "割り込みは有効にしたタイマー 1 だけ");
        assert_eq!([counter(&t, 0), counter(&t, 1)], [0xFFF0, 0xFFFD]);
        assert_eq!(t.overflows, [3, 1]);
    }

    #[test]
    fn reload_takes_effect_at_overflow_or_start() {
        let mut t = timers(&[(0, 0xFF00, 0x80)]);
        t.write_io(0x100, 0x1234, 0xFFFF);
        assert_eq!(counter(&t, 0), 0xFF00, "動いている間はすぐに効かない");
        t.step(0x100);
        assert_eq!(counter(&t, 0), 0x1234);
        t.write_io(0x102, 0, 0xFFFF);
        t.step(100);
        assert_eq!(counter(&t, 0), 0x1234, "止めると値が残る");
        t.write_io(0x100, 0x5678, 0xFFFF);
        t.write_io(0x102, 0x80, 0xFFFF);
        assert_eq!(counter(&t, 0), 0x5678);
    }

    #[test]
    fn next_overflow_is_exact() {
        // 分周比を動いたまま変えて、端数を残した状態から始める
        let mut t = timers(&[(0, 0xFFFE, 0x83), (2, 0xFF00, 0xC1)]);
        t.step(1000);
        t.write_io(0x102, 0x81, 0xFFFF);
        for _ in 0..50 {
            let n = t.cycles_to_next_overflow();
            let before = t.overflows[0];
            assert_eq!((t.step(n - 1), t.overflows[0]), (0, before));
            assert!(t.step(1) != 0 || t.overflows[0] == before + 1);
        }
        assert_eq!(Timers::new().cycles_to_next_overflow(), u32::MAX);
        assert_eq!(timers(&[(1, 0, 0x84)]).cycles_to_next_overflow(), u32::MAX, "カスケードだけなら来ない");
    }
}
