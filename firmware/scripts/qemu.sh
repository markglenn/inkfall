#!/usr/bin/env bash
# Run the firmware in Espressif's QEMU (ESP32-S3), no device needed: the real
# app, Lua screens and all, on the emulated chip, with 8 MB of PSRAM like the
# X4 Pro.
#
# Stand-ins for what QEMU does not emulate (see firmware/src/qemu/):
# - screen: the simulator's window (inkfall-sim --qemu), which starts QEMU
#   and gets each frame over UART1: upright, pixel for pixel, in the same
#   grays and frontlight as the simulator. QEMU's own display is off (it is
#   capped at 800x600, gets scaled by the desktop, and grabs the keyboard).
# - card: sdcard/ (or $INKFALL_CARD), served by the window over the same
#   UART, file by file: any size, and what the app writes stays (reading
#   positions in .inkfall/, converted typefaces), as with the simulator.
# - buttons: the simulator's keys and mouse, in the window (holds too).
#   Keys typed in this terminal also work: a/Left prev, d/Right/Space next,
#   Enter/p power, h home, s sleep, P/H hold power/home, Down/Up quick menu.
#
# Timings in the log are QEMU's, not the device's: the order of magnitude only.
# Closing the window, Esc or Ctrl-C quits.
#   firmware/scripts/qemu.sh              # window
#   firmware/scripts/qemu.sh --headless   # no window: serial log, terminal keys
set -euo pipefail
here="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
qemu="${ESP_QEMU:-$HOME/.local/share/esp-qemu/qemu/bin/qemu-system-xtensa}"
[[ -x "$qemu" ]] || { echo "qemu.sh: Espressif QEMU not found at $qemu (set ESP_QEMU)." >&2; exit 1; }
headless=
case "${1:-}" in
  --headless) headless=1 ;;
  "") ;;
  *) echo "usage: qemu.sh [--headless]" >&2; exit 2 ;;
esac
cd "$here"
cargo build --release --no-default-features --features qemu
elf=target/xtensa-esp32s3-none-elf/release/firmware
img=target/qemu-flash.bin
espflash save-image --chip esp32s3 --merge --flash-size 16mb "$elf" "$img"
run=("$qemu" -machine esp32s3 -m 8M -display none -monitor none
  -chardev stdio,id=console,signal=on -serial chardev:console
  -drive file="$img",if=mtd,format=raw
  -global driver=timer.esp32s3.timg,property=wdt_disable,value=true)
card="${INKFALL_CARD:-$here/../sdcard}"
(cd .. && cargo build --release -p inkfall-sim)
if [[ -n "$headless" ]]; then
  # The window still serves the card; it is just drawn nowhere.
  export SDL_VIDEODRIVER=offscreen
  echo "qemu.sh: booting, card $card. Keys: a/Left prev, d/Right/Space next, Enter/p power, h home, s sleep. Ctrl-C quits." >&2
else
  echo "qemu.sh: booting, card $card. Keys and mouse in the window (or keys here). Esc, closing the window or Ctrl-C quits." >&2
fi
exec ../target/release/inkfall-sim --sd "$card" --qemu -- "${run[@]}"
