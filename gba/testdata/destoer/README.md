# destoer/gba_tests テスト ROM

Michael Loftus (destoer) 氏による公開 GBA ハードウェアテスト ROM と正解画像（MIT License、`LICENSE` 参照）。ファイルは配布物から変更していない。

入手元: [destoer/gba_tests](https://github.com/destoer/gba_tests)（コミット `d714cda49375b84183f8437b35848adb80c19562`）

| ファイル | リポジトリ内パス | 検証対象 |
|---|---|---|
| `cond_invalid.gba` | `cond_invalid/cond_invalid.gba` | ARM 無効条件コード `0xF (NV)` が全 16 通りの NZCV フラグで未実行となること |
| `if_ack.gba` | `if_ack/if_ack.gba` | VBlank 発生時の `IF` 反映と 1 書込クリア挙動 |
| `window_midframe.gba` | `window_midframe/window_midframe.gba` | フレーム途中での `WIN0V` 動的書換と VBlank 中ラッチ更新 |
| `window_midframe.png` | `window_midframe/expected.png` | `window_midframe.gba` の実機期待画面 (240×160) |
