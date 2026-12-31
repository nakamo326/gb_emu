//! `--no-default-features`（完全 `no_std` / ゼロ `alloc` 構成）の実動作テスト。
//!
//! Teensy 4.1 等のマルチ階層 SRAM（DTCM / OCRAM2 / PSRAM）を想定した
//! [`Gba::new_static`] + [`GbaMemory`] + [`ScanlineSink`] の動作・サイズを検証する。
#![cfg(not(feature = "alloc"))]

use gba_core::bus::{Bus, EWRAM_SIZE, GbaMemory, IWRAM_SIZE, SAVE_SIZE};
use gba_core::cpu::Cpu;
use gba_core::gba::Gba;
use gba_core::ppu::{HEIGHT, OAM_SIZE, PALETTE_SIZE, Ppu, ScanlineSink, VRAM_SIZE, WIDTH, encode_color};

const IWRAM: u32 = 0x0300_0000;

struct VerifySink {
    lines_seen: usize,
    pixel_10_5: u16,
    pixel_0_0: u16,
}

impl ScanlineSink for VerifySink {
    fn on_scanline(&mut self, y: usize, line: &[u16; WIDTH]) {
        assert_eq!(y, self.lines_seen);
        if y == 0 {
            self.pixel_0_0 = line[0];
        }
        if y == 5 {
            self.pixel_10_5 = line[10];
        }
        self.lines_seen += 1;
    }
}

#[test]
fn static_memory_layout_and_scanline_execution() {
    // 構造体フットプリントが DTCM に十分余裕をもって収まることを検証
    assert!(core::mem::size_of::<Cpu>() <= 256);
    assert!(core::mem::size_of::<Ppu>() <= 2560);
    assert!(core::mem::size_of::<Bus>() <= 7168);
    assert!(core::mem::size_of::<Gba>() <= 7424);

    // 外部静的メモリを模倣（実機では DTCM / OCRAM2 の #[link_section] static mut）
    let mem = GbaMemory {
        iwram: Box::leak(vec![0u8; IWRAM_SIZE].into_boxed_slice().try_into().unwrap()),
        vram: Box::leak(vec![0u8; VRAM_SIZE].into_boxed_slice().try_into().unwrap()),
        palette: Box::leak(vec![0u8; PALETTE_SIZE].into_boxed_slice().try_into().unwrap()),
        oam: Box::leak(vec![0u8; OAM_SIZE].into_boxed_slice().try_into().unwrap()),
        ewram: Box::leak(vec![0u8; EWRAM_SIZE].into_boxed_slice().try_into().unwrap()),
        save: Box::leak(vec![0xFFu8; SAVE_SIZE].into_boxed_slice().try_into().unwrap()),
        #[cfg(not(feature = "scanline-only"))]
        framebuffer: Box::leak(
            vec![0u16; WIDTH * HEIGHT].into_boxed_slice().try_into().unwrap(),
        ),
    };

    // ROM に RL 圧縮データ (8 バイトの 0x5A) を配置
    let mut rom_vec = vec![0u8; 0x200];
    let rl_hdr = 0x30u32 | (8u32 << 8);
    rom_vec[0x100..0x104].copy_from_slice(&rl_hdr.to_le_bytes());
    rom_vec[0x104] = 0x80 | 5; // 8 バイト繰り返し
    rom_vec[0x105] = 0x5A;
    let rom: &'static [u8] = Box::leak(rom_vec.into_boxed_slice());

    let mut gba = Gba::new_static(rom, None, mem);

    // IWRAM に SWI 0x15 (RLUnCompVram) + 無限ループを配置
    gba.bus.write32(IWRAM, 0xEF15_0000); // SWI 0x15
    gba.bus.write32(IWRAM + 4, 0xEAFF_FFFE); // B self
    gba.cpu.regs[15] = IWRAM;
    gba.cpu.regs[0] = 0x0800_0100;
    gba.cpu.regs[1] = 0x0600_4000;

    // Mode 3 + BG2、(10, 5) に赤を描画
    gba.bus.write16(0x0400_0000, 0x0403);
    gba.bus.write16(0x0600_0000 + ((5 * WIDTH + 10) * 2) as u32, 0x001F);

    let mut sink = VerifySink {
        lines_seen: 0,
        pixel_10_5: 0,
        pixel_0_0: 0xFFFF,
    };
    gba.run_frame_with_sink(&mut sink);

    assert_eq!(sink.lines_seen, HEIGHT);
    assert_eq!(sink.pixel_10_5, encode_color(0x001F));
    assert_eq!(sink.pixel_0_0, 0);
    // SWI RLUnCompVram の伸長結果を検証
    assert_eq!(&gba.bus.ppu.vram[0x4000..0x4008], &[0x5A; 8]);
}
