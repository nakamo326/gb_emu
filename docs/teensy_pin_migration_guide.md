# Teensy 4.1 ピンアサイン変更ガイド（PCB 最適化版への移行）

作成日: 2026-12-12  
対象コミット: `aa3febe`（旧アサイン）→ `a2da37f`（新アサイン）  
関連ドキュメント: [全ピン割り当て](teensy_gpio_pin_assignments.md) / [実カートリッジ配線ガイド](real_cart_wiring.md) / [ボタン配線ガイド](teensy_button_wiring.md)

PCB 1 基板化（USB-C 給電・バッテリー駆動・バックライト PWM 調光・残量監視対応）に向けて Teensy 4.1 のピン割り当てを最適化した際の、**旧構成から新構成への変更点とブレッドボード差し替え手順**をまとめたガイドです。

---

## 1. 変更の概要と目的

全 42 ピン（P0〜P41）のうち、**13 本は変更なし（据え置き）**、**29 本が変更対象**です。変更の狙いは以下の 5 点です。

1. **オーディオを `SAI1` → `SAI2` (`P2, P3, P4` 連続) へ移行**
   - Left ヘッダ上端（L4–L6）に 3 本連続配置し、LCD 配線（`P8–P13`）から物理的に隔離してクロストーク（黒画面バグの要因）を防ぐ。
   - 従来の `P23 (D7)` と `SAI1_MCLK` の共用ハックを解消する。
2. **`LPSPI4` の未接続ピン `P10 (PCS0)`・`P12 (MISO)` を解放**
   - `Lpspi::without_pins` で `MOSI (P11)`・`SCK (P13)` のみ SPI 化し、浮いていた 2 本をカートリッジのアドレス線へ転用。
   - これにより携帯機向けの **`BL_PWM` (`P8`, `FLEXPWM1_PWMA3`)** と **`VBAT_ADC` (`P26`, `ADC2_IN3`)** を確保。
3. **ボタンマトリクス 6 本を Left 下端 `P27–P32` 連続に集約**
   - 右側 `P36` に孤立していた `IN3` を左側へ回収し、ボタン配線を片側連続に統一。
4. **カートリッジ制御 4 線を Right 下端 `P34–P37` 連続（全線 `GPIO2`）に集約**
   - `IN3` 撤去により `/RD, /WR, /CS, /RESET` を R20–R23 の 4 本連続に整理。
5. **カートリッジアドレス線 `A0–A15` を左右単調配置へ整理（ソフトは LUT 化）**
   - `A0–A8` を Left 上→下、`A9–A15` を Right 上→下に並べ、PCB 上での交差を大幅に削減。ファームウェア側はコンパイル時生成 LUT により高速駆動。

---

## 2. 変更なし（そのまま残す 13 本）

以下の **13 本は一切抜き差し不要** です。

| カテゴリ | Teensy ピン | 信号 | 備考 |
|---|---:|---|---|
| **ディスプレイ** | **P9** | Display `DC` | 変更なし |
| | **P11** | Display `MOSI` | 変更なし |
| | **P13** | Display `SCK` | 変更なし（`CS=GND`, `RST=3.3V`, `BL=3.3V` もブレッドボード上はそのまま） |
| **カート Data** | **P14** | Cart `D0` | U2 `1A1` (pin 47) — D0–D7 は全 8 本変更なし |
| | **P15** | Cart `D1` | U2 `1A2` (pin 46) |
| | **P40** | Cart `D2` | U2 `1A3` (pin 44) |
| | **P41** | Cart `D3` | U2 `1A4` (pin 43) |
| | **P17** | Cart `D4` | U2 `1A5` (pin 41) |
| | **P16** | Cart `D5` | U2 `1A6` (pin 40) |
| | **P22** | Cart `D6` | U2 `1A7` (pin 38) |
| | **P23** | Cart `D7` | U2 `1A8` (pin 37) ※`SAI1_MCLK` 共用ハックも解消 |
| **カート Addr** | **P21** | Cart `A9` | U1 `2A2` (pin 35) — アドレス線で唯一そのまま |
| **カート Ctrl** | **P37** | Cart `/RESET` | U2 `2A4` (pin 32) |

---

## 3. 実際に変更するピン（機能別・差し替え表）

ブレッドボードでは **「相手側（MAX98357A / ボタンマトリクス / U1・U2 の A 側）」はそのままで、Teensy 側のジャンパ線だけ差し替える** のが一番確実です。

### 3.1 オーディオ（MAX98357A: `SAI1` → `SAI2`、3 本）

| 信号 | MAX98357A 側 | 旧 Teensy ピン | → | 新 Teensy ピン | 物理位置 |
|---|---|---:|:---:|---:|---|
| `TX_DATA` | `DIN` | P7 | → | **P2** | Left L4 |
| `TX_SYNC` | `LRC` | P27 | → | **P3** | Left L5 |
| `TX_BCLK` | `BCLK` | P26 | → | **P4** | Left L6 |

- `P2, P3, P4` の 3 本連続になります。

### 3.2 ボタンマトリクス（2×4、6 本）

ボタン基板・ダイオード側の配線は変更不要です。Teensy 側を **Left 下端 `P27–P32` の 6 本連続** へ 1 ピンずつ上に詰めます（`IN3` のみ右側 `P36` から左側 `P32` へ移動）。

| 信号 | 対象ボタン | 旧 Teensy ピン | → | 新 Teensy ピン | 物理位置 |
|---|---|---:|:---:|---:|---|
| `SEL_DIR` | 方向キー列 | P28 | → | **P27** | Left L19 |
| `SEL_ACT` | アクション列 | P29 | → | **P28** | Left L20 |
| `IN0` | 右 / A | P30 | → | **P29** | Left L21 |
| `IN1` | 左 / B | P31 | → | **P30** | Left L22 |
| `IN2` | 上 / Select | P32 | → | **P31** | Left L23 |
| `IN3` | 下 / Start | P36 | → | **P32** | Left L24 |

### 3.3 カートリッジ制御線（3 本 + **U2 `1DIR` の移設**）

> **重要**: `/RD` は **U2 の `2A1` (pin 36)** だけでなく、**U2 の `1DIR` (pin 1)** にも直結されています。`P33` → **`P34`** へ移す際、**必ず `1DIR` (pin 1) への接続も `P34` 側へ移してください**（ここが `P33` のままだとデータバス方向が切り替わらず読み込みに失敗します）。

| 信号 | U2 側ピン | 旧 Teensy ピン | → | 新 Teensy ピン | 物理位置 |
|---|---|---:|:---:|---:|---|
| **`/RD`** | U2 `2A1` (pin 36) **＋ U2 `1DIR` (pin 1)** | P33 | → | **P34** | Right R23 |
| `/WR` | U2 `2A2` (pin 35) | P34 | → | **P35** | Right R22 |
| `/CS` | U2 `2A3` (pin 33) | P35 | → | **P36** | Right R21 |
| `/RESET` | U2 `2A4` (pin 32) | P37 | → | P37（変更なし） | Right R20 |

- 10kΩ プルアップ抵抗（Teensy 側 3.3V）が U2 の `2A1–2A4` 側に付いている場合はそのままで OK です。Teensy ピン側に直挿ししている場合は新しいピンへ移してください。

### 3.4 カートリッジアドレス線（`A9` を除く 15 本）

U1 (`SN74LVC16T245`) の B 側 ↔ カートリッジ端子、および U1 側の 47kΩ プルダウンは変更不要です。U1 の A 側から Teensy へのジャンパ線 15 本を差し替えます。

#### Left 側（上→下へ単調配置: `A0–A8`）

| 信号 | U1 A 側ピン | 旧 Teensy ピン | → | 新 Teensy ピン | 物理位置 |
|---|---|---:|:---:|---:|---|
| `A0` | `1A1` (pin 47) | P19 | → | **P0** | Left L2 |
| `A1` | `1A2` (pin 46) | P18 | → | **P1** | Left L3 |
| `A2` | `1A3` (pin 44) | P38 | → | **P5** | Left L7 |
| `A3` | `1A4` (pin 43) | P39 | → | **P6** | Left L8 |
| `A4` | `1A5` (pin 41) | P24 | → | **P7** | Left L9 |
| `A5` | `1A6` (pin 40) | P25 | → | **P10** | Left L12 |
| `A6` | `1A7` (pin 38) | P0 | → | **P12** | Left L14 |
| `A7` | `1A8` (pin 37) | P1 | → | **P24** | Left L16 |
| `A8` | `2A1` (pin 36) | P20 | → | **P25** | Left L17 |

#### Right 側（上→下へ単調配置: `A9–A15`）

| 信号 | U1 A 側ピン | 旧 Teensy ピン | → | 新 Teensy ピン | 物理位置 |
|---|---|---:|:---:|---:|---|
| `A9` | `2A2` (pin 35) | P21 | → | P21（変更なし） | Right R6 |
| `A10` | `2A3` (pin 33) | P2 | → | **P20** | Right R7 |
| `A11` | `2A4` (pin 32) | P3 | → | **P19** | Right R8 |
| `A12` | `2A5` (pin 30) | P4 | → | **P18** | Right R9 |
| `A13` | `2A6` (pin 29) | P5 | → | **P39** | Right R18 |
| `A14` | `2A7` (pin 27) | P6 | → | **P38** | Right R19 |
| `A15` | `2A8` (pin 26) | P8 | → | **P33** | Right R24 |

- `A15` (`P33`) は起動直後に `SAI2_MCLK` として初期化 API に渡されますが、`IOMUXC_GPR1::SAI2_MCLK_DIR=0` のため外部出力されず、直後の `GpioCart::new` で GPIO 出力に切り替わります。

### 3.5 新規予約ピン（2 本 — ブレッドボード検証では未接続で OK）

| 新 Teensy ピン | 物理位置 | 旧用途 | 新用途 | ブレッドボードでの扱い |
|---:|---|---|---|---|
| **P8** | Left L10 | Cart `A15` | Display `BL_PWM` (`FLEXPWM1_PWMA3`) | **未接続で OK**（旧 `A15` の線を抜く。液晶 BL は 3.3V 直結のままで動作） |
| **P26** | Left L18 | Audio `SAI1_TX_BCLK` | Battery `VBAT_ADC` (`ADC2_IN3`) | **未接続で OK**（旧 `BCLK` の線を `P4` へ移し、`P26` は空けておく） |

---

## 4. Teensy ピン番号順（P0〜P41）Before / After 全一覧

差し替え後の目視・テスタ確認用チェック表です。

| Pin | 位置 | 旧アサイン (`aa3febe`) | 新アサイン (`a2da37f`) | 変更 |
|---:|:---:|---|---|:---:|
| P0 | L2 | Cart A6 | **Cart A0** | 変更 |
| P1 | L3 | Cart A7 | **Cart A1** | 変更 |
| P2 | L4 | Cart A10 | **Audio TX_DATA (SAI2)** | 変更 |
| P3 | L5 | Cart A11 | **Audio TX_SYNC (SAI2)** | 変更 |
| P4 | L6 | Cart A12 | **Audio TX_BCLK (SAI2)** | 変更 |
| P5 | L7 | Cart A13 | **Cart A2** | 変更 |
| P6 | L8 | Cart A14 | **Cart A3** | 変更 |
| P7 | L9 | Audio TX_DATA (SAI1) | **Cart A4** | 変更 |
| P8 | L10 | Cart A15 | **Display BL_PWM** (未接続可) | 変更 |
| P9 | L11 | Display DC | Display DC | そのまま |
| P10 | L12 | Display PCS0 (未接続) | **Cart A5** | 変更 |
| P11 | L13 | Display MOSI | Display MOSI | そのまま |
| P12 | L14 | Display MISO (未接続) | **Cart A6** | 変更 |
| P13 | R14 | Display SCK | Display SCK | そのまま |
| P14 | R13 | Cart D0 | Cart D0 | そのまま |
| P15 | R12 | Cart D1 | Cart D1 | そのまま |
| P16 | R11 | Cart D5 | Cart D5 | そのまま |
| P17 | R10 | Cart D4 | Cart D4 | そのまま |
| P18 | R9 | Cart A1 | **Cart A12** | 変更 |
| P19 | R8 | Cart A0 | **Cart A11** | 変更 |
| P20 | R7 | Cart A8 | **Cart A10** | 変更 |
| P21 | R6 | Cart A9 | Cart A9 | そのまま |
| P22 | R5 | Cart D6 | Cart D6 | そのまま |
| P23 | R4 | Cart D7 (+SAI1_MCLK) | Cart D7 | そのまま |
| P24 | L16 | Cart A4 | **Cart A7** | 変更 |
| P25 | L17 | Cart A5 | **Cart A8** | 変更 |
| P26 | L18 | Audio TX_BCLK (SAI1) | **Battery VBAT_ADC** (未接続可) | 変更 |
| P27 | L19 | Audio TX_SYNC (SAI1) | **Button SEL_DIR** | 変更 |
| P28 | L20 | Button SEL_DIR | **Button SEL_ACT** | 変更 |
| P29 | L21 | Button SEL_ACT | **Button IN0** | 変更 |
| P30 | L22 | Button IN0 | **Button IN1** | 変更 |
| P31 | L23 | Button IN1 | **Button IN2** | 変更 |
| P32 | L24 | Button IN2 | **Button IN3** | 変更 |
| P33 | R24 | Cart /RD (+U2 1DIR) | **Cart A15** (+SAI2_MCLK init) | 変更 |
| P34 | R23 | Cart /WR | **Cart /RD (+U2 1DIR)** | 変更 |
| P35 | R22 | Cart /CS | **Cart /WR** | 変更 |
| P36 | R21 | Button IN3 | **Cart /CS** | 変更 |
| P37 | R20 | Cart /RESET | Cart /RESET | そのまま |
| P38 | R19 | Cart A2 | **Cart A14** | 変更 |
| P39 | R18 | Cart A3 | **Cart A13** | 変更 |
| P40 | R17 | Cart D2 | Cart D2 | そのまま |
| P41 | R16 | Cart D3 | Cart D3 | そのまま |

---

## 5. ブレッドボード差し替え手順と確認チェックリスト

衝突・挿し間違いを防ぐため、以下の順で作業してください。

1. **電源 OFF・カートリッジ取り外し**
   - USB ケーブルを抜き、実カートリッジも抜く。
2. **変更対象 29 本の Teensy 側だけ一度抜く（グループごと）**
   - 据え置き 13 本（`P9, P11, P13, P14–17, P21–23, P37, P40, P41`）には触らない。
3. **小さいグループから順に差し直す**
   1. **オーディオ 3 本**: MAX98357A の `DIN → P2`, `LRC → P3`, `BCLK → P4`
   2. **ボタン 6 本**: `SEL_DIR → P27`, `SEL_ACT → P28`, `IN0 → P29`, `IN1 → P30`, `IN2 → P31`, `IN3 → P32`
   3. **カート制御 3 本**: U2 `2A1` + **`1DIR` (pin 1)** → `P34`, U2 `2A2` → `P35`, U2 `2A3` → `P36`
   4. **カートアドレス 15 本**: U1 `1A1–1A8` (A0–A7) + `2A1` (A8) を Left 側 `P0, 1, 5, 6, 7, 10, 12, 24, 25` へ、U1 `2A3–2A8` (A10–A15) を Right 側 `P20, 19, 18, 39, 38, 33` へ
   5. **`P8` と `P26` に何も刺さっていないこと**を確認。
4. **通電前の導通チェック（カート未挿入）**
   - [ ] `U2 pin 1 (1DIR)` が **Teensy `P34`** と導通している（`P33` ではない）
   - [ ] `VIN–GND`・`3.3V–GND`・`VIN–3.3V` がショートしていない
5. **新ファームウェア書き込み & 段階確認**
   - まず `git pull` 後、`cd teensy && make flash`（通常ビルド）で **画面表示・SAI2 音声出力・ボタン 8 個** の動作を確認する。
   - 問題なければ電源を切って実カートリッジを挿し、`make FEATURES=real-cart flash` で書き込み、USB シリアルの `header_checksum=ok`、ゲーム起動・画面・音声・ボタン・セーブ動作を確認する。
