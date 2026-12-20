#!/usr/bin/env bash
# Download the public-domain books the README's screenshots show (and the
# book check uses) into a demo card folder, default demo-card/: 21 from
# Project Gutenberg, 7 from Standard Ebooks, about 70 MB. Books already
# there are skipped. The card's fonts and dictionaries are the repo's
# sdcard/ ones, linked in (build the fonts first: scripts/make-fonts.sh).
#
#   scripts/get-books.sh [DIR]
#   cargo run -p inkfall-sim -- --sd demo-card
#   scripts/screenshots.sh            # the README's screenshots, from it
set -euo pipefail

root="$(cd "$(dirname "$0")/.." >/dev/null && pwd)"
card="${1:-$root/demo-card}"
mkdir -p "$card"
for d in fonts dictionaries; do
  [ -e "$card/$d" ] || ln -s "$root/sdcard/$d" "$card/$d"
done

# Gutenberg's EPUB3 with images, by ebook number. A polite pause between
# downloads, as Gutenberg asks of scripts.
gutenberg=(
  "2701 Moby Dick - Herman Melville"
  "11 gutenberg-alice-illustrated"
  "10136 gutenberg-beeton-household"
  "33283 gutenberg-calculus-made-easy"
  "1004 gutenberg-divine-comedy-longfellow"
  "2000 gutenberg-don-quijote-es"
  "84 gutenberg-frankenstein"
  "731 gutenberg-gibbon-v1-pg"
  "2591 gutenberg-grimm-fairy-tales"
  "24264 gutenberg-hong-lou-meng-zh"
  "10 gutenberg-kjv-bible"
  "1322 gutenberg-leaves-of-grass"
  "17489 gutenberg-les-miserables-fr"
  "5200 gutenberg-metamorphosis"
  "1228 gutenberg-origin-of-species"
  "42671 gutenberg-pride-prejudice-illustrated"
  "100 gutenberg-shakespeare-complete"
  "1661 gutenberg-sherlock-adventures"
  "74 gutenberg-tom-sawyer"
  "4300 gutenberg-ulysses-pg"
  "2600 gutenberg-war-and-peace"
)
# Standard Ebooks, by their path.
standard=(
  charles-darwin/the-origin-of-species
  edward-gibbon/the-history-of-the-decline-and-fall-of-the-roman-empire
  fyodor-dostoevsky/the-brothers-karamazov/constance-garnett
  james-joyce/ulysses
  jane-austen/pride-and-prejudice
  marcus-aurelius/meditations/george-long
  william-shakespeare/hamlet
)

fetch() { # URL FILE
  local out="$card/$2.epub"
  if [ -s "$out" ]; then echo "have $2"; return; fi
  echo "getting $2"
  curl -fsSL --retry 3 -A "inkfall-get-books" -o "$out.part" "$1"
  # An EPUB is a zip that starts with its mimetype.
  if ! head -c 58 "$out.part" | grep -q "application/epub+zip"; then
    rm -f "$out.part"
    echo "  $1 did not send an EPUB" >&2
    return 1
  fi
  mv "$out.part" "$out"
  sleep 2
}

for entry in "${gutenberg[@]}"; do
  id="${entry%% *}" name="${entry#* }"
  fetch "https://www.gutenberg.org/ebooks/$id.epub3.images" "$name"
done
# Standard Ebooks' download page sends a one-time link (a meta refresh).
for path in "${standard[@]}"; do
  file="$(echo "$path" | tr / _)"
  [ -s "$card/se-$file.epub" ] && { echo "have se-$file"; continue; }
  link="$(curl -fsSL -A "inkfall-get-books" "https://standardebooks.org/ebooks/$path/downloads/$file.epub?source=download" |
    grep -oE 'url=/ebooks/[^"]+download-token=[0-9a-f.]+' | head -1 | sed 's/^url=//')"
  if [ -z "$link" ]; then echo "  no download link for $path" >&2; exit 1; fi
  fetch "https://standardebooks.org$link" "se-$file"
done
echo "$(ls "$card"/*.epub | wc -l) books in $card"
