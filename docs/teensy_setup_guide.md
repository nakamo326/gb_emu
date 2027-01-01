# Teensy 4.1 で動かす手順

## 必要なもの

- Teensy 4.1 と書き込み用の USB ケーブル
- ST7789 の 240×240 SPI ディスプレイ
- FAT16 か FAT32 の microSD カード（ROM を SD カードから読むとき）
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
make flash                            # SD カードの ROM を選んで動かす
make FEATURES=real-cart flash         # 実カートリッジから読む
make ROM=/path/to/game.gb flash       # ROM を埋め込む（SD カード版の実機確認が済んだら廃止する）
make gba-flash                        # GBA 版。SD カードの ROM を選んで動かす
make GBA_ROM=/path/to/game.gba gba-flash  # カードか PSRAM がないときに動かす ROM を替える
```

`Teensy Loader` の待ち受けになったら、本体のボタンを押す。

WSL2 では Windows 側の `teensy_loader_cli.exe` を使うと USB への書き込みが安定する。

```bash
make TEENSY_CLI=/mnt/c/path/to/teensy_loader_cli.exe flash
make log                              # USB シリアルの異常だけを表示
```

## SD カード

Teensy 4.1 本体のスロットに挿す。exFAT は読めないので、64GB 以上のカードは FAT32 でフォーマットし直す。

- `.gb` と `.gbc` を好きなフォルダーに置く。大きさは 7.25MB まで。1 つのフォルダーに出せる項目は 1024 個まで
- 上下で選び、左右でページを送る。A か Start で決定、B で上のフォルダーへ戻る。別の ROM に替えるときは電源を入れ直す
- ROM は本体の Flash へ写してから動かす。写すのは ROM を替えたときだけで、2 回目からはすぐ始まる
- セーブは ROM と同じフォルダーの、拡張子を `.sav` に替えたファイルに入る。ほかのエミュレータの `.sav` も使える。
  同じフォルダーの `game.gb` と `game.gbc` は、同じセーブを使う
- ゲーム内でセーブすると、数秒以内に SD カードへ書く。**セーブの直後に電源を切らない**。ゲーム中はカードを抜かない
- `SAVE FAILED` と出たら、それ以降のセーブは残らない
- MBC3 と HuC3 の時計を電源を切っている間も進めるには、VBAT に 3V のコイン電池をつなぐ。なければ止まる

### GBA 版

ROM を読み込む PSRAM が Teensy の裏面に要る。8MB のチップを 1 枚か 2 枚付け、その合計までの ROM が動く（32MB の ROM は動かない）。
カードの準備と操作は GB と同じで、次のところだけが違う。

- `.gba` を置く。大きさは PSRAM の容量まで。読み込みは起動のたびにする
- ルートに `.gba` が 1 つだけで、フォルダーもなければ、一覧を出さずに始める。ルートに何もなければ、埋め込んだ ROM を始める
- 一覧の最初の画面か、カードがないときの画面で B を押すと、埋め込んだ ROM（最大約 7MB）を始める
- 埋め込んだ ROM のセーブは、`1A2B3C4D.SAV` のように ROM の CRC32 を名前にしたファイルに入る
- ゲームが書き終えてから 1 秒ほど後に SD カードへ書く。書き込みの失敗は画面に出ず、`make log` にだけ出る
- 時計を使うゲームには Teensy の時計を渡す。`make gba-flash` をしたときの時刻に合う

動いたら[実機で確かめる項目](hardware_verification.md)を見る。

## 映らないとき

| 症状 | 見るところ |
|---|---|
| 真っ暗 | バックライト、RST が 3.3V か、`make log` でパニックが出ていないか |
| 真っ白 | コマンドが届いていない。SCK (P13)・MOSI (P11)・DC (P9) の接触 |
| `cartridge header checksum mismatch` | カートの接触、[実カートリッジの配線](real_cart_wiring.md)の確認手順 |
