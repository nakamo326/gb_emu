//! GBA (240×160) 向けスキャンライン直出力 LPSPI4 DMA ディスプレイドライバ。
//!
//! `gba-core` の [`ScanlineSink`] を実装し、76.8 KB フレームバッファを一切持たず
//! DTCM 上の 2 本のラインバッファ（`2 × 480 B = 960 B`）でピンポン DMA 転送を行う。
//! PPU が次のラインを描画する裏で前ラインを SPI DMA 送信するため、CPU と転送が並列化する。

use core::marker::PhantomData;
use core::ptr::addr_of_mut;

use cortex_m::peripheral::DWT;
use embedded_hal::blocking::spi::Write as SpiWrite;
use embedded_hal::digital::v2::OutputPin;
use gba_core::ppu::{HEIGHT as GBA_H, ScanlineSink, WIDTH as GBA_W};

use crate::display::panel::PanelController;
use teensy4_bsp as bsp;
use bsp::hal::dma::channel::{self, Channel, Configuration};

const LINE_U32: usize = GBA_W / 2; // 240px / 2 = 120 u32 (480 B)

const CASET: u8 = 0x2A;
const RASET: u8 = 0x2B;
const RAMWR: u8 = 0x2C;
const SPI_MAX_CHUNK: usize = 512;

/// i.MX RT1060 LPSPI4 TX の DMA ソース番号
const LPSPI4_TX_DMA_SOURCE: u32 = 80;

/// DTCM 上のピンポンラインバッファ (非キャッシュ領域のため DMA コヒーレンシ不要、計 960 B)
static mut LINE_BUF: [[u32; LINE_U32]; 2] = [[0; LINE_U32]; 2];

pub struct GbaDmaDisplay<P, SPI, DC> {
    spi: SPI,
    dc: DC,
    channel: Channel,
    back: usize,
    in_flight: bool,
    window_set: bool,
    // --- フレーム計測 (1 秒ごとに USB ログ出力) ---
    frame_count: u32,
    last_fps_cycle: u32,
    work_max: u32,
    work_sum: u64,
    work_samples: u32,
    drop_count: u32,
    /// 前の転送を待ったサイクル数。エミュレーションの負荷ではないので、負荷から除く
    blocked: u32,
    _panel: PhantomData<P>,
}

impl<P, SPI, DC> GbaDmaDisplay<P, SPI, DC>
where
    P: PanelController,
    SPI: SpiWrite<u8>,
    DC: OutputPin,
{
    pub fn new(spi: SPI, dc: DC, channel: Channel) -> Self {
        let mut d = Self {
            spi,
            dc,
            channel,
            back: 0,
            in_flight: false,
            window_set: false,
            frame_count: 0,
            last_fps_cycle: DWT::cycle_count(),
            work_max: 0,
            work_sum: 0,
            work_samples: 0,
            drop_count: 0,
            blocked: 0,
            _panel: PhantomData,
        };
        d.channel.reset();
        d.channel.set_disable_on_completion(true);
        d.init_panel();
        d
    }

    fn delay_ms(ms: u32) {
        cortex_m::asm::delay(bsp::board::ARM_FREQUENCY / 1_000 / 3 * ms);
    }

    fn cmd(&mut self, c: u8) {
        let _ = self.dc.set_low();
        cortex_m::asm::delay(600);
        let _ = self.spi.write(&[c]);
        cortex_m::asm::delay(600);
    }

    fn data_pio(&mut self, d: &[u8]) {
        let _ = self.dc.set_high();
        cortex_m::asm::delay(600);
        let _ = self.spi.write(d);
        cortex_m::asm::delay(600);
    }

    fn init_panel(&mut self) {
        for step in P::init_sequence() {
            self.cmd(step.cmd);
            if !step.data.is_empty() {
                self.data_pio(step.data);
            }
            if step.delay_ms > 0 {
                Self::delay_ms(step.delay_ms);
            }
        }
        self.clear_screen();
    }

    fn clear_screen(&mut self) {
        self.window_set = false;
        self.cmd(CASET);
        self.data_pio(&[0, 0, ((P::WIDTH - 1) >> 8) as u8, (P::WIDTH - 1) as u8]);
        self.cmd(RASET);
        self.data_pio(&[0, 0, ((P::HEIGHT - 1) >> 8) as u8, (P::HEIGHT - 1) as u8]);
        self.cmd(RAMWR);
        let _ = self.dc.set_high();

        let black = [0u8; SPI_MAX_CHUNK];
        let total = P::WIDTH as usize * P::HEIGHT as usize * 2;
        let mut sent = 0;
        while sent < total {
            let n = (total - sent).min(SPI_MAX_CHUNK);
            let _ = self.spi.write(&black[..n]);
            sent += n;
        }
    }

    fn set_gba_window(&mut self) {
        let x0 = (P::WIDTH - GBA_W as u16) / 2 + P::COL_OFFSET;
        let y0 = (P::HEIGHT - GBA_H as u16) / 2 + P::ROW_OFFSET;
        let x1 = x0 + GBA_W as u16 - 1;
        let y1 = y0 + GBA_H as u16 - 1;

        self.cmd(CASET);
        self.data_pio(&[(x0 >> 8) as u8, x0 as u8, (x1 >> 8) as u8, x1 as u8]);
        self.cmd(RASET);
        self.data_pio(&[(y0 >> 8) as u8, y0 as u8, (y1 >> 8) as u8, y1 as u8]);
        self.cmd(RAMWR);
        self.window_set = true;
    }

    fn begin_frame(&mut self) {
        self.wait_dma_complete();
        if self.window_set {
            self.cmd(RAMWR);
        } else {
            self.set_gba_window();
        }
        let _ = self.dc.set_high();
        cortex_m::asm::delay(600);
    }

    fn wait_dma_complete(&mut self) {
        if !self.in_flight {
            return;
        }
        let start = DWT::cycle_count();
        while !self.channel.is_complete() {}
        self.blocked = self.blocked.wrapping_add(DWT::cycle_count().wrapping_sub(start));
        self.channel.clear_complete();
        self.channel.disable();
        self.finalize_continuous_transfer();
        self.in_flight = false;
    }

    fn start_line_dma(&mut self, buf_idx: usize) {
        let buf = unsafe { &(&*addr_of_mut!(LINE_BUF))[buf_idx] };
        self.channel
            .set_channel_configuration(Configuration::enable(LPSPI4_TX_DMA_SOURCE));
        unsafe {
            channel::set_source_linear_buffer(&mut self.channel, buf);
            const LPSPI4_TDR: *const u32 = 0x403A_0064 as *const u32;
            channel::set_destination_hardware::<u32>(&mut self.channel, LPSPI4_TDR);
            self.channel.set_minor_loop_bytes(4);
            self.channel.set_transfer_iterations(LINE_U32 as u16);

            const LPSPI4_BASE: u32 = 0x403A_0000;
            let fcr = (LPSPI4_BASE + 0x58) as *mut u32;
            let der = (LPSPI4_BASE + 0x1C) as *mut u32;
            let tcr = (LPSPI4_BASE + 0x60) as *mut u32;
            core::ptr::write_volatile(fcr, core::ptr::read_volatile(fcr) & !0x0F);
            core::ptr::write_volatile(der, core::ptr::read_volatile(der) | 1);
            // 32-bit frame, continuous, RX mask, MODE 3 (CPOL=1, CPHA=1)
            core::ptr::write_volatile(tcr, 31 | (1 << 19) | (1 << 21) | (1 << 30) | (1 << 31));
            self.channel.enable();
        }
        self.in_flight = true;
    }

    fn finalize_continuous_transfer(&mut self) {
        unsafe {
            const LPSPI4_BASE: u32 = 0x403A_0000;
            let tcr = (LPSPI4_BASE + 0x60) as *mut u32;
            let sr = (LPSPI4_BASE + 0x14) as *const u32;
            let der = (LPSPI4_BASE + 0x1C) as *mut u32;
            core::ptr::write_volatile(tcr, 31 | (1 << 19) | (1 << 30) | (1 << 31));
            while core::ptr::read_volatile(sr) & (1 << 24) != 0 {}
            while core::ptr::read_volatile(der) & 1 != 0 {
                core::ptr::write_volatile(der, core::ptr::read_volatile(der) & !1);
            }
        }
    }

    /// 前回の呼び出しから転送待ちに使った µs を返し、0 に戻す
    pub fn take_blocked_us(&mut self) -> u32 {
        core::mem::take(&mut self.blocked) / (bsp::board::ARM_FREQUENCY / 1_000_000)
    }

    /// 1 フレーム分の完了待ちと統計更新（1 秒ごとに USB シリアルへ FPS/負荷を出力）。
    pub fn finish_frame(&mut self, work_us: u32, budget_us: u32) {
        self.wait_dma_complete();
        self.frame_count += 1;
        if work_us > self.work_max {
            self.work_max = work_us;
        }
        self.work_sum += work_us as u64;
        self.work_samples += 1;
        if work_us > budget_us {
            self.drop_count += 1;
        }

        let now = DWT::cycle_count();
        let elapsed = now.wrapping_sub(self.last_fps_cycle);
        if elapsed >= bsp::board::ARM_FREQUENCY {
            let fps_x10 = (self.frame_count as u64 * bsp::board::ARM_FREQUENCY as u64 * 10
                / elapsed as u64) as u32;
            let b = budget_us.max(1) as u64;
            let peak = (self.work_max as u64 * 100 / b) as u32;
            let avg = if self.work_samples > 0 {
                (self.work_sum * 100 / (self.work_samples as u64 * b)) as u32
            } else {
                0
            };
            log::info!(
                "gba: {}.{} fps | load avg {}% peak {}% | drops {}",
                fps_x10 / 10,
                fps_x10 % 10,
                avg,
                peak,
                self.drop_count
            );
            self.frame_count = 0;
            self.last_fps_cycle = now;
            self.work_max = 0;
            self.work_sum = 0;
            self.work_samples = 0;
            self.drop_count = 0;
        }
    }
}

impl<P, SPI, DC> ScanlineSink for GbaDmaDisplay<P, SPI, DC>
where
    P: PanelController,
    SPI: SpiWrite<u8>,
    DC: OutputPin,
{
    fn on_scanline(&mut self, y: usize, line: &[u16; GBA_W]) {
        if y == 0 {
            self.begin_frame();
        } else {
            self.wait_dma_complete();
        }

        // `gba-core` (`rgb565-output`) が直接生成した RGB565 240px を、
        // LPSPI 32bit MSB-first 送信向けに隣接 2px ごとに ROR #16 でパックする。
        let buf_idx = self.back;
        let dst = unsafe { &mut (&mut *addr_of_mut!(LINE_BUF))[buf_idx] };
        let (head, mid, _) = unsafe { line.align_to::<u32>() };
        if head.is_empty() && mid.len() >= LINE_U32 {
            for (d, &pair32) in dst.iter_mut().zip(mid[..LINE_U32].iter()) {
                *d = pair32.rotate_right(16);
            }
        } else {
            for (d, pair) in dst.iter_mut().zip(line.chunks_exact(2)) {
                *d = ((pair[0] as u32) << 16) | (pair[1] as u32);
            }
        }

        self.back = 1 - buf_idx;
        self.start_line_dma(buf_idx);
    }
}
