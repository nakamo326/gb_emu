#![no_std]
#![no_main]

mod audio;
#[cfg(feature = "real-cart")]
mod cartridge;
mod display;
#[cfg(feature = "embed-rom")]
mod embedded_rom;
mod input;
#[cfg(feature = "embed-rom")]
mod flash_cart;
#[cfg(not(any(feature = "real-cart", feature = "embed-rom")))]
mod rom_flash;
#[cfg(not(any(feature = "real-cart", feature = "embed-rom")))]
mod sd_cart;
#[cfg(not(any(feature = "real-cart", feature = "embed-rom")))]
mod usdhc;

#[cfg(all(feature = "real-cart", feature = "embed-rom"))]
compile_error!("real-cart と embed-rom は同時に使えない");

use teensy4_bsp as bsp;
use teensy4_panic as _;

use bsp::board;
#[allow(unused_imports)]
use bsp::interrupt;

use gb_core::{bootrom::Bootrom, gameboy::GameBoy, platform::CartridgeBus};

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

use display::panel::St7789;
use display::DmaDisplay;
use input::GpioInput;

/// Teensy 4.1 全ピン割り当て (PCB 最適化版, 42/42 ピン):
///
/// ┌ Display (LPSPI4) ──────────────────────────────────────────────┐
/// │ MOSI=11  SCK=13  DC=9  BL_PWM=8(FLEXPWM1_PWMA3)                │
/// │ CS=GND固定  RST=3.3V固定  (P10/P12 は解放しカート A5/A6 に転用) │
/// ├ Audio (SAI2 TX / MAX98357A) ───────────────────────────────────┤
/// │ TX_DATA=2   TX_SYNC=3   TX_BCLK=4   (Left L4–L6 連続・LCD 隔離) │
/// ├ Battery (ADC2) ────────────────────────────────────────────────┤
/// │ VBAT_ADC=26 (ADC2_IN3, 抵抗分圧入力)                            │
/// ├ Buttons (2x4 マトリクス, GB 準拠, Left 下端 L19–L24 連続) ─────┤
/// │ SEL_DIR=27  SEL_ACT=28   IN0-IN3 = 29,30,31,32                 │
/// │   SEL_DIR=LOW → 右/左/上/下,  SEL_ACT=LOW → A/B/Select/Start     │
/// ├ Cartridge (GpioCart) ──────────────────────────────────────────┤
/// │ D0-D7  = 14,15,40,41,17,16,22,23   (GPIO1[18-25] 右側連続 8bit) │
/// │ A0-A8  = 0,1,5,6,7,10,12,24,25     (左側 上→下 単調配置)        │
/// │ A9-A15 = 21,20,19,18,39,38,33      (右側 上→下 単調配置)        │
/// │ /RD=34  /WR=35  /CS=36  /RESET=37  (右側下端 R20–R23 連続 GPIO2)│
/// │   ※ A15(p33) は SAI2_MCLK と初期化時のみ共用。直後に GPIO 復帰   │
/// │   ※ /RESET は電源投入後に L→H パルスで MBC バンクレジスタを初期化 │
/// └────────────────────────────────────────────────────────────────┘
///
/// 配線の重要事項:
///   - 単一 SPI デバイスのため CS→GND, RESET→3.3V 固定 (P10/P12 は LPSPI4 から解放)。
///   - GB カートリッジは 5V 系 → SN74LVC16T245 ×2 でレベル変換する。
///   - U2 データバンクの 1DIR は Teensy P34 (/RD) へ直結する。
///
/// ROM の供給元は feature で切り替える:
///   - デフォルト: SD カードから選んだ ROM。本体の microSD スロット (P42-P47, uSDHC1) を使う。
///   - `embed-rom`: Flash に埋め込んだ ROM (`make ROM=/path/to/game.gbc build`)。
///   - `real-cart`: GPIO バス経由で実カートリッジを読む (`make FEATURES=real-cart build`)。

#[cfg(feature = "embed-rom")]
embedded_rom::embed_rom!("GB_ROM_PATH");

/// ヘッダチェックサム (0x14D) を検証する。実カートでは未挿入・配線不良・タイミング不足の検出に使う。
fn header_checksum_ok(cart: &impl CartridgeBus) -> bool {
    let sum = (0x134..=0x14C).fold(0u8, |x, a| x.wrapping_sub(cart.read(a)).wrapping_sub(1));
    sum == cart.read(0x14D)
}

#[bsp::rt::entry]
fn main() -> ! {
    let board::Resources {
        usb,
        mut ccm,
        mut gpt1,
        lpspi4,
        sai2,
        flexpwm1,
        mut adc2,
        mut gpio1,
        mut gpio2,
        mut gpio3,
        mut gpio4,
        mut dma,
        pins,
        #[cfg(not(any(feature = "real-cart", feature = "embed-rom")))]
        srtc,
        #[cfg(not(any(feature = "real-cart", feature = "embed-rom")))]
        mut snvs_lp_core,
        ..
    } = board::t41(board::instances());

    let mut cp = cortex_m::Peripherals::take().unwrap();

    // ------- L1 キャッシュ有効化 -------
    // Cortex-M7 はリセット時キャッシュ無効。ROM は Flash の XIP 配置 (build.rs) のため、
    // D-cache が無いと GB の命令フェッチごとに低速な FlexSPI アクセスが発生し激遅になる。
    // DMA 対象のフレームバッファ FB は DTCM (非キャッシュの TCM) にあるため、
    // D-cache を有効化しても DMA とのコヒーレンシ問題は生じない。
    cp.SCB.enable_icache();
    cp.SCB.enable_dcache(&mut cp.CPUID);

    // ------- DWT サイクルカウンタ & GPT1 1MHz ウォールクロックタイマー有効化 -------
    // WFI スリープ中は ARM コアクロック停止に伴い DWT も止まり得るため、
    // ペーシング・フレーム計測の基準時刻には WFI 中も刻み続ける GPT1 (PERCLK = 1MHz = 1µs/tick) を使う。
    cp.DCB.enable_trace();
    cp.DWT.enable_cycle_counter();

    gpt1.disable();
    gpt1.set_clock_source(bsp::hal::gpt::ClockSource::PeripheralClock);
    gpt1.set_divider(1); // board::PERCLK_FREQUENCY (1MHz) → 1 tick = 1µs
    gpt1.set_mode(bsp::hal::gpt::Mode::FreeRunning);
    gpt1.set_wait_mode_enable(true);
    gpt1.enable();

    // ------- USB シリアルログ (imxrt-log) -------
    let poller = imxrt_log::log::usbd(usb, imxrt_log::Interrupts::Enabled).unwrap();
    unsafe {
        *USB_POLLER.0.get() = Some(poller);
        cortex_m::peripheral::NVIC::unmask(bsp::interrupt::USB_OTG1);
    }

    // ------- ST7789 ディスプレイ (LPSPI4) -------
    // CS は GND 固定・MISO は未使用のため、Lpspi::without_pins で SDO(P11) と SCK(P13) のみ
    // SPI に割り当て、P10(PCS0)・P12(SDI) をカートリッジ用 GPIO として解放する。
    // ST7789 は CS=GND 固定時に MODE 0 では初期化できないため MODE 3 (CPOL=1, CPHA=1) を使う。
    let mut spi = bsp::hal::lpspi::Lpspi::without_pins(lpspi4);
    // BSP の set_spi_clock は分周 half_div を下限3でクランプ → SCKDIV=4 固定。
    // SPI = 132MHz/(4+2) = 約22MHz が実効上限で、ここに何を渡しても 22MHz になる。
    // 実クロックは直後の CCR 直書きで設定するため、この値は形式的なもの。
    spi.disabled(|spi| spi.set_clock_hz(board::LPSPI_FREQUENCY, 24_000_000));
    spi.set_mode(bsp::hal::lpspi::MODE_3);

    // BSP のクランプを外し、CCR を直接書き換えて SPI を高速化する。
    // SCKDIV=2 → 132MHz/(2+2) = 33MHz。これで全画面 DMA 転送が約11msに収まり、
    // フレーム予算(16.7ms)の裏に完全に隠れる (実機計測で wait=0 を確認)。
    // CCR は LPSPI 無効時のみ書けるため MEN をトグルする。DBT/PCSSCK/SCKPCS は
    // half_div=2 相当の 1 (クランプが無ければ hal が算出したはずの値と同一)。
    unsafe {
        const LPSPI4_BASE: u32 = 0x403A_0000;
        let cr = (LPSPI4_BASE + 0x10) as *mut u32; // 制御レジスタ
        let ccr = (LPSPI4_BASE + 0x40) as *mut u32; // クロック構成レジスタ
        let tcr = (LPSPI4_BASE + 0x60) as *mut u32; // 転送コマンドレジスタ
        const SCKDIV: u32 = 2; // 132/(2+2)=33MHz。22MHz に戻すなら 4
        const DLY: u32 = 1; // DBT/PCSSCK/SCKPCS (= half_div-1)

        let men = core::ptr::read_volatile(cr) & 1;
        core::ptr::write_volatile(cr, core::ptr::read_volatile(cr) & !1); // MEN=0
        core::ptr::write_volatile(
            ccr,
            (DLY << 24) | (DLY << 16) | (DLY << 8) | SCKDIV, // SCKPCS|PCSSCK|DBT|SCKDIV
        );
        core::ptr::write_volatile(cr, core::ptr::read_volatile(cr) | men); // MEN 復帰
        // ピンを SPI へ接続する前に SCK のアイドル極性を CPOL=1 (HIGH) へ確定させる。
        core::ptr::write_volatile(tcr, (1 << 31) | (1 << 30) | (1 << 19) | 7);
    }

    let mut spi_sdo = pins.p11;
    let mut spi_sck = pins.p13;
    bsp::hal::iomuxc::lpspi::prepare(&mut spi_sdo);
    bsp::hal::iomuxc::lpspi::prepare(&mut spi_sck);

    // ------- バックライト PWM (P8 = FLEXPWM1_PWMA3) -------
    // 初期状態は 100% 点灯 (PCB 上の N-MOSFET 駆動を想定)。ブレッドボード未配線でも無害。
    let (mut pwm1, (_, _, _, mut sm3)) = flexpwm1;
    sm3.set_debug_enable(true);
    sm3.set_wait_enable(true);
    sm3.set_clock_select(bsp::hal::flexpwm::ClockSelect::Ipg);
    sm3.set_prescaler(bsp::hal::flexpwm::Prescaler::Prescaler8); // 150MHz / 8 = 18.75MHz
    sm3.set_pair_operation(bsp::hal::flexpwm::PairOperation::Independent);
    sm3.set_load_mode(bsp::hal::flexpwm::LoadMode::reload_full());
    sm3.set_load_frequency(1);
    sm3.set_initial_count(&pwm1, 0);
    sm3.set_value(bsp::hal::flexpwm::FULL_RELOAD_VALUE_REGISTER, 1000); // ≈18.75kHz (可聴域外)
    let bl_pwm = bsp::hal::flexpwm::Output::new_a(pins.p8);
    bl_pwm.set_turn_on(&sm3, 0);
    bl_pwm.set_turn_off(&sm3, 1001); // 100% デューティ (常時 HIGH)
    bl_pwm.set_output_enable(&mut pwm1, true);
    sm3.set_load_ok(&mut pwm1);
    sm3.set_running(&mut pwm1, true);

    // ------- バッテリー電圧監視 ADC (P26 = ADC2_IN3) -------
    // PCB の抵抗分圧回路 (4.2V → 2.1V) を接続するピンとして初期化・予約する。
    adc2.calibrate();
    let _vbat_adc = bsp::hal::adc::AnalogInput::new(pins.p26);

    let dc = gpio2.output(pins.p9);
    let dma_channel = dma[0].take().unwrap();

    let display = DmaDisplay::<St7789, _, _>::new(spi, dc, dma_channel);

    // ボタン入力 (2x4 マトリクス, Left 下端 P27-P32 連続)。ピンの GPIO ポートは型で固定されている。
    let input = GpioInput::new(
        &mut gpio1, &mut gpio2, &mut gpio3, &mut gpio4, pins.p27, pins.p28, pins.p29, pins.p30,
        pins.p31, pins.p32,
    );

    // ------- ROM の選択 -------
    // 音声が動いていると、選んでいる間ずっと画面へのノイズ源になる (docs/blackscreen_investigation.md) ので、
    // 音声より先に済ませる。
    #[cfg(not(any(feature = "real-cart", feature = "embed-rom")))]
    let (mut display, mut input) = (display, input);
    #[cfg(not(any(feature = "real-cart", feature = "embed-rom")))]
    let (cart, mut save_writer) = {
        let sd = usdhc::SdCard::new(pins.p42, pins.p43, pins.p44, pins.p45, pins.p46, pins.p47);
        // Safety: ここでしか呼ばない。この構成では、コードも定数も RAM にある (build.rs)。
        let selected =
            unsafe { sd_cart::select(sd, srtc, &mut snvs_lp_core, &mut display, &mut input) };
        display.clear_screen();
        selected
    };

    // ------- SAI2 オーディオ (MAX98357A, I2S, Left L4-L6) -------
    let audio = audio::SaiAudio::new(&mut ccm, sai2, pins.p2, pins.p33, pins.p4, pins.p3);
    unsafe {
        cortex_m::peripheral::NVIC::unmask(bsp::interrupt::SAI2);
    }

    // ------- GB コア -------

    let bootrom = Bootrom::disabled();

    // ------- カートリッジ -------
    #[cfg(feature = "embed-rom")]
    let cart = flash_cart::new(ROM);

    // p33 (A15) は SaiAudio::new() が SAI2_MCLK として IOMUXC を設定済み (MCLK_DIR=0 のため無出力)。
    // ここで GPIO 出力に切り替え直してアドレス線として使う (オーディオより後に初期化する理由)。
    #[cfg(feature = "real-cart")]
    let cart = cartridge::GpioCart::new(
        &mut gpio1,
        &mut gpio2,
        &mut gpio4,
        cartridge::CartPins {
            d0: pins.p14,
            d1: pins.p15,
            d2: pins.p40,
            d3: pins.p41,
            d4: pins.p17,
            d5: pins.p16,
            d6: pins.p22,
            d7: pins.p23,
            a0: pins.p0,
            a1: pins.p1,
            a2: pins.p5,
            a3: pins.p6,
            a4: pins.p7,
            a5: pins.p10,
            a6: pins.p12,
            a7: pins.p24,
            a8: pins.p25,
            a9: pins.p21,
            a10: pins.p20,
            a11: pins.p19,
            a12: pins.p18,
            a13: pins.p39,
            a14: pins.p38,
            // Safety: SAI2 ドライバは MCLK ピンを保持するだけで以後触らない。
            a15: unsafe { bsp::pins::t41::P33::new() },
            n_rd: pins.p34,
            n_wr: pins.p35,
            n_cs: pins.p36,
            n_reset: pins.p37,
        },
    );

    let checksum_ok = header_checksum_ok(&cart);
    let cgb_flag = cart.read(0x143);
    let cart_type = cart.read(0x147);
    let rom_size = cart.read(0x148);
    cart.cancel_prefetch();
    log::info!(
        "cart: cgb_flag=0x{:02X} cart_type=0x{:02X} rom_size=0x{:02X} header_checksum={}",
        cgb_flag,
        cart_type,
        rom_size,
        if checksum_ok { "ok" } else { "NG" }
    );
    #[cfg(feature = "real-cart")]
    if !checksum_ok {
        panic!("cartridge header checksum mismatch (not inserted, wiring, or bus timing)");
    }

    let mut gb_slot = core::mem::MaybeUninit::uninit();
    let gb = GameBoy::init_in_place(&mut gb_slot, bootrom, cart, display, audio, input);
    gb.colorize_gb_cart();

    // ------- メインループ (フレームペーシング + WFI 省電力) -------
    // 一次ペーシングはオーディオが担う: `SaiAudio::push()` がリングバッファ満杯時に
    // ARM `WFI` でスリープ待機するため、エミュレーションは SAI の実消費レート (≈44117 Hz,
    // ≈59.75fps) に正確にロックされつつ、空き時間 (75〜80%) の消費電力を大幅に削減する。
    // GPT1 (1MHz = 1µs/tick, WFI 中も動作) の締切は名目フレーム周期より 5% 速い
    // セーフティキャップに留め、通常は発動しない。
    const FRAME_US_NOMINAL: u32 = (board::PERCLK_FREQUENCY as u64 * 70224 / 4_194_304) as u32;
    const FRAME_US_CAP: u32 = (FRAME_US_NOMINAL as u64 * 100 / 105) as u32;
    let mut next_deadline = gpt1.count().wrapping_add(FRAME_US_CAP);
    // フレーム処理開始時刻 [µs] (ビジーウェイト解除直後)。実処理時間計測の基準。
    let mut frame_start = gpt1.count();

    loop {
        let r = gb.run_frame();

        if r.frame_ready {
            #[cfg(not(any(feature = "real-cart", feature = "embed-rom")))]
            if let Some(writer) = &mut save_writer {
                let (cart, display) = gb.cart_and_display_mut();
                writer.poll(cart, display);
            }

            let now = gpt1.count();
            let blocked = audio::SaiAudio::take_blocked_us();
            // このフレームの実処理時間 (step 群 + draw) を記録。WFI スリープ待機時間は除外する。
            let work = now.wrapping_sub(frame_start).saturating_sub(blocked);
            gb.display_mut().record_work(work, FRAME_US_NOMINAL);

            if (now.wrapping_sub(next_deadline) as i32) >= 0 {
                // 締切超過。オーディオペーシングが効いている通常運転では毎フレーム
                // ここに入る (キャップは名目より速いため)。同期しなおすだけで良い。
                next_deadline = now.wrapping_add(FRAME_US_CAP);
            } else {
                // オーディオが仕事をしていない (停止 or バッファ再充填中) 場合のみ
                // ここに来る。キャップ (+5%) まで待機して暴走を防ぐ。
                while (gpt1.count().wrapping_sub(next_deadline) as i32) < 0 {}
                next_deadline = next_deadline.wrapping_add(FRAME_US_CAP);
            }
            // 待機を終えた地点を次フレームの処理開始基準にする。
            frame_start = gpt1.count();
        }
    }
}
