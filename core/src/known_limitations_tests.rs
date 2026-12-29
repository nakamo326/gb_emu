//! 実機と違うと分かっていて、通常のゲームへの影響が小さいため直していない動作。
//!
//! 直したときは対応するテストが落ちるので、テストごと消し、合格するようになった検証 ROM を
//! `conformance_tests.rs` に足す。右の ROM は [game-boy-test-roms v7.0] のうち、これが原因で不合格になる
//! 主なもの。合否の一覧は `docs/test_rom_results.md` にある。
//!
//! | 制限 | 不合格になる主な ROM |
//! |---|---|
//! | モード 3 の長さが固定 | gambatte `sprites` / `window`、mooneye `intr_2_mode0_timing` |
//! | 1 行をまとめて描画し、行の途中のレジスタ変更を反映しない | mealybug-tearoom-tests、cgb-acid-hell |
//! | OAM DMA は内容を一度にコピーし、転送中も OAM 以外を正しく読める | gambatte `oamdma`、strikethrough |
//! | CGB パレット RAM をモード 3 中も読み書きできる | gambatte `cgbpal_m3` |
//!
//! 未定義命令が NOP になること（gambatte `undef_ops`）は `cpu.rs`、MBC3 の時計がないことは `cartridge.rs`、
//! シリアルの相手がいないことは `serial.rs` のテストが表す。次のものにはテストがない。
//!
//! | 制限 | 不合格になる主な ROM |
//! |---|---|
//! | 割り込みの受付を命令の最後の 1 M-cycle まで遅らせていない | gambatte `halt` / `irq_precedence` |
//! | APU は M-cycle 単位。Frame Sequencer は DIV と連動しない | SameSuite `apu`、blargg `dmg_sound` 09・10・12 |
//! | DMG の OAM 破壊バグがない | blargg `oam_bug` |
//! | CGB での DMG 互換モード、SGB、複数ゲーム入りの MBC1M がない | mooneye の `-C` / `-S` 系 |
//!
//! [game-boy-test-roms v7.0]: https://github.com/c-sp/game-boy-test-roms/releases/tag/v7.0

use crate::bootrom::Bootrom;
use crate::mmu::Mmu;
use crate::platform::NullCartridge;

const LCD_ON: u8 = 0x80;
const M_CYCLES_PER_LINE: usize = 114;

fn mmu() -> Mmu<NullCartridge> {
    Mmu::new(Bootrom::disabled(), NullCartridge)
}

fn advance(mmu: &mut Mmu<NullCartridge>, m_cycles: usize) {
    for _ in 0..m_cycles {
        mmu.ppu.emulate_cycle();
    }
}

/// 2 行目でモード 3 が続く M-cycle 数。
fn mode3_length(lcdc: u8, scx: u8, wx: u8, sprites: u16) -> usize {
    let mut m = mmu();
    for i in 0..sprites {
        for (offset, val) in [(0, 16), (1, 8 + i as u8 * 8), (2, 0), (3, 0)] {
            m.write(0xFE00 + i * 4 + offset, val);
        }
    }
    m.write(0xFF43, scx);
    m.write(0xFF4B, wx);
    m.write(0xFF40, LCD_ON | lcdc);
    advance(&mut m, M_CYCLES_PER_LINE);
    (0..M_CYCLES_PER_LINE)
        .filter(|_| {
            let drawing = m.read(0xFF41) & 3 == 3;
            advance(&mut m, 1);
            drawing
        })
        .count()
}

/// 実機では、SCX の端数・Window・スプライトのどれがあっても延びる。
#[test]
fn mode3_length_is_constant() {
    let base = mode3_length(0x01, 0, 0, 0);
    assert!(base > 0);
    assert_eq!(mode3_length(0x01, 7, 0, 0), base, "SCX");
    assert_eq!(mode3_length(0x21, 0, 87, 0), base, "Window");
    assert_eq!(mode3_length(0x03, 0, 0, 10), base, "スプライト");
}

/// 実機では、行の左側は変更前、右側は変更後の色になる。
#[test]
fn register_changes_in_the_middle_of_a_line_are_not_visible() {
    let mut m = mmu();
    m.write(0xFF47, 0x00);
    m.write(0xFF40, LCD_ON | 0x01);
    advance(&mut m, M_CYCLES_PER_LINE + 40);
    assert_eq!(m.read(0xFF41) & 3, 3);
    m.write(0xFF47, 0xFF);
    advance(&mut m, M_CYCLES_PER_LINE);
    let line = &m.ppu.pixel_buffer()[160..320];
    assert!(line.iter().all(|&p| p == line[0]));
}

/// 実機では、転送元と同じバスを CPU が読むと転送中のバイトが見え、転送元を途中で書き換えると
/// 残りの転送に反映される。
#[test]
fn oam_dma_does_not_conflict_with_the_cpu() {
    let mut m = mmu();
    m.write(0xC09F, 0x5A);
    m.write(0xFF46, 0xC0);
    m.advance_oam_dma(10);
    assert_eq!((m.read(0xFE9F), m.read(0xC09F)), (0xFF, 0x5A));
    m.write(0xC09F, 0xA5);
    m.advance_oam_dma(152);
    assert_eq!(m.read(0xFE9F), 0x5A);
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
