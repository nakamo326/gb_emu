# GBA コア (`gba-core`) 性能改善計画

作成日: 2026-12-29

## 1. 目標とターゲット環境

`gba/` (`gba-core`) を将来的に **Teensy 4.1（Cortex-M7 @ 600MHz / 内蔵 RAM 1MB + 外付け QSPI PSRAM 最大 16MB）で 60fps 動作**させる（さらに将来的に **RP2350B / Dual Cortex-M33 @ 150MHz** も視野に入れる）ことを目標に、精度と保守性を保ちながら段階的に高速化する。

### 1.1 GBA サイクル予算と Teensy 4.1 換算

| 項目 | 値 |
|---|---|
| GBA CPU クロック | 16.777216 MHz (`1 << 24` Hz) |
| 1 フレームあたりサイクル数 | 280,896 cycles (228 lines × 1,232 cycles / 59.7275 fps) |
| 可視解像度 | 240 × 160 px (38,400 px / frame, RGB555 → LCD 時 RGB565) |
| GBA 1 フレームあたり命令数（非 HALT フル稼働時） | 約 60,000〜93,000 命令（現行モデル平均 3.0〜4.5 cyc/insn） |
| **Teensy 4.1 1 フレーム総予算 (@ 600MHz)** | **約 10.05M ホストサイクル** (16.74 ms) |
| うち CPU+Bus 実行に割ける目安（PPU+LCD+将来APU を 35% と仮定） | 約 6.5M ホストサイクル → **約 70〜105 M7 サイクル / GBA 命令** |
| ホスト x86_64 計測マシンでの目標ライン（M7 との単スレッド性能比 約 6〜10 倍換算） | **100% ビジー フルフレーム 800〜1,200+ fps**（現状比 5〜8 倍以上） |

### 1.2 Teensy 4.1 想定メモリ配置（内蔵 RAM 1MB + 外付け PSRAM）

GBA の総 RAM は約 466KB（フレームバッファ 76.8KB 別）。Teensy 4.1 のメモリ階層に収めるため、将来的な配置先を前提に構造体・テーブルサイズを管理する。

| メモリ階層 | Teensy 4.1 容量 | 配置対象（計画） | 概算サイズ |
|---|---|---|---|
| **ITCM** (0 wait) | 128 KB (FlexRAM 4 bank) | ホットコード（CPU ループ / Bus / PPU スキャンライン描画） | ~60〜100 KB |
| **DTCM** (0 wait) | 384 KB (FlexRAM 12 bank) | IWRAM (32KB) + VRAM (96KB) + Palette/キャッシュ (2KB) + OAM (1KB) + CPU/PPU/Bus 構造体 (~2KB) + デコード LUT (~5〜16KB) + ラインバッファ & スタック | ~170〜200 KB |
| **OCRAM2** (D-cache) | 512 KB | EWRAM (256KB) + SRAM (64KB) + BIOS (16KB) + オーディオ/DMA バッファ | ~350 KB |
| **QSPI PSRAM / Flash** | 最大 16 MB / 8 MB | ゲーム ROM（`RomBus` / スライス抽象化、キャッシュまたは直読） | 最大 16 MB |
| **削減対象** | — | PPU 内部フレームバッファ（240×160×2B = **76.8 KB**）→ スキャンライン直出力で 0 KB 化 | -76.8 KB |

> **RP2350B（SRAM 520KB + 16KB XIP キャッシュ）を見据えた制約**:
> - 命令デコード LUT や関数テーブルが肥大化すると ITCM / XIP キャッシュを圧迫して逆に低速化するため、コンパクトなテーブル設計（例: Thumb 1KB / ARM 4KB の `u8` クラス LUT 等）を優先し、コードサイズと速度のトレードオフを毎回計測して判断する。

---

## 2. ベースライン計測結果とボトルネック分析

ベンチマーク: `cargo run -p gba-core --release --example perf_bench 7`
計測環境: Intel Xeon @ 2.00GHz (x86_64-unknown-linux-gnu), `rustc 1.100.0`, `--release`（中央値 / 7 rounds）

### 2.1 構造体サイズ（ベースライン）

| 構造体 | スタック占有 (`size_of`) | ヒープ確保 (`Box`/`Vec`) |
|---|---:|---|
| `Cpu` | 192 B | 0 B |
| `Ppu` | 168 B | 174.8 KB (VRAM 96KB + Pal 1KB + OAM 1KB + FB 76.8KB) |
| `Bus` | 520 B | 526.8 KB (EWRAM 256KB + IWRAM 32KB + SRAM 64KB + Ppu) + ROM + BIOS |
| `Gba` | 712 B | 同上 |

### 2.2 ベンチマーク結果（ベースライン）

| カテゴリ | ベンチマーク | 経過時間 (中央値) | 速度 | 1 フレーム時間 | チェックサム (FNV-1a) |
|---|---|---:|---:|---:|---|
| CPU | `CPU Thumb ROM (ALU+IWRAM+BL, 200f eq)` | 421.20 ms | 474.8 fps (**41.4 MIPS**) | 2.11 ms/f | `72f789da8bb3a539` |
| CPU | `CPU ARM IWRAM (ALU+MUL+LDM/STM, 200f eq)` | 740.62 ms | 270.0 fps (**19.4 MIPS**) | 3.70 ms/f | `e320d945a16bdce5` |
| PPU | `PPU Mode0 (2BG, 75% empty, 0 OBJ, 300f)` | 523.06 ms | 573.5 fps | 1.74 ms/f | `486a6b0c98765f71` |
| PPU | `PPU Mode0 (2BG, dense, 32 OBJ, no fx, 300f)` | 543.50 ms | 552.0 fps | 1.81 ms/f | `aad76f9c078de8bd` |
| PPU | `PPU Mode0 (4BG, dense, 32 OBJ, blend+win, 300f)` | 731.90 ms | 409.9 fps | 2.44 ms/f | `499a35155745f2f8` |
| PPU | `PPU Mode2 (2 Affine BG + 16 OBJ/4 aff, 300f)` | 418.78 ms | 716.4 fps | 1.40 ms/f | `e0ad2dd727d64830` |
| PPU | `PPU Mode3 (240x160 16bpp + 16 OBJ, 300f)` | 267.00 ms | 1123.6 fps | 0.89 ms/f | `b887384602ca1d65` |
| Full | `Full Thumb+Mode0 (HALT+IRQ+DMA+Timer, 300f)` | 722.71 ms | 415.1 fps | 2.41 ms/f | `d60b8f6c15c002a7` |
| Full | `Full Thumb+Mode0 (100% busy CPU, 200f)` | 1368.26 ms | **146.2 fps** | **6.84 ms/f** | `f378c7b1503fbfbf` |
| Full | `Full ARM+Mode2 Affine (100% busy CPU, 200f)` | 1356.66 ms | **147.4 fps** | **6.78 ms/f** | `dcc9709e6374ba46` |

### 2.3 ボトルネック定量分解

`Full Thumb+Mode0 (100% busy CPU)` = **6.84 ms/f** の内訳：

1. **`Gba::step` の毎命令オーバーヘッド: 約 2.92 ms/f（全体の 43%！）**
   - CPU 単体 (2.11ms) + PPU 単体 (1.81ms) = 3.92ms に対し、統合実行は 6.84ms。差分の約 2.92ms が `Gba::step` の周辺呼び出しコスト。
   - 原因: 1 命令（3〜4 サイクル）ごとに `dma_service()` を **2 回**（毎回 4ch 線形走査）、`timers.step()`（全停止でも 4ch ループ）、`ppu.step()`（`PpuEvents` 構築＋3 分岐）、IRQ / `intr_wait_mask` / `halt_request` チェックを実行している。HALT 中も 16 サイクル刻みで空転している。
2. **メモリバス (`Bus::read16/32`, `write16/32`) & CPU 実行本体: 2.11 ms/f（Thumb）/ 3.70 ms/f（ARM）**
   - **`read32` → `read16`×2 → `read8`×4**、`write32` → `write16`×2 → `write8`×4 の多重分解により、1 回の 32bit アクセス（ARM フェッチ、LDR/STR、LDM/STM、DMA32）ごとに `match addr >> 24` と境界チェックを **4 回** 繰り返している。ARM が Thumb の半速（19.4 MIPS）に落ちている最大要因。
   - `exec_arm` は 13 段の `if / else if` チェーンで、最頻出のデータ処理・ロード/ストア・ブロック転送・分岐が **9〜12 番目** に置かれている。
   - `check_cond` が毎命令 4 フラグ抽出＋16 方向 `match`、フラグ更新 (`add_flags`/`sub_flags`) が `cpsr` へ 3 回の個別 RMW を行っている。
   - 毎命令のフェッチがフル `Bus::read16/32` を通過し、`regs[15]` の二重更新（`+4/+8` → `+2/+4`）と `hle_bios` マジックアドレス比較を行っている。
3. **PPU 描画本体: 1.74〜2.44 ms/f（全体の 26〜36%）**
   - 75% 透明・OBJ ゼロでも 1.74 ms/f かかっており、2BG dense + 32 OBJ (1.81 ms/f) とほぼ差がない。さらに Mode 2 アフィン (1.40 ms/f) より Mode 0 テキスト BG (1.81 ms/f) の方が遅い。
   - 原因 1: `render_scanline` が毎ライン 3.6KB の中間配列（`bg[4][240]` + `obj_*` + `out`）をゼロ初期化し、240 ピクセル × 4 優先度 × 最大 5 レイヤー = 最大 **4,800 反復/ライン** のコンポジット探索を実行している（ウィンドウ・ブレンド無効時でも！）。
   - 原因 2: `render_text_bg` が **1 ピクセルごと** にスクリーンエントリ読出・フリップ判定・タイルオフセット計算・`pal_color()` 2 バイト結合を実行している（8px タイル単位にすればエントリ読出は 1/8、空タイルは 1 比較で即スキップ可能）。
   - 原因 3: `render_objs` が毎ライン 128 個の OAM を全走査し、ループ内で `bitmap_mode`/`bpp8`/`h_flip`/`mode`/X クリップを毎ピクセル分岐している。

---

## 3. 精度保証とテスト方針

`gb-core` の成功パターン（`step()` リファレンス vs `run_frame()` 高速パスの完全一致検証）を踏襲する：

1. **リファレンスパスの維持**: `Gba::step()`（1 命令単位の単純実行）を正解基準として維持する。
2. **完全一致テストの先行整備（項目 #1）**:
   - CPU レジスタ (`r0..r15`, `cpsr`, モードバンク)、IWRAM / EWRAM / VRAM / Palette / OAM、全 38,400 px の `framebuffer`、I/O (`IE`/`IF`/`IME`/Timer/DMA) を丸ごとスナップショット比較するテストを追加する。
   - 対象シナリオ:
     - Thumb ROM + Mode 0 + VBlank/Timer IRQ + HBlank DMA + `VBlankIntrWait` (HALT 含む)
     - ARM IWRAM + Mode 2 アフィン + アフィン OBJ + 各種シフト/乗算/LDM/STM/条件実行
     - PPU Mode 0 (4BG + αブレンド + フェード + WIN0/WIN1/OBJWIN + 4bpp/8bpp + 512×512 マップ) / Mode 1 / Mode 2 (wrap 有無) / Mode 3 / Mode 4 / Mode 5
3. **1 論理変更 = 1 コミット**:
   - 各最適化項目ごとに `cargo test -p gba-core`（既存 22 件 + リファレンス一致テスト）通過 ＋ `perf_bench` チェックサム完全一致 ＋ 性能計測結果の確認を行ってから個別コミットする。

---

## 4. 段階的最適化ロードマップ

計測結果に基づき、**ボトルネック寄与が大きく検証しやすい項目**から順に並べる。

### 全体一覧

| # | フェーズ | 項目 | 主な対象ファイル | 期待効果 | 状態 |
|---|---|---|---|---|---|
| 0 | 準備 | ヘッドレスベンチマーク (`perf_bench.rs`) 整備・ベースライン計測 | `gba/examples/perf_bench.rs` | 外部 ROM 不要で CPU/PPU/Full の定量計測＋チェックサム検証を確立 | ✅ 完了 |
| 1 | 準備 | リファレンス一致テストスイート整備（`step()` vs `run_frame()`、PPU 全モード/エフェクト、CPU 網羅） | `gba/tests/reference.rs` | 全最適化でのレジスタ・メモリ・38,400px 画面完全一致を自動保証 | ✅ 完了 |
| 2 | Phase 1: バス＆ループ | `Bus` ネイティブ 16/32bit 直読・直書 (`read8`×4 撤廃、`#[cold]` 分離) ＋ DMA バルク転送 | `gba/src/bus.rs`, `gba/src/dma.rs` | CPU ARM 1.8〜2.5 倍、Thumb 1.3〜1.6 倍、DMA 大幅高速化 | ✅ 完了 |
| 3 | Phase 1: バス＆ループ | `Gba::run_frame` イベント駆動バッチ実行（PPU/Timer 次イベント境界計算、HALT ワープ、`dma_pending`/`timer_active` マスク） | `gba/src/gba.rs`, `gba/src/ppu.rs`, `gba/src/timer.rs`, `gba/src/dma.rs` | `Gba::step` 毎命令オーバーヘッド (43%) をほぼゼロ化。HALT あり 2〜3 倍、ビジー 1.6〜1.9 倍 | ✅ 完了 |
| 4 | Phase 2: PPU | パレット `[u16; 512]` ミラーキャッシュ ＋ フレームバッファ行直接書き出し | `gba/src/ppu.rs`, `gba/src/bus.rs` | 毎ピクセルの 2 バイト読出結合と 76.8KB 中間コピーを排除 | ✅ 完了 |
| 5 | Phase 2: PPU | `render_scanline` ブレンド・ウィンドウ無効時ファストパス（Painter's algorithm 直接上書き） | `gba/src/ppu.rs` | 4BG 中間バッファ (1.9KB) と 240×4×5 コンポジット探索を完全排除。PPU 2〜3 倍 | ✅ 完了 |
| 6 | Phase 2: PPU | `render_text_bg` の 8px タイル単位描画 ＋ 4bpp `u32` 一括ロード＆全透明即スキップ | `gba/src/ppu.rs` | スクリーンエントリ読出 1/8 化、空タイル即スキップ。Mode 0 さらに 2〜3 倍 | ✅ 完了 |
| 7 | Phase 2: PPU | `render_objs` 高速化（X クリップ事前計算、非アフィン/アフィン分離、アフィン増分化、OAM 走査マスク） | `gba/src/ppu.rs` | 128 OAM 空走査削減、毎ピクセル分岐・乗算排除 | ✅ 完了 |
| 8 | Phase 2: PPU | `render_affine_bg` / `render_bitmap` 高速化 ＋ ブレンド/ウィンドウありパスのスパン事前計算 | `gba/src/ppu.rs` | Mode 2/3/4/5 およびエフェクト有効画面を 2〜3 倍高速化 | ✅ 完了 |
| 9 | Phase 3: CPU | 命令フェッチ直通ページキャッシュ ＋ Thumb / ARM モード分離タイトループ（`pc` ローカル変数化） | `gba/src/cpu/mod.rs`, `gba/src/bus.rs` | 毎命令のバスディスパッチ・`thumb()` 分岐・`regs[15]` 二重書込・`HLE_IRQ_RETURN` 判定を排除 | ✅ 完了 |
| 10 | Phase 3: CPU | `check_cond` 32B ビットマスク LUT + `AL` 高速パス ＋ CPSR フラグ一括更新 ＋ `LDM/STM/PUSH/POP` `trailing_zeros` 化 | `gba/src/cpu/mod.rs`, `arm.rs`, `thumb.rs` | 条件判定・フラグ更新・ブロック転送のオーバーヘッド削減 | ✅ 完了 |
| 11 | Phase 3: CPU | Thumb 10bit LUT (`op >> 6`, 1024 エントリ) テーブル駆動デコード化 | `gba/src/cpu/thumb.rs` | 多段 `match` 解消、命令ディスパッチ 1 回化（DTCM 1KB） | ✅ 完了 |
| 12 | Phase 3: CPU | ARM 12bit LUT (`4096` エントリ) テーブル駆動デコード化 | `gba/src/cpu/arm.rs` | 13 段 `if-else` チェーン撤廃、`S` ビット・即値/レジスタシフト特殊化（DTCM 4KB） | ✅ 完了 |
| 13 | Phase 4: 組込み | PPU スキャンライン直出力 (`ScanlineSink`) ＋ `rgb565-output` / `scanline-only` feature（パレット書込時 RGB565 変換） | `gba/src/ppu.rs`, `gba/src/gba.rs`, `gba/Cargo.toml` | 76.8KB フレームバッファ撤去、Teensy ST7789 向け色変換コストゼロ化 | ✅ 完了 |
| 14 | Phase 4: 組込み | `alloc` 依存の分離（`feature = "alloc"` デフォルト有効）、`swi::lz77`/`rl_uncomp` ゼロアロケーション化、`GbaMemory` による DTCM/OCRAM2 外部静的配置 | `gba/src/lib.rs`, `bus.rs`, `ppu.rs`, `gba.rs`, `cpu/swi.rs` | DTCM/OCRAM2/PSRAM への静的セクション配置を可能にし、Teensy 4.1 移植準備を完了 | ✅ 完了 |
| 15 | Phase 4: 組込み | Teensy 4.1 (`thumbv7em-none-eabihf`, `cortex-m7`) & RP2350B (`thumbv8m.main-none-eabihf`, `cortex-m33`) クロスビルド・セクション/シンボルサイズ検証 | `gba/` | ITCM / DTCM / OCRAM2 収まりとゼロ `alloc` リンクを定量確認 | ✅ 完了 |

---

### 各フェーズの設計ポイント

#### Phase 1: バス直読＆イベント駆動バッチ実行（#2, #3）
- **`Bus` 高速化 (#2)**:
  - `read16` / `read32` / `write16` / `write32` で `addr >> 24` を 1 回だけ判定し、EWRAM / IWRAM / ROM / VRAM / Palette / OAM / BIOS に対して `u16::from_le_bytes` / `u32::from_le_bytes`（および `to_le_bytes`）で直接 1 命令アクセスする。
  - I/O レジスタ・SRAM・オープンバス・範囲外アクセスは `#[cold]` ヘルパーへ分離し、ホットパス（ROM/IWRAM/EWRAM）のコードサイズと分岐予測を最適化する。
  - `Bus::dma_service` は、連続インクリメント転送かつ同一領域内（ROM→VRAM、IWRAM→OAM、EWRAM→VRAM 等）の定型パターンで `copy_from_slice` / 32bit バルクコピーを使う。
  - `Dma` に `pending_mask: u8`（4bit）を持たせ、pending なし時は `if self.dma.pending_mask != 0` の 1 比較で即リターン。
- **イベント駆動バッチ実行 (#3)**:
  - `Ppu::cycles_to_next_event() -> u32`: 次に HBlank 開始 (`HBLANK_START - line_cycles`) またはライン終端 (`CYCLES_PER_LINE - line_cycles`) に到達するまでの残りサイクルを O(1) で返す。
  - `Timers::cycles_to_next_irq() -> u32`: `active_mask: u8` を管理し、全停止中なら `u32::MAX`（1 比較）。有効な非カスケードタイマー（またはカスケード元）の次回オーバーフローまでのサイクル数を O(1) で計算。
  - `Gba::run_frame` は `budget = ppu.cycles_to_next_event().min(timers.cycles_to_next_irq())` を計算し：
    - `halted` 中なら `budget` 分を一括ワープ（従来 16 サイクル刻みのループを 1 回へ圧縮）。※ `step()` の 16 サイクル丸め境界と `run_frame()` の一致ポリシーは、IRQ/タイマー発火タイミングの挙動を精査してテストで厳密に定義する。
    - 非 `halted` なら `spent < budget` の間、CPU 命令をタイトループで連続実行（IO 書込で `dma_pending` / `halt_request` / `timers` / `ppu` / `ie/if/ime` が変化したときだけ即座にバッチを打ち切って同期する dirty フラグ方式）。
    - これにより `step()` と **1 命令単位で完全に同一の実行結果** を保ちつつ、毎命令の周辺チェックを最大 1,006 サイクル（約 250〜330 命令）に 1 回へ削減できる！

#### Phase 2: PPU 高速化（#4〜#8）
- **パレットキャッシュ (#4)**: `pal_u16: [u16; 512]` を `Ppu` 内に保持し、`Bus` のパレット書込時（および `RegisterRamReset` 時）に同期更新。描画時は `& 0x7FFF` やバイト結合なしで `pal_u16[idx]` を 1 回引くだけ。
- **ファストパス (#5)**: `self.dispcnt & 0xE000 == 0`（全ウィンドウ無効）かつ `(self.bldcnt >> 6) & 3 == 0` かつ半透明 OBJ なし（ライン単位で判定可）の場合：
  - `fb_row.fill(backdrop)` した後、有効 BG と OBJ を優先度 `3 → 0` の降順（同一優先度なら BG 番号降順 → 最後に OBJ）に `fb_row` へ直接描画する。
  - `bg: [[u16; 240]; 4]` (1.9KB) の初期化・書き込み・読み戻しと、240×4×5 コンポジット探索が完全に消える。
- **タイル単位描画 (#6)**: `render_text_bg` を左端の端数ピクセル・中央の 8px 整列タイル列・右端の端数ピクセルに分離。4bpp では 1 行 4 バイトを `u32::from_le_bytes` で一括ロードし、`word == 0` なら 8px 全スキップ（GBA の多層 BG では極めて出現率が高い）。
- **OBJ 高速化 (#7)**:
  - ループ前に `col_start = (-left).max(0)` / `col_end = bw.min(WIDTH - left)` を計算し、画面外 OBJ を即スキップ＆毎ピクセル境界チェックを排除。
  - アフィン OBJ のテクスチャ座標 `(tx, ty)` は初期値だけ乗算で求め、水平走査は `fx += pa; fy += pc` の加算のみに変更。
  - OAM 書込時にアクティブ範囲またはスキャンライン別存在ビットマスク（`gb-core` #21 の応用）を維持し、該当ラインに存在しない OAM の走査を省略。

#### Phase 3: CPU デコード＆フェッチ高速化（#9〜#12）
- **命令フェッチ直通 (#9)**:
  - 現在実行中のメモリ領域（ROM / IWRAM / EWRAM / BIOS）の先頭ポインタ（またはスライス種別）とアドレス範囲を保持し、分岐または領域またぎ時だけ再解決。通常フェッチは範囲チェック 1 回＋ダイレクトロードのみ。
  - `exec_thumb_batch` / `exec_arm_batch` にループを分離し、`pc: u32` をローカル変数に保持。`self.thumb()` 分岐と `self.regs[15]` の 2 回書き戻しを排除。
- **テーブル駆動デコード (#11, #12)**:
  - **Thumb**: `op >> 6`（10bit = 1,024 エントリ）で全命令種別を一発分類。まずは `u8` クラスコードテーブル（**1 KB**、DTCM 負荷最小）＋フラット `match` と、関数ポインタテーブル（4 KB @ 32bit）をベンチマーク＆コードサイズ比較して最適解を選ぶ。
  - **ARM**: `((op >> 16) & 0xFF0) | ((op >> 4) & 0x0F)`（12bit = 4,096 エントリ）で全命令を一発分類。`u8` テーブルなら **4 KB**。データ処理の `S=0`/`S=1` や即値/レジスタシフトを別クラスに分けることで内部の分岐も削減。
- **条件判定 & フラグ (#10)**:
  - `if cond != 0xE` を最優先（ARM 命令の大多数が `AL`）。それ以外は `const COND_LUT: [u16; 16]`（32 バイト）に対し `(COND_LUT[cond] >> (cpsr >> 28)) & 1 != 0` の 2 命令で判定（16 方向分岐を完全排除）。

#### Phase 4: 組込みメモリ設計（#13〜#15）
- **`ScanlineSink` & `rgb565-output` (#13)**:
  - 既存の `Gba::framebuffer(&self) -> &[u16]` API はデフォルト構成で完全維持。
  - `rgb565-output` feature 有効時は `pal_u16` に事前変換済み RGB565（必要に応じバイトスワップ済み）を格納し、Mode 3/5 も描画時に軽量ビット変換。
  - スキャンライン単位コールバック (`run_frame_with_sink`) を用意し、組込み環境では 76.8KB `framebuffer` を持たず 240×2B = 480B のラインバッファだけで SPI DMA へ直接流せる構造にする。
- **`alloc` 分離 (#14)**:
  - `swi::lz77` / `swi::rl_uncomp` は一時 `Vec<u8>` を廃止し、出力先 (`bus.read8` / リングバッファ 4KB) を使ってゼロアロケーション伸長へ変更。
  - `Bus` / `Ppu` のバッファを `no_std` (non-alloc) でも外部配置（DTCM / OCRAM2 の `&'static mut` あるいはジェネリックなメモリプロバイダ）できるよう整理する。

---

## 5. 進捗・計測ログ

各項目完了時に `perf_bench 7` の結果（Thumb MIPS / ARM MIPS / PPU Mode0 2BG+32OBJ fps / Full Thumb Busy fps / Full ARM Mode2 Busy fps / Full HALT fps）を追記して推移を追跡する。

| 段階 | Thumb MIPS | ARM MIPS | PPU Mode0 (2BG+32OBJ) | PPU Mode2 (Affine) | Full HALT+IRQ | Full Thumb Busy | Full ARM+Mode2 Busy | 備考 |
|---|---:|---:|---:|---:|---:|---:|---:|---|
| **#0 Baseline** | 41.4 | 19.4 | 552.0 fps | 716.4 fps | 415.1 fps | 146.2 fps | 147.4 fps | 初期リファレンス実装 |
| **#2 Bus/DMA** | 88.4 | 42.2 | 453.7 fps | 645.3 fps | 395.1 fps | 220.3 fps | 223.6 fps | ネイティブ16/32bit直読直書、CPU 2.1〜2.2x |
| **#3 Event Batch** | 85.4 | 44.4 | 546.1 fps | 712.3 fps | 561.6 fps | 367.9 fps | 330.1 fps | イベント駆動バッチ + HALTワープ、ループ負荷 43%→~0% |
| **#5 Painter Fast** | 70.9 | 39.0 | 1105.0 fps | 1510.0 fps | 1034.4 fps | 504.0 fps | 403.0 fps | #4パレットキャッシュ + #5 Painter直接描画 (Mode3 4399fps) |
| **#6 Tile 8px** | 94.4 | 44.7 | 1930.7 fps | 1498.4 fps | 2091.7 fps | 722.7 fps | 440.7 fps | 8pxタイル描画 + u32空行スキップ (75%empty 5215fps) |
| **#7 OBJ Fast** | 91.6 | 40.4 | 2200.1 fps | 1648.1 fps | 2301.8 fps | 638.5 fps | 412.5 fps | OAM早期スキップ・Xクリップ・非アフィン/アフィン分離 |
| **#8 PPU Full** | 89.4 | 43.0 | **2419.3 fps** | **1573.8 fps** | **2505.3 fps** | **751.6 fps** | **427.4 fps** | BG事前ソート・ウィンドウ水平スパン (blend+win 980fps, Mode3 5445fps) |
| **#9 Batch Fetch** | 74.8 | 44.7 | 2379.5 fps | 1576.3 fps | 2475.3 fps | 714.3 fps | 484.6 fps | Thumb/ARMモード分離バッチ + fetch16/32_fast |
| **#10 Cond/Flags** | 81.4 | 45.3 | 2419.9 fps | 1599.5 fps | 2479.8 fps | 726.6 fps | 512.6 fps | COND_LUT(32B)・単一RMWフラグ・trailing_zerosブロック転送 |
| **#11 Thumb LUT** | 95.4 | 47.5 | 2391.3 fps | 1581.1 fps | 2538.9 fps | **973.6 fps** | 523.9 fps | Thumb 10bit LUT (1KB) + インライン融合 (+34%) |
| **#12 ARM LUT** | **107.8** | **80.4** | **2331.1 fps** | **1587.2 fps** | **2447.6 fps** | **1023.7 fps** | **795.6 fps** | ARM 12bit LUT (4KB) + 最頻出命令特化 (**7.00× / 5.40× vs Baseline**) |
| **#14 Embedded** | **107.9** | **75.4** | **2322.3 fps** | **1724.9 fps** | **2395.0 fps** | **979.0 fps** | **828.8 fps** | #13 ScanlineSink/RGB565 + #14 alloc分離/固定長配列 (Mode0空 **6322.7 fps = 11.0×**, Mode3 **5622.9 fps = 5.0×**, ARM+Mode2 **5.62×**) |

---

## 6. 組込みターゲット検証結果（#15）

完全 `no_std` / ゼロ `alloc` かつ 76.8KB フレームバッファなし・RGB565 直接出力構成：

```bash
RUSTFLAGS="-C target-cpu=cortex-m7" cargo build -p gba-core --lib --release \
  --target thumbv7em-none-eabihf --no-default-features --features "rgb565-output,scanline-only"
```

### バイナリサイズ・シンボル検証

| ターゲット | `.text + .rodata` | `.data` | `.bss` | 未解決 `alloc`/`malloc` | ITCM (128 KB) 余裕 |
|---|---:|---:|---:|---:|---:|
| **Teensy 4.1 (`thumbv7em-none-eabihf`, `cortex-m7`)** | **65,313 B (63.8 KB)** | 0 B | 0 B | **0 件** | **+64.2 KB (約 50% 空き)** |
| **RP2350B (`thumbv8m.main-none-eabihf`, `cortex-m33`)** | **63,463 B (62.0 KB)** | 0 B | 0 B | **0 件** | — (Flash XIP) |

主要ホット関数・LUT サイズ（Cortex-M7 リリースビルド実測）:
- `Cpu::run_batch`: **10,832 B (10.6 KB)**
- `ARM_LUT`: **4,096 B (4.0 KB)** / `THUMB_LUT`: **1,024 B (1.0 KB)** / `COND_LUT`: **32 B**（LUT 合計 **5.03 KB**）
- `PpuRenderView::render_scanline_painter`: **2,694 B** / `render_objs`: **3,298 B** / `render_text_bg_raw`: **1,544 B** / `render_scanline_full`: **4,464 B**

### Teensy 4.1 推奨メモリ配置 (`GbaMemory` + `Gba::new_static`)

| 配置領域 | 内容 | サイズ | 備考 |
|---|---|---:|---|
| **ITCM (128 KB)** | `gba-core` コード＋ホット関数 | ~60 KB | ゼロウェイト実行、半分以上空き |
| **DTCM (384 KB)** | `iwram` (32KB) + `vram` (96KB) + `palette` (1KB) + `oam` (1KB) + `Gba` 本体 (~2.7KB) + LUT (5KB) + スタック | **~150 KB** | ゼロウェイト、**~234 KB 空き** |
| **OCRAM2 (512 KB, `.dmamem`)** | `ewram` (256KB) + `sram` (64KB) + 任意 BIOS (16KB) + LCD DMA ラインバッファ | **~336 KB** | **~176 KB 空き** |
| **PSRAM / Flash (`&'static [u8]`)** | `rom` (最大 16MB〜32MB) | ROM サイズ | ゼロコピー参照 |

### QEMU Cortex-M7 実命令数計測 (`tools/gba_m7_bench`)

`tools/m7_bench` と同じ QEMU `mps2-an500` (`-icount shift=0`, `thumbv7em-none-eabihf`, `-C target-cpu=cortex-m7`, `lto=true`, `rgb565-output,scanline-only`, ゼロ `alloc`) による決定論的な 1 フレーム実行命令数（Teensy 4.1 @ 600 MHz の 1 GBA フレーム予算 = **10,045,624 cycles** @ 59.73 Hz）:

| ワークロード | 1 フレーム命令数 | @600 MHz 予算比 (IPC=1.0) | 推定 FPS (IPC=1.0) | 映像ハッシュ | CPU ハッシュ |
|---|---:|---:|---:|---|---|
| **1. Thumb+Mode0 (HALT+IRQ+DMA, 2BG+32OBJ)** | **3,164,288 insns/f** | **31.4%** | **~189.6 fps** | `1e361e04` | `c4c0fe56` |
| **2. Thumb+Mode0 (HALT, 4BG+Win+Blend)** | **7,536,728 insns/f** | **75.0%** | **~79.6 fps** | `dfc90ab8` | `c4c0fe56` |
| **3. Thumb+Mode0 (100% busy CPU)** | **8,351,692 insns/f** | **83.1%** | **~71.8 fps** | `c59ec433` | `e5accc0d` |
| **4. ARM+Mode2 Affine (100% busy CPU)** | **8,878,862 insns/f** | **88.3%** | **~67.5 fps** | `48e706e5` | `326dd25e` |

※ 実行コマンド: `cd tools/gba_m7_bench && cargo run --release`。デュアルイシューによる IPC > 1 の恩恵と、キャッシュミス・PSRAM 待ち・分岐予測ミスのペナルティは実機で別途確認する。

---

## 7. 公開テストスイート自動検証 (`gba/tests/suite.rs`)

MIT License の公開 GBA テストスイート 2 種（計 10 ROM）を同梱し、`run_frame()` と `step()` の両方で結果レジスタ・テキスト出力・全 38,400 px 画面一致を `cargo test -p gba-core` で自動検証している：

- **[jsmolka/gba-tests](https://github.com/jsmolka/gba-tests)** (`a7113b6`, `gba/testdata/jsmolka/`):
  - `arm.gba` (ARM 命令全般 500+ ケース): ✅ PASS
  - `thumb.gba` (Thumb 命令全般 233 ケース): ✅ PASS
  - `memory.gba` (メモリミラー・VRAM/Palette/OAM バイト書込): ✅ PASS
  - `sram.gba` (SRAM 8bit バス 9 ケース): ✅ PASS
  - `ppu_hello.gba` / `ppu_shades.gba` / `ppu_stripes.gba` (Mode 0 / Mode 4 画面検証): ✅ PASS
- **[destoer/gba_tests](https://github.com/destoer/gba_tests)** (`d714cda`, `gba/testdata/destoer/`):
  - `cond_invalid.gba` (ARM 無効条件コード `0xF` 全 16 フラグ組合せ): ✅ PASS
  - `if_ack.gba` (VBlank `IF` 検出と 1 書込クリア): ✅ PASS
  - `window_midframe.gba` (フレーム途中 `WIN0V` 動的書換＋VBlank ラッチ、`expected.png` と全 38,400 px 0 ミスマッチ一致): ✅ PASS

---

## 8. Teensy 4.1 実機ランナー (`teensy` / `gba-teensy`)

既存の `gb-teensy` 構成を壊さず、`--bin gba-teensy --features gba` として GBA 向け実機バイナリを追加し、`imxrt-rt` 実機リンカスクリプトでのリリース ELF リンクを検証済み：

```bash
cd teensy
make GBA_ROM=/path/to/game.gba gba-build   # ビルド（省略時は同梱 ppu_shades.gba）
make GBA_ROM=/path/to/game.gba gba-flash   # .hex 生成＆Teensy 4.1 へ書き込み
```

### `gba-teensy` 実 ELF セクション実測 (`readelf -SW` / `size -A`)

| セクション | 配置メモリ | 実測サイズ | 上限 | 余裕 |
|---|---|---:|---:|---:|
| `.text` (`0x0000_0000`) | **ITCM (ゼロウェイト)** | **101,164 B (98.8 KB)** | 128 KB | **+29.2 KB** |
| `.stack` + `.vector_table` + `.data` + `.bss` (`0x2000_0000`) | **DTCM (ゼロウェイト)** | **312,968 B (305.6 KB)** | 384 KB | **+78.4 KB** |
| `.uninit` (`0x2020_0000`, `EWRAM` 256KB + `SRAM` 64KB) | **OCRAM2** | **327,680 B (320.0 KB)** | 512 KB | **+192.0 KB** |
| `.boot` + `.rodata` (`0x6000_0000`, ROM 含む) | **QSPI Flash (XIP)** | **19,500 B (19.0 KB)** | 7,936 KB | **+7.7 MB** |
| `.heap` | — | **0 B** | — | 完全ゼロ `alloc` |



