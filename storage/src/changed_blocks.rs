//! 変わったブロックをエミュレータが知らせてくれるときの、セーブの書き戻し。
//!
//! [`save_sync`](crate::save_sync) と違って内容の写しを持たない。書き込みが落ち着いてから、1 フレームに
//! 1 ブロックだけ始め、完了は次のフレーム以降に確かめる。

use crate::block::{BLOCK_SIZE, Block};
use crate::card::SaveMap;
use crate::save_sync::{BackgroundWriter, WriteStatus};

/// 変わったブロックを覚えているセーブメモリ。
pub trait ChangedBlocks {
    /// 前回の呼び出しから書き込みがあったか
    fn take_dirty(&mut self) -> bool;
    /// まだカードに書いていないブロックを 1 つ取り出す
    fn take_changed(&mut self) -> Option<usize>;
    /// 書けなかったブロックを戻す
    fn mark_changed(&mut self, block: usize);
    fn data(&self) -> &[u8];
}

/// 書き込みがこのフレーム数だけ途切れたら、セーブが終わったとみなす
const QUIET_FRAMES: u32 = 60;
/// 途切れなくても、このフレーム数が過ぎたら書く。SRAM を作業用に使い続けるゲームのため
const MAX_WAIT_FRAMES: u32 = 600;
/// 続けてこの回数失敗したら、カードが抜かれたとみなして諦める
const MAX_FAILURES: u32 = 5;

pub struct ChangedBlockSync {
    map: SaveMap,
    quiet: u32,
    waited: u32,
    failures: u32,
    in_flight: Option<usize>,
}

impl ChangedBlockSync {
    pub fn new(map: SaveMap) -> Self {
        Self { map, quiet: 0, waited: 0, failures: 0, in_flight: None }
    }

    /// 書き込みに失敗し続けて、保存をやめたか。
    pub fn has_failed(&self) -> bool {
        self.failures >= MAX_FAILURES
    }

    /// 1 フレームに 1 回呼ぶ。
    pub fn poll(&mut self, save: &mut dyn ChangedBlocks, card: &mut dyn BackgroundWriter) {
        if self.has_failed() {
            return;
        }
        self.waited += 1;
        self.quiet = if save.take_dirty() { 0 } else { self.quiet + 1 };
        if let Some(block) = self.in_flight {
            match card.poll_write() {
                WriteStatus::Busy => return,
                WriteStatus::Done => self.failures = 0,
                WriteStatus::Failed => {
                    self.failures += 1;
                    save.mark_changed(block);
                }
            }
            self.in_flight = None;
        }
        if self.has_failed() || self.quiet < QUIET_FRAMES && self.waited < MAX_WAIT_FRAMES {
            return;
        }
        let Some(index) = save.take_changed() else {
            self.waited = 0;
            return;
        };
        let start = index * BLOCK_SIZE;
        // 大きさが後から小さく決まる EEPROM では、範囲の外が残ることがある
        let (Some(data), Some(&lba)) = (save.data().get(start..start + BLOCK_SIZE), self.map.lbas().get(index)) else {
            return;
        };
        let mut block: Block = [0; BLOCK_SIZE];
        block.copy_from_slice(data);
        card.start_write(lba, &block);
        self.in_flight = Some(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    struct Save {
        data: Vec<u8>,
        dirty: bool,
        changed: BTreeSet<usize>,
    }

    impl Save {
        fn new() -> Self {
            Self { data: vec![0; 8 * BLOCK_SIZE], dirty: false, changed: BTreeSet::new() }
        }
        fn write(&mut self, at: usize, value: u8) {
            self.data[at] = value;
            self.dirty = true;
            self.changed.insert(at / BLOCK_SIZE);
        }
    }

    impl ChangedBlocks for Save {
        fn take_dirty(&mut self) -> bool {
            std::mem::take(&mut self.dirty)
        }
        fn take_changed(&mut self) -> Option<usize> {
            self.changed.pop_first()
        }
        fn mark_changed(&mut self, block: usize) {
            self.changed.insert(block);
        }
        fn data(&self) -> &[u8] {
            &self.data
        }
    }

    #[derive(Default)]
    struct Card {
        writes: Vec<(u32, u8)>,
        latency: u32,
        left: u32,
        fail: u32,
        pending: Option<(u32, u8)>,
    }

    impl BackgroundWriter for Card {
        fn start_write(&mut self, lba: u32, block: &Block) {
            assert!(self.pending.is_none(), "前の書き込みが終わる前に始めた");
            self.pending = Some((lba, block[0]));
            self.left = self.latency;
        }
        fn poll_write(&mut self) -> WriteStatus {
            if self.left > 0 {
                self.left -= 1;
                return WriteStatus::Busy;
            }
            let write = self.pending.take().unwrap();
            if self.fail > 0 {
                self.fail -= 1;
                return WriteStatus::Failed;
            }
            self.writes.push(write);
            WriteStatus::Done
        }
    }

    fn sync() -> ChangedBlockSync {
        ChangedBlockSync::new(SaveMap::from_lbas(&[100, 101, 102, 103, 200, 201, 202, 203]))
    }

    #[test]
    fn writes_changed_blocks_after_the_game_finishes_saving() {
        let (mut save, mut sync, mut card) = (Save::new(), sync(), Card { latency: 3, ..Default::default() });
        for frame in 0..30 {
            save.write(frame % 2 * 4 * BLOCK_SIZE, frame as u8);
            sync.poll(&mut save, &mut card);
        }
        for _ in 0..QUIET_FRAMES - 1 {
            sync.poll(&mut save, &mut card);
        }
        assert!(card.pending.is_none());
        for _ in 0..20 {
            sync.poll(&mut save, &mut card);
        }
        assert_eq!(card.writes, [(100, 28), (200, 29)]);
    }

    #[test]
    fn a_block_written_every_frame_is_still_saved() {
        let (mut save, mut sync, mut card) = (Save::new(), sync(), Card::default());
        for frame in 0..3600 {
            save.write(0, frame as u8);
            sync.poll(&mut save, &mut card);
        }
        assert!(!card.writes.is_empty());
    }

    #[test]
    fn retries_and_then_gives_up() {
        for (fail, failed) in [(4, false), (5, true)] {
            let (mut save, mut sync, mut card) = (Save::new(), sync(), Card { fail, ..Default::default() });
            save.write(BLOCK_SIZE, 9);
            for _ in 0..200 {
                sync.poll(&mut save, &mut card);
            }
            assert_eq!(sync.has_failed(), failed);
            assert_eq!(card.writes.contains(&(101, 9)), !failed);
        }
    }
}
