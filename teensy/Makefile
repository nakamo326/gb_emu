RUSTC         := $(shell rustup which rustc)
RUSTC_HOST    := $(shell $(RUSTC) -vV 2>&1 | sed -n 's/^host: //p')
RUSTC_SYSROOT := $(shell $(RUSTC) --print sysroot)
OBJCOPY       := $(RUSTC_SYSROOT)/lib/rustlib/$(RUSTC_HOST)/bin/rust-objcopy

CARGO      := cargo
TARGET     := thumbv7em-none-eabihf
TEENSY_MCU := TEENSY41
# WSL からは Windows 側の teensy_loader_cli.exe を呼ぶことで USB 書き込みが安定する。
# 上書き例: make flash TEENSY_CLI="/mnt/c/Users/nakam/bin/teensy_loader_cli.exe"
TEENSY_CLI := teensy_loader_cli

ELF := target/$(TARGET)/release/gb-teensy
HEX := target/$(TARGET)/release/gb-teensy.hex

# 既定では、SD カードの ROM を選んで動かす。
# 実カートリッジから読む場合: make FEATURES=real-cart build
FEATURES ?=

# ROM を埋め込む場合: make ROM=../blargg/cgb-acid2.gbc build
# SD カード版の実機確認が済んだら廃止する。
ROM ?=
ifneq ($(ROM),)
override FEATURES += embed-rom
endif

GBA_ELF := target/$(TARGET)/release/gba-teensy
GBA_HEX := target/$(TARGET)/release/gba-teensy.hex
# GBA 用 ROM パス（未指定時は同梱の jsmolka/ppu_shades.gba を埋め込む）。
# 例: make GBA_ROM=/path/to/game.gba gba-flash
GBA_ROM ?=

.PHONY: build build-debug hex flash deploy clean gba-build gba-hex gba-flash log

build:
	GB_ROM="$(abspath $(ROM))" RUSTC="$(RUSTC)" $(CARGO) build --bin gb-teensy --target $(TARGET) --release --features "$(FEATURES)"

build-debug:
	GB_ROM="$(abspath $(ROM))" RUSTC="$(RUSTC)" $(CARGO) build --bin gb-teensy --target $(TARGET) --features "$(FEATURES)"

hex: build
	LD_LIBRARY_PATH="$(RUSTC_SYSROOT)/lib" $(OBJCOPY) -O ihex $(ELF) $(HEX)
	@echo "Generated: $(HEX)"

flash: hex
	@if echo "$(TEENSY_CLI)" | grep -qi '\.exe$$'; then \
		HEX_ARG="$$(wslpath -w '$(HEX)')"; \
	else \
		HEX_ARG="$(HEX)"; \
	fi; \
	echo "$(TEENSY_CLI) --mcu=$(TEENSY_MCU) -w -v $$HEX_ARG"; \
	$(TEENSY_CLI) --mcu=$(TEENSY_MCU) -w -v "$$HEX_ARG"

deploy: flash

gba-build:
	GBA_ROM="$(GBA_ROM)" RUSTC="$(RUSTC)" $(CARGO) build --bin gba-teensy --target $(TARGET) --release --features gba

gba-hex: gba-build
	LD_LIBRARY_PATH="$(RUSTC_SYSROOT)/lib" $(OBJCOPY) -O ihex $(GBA_ELF) $(GBA_HEX)
	@echo "Generated: $(GBA_HEX)"

# カートリッジの時計の初期値にする、現地時間の 1970-01-01 からの秒数
gba-flash: export GBA_LOCAL_TIME = $(shell python3 -c 'import calendar, time; print(calendar.timegm(time.localtime()))')
gba-flash: gba-hex
	@if echo "$(TEENSY_CLI)" | grep -qi '\.exe$$'; then \
		HEX_ARG="$$(wslpath -w '$(GBA_HEX)')"; \
	else \
		HEX_ARG="$(GBA_HEX)"; \
	fi; \
	echo "$(TEENSY_CLI) --mcu=$(TEENSY_MCU) -w -v $$HEX_ARG"; \
	$(TEENSY_CLI) --mcu=$(TEENSY_MCU) -w -v "$$HEX_ARG"

# WSL2 から USB シリアルログを読む。オプションは python3 ../tools/serial_log.py --help
log:
	python3 ../tools/serial_log.py

clean:
	$(CARGO) clean
