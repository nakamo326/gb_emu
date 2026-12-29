# Mooneye Test Suite

[Mooneye Test Suite](https://github.com/Gekkio/mooneye-test-suite) の `acceptance/` のうち、合格している ROM（MIT License、`LICENSE` 参照）。`core/src/conformance_tests.rs` が実行する。

ビルド済みの ROM は [game-boy-test-roms v7.0](https://github.com/c-sp/game-boy-test-roms/releases/tag/v7.0)（mooneye-test-suite `8d742b9d55`）から変更せずに取り出した。ディレクトリ構成も元のまま。SHA-256 は `SHA256SUMS` にある（`sha256sum -c SHA256SUMS` で確認できる）。

名前の末尾は合格する機種を表す（`-GS` は DMG と SGB、`-dmgABCmgb` は DMG と MGB。何もなければ全機種）。何を確かめているかは、元リポジトリの同名の `.s` にコメントで書かれている。

ROM を足すときは、このディレクトリに置いて `conformance_tests.rs` の本数と `SHA256SUMS` を更新する。
