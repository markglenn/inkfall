//! Reading an EPUB: one chapter document laid out at a time, pages turned
//! across document boundaries, and where we are in the book.

use alloc::{collections::BTreeMap, string::String, vec::Vec};
use core::ops::Range;

use embedded_graphics::{
    prelude::*,
    text::{Baseline, Text},
};
use inkfall_epub::{Book, Chapter, Source, content::Kind};

use crate::{
    display::Framebuffer,
    display::DARK,
    image::{Bitmap, Gray},
    typeset::{Faces, Geometry, TLine, paginate, span_px, typeset_with_images},
};
#[cfg(test)]
use crate::typeset::typeset;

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

/// One spine document, laid out.
struct Doc {
    spine: usize,
    chapter: Chapter,
    lines: Vec<TLine>,
    pages: Vec<Range<usize>>,
    /// Images ready to draw, by block: only those on the pages showing now
    /// or next (decoding is slow and a chapter's images can be large).
    images: BTreeMap<usize, Bitmap>,
}

impl Doc {
    /// The block a page starts in.
    fn block_at(&self, page: usize) -> usize {
        self.pages.get(page).and_then(|p| self.lines.get(p.start)).map_or(0, |l| l.block)
    }
}

/// What the footer shows for a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Footer {
    /// (chapter number, chapters); 0 before the first chapter.
    pub chapter: (usize, usize),
    pub percent: u8,
    /// (page from 1, total), once page counts are known.
    pub page: Option<(usize, usize)>,
}

pub struct EpubReader<F> {
    book: Book<F>,
    doc: Doc,
    page: usize,
    /// The next document with something to show, laid out ahead of time
    /// (while the reader is near the end of this one).
    ahead: Option<Doc>,
    /// Looked ahead already (and found `ahead`, or the end of the book).
    looked_ahead: bool,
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
    let lines = lay_out(book, &ch, faces, pbox, hyphenates(book));
    if lines.is_empty() { 0 } else { paginate(&lines, pbox.height).len() as u32 }
}

/// Typeset a chapter, sizing its images to fit the page (never enlarged).
fn lay_out<F: Source>(book: &mut Book<F>, ch: &Chapter, faces: &impl Faces, pbox: PageBox, hyphenate: bool) -> Vec<TLine> {
    // Image sizes come from the files' headers (JPEG and PNG).
    let mut sizes: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    for b in &ch.blocks {
        if let Kind::Image(path) = &b.kind
            && !sizes.contains_key(path.as_str())
            && let Some(size) = book.read(path).ok().and_then(|bytes| Gray::size(&bytes))
        {
            sizes.insert(path, fit(size, pbox));
        }
    }
    typeset_with_images(ch, faces, &Geometry { width: pbox.width, px: pbox.px, hyphenate }, |p| sizes.get(p).copied())
}

/// The size an image of `(w, h)` pixels is shown at: shrunk to fit the page.
fn fit((w, h): (u32, u32), pbox: PageBox) -> (u32, u32) {
    let (mw, mh) = (pbox.width.max(1) as u64, pbox.height.max(1) as u64);
    let (w, h) = (w as u64, h as u64);
    if w <= mw && h <= mh {
        (w as u32, h as u32)
    } else if w * mh > h * mw {
        (mw as u32, (h * mw / w).max(1) as u32)
    } else {
        ((w * mh / h).max(1) as u32, mh as u32)
    }
}

/// Decode the images on page `page` of `doc` that aren't decoded yet.
fn decode_images<F: Source>(book: &mut Book<F>, doc: &mut Doc, page: usize) {
    let Some(range) = doc.pages.get(page).cloned() else { return };
    for l in &doc.lines[range] {
        let Some((_, w)) = l.image else { continue };
        if doc.images.contains_key(&l.block) {
            continue;
        }
        let Kind::Image(path) = &doc.chapter.blocks[l.block].kind else { continue };
        let bm = book.read(path).ok().and_then(|bytes| Gray::decode(&bytes)).map(|g| g.resize(w as u32, l.height.max(1) as u32).dither());
        // An image that won't decode is left blank (its space stays).
        doc.images.insert(l.block, bm.unwrap_or_else(|| Bitmap::new(0, 0)));
    }
}

impl<F: Source> EpubReader<F> {
    /// Start reading `book` at `at`.
    pub fn open(book: Book<F>, at: Position, faces: &impl Faces, pbox: PageBox) -> Self {
        let sizes = book.spine_sizes();
        let chapters = book.toc.iter().filter(|t| t.depth == 0).map(|t| (book.spine_index(&t.path), t.fragment.clone())).collect();
        let hyphenate = hyphenates(&book);
        let empty = Doc { spine: 0, chapter: Chapter::default(), lines: Vec::new(), pages: alloc::vec![0..0], images: BTreeMap::new() };
        let mut r = Self { book, doc: empty, page: 0, ahead: None, looked_ahead: false, sizes, chapters, pbox, hyphenate, counts: None };
        let spine = at.spine.min(r.book.spine_len().saturating_sub(1));
        r.load(spine, faces);
        // The last page starting at or before the saved block.
        r.page = r.doc.pages.iter().rposition(|p| r.doc.lines.get(p.start).is_none_or(|l| l.block <= at.block)).unwrap_or(0);
        r.prepare_images();
        r
    }

    pub fn title(&self) -> Option<&str> {
        self.book.package.title.as_deref()
    }

    /// Lay out document `spine`. Unreadable documents become empty pages.
    fn layout(&mut self, spine: usize, faces: &impl Faces) -> Doc {
        let chapter = self.book.chapter(spine).unwrap_or_default();
        let lines = lay_out(&mut self.book, &chapter, faces, self.pbox, self.hyphenate);
        let pages = paginate(&lines, self.pbox.height);
        Doc { spine, chapter, lines, pages, images: BTreeMap::new() }
    }

    /// Decode the images of the page showing and the one after it (so it
    /// can be drawn ahead), and drop the rest.
    fn prepare_images(&mut self) {
        let (page, pages) = (self.page, self.doc.pages.clone());
        let keep = |b: &usize, l: &[TLine]| [page, page + 1].iter().any(|&p| pages.get(p).is_some_and(|r| l[r.clone()].iter().any(|l| l.block == *b)));
        let lines = core::mem::take(&mut self.doc.lines);
        self.doc.images.retain(|b, _| keep(b, &lines));
        self.doc.lines = lines;
        decode_images(&mut self.book, &mut self.doc, page);
        decode_images(&mut self.book, &mut self.doc, page + 1);
        if page + 1 >= self.doc.pages.len()
            && let Some(d) = self.ahead.as_mut()
        {
            decode_images(&mut self.book, d, 0);
        }
    }

    /// Make `spine` the current document (using the one laid out ahead if it
    /// is that one), at its first page.
    fn load(&mut self, spine: usize, faces: &impl Faces) {
        self.doc = match self.ahead.take() {
            Some(d) if d.spine == spine => d,
            _ => self.layout(spine, faces),
        };
        self.looked_ahead = false;
        self.page = 0;
    }

    /// Is the reader close enough to the end of this document that the next
    /// should be laid out now (in idle time)?
    pub fn wants_look_ahead(&self) -> bool {
        !self.looked_ahead && self.page + 3 >= self.doc.pages.len()
    }

    /// Lay out the next document that has something to show. Background work:
    /// call when idle and [`wants_look_ahead`](Self::wants_look_ahead).
    pub fn look_ahead(&mut self, faces: &impl Faces) {
        self.looked_ahead = true;
        for s in self.doc.spine + 1..self.book.spine_len() {
            let d = self.layout(s, faces);
            if !d.lines.is_empty() {
                self.ahead = Some(d);
                self.prepare_images();
                return;
            }
        }
    }

    /// Next page, moving into the next document at the end of this one.
    /// Returns false at the end of the book.
    pub fn next(&mut self, faces: &impl Faces) -> bool {
        let moved = self.step_next(faces);
        self.prepare_images();
        moved
    }

    fn step_next(&mut self, faces: &impl Faces) -> bool {
        if self.page + 1 < self.doc.pages.len() {
            self.page += 1;
            return true;
        }
        // Laid out ahead: the documents in between had nothing to show.
        if let Some(s) = self.ahead.as_ref().map(|d| d.spine) {
            self.load(s, faces);
            return true;
        }
        if self.looked_ahead {
            return false; // looked: this is the end of the book
        }
        // Skip documents with nothing to show.
        let (spine, page) = (self.doc.spine, self.page);
        for s in spine + 1..self.book.spine_len() {
            self.load(s, faces);
            if !self.doc.lines.is_empty() {
                return true;
            }
        }
        // End of the book: stay where we were.
        if self.doc.spine != spine {
            self.load(spine, faces);
            self.page = page;
        }
        false
    }

    /// Previous page, moving to the end of the previous document.
    pub fn prev(&mut self, faces: &impl Faces) -> bool {
        let moved = self.step_prev(faces);
        self.prepare_images();
        moved
    }

    fn step_prev(&mut self, faces: &impl Faces) -> bool {
        if self.page > 0 {
            self.page -= 1;
            return true;
        }
        let spine = self.doc.spine;
        for s in (0..spine).rev() {
            self.load(s, faces);
            if !self.doc.lines.is_empty() {
                self.page = self.doc.pages.len() - 1;
                return true;
            }
        }
        if self.doc.spine != spine {
            self.load(spine, faces);
        }
        false
    }

    pub fn position(&self) -> Position {
        Position { spine: self.doc.spine, block: self.doc.block_at(self.page) }
    }

    /// The page showing now, as (document, page): identifies a screen.
    pub fn key(&self) -> (usize, usize) {
        (self.doc.spine, self.page)
    }

    /// The page [`next`](Self::next) would show, if it's already laid out.
    fn next_view(&self) -> Option<(&Doc, usize)> {
        if self.page + 1 < self.doc.pages.len() {
            Some((&self.doc, self.page + 1))
        } else {
            self.ahead.as_ref().map(|d| (d, 0))
        }
    }

    pub fn next_key(&self) -> Option<(usize, usize)> {
        self.next_view().map(|(d, p)| (d.spine, p))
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
        self.footer_at(&self.doc, self.page).page
    }

    /// Percent of the book read through the current page: exact from page
    /// counts when known, else estimated from document sizes.
    pub fn percent(&self) -> u8 {
        self.footer_at(&self.doc, self.page).percent
    }

    /// (current chapter number, chapter count) from the table of contents.
    /// The number is 0 before the first chapter (front matter).
    pub fn chapter_number(&self) -> (usize, usize) {
        self.footer_at(&self.doc, self.page).chapter
    }

    pub fn footer(&self) -> Footer {
        self.footer_at(&self.doc, self.page)
    }

    /// The footer of the page [`next`](Self::next) would show.
    pub fn next_footer(&self) -> Option<Footer> {
        self.next_view().map(|(d, p)| self.footer_at(d, p))
    }

    fn footer_at(&self, doc: &Doc, page: usize) -> Footer {
        let spine = doc.spine;
        let page_number = self.counts.as_ref().and_then(|c| {
            let before: usize = c[..spine].iter().map(|&n| n as usize).sum();
            let total: usize = c.iter().map(|&n| n as usize).sum();
            (total > 0).then(|| ((before + page + 1).min(total), total))
        });
        let percent = match page_number {
            Some((n, total)) => (n * 100 / total) as u8,
            None => {
                let total: u64 = self.sizes.iter().sum();
                let before: u64 = self.sizes[..spine.min(self.sizes.len())].iter().sum();
                let here = self.sizes.get(spine).copied().unwrap_or(0) * (page as u64 + 1) / doc.pages.len().max(1) as u64;
                ((before + here) * 100).checked_div(total).map_or(0, |p| p.min(100) as u8)
            }
        };
        let block = doc.block_at(page);
        let current = self
            .chapters
            .iter()
            .filter(|(s, frag)| match s {
                Some(s) if *s < spine => true,
                Some(s) if *s == spine => frag.as_deref().is_none_or(|f| doc.chapter.anchor(f).is_some_and(|b| b <= block)),
                _ => false,
            })
            .count();
        Footer { chapter: (current, self.chapters.len()), percent, page: page_number }
    }

    /// Page number within the current document, and its page count.
    pub fn page_in_document(&self) -> (usize, usize) {
        (self.page, self.doc.pages.len())
    }

    pub fn render(&self, fb: &mut Framebuffer, faces: &impl Faces) {
        render_page(fb, faces, &self.doc, self.page, self.pbox, true);
    }

    /// Draw the page [`next`](Self::next) would show. False if it isn't laid out yet.
    pub fn render_next(&self, fb: &mut Framebuffer, faces: &impl Faces) -> bool {
        match self.next_view() {
            Some((d, p)) => {
                render_page(fb, faces, d, p, self.pbox, true);
                true
            }
            None => false,
        }
    }

    #[cfg(test)]
    fn render_with(&self, fb: &mut Framebuffer, faces: &impl Faces, fast: bool) {
        render_page(fb, faces, &self.doc, self.page, self.pbox, fast);
    }
}

/// Draw page `page` of `doc`. `fast`: glyphs a column at a time; otherwise
/// through embedded-graphics a pixel at a time (the tested reference).
fn render_page(fb: &mut Framebuffer, faces: &impl Faces, doc: &Doc, page: usize, pbox: PageBox, fast: bool) {
    let Some(range) = doc.pages.get(page) else { return };
    let mut y = pbox.top;
    for (i, l) in doc.lines[range.clone()].iter().enumerate() {
        if i > 0 {
            y += l.gap_before;
        }
        let baseline = y + l.ascent;
        if let (Some((x, _)), Some(bm)) = (l.image, doc.images.get(&l.block)) {
            bm.draw(fb, Point::new(pbox.left + x as i32, y));
        }
        let fill = |fb: &mut Framebuffer, x: i32, y0: i32, w: u32, h: u32| {
            let _ = embedded_graphics::primitives::Rectangle::new(Point::new(x, y0), Size::new(w, h))
                .into_styled(embedded_graphics::primitives::PrimitiveStyle::with_fill(DARK))
                .draw(fb);
        };
        if let Some(fr) = l.frame {
            // Box edges: down the sides of every line (and the gap above
            // it), across the top and bottom where the box opens and closes.
            let gap = if i > 0 { l.gap_before } else { 0 };
            let (x0, x1) = (pbox.left + fr.x0 as i32, pbox.left + fr.x1 as i32 - 2);
            let top = if fr.top { y - fr.pad as i32 } else { y - gap };
            let bottom = y + l.height - if fr.bottom { 2 } else { 0 };
            let h = (bottom - top).max(0) as u32;
            fill(fb, x0, top, 2, h);
            fill(fb, x1, top, 2, h);
            if fr.top {
                fill(fb, x0, top, (x1 - x0 + 2) as u32, 2);
            }
            if fr.bottom {
                fill(fb, x0, bottom, (x1 - x0 + 2) as u32, 2);
            }
        }
        // Rules: just above the text, and just under its descenders.
        if let Some((x0, x1)) = l.rule_above {
            fill(fb, pbox.left + x0 as i32, y - l.px as i32 / 8, (x1 - x0).max(0) as u32, 2);
        }
        if let Some((x0, x1)) = l.rule_below {
            fill(fb, pbox.left + x0 as i32, baseline + l.px as i32 / 3, (x1 - x0).max(0) as u32, 2);
        }
        for p in &l.pieces {
            let style = faces.face(p.style).style(span_px(l.px, p.style));
            let at = Point::new(pbox.left + p.x as i32, baseline);
            if fast {
                style.draw_fast(fb, l.text(p, &doc.chapter), at, Baseline::Alphabetic);
            } else {
                let _ = Text::with_baseline(l.text(p, &doc.chapter), at, style, Baseline::Alphabetic).draw(fb);
            }
        }
        y += l.height;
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

    /// Images (JPEG and PNG) are shown, decoded at their laid-out size, with no
    /// placeholders: the Rails book opens on its cover and has figures.
    #[test]
    fn shows_images() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdcard");
        let Ok(bytes) = std::fs::read(format!("{dir}/agile-web-development-with-rails_p1_0.epub")) else { return };
        let f = One(Font::from_bytes(TEST_FONT).unwrap());
        let mut r = EpubReader::open(Book::open(bytes).unwrap(), Position::default(), &f, PBOX);
        let (mut shown, mut turns, mut pngs) = (0, 0, 0);
        loop {
            let (doc, range) = (&r.doc, r.doc.pages[r.page].clone());
            for l in &doc.lines[range] {
                // JPEG and PNG are decoded; other formats (GIF) keep the placeholder.
                let ours = matches!(&doc.chapter.blocks[l.block].kind, Kind::Image(p) if p.ends_with(".jpg") || p.ends_with(".png"));
                assert!(!ours || l.image.is_some(), "placeholder for {:?} at {:?}", doc.chapter.blocks[l.block].kind, r.key());
                if l.image.is_some() && matches!(&doc.chapter.blocks[l.block].kind, Kind::Image(p) if p.ends_with(".png")) {
                    pngs += 1;
                }
                if let Some((x, w)) = l.image {
                    let bm = &doc.images[&l.block];
                    assert_eq!((bm.width, bm.height), (w as u32, l.height as u32));
                    assert!(x >= 0 && x as i32 + w as i32 <= PBOX.width && l.height <= PBOX.height);
                    if shown == 0 {
                        assert_eq!(turns, 0, "the cover comes first");
                        let mut fb = Framebuffer::new();
                        r.render(&mut fb, &f);
                        assert!(fb.as_bytes().iter().filter(|b| **b != 0xFF).count() > 1000, "the cover is drawn");
                    }
                    shown += 1;
                }
            }
            if !r.next(&f) || turns > 400 {
                break;
            }
            turns += 1;
        }
        assert!(shown > 5, "{shown} images in the first 400 pages");
        assert!(pngs > 0, "the PNG was shown");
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

    /// Counts allocations (test builds only), to measure layout.
    pub struct Counting;
    pub static ALLOCS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    pub static BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    unsafe impl std::alloc::GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
            ALLOCS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            BYTES.fetch_add(l.size(), std::sync::atomic::Ordering::Relaxed);
            unsafe { std::alloc::System.alloc(l) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
            unsafe { std::alloc::System.dealloc(p, l) }
        }
        unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, n: usize) -> *mut u8 {
            ALLOCS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            BYTES.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
            unsafe { std::alloc::System.realloc(p, l, n) }
        }
    }
    #[global_allocator]
    static GLOBAL: Counting = Counting;

    /// Where layout time and allocations go, per phase, over whole books.
    /// `cargo test --release -p inkfall-core -- --ignored layout_speed --nocapture`
    #[test]
    #[ignore]
    fn layout_speed() {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(fonts) = sd_fonts() else { return };
        for path in sd_books() {
            let mut book = Book::open(std::fs::read(&path).unwrap()).unwrap();
            let hyphenate = hyphenates(&book);
            let mut t = [std::time::Duration::ZERO; 3];
            let mut n = [0usize; 3];
            let mut b = [0usize; 3];
            let (mut lines_total, mut pages_total) = (0, 0);
            for spine in 0..book.spine_len() {
                let mut phase = |i: usize, start: Instant, a0: usize, b0: usize| {
                    t[i] += start.elapsed();
                    n[i] += ALLOCS.load(Relaxed) - a0;
                    b[i] += BYTES.load(Relaxed) - b0;
                };
                let (s, a0, b0) = (Instant::now(), ALLOCS.load(Relaxed), BYTES.load(Relaxed));
                let ch = book.chapter(spine).unwrap_or_default();
                phase(0, s, a0, b0);
                let (s, a0, b0) = (Instant::now(), ALLOCS.load(Relaxed), BYTES.load(Relaxed));
                let lines = typeset(&ch, &fonts, &Geometry { width: PBOX_SPEED.width, px: PBOX_SPEED.px, hyphenate });
                phase(1, s, a0, b0);
                let (s, a0, b0) = (Instant::now(), ALLOCS.load(Relaxed), BYTES.load(Relaxed));
                let pages = paginate(&lines, PBOX_SPEED.height);
                phase(2, s, a0, b0);
                lines_total += lines.len();
                pages_total += pages.len();
            }
            std::eprintln!("{}: {} lines, {} pages", path.file_name().unwrap().to_string_lossy(), lines_total, pages_total);
            for (i, name) in ["parse", "typeset", "paginate"].iter().enumerate() {
                std::eprintln!("  {name:9} {:>9.2?}  {:>8} allocs  {:>6} KB  ({:.1} allocs/line)", t[i], n[i], b[i] / 1024, n[i] as f64 / lines_total as f64);
            }
        }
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
