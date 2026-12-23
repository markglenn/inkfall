//! Interface icons: Lucide (lucide.dev, ISC licence), pre-rendered from its
//! font by `inkfall-fontgen` into `fonts/icons.ifnt` like the text faces (crisp
//! black with light gray edges). Lucide icons are outlines; a filled variant
//! (the selected tab, a favourite) inks everything the outline encloses.
//!
//! The battery is drawn here instead: its fill follows the charge level.

use alloc::vec::Vec;

use embedded_graphics::{
    prelude::*,
    primitives::{PrimitiveStyle, PrimitiveStyleBuilder, Rectangle, StrokeAlignment},
};

use crate::{
    display::{Framebuffer, INK, PAPER},
    font::Font,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    /// "<": back to the previous screen.
    Back,
    Bookmark,
    /// Open book (the library).
    Book,
    /// Compass (discover).
    Compass,
    /// Folder (collections).
    Folder,
    /// Gear (settings).
    Settings,
    /// Lines with a heading (table of contents).
    Contents,
    /// A large and a small "A" (text size and layout).
    Text,
    /// "i" in a circle (about the book).
    Info,
    /// Books on a shelf (the library).
    Library,
    /// A framed picture (an image in a book).
    Image,
    /// A number sign (go to a page).
    Hash,
    /// A bookmark with a plus (add one).
    BookmarkAdd,
    /// A bookmark with a minus (remove it).
    BookmarkRemove,
    /// A book with a bookmark (the list of bookmarks).
    Bookmarks,
    /// A backspace key.
    Delete,
    /// A sun (the frontlight, brighter).
    Sun,
    /// A small sun (the frontlight, dimmer).
    SunDim,
    /// A flame (a warmer light).
    Flame,
    /// Circling arrows (a full refresh of the screen).
    Refresh,
    /// A crescent moon (sleep).
    Moon,
    /// A light bulb (the frontlight on).
    Light,
    /// A light bulb struck through (the frontlight off).
    LightOff,
    /// A book with an arrow down onto it (send books to the reader).
    Receive,
    /// A magnifying glass.
    Search,
    /// A broad arrow up (the keyboard's shift).
    Shift,
    /// Wi-Fi's arcs.
    Wifi,
    /// Lines getting shorter, and an arrow down (the shelf's order).
    Sort,
}

impl Icon {
    pub const ALL: [Icon; 28] = [
        Icon::Back,
        Icon::Bookmark,
        Icon::Book,
        Icon::Compass,
        Icon::Folder,
        Icon::Settings,
        Icon::Contents,
        Icon::Text,
        Icon::Info,
        Icon::Library,
        Icon::Image,
        Icon::Hash,
        Icon::BookmarkAdd,
        Icon::BookmarkRemove,
        Icon::Bookmarks,
        Icon::Delete,
        Icon::Sun,
        Icon::SunDim,
        Icon::Flame,
        Icon::Refresh,
        Icon::Moon,
        Icon::Light,
        Icon::LightOff,
        Icon::Receive,
        Icon::Search,
        Icon::Shift,
        Icon::Wifi,
        Icon::Sort,
    ];

    /// Lucide's codepoint for the icon (its `font/codepoints.json`). The
    /// list given to `inkfall-fontgen --chars` in `scripts/make-fonts.sh`
    /// must include every one.
    pub const fn codepoint(self) -> char {
        match self {
            Icon::Back => '\u{e06e}',     // chevron-left
            Icon::Bookmark => '\u{e060}', // bookmark
            Icon::Book => '\u{e05f}',     // book-open
            Icon::Compass => '\u{e09b}',  // compass
            Icon::Folder => '\u{e0d7}',   // folder
            Icon::Settings => '\u{e154}', // settings
            Icon::Contents => '\u{e61e}', // table-of-contents
            Icon::Text => '\u{e587}',     // a-large-small
            Icon::Info => '\u{e0f9}',     // info
            Icon::Library => '\u{e100}',  // library
            Icon::Image => '\u{e0f6}',    // image
            Icon::Hash => '\u{e0ef}',     // hash
            Icon::BookmarkAdd => '\u{e23d}',    // bookmark-plus
            Icon::BookmarkRemove => '\u{e23c}', // bookmark-minus
            Icon::Bookmarks => '\u{e3f1}',      // book-marked
            Icon::Delete => '\u{e0ae}',         // delete
            Icon::Sun => '\u{e178}',            // sun
            Icon::SunDim => '\u{e299}',         // sun-dim
            Icon::Flame => '\u{e0d2}',          // flame
            Icon::Refresh => '\u{e145}',        // refresh-cw
            Icon::Moon => '\u{e11e}',           // moon
            Icon::Light => '\u{e1c2}',          // lightbulb
            Icon::LightOff => '\u{e208}',       // lightbulb-off
            Icon::Receive => '\u{e3ee}',        // book-down
            Icon::Search => '\u{e151}',         // search
            Icon::Shift => '\u{e1e4}',          // arrow-big-up
            Icon::Wifi => '\u{e1ae}',           // wifi
            Icon::Sort => '\u{e047}',           // arrow-down-wide-narrow
        }
    }

    /// Ink levels (0 paper .. 3 black) of the icon in a `px` x `px` square,
    /// row-major; `filled` inks the enclosed areas too. `None` if the font
    /// lacks it.
    fn levels(self, font: &Font, px: u16, filled: bool) -> Option<Vec<u8>> {
        let bitmap = font.bitmap()?;
        let metrics = bitmap.metrics(px);
        let images = bitmap.images(px);
        let g = images.glyph(metrics.index(self.codepoint())?)?;
        let n = px as usize;
        let mut out = alloc::vec![0u8; n * n];
        // The em square's top is `ascent` above the baseline.
        let (ox, oy) = (g.left as i32, metrics.ascent as i32 - g.top as i32);
        for y in 0..g.height as usize {
            for x in 0..g.width as usize {
                let (tx, ty) = (ox + x as i32, oy + y as i32);
                if (0..n as i32).contains(&tx) && (0..n as i32).contains(&ty) {
                    out[ty as usize * n + tx as usize] = g.level(x, y);
                }
            }
        }
        if filled {
            fill_enclosed(&mut out, n);
        }
        Some(out)
    }

    /// Draw in a `px` x `px` square at `at` (top-left). `invert`: paper on
    /// ink (on a black button). Only the icon's own pixels are written.
    /// Nothing is drawn if the icon font is missing.
    pub fn draw(self, fb: &mut Framebuffer, font: Option<&Font>, at: Point, px: u16, filled: bool, invert: bool) {
        let Some(levels) = font.and_then(|f| self.levels(f, px, filled)) else { return };
        draw_levels(fb, &levels, px as usize, at, invert);
    }
}

/// Ink every pixel the outline encloses: whatever isn't black and can't be
/// reached from outside the square without crossing black.
fn fill_enclosed(levels: &mut [u8], n: usize) {
    let mut outside = alloc::vec![false; n * n];
    let mut stack: Vec<usize> = (0..n).flat_map(|k| [k, (n - 1) * n + k, k * n, k * n + n - 1]).collect();
    while let Some(i) = stack.pop() {
        if outside[i] || levels[i] >= 2 {
            continue;
        }
        outside[i] = true;
        let (x, y) = (i % n, i / n);
        if x > 0 {
            stack.push(i - 1);
        }
        if x + 1 < n {
            stack.push(i + 1);
        }
        if y > 0 {
            stack.push(i - n);
        }
        if y + 1 < n {
            stack.push(i + n);
        }
    }
    // Only what's inside: the outline itself (dark edges included) is kept.
    for (l, o) in levels.iter_mut().zip(outside) {
        if !o && *l < 2 {
            *l = 3;
        }
    }
}

/// Write `levels` (an n x n square) a column at a time.
fn draw_levels(fb: &mut Framebuffer, levels: &[u8], n: usize, at: Point, invert: bool) {
    let words = n.div_ceil(64);
    let (mut c, mut i, mut o) = (alloc::vec![0u64; words], alloc::vec![0u64; words], alloc::vec![0u64; words]);
    for x in 0..n {
        c.fill(0);
        i.fill(0);
        o.fill(0);
        for y in 0..n {
            let l = levels[y * n + x];
            if l == 0 {
                continue;
            }
            let e = if invert { 3 - l } else { l };
            let (w, bit) = (y / 64, 1u64 << (y % 64));
            c[w] |= bit;
            if e >= 2 {
                i[w] |= bit;
            }
            if e & 1 == 1 {
                o[w] |= bit;
            }
        }
        if c.iter().any(|&b| b != 0) {
            fb.write_column(at.x + x as i32, at.y, n, &c, &i, &o);
        }
    }
}

/// Height of a battery drawn `w` wide.
pub fn battery_height(w: u32) -> u32 {
    (w * 9 / 20).max((w / 14).max(2) * 3 + 2)
}

/// A battery `w` pixels wide (about half as tall) at `at` (top-left), filled
/// to `percent`. Whole pixels, so it stays crisp at any size.
pub fn draw_battery(fb: &mut Framebuffer, at: Point, w: u32, percent: u8, invert: bool) {
    let (ink, paper) = if invert { (PAPER, INK) } else { (INK, PAPER) };
    let stroke = (w / 14).max(2);
    let nub = (w / 10).max(2);
    let body_w = w - nub;
    let h = battery_height(w);
    let rect = |x: u32, y: u32, rw: u32, rh: u32| Rectangle::new(at + Point::new(x as i32, y as i32), Size::new(rw, rh));
    let outline = PrimitiveStyleBuilder::new().stroke_color(ink).stroke_width(stroke).stroke_alignment(StrokeAlignment::Inside).build();
    let _ = rect(0, 0, body_w, h).into_styled(outline).draw(fb);
    // Clear the inside (the battery may sit on anything), then the charge.
    let _ = rect(stroke, stroke, body_w - 2 * stroke, h - 2 * stroke).into_styled(PrimitiveStyle::with_fill(paper)).draw(fb);
    let nub_h = h / 2;
    let _ = rect(body_w, (h - nub_h) / 2, nub, nub_h).into_styled(PrimitiveStyle::with_fill(ink)).draw(fb);
    let pad = 2 * stroke;
    let (full_w, fh) = (body_w.saturating_sub(2 * pad), h.saturating_sub(2 * pad));
    let fw = (full_w * percent.min(100) as u32).div_ceil(100);
    if fw > 0 && fh > 0 {
        let _ = rect(pad, pad, fw, fh).into_styled(PrimitiveStyle::with_fill(ink)).draw(fb);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The card's icon font, if it's been built (tests are skipped otherwise).
    fn icons() -> Option<Font> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdcard/fonts/icons.ifnt");
        Font::from_bytes(&std::fs::read(path).ok()?).ok()
    }

    fn black(l: &[u8]) -> usize {
        l.iter().filter(|&&v| v == 3).count()
    }

    #[test]
    fn every_icon_is_in_the_font_at_every_size() {
        let Some(f) = icons() else { return };
        for px in [20, 24, 28, 32] {
            for i in Icon::ALL {
                let l = i.levels(&f, px, false).unwrap_or_else(|| panic!("{i:?} missing at {px}"));
                let b = black(&l);
                assert!(b > 0 && b < l.len() / 2, "{i:?} at {px}: {b} black pixels");
            }
        }
    }

    #[test]
    fn filled_inks_what_the_outline_encloses() {
        let Some(f) = icons() else { return };
        for i in [Icon::Bookmark, Icon::Book, Icon::Folder] {
            let (o, s) = (i.levels(&f, 28, false).unwrap(), i.levels(&f, 28, true).unwrap());
            assert!(black(&s) > black(&o) * 2, "{i:?}: {} vs {}", black(&s), black(&o));
            assert!(o.iter().zip(&s).all(|(a, b)| a == b || *b == 3), "{i:?}: filling only adds ink");
        }
        // The chevron encloses nothing.
        assert_eq!(Icon::Back.levels(&f, 28, true), Icon::Back.levels(&f, 28, false));
    }

    #[test]
    fn enclosed_areas_and_only_those_are_filled() {
        // A ring with a gap on the right: nothing inside gets filled; closed,
        // the middle does.
        let mut open: Vec<u8> = concat!("......", ".3333.", ".3..3.", ".3....", ".3333.", "......")
            .bytes()
            .map(|b| if b == b'3' { 3 } else { 0 })
            .collect();
        let mut closed = open.clone();
        closed[3 * 6 + 4] = 3;
        let before = open.clone();
        fill_enclosed(&mut open, 6);
        assert_eq!(open, before, "a gap lets the outside in");
        fill_enclosed(&mut closed, 6);
        assert_eq!((closed[2 * 6 + 2], closed[3 * 6 + 3], closed[0]), (3, 3, 0));
    }

    #[test]
    fn drawing_writes_the_levels_and_inverts() {
        let Some(f) = icons() else { return };
        let l = Icon::Settings.levels(&f, 32, false).unwrap();
        let mut fb = Framebuffer::new();
        Icon::Settings.draw(&mut fb, Some(&f), Point::new(10, 20), 32, false, false);
        for y in 0..32u32 {
            for x in 0..32u32 {
                assert_eq!(fb.level(10 + x, 20 + y), l[(y * 32 + x) as usize], "({x}, {y})");
            }
        }
        let mut fb = Framebuffer::new();
        Icon::Settings.draw(&mut fb, Some(&f), Point::zero(), 32, false, true);
        assert!((0..32u32).all(|y| (0..32u32).all(|x| fb.level(x, y) != 3)), "white on black leaves no black");
        // No font: nothing drawn, no panic.
        let mut fb = Framebuffer::new();
        Icon::Settings.draw(&mut fb, None, Point::zero(), 32, false, false);
        assert!(fb.as_bytes().iter().all(|&b| b == 0xFF));
    }

    #[test]
    fn battery_fills_with_its_level_inside_its_box() {
        let ink_at = |p: u8| {
            let mut fb = Framebuffer::new();
            draw_battery(&mut fb, Point::new(5, 5), 30, p, false);
            let (w, h) = (30, battery_height(30));
            let inside = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter(|&(x, y)| fb.is_ink(5 + x, 5 + y)).count();
            let all = (0..60).flat_map(|y| (0..60).map(move |x| (x, y))).filter(|&(x, y)| fb.is_ink(x, y)).count();
            assert_eq!(inside, all, "nothing outside its box at {p}%");
            all
        };
        let v: Vec<usize> = [0, 10, 50, 100].iter().map(|&p| ink_at(p)).collect();
        assert!(v.windows(2).all(|w| w[0] < w[1]), "{v:?}");
    }

    /// Every icon at each size, outline and filled, plus batteries, into a
    /// PGM for looking at:
    /// `INKFALL_ICON_SHEET=/tmp/icons.pgm cargo test -p inkfall-core icon_sheet -- --ignored`
    /// (`INKFALL_ICON_FONT` picks another font file).
    #[test]
    #[ignore]
    fn icon_sheet() {
        let Ok(out) = std::env::var("INKFALL_ICON_SHEET") else { return };
        let f = match std::env::var("INKFALL_ICON_FONT") {
            Ok(p) => Font::from_bytes(&std::fs::read(p).unwrap()).unwrap(),
            Err(_) => icons().expect("no icon font"),
        };
        let mut fb = Framebuffer::new();
        let sizes = [20u16, 24, 28, 32];
        for (r, &px) in sizes.iter().enumerate() {
            let y = 4 + r as i32 * 44;
            for (c, i) in Icon::ALL.iter().enumerate() {
                i.draw(&mut fb, Some(&f), Point::new(4 + c as i32 * 38, y), px, false, false);
            }
            for (c, i) in [Icon::Bookmark, Icon::Book].iter().enumerate() {
                i.draw(&mut fb, Some(&f), Point::new(4 + (6 + c as i32) * 38, y), px, true, false);
            }
            draw_battery(&mut fb, Point::new(4 + 8 * 38, y + 6), px as u32 + 6, 60, false);
        }
        let (w, h) = (480u32, 4 + sizes.len() as u32 * 44);
        let mut pgm = std::format!("P5 {w} {h} 255\n").into_bytes();
        pgm.extend((0..h).flat_map(|y| (0..w).map(move |x| (y, x))).map(|(y, x)| [255u8, 170, 85, 0][fb.level(x, y) as usize]));
        std::fs::write(out, pgm).unwrap();
    }
}
