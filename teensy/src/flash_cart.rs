//! Flash に埋め込んだ ROM (`include_bytes!`) のカートリッジ。
//! 実カートリッジなしで動作確認するときに使う。
//!
//! バンク切替の直後は Flash のキャッシュミスが集中し、1 フレームだけ予算の 3〜5 倍かかることがある。
//! 切替のたびに 16KB を RAM へ写す方法も実機で測ったが、コピーの負担が上回ったので採用していない。

use core::ptr::addr_of_mut;
use gb_core::cartridge::{Cartridge, ram_size};

pub type FlashCart = Cartridge<&'static [u8], &'static mut [u8]>;

// 外部 RAM 最大サイズ。ポケモンクリスタル (64KB) を含め、使用する ROM のうち最大のものに合わせる。
const MAX_RAM: usize = 0x10000;

// DMA の転送対象でないため、OCRAM (uninit セクション) に置いて DTCM のスタック予算を節約する。
#[unsafe(link_section = ".uninit.CART_RAM")]
static mut CART_RAM: core::mem::MaybeUninit<[u8; MAX_RAM]> = core::mem::MaybeUninit::uninit();

/// `CART_RAM` を占有するため、起動時に 1 回だけ呼ぶこと。
pub fn new(rom: &'static [u8]) -> FlashCart {
    let size = ram_size(rom);
    assert!(size <= MAX_RAM, "cartridge RAM size exceeds MAX_RAM buffer");
    let ram = unsafe {
        let ptr = addr_of_mut!(CART_RAM) as *mut u8;
        core::ptr::write_bytes(ptr, 0, MAX_RAM);
        core::slice::from_raw_parts_mut(ptr, size)
    };
    Cartridge::new(rom, ram)
}
