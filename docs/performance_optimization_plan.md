# 性能改善計画（実カート直読維持版）

最終更新: 2026-12-29

## 基本方針

- **100% リアルタイム実カートリッジ直読を維持する**
  - Teensy 4.1 で実カートリッジを直接駆動する意義を損なう最適化（OCRAM ROM キャッシュの再導入、命令キャッシュ／簡易 JIT コンパイル等）は**採用しない**。
- **サイクル精度と保守性を損なわない**
  - サイクル厳密モデル（`Cpu::emulate_cycle` / `GameBoy::step`）を正解基準（リファレンス）として維持し、高速パス（`Cpu::run_fast` / `GameBoy::run_frame`）との一致をテストで保証する。
- **検証可能性で優先順位を分ける**
  - 実機なしでローカル検証（単体テスト・リファレンス一致テスト・クロスビルド・ELF セクション／逆アセンブル検証）が完結できる項目から着手する。
  - 実カートバス波形・LCD 表示・スピーカー出力など実機確認が不可欠な項目は別枠に整理し、実機テスト可能なタイミングで取り組む。

---

## 1. 実機検証不要（ローカル検証で完結可能）な改善項目

| # | 項目 | 対象 | 期待効果 | 検証方法 | 状態 |
|---|---|---|---|---|---|
| 1 | PPU `bg_pixel_buffer` のスキャンライン化（23KB → 160B） | `core/src/ppu.rs` | `GameBoy` 構造体・DTCM スタック消費を約 22.9KB 削減、描画時の D-cache 局所性向上 | DMG/CGB BG・Window・Sprite 描画テスト、`size_of::<Ppu>()` < 68KB 確認 | ✅ 完了 |
| 2 | PPU 単色無地タイル（`lo \| hi == 0`）高速塗りつぶし | `core/src/ppu.rs` | `write_tile8` で無地背景タイルの LUT 引き・8px 個別展開をスキップ | 全 256×256 `(lo, hi)` × `h_flip` × `prio_bit` のビット一致網羅テスト | ✅ 完了 |
| 3 | CPU `run_fast` の読み取り専用 I/O ポーリング高速化 ＋ `#[cold]` ヒント | `core/src/cpu/fast.rs`, `core/src/mmu.rs` | `LY (0xFF44)`/`STAT (0xFF41)` 等の読み取り専用 PPU ポーリングを厳密パス転落なしで実行、ホットパス局所性向上 | DMG / CGB 倍速での `step()` vs `run_frame()` 全状態・画面・音声完全一致テスト | ✅ 完了 |
| 4 | APU 整数固定小数点パイプライン（`AudioSink::push_raw`） | `core/src/platform.rs`, `core/src/apu.rs`, `teensy/src/audio.rs` | 44.1kHz サンプルごとの `f32` 乗算・クランプ・型変換を排除（`host` 互換維持） | 全入力範囲（`acc_n=1..=25`, `acc=0..=420*acc_n`）で `f32` 経路との誤差 ±1 LSB 以内を網羅検証 | ✅ 完了 |
| 5 | Teensy ビルドの Cortex-M7 専用最適化（`-C target-cpu=cortex-m7`） | `teensy/.cargo/config.toml` | Cortex-M7 デュアルイシュー向けスケジューリング・FPv5-D16 命令活用 | `real-cart` ビルド成功、`readelf -A` で `cortex-m7` / `FPv5/FP-D16` 確認 | ✅ 完了 |
| 6 | `real-cart` ビルドの `.rodata`（LUT 群）を OCRAM → DTCM 配置 | `teensy/build.rs` | `G1/G2_LUT`・`EXPAND_2BPP`・`DECODE_TABLE` 等（約 11.8KB）を 0 ウェイト・非キャッシュ DTCM 化 | `readelf -S`/`-sW` で `.rodata` (`0x200402b8`, 11.8KB) の DTCM 収まり（残 6.4KB）確認 | ✅ 完了 |
| 7 | PPU `render_bg` の端数ループ分離 ＋ 全 4 色単色タイル即塗り | `core/src/ppu.rs` | 毎タイルの `min` / `count == 8` 分岐を排除し、色 1〜3 単色タイルも一括塗りつぶし | 全 256×256 `write_tile8` テスト ＋ `scx=0..=255` スキャンライン一致テスト | ✅ 完了 |
| 8 | APU バッチしきい値引上げ（64→256）＋ 無音／無効 ch スキップ | `core/src/gameboy.rs`, `core/src/apu.rs` | `Apu::advance` 呼び出し 1/4 化（SAI2 10 フレーム補充単位に一致）＋無音/無効 ch 処理削減 | `emulate_cycle()` vs `advance()` 音声完全一致テスト ＋ `step()` vs `run_frame()` テスト | ✅ 完了 |
| 9 | PPU スプライト走査早期スキップ＆挿入ソート化 ＋ OAM DMA 高速化 | `core/src/ppu.rs`, `core/src/mmu.rs`, `core/src/wram.rs` | `SPRITE_ENABLE==0` OAM 走査省略、pdqsort 排除（ITCM -5KB）、OAM DMA 一括転送 | スプライト優先順・OAM DMA テスト ＋ Teensy ELF `.text` サイズ確認 | ✅ 完了 |
| 10 | CPU `run_fast` の `RETI`/`LD A,(rr)` 拡充 ＋ HRAM 直通パス ＋ HALT 上限緩和 | `core/src/cpu/fast.rs`, `core/src/mmu.rs`, `core/src/gameboy.rs` | 割込復帰 `RETI` 一括化、`LDH` HRAM 3 段判定省略、長 HALT 待機ループ削減 | DMG / CGB 倍速 `step()` vs `run_frame()` 完全一致テスト | ✅ 完了 |
| 11 | `Timer` シフト LUT 統一 ＋ `WRam` バンク参照簡素化 | `core/src/timer.rs`, `core/src/wram.rs` | `Timer::advance` の `tac & 3` 二重 `match` 解消、`WRam` バンクオフセット事前計算化 | 全 4 `TAC` モードでの `Timer::emulate_cycle()` vs `advance()` 網羅一致テスト | ✅ 完了 |
| 12 | `Registers` 8bit 配列化 ＋ `run_fast` の `pc` ローカルレジスタ化 | `core/src/cpu/registers.rs`, `core/src/cpu/fast.rs` | `fast_get_r8`/`fast_set_r8` の 7 方向 `match` 排除、`pc` のメモリ読み書き削減とコードサイズ縮小 | 全 CPU テスト ＋ DMG/CGB 倍速 `step()` vs `run_frame()` 完全一致テスト | ✅ 完了 |
| 13 | `run_fast` ポーリング待機ループのサイクルワープ | `core/src/cpu/fast.rs`, `core/src/gameboy.rs` | 予算内不変な `LY`/`STAT` ビジーウェイト反復を一括加算し、実カート冗長リード＆CPU 負荷を大幅削減 | DMG / CGB 倍速の `LY`/`STAT` 各種ポーリングで `step()` vs `run_frame()` 完全一致テスト ＋ ROM リード削減テスト | ✅ 完了 |
| 14 | `run_fast` の ROM 直接フェッチ／即値読出パス | `core/src/mmu.rs`, `core/src/cpu/fast.rs` | `bootrom` 無効かつ `pc < 0x7FFE` 時に `Mmu::read` 4 段分岐をバイパスして `cart.read_rom` へ直通 | BootROM 有効/無効・バンク境界 `0x7FFD..=0x7FFF` 含む `step()` vs `run_frame()` 一致テスト | ✅ 完了 |
| 15 | APU チャンネル出力キャッシュ ＋ `NR50`/`NR51` 事前計算ゲイン ＋ `DUTY_MASKS` | `core/src/apu.rs` | 毎サイクル 4ch×2 の `output()`・`NR51` ビット分岐・`NR50` 乗算を事前計算値加算へ簡素化 | `emulate_cycle()` vs `advance()` 全出力・無音遷移・レジスタ書換一致テスト ＋ `DUTY_MASKS` 網羅テスト | ✅ 完了 |
| 16 | PPU `write_tile8` 32bit 書込 ＋ スプライト画面外早期スキップ・`[u32; 5]` 化 ＋ `render_window` 高速化 | `core/src/ppu.rs` | 32bit ARM 向けストア回数削減、`[u64; 3]` 64bit シフト排除、`render_window` 端数/8px 分離 | `write_tile8` 網羅テスト、`render_window`・画面外スプライト・優先順テスト | ✅ 完了 |
| 17 | `GameBoy` の in-place 初期化（`MaybeUninit`） | `core/src/gameboy.rs`, `core/src/mmu.rs`, `core/src/ppu.rs`, `core/src/wram.rs`, `teensy/src/main.rs`, `teensy/build.rs` | 起動時スタック上の 97KB×2 コピーを排除し、Teensy DTCM スタック 96KB 削減（空き 102.4KB）＆ RP2350B SRAM 余裕確保 | `init_in_place` ゴミ埋め一致テスト ＋ Teensy ELF `main` スタック 95.5KB・DTCM 空き確認 | ✅ 完了 |
| 18 | `run_frame` の APU 遅延同期・割込 5M 一括・安全 PPU 書込・PPU 読出直通 | `core/src/gameboy.rs`, `core/src/cpu.rs`, `core/src/cpu/fast.rs`, `core/src/mmu.rs` | 毎ライン 3 回の不要な APU フラッシュ・空打ち再突入・割込 5M ステートマシンを排除 | DMG/CGB 倍速 `step()` vs `run_frame()` 完全一致テスト ＋ APU 途中書換一致テスト | ✅ 完了 |
| 19 | `Apu::advance` ワンパス統合ループ ＋ 一定出力区間の複数サンプル一括生成 ＋ CH3 展開 | `core/src/apu.rs` | `skip` と `emulate_cycle_raw` の二重更新を統合し、一定出力スパンを一括出力して 4ch 発音負荷を約 -39% 削減 | `emulate_cycle()` vs `advance()` 全出力・境界・途中書換完全一致テスト | ✅ 完了 |
| 20 | PPU 2px ペア LUT (`[[u16; 2]; 16]`) ＋ `WRITE_PX` 特殊化 ＋ DMG パレットキャッシュ ＋ ブランチレスタイル索引 | `core/src/ppu.rs` | 8px 描画を 4 ペア LUT 引きへ圧縮、無スプライト行の `bg_pixel_buffer` 書込ゼロ化、DMG パレット毎行再構築排除 | 全 256×256 `write_tile8` 両モード網羅テスト、`scx`/`wx`/符号付きタイル一致テスト | ✅ 完了 |
| 21 | PPU スプライト OAM 144bit スキャンラインマスク ＋ 1 比較判定 ＋ `chunks_exact(4)` | `core/src/ppu.rs` | スプライト不在スキャンラインの 40 枚走査を 1 ビット判定 O(1) 化、判定 3 条件→1 条件へ簡約 | 全 144×256×2 条件＆ビットマスク網羅テスト ＋ OAM 書込/DMA/高さ切替テスト | ✅ 完了 |
| 22 | `run_fast` 安全境界またぎ (`allow_overshoot`) ＋ ブランチレス条件判定 ＋ MMU 1 比較化 ＋ APU バッチ 1024 化 | `core/src/cpu/fast.rs`, `core/src/gameboy.rs`, `core/src/mmu.rs`, `core/src/ppu.rs`, `core/src/timer.rs` | PPU/Timer 境界での厳密 1 サイクル転落を大幅削減、ポーリング 2 の冪乗除算回避、APU 呼出 1/4 化（併せて `Timer` `div_counter` 修正） | CALL/PUSH/POP/RET/LDH/BIT 境界またぎ＆`TMA=0xFE/0xFF` DMG/CGB 倍速完全一致テスト | ✅ 完了 |
| 23 | PPU `[u32; 16]` 2px ペア LUT ＋ 32bit 一括ストア・`ROR #16` ＋ Window 遮蔽クリッピング | `core/src/ppu.rs` | 8px 描画を 32bit×4 ロード/ストア化、`h_flip` を `rotate_right(16)` 1 命令化、Window 重複域の BG 描画を完全スキップ | 全 256×256 `write_tile8` テスト、全 `wx` Window 遮蔽一致テスト、`scx` 全一致テスト | ✅ 完了 |
| 24 | APU 乗算なし `sample_frac` 更新 ＋ 一定出力スパン一括送出 (`push_raw_const`) ＋ レジスタスピル解消 | `core/src/apu.rs`, `core/src/platform.rs`, `teensy/src/audio.rs` | 毎サンプルの `SAMPLE_RATE*s` / `cur*s` / `raw_acc_to_i16` 再計算と 72B スタックスピルを排除、Teensy SAI2 リング書込をバッチ化 | `raw_const_to_i16` 全範囲 ±1 LSB 網羅テスト、`emulate_cycle()` vs `advance()` 完全一致テスト | ✅ 完了 |
| 25 | `GameBoy::run_frame` 厳密フォールバック＆`Ppu::step_mode` のホット／コールド分離 | `core/src/gameboy.rs`, `core/src/ppu.rs` | `run_frame` (23.6KB) のコールドコード分離により Teensy ITCM を大幅削減し、Cortex-M7 L1 / RP2350B 16KB XIP キャッシュ収まりを改善 | 全 `gb-core` テスト ＋ Teensy `real-cart` ELF セクション／シンボルサイズ確認 | ✅ 完了 |
| 26 | `run_fast` の WRAM 16bit スタック直通 ＋ `loop_cyc == 6` ポーリング除算回避 | `core/src/cpu/fast.rs`, `core/src/mmu.rs`, `core/src/wram.rs` | `PUSH`/`POP`/`CALL`/`RET`/`RETI` の 2 バイト連続アクセスを WRAM 直通 1 判定化、`BIT 1,(HL); JR` 6 サイクルループのハード除算排除 | `WRam` 16bit バンク境界テスト、除算等価網羅テスト、DMG/CGB 倍速完全一致テスト | ✅ 完了 |
| 27 | PPU `render_sprites` の透明画素 `CLZ` スキップ ＋ `CGB` 定数特殊化 | `core/src/ppu.rs` | `lo \| hi` とクリップマスクから不透明画素だけを `leading_zeros()`（ARM `CLZ`）で直接走査し、`cgb_mode` 分岐と不要な `bg_pixel_buffer` 参照を排除 | DMG/CGB × `x_flip` × 優先度 × 全端クリップのリファレンス網羅一致テスト | ✅ 完了 |
| 28 | APU CH3 波形 32 要素展開キャッシュ ＋ O(1) 乗算シフトサンプル数計算 | `core/src/apu.rs` | CH3 発火時のニブル分岐・音量シフトを `[u8; 32]` 1 回参照へ簡約、無音・一定出力区間のサンプル集計ループを `2^20` 冪乗＋乗算シフトで O(1) 化（`Apu::advance` -840B） | `div_44100` 全 1,092,676 値網羅、`advance_sample_span` 境界一致、CH3 キャッシュ＆リセット一致テスト | ✅ 完了 |
| 29 | `run_fast` ディスパッチの単一分岐テーブル化 ＋ 副作用のない I/O の取り込み ＋ レジスタペア 1 回アクセス | `core/src/cpu/fast.rs`, `core/src/mmu.rs`, `core/src/cpu/registers.rs` | 範囲パターンと `_` を排して全 opcode を列挙し、比較の連鎖を分岐テーブル 1 回に集約。厳密フォールバックへ落ちる命令を削減 | 差分ファジング（`core/src/fuzz_tests.rs`） | ✅ 完了 |
| 30 | ALU フラグ計算のビット演算化 | `core/src/cpu/exec.rs` | 桁上がりごとの比較・分岐を排除 | 全オペランド × C 入力の網羅テスト | ✅ 完了 |
| 31 | PPU 行描画のタイル単位・ビットマスク方式化 | `core/src/ppu.rs` | BG 優先度とスプライト合成を画素ループからビット演算へ移し、`bg_pixel_buffer` を廃止 | 画素単位の参照レンダラとの一致（乱数シーン、全 SCX / WX / スプライト X） | ✅ 完了 |
| 32 | 頻繁に触れるフィールドを構造体先頭へ固定配置（`repr(C)`） | `core/src/{mmu,ppu,wram,gameboy}.rs` | 4KB を超えるオフセットで必要な `movw` / `movt` を排除 | 既存テスト＋描画バッファ整列の const アサーション | ✅ 完了 |
| 33 | `Apu::advance` の二重更新排除 | `core/src/apu.rs` | 発火サイクルを次の区間へ含め、タイマー更新を 1 イベント 1 回に（`Apu::advance` −23%） | `emulate_cycle()` との乱数書込一致 320 万ケース | ✅ 完了 |
| 34 | HDMA の 16 バイト一括転送 | `core/src/mmu.rs`, `core/src/ppu.rs`, `core/src/wram.rs` | アドレスデコードと書込可否判定をブロックごとに 1 回へ | 1 バイトずつの転送との乱数一致テスト | ✅ 完了 |

### 第 6 弾（#29〜#34）の実測値

`tools/m7_bench`（QEMU の Cortex-M7 上で CGB 倍速の合成ゲーム ROM を実行し、命令数を決定的に数える）での 1 フレームあたり命令数。
画像・音声のハッシュと CPU の最終状態は全段階で同一。使い方は `cd tools/m7_bench && cargo run --release`。

| 段階 | 命令 / フレーム |
|---|---|
| 着手前 | 1,382,343 |
| #29・#30（PPU 着手前まで） | 1,108,458 |
| #31 | 921,052 |
| #29 の残り（`_` 除去・ペアアクセス） | 893,172 |
| #32 | 868,097 |
| #33 | 843,345 |
| #34 | 820,291 |
| HBlank DMA の APU 同期漏れ修正後（最終） | **821,469（−40.6%）** |

数値の読み方:

- **命令数であって実時間ではない。** デュアルイシュー・分岐予測・キャッシュ・実カートの待ちは含まない。実機のフレーム負荷は `record_work` で確認する。
- **`run_fast` の短縮は、実カートの ROM を実行している間はほぼ見えない。** ROM 1 バイトの読出は `/RD=L` から `ROM_ACCESS_CYCLES`（112cyc）で律速され、命令処理が短くなった分は待ちに置き換わる。実機で効くのは主に PPU・APU・DMA と、WRAM / HRAM 上のコード。
- 差分ファジングは最終コードで 248,000 シード一致。ただし I/O レジスタ自体を命令として実行するプログラム（乱数シードの約 7%）は、以降のフレームを比較対象外とする既知の制限（理由は `core/src/fuzz_tests.rs`）。
- 1 種類の合成 ROM の値なので、削減率はタイトルによって変わる。#31 の効果は主にスプライト合成によるもので、スプライトを無効にすると PPU の削減は約 5% にとどまる。x86 ホストの `perf_bench` では、スプライトなしの CGB 100% dense がむしろ約 10% 遅くなった。

### 調査したが見送った項目

| 項目 | 理由 |
|---|---|
| `draw_tiles` の VRAM を 1 本の配列として索引する | 820,291 → 826,613 と悪化（レジスタ不足でスピルが増える） |
| タイル行の書込を 128bit 単位にまとめる | −0.2% のみ。`unsafe` を増やす価値がない |
| CGB パレット書込の差分更新 | `Ppu::write` 全体でも 0.9%。パレット表の部分更新は不整合の余地を増やす |
| パルス波で出力が変わらないステップをまとめる | APU の残りコストの多くは出力が変化するイベントで、効果が小さい |
| 厳密フォールバック（APU 書込・HALT・EI）の高速パス取り込み | 約 2%。割り込みと同期の境界であり、正解基準と一致させる難度に見合わない |

### 各項目の詳細設計

#### 1. PPU `bg_pixel_buffer` のスキャンライン化
> #31 で `bg_pixel_buffer` 自体を廃止した。以下は当時の設計。

- `Ppu::bg_pixel_buffer` は現在 `[u8; LCD_WIDTH * LCD_HEIGHT]`（23,040 バイト）だが、`render_bg` → `render_window` → `render_sprites` は常に現在のスキャンライン `self.ly` の 1 行分しか参照しない。
- `[u8; LCD_WIDTH]`（160 バイト）に縮小しても挙動は完全に同一であり、約 22.9KB の DTCM スタック削減とキャッシュ効率向上が同時に得られる。

#### 2. PPU 単色無地タイル高速塗りつぶし
- `Ppu::write_tile8` で `(lo | hi) == 0` の場合、全 8 ピクセルがカラーインデックス 0 である。
- `EXPAND_2BPP` 引きと 8 回のシフト／パレット参照をスキップし、`b.fill(pal[0])`・`p.fill(prio_bit)` で一括書き込みする（コンパイラが 32bit ストアに最適化）。

#### 3. CPU `run_fast` の読み取り専用 I/O ポーリング高速化 ＋ `#[cold]` ヒント
- `GameBoy::run_frame` が `Cpu::run_fast` に渡す予算 `budget` は `cycles_to_next_event` 以下であるため、予算内では PPU のモードや `LY`（`0xFF44`）は絶対に変化しない。
- したがって `LDH A, (a8)` (`0xF0`) / `LD A, (a16)` (`0xFA`) による副作用ゼロかつ予算内不変の PPU 制御・位置レジスタ読み出し（`0xFF40`, `0xFF42..=0xFF45`, `0xFF47..=0xFF4B`、特に VBlank/HBlank ポーリングで多用される `0xFF44 (LY)`）を `run_fast` 内で直接処理してもサイクル精度は 100% 保たれる。
- あわせて `Mmu::read_slow` / `Mmu::write_slow` に `#[cold]` を付与し、ホットパス（ROM / WRAM / HRAM）の分岐予測とコード配置を最適化する。

#### 4. APU 整数固定小数点パイプライン
- `AudioSink` トレイトにデフォルト実装付きの `push_raw(&mut self, left_acc: u32, right_acc: u32, acc_n: u32)` を追加する。
  - デフォルト実装は従来通り `f32` に正規化して `self.push(l, r)` を呼ぶため、`gb-host` や `audio_dump`・`NullAudio` は変更不要。
  - `SaiAudio`（Teensy）のみ `push_raw` をオーバーライドし、`acc_n == 23 / 24` の事前計算 Q16 スケール係数で整数乗算＋シフトだけで直接 `i16` サンプルを生成する。

#### 5. Cortex-M7 専用ターゲット指定
- `teensy/.cargo/config.toml` の `rustflags` に `"-C", "target-cpu=cortex-m7"` を追加する。
- リンク後の `delay_exact` が引き続き `.p2align 3`（8 バイト境界）および `subs / bne` 2 命令ループにコンパイルされることを逆アセンブルで確認する。

#### 6. `real-cart` の `.rodata` DTCM 配置
- 現状 `real-cart` ビルドの `.rodata` は約 11.7KB（`0x2ee8`）、DTCM 空き容量は約 18.4KB あるため、`.rodata` 丸ごと `Memory::Dtcm` に収まる。
- `G1_LO_LUT` / `G1_HI_LUT` / `G2_LO_LUT` / `EXPAND_2BPP` / `DECODE_TABLE` などの高頻度テーブルが AXI 経由 OCRAM から 0 ウェイト DTCM へ移り、D-cache の圧迫も解消される。

---

## 2. 実機検証が必要な改善項目（今後の候補・検証待ち）

実カートリッジ・ST7789 液晶・MAX98357A DAC・自作 PCB での動作確認が必要な項目。項目 A は先行実装済みで実機検証待ち、項目 B〜G は未着手。

| # | 項目 | 対象 | 期待効果 | 状態・実機検証が必要な理由 |
|---|---|---|---|---|
| A | 実カート ROM 読出の先行アドレス発行（パイプライン化） | `teensy/src/cartridge.rs`, `core/src/platform.rs`, `core/src/gameboy.rs`, `core/src/mmu.rs` | 命令実行時間と ROM 応答待ち（約 232ns）を並列化し、100% 直読のまま読出待ちを大幅隠蔽（Teensy ITCM も -14KB 縮小、ローカル試算で約 35〜55% 削減） | **🔧 実装済（実機検証待ち）**: 実カート（DMG マスク ROM / MBC1・3・5）での `/RD` 保持・アドレス遷移タイミング・割り込み競合の実機動作検証が必要 |
| B | PPU → SPI DMA ゼロコピー化（`FB[back]` への直接描画） | `core/src/ppu.rs`, `core/src/platform.rs`, `teensy/src/display/mod.rs` | 毎フレーム 46KB の `fill_buffer` コピーと PPU 内 46KB バッファを撤去 | ⏳ 未着手: ST7789 向け 32bit SPI ワード内のハーフワード順・DMA 転送中のバッファ切替競合・画面テアリングの実機確認が必要 |
| C | 自作 4 層 PCB 実装後の `ROM_SETUP_ITERS` / `ROM_ACCESS_ITERS` 再チューニング | `teensy/src/cartridge.rs` | 4 層 PCB による配線長・寄生容量低減を活かし、ブレッドボード基準（約 232ns）から待機サイクルを短縮 | ⏳ 未着手: 4 層 PCB 実機＋複数タイトル実カートでの 32KB 全ビット反転スイープ実測が必要 |
| D | LPSPI4 DMA の `FCR.TXWATER` 調整・オーバーレイ描画の非ブロッキング化 | `teensy/src/display/mod.rs` | DMA バースト効率向上および FPS オーバーレイ再有効化時のフレームスパイク回避 | ⏳ 未着手: ST7789 での SPI グリッチ／ブラックアウト現象（`docs/blackscreen_investigation.md`）が再発しないことの実機確認が必要 |
| E | 先行発行する番地の選択（分岐確定時・ROM データ読出後） | `core/src/cpu/fast.rs`, `core/src/platform.rs`, `teensy/src/cartridge.rs` | 現状は常に `addr + 1` を先行発行するため、成立した分岐と ROM 上のデータ読出の直後が MISS になる（`prefetch_sim` の最悪負荷で 17.1%）。次の opcode 番地を渡せれば減らせる | ⏳ 未着手: `/RD` とアドレス線の遷移順が変わるため実カートでの確認が必要 |
| F | 固定待ち時間の短縮（`draw()` の `asm::delay(600)`、入力の `SETTLE_DELAY`） | `teensy/src/display/mod.rs`, `teensy/src/input.rs` | `draw()` の 1 回分だけで約 1µs / フレーム | ⏳ 未着手: LCD の D/C とボタン行列の配線容量に依存 |
| G | 関数・分岐先のアライメント指定 | `teensy/.cargo/config.toml` | 分岐先のフェッチ効率向上 | ⏳ 未着手: 命令数には現れず、DWT による実時間でしか評価できない |

### 実機検証チェックリスト（Teensy 4.1 `real-cart`）

実機環境（ブレッドボードまたは 4 層 PCB）へ書き込んだ際に以下を順番に確認する：

#### 1. 項目 A（1 バイト先行アドレス発行・`72dbc84`）の動作確認
- [ ] **起動ヘッダ検査**: USB シリアルログに `header_checksum=ok` と正常な `cgb_flag` / `cart_type` / `rom_size` が出ること（`0x134..=0x14C` の連続読出でプリフェッチ HIT が連続発生する最初の関門）
- [ ] **複数マッパー実カートでの動作**: DMG (ROM only / MBC1)・MBC3（RTC 含む）・MBC5（CGB 倍速対応タイトル含む）で起動・グラフィック化け・フリーズがないこと
- [ ] **バンク切替と SRAM セーブ**: 頻繁なバンク切替・SRAM セーブ書込後に電源再投入してセーブデータが破損していないこと（`write()` 前の `/RD=H` 解除＋100ns ターンアラウンド確認）
- [ ] **性能効果の実測**: 従来実装（`89fce19` 以前）と `72dbc84` 以降で `record_work`（1 フレーム実処理時間 [µs]）を比較し、フレーム負荷低下を確認する（ローカル試算: `cargo run -p gb-core --release --features rgb565-output --example prefetch_sim`）
- **不具合時の切り分け手順**:
  - 読出ビット化けが出る場合: `teensy/src/cartridge.rs` の `ROM_ACCESS_CYCLES`（現在 `112` ≒ 187ns）を `128`〜`140` へ増やして再確認
  - バンク切替／SRAM 書込で化ける場合: `ROM_BUS_TURNAROUND_ITERS`（現在 `30` = 100ns）を `45`〜`60` へ増やす、または `72dbc84` を一時リバートして A/B 切り分け

#### 2. 第 1〜5 弾 Teensy 側最適化（#4, #5, #6, #17, #24）の実機回帰確認
- [ ] **起動・メモリ安定性**: `cortex-m7` ターゲット（#5）・`.rodata` DTCM 配置（#6）・`GameBoy::init_in_place`（#17）でクラッシュやスタック異常が起きないこと
- [ ] **音声品質・ペーシング**: `SaiAudio::push_raw` / `push_raw_const`（#4, #24）で 4ch 発音・無音遷移・効果音にノイズや音飛びがなく、59.7fps の WFI ペーシングが安定すること
- [ ] **画面表示**: PPU `[u32; 16]` 2px ペア LUT・Window 遮蔽クリッピング・OAM 144bit マスク（#20, #21, #23）で BG・Window・スプライトの描画乱れやちらつきがないこと

#### 3. 第 6 弾（#29〜#34）の実機回帰確認
- [ ] **性能効果の実測**: `8bb7781` と第 6 弾適用後で `record_work`（1 フレーム実処理時間 [µs]）を比較すること
- [ ] **画面・音声**: スプライトと BG の優先順位、Window、HBlank DMA を使うタイトルの描画、および 4ch の発音に乱れがないこと

### 補足: GB/GBC 実カートプリフェッチの最適解（Teensy 4.1 vs RP2350B）

ROM 域 (`0x0000..=0x7FFF`) に限定し、MBC レジスタ書込（バンク切替）や `/RESET` 発生時に先読みを即破棄すれば、エミュレータ上の論理サイクル精度（M-cycle/T-cycle）を 100% 維持したまま実カート読出の物理待機を隠蔽できる（SRAM/RTC 域 `0xA000..=0xBFFF` は副作用・時刻変化があるため対象外）。ただし、MCU アーキテクチャにより最適解が異なる：

- **Teensy 4.1（単コア Cortex-M7）→「1 バイト先行アドレス発行（パイプライン化）」が最適**
  - `PC` を読んだ直後に `PC+1` のアドレス線と `/RD=LOW` だけを先行アサートし、CPU が命令実行している裏で実カートにデータ線を確定させる（GB 実機の 1 バイト・フェッチオーバーラップと同じ思想、キャッシュゼロ）。
  - 単コア CPU が複数バイト先読み FIFO を自前で回すと 232ns×N 回ブロックするうえ分岐破棄の損が出るため不向き。また i.MX RT1062 の FlexIO はピン制約と演算・分岐機能の欠如から 28 本の実カート自律プリフェッチには適さない。
- **RP2350B（Dual Cortex-M33 + PIO）→「PIO による GBA 風小規模プリフェッチ FIFO（4〜16B）」が最適**
  - PIO ステートマシンが CPU と完全並列に連続アドレスを実カートから先読みして RX FIFO へ供給できる（分岐や MBC 書込時は即フラッシュ）。GBA 実機のハードウェア・プリフェッチバッファ（16B FIFO）に相当する構成を実カート直読のまま実現可能。

---

## 3. 非採用方針（実カート直読維持のため）

- **OCRAM / DTCM ROM バンクキャッシュ**: `d42ded9` で撤去済み。実カートリッジへの毎サイクル実アクセスを維持する方針のため再導入しない。
- **命令ブロックキャッシュ / 簡易 JIT コンパイル**: 実カートリッジからリアルタイムにオペコードを読み続ける体験・挙動と相反する上、現行でも負荷 20% 台（空き時間 75〜80%）の余裕があるため採用しない。
