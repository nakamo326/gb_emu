//! 各ソースの単体テストが共有する補助。命令は手アセンブルしたオペコードを IWRAM に置いて実行する。

use crate::gba::Gba;
#[cfg(feature = "scanline-only")]
use crate::ppu::{HEIGHT, ScanlineSink, WIDTH};

pub const IWRAM: u32 = 0x0300_0000;

#[cfg(feature = "scanline-only")]
pub struct NullSink;
#[cfg(feature = "scanline-only")]
impl ScanlineSink for NullSink {
    fn on_scanline(&mut self, _y: usize, _line: &[u16; WIDTH]) {}
}

#[cfg(feature = "scanline-only")]
pub struct CaptureSink {
    pub fb: Vec<u16>,
}
#[cfg(feature = "scanline-only")]
impl CaptureSink {
    pub fn new() -> Self {
        Self { fb: vec![0; WIDTH * HEIGHT] }
    }
}
#[cfg(feature = "scanline-only")]
impl ScanlineSink for CaptureSink {
    fn on_scanline(&mut self, y: usize, line: &[u16; WIDTH]) {
        self.fb[y * WIDTH..y * WIDTH + WIDTH].copy_from_slice(line);
    }
}

pub fn step_gba(gba: &mut Gba) -> bool {
    #[cfg(not(feature = "scanline-only"))]
    {
        gba.step()
    }
    #[cfg(feature = "scanline-only")]
    {
        gba.step_with_sink(&mut NullSink)
    }
}

/// ARM 命令列を IWRAM に置いた状態の Gba を作る（PC は先頭を指す）
pub fn setup(instrs: &[u32]) -> Gba {
    let mut gba = Gba::new(vec![], None);
    for (i, &op) in instrs.iter().enumerate() {
        gba.bus.write32(IWRAM + i as u32 * 4, op);
    }
    gba.cpu.regs[15] = IWRAM;
    gba
}

pub fn step(gba: &mut Gba, n: usize) {
    for _ in 0..n {
        gba.cpu.step(&mut gba.bus);
    }
}
