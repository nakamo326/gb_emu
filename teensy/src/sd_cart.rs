//! SD カードから選んだ ROM のカートリッジと、セーブの書き戻し。

use core::ptr::addr_of_mut;

use bsp::hal::snvs::{LpCore, srtc};
use gb_core::cartridge::Cartridge;
use gb_core::input::InputSource;
use gb_storage::browser::Entry;
use gb_storage::card::SavedClock;
use gb_storage::gb::{Gb, Selected};
use gb_storage::menu::{Menu, TextScreen, Ui};
use gb_storage::save_sync::SaveSync;
use teensy4_bsp as bsp;

use crate::rom_flash::InternalFlash;
use crate::usdhc::SdCard;

pub type SdCart = Cartridge<&'static [u8], &'static mut [u8]>;

/// ヘッダで指定できる外部 RAM の最大サイズ (128KB)。
const MAX_RAM: usize = 0x20000;
const MAX_ENTRIES: usize = 1024;

struct Buffers {
    ram: [u8; MAX_RAM],
    /// 最後に SD カードへ書いたセーブ
    written: [u8; MAX_RAM],
    entries: [Entry; MAX_ENTRIES],
}

// DMA の転送対象でないため、OCRAM (uninit セクション) に置いて DTCM のスタック予算を節約する。
#[unsafe(link_section = ".uninit.SD_BUFFERS")]
static mut BUFFERS: core::mem::MaybeUninit<Buffers> = core::mem::MaybeUninit::uninit();

/// 本体の時計。VBAT に電池がなければ、電源を切っている間は進まない。
struct WallClock(srtc::Srtc);

impl WallClock {
    /// 時計を合わせていないときの時刻 (2026-01-01)。0 のままだと、セーブをほかのエミュレータへ
    /// 移したときに何十年も経ったことになる。
    const EPOCH: u32 = 1_767_225_600;

    /// セーブの時刻より遅れていれば、時計が止まっていたとみなしてそこから進める。
    fn start(rtc: srtc::Disabled, core: &mut LpCore, saved: Option<u64>) -> Self {
        let mut rtc = rtc.enable(core);
        let floor = saved.and_then(|t| u32::try_from(t).ok()).unwrap_or(0).max(Self::EPOCH);
        if rtc.get() < floor {
            rtc.set(core, floor, 0);
        }
        Self(rtc)
    }

    fn unix_time(&self) -> u64 {
        self.0.get() as u64
    }
}

pub struct SaveWriter {
    sd: SdCard,
    clock: WallClock,
    sync: SaveSync<'static>,
    reported: bool,
}

impl SaveWriter {
    /// 1 フレームに 1 回呼ぶ。
    pub fn poll(&mut self, cart: &mut SdCart, screen: &mut impl TextScreen) {
        let clock = cart.rtc_mut().map(|rtc| {
            if rtc.take_modified() {
                self.sync.mark_clock();
            }
            SavedClock { state: rtc.state(), unix_time: self.clock.unix_time() }
        });
        self.sync.poll(cart.ram(), clock, &mut self.sd);
        if self.sync.has_failed() && !self.reported {
            self.reported = true;
            log::warn!("save: write failed");
            screen.text_line(0, "SAVE FAILED", false);
        }
    }
}

/// ROM を選ばせ、カートリッジを作る。電池のないカートでは、書き戻すものは `None`。
///
/// # Safety
///
/// 1 回だけ呼ぶこと。[`InternalFlash::new`] の条件も満たすこと。
#[inline(never)]
pub unsafe fn select(
    mut sd: SdCard,
    rtc: srtc::Disabled,
    rtc_core: &mut LpCore,
    screen: &mut impl TextScreen,
    input: &mut impl InputSource,
) -> (SdCart, Option<SaveWriter>) {
    // Safety: 1 回しか呼ばれないので、参照はこれだけ。すべて 0 は、どのフィールドでも正しい値。
    let buffers: &'static mut Buffers = unsafe {
        let ptr = addr_of_mut!(BUFFERS) as *mut Buffers;
        ptr.write_bytes(0, 1);
        &mut *ptr
    };
    let mut flash = unsafe { InternalFlash::new() };
    let mut gb = Gb { flash: &mut flash, ram: &mut buffers.ram, selected: None };
    Menu {
        ui: Ui {
            screen,
            input,
            wait_frame: &mut || cortex_m::asm::delay(bsp::board::ARM_FREQUENCY / 60),
            keys: Default::default(),
        },
        entries: &mut buffers.entries,
    }
    .run(&mut sd, &mut gb);
    let Selected { rom_len, save } = gb.selected.expect("menu returned without a ROM");

    log::info!("sd: rom={rom_len} save={}", save.is_some());

    let rom = flash.into_rom(rom_len);
    let ram = &mut buffers.ram[..gb_core::cartridge::ram_size(rom)];
    let written = &mut buffers.written[..ram.len()];
    let writer = save.map(|(map, saved)| {
        let clock = WallClock::start(rtc, rtc_core, saved.map(|s| s.unix_time));
        let sync = SaveSync::new(map, ram, written);
        (SaveWriter { sd, clock, sync, reported: false }, saved)
    });
    let mut cart = Cartridge::new(rom, ram);
    let writer = writer.map(|(writer, saved)| {
        if let (Some(rtc), Some(saved)) = (cart.rtc_mut(), saved) {
            rtc.restore(saved.state, writer.clock.unix_time().saturating_sub(saved.unix_time));
        }
        writer
    });
    (cart, writer)
}
