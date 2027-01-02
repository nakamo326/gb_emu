//! GBA (240×160) の画面を LPSPI4 DMA で送る。
//!
//! 1 行の転送 (87µs) は GBA の 1 行 (73µs) より長いので、PPU を転送に合わせると VBlank の処理時間が残らない。
//! OCRAM2 の [`Ring`] に 1 画面分の行を溜め、転送は DMA の割り込みだけで進める。PPU が待つのは、
//! 転送が丸 1 画面遅れたときだけになる。

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicU32, Ordering};

use cortex_m::peripheral::{DWT, NVIC};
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

/// DMA チャンネル 0 の割り込み
pub const DMA_INTERRUPT: bsp::interrupt = bsp::interrupt::DMA0_DMA16;
/// i.MX RT1060 LPSPI4 TX の DMA ソース番号
const LPSPI4_TX_DMA_SOURCE: u32 = 80;

type Line = [u32; LINE_U32];

/// 送る前の行。キャッシュされる領域なので、書いた行は DMA が読む前に書き戻す
#[unsafe(link_section = ".uninit")]
static mut RING: MaybeUninit<[Line; GBA_H]> = MaybeUninit::uninit();
/// 書き終えた行の通算。メインだけが進める
static WRITTEN: AtomicU32 = AtomicU32::new(0);
/// 送り終えた行の通算。割り込みだけが進める
static SENT: AtomicU32 = AtomicU32::new(0);

/// パネルと DMA。[`GbaDmaDisplay::start`] の後は割り込みハンドラだけが触る
pub struct Sender<P, SPI, DC> {
    spi: SPI,
    dc: DC,
    channel: Channel,
    /// 転送中の行数
    in_flight: u32,
    window_set: bool,
    _panel: PhantomData<P>,
}

/// [`Sender`] を割り込みハンドラへ渡す置き場
pub struct SenderCell<P, SPI, DC>(UnsafeCell<Option<Sender<P, SPI, DC>>>);
// Safety: `start` が割り込みを許可する前に 1 回だけ書き、その後は割り込みハンドラだけが触る
unsafe impl<P, SPI, DC> Sync for SenderCell<P, SPI, DC> {}

impl<P, SPI, DC> SenderCell<P, SPI, DC> {
    pub const fn new() -> Self {
        Self(UnsafeCell::new(None))
    }
}

/// メインから見た画面。行を溜め、1 秒ごとに計測値をログへ出す
pub struct GbaDmaDisplay {
    frame_count: u32,
    last_fps_cycle: u32,
    work_max: u32,
    work_sum: u64,
    work_samples: u32,
    drop_count: u32,
    /// 描画を省いたフレーム数
    skipped: u32,
    /// 転送を待ったサイクル数。エミュレーションの負荷ではないので、負荷から除く
    blocked: u32,
    /// このフレームは描画しない
    skip: bool,
}

impl<P, SPI, DC> Sender<P, SPI, DC>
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
            in_flight: 0,
            window_set: false,
            _panel: PhantomData,
        };
        d.channel.reset();
        d.channel.set_disable_on_completion(true);
        d.channel.set_interrupt_on_completion(true);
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
        if self.window_set {
            self.cmd(RAMWR);
        } else {
            self.set_gba_window();
        }
        let _ = self.dc.set_high();
        cortex_m::asm::delay(600);
    }

    /// 終わった転送を片付け、溜まっている行があれば続きを送る。DMA の割り込みから呼ぶ。
    fn service(&mut self) {
        if self.channel.is_interrupt() {
            self.channel.clear_interrupt();
        }
        if self.in_flight > 0 {
            if !self.channel.is_complete() {
                return;
            }
            self.channel.clear_complete();
            self.channel.disable();
            self.finalize_continuous_transfer();
            SENT.fetch_add(core::mem::take(&mut self.in_flight), Ordering::Release);
        }
        let sent = SENT.load(Ordering::Relaxed);
        let waiting = WRITTEN.load(Ordering::Acquire).wrapping_sub(sent);
        if waiting == 0 {
            return;
        }
        let first = sent as usize % GBA_H;
        if first == 0 {
            self.begin_frame();
        }
        self.start_dma(first, waiting.min((GBA_H - first) as u32));
    }

    /// `first` 行目から `lines` 行をまとめて送り始める
    fn start_dma(&mut self, first: usize, lines: u32) {
        // Safety: この範囲は書き終えており、`SENT` を進めるまでメインは書き直さない
        let buf = unsafe {
            let ring = (*addr_of_mut!(RING)).as_ptr().cast::<u32>();
            core::slice::from_raw_parts(ring.add(first * LINE_U32), lines as usize * LINE_U32)
        };
        self.channel
            .set_channel_configuration(Configuration::enable(LPSPI4_TX_DMA_SOURCE));
        unsafe {
            channel::set_source_linear_buffer(&mut self.channel, buf);
            const LPSPI4_TDR: *const u32 = 0x403A_0064 as *const u32;
            channel::set_destination_hardware::<u32>(&mut self.channel, LPSPI4_TDR);
            self.channel.set_minor_loop_bytes(4);
            self.channel.set_transfer_iterations(buf.len() as u16);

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
        self.in_flight = lines;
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

}

impl GbaDmaDisplay {
    /// 転送を割り込みハンドラに任せる。ハンドラは `cell` を [`on_interrupt`] に渡す
    pub fn start<P, SPI, DC>(
        cell: &SenderCell<P, SPI, DC>,
        sender: Sender<P, SPI, DC>
        ) -> Self {
        unsafe {
            *cell.0.get() = Some(sender);
            NVIC::unmask(DMA_INTERRUPT);
        }
        Self {
            frame_count: 0,
            last_fps_cycle: DWT::cycle_count(),
            work_max: 0,
            work_sum: 0,
            work_samples: 0,
            drop_count: 0,
            skipped: 0,
            blocked: 0,
            skip: false,
        }
    }

    /// 次のフレームを描画するかを決める
    pub fn set_skip(&mut self, skip: bool) {
        self.skip = skip;
    }

    /// 前回の呼び出しから転送待ちに使った µs を返し、0 に戻す
    pub fn take_blocked_us(&mut self) -> u32 {
        core::mem::take(&mut self.blocked) / (bsp::board::ARM_FREQUENCY / 1_000_000)
    }

    /// 1 フレーム分の計測を足し、1 秒ごとに USB シリアルへ出す。
    pub fn finish_frame(&mut self, work_us: u32, budget_us: u32) {
        self.frame_count += 1;
        self.skipped += self.skip as u32;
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
                "gba: {}.{} fps | load avg {}% peak {}% | drops {} | skips {}",
                fps_x10 / 10,
                fps_x10 % 10,
                avg,
                peak,
                self.drop_count,
                self.skipped
            );
            self.frame_count = 0;
            self.last_fps_cycle = now;
            self.work_max = 0;
            self.work_sum = 0;
            self.work_samples = 0;
            self.drop_count = 0;
            self.skipped = 0;
        }
    }
}

/// DMA の割り込みハンドラ本体
pub fn on_interrupt<P: PanelController, SPI: SpiWrite<u8>, DC: OutputPin>(cell: &SenderCell<P, SPI, DC>) {
    if let Some(sender) = unsafe { (*cell.0.get()).as_mut() } {
        sender.service();
    }
    cortex_m::asm::dsb();
}

impl ScanlineSink for GbaDmaDisplay {
    fn on_scanline(&mut self, _y: usize, line: &[u16; GBA_W]) {
        let written = WRITTEN.load(Ordering::Relaxed);
        if written.wrapping_sub(SENT.load(Ordering::Acquire)) >= GBA_H as u32 {
            let start = DWT::cycle_count();
            while written.wrapping_sub(SENT.load(Ordering::Acquire)) >= GBA_H as u32 {}
            self.blocked = self.blocked.wrapping_add(DWT::cycle_count().wrapping_sub(start));
        }

        // Safety: 送り終えた行なので DMA は読んでいない。書くのはここだけ
        let dst = unsafe {
            let ring = (*addr_of_mut!(RING)).as_mut_ptr().cast::<Line>();
            &mut *ring.add(written as usize % GBA_H)
        };
        // LPSPI は 32bit を上位から送るので、先の画素を上位に置く
        for (d, pair) in dst.iter_mut().zip(line.chunks_exact(2)) {
            *d = (pair[0] as u32) << 16 | pair[1] as u32;
        }
        unsafe {
            cortex_m::Peripherals::steal()
                .SCB
                .clean_dcache_by_address(dst.as_ptr() as usize, size_of::<Line>());
        }
        WRITTEN.store(written.wrapping_add(1), Ordering::Release);
        // 転送が止まっていれば始めさせる。動いていれば、ハンドラは何もせずに戻る
        NVIC::pend(DMA_INTERRUPT);
    }

    fn skips_rendering(&self) -> bool {
        self.skip
    }
}
