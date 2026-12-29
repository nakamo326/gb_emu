# Teensy 4.1 で動かす手順

## 必要なもの

- Teensy 4.1 と書き込み用の USB ケーブル
- ST7789 の 240×240 SPI ディスプレイ
- [teensy_loader_cli](https://www.pjrc.com/teensy/loader_cli.html)（Ubuntu: `sudo apt install teensy-loader-cli`、macOS: `brew install teensy_loader_cli`）
- rustup。ターゲットなどは `teensy/rust-toolchain.toml` に従って自動で入る

配線は次を参照する。

- [全ピンの割り当て](teensy_gpio_pin_assignments.md)
- [ボタン](teensy_button_wiring.md)
- [実カートリッジ](real_cart_wiring.md)（`real-cart` のときだけ）

ディスプレイは VCC と RST を 3.3V、CS を GND に固定する。5V はつながない。バックライトを GPIO で直接駆動すると電流が足りないので、3.3V に直結するか、P8 からトランジスタを介して駆動する。

## 書き込み

```bash
cd teensy
make ROM=/path/to/game.gb flash       # ROM を埋め込む。省略時は roms/game.gb
make FEATURES=real-cart flash         # 実カートリッジから読む
make GBA_ROM=/path/to/game.gba gba-flash
```

`Teensy Loader` の待ち受けになったら、本体のボタンを押す。

WSL2 では Windows 側の `teensy_loader_cli.exe` を使うと USB への書き込みが安定する。

```bash
make TEENSY_CLI=/mnt/c/path/to/teensy_loader_cli.exe flash
make log                              # USB シリアルの異常だけを表示
```

動いたら[実機で確かめる項目](hardware_verification.md)を見る。

## 映らないとき

| 症状 | 見るところ |
|---|---|
| 真っ暗 | バックライト、RST が 3.3V か、`make log` でパニックが出ていないか |
| 真っ白 | コマンドが届いていない。SCK (P13)・MOSI (P11)・DC (P9) の接触 |
| `cartridge header checksum mismatch` | カートの接触、[実カートリッジの配線](real_cart_wiring.md)の確認手順 |
