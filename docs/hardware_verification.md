# 実機でしか確かめられないこと

`tools/check.sh` では分からない項目をまとめる。確認できたもの、不要になったものは消す。

## 書き込み後に確かめること

### SD カード版（`make flash`）

実機ではまだ一度も動かしていない。SD カードの読み書きは QEMU の同系統のコントローラーで確かめたが、クロックとピンの設定、
内蔵 Flash への書き込みは確かめていない。すべて済んだら、ROM の埋め込み（`embed-rom`）を消す。

- [ ] カードなしで `NO SD CARD` が出て、挿して A を押すと一覧が出る
- [ ] ROM を選ぶと `LOADING` が 100% まで進み、始まる。電源を入れ直すと、同じ ROM は写し直さずに始まる
- [ ] 別の ROM に替えても正しく始まる。1MB 以上の ROM でも途中で乱れない
- [ ] ゲーム内でセーブし、10 秒待って電源を入れ直すと、続きから始まる
- [ ] `.sav` を PC で開ける。PC で作った `.sav` から始められる
- [ ] セーブ中に音飛びや画面の乱れがない
- [ ] VBAT に電池があれば、電源を切っている間も MBC3 の時計が進む
- [ ] 選択画面を出したままにしても画面が消えない（[経緯](blackscreen_investigation.md)）
- [ ] ROM を写した後も、`teensy_loader_cli` で書き込み直せる

| 症状 | 試すこと |
|---|---|
| カードが見つからない、読み込みに失敗する | `teensy/src/usdhc.rs` の 25MHz を 12.5MHz へ下げる |

### 実カートリッジ版（`make FEATURES=real-cart flash`）

次の番地を先に出しておく読み出し（`72dbc84`）は、実機での確認がまだ済んでいない。

- [ ] USB シリアルに `header_checksum=ok` と、正しい `cgb_flag` / `cart_type` / `rom_size` が出る
- [ ] ROM のみ・MBC1・MBC3・MBC5（CGB 倍速のタイトルを含む）が、画面の乱れや停止なく動く
- [ ] セーブして電源を入れ直しても、セーブデータが壊れていない

| 症状 | 試すこと（`teensy/src/cartridge.rs`） |
|---|---|
| 読み出しが化ける | `ROM_ACCESS_CYCLES` を 112 から 128〜140 へ増やす |
| バンク切替や SRAM への書き込みで化ける | `ROM_BUS_TURNAROUND_ITERS` を 30 から 45〜60 へ増やす |

### 共通

- [ ] 起動直後に止まらない（メモリ配置、スタック）
- [ ] 4 チャンネル同時の発音、無音からの復帰、効果音に音飛びやノイズがない
- [ ] BG・Window・スプライトの重なりと、HBlank DMA を使うタイトルの表示が乱れない
- [ ] `SUPERDONKEYKONG`（DMG）を続けて動かしても画面が消えない（[経緯](blackscreen_investigation.md)）
- [ ] GB 専用カセットの画面に色が付き、液晶で見て不自然な色がない

### Flash の容量とクロック（どの構成でも）

起動 ROM に伝える Flash の設定を、2MB・60MHz から 8MB・100MHz に直した（`teensy/teensy4-fcb/`）。実機では未確認。

- [ ] 書き込んだ後と、電源を入れ直した後に起動する
- [ ] 2MB を超える ROM を `make ROM=... flash` か `make GBA_ROM=... gba-flash` で埋め込んでも、最後まで正しく動く

起動しなくなっても、本体のボタンを押せば書き込みの待ち受けになるので、前のファームウェアに戻せる。

### GBA 版（`make gba-flash`）

音の出力を足してからは、実機で動かしていない。PSRAM と時計のドライバーは、実機で一度も動かしていない。
SD カードのドライバーは GB の SD カード版と同じ。

- [ ] 起動直後に止まらない。USB シリアルの `load avg` / `peak` が 100% を超え続けない
- [ ] PSG と Direct Sound の両方が鳴り、音飛びやノイズがなく、音程と速さが合っている
- [ ] 処理が重い場面で、音と速さを保ったまま描画だけが飛ぶ（`skips`）。画面が崩れない
- [ ] SD カードの ROM の一覧が出て、選んだ ROM が動く。SDHC と、2GB 以下の古いカードの両方
- [ ] カードがないときと PSRAM がないときに、B で埋め込み ROM を始められる
- [ ] PSRAM の ROM で、しばらく遊んでも止まらない。埋め込み ROM と比べた `load avg` の増え方
- [ ] セーブした後に電源を切っても、続きから始められる（SRAM・Flash・EEPROM）。カードへ書く間に音が途切れない
- [ ] L と R が効く
- [ ] 時計を使うタイトルで、時刻が合い、VBAT の電池で電源を切っても進む

## 効果の見込みはあるが、実機がないと進められない改善

| 項目 | 対象 | 実機が必要な理由 |
|---|---|---|
| PPU の出力を DMA のバッファへ直接書き、毎フレーム 46KB のコピーをなくす | `core/src/ppu.rs`、`teensy/src/display/mod.rs` | 32bit 転送での画素の並びと、バッファ切替時の乱れ |
| 自作基板に合わせて `ROM_SETUP_ITERS` / `ROM_ACCESS_ITERS` を詰める | `teensy/src/cartridge.rs` | ブレッドボードより配線が短くなる分を実測する |
| LPSPI4 の `FCR.TXWATER` の調整、オーバーレイ描画の非同期化 | `teensy/src/display/mod.rs` | 画面が消える現象が再発しないこと |
| 先に出す番地を分岐先に合わせる（今は常に次の番地） | `core/src/cpu/fast.rs`、`teensy/src/cartridge.rs` | /RD とアドレス線の遷移の順が変わる |
| `draw()` の `asm::delay(600)` と `SETTLE_DELAY` を短くする | `teensy/src/display/mod.rs`、`teensy/src/input.rs` | 配線の容量に依存する |
| 分岐先の番地を揃える | `teensy/.cargo/config.toml` | 命令数には表れず、実時間でしか測れない |
