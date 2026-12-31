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
make gba-flash                        # GBA の ROM を SD カードから読む場合
```

`Teensy Loader` の待ち受けになったら、本体のボタンを押す。

WSL2 では Windows 側の `teensy_loader_cli.exe` を使うと USB への書き込みが安定する。

```bash
make TEENSY_CLI=/mnt/c/path/to/teensy_loader_cli.exe flash
make log                              # USB シリアルの異常だけを表示
```

動いたら[実機で確かめる項目](hardware_verification.md)を見る。

## GBA の ROM とセーブを SD カードに置く

Teensy 4.1 の microSD スロットに、FAT32 か FAT16 のカードを入れる。64GB 以上のカードは出荷時に exFAT なので、FAT32 でフォーマットし直す（パーティション表は MBR）。

**ROM**: `.gba` ファイルをルートに置く。ROM を読み込む PSRAM が Teensy の裏面に要る（8MB のチップを 1 枚か 2 枚。8MB で 8MB まで、16MB で 16MB までの ROM が動く。32MB の ROM は動かない）。
1 つなら起動時にすぐ読み込み、複数あれば十字キーと A で選ぶ。PSRAM がなければ、書き込んだファームウェアに埋め込んだ ROM（最大約 7MB）を動かす。

**セーブ**: ゲームがセーブすると、1 秒ほど後にカードへ書く。セーブした直後に電源を切らない。

- ROM と同じ名前の `.sav` があれば、それを読み書きする（`game.gba` なら `game.sav`。mGBA などのセーブをそのまま使える）。
- なければ `1A2B3C4D.SAV` のように、ROM の CRC32 を名前にしたファイルを作る。
- カードがないときは、起動時に警告を出す。

**時計**: 時計を使うゲームには Teensy の時計を渡す。`make gba-flash` をしたときの時刻に合い、VBAT ピンに 3V の電池をつなげば電源を切っても進む。

## 映らないとき

| 症状 | 見るところ |
|---|---|
| 真っ暗 | バックライト、RST が 3.3V か、`make log` でパニックが出ていないか |
| 真っ白 | コマンドが届いていない。SCK (P13)・MOSI (P11)・DC (P9) の接触 |
| `cartridge header checksum mismatch` | カートの接触、[実カートリッジの配線](real_cart_wiring.md)の確認手順 |
