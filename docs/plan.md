# Inkfall plan

The living plan for Inkfall: what's done, what's next and why, and the
decisions that shape the work. Update it whenever a step lands or the order
changes.

**Goal:** our own e-reader firmware for the Xteink X4 Pro (ESP32-S3), in Rust.
Build and test locally (simulator first, QEMU for firmware), and write to the
device only when close to final, after a verified backup of the stock firmware.

**Focus:** speed, rendering quality, design polish.
**Design target:** `../mockup.png`, with four screens: cover/sleep, library,
book detail, reader. The library tabs are placeholders.

## Ground rules

- **Never flash or read flash unprompted.** Flashing is gated on a verified
  16 MiB stock backup (`firmware/scripts/backup-stock.sh`; the
  `flash-guard.sh` runner enforces it). Xteink publishes no restore image.
- **Simulator-first.** Everything above the drivers lives in `no_std` crates
  (`core`, `epub`) that run unchanged in the simulator and on the device. Check
  that `core` still builds for `xtensa-esp32s3-none-elf` after any change to it.
- **One behaviour, every runner.** The simulator, QEMU and the device differ
  only in their drivers. Anything that shapes how the reader feels (gesture
  timing, holds, swipes, the order of drawing and refreshing, idle work,
  sleep) lives in `core`, mostly `runner` (`Gestures`, `Frames`), and each
  runner only turns its hardware into `runner::Raw` input and presents
  frames. When the simulator gains a behaviour, either it goes in `core` or
  it gets a line in step 8's parity list, so the device can't quietly differ.
- **Verify visually.** Take simulator screenshots (`--shot`, zoomed when judging
  pixels) and look at them before calling rendering work done.
- **Device work comes last.** Everything that needs the real X4 Pro
  (drivers, the device build, measurements, flashing, power) waits for steps
  8-10, once the app is solid in the simulator and QEMU. Until then, work
  only on what those two can check.
- **Order matters:** anything that changes layout (hyphenation, CSS) comes
  before the layout cache (step 3), because the cache stores layout results.

## Done

| Commit | What |
|---|---|
| `0176dc0` | Workspace scaffold; simulator; library and detail screens; EPUB container (zip, OPF, nav/NCX, covers); firmware skeleton (esp-hal 1.3 + embassy) running in QEMU; X4 Pro pin map; flash guard and backup scripts |
| `9756485` | Hinted bitmap fonts (`inkfall-fontgen`, FreeType): 2-bit glyphs whose black/white part is the crisp hinted rendering; 4-level framebuffer as two planes; Literata (500/700, plus italics) and Atkinson Hyperlegible; even (whole-paragraph) line breaking |
| `4b17c1f` | EPUB chapters in the reader: XHTML to styled blocks; mixed-font typesetting; headings, quotes, scene breaks; pages across spine documents; chapter number and percent footer; Start/Continue Reading |
| `3df3673` | Overly loose justified lines are set ragged |
| `c5f4193` | Hyphenation: Liang's algorithm, US English TeX patterns, trie; 1 em maximum word gap |
| `ae73d1e` | CSS subset: linked/`<style>`/inline sheets; element, class, id, descendant selectors; alignment, indents (hanging), margins, font style/weight/size, `display: none`, page breaks, `all: initial`; URLs break after `/` |
| `e966c31` | Layout cache: background page counting (one document per idle tick), exact page numbers and percent, cached metadata and covers in `.inkfall/` (atomic writes, keyed by file stamp + layout fingerprint) |
| `53dd919` | Technical books: monospace (Noto Sans Mono) and sans families, per-span sizes, block spans, code listings (pre/pre-wrap, wrapped with hang), list markers, bordered boxes, rules (borders, underline backgrounds), browser-like defaults for unstyled paragraphs; fontgen gray edges from the mono-hinted outline (no shadow at large sizes) |

Current numbers (Moby Dick, on the PC): 1,951 pages; whole-book layout takes
~117 ms; page draw ~1.8 ms. Expect the ESP32-S3 to be roughly 20-50× slower.

## Next steps

### 1. CSS subset (done)
Publishers rely on CSS for front matter, poetry, letters and centred text.
Gutenberg's header page currently gets paragraph indents it shouldn't.

- Parse the stylesheets the chapter links to, plus `style=""` attributes.
- Selectors: element, `.class`, `element.class`, `#id`, descendant. No specificity edge cases beyond that.
- Properties: `text-align`, `text-indent` (including negative, for hanging
  indents), `margin-left/right/top/bottom`, `font-style`, `font-weight`,
  `font-size` (relative), `display: none`, `page-break-before/after`,
  `font-variant: small-caps` (approximate with smaller caps).
- Ignore everything else silently.
- **Done when:** Gutenberg's header page renders as its CSS intends; a centred
  poem and a hanging-indent list from a test EPUB look right; tests cover the
  parser and each property.

### 2. Layout cache (done, instant resume too)
Lay out the book once, store it on the SD card, and use it for everything
position-related.

- Cache per book, keyed by file size/mtime plus layout settings (font files,
  size, margins): page start positions (spine, block, line) for the whole book.
- Use it for exact page numbers ("161 of 384 pages"), exact percent, instant
  resume, and fast chapter turns (lay out only the needed document from its start).
- Cache dithered covers and thumbnails too (no JPEG decode at boot).
- Build in the background on first open (on core 1 on the device; see
  "Concurrency on the device"); until it's ready, fall back to the current
  size-based estimates.
- **Done when:** reopening a book shows the right page with no relayout; the
  detail page and footer show exact page counts; the library starts without decoding covers.
- Instant resume: done. With the position, `.inkfall/<book>.page` (`IKPH`,
  keyed by book stamp and layout fingerprint) stores where that page lies in
  its document: its page number and count, and its first line and the next
  page's as (block, line within the block) (`PageHint`). Reopening with page
  counts known, `EpubReader::open_with` parses the chapter but typesets only
  the blocks the page spans (`typeset_blocks`: a block's lines don't depend
  on the blocks around it, only on the previous block's kind and whether a
  line came before) and cuts them to the page. The rest of the document is
  laid out from the parsed chapter at the next idle tick, or before any
  event (`EpubReader::complete`); until then nothing is drawn ahead. A hint
  that doesn't fit (another page, book or layout) falls back to the whole
  document.
  - Every eligible page of the 27 stress books (59,000) reopened this way is
    pixel-identical to the whole-document page, with the same footer,
    position, snippet and bookmark state, and lands on the same page once
    completed (`pages_opened_from_hints_match_whole_layouts`;
    `INKFALL_BOOKS=testbooks` runs it over the stress books).
  - Mid-way through each book's biggest document, on this machine: 165 ms
    in total for the 27 before, 85 ms after; about 3× for big chapters (KJV
    12.4 -> 4.3 ms, Les Misérables 8.0 -> 2.5 ms). What remains is opening
    the zip, parsing the chapter and decoding the page's images.
  - Resuming inside long blocks: done. A position was only (document,
    block), and reopening went to the *last* page starting in the block,
    so a page that wasn't (long paragraphs, poems set as one block)
    reopened a page or more later; Origin of Species and Leaves of Grass
    have dozens of such pages mid-book. A `Position` now also has the byte
    in the block's text where its page starts (0 for a block's first line;
    a line without text takes the next one's), and reopening, Go to and
    bookmarks find the last page starting at or before it. A byte, unlike a
    line number, survives a change of text size: the new page is the one
    holding that text. Saved-state records are version 2 (`STATE_VERSION`;
    `cache::Reader::state` reads older versions and says which); version 1
    positions read as the largest offset, which is the old rule. Links and
    contents still go to a block's start (offset 0), now the page holding
    the block's first line rather than its last.

### 2b. Technical-book support (done, links and footnotes too; still missing: `all`-style resets beyond margins)
Programming books (code, lists, sidebars) look wrong next to a desktop viewer.

- Font families: `monospace` (code, kbd, samp, tt, pre) gets a hinted mono
  face (Inconsolata or JetBrains Mono, OFL); `sans-serif` maps to Atkinson.
- `white-space: pre/pre-wrap`; code listings in tables become one line per row;
  never hyphenated or justified.
- List bullets and numbers with hanging indents.
- Simple boxed sidebars: `border` and `padding` drawn as a frame.
- Browser-like paragraph defaults (no indent, a gap) when a book doesn't style `p`.
- Investigate tight/ragged lines at non-native sizes (sidebar at 90%).
- Links and footnotes: done. The parser keeps links within the book
  (`Chapter::links`: block, byte range, target document and fragment;
  links to web pages and addresses are left out, as they can't be
  followed) and how far each element with an id extends, and whether it's
  marked as a note (`Chapter::anchor_extent`). Links are underlined, a
  link's words on a line joined. A tap near one (20 px across, 10 down:
  note markers are small) follows it, before images, the menu or a page
  turn. A note (marked `noteref`, pointing at a footnote/endnote, or text
  like "12", "[3]", "*") opens over the bottom of the page: its text (with
  the next blocks when the element is only its number, as in the Rails
  book's footnote tables), up to 1200 characters; "Go to note" goes there,
  "Close", a tap above it or any button closes it. Any other link jumps,
  and "‹ Back" in the page's top left corner goes back (until it's used or
  the book closes).
- **Done when:** the Rails book's install section matches a desktop viewer in
  structure (code in mono, bullets, boxed sidebar).

### 3. Saved state (done)
- Reading position, favourites and settings written to the card (small files, written atomically).
  Positions: `.inkfall/<book>.read`, own format version and no book stamp (a
  cache change or re-copied book keeps it); noted on every turn, written when
  idle and on leaving the book. Resume is to the page holding the saved block.
- Favourites and settings: done (step 5). `.inkfall/favorites` (one book
  file per line; books no longer on the card are dropped on load) and
  `.inkfall/settings` (`inkfall-settings 1`, then `key=value`; unknown keys
  and bad values fall back to defaults, values snap to the nearest option).
  The last book opened is `.inkfall/recent`, for the sleep screen.
- "Time left" from measured reading speed (pages per minute, smoothed).
  Done: `App::set_time` (the runner's monotonic clock); forward turns 2 s-10 min
  apart are samples, averaged then smoothed (1/5 weight); one speed for all
  books in `.inkfall/speed`, written on leaving a book; shown after 5 samples
  with exact page counts. The footer's speed catches up only at a new document,
  so pages drawn ahead stay right. Firmware must call `set_time`.
- **Done when:** positions survive restarting the simulator; the footer shows "42% • 1h 17m left".

### 4. Faster drawing (done: column blits, pixel-identical; draw-ahead of the next page and look-ahead layout of the next document; layout allocations cut 3-8x and CSS rules indexed, output identical; device measurements in step 8)
Do this before hardware bring-up; the device is much slower.

- Blit glyph rows straight into the framebuffer planes instead of drawing
  pixel by pixel through embedded-graphics; rotate once, per glyph row.
- Draw the next page ahead of time, while the panel refreshes (async on core 0).
- Fewer allocations in the layout path (less heap-lock contention between cores).
- Measure in the simulator with a release build and per-frame timings.
- **Done when:** page draw is several times faster in the simulator, with identical output (test compares framebuffers).

### 5. Design polish (done; open: Discover and Collections screens, a smaller detail cover so the blurb gets more lines)
- Screens are Lua: done. Library, detail and both reading footers are built
  by `crates/core/ui/screens.lua` as trees that `ui/mod.rs` lays out and
  draws (flexbox subset; taps resolve against the laid-out tree). Rendered
  pixel-identical to the old Rust screens (one divider pixel aside). The
  simulator reloads the file on save and shows script errors on screen;
  `ui/screens.lua` on the card replaces the built-in screens, falling back
  to them if it fails. Wording (empty states, "time left", info line) lives
  in the script. Still Rust: the reader page itself, navigation and events.
  Next for scripts: input handling (button focus on the detail and settings
  screens is still Rust) and a `stack` node.
- Icons: done. Lucide (ISC) through `inkfall-fontgen --chars` into
  `fonts/icons.ifnt` (unhinted: the auto-hinter bends the curves), sizes
  20-40; filled variants ink what the outline encloses. Back, bookmark, book,
  compass, folder, settings; add one by its codepoint in `icons.rs` and
  `make-fonts.sh`. The battery is drawn in code (follows its level). The
  detail page's back link uses Back.
- Library: done. Battery % and icon (`App::set_battery`; also on the detail
  page); tabs that work: Library (all), Reading (started, not finished),
  Favorites (empty until favourites exist), by tap or Home; rows at the
  mockup's sizes with "—" for new; bottom bar (Discover, Collections and
  Settings work; Discover and Collections drawn, no screens yet). Cached
  thumbnails/covers of another box size are remade.
- Detail page: done. "42% • 161 of 384 pages" with a bar under it (before
  the first page: "1962 pages • 140 chapters"); "Continue/Start Reading"
  (book icon) and "Add to/Remove from Favorites" (bookmark, filled when a
  favourite). Prev/Next move the focus between the two buttons, the focused
  one is filled, Power presses it; both can be tapped. A book that can't be
  read has only the Favorites button. The blurb takes the space left
  (`max_lines = "fit"`).
- Reader footer: done, deliberately unlike the mockup: page within the chapter
  ("12/36"), chapter name centred, percent and time left. To be configurable.
- Sleep screen: done. `Event::Sleep` (sim key S, QEMU `s`; on the device a
  long press or idle time, step 10) saves the position and shows the cover
  of the book open, on the detail page, or last opened, scaled to fill
  480x800 (cropped when that loses at most 24% a side, else fitted) via
  `cover{size = "full"}`; without a cover, its title page; with no book,
  the name. Any key wakes to where it was, without acting. In QEMU the
  full-size decode takes ~150 ms and the stack peak stays at 26 KB.
- Settings: done (`settings.rs`, `screens.settings`). From the bottom bar's
  Settings: font size (16-40, the 9 built sizes), margins (Narrow/Normal/
  Wide: 16/28/44 px a side), line spacing (Tight/Normal/Relaxed/Loose:
  125-185%), full refresh (each, 5, 10 or 20 pages). Next/Prev move the
  focus, Power steps the focused one (wrapping), taps on − and + step any.
  A sample paragraph below is set in the reading font at the chosen size,
  margin and spacing. Refresh applies at once; the rest on leaving (Home or
  back): settings are saved, and if the page shape changed the layout
  fingerprint changes, so page counts are redone for the new shape and
  saved positions (blocks, not pages) still hold. Default settings hash as
  before, so existing caches stay valid and pages are pixel-identical.
- **Done when:** each screen matches the mockup side by side.

### 5b. In-book menu (done: menu, contents, text settings, image viewer, go to page, bookmarks, footer setting)
While reading there was no way to see the contents, jump to a chapter or
change the text without leaving the book.

- Menu: done. Power while reading, or a tap in the middle of the page
  (centre third across, middle half down), opens it; Home still leaves the
  book. It shows the book, the chapter ("Chapter 11 of 140" and its title),
  how far in ("11%  •  page 229 of 1974  •  time left") with a bar, and
  items: Contents (EPUBs with a table of contents), Text settings, and
  About this book (EPUB: its detail page) or Library (plain text). Prev/Next
  move the focus, Power chooses, taps work; "‹ Book" or Home goes back to
  the page as it was (the reader stays open under the menu, and still gets
  page counts finished meanwhile). The position is saved on opening it.
- Contents: done. Every entry, nested ones (sections) indented under
  their chapter, a step a level (up to three) and a size smaller; 10 a page, with the page each starts
  on once counts are known; the current chapter has a filled bookmark and
  the focus when it opens. Prev/Next move by one (a new page of entries is
  a full refresh), "‹"/"›" by a page, Power or a tap jumps to the entry's
  first page (`EpubReader::go_to_entry`). "‹ Menu" goes back to the menu.
  The mark is on the deepest entry the page is in; the footer and menu
  still count top-level chapters only. Page counts keep a start page for
  every entry (`PageCounts::entries`; `LAYOUT_VERSION` 7 recounts).
- Text settings: done. The Settings screen, with "‹ Book"; leaving it goes
  back to the book. If the page changed shape the book opens again at the
  same place (EPUB: the saved block; plain text: the page holding the first
  character that showed), else as it was.
- Image viewer: done. Images on a page are shrunk to the text area (about
  424x700 at the usual margins), which leaves wide figures and diagrams
  small. A tap on an image (in the middle third across, anywhere down; the
  sides still turn pages) or "View image" in the menu (shown when the page
  has one) opens it on a screen of its own: decoded again from the book at
  the size it's shown (not the page's copy enlarged), as big as fits under
  the bar, at most 3x its own size. A wide image is turned a quarter
  clockwise when that shows it over 15% bigger (a 1200x400 figure: 736
  high instead of 480 wide, about 1.9x the page's); "Turn" or Power swaps
  upright and sideways. With several images on the page, Prev/Next (and
  "‹ n of m ›") step through them. "‹ Book" or Home returns to the page.
  Images under 48 px both ways (ornaments, icons) aren't offered. The
  picture (at most 480x736 gray, ~350 KB) is let go on leaving.
- Go to page: done. A number pad (digits, delete, Go), the page chosen
  with the chapter it's in, and a bar tapped anywhere along (20 stretches).
  Prev/Next step a hundredth of the book, Power goes. Before page counts
  are known it works in percent (by document sizes), and switches to the
  matching page when they arrive.
- Bookmarks: done (EPUB). A tap in the page's top right corner, or
  "Bookmark this page" / "Remove bookmark" in the menu, marks the page; a
  filled bookmark shows in that corner. Saved per book at once
  (`.inkfall/<book>.marks`: position, percent, page of pages, the page's
  first words). "Bookmarks" in the menu (when there are any) lists them in
  reading order with their chapter and page (percent if the page counts
  changed since), opening on the one at or before the page; × removes one.
- Footer setting: done. Settings > Footer: Chapter (page in the chapter,
  as before), Book (page in the book), Minimal (percent and the bar), Off
  (no footer; the text runs down to a 30 px margin, so pages are laid out
  again and recounted). The menu's items are more compact (58 px) so up to
  seven fit.
- Icons added: table-of-contents, a-large-small, info, library, image,
  hash, bookmark-plus, bookmark-minus, book-marked, delete (Lucide).
- Next: panning a zoomed image (for figures still too small at full
  screen); bookmarks and go to page for plain text; the image viewer's UX.
- **Done when:** from any page, the contents can be opened, a chapter
  chosen, and the text size changed without losing the place.

### 5c. Quick menu (done)

A swipe down from the top edge (`Event::Swipe` starting in the top 64 px,
mostly downwards; `Event::pulls_down`) pulls a sheet over the top half of
any screen but sleep (`Screen::Quick`, `screens.quick`). The screen below
still shows under it; a tap there, a swipe up, or Home puts it away.
- Brightness (10-100%, ten steps) and warmth (0-100%, eleven) as bars of
  steps, each tapped to set it, with − and + at the ends; changing either
  turns the light on. Font size steps with A / **A**, and the book
  underneath is laid out again at the same place while the menu is still
  open (menus over the book are closed; under Settings, leaving Settings
  does it). Buttons: Light on/off (keeps the level), Refresh (put away with
  a full refresh, for ghosting), Settings (from a book, back to the book
  after), Sleep. Prev/Next move a focus frame, Power steps the focused
  level round or presses the button.
- The light is three new settings (`brightness`, `warmth`, `light`), saved
  with the rest when the menu closes, and not on the Settings screen
  (`Setting::TEXT`). `App::frontlight()` gives the two LED channels'
  duty in thousandths (cool GPIO8, warm GPIO9): brightness on a square
  law, split by warmth; off while asleep. The simulator tints its paper
  with it (window only; screenshots show the page as printed).
- Simulator: a mouse drag is a swipe; Down/Up arrows (sim and QEMU) and
  `--keys pull|push|swipe:X0:Y0:X1:Y1` stand in for the gestures.
- Icons added: sun, sun-dim, flame, refresh-cw, moon, lightbulb,
  lightbulb-off (Lucide).
- Device (step 8): the GT911 driver must report a moved touch as a
  `Swipe` (down and up points) rather than a tap, and the runner drives
  the two PWM channels (25 kHz, 10-bit) from `App::frontlight()` after
  each event.

### 6. Typography details (widows, orphans, line-start punctuation, small caps and ligatures done)
- Inline images: JPEG, PNG and SVG done (sized at layout from the file headers, shrunk to fit the page, decoded and dithered only for the page showing and the next); covers may be PNG or SVG too. Still open: GIF (a placeholder for now).
- SVG: done (`svg.rs`, no_std, `libm` for the trig). Parsed with the EPUB
  crate's XML reader and drawn straight at the size wanted (no full-size
  image): paths (all commands, arcs too), rect/circle/ellipse/line/poly*,
  nested `g`/`svg`, transforms, viewBox and `preserveAspectRatio`, fill and
  stroke (round joins), fill rules, opacity, `display`/`visibility`, a
  `<style>` sheet with simple selectors, and `use` (of an element or a
  `symbol`, as MathJax writes equations). Gradients are flat (their stops'
  average); `text`, `image`, clipping, masks, patterns, filters and markers
  are ignored. Shapes are filled one at a time, 4 sub-scanlines a row with
  exact horizontal coverage, so memory is the output plus one shape's edges.
  `Gray::size`/`decode_resized` sniff it, so book images and covers get it
  for free. MathJax equations match `rsvg-convert`. The logo
  (`crates/core/assets/logo.svg`, a `logo{size=}` node) replaces the
  "Inkfall" text on the sleep screen when no book has been opened: 0.5 ms
  for the whole screen here.
  - Inline images: done. An `<img>` sized in `em`/`ex` (MathJax's
    equations) or with text before it in its block is set in the line:
    the parser leaves U+FFFC (`content::OBJECT`) in the text and records
    the image (`Chapter::inline_images`: block, byte, path, CSS width,
    height, `vertical-align`). The typesetter measures the character as the
    image's width (`typeset::inline_box`: CSS size against the span's font
    size, a missing side from the image's aspect ratio, never wider than
    the column) and grows the line's ascent or descent to fit it; the
    reader decodes it at that box for the page showing and the next and
    draws it on the baseline. Images 48 px or more open in the image
    viewer like figures. Other `<img>`s stay blocks, as before (also any
    with `display: block`). Calculus Made Easy: 613 pages (824 with
    placeholders, 2,223 with page-sized equations), all 2,341 images shown;
    every other test book's pages unchanged. Cost: page counting about 2.5%
    slower on KJV (many short blocks), 1-2% elsewhere, measured against
    the previous commit. Layout version 8.
    Still open: text around an image is not wrapped beside it (no floats),
    and a block with margins may decode an image a little wider than its
    box when it's capped at the column (the decode caps at the full column).
- Ligatures: done, as CrossPoint does them. `.ifnt` v4 adds a file-level
  table of (left << 16 | right) -> ligature codepoint pairs; `bitmap_run`
  applies them greedily while walking text, for measuring and drawing
  alike, so "ffi" is ("f" + "f") + "i" -> "ﬀ" + "i" -> "ﬃ", and kerns the
  result. Fontgen finds them by shaping letter pairs, then (ligature,
  letter) triples, with rustybuzz; a ligature glyph without a codepoint of
  its own is filed under the standard one (ff ﬀ, fi ﬁ, fl ﬂ, ffi ﬃ, ffl ﬄ,
  ſt ﬅ, st ﬆ) and rendered by glyph id; others (Literata's "Th") are
  skipped. Literata gets ff, fi, fl, ffi, ffl (5 glyphs a size, ~1 KB at
  24 px); Atkinson and Noto Sans Mono have none. v3 fonts still load,
  without ligatures. Rerun `make-fonts.sh` after pulling.
  - Ligatures across hyphenation points: done. A word whose hyphenation
    point falls inside "ffi"/"ffl"/"ff" ("dif-fi-cult", "of-fi-cers") drew
    as "f" + "ﬁ". Now, when a line doesn't break inside a word, its pieces
    (cut at hyphenation points or after dashes) are one run again, measured
    and drawn whole, so ligatures and kerning hold across the cuts. Lines
    still break where they did (the breaker uses the pieces' widths; joined,
    a word is at most a pixel or two narrower), so page counts don't change.
    Still separate: across style changes, and across soft hyphens (the
    soft hyphen sits between the pieces in the text).
- Small caps: done. While parsing (`content.rs`), lowercase letters in a
  `font-variant: small-caps` span become capitals in a run at 80% of its
  size, still marked `small_caps` (and left out of the block's main size);
  capitals stay. Typesetting and drawing need nothing new. Sizes snap to the
  built ones, so at 24 px they are 20 px; at the smallest size (16) they are
  the same size as the capitals.
- Widows and orphans: done. `paginate` moves a break up a line or two so a
  paragraph's last line never starts a page alone and its first never ends
  one alone (a 2-3 line paragraph moves whole). Not past a heading, an image
  or the page's start. Pages run ~1% more (Moby Dick 1962 -> 1975).
  `LAYOUT_VERSION` 6 recounts cached pages.
- Punctuation at line starts: done. `Join::NoBreak` (`text.rs`) is a space
  the breaker only breaks at when nothing else fits: before a lone closing
  mark ("word —", "word !", "word »", "…") and after a lone opening one
  ("« word"), in EPUBs and plain text. Dashes inside words already break
  after the dash.
- Hyphenation for the plain-text reader; more languages (pattern files only).

### 7. Firmware in QEMU (memory work done; device work moved to step 8)
- QEMU runs the app: done. `firmware/scripts/qemu.sh` runs `App` (core, Lua
  screens) on the emulated S3, showing pages in an SDL window through QEMU's
  virtual RGB display (`firmware/src/qemu/`): four grays, a flash on full
  refresh, turned a quarter left (the display is capped at 800x600). The card
  was `sdcard/` baked into the image by `build.rs` (files up to 4 MB;
  `.inkfall/` in RAM); serial keys were the buttons. (Both replaced: below.) QEMU timings so far: fonts
  opened 1 ms, `App::new` 300 ms, library 27 ms, a text page 15 ms. Order of
  magnitude only: QEMU is not cycle-accurate.
- QEMU's window replaced (2026-12-20): its SDL window was sideways, scaled
  blurry by the desktop (1.25x) and grabbed the keyboard and mouse, which
  looked like the machine had locked up. Now QEMU runs with no display and
  the simulator is the window (`inkfall-sim --qemu`, started by `qemu.sh`):
  frames go out whole over UART1 (`inkfall_core::link`), events come back
  made by the simulator's `Gestures` on the host clock. UART1 must be set up
  by esp-hal's driver: QEMU passes received bytes only to a configured UART.
  The library has no cursor: Power and Next do nothing
  there (now logged as "nothing to redraw"); open books by touch.
- QEMU's card from the window (2026-12-20): no longer baked into the image
  (16 MB of flash held 13.5 MB of card at most). The firmware's card is
  `link::RemoteCard`, requests over UART1 answered by the window from its
  folder with the simulator's `DirStorage`, so the card is any size and
  `.inkfall/` persists, as in the simulator. QEMU paces received bytes by the
  baud rate (11 KB/s at 115200), so UART1 runs at 5 Mbaud: about 400 KB/s,
  QEMU's own cap (a smaller divider or a bigger FIFO don't change it). Reads
  go in 4 KB windows (font headers are scattered; 16 KB was 4x slower). QEMU
  timings now: fonts 1 s, library with six covers 0.6-0.7 s, opening Fairy
  Tale 0.7 s; page turns are unchanged (drawn ahead). The image is 2 MB.
- Still open here: progressive/RGB/CMYK JPEGs and interlaced PNGs still
  decode whole, under the budget.
- PSRAM as the main heap: done (64 KB internal first, then 8 MB PSRAM). Small
  allocations fill the internal 64 KB first, whatever they are, so book glyphs
  get their own internal heap (below).
- **Found in QEMU: opening Moby Dick ran out of memory**, and a failed
  allocation aborts the firmware. Its cover JPEG (1663x2560) decodes full size
  to grayscale, 4.3 MB in one block, while the fonts hold 2.5 MB (all nine
  faces are parsed into RAM). The device has the same 8 MB.
  - Guard: done. `image::decode_cost` works out a decode's peak heap from the
    headers (formulas measured with a counting allocator: baseline JPEG ~1x
    the pixel count, progressive 3-7x as it keeps every DCT coefficient, PNG
    3.5-9x), and images over `DECODE_BUDGET` (2 MB) are refused, drawn blank
    or as "No cover". The simulator has the same limit. Moby Dick's cover is
    refused until the next step.
  - Strip decoding: done. Baseline JPEGs in YCbCr or gray (the usual kind)
    decode one iMCU row at a time with zune-jpeg 0.5's raw output (pinned
    `=0.5.16-rc3`, a release candidate); the Y plane goes straight into the
    area-averaging shrink (`Gray::decode_resized`/`decode_fit`), so the
    full-size image never exists. Moby Dick's cover to page size: 0.65 MB
    peak (0.35 MB of it the result) instead of 4.3 MB, pixel-identical to
    decoding whole and resizing; 0.4 and 0.5 decode identically. Library
    thumbnails are now shrunk from the cover-sized image (a few pixels of
    dither differ). Progressive and RGB/CMYK JPEGs still decode whole,
    under the budget; PNGs stream too (step 7b).
  - Fonts on first use: done. A bitmap font (`bitfont::LazyFont`) reads
    only its size headers when opened and each size's glyphs the first time
    that size is drawn or measured; vertical metrics need no glyphs. The
    layout fingerprint no longer measures every face at six sizes: `.ifnt`
    v3 stores a layout hash (sizes, metrics, advances, kerning; not pixels)
    in its header (rerun `make-fonts.sh` after pulling; v1/v2 files are
    refused). In QEMU: fonts open in 1 ms instead of 27, heap after the
    library 0.47 MB instead of 3.35 MB, after counting both books 1.34 MB
    instead of 3.55 MB; internal SRAM is no longer full. Simulator screens
    are byte-identical. Glyph images (`font_memory`, an ignored test): none
    at boot, 123 KB for the library, 364 KB after 20 pages of the Rails
    book, 866 KB of 1,667 KB once it is counted (its CSS uses many sizes).
  - Metrics apart from images: done. A size's `Metrics` (advances, kerning
    as glyph-index pairs: half the memory of codepoint pairs) are read when
    text in it is first measured and kept; its `Images` (one block of pixels
    plus per-glyph placement) when it is first drawn. Counting a book reads
    no images. `bitfont::trim` drops the sizes drawn longest ago past
    `GLYPH_BUDGET` (256 KB, all faces), after every render and draw-ahead;
    a dropped size is read again from the card when next drawn. Simulator
    screens are byte-identical. `font_memory` (host): library 123 KB of
    images + 19 KB of metrics; 20 pages of the Rails book 252 + 88 KB
    (was 364 KB); whole book counted 252 + 223 KB (was 866 KB).
  - Glyphs in internal SRAM: done. `firmware/src/glyph_ram.rs` is a 128 KB
    internal heap only glyph images use, through `bitfont::FastMemory`; the
    four book faces ask for it (`prefer_fast_memory`), and a size that
    doesn't fit goes to PSRAM. In QEMU after 25 pages of Moby Dick: 121 KB
    of it in use; PSRAM back to 0.93 MB in the library afterwards.
  - Stack: QEMU logs its peak (painted at boot). **Before this, decoding a
    cover took 293 KB of the 303 KB stack**, 10 KB from a crash: zune-jpeg
    0.5.16-rc3 clones its ~30 KB Huffman tables by value, several frames
    deep. Fixed in `vendor/zune-jpeg` (tables boxed; see
    `vendor/README.md`): peak now 27 KB of 179 KB (the glyph heap took 128 KB
    of the stack's DRAM). Pixels unchanged.
- Lua on the device: done in QEMU. The firmware links the toolchain's newlib
  (`-lc -lm -lgcc`) with stubs in `firmware/src/libc.rs` (allocator hooks to
  esp-alloc, a `struct _reent` for each core, files that fail, abort as a panic)
  and its own `setjmp`/`longjmp` (`firmware/csrc/setjmp.S`): newlib's spill
  the register windows with a `syscall` trap that esp-hal does not handle.
  The screens' Lua state is 32 KB with `lua32`. The device build will need
  the same once it uses `inkfall-core` (core and Lua are `qemu`-only
  dependencies until then).

### 7b. Book check (harness, memory fix and PNG streaming done)

`bookcheck` (`cargo run --release -p inkfall-sim --bin bookcheck -- testbooks
--report testbooks/report.md`) reads every EPUB in a folder the way the
device would. It opens the book, counts pages in slices, turns every page
with draw-ahead, follows every link and decodes every image. For each book
it reports turn and slice times, blank pages, links that lead nowhere,
images that don't show and why, and heap peaks by stage. A panic is
reported and the run goes on. `testbooks/` (not in git) holds 27
public-domain stress books from Gutenberg and Standard Ebooks: the Bible,
complete Shakespeare, Gibbon, War and Peace, Ulysses, Chinese, Spanish and
French texts, an SVG-heavy calculus book, and illustrated books.

First run (December 2026):
- Fixed: three books panicked in `xml::unescape` (a bare `&` with a
  multi-byte character within 12 bytes). Every book now reads to the end.
- Memory: done. Parsing and laying out a document peaked at about 10x
  its uncompressed size (KJV's 0.25 MB document: 3.4 MB), and page
  counting and the look-ahead layout stacked such peaks: KJV reached
  7.3 MB and SE Gibbon 8.0 MB, at the device's 8 MB of PSRAM. Now:
  - A layout keeps every line's pieces in one list (`Layout`), not a list
    per line, and a piece is 16 bytes, not 32 (text as start and length,
    the typesetter's own texts as `Fixed`). Lines are 64 bytes, not 80.
  - Lists are sized from the text up front (a line per ~30 bytes, a piece
    per ~5) and trimmed, rather than doubled while growing; a block's text
    and spans are exact copies; blocks share an identical style (`Rc`):
    80 bytes a block, not 184.
  - Hyphenation points are cached as bytes in one list, not a list per
    distinct word.
  - Counting pages lays out lines only (`typeset_lines`): no pieces.
  - Moving to a new document drops the old one before laying it out.
  - Counting waits while this document and the next, laid out ahead,
    hold over 1.5 MB (`HEAVY_AHEAD`), so three layouts never stack.

  Every book's pages are unchanged. Highest heap while reading: 4.0 MB
  (was 8.0). Worst case that could line up (book open, the biggest
  chapter held twice, the costliest document counted): 4.4 MB. Further
  savings, if needed: the pieces (about half of what a chapter holds)
  could be recomputed per page instead of kept.
- PNG streaming: done. PNGs were decoded whole (zune-png), within the
  2 MB `DECODE_BUDGET`, so ordinary images were refused: 604x346 palette
  illustrations (2.2 MB), every Standard Ebooks title page (1400x440 gray
  with alpha, 3.7 MB), Gutenberg's PNG covers (1600x2400 RGB, 32 MB). Now
  `Gray::png_rows` (behind `decode_resized` and `decode_fit`) walks the
  chunks itself, inflates the IDAT data a scanline at a time
  (`miniz_oxide`'s stream inflate, 32 KB window), unfilters against the
  row above, converts to gray as `from_png` does (every color type and
  depth, palettes, `tRNS`, alpha onto white) and feeds `Shrink`.
  - Memory: about 58 KB plus the output, whatever the size. A Gutenberg
    cover to page size: 321 KB allocated in all, 263 KB of it the result
    (25 ms here).
  - Pixel-identical to `decode().resize()` across color types, depths,
    palettes, `tRNS`, all five filters, split and single IDATs, and
    images past the 32 KB window. One deliberate difference: zune-png
    reads a 16-bit `tRNS` byte-swapped; the streamed decode reads it
    right.
  - Truncated files keep the rows that arrived, as JPEGs do.
  - Interlaced (Adam7) PNGs, rare in books, still decode whole within the
    budget.
  - Bookcheck: no PNG refused. The sim shows Standard Ebooks title pages
    and Gutenberg's PNG covers.
- SVG images aren't drawn (Calculus Made Easy: 2,273 SVG equations). Now drawn, inline in the text (step 6); bookcheck checks inline images too.
- Times on this machine are fine (slowest page turn 28 ms, slowest slice
  28 ms); measure again on the device (step 8).

### 8. Device bring-up (final stage: once the app is solid)
Only checkable on the real X4 Pro, so it waits until steps 5-7 are done.
- Device drivers so the real build runs `App`: the panel (SSD1677, UC8179,
  UC8279, picked at boot), the SDMMC card, buttons, GT911 touch (and its Home
  key), the fuel gauge and charging pin, the frontlight PWM (cool GPIO8,
  warm GPIO9, from `App::frontlight()`). See `docs/hardware-x4pro.md`.
- **Parity with the simulator.** Everything the simulator does, the device
  does the same way, through the same `core` code. The drivers' whole job:
  - Buttons: GPIO edges (Prev GPIO0, Next GPIO7, Power GPIO3) and the
    GT911's Home key bit, debounced, as `Raw::ButtonDown`/`ButtonUp`
    into `runner::Gestures`. It does the rest: Prev and Next on press,
    Power and Home short on release, held (600 ms, `HOLD_MS`) as soon as
    the time is up (Power held sleeps; Home held per Settings > Controls).
  - Touch: GT911 reports as `Raw::TouchDown`/`TouchMove`/`TouchUp`, in
    logical portrait coordinates. `Gestures` makes taps (tap zones, links,
    footnotes, corners), swipes (page turns, the quick menu pulled down
    from the top edge and pushed back up) and long touches (Look up,
    Bookmark), the long touch firing while the finger is still down. The
    loop wakes at `Gestures::deadline()` (given to `Frames::wait`; an
    embassy timer) to send it.
    Check the GT911's report rate is enough for moves to cancel holds.
  - Frames: `runner::Frames` as in the simulator and QEMU, with
    `after_present` running while the panel's BUSY line is high, so the
    next page is drawn during the refresh, and `idle` in slices between
    inputs.
  - Clock and state the app reads: `App::set_time` from a millisecond
    clock before each event; `App::set_battery` from the fuel gauge
    (the simulator's `--battery`); the frontlight from `App::frontlight()`
    after each event (the simulator tints the paper).
  - Sleep: `Event::Sleep` from Power held works in both. Idle sleep
    (after some minutes with no input) exists in no runner yet: add the
    timeout to `core` (a setting, timed from the last `Raw` input) so the
    simulator and device sleep alike, rather than writing it in the device
    loop.
  - Gray levels: the simulator shows all four levels on every refresh, the
    panel only the black/white plane until step 10b. Judge the device's
    look with `--bw`, and keep the gap in mind for anything that relies on
    gray (anti-aliased text, Text darkness, images, the progress bar).
  - Simulator-only, by design: hot reload of the screens file, `--shot`,
    headless `--keys`, the window's key bindings. QEMU's serial console
    sends no key releases, so it injects held events (P, H) directly.
  - **Done when:** every item works on the device, and a short manual
    script (turn, swipe, pull the quick menu, long-touch a word, hold
    Home, hold Power) behaves identically in the simulator and on the
    device.
- The device build links `inkfall-core` and Lua like the QEMU one (newlib,
  `libc.rs` stubs, our `setjmp`), with the glyph heap and stack peak logging.
- Concurrency (see below): the background worker on core 1 (runs in QEMU,
  11c), with the device's card shared between the cores.
- An event loop that waits, never polls (done in QEMU and the simulator,
  2026-12-21; the device's drivers left). After each idle call,
  `runner::Frames::wait` says how long the runner may sleep: not at all
  (work left, or the next page not drawn ahead yet), until a time (a
  plugin's timer from `App::deadline`, or a hold from
  `Gestures::deadline`), or until something wakes it.
  - QEMU's loop awaits its two UARTs' receive interrupts and that time with
    embassy (`select3`), in place of a 20 ms timer (~50 wake-ups a second).
    Measured: one wake-up in 11 s on the sleep screen. It logs how often it
    slept since the last event, so polling creeping back in shows.
  - The simulator still asks SDL for events every 30 ms (it has no other
    way), but leaves the app alone until something that would wake the
    device does, so a wake-up forgotten there shows on the PC too.
  - Left for the device: await the button and touch interrupts
    (`Input::wait_for_*`, the GT911's INT line) and the panel's BUSY line
    in the same place, and add the battery and idle sleep timers.
- Measure on the device: page draw, layout, refresh times (step 4's numbers
  are the simulator's and QEMU's).

### 9. First flash
- Run `backup-stock.sh`, verify the 16 MiB image and its checksum.
- Flash; fix rotation, touch axes and refresh timing on real hardware.
- Grayscale refresh comes later (step 10b): first flash runs 1-bit only.

### 10. Power
- Light sleep whenever idle: with the loop in step 8 waiting on interrupts,
  the S3 should sit in light sleep between page turns (check with embassy's
  idle hook / esp-hal's power management that it actually gets there).
- Deep sleep with button wake; sleep screen (done in the app: `Event::Sleep`).
- Measure and tune battery life: current while idle on a page, per turn,
  and asleep.

### 10b. Grayscale refresh
Text (2-bit `.ifnt` glyphs) and images (the Images setting) already draw in
the panel's four levels, but nothing shows them yet: `RefreshMode` has only
`Full` and `Fast`, and only the QEMU panel reads `Framebuffer::gray_plane`.
Waits for a real panel, since the waveforms can't be checked anywhere else.
- A `RefreshMode::Gray` per controller (SSD1677, UC8179, UC8279): load the
  gray plane, run the 4-level waveform, measure its time and ghosting
  (see "Open questions"). The simulator shows the grays on a gray refresh.
- One setting for when to pay for it, covering text and images together:
  never (1-bit only, today's look), on full refreshes only, or every page
  turn (smoothest, slowest). Not a per-font bit depth: glyph edges are
  coverage rounded to the nearest gray, which is already right.
- After a gray refresh, a fast refresh must not leave gray edges behind as
  ghosts: check whether the next fast refresh needs to clear them first.
- **Text on every page, as CrossInk does:** CrossInk follows each text page
  turn with a second, grayscale pass over the fast one (its `ReaderRefreshScope`
  sets reader refresh for text pages), and on panels whose driver supports it
  a "two-tone" text mode that keeps both in-between grays apart
  (`setOverlayFullTone`). This is the biggest remaining difference in how
  clean text looks on the panel: until it lands, our anti-aliased glyphs show
  only their 1-bit plane on the device (levels 2-3), and Text darkness only
  changes which pixels reach that plane. Check how long the second pass
  takes per controller, and whether it should run after every turn or only
  when the reader pauses on a page.
- **Done when:** soft text edges and gray images are visible on the panel,
  and fast page turns stay crisp.

### 11. Optimization pass (from a December 2026 review)
What's left after steps 4, 7 and 7b, biggest first (11a and 11b done). Device times are the
20-50x estimate, not measurements; there was no profiler, so 11b comes from
reading the code. 11a and 11b can be checked in the simulator, so they need
not wait for steps 8-10.

#### 11a. Covers: dithered on the card, only thumbnails in RAM (done)
`library::scan` read every book's `.meta` at boot and kept its covers in
`BookInfo` for good: a 240x360 8-bit cover (86 KB) and a 68x96 thumbnail
(6.5 KB), about 88 KB a book. 100 books needed about 9 MB, more than the
8 MB of PSRAM, and boot read all of it from the card. Now:
- Covers are cached already dithered, at both image depths (the Images
  setting), so drawing one is a copy. `.meta` (now `IKM2`; old `IKMD`
  records are read again from the book, once) holds the thumbnail in black
  and white and in grayscale; only the depth in use stays in `BookInfo`.
- The large cover has its own `.cover` file (both depths, ~33 KB), read
  when the detail page shows (also under the quick menu), dropped on
  leaving it, and made again from the book if it's missing.
- Changing the Images setting swaps every thumbnail from the `.meta` files
  on leaving Settings, without opening the books.
- The detail page no longer re-dithers its cover on every redraw.
- The page counts' cache version is unchanged, so nothing is recounted.
- The sleep screen's full-size cover (`sleep_cover`) is separate and unchanged.
- `bookcheck` scans the whole folder as one library first and reports what
  it holds and what boot reads. 120 books: 10.26 MB held and 10.24 MB read
  at boot before; now 0.11 MB in black and white (1.0 KB a book), 0.20 MB
  in grayscale (1.7 KB), 0.26 MB read at boot. The first, cold scan is
  slower (746 -> 1021 ms here: four dithers a book), once per book.
- Library, detail and sleep screens are pixel-identical at both depths,
  on the first scan and from the caches.

#### 11b. Lay out any page alone, not just on resume (done)
Forward turns are laid out ahead, but a turn back into the previous
document, a contents jump or Go to page laid out the whole document first.
Book check's slowest turns are 20-28 ms here (Ulysses, KJV, SE Gibbon):
about 0.5-1.4 s on the device.
- Done. Page counting records where every page starts, as (block, line
  within the block) (`PageCounts::starts`, 8 bytes a page), cached in its
  own `.starts` file (`IKPS`) beside `.pages`: the library keeps every
  book's counts in RAM, but only the open book needs the starts. The job
  writes both; opening a counted book reads its starts.
- The partial document of instant resume is now a run of consecutive
  pages (`EpubReader::layout_pages`; `Doc::known`, `Doc::places`). A jump
  into another document lays out only what it needs: Go to page and
  percent, and contents entries (their counted page), one page; turning
  back into the previous document, its last page; `go_to` (links,
  bookmarks, Back), the pages from the last starting at or before the
  block's start to the last starting in the block, then the one holding
  the byte. The rest is laid out at the next idle tick or before any
  event, as on resume. Without starts (not counted yet, or a stale
  cache), the whole document is laid out, as before.
- `LAYOUT_VERSION` 9: every book is counted once more, to get its starts.
- Checked: `jumps_lay_out_their_pages_alone_and_match_whole_layouts`
  jumps to every page of a book from another document (Go to page,
  `go_to` its position, back turns at document starts) and to every
  contents entry, and compares with a reader without starts: same
  pixels, footer, position, hint, snippet and bookmark state, and the
  same page once completed. The sdcard books: 12,160 jumps, every page
  laid out alone. `jumps_lay_out_their_page_alone` (app) checks the
  starts survive a restart.
- Time (`jump_speed`, ignored test: Go to page into each document's
  middle and back into its last page, summed): Moby Dick 278 -> 51 ms,
  Rails 261 -> 101 ms, Calculus 205 -> 118 ms. Worst single jumps barely
  move (Moby Dick 14 -> 9 ms, Calculus 11 -> 10 ms): what remains is
  opening the zip entry and parsing the chapter, as on resume, plus the
  page's images. Parsing only the blocks needed would be the next step,
  if the device shows it matters.
- The 27 stress books (`INKFALL_BOOKS=$PWD/testbooks`; the variable
  needs an absolute path, as tests run in `crates/core`): 236,257 jumps,
  every one of 77,343 pages laid out alone and matching (48 minutes in
  release).

#### 11c. Counting on core 1 (done in QEMU; the device needs its card driver, step 8)
Counting SE Gibbon takes 958 ms here, about 20-50 s on the device, where it
would compete with page turns on core 0. 11a and 11b shrink what it must do.
- Done (2026-12-20): counting is its own job, `inkfall_core::count`. A
  `Counter` counts one book a document at a time; a `Worker` owns everything
  counting needs (its own `Storage`, `Fonts` loaded from it, a
  `Hyphenator`) and talks to the app only in messages (`ToWorker::Count`,
  `Cancel`, `Pause` in; `Counted` out, with the request id, layout and file
  stamp). The app either counts here, in idle time, with its own fonts (the
  headless sim, tests), or hands books to a `CountService`
  (`App::set_count_service`) and takes results in `App::collect`, which the
  runner's idle calls. Stale results (a request withdrawn, a page shape
  changed) are dropped; the worker is told to pause while the reader holds
  two big chapters (`holding_ahead`), as counting here waits. The app still
  writes the caches: one owner of the card.
- Core 1 (2026-12-21): `firmware/src/qemu/core1.rs` starts it with a 64 KB
  stack (peak 20 KB) and an embassy executor running the worker. The loop is
  shared, `CountLine::work` in `core`: the simulator's window runs the same
  one on a thread. A `CountLine` is a mailbox each way, not a queue (the
  newest request replaces one not yet taken), so it can't overflow. Both
  sides sleep until told something, and new mail stops counting within a
  small piece, without time slices.
- The card, from both cores: QEMU's link is split by direction. One task,
  in an interrupt on core 0, reads everything that arrives and passes on
  events and replies; senders hold a lock for one message, and card requests
  go one at a time. A caller spins until its reply comes. The device's card
  driver should sleep there instead (DMA's interrupt).
- **Core 1 stands aside for input.** `App::handle` pauses the worker and the
  next idle lets it go on (`App::hush_count`). Without it, opening a book in
  QEMU while counting took 4-6 s, not 1.7 s: some of it queueing for the
  card, most of it core 0 computing up to 5x slower. Pure arithmetic on core
  1 cost it 1.5x (QEMU itself), taking the heap's lock 2.3x; the rest is
  unexplained, and QEMU's timing can't say what the chip would do. Measure
  on the device (the log has each event's card requests and waits).
- The heap is TLSF now (bounded time under the lock both cores share), not a
  first-fit search: counting went about 15% faster in QEMU
  (`firmware/.cargo/esp-config.toml`).
- Checked: Moby Dick's caches counted on core 1 match the simulator's byte
  for byte. Tests: `a_worker_counts_what_counting_here_does`,
  `a_workers_stale_counts_are_dropped`, `a_worker_runs_on_another_thread`,
  `a_worker_pauses_while_an_event_is_handled`.
- Typefaces are converted there too (2026-12-23), by the same worker, ahead
  of counting (`ToWorker::Convert` in, `FontNews` out every 5%;
  `App::convert_away`). Each core has its own newlib state (`REENT` in
  `firmware/src/libc.rs`), as FreeType and Lua now run at once. A folder's
  conversion is `convert::FolderJob`, here or there: it reads the font file
  and writes the `.ifnt` 16 KB at a time (through `.inkfall/font.part`), so
  the other core never waits for a whole file. The worker writes the
  `.ifnt` files itself; the app still writes the caches. Everything pauses
  for an event (`Pause::All`), only counting while the heap is short
  (`Pause::Counting`).
  - Checked in QEMU: Georgia's four styles, converted while a book was
    opened, read and left, match the simulator's byte for byte, and so do
    the page counts. 28 s, pauses included; core 1's stack peak 29 of 64 KB.
    Opening Moby Dick took as long with a conversion running as without
    (3.6-4.2 s on a Mac, where QEMU's card is slower than the 1.7 s above).
  - Tests: `a_worker_converts_typefaces_on_another_thread`,
    `what_a_worker_holds_off`,
    `a_folder_is_converted_in_small_pieces_of_the_card`,
    `a_full_card_leaves_nothing_half_written`.

#### 11e. Background work in small pieces (done)
Every piece of background work was a whole document: parsed, its images
sized, typeset, paginated in one go. The slowest were 19-25 ms here (SE
Gibbon, both Ulysses, KJV: typesetting 70-80% of it, parsing the rest),
about 0.5-1.2 s on the device, with input waiting behind them.
- Now resumable: `ChapterParse` (epub crate; `Book::start_chapter`) parses
  64 XML events between checks; `Typesetter` sets a block between checks;
  `DocJob` runs both, sizing images between them. `App::tick_within(out_of_time)`
  passes the runner's deadline down, so idle work stops within a piece:
  counting (`PageCounts::count_document`), completing a page opened alone and
  looking ahead (`EpubReader::work`; a turn or jump that needs the document
  sooner finishes the job begun instead of starting over).
  `Frames::after_present` takes a deadline too (the sim and QEMU: 300 ms,
  about a fast refresh); it ran an unbounded tick after every turn.
  `App::tick()` is `tick_within` with no limit (a document per call, as
  before).
- Same output by construction (the one-shot functions run the same code to
  the end) and checked: `background_pieces` steps every document of the 27
  stress books in the smallest pieces and compares chapter, lines and
  pieces with laying them out at once. Longest piece: 3.3 ms here (one
  72 KB block in Leaves of Grass), from 25 ms; most books under 1 ms.
  Opening a book for counting is under 1 ms.
- Reading a TTF to convert it is in pieces too (11c).
- Images of the next page are no longer decoded in the turn (2026-12-20):
  a turn decodes only the page it shows (`prepare_images`; normally done
  already), and the next page's, or the next document's first, are decoded
  by `EpubReader::prepare_next_images` when `App::draw_ahead` draws it,
  while the panel refreshes. Fairy Tale's first chapter image (852x666
  JPEG to 424x331) is ~4.5 ms here, about 150-300 ms on the device: it was
  paid by the turn before the page holding it, and by look-ahead in one
  piece. Checked: `the_next_pages_images_wait_for_drawing_ahead`.

#### 11d. Smaller wins
- Firmware size (low priority: 740 KB of code in 16 MB of flash). The
  outline-font fallback (fontdue + ttf-parser, ~60 KB) could become a
  feature the device build leaves out. zune-png (~35 KB with zune-inflate)
  now only decodes interlaced PNGs: streaming Adam7 through `miniz_oxide`
  would drop the second inflate.
- `.ifnt` kerning pairs are 10 bytes (two `u32` codepoints, `i16`), about
  24% of `reader.ifnt`; `u16` glyph indices and an `i8` would halve them and
  speed up reading metrics. Card space isn't short (2.6 MB of fonts), so
  this only matters if fonts ever move into flash. Needs `.ifnt` v5.
- Not worth chasing: page draw (~1.8 ms here), progress saving (already
  batched), image decoding (streamed), layout memory (already 8 -> 4 MB).

## Features to add (not started)

New features rather than polish. All of them can be built and checked in
the simulator and QEMU, so they can go before steps 8-10. Controls come
first, because the other two need what it builds: an action layer, a long
press and a home for new settings.

### 12. Controls: the Home button and customization (done in the simulator and QEMU; the device's Home waits for the touch driver, step 8)
- Done. `controls::action` maps an event to an `Action` (`Next`, `Prev`,
  `Select`, `Back`, `Library`, `Menu`, `QuickMenu`, `Bookmark`,
  `Refresh`, `Sleep`, `Tap`) by context (reading, the quick menu, other
  screens) and the settings; `App::act` handles actions, so screens no
  longer match buttons. `controls::page_tap` turns a tap on the page
  (after the corners, links and images) into a turn or the menu.
- Holds: `Event::Hold(Button)` and `Event::HoldAt { x, y }` (`HOLD_MS`
  600), timed by `runner::Gestures` in `core` for every runner: a hold
  fires as soon as its time is up, while still pressed, and the release
  sends nothing (the short press is sent on release). A touch that moves
  24 px is a swipe and never holds. The simulator feeds it keys and the
  mouse; QEMU's console has P and H for holds (a terminal sends no key
  releases); the device feeds it GPIO and GT911 reports (step 8).
- Home: one level back on a short press (a book to its detail page or
  the library, a menu to its page, Contents, Bookmarks and Go to page to
  the menu, Settings to where it was opened from; in the library, the
  next tab), the library on a long press, which goes back a level at a
  time so each screen saves what it saves when left by hand. Contents
  used to resume the page on Home; it now goes to the menu, as its back
  bar did. Power held sleeps, everywhere.
- Settings > Controls, the Settings screen's second page (tabs, and the
  focus runs on from the last text setting): swap Prev/Next; Power in a
  book (menu or next page); Home (back, library, quick menu); Home held
  (library, quick menu, refresh, nothing); tap zones (left third, halves,
  forward everywhere; the middle always opens the menu); swipe to turn
  (on by default: sideways swipes turned nothing before); hold on page
  (bookmark or nothing; Look up joins with step 13). Saved with the rest.
- Checked: `controls` tests for the tables, and app tests for the
  controls page, Home and Home held from deep screens (place and settings
  saved), swipes, long touches, tap zones, Power as next page and Power
  held.

The plan as written before the work:
Today each screen matches raw events (`Prev`, `Next`, `Power`, `Home`,
taps, swipes) itself, about 40 places for `Event::Home` alone, so any
remapping would touch every screen. Home works in the simulator (key H)
and QEMU, but on the device it comes from the GT911's key bit (status
register 0x814E bit 4, `docs/hardware-x4pro.md`), which waits for the touch
driver in step 8.
- An action layer: input maps to actions (`NextPage`, `PrevPage`, `Menu`,
  `Library`, `Back`, `QuickMenu`, `Bookmark`, `Refresh`, `Sleep`,
  `LookUp`, …) through one table per context (reading, menus, lists).
  Screens handle actions, not keys. This is mostly a refactor, checked by
  the existing app tests.
- Home: decide what it means everywhere. Proposal: one level back (reader
  → library, menu → page) on a short press, and the library from anywhere
  on a long press. The runner times presses, so `Event` gains a held form
  (`Hold(Button)`), for Power too.
- Settings > Controls:
  - Swap Prev/Next, for the left hand or the device turned round.
  - What Power does while reading: the menu (today) or next page.
  - What Home does, short and held.
  - Tap zones for turning pages: left/right halves, or back on the left
    third and forward everywhere else (today: the sides, with the centre
    for the menu).
  - Swipe left/right to turn pages: on or off.
  - What a long press on the page does: look up a word (step 13),
    bookmark, or nothing.
  Saved in `.inkfall/settings` like the rest.
- A long-press touch event (`Event::Hold { x, y }`), from the runner,
  needed by step 13.
- **Done when:** every screen acts on actions, each setting above changes
  behaviour in the simulator, and Home works the same way on every screen.

### 13. Dictionary (first version done: lookups, the sheet, StarDict on the card; open below)
Look up a word on the page without leaving the book.
- Done. A long press on a word (Settings > Controls > Long press: Look up,
  the new default; saved settings keep what they had) shows what the
  card's dictionaries say on a sheet over the half of the page the word
  isn't on, with the word inverted on the page (`Framebuffer::invert`).
  Long entries come in pages (‹ ›, or Next and Prev); Next past the last,
  a tap off the sheet, Close or Home put it away. No dictionaries, or no
  entry: the sheet says so (and where dictionaries go).
- Since step 14 (2026-12-20) the sheet is a built-in plugin
  (`crates/core/plugins/dictionary/plugin.lua`): the long press is its
  `look_up` action, the sheet its view over the page (`screens.define`,
  the word marked with `fill = "invert"` nodes), its pages split in Lua as
  before. The search (`dict.rs`: forms, phrases, the sparse index) stays
  in Rust, as `inkfall.look_up`. Each lookup sends `looked_up` to other
  plugins (the word list example keeps them).
- Format (`dict.rs`): StarDict, `.ifo` + `.idx` + `.dict` or dictzip
  `.dict.dz`, in `dictionaries/` on the card, directly or a folder each
  (`Storage::list_dir`, new). Plain, HTML, Pango and XDXF fields are read
  as text (markup through the EPUB parser); phonetics in slashes; binary
  fields skipped. Every dictionary that has the word is shown, in name
  order.
- Never loaded whole: the first lookup builds a sparse index (where the
  entry at or after every 4 KB of `.idx` starts, 4 bytes each), cached in
  `.inkfall/<path>.sidx` (`IKDX`, keyed by the `.idx` stamp and size).
  A lookup binary searches it on the card, reads one block, and inflates
  only what it needs of the dictzip chunk, through 4 KB buffers.
- Choosing the word (`EpubReader::word_at`): the piece under the press
  and the character in it, widened to the word in the block's text, so a
  word hyphenated across lines is whole ("pun-ish" is "punish", both parts
  inverted). Apostrophes and soft hyphens inside it count.
- Matching (`dict::candidates`): a hyphenated compound ("sea-going")
  first, then the word (any case, exact spelling first), then English
  endings (possessives, -s, -es, -ies, -ed, -ied, -ing, -er, -est, -ier,
  -iest, -ly, doubled consonants, a dropped e), then the phrases it makes
  with the word before or after ("ice cream").
- Checked: `dict::tests` (a 6,000-word dictionary plain and dictzip,
  case order, the cache, HTML and typed fields, endings, several
  dictionaries), `a_long_press_looks_the_word_up` (app), and in the
  simulator with `sdcard/dictionaries/sample/`, built by
  `scripts/make-dict.py` (tab-separated word lists to StarDict) from
  `scripts/sample-dictionary.tsv`. `lookup_speed` (ignored): a
  WordNet-sized dictionary (150,000 headwords, dictzip) builds its index
  in 2.3 ms here (3 KB of samples), then a lookup takes 26 µs, 14 reads
  and 9.7 KB from the card; the heap beyond the samples and the entry is
  the inflater (its 32 KB window) and 8 KB, only while inflating.
- Open:
  - Picking a dictionary per book language (the `.ifo` has no standard
    language field), and a choice in Settings when there are several.
  - Definitions drawn by the typesetter (bold, italics, lists) rather
    than as plain text, and tapping a word in a definition to look that
    up.
  - `.syn` files (synonyms pointing at headwords) aren't read.
  - Plain-text books: only EPUBs have word positions to press on.
  - A history of looked-up words per book (for review), and selecting
    several words (step 17).
  - Measure a lookup on the device: card reads dominate there.
- Getting dictionaries: today they're copied to the card by hand (or
  made with `scripts/make-dict.py`). A plugin will download more (step
  14, over Wi-Fi, step 15): a catalog of free StarDict dictionaries
  (Wiktionary-derived, WordNet, GCIDE, bilingual ones), unpacked into
  `dictionaries/<name>/`; the next lookup finds them.

### 14. Plugins in Lua (done 2026-12-20; open below)
Screens are already Lua (`ui/screens.lua`, which can be replaced from the
card). Plugins go further: separate scripts that add to the app without
replacing it.
- Done. The API is `docs/plugins.md`. Decided (2026-12-20): plugins see as
  much of the book as they need (the page, the chapter, any document) and
  may draw on the reading page; the test of the API is whether the
  dictionary can be one, and it is: its sheet moved from Rust into a
  built-in plugin (step 13). Built:
  - Host: `ui/plugins.lua` and `ui/script.rs`, in the screens' Lua state.
    Each plugin is loaded into its own environment (`load` with an `_ENV`
    falling back on the shared globals) with its own `inkfall` and `data`;
    `plugins.<id>` is every plugin's table. Rust calls them one at a time
    through `__plugin_*` functions; questions come back through one
    callback (`Host::ask`, answered by the app, or by `Drawing` while a
    screen is drawn: no card, no changes), requests are queued
    (`Command`: show, close, refresh, save, emit) and done after the call.
  - Limits: an instruction budget (a count hook in `lua-nostd`'s C glue:
    `Lua::set_instruction_limit`; once spent, every instruction fails, so
    `pcall` can't carry on), 2,000,000 a call and 300,000 for drawing on a
    page; the memory limit, 2 MiB for all the scripts (173 KB used with
    the four plugins, on the PC). An error, running long, running out of
    memory or a broken tree stops the plugin (unloaded, memory collected)
    with its reason in Settings > Plugins, where a tap loads it again.
  - Hooks: book opened and closed, page turned (with `forward`), sleep
    (at once, data written after), wake, a timer (`every`; the runners set
    the clock before idle, and a due timer counts as background work),
    and events plugins send each other (`inkfall.emit`). All but sleep
    are queued and told at idle (after the refresh), each with its time.
  - Actions on a reading page (next, prev, select, back, menu, bookmark,
    look_up, tap) are offered to plugins first. Items in the book's menu
    (before Text settings), views of their own or over the page
    (`Screen::Plugin`), drawing over every page (`page`, drawn ahead too)
    and over the sleep screen (`sleep_screen`), settings of their own
    (Settings > Plugins > ›).
  - Questions: the book and library, the position, the page's text and
    words with their boxes, the word at a point, the chapter's text, any
    document's text, the dictionaries and lookups, time and battery.
    Reader additions: `EpubReader::page_text`, `page_words`,
    `chapter_text`, `document_text`.
  - Nodes: `at = {x, y, w, h}` (out of the flow, placed on the screen) and
    `fill = "invert"`.
  - Data: `data`, saved as a Lua literal in `.inkfall/plugin.<id>` on
    `inkfall.save()` (at idle; before sleep at once); the ones turned off
    in `.inkfall/plugins`.
  - Card plugins in `plugins/<id>/plugin.lua`; built-in ones compiled in
    (`script::BUILTIN_PLUGINS`), replaced by a card folder of the same id.
  - Examples on the card (`sdcard/plugins/`): `words` (looked-up words,
    via the dictionary's event and `plugins.dictionary.define`), `stats`
    (reading statistics, its own screen and settings, this sitting on the
    page) and `quote` (a sentence from the page on the sleep screen).
  - Checked: `a_long_press_looks_the_word_up` (the dictionary as a
    plugin, as before), `plugins_from_the_card_hear_events_keep_data_and_add_to_the_book`,
    `broken_and_greedy_plugins_are_stopped_and_reading_goes_on` (syntax
    errors, errors, endless loops with and without `pcall`, a memory hog,
    card questions while drawing, broken trees, another API version),
    `the_example_plugins_on_the_card_work`, and `lua-nostd`'s
    `instruction_limit_stops_endless_loops_even_under_pcall`. In the
    simulator and QEMU: the dictionary, the word list (data written to the
    card through QEMU's card link), statistics on the page, the quote.
- Open:
  - New actions that can be mapped to buttons (step 12's settings name
    built-in actions only; plugins can take those on a page).
  - Items in the quick menu, and a plugin action for Home held.
  - A wall clock: `inkfall.time()` counts from start, so "pages per day"
    waits for a real-time clock (step 8 or Wi-Fi time).
  - Measure the budgets on the chip: 2,000,000 instructions is a guess at
    about a tenth of a second.
- Layout: `plugins/<name>/plugin.lua` on the card, which returns a table
  with its name, version and the plugin API version it was written for. A
  plugin for another API version is listed as unusable, not run.
- What a plugin can do, first version:
  - Hooks: book opened or closed, page turned, sleep and wake, a timer.
    None of them run while a page is being drawn.
  - Add items to the in-book menu, the quick menu and Settings, and open
    screens of its own, built from the same nodes as the built-in screens.
  - Bind actions from step 12, or add new ones that can be mapped to
    buttons.
  - Read (not change) the book's metadata, position, page number,
    chapter, the page's text, and the time and battery.
  - Keep data in `.inkfall/plugins/<name>/` (key-value, written
    atomically).
- One Lua runtime for everything: the screens and every plugin share it.
  Plugins aren't protected from each other (not a goal), so they can call
  each other and the screens directly, and the runtime and libraries load
  once. Each plugin still gets its own environment table (`_ENV`), so
  their globals don't collide by accident.
- The runtime is limited instead, by what it is given: only the safe
  libraries (as today; no `io`, `os`, `debug`, no loading bytecode), no
  file access except through the API (a plugin's own data folder, and the
  books read-only through the reader), and no hardware: light, sleep and
  refresh are requests the app may refuse. Anything not in the API can't
  be done.
- Robustness, not security: an error in a hook disables that plugin and
  shows why; an instruction-count hook stops a call that runs too long
  (we know which plugin was called); the whole runtime has a memory
  budget, and running out is a Lua error the app recovers from. Settings
  > Plugins turns each one on or off.
- Examples to build alongside it, to test the API: reading statistics
  (time per book, pages per day), a clock or a quote on the sleep screen,
  and a word list from dictionary lookups (step 13).
- Later: plugins that draw on the page or footer, and maybe a front end
  for the dictionary written as a plugin.
- A dictionary downloader (planned, after Wi-Fi, step 15): browse a
  catalog of free StarDict dictionaries, download one and unpack it into
  `dictionaries/<name>/` (step 13 finds it at the next lookup). Needs
  HTTPS, saving files to the card outside `.inkfall/`, unpacking (tar.gz
  or zip; `.dict.dz` stays compressed) and progress for long downloads,
  the same pieces the online services below need.
- Online services (later, not planned yet): the API should make plugins
  for library and store services possible (a loan manager of the Libby
  kind, catalogs, sync), so it needs: HTTP and HTTPS through the Wi-Fi
  stack (step 15), JSON, the on-screen keyboard for sign-in and setup
  codes, saving downloaded books to the card (then scanned into the
  library), and long-running work (downloads) with progress, off the
  page-turn path. No such plugin is planned: services like Libby lend
  mostly DRM-protected books (Adobe), which we can't open, and have no
  public API.
- Our own features as plugins, once the API has settled: anything that
  only reads data, adds menu items or screens and reacts to events, and
  that someone might want off or different. Building them on the API is
  what proves it. In order: the sleep screen's content and reading
  statistics (with time left), then Collections and Discover (written as
  plugins from the start), then the library tabs, then perhaps what the
  quick and in-book menus hold. The dictionary's sheet and word list too
  (step 13; the lookup stays in Rust).
- Stays in Rust: parsing, layout, drawing, page counting and caches,
  image decoding, dictionary search, saved state (atomic writes), the
  action table's engine (step 12), power, light and drivers. Nothing in
  Lua runs while a page is drawn, except the footer, as today.
- **Done when:** two example plugins run in the simulator and in QEMU, a
  broken or greedy plugin is stopped and reported without harming
  reading, and the API is documented in `docs/plugins.md`.

### 15. Wi-Fi
The S3 has Wi-Fi; nothing uses it yet. The radio can't be checked in QEMU
(it has no Wi-Fi), so the driver comes with the device stages; everything
above it is built behind a `Net` trait (like `Storage`) that the simulator
implements with the PC's network, so it can be checked there first.
- Driver: `esp-radio` (formerly `esp-wifi`) with `embassy-net`. It needs
  internal SRAM (tens of KB plus buffers), which competes with the 128 KB
  glyph heap: measure and set a budget.
- Off by default; on only while something uses it, and off again after a
  minute idle (power, step 10).
- Joining a network: a list of networks found, and a password typed on an
  on-screen keyboard (a new screen, which plugins can use too). Networks
  saved in the reader's own flash, never on the card.
  - Done (2026-12-23), the keyboard (`keyboard.rs`; drawn by `keyboard` in
    `screens.lua`): letters with shift and caps lock, and two layers of
    symbols, so all of ASCII. Each key is a fast refresh, with the usual
    full one every so many. Used by the library's search (step 19) and by
    plugins (`inkfall.type`).
  - Done (2026-12-23), the Wi-Fi screen (`app/wifi.rs`, `screens.wifi`),
    from Settings and from Send books, which joins a network before it
    turns the server on: the networks in range, a password (asked again if
    refused), and forgetting one. The strongest saved one in range is
    joined by itself. The app says what it wants of the radio
    (`App::wants_wifi`: off, on, a scan, a network to join) and the runner
    tells what came of it (`App::wifi_news`); one that never calls
    `App::offer_wifi` has no Wi-Fi, and nothing changes (QEMU, and the
    simulator without `--wifi`, whose radio is made up). When it's no longer
    wanted the runner may keep it on a while (the minute above), and says
    when it goes off.
  - Passwords never go on the card, which can be lost or copied: the app
    keeps them through `Secrets`, one small record. In the simulator that's
    a file beside the card's folder (`sdcard-flash/wifi`).
  - **Required before joining real networks:** `Secrets` in the internal
    flash, in the stock `nvs` partition (20 KB) or one of our own, decided
    with the partition table (step 8), after the stock backup. It has to
    survive a power cut while saving, and a firmware update. Until then the
    device passes `()`: networks are forgotten at a restart.
  - Not covered: someone with the reader itself can read its flash. A key
    in an eFuse wouldn't stop them without secure boot, which would stop
    owners from installing their own builds.
  - Later: hidden networks (typing a name), networks that want more than a
    password (a sign-in page, a user name).
  - Later: moving the caret (it types and deletes at the end), accented
    letters (a long press), other layouts.
- HTTPS: most catalogs need TLS (`embedded-tls` or `esp-mbedtls`), with a
  CA bundle on the card. Tens of KB of RAM while a connection is open.
- Uses, in order:
  - Getting books onto the card (the open question): a small web server
    on the device, so a browser on the same network can upload, list and
    delete books. No cable or card reader.
    The page is a Svelte 5 app (see Decisions), to grow into settings and
    setting up third-party services.
    - Done (2026-12-21), the groundwork: `Storage` writes a file in pieces
      (`write_at`), renames, deletes and tells the free space, in the
      simulator and over QEMU's link. `app/books.rs` receives a book into
      `.inkfall/upload.part` and renames it once whole (`start_upload`,
      `upload`, `finish_upload`), deletes one (`delete_book`) and looks at
      the card again (`rescan`), renumbering whatever refers to books by
      number. The book being read is never replaced or deleted; a deleted
      book's place and bookmarks are kept, for when it comes back.
    - Done (2026-12-21), the server: `crates/web`, `no_std`, its routes on
      `picoserve` (see Decisions). It lists, receives and deletes books and
      sends covers, and refuses other sites' requests (by `Origin`, and
      `Host` names that aren't the reader's). What it asks of the app are
      messages (`Link`, `Ask`), answered between frames. The simulator
      serves it with `--web PORT`, on this PC only, with tokio on a thread
      of its own; the device needs a `Link` over an embassy channel, to follow
      `App::wants_server` (the radio with it), and
      `picoserve`'s `embassy` feature (it compiles for the S3).
    - Done (2026-12-21), the page and the code. `crates/web/ui` (Svelte 5):
      the books with their covers, sending by drop or picker with progress,
      replacing (asked first), deleting. 23 KB compressed, in
      `crates/web/dist`, which is committed so that building the firmware
      needs no Node: run `npm run build` after changing the page. The API's
      types are written from the Rust ones by `cargo test -p inkfall-web`.
      Everything but the page needs the code the reader shows (six digits,
      new each time the server starts; five wrong ones make everyone wait
      half a minute); a browser that gave it keeps a key
      (`.inkfall/web-key`), so it's asked once. The key travels over plain
      HTTP: fine at home, not on a network one doesn't trust.
    - Done (2026-12-23), the "Send books" screen (`screens.send`), from an
      icon in the library's header, and a button when the card has no books.
      It shows the address, as a QR code too, the code, and what has been
      received. The server is on only while it's up (under the quick menu
      too, not asleep), with a new code each time. The app says when it
      wants it (`App::wants_server`); the runner turns it on or off and says
      how it is (`App::set_server`: off, on with its address and code, or
      why it failed). A runner that never calls that has no server, and
      nothing is offered (QEMU). QR codes are a UI node, `qr`, for plugins
      too (`qrcodegen-no-heap`). A new icon: rerun `make-fonts.sh`.
      The simulator's server is still for this PC only, so a phone can't
      reach it.
    - With the driver: a name, `inkfall.local`, by an mDNS responder that
      runs while the server is on. If another reader has the name, the next
      free one (`inkfall-2.local`). The screen is ready for it
      (`Server::On`'s `name`, large, with the address under it; the QR code
      keeps the address, as older Android phones and some networks can't
      find names), and the web server already accepts `.local` hosts. The
      name and the address are two sites to a browser: each signs in once.
      The simulator has no name; its screenshots show one.
    - Later: signing in by the QR code itself (the code in the address's
      fragment, read by the page); forgetting the browsers that signed in (a
      new key).
    - On the device (step 8): FAT's rename doesn't replace, so the driver
      deletes first; and it must not delete or replace a file the counting
      worker still has open (it's told to cancel, but not waited for).
  - The time, by NTP (a clock, reading statistics).
  - OPDS catalogs (Standard Ebooks, Project Gutenberg, a calibre server):
    browse and download, as a Discover screen.
  - Dictionaries, downloaded by a plugin (step 14).
  - HTTP for plugins (step 14), for those that say they need it in their
    manifest.
- **Done when:** in the simulator, a book uploaded from a browser shows in
  the library and one downloaded from an OPDS catalog opens; on the
  device (after step 9), the same over Wi-Fi, with the radio off when
  idle.

## From CrossPoint and CrossInk (December 2026 review)

What the two C++ firmwares for these readers
([CrossPoint](https://github.com/crosspoint-reader/crosspoint-reader),
[CrossInk](https://github.com/uxjulia/CrossInk), a CrossPoint fork) have
that we don't, from their READMEs, user guides and sources (not run).
Ideas only, not a baseline. Steps 16-24 are planned; the backlog is kept
for reference.

### 16. Firmware updates without a cable
Some units ship with USB flashing locked, and a cable is a chore anyway.
- From the card: a `firmware.bin` in the card's root is offered on boot
  (checked, written to the other OTA slot, booted, the file renamed).
- Over Wi-Fi (step 15): check our GitHub releases, download, the same.
- Two app slots and a rollback: a new image that doesn't reach the library
  boots the old one again. Needs the partition table sorted out in step 8.
- **Done when:** on the device (after step 9), an update from the card and
  one over Wi-Fi both install, and a broken image rolls back.

### 17. Highlights and clippings
- Select text: a long press on a word (step 12) and drag handles, or
  buttons to grow the selection. Save it as a highlight, drawn on the page
  (underline or gray), and look it up (step 13).
- A list per book in the menu, which jumps to each; a note on one, typed
  on the on-screen keyboard (step 15).
- Kept in `.inkfall/<book>.clips` by position (as bookmarks are, so they
  survive a text size change), and exported as text for the PC.
- **Done when:** highlights survive a restart and a change of text size,
  and the list jumps to each.

### 18. Reading statistics and finished books (plugins)
The first of our own features built as plugins (step 14).
- Statistics: sessions, time read, pages turned, pages a minute, by day
  and by book; books finished. Optional as a sleep screen.
- Finished books: a prompt near the end (about 99%) and a "Mark as
  finished" menu item; finished books get a tab or filter in the library,
  and optionally move to a folder.
- **Done when:** both run as plugins, and statistics match a scripted
  reading session in the simulator.

### 19. Library: search, sorting, folders
- Search by title and author (an on-screen keyboard, step 15). Done
  (2026-12-23): from the library's header, found as you type; every word
  has to start a word of the title or author, accents and case aside.
- Sort by title, author, recently opened, recently added; a cover grid as
  well as the list. Done (2026-12-23), the four orders (`app/sort.rs`), from
  an icon by the library's tabs: titles without their articles, authors by
  last name. With no clock, "opened" and "added" are orders of events, kept
  in `.inkfall/recent` and `.inkfall/added`; books that came together sort
  by title. Later: authors by the EPUB's own `file-as`, for names whose
  last word isn't the last name.
- Folders on the card as a browser, or as collections (the Collections
  screen, step 14).
- Should stay fast with 1000+ books: the metadata cache already avoids
  opening books at boot (11a).

### 20. Orientation, night mode, auto page turn
- Reading in landscape (both ways) and upside down: the page box changes,
  so it is a layout setting (the fingerprint changes and books recount);
  buttons follow the orientation, optionally (step 12).
- Night mode: white on black, the framebuffer inverted at refresh.
- Auto page turn every 5-120 seconds, stopped by any input.

### 21. Text overrides and the book's own fonts
- Settings: the book's styles on or off; force alignment (justified,
  left); extra space between paragraphs; force indents (books that come
  out as one wall of text); hyphenation on or off.
- Fonts embedded in the book: off, all but the body font, or all. Needs
  outline fonts drawn at runtime (fontdue, already in the tree), measured
  on the device.

### 22. Fonts from the card (typeface folders done; converting on the device open)
- Done. Each book typeface is a folder of `fonts/` (`Literata/regular.ifnt`,
  `bold`, `italic`, `bold-italic`), as CrossInk's family folders; the
  interface, code and icon faces stay at the top. `Fonts::load` reads them
  through `Storage` in every runner; Typeface lists them in name order
  (Literata by default) and the settings file saves the name
  (`typeface_name`), so adding a folder doesn't change the choice; older
  files' numbers map to Literata and Atkinson Hyperlegible.
  `scripts/add-font.sh` converts a font's folder (static styles by file
  name, or variable `[wght]` files at 400 and 700) on the PC, with its
  license; `make-fonts.sh` builds Literata and Atkinson with it. A Latin
  family of four styles, nine sizes, is about 1.1 MB.
- Open: fonts dropped on the card as they come (`fonts/NAME/*.ttf`), made
  into the same `.ifnt` files on the device. **Text quality comes first**
  (the only limit is drawing a page within a refresh), so it's the FreeType
  code `fontgen` uses, auto-hinter included, for identical output; never
  fontdue or another unhinted rasterizer, whatever they save in flash. A
  folder with only a TTF/OTF waits for conversion rather than being drawn
  from outlines.
  - Done: the conversion is `crates/fontconv`, `no_std` (builds for
    `xtensa-esp32s3-none-elf`, rustybuzz included), over a `FreeType`
    trait that takes FreeType's own load flags; `fontgen` is its command
    line over the system's FreeType. Shaping plans are made once per
    script (rustybuzz's `shape` built one per pair): a Literata style
    went from 283 to 79 ms here, all-scripts Literata from 1830 to 411 ms,
    and every output is byte-identical to before (seven cases: AA, mono
    1 and 2 bpp, hints, levels, charsets, icons).
  - Done: background conversion with a progress bar. `fontconv::Job`
    does a row of shaping or eight glyphs a step (Atkinson at two sizes:
    381 steps, the slowest 240 us here) and reports (done, total).
    `Fonts::load` lists a folder only when every style it has a TTF/OTF
    for has its `.ifnt` (`convert::sources` picks styles by file name as
    add-font.sh does); the rest are `Fonts::waiting`. With a `Converter`
    from the runner (`App::set_converter`; the simulator's is
    `fontconv::system::SystemConverter`, the PC's FreeType), `App::tick`
    converts them before page counting, writes `NAME/<style>.ifnt` beside
    the sources (`Storage::write`, new), and appends the typeface to the
    list (`Typefaces`, append-only, so nothing holding the fonts needs
    rebuilding). Settings and quick settings show "Preparing NAME… 40%"
    with a bar, redrawn every 5%; a failure shows there too. Liberation
    Serif's four styles: 3,007 steps, 327 ms in the simulator, every file
    identical to add-font.sh's.
  - Done: FreeType on the device. `crates/freetype` (freetype-nostd)
    builds FreeType 2.15.0 (the PC's version) from source for the chip and
    the PC; fontgen, the simulator and QEMU all use it, so files match
    everywhere (fontgen `--no-default-features --features system` uses the
    system's, to compare). Without HarfBuzz the auto-hinter left glyphs
    only GSUB reaches (ff/ffi/ffl, arrows) unhinted; `fontconv::gsub_styles`
    ports HarfBuzz's closure into FreeType's glyph-to-style map. Against
    the system FreeType with HarfBuzz: 22 of 34 fonts byte-identical, the
    rest differ only in ¹²³ ª º (sups/ordn feature styles, not ported).
    QEMU converts Liberation Serif Regular in about 2 s (QEMU timing),
    identical to the PC's file. Next: time it on the chip.
  - FreeType on the device: built for Xtensa (newlib, as Lua) with only
    the modules needed (sfnt, truetype, cff, gxvar, smooth, autofit), a
    `FreeType` impl over it, and a check that its output matches the PC's
    byte for byte; this also measures a glyph's cost there. Of the 79 ms a
    style takes here, ~57 are shaping (kerning and ligature tables, fixed)
    and ~22 the nine sizes' glyphs; estimated 20-40 s a family on the
    device.
  - Then glyphs as pages need them, as KOReader and CrossInk do (FreeType
    on this chip, with metric, kerning and bitmap caches and idle-time
    prewarming): a page uses ~100 distinct glyphs, so a cold page should
    fit in a refresh (to measure). Only the tables are built up front
    (seconds); glyphs render on first use into the card's cache, and a
    prebuilt `.ifnt` is that cache filled. Any size becomes possible, not
    just the nine built. FreeType's own kerning reads only the old `kern`
    table, so kerning stays ours (GPOS through shaping, or read directly
    if exactly the same).
  - Choosing the UI font too.

### 23. KOReader position sync
Sync the reading position with KOReader's sync server (or a self-hosted
one) over Wi-Fi: same book on a phone or another reader. Its API is
public and simple (document hash, progress). On opening and leaving a
book, and on sleep.

### 24. Bluetooth page-turner remotes
The S3 has BLE: pair a page-turner remote (they act as keyboards: HID
over GATT) and map its short and long presses to actions (step 12).
Memory for the BLE stack in internal SRAM is the open question.

### Backlog (reference only, not planned)
- Reading aids: Focus Reading (word starts in bold), guide dots, a reading
  ruler (CrossInk).
- Tables laid out as tables (we only handle code listings in tables).
- Strikethrough, `<hr>`, "redaction" styling: check what we do today.
- Scripts beyond Latin: right-to-left, complex shaping, CJK line breaking
  and ruby; hyphenation for more languages.
- Images: GIF (first frame), and alt text instead of images, or none.
- Formats: Xteink's XTC/XTCH (pre-rendered pages), BMP files.
- DRM: Readium LCP (CrossPoint unlocks it through its own service, with a
  key only its official builds carry).
- Dictionary: suggestions when a word isn't found.
- Wi-Fi extras: hotspot mode (no network to join), WebDAV, Calibre's
  wireless device connection, settings from a browser, an EPUB optimizer
  (shrinks images before upload), QR codes for the address.
- Sleep screen: custom images, a pinned favourite, transparent overlays,
  "quick resume".
- Themes, and UI languages (CrossPoint has 34; our wording is English, in
  `screens.lua`).
- Screenshots; a crash screen with recovery; clearing caches from the
  device.
- Device-to-device sync of position and statistics (CrossInk).
- USB drive mode (the card as USB storage; the open question below).
- Clock: time zone setting (NTP is in step 15).
- Auto-sleep time as a setting (step 10).

## Decisions

- **One way to run async work: embassy** (2026-12-21). On the device, one
  executor per core: core 0 for what mostly waits (app, input, panel, web
  server), core 1 for one worker doing heavy jobs one at a time, with
  `embassy-sync` channels between them carrying owned messages. Tasks sleep
  until an event; nothing polls. Not tokio (it needs an OS and `std`), and
  no work-stealing or general `spawn`: placement is fixed, so background
  work can't hold up a page turn. Embassy runs on a PC too, so the
  simulator should move to the same tasks, a thread standing in for each
  core; tokio stays only as its web server's sockets, or goes if picoserve
  sits easily on something else. Order: the event-driven loop (done), page
  counting on core 1 with the card shared between cores (done), typeface
  conversion there (done), then sleep
  and measured current on the device (step 10).
- **The web interface is Svelte 5** (2026-12-21; step 15), in TypeScript,
  built by Vite: it will grow past uploads into settings and third-party
  services, mostly forms, and Svelte has scoped CSS, state and form bindings
  built in. Chosen over Preact 11 (close: slower to change, React's model),
  React and Vue (larger, no gain here), and pushing the interface from Rust
  (each browser's state and an open connection on the reader). Plain Svelte
  with a small hash router, not SvelteKit; runes only; versions pinned. The
  browser does the drawing; the reader serves the built files, compressed,
  from flash, and a JSON API.
- **HTTP is `picoserve`'s** (2026-12-21), rather than our own server, which
  the first version had: made for embassy and `no_std`, and it runs on tokio
  in the simulator. Worked around in `crates/web/src/server.rs`: its path
  parameters stop at 128 bytes (book names are longer), its read timeout is
  for the whole request (an upload's is for each piece), it takes a length
  it can't read for none (refused first), and it has no `Expect:
  100-continue` (`curl` waits a second before sending a big file).
- **Plugins see the whole book and may draw on the page** (2026-12-20):
  no restriction beyond what keeps reading safe (budgets, the memory
  limit, no card questions while drawing). The API is judged by whether
  our own features can be plugins; the dictionary's sheet is one.
- **Rust, `no_std` core**, shared by the simulator and firmware. The firmware
  uses esp-hal 1.3, embassy and the `esp` toolchain. The workspace excludes `firmware/`.
- **Runner logic in `core`** (`runner`): input timing (`Gestures`: taps,
  swipes, holds from raw presses and touches with timestamps) and the frame
  order (`Frames`: show the page drawn ahead or render, present, then draw
  the next ahead; idle work in slices). The simulator and QEMU each had
  their own copy, and only the simulator timed touches, which would have
  left the device to grow a third, different one.
- **Our own EPUB renderer** (a subset of HTML/CSS) rather than porting a browser engine.
- **Fonts are pre-rendered bitmaps** (`.ifnt`), made on the PC by
  `inkfall-fontgen` with FreeType hinting, at fixed sizes (16-40 px). Outline
  TTF is only a fallback. Rebuild with `scripts/make-fonts.sh` from `fonts-src/`;
  add a typeface with `scripts/add-font.sh` (step 22).
- **Literata 400 for reading**; Atkinson Hyperlegible for the UI. Both SIL OFL.
- **2-bit glyphs, anti-aliased:** FreeType's normal rendering, coverage sorted
  into levels at a quarter, half and three quarters (as CrossInk). Fast 1-bit
  refreshes show levels 2-3, the pixels at least half covered. The old hinted
  black-and-white rendering (`--render mono`) bent shapes onto the pixel grid.
- **Text darkness** (Settings: Normal, Dark, Darker): at draw time, a glyph's
  lightest gray goes up a level (Dark) or every in-between gray does
  (Darker), as CrossInk's `textDarkness`. Ink never spreads past the glyph, so
  it isn't part of the layout. `font::darken`, applied to book text only.
- **Decomposed accents compose** as text enters a block (`content.rs`
  `push_styled`; `compose_accents` for plain text): a combining mark that
  canonically composes with the letter before it replaces the letter, one mark
  at a time, so stacked Vietnamese marks compose too (`unicode-normalization`,
  `no_std`). The fonts have no mark positioning, so loose marks drew detached.
- **Advances in 64ths of a pixel** (`.ifnt` v5, FreeType's unhinted advances
  and exact kerning): text adds them up exactly and rounds only each glyph's
  position, so spacing stays even. v3/v4 files read as whole pixels.
- **Layout:** whole-paragraph line breaking (TeX-like, squared slack plus
  hyphen penalty), 1 em maximum word gap, Liang hyphenation for English.
- **Scripting is Lua 5.5** through `crates/lua` (`lua-nostd`): the C
  reference implementation, vendored unmodified (not a submodule), with our
  own hand-written bindings. Generic crate, no Inkfall dependencies, so it can
  move out later. Safe libraries only by default; `load` is text-only.
- **Screens are described in Lua, laid out in Rust.** A screen is a function
  from a state table to a tree of nodes (`column`, `row`, `text`, `icon`,
  `cover`, `progress`, …); Rust does the layout, drawing and hit testing.
  Chosen over a static layout file (the screens have too much logic) and over
  Lua drawing pixels (slow, and Rust would lose track of what's on screen).
  Performance-critical drawing (the reader page) stays in Rust.
- **What goes in git:** open-licence sources we build from are tracked, each
  with its licence next to it: `fonts-src/`, the vendored Lua in
  `crates/lua/vendor/lua/`, and patched crates in `vendor/` (each patch and
  its reason in `vendor/README.md`). Generated files, books and backups stay out:
  `.ifnt`, `sdcard/.inkfall/`, `.epub`, `backups/`.

## Concurrency on the device

Estimates from the chip's specs and how embassy works; nothing measured on
hardware yet (QEMU doesn't model timing).

- **Where time goes:** mostly waiting. A fast panel refresh is ~300-500 ms on
  the BUSY pin, a full one 1-2 s, and SD reads take milliseconds. CPU work per
  page should be tens of ms on the device.
- **Core 0, async tasks (embassy):** UI, input, display and SD access.
  Cooperative and nearly free. Overlaps the waiting: draw page N+1 and read the
  card while the panel shows page N.
- **Core 1, background worker** fed through a message channel: building the
  layout cache, decoding covers, typesetting the next chapter ahead. Keeps
  button presses responsive and roughly doubles background throughput.
- **Rules:**
  - One card request at a time, whichever core asks (QEMU: a lock held for
    the request and its reply, which one task receives).
  - Share only `Sync` data between cores. Bitmap fonts can be shared; the
    outline-font cache uses `RefCell`, so it can't.
  - Keep hot data, such as the glyphs for the size in use (~40 KB), in internal
    SRAM. Both cores share the PSRAM cache bandwidth.
  - Cut allocations in the layout path: the heap lock gets contended when both
    cores allocate.
  - Let core 1 idle (sleep) when it has no work, to save power.
  - One place decides on light sleep: only with both cores, the panel and
    the card idle.
- **Design consequence:** the layout cache (step 2) is a job that runs
  elsewhere and reports progress, not something the UI waits for.

## Open questions

- Grayscale refresh on each controller variant: how many passes, how long, and whether it ghosts.
- Rotation direction of the framebuffer (`display.rs` `to_native`): unverified.
- What the library tabs should become (placeholders for now).
- Home button (step 12): is a short press back and a long press the
  library the right split, or should Home always go to the library?
- Dictionaries (step 13): which free dictionaries to recommend, and whether
  to support any format besides StarDict (Kindle MOBI dictionaries,
  plain-text lists).
- Getting books onto the card: Wi-Fi upload first (step 15); USB through
  the pogo dongle too?
