//! blargg 形式の検証 ROM を実行し、シリアルまたは外部 RAM に出た結果を表示する。
//!
//! 使い方: cargo run -p gb-host --release --example test_rom <rom.gb> [seconds]

use gb_core::bootrom::Bootrom;
use gb_core::gameboy::GameBoy;
use gb_core::input::NullInput;
use gb_core::mmu::Mmu;
use gb_core::platform::{NullAudio, NullDisplay};
use gb_host::load_cartridge;

fn main() {
    let mut args = std::env::args().skip(1);
    let rom_path = args.next().expect("usage: test_rom <rom.gb> [seconds]");
    let seconds: u64 = args.next().map(|s| s.parse().unwrap()).unwrap_or(120);

    let cart = load_cartridge(&rom_path).expect("failed to load ROM");
    let mmu = Mmu::new(Bootrom::disabled(), cart);
    let mut gb = GameBoy::new(mmu, NullDisplay, NullAudio, NullInput);

    let finished = (0..1_048_576 * seconds).any(|_| {
        gb.step();
        gb.mmu().test.test_done
    });
    for output in [&gb.mmu().test.serial_log[..], &gb.mmu().test.ram_text_buf[..]] {
        print!("{}", String::from_utf8_lossy(output));
    }
    println!();
    if !finished {
        eprintln!("{seconds} 秒ぶん実行しても結果が出ませんでした");
        std::process::exit(1);
    }
}
