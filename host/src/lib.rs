//! PC 上で ROM を動かすための補助。

use gb_core::cartridge::{self, Cartridge};

pub fn load_cartridge(path: &str) -> std::io::Result<Cartridge<Vec<u8>, Vec<u8>>> {
    let rom = std::fs::read(path)?;
    let ram = vec![0; cartridge::ram_size(&rom)];
    Ok(Cartridge::new(rom, ram))
}
