# jsmolka/gba-tests テスト ROM

Jakub Smolka 氏による公開 GBA テストスイート（MIT License、`LICENSE` 参照）。ファイルは配布物から変更していない。

入手元: [jsmolka/gba-tests](https://github.com/jsmolka/gba-tests)（コミット `a7113b67e63f83a9b321696ddd7042ccfad6c881`）

| ファイル | リポジトリ内パス | 検証対象 |
|---|---|---|
| `arm.gba` | `arm/arm.gba` | ARM 命令全般（条件・分岐・フラグ・シフト・ALU・PSR・乗算・単一/半語/ブロック転送・SWP） |
| `thumb.gba` | `thumb/thumb.gba` | Thumb 命令全般（論理・シフト・算術・分岐・メモリ・LDM/STM） |
| `memory.gba` | `memory/memory.gba` | メモリミラー・VRAM/Palette/OAM バイト書込仕様 |
| `sram.gba` | `save/sram.gba` | SRAM 8bit バス（未初期化 0xFF・ミラー・16/32bit 複製読出・回転単一バイト書込） |
| `ppu_hello.gba` | `ppu/hello.gba` | PPU Mode 4 テキスト描画 (`Hello world!`) |
| `ppu_shades.gba` | `ppu/shades.gba` | PPU Mode 0 4bpp タイル＋パレット 16 階調グラデーション |
| `ppu_stripes.gba` | `ppu/stripes.gba` | PPU Mode 0 4bpp タイル 8px 縦ストライプ |

※ 同リポジトリ内の以下の ROM は `gba-core` の現スコープ外のため除外している：
- `bios/bios.gba`: 実 GBA BIOS 保護機構の検証（HLE BIOS 動作のため対象外）
- `save/flash64.gba`, `save/flash128.gba`, `save/none.gba`: Flash セーブ / セーブなし検出（現状 SRAM のみ対応）
- `nes/nes.gba`: 3 段命令プリフェッチパイプラインによる VRAM 上自己書き換えコード検証（組込み向けパイプライン近似のため対象外）
