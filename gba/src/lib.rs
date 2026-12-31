//! ゲームボーイアドバンス (AGB) エミュレーションコア。
//!
//! gb-core と同様に no_std（+alloc）で、プラットフォーム非依存。
//! ホスト側は [`gba::Gba`] を生成し、`run_frame()` → framebuffer 描画 →
//! `set_keys()` のループを回す。
//!
//! # 分かっていて再現しないもの
//!
//! - **命令と DMA にかかる時間**: 命令はほぼ一律 3 サイクル、DMA は 0 サイクルとする。ウェイト
//!   ステートまで数えると実行する命令が増え、Teensy の 1 フレームの予算に収まらない
//! - **通信ケーブルとワイヤレスアダプタ**: SIO のレジスタは 0 が読め、割り込みも起きない
//! - **先読みした命令**: 次の命令を書き換えると、書き換えた後の命令を実行する。jsmolka の
//!   `nes.gba` が調べる動作で、ファミコンミニの一部が使うとされる。判定を足すと、すべての
//!   ストア命令が遅くなる
//! - **DMA3 の映像キャプチャ**と、太陽・ジャイロなど時計以外のカートリッジの部品

#![cfg_attr(not(test), no_std)]

#[cfg(feature = "alloc")]
extern crate alloc;

pub mod apu;
pub mod bus;
pub mod cpu;
pub mod dma;
pub mod gba;
pub mod ppu;
pub mod resample;
#[cfg(feature = "alloc")]
pub mod rtc;
pub mod save;
pub mod timer;

// 単体テストは各ソースの `mod tests` にあり、ここに並べるのは全体を通すテスト
#[cfg(all(test, feature = "alloc", not(feature = "scanline-only")))]
mod fuzz_tests;
#[cfg(all(test, not(feature = "alloc")))]
mod no_alloc_tests;
#[cfg(all(test, feature = "alloc", not(feature = "scanline-only")))]
mod ppu_model_tests;
#[cfg(all(test, feature = "alloc"))]
mod reference_tests;
#[cfg(all(test, feature = "alloc"))]
mod suite_tests;
#[cfg(all(test, feature = "alloc"))]
mod test_util;
