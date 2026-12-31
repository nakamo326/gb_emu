//! Teensy 4.1 の内蔵 microSD スロット (USDHC1、4bit)。
//!
//! 手順とレジスタの使い方は SdFat (MIT License, Bill Greiman) の `TeensySdio.cpp` を参考にした。
//! 読み書きは CPU が FIFO を直接操作する。DMA と違い、キャッシュを気にせずどのメモリにも読み込める。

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

use core::cell::RefCell;
use core::fmt;

use cortex_m::peripheral::DWT;
use gba_storage::{Block, BlockCount, BlockDevice, BlockIdx};
use teensy4_bsp::board::ARM_FREQUENCY;

use super::reg::{CCM, IOMUXC, Reg};

const USDHC1: u32 = 0x402C_0000;
const BLK_ATT: Reg = Reg(USDHC1 + 0x04);
const CMD_ARG: Reg = Reg(USDHC1 + 0x08);
const CMD_XFR_TYP: Reg = Reg(USDHC1 + 0x0C);
const CMD_RSP0: Reg = Reg(USDHC1 + 0x10);
const DATA_BUFF: Reg = Reg(USDHC1 + 0x20);
const PRES_STATE: Reg = Reg(USDHC1 + 0x24);
const PROT_CTRL: Reg = Reg(USDHC1 + 0x28);
const SYS_CTRL: Reg = Reg(USDHC1 + 0x2C);
const INT_STATUS: Reg = Reg(USDHC1 + 0x30);
const INT_STATUS_EN: Reg = Reg(USDHC1 + 0x34);
const INT_SIGNAL_EN: Reg = Reg(USDHC1 + 0x38);
const WTMK_LVL: Reg = Reg(USDHC1 + 0x44);
const MIX_CTRL: Reg = Reg(USDHC1 + 0x48);

// PRES_STATE
const CIHB: u32 = 1 << 0;
const CDIHB: u32 = 1 << 1;
const SDSTB: u32 = 1 << 3;
const BWEN: u32 = 1 << 10;
const BREN: u32 = 1 << 11;
/// DAT0 の線。カードが書き込み中の間は LOW
const DAT0: u32 = 1 << 24;
// SYS_CTRL
const RSTA: u32 = 1 << 24;
const RSTC: u32 = 1 << 25;
const RSTD: u32 = 1 << 26;
const INITA: u32 = 1 << 27;
// INT_STATUS
const CC: u32 = 1 << 0;
const TC: u32 = 1 << 1;
const CMD_ERRORS: u32 = 0xF << 16;
const DATA_ERRORS: u32 = 1 << 24 | 7 << 20;
// CMD_XFR_TYP
const RESP_136: u32 = 1 << 16;
const RESP_48: u32 = 2 << 16;
const RESP_48_BUSY: u32 = 3 << 16;
const CHECK_CRC: u32 = 1 << 19;
const CHECK_INDEX: u32 = 1 << 20;
const HAS_DATA: u32 = 1 << 21;
const R1: u32 = RESP_48 | CHECK_CRC | CHECK_INDEX;
const R1B: u32 = RESP_48_BUSY | CHECK_CRC | CHECK_INDEX;
const R2: u32 = RESP_136 | CHECK_CRC;
const R3: u32 = RESP_48;
// MIX_CTRL
const MIX_BLOCK_COUNT: u32 = 1 << 1;
const MIX_AUTO_CMD12: u32 = 1 << 2;
const MIX_READ: u32 = 1 << 4;
const MIX_MULTI: u32 = 1 << 5;

/// FIFO を 1 回に読み書きする語数
const FIFO_WORDS: usize = 16;
/// 続けて読むときに、1 つのコマンドで先まで読んでおくブロック数
const AHEAD: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdError {
    /// 応答がない。カードが入っていないときもこれになる
    NoResponse,
    Command(u8),
    Data(u32),
    Timeout,
}

impl fmt::Display for SdError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl core::error::Error for SdError {}

pub struct SdCard {
    /// ブロック番号で指定するカード (SDHC / SDXC)。違えばバイト単位で指定する
    high_capacity: bool,
    /// カードの番号 (CMD13 などの引数)
    rca: u32,
    ahead: RefCell<Ahead>,
}

/// 先読みしたブロック。FAT のライブラリは 1 ブロックずつ読むので、続きの番地ならまとめて読む
struct Ahead {
    blocks: [Block; AHEAD],
    start: u32,
    len: u32,
    /// 最後に渡したブロック
    last: u32,
}

/// `done` が成り立つまで、1 秒を限度に待つ
fn wait(mut done: impl FnMut() -> bool) -> Result<(), SdError> {
    let start = DWT::cycle_count();
    while !done() {
        if DWT::cycle_count().wrapping_sub(start) > ARM_FREQUENCY {
            return Err(SdError::Timeout);
        }
    }
    Ok(())
}

impl SdCard {
    pub fn new() -> Result<Self, SdError> {
        init_controller()?;
        command(0, 0, 0)?;
        // 2.0 より前のカードは CMD8 に答えない
        let version2 = command(8, 0x1AA, R1).is_ok_and(|()| CMD_RSP0.read() & 0xFFF == 0x1AA);
        let voltages = if version2 { 0x4030_0000 } else { 0x0030_0000 };
        let start = DWT::cycle_count();
        let ocr = loop {
            command(55, 0, R1).map_err(|_| SdError::NoResponse)?;
            command(41, voltages, R3)?;
            let ocr = CMD_RSP0.read();
            if ocr >> 31 != 0 {
                break ocr;
            }
            if DWT::cycle_count().wrapping_sub(start) > ARM_FREQUENCY {
                return Err(SdError::Timeout);
            }
        };
        command(2, 0, R2)?;
        command(3, 0, R1)?;
        let rca = CMD_RSP0.read() & 0xFFFF_0000;
        command(7, rca, R1B)?;
        command(55, rca, R1)?;
        command(6, 2, R1)?; // 4bit
        PROT_CTRL.modify(3 << 1, 1 << 1);
        WTMK_LVL.modify(0xFF << 16 | 0xFF, (FIFO_WORDS << 16 | FIFO_WORDS) as u32);

        // 25MHz までは、カードを高速モードに切り替えなくてよい。16MB を 2 秒ほどで読める
        set_clock(25_000_000)?;

        let card = Self {
            high_capacity: ocr >> 30 & 1 != 0,
            rca,
            ahead: RefCell::new(Ahead {
                blocks: core::array::from_fn(|_| Block::new()),
                start: 0,
                len: 0,
                last: u32::MAX - 1,
            }),
        };
        if !card.high_capacity {
            command(16, 512, R1)?;
        }
        Ok(card)
    }

    fn start_transfer(&self, cmd: u8, block: u32, count: usize, mix: u32) -> Result<(), SdError> {
        // 前の書き込みが終わり、データを受け付けられるようになるまで待つ
        wait(|| PRES_STATE.read() & (DAT0 | CDIHB) == DAT0)?;
        let start = DWT::cycle_count();
        loop {
            command(13, self.rca, R1)?;
            if CMD_RSP0.read() >> 8 & 1 != 0 {
                break;
            }
            if DWT::cycle_count().wrapping_sub(start) > ARM_FREQUENCY {
                return Err(SdError::Timeout);
            }
        }
        INT_STATUS.write(TC | DATA_ERRORS);
        BLK_ATT.write((count as u32) << 16 | 512);
        let multi = if count > 1 { MIX_MULTI | MIX_BLOCK_COUNT | MIX_AUTO_CMD12 } else { 0 };
        MIX_CTRL.modify(0xFF, mix | multi);
        command(cmd, if self.high_capacity { block } else { block * 512 }, R1 | HAS_DATA)
    }

    fn read_blocks(&self, blocks: &mut [Block], start: u32) -> Result<(), SdError> {
        let cmd = if blocks.len() > 1 { 18 } else { 17 };
        let result = self.start_transfer(cmd, start, blocks.len(), MIX_READ).and_then(|()| {
            for block in blocks.iter_mut() {
                for chunk in block.contents.chunks_exact_mut(FIFO_WORDS * 4) {
                    wait_fifo(BREN)?;
                    for word in chunk.chunks_exact_mut(4) {
                        word.copy_from_slice(&DATA_BUFF.read().to_le_bytes());
                    }
                }
            }
            finish_transfer()
        });
        result.inspect_err(|_| self.recover())
    }

    fn write_block(&self, block: &Block, index: u32) -> Result<(), SdError> {
        let result = self.start_transfer(24, index, 1, 0).and_then(|()| {
            for chunk in block.contents.chunks_exact(FIFO_WORDS * 4) {
                wait_fifo(BWEN)?;
                for word in chunk.chunks_exact(4) {
                    DATA_BUFF.write(u32::from_le_bytes([word[0], word[1], word[2], word[3]]));
                }
            }
            finish_transfer()
        });
        result.inspect_err(|_| self.recover())
    }

    /// 転送を止め、次のコマンドを受け付ける状態に戻す
    fn recover(&self) {
        reset_lines();
        let _ = command(12, 0, R1B | 3 << 22);
        reset_lines();
    }
}

impl BlockDevice for SdCard {
    type Error = SdError;

    fn read(&self, blocks: &mut [Block], start: BlockIdx) -> Result<(), SdError> {
        let mut ahead = self.ahead.borrow_mut();
        let ahead = &mut *ahead;
        for (block, i) in blocks.iter_mut().zip(start.0..) {
            if i.wrapping_sub(ahead.start) >= ahead.len {
                ahead.len = 0;
                // カードの末尾を超えると失敗するので、そのときは 1 ブロックだけ読む
                if i == ahead.last.wrapping_add(1) && self.read_blocks(&mut ahead.blocks, i).is_ok() {
                    ahead.len = AHEAD as u32;
                } else {
                    self.read_blocks(&mut ahead.blocks[..1], i)?;
                    ahead.len = 1;
                }
                ahead.start = i;
            }
            block.contents = ahead.blocks[(i - ahead.start) as usize].contents;
            ahead.last = i;
        }
        Ok(())
    }

    fn write(&self, blocks: &[Block], start: BlockIdx) -> Result<(), SdError> {
        self.ahead.borrow_mut().len = 0;
        for (block, i) in blocks.iter().zip(start.0..) {
            self.write_block(block, i)?;
        }
        Ok(())
    }

    /// FAT のライブラリは使わない
    fn num_blocks(&self) -> Result<BlockCount, SdError> {
        Ok(BlockCount(u32::MAX))
    }
}

fn init_controller() -> Result<(), SdError> {
    // PLL2 PFD0 = 528MHz * 18 / 24 = 396MHz。USDHC1 へは 2 で割った 198MHz
    let pfd = Reg(0x400D_8100);
    pfd.modify(0, 1 << 7);
    pfd.modify(0x3F, 24);
    pfd.modify(1 << 7, 0);
    Reg(CCM + 0x80).modify(0, 3 << 2);
    Reg(CCM + 0x24).modify(7 << 11, 1 << 11);
    Reg(CCM + 0x1C).modify(0, 1 << 16);

    MIX_CTRL.modify(0, 1 << 31);
    SYS_CTRL.modify(0, RSTA);
    wait(|| SYS_CTRL.read() & RSTA == 0)?;
    set_clock(400_000)?;

    // GPIO_SD_B0_00-05: CMD, CLK, DAT0-3。CLK 以外は 47k でプルアップする
    const CLOCK: u32 = 1 << 12 | 2 << 6 | 7 << 3;
    const DATA: u32 = CLOCK | 1 << 14 | 1 << 13;
    for (i, pad) in (0..).zip([DATA, CLOCK, DATA, DATA, DATA, DATA]) {
        Reg(IOMUXC + 0x1BC + i * 4).write(0);
        Reg(IOMUXC + 0x3AC + i * 4).write(pad);
    }

    INT_SIGNAL_EN.write(0);
    INT_STATUS_EN.write(CC | TC | CMD_ERRORS | DATA_ERRORS);
    SYS_CTRL.modify(0, INITA); // 80 クロック送ってカードを起こす
    wait(|| SYS_CTRL.read() & INITA == 0)
}

/// `max` Hz 以下で最も速いクロックにする
fn set_clock(max: u32) -> Result<(), SdError> {
    const BASE: u32 = 198_000_000;
    let mut prescaler = 1;
    while BASE / (prescaler * 16) > max {
        prescaler *= 2;
    }
    let divider = BASE.div_ceil(prescaler * max);
    SYS_CTRL.modify(0xF << 16 | 0xFF << 8 | 0xF << 4, 0xE << 16 | prescaler / 2 << 8 | (divider - 1) << 4);
    wait(|| PRES_STATE.read() & SDSTB != 0)
}

fn command(index: u8, arg: u32, flags: u32) -> Result<(), SdError> {
    wait(|| PRES_STATE.read() & CIHB == 0)?;
    INT_STATUS.write(CC | CMD_ERRORS);
    CMD_ARG.write(arg);
    CMD_XFR_TYP.write((index as u32) << 24 | flags);
    wait(|| INT_STATUS.read() & (CC | CMD_ERRORS) != 0)?;
    let status = INT_STATUS.read();
    INT_STATUS.write(CC | CMD_ERRORS);
    if status & CMD_ERRORS != 0 {
        reset_lines();
        return Err(SdError::Command(index));
    }
    Ok(())
}

fn reset_lines() {
    SYS_CTRL.modify(0, RSTC | RSTD);
    let _ = wait(|| SYS_CTRL.read() & (RSTC | RSTD) == 0);
}

fn wait_fifo(ready: u32) -> Result<(), SdError> {
    wait(|| PRES_STATE.read() & ready != 0 || INT_STATUS.read() & DATA_ERRORS != 0)?;
    match INT_STATUS.read() & DATA_ERRORS {
        0 => Ok(()),
        errors => Err(SdError::Data(errors)),
    }
}

fn finish_transfer() -> Result<(), SdError> {
    wait(|| INT_STATUS.read() & (TC | DATA_ERRORS) != 0)?;
    let status = INT_STATUS.read();
    INT_STATUS.write(TC | DATA_ERRORS);
    match status & DATA_ERRORS {
        0 => Ok(()),
        errors => Err(SdError::Data(errors)),
    }
}
