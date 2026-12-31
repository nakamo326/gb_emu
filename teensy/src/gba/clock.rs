//! 電源を切っても進む時計 (SNVS の SRTC)。カートリッジの時計に渡す。
//!
//! VBAT に電池をつながなければ、電源を切ると止まる。合っていなければ、書き込んだときの時刻から始める。

use super::reg::{CCM, Reg};

const SNVS: u32 = 0x400D_4000;
const LPCR: Reg = Reg(SNVS + 0x38);
const LPSRTCMR: Reg = Reg(SNVS + 0x50);
const LPSRTCLR: Reg = Reg(SNVS + 0x54);
const SRTC_ENV: u32 = 1;

/// 現地時間の 1970-01-01 からの秒数。`make gba-flash` が渡す
const FLASHED_AT: Option<&str> = option_env!("GBA_LOCAL_TIME");

/// 時計を動かす。書き込みより前の時刻を指していれば合わせる。
#[inline(never)]
#[unsafe(link_section = ".xip.boot")]
pub fn init() {
    Reg(CCM + 0x7C).modify(0, 0xF << 28); // SNVS のクロック
    let flashed_at = FLASHED_AT.and_then(|s| s.parse().ok()).unwrap_or(0);
    if LPCR.read() & SRTC_ENV != 0 && now() >= flashed_at {
        return;
    }
    LPCR.modify(SRTC_ENV, 0);
    while LPCR.read() & SRTC_ENV != 0 {}
    LPSRTCLR.write((flashed_at << 15) as u32);
    LPSRTCMR.write((flashed_at >> 17) as u32);
    LPCR.modify(0, SRTC_ENV);
    while LPCR.read() & SRTC_ENV == 0 {}
}

/// 現地時間の 1970-01-01 からの秒数。32.768kHz で進む 47bit のカウンタを読む
pub fn now() -> u64 {
    let read = || (LPSRTCMR.read(), LPSRTCLR.read());
    let mut last = read();
    loop {
        let (hi, lo) = read();
        if (hi, lo) == last {
            return (hi as u64) << 17 | lo as u64 >> 15;
        }
        last = (hi, lo);
    }
}
