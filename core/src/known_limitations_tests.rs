//! 実機と違うと分かっていて、通常のゲームへの影響が小さいため直していない動作。
//!
//! 直したときは表から消し、合格するようになった検証 ROM を `conformance_tests.rs` に足す。
//! 今の動作を固定するテストを置いたときは、それも消す。右の ROM は [game-boy-test-roms v7.0] のうち、これが原因で不合格になる
//! 主なもの。合否の一覧は `docs/test_rom_results.md` にある。
//!
//! | 制限 | 不合格になる主な ROM |
//! |---|---|
//! | モード 3 の長さは M-cycle 単位で、行の途中で SCX やスプライトを変えても変わらない | mealybug-tearoom-tests |
//! | 行の途中のレジスタ変更は M-cycle (4 画素) 単位で反映し、タイル取得の途中の状態は再現しない | mealybug-tearoom-tests、cgb-acid-hell |
//! | CGB で、VBlank か LY=LYC の割り込みで HALT から起きる時刻が 1 M-cycle 早いことがある | gambatte `halt` の `m1int_ly_2` / `lycirq_m2stat_2` |
//! | 倍速では、LY の変化とモード 2 の割り込みが LY=LYC と同時で、PPU の割り込みが IF に見えると同時に受け付けられ、CGB の LYC への書き込みもすぐ効く。実機では、いずれも 1 M-cycle（倍速）ずれるとみられる | gambatte の `_ds` 系 |
//! | DMG で WX=166 のとき、次の行全体が Window になる不具合がない | gambatte `window` の `wxA6` |
//! | 始まった Window の WX をもう一度通ると 1 画素ずれる不具合がない | mealybug-tearoom-tests `m3_wx_4_change` / `m3_wx_5_change` |
//! | APU は M-cycle 単位（倍速の半 M-cycle 境界などは未再現） | SameSuite `apu`、gambatte `sound` |
//! | CPU・PPU・APU の間の 1 M-cycle 未満のずれを再現しない。倍速を切り替えるたびに変わる | gambatte `speedchange` / `lcd_offset` / `enable_display` / `display_startstate` / `cgbpal_m3` |
//! | 倍速の切り替えの前後で、256 M-cycle ごとに進む TIMA が 1 ずれることがある | gambatte `speedchange` の `tima00` |
//! | HALT と HBlank が同時に始まったとき、その回の HBlank DMA を送らない | gambatte `dma` の `hdma_late_m0halt` |
//! | DMG の OAM 破壊バグがない | blargg `oam_bug` |
//! | モード 3 の間に OAM DMA が転送中でも、スプライトのタイル番号と属性が化けない | strikethrough |
//! | HDMA と OAM DMA が重なっても競合しない | gambatte `dma` の `hdma_transition_oamdma`、`oamdma` の `hdmasrc0000` |
//! | CGB での DMG 互換モード、SGB がない | mooneye の `-C` / `-S` 系 |
//!
//! 次の動作は、原因が分かっていて再現もできるが、ゲームに影響する経路を説明できないので取り入れない。
//!
//! | 再現しない動作 | 不合格になる主な ROM |
//! |---|---|
//! | CH1 のスイープのオーバーフローは 1 M-cycle 遅れて効く。DIV-APU のエッジと同じ M-cycle（CGB では直前も）のトリガーは、エッジの後の扱いになる | gambatte `sound` の `init_reset_sweep_counter_timing` / `init_reset_env_counter_timing` |
//! | DMG で CH3 の動作中に Wave RAM を読み書きできるのは、CH3 が読むのと同じ瞬間だけ。いつも読み書きできないものとして扱う | blargg `dmg_sound` の 09・12、gambatte `sound` の `ch3_reset_nr4init` |
//! | DIV-APU の bit が 1 の間に APU の電源を入れると、最初の Frame Sequencer のステップが飛ぶ | gambatte `sound` の `init_reset` / `late_reset_nr52` |
//! | DMG では、APU の電源を切っても Length カウンターが残り、切っている間も NRx1 の長さを書ける | blargg `dmg_sound` の 08・11 |
//! | シリアルのクロックは DIV と同じカウンタで動き、転送中の SB は 1 bit ずつずれる。相手がいないので、書いてから一定の時間で終わるものとして扱う | mooneye `boot_sclk_align-dmgABCmgb`、gambatte `serial` |
//! | HALT の間は OAM DMA の転送が止まる | gambatte `oamdma` の `oamdmasrc80_halt_*` |
//! | OAM DMA は 1 M-cycle に 1 バイトずつ転送し、その間に同じバスへアクセスした CPU とは競合する。最初のバイトを転送するときに、まとめてコピーする | gambatte `oamdma` |
//! | 走査 (モード 2) の途中で OAM DMA が始まるか終わると、転送中に順番が来たスプライトだけが消える。走査が終わるときに転送中かどうかで、行ごとに決める | gambatte `oamdma` の `late_sp*` |
//! | CGB の 0xFEA0–0xFEFF は RAM か、番地で決まる値で、機種ごとに違う。使用禁止の領域なので 0 を返す | gambatte `oamdma` の `busypushFEA1` / `busypushFF01` |
//! | HBlank DMA の始まりが、SCX の端数によって 1 M-cycle 遅れる。同じ M-cycle に割り込みを受け付けられるときは、割り込みが先になる | gambatte `dma` の `hdma_start`、`irq_precedence` の `late_hdma_vs_*` |
//! | HBlank DMA は、HBlank に入ったときに実行していた命令が終わってから送る。それまでの書き込みは、そのブロックに間に合う | gambatte `dma` の `hdma_late_destl` / `hdma_late_length` / `hdma_late_wrambank` |
//! | LY が変わるのと同じ M-cycle に、LYC を今の行から次の行の番号へ変えると、割り込みが起きない | gambatte `lycEnable` の `ff45_enable_weirdpoint` / `lyc153_late_ff45_enable` |
//! | CGB では、行の境目や HBlank の始まりと同じ M-cycle に STAT か LYC へ書いても、そこでの割り込みに間に合わない。LYC はさらに 1 M-cycle 遅れて効く。DMG と同じく、書いた M-cycle から効くものとして扱う | gambatte `lycEnable` / `m0enable` / `m1` / `m2enable` の、DMG と CGB で期待値が違うもの |
//! | 割り込みは IF に見えた 1 M-cycle 後に受け付けられ、その間に IF を書くか、割り込みに応じると取り消される。IF に立つのと受け付けは同時とし、PPU の割り込みは受け付ける時刻に、タイマーとシリアルは要求の時刻に合わせる | gambatte `ly0` / `m1` / `m2int_m0irq` / `tima` / `irq_precedence` |
//! | HALT からタイマー・シリアル・Joypad の割り込みで起きるときは、1 M-cycle 余分にかかる | gambatte `tima` |
//! | VBlank の最後の 1 M-cycle は、STAT にモード 0 が見える | gambatte `ly0` の `lycint152_ly0stat`、`enable_display` の `frame1_m2stat_count` |
//! | LY が変わる 1 M-cycle の間は、LYC がどの値でも LY=LYC にならない。153 行目では、LY が 0 に戻ってから LYC と比べられるまでにも間がある。LY の 153 が 1 M-cycle 長く見えるものとして、割り込みの時刻だけを合わせる | gambatte `lycEnable` / `ly0` / `lycint_lycflag` |
//! | HBlank 割り込みを受け付ける時刻は、モード 3 の長さの端数・機種・HALT 中かどうかの組で決まる。端数があれば 1 M-cycle 遅れるものとして扱う | gambatte `halt` / `m0enable` / `m2int_m0irq` |
//! | LCD を ON にした直後の行は、画素を出し始めるのが 1 M-cycle 早く、モード 3 もその分だけ短い | gambatte `enable_display` の `frame0_*` |
//! | モード 3 の最初の 1 M-cycle に SCX の下位 3 bit を変えると、画素の位置だけでなくモード 3 の長さも変わる | gambatte `m2int_m3stat` の `late_scx4` |
//! | LY=WY の比較は、行末に今の行と次の行の番号で 1 度ずつ行われ、時刻が機種と速度で変わる。行の先頭と、WY か LCDC を書いたときに比べる | gambatte `window` の `late_wy_*` / `late_enable_afterVblank` |
//! | Window に関わる書き込みが WX との比較に間に合うかは、レジスタと機種で 1〜3 ドット違う。Window を無効にして BG に戻る位置も、CGB では 2 ドット違う | mealybug-tearoom-tests `m3_lcdc_win_en_change_multiple_wx`、gambatte `window` の `late_disable` / `late_reenable` / `late_wx` |
//! | 行の途中で Window を無効にしても、Window が画素の出力を止めていた 6 ドットまでの分だけ、その行の残りの画素とモード 3 の終わりが遅れる | gambatte `window` の `late_disable` / `late_reenable` |
//! | DMG では、WX=166 で右端の 1 画素だけに出る Window はモード 3 を延ばさない | gambatte `window` の `m2int_wxA6_*` |
//! | CGB のパレット RAM は、モード 3 より CPU の 1 M-cycle だけ遅れて塞がり、同じだけ遅れて開く。モード 3 が終わればすぐ開くものとし、倍速でも最初の 1 M-cycle（通常速度）を空ける | gambatte `cgbpal_m3` |
//!
//! シリアルの相手がいないことは `serial.rs` のテストが表す。
//!
//! [game-boy-test-roms v7.0]: https://github.com/c-sp/game-boy-test-roms/releases/tag/v7.0
