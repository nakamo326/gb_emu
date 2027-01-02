# Third-party material

Everything in this repository is licensed under MIT OR Apache-2.0, at your option, except the material below.

| Files | Source | License |
|---|---|---|
| Cartridge slot footprint in `pcb/generate_pcb.py`, and the board files generated from it in `pcb/gb_teensy_handheld/` | `GameBoy_Cartridge_AGS_1x32-1MP_P1.50mm_Socket_Horizontal` from [gekkio-kicad-libs](https://github.com/Gekkio/gekkio-kicad-libs) by Joonas Javanainen. Changed: pad coordinates transcribed to Python, mounting pads left unnumbered, silkscreen text added | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) |
| `Opcodes.json` | [gb-opcodes](https://github.com/gbdev/gb-opcodes), unchanged | [CC0 1.0](https://creativecommons.org/publicdomain/zero/1.0/) |
| Tables in `core/src/compat_colors.rs` | Title checksums and color palettes from [SameBoy](https://github.com/LIJI32/SameBoy) `BootROMs/cgb_boot.asm` by Lior Halphon. Changed: transcribed to Rust, SameBoy's own extra palettes left out | [Expat (MIT)](core/LICENSE-SameBoy) |
| `core/testdata/`, `gba/testdata/` | Test ROMs. Each directory has a README with the source | See the `LICENSE` in each directory |
| `teensy/teensy4-fcb/` | [teensy4-fcb](https://github.com/mciantyre/teensy4-rs) 0.4.0 by Ian McIntyre. Changed: flash size and clock set for the Teensy 4.1 | MIT OR Apache-2.0 |
| `teensy/src/gba/psram.rs` | PSRAM setup sequence and register values from `teensy4/startup.c` in the [Teensyduino core library](https://github.com/PaulStoffregen/cores), © PJRC.COM, LLC. Changed: ported to Rust, read-back check added | [MIT with an added condition](https://github.com/PaulStoffregen/cores/blob/master/teensy4/startup.c) |
| `teensy/src/usdhc.rs` | Card setup sequence and clock settings from `TeensySdio.cpp` in [SdFat](https://github.com/greiman/SdFat), © Bill Greiman. Changed: rewritten in Rust with polled transfers and error recovery | [MIT](https://github.com/greiman/SdFat/blob/master/LICENSE.md) |
