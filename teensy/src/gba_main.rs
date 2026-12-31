//! Teensy 4.1 (i.MX RT1062, Cortex-M7 @ 600 MHz) 向け GBA エミュレータランナー (`gba-teensy`)。
//!
//! ビルド: `cd teensy && make GBA_ROM=/path/to/game.gba gba-build`
//! 書き込み: `cd teensy && make GBA_ROM=/path/to/game.gba gba-flash`
//!
//! ## メモリ配置 (Teensy 4.1 FlexRAM / OCRAM2 / Flash)
//! - **ITCM (192 KB)**: `.text`（`gba-core` + HAL/DMA ドライバ）
//! - **DTCM (320 KB, ゼロウェイト)**:
//!   `IWRAM` (32 KB) + `VRAM` (96 KB) + `PALETTE` (1 KB) + `OAM` (1 KB) + `Gba` (7 KB) + 音のリングバッファ (4 KB) + スタック (96 KB)
//! - **OCRAM2 (512 KB, `.uninit`)**:
//!   `EWRAM` (256 KB) + セーブメモリ (128 KB) + 画面の送信待ち (75 KB)
//! - **PSRAM (8〜16 MB, 裏面に増設)**: SD カードから読んだ ROM
//! - **Flash XIP (7.9 MB)**: 埋め込み ROM (`include_bytes!`, 最大 ~7 MB)
//!
//! ## 起動の流れ
//! microSD カードのルートに `.gba` があり、PSRAM が付いていれば、選んだ ROM を PSRAM に読んで動かす。
//! そうでなければ埋め込み ROM を動かす。どちらも、セーブは SD カードに書く ([`gba_storage`])。
#![no_std]
#![no_main]

// GB 用の `AudioSink` 実装は使わない
#[allow(dead_code)]
mod audio;
mod display {
    #[allow(dead_code)]
    pub mod font;
    #[allow(dead_code)]
    pub mod panel;
}
mod embedded_rom;
mod gba;
mod gba_display;
mod input;

use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;

use teensy4_bsp as bsp;
use teensy4_panic as _;

use bsp::board;
#[allow(unused_imports)]
use bsp::interrupt;

use gba_core::bus::{EWRAM_SIZE, GbaMemory, IWRAM_SIZE, SAVE_SIZE};
use gba_core::gba::Gba;
use gba_core::ppu::{OAM_SIZE, PALETTE_SIZE, VRAM_SIZE};

use audio::{GbaResampler, SaiAudio};
use display::panel::St7789;
use gba::buttons::GbaButtons;
use gba::saver::Saver;
use gba::sd::SdCard;
use gba::{clock, psram, screen};
use gba_display::{GbaDmaDisplay, Sender, SenderCell};
use gba_storage::{Card, RomEntry, RomList};
use input::GpioInput;

/// 59.7275 Hz = 280,896 / 16,777,216 s
const FRAME_US: u32 = 16_743;

// --- USB シリアルログ ---
struct UsbPollerCell(core::cell::UnsafeCell<Option<imxrt_log::Poller>>);
unsafe impl Sync for UsbPollerCell {}
static USB_POLLER: UsbPollerCell = UsbPollerCell(core::cell::UnsafeCell::new(None));

#[bsp::rt::interrupt]
fn USB_OTG1() {
    unsafe {
        if let Some(poller) = (*USB_POLLER.0.get()).as_mut() {
            poller.poll();
        }
    }
}

#[bsp::rt::interrupt]
fn SAI2() {
    audio::on_sai2_interrupt();
}

type LcdSpi = bsp::hal::lpspi::Lpspi<(), 4>;
type LcdDc = bsp::hal::gpio::Output<bsp::pins::t41::P9>;
static LCD: SenderCell<St7789, LcdSpi, LcdDc> = SenderCell::new();

#[bsp::rt::interrupt]
fn DMA0_DMA16() {
    gba_display::on_interrupt(&LCD);
}

// --- GBA 静的メモリ領域 ---
// DTCM (ゼロウェイト, 計 130 KB): 最頻出の IWRAM・VRAM・Palette・OAM
static mut GBA_IWRAM: [u8; IWRAM_SIZE] = [0; IWRAM_SIZE];
static mut GBA_VRAM: [u8; VRAM_SIZE] = [0; VRAM_SIZE];
static mut GBA_PALETTE: [u8; PALETTE_SIZE] = [0; PALETTE_SIZE];
static mut GBA_OAM: [u8; OAM_SIZE] = [0; OAM_SIZE];

// OCRAM2 (.uninit セクション, 計 384 KB): 容量の大きい EWRAM・セーブメモリ
#[unsafe(link_section = ".uninit")]
static mut GBA_EWRAM: MaybeUninit<[u8; EWRAM_SIZE]> = MaybeUninit::uninit();
#[unsafe(link_section = ".uninit")]
static mut GBA_SAVE: MaybeUninit<[u8; SAVE_SIZE]> = MaybeUninit::uninit();

// 埋め込み GBA ROM (Flash XIP, 最大 ~7 MB)
embedded_rom::embed_rom!("GBA_ROM_PATH");

/// 起動の処理。1 回しか動かないので、狭い ITCM ではなく Flash に置く
#[bsp::rt::entry]
#[unsafe(link_section = ".xip.boot")]
fn main() -> ! {
    let board::Resources {
        usb,
        mut gpt1,
        lpspi4,
        sai2,
        mut ccm,
        flexpwm1,
        mut gpio1,
        mut gpio2,
        mut gpio3,
        mut gpio4,
        mut dma,
        pins,
        ..
    } = board::t41(board::instances());

    let mut cp = cortex_m::Peripherals::take().unwrap();

    // L1 I/D キャッシュ有効化（Flash XIP の ROM フェッチおよび OCRAM2 EWRAM アクセスを高速化）。
    // DMA が読む画面の行は、`gba_display` が書くたびに書き戻す。
    cp.SCB.enable_icache();
    cp.SCB.enable_dcache(&mut cp.CPUID);
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();

    // GPT1: 1 MHz (1 µs/tick) ウォールクロックタイマー
    gpt1.disable();
    gpt1.set_clock_source(bsp::hal::gpt::ClockSource::PeripheralClock);
    gpt1.set_divider(1);
    gpt1.set_mode(bsp::hal::gpt::Mode::FreeRunning);
    gpt1.set_wait_mode_enable(true);
    gpt1.enable();

    // USB シリアルログ
    let poller = imxrt_log::log::usbd(usb, imxrt_log::Interrupts::Enabled).unwrap();
    unsafe {
        *USB_POLLER.0.get() = Some(poller);
        cortex_m::peripheral::NVIC::unmask(bsp::interrupt::USB_OTG1);
    }

    // ST7789 ディスプレイ (LPSPI4, CS=GND 固定, MODE 3)
    // 240×160×16bit = 614.4 kbit を 60 fps (16.74 ms) 内に収めるため SCKDIV=1 (44 MHz, 転送 14.0 ms) を設定。
    // ブレッドボード配線等で不安定な場合は SCKDIV=2 (33 MHz, 転送 18.6 ms) へ下げること。
    let mut spi = bsp::hal::lpspi::Lpspi::without_pins(lpspi4);
    spi.disabled(|spi| spi.set_clock_hz(board::LPSPI_FREQUENCY, 24_000_000));
    spi.set_mode(bsp::hal::lpspi::MODE_3);
    unsafe {
        const LPSPI4_BASE: u32 = 0x403A_0000;
        let cr = (LPSPI4_BASE + 0x10) as *mut u32;
        let ccr = (LPSPI4_BASE + 0x40) as *mut u32;
        let tcr = (LPSPI4_BASE + 0x60) as *mut u32;
        const SCKDIV: u32 = 1; // 132 / (1 + 2) = 44 MHz (33 MHz に戻すなら 2)
        const DLY: u32 = 1;

        let men = core::ptr::read_volatile(cr) & 1;
        core::ptr::write_volatile(cr, core::ptr::read_volatile(cr) & !1);
        core::ptr::write_volatile(ccr, (DLY << 24) | (DLY << 16) | (DLY << 8) | SCKDIV);
        core::ptr::write_volatile(cr, core::ptr::read_volatile(cr) | men);
        core::ptr::write_volatile(tcr, (1 << 31) | (1 << 30) | (1 << 19) | 7);
    }

    let mut spi_sdo = pins.p11;
    let mut spi_sck = pins.p13;
    bsp::hal::iomuxc::lpspi::prepare(&mut spi_sdo);
    bsp::hal::iomuxc::lpspi::prepare(&mut spi_sck);

    // バックライト PWM (P8 = 100% 点灯)
    let (mut pwm1, (_, _, _, mut sm3)) = flexpwm1;
    sm3.set_debug_enable(true);
    sm3.set_wait_enable(true);
    sm3.set_clock_select(bsp::hal::flexpwm::ClockSelect::Ipg);
    sm3.set_prescaler(bsp::hal::flexpwm::Prescaler::Prescaler8);
    sm3.set_pair_operation(bsp::hal::flexpwm::PairOperation::Independent);
    sm3.set_load_mode(bsp::hal::flexpwm::LoadMode::reload_full());
    sm3.set_load_frequency(1);
    sm3.set_initial_count(&pwm1, 0);
    sm3.set_value(bsp::hal::flexpwm::FULL_RELOAD_VALUE_REGISTER, 1000);
    let bl_pwm = bsp::hal::flexpwm::Output::new_a(pins.p8);
    bl_pwm.set_turn_on(&sm3, 0);
    bl_pwm.set_turn_off(&sm3, 1001);
    bl_pwm.set_output_enable(&mut pwm1, true);
    sm3.set_load_ok(&mut pwm1);
    sm3.set_running(&mut pwm1, true);

    let dc = gpio2.output(pins.p9);
    let dma_channel = dma[0].take().unwrap();
    let mut display = GbaDmaDisplay::start(&LCD, Sender::new(spi, dc, dma_channel));

    let pad = GpioInput::new(
        &mut gpio1, &mut gpio2, &mut gpio3, &mut gpio4, pins.p27, pins.p28, pins.p29, pins.p30,
        pins.p31, pins.p32,
    );
    let mut buttons = GbaButtons::new(pad, &mut gpio1, pins.p24, pins.p25);

    clock::init();
    let mut next_poll = gpt1.count();
    let mut poll_keys = || {
        while (gpt1.count().wrapping_sub(next_poll) as i32) < 0 {}
        next_poll = gpt1.count().wrapping_add(FRAME_US);
        buttons.poll()
    };
    let card = SdCard::new()
        .map_err(gba_storage::Error::DeviceError)
        .and_then(Card::open)
        .inspect_err(|e| log::warn!("sd: {:?}", e))
        .ok();
    let loaded = card.as_ref().and_then(|card| {
        // Safety: ここで 1 回だけ呼ぶ
        load_from_card(card, &mut display, &mut poll_keys, &mut || unsafe { psram::init(&mut cp.SCB) })
    });
    let (rom, entry) = match loaded {
        Some((rom, entry)) => (rom, Some(entry)),
        None => (ROM, None),
    };

    // OCRAM2 (.uninit) の EWRAM (0 初期化) / セーブメモリ (0xFF 初期化) を起動時に確定させる
    let mem = unsafe {
        let ewram_ptr = (*addr_of_mut!(GBA_EWRAM)).as_mut_ptr();
        core::ptr::write_bytes(ewram_ptr, 0, 1);
        let save_ptr = (*addr_of_mut!(GBA_SAVE)).as_mut_ptr();
        core::ptr::write_bytes(save_ptr, 0xFF, 1);
        GbaMemory {
            iwram: &mut *addr_of_mut!(GBA_IWRAM),
            vram: &mut *addr_of_mut!(GBA_VRAM),
            palette: &mut *addr_of_mut!(GBA_PALETTE),
            oam: &mut *addr_of_mut!(GBA_OAM),
            ewram: &mut *ewram_ptr,
            save: &mut *save_ptr,
        }
    };

    log::info!(
        "gba-teensy: ROM {} bytes, Gba struct {} B",
        rom.len(),
        core::mem::size_of::<Gba>()
    );
    let mut gba = Gba::new_static(rom, None, mem);

    let saver = card.and_then(|card| {
        let backup = &mut gba.bus.backup;
        match card.open_save(entry.as_ref(), rom, backup.data_mut()) {
            Ok(file) => Some(Saver::new(card, file)),
            Err(e) => {
                log::error!("save: open failed: {:?}", e);
                None
            }
        }
    });
    if saver.is_none() {
        screen::message(&mut display, &["CANNOT SAVE TO SD CARD", "PROGRESS WILL BE LOST", "", "PRESS A TO START"]);
        screen::wait_for_a(&mut poll_keys);
    }

    // SAI2 オーディオ (MAX98357A)
    let audio = SaiAudio::new(&mut ccm, sai2, pins.p2, pins.p33, pins.p4, pins.p3);
    unsafe {
        cortex_m::peripheral::NVIC::unmask(bsp::interrupt::SAI2);
    }
    let resampler = GbaResampler::new();

    run(gba, display, audio, resampler, buttons, saver, gpt1)
}

/// 遊んでいる間のループ
#[inline(never)]
fn run(
    mut gba: Gba,
    mut display: GbaDmaDisplay,
    mut audio: SaiAudio,
    mut resampler: GbaResampler,
    mut buttons: GbaButtons,
    mut saver: Option<Saver>,
    timer: bsp::hal::gpt::Gpt1,
) -> ! {
    // 速さは音が決める: `GbaResampler::push` が SAI の消費を待つ。
    // この締切は、音が止まったときに 5% 増しより速く走らないためだけにある (GB 版と同じ)。
    const FRAME_US_CAP: u32 = FRAME_US * 100 / 105;
    let mut next_deadline = timer.count().wrapping_add(FRAME_US_CAP);

    // 処理が遅れたら描画だけを省いて追いつく。速さと音を保つため、映像は最悪で 20fps まで落とす
    const MAX_SKIPS: u32 = 2;
    let mut skips = 0;

    loop {
        let frame_start = timer.count();

        gba.set_keys(buttons.poll());
        if let Some(rtc) = &mut gba.bus.rtc {
            rtc.set_clock(clock::now());
        }

        gba.run_frame_with_sink(&mut display);
        resampler.push(&mut audio, gba.bus.apu.samples());
        gba.bus.apu.clear_samples();
        if let Some(saver) = &mut saver {
            saver.run(&mut gba.bus.backup);
        }

        let work_us = timer
            .count()
            .wrapping_sub(frame_start)
            .saturating_sub(SaiAudio::take_blocked_us())
            .saturating_sub(display.take_blocked_us());
        display.finish_frame(work_us, FRAME_US);

        skips = if GbaResampler::is_behind() && skips < MAX_SKIPS { skips + 1 } else { 0 };
        display.set_skip(skips > 0);

        let now = timer.count();
        if (now.wrapping_sub(next_deadline) as i32) >= 0 {
            next_deadline = now.wrapping_add(FRAME_US_CAP);
        } else {
            while (timer.count().wrapping_sub(next_deadline) as i32) < 0 {}
            next_deadline = next_deadline.wrapping_add(FRAME_US_CAP);
        }
    }
}

/// SD カードの ROM を選ばせて PSRAM に読む。使える ROM がなければ `None` を返し、埋め込み ROM を動かす。
#[inline(never)]
#[unsafe(link_section = ".xip.boot")]
fn load_from_card(
    card: &Card<SdCard>,
    display: &mut GbaDmaDisplay,
    keys: &mut dyn FnMut() -> u16,
    init_psram: &mut dyn FnMut() -> Option<&'static mut [u8]>,
) -> Option<(&'static [u8], RomEntry)> {
    let mut roms = RomList::new();
    if let Err(e) = card.list_roms(&mut roms) {
        log::error!("sd: cannot list ROMs: {:?}", e);
    }
    let first = *roms.get(0)?;
    let Some(psram) = init_psram() else {
        screen::message(display, &["PSRAM NOT FOUND", "CANNOT LOAD ROM FROM SD CARD", "", "PRESS A FOR BUILT-IN ROM"]);
        screen::wait_for_a(keys);
        return None;
    };
    let mut entry = if roms.len() == 1 { first } else { screen::choose_rom(display, &roms, keys) };
    loop {
        let result = if entry.size as usize > psram.len() {
            Err("ROM IS LARGER THAN PSRAM")
        } else {
            screen::message(display, &["LOADING", entry.label()]);
            card.load_rom(&entry, psram).map_err(|e| {
                log::error!("sd: cannot load ROM: {:?}", e);
                "SD CARD READ ERROR"
            })
        };
        match result {
            Ok(len) => return Some((&psram[..len], entry)),
            Err(reason) => {
                screen::message(display, &[reason, entry.label(), "", "PRESS A"]);
                screen::wait_for_a(keys);
            }
        }
        entry = screen::choose_rom(display, &roms, keys);
    }
}
