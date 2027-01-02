#![cfg_attr(not(test), no_std)]

// 正解画像は RGB555 と対応するため、RGB565 出力では比較しない
#[cfg(all(test, not(feature = "rgb565-output")))]
mod acid2_tests;
pub mod apu;
pub mod bootrom;
#[cfg(test)]
mod conformance_tests;
pub mod cartridge;
mod compat_colors;
pub mod cpu;
#[cfg(test)]
mod fuzz_tests;
#[cfg(test)]
mod known_limitations_tests;
pub mod gameboy;
pub mod hram;
mod huc3;
pub mod input;
pub mod joypad;
pub mod mmu;
pub mod oam_dma;
pub mod platform;
pub mod ppu;
mod rtc;
pub mod serial;
pub mod timer;
pub mod wram;
