//! 内蔵の 8MB Flash のうち、プログラムの後ろの空きに ROM を置く。
//!
//! 手順は Teensyduino の `eeprom.c` に合わせた。消去と書き込みの間は Flash を読めないので、ここから先で動く
//! コードと定数は、すべて RAM に置く必要がある（`build.rs` が .text を ITCM、.rodata を DTCM に置く）。

use bsp::ral;
use cortex_m::peripheral::DWT;
use gb_storage::block::DeviceError;
use gb_storage::rom_store::{ERASE_SIZE, PAGE_SIZE, RomFlash};
use teensy4_bsp as bsp;

const FLASH_BASE: usize = 0x6000_0000;
/// プログラムに使えるのはここまで。`build.rs` がリンカスクリプトの上限にも使う
const RECORD_OFFSET: usize = 448 * 1024;
const RECORD_SIZE: usize = 4096;
const ROM_OFFSET: usize = RECORD_OFFSET + ERASE_SIZE;
/// 末尾の 256KB は、Teensyduino の EEPROM と、15 秒押しで戻す初期プログラムが使う
const ROM_END: usize = 8 * 1024 * 1024 - 256 * 1024;

const WRITE_ENABLE: u32 = 0x06;
const READ_STATUS: u32 = 0x05;
const ERASE_4K: u32 = 0x20;
const ERASE_64K: u32 = 0xD8;
const QUAD_PROGRAM: u32 = 0x32;

// LUT の命令と、使う線の数
const COMMAND: u32 = 0x01;
const ADDRESS: u32 = 0x02;
const WRITE_DATA: u32 = 0x08;
const READ_DATA: u32 = 0x09;
const ONE_LINE: u32 = 0;
const FOUR_LINES: u32 = 2;

const COMMAND_DONE: u32 = 1 << 0;
const FIFO_WRITABLE: u32 = 1 << 6;
/// 起動時の読み出しに使われていない、最後の LUT
const SEQUENCE: usize = 15;

const TIMEOUT_CYCLES: u32 = bsp::board::ARM_FREQUENCY * 4;

const fn lut(opcode: u32, lines: u32, operand: u32) -> u32 {
    opcode << 10 | lines << 8 | operand
}

pub struct InternalFlash {
    regs: ral::flexspi::FLEXSPI1,
}

impl InternalFlash {
    /// # Safety
    ///
    /// 1 つだけ作ること。これがある間、Flash にあるコードと定数を使わないこと。
    pub unsafe fn new() -> Self {
        Self { regs: unsafe { ral::flexspi::FLEXSPI1::instance() } }
    }

    /// 書き終えた ROM の先頭 `len` バイト。以後は書き換えられない。
    pub fn into_rom(self, len: usize) -> &'static [u8] {
        assert!(len <= self.capacity());
        // Safety: 書き換える手段の `self` を消費したので、もう変わらない。
        unsafe { core::slice::from_raw_parts((FLASH_BASE + ROM_OFFSET) as *const u8, len) }
    }

    fn set_sequence(&mut self, first: u32, second: u32) {
        ral::write_reg!(ral::flexspi, self.regs, LUTKEY, 0x5AF0_5AF0);
        ral::write_reg!(ral::flexspi, self.regs, LUTCR, 0b10);
        for (i, word) in [first, second, 0, 0].into_iter().enumerate() {
            self.regs.LUT[SEQUENCE * 4 + i].write(word);
        }
    }

    fn trigger(&mut self, offset: usize, len: usize) {
        ral::write_reg!(ral::flexspi, self.regs, INTR, COMMAND_DONE);
        ral::write_reg!(ral::flexspi, self.regs, IPCR0, offset as u32);
        ral::write_reg!(ral::flexspi, self.regs, IPCR1, (SEQUENCE as u32) << 16 | len as u32);
        ral::write_reg!(ral::flexspi, self.regs, IPCMD, 1);
    }

    fn finish(&mut self) {
        while ral::read_reg!(ral::flexspi, self.regs, INTR) & COMMAND_DONE == 0 {}
        ral::write_reg!(ral::flexspi, self.regs, INTR, COMMAND_DONE);
    }

    fn enable_write(&mut self) {
        self.set_sequence(lut(COMMAND, ONE_LINE, WRITE_ENABLE), 0);
        self.trigger(0, 0);
        self.finish();
    }

    /// Flash の内部処理が終わるのを待ち、CPU から新しい内容が見えるようにする。
    fn wait_and_refresh(&mut self, offset: usize, len: usize) -> Result<(), DeviceError> {
        self.set_sequence(
            lut(COMMAND, ONE_LINE, READ_STATUS) | lut(READ_DATA, ONE_LINE, 1) << 16,
            0,
        );
        let start = DWT::cycle_count();
        let result = loop {
            ral::write_reg!(ral::flexspi, self.regs, IPRXFCR, 1);
            self.trigger(0, 1);
            self.finish();
            if self.regs.RFDR[0].read() & 1 == 0 {
                break Ok(());
            }
            if DWT::cycle_count().wrapping_sub(start) > TIMEOUT_CYCLES {
                break Err(DeviceError);
            }
        };
        // FlexSPI の先読みバッファと、CPU のキャッシュに残る古い内容を捨てる
        ral::modify_reg!(ral::flexspi, self.regs, MCR0, SWRESET: 1);
        while ral::read_reg!(ral::flexspi, self.regs, MCR0, SWRESET) != 0 {}
        // Safety: Flash の番地には CPU から書かないので、捨てて困る内容はない。範囲は 32 バイト単位に揃っている。
        unsafe {
            cortex_m::Peripherals::steal()
                .SCB
                .invalidate_dcache_by_address(FLASH_BASE + offset, len);
        }
        result
    }

    fn erase(&mut self, opcode: u32, offset: usize, len: usize) -> Result<(), DeviceError> {
        self.enable_write();
        self.set_sequence(lut(COMMAND, ONE_LINE, opcode) | lut(ADDRESS, ONE_LINE, 24) << 16, 0);
        self.trigger(offset, 0);
        self.finish();
        self.wait_and_refresh(offset, len)
    }

    fn program(&mut self, offset: usize, page: &[u8; PAGE_SIZE]) -> Result<(), DeviceError> {
        self.enable_write();
        self.set_sequence(
            lut(COMMAND, ONE_LINE, QUAD_PROGRAM) | lut(ADDRESS, ONE_LINE, 24) << 16,
            lut(WRITE_DATA, FOUR_LINES, 1),
        );
        ral::write_reg!(ral::flexspi, self.regs, IPTXFCR, 1);
        cortex_m::interrupt::free(|_| {
            self.trigger(offset, PAGE_SIZE);
            for pair in page.chunks_exact(8) {
                // エラーで終わったときは、書いた後の照合で見つかる
                while ral::read_reg!(ral::flexspi, self.regs, INTR) & (FIFO_WRITABLE | COMMAND_DONE) == 0 {}
                for (i, word) in pair.chunks_exact(4).enumerate() {
                    self.regs.TFDR[i].write(u32::from_le_bytes([word[0], word[1], word[2], word[3]]));
                }
                // このフラグを消すと、書いた 8 バイトが FIFO に入る
                ral::write_reg!(ral::flexspi, self.regs, INTR, FIFO_WRITABLE);
            }
            self.finish();
        });
        self.wait_and_refresh(offset, PAGE_SIZE)
    }
}

impl RomFlash for InternalFlash {
    fn capacity(&self) -> usize {
        ROM_END - ROM_OFFSET
    }

    fn rom(&self) -> &[u8] {
        // Safety: 内蔵 Flash は常に読める。書き換えには `&mut self` がいる。
        unsafe { core::slice::from_raw_parts((FLASH_BASE + ROM_OFFSET) as *const u8, self.capacity()) }
    }

    fn record(&self) -> &[u8] {
        // Safety: `rom` と同じ。
        unsafe { core::slice::from_raw_parts((FLASH_BASE + RECORD_OFFSET) as *const u8, RECORD_SIZE) }
    }

    fn erase_rom(&mut self, offset: usize) -> Result<(), DeviceError> {
        assert!(offset.is_multiple_of(ERASE_SIZE) && offset < self.capacity());
        self.erase(ERASE_64K, ROM_OFFSET + offset, ERASE_SIZE)
    }

    fn program_rom(&mut self, offset: usize, page: &[u8; PAGE_SIZE]) -> Result<(), DeviceError> {
        assert!(offset.is_multiple_of(PAGE_SIZE) && offset < self.capacity());
        self.program(ROM_OFFSET + offset, page)
    }

    fn erase_record(&mut self) -> Result<(), DeviceError> {
        self.erase(ERASE_4K, RECORD_OFFSET, RECORD_SIZE)
    }

    fn program_record(&mut self, offset: usize, page: &[u8; PAGE_SIZE]) -> Result<(), DeviceError> {
        assert!(offset.is_multiple_of(PAGE_SIZE) && offset < RECORD_SIZE);
        self.program(RECORD_OFFSET + offset, page)
    }
}
