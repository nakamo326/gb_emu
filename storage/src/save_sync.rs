//! ゲーム中に、外部 RAM の変わったところだけをカードへ書き戻す。
//!
//! 外部 RAM と、最後に書いた内容の写しを、フレームごとに少しずつ見比べる。書き込みの経路には何も足さない
//! ので、エミュレーションの速さは変わらない。1 フレームに始める書き込みは 1 ブロックだけで、カードの
//! 完了は次のフレーム以降に確かめるため、カードが遅くても映像と音は途切れない。

use crate::block::{BLOCK_SIZE, Block};
use crate::card::{MAX_SAVE_BLOCKS, RTC_FOOTER_LEN, SaveMap, SavedClock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteStatus {
    Busy,
    Done,
    Failed,
}

/// 完了を待たずに 1 ブロックを書けるデバイス。
pub trait BackgroundWriter {
    /// 書き込みを始める。始められなくても、結果は [`BackgroundWriter::poll_write`] で返す。
    fn start_write(&mut self, lba: u32, block: &Block);
    fn poll_write(&mut self) -> WriteStatus;
}

/// 全体を 1 回見比べるのにかけるフレーム数。
const PASS_FRAMES: usize = 16;
/// 変わり続けるブロックを、落ち着くのを待たずに書くまでの回数。約 4 秒
const MAX_WAIT: u8 = 16;
/// 続けてこの回数失敗したら、カードが抜かれたとみなして諦める。
const MAX_FAILURES: u8 = 5;

pub struct SaveSync<'a> {
    map: SaveMap,
    /// 最後にカードへ書いた内容
    written: &'a mut [u8],
    /// 変わったのに気づいてから見た回数と、前回見たときの内容のハッシュ
    waiting: [u8; MAX_SAVE_BLOCKS],
    hashes: [u32; MAX_SAVE_BLOCKS],
    /// 書き込みに失敗し、写しと同じでも書き直す必要があるブロック
    retry: [bool; MAX_SAVE_BLOCKS],
    frame: usize,
    next: usize,
    in_flight: Option<usize>,
    clock_dirty: bool,
    failures: u8,
}

impl<'a> SaveSync<'a> {
    /// `ram` はカードから読んだ直後の内容。`written` は同じ長さの作業領域。
    pub fn new(map: SaveMap, ram: &[u8], written: &'a mut [u8]) -> Self {
        written.copy_from_slice(ram);
        Self {
            map,
            written,
            waiting: [0; MAX_SAVE_BLOCKS],
            hashes: [0; MAX_SAVE_BLOCKS],
            retry: [false; MAX_SAVE_BLOCKS],
            frame: 0,
            next: 0,
            in_flight: None,
            clock_dirty: false,
            failures: 0,
        }
    }

    /// 書き込みに失敗し続けて、保存をやめたか。
    pub fn has_failed(&self) -> bool {
        self.failures >= MAX_FAILURES
    }

    /// 時計をゲームが書き換えた。次の書き込みで一緒に残す。
    pub fn mark_clock(&mut self) {
        self.clock_dirty = true;
    }

    /// 1 フレームに 1 回呼ぶ。`clock` は、時計のあるカートの今の状態。
    pub fn poll(&mut self, ram: &[u8], clock: Option<SavedClock>, card: &mut impl BackgroundWriter) {
        if self.has_failed() {
            return;
        }
        if let Some(block) = self.in_flight {
            match card.poll_write() {
                WriteStatus::Busy => return,
                WriteStatus::Done => self.failures = 0,
                WriteStatus::Failed => {
                    self.failures += 1;
                    self.retry[block] = true;
                }
            }
            self.in_flight = None;
            if self.has_failed() {
                return;
            }
        }

        let ram_blocks = self.written.len().div_ceil(BLOCK_SIZE);
        let end = (self.frame + 1) * ram_blocks / PASS_FRAMES;
        while self.next < end {
            let i = self.next;
            self.next += 1;
            if self.should_write(i, ram) {
                self.start(i, ram, card);
                return;
            }
        }
        self.frame += 1;
        if self.frame < PASS_FRAMES {
            return;
        }
        (self.frame, self.next) = (0, 0);
        // 時計は毎秒変わるので、セーブを書いたときか、ゲームが時刻を合わせたときだけ残す
        if let Some(clock) = clock
            && self.map.lbas().len() > ram_blocks
            && (self.clock_dirty || self.retry[ram_blocks])
        {
            self.clock_dirty = false;
            self.retry[ram_blocks] = false;
            let mut block = [0; BLOCK_SIZE];
            block[..RTC_FOOTER_LEN].copy_from_slice(&clock.encode());
            card.start_write(self.map.lbas()[ram_blocks], &block);
            self.in_flight = Some(ram_blocks);
        }
    }

    /// 前回見たときから変わっていなければ書く。作業領域に使われて変わり続けるときは、間隔を空けて書く。
    fn should_write(&mut self, i: usize, ram: &[u8]) -> bool {
        let range = i * BLOCK_SIZE..((i + 1) * BLOCK_SIZE).min(ram.len());
        let now = &ram[range.clone()];
        if now == &self.written[range] {
            self.waiting[i] = 0;
            return self.retry[i];
        }
        let hash = now.iter().fold(0x811C_9DC5u32, |h, &b| (h ^ b as u32).wrapping_mul(0x0100_0193));
        let settled = self.waiting[i] > 0 && self.hashes[i] == hash;
        self.hashes[i] = hash;
        self.waiting[i] += 1;
        settled || self.waiting[i] >= MAX_WAIT
    }

    fn start(&mut self, i: usize, ram: &[u8], card: &mut impl BackgroundWriter) {
        let range = i * BLOCK_SIZE..((i + 1) * BLOCK_SIZE).min(ram.len());
        let mut block = [0; BLOCK_SIZE];
        block[..range.len()].copy_from_slice(&ram[range.clone()]);
        self.written[range.clone()].copy_from_slice(&ram[range]);
        self.waiting[i] = 0;
        self.retry[i] = false;
        self.clock_dirty = true;
        card.start_write(self.map.lbas()[i], &block);
        self.in_flight = Some(i);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gb_core::cartridge::RtcState;
    use std::collections::HashMap;

    /// 書き込みの完了までに `latency` 回の確認がいるカード。
    #[derive(Default)]
    struct SlowCard {
        blocks: HashMap<u32, Block>,
        writes: usize,
        latency: usize,
        left: usize,
        fail: usize,
        pending: Option<(u32, Block)>,
    }

    impl BackgroundWriter for SlowCard {
        fn start_write(&mut self, lba: u32, block: &Block) {
            assert!(self.pending.is_none(), "前の書き込みが終わる前に始めた");
            self.pending = Some((lba, *block));
            self.left = self.latency;
        }
        fn poll_write(&mut self) -> WriteStatus {
            if self.left > 0 {
                self.left -= 1;
                return WriteStatus::Busy;
            }
            let (lba, block) = self.pending.take().unwrap();
            if self.fail > 0 {
                self.fail -= 1;
                return WriteStatus::Failed;
            }
            self.writes += 1;
            self.blocks.insert(lba, block);
            WriteStatus::Done
        }
    }

    fn lbas(n: u32) -> SaveMap {
        SaveMap::from_lbas(&(0..n).map(|i| 1000 + i * 3).collect::<Vec<_>>())
    }

    #[test]
    fn writes_only_changed_blocks_for_every_size() {
        for size in [0x200, 0x800, 0x2000, 0x8000, 0x2_0000] {
            for latency in [0, 7] {
                let mut ram = vec![0; size];
                let mut written = vec![0; size];
                let mut sync = SaveSync::new(lbas((size / BLOCK_SIZE) as u32), &ram, &mut written);
                let mut card = SlowCard { latency, ..Default::default() };
                for _ in 0..100 {
                    sync.poll(&ram, None, &mut card);
                }
                assert_eq!(card.writes, 0);
                ram[0] = 1;
                ram[size - 1] = 2;
                for _ in 0..100 {
                    sync.poll(&ram, None, &mut card);
                }
                let last = (size / BLOCK_SIZE - 1) as u32;
                assert_eq!(card.writes, if last == 0 { 1 } else { 2 }, "size={size:#x}");
                assert_eq!(card.blocks[&1000][0], 1);
                assert_eq!(card.blocks[&(1000 + last * 3)][511], 2);
            }
        }
    }

    #[test]
    fn whole_32k_save_finishes_within_two_seconds() {
        let mut ram = vec![0; 0x8000];
        let mut written = vec![0; ram.len()];
        let mut sync = SaveSync::new(lbas(64), &ram, &mut written);
        let mut card = SlowCard::default();
        ram.fill(3);
        for _ in 0..120 {
            sync.poll(&ram, None, &mut card);
        }
        assert_eq!(card.writes, 64);
    }

    #[test]
    fn constantly_changing_block_is_rate_limited() {
        let mut ram = vec![0u8; 0x2000];
        let mut written = vec![0; ram.len()];
        let mut sync = SaveSync::new(lbas(16), &ram, &mut written);
        let mut card = SlowCard::default();
        for i in 0..3600u32 {
            ram[..4].copy_from_slice(&i.to_le_bytes());
            sync.poll(&ram, None, &mut card);
        }
        assert!((10..=16).contains(&card.writes), "1 分で {} 回", card.writes);
    }

    #[test]
    fn clock_is_written_with_the_save_or_when_the_game_sets_it() {
        let ram = vec![0; 0x2000];
        let mut changed = ram.clone();
        changed[5] = 9;
        let clock = SavedClock { state: RtcState { regs: [1, 2, 3, 4, 0], latched: [0; 5] }, unix_time: 77 };
        for (ram_now, mark, expected) in [(&ram, false, 0), (&ram, true, 1), (&changed, false, 2)] {
            let mut written = vec![0; ram.len()];
            let mut sync = SaveSync::new(lbas(17), &ram, &mut written);
            let mut card = SlowCard::default();
            if mark {
                sync.mark_clock();
            }
            for _ in 0..200 {
                sync.poll(ram_now, Some(clock), &mut card);
            }
            assert_eq!(card.writes, expected);
            if expected > 0 {
                assert_eq!(card.blocks[&1048][..RTC_FOOTER_LEN], clock.encode());
            }
        }
    }

    #[test]
    fn retries_and_then_gives_up() {
        for (fail, failed) in [(4, false), (5, true)] {
            let mut ram = vec![0; 0x2000];
            let mut written = vec![0; ram.len()];
            let mut sync = SaveSync::new(lbas(16), &ram, &mut written);
            let mut card = SlowCard { fail, ..Default::default() };
            ram[0x1000] = 1;
            for _ in 0..400 {
                sync.poll(&ram, None, &mut card);
            }
            assert_eq!(sync.has_failed(), failed);
            assert_eq!(card.blocks.contains_key(&1024), !failed);
        }
    }
}
