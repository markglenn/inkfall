# Inkfall

E-reader firmware in Rust for the **Xteink X4 Pro** (ESP32-S3, 800x480 e-paper,
GT911 touch). Hardware notes: [docs/hardware-x4pro.md](docs/hardware-x4pro.md).

## Layout

| Path | What | Toolchain |
|---|---|---|
| `crates/core` | `no_std` + `alloc` app: framebuffer, input, text layout, UI state machine | stock Rust |
| `crates/epub` | `no_std` EPUB container reading: zip, OPF metadata/spine/cover, nav/NCX table of contents | stock Rust |
| `crates/sim` | Desktop simulator (SDL2) running the same core; a folder plays the SD card | stock Rust |
| `firmware/` | ESP32-S3 binary (esp-hal + embassy): hardware drivers + core | Espressif `esp` toolchain (`espup`) |

All the reader logic lives in `core` and is written against two seams: the
`Panel` trait (put a framebuffer on glass with a full or fast refresh) and the
`Storage` trait. The simulator and the firmware each implement those seams, and
nothing else differs between them.

## Develop

The simulator reads fonts from the card, as the device will:
`sdcard/fonts/ui-regular.ttf`, `ui-bold.ttf` and `reader.ttf`. Any TTF/OTF
works. For placeholders, copy the Liberation fonts (SIL OFL) from your system:

```sh
cp /usr/share/fonts/liberation/LiberationSans-Regular.ttf sdcard/fonts/ui-regular.ttf
cp /usr/share/fonts/liberation/LiberationSans-Bold.ttf    sdcard/fonts/ui-bold.ttf
cp /usr/share/fonts/liberation/LiberationSerif-Regular.ttf sdcard/fonts/reader.ttf
```

```sh
cargo test --workspace                       # unit tests (layout, paging, refresh policy)
cargo run -p inkfall-sim                     # window; books from ./sdcard
cargo run -p inkfall-sim -- --sd ~/books
cargo run -p inkfall-sim -- --keys power,next,next --shot page.png   # headless, for CI/regression
```

Simulator keys: Left/A = prev button, Right/D/Space = next, Enter/P = power,
H/Backspace = Home pad, mouse click = touch, Esc/Q = quit. A full refresh
flashes the window the way the panel flashes.

## Path to hardware

1. **Simulator** for all UI and reader work (this repo, today).
2. **QEMU (Espressif fork, ESP32-S3)** to boot the real firmware binary and
   exercise everything except the panel, touch and SD card: allocator/PSRAM
   sizing, panics, logging, the boot path.
3. **Device.** First take and verify the 16 MB stock backup, then flash. Left
   button + reset is the ROM-download recovery path.

## Firmware

One-time setup: `rustup`, then `cargo install --locked espup espflash` and
`espup install --targets esp32s3`. espup also writes `~/export-esp.sh`; we don't
use it. Instead, the shell configs (`~/.bashrc`, `~/.zshenv`,
`~/.config/fish/config.fish`) put the Xtensa linker
(`~/.rustup/toolchains/esp/xtensa-esp-elf/*/xtensa-esp-elf/bin`) on `PATH`.

```sh
cd firmware
cargo build --release          # build for the X4 Pro
scripts/qemu.sh                # boot it in Espressif's QEMU (no device)
scripts/backup-stock.sh        # ONCE, device attached: full 16 MiB backup to ../backups/
cargo run --release            # flash + serial monitor; refuses until the backup exists
```

The pin map is in `firmware/src/board.rs`.
