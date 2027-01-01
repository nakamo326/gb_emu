# Teensy 4.1 GPIO・周辺機能ピン割り当て

更新日: 2026-12-31

Teensy 側の **P0〜P41** を、現在の [`teensy/src/main.rs`](../teensy/src/main.rs)、[`teensy/src/cartridge.rs`](../teensy/src/cartridge.rs)、[`teensy/src/input.rs`](../teensy/src/input.rs)、[`teensy/src/audio.rs`](../teensy/src/audio.rs) に合わせて示す（PCB 1 基板化に向けた最適化版）。表の `GPIOx[y]` は GPIO ポートとビット番号。LPSPI4 / SAI2 / FLEXPWM1 / ADC2 の行は GPIO モードではなく周辺機能に切り替える。

- **通常ビルド**: ROM を本体の microSD カードから読む。カートリッジ用ピンはファームウェアから設定しない。
- **`real-cart` ビルド**: `make FEATURES=real-cart build`。実 GB カートリッジ用のアドレス、データ、制御線を追加する。
- 旧ピンアサイン（`aa3febe`）からの差分とブレッドボード差し替え手順は[ピンアサイン変更ガイド](teensy_pin_migration_guide.md)を参照。
表の「同左」は通常ビルドと同じ用途、`—` はそのビルドで用途を割り当てていないことを示す。`real-cart` ビルドでは P0〜P41 の全 42 ピンを無駄なく割り当てている。

| Teensy ピン | 物理位置 | 通常ビルド | `real-cart` ビルド | GPIO / 周辺機能 |
|---:|:---:|---|---|---|
| P0 | L2 | — | カート A0（出力） | GPIO1[3] |
| P1 | L3 | — | カート A1（出力） | GPIO1[2] |
| P2 | L4 | 音声 TX_DATA（出力） | 同左 | SAI2 (`GPIO_EMC_04`) |
| P3 | L5 | 音声 TX_SYNC / LRCLK（出力） | 同左 | SAI2 (`GPIO_EMC_05`) |
| P4 | L6 | 音声 TX_BCLK（出力） | 同左 | SAI2 (`GPIO_EMC_06`) |
| P5 | L7 | — | カート A2（出力） | GPIO4[8] |
| P6 | L8 | — | カート A3（出力） | GPIO2[10] |
| P7 | L9 | — | カート A4（出力） | GPIO2[17] |
| P8 | L10 | 画面 BL_PWM（出力） | 同左 | FLEXPWM1_PWMA3 (`GPIO_B1_00`) |
| P9 | L11 | 画面 DC（出力） | 同左 | GPIO2[11] |
| P10 | L12 | — | カート A5（出力） | GPIO2[0]（LPSPI4 から解放） |
| P11 | L13 | 画面 MOSI / SDO（出力） | 同左 | LPSPI4 |
| P12 | L14 | — | カート A6（出力） | GPIO2[1]（LPSPI4 から解放） |
| P13 | R14 | 画面 SCK（出力） | 同左 | LPSPI4 |
| P14 | R13 | — | カート D0（双方向） | GPIO1[18] |
| P15 | R12 | — | カート D1（双方向） | GPIO1[19] |
| P16 | R11 | — | カート D5（双方向） | GPIO1[23] |
| P17 | R10 | — | カート D4（双方向） | GPIO1[22] |
| P18 | R9 | — | カート A12（出力） | GPIO1[17] |
| P19 | R8 | — | カート A11（出力） | GPIO1[16] |
| P20 | R7 | — | カート A10（出力） | GPIO1[26] |
| P21 | R6 | — | カート A9（出力） | GPIO1[27] |
| P22 | R5 | — | カート D6（双方向） | GPIO1[24] |
| P23 | R4 | — | カート D7（双方向） | GPIO1[25] |
| P24 | L16 | GBA 版のボタン L（入力） | カート A7（出力） | GPIO1[12] |
| P25 | L17 | GBA 版のボタン R（入力） | カート A8（出力） | GPIO1[13] |
| P26 | L18 | バッテリー VBAT_ADC（入力） | 同左 | ADC2_IN3 (`GPIO_AD_B1_14`) |
| P27 | L19 | ボタン SEL_DIR（出力） | 同左 | GPIO1[31] |
| P28 | L20 | ボタン SEL_ACT（出力） | 同左 | GPIO3[18] |
| P29 | L21 | ボタン IN0（入力） | 同左 | GPIO4[31] |
| P30 | L22 | ボタン IN1（入力） | 同左 | GPIO3[23] |
| P31 | L23 | ボタン IN2（入力） | 同左 | GPIO3[22] |
| P32 | L24 | ボタン IN3（入力） | 同左 | GPIO2[12] |
| P33 | R24 | 音声 MCLK（外部未接続） | カート A15（出力） | 通常: SAI2 / `real-cart`: GPIO4[7] |
| P34 | R23 | — | カート /RD（出力） | GPIO2[29] |
| P35 | R22 | — | カート /WR（出力） | GPIO2[28] |
| P36 | R21 | — | カート /CS（出力） | GPIO2[18] |
| P37 | R20 | — | カート /RESET（出力） | GPIO2[19] |
| P38 | R19 | — | カート A14（出力） | GPIO1[28] |
| P39 | R18 | — | カート A13（出力） | GPIO1[29] |
| P40 | R17 | — | カート D2（双方向） | GPIO1[20] |
| P41 | R16 | — | カート D3（双方向） | GPIO1[21] |

## 配線と切り替えの注意

- 画面ドライバは現在 **ST7789**。`Lpspi::without_pins` で MOSI (P11)・SCK (P13) のみを LPSPI4 に割り当て、外部未接続だった P10 (PCS0)・P12 (MISO) をカートリッジ用 GPIO (A5/A6) に解放している。画面の CS は GND 固定、RST は 3.3V 固定、DC は P9。バックライトは P8 (`FLEXPWM1_PWMA3`, 初期 100% デューティ) から N-MOSFET 経由で調光する（ブレッドボード検証時は 3.3V 直結のまま P8 未接続でも動作する）。
- 音声は **SAI2** を使用し、Left 上端の **P2 (DATA)・P3 (LRCLK)・P4 (BCLK)** の 3 本連続ピンから配線する（LCD 群から物理隔離）。P33 は音声初期化 API に渡す MCLK だが `IOMUXC_GPR1::SAI2_MCLK_DIR=0` のため外部出力されず、`real-cart` では初期化直後に GPIO 出力へ戻してカート A15 に使う。
- バッテリー残量監視は **P26 (`ADC2_IN3`)** に抵抗分圧（例: 100kΩ + 100kΩ で 4.2V→2.1V）を接続する。
- ボタンは Left 下端の **P27〜P32 の 6 本連続**に集約した。P29〜P32 は内部 22kΩ プルアップ + ヒステリシス付き入力。P27 を LOW にすると方向キー、P28 を LOW にすると A/B/Select/Start を読む。交点は[ボタン配線ガイド](teensy_button_wiring.md)を参照。
- `real-cart` ではカート線を **SN74LVC16T245 ×2** 経由で接続する。制御 4 線は Right 下端 **P34〜P37** に連続配置し、**P34 の /RD は U2 のデータバンクの 1DIR にも直結**する。アドレス線 A0〜A8 は Left 上→下、A9〜A15 は Right 上→下の単調配置とし、ファームウェア側はコンパイル時 LUT で高速駆動する。IC とカート端子までの対応は[実カートリッジ配線ガイド](real_cart_wiring.md)を参照。
- GBA 版だけが使う L は **P24**、R は **P25** と GND の間に直接つなぐ（ダイオード不要、内部プルアップ）。`real-cart` のカート A7/A8 と重なるので、`real-cart` 用の配線のままでは使えない。
- P42〜P47 は内蔵 microSD スロット専用で、通常ビルドと GBA 版が uSDHC1 として使う。`real-cart` では使わない。GBA 版は裏面の PSRAM (FlexSPI2) も使う。USB シリアルは USB_OTG1 を使用し、汎用ピンには割り当てない。
