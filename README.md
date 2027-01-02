# gb_emu

[![check](https://github.com/nakamo326/gb_emu/actions/workflows/ci.yml/badge.svg)](https://github.com/nakamo326/gb_emu/actions/workflows/ci.yml)

A Game Boy / Game Boy Color emulator in Rust for the Teensy 4.1. It can read a physical cartridge directly over GPIO,
with no FPGA, and drives an SPI LCD and I2S audio. The repository also contains a handheld PCB and shell.

## Status

| Part | State |
|---|---|
| GB / GBC core (`core/`) | Works. `no_std`, no heap allocation |
| Teensy 4.1 running ROMs from a microSD card | Implemented, with saves and the MBC3 clock kept on the card. **Not yet run on real hardware**; see the [open checks](docs/hardware_verification.md) (Japanese) |
| Teensy 4.1 with the ROM embedded in flash | DMG and CGB games were confirmed running on real hardware in July 2026; the core has changed since. Saves are lost at power-off. To be removed once the microSD version is confirmed |
| Teensy 4.1 reading a physical cartridge | Implemented. The current version has **not been fully verified on real hardware**; see the [open checks](docs/hardware_verification.md) (Japanese) |
| Handheld PCB and shell (`pcb/`, `shell/`) | Designed. The pre-order checklist is not finished |
| GBA core (`gba/`) | **Experimental**. Graphics, sound, all save types, and the cartridge clock; no link cable. The Teensy 4.1 build loads ROMs and keeps saves on a microSD card, but that has **not been verified on real hardware** |

## Accuracy

The CPU and its memory accesses are timed to the M-cycle. The length of mode 3
follows the scroll position, the window, and the sprites, rounded to the M-cycle. The PPU draws a whole line at a time;
if the scroll, a palette, or another drawing register changes in the middle of a line, it draws the part before the
change first, so such effects are accurate to about 4 pixels.

Hardware behavior is left out on purpose when we cannot explain how it would affect a game, even if a test ROM checks it.
[known_limitations_tests.rs](core/src/known_limitations_tests.rs) lists what is missing and which ROMs fail because of it.

The core has two ways to run: `step()` advances one M-cycle at a time, and `run_frame()` executes whole instructions
between hardware events so that it is fast enough for the Teensy. Tests run thousands of random programs on both and
require the CPU state, memory, video, and audio to match.

Test ROM results for [GB / GBC](docs/test_rom_results.md) and [GBA](docs/gba_test_rom_results.md) list what passes and
what fails. CI reruns the ROMs and fails if the lists are out of date.

## Building

You need [rustup](https://rustup.rs/). There is no desktop front end; the host tools run a ROM without a display:

```bash
cargo run -p gb-host --release --example test_rom path/to/test.gb        # print the result of a blargg test ROM
cargo run -p gb-host --release --example conformance path/to/test-roms failures.txt   # run a whole collection
cargo run -p gba-core --release --example headless path/to/game.gba 600 out.ppm out.wav   # GBA: save the last frame and the sound
```

To flash a Teensy 4.1, install [teensy_loader_cli](https://www.pjrc.com/teensy/loader_cli.html), then:

```bash
cd teensy
make flash                         # choose a ROM from the built-in microSD slot
make FEATURES=real-cart flash      # read a physical cartridge
make ROM=/path/to/game.gb flash    # embed a ROM
```

The [setup guide](docs/teensy_setup_guide.md) covers parts and wiring. The cartridge runs at 5 V and the Teensy is not
5 V tolerant, so a physical cartridge needs the [level shifters](docs/real_cart_wiring.md). Both guides are in Japanese.

Original Game Boy games are shown in the colors a Game Boy Color picks for them. Choosing the colors with the buttons at
startup is not supported.

No game ROMs or boot ROM are included, and none are needed to build: the core starts from the state the boot ROM
leaves behind.

## Development

`tools/check.sh` runs everything CI does: tests, test ROM results, Teensy builds, and an instruction-count benchmark on
an emulated Cortex-M7. It needs `qemu-system-arm`, `python3`, and `curl`.

| Directory | Contents |
|---|---|
| `core/` | GB / GBC core |
| `gba/` | GBA core |
| `storage/` | GB and GBA ROMs and saves on the microSD card, independent of the hardware |
| `teensy/` | Firmware |
| `host/` | Command-line tools for investigation |
| `tools/` | Checks and benchmarks |
| `pcb/`, `shell/` | Scripts that generate the board and the shell, and their output |
| `docs/` | Wiring, design decisions, and hardware notes (Japanese) |

Code comments and commit messages are in Japanese.

## Similar projects

- [Game Bub](https://github.com/elipsitz/gamebub): an FPGA handheld that plays physical GB, GBC, and GBA cartridges
- [PicoDMG](https://github.com/dodger-one/PicoDMG): a Game Boy emulator for RP2040 and RP2350 boards that picks the ROM by scanning a cartridge's NFC tag

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option, except for the
[third-party material](THIRD_PARTY.md). Unless you state otherwise, any contribution you submit is dual licensed as
above, without additional terms.

Game Boy is a trademark of Nintendo. This project is not affiliated with Nintendo.
