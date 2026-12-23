<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/logo/inkfall-logo-dark.svg">
    <img src="docs/logo/inkfall-logo-light.svg" width="200" alt="Inkfall">
  </picture>
</p>

# Inkfall

E-reader firmware in Rust for the **Xteink X4 Pro** (ESP32-S3, 800x480 e-paper,
GT911 touch). Hardware notes: [docs/hardware-x4pro.md](docs/hardware-x4pro.md). Roadmap and status: [docs/plan.md](docs/plan.md).
Plugins in Lua (the dictionary is one; examples in `sdcard/plugins/`): [docs/plugins.md](docs/plugins.md).

<p align="center">
  <img src="docs/screenshots/library.png" width="24%" alt="Library, with Pride and Prejudice to continue">
  <img src="docs/screenshots/detail.png" width="24%" alt="Moby Dick's details">
  <img src="docs/screenshots/cover.png" width="24%" alt="Moby Dick's cover page">
  <img src="docs/screenshots/reader.png" width="24%" alt="Reading chapter II of Pride and Prejudice">
</p>
<p align="center">
  <img src="docs/screenshots/quick.png" width="24%" alt="Quick settings over a page">
  <img src="docs/screenshots/dictionary.png" width="24%" alt="A long press on 'whales' in Moby Dick, looked up in the dictionary">
  <img src="docs/screenshots/illustration.png" width="24%" alt="A fashion plate in an illustrated Pride and Prejudice, in grayscale">
</p>

<p align="center"><sub>From the desktop simulator, which runs the same core as the firmware, with
public-domain books from Project Gutenberg and Standard Ebooks.</sub></p>

## Layout

| Path | What | Toolchain |
|---|---|---|
| `crates/core` | `no_std` + `alloc` app: framebuffer, input, text layout, UI state machine | stock Rust |
| `crates/epub` | `no_std` EPUB container reading: zip, OPF metadata/spine/cover, nav/NCX table of contents | stock Rust |
| `crates/fontconv` | `no_std` TTF/OTF to bitmap font (`.ifnt`) conversion over FreeType, the same on the PC and the device | stock Rust |
| `crates/freetype` | FreeType 2.15.0 built from source (`vendor/`, unmodified) with a small C glue and a safe `no_std` API; also for Xtensa | stock Rust + a C compiler |
| `crates/fontgen` | PC tool: the command line for `fontconv`; `examples/ifnt-diff` compares two `.ifnt` files | stock Rust |
| `crates/sim` | Desktop simulator (SDL2) running the same core; a folder plays the SD card | stock Rust |
| `firmware/` | ESP32-S3 binary (esp-hal + embassy): hardware drivers + core | Espressif `esp` toolchain (`espup`) |

All the reader logic lives in `core` and is written against two seams: the
`Panel` trait (put a framebuffer on glass with a full or fast refresh) and the
`Storage` trait. The simulator and the firmware each implement those seams, and
nothing else differs between them.

## Develop

The simulator reads fonts from the card, as the device will. The interface's
are `sdcard/fonts/ui-regular` and `ui-bold` (plus `mono`, `mono-bold` and
`icons`). Each book typeface is a folder of its own, named for it:
`sdcard/fonts/Literata/regular`, `bold`, `italic`, `bold-italic` (all but
`regular` optional). Each face is a `.ifnt` bitmap font or, failing that, a
`.ttf`/`.otf`. **Typeface** (in Settings and quick settings) lists the folders
in name order, Literata first by default, and is saved by name. **Text darkness** (Normal, Dark, Darker) draws
book text's soft edges a gray level darker, as CrossInk does: glyphs get
heavier but never wider, so pages break the same. Accents stored decomposed
(a letter, then a combining mark) are composed as a book is read, so the
precomposed glyph is drawn rather than a loose mark.

**Bitmap fonts (`.ifnt`)** are what Inkfall uses. `inkfall-fontgen` renders a
font with FreeType at fixed sizes (16-40 px), anti-aliased, each pixel's
coverage sorted into four levels, as CrossPoint and CrossInk do. Fast 1-bit
refreshes show the pixels at least half covered; grayscale ones the smooth
edges too. (`--render mono` gives the older hinted black-and-white rendering.) To build them all, put
the source fonts in `fonts-src/` (not in git; SIL OFL, from
<https://github.com/google/fonts>: `Literata[opsz,wght].ttf`,
`Literata-Italic[opsz,wght].ttf`, `AtkinsonHyperlegible-Regular.ttf`,
`AtkinsonHyperlegible-Bold.ttf`; for code, `NotoSansMono-Medium.ttf` and
`NotoSansMono-Bold.ttf` from <https://github.com/notofonts/latin-greek-cyrillic>
or your system's Noto package, with `LICENSE-NotoSansMono.txt`) and run:

```sh
scripts/make-fonts.sh                    # Latin; add --charset all for Cyrillic and Greek
```

To add a typeface, give `scripts/add-font.sh` a name and the font's folder as it
comes (static `*-Regular`/`-Bold`/`-Italic`/`-BoldItalic` files, or variable
`*[wght]*` ones). It converts each style into `sdcard/fonts/NAME/` with its
license, about 1 MB for four styles:

```sh
scripts/add-font.sh "EB Garamond" ~/Downloads/EB_Garamond
scripts/add-font.sh Inter --regular Inter-Regular.ttf --bold 'Inter[wght].ttf@wght=650'
```

Or drop the font's files as they come into a folder on the card
(`sdcard/fonts/EB Garamond/EBGaramond-Regular.ttf`, ...): the app converts them in
the background, the same way and into the same files, with a progress bar in
Settings and quick settings, and lists the typeface when it's done. A folder
waiting for conversion isn't drawn from the outlines meanwhile (that would be
unhinted). The simulator, `inkfall-fontgen` and the device all convert with
the same FreeType, built from source in `crates/freetype`, so a font converted
on the device is byte for byte the one the PC makes. FreeType's auto-hinter
learns which glyphs a font's ligatures and alternates reach from HarfBuzz;
without it, `fontconv` works that out from the font's GSUB itself, so those
glyphs are hinted too. (`inkfall-fontgen --no-default-features --features
system` builds against the system's FreeType and HarfBuzz instead, to compare
with `cargo run -p inkfall-fontgen --example ifnt-diff A.ifnt B.ifnt`.)
`--background N` stops headless runs' background work after N pieces, to see
it part-way.

`cargo run -p inkfall-sim -- --bw` shows only the black-and-white part, the way
a fast refresh draws the screen.

**Books.** `sdcard/` holds no books but `welcome.txt`. `scripts/get-books.sh`
downloads the 28 public-domain books the screenshots show (21 from Project
Gutenberg, 7 from Standard Ebooks, about 60 MB) into `demo-card/`, a card with
the repo's fonts and dictionaries linked in; `scripts/screenshots.sh` retakes
the screenshots above from it.

```sh
scripts/get-books.sh                         # once: demo-card/
cargo run -p inkfall-sim -- --sd demo-card
cargo test --workspace                       # unit tests (layout, paging, refresh policy)
cargo run -p inkfall-sim                     # window; books from ./sdcard
cargo run -p inkfall-sim -- --sd ~/books
cargo run -p inkfall-sim -- --wifi           # with a made-up Wi-Fi radio (password inkfall123)
cargo run -p inkfall-sim -- --web 8080       # its web server on all along (else while Send books is open)
cargo run -p inkfall-sim -- --keys power,next,next --shot page.png   # headless, for CI/regression
```

Simulator keys: Left/A = prev button, Right/D/Space = next, Enter/P = power,
H/Backspace = Home pad, mouse click = touch, mouse drag = swipe, Down/Up =
swipe down from the top (the quick menu) / back up, Esc/Q = quit. Power,
Home and the mouse button can be held (600 ms): Power held sleeps, Home
held goes to the library, a long touch on a page bookmarks it; Settings >
Controls changes what they do. QEMU's window takes the same keys and
mouse; in its terminal, P and H (capitals) hold Power and Home. A full
refresh flashes the window the way the panel flashes, and the frontlight
tints the paper.

The web page (`crates/web/ui`, Svelte) is committed built, in
`crates/web/dist`; Node is needed only to change it. With the simulator
running with `--web 8080`, which prints the code to sign in with:

```sh
cd crates/web/ui
npm install
npm run dev                                  # the page, reloading as it's edited
npm run build                                # type-check it, and build crates/web/dist
```

## Path to hardware

1. **Simulator** for all UI and reader work (this repo, today).
2. **QEMU (Espressif fork, ESP32-S3)** to run the real app on the emulated
   chip: core, the Lua screens and newlib, linked for Xtensa, in 8 MB of PSRAM.
   Pages show in the simulator's window (`inkfall-sim --qemu`), sent whole
   over the emulated UART1 and drawn exactly as the simulator draws its own;
   its keys and mouse go back the same way. The card is `sdcard/` (or
   `$INKFALL_CARD`), served by that window over the same UART: any size, and
   what the app writes (reading positions, converted typefaces) stays, as with
   the simulator. Headless: `inkfall-sim --keys ... --shot out.png --qemu --
   QEMU...`. Not emulated: the panel driver and waveforms, the touch
   controller, the SD card.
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
scripts/qemu.sh                # run it in Espressif's QEMU (no device), shown in the
                               # simulator's window with its keys and mouse
scripts/qemu.sh --headless     # serial log only; keys in the terminal
scripts/backup-stock.sh        # ONCE, device attached: full 16 MiB backup to ../backups/
cargo run --release            # flash + serial monitor; refuses until the backup exists
```

The pin map is in `firmware/src/board.rs`.
