#!/usr/bin/env bash
# Build the card's bitmap fonts (sdcard/fonts/*.ifnt) from fonts-src/.
#
# fonts-src/ holds the original fonts (SIL OFL, from github.com/google/fonts):
#   Literata[opsz,wght].ttf, Literata-Italic[opsz,wght].ttf,
#   AtkinsonHyperlegible-Regular.ttf, AtkinsonHyperlegible-Bold.ttf
# Extra arguments go to every inkfall-fontgen run (e.g. --charset all, --bpp 1).
set -euo pipefail
CDPATH= cd -- "$(dirname -- "$0")/.."

src=fonts-src
out=sdcard/fonts
cargo build -q --release -p inkfall-fontgen
gen=target/release/inkfall-fontgen
mkdir -p "$out"

# Book text: Literata at weight 500 (heavier strokes survive the 1-bit fast
# refresh), its text optical size, bold at 700.
"$gen" "$src/Literata[opsz,wght].ttf"        "$out/reader.ifnt"             --axes wght=500,opsz=12 "$@"
"$gen" "$src/Literata[opsz,wght].ttf"        "$out/reader-bold.ifnt"        --axes wght=700,opsz=12 "$@"
"$gen" "$src/Literata-Italic[opsz,wght].ttf" "$out/reader-italic.ifnt"      --axes wght=500,opsz=12 "$@"
"$gen" "$src/Literata-Italic[opsz,wght].ttf" "$out/reader-bold-italic.ifnt" --axes wght=700,opsz=12 "$@"
# Interface: Atkinson Hyperlegible.
"$gen" "$src/AtkinsonHyperlegible-Regular.ttf" "$out/ui-regular.ifnt" "$@"
"$gen" "$src/AtkinsonHyperlegible-Bold.ttf"    "$out/ui-bold.ifnt"    "$@"
# Code: Noto Sans Mono, Medium to match Literata 500's stems.
"$gen" "$src/NotoSansMono-Medium.ttf" "$out/mono.ifnt"      "$@"
"$gen" "$src/NotoSansMono-Bold.ttf"   "$out/mono-bold.ifnt" "$@"
cp "$src"/LICENSE-*.txt "$out"/
