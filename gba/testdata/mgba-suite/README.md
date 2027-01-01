# mGBA suite

Jeffrey Pfau 氏（mGBA の作者）による検証 ROM [mgba-emu/suite](https://github.com/mgba-emu/suite)（コミット `e6942030d25ffe3ba76c72b73a86da073ec857cc`）。`gba/examples/conformance.rs` が実行し、合格した項目の数を [docs/gba_test_rom_results.md](../../../docs/gba_test_rom_results.md) に記録する。

配布元にはビルド済みの ROM がないため、`build.sh` でビルドしたものを置いている。不合格の項目も含む。

元のソースとの違いは 1 つ。元は mGBA 以外で動かしても `0x04FFF600` 番地にログを書くが、mGBA が答えたときだけ書くようにした。同梱の ROM を作った時点の `gba-core` が、この番地への書き込みを割り込みのレジスタへの書き込みとして扱い、途中で止まったため。今は元のままでも割り込みは壊れない。

## ライセンス

| 部分 | ライセンス |
|---|---|
| suite 本体 | MIT License（`LICENSE`） |
| [libgba](https://github.com/devkitPro/libgba) | LGPL 2.0、静的リンクの例外つき（`LICENSE-libgba`）。This program is based in part on the work of devkitPro (https://devkitpro.org). |
| [devkitarm-crtls](https://github.com/devkitPro/devkitarm-crtls) の起動処理 | [MPL 2.0](https://mozilla.org/MPL/2.0/)。無改変で、ソースは `build.sh` にあるコミット |
| newlib | BSD 系（`LICENSE-newlib`） |
