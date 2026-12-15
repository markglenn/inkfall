#!/usr/bin/env bash
# Run the firmware in Espressif's QEMU (ESP32-S3), no device needed: the real
# app, Lua screens and all, on the emulated chip, with 8 MB of PSRAM like the
# X4 Pro.
#
# Stand-ins for what QEMU does not emulate (see firmware/src/qemu/):
# - screen: QEMU's virtual RGB display in an SDL window, in the panel's four
#   gray levels. It is capped at 800x600, so the page is shown as the panel
#   scans it, 800x480: turned a quarter to the left. A full refresh flashes.
# - card: sdcard/ (or $INKFALL_CARD) is compiled into the image at build time,
#   minus .inkfall/ and files over 4 MB. Positions are kept in RAM only.
# - buttons: keys typed in THIS terminal (not the window): a or Left = prev,
#   d, Right or Space = next, Enter or p = power, h = home, s = sleep,
#   Down/Up = swipe down from the top (the quick menu) / back up.
#
# Timings in the log are QEMU's, not the device's: the order of magnitude only.
# Ctrl-C quits.
#   firmware/scripts/qemu.sh              # window
#   firmware/scripts/qemu.sh --headless   # serial log only
set -euo pipefail
here="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
qemu="${ESP_QEMU:-$HOME/.local/share/esp-qemu/qemu/bin/qemu-system-xtensa}"
[[ -x "$qemu" ]] || { echo "qemu.sh: Espressif QEMU not found at $qemu (set ESP_QEMU)." >&2; exit 1; }
display=(-display sdl,window-close=on)
case "${1:-}" in
  --headless) display=(-display none) ;;
  "") ;;
  *) echo "usage: qemu.sh [--headless]" >&2; exit 2 ;;
esac
cd "$here"
cargo build --release --no-default-features --features qemu
elf=target/xtensa-esp32s3-none-elf/release/firmware
img=target/qemu-flash.bin
espflash save-image --chip esp32s3 --merge --flash-size 16mb "$elf" "$img"
echo "qemu.sh: booting. Keys go in this terminal: a/Left prev, d/Right/Space next, Enter/p power, h home, s sleep. Ctrl-C quits." >&2
exec "$qemu" -machine esp32s3 -m 8M "${display[@]}" -monitor none \
  -chardev stdio,id=console,signal=on -serial chardev:console \
  -drive file="$img",if=mtd,format=raw \
  -global driver=timer.esp32s3.timg,property=wdt_disable,value=true
