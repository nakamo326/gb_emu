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
//!   `EWRAM` (256 KB) + セーブメモリ (128 KB) + 画面の送信待ち (75 KB) + ROM の一覧 (44 KB)
//! - **PSRAM (8〜16 MB, 裏面に増設)**: SD カードから読んだ ROM
//! - **Flash XIP (7.9 MB)**: 埋め込み ROM (`include_bytes!`, 最大 ~7 MB)
//!
//! ## 起動の流れ
//! microSD カードに `.gba` があれば、選んだ ROM を PSRAM に読んで動かす。なければ埋め込み ROM を動かす。
//! どちらも、セーブは SD カードに書く ([`gb_storage`])。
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
mod usdhc;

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
use gba::screen::GbaTextScreen;
use gba::{clock, psram};
use gba_display::{GbaDmaDisplay, Sender, SenderCell};
use gb_storage::browser::{Action, Entry};
use gb_storage::card::{Card, Path};
use gb_storage::gba::builtin_save_name;
use gb_storage::menu::{Menu, Ui};
use input::GpioInput;
use usdhc::SdCard;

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

const MAX_ENTRIES: usize = 1024;
/// 起動時の ROM の一覧
#[unsafe(link_section = ".uninit")]
static mut ENTRIES: MaybeUninit<[Entry; MAX_ENTRIES]> = MaybeUninit::uninit();

/// 何も書いていないセーブメモリの値
const SAVE_BLANK: u8 = 0xFF;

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
    let mut sd = SdCard::new(pins.p42, pins.p43, pins.p44, pins.p45, pins.p46, pins.p47);
    // Safety: ここで 1 回だけ呼ぶ
    let psram = unsafe { psram::init(&mut cp.SCB) };
    let loaded = unsafe { load_from_card(&mut sd, psram, &mut display, &mut buttons) };
    let (rom, save_path) = match loaded {
        Some(loaded) => loaded,
        None => (ROM, builtin_save_name(ROM)),
    };

    // OCRAM2 (.uninit) の EWRAM (0 初期化) / セーブメモリ (0xFF 初期化) を起動時に確定させる
    let mem = unsafe {
        let ewram_ptr = (*addr_of_mut!(GBA_EWRAM)).as_mut_ptr();
        core::ptr::write_bytes(ewram_ptr, 0, 1);
        let save_ptr = (*addr_of_mut!(GBA_SAVE)).as_mut_ptr();
        core::ptr::write_bytes(save_ptr, SAVE_BLANK, 1);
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

    let save = gba.bus.backup.data_mut();
    let opened = Card::mount(&mut sd).and_then(|card| {
        let (map, _) = card.open_save(&save_path, save, SAVE_BLANK, false)?;
        card.unmount()?;
        Ok(map)
    });
    let saver = match opened {
        Ok(map) => Some(Saver::new(sd, map)),
        Err(e) => {
            log::error!("save: open failed: {:?}", e);
            save.fill(SAVE_BLANK);
            let mut screen = GbaTextScreen::new(&mut display);
            let mut ui = Ui { screen: &mut screen, input: &mut buttons, wait_frame: &mut wait_frame, keys: Default::default() };
            ui.message(e.message(), "CANNOT SAVE");
            ui.screen.text_line(5, "A: PLAY ANYWAY", false);
            while ui.wait_key() != Action::Open {}
            None
        }
    };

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

        gba.set_keys(buttons.poll_keys());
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

/// SD カードの ROM を選ばせて PSRAM に読む。埋め込み ROM を動かすなら `None` を返す。
///
/// # Safety
/// 1 回だけ呼ぶこと。
#[inline(never)]
#[unsafe(link_section = ".xip.boot")]
unsafe fn load_from_card(
    sd: &mut SdCard,
    mut psram: Option<&'static mut [u8]>,
    display: &mut GbaDmaDisplay,
    buttons: &mut GbaButtons,
) -> Option<(&'static [u8], Path)> {
    // Safety: 1 回しか呼ばれないので、参照はこれだけ。
    let entries = unsafe {
        let entries = (*addr_of_mut!(ENTRIES)).as_mut_ptr();
        for i in 0..MAX_ENTRIES {
            entries.cast::<Entry>().add(i).write(Entry::EMPTY);
        }
        &mut *entries
    };
    let mut console = gb_storage::gba::Gba { memory: psram.as_deref_mut(), selected: None };
    Menu {
        ui: Ui {
            screen: &mut GbaTextScreen::new(display),
            input: buttons,
            wait_frame: &mut wait_frame,
            keys: Default::default(),
        },
        entries,
    }
    .run(sd, &mut console);
    let (path, len) = console.selected?;
    Some((&psram?[..len], path))
}

fn wait_frame() {
    cortex_m::asm::delay(board::ARM_FREQUENCY / 60);
}
