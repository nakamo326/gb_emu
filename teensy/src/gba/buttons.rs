//! GBA のボタン。GB と共通の 8 個のマトリクスに、L と R を 1 本ずつ足す。

use gb_core::input::{ButtonState, InputSource};
use teensy4_bsp as bsp;

use bsp::hal::gpio::{Input, Port};
use bsp::hal::iomuxc::configure;
use bsp::pins::t41::{P24, P25};

use crate::input::{GpioInput, IN_CFG};

pub struct GbaButtons {
    pad: GpioInput,
    l: Input<P24>,
    r: Input<P25>,
}

impl GbaButtons {
    /// L と R は、押すと GND につながるように配線する。つながなければ、押されていない扱いになる
    pub fn new(pad: GpioInput, gpio1: &mut Port<1>, mut l: P24, mut r: P25) -> Self {
        configure(&mut l, IN_CFG);
        configure(&mut r, IN_CFG);
        Self { pad, l: gpio1.input(l), r: gpio1.input(r) }
    }

    /// KEYINPUT の並びで、押しているボタンを 1 にして返す
    pub fn poll_keys(&mut self) -> u16 {
        let st = self.pad.poll();
        [st.a, st.b, st.select, st.start, st.right, st.left, st.up, st.down, !self.r.is_set(), !self.l.is_set()]
            .into_iter()
            .enumerate()
            .fold(0, |keys, (bit, pressed)| keys | (pressed as u16) << bit)
    }
}

/// 起動時の選択画面で使う、GB と共通のボタン。
impl InputSource for GbaButtons {
    fn poll(&mut self) -> ButtonState {
        self.pad.poll()
    }
}
