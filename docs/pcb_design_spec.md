# 自作 PCB 設計仕様書（Teensy 4.1 携帯 GB エミュレータ）

作成日: 2026-12-27  
目標: **JLCPCB 発注可能な 4 層 PCB + 片面 Economic PCBA 設計の完成**  
関連ドキュメント:
- [GPIO・周辺機能ピン割り当て](teensy_gpio_pin_assignments.md)
- [実カートリッジ レベル変換の設計判断](hardware_decisions_levelshift.md)
- [実カートリッジ 配線ガイド](real_cart_wiring.md)
- [ボタン配線ガイド (2x4 マトリクス)](teensy_button_wiring.md)

---

## 1. 全体要件サマリー

| 項目 | 決定仕様 | 備考 |
|---|---|---|
| フォームファクタ | **縦型（GB/GBC 風）** | 3D プリント専用ケース前提 |
| 基板外形 | **80 × 100 mm**（100×100mm 以内, 角 R3mm） | JLCPCB 最安帯。M2.5 ネジ穴 ×6 (`H1`–`H6`) |
| 層構成 | **4 層（L1: F.Cu / L2: GND / L3: +5V / L4: B.Cu）** | 板厚 1.6mm、FR-4、JLCPCB `JLC04161H-7628` |
| 実装方式 | **JLCPCB 片面 Economic PCBA（裏面 Bottom 集約・83 点）** | 大物コネクタ・ソケット・表面タクトスイッチ類のみ手はんだ（13 点） |
| MCU | **Teensy 4.1**（2.54mm ピンソケット着脱式） | Micro-USB を基板右端配置、`VUSB–VIN` パッドはカット必須。本体 Program ボタンはケースのピン穴から押下 |
| ディスプレイ | **2.4 インチ IPS ST7789V（240×320）生パネル＋50pin FPC** | 横向き（320×240）配置。BuyDisplay `ER-TFT024IPS-3` 公式図面準拠（外形 **59.46×42.72mm**, AA 48.96×36.72mm, FPC長 27.00mm 左短辺折り返し） |
| オーディオ | **スピーカーのみ**（`MAX98357A` QFN-16 直載せ＋JST-PH 2pin） | SAI2 (`P2/P3/P4`)、`SD_MODE=(L+R)/2` ミックス、ソフト音量制御 |
| ボタン入力 | **現行 8 ボタン固定**（SMD 低背タクト `Alps SKQG` / 5.2×5.2mm ×8） | `P27〜P32` 2×4 マトリクス＋ショットキー ×8（現行ファーム完全互換・表面 SMD 実装） |
| 実カートリッジ | **背面・上端トップローディング（GBA SP `AGS-001/101` 32pin SMD）** | **GB / GBC / GBA 全互換**・Gekkio 公式フットプリント準拠・裏面 SMD（LCD 裏に貫通ピンなし）＋`SN74LVC16T245DGGR` ×2 |
| USB-C・充電 | **USB-C 充電専用＋パワーパス（充電しながらプレイ可）** | `TYPE-C-31-M-12` (`C165948`) + `TP4056` + `AO3401A` ロードシェア回路、充電中/満充電 LED |
| バッテリー・電源 | **1S LiPo (3.7V, 1000〜2000mAh) JST-PH 2pin**＋**5V 昇圧**＋**SMD スライドスイッチ＋ロードスイッチ** | `PCM12SMTR` (`C221841`, PCBA実装) → `Q_SW` (`AO3401A`, 4A) + `TPS61023` 同期整流 5V 昇圧、OFF 時待機電力 0µA |

---

## 2. 電源・充電・パワーパス回路設計

### 2.1 電源ブロック図

```text
[USB-C 5V (VBUS)] ──┬──(5.1kΩ×2 on CC1/CC2)── GND
                    │
                    ├──► [D_BUS: B5819W / SS34] ──────┬──► [V_SYS] ──► [SW_PWR スライドスイッチ] ──► [V_SW]
                    │                                 │                                               │
                    ├──► [TP4056 充電IC (600mA)]      │                                               ├──► [100kΩ/100kΩ 分圧] ──► Teensy P26 (VBAT_ADC)
                    │      │ CHRG/STDBY LED           │                                               │
                    │      ▼                          │                                               └──► [TPS61023 5V昇圧 DCDC] ──► [5V_SYS]
                    │   [VBAT (JST-PH 2pin)] ──[Q_PP: AO3401A]                                                    │
                    │      (1S LiPo 3.7V)          ▲ Gate                                                         ├──► Teensy 4.1 VIN (※VUSB-VIN カット)
                    └──────────────────────────────┴──(100kΩ)── GND                                               │       └──► Teensy 内蔵 3.3V ──► LCD Logic / 245 VCCA / Pull-ups
                                                                                                                  ├──► GB Cart VCC (5V) + 245 VCCB (100nF + 100µF)
                                                                                                                  ├──► MAX98357A VDD (5V)
                                                                                                                  └──► LCD Backlight LEDA → (120Ω×4) → Q_BL (AO3400A, P8 PWM)
```

### 2.2 各電源ブロックの詳細定数・設計根拠

1. **USB-C 入力（充電専用）**
   - コネクタ: `TYPE-C-31-M-12` (16pin SMD, `C165948`)
   - `CC1`・`CC2` に各 **5.1kΩ (`C23186`)** を独立して GND へ接続（USB-C to C ケーブルでの 5V 給電に必須）。
   - `VBUS` に `10µF` + `100nF` デカップリング（必要に応じて ESD 保護ダイオード追加可）。`D+/D-` は未接続。

2. **充電回路 (`TP4056`, ESOP-8)**
   - `TEMP (Pin 1)` は **GND に直結**（2pin LiPo 使用時は浮かせると充電停止するため必須）。
   - `PROG (Pin 2)` に **2.0kΩ** を GND へ接続 → 充電電流 **`I_BAT = 1200 / 2.0k = 600 mA`**（1000mAh バッテリーでも 0.6C で安全、IC 発熱も抑制。1A にしたい場合は `1.2kΩ` へ変更可）。
   - `CHRG (Pin 7)` → 赤 LED + `1kΩ` → `VBUS`（充電中点灯）。
   - `STDBY (Pin 6)` → 緑 LED + `1kΩ` → `VBUS`（満充電点灯）。
   - 露出サーマルパッド（EP）は熱ビアで L2 GND プレーンへ接続。

3. **パワーパス（ロードシェア）回路**
   - `Q_PP`: **`AO3401A`**（P-MOSFET, `C15127` Basic）
     - **Drain** = `VBAT`、**Source** = `V_SYS`、**Gate** = `VBUS`（＋`100kΩ` で GND プルダウン）。
     - ボディダイオードは `VBAT → V_SYS` 向きになり、USB 5V のバッテリー逆流を完全ブロック。
   - `D_BUS`: ショットキーダイオード（`SS34` `C142458` または `B5819W` `C8598`、定格 ≥ 1A / 推奨 2〜3A）を `VBUS → V_SYS` に配置。
   - 動作: USB 接続時は `V_SYS ≈ 4.65V` で `Q_PP` が完全 OFF し、システムは USB 給電、`TP4056` は充電に専念（満充電検知が正常動作）。USB 抜去時は瞬時に `Q_PP` が ON（Rds(on) ≈ 50mΩ）してバッテリー給電へ無瞬断切替。

4. **物理スライドスイッチ & ハイサイドロードスイッチ (`Q_SW`) & バッテリー残量監視 (`P26`)**
   - `SW_PWR`: C&K **`PCM12SMTR`**（ライトアングル SMD スライドスイッチ, LCSC `C221841`, JLCPCB PCBA 裏面左端実装）でハイサイド P-MOSFET **`Q_SW` (`AO3401A`, `C15127`, 4.0A 定格)** のゲートを制御（`R_SWPU = 100kΩ` で `V_SYS` へプルアップ）。スイッチ接点電流はわずか `37µA` のみで、大電流負荷（最大 1.5A+）は `Q_SW` が低損失（Rds(on) ≈ 50mΩ）で開閉。
   - スイッチ OFF 時、充電回路のみ動作しシステム負荷は完全 0µA。
   - **`VBAT_ADC (P26)` は `V_SW`（スイッチ後段）から `100kΩ + 100kΩ` で分圧し、`P26` 直近に `100nF` を配置**。
     - スイッチ OFF 時は `V_SW = 0V` のため、分圧抵抗の待機消費電流 0µA かつ Teensy OFF 時の GPIO 逆流も完全ゼロ。
     - バッテリー動作時は `VBAT`（3.0〜4.2V → ADC 1.5〜2.1V）を高精度に監視でき、USB 給電中（`V_SW ≈ 4.65V` → ADC `≈ 2.33V`）も安全範囲内で USB 接続をソフト判別可能。

5. **5V 昇圧 DCDC (`TPS61023DRLR`, SOT-563, `C919459`)**
   - 同期整流・スイッチ電流制限 3.7A typ（1S LiPo 3.0V 入力でも 5V / 1.5A 以上を 93%+ の高効率で出力）。
   - ピン接続:
     - `Pin 1 (FB)`: 出力フィードバック。`V_FB = 0.595 V` のため **`R1 = 75kΩ`（`5V_SYS–FB`）+ `R2 = 10kΩ`（`FB–GND`）** → **`V_OUT = 0.595 × (1 + 75/10) = 5.06 V`**（実負荷・配線降下込みで理想的な 5.0V、両方 Basic Parts）。
     - `Pin 2 (EN)`: `V_SW` へ直結（または 10kΩ プルアップ）。
     - `Pin 3 (VIN)`: `V_SW`（直近に `10µF × 2` + `100nF`）。
     - `Pin 4 (GND)`: 電源 GND（出力コンデンサ GND と最短ループ）。
     - `Pin 5 (SW)`: **`1.0µH` シールドパワーインダクタ**（Isat ≥ 4.2A、例: `SNR5030-1R0MT` `C5127408` または `CKCS4018-1uH/N` `C354578`）経由で `V_SW` へ。
     - `Pin 6 (VOUT)`: `5V_SYS`（直近に `22µF × 2` または `10µF × 3` + `100nF`）。

6. **3.3V レール負荷見積もり（Teensy 4.1 内蔵レギュレータ保護）**
   - Teensy 4.1 内蔵 3.3V 出力の上限は約 250mA。
   - 本設計では消費電流の大きい **LCD バックライト（約 60mA）と MAX98357A（ピーク 300〜500mA）、GB カートリッジ（約 50〜100mA）をすべて `5V_SYS` 側へ逃がしている** ため、3.3V レールの外部負荷は LCD ロジック + `SN74LVC16T245` ×2 の VCCA 側（計 20mA 以下）のみとなり、Teensy 4.1 内蔵 3.3V で十分な余裕を確保できる。

---

## 3. 周辺回路設計

### 3.1 2.4 インチ IPS 生 LCD パネル（BuyDisplay `ER-TFT024IPS-3` 公式図面検証済み）
- **対象パネル**: EastRising / BuyDisplay `ER-TFT024IPS-3`（2.4" IPS, 240×320, ST7789V, タッチなし版、公式 Rev1.0 p.6 外形 **59.46 × 42.72 × 2.3 mm**, Active Area **48.96 × 36.72 mm**, 50pin 0.5mm ピッチ FPC 長 **27.00 mm**）
- **FPC コネクタ配置（公式図面 3D 折り返し検証済み）**:
  - 表面 `F.Cu` に横向き配置（`X=10.27..69.73, Y=5.00..47.72`）し、左短辺（`X=10.27`）から出る 27.00mm FPC を左基板端（`X=0`）で 180° 折り返して裏面 `B.Cu` の **`J_LCD`（`AFC07-S50ECC-00`, `C11098`, `X=7.5, Y=29.0, rot=270°`）** へ挿入（必要長 ~22.2mm に対し実長 27.00mm で余裕 +4.8mm）。
  - 折り返し後の接点面（`CONDUCTOR`）は `B.Cu` から外側向き＝**Top Contact（`C11098` と完全一致）**、Pin 1 は下端（`Y=41.25`）・Pin 50 は上端（`Y=16.75`）で FPC 中心線（`Y=28.97`）と 0.03mm 精度で整合済み。
- **4-wire SPI 接続（`IM[3:2:1:0] = 1110`）**:
  - `Pin 1 (LEDA)` ← `5V_SYS`
  - `Pin 2〜5 (LEDK1〜LEDK4)` → **各 120Ω（計 4 本）** → 合流して `Q_BL` (`AO3400A`, `C20917`) の Drain へ
    - `Q_BL` Gate ← Teensy **`P8 (BL_PWM)`**（`100Ω` 直列＋`100kΩ` GND プルダウン）、Source → `GND`
    - 電流検算: `(5.06V - 3.1V) / 120Ω ≈ 16.3mA/ch × 4 = 65mA`（最大定格 80mA 以内・Vf ばらつき保護）
  - `Pin 6 (IM0)` → `GND`、`Pin 7–9 (IM1–IM3)` → `3.3V`（4-wire 8-bit Serial Interface II）
  - `Pin 10 (RESET)` → `3.3V`（`10kΩ` プルアップ＋`100nF` to GND の簡易 RC パワーオンリセット推奨）
  - `Pin 34 (SDI)` ← Teensy **`P11 (MOSI)`**（必要に応じて 22〜33Ω ダンピング抵抗）
  - `Pin 36 (WRX / D/CX)` ← Teensy **`P9 (DC)`**
  - `Pin 37 (D/CX / SCL)` ← Teensy **`P13 (SCK)`**（必要に応じて 22〜33Ω ダンピング抵抗）
  - `Pin 38 (CSX)` → `GND`（常時選択、現行ソフト互換）
  - `Pin 40, 41 (VDDI)`・`Pin 42 (VCI)` → `3.3V`（`100nF` + `1µF` パスコン直近配置）
  - `Pin 43, 48–50 (GND)` および未使用入力（`Pin 11–32`, `Pin 35`）→ `GND`、`Pin 33 (SDO)`, `Pin 39 (TE)`, `Pin 44–47 (Touch)` → NC
- **ファームウェア側の小修正予定**:
  - [teensy/src/display/panel.rs](file:///wsl.localhost/Ubuntu/home/nakamo/workspace/gb_emu/teensy/src/display/panel.rs) の `St7789` を `WIDTH=320, HEIGHT=240`＋横向き `MADCTL`（`0x60` または `0xA0`）に変更（ピンアサイン変更なし）。

### 3.2 オーディオ（`MAX98357AETE+T`, TQFN-16, `C910544`）
- `Pin 1 (DIN)` ← Teensy **`P2 (SAI2_TX_DATA)`**
- `Pin 14 (LRCLK)` ← Teensy **`P3 (SAI2_TX_SYNC)`**
- `Pin 16 (BCLK)` ← Teensy **`P4 (SAI2_TX_BCLK)`**
- `Pin 7, 8 (VDD)` ← **`5V_SYS`**（直近に `100nF` + `10µF`）
- `Pin 3, 11, 15, EP` → `GND`（EP に熱ビア）
- `Pin 4 (SD_MODE)` ← **`5V_SYS` へ `1MΩ` プルアップ**（`(L+R)/2` モノラルミックス設定、GB ステレオ音源を両チャネル合成再生）
- `Pin 2 (GAIN_SLOT)` → **未接続（9dB デフォルト）** または `GND`（12dB）
- `Pin 9 (OUTP)`, `Pin 10 (OUTN)` → フェライトビーズ（または 0Ω）経由で **JST-PH 2pin スピーカーコネクタ**（8Ω 1W スピーカー接続、太め差動配線）

### 3.3 実 GB カートリッジ＆レベル変換（`SN74LVC16T245DGGR` ×2, `C148170`）
- ピン割り当て・プルアップ/プルダウン・パスコンは [real_cart_wiring.md](file:///wsl.localhost/Ubuntu/home/nakamo/workspace/gb_emu/docs/real_cart_wiring.md) に 100% 準拠：
  - `U1`: A0–A15（1DIR=2DIR=3.3V、1/OE=2/OE=GND）
  - `U2`: Bank1 = D0–D7（**1DIR = Teensy `P34 (/RD)` 直結**）、Bank2 = `/RD, /WR, /CS, /RESET`（2DIR=3.3V、未使用 2A5–2A8=GND、2B5–2B8=47kΩ to GND）
  - プルアップ/プルダウン: 制御線 10kΩ ×8、データ/アドレス/未使用 47kΩ ×52（JLCPCB Basic `C25819` 0603 単体、または 4 連抵抗アレイ）
  - デカップリング: U1/U2 各 VCCA/VCCB に `100nF`（計 4 個）、カート VCC に `100nF` + `100µF`（または `22µF×4` MLCC＋タンタル/電解）
- **カートリッジスロット（検証済み KiCad ライブラリ準拠・案 A 中段配置）**: **GBA SP（`AGS-001/101`）交換用 32pin SMD スロット**（1.50mm ピッチ、**GB / GBC / GBA カートリッジ全対応・無加工挿入可**、完全 SMD で表面 LCD 裏に貫通ピンが出ない）。
  - フットプリント: `Gekkio/gekkio-kicad-libs` 公式 **`GameBoy_Cartridge_AGS_1x32-1MP_P1.50mm_Socket_Horizontal`** の実測寸法（32 SMD パッド `1.0×2.4mm`、大型 SMD アンカー `6.0×3.0mm ×2`、`2.0mm` NPTH 位置決め穴 ×2）を 1:1 適用。
  - **中段配置（`X=44.0, Y=31.5`）＋ソケット内空洞活用**: `U1/U2`（高さ 1.2mm）を Teensy 4.1 ピンソケット（高さ 5〜8.5mm）内側の空洞（`Y=57.5`）へ格納することで、`J_CART` を基板中段まで下げ、カートリッジのはみ出し量を約 45mm → **約 26mm（約 60% 基板内収納）** まで短縮。スロット上側（`Y=0..21mm`）は部品ゼロの完全フラット構造。

### 3.4 ボタンマトリクス（2×4 = 8 ボタン）
- [teensy_button_wiring.md](file:///wsl.localhost/Ubuntu/home/nakamo/workspace/gb_emu/docs/teensy_button_wiring.md) に 100% 準拠（`P27=SEL_DIR, P28=SEL_ACT, P29–P32=IN0–IN3`）。
- 表面（Top）に **Alps `SKQG`（5.2×5.2mm 4ピン SMD 低背タクト、KiCad 公式 `SW_SPST_SKQG_WithoutStem`）×8** を手はんだ配置（裏面部品と貫通干渉なし）。
- 各スイッチ直列のショットキーダイオード ×8（`1N5819WS` `C191023`、アノード=IN 側、カソード=SEL 側）は **裏面（Bottom）に PCBA 実装**。

---

## 4. 基板物理レイアウト計画（78 × 100 mm）

```text
   表面 (Top: 表示 & 操作面)                 裏面 (Bottom: PCBA + 実装面)
 ┌───────────────────────────┐           ┌───────────────────────────┐
 │ ○                       ○ │           │ ○ ┌───────────────────┐ ○ │
 │   ┌───────────────────┐   │           │   │ 32pin GB Cart     │   │
 │   │  2.4" IPS ST7789  │   │  ~46mm    │   │ Slot (上向き挿入)  │   │
 │   │  (60.3 × 42.7 mm) │   │           │   └───────────────────┘   │
 │   │   320 × 240 横置   │   │           │   [FPC 50p] [U1 245][U2]  │
 │   └───────────────────┘   │           │                           │
 │     [● CHG/FULL LED]      │           │ [SW]  ┌───────────────┐   │
 │                           │           │ (電源)│  Teensy 4.1   │   │
 │     ▲               (A)   │  ~54mm    │       │  (61×18mm)    │◄── Micro-USB (右端)
 │   ◀   ▶         (B)       │           │       └───────────────┘   │
 │     ▼                     │           │ [MAX98357A] [TP4056][TPS] │
 │       [SEL]   [START]     │           │ [SPK PH]  [LiPo エリア]    │
 │ ○                       ○ │           │ ○     [USB-C (下端)]    ○ │
 └───────────────────────────┘           └───────────────────────────┘
```

- **表面（Top）**: 2.4" IPS パネル（両面テープ固定）＋タクトスイッチ ×8 のみで完全にフラット。3D プリントケースの前面シェルにそのまま密着設計可能。
- **裏面（Bottom）**: 全 SMT 部品（JLCPCB 片面 Economic PCBA）＋大物 THT（カートスロット、Teensy ソケット、JST-PH ×2、スライドスイッチ）。Teensy の Micro-USB は右端または下端に揃え、USB-C 充電ポートは下端中央に配置。
- **EMI / クロストーク対策（4 層設計）**:
  - `L2` 全面をベタ GND プレーンとし、33MHz SPI (`P11, P13`) と I2S (`P2, P3, P4`) のリターンパスを最短化（黒画面バグ再発防止）。
  - 5V 昇圧（`TPS61023` SW ノード＋1µH インダクタ）はオーディオ（`MAX98357A`）および SPI 配線から物理的に離して配置。

---

## 5. BOM（部品表：JLCPCB PCBA ＋ 手はんだ部品）

### 5.1 JLCPCB PCBA（裏面 SMT 実装）

| Ref | 部品名 / 値 | パッケージ | 数量 | LCSC 番号 | JLCPCB 区分 | 用途 |
|---|---|---|---:|---|---|---|
| U1, U2 | `SN74LVC16T245DGGR` | TSSOP-48 | 2 | `C148170` | Extended | カートリッジ 3.3V↔5V レベル変換 |
| U3 | `MAX98357AETE+T` | TQFN-16 | 1 | `C910544` | Extended | I2S クラス D スピーカーアンプ |
| U4 | `TP4056` | ESOP-8 | 1 | `C382139` | Extended/Pref | 1S LiPo 充電 IC (600mA) |
| U5 | `TPS61023DRLR` | SOT-563 | 1 | `C919459` | Extended | 5V 同期整流昇圧 DCDC (3.7A) |
| J_USB | `TYPE-C-31-M-12` | USB-C 16P | 1 | `C165948` | Extended | 充電専用 USB-C レセプタクル |
| J_LCD | `AFC07-S50ECC-00` | FPC-50P 0.5mm | 1 | `C11098` | Extended | 2.4" LCD 50pin ZIF コネクタ |
| L1 | `SNR5030-1R0MT` (1µH, Isat 7A) | SMD 5×5mm | 1 | `C5127408` | Extended | TPS61023 昇圧インダクタ |
| Q_PP | `AO3401A` (P-MOSFET) | SOT-23 | 1 | `C15127` | **Basic** | パワーパス（ロードシェア） |
| Q_BL | `AO3400A` (N-MOSFET) | SOT-23 | 1 | `C20917` | **Basic** | LCD バックライト PWM 駆動 |
| D_BUS | `SS34` (40V 3A) | SMA | 1 | `C142458` | Extended/Basic | パワーパス USB 側ショットキー |
| D1–D8 | `1N5819WS` (40V 1A) | SOD-323 | 8 | `C191023` | **Basic** | ボタンマトリクス ゴースト防止 |
| R_47K | `47kΩ` 1% | 0603 | 52 | `C25819` | **Basic** | カートデータ/アドレス/未使用プル抵抗 |
| R_10K | `10kΩ` 1% | 0603 | 10 | `C25804` | **Basic** | カート制御線×8、TPS61023 FB 下側、LCD RST |
| R_100K | `100kΩ` 1% | 0603 | 4 | `C25803` | **Basic** | VBAT 分圧×2、Q_PP/Q_BL ゲートプルダウン |
| R_5K1 | `5.1kΩ` 1% | 0603 | 2 | `C23186` | **Basic** | USB-C CC1/CC2 プルダウン |
| R_1K | `1kΩ` 1% | 0603 | 2 | `C21190` | **Basic** | 充電/満充電 LED 電流制限 |
| R_75K | `75kΩ` 1% | 0603 | 1 | *Basic 選定* | **Basic** | TPS61023 FB 上側（5.06V 設定） |
| R_2K | `2.0kΩ` 1% | 0603 | 1 | *Basic 選定* | **Basic** | TP4056 PROG（600mA 充電設定） |
| R_1M | `1MΩ` 1% | 0603 | 1 | *Basic 選定* | **Basic** | MAX98357A SD_MODE `(L+R)/2` 設定 |
| R_120 | `120Ω` 1% | 0603 | 4 | *Basic 選定* | **Basic** | LCD バックライト LEDK1–4 電流制限 |
| R_100 | `100Ω` 1% | 0603 | 1 | *Basic 選定* | **Basic** | Q_BL ゲート保護抵抗 |
| C_100N | `100nF` 50V X7R | 0603 | 12 | `C14663` | **Basic** | 各 IC/LCD/ADC/カート パスコン |
| C_10U | `10µF` 10V X5R | 0603 | 6 | `C19702` | **Basic** | USB/TP4056/TPS61023 入力/MAX98357A |
| C_22U | `22µF` 25V X5R | 0805 | 4 | `C45783` | Extended/Pref | TPS61023 出力 & V_SYS バルク |
| LED_CHG, FULL | 赤 / 緑 チップ LED | 0603 | 2 | *Basic 選定* | **Basic** | 充電中・満充電表示 |

> ※「*Basic 選定*」の汎用 0603 抵抗・LED と `C45783`/`C142458` の最新在庫/Basic 区分は、JLCPCB 発注直前に JLCPCB Parts Library で最新コードを確認します。

### 5.2 手はんだ部品（別途購入・ユーザー実装）

| Ref | 部品名 | 数量 | 入手目安・備考 |
|---|---|---:|---|
| U_MCU | **Teensy 4.1** | 1 | 所有済み（`VUSB–VIN` パッドをカットして使用） |
| J_MCU | 2.54mm ピンソケット 24pin ×2 | 2 | 標準またはロープロファイル品 |
| LCD1 | **BuyDisplay `ER-TFT024IPS-3`** | 1 | 2.4" IPS ST7789V 50pin FPC（タッチなし版） |
| J_CART | **GBA SP（AGS-001/101）交換用 32pin SMD カートリッジスロット** | 1 | AliExpress / Hand Held Legend / eBay 等（GB/GBC/GBA 全対応、`Gekkio:GameBoy_Cartridge_AGS_1x32-1MP_P1.50mm_Socket_Horizontal` 準拠） |
| SW1–SW8 | Alps `SKQGAEE010` / 汎用 5.2×5.2mm 4ピン SMD タクト (`TS-1187`) | 8 | 表面（Top）に手はんだ（KiCad 公式 `SW_SPST_SKQG_WithoutStem` 準拠） |
| J_BAT | **JST-PH 2.0mm 2pin コネクタ**（ストレート） | 1 | バッテリー用（シルクに `+ / -` 極性明記、市販 LiPo の極性事前確認必須） |
| J_SPK | **JST-PH 2.0mm 2pin コネクタ**（ストレート） | 1 | スピーカー用（8Ω 1W 小型スピーカー） |
| BAT1 | **1S LiPo バッテリー（3.7V, 1000〜2000mAh）** | 1 | 保護回路内蔵・JST-PH 2pin 付き（購入時に極性確認） |
| C6 | `100µF` 10V〜16V ラジアル電解コンデンサ (Φ6.3mm, P2.5mm) | 1 | カート VCC バルク（LCD・カート外側の右上 `X=75.5, Y=13.0` に配置） |

> ※電源スライドスイッチ `SW_PWR`（`PCM12SMTR`, `C221841`）およびロードスイッチ `Q_SW`（`AO3401A`, `C15127`）は JLCPCB PCBA（`bom_jlcpcb.csv`）に含まれています。

---

## 6. 発注前チェックリスト

- [x] `ER-TFT024IPS-3` 公式 PDF (Rev1.0 p.6) で外形（59.46×42.72mm）・左短辺 FPC 長 27.00mm・180°折り返し後 Top Contact（`C11098`）・Pin 1/50 向きを検証・反映済み
- [x] 32pin カートリッジスロットを Gekkio 公式実測フットプリント（`GameBoy_Cartridge_AGS_1x32-1MP_P1.50mm_Socket_Horizontal`, GBA SP 用 SMD, GB/GBC/GBA 全対応）へ置換・Pin 1↔32 向き検証済み
- [x] KiCad 8 ERC エラー 0 / 警告 0、DRC エラー 0 / 未配線 0 / 回路図整合エラー 0（4 層 235/235 全配線完了）
- [x] 上下面レンダリング画像・STEP モデルで Teensy ソケット・LCD・カートスロット・ボタン・ネジ穴の物理干渉なしを確認済み
- [ ] JLCPCB 発注画面の 3D PCBA プレビューで全 IC（特に `SN74LVC16T245DGGR`・`MAX98357A`・`TPS61023`・`TP4056`・`AO3401A/AO3400A`・`J_LCD`・`SW_PWR`・`J_USB`）の 1 番ピン向き・回転角を最終目視確認
