use core::cell::UnsafeCell;
use core::mem::MaybeUninit;

use bsp::hal::gpio::Port;
use bsp::pins::t41::{
    P0, P1, P5, P6, P7, P10, P12, P14, P15, P16, P17, P18, P19, P20, P21, P22, P23, P24, P25,
    P33, P34, P35, P36, P37, P38, P39, P40, P41,
};
use bsp::ral::{self, gpio::{GPIO1, GPIO2, GPIO4}};
use cortex_m::asm;
use gb_core::platform::CartridgeBus;
use teensy4_bsp as bsp;

/// 実 GB カートリッジ GPIO バスドライバ。
///
/// # ピン割り当て (Teensy 4.1, PCB 最適化版)
///
/// | 信号    | Teensy ピン | GPIO ポート / ビット | 備考 |
/// |--------|------------|-------------------|-----|
/// | D0-D7  | 14,15,40,41,17,16,22,23 | GPIO1[18-25] | 右側連続 8bit・高速読出 |
/// | A0-A8  | 0,1,5,6,7,10,12,24,25   | GPIO1/2/4    | 左側上→下の単調配置 (P10/P12 は LPSPI4 から解放) |
/// | A9-A15 | 21,20,19,18,39,38,33    | GPIO1/4      | 右側上→下の単調配置 (A15=P33 は SAI2_MCLK 初期化後に GPIO 復帰) |
/// | /RD    | 34         | GPIO2[29]         | 右側下端 R23。U2 データバンクの DIR にも直結 |
/// | /WR    | 35         | GPIO2[28]         | 右側下端 R22 |
/// | /CS    | 36         | GPIO2[18]         | 右側下端 R21。0xA000-0xBFFF (外部 RAM) でアサート |
/// | /RESET | 37         | GPIO2[19]         | 右側下端 R20。初期化時に L→H パルスで MBC を初期化 |
///
/// # 配線の注意
///
/// - GB カートリッジは 5V 系。SN74LVC16T245 を 2 個使い、全信号を
///   VCCA=3.3V/VCCB=5V でレベル変換する (docs/real_cart_wiring.md)。
/// - A15 を省略すると MBC が外部 RAM アクセスを ROM 域 (レジスタ書き込み・ROM 選択) と
///   誤認するため、A15 は必須。
/// - CLK / AUDIO_IN は未接続でよい。
/// OCRAM2 (.uninit, 512KB) に置く実カート ROM キャッシュ。
/// 26 スロット × (16KB データ + 2KB 有効ビットマップ) = 468KB。
/// 外部 RAM (0xA000-0xBFFF) や RTC はキャッシュせず常に実カートへ直接アクセスする。
const BANK_SIZE: usize = 0x4000;
const VALID_WORDS: usize = BANK_SIZE / 32; // 512 u32 = 2KB / スロット
const CACHE_SLOTS: usize = 26;
const BANK_NONE: u16 = 0xFFFF;

struct RomCache {
    data: [[u8; BANK_SIZE]; CACHE_SLOTS],
    valid: [[u32; VALID_WORDS]; CACHE_SLOTS],
}

struct RomCacheCell(UnsafeCell<MaybeUninit<RomCache>>);
unsafe impl Sync for RomCacheCell {}

#[unsafe(link_section = ".uninit")]
static ROM_CACHE: RomCacheCell = RomCacheCell(UnsafeCell::new(MaybeUninit::uninit()));

#[derive(Clone, Copy, PartialEq, Eq)]
enum MbcKind {
    RomOnly,
    Mbc1,
    Mbc2,
    Mbc3,
    Mbc5,
    Unknown,
}

pub struct GpioCart {
    gpio1: GPIO1,
    gpio2: GPIO2,
    gpio4: GPIO4,
    mbc: MbcKind,
    rom_bank_mask: u16,
    mbc1_lo: u8,
    mbc1_hi: u8,
    mbc1_mode: u8,
    rom0_bank: u16,
    romx_bank: u16,
    slot_bank: [u16; CACHE_SLOTS],
    cur_slot0: usize,
    cur_slotx: usize,
    next_evict: usize,
}

/// 信号名で束ねたカートリッジ用ピン。
pub struct CartPins {
    pub d0: P14,
    pub d1: P15,
    pub d2: P40,
    pub d3: P41,
    pub d4: P17,
    pub d5: P16,
    pub d6: P22,
    pub d7: P23,
    pub a0: P0,
    pub a1: P1,
    pub a2: P5,
    pub a3: P6,
    pub a4: P7,
    pub a5: P10,
    pub a6: P12,
    pub a7: P24,
    pub a8: P25,
    pub a9: P21,
    pub a10: P20,
    pub a11: P19,
    pub a12: P18,
    pub a13: P39,
    pub a14: P38,
    pub a15: P33,
    pub n_rd: P34,
    pub n_wr: P35,
    pub n_cs: P36,
    pub n_reset: P37,
}

const DATA_SHIFT: u32 = 18;
const DATA_MASK: u32 = 0xFF << DATA_SHIFT;

/// A0-A15 各ビットの (GPIO ポート番号, ビット位置) 対応表。
/// PCB 配線最適化でアドレス順を入れ替える際は、この表と `CartPins` だけ更新すれば
/// マスクと LUT がコンパイル時に自動再生成される。
const ADDR_MAP: [(u8, u32); 16] = [
    (1, 3),  // A0  = P0  (L2,  GPIO_AD_B0_03)
    (1, 2),  // A1  = P1  (L3,  GPIO_AD_B0_02)
    (4, 8),  // A2  = P5  (L7,  GPIO_EMC_08)
    (2, 10), // A3  = P6  (L8,  GPIO_B0_10)
    (2, 17), // A4  = P7  (L9,  GPIO_B1_01)
    (2, 0),  // A5  = P10 (L12, GPIO_B0_00)
    (2, 1),  // A6  = P12 (L14, GPIO_B0_01)
    (1, 12), // A7  = P24 (L16, GPIO_AD_B0_12)
    (1, 13), // A8  = P25 (L17, GPIO_AD_B0_13)
    (1, 27), // A9  = P21 (R6,  GPIO_AD_B1_11)
    (1, 26), // A10 = P20 (R7,  GPIO_AD_B1_10)
    (1, 16), // A11 = P19 (R8,  GPIO_AD_B1_00)
    (1, 17), // A12 = P18 (R9,  GPIO_AD_B1_01)
    (1, 29), // A13 = P39 (R18, GPIO_AD_B1_13)
    (1, 28), // A14 = P38 (R19, GPIO_AD_B1_12)
    (4, 7),  // A15 = P33 (R24, GPIO_EMC_07)
];

const fn port_mask(port: u8) -> u32 {
    let mut mask = 0;
    let mut i = 0;
    while i < 16 {
        if ADDR_MAP[i].0 == port {
            mask |= 1 << ADDR_MAP[i].1;
        }
        i += 1;
    }
    mask
}

const fn build_byte_lut(port: u8, shift: usize) -> [u32; 256] {
    let mut lut = [0u32; 256];
    let mut byte = 0usize;
    while byte < 256 {
        let mut bits = 0u32;
        let mut bit = 0usize;
        while bit < 8 {
            if (byte & (1 << bit)) != 0 {
                let (p, gpio_bit) = ADDR_MAP[shift + bit];
                if p == port {
                    bits |= 1 << gpio_bit;
                }
            }
            bit += 1;
        }
        lut[byte] = bits;
        byte += 1;
    }
    lut
}

const GPIO1_ADDR_MASK: u32 = port_mask(1);
const GPIO2_ADDR_MASK: u32 = port_mask(2);
const GPIO4_ADDR_MASK: u32 = port_mask(4);

static G1_LO_LUT: [u32; 256] = build_byte_lut(1, 0);
static G1_HI_LUT: [u32; 256] = build_byte_lut(1, 8);
static G2_LO_LUT: [u32; 256] = build_byte_lut(2, 0);
static G2_HI_LUT: [u32; 256] = build_byte_lut(2, 8);
static G4_LO_LUT: [u32; 256] = build_byte_lut(4, 0);
static G4_HI_LUT: [u32; 256] = build_byte_lut(4, 8);

// 制御 4 線はすべて GPIO2 (右側下端 R20-R23 連続)。
const N_RD: u32 = 1 << 29;    // P34 (GPIO_B1_13)
const N_WR: u32 = 1 << 28;    // P35 (GPIO_B1_12)
const N_CS: u32 = 1 << 18;    // P36 (GPIO_B1_02)
const N_RESET: u32 = 1 << 19; // P37 (GPIO_B1_03)

/// /RD または /WR をアサートしてからデータが確定するまでの待ち (≈300ns @600MHz)。
/// ROM のアクセスタイム (150ns 前後) ぎりぎりには詰めていない: 245 を往復する伝搬遅延と
/// MBC のデコード遅延の分を見込んだ余裕値。実機で詰めるなら負荷 % を見ながら縮める。
const ACCESS_DELAY: u32 = 180;

/// アドレス・データ・/CS 確定後、/RD・/WR を下げる前のセットアップ待ち (≈50ns @600MHz)。
/// ROM キャッシュヒット時は実バスを叩かないため、連続アクセス時のセットアップ余裕を確保しても
/// 定常時の CPU 負荷にはほぼ影響しない。
const SETUP_DELAY: u32 = 30;

/// /WR 立ち上がり（MBC / SRAM のラッチエッジ）後に /CS・データ出力を解放するまでのホールド待ち (≈100ns @600MHz)。
/// 245 経由のスキューで /WR より先にデータピンが Hi-Z へ浮くのを防ぐ。
const WRITE_HOLD_DELAY: u32 = 60;

/// /RD 立ち上がり後、次のバスアクセス（/CS 解除・245 の DIR 切替）までのリカバリ待ち (≈50ns @600MHz)。
const READ_RECOVERY_DELAY: u32 = 30;

/// /RESET の L 保持時間と解除後の安定待ち (1ms @600MHz)。
const RESET_DELAY: u32 = 600_000;

/// `mask` 内のビットを `bits` の値にする。DR の read-modify-write を避け、
/// 同じポートの他のピン (ディスプレイ DC、ボタン走査線) を割り込みと競合させない。
macro_rules! put_bits {
    ($gpio:expr, $mask:expr, $bits:expr) => {{
        ral::write_reg!(ral::gpio, $gpio, DR_CLEAR, $mask & !$bits);
        ral::write_reg!(ral::gpio, $gpio, DR_SET, $bits);
    }};
}

impl GpioCart {
    /// ピンを GPIO に設定し、カートリッジにリセットパルスを与える。
    ///
    /// `pins.a15` (p33) は SAI2 の MCLK にも割り当てられているため、
    /// オーディオ初期化 **後** に呼んで GPIO へ切り替え直すこと。
    pub fn new(
        gpio1: &mut Port<1>,
        gpio2: &mut Port<2>,
        gpio4: &mut Port<4>,
        pins: CartPins,
    ) -> Self {
        // Safety: 以後このドライバは DR_SET/DR_CLEAR/GDIR/PSR の担当ビットしか触らない。
        let mut cart = unsafe {
            Self {
                gpio1: GPIO1::instance(),
                gpio2: GPIO2::instance(),
                gpio4: GPIO4::instance(),
                mbc: MbcKind::Unknown,
                rom_bank_mask: 0x01,
                mbc1_lo: 1,
                mbc1_hi: 0,
                mbc1_mode: 0,
                rom0_bank: 0,
                romx_bank: 1,
                slot_bank: [BANK_NONE; CACHE_SLOTS],
                cur_slot0: 0,
                cur_slotx: 1,
                next_evict: 1,
            }
        };

        // 出力へ切り替えた瞬間に制御線が L (アサート) で出ないよう、先に H を書いておく。
        // /RESET だけはここで L にしてリセットを開始する。
        ral::write_reg!(ral::gpio, cart.gpio2, DR_SET, N_RD | N_WR | N_CS);
        ral::write_reg!(ral::gpio, cart.gpio2, DR_CLEAR, N_RESET);

        // output()/input() は IOMUXC を GPIO モードに設定する。戻り値のハンドルは
        // 保持しない (以後はビットマスクでまとめて操作する)。
        let CartPins {
            d0, d1, d2, d3, d4, d5, d6, d7,
            a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15,
            n_rd, n_wr, n_cs, n_reset,
        } = pins;
        gpio1.input(d0);
        gpio1.input(d1);
        gpio1.input(d2);
        gpio1.input(d3);
        gpio1.input(d4);
        gpio1.input(d5);
        gpio1.input(d6);
        gpio1.input(d7);
        gpio1.output(a0);
        gpio1.output(a1);
        gpio4.output(a2);
        gpio2.output(a3);
        gpio2.output(a4);
        gpio2.output(a5);
        gpio2.output(a6);
        gpio1.output(a7);
        gpio1.output(a8);
        gpio1.output(a9);
        gpio1.output(a10);
        gpio1.output(a11);
        gpio1.output(a12);
        gpio1.output(a13);
        gpio1.output(a14);
        gpio4.output(a15);
        gpio2.output(n_rd);
        gpio2.output(n_wr);
        gpio2.output(n_cs);
        gpio2.output(n_reset);

        asm::delay(RESET_DELAY);
        ral::write_reg!(ral::gpio, cart.gpio2, DR_SET, N_RESET);
        asm::delay(RESET_DELAY);

        cart.init_rom_cache();
        cart
    }

    /// カートリッジヘッダから MBC 種別と ROM サイズを読み、OCRAM キャッシュを初期化する。
    fn init_rom_cache(&mut self) {
        let cart_type = self.raw_read_verified(0x0147);
        let rom_size = self.raw_read_verified(0x0148);
        self.mbc = match cart_type {
            0x00 => MbcKind::RomOnly,
            0x01..=0x03 => MbcKind::Mbc1,
            0x05..=0x06 => MbcKind::Mbc2,
            0x0F..=0x13 => MbcKind::Mbc3,
            0x19..=0x1E => MbcKind::Mbc5,
            _ => MbcKind::Unknown,
        };
        if rom_size > 8 {
            // 未挿入・読取異常時はキャッシュ無効化 (直読にフォールバック)
            self.mbc = MbcKind::Unknown;
            return;
        }
        let num_banks = 2u16 << rom_size; // 2..=512
        self.rom_bank_mask = num_banks - 1;
        self.rom0_bank = 0;
        self.romx_bank = 1 & self.rom_bank_mask;
        self.slot_bank = [BANK_NONE; CACHE_SLOTS];
        self.slot_bank[0] = 0;
        self.slot_bank[1] = self.romx_bank;
        self.cur_slot0 = 0;
        self.cur_slotx = if self.romx_bank == 0 { 0 } else { 1 };
        self.next_evict = 2;

        // Safety: GpioCart は単一インスタンス・メインスレッド専用。valid ビットマップのみ 0 初期化。
        unsafe {
            let cache = (*ROM_CACHE.0.get()).as_mut_ptr();
            core::ptr::write_bytes((*cache).valid.as_mut_ptr(), 0, CACHE_SLOTS);
        }
    }

    #[inline(always)]
    fn slot_for_bank(&mut self, bank: u16) -> usize {
        if bank == 0 {
            return 0;
        }
        for i in 1..CACHE_SLOTS {
            if self.slot_bank[i] == bank {
                return i;
            }
        }
        let mut evict = self.next_evict;
        // 現在アクティブな ROM0/ROMX スロットは絶対に追い出さない (MBC1 大容量モード対策)
        for _ in 0..2 {
            if evict == self.cur_slot0 || evict == self.cur_slotx {
                evict += 1;
                if evict >= CACHE_SLOTS {
                    evict = 1;
                }
            }
        }
        self.next_evict = if evict + 1 >= CACHE_SLOTS { 1 } else { evict + 1 };
        self.slot_bank[evict] = bank;
        unsafe {
            let cache = (*ROM_CACHE.0.get()).as_mut_ptr();
            core::ptr::write_bytes((*cache).valid[evict].as_mut_ptr(), 0, VALID_WORDS);
        }
        evict
    }

    #[inline(always)]
    fn update_mbc_bank(&mut self, addr: u16, val: u8) {
        let prev0 = self.rom0_bank;
        let prevx = self.romx_bank;
        match self.mbc {
            MbcKind::RomOnly | MbcKind::Unknown => return,
            MbcKind::Mbc1 => match addr {
                0x2000..=0x3FFF => {
                    let lo = val & 0x1F;
                    self.mbc1_lo = if lo == 0 { 1 } else { lo };
                }
                0x4000..=0x5FFF => {
                    self.mbc1_hi = val & 0x03;
                }
                0x6000..=0x7FFF => {
                    self.mbc1_mode = val & 0x01;
                }
                _ => return,
            },
            MbcKind::Mbc2 => {
                if addr < 0x4000 && (addr & 0x0100) != 0 {
                    let b = val & 0x0F;
                    self.romx_bank = (if b == 0 { 1 } else { b }) as u16 & self.rom_bank_mask;
                } else {
                    return;
                }
            }
            MbcKind::Mbc3 => {
                if (0x2000..=0x3FFF).contains(&addr) {
                    let b = val & 0x7F;
                    self.romx_bank = (if b == 0 { 1 } else { b }) as u16 & self.rom_bank_mask;
                } else {
                    return;
                }
            }
            MbcKind::Mbc5 => match addr {
                0x2000..=0x2FFF => {
                    self.romx_bank = ((self.romx_bank & 0x100) | val as u16) & self.rom_bank_mask;
                }
                0x3000..=0x3FFF => {
                    self.romx_bank =
                        ((self.romx_bank & 0x0FF) | (((val & 1) as u16) << 8)) & self.rom_bank_mask;
                }
                _ => return,
            },
        }
        if self.mbc == MbcKind::Mbc1 {
            let hi = (self.mbc1_hi as u16) << 5;
            self.rom0_bank = if self.mbc1_mode != 0 {
                hi & self.rom_bank_mask
            } else {
                0
            };
            self.romx_bank = (hi | self.mbc1_lo as u16) & self.rom_bank_mask;
        }
        if self.rom0_bank != prev0 {
            self.cur_slot0 = self.slot_for_bank(self.rom0_bank);
        }
        if self.romx_bank != prevx {
            self.cur_slotx = self.slot_for_bank(self.romx_bank);
        }
    }

    #[inline(always)]
    fn raw_read(&self, addr: u16) -> u8 {
        self.set_address(addr);
        self.select_ram(addr, true);
        asm::delay(SETUP_DELAY);

        // /RD=L で 245 の DIR が Cart→Teensy に切り替わる。データピンは常時入力なので衝突しない。
        ral::write_reg!(ral::gpio, self.gpio2, DR_CLEAR, N_RD);
        asm::delay(ACCESS_DELAY);
        let val = (ral::read_reg!(ral::gpio, self.gpio1, PSR) >> DATA_SHIFT) as u8;
        ral::write_reg!(ral::gpio, self.gpio2, DR_SET, N_RD);
        asm::delay(READ_RECOVERY_DELAY);

        self.select_ram(addr, false);
        val
    }

    /// コールドミス時（キャッシュへ永続格納する前）の 2 回一致読み出し。
    /// ブレッドボードの瞬間的な接触ノイズで壊れた 1 バイトがキャッシュに固定されるのを防ぐ。
    #[inline(never)]
    fn raw_read_verified(&self, addr: u16) -> u8 {
        let mut prev = self.raw_read(addr);
        for _ in 0..4 {
            let cur = self.raw_read(addr);
            if cur == prev {
                return cur;
            }
            prev = cur;
        }
        prev
    }

    #[inline(always)]
    fn set_address(&self, addr: u16) {
        let lo = (addr & 0xFF) as usize;
        let hi = (addr >> 8) as usize;
        put_bits!(self.gpio1, GPIO1_ADDR_MASK, G1_LO_LUT[lo] | G1_HI_LUT[hi]);
        put_bits!(self.gpio2, GPIO2_ADDR_MASK, G2_LO_LUT[lo] | G2_HI_LUT[hi]);
        put_bits!(self.gpio4, GPIO4_ADDR_MASK, G4_LO_LUT[lo] | G4_HI_LUT[hi]);
    }

    /// 外部 RAM 域 (0xA000-0xBFFF) のアクセス中だけ /CS をアサートする (実機 GB と同じ)。
    #[inline(always)]
    fn select_ram(&self, addr: u16, assert: bool) {
        if addr >= 0xA000 {
            if assert {
                ral::write_reg!(ral::gpio, self.gpio2, DR_CLEAR, N_CS);
            } else {
                ral::write_reg!(ral::gpio, self.gpio2, DR_SET, N_CS);
            }
        }
    }
}

impl CartridgeBus for GpioCart {
    #[inline(always)]
    fn read(&self, addr: u16) -> u8 {
        if addr < 0x8000 && self.mbc != MbcKind::Unknown {
            let (slot, off) = if addr < 0x4000 {
                (self.cur_slot0, addr as usize)
            } else {
                (self.cur_slotx, (addr - 0x4000) as usize)
            };
            let word = off >> 5;
            let bit = 1u32 << (off & 31);
            // Safety: メインスレッド専用 (USB/SAI2 割り込みは GpioCart を参照しない)。
            unsafe {
                let cache = &mut *(*ROM_CACHE.0.get()).as_mut_ptr();
                if (cache.valid[slot][word] & bit) != 0 {
                    return cache.data[slot][off];
                }
                let val = self.raw_read_verified(addr);
                cache.data[slot][off] = val;
                cache.valid[slot][word] |= bit;
                return val;
            }
        }
        self.raw_read(addr)
    }

    fn write(&mut self, addr: u16, val: u8) {
        self.set_address(addr);

        // /RD=H (DIR=Teensy→Cart) の間だけデータピンを出力にする。
        put_bits!(self.gpio1, DATA_MASK, (val as u32) << DATA_SHIFT);
        ral::modify_reg!(ral::gpio, self.gpio1, GDIR, |d| d | DATA_MASK);
        self.select_ram(addr, true);
        asm::delay(SETUP_DELAY);

        ral::write_reg!(ral::gpio, self.gpio2, DR_CLEAR, N_WR);
        asm::delay(ACCESS_DELAY);
        ral::write_reg!(ral::gpio, self.gpio2, DR_SET, N_WR);
        asm::delay(WRITE_HOLD_DELAY);

        self.select_ram(addr, false);
        ral::modify_reg!(ral::gpio, self.gpio1, GDIR, |d| d & !DATA_MASK);

        if addr < 0x8000 {
            self.update_mbc_bank(addr, val);
        }
    }
}
