#!/usr/bin/env bash
# Boot the firmware in Espressif's QEMU (ESP32-S3), no device needed.
# Emulates the CPU, memory, flash, timers and UART console; NOT the e-paper
# panel, GT911 touch or SD card: there is no screen, only the serial log.
# Ctrl-C quits.
#   firmware/scripts/qemu.sh            # release build
set -euo pipefail
here="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
qemu="${ESP_QEMU:-$HOME/.local/share/esp-qemu/qemu/bin/qemu-system-xtensa}"
[[ -x "$qemu" ]] || { echo "qemu.sh: Espressif QEMU not found at $qemu (set ESP_QEMU)." >&2; exit 1; }
cd "$here"
cargo build --release --no-default-features --features qemu
elf=target/xtensa-esp32s3-none-elf/release/firmware
img=target/qemu-flash.bin
espflash save-image --chip esp32s3 --merge --flash-size 16mb "$elf" "$img"
echo "qemu.sh: booting in QEMU (serial log only, no screen). Ctrl-C quits." >&2
exec "$qemu" -machine esp32s3 -m 8M -display none -monitor none \
  -chardev stdio,id=console,signal=on -serial chardev:console \
  -drive file="$img",if=mtd,format=raw \
  -global driver=timer.esp32s3.timg,property=wdt_disable,value=true
