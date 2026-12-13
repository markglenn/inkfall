#!/usr/bin/env bash
# Read the X4 Pro's entire 16 MiB flash (bootloader, partitions, both stock
# apps, NVS calibration) into backups/. Reads twice and compares, so a flaky
# pogo connection can't leave you with a silently corrupt backup.
# Restore later with: espflash write-bin 0x0 backups/x4pro-stock.bin
set -euo pipefail
root="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"
mkdir -p "$root/backups"
out="$root/backups/x4pro-stock.bin"
if [[ -e "$out" ]]; then
  echo "backup-stock: $out already exists; refusing to overwrite it." >&2
  exit 1
fi
espflash read-flash --chip esp32s3 0x0 0x1000000 "$out.pass1"
espflash read-flash --chip esp32s3 0x0 0x1000000 "$out.pass2"
if ! cmp -s "$out.pass1" "$out.pass2"; then
  echo "backup-stock: the two reads differ; check the dongle and try again." >&2
  exit 1
fi
mv "$out.pass1" "$out"
rm "$out.pass2"
sha256sum "$out" | tee "$out.sha256"
echo "backup-stock: saved $out. Copy it somewhere off this machine too."
