# CLAUDE.md

- **日本語で回答する。**
- コミットは、挙動を変えないリファクタを先、挙動の変更を後に分ける。
- エミュレータの仕様(挙動)を変える前に、ドキュメントを参照して実機のゲームボーイの挙動を調べる。記憶や推測だけで変えない。
  - 参照先: [Pan Docs](https://gbdev.io/pandocs/)、[Game Boy: Complete Technical Reference](https://gekkio.fi/files/gb-docs/gbctr.pdf)
- 実機の動作をどこまで再現するかは [docs/accuracy_policy.md](docs/accuracy_policy.md) に従う。`core/` の挙動を変える前に読む。
  - ゲームの動作に影響しない実機再現は取り入れない。検証 ROM(gambatte など)の合格数は回帰の検出に使い、増えることだけを変更の理由にしない。
