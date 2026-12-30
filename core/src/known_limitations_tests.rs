//! 実機と違うと分かっていて、通常のゲームへの影響が小さいため直していない動作。
//!
//! 直したときは表から消し、合格するようになった検証 ROM を `conformance_tests.rs` に足す。
//! 今の動作を固定するテストを置いたときは、それも消す。右の ROM は [game-boy-test-roms v7.0] のうち、これが原因で不合格になる
//! 主なもの。合否の一覧は `docs/test_rom_results.md` にある。
//!
//! | 制限 | 不合格になる主な ROM |
//! |---|---|
//! | モード 3 の長さは M-cycle 単位で、行の途中で SCX やスプライトを変えても変わらない | mooneye `hblank_ly_scx_timing` |
//! | 行の途中のレジスタ変更は M-cycle (4 画素) 単位で反映し、タイル取得の途中の状態は再現しない | mealybug-tearoom-tests、cgb-acid-hell |
//! | HBlank 割り込みを IF に見えてから受け付けるまでの遅れを、M-cycle 単位でしか再現しない。SCX の端数で遅れが変わる | gambatte `halt` / `irq_precedence` / `m2int_m0irq` |
//! | CGB で、行の境目の 1 M-cycle 前に書いた LYC が、その境目の割り込みにもう反映される。実機ではさらに 1 M-cycle 遅いとみられる | gambatte `lycEnable` の `late_ff45_enable` |
//! | 倍速では、LY の変化とモード 2 の割り込みが LY=LYC と同時で、PPU の割り込みが IF に見えると同時に受け付けられる。実機では、どちらも 1 M-cycle（倍速）ずれるとみられる | gambatte の `_ds` 系 |
//! | DMG で WX=166 のとき、次の行全体が Window になる不具合がない | gambatte `window` の `wxA6` |
//! | 始まった Window の WX をもう一度通ると 1 画素ずれる不具合がない | mealybug-tearoom-tests `m3_wx_4_change` / `m3_wx_5_change` |
//! | APU は M-cycle 単位（倍速の半 M-cycle 境界や起動直後の CH1 位相などは未再現） | SameSuite `apu`、gambatte `sound` |
//! | CPU・PPU・APU の間の 1 M-cycle 未満のずれを再現しない。倍速を切り替えるたびに変わる | gambatte `speedchange` / `lcd_offset` / `enable_display` / `display_startstate` / `cgbpal_m3` |
//! | 倍速の切り替えの前後で、256 M-cycle ごとに進む TIMA が 1 ずれることがある | gambatte `speedchange` の `tima00` |
//! | HALT と HBlank が同時に始まったとき、その回の HBlank DMA を送らない | gambatte `dma` の `hdma_late_m0halt` |
//! | DMG の OAM 破壊バグがない | blargg `oam_bug` |
//! | モード 3 の間に OAM DMA が転送中でも、スプライトのタイル番号と属性が化けない | strikethrough |
//! | HDMA と OAM DMA が重なっても競合しない | gambatte `dma` の `hdma_transition_oamdma`、`oamdma` の `hdmasrc0000` |
//! | CGB の 0xFEA0–0xFEFF を、欠けのない RAM として扱う。実機では機種ごとに一部のビットが欠けるか、番地で決まる値が読める | なし |
//! | CGB での DMG 互換モード、SGB がない | mooneye の `-C` / `-S` 系 |
//!
//! シリアルの相手がいないことは `serial.rs` のテストが表す。
//!
//! [game-boy-test-roms v7.0]: https://github.com/c-sp/game-boy-test-roms/releases/tag/v7.0
