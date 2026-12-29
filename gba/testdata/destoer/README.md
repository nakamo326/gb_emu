# destoer/gba_tests テスト ROM

Michael Loftus (destoer) 氏による公開 GBA ハードウェアテスト ROM と正解画像（MIT License、`LICENSE` 参照）。ファイルは配布物から変更していない。

入手元: [destoer/gba_tests](https://github.com/destoer/gba_tests)（コミット `d714cda49375b84183f8437b35848adb80c19562`）

| ファイル | リポジトリ内パス | 検証対象 | SHA-256 |
|---|---|---|---|
| `cond_invalid.gba` | `cond_invalid/cond_invalid.gba` | ARM 無効条件コード `0xF (NV)` が全 16 通りの NZCV フラグで未実行となること | `86ce3bf5c4e8caaaa5af9eb78f3b5b0b20df6b788a5207bdafa9c955d874d94c` |
| `if_ack.gba` | `if_ack/if_ack.gba` | VBlank 発生時の `IF` 反映と 1 書込クリア挙動 | `47fd23b01d4f2e77002e45fba8bcb2e8f4ad716ea7c8856c3df70cc9aed28b17` |
| `window_midframe.gba` | `window_midframe/window_midframe.gba` | フレーム途中での `WIN0V` 動的書換と VBlank 中ラッチ更新 | `a6b78ea54627c3642f4fbc205de62d18748b93e0014b6142496a1ecad640d639` |
| `window_midframe.png` | `window_midframe/expected.png` | `window_midframe.gba` の実機期待画面 (240×160) | `0aaf83508216c1750de013ef7b7621f027d2606445376e7a7dc3caab242d2df3` |
