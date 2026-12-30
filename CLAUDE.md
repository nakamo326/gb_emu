# CLAUDE.md

- **日本語で回答する。**
- コミットは、挙動を変えないリファクタを先、挙動の変更を後に分ける。
- エミュレータの仕様(挙動)を変える前に、ドキュメントを参照して実機のゲームボーイの挙動を調べる。記憶や推測だけで変えない。
  - 参照先: [Pan Docs](https://gbdev.io/pandocs/)、[Game Boy: Complete Technical Reference](https://gekkio.fi/files/gb-docs/gbctr.pdf)
- ゲームの動作に影響しない実機再現は取り入れない。取り入れるのは、次のどちらかを示せるときだけにする。
  - 実際のゲームで不具合が確認できた。
  - ゲームが普通に使う処理で、画面・音・進行・セーブが変わる経路を具体的に説明できる。
- 検証 ROM(gambatte など)の合格数は回帰の検出に使い、増えることだけを変更の理由にしない。見送った動作は、原因が分かっていれば `core/src/known_limitations_tests.rs` の表に書く。
