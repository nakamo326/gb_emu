//! セーブメモリの変わった分を、遊んでいる間に SD カードへ書く。

use gba_core::save::{Backup, SAVE_BLOCK};
use gba_storage::{Card, SaveFile};

use super::sd::SdCard;

/// 書き込みがこのフレーム数だけ途切れたら、セーブが終わったとみなす
const QUIET_FRAMES: u32 = 60;
/// 途切れなくても、このフレーム数が過ぎたら書く。SRAM を作業用に使い続けるゲームのため
const MAX_WAIT_FRAMES: u32 = 600;
/// 続けてこの回数失敗したら、カードが抜かれたとみなしてあきらめる
const MAX_ERRORS: u32 = 5;

pub struct Saver {
    card: Card<SdCard>,
    file: SaveFile,
    quiet: u32,
    waited: u32,
    errors: u32,
}

impl Saver {
    pub fn new(card: Card<SdCard>, file: SaveFile) -> Self {
        Self { card, file, quiet: 0, waited: 0, errors: 0 }
    }

    /// 1 フレームに 1 回呼ぶ。1 ブロックずつ書き、音が途切れないようにする。
    pub fn run(&mut self, backup: &mut Backup) {
        self.waited += 1;
        self.quiet = if core::mem::take(&mut backup.dirty) { 0 } else { self.quiet + 1 };
        if self.errors >= MAX_ERRORS || self.quiet < QUIET_FRAMES && self.waited < MAX_WAIT_FRAMES {
            return;
        }
        let Some(block) = backup.take_changed() else {
            self.waited = 0;
            return;
        };
        let start = block * SAVE_BLOCK;
        let Some(data) = backup.data().get(start..start + SAVE_BLOCK) else {
            return;
        };
        match self.card.write_save(&self.file, start, data) {
            Ok(()) => self.errors = 0,
            Err(e) => {
                self.errors += 1;
                log::error!("save: block {} failed: {:?}", block, e);
                backup.mark_changed(block);
            }
        }
    }
}
