# RP2350B 将来移植計画（実カート 100% 直読・小型ハンドヘルド版）

作成日: 2026-12-28

## 1. 背景と目的

現行の Teensy 4.1（i.MX RT1062, Cortex-M7 @ 600 MHz）版は、実カートリッジ 100% リアルタイム直読で CGB 倍速・4ch 音声・ST7789 DMA 表示を負荷 20% 台（75〜80% WFI スリープ）で余裕をもって動作できている。

将来の次世代リビジョンとして **Raspberry Pi RP2350B**（QFN-80 / 48 GPIO / Dual Cortex-M33 @ 150 MHz / 520 KB SRAM / PIO × 3）を採用することで、以下のメリットを狙う：

- **大幅な低コスト化・小型化**: チップ単体数百円クラス（PGA2350 等の小型モジュールでも 1,500 円前後）で自作 4 層 PCB に直接実装可能
- **低消費電力**: 600 MHz 級 MCU より携帯機（バッテリー駆動）に有利
- **PIO 活用**: 実カートリッジバス駆動・I2S 音声・LCD 転送をハードウェアステートマシンで自律制御可能

---

## 2. 実現性評価（現行 `gb-core` 実測値からの試算）

基準コミット: `4bcbdb4`（`Ppu`: 63.1 KB、`GameBoy`: 96.5 KB、Teensy `.text`: 94.7 KB、`.rodata`: 11.6 KB）

### 2.1 GPIO ピン配分（RP2350B = 48 GPIO）

| 機能 | 必要ピン数 | 内訳・備考 |
|---|---:|---|
| 実カートリッジバス | 28 | A0–A15 (16), D0–D7 (8), `/RD`, `/WR`, `/CS`, `/RESET` (4)。5V⇔3.3V レベルシフタ必須 |
| LCD (ST7789 SPI) | 4〜5 | SCK, MOSI, DC, RST, (任意: BL PWM) |
| 音声 (MAX98357A I2S via PIO) | 3 | BCLK, LRCLK, DIN |
| ボタン入力 | 8 | 十字キー (4) + A/B/Start/Select (4)。シフトレジスタ (74HC165) なら 3 本へ圧縮可 |
| **合計** | **43〜44 / 48** | **残 4〜5 本**（SD カードや電源監視を載せる場合はボタンを 74HC165 化して余裕確保） |

- 通常の Raspberry Pi Pico 2（RP2350A = 30 GPIO）では実カート直読にピン数が不足するため、**RP2350B（48 GPIO）を必須条件**とする。
- SIO（単サイクル直結 GPIO）により `GPIO0..31` / `GPIO32..47` の 2 レジスタ操作で高速駆動可能。

### 2.2 メモリ収支（520 KB SRAM）

RP2350 は XIP Flash キャッシュが 16 KB と小さいため、Flash 実行時のキャッシュミスを避けるべく **`copy_to_ram` による全コード SRAM 実行**を前提とする。

| 領域 | 目安サイズ | 備考 |
|---|---:|---|
| プログラムコード (`.text`) | 約 95 KB | SRAM 常駐（Teensy ITCM 相当の 0 ウェイト実行） |
| 定数・LUT (`.rodata`) | 約 12 KB | `G1/G2_LUT`, `EXPAND_2BPP`, `DECODE_TABLE` 等 |
| `GameBoy` 構造体本体 | 約 97 KB | WRAM 32KB + VRAM 16KB + PPU 画面 46KB + その他 |
| LCD DMA バッファ | 46〜92 KB | ダブルバッファ 92KB（ライン転送化なら大幅削減可） |
| オーディオリング・スタック等 | 約 20〜40 KB | `GameBoy` はインプレース初期化で一時コピーを回避 |
| **合計** | **約 270〜336 KB / 520 KB** | **約 180〜250 KB の余裕**（Teensy DTCM 384KB より余裕あり） |

### 2.3 CPU 処理時間の試算（1 フレーム予算 = 16.74 ms）

Cortex-M33（シングルイシュー・150 MHz）は Teensy 4.1 の Cortex-M7（デュアルイシュー・600 MHz）比で 1 コアあたり約 1/6〜1/6.5 の性能。

| 構成 | 純エミュ計算 | 実カート物理待機 (CGB 倍速) | 合計 / 16.74 ms | 見通し |
|---|---:|---:|---:|---|
| 1 コア・定格 150 MHz（現行構造そのまま） | 6.5〜13.0 ms | 1.9〜5.5 ms | 8.5〜18.5 ms (51〜110%) | DMG は余裕、CGB 倍速最悪負荷でコマ落ち懸念 |
| **案 1: 1 コア・軽 OC (200〜250 MHz) + SRAM 実行** | 4.0〜8.0 ms | 1.9〜5.5 ms | **6.0〜13.5 ms (36〜81%)** | **現行コードほぼ流用で安定動作圏内** |
| **案 2: 定格 150 MHz + デュアルコア分業** | Core0: 4.0〜7.0 ms<br>Core1: 3.0〜6.0 ms | 1.9〜5.5 ms | **Core0: 6.0〜12.5 ms (36〜75%)** | **定格クロックのまま 60fps 張り付き可能** |
| **案 3: PIO 非同期プリフェッチ併用** | 同上 | 計算と重複し大幅隠蔽 | さらに 2〜4 ms 圧縮見込み | 100% 実カート直読の理論最速構成 |

---

## 3. 採用アプローチと実装方針

### ステップ A: 最小移植（プロトタイプ・動作確認）
1. ワークスペースに `rp2350/` クレートを追加（ターゲット `thumbv8m.main-none-eabihf`、`embassy-rp` または `rp235x-hal`）。
2. `gb-core` のトレイト（`CartridgeBus`, `Display`, `AudioSink`, `InputSource`）を RP2350B 向けに実装。
   - `copy_to_ram` リンカ設定で `.text` / `.rodata` を SRAM 配置。
   - `GameBoy` を静的メモリまたは `MaybeUninit` によるインプレース初期化にしてスタック消費を抑制。
   - `CartridgeBus` はまず SIO 単サイクル GPIO 直書きで実装し、実カート 32KB 読出検証を実施。
   - `Display` は SPI + DMA（`rgb565-output`）、`AudioSink` は PIO I2S（`push_raw` 整数パス＋WFI ペーシング）。
3. 定格 150 MHz と 200〜250 MHz の両方で実カート CGB 倍速のフレーム負荷を実測。

### ステップ B: 定格 150 MHz 最適化（必要に応じて実施）
- **デュアルコア分業**:
  - Core 0: `Cpu` + `Mmu` + `Timer` + 実カートアクセス
  - Core 1: `Ppu` 描画（ライン単位またはフレーム単位の描画コマンドキュー）＋ `Apu` 音声生成 ＋ LCD SPI DMA
- **PIO 実カート非同期プリフェッチ（GBA 風小規模 FIFO）**:
  - PIO ステートマシンに「アドレス出力 → 精密ウェイト → `/RD` 制御 → `D0..D7` サンプリング」をオフロードし、CPU と完全並列に `PC+1, PC+2, ...` を数バイト（4〜16B 程度）先読みするハードウェア FIFO として駆動する。
  - 単コアの Teensy 4.1 では「1 バイト先行アドレス発行（パイプライン化）」が最適解となるのに対し、PIO 並列駆動できる RP2350B では GBA 実機のプリフェッチバッファに近い小規模 FIFO が最適解となる（詳細は `docs/performance_optimization_plan.md` 参照）。
  - 対象は ROM 域 (`0x0000..=0x7FFF`) のみとし、分岐・非連続アクセス・MBC 書込（バンク切替）時は FIFO を即フラッシュすることでサイクル精度 100% とリアルタイム直読を両立する。

### ステップ C: ハードウェア設計（RP2350B 自作 4 層 PCB）
- RP2350B チップ直載せ（または PGA2350 モジュール搭載）の超小型 4 層 PCB を設計。
- 5V⇔3.3V 双方向レベルシフタ（データ線 8bit）＋ 単方向変換（アドレス 16bit + 制御 4 線）、LiPo 充放電回路、電源スイッチ・音量ボリュームを統合。

---

## 4. 調査済みの参考 OSS

RP2350 / RP2350B 向けの先行オープンソース実装（調査日: 2026-12-28）：

| リポジトリ | 言語 | 概要・参考になる点 |
|---|---|---|
| [Altaflux/gb-rp2350](https://github.com/Altaflux/gb-rp2350) | Rust | Pico 2 (RP2350) 向け GB/GBC エミュレータ。SPI LCD (`mipidsi`) + MAX98357A + SD/PSRAM 構成で、`thumbv8m.main-none-eabihf` のビルド・周辺ドライバ構成の参考になる |
| [PicoPlus-devel/pico-peanutGB](https://github.com/PicoPlus-devel/pico-peanutGB) | C | Peanut-GB ベースの RP2350/RP2040 GB/GBC エミュレータ（GPL-3.0）。RP2350 上での GBC 動作限界の知見あり |
| [anxkhn/badgeboy](https://github.com/anxkhn/badgeboy) | C | RP2350B（Tufty 2350）向けベアメタル GB/GBC エミュレータ。PIO + DMA での ST7789 駆動・CGB 色補正の実装例 |
| [peterk268/RP2350-GBC](https://github.com/peterk268/RP2350-GBC) | C/C++ | RP2350B 自作携帯機（Pico Pal GBC）ファームウェア。バッテリー監視・シャットダウン制御の参考 |
| [shilga/rp2350-gameboy-cartridge-firmware](https://github.com/shilga/rp2350-gameboy-cartridge-firmware) | Rust | RP2350B + PIO による実 GB バス直結フラッシュカート。RP2350B の 48 ピン配置と PIO による GB バス制御の実装例 |

---

## 5. Teensy 4.1 版との位置づけ

- **Teensy 4.1 版（現行主力）**: 圧倒的な計算余裕・検証済みハードウェアを活かし、実カート直読の精度検証・4 層自作 PCB 初号機・新機能開発の基準プラットフォームとして継続。
- **RP2350B 版（将来構想）**: `gb-core` のプラットフォーム非依存設計をそのまま活かし、低コスト・省電力・超小型な次期ハンドヘルド機として展開する。
