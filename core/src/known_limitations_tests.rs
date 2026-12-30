//! 実機と違うと分かっていて、通常のゲームへの影響が小さいため直していない動作。
//!
//! 直したときは対応するテストが落ちるので、テストごと消し、合格するようになった検証 ROM を
//! `conformance_tests.rs` に足す。右の ROM は [game-boy-test-roms v7.0] のうち、これが原因で不合格になる
//! 主なもの。合否の一覧は `docs/test_rom_results.md` にある。
//!
//! | 制限 | 不合格になる主な ROM |
//! |---|---|
//! | モード 3 の長さは M-cycle 単位で、行の途中で SCX やスプライトを変えても変わらない | mooneye `hblank_ly_scx_timing` |
//! | 行の途中のレジスタ変更は M-cycle (4 画素) 単位で反映し、タイル取得の途中の状態は再現しない | mealybug-tearoom-tests、cgb-acid-hell |
//! | CGB パレット RAM をモード 3 中も読み書きできる | gambatte `cgbpal_m3` |
//!
//! 未定義命令が NOP になること（gambatte `undef_ops`）は `cpu.rs`、
//! シリアルの相手がいないことは `serial.rs` のテストが表す。次のものにはテストがない。
//!
//! | 制限 | 不合格になる主な ROM |
//! |---|---|
//! | 割り込みの受付を命令の最後の 1 M-cycle まで遅らせていない | gambatte `halt` / `irq_precedence` |
//! | 倍速では、モード 2 とその割り込みが LY=LYC と同時に始まる。実機では 1 M-cycle（倍速）早いとみられる | gambatte の `_ds` 系 |
//! | DMG で WX=166 のとき、次の行全体が Window になる不具合がない | gambatte `window` の `wxA6` |
//! | 始まった Window の WX をもう一度通ると 1 画素ずれる不具合がない | mealybug-tearoom-tests `m3_wx_4_change` / `m3_wx_5_change` |
//! | APU は M-cycle 単位。Frame Sequencer は DIV と連動しない | SameSuite `apu`、blargg `dmg_sound` 09・10・12 |
//! | CPU・PPU・APU の間の 1 M-cycle 未満のずれを再現しない。倍速を切り替えるたびに変わる | gambatte `speedchange` / `lcd_offset` / `enable_display` / `display_startstate` |
//! | TAC の下位 2bit が 0 でないとき、倍速の切り替えで TIMA が 1 M-cycle 進まない | gambatte `speedchange` の `tima01`–`tima03` |
//! | HALT と HBlank が同時に始まったとき、その回の HBlank DMA を送らない | gambatte `dma` の `hdma_late_m0halt` |
//! | DMG の OAM 破壊バグがない | blargg `oam_bug` |
//! | OAM DMA の転送中も PPU は OAM を読め、スプライトが消えない | gambatte `oamdma` の `late_sp` / `late_halt_stat`、strikethrough |
//! | HDMA と OAM DMA が重なっても競合しない | gambatte `dma` の `hdma_transition_oamdma`、`oamdma` の `hdmasrc0000` |
//! | 0xFEA0–0xFEFF は常に 0xFF が読める。実機では DMG なら 0x00、CGB では機種ごとに違う | gambatte `oamdma` の `busypushFEA1` / `busypushFF01` |
//! | CGB での DMG 互換モード、SGB がない | mooneye の `-C` / `-S` 系 |
//!
//! [game-boy-test-roms v7.0]: https://github.com/c-sp/game-boy-test-roms/releases/tag/v7.0

use crate::bootrom::Bootrom;
use crate::mmu::Mmu;
use crate::platform::NullCartridge;

const LCD_ON: u8 = 0x80;

fn mmu() -> Mmu<NullCartridge> {
    Mmu::new(Bootrom::disabled(), NullCartridge)
}

fn advance(mmu: &mut Mmu<NullCartridge>, m_cycles: usize) {
    for _ in 0..m_cycles {
        mmu.ppu.emulate_cycle();
    }
}

/// 実機では、モード 3 の間は書き込みが無視され、読み出しは 0xFF になる。
#[test]
fn cgb_palette_ram_is_accessible_during_mode3() {
    let mut m = mmu();
    m.set_cgb_mode(true);
    m.write(0xFF40, LCD_ON);
    advance(&mut m, 40);
    assert_eq!(m.read(0xFF41) & 3, 3);
    m.write(0xFF68, 0);
    m.write(0xFF69, 0x5A);
    assert_eq!(m.read(0xFF69), 0x5A);
}
