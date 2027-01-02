//! GBA メモリバス。アドレス上位 8 ビットで各領域へディスパッチする。
//!
//! | アドレス | 領域 |
//! |---|---|
//! | 0x00000000-0x00003FFF | BIOS (16KB) |
//! | 0x02000000- | EWRAM 256KB (ミラー) |
//! | 0x03000000- | IWRAM 32KB (ミラー) |
//! | 0x04000000- | I/O レジスタ |
//! | 0x05000000- | パレット RAM 1KB (ミラー) |
//! | 0x06000000- | VRAM 96KB (ミラー) |
//! | 0x07000000- | OAM 1KB (ミラー) |
//! | 0x08000000-0x0DFFFFFF | ROM (最大 32MB) |
//! | 0x0D000000- | EEPROM (1bit シリアル、ROM の末尾と重なる) |
//! | 0x0E000000- | SRAM / Flash (8bit バス) |

#[cfg(feature = "alloc")]
use alloc::boxed::Box;
#[cfg(feature = "alloc")]
use alloc::vec;
#[cfg(feature = "alloc")]
use alloc::vec::Vec;

use crate::apu::Apu;
use crate::dma::Dma;
#[cfg(not(feature = "alloc"))]
use crate::ppu::{OAM_SIZE, PALETTE_SIZE, VRAM_SIZE};
#[cfg(all(not(feature = "alloc"), not(feature = "scanline-only")))]
use crate::ppu::{HEIGHT, WIDTH};
use crate::ppu::Ppu;
use crate::rtc::Rtc;
use crate::save::{Backup, SaveBuf, SaveKind};
use crate::timer::Timers;
use crate::timing::Timing;

pub const BIOS_SIZE: usize = 0x4000;
pub const EWRAM_SIZE: usize = 0x4_0000;
pub const IWRAM_SIZE: usize = 0x8000;
/// 16MB を超える ROM で、EEPROM が見え始めるオフセット
const EEPROM_TOP: usize = 0x1FF_FF00;
pub use crate::save::SAVE_SIZE;

#[cfg(feature = "alloc")]
type RamBuf<const N: usize> = Box<[u8; N]>;
#[cfg(not(feature = "alloc"))]
type RamBuf<const N: usize> = &'static mut [u8; N];

#[cfg(feature = "alloc")]
type RomBuf = Vec<u8>;
#[cfg(not(feature = "alloc"))]
type RomBuf = &'static [u8];

#[cfg(feature = "alloc")]
type BiosBuf = Vec<u8>;
#[cfg(not(feature = "alloc"))]
type BiosBuf = &'static [u8];

/// ヒープ割当なし (`--no-default-features`) で GBA を起動するための外部メモリバッファ群。
///
/// Teensy 4.1 等のマルチ階層 SRAM を想定し、領域ごとに異なるリンカセクションへ配置できる:
/// - **DTCM (ゼロウェイト, 計 130 KB)**: `iwram` (32KB) + `vram` (96KB) + `palette` (1KB) + `oam` (1KB)
/// - **OCRAM2 (`.dmamem`, 計 384 KB)**: `ewram` (256KB) + `save` (128KB)
/// - **PSRAM / Flash (`&'static [u8]`)**: `rom` (最大 32MB)
#[cfg(not(feature = "alloc"))]
pub struct GbaMemory {
    /// 内蔵 32KB Work RAM（DTCM 配置推奨）
    pub iwram: &'static mut [u8; IWRAM_SIZE],
    /// 96KB Video RAM（DTCM 配置推奨）
    pub vram: &'static mut [u8; VRAM_SIZE],
    /// 1KB パレット RAM（DTCM 配置推奨）
    pub palette: &'static mut [u8; PALETTE_SIZE],
    /// 1KB OAM（DTCM 配置推奨）
    pub oam: &'static mut [u8; OAM_SIZE],
    /// 256KB External Work RAM（OCRAM2 配置推奨）
    pub ewram: &'static mut [u8; EWRAM_SIZE],
    /// セーブメモリ（OCRAM2 配置推奨）。初期値は 0xFF
    pub save: &'static mut [u8; SAVE_SIZE],
    /// 240x160 フレームバッファ（`scanline-only` 無効時のみ必要、76.8KB）
    #[cfg(not(feature = "scanline-only"))]
    pub framebuffer: &'static mut [u16; WIDTH * HEIGHT],
}

/// まとめて実行している命令の時間。
///
/// 1 命令ごとに見る値を `left` だけにする。打ち切るときは、進んだ時間を保ったまま `left` を 0 にする。
/// 打ち切った命令自身の時間はその後に引かれるので、`left` は負にもなる。
#[derive(Default)]
pub(crate) struct Batch {
    /// 残り時間。0 以下になったら終わる
    pub(crate) left: i32,
    budget: i32,
    /// タイマーへ反映した時間
    synced: u32,
}

impl Batch {
    pub(crate) fn start(budget: u32) -> Self {
        Self { left: budget as i32, budget: budget as i32, synced: 0 }
    }

    #[inline(always)]
    pub(crate) fn elapsed(&self) -> u32 {
        (self.budget - self.left) as u32
    }

    /// 今の命令で終わらせる。DMA・タイマー・割り込み・HALT の状態が変わり、すぐに反映が要るときに呼ぶ
    #[inline(always)]
    pub(crate) fn stop(&mut self) {
        self.budget -= self.left;
        self.left = 0;
    }
}

pub struct Bus {
    pub bios: Option<BiosBuf>,
    ewram: RamBuf<EWRAM_SIZE>,
    iwram: RamBuf<IWRAM_SIZE>,
    pub rom: RomBuf,
    pub backup: Backup,
    /// カートリッジの時計
    pub rtc: Option<Rtc>,

    pub ppu: Ppu,
    pub apu: Apu,
    pub dma: Dma,
    pub timers: Timers,

    /// 押下中キーのビットマスク（1=押下）。KEYINPUT はこの反転を返す
    keys: u16,
    keycnt: u16,
    pub ie: u16,
    pub if_: u16,
    pub ime: bool,
    waitcnt: u16,
    pub(crate) timing: Timing,
    /// DMA が CPU を止めている残り時間。転送は先に済ませ、時間だけを後から進める
    pub(crate) dma_stall: u32,
    postflg: u8,
    /// HALTCNT 書き込みで立つ。CPU 側が halt へ移行して消費する
    pub halt_request: bool,
    pub(crate) batch: Batch,
    /// 読むたびに値が変わりうるもの（タイマーと EEPROM）を読んだ
    pub(crate) volatile_read: bool,
}

#[inline(always)]
fn read_le16(mem: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([mem[off], mem[off + 1]])
}

#[inline(always)]
fn read_le32(mem: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([mem[off], mem[off + 1], mem[off + 2], mem[off + 3]])
}

#[inline(always)]
fn write_le16(mem: &mut [u8], off: usize, val: u16) {
    let b = val.to_le_bytes();
    mem[off] = b[0];
    mem[off + 1] = b[1];
}

#[inline(always)]
fn write_le32(mem: &mut [u8], off: usize, val: u32) {
    let b = val.to_le_bytes();
    mem[off] = b[0];
    mem[off + 1] = b[1];
    mem[off + 2] = b[2];
    mem[off + 3] = b[3];
}

impl Bus {
    #[cfg(feature = "alloc")]
    pub fn new(rom: Vec<u8>, bios: Option<Vec<u8>>) -> Self {
        Self::from_parts(
            rom,
            bios,
            vec![0u8; EWRAM_SIZE].into_boxed_slice().try_into().unwrap(),
            vec![0u8; IWRAM_SIZE].into_boxed_slice().try_into().unwrap(),
            vec![0xFFu8; SAVE_SIZE].into_boxed_slice(),
            Ppu::new(),
        )
    }

    /// ヒープ割当なしで外部配置バッファからメモリバスを初期化する。
    #[cfg(not(feature = "alloc"))]
    pub fn new_static(rom: &'static [u8], bios: Option<&'static [u8]>, mem: GbaMemory) -> Self {
        let ppu = Ppu::new_static(
            mem.vram,
            mem.palette,
            mem.oam,
            #[cfg(not(feature = "scanline-only"))]
            mem.framebuffer,
        );
        Self::from_parts(rom, bios, mem.ewram, mem.iwram, mem.save, ppu)
    }

    fn from_parts(
        mut rom: RomBuf,
        bios: Option<BiosBuf>,
        ewram: RamBuf<EWRAM_SIZE>,
        iwram: RamBuf<IWRAM_SIZE>,
        save: SaveBuf,
        ppu: Ppu,
    ) -> Self {
        let kind = SaveKind::detect(&rom);
        if kind == SaveKind::Eeprom && rom.len() > EEPROM_TOP {
            // 32MB の ROM の末尾は EEPROM に隠れる。切り詰めておけば、ROM の読み出しは範囲の
            // 判定だけで済む
            #[cfg(feature = "alloc")]
            rom.truncate(EEPROM_TOP);
            #[cfg(not(feature = "alloc"))]
            {
                rom = &rom[..EEPROM_TOP];
            }
        }
        Self {
            rtc: Rtc::detect(&rom),
            bios,
            ewram,
            iwram,
            rom,
            backup: Backup::new(save, kind),
            ppu,
            apu: Apu::new(),
            dma: Dma::new(),
            timers: Timers::new(),
            keys: 0,
            keycnt: 0,
            ie: 0,
            if_: 0,
            ime: false,
            waitcnt: 0,
            timing: Timing::new(0),
            dma_stall: 0,
            postflg: 0,
            halt_request: false,
            batch: Batch::default(),
            volatile_read: false,
        }
    }

    /// バッチの初めから今の命令の前までの、まだ反映していない時間をタイマーへ反映する。
    #[inline(always)]
    pub(crate) fn flush_timers(&mut self) {
        let elapsed = self.batch.elapsed();
        let cycles = elapsed - self.batch.synced;
        if cycles != 0 {
            self.batch.synced = elapsed;
            self.step_timers(cycles);
        }
    }

    #[inline(always)]
    pub(crate) fn step_timers(&mut self, cycles: u32) {
        self.if_ |= self.timers.step(cycles);
        if self.timers.overflows != [0; 2] {
            self.advance_direct_sound();
        }
    }

    fn advance_direct_sound(&mut self) {
        for (timer, n) in core::mem::take(&mut self.timers.overflows).into_iter().enumerate() {
            for _ in 0..n {
                let refill = self.apu.timer_overflow(timer);
                for fifo in 0..2 {
                    if refill & 1 << fifo != 0 {
                        self.dma.trigger_fifo(fifo);
                    }
                }
            }
        }
    }

    /// HLE BIOS の RegisterRamReset 用アクセサ
    pub(crate) fn ewram_mut(&mut self) -> &mut [u8] {
        &mut *self.ewram
    }

    pub(crate) fn iwram_mut(&mut self) -> &mut [u8] {
        &mut *self.iwram
    }

    /// EWRAM と IWRAM
    #[cfg(target_arch = "arm")]
    pub(crate) fn work_ram_mut(&mut self) -> (&mut [u8; EWRAM_SIZE], &mut [u8; IWRAM_SIZE]) {
        (&mut *self.ewram, &mut *self.iwram)
    }

    /// アライン済み PC からの高速命令フェッチ（Thumb 用 16bit）。ROM → IWRAM → EWRAM の順で直読。
    #[inline(always)]
    pub(crate) fn fetch16_fast(&mut self, addr: u32) -> u16 {
        let region = addr >> 24;
        if (0x08..=0x0D).contains(&region) {
            let a = addr as usize & 0x1FF_FFFF;
            if let Some(c) = self.rom.get(a..a + 2) {
                return u16::from_le_bytes([c[0], c[1]]);
            }
            return self.read_rom_oob16(addr);
        }
        if region == 0x03 {
            let a = addr as usize & (IWRAM_SIZE - 2);
            return u16::from_le_bytes([self.iwram[a], self.iwram[a + 1]]);
        }
        if region == 0x02 {
            let a = addr as usize & (EWRAM_SIZE - 2);
            return u16::from_le_bytes([self.ewram[a], self.ewram[a + 1]]);
        }
        self.read16_slow(addr)
    }

    /// アライン済み PC からの高速命令フェッチ（ARM 用 32bit）。IWRAM → ROM → EWRAM の順で直読。
    #[inline(always)]
    pub(crate) fn fetch32_fast(&mut self, addr: u32) -> u32 {
        let region = addr >> 24;
        if region == 0x03 {
            let a = addr as usize & (IWRAM_SIZE - 4);
            return u32::from_le_bytes([
                self.iwram[a],
                self.iwram[a + 1],
                self.iwram[a + 2],
                self.iwram[a + 3],
            ]);
        }
        if (0x08..=0x0D).contains(&region) {
            let a = addr as usize & 0x1FF_FFFC;
            if let Some(c) = self.rom.get(a..a + 4) {
                return u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            }
            return self.read_rom_oob32(addr);
        }
        if region == 0x02 {
            let a = addr as usize & (EWRAM_SIZE - 4);
            return u32::from_le_bytes([
                self.ewram[a],
                self.ewram[a + 1],
                self.ewram[a + 2],
                self.ewram[a + 3],
            ]);
        }
        self.read32_slow(addr)
    }

    /// キー状態を更新し、KEYCNT の条件を満たせば割り込みを要求する。
    pub fn set_keys(&mut self, keys: u16) {
        self.keys = keys & 0x3FF;
        if self.keycnt & 0x4000 != 0 {
            let mask = self.keycnt & 0x3FF;
            let hit = if self.keycnt & 0x8000 != 0 {
                self.keys & mask == mask && mask != 0 // AND: 全キー同時押し
            } else {
                self.keys & mask != 0 // OR: いずれか押下
            };
            if hit {
                self.if_ |= 0x1000;
            }
        }
    }

    #[inline]
    pub fn read8(&mut self, addr: u32) -> u8 {
        self.read8_or(addr, Self::read8_slow)
    }

    /// RAM と ROM のほかは `slow` で読む
    #[inline(always)]
    pub(crate) fn read8_or(&mut self, addr: u32, slow: impl FnOnce(&mut Self, u32) -> u8) -> u8 {
        match addr >> 24 {
            0x8..=0xD => {
                let a = addr as usize & 0x1FF_FFFF;
                if a < self.rom.len() {
                    self.rom[a]
                } else {
                    self.read_rom_oob8(addr)
                }
            }
            0x3 => self.iwram[addr as usize & (IWRAM_SIZE - 1)],
            0x2 => self.ewram[addr as usize & (EWRAM_SIZE - 1)],
            _ => slow(self, addr),
        }
    }

    /// 16MB 以下の ROM では 0x0D000000 から、それより大きければ末尾の 256 バイトに EEPROM が見える。
    fn is_eeprom(&self, addr: u32) -> bool {
        self.backup.kind() == SaveKind::Eeprom
            && addr >> 24 == 0x0D
            && (self.rom.len() <= 0x100_0000 || addr as usize & 0x1FF_FFFF >= EEPROM_TOP)
    }

    #[cold]
    fn read_rom_oob8(&self, addr: u32) -> u8 {
        // ROM 範囲外はオープンバス: アドレスの半語値が読める
        ((addr >> 1) >> ((addr & 1) * 8)) as u8
    }

    #[cold]
    pub(crate) fn read8_slow(&mut self, addr: u32) -> u8 {
        match addr >> 24 {
            0x0 => {
                let a = addr as usize;
                match &self.bios {
                    Some(b) if a < BIOS_SIZE && a < b.len() => b[a],
                    _ => 0,
                }
            }
            0x4 => {
                let half = self.io_read16(addr & !1);
                (half >> ((addr & 1) * 8)) as u8
            }
            0x5 => self.ppu.palette[addr as usize & 0x3FF],
            0x6 => self.ppu.vram[vram_index(addr)],
            0x7 => self.ppu.oam[addr as usize & 0x3FF],
            0xE | 0xF => self.backup.read(addr),
            _ => 0,
        }
    }

    #[inline]
    pub fn read16(&mut self, addr: u32) -> u16 {
        self.read16_or(addr, Self::read16_slow)
    }

    /// RAM と ROM のほかは `slow` で読む
    #[inline(always)]
    pub(crate) fn read16_or(&mut self, addr: u32, slow: impl FnOnce(&mut Self, u32) -> u16) -> u16 {
        match addr >> 24 {
            0x8..=0xD => {
                let a = addr as usize & 0x1FF_FFFE;
                // 時計のライブラリは半語で読むので、ほかの幅では判定しない
                if (0xC4..0xCA).contains(&a) {
                    return self.read_gpio(a);
                }
                if let Some(c) = self.rom.get(a..a + 2) {
                    u16::from_le_bytes([c[0], c[1]])
                } else {
                    self.read_rom_oob16(addr & !1)
                }
            }
            0x3 => {
                let a = addr as usize & (IWRAM_SIZE - 2);
                u16::from_le_bytes([self.iwram[a], self.iwram[a + 1]])
            }
            0x2 => {
                let a = addr as usize & (EWRAM_SIZE - 2);
                u16::from_le_bytes([self.ewram[a], self.ewram[a + 1]])
            }
            _ => slow(self, addr),
        }
    }

    #[cold]
    fn read_gpio(&self, a: usize) -> u16 {
        match &self.rtc {
            Some(rtc) if rtc.is_readable() => rtc.read(a),
            _ => self.rom.get(a..a + 2).map_or(0, |c| u16::from_le_bytes([c[0], c[1]])),
        }
    }

    #[cold]
    fn read_rom_oob16(&mut self, addr: u32) -> u16 {
        if self.is_eeprom(addr) {
            self.volatile_read = true;
            return self.backup.eeprom_read();
        }
        self.read8(addr) as u16 | (self.read8(addr + 1) as u16) << 8
    }

    #[cold]
    pub(crate) fn read16_slow(&mut self, raw_addr: u32) -> u16 {
        let addr = raw_addr & !1;
        match raw_addr >> 24 {
            0x0 => {
                let a = addr as usize;
                match &self.bios {
                    Some(b) if a + 2 <= BIOS_SIZE && a + 2 <= b.len() => read_le16(b, a),
                    Some(_) => self.read8(addr) as u16 | (self.read8(addr + 1) as u16) << 8,
                    None => 0,
                }
            }
            0x4 => self.io_read16(addr),
            0x5 => read_le16(&*self.ppu.palette, addr as usize & 0x3FE),
            0x6 => read_le16(&*self.ppu.vram, vram_index(addr)),
            0x7 => read_le16(&*self.ppu.oam, addr as usize & 0x3FE),
            // SRAM は 8bit バス: 1 バイトを読み 2 バイトに複製して返す
            0xE | 0xF => {
                let b = self.backup.read(raw_addr) as u16;
                b | (b << 8)
            }
            _ => 0,
        }
    }

    #[inline]
    pub fn read32(&mut self, addr: u32) -> u32 {
        self.read32_or(addr, Self::read32_slow)
    }

    /// RAM と ROM のほかは `slow` で読む
    #[inline(always)]
    pub(crate) fn read32_or(&mut self, addr: u32, slow: impl FnOnce(&mut Self, u32) -> u32) -> u32 {
        match addr >> 24 {
            0x8..=0xD => {
                let a = addr as usize & 0x1FF_FFFC;
                if let Some(c) = self.rom.get(a..a + 4) {
                    u32::from_le_bytes([c[0], c[1], c[2], c[3]])
                } else {
                    self.read_rom_oob32(addr & !3)
                }
            }
            0x3 => {
                let a = addr as usize & (IWRAM_SIZE - 4);
                u32::from_le_bytes([
                    self.iwram[a],
                    self.iwram[a + 1],
                    self.iwram[a + 2],
                    self.iwram[a + 3],
                ])
            }
            0x2 => {
                let a = addr as usize & (EWRAM_SIZE - 4);
                u32::from_le_bytes([
                    self.ewram[a],
                    self.ewram[a + 1],
                    self.ewram[a + 2],
                    self.ewram[a + 3],
                ])
            }
            _ => slow(self, addr),
        }
    }

    #[cold]
    fn read_rom_oob32(&mut self, addr: u32) -> u32 {
        self.read16(addr) as u32 | (self.read16(addr + 2) as u32) << 16
    }

    #[cold]
    pub(crate) fn read32_slow(&mut self, raw_addr: u32) -> u32 {
        let addr = raw_addr & !3;
        match raw_addr >> 24 {
            0x0 => {
                let a = addr as usize;
                match &self.bios {
                    Some(b) if a + 4 <= BIOS_SIZE && a + 4 <= b.len() => read_le32(b, a),
                    Some(_) => self.read16(addr) as u32 | (self.read16(addr + 2) as u32) << 16,
                    None => 0,
                }
            }
            0x4 => self.io_read16(addr) as u32 | (self.io_read16(addr + 2) as u32) << 16,
            0x5 => read_le32(&*self.ppu.palette, addr as usize & 0x3FC),
            0x6 => read_le32(&*self.ppu.vram, vram_index(addr)),
            0x7 => read_le32(&*self.ppu.oam, addr as usize & 0x3FC),
            // SRAM は 8bit バス: 1 バイトを読み 4 バイトに複製して返す
            0xE | 0xF => (self.backup.read(raw_addr) as u32) * 0x0101_0101,
            _ => 0,
        }
    }

    /// `addr` からの `n` 語が RAM か ROM の中で続いていれば、そのまま返す。端で折り返すときは `None`
    #[inline(always)]
    pub(crate) fn read_words(&self, addr: u32, n: u32) -> Option<&[u8]> {
        let (mem, at): (&[u8], usize) = match addr >> 24 {
            0x3 => (&self.iwram[..], addr as usize & (IWRAM_SIZE - 4)),
            0x2 => (&self.ewram[..], addr as usize & (EWRAM_SIZE - 4)),
            0x8..=0xD => (&self.rom[..], addr as usize & 0x1FF_FFFC),
            _ => return None,
        };
        mem.get(at..at + n as usize * 4)
    }

    /// 書き込む先の RAM の [`Bus::read_words`]
    #[inline(always)]
    pub(crate) fn ram_words_mut(&mut self, addr: u32, n: u32) -> Option<&mut [u8]> {
        let (mem, at): (&mut [u8], usize) = match addr >> 24 {
            0x3 => (&mut self.iwram[..], addr as usize & (IWRAM_SIZE - 4)),
            0x2 => (&mut self.ewram[..], addr as usize & (EWRAM_SIZE - 4)),
            _ => return None,
        };
        mem.get_mut(at..at + n as usize * 4)
    }

    #[inline]
    pub fn write8(&mut self, addr: u32, val: u8) {
        match addr >> 24 {
            0x3 => self.iwram[addr as usize & (IWRAM_SIZE - 1)] = val,
            0x2 => self.ewram[addr as usize & (EWRAM_SIZE - 1)] = val,
            _ => self.write8_slow(addr, val),
        }
    }

    #[cold]
    fn write8_slow(&mut self, addr: u32, val: u8) {
        match addr >> 24 {
            0x4 => {
                let shift = (addr & 1) * 8;
                self.io_write16(addr & !1, (val as u16) << shift, 0xFF << shift);
            }
            // パレット/VRAM へのバイト書き込みは半語の両バイトに複製される
            0x5 => {
                let half = val as u16 | (val as u16) << 8;
                self.ppu.write_palette16(addr as usize, half);
            }
            0x6 => {
                // OBJ タイル領域へのバイト書き込みは無視される（BG 領域のみ複製書き込み）
                let a = vram_index(addr & !1);
                let obj_start = if self.ppu.bitmap_mode() { 0x14000 } else { 0x10000 };
                if a < obj_start {
                    self.ppu.vram[a] = val;
                    self.ppu.vram[a + 1] = val;
                }
            }
            // OAM へのバイト書き込みは無視される
            0x7 => {}
            0xE | 0xF => self.backup.write(addr, val),
            _ => {}
        }
    }

    #[inline]
    pub fn write16(&mut self, addr: u32, val: u16) {
        match addr >> 24 {
            0x3 => {
                let a = addr as usize & (IWRAM_SIZE - 2);
                let b = val.to_le_bytes();
                self.iwram[a] = b[0];
                self.iwram[a + 1] = b[1];
            }
            0x2 => {
                let a = addr as usize & (EWRAM_SIZE - 2);
                let b = val.to_le_bytes();
                self.ewram[a] = b[0];
                self.ewram[a + 1] = b[1];
            }
            _ => self.write16_slow(addr, val),
        }
    }

    #[cold]
    fn write16_slow(&mut self, raw_addr: u32, val: u16) {
        let addr = raw_addr & !1;
        match raw_addr >> 24 {
            0x4 => self.io_write16(addr, val, 0xFFFF),
            0x5 => self.ppu.write_palette16(addr as usize, val),
            0x6 => write_le16(&mut *self.ppu.vram, vram_index(addr), val),
            0x7 => write_le16(&mut *self.ppu.oam, addr as usize & 0x3FE, val),
            0x8..=0xD if self.is_eeprom(addr) => self.backup.eeprom_write(val),
            0x8 => {
                if let Some(rtc) = &mut self.rtc {
                    rtc.write(addr as usize & 0xFF_FFFF, val);
                }
            }
            // SRAM は 8bit バス: raw_addr の下位 1bit で選択した 1 バイトだけを非アラインアドレスへ書く
            0xE | 0xF => self.backup.write(raw_addr, (val >> ((raw_addr & 1) * 8)) as u8),
            _ => {}
        }
    }

    #[inline]
    pub fn write32(&mut self, addr: u32, val: u32) {
        match addr >> 24 {
            0x3 => {
                let a = addr as usize & (IWRAM_SIZE - 4);
                let b = val.to_le_bytes();
                self.iwram[a] = b[0];
                self.iwram[a + 1] = b[1];
                self.iwram[a + 2] = b[2];
                self.iwram[a + 3] = b[3];
            }
            0x2 => {
                let a = addr as usize & (EWRAM_SIZE - 4);
                let b = val.to_le_bytes();
                self.ewram[a] = b[0];
                self.ewram[a + 1] = b[1];
                self.ewram[a + 2] = b[2];
                self.ewram[a + 3] = b[3];
            }
            _ => self.write32_slow(addr, val),
        }
    }

    #[cold]
    fn write32_slow(&mut self, raw_addr: u32, val: u32) {
        let addr = raw_addr & !3;
        match raw_addr >> 24 {
            0x4 => {
                self.io_write16(addr, val as u16, 0xFFFF);
                self.io_write16(addr + 2, (val >> 16) as u16, 0xFFFF);
            }
            0x5 => self.ppu.write_palette32(addr as usize, val),
            0x6 => write_le32(&mut *self.ppu.vram, vram_index(addr), val),
            0x7 => write_le32(&mut *self.ppu.oam, addr as usize & 0x3FC, val),
            // SRAM は 8bit バス: raw_addr の下位 2bit で選択した 1 バイトだけを非アラインアドレスへ書く
            0xE | 0xF => self.backup.write(raw_addr, (val >> ((raw_addr & 3) * 8)) as u8),
            0x8 => {
                self.write16_slow(addr, val as u16);
                self.write16_slow(addr + 2, (val >> 16) as u16);
            }
            _ => {}
        }
    }

    fn io_read16(&mut self, addr: u32) -> u16 {
        let off = (addr & 0x3FF) as usize;
        match off {
            0x000..=0x056 => self.ppu.read_io(off),
            0x060..=0x0AE => self.apu.read_io(off),
            0x0B0..=0x0DE => self.dma.read_io(off),
            0x100..=0x10E => {
                self.volatile_read = true;
                self.flush_timers();
                self.timers.read_io(off)
            }
            0x130 => !self.keys & 0x3FF,
            0x132 => self.keycnt,
            0x200 => self.ie,
            0x202 => self.if_,
            0x204 => self.waitcnt,
            0x208 => self.ime as u16,
            0x300 => self.postflg as u16,
            _ => 0,
        }
    }

    /// I/O レジスタは 16bit 単位が基本のため、バイトアクセスは mask で表現する。
    /// （IF への ack がバイト書き込みでも隣のバイトに波及しないようにするため）
    fn io_write16(&mut self, addr: u32, val: u16, mask: u16) {
        let off = (addr & 0x3FF) as usize;
        match off {
            0x000..=0x056 => self.ppu.write_io(off, val, mask),
            0x060..=0x0AE => self.apu.write_io(off, val, mask),
            0x0B0..=0x0DE => {
                self.dma.write_io(off, val, mask);
                if self.dma.pending_mask != 0 {
                    self.batch.stop();
                }
            }
            0x100..=0x10E => {
                self.flush_timers();
                self.timers.write_io(off, val, mask);
                self.batch.stop();
            }
            0x132 => self.keycnt = self.keycnt & !mask | val & mask,
            0x200 => {
                self.ie = (self.ie & !mask | val & mask) & 0x3FFF;
                self.batch.stop();
            }
            // IF は書いたビットをクリア（acknowledge）
            0x202 => {
                self.if_ &= !(val & mask);
                self.batch.stop();
            }
            0x204 => {
                self.waitcnt = self.waitcnt & !mask | val & mask;
                self.timing = Timing::new(self.waitcnt);
                self.batch.stop();
            }
            0x208 => {
                if mask & 0x00FF != 0 {
                    self.ime = val & 1 != 0;
                    self.batch.stop();
                }
            }
            0x300 => {
                if mask & 0x00FF != 0 {
                    self.postflg = val as u8 & 1;
                }
                // HALTCNT (0x301): bit7=0 Halt / 1 Stop。Stop も Halt として扱う
                if mask & 0xFF00 != 0 {
                    self.halt_request = true;
                    self.batch.stop();
                }
            }
            _ => {}
        }
    }

    /// vblank/hblank イベントで該当タイミングの DMA チャンネルを起動する。
    #[inline]
    pub fn dma_trigger(&mut self, timing: u16) {
        self.dma.trigger(timing);
    }

    /// pending になっている DMA を優先度順にすべて実行する。
    #[inline(always)]
    pub fn dma_service(&mut self) {
        if self.dma.pending_mask != 0 {
            self.dma_service_slow();
        }
    }

    #[cold]
    fn dma_service_slow(&mut self) {
        // 転送中のバスアクセスと DMA レジスタの二重借用を避けるため、
        // チャンネル状態をコピーして実行し、結果を書き戻す
        while let Some(idx) = self.dma.next_pending() {
            self.dma.clear_pending(idx);
            let mut ch = self.dma.ch[idx];
            let ctrl = ch.cnt;
            let fifo = ch.is_fifo(idx);
            if fifo {
                ch.remaining = 4;
            }
            let unit: u32 = if fifo || ctrl & 0x0400 != 0 { 4 } else { 2 };
            let dst_step = if fifo { 0 } else { step_of((ctrl >> 5) & 3, unit) };
            let src_step = step_of((ctrl >> 7) & 3, unit);
            let mut src = ch.src & !(unit - 1);
            let mut dst = ch.dst & !(unit - 1);
            self.dma_stall += self.timing.dma(unit, src, dst, ch.remaining);
            let bytes = ch.remaining as usize * unit as usize;
            if self.is_eeprom(dst) {
                self.backup.eeprom_begin(ch.remaining);
            }

            if src_step == unit as i32
                && dst_step == unit as i32
                && bytes >= 8
                && self.try_dma_bulk_copy(src, dst, bytes)
            {
                src = src.wrapping_add(bytes as u32);
                dst = dst.wrapping_add(bytes as u32);
                ch.latch = if unit == 4 { self.read32(src - 4) } else { self.read16(src - 2) as u32 * 0x1_0001 };
            } else if fifo && matches!(dst, 0x0400_00A0 | 0x0400_00A4) {
                for _ in 0..ch.remaining {
                    if is_dma_readable(src) {
                        ch.latch = self.read32(src);
                    }
                    self.apu.push_fifo((dst >> 2 & 1) as usize, ch.latch);
                    src = src.wrapping_add_signed(src_step);
                }
            } else if unit == 4 {
                for _ in 0..ch.remaining {
                    if is_dma_readable(src) {
                        ch.latch = self.read32(src);
                    }
                    self.write32(dst, ch.latch);
                    src = src.wrapping_add_signed(src_step);
                    dst = dst.wrapping_add_signed(dst_step);
                }
            } else {
                for _ in 0..ch.remaining {
                    if is_dma_readable(src) {
                        ch.latch = self.read16(src) as u32 * 0x1_0001;
                    }
                    self.write16(dst, (ch.latch >> (8 * (dst & 2))) as u16);
                    src = src.wrapping_add_signed(src_step);
                    dst = dst.wrapping_add_signed(dst_step);
                }
            }
            ch.src = src;
            ch.dst = dst;
            if ctrl & 0x4000 != 0 {
                self.if_ |= 0x100 << idx;
            }
            let timing = (ctrl >> 12) & 3;
            if ctrl & 0x0200 != 0 && timing != 0 {
                // リピート: カウントを再ロードし、dst モード 3 なら宛先も再ロード
                ch.remaining = Dma::count_of(idx, ch.count);
                if (ctrl >> 5) & 3 == 3 {
                    ch.dst = ch.dad;
                }
            } else {
                ch.cnt &= !0x8000;
            }
            self.dma.ch[idx] = ch;
        }
    }

    /// 異領域間の連続インクリメント DMA 転送を `copy_from_slice` で一括実行する。
    /// 領域またぎ・ミラーまたぎ・同一領域コピーの場合は false を返して通常ループへ委譲する。
    fn try_dma_bulk_copy(&mut self, src: u32, dst: u32, bytes: usize) -> bool {
        fn copy_slices(src: &[u8], s_off: usize, dst: &mut [u8], d_off: usize, bytes: usize) -> bool {
            let (Some(s), Some(d)) = (src.get(s_off..s_off + bytes), dst.get_mut(d_off..d_off + bytes)) else {
                return false;
            };
            d.copy_from_slice(s);
            true
        }
        fn vram_range(dst: u32, bytes: usize) -> Option<usize> {
            let raw = dst as usize & 0x1_FFFF;
            let off = if raw < 0x1_8000 { raw } else { raw - 0x8000 };
            (off + bytes <= 0x1_8000).then_some(off)
        }

        let src_reg = src >> 24;
        let dst_reg = dst >> 24;
        let ok = match (src_reg, dst_reg) {
            (0x8..=0xD, 0x2) => copy_slices(
                &self.rom[..],
                src as usize & 0x1FF_FFFF,
                &mut *self.ewram,
                dst as usize & (EWRAM_SIZE - 1),
                bytes,
            ),
            (0x8..=0xD, 0x3) => copy_slices(
                &self.rom[..],
                src as usize & 0x1FF_FFFF,
                &mut *self.iwram,
                dst as usize & (IWRAM_SIZE - 1),
                bytes,
            ),
            (0x8..=0xD, 0x5) => copy_slices(
                &self.rom[..],
                src as usize & 0x1FF_FFFF,
                &mut *self.ppu.palette,
                dst as usize & 0x3FF,
                bytes,
            ),
            (0x8..=0xD, 0x6) => vram_range(dst, bytes).is_some_and(|off| {
                copy_slices(&self.rom[..], src as usize & 0x1FF_FFFF, &mut *self.ppu.vram, off, bytes)
            }),
            (0x8..=0xD, 0x7) => copy_slices(
                &self.rom[..],
                src as usize & 0x1FF_FFFF,
                &mut *self.ppu.oam,
                dst as usize & 0x3FF,
                bytes,
            ),
            (0x2, 0x3) => copy_slices(
                &*self.ewram,
                src as usize & (EWRAM_SIZE - 1),
                &mut *self.iwram,
                dst as usize & (IWRAM_SIZE - 1),
                bytes,
            ),
            (0x2, 0x5) => copy_slices(
                &*self.ewram,
                src as usize & (EWRAM_SIZE - 1),
                &mut *self.ppu.palette,
                dst as usize & 0x3FF,
                bytes,
            ),
            (0x2, 0x6) => vram_range(dst, bytes).is_some_and(|off| {
                copy_slices(&*self.ewram, src as usize & (EWRAM_SIZE - 1), &mut *self.ppu.vram, off, bytes)
            }),
            (0x2, 0x7) => copy_slices(
                &*self.ewram,
                src as usize & (EWRAM_SIZE - 1),
                &mut *self.ppu.oam,
                dst as usize & 0x3FF,
                bytes,
            ),
            (0x3, 0x2) => copy_slices(
                &*self.iwram,
                src as usize & (IWRAM_SIZE - 1),
                &mut *self.ewram,
                dst as usize & (EWRAM_SIZE - 1),
                bytes,
            ),
            (0x3, 0x5) => copy_slices(
                &*self.iwram,
                src as usize & (IWRAM_SIZE - 1),
                &mut *self.ppu.palette,
                dst as usize & 0x3FF,
                bytes,
            ),
            (0x3, 0x6) => vram_range(dst, bytes).is_some_and(|off| {
                copy_slices(&*self.iwram, src as usize & (IWRAM_SIZE - 1), &mut *self.ppu.vram, off, bytes)
            }),
            (0x3, 0x7) => copy_slices(
                &*self.iwram,
                src as usize & (IWRAM_SIZE - 1),
                &mut *self.ppu.oam,
                dst as usize & 0x3FF,
                bytes,
            ),
            _ => false,
        };
        if ok && dst_reg == 0x5 {
            self.ppu.sync_palette_cache();
        }
        ok
    }
}

/// DMA は、BIOS と何もつながっていない番地を読めない
fn is_dma_readable(addr: u32) -> bool {
    (0x0200_0000..0x1000_0000).contains(&addr)
}

/// DMA のアドレス増分 (0:inc 1:dec 2:fixed 3:inc-reload)
fn step_of(mode: u16, unit: u32) -> i32 {
    match mode {
        1 => -(unit as i32),
        2 => 0,
        _ => unit as i32,
    }
}

/// VRAM は 128KB 空間に 96KB が「64K+32K+32K(後半 32K は前半 32K のミラー)」で載る
#[inline(always)]
fn vram_index(addr: u32) -> usize {
    let a = addr as usize & 0x1_FFFF;
    if a >= 0x1_8000 { a - 0x8000 } else { a }
}

#[cfg(all(test, feature = "alloc"))]
mod tests {
    use crate::gba::Gba;
    use crate::test_util::{IWRAM, setup};

    const EWRAM: u32 = 0x0200_0000;

    #[test]
    fn keypad_input() {
        let mut gba = setup(&[]);
        gba.set_keys(0x0001); // A 押下
        assert_eq!(gba.bus.read16(0x0400_0130), 0x3FE);
    }

    #[test]
    fn bus_native_width_mirrors_alignment_and_special_writes() {
        // 0x202 バイト長にすることで 0x0800_0200 の read32 が ROM 末尾をまたぐ境界ケースを検証
        let rom: Vec<u8> = (0..0x202u32).map(|i| (i * 37 + 13) as u8).collect();
        let mut gba = Gba::new(rom, None);

        // 1. EWRAM / IWRAM の 8/16/32bit 読み書き・非アライン切り下げ・ミラー確認
        gba.bus.write32(EWRAM + 0x3_FFFC, 0x1122_3344);
        assert_eq!(gba.bus.read32(EWRAM + 0x3_FFFC), 0x1122_3344);
        assert_eq!(gba.bus.read32(EWRAM + 0x3_FFFF), 0x1122_3344); // align & !3
        assert_eq!(gba.bus.read32(EWRAM + 0x7_FFFC), 0x1122_3344); // 256KB ミラー
        assert_eq!(gba.bus.read16(EWRAM + 0x3_FFFD), 0x3344); // align & !1
        assert_eq!(gba.bus.read16(EWRAM + 0x3_FFFE), 0x1122);
        assert_eq!(gba.bus.read8(EWRAM + 0x3_FFFD), 0x33);

        gba.bus.write32(IWRAM + 0x7FFC, 0xAABB_CCDD);
        assert_eq!(gba.bus.read32(IWRAM + 0xFFFC), 0xAABB_CCDD); // 32KB ミラー
        gba.bus.write16(IWRAM + 0x7FFD, 0x1234); // 切り下げ -> 0x7FFC
        assert_eq!(gba.bus.read32(IWRAM + 0x7FFC), 0xAABB_1234);

        // 2. Palette バイト書き込み複製 & 16/32bit
        gba.bus.write8(0x0500_0005, 0x5A);
        assert_eq!(gba.bus.read16(0x0500_0004), 0x5A5A);
        gba.bus.write32(0x0500_0400, 0xDEAD_BEEF); // 1KB ミラー -> 0x0000
        assert_eq!(gba.bus.read32(0x0500_0000), 0xDEAD_BEEF);

        // 3. VRAM 64K+32K+32K ミラー & バイト書き込み境界 (タイル vs ビットマップ)
        gba.bus.write16(0x0400_0000, 0x0000); // Mode 0 (OBJ start = 0x10000)
        gba.bus.write8(0x0600_FFFE, 0x77);
        assert_eq!(gba.bus.read16(0x0600_FFFE), 0x7777);
        gba.bus.write16(0x0601_0000, 0x1234);
        gba.bus.write8(0x0601_0000, 0x99); // OBJ 領域はバイト書込無視
        assert_eq!(gba.bus.read16(0x0601_0000), 0x1234);
        assert_eq!(gba.bus.read16(0x0601_8000), 0x1234); // 後半 32KB ミラー

        gba.bus.write16(0x0400_0000, 0x0003); // Mode 3 (OBJ start = 0x14000)
        gba.bus.write8(0x0601_2001, 0xAB);
        assert_eq!(gba.bus.read16(0x0601_2000), 0xABAB);
        gba.bus.write16(0x0601_4000, 0x5678);
        gba.bus.write8(0x0601_4000, 0xCD); // OBJ 領域無視
        assert_eq!(gba.bus.read16(0x0601_4000), 0x5678);

        // 4. OAM バイト書き込み無視 & 16/32bit 書込 & ミラー
        gba.bus.write32(0x0700_0000, 0x1357_2468);
        gba.bus.write8(0x0700_0000, 0xFF);
        assert_eq!(gba.bus.read32(0x0700_0400), 0x1357_2468);

        // 5. ROM 通常読出 & 範囲外オープンバス (8/16/32bit)
        let r0 = gba.bus.read32(0x0800_0004);
        assert_eq!(
            r0,
            u32::from_le_bytes([
                gba.bus.rom[4],
                gba.bus.rom[5],
                gba.bus.rom[6],
                gba.bus.rom[7]
            ])
        );
        // 0x0800_0204 は完全範囲外 (rom.len() == 0x202)
        // addr >> 1 = 0x0400_0102 -> low halfword = 0x0102, +2 -> 0x0103
        assert_eq!(gba.bus.read16(0x0800_0204), 0x0102);
        assert_eq!(gba.bus.read32(0x0800_0204), 0x0103_0102);
        // 境界またぎ: 0x0800_0200 (rom 内 2B [0x200..0x202] + 範囲外 2B [0x202 -> halfword 0x0101])
        let b0 = gba.bus.rom[0x200] as u32;
        let b1 = gba.bus.rom[0x201] as u32;
        assert_eq!(gba.bus.read32(0x0800_0200), b0 | (b1 << 8) | (0x0101 << 16));

        // 6. SRAM 8bit バス (16/32bit 読出は 1 バイト複製、16/32bit 書込は回転した 1 バイトのみ) & dirty フラグ
        assert!(!gba.bus.backup.dirty);
        gba.bus.write32(0x0E00_0010, 0x0102_0304);
        assert!(gba.bus.backup.dirty);
        assert_eq!(gba.bus.read8(0x0E01_0010), 0x04);
        assert_eq!(gba.bus.read8(0x0E01_0011), 0xFF);
        assert_eq!(gba.bus.read16(0x0E01_0010), 0x0404);
        assert_eq!(gba.bus.read32(0x0E01_0010), 0x0404_0404);
        gba.bus.write32(0x0E00_0011, 0x0102_0304);
        assert_eq!(gba.bus.read8(0x0E00_0011), 0x03);
        gba.bus.write16(0x0E00_0013, 0xAABB);
        assert_eq!(gba.bus.read8(0x0E00_0013), 0xAA);
    }

    #[test]
    fn keypad_irq_conditions() {
        // (KEYCNT, キー, 割り込みが来るか)
        for (cnt, keys, hit) in [
            (0x4003, 0x001, true),  // どちらか
            (0x4003, 0x004, false),
            (0xC003, 0x001, false), // 両方
            (0xC003, 0x007, true),
            (0x0003, 0x003, false), // 無効
        ] {
            let mut gba = setup(&[]);
            gba.bus.write16(0x0400_0132, cnt);
            gba.set_keys(keys);
            assert_eq!(gba.bus.if_ == 0x1000, hit, "{cnt:04X} {keys:03X}");
        }
    }

    #[test]
    fn if_clears_only_written_bits() {
        let mut gba = setup(&[]);
        gba.bus.if_ = 0x3FFF;
        gba.bus.write16(0x0400_0202, 0x0101);
        assert_eq!(gba.bus.read16(0x0400_0202), 0x3EFE);
        gba.bus.write8(0x0400_0203, 0xFF);
        assert_eq!(gba.bus.read16(0x0400_0202), 0x00FE);
    }
}
