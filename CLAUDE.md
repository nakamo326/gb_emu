# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

**重要: このプロジェクトでは日本語で回答してください。**

## Git コミット方針

コミットは意味のある最小単位で行う。1つのコミットに複数の独立した変更を混在させない。

## ビルドと実行

```bash
cargo test --workspace --release
cd teensy && make ROM=/path/to/game.gb build        # 埋め込み ROM
cd teensy && make FEATURES=real-cart build          # 実カートリッジ
```

高速パス（`run_frame`）を変更したら、差分ファジングのシードを増やして `step()` との一致を確認し、効果は `tools/m7_bench`（QEMU 上の Cortex-M7 命令数）で測る。

```bash
FUZZ_BASE=1000000 FUZZ_SEEDS=5000 cargo test -p gb-core --release fuzz
cd tools/m7_bench && cargo run --release
```

ファジングは2経路の一致しか見ないので、実機との一致は検証 ROM（`core/src/conformance_tests.rs`、`acid2_tests.rs`）で確認する。

動作対象は Teensy 4.1（`teensy/`）。PC 向けの画面・音声・入力はなく、`host/examples/` に調査用のツールだけがある。

```bash
cargo run -p gb-host --release --example test_rom <rom.gb>      # blargg 形式の検証 ROM の結果を表示
cargo run -p gb-host --release --example audio_dump <rom.gb>    # 音声を WAV に保存
cargo run -p gb-host --release --example trace <rom.gb>         # PC やレジスタの推移を表示
cargo run -p gb-host --release --example speed_check <rom.gb>   # 倍速切替とフレーム間隔を確認
```

## アーキテクチャ

以下の `src/` は `core/src/`（no_std の `gb-core` クレート）を指す。

### メインループ（`src/gameboy.rs`）

`GameBoy` 構造体が CPU・MMU・表示・音声・入力を統括する。`step()` は 1 M-cycle ずつ進める基準実装、`run_frame()` は次のイベントまで一括で進める高速版で、Teensy は後者を使う。実時間との同期は `teensy/src/main.rs` が行う。

### CPU（`src/cpu.rs` + `src/cpu/`）

- `Cpu::emulate_cycle()` → `decode()` の順で実行
- `Ctx` 構造体がデコード中のオペコードと CB プレフィックスフラグを保持
- サブモジュール: `decode.rs`（デコード）、`instructions.rs`（命令実装）、`operand.rs`、`registers.rs`

### MMU（`src/mmu.rs`）

アドレスデコードして各コンポーネントに委譲：

| アドレス | コンポーネント |
|---|---|
| 0x0000–0x00FF | Bootrom（アクティブ時）or カートリッジ |
| 0x0100–0x7FFF, 0xA000–0xBFFF | カートリッジ（MBC経由） |
| 0x8000–0x9FFF, 0xFE00–0xFE9F, 0xFF40–0xFF4B | PPU |
| 0xC000–0xFDFF | WRAM |
| 0xFF50 | Bootrom無効化レジスタ |
| 0xFF80–0xFFFE | HRAM |

### カートリッジ / MBC（`src/cartridge.rs`）

`Cartridge<Rom, Ram>` がメモリ上の ROM に MBC をかぶせる。Teensy の埋め込み ROM モード（`teensy/src/flash_cart.rs`）と `host` が共用する。対応: ROM のみ / ROM+RAM / MBC1 / MBC2 / MBC3（RTC なし）/ MBC5。実カートリッジは本物の MBC が動くので使わない（`teensy/src/cartridge.rs`）。

### PPU（`src/ppu.rs`）

モード遷移: OAMScan → Drawing → HBlank → (144行で) VBlank。160×144ピクセルバッファ（パレットインデックス0–3）を出力。`emulate_cycle()` がフレーム完成時に `true` を返す。

### プラットフォーム（`src/platform.rs`）

表示・音声・カートリッジは `Display` / `AudioSink` / `CartridgeBus` トレイト、入力は `src/input.rs` の `InputSource` で差し替える。Teensy の実装は `teensy/src/` にある。

## GBA エミュレーション（`gba/` = gba-core クレート）

GB とは独立した no_std コア。Teensy では `gba-teensy`（`teensy/src/gba_main.rs`、`make gba-build`）として動く。

- **CPU**（`gba/src/cpu/`）: ARM7TDMI。ARM/Thumb 両命令セット、モード別バンクレジスタ。パイプラインは「r15 = 実行中命令 + 8（Thumb は +4）」の規約で近似
- **BIOS**: `gba_bios.bin`（16KB）があれば実 BIOS、なければ HLE（`cpu/swi.rs`。主要 SWI と IRQ ディスパッチを実装）
- **PPU**（`gba/src/ppu.rs`）: BG モード 0–5、OBJ（アフィン含む）、ウィンドウ、ブレンディングをスキャンライン描画
- **バス**（`gba/src/bus.rs`）: アドレス上位 8bit でディスパッチ。DMA 転送の実行もここ（借用の都合）
- **未実装**: APU（サウンド）、Flash/EEPROM セーブ（SRAM のみ）、ウェイトステート精度、モザイク
- デバッグ: `cargo run -p gba-core --release --example headless <rom.gba> [frames]` でヘッドレス実行 + PPM 出力
