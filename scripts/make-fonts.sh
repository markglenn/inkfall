#!/usr/bin/env bash
# Build the card's bitmap fonts (sdcard/fonts/*.ifnt, and a folder per book
# typeface) from fonts-src/.
#
# fonts-src/ holds the original fonts (SIL OFL, from github.com/google/fonts):
#   Literata[opsz,wght].ttf, Literata-Italic[opsz,wght].ttf,
#   AtkinsonHyperlegible-Regular.ttf, AtkinsonHyperlegible-Bold.ttf
# plus Noto Sans Mono (OFL) and Lucide's icon font (ISC).
# Extra arguments go to every inkfall-fontgen run (e.g. --charset all, --bpp 1).
set -euo pipefail
CDPATH= cd -- "$(dirname -- "$0")/.."

src=fonts-src
out=sdcard/fonts
cargo build -q --release -p inkfall-fontgen
gen=target/release/inkfall-fontgen
mkdir -p "$out"
# Anti-aliased, coverage sorted into four levels (as CrossPoint and CrossInk
# do): shapes true to the outline. Pass --render mono for the old hinted
# black-and-white rendering.
set -- --render aa "$@"

# Book typefaces, a folder each (Settings > Typeface): Literata at its
# regular weight and text optical size, bold at 700; Atkinson Hyperlegible,
# the interface's face, with no italics. scripts/add-font.sh adds others.
add=scripts/add-font.sh
$add Literata --card sdcard --license "$src/LICENSE-Literata.txt" \
  --regular "$src/Literata[opsz,wght].ttf@wght=400,opsz=12" \
  --bold "$src/Literata[opsz,wght].ttf@wght=700,opsz=12" \
  --italic "$src/Literata-Italic[opsz,wght].ttf@wght=400,opsz=12" \
  --bold-italic "$src/Literata-Italic[opsz,wght].ttf@wght=700,opsz=12" -- "$@"
$add "Atkinson Hyperlegible" --card sdcard --license "$src/LICENSE-AtkinsonHyperlegible.txt" \
  --regular "$src/AtkinsonHyperlegible-Regular.ttf" --bold "$src/AtkinsonHyperlegible-Bold.ttf" -- "$@"
# Book text before typefaces had folders.
rm -f "$out"/reader.ifnt "$out"/reader-bold.ifnt "$out"/reader-italic.ifnt "$out"/reader-bold-italic.ifnt
# Interface: Atkinson Hyperlegible.
"$gen" "$src/AtkinsonHyperlegible-Regular.ttf" "$out/ui-regular.ifnt" "$@"
"$gen" "$src/AtkinsonHyperlegible-Bold.ttf"    "$out/ui-bold.ifnt"    "$@"
# Code: Noto Sans Mono, Medium to match Literata 500's stems.
"$gen" "$src/NotoSansMono-Medium.ttf" "$out/mono.ifnt"      "$@"
"$gen" "$src/NotoSansMono-Bold.ttf"   "$out/mono-bold.ifnt" "$@"
# Interface icons: Lucide (ISC, lucide.dev; fonts-src/lucide.ttf is
# lucide-static 1.91.0's font/lucide.ttf). Only the icons crates/core/src/icons.rs
# uses, by codepoint (font/codepoints.json): chevron-left, bookmark, book-open,
# compass, folder, settings, table-of-contents, a-large-small, info, library,
# image, hash, bookmark-plus, bookmark-minus, book-marked, delete, sun,
# sun-dim, flame, refresh-cw, moon, lightbulb, lightbulb-off, book-down,
# search, arrow-big-up, wifi, arrow-down-wide-narrow.
# Unhinted: the auto-hinter bends their curves.
"$gen" "$src/lucide.ttf" "$out/icons.ifnt" --sizes 20,24,28,32,40 --hint native \
  --chars e06e,e060,e05f,e09b,e0d7,e154,e61e,e587,e0f9,e100,e0f6,e0ef,e23d,e23c,e3f1,e0ae,e178,e299,e0d2,e145,e11e,e1c2,e208,e3ee,e151,e1e4,e1ae,e047
cp "$src"/LICENSE-*.txt "$out"/
