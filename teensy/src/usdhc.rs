//! 本体の microSD スロット (uSDHC1、4bit、25MHz)。
//!
//! 手順と設定値は i.MX RT1060 リファレンスマニュアルの uSDHC の章と、Teensyduino の SdFat (`TeensySdio.cpp`)
//! に合わせた。DMA は使わない。1 ブロックの転送は約 50µs で、書いた後の長い待ち時間はカードの内部処理なので、
//! DMA にしても短くならない。

//
// Copyright (c) 2011-2025 Bill Greiman
// This file is part of the SdFat library for SD memory cards.
//
// MIT License
//
// Permission is hereby granted, free of charge, to any person obtaining a
// copy of this software and associated documentation files (the "Software"),
// to deal in the Software without restriction, including without limitation
// the rights to use, copy, modify, merge, publish, distribute, sublicense,
// and/or sell copies of the Software, and to permit persons to whom the
// Software is furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included
// in all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS
// OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
// FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
// DEALINGS IN THE SOFTWARE.

use bsp::hal::iomuxc::{self, Config, DriveStrength, PullKeeper, Speed};
use bsp::pins::t41::{P42, P43, P44, P45, P46, P47};
use bsp::ral;
use cortex_m::peripheral::DWT;
use gb_storage::block::{BLOCK_SIZE, Block, BlockDevice, DeviceError};
use gb_storage::menu::CardSlot;
use gb_storage::save_sync::{BackgroundWriter, WriteStatus};
use teensy4_bsp as bsp;

const TIMEOUT_CYCLES: u32 = bsp::board::ARM_FREQUENCY;
/// 書き込みの完了を、1 フレームに 1 回ずつ何回まで待つか。約 4 秒
const MAX_WRITE_POLLS: u32 = 240;

// PRES_STATE
const CMD_INHIBIT: u32 = 1 << 0;
const DATA_INHIBIT: u32 = 1 << 1;
const CLOCK_STABLE: u32 = 1 << 3;
const BUFFER_WRITE_ENABLE: u32 = 1 << 10;
const BUFFER_READ_ENABLE: u32 = 1 << 11;
/// カードが内部処理の間 LOW にする線
const DAT0_HIGH: u32 = 1 << 24;

// INT_STATUS
const COMMAND_COMPLETE: u32 = 1 << 0;
const TRANSFER_COMPLETE: u32 = 1 << 1;
const COMMAND_ERRORS: u32 = 0b1111 << 16;
/// 最後は、まとめて読んだ後に自動で送る CMD12 の失敗
const DATA_ERRORS: u32 = 0b111 << 20 | 1 << 24;

// SYS_CTRL
const DIVIDER_MASK: u32 = 0xF << 16 | 0xFF << 8 | 0xF << 4;
/// 予約ビット。リセット後の値と同じく、常に 1 を書く
const ALWAYS_ONE: u32 = 0xF;
const RESET_ALL: u32 = 1 << 24;
const RESET_COMMAND: u32 = 1 << 25;
const RESET_DATA: u32 = 1 << 26;
const SEND_INITIAL_CLOCKS: u32 = 1 << 27;

// CMD_XFR_TYP。応答の種類ごとの、長さと検査の有無
const NO_RESPONSE: u32 = 0;
const R1: u32 = 2 << 16 | 1 << 19 | 1 << 20;
const R1B: u32 = 3 << 16 | 1 << 19 | 1 << 20;
const R2: u32 = 1 << 16 | 1 << 19;
const R3: u32 = 2 << 16;
const DATA_PRESENT: u32 = 1 << 21;
const ABORT: u32 = 3 << 22;

// MIX_CTRL
const MIX_MODE_MASK: u32 = 0xFF;
const MIX_READ: u32 = 1 << 4;
/// 決めた数のブロックを転送し、終わったら CMD12 で止める
const MIX_MULTIPLE: u32 = 1 << 5 | 1 << 2 | 1 << 1;

/// FIFO を読み書きする単位
const FIFO_WORDS: usize = 16;

const CARD_READY: u32 = 1 << 8;
/// R1 のうち、書き込みの失敗を表すビット
const CARD_ERRORS: u32 = 0xFDF9_8008;

/// 周辺クロックは PLL2 PFD0 (396MHz) の 1/2。
const BASE_CLOCK: u32 = 528_000_000 / 24 * 18 / 2;

struct SdPins {
    _d1: P42,
    _d0: P43,
    _clk: P44,
    _cmd: P45,
    _d3: P46,
    _d2: P47,
}

#[derive(Clone, Copy, PartialEq)]
enum Pending {
    None,
    /// コントローラーが転送の完了を知らせるのを待っている
    Transfer,
    /// カードの内部処理を待っている
    Programming,
    Failed,
}

pub struct SdCard {
    regs: ral::usdhc::USDHC1,
    _pins: SdPins,
    /// カードの番地。コマンドの引数の上位 16bit に入れる形
    address: u32,
    /// ブロック番号で指定するカードか。2GB までのカードはバイト単位で指定する
    block_addressed: bool,
    ready: bool,
    /// 直前の転送が失敗したか
    interrupted: bool,
    pending: Pending,
    polls: u32,
}

/// `done` が真になるまで待つ。
fn wait(mut done: impl FnMut() -> bool) -> Result<(), DeviceError> {
    let start = DWT::cycle_count();
    while !done() {
        if DWT::cycle_count().wrapping_sub(start) > TIMEOUT_CYCLES {
            return Err(DeviceError);
        }
    }
    Ok(())
}

impl SdCard {
    /// DWT のサイクルカウンタを動かしてから呼ぶこと。カードにはまだ触れない。
    pub fn new(
        mut d1: P42,
        mut d0: P43,
        mut clk: P44,
        mut cmd: P45,
        mut d3: P46,
        mut d2: P47,
    ) -> Self {
        const CLOCK: Config = Config::zero()
            .set_drive_strength(DriveStrength::R0_7)
            .set_speed(Speed::Fast)
            .set_pull_keeper(Some(PullKeeper::Keeper));
        const DATA: Config = CLOCK.set_pull_keeper(Some(PullKeeper::Pullup47k));
        macro_rules! setup {
            ($pin:ident, $config:expr) => {
                iomuxc::usdhc::prepare(&mut $pin);
                iomuxc::configure(&mut $pin, $config);
            };
        }
        setup!(d0, DATA);
        setup!(d1, DATA);
        setup!(d2, DATA);
        setup!(d3, DATA);
        setup!(cmd, DATA);
        setup!(clk, CLOCK);

        // Safety: PLL2 PFD0 と uSDHC1 のクロックは、ほかでは使っていない。
        unsafe {
            let analog = ral::ccm_analog::CCM_ANALOG::instance();
            const PFD0_GATE: u32 = 1 << 7;
            analog.PFD_528_SET.write(PFD0_GATE);
            analog.PFD_528_CLR.write(0x3F);
            analog.PFD_528_SET.write(24);
            analog.PFD_528_CLR.write(PFD0_GATE);
            let ccm = ral::ccm::CCM::instance();
            ral::modify_reg!(ral::ccm, ccm, CSCMR1, USDHC1_CLK_SEL: 1);
            ral::modify_reg!(ral::ccm, ccm, CSCDR1, USDHC1_PODF: 1);
            ral::modify_reg!(ral::ccm, ccm, CCGR6, CG1: 0b11);
        }

        Self {
            // Safety: このドライバだけが使う。
            regs: unsafe { ral::usdhc::USDHC1::instance() },
            _pins: SdPins { _d1: d1, _d0: d0, _clk: clk, _cmd: cmd, _d3: d3, _d2: d2 },
            address: 0,
            block_addressed: false,
            ready: false,
            interrupted: false,
            pending: Pending::None,
            polls: 0,
        }
    }

    fn reset_controller(&mut self) -> Result<(), DeviceError> {
        self.address = 0;
        ral::modify_reg!(ral::usdhc, self.regs, SYS_CTRL, |v| v | RESET_ALL);
        wait(|| ral::read_reg!(ral::usdhc, self.regs, SYS_CTRL) & RESET_ALL == 0)?;
        ral::write_reg!(ral::usdhc, self.regs, MIX_CTRL, 1 << 31);
        ral::write_reg!(ral::usdhc, self.regs, INT_SIGNAL_EN, 0);
        ral::write_reg!(
            ral::usdhc,
            self.regs,
            INT_STATUS_EN,
            COMMAND_COMPLETE | TRANSFER_COMPLETE | COMMAND_ERRORS | DATA_ERRORS
        );
        let fifo = FIFO_WORDS as u32;
        ral::write_reg!(ral::usdhc, self.regs, WTMK_LVL, 8 << 24 | fifo << 16 | 8 << 8 | fifo);
        self.set_clock(400_000)?;
        ral::modify_reg!(ral::usdhc, self.regs, SYS_CTRL, |v| v | SEND_INITIAL_CLOCKS);
        wait(|| ral::read_reg!(ral::usdhc, self.regs, SYS_CTRL) & SEND_INITIAL_CLOCKS == 0)
    }

    /// `max_hz` を超えない、いちばん速いクロックにする。
    fn set_clock(&mut self, max_hz: u32) -> Result<(), DeviceError> {
        let (mut prescaler, mut divisor) = (1, 1);
        while BASE_CLOCK / (prescaler * 16) > max_hz && prescaler < 256 {
            prescaler *= 2;
        }
        while BASE_CLOCK / (prescaler * divisor) > max_hz && divisor < 16 {
            divisor += 1;
        }
        const LONGEST_TIMEOUT: u32 = 0xE << 16;
        ral::modify_reg!(ral::usdhc, self.regs, SYS_CTRL, |v| {
            v & !DIVIDER_MASK | ALWAYS_ONE | LONGEST_TIMEOUT | (prescaler / 2) << 8 | (divisor - 1) << 4
        });
        wait(|| ral::read_reg!(ral::usdhc, self.regs, PRES_STATE) & CLOCK_STABLE != 0)
    }

    /// コマンドを送り、応答の最初の 32bit を返す。
    fn command(&mut self, index: u32, arg: u32, kind: u32) -> Result<u32, DeviceError> {
        let regs = &self.regs;
        // 最初の CMD0、転送を止める CMD12、状態を聞く CMD13 のほかは、データ線が空くのも待つ
        let busy = if matches!(index, 0 | 12 | 13) { CMD_INHIBIT } else { CMD_INHIBIT | DATA_INHIBIT };
        let sent = wait(|| ral::read_reg!(ral::usdhc, regs, PRES_STATE) & busy == 0).and_then(|()| {
            ral::write_reg!(ral::usdhc, regs, INT_STATUS, u32::MAX);
            ral::write_reg!(ral::usdhc, regs, CMD_ARG, arg);
            ral::write_reg!(ral::usdhc, regs, CMD_XFR_TYP, index << 24 | kind);
            wait(|| self.status() & (COMMAND_COMPLETE | COMMAND_ERRORS) != 0)
        });
        let status = self.status();
        ral::write_reg!(ral::usdhc, regs, INT_STATUS, status & (COMMAND_COMPLETE | COMMAND_ERRORS));
        if sent.is_err() || status & COMMAND_ERRORS != 0 {
            self.reset_lines();
            return Err(DeviceError);
        }
        Ok(ral::read_reg!(ral::usdhc, regs, CMD_RSP0))
    }

    fn app_command(&mut self, index: u32, arg: u32, kind: u32) -> Result<u32, DeviceError> {
        self.command(55, self.address, R1)?;
        self.command(index, arg, kind)
    }

    /// `count` ブロックの転送を伴うコマンドを送る。
    fn data_command(&mut self, index: u32, lba: u32, count: usize, mode: u32) -> Result<(), DeviceError> {
        if self.interrupted {
            self.recover()?;
        }
        let arg = if self.block_addressed {
            lba
        } else {
            lba.checked_mul(BLOCK_SIZE as u32).ok_or(DeviceError)?
        };
        ral::write_reg!(ral::usdhc, self.regs, BLK_ATT, (count as u32) << 16 | BLOCK_SIZE as u32);
        ral::modify_reg!(ral::usdhc, self.regs, MIX_CTRL, |v| v & !MIX_MODE_MASK | mode);
        let response = self.command(index, arg, R1 | DATA_PRESENT).inspect_err(|_| self.interrupted = true)?;
        if response & CARD_ERRORS != 0 {
            self.abandon();
            return Err(DeviceError);
        }
        Ok(())
    }

    fn status(&self) -> u32 {
        ral::read_reg!(ral::usdhc, self.regs, INT_STATUS)
    }

    /// 失敗した後に、コントローラーが次のコマンドを受け付けられるようにする。
    fn reset_lines(&self) {
        for reset in [RESET_COMMAND, RESET_DATA] {
            ral::modify_reg!(ral::usdhc, self.regs, SYS_CTRL, |v| v | reset);
            let _ = wait(|| ral::read_reg!(ral::usdhc, self.regs, SYS_CTRL) & reset == 0);
        }
        ral::write_reg!(ral::usdhc, self.regs, INT_STATUS, u32::MAX);
    }

    fn abandon(&mut self) {
        self.reset_lines();
        self.interrupted = true;
    }

    /// 転送の途中で失敗したカードを、次の転送を始められる状態へ戻す。
    fn recover(&mut self) -> Result<(), DeviceError> {
        const TRANSFER_STATE: u32 = 4;
        let state = |r: u32| r >> 9 & 0xF;
        if state(self.command(13, self.address, R1)?) != TRANSFER_STATE {
            // 転送を止める。止めるものがなければカードは応答しないが、次の確認で分かる
            let _ = self.command(12, 0, R1B | ABORT);
            if state(self.command(13, self.address, R1)?) != TRANSFER_STATE {
                return Err(DeviceError);
            }
        }
        self.interrupted = false;
        Ok(())
    }

    fn wait_buffer(&self, enable: u32) -> Result<(), DeviceError> {
        wait(|| {
            ral::read_reg!(ral::usdhc, self.regs, PRES_STATE) & enable != 0
                || self.status() & DATA_ERRORS != 0
        })?;
        if self.status() & DATA_ERRORS != 0 { Err(DeviceError) } else { Ok(()) }
    }

    fn wait_ready(&mut self) -> Result<(), DeviceError> {
        let start = DWT::cycle_count();
        while self.command(13, self.address, R1)? & CARD_READY == 0 {
            if DWT::cycle_count().wrapping_sub(start) > TIMEOUT_CYCLES {
                return Err(DeviceError);
            }
        }
        Ok(())
    }

    fn receive(&mut self, blocks: &mut [Block]) -> Result<(), DeviceError> {
        for words in blocks.as_flattened_mut().chunks_exact_mut(FIFO_WORDS * 4) {
            self.wait_buffer(BUFFER_READ_ENABLE)?;
            for word in words.chunks_exact_mut(4) {
                let data = ral::read_reg!(ral::usdhc, self.regs, DATA_BUFF_ACC_PORT);
                word.copy_from_slice(&data.to_le_bytes());
            }
        }
        wait(|| self.status() & (TRANSFER_COMPLETE | DATA_ERRORS) != 0)?;
        if self.status() & DATA_ERRORS != 0 { Err(DeviceError) } else { Ok(()) }
    }

    fn send(&mut self, block: &Block) -> Result<(), DeviceError> {
        for words in block.chunks_exact(FIFO_WORDS * 4) {
            self.wait_buffer(BUFFER_WRITE_ENABLE)?;
            for word in words.chunks_exact(4) {
                let data = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
                ral::write_reg!(ral::usdhc, self.regs, DATA_BUFF_ACC_PORT, data);
            }
        }
        Ok(())
    }

    fn try_start_write(&mut self, lba: u32, block: &Block) -> Result<(), DeviceError> {
        if !self.ready {
            return Err(DeviceError);
        }
        self.data_command(24, lba, 1, 0)?;
        self.send(block).inspect_err(|_| self.abandon())
    }

    fn check_write(&mut self) -> WriteStatus {
        if self.pending == Pending::Transfer {
            let status = self.status();
            if status & DATA_ERRORS != 0 {
                self.abandon();
                self.pending = Pending::Failed;
            } else if status & TRANSFER_COMPLETE != 0 {
                ral::write_reg!(ral::usdhc, self.regs, INT_STATUS, TRANSFER_COMPLETE);
                self.pending = Pending::Programming;
            }
        }
        if self.pending == Pending::Programming
            && ral::read_reg!(ral::usdhc, self.regs, PRES_STATE) & DAT0_HIGH != 0
        {
            match self.command(13, self.address, R1) {
                Ok(r) if r & CARD_ERRORS == 0 && r & CARD_READY != 0 => {
                    self.pending = Pending::None;
                }
                Ok(r) if r & CARD_ERRORS == 0 => {}
                _ => self.pending = Pending::Failed,
            }
        }
        match self.pending {
            Pending::None => WriteStatus::Done,
            Pending::Transfer | Pending::Programming => WriteStatus::Busy,
            Pending::Failed => {
                self.pending = Pending::None;
                WriteStatus::Failed
            }
        }
    }
}

impl CardSlot for SdCard {
    fn init(&mut self) -> Result<(), DeviceError> {
        self.ready = false;
        self.interrupted = false;
        self.pending = Pending::None;
        self.reset_controller()?;
        self.command(0, 0, NO_RESPONSE)?;
        let version2 = (0..3).any(|_| self.command(8, 0x1AA, R1).is_ok_and(|r| r & 0xFFF == 0x1AA));
        if !version2 {
            // 応答しなかった古いカードは、最初からやり直さないと動かないことがある
            self.reset_controller()?;
            self.command(0, 0, NO_RESPONSE)?;
        }

        // 電源の立ち上がりを待つ。容量の大きいカードに対応していることも伝える
        let capacity = if version2 { 1 << 30 } else { 0 };
        let start = DWT::cycle_count();
        let ocr = loop {
            let ocr = self.app_command(41, capacity | 0x0030_0000, R3)?;
            if ocr & 1 << 31 != 0 {
                break ocr;
            }
            if DWT::cycle_count().wrapping_sub(start) > TIMEOUT_CYCLES {
                return Err(DeviceError);
            }
        };
        self.block_addressed = ocr & 1 << 30 != 0;

        self.command(2, 0, R2)?;
        self.address = self.command(3, 0, R1)? & 0xFFFF_0000;
        self.command(7, self.address, R1B)?;
        self.wait_ready()?;
        self.app_command(6, 2, R1)?; // 4bit
        self.command(16, BLOCK_SIZE as u32, R1)?;
        ral::modify_reg!(ral::usdhc, self.regs, PROT_CTRL, DTW: 1);
        self.set_clock(25_000_000)?;
        self.ready = true;
        Ok(())
    }
}

impl BlockDevice for SdCard {
    fn read_block(&mut self, lba: u32, block: &mut Block) -> Result<(), DeviceError> {
        self.read_blocks(lba, core::slice::from_mut(block))
    }

    fn read_blocks(&mut self, lba: u32, blocks: &mut [Block]) -> Result<(), DeviceError> {
        if !self.ready {
            return Err(DeviceError);
        }
        let (command, mode) = if blocks.len() > 1 { (18, MIX_READ | MIX_MULTIPLE) } else { (17, MIX_READ) };
        // 接触が悪いと、まれに CRC エラーになる。読み直しても害はない
        for _ in 0..3 {
            if self.data_command(command, lba, blocks.len(), mode).is_ok() {
                if self.receive(blocks).is_ok() {
                    return Ok(());
                }
                self.abandon();
            }
        }
        Err(DeviceError)
    }

    fn write_block(&mut self, lba: u32, block: &Block) -> Result<(), DeviceError> {
        self.start_write(lba, block);
        let mut result = WriteStatus::Busy;
        wait(|| {
            result = self.check_write();
            result != WriteStatus::Busy
        })?;
        if result == WriteStatus::Done { Ok(()) } else { Err(DeviceError) }
    }
}

impl BackgroundWriter for SdCard {
    fn start_write(&mut self, lba: u32, block: &Block) {
        self.polls = 0;
        self.pending = match self.try_start_write(lba, block) {
            Ok(()) => Pending::Transfer,
            Err(_) => Pending::Failed,
        };
    }

    fn poll_write(&mut self) -> WriteStatus {
        self.polls += 1;
        if self.polls > MAX_WRITE_POLLS {
            self.abandon();
            self.pending = Pending::Failed;
        }
        self.check_write()
    }
}
