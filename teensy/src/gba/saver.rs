//! セーブメモリの変わった分を、遊んでいる間に SD カードへ書く。

use gb_storage::card::SaveMap;
use gb_storage::changed_blocks::{ChangedBlockSync, ChangedBlocks};
use gba_core::save::Backup;

use crate::usdhc::SdCard;

struct Changes<'a>(&'a mut Backup);

impl ChangedBlocks for Changes<'_> {
    fn take_dirty(&mut self) -> bool {
        core::mem::take(&mut self.0.dirty)
    }
    fn take_changed(&mut self) -> Option<usize> {
        self.0.take_changed()
    }
    fn mark_changed(&mut self, block: usize) {
        self.0.mark_changed(block);
    }
    fn data(&self) -> &[u8] {
        self.0.data()
    }
}

pub struct Saver {
    sd: SdCard,
    sync: ChangedBlockSync,
    reported: bool,
}

impl Saver {
    pub fn new(sd: SdCard, map: SaveMap) -> Self {
        Self { sd, sync: ChangedBlockSync::new(map), reported: false }
    }

    /// 1 フレームに 1 回呼ぶ。
    pub fn run(&mut self, backup: &mut Backup) {
        self.sync.poll(&mut Changes(backup), &mut self.sd);
        if self.sync.has_failed() && !self.reported {
            self.reported = true;
            log::warn!("save: write failed");
        }
    }
}
