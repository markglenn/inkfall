#!/usr/bin/env bash
# The README's screenshots, from the simulator, on the demo card of
# public-domain books (scripts/get-books.sh), with default settings: the
# card's saved state (demo-card/.inkfall) is cleared first.
#
#   scripts/screenshots.sh [OUT_DIR]      # default docs/screenshots
set -euo pipefail

root="$(cd "$(dirname "$0")/.." >/dev/null && pwd)"
card="$root/demo-card"
out="${1:-$root/docs/screenshots}"
sim="$root/target/release/inkfall-sim"

[ -f "$card/se-jane-austen_pride-and-prejudice.epub" ] || { echo "no demo card: run scripts/get-books.sh" >&2; exit 1; }
cargo build -q --release -p inkfall-sim
rm -rf "$card/.inkfall"
mkdir -p "$out"

# One headless run: the keys, then a screenshot. Every run starts in the
# library; the card keeps reading positions from one run to the next.
shot() { # NAME [KEYS]
  "$sim" --sd "$card" ${2:+--keys "$2"} --shot "$out/$1.png" 2>/dev/null
  echo "$out/$1.png"
}
turns() { # N: N page turns
  local k=next i
  for ((i = 1; i < $1; i++)); do k+=,next; done
  echo "$k"
}

# Places on screen. A fresh library has nine books a page; once a book has
# been read, the continue-reading card sits above six.
card_book=80:205        # the continue-reading card: the book's details
continue=240:614        # Continue Reading, on the details of a book begun
start=240:598           # Start Reading, on the details of a new one
first=80:460            # the first book of a page, under the card

# Standard Ebooks' Pride and Prejudice (third library page, eighth book):
# chapter II, on page 13. Then quick settings over it, and the library with
# it to continue.
shot reader "next,next,tap:240:640,tap:$start,$(turns 12)"
shot quick "tap:$card_book,tap:$continue,pull"
shot library
# Moby Dick, first in the library: its details, its cover page, and a long
# press on "whales" in the Extracts, looked up in the card's dictionary.
shot detail "tap:$first"
shot cover "tap:$first,tap:$start"
shot dictionary "tap:$card_book,tap:$continue,$(turns 22),hold:262:357"
# A fashion plate in Gutenberg's illustrated Pride and Prejudice (third
# library page, fourth book).
shot illustration "next,next,tap:80:668,tap:$start,$(turns 6)"
