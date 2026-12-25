# Prefer the selected rustup toolchain on systems with multiple Rust installs.
ifeq ($(strip $(CARGO)$(RUSTC)),)
RUSTUP_BIN := $(dir $(shell rustup which rustc 2>/dev/null))
ifneq ($(RUSTUP_BIN),)
export PATH := $(RUSTUP_BIN):$(PATH)
endif
endif

CARGO ?= cargo
PYTHON ?= python3
K2EMU := target/release/k2emu
ifneq ($(wildcard ../../emulator/src/extern/ymfm/src/ymfm_opl.cpp),)
SYNTHS += --features opl3
endif
ifeq ($(shell uname -s),Darwin)
SYNTHS += --features midi
else ifeq ($(shell pkg-config --atleast-version=2.2 fluidsynth 2>/dev/null && echo yes),yes)
SYNTHS += --features midi
endif

.PHONY: build run firmware test test-basic check
build:
	$(CARGO) build --release --locked $(SYNTHS)

firmware:
	$(PYTHON) -B firmware.py

run: build firmware
	$(K2EMU) $(K2_OPTIONS)

test:
	$(PYTHON) -B test_firmware.py
	$(CARGO) test --release --locked $(SYNTHS)

test-basic: build firmware
	$(K2EMU) --check-basic --expect /2x --png build/boot.png
	$(K2EMU) --core1x --check-basic --expect /1x --png build/boot-core1x.png

check:
	$(CARGO) fmt --check
	$(CARGO) clippy --release --locked --all-targets -- -D warnings
	# CLI tests also build k2emu. Keep the silent binary out of the play path.
	$(CARGO) test --release --locked --no-default-features --target-dir target/no-sound
