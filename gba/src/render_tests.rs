//! Cortex-M7 のアセンブリで描いた結果と比べるハッシュが、PC での描画と一致すること。
//! Cortex-M7 の側は `tools/gba_m7_bench` の `compare` が確かめる。

use crate::gba::Gba;
use crate::ppu::{ScanlineSink, WIDTH};

#[path = "../../tools/gba_m7_bench/src/scenes.rs"]
mod scenes;

#[test]
fn digest_matches_cortex_m7() {
    let mut gba = Gba::new(0xEAFF_FFFEu32.to_le_bytes().to_vec(), None);
    let digest = scenes::digest(&mut gba);
    assert_eq!(digest, scenes::DIGEST, "{digest:#010x}");
}
