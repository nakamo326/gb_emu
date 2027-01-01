//! SD カードから ROM を選んで読み、セーブを書き戻すための、ハードウェアに依存しない部分。
//!
//! 流れは次のとおり。
//!
//! 1. [`card`] で FAT を読み、[`menu`] で ROM を選ばせる。
//! 2. GB では ([`gb`])、[`rom_store`] が ROM を内蔵 Flash へ写す。前回と同じ ROM なら写さない。
//! 3. [`card::Card::open_save`] がセーブを読み、書き戻し先のブロック番号を調べる。
//! 4. ゲーム中は FAT に触れず、[`save_sync`] が変わったブロックだけを上書きする。
//!
//! ゲーム中にファイルの大きさや FAT を変えないので、途中で電源が切れても、ほかのファイルは壊れない。
#![cfg_attr(not(test), no_std)]

pub mod block;
pub mod browser;
pub mod card;
pub mod gb;
pub mod menu;
pub mod rom_store;
pub mod save_sync;
#[cfg(test)]
mod test_util;
