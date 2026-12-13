//! Reading an EPUB: one chapter document laid out at a time, pages turned
//! across document boundaries, and where we are in the book.

use alloc::{string::String, vec::Vec};
use core::ops::Range;

use embedded_graphics::{
    prelude::*,
    text::{Baseline, Text},
};
use inkfall_epub::{Book, Chapter, Source};

use crate::{
    display::Framebuffer,
    display::DARK,
    typeset::{Faces, Geometry, TLine, paginate, span_px, typeset},
};

/// A place in the book that survives re-layout: document and block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    pub spine: usize,
    pub block: usize,
}

/// Page geometry for book text.
#[derive(Clone, Copy)]
pub struct PageBox {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub px: u16,
}

pub struct EpubReader<F> {
    book: Book<F>,
    spine: usize,
    chapter: Chapter,
    lines: Vec<TLine>,
    pages: Vec<Range<usize>>,
    page: usize,
    /// Uncompressed size of each document, for percent read.
    sizes: Vec<u64>,
    /// Top-level table-of-contents entries: document index and fragment.
    chapters: Vec<(Option<usize>, Option<String>)>,
    pbox: PageBox,
    /// The book is in English (or doesn't say): our patterns apply.
    hyphenate: bool,
    /// Pages in every document, once the layout cache has them.
    counts: Option<Vec<u32>>,
}

/// Should hyphenation patterns (English only, for now) apply to this book?
pub fn hyphenates<F>(book: &Book<F>) -> bool {
    book.package.language.as_deref().is_none_or(|l| l.to_ascii_lowercase().starts_with("en"))
}

/// Pages in document `spine` as the reader would show them (0 if it has nothing to show).
pub fn count_pages<F: Source>(book: &mut Book<F>, spine: usize, faces: &impl Faces, pbox: PageBox) -> u32 {
    let ch = book.chapter(spine).unwrap_or_default();
    let lines = typeset(&ch, faces, &Geometry { width: pbox.width, px: pbox.px, hyphenate: hyphenates(book) });
    if lines.is_empty() { 0 } else { paginate(&lines, pbox.height).len() as u32 }
}

impl<F: Source> EpubReader<F> {
    /// Start reading `book` at `at`.
    pub fn open(book: Book<F>, at: Position, faces: &impl Faces, pbox: PageBox) -> Self {
        let sizes = book.spine_sizes();
        let chapters = book.toc.iter().filter(|t| t.depth == 0).map(|t| (book.spine_index(&t.path), t.fragment.clone())).collect();
        let hyphenate = hyphenates(&book);
        let mut r = Self { book, spine: 0, chapter: Chapter::default(), lines: Vec::new(), pages: alloc::vec![0..0], page: 0, sizes, chapters, pbox, hyphenate, counts: None };
        let spine = at.spine.min(r.book.spine_len().saturating_sub(1));
        r.load(spine, faces);
        // The last page starting at or before the saved block.
        r.page = r.pages.iter().rposition(|p| r.lines.get(p.start).is_none_or(|l| l.block <= at.block)).unwrap_or(0);
        r
    }

    pub fn title(&self) -> Option<&str> {
        self.book.package.title.as_deref()
    }

    /// Lay out document `spine`. Unreadable documents become empty pages.
    fn load(&mut self, spine: usize, faces: &impl Faces) {
        self.spine = spine;
        self.chapter = self.book.chapter(spine).unwrap_or_default();
        self.lines = typeset(&self.chapter, faces, &Geometry { width: self.pbox.width, px: self.pbox.px, hyphenate: self.hyphenate });
        self.pages = paginate(&self.lines, self.pbox.height);
        self.page = 0;
    }

    /// Next page, moving into the next document at the end of this one.
    /// Returns false at the end of the book.
    pub fn next(&mut self, faces: &impl Faces) -> bool {
        if self.page + 1 < self.pages.len() {
            self.page += 1;
            return true;
        }
        // Skip documents with nothing to show.
        let (spine, page) = (self.spine, self.page);
        for s in spine + 1..self.book.spine_len() {
            self.load(s, faces);
            if !self.lines.is_empty() {
                return true;
            }
        }
        // End of the book: stay where we were.
        if self.spine != spine {
            self.load(spine, faces);
            self.page = page;
        }
        false
    }

    /// Previous page, moving to the end of the previous document.
    pub fn prev(&mut self, faces: &impl Faces) -> bool {
        if self.page > 0 {
            self.page -= 1;
            return true;
        }
        let spine = self.spine;
        for s in (0..spine).rev() {
            self.load(s, faces);
            if !self.lines.is_empty() {
                self.page = self.pages.len() - 1;
                return true;
            }
        }
        if self.spine != spine {
            self.load(spine, faces);
        }
        false
    }

    pub fn position(&self) -> Position {
        let block = self.pages.get(self.page).and_then(|p| self.lines.get(p.start)).map_or(0, |l| l.block);
        Position { spine: self.spine, block }
    }

    /// Give the reader the page count of every document (from the layout
    /// cache). Ignored if it doesn't fit this book.
    pub fn set_page_counts(&mut self, counts: Vec<u32>) {
        if counts.len() == self.book.spine_len() {
            self.counts = Some(counts);
        }
    }

    /// (page number from 1, pages in the book), once page counts are known.
    pub fn page_number(&self) -> Option<(usize, usize)> {
        let c = self.counts.as_ref()?;
        let before: usize = c[..self.spine].iter().map(|&n| n as usize).sum();
        let total: usize = c.iter().map(|&n| n as usize).sum();
        (total > 0).then(|| ((before + self.page + 1).min(total), total))
    }

    /// Percent of the book read through the current page: exact from page
    /// counts when known, else estimated from document sizes.
    pub fn percent(&self) -> u8 {
        if let Some((n, total)) = self.page_number() {
            return (n * 100 / total) as u8;
        }
        let total: u64 = self.sizes.iter().sum();
        if total == 0 {
            return 0;
        }
        let before: u64 = self.sizes[..self.spine.min(self.sizes.len())].iter().sum();
        let here = self.sizes.get(self.spine).copied().unwrap_or(0) * (self.page as u64 + 1) / self.pages.len().max(1) as u64;
        ((before + here) * 100 / total).min(100) as u8
    }

    /// (current chapter number, chapter count) from the table of contents.
    /// The number is 0 before the first chapter (front matter).
    pub fn chapter_number(&self) -> (usize, usize) {
        let pos = self.position();
        let current = self
            .chapters
            .iter()
            .filter(|(spine, frag)| match spine {
                Some(s) if *s < pos.spine => true,
                Some(s) if *s == pos.spine => frag.as_deref().is_none_or(|f| self.chapter.anchor(f).is_some_and(|b| b <= pos.block)),
                _ => false,
            })
            .count();
        (current, self.chapters.len())
    }

    /// Page number within the current document, and its page count.
    pub fn page_in_document(&self) -> (usize, usize) {
        (self.page, self.pages.len())
    }

    pub fn render(&self, fb: &mut Framebuffer, faces: &impl Faces) {
        self.render_with(fb, faces, true);
    }

    /// `fast`: glyphs a column at a time; otherwise through embedded-graphics
    /// a pixel at a time (the reference the fast path is tested against).
    fn render_with(&self, fb: &mut Framebuffer, faces: &impl Faces, fast: bool) {
        let Some(range) = self.pages.get(self.page) else { return };
        let mut y = self.pbox.top;
        for (i, l) in self.lines[range.clone()].iter().enumerate() {
            if i > 0 {
                y += l.gap_before;
            }
            let baseline = y + l.ascent;
            if let Some(fr) = l.frame {
                // Box edges: down the sides of every line (and the gap above
                // it), across the top and bottom where the box opens and closes.
                let gap = if i > 0 { l.gap_before } else { 0 };
                let (x0, x1) = (self.pbox.left + fr.x0 as i32, self.pbox.left + fr.x1 as i32 - 2);
                let top = if fr.top { y - fr.pad as i32 } else { y - gap };
                let bottom = y + l.height - if fr.bottom { 2 } else { 0 };
                let edge = |fb: &mut Framebuffer, x: i32, y0: i32, w: u32, h: u32| {
                    let _ = embedded_graphics::primitives::Rectangle::new(Point::new(x, y0), Size::new(w, h))
                        .into_styled(embedded_graphics::primitives::PrimitiveStyle::with_fill(DARK))
                        .draw(fb);
                };
                let h = (bottom - top).max(0) as u32;
                edge(fb, x0, top, 2, h);
                edge(fb, x1, top, 2, h);
                if fr.top {
                    edge(fb, x0, top, (x1 - x0 + 2) as u32, 2);
                }
                if fr.bottom {
                    edge(fb, x0, bottom, (x1 - x0 + 2) as u32, 2);
                }
            }
            // Rules: just above the text, and just under its descenders.
            let rule = |fb: &mut Framebuffer, (x0, x1): (i16, i16), y: i32| {
                let _ = embedded_graphics::primitives::Rectangle::new(Point::new(self.pbox.left + x0 as i32, y), Size::new((x1 - x0).max(0) as u32, 2))
                    .into_styled(embedded_graphics::primitives::PrimitiveStyle::with_fill(DARK))
                    .draw(fb);
            };
            if let Some(r) = l.rule_above {
                rule(fb, r, y - l.px as i32 / 8);
            }
            if let Some(r) = l.rule_below {
                rule(fb, r, baseline + l.px as i32 / 3);
            }
            for p in &l.pieces {
                let style = faces.face(p.style).style(span_px(l.px, p.style));
                let at = Point::new(self.pbox.left + p.x as i32, baseline);
                if fast {
                    style.draw_fast(fb, l.text(p, &self.chapter), at, Baseline::Alphabetic);
                } else {
                    let _ = Text::with_baseline(l.text(p, &self.chapter), at, style, Baseline::Alphabetic).draw(fb);
                }
            }
            y += l.height;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::{Font, tests::TEST_FONT};
    use inkfall_epub::content::Style;

    struct One(Font);
    impl Faces for One {
        fn face(&self, _: Style) -> &Font {
            &self.0
        }
    }

    /// The real book, if it's in sdcard/ (the test is skipped otherwise).
    fn moby() -> Option<Book<Vec<u8>>> {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdcard");
        let path = std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "epub"))?;
        Book::open(std::fs::read(path).ok()?).ok()
    }

    const PBOX: PageBox = PageBox { left: 28, top: 30, width: 424, height: 700, px: 24 };

    #[test]
    fn pages_through_documents_and_back() {
        let Some(book) = moby() else { return };
        let f = One(Font::from_bytes(TEST_FONT).unwrap());
        let mut r = EpubReader::open(book, Position::default(), &f, PBOX);
        let mut fb = Framebuffer::new();
        let start = r.position();
        // Walk forward across at least one document boundary, then back again.
        let mut turns = 0;
        while r.position().spine == start.spine {
            assert!(r.next(&f), "ran out of book");
            turns += 1;
        }
        r.render(&mut fb, &f);
        assert!(fb.as_bytes().iter().any(|b| *b != 0xFF), "the page has text");
        for _ in 0..turns {
            assert!(r.prev(&f));
        }
        assert_eq!(r.position(), start);
        assert!(!r.prev(&f), "can't go before the start");
    }

    #[test]
    fn page_counts_match_what_the_reader_shows() {
        let Some(book) = moby() else { return };
        let f = One(Font::from_bytes(TEST_FONT).unwrap());
        let mut counter = moby().unwrap();
        let counts: Vec<u32> = (0..counter.spine_len()).map(|i| count_pages(&mut counter, i, &f, PBOX)).collect();
        let mut r = EpubReader::open(book, Position::default(), &f, PBOX);
        assert_eq!(r.page_number(), None, "unknown until counts arrive");
        r.set_page_counts(counts.clone());
        let total = counts.iter().sum::<u32>() as usize;
        assert_eq!(r.page_number(), Some((1, total)));
        // Walk a few documents: numbering follows every turn, across boundaries.
        let mut n = 1;
        while r.position().spine < 4 {
            assert!(r.next(&f));
            n += 1;
            assert_eq!(r.page_number(), Some((n, total)));
            assert_eq!(r.page_in_document().1 as u32, counts[r.position().spine], "cached count = live layout");
        }
    }

    #[test]
    fn resumes_at_a_saved_position_and_counts_chapters() {
        let Some(book) = moby() else { return };
        let f = One(Font::from_bytes(TEST_FONT).unwrap());
        let mut r = EpubReader::open(book, Position::default(), &f, PBOX);
        for _ in 0..120 {
            r.next(&f);
        }
        let (pos, pct, ch) = (r.position(), r.percent(), r.chapter_number());
        assert!(ch.0 > 0 && ch.0 <= ch.1, "{ch:?}");
        assert!((1..100).contains(&pct), "{pct}% after 120 pages");
        let r2 = EpubReader::open(moby().unwrap(), pos, &f, PBOX);
        assert_eq!((r2.position(), r2.percent(), r2.chapter_number()), (pos, pct, ch));
    }
}




/// Drawing speed on real pages: `cargo test --release -p inkfall-core -- --ignored render_speed --nocapture`.
/// Needs the books and built fonts in sdcard/.
#[cfg(test)]
pub(crate) mod speed {
    use super::*;
    use crate::{app::Fonts, display::PAPER, font::Font};
    use std::time::Instant;

    pub fn sd_fonts() -> Option<Fonts> {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdcard/fonts");
        let rd = |n: &str| Font::from_bytes(&std::fs::read(format!("{dir}/{n}.ifnt")).ok()?).ok();
        Some(Fonts {
            ui: rd("ui-regular")?,
            ui_bold: rd("ui-bold")?,
            reader: rd("reader")?,
            reader_bold: rd("reader-bold"),
            reader_italic: rd("reader-italic"),
            reader_bold_italic: rd("reader-bold-italic"),
            mono: rd("mono"),
            mono_bold: rd("mono-bold"),
        })
    }

    pub fn sd_books() -> Vec<std::path::PathBuf> {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdcard");
        let mut v: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "epub")).collect();
        v.sort();
        v
    }

    /// The fast glyph path draws exactly what embedded-graphics does, on
    /// every page of real books (all faces, sizes, code, frames).
    #[test]
    fn fast_drawing_matches_reference_on_real_pages() {
        let Some(fonts) = sd_fonts() else { return };
        for path in sd_books() {
            let mut r = EpubReader::open(Book::open(std::fs::read(&path).unwrap()).unwrap(), Position::default(), &fonts, PBOX_SPEED);
            let (mut a, mut b) = (Framebuffer::new(), Framebuffer::new());
            for page in 0..400 {
                let _ = a.clear(PAPER);
                let _ = b.clear(PAPER);
                r.render_with(&mut a, &fonts, true);
                r.render_with(&mut b, &fonts, false);
                assert!(a.as_bytes() == b.as_bytes() && a.gray_plane() == b.gray_plane(), "{} page {page} differs", path.display());
                if !r.next(&fonts) {
                    break;
                }
            }
        }
    }

    #[test]
    #[ignore]
    fn render_speed() {
        let Some(fonts) = sd_fonts() else { return };
        for path in sd_books() {
            let mut r = EpubReader::open(Book::open(std::fs::read(&path).unwrap()).unwrap(), Position::default(), &fonts, PBOX_SPEED);
            let mut fb = Framebuffer::new();
            let (mut clear, mut draw, mut pages) = (std::time::Duration::ZERO, std::time::Duration::ZERO, 0);
            for _ in 0..300 {
                let t = Instant::now();
                let _ = fb.clear(PAPER);
                clear += t.elapsed();
                let t = Instant::now();
                r.render(&mut fb, &fonts);
                draw += t.elapsed();
                pages += 1;
                if !r.next(&fonts) {
                    break;
                }
            }
            std::eprintln!(
                "{}: {pages} pages, clear {:?}/page, text {:?}/page",
                path.file_name().unwrap().to_string_lossy(),
                clear / pages,
                draw / pages
            );
        }
    }

    const PBOX_SPEED: PageBox = PageBox { left: 28, top: 30, width: 424, height: 706, px: 24 };
}
