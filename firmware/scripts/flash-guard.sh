#!/usr/bin/env bash
# Cargo runner for `cargo run`. Refuses to write to the reader until a full
# 16 MiB stock backup exists, because Xteink publishes no image to restore from.
# Run scripts/backup-stock.sh first.
set -euo pipefail
root="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"
backup="$root/backups/x4pro-stock.bin"
size=$(stat -c %s "$backup" 2>/dev/null || echo 0)
if [[ "$size" -ne 16777216 ]]; then
  echo "flash-guard: no complete stock backup at $backup (found $size bytes, need 16777216)." >&2
  echo "flash-guard: run firmware/scripts/backup-stock.sh with the pogo dongle attached first." >&2
  echo "flash-guard: to test without the device, use firmware/scripts/qemu.sh." >&2
  exit 1
fi
exec espflash flash --monitor --chip esp32s3 --flash-size 16mb "$@"
