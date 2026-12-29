# jsmolka/gba-tests テスト ROM

Jakub Smolka 氏による公開 GBA テストスイート（MIT License、`LICENSE` 参照）。ファイルは配布物から変更していない。

入手元: [jsmolka/gba-tests](https://github.com/jsmolka/gba-tests)（コミット `a7113b67e63f83a9b321696ddd7042ccfad6c881`）

| ファイル | リポジトリ内パス | 検証対象 | SHA-256 |
|---|---|---|---|
| `arm.gba` | `arm/arm.gba` | ARM 命令全般（条件・分岐・フラグ・シフト・ALU・PSR・乗算・単一/半語/ブロック転送・SWP） | `77ee88662552bdc885c1080c0172ff119d54db791bd73b21808cf1ff1fe5b40e` |
| `thumb.gba` | `thumb/thumb.gba` | Thumb 命令全般（論理・シフト・算術・分岐・メモリ・LDM/STM） | `b5cb2291df4ab314b31c598acd9bff2ccfa0b38efff29daadfe97422ce369b67` |
| `memory.gba` | `memory/memory.gba` | メモリミラー・VRAM/Palette/OAM バイト書込仕様 | `21024fb6aae6343f5f0466dd54e3149de1fbeb23f78e7d85a015c983684d2f87` |
| `sram.gba` | `save/sram.gba` | SRAM 8bit バス（未初期化 0xFF・ミラー・16/32bit 複製読出・回転単一バイト書込） | `a37ad99c31e3f805eb05a00e498b65bd78e6f43a0a139cd695bea1f88229af2c` |
| `ppu_hello.gba` | `ppu/hello.gba` | PPU Mode 4 テキスト描画 (`Hello world!`) | `38aed48b67bc0f701e8aa222b0c3334bd306bd29888707bb7224d81f5576c264` |
| `ppu_shades.gba` | `ppu/shades.gba` | PPU Mode 0 4bpp タイル＋パレット 16 階調グラデーション | `127ce348f17e4d5fd8a0821a7af757eda6109c66c9f7b8f7d1e0fa31831b407d` |
| `ppu_stripes.gba` | `ppu/stripes.gba` | PPU Mode 0 4bpp タイル 8px 縦ストライプ | `80d6cc05b5f289b9a2392621fc245270f08e9f0d77fd33982120cef240f5a504` |

※ 同リポジトリ内の以下の ROM は `gba-core` の現スコープ外のため除外している：
- `bios/bios.gba`: 実 GBA BIOS 保護機構の検証（HLE BIOS 動作のため対象外）
- `save/flash64.gba`, `save/flash128.gba`, `save/none.gba`: Flash セーブ / セーブなし検出（現状 SRAM のみ対応）
- `nes/nes.gba`: 3 段命令プリフェッチパイプラインによる VRAM 上自己書き換えコード検証（組込み向けパイプライン近似のため対象外）
