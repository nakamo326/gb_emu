//! Cortex-M7 (QEMU mps2-an500) 上で `gb-core` の 1 フレームあたり実行命令数を測る。
//!
//! 使い方: `cd tools/m7_bench && cargo run --release`
//!
//! 測れるのは命令数だけで、デュアルイシュー・分岐予測ミス・TCM/実カートの待ちは含まない。
//! ホスト (x86) のベンチと違い Teensy と同じ thumbv7em コードを数えるので、変更前後の相対比較に使う。
//! 命令数が `MAX_INSNS_PER_FRAME` を超えるか、映像・音声のハッシュが変わると失敗で終わる。
#![no_std]
#![no_main]

use core::hint::black_box;
use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;
use cortex_m::peripheral::{SYST, syst::SystClkSource};
use cortex_m_rt::{entry, exception};
use cortex_m_semihosting::{debug, hprintln};
use panic_semihosting as _;

use gb_core::apu::{raw_acc_to_i16, raw_const_to_i16};
use gb_core::bootrom::Bootrom;
use gb_core::gameboy::GameBoy;
use gb_core::input::NullInput;
use gb_core::platform::{AudioSink, CartridgeBus, Display};

#[path = "../../../core/examples/common/cgb_game_rom.rs"]
mod cgb_game_rom;

static mut ROM: [u8; cgb_game_rom::ROM_SIZE] = [0; cgb_game_rom::ROM_SIZE];

/// 実カートの `read_rom_pipelined` と同じく関数呼び出し 1 回分のコストを持たせる。
struct RomCart(&'static [u8; cgb_game_rom::ROM_SIZE]);
impl CartridgeBus for RomCart {
    #[inline(never)]
    fn read(&self, addr: u16) -> u8 {
        self.0[addr as usize & 0x7FFF]
    }
    fn write(&mut self, _: u16, _: u8) {}
}

const FNV_PRIME: u32 = 0x0100_0193;

/// 描画は計測対象外にしたいので、ハッシュ計算は計測停止中のフレームでだけ行う。
struct HashDisplay {
    enabled: bool,
    hash: u32,
}
impl Display for HashDisplay {
    fn draw(&mut self, buffer: &[u16]) {
        if self.enabled {
            for &p in buffer {
                self.hash = (self.hash ^ p as u32).wrapping_mul(FNV_PRIME);
            }
        }
    }
}

/// Teensy の `SaiAudio` 相当の PCM16 変換を行うシンク。
struct PcmSink;
static mut AUDIO_HASH: u32 = 0;
impl PcmSink {
    #[inline(always)]
    fn mix(l: u16, r: u16, count: u32) {
        let f = l as u32 | ((r as u32) << 16);
        unsafe {
            for _ in 0..count {
                AUDIO_HASH = (AUDIO_HASH ^ f).wrapping_mul(FNV_PRIME);
            }
        }
    }
}
impl AudioSink for PcmSink {
    const BATCH_CONST_SAMPLES: bool = true;
    fn push(&mut self, _: f32, _: f32) {}
    #[inline(always)]
    fn push_raw(&mut self, l: u32, r: u32, n: u32) {
        Self::mix(raw_acc_to_i16::<20>(l, n) as u16, raw_acc_to_i16::<20>(r, n) as u16, 1);
    }
    #[inline(always)]
    fn push_raw_const(&mut self, l: u32, r: u32, count: u32) {
        Self::mix(raw_const_to_i16::<20>(l) as u16, raw_const_to_i16::<20>(r) as u16, count);
    }
}

type Gb = GameBoy<RomCart, HashDisplay, PcmSink, NullInput>;
static mut GB: MaybeUninit<Gb> = MaybeUninit::uninit();

static mut SYST_WRAPS: u32 = 0;
const SYST_RELOAD: u32 = 0x00FF_FFFF;
/// SysTick は 25MHz、`-icount shift=0` では 1 命令 = 1ns なので 1 tick = 40 命令。
const INSNS_PER_TICK: u64 = 40;

#[exception]
fn SysTick() {
    unsafe { SYST_WRAPS += 1 };
}

fn ticks() -> u64 {
    let wraps = unsafe { addr_of_mut!(SYST_WRAPS).read_volatile() } as u64;
    wraps * (SYST_RELOAD as u64 + 1) + (SYST_RELOAD - SYST::get_current()) as u64
}

/// 実測 878,570 に約 3% の余裕。コンパイラの更新による揺れを除き、超えたら高速パスの性能低下を疑う。
/// 速くしたときは、元に戻ったことに気づけるよう下げる。
const MAX_INSNS_PER_FRAME: u64 = 900_000;
const VIDEO_HASH: u32 = 0x0019_31a7;
const AUDIO_HASH_EXPECTED: u32 = 0x993c_9d71;

const WARMUP_FRAMES: usize = 60;
const MEASURE_FRAMES: usize = 120;
const HASH_FRAMES: usize = 64;

#[entry]
fn main() -> ! {
    let mut cp = cortex_m::Peripherals::take().unwrap();
    cp.SYST.set_clock_source(SystClkSource::Core);
    cp.SYST.set_reload(SYST_RELOAD);
    cp.SYST.clear_current();
    cp.SYST.enable_counter();
    cp.SYST.enable_interrupt();

    let rom = unsafe { &mut *addr_of_mut!(ROM) };
    cgb_game_rom::build(rom);
    let gb = GameBoy::init_in_place(
        // static の絶対アドレスが定数伝播すると実機 (スタック上の GameBoy) と別コードになる。
        black_box(unsafe { &mut *addr_of_mut!(GB) }),
        Bootrom::disabled(),
        RomCart(rom),
        HashDisplay { enabled: false, hash: 0 },
        PcmSink,
        NullInput,
    );

    for _ in 0..WARMUP_FRAMES {
        gb.run_frame();
    }
    let t0 = ticks();
    for _ in 0..MEASURE_FRAMES {
        gb.run_frame();
    }
    let insns = (ticks() - t0) * INSNS_PER_TICK / MEASURE_FRAMES as u64;
    hprintln!("insns/frame: {} (上限 {})", insns, MAX_INSNS_PER_FRAME);

    gb.display_mut().enabled = true;
    for _ in 0..HASH_FRAMES {
        gb.run_frame();
    }
    let hashes = (gb.display_mut().hash, unsafe { addr_of_mut!(AUDIO_HASH).read() });
    hprintln!("video hash : {:08x}", hashes.0);
    hprintln!("audio hash : {:08x}", hashes.1);
    hprintln!("cpu state  : {:?} {:?}", gb.debug_cpu(), gb.debug_regs());

    let slow = insns > MAX_INSNS_PER_FRAME;
    let changed = hashes != (VIDEO_HASH, AUDIO_HASH_EXPECTED);
    if slow {
        hprintln!("NG: 命令数が上限を超えた");
    }
    if changed {
        hprintln!("NG: 映像か音声が変わった。意図した変更なら期待値のハッシュを更新する");
    }
    debug::exit(if slow || changed { debug::EXIT_FAILURE } else { debug::EXIT_SUCCESS });
    loop {}
}
