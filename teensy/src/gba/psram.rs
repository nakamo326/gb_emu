//! Teensy 4.1 の裏面にはんだ付けする PSRAM (FlexSPI2)。
//!
//! 初期化の手順と値は、PJRC の Teensyduino (`teensy4/startup.c` の `configure_external_ram`) に合わせる。

// Teensyduino Core Library
// http://www.pjrc.com/teensy/
// Copyright (c) 2019 PJRC.COM, LLC.
//
// Permission is hereby granted, free of charge, to any person obtaining
// a copy of this software and associated documentation files (the
// "Software"), to deal in the Software without restriction, including
// without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to
// permit persons to whom the Software is furnished to do so, subject to
// the following conditions:
//
// 1. The above copyright notice and this permission notice shall be
// included in all copies or substantial portions of the Software.
//
// 2. If the Software is incorporated into a build system that allows
// selection among a list of target devices, then similar target
// devices manufactured by PJRC.COM must be included in the list of
// target devices and selectable in the same manner.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
// EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
// NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS
// BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN
// ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN
// CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.

use super::reg::{CCM, IOMUXC, Reg};

const FLEXSPI2: u32 = 0x402A_4000;
const BASE: usize = 0x7000_0000;

const MCR0: Reg = Reg(FLEXSPI2);
const MCR1: Reg = Reg(FLEXSPI2 + 0x04);
const MCR2: Reg = Reg(FLEXSPI2 + 0x08);
const AHBCR: Reg = Reg(FLEXSPI2 + 0x0C);
const INTEN: Reg = Reg(FLEXSPI2 + 0x10);
const INTR: Reg = Reg(FLEXSPI2 + 0x14);
const LUTKEY: Reg = Reg(FLEXSPI2 + 0x18);
const LUTCR: Reg = Reg(FLEXSPI2 + 0x1C);
const AHBRXBUF0CR0: u32 = FLEXSPI2 + 0x20;
/// チップの容量 (KB)。A1 が 1 個目、A2 が 2 個目
const FLSHA1CR0: Reg = Reg(FLEXSPI2 + 0x60);
const FLSHA2CR0: Reg = Reg(FLEXSPI2 + 0x64);
const FLSHA1CR1: u32 = FLEXSPI2 + 0x70;
const FLSHA1CR2: u32 = FLEXSPI2 + 0x80;
const IPCR0: Reg = Reg(FLEXSPI2 + 0xA0);
const IPCR1: Reg = Reg(FLEXSPI2 + 0xA4);
const IPCMD: Reg = Reg(FLEXSPI2 + 0xB0);
const IPRXFCR: Reg = Reg(FLEXSPI2 + 0xB8);
const IPTXFCR: Reg = Reg(FLEXSPI2 + 0xBC);
const RFDR0: Reg = Reg(FLEXSPI2 + 0x100);
const LUT: u32 = FLEXSPI2 + 0x200;

const MDIS: u32 = 1 << 1;
const SWRESET: u32 = 1;
const IPCMDDONE: u32 = 1;
const IPRXWA: u32 = 1 << 5;

/// 命令表の番号
const EXIT_QPI: u32 = 0;
const RESET_ENABLE: u32 = 1;
const RESET: u32 = 2;
const READ_ID: u32 = 3;
const ENTER_QPI: u32 = 4;
const READ: u32 = 5;
const WRITE: u32 = 6;

/// 命令表の 1 命令。`pads` は 0 が 1 本、2 が 4 本
const fn op(opcode: u32, pads: u32, operand: u32) -> u32 {
    opcode << 10 | pads << 8 | operand
}
const CMD: u32 = 1;
const ADDR: u32 = 2;
const WRITE_DATA: u32 = 8;
const READ_DATA: u32 = 9;
const DUMMY: u32 = 0xC;

const SEQUENCES: [(u32, [u32; 2]); 7] = [
    (EXIT_QPI, [op(CMD, 2, 0xF5), 0]),
    (RESET_ENABLE, [op(CMD, 0, 0x66), 0]),
    (RESET, [op(CMD, 0, 0x99), 0]),
    (READ_ID, [op(CMD, 0, 0x9F) | op(DUMMY, 0, 24) << 16, op(READ_DATA, 0, 1)]),
    (ENTER_QPI, [op(CMD, 0, 0x35), 0]),
    (READ, [op(CMD, 2, 0xEB) | op(ADDR, 2, 24) << 16, op(DUMMY, 2, 6) | op(READ_DATA, 2, 1) << 16]),
    (WRITE, [op(CMD, 2, 0x38) | op(ADDR, 2, 24) << 16, op(WRITE_DATA, 2, 1)]),
];

/// PSRAM を使えるようにして、全体を返す。付いていないか、読み書きが合わなければ `None`。
///
/// # Safety
/// 1 回だけ呼ぶこと。
#[inline(never)]
#[unsafe(link_section = ".xip.boot")]
pub unsafe fn init(scb: &mut cortex_m::peripheral::SCB) -> Option<&'static mut [u8]> {
    configure();
    let first = chip_size(0);
    if first == 0 {
        return None;
    }
    FLSHA1CR0.write(first << 10);
    command(ENTER_QPI, 0);
    let second = chip_size(first << 20);
    if second == 0 {
        // 先読みが容量の外へ出てもバスが止まらないように、実際より大きく申告する
        FLSHA1CR0.write(32 << 10);
        FLSHA2CR0.write(16 << 10);
    } else {
        FLSHA2CR0.write(32 << 10);
        command(ENTER_QPI, first << 20);
    }
    let len = ((first + second) as usize) << 20;
    let ram = unsafe { core::slice::from_raw_parts_mut(BASE as *mut u8, len) };
    works(scb, ram).then_some(ram)
}

fn configure() {
    // パッド: CS1, DQS, CS0, SCK, DATA0-3 (GPIO_EMC_22-29)
    const PADS: [u32; 8] = [0x1B0F9, 0x110F9, 0x1B0F9, 0x100F9, 0x170F9, 0x170F9, 0x170F9, 0x170F9];
    for (i, pad) in (0..).zip(PADS) {
        Reg(IOMUXC + 0x25C + i * 4).write(pad);
        Reg(IOMUXC + 0x06C + i * 4).write(8 | 0x10);
    }
    // FlexSPI2 の入力 (DQS, DATA0-3, SCK) をこのパッドから取る
    for offset in [0x72C, 0x730, 0x734, 0x738, 0x73C, 0x750] {
        Reg(IOMUXC + offset).write(1);
    }

    // CBCMR: PLL2 (528MHz) / 5 = 105.6MHz
    Reg(CCM + 0x18).modify(7 << 29 | 3 << 8, 4 << 29 | 3 << 8);
    Reg(CCM + 0x84).modify(0, 3 << 2);

    MCR0.modify(0, MDIS);
    MCR0.modify(0xFFFF_78F1, 0xFFFF_0000 | 1 << 4 | MDIS);
    MCR1.write(0xFFFF_FFFF);
    MCR2.modify(0xFF << 24 | 1 << 19 | 1 << 15 | 1 << 14 | 1 << 11, 0x20 << 24);
    AHBCR.modify(1 << 6 | 1 << 5 | 1 << 4 | 1 << 3, 0);
    const RXBUF: u32 = 1 << 31 | 3 << 24 | 0xF << 16 | 0xFF;
    for (i, val) in (0..).zip([1 << 31 | 64, 1 << 31 | 64, RXBUF, RXBUF]) {
        Reg(AHBRXBUF0CR0 + i * 4).modify(RXBUF, val);
    }
    IPRXFCR.modify(0x3F, 1);
    IPTXFCR.modify(0x3F, 1);
    INTEN.write(0);
    for chip in 0..2 {
        Reg(FLSHA1CR1 + chip * 4).write(1 << 5 | 1);
        Reg(FLSHA1CR2 + chip * 4).write(WRITE << 8 | READ);
    }
    MCR0.modify(MDIS, 0);

    unlock_lut();
    for i in 0..64 {
        Reg(LUT + i * 4).write(0);
    }
    MCR0.modify(0, SWRESET);
    while MCR0.read() & SWRESET != 0 {}
    unlock_lut();
    for (index, words) in SEQUENCES {
        for (i, word) in (0..).zip(words) {
            Reg(LUT + index * 16 + i * 4).write(word);
        }
    }
}

fn unlock_lut() {
    LUTKEY.write(0x5AF0_5AF0);
    LUTCR.write(2);
}

fn command(index: u32, addr: u32) {
    IPCR0.write(addr);
    IPCR1.write(index << 16);
    IPCMD.write(1);
    while INTR.read() & IPCMDDONE == 0 {}
    INTR.write(IPCMDDONE);
}

/// `addr` にあるチップの容量 (MB)。なければ 0
fn chip_size(addr: u32) -> u32 {
    command(EXIT_QPI, addr);
    command(RESET_ENABLE, addr);
    command(RESET, addr);
    IPCR0.write(addr);
    IPCR1.write(READ_ID << 16 | 4);
    IPCMD.write(1);
    while INTR.read() & IPCMDDONE == 0 {}
    let id = RFDR0.read();
    INTR.write(IPCMDDONE | IPRXWA);
    match (id & 0xFFFF, id >> 21 & 7) {
        (0x5D0D, _) => 8,      // AP Memory など
        (0x5D9D, 0b011) => 8,  // ISSI
        (0x5D9D, 0b100) => 16, // ISSI
        _ => 0,
    }
}

/// はんだ不良を起動時に見つける。番地線ごとに違う値を書き、キャッシュを捨てて読み直す。
fn works(scb: &mut cortex_m::peripheral::SCB, ram: &mut [u8]) -> bool {
    let probes = (5..ram.len().ilog2()).map(|bit| 1usize << bit).chain([0]);
    for at in probes.clone() {
        let val = !(at as u32) ^ 0x5A3C_9617;
        ram[at..at + 4].copy_from_slice(&val.to_le_bytes());
        scb.clean_invalidate_dcache_by_address(ram.as_ptr() as usize + at, 32);
    }
    probes.into_iter().all(|at| ram[at..at + 4] == (!(at as u32) ^ 0x5A3C_9617).to_le_bytes())
}
