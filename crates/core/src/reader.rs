//! Reading an EPUB: one chapter document laid out at a time, pages turned
//! across document boundaries, and where we are in the book.

use alloc::{collections::BTreeMap, string::String, vec::Vec};
use core::ops::Range;

use embedded_graphics::{
    prelude::*,
    text::{Baseline, Text},
};
use inkfall_epub::{Book, Chapter, ChapterParse, Source, content::Kind};

use crate::{
    display::Framebuffer,
    display::DARK,
    image::{Bitmap, Depth, Gray},
    typeset::{Faces, Geometry, Layout, Piece, TLine, Typesetter, paginate, span_px, typeset_blocks, typeset_with_images},
};
#[cfg(test)]
use crate::typeset::typeset;

/// A place in the book that survives re-layout: document, block, and the
/// byte in the block's text where the page starts. The byte keeps a page
/// that starts inside a long block (a long paragraph, a poem set as one)
/// apart from the others starting in it, whatever the text size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    pub spine: usize,
    pub block: usize,
    pub offset: usize,
}

impl Position {
    /// The start of a block.
    pub fn block(spine: usize, block: usize) -> Self {
        Position { spine, block, offset: 0 }
    }
}

/// Where a page lies in its document: enough to lay that page out alone, so
/// a book reopens without laying out the whole chapter first (see
/// [`EpubReader::open`]). Only good for the book file and layout settings it
/// was taken with: store it under both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageHint {
    pub spine: usize,
    /// The page within its document (from 0), and the document's pages.
    pub page: usize,
    pub pages: usize,
    /// Its first line, as (block, line within the block).
    pub start: (usize, usize),
    /// The next page's first line, or `None` at the document's end.
    pub end: Option<(usize, usize)>,
}

/// Page geometry for book text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageBox {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub px: u16,
    /// Line spacing, in percent of `px` (see [`crate::typeset::Geometry::leading`]).
    pub leading: u16,
    /// How images are drawn. Not part of the layout: pages break the same.
    pub images: Depth,
    /// Text darkness (see [`crate::font::darken`]). Not part of the layout either.
    pub darkness: u8,
}

/// One spine document, laid out.
struct Doc {
    spine: usize,
    chapter: Chapter,
    lines: Vec<TLine>,
    /// Every line's pieces (see [`Layout`]).
    pieces: Vec<Piece>,
    pages: Vec<Range<usize>>,
    /// Images ready to draw, by block and byte offset ([`BLOCK_IMAGE`] for a
    /// block image), with how far an inline one drops below the baseline:
    /// only those on the pages showing now or next (decoding is slow and a
    /// chapter's images can be large).
    images: BTreeMap<(usize, usize), (Bitmap, i32)>,
    /// Only some pages are laid out (from page hints): `lines` are theirs,
    /// and every other page is empty.
    partial: bool,
    /// The pages laid out (all of them unless partial).
    known: Range<usize>,
    /// Partial: where each known page starts, as (block, line within the
    /// block), and the next page after them (if there is one).
    places: Vec<(usize, usize)>,
    /// Partial: lines of the first block cut off before the first line.
    skipped: usize,
    /// Partial: where the page after the known ones starts (see [`Doc::page_start`]).
    next_start: Option<(usize, usize)>,
}

/// What two laid-out documents may hold before background layout (page
/// counting) waits for the reader to move on: a third at once could run a
/// big book's heap short.
pub const HEAVY_AHEAD: usize = 3 << 19;

impl Doc {
    /// About what it holds on the heap, in bytes.
    fn heap(&self) -> usize {
        let blocks: usize = self.chapter.blocks.iter().map(|b| b.text.len() + b.spans.len() * size_of::<inkfall_epub::content::Span>()).sum();
        blocks
            + self.chapter.blocks.len() * size_of::<inkfall_epub::content::Block>()
            + self.lines.len() * size_of::<TLine>()
            + self.pieces.len() * size_of::<Piece>()
    }

    /// Nothing laid out: one blank page.
    fn empty() -> Self {
        Doc { spine: 0, chapter: Chapter::default(), lines: Vec::new(), pieces: Vec::new(), pages: alloc::vec![0..0], images: BTreeMap::new(), partial: false, known: 0..1, places: Vec::new(), skipped: 0, next_start: None }
    }

    fn pieces(&self, l: &TLine) -> &[Piece] {
        &self.pieces[l.pieces.start as usize..l.pieces.end as usize]
    }

    /// Is line `i` its block's first?
    fn first_of_block(&self, i: usize) -> bool {
        match i {
            0 => self.skipped == 0,
            _ => self.lines[i - 1].block != self.lines[i].block,
        }
    }

    /// Where a page starts, as (block, byte in the block's text).
    fn page_start(&self, page: usize) -> Option<(usize, usize)> {
        if !self.known.contains(&page) {
            return None;
        }
        let i = self.pages.get(page)?.start;
        text_start(&self.lines, &self.pieces, &self.chapter, i, self.first_of_block(i))
    }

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
    /// (page from 1, pages) within the chapter (the front matter, before
    /// the first); `None` until the page counts it needs are known.
    pub chapter_page: Option<(usize, usize)>,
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
    /// Every table-of-contents entry, nested ones too, in order.
    entries: Vec<Entry>,
    /// The top-level ones (the book's chapters), as indexes into `entries`.
    top: Vec<usize>,
    pbox: PageBox,
    /// The book is in English (or doesn't say): our patterns apply.
    hyphenate: bool,
    /// Page counts for the whole book, once the layout cache has them.
    counts: Option<PageCounts>,
    /// Background layout under way (see [`work`](EpubReader::work)).
    job: Option<(Purpose, DocJob)>,
}

/// What background layout is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// The rest of the partial document showing.
    Complete,
    /// The next document with something to show after `from`, ahead.
    Ahead { from: usize },
}

/// A table-of-contents entry: its document, fragment and nesting depth.
#[derive(Clone, Debug)]
struct Entry {
    spine: Option<usize>,
    frag: Option<String>,
    depth: u8,
}

/// Every table-of-contents entry, nested ones too.
fn toc_entries<F: Source>(book: &Book<F>) -> Vec<Entry> {
    book.toc.iter().map(|t| Entry { spine: book.spine_index(&t.path), frag: t.fragment.clone(), depth: t.depth }).collect()
}

/// One entry in the contents, as [`EpubReader::contents`] lists them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContentsEntry {
    pub title: String,
    /// 0 for a chapter, 1 for a section in it, and so on.
    pub depth: u8,
    /// The page from 1 where it starts, once page counts are known.
    pub page: Option<usize>,
}

/// A chapter's text: its paragraphs one to a line, images left out.
fn chapter_text(ch: &Chapter) -> String {
    let mut out = String::new();
    for b in &ch.blocks {
        if !out.is_empty() {
            out.push('\n');
        }
        out.extend(b.text.chars().filter(|&c| c != inkfall_epub::content::OBJECT && c != '\u{ad}'));
    }
    out
}

/// Where a chapter starting at `block` begins: the first page that starts
/// at or after it (the page the footer first counts it on).
fn start_page(lines: &[TLine], pages: &[Range<usize>], block: usize) -> usize {
    pages.iter().position(|r| lines.get(r.start).is_some_and(|l| l.block >= block)).unwrap_or(pages.len())
}

/// The block a chapter entry points to in its document (its start when the
/// fragment is missing or unknown).
fn chapter_block(ch: &Chapter, frag: Option<&str>) -> usize {
    frag.and_then(|f| ch.anchor(f)).unwrap_or(0)
}

/// Page counts for a whole book, built one document at a time (in the
/// background) and cached: pages per document, and the page within its
/// document where each table-of-contents entry starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageCounts {
    pub docs: Vec<u32>,
    /// One per table-of-contents entry, nested ones too.
    pub entries: Vec<u32>,
    /// Where every page starts in its document, as (block, line within the
    /// block), in book order: enough to lay any page out alone (see
    /// [`PageHint`]). Large (8 bytes a page), so only the open book keeps
    /// them (cached apart from the counts); may be empty.
    pub starts: Vec<(u32, u32)>,
}

impl PageCounts {
    /// Has every document been counted?
    pub fn done<F: Source>(&self, book: &Book<F>) -> bool {
        self.docs.len() >= book.spine_len()
    }

    /// Count the next document.
    pub fn add_document<F: Source>(&mut self, book: &mut Book<F>, faces: &impl Faces, pbox: PageBox) {
        self.count_document(&mut None, book, faces, pbox, &mut || false);
    }

    /// Count the next document a piece at a time, until done or
    /// `out_of_time`: `job` keeps how far it got (start with `None`). True
    /// when it's counted.
    pub fn count_document<F: Source>(&mut self, job: &mut Option<DocJob>, book: &mut Book<F>, faces: &impl Faces, pbox: PageBox, out_of_time: &mut dyn FnMut() -> bool) -> bool {
        let spine = self.docs.len();
        let hyphenate = hyphenates(book);
        // Only the lines count: no pieces (most of a layout) are made.
        let j = match job {
            Some(j) if j.spine() == spine => j,
            _ => job.insert(DocJob::new(book, spine, true)),
        };
        if !j.step(book, faces, pbox, hyphenate, out_of_time) {
            return false;
        }
        let (ch, Layout { lines, .. }) = job.take().expect("just stepped").finish();
        self.add_counted(book, spine, &ch, &lines, pbox);
        true
    }

    /// Record document `spine`, laid out as `lines`.
    fn add_counted<F: Source>(&mut self, book: &Book<F>, spine: usize, ch: &Chapter, lines: &[TLine], pbox: PageBox) {
        let entries = toc_entries(book);
        self.entries.resize(entries.len(), 0);
        if lines.is_empty() {
            self.docs.push(0);
            return;
        }
        let pages = paginate(lines, pbox.height);
        self.docs.push(pages.len() as u32);
        let (mut block, mut first) = (usize::MAX, 0);
        let mut p = pages.iter().peekable();
        for (i, l) in lines.iter().enumerate() {
            if l.block != block {
                (block, first) = (l.block, i);
            }
            if p.next_if(|r| r.start == i).is_some() {
                self.starts.push((block as u32, (i - first) as u32));
            }
        }
        for (i, e) in entries.iter().enumerate() {
            if e.spine == Some(spine) {
                self.entries[i] = start_page(lines, &pages, chapter_block(ch, e.frag.as_deref())) as u32;
            }
        }
    }

    /// Count a whole book at once.
    pub fn build<F: Source>(book: &mut Book<F>, faces: &impl Faces, pbox: PageBox) -> Self {
        let mut c = Self::default();
        while !c.done(book) {
            c.add_document(book, faces, pbox);
        }
        c
    }

    pub fn total(&self) -> usize {
        self.docs.iter().map(|&n| n as usize).sum()
    }

    /// Where entry `i` starts, counted from the book's first page (from 0).
    fn entry_start(&self, i: usize, spine: usize) -> usize {
        self.before(spine) + self.entries.get(i).copied().unwrap_or(0) as usize
    }

    /// Do the page starts cover every counted page?
    fn has_starts(&self) -> bool {
        !self.starts.is_empty() && self.starts.len() == self.total()
    }

    /// Pages in the documents before `spine`.
    fn before(&self, spine: usize) -> usize {
        self.docs[..spine.min(self.docs.len())].iter().map(|&n| n as usize).sum()
    }
}

/// Should hyphenation patterns (English only, for now) apply to this book?
pub fn hyphenates<F>(book: &Book<F>) -> bool {
    book.package.language.as_deref().is_none_or(|l| l.to_ascii_lowercase().starts_with("en"))
}


/// One document being laid out a piece at a time, as background work: the
/// XHTML parsed a few dozen elements at a time, then typeset a few blocks
/// at a time, so no piece holds up a slow machine for long. Gives exactly
/// what laying it out at once does (the same parser and typesetter,
/// stopped and resumed).
pub struct DocJob {
    spine: usize,
    lines_only: bool,
    stage: Stage,
}

enum Stage {
    Parse(alloc::boxed::Box<ChapterParse>),
    /// Typesetting, with the size each image is shown at, by path (`None`
    /// until found, a piece of work of its own).
    Set(alloc::boxed::Box<Typesetter>, Option<BTreeMap<String, (u32, u32)>>),
    /// Between stages (never seen outside `step`).
    Moving,
}

impl DocJob {
    /// Lay out document `spine` of `book`: its lines alone (for counting
    /// pages) if `lines_only`. Reads and decompresses the document here.
    pub fn new<F: Source>(book: &mut Book<F>, spine: usize, lines_only: bool) -> Self {
        let stage = match book.start_chapter(spine) {
            Ok(p) => Stage::Parse(alloc::boxed::Box::new(p)),
            Err(_) => Stage::Set(alloc::boxed::Box::new(Typesetter::new(Chapter::default(), lines_only)), None),
        };
        Self { spine, lines_only, stage }
    }

    /// Lay out document `spine`, already parsed.
    fn of_chapter(spine: usize, chapter: Chapter, lines_only: bool) -> Self {
        Self { spine, lines_only, stage: Stage::Set(alloc::boxed::Box::new(Typesetter::new(chapter, lines_only)), None) }
    }

    pub fn spine(&self) -> usize {
        self.spine
    }

    /// Work on it until done or `out_of_time` (asked between pieces). True
    /// when done: then [`finish`](Self::finish) it.
    pub fn step<F: Source>(&mut self, book: &mut Book<F>, faces: &impl Faces, pbox: PageBox, hyphenate: bool, out_of_time: &mut dyn FnMut() -> bool) -> bool {
        loop {
            match &mut self.stage {
                Stage::Parse(p) => {
                    if !p.step(out_of_time) {
                        return false;
                    }
                    let Stage::Parse(p) = core::mem::replace(&mut self.stage, Stage::Moving) else { unreachable!() };
                    self.stage = Stage::Set(alloc::boxed::Box::new(Typesetter::new(p.finish(), self.lines_only)), None);
                }
                Stage::Set(t, sizes @ None) => *sizes = Some(owned_sizes(book, t.chapter(), pbox)),
                Stage::Set(t, Some(sizes)) => {
                    let g = Geometry { width: pbox.width, px: pbox.px, hyphenate, leading: pbox.leading };
                    return t.step(faces, &g, |p| sizes.get(p).copied(), out_of_time);
                }
                Stage::Moving => unreachable!(),
            }
            if out_of_time() {
                return false;
            }
        }
    }

    /// The document and its layout (after [`step`](Self::step) said done).
    pub fn finish(self) -> (Chapter, Layout) {
        match self.stage {
            Stage::Set(t, _) => (*t).finish(),
            _ => (Chapter::default(), Layout::default()),
        }
    }
}

/// [`image_sizes`], keyed by owned paths (kept while the chapter is set).
fn owned_sizes<F: Source>(book: &mut Book<F>, ch: &Chapter, pbox: PageBox) -> BTreeMap<String, (u32, u32)> {
    image_sizes(book, ch, pbox).into_iter().map(|(p, s)| (String::from(p), s)).collect()
}

/// The offset under which a block image is kept in [`Doc::images`]
/// (inline ones go by their place in the text).
const BLOCK_IMAGE: usize = usize::MAX;

/// Typeset a chapter, sizing its images to fit the page (never enlarged).
fn lay_out<F: Source>(book: &mut Book<F>, ch: &Chapter, faces: &impl Faces, pbox: PageBox, hyphenate: bool) -> Layout {
    let sizes = image_sizes(book, ch, pbox);
    typeset_with_images(ch, faces, &Geometry { width: pbox.width, px: pbox.px, hyphenate, leading: pbox.leading }, |p| sizes.get(p).copied())
}

/// The `(block, line within the block)` of line `i`, or `None` past the end.
fn line_place(lines: &[TLine], i: usize) -> Option<(usize, usize)> {
    let block = lines.get(i)?.block;
    let first = lines[..i].iter().rposition(|l| l.block != block).map_or(0, |j| j + 1);
    Some((block, i - first))
}

/// The index of the line at `(block, line within the block)`, if it's there.
fn line_index(lines: &[TLine], (block, n): (usize, usize)) -> Option<usize> {
    let i = lines.iter().position(|l| l.block == block)? + n;
    (lines.get(i)?.block == block).then_some(i)
}

/// Where line `i` starts, as (block, byte in the block's text): a block's
/// first line (`first`) at 0, others at their first text (or the next
/// line's, for one without any; the block's end if none has).
fn text_start(lines: &[TLine], pieces: &[Piece], ch: &Chapter, i: usize, first: bool) -> Option<(usize, usize)> {
    let block = lines.get(i)?.block;
    if first {
        return Some((block, 0));
    }
    let text = |l: &TLine| pieces[l.pieces.start as usize..l.pieces.end as usize].iter().find_map(|p| p.range().map(|r| r.start));
    let offset = lines[i..].iter().take_while(|l| l.block == block).find_map(text);
    Some((block, offset.unwrap_or_else(|| ch.blocks.get(block).map_or(0, |b| b.text.len()))))
}

/// The page reopening at `at` shows: the last starting at or before it.
fn page_holding(doc: &Doc, at: Position) -> usize {
    let known = doc.known.start..doc.known.end.min(doc.pages.len());
    known.clone().rev().find(|&p| doc.page_start(p).is_none_or(|s| s <= (at.block, at.offset))).unwrap_or(known.start)
}

/// The size each of a chapter's images is shown at, by path.
fn image_sizes<'c, F: Source>(book: &mut Book<F>, ch: &'c Chapter, pbox: PageBox) -> BTreeMap<&'c str, (u32, u32)> {
    image_sizes_in(book, ch, 0..ch.blocks.len(), pbox)
}

/// [`image_sizes`] for some of a chapter's blocks.
fn image_sizes_in<'c, F: Source>(book: &mut Book<F>, ch: &'c Chapter, blocks: Range<usize>, pbox: PageBox) -> BTreeMap<&'c str, (u32, u32)> {
    // Image sizes come from the files' headers (JPEG and PNG) or root element (SVG).
    let mut sizes: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    // Inline images CSS sizes on both sides don't need theirs (MathJax's).
    for img in ch.inline_images.iter().filter(|i| blocks.contains(&i.block) && (i.width.is_none() || i.height.is_none())) {
        if !sizes.contains_key(img.path.as_str())
            && let Some(size) = book.read(&img.path).ok().and_then(|bytes| Gray::size(&bytes))
        {
            sizes.insert(&img.path, fit(size, pbox));
        }
    }
    for b in &ch.blocks[blocks] {
        if let Kind::Image(path) = &b.kind
            && !sizes.contains_key(path.as_str())
            && let Some(size) = book.read(path).ok().and_then(|bytes| Gray::size(&bytes))
        {
            sizes.insert(path, fit(size, pbox));
        }
    }
    sizes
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

/// Where a link is on a line: (index into the chapter's links, x of its
/// left edge relative to the text column, width). A link over several
/// pieces (words) has a span for each.
fn line_links(doc: &Doc, l: &TLine, faces: &impl Faces) -> Vec<(usize, i32, i32)> {
    let links = &doc.chapter.links;
    let first = links.partition_point(|k| k.block < l.block);
    let here = links[first..].iter().take_while(|k| k.block == l.block);
    let mut out = Vec::new();
    if here.clone().next().is_none() {
        return out;
    }
    let text = &doc.chapter.blocks[l.block].text;
    for p in doc.pieces(l) {
        let Some(Range { start, end }) = p.range() else { continue };
        for (i, k) in here.clone().enumerate() {
            let (a, b) = (start.max(k.start), end.min(k.end));
            if a >= b {
                continue;
            }
            let (Some(before), Some(part)) = (text.get(start..a), text.get(a..b)) else { continue };
            let style = faces.face(p.style).style(span_px(l.px, p.style));
            let (x, w) = (p.x as i32 + style.measure(before), style.measure(part));
            // The same link's words on one line make one span (gaps too).
            match out.last_mut() {
                Some((j, x0, w0)) if *j == first + i => *w0 = x + w - *x0,
                _ => out.push((first + i, x, w)),
            }
        }
    }
    out
}

/// The word holding byte `at` of `text` (letters and digits, with soft
/// hyphens and apostrophes inside it), as a byte range; `None` if the
/// character there isn't part of a word.
fn word_bounds(text: &str, at: usize) -> Option<(usize, usize)> {
    let letter = |c: char| c.is_alphanumeric() || c == '\u{ad}';
    let joiner = |c: char| matches!(c, '\'' | '’');
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let c = text[at..].chars().next()?;
    if !letter(c) {
        return None;
    }
    let mut start = at;
    let mut prev = text[..start].chars().rev().peekable();
    while let Some(c) = prev.next() {
        if letter(c) || (joiner(c) && prev.peek().is_some_and(|&p| letter(p))) {
            start -= c.len_utf8();
        } else {
            break;
        }
    }
    let mut end = at;
    let mut next = text[end..].chars().peekable();
    while let Some(c) = next.next() {
        if letter(c) || (joiner(c) && next.peek().is_some_and(|&n| letter(n))) {
            end += c.len_utf8();
        } else {
            break;
        }
    }
    Some((start, end))
}

/// Text that names a note rather than says something: "1", "[48]", "*",
/// "†", "iv".
fn looks_like_marker(text: &str) -> bool {
    let t = text.trim().trim_matches(|c: char| matches!(c, '[' | ']' | '(' | ')' | '{' | '}'));
    !t.is_empty() && t.chars().count() <= 4 && t.chars().all(|c| c.is_alphanumeric() || matches!(c, '*' | '†' | '‡' | '§' | '¶' | '#'))
        && (t.chars().any(|c| c.is_ascii_digit()) || t.chars().count() <= 2 || t.chars().all(|c| matches!(c, 'i' | 'v' | 'x')))
}

/// Where a link leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// A note, shown over the page: its text, and where it is in the book.
    Note { text: String, at: Position },
    /// Anywhere else in the book.
    Jump(Position),
}

/// The longest note shown over the page; past this it ends with "…" (the
/// whole note is a jump away).
const NOTE_CHARS: usize = 1200;

/// A note's text: the blocks of its element (with the next few too when
/// that's only its marker, as when the number is in a table cell of its
/// own), paragraphs separated by blank lines.
fn note_text(ch: &Chapter, blocks: Range<usize>) -> String {
    let mut out = String::new();
    let mut i = blocks.start;
    while i < ch.blocks.len() && (i < blocks.end || (out.trim().chars().count() <= 12 && i < blocks.end + 4)) {
        let b = &ch.blocks[i];
        if matches!(b.kind, Kind::Heading(_)) && i > blocks.start {
            break;
        }
        let t = b.text.trim();
        if !t.is_empty() {
            if !out.is_empty() {
                out.push_str(if out.trim().chars().count() <= 12 { " " } else { "\n\n" });
            }
            // Inline images aren't drawn here: their stand-ins go.
            out.extend(t.chars().filter(|&c| c != inkfall_epub::content::OBJECT));
        }
        if out.chars().count() > NOTE_CHARS {
            let cut = out.char_indices().nth(NOTE_CHARS).map_or(out.len(), |(i, _)| i);
            let cut = out[..cut].rfind(' ').unwrap_or(cut);
            out.truncate(cut);
            out.push('…');
            break;
        }
        i += 1;
    }
    out
}

/// Decode the images on page `page` of `doc` that aren't decoded yet:
/// block images at their line's size, inline ones at their box's, with
/// near-black and near-white made pure ([`Gray::leveled`]).
fn decode_images<F: Source>(book: &mut Book<F>, doc: &mut Doc, page: usize, pbox: PageBox) {
    let Some(range) = doc.pages.get(page).cloned() else { return };
    for l in &doc.lines[range] {
        if let Some((_, w)) = l.image
            && !doc.images.contains_key(&(l.block, BLOCK_IMAGE))
            && let Kind::Image(path) = &doc.chapter.blocks[l.block].kind
        {
            let bm = book.read(path).ok().and_then(|bytes| Gray::decode_resized(&bytes, w as u32, l.height.max(1) as u32)).map(|g| g.leveled().dither(pbox.images));
            // An image that won't decode is left blank (its space stays).
            doc.images.insert((l.block, BLOCK_IMAGE), (bm.unwrap_or_else(|| Bitmap::new(0, 0, Depth::Bw)), 0));
        }
        if doc.chapter.inline_images.is_empty() {
            continue;
        }
        for p in &doc.pieces[l.pieces.start as usize..l.pieces.end as usize] {
            let Some(r) = p.range() else { continue };
            if doc.images.contains_key(&(l.block, r.start)) {
                continue;
            }
            let Some(img) = inline_image(&doc.chapter, l.block, r) else { continue };
            let Ok(bytes) = book.read(&img.path) else { continue };
            let natural = Gray::size(&bytes).map(|s| fit(s, pbox));
            let Some(bx) = crate::typeset::inline_box(img, span_px(l.px, p.style), pbox.width, natural) else { continue };
            let bm = Gray::decode_resized(&bytes, bx.width as u32, bx.height as u32).map(|g| g.leveled().dither(pbox.images));
            doc.images.insert((l.block, img.at), (bm.unwrap_or_else(|| Bitmap::new(0, 0, Depth::Bw)), bx.drop));
        }
    }
}

/// The inline image a piece shows (its text is the object character), if
/// it is one.
fn inline_image(ch: &Chapter, block: usize, r: Range<usize>) -> Option<&inkfall_epub::content::InlineImage> {
    if ch.blocks.get(block)?.text.get(r.clone())? != "\u{fffc}" {
        return None;
    }
    let imgs = &ch.inline_images;
    let i = imgs.partition_point(|i| (i.block, i.at) < (block, r.start));
    imgs.get(i).filter(|i| i.block == block && i.at == r.start)
}

impl<F: Source> EpubReader<F> {
    /// Start reading `book` at `at`.
    pub fn open(book: Book<F>, at: Position, faces: &impl Faces, pbox: PageBox) -> Self {
        Self::open_with(book, at, None, faces, pbox)
    }

    /// Start reading `book` at `at`, laying out only the page that shows if
    /// `hint` (taken with this book file and these layout settings) is for
    /// it. The rest of the document is laid out by
    /// [`complete`](Self::complete): call it before anything but drawing the
    /// page and its footer. A hint that doesn't fit is ignored.
    pub fn open_with(book: Book<F>, at: Position, hint: Option<PageHint>, faces: &impl Faces, pbox: PageBox) -> Self {
        let sizes = book.spine_sizes();
        let entries = toc_entries(&book);
        let top = entries.iter().enumerate().filter(|(_, e)| e.depth == 0).map(|(i, _)| i).collect();
        let hyphenate = hyphenates(&book);
        let empty = Doc::empty();
        let mut r = Self { book, doc: empty, page: 0, ahead: None, looked_ahead: false, sizes, entries, top, pbox, hyphenate, counts: None, job: None };
        let spine = at.spine.min(r.book.spine_len().saturating_sub(1));
        // The hint must be for the page starting at `at`.
        if let Some(h) = hint.filter(|h| h.spine == spine && h.start.0 == at.block) {
            let chapter = r.book.chapter(spine).unwrap_or_default();
            let places = core::iter::once(h.start).chain(h.end).collect();
            if let Some(doc) = r.layout_pages(spine, chapter, h.page..h.page + 1, h.pages, places, faces).filter(|d| d.page_start(h.page) == Some((at.block, at.offset))) {
                r.doc = doc;
                r.page = h.page;
                r.prepare_images();
                return r;
            }
        }
        r.load(spine, faces);
        r.page = page_holding(&r.doc, at);
        r.prepare_images();
        r
    }

    pub fn title(&self) -> Option<&str> {
        self.book.package.title.as_deref()
    }

    /// Title of chapter `n` (from 1, as in [`Footer::chapter`]) from the
    /// table of contents.
    pub fn chapter_title(&self, n: usize) -> Option<&str> {
        let t = self.book.toc.iter().filter(|t| t.depth == 0).nth(n.checked_sub(1)?)?.title.trim();
        (!t.is_empty()).then_some(t)
    }

    /// The whole table of contents, nested entries too, in order. Entries
    /// pointing outside the book have no page and can't be opened.
    pub fn contents(&self) -> Vec<ContentsEntry> {
        self.book
            .toc
            .iter()
            .zip(&self.entries)
            .enumerate()
            .map(|(i, (t, e))| {
                let page = self.counts.as_ref().zip(e.spine).map(|(c, s)| (c.entry_start(i, s) + 1).min(c.total().max(1)));
                let title = t.title.trim();
                let title = if title.is_empty() { alloc::format!("Section {}", i + 1) } else { String::from(title) };
                ContentsEntry { title, depth: e.depth, page }
            })
            .collect()
    }

    /// How many entries the contents has, nested ones too.
    pub fn contents_len(&self) -> usize {
        self.entries.len()
    }

    /// The contents entry the page showing is in: the last one (in the
    /// contents' order) that starts at or before it, at any depth.
    pub fn current_entry(&self) -> Option<usize> {
        let block = self.doc.block_at(self.page);
        let spine = self.doc.spine;
        self.entries.iter().rposition(|e| match e.spine {
            Some(s) if s < spine => true,
            Some(s) if s == spine => chapter_block(&self.doc.chapter, e.frag.as_deref()) <= block,
            _ => false,
        })
    }

    /// Go to the start of contents entry `i` (from 0, as in
    /// [`contents`](Self::contents)): the first page at or after its block.
    /// False if the entry points outside the book.
    pub fn go_to_entry(&mut self, i: usize, faces: &impl Faces) -> bool {
        self.complete(faces);
        let Some(Entry { spine: Some(spine), frag, .. }) = self.entries.get(i).cloned() else { return false };
        if spine >= self.book.spine_len() {
            return false;
        }
        if spine != self.doc.spine {
            // Its page is counted: lay out only that one.
            let page = self.counts.as_ref().and_then(|c| Some((*c.entries.get(i)?).min(c.docs.get(spine)?.saturating_sub(1)) as usize));
            if let Some(page) = page
                && self.load_pages(spine, page..page + 1, faces)
            {
                self.page = page;
                self.prepare_images();
                return true;
            }
            self.load(spine, faces);
        }
        let block = chapter_block(&self.doc.chapter, frag.as_deref());
        self.page = start_page(&self.doc.lines, &self.doc.pages, block).min(self.doc.pages.len().saturating_sub(1));
        self.prepare_images();
        true
    }

    /// Go to page `n` of the book (from 0). Needs the page counts: false
    /// before they're known.
    pub fn go_to_page(&mut self, n: usize, faces: &impl Faces) -> bool {
        self.complete(faces);
        let Some(c) = &self.counts else { return false };
        let total = c.total();
        if total == 0 {
            return false;
        }
        let n = n.min(total - 1);
        let (mut spine, mut before) = (0, 0);
        for (s, &d) in c.docs.iter().enumerate() {
            if n < before + d as usize {
                spine = s;
                break;
            }
            before += d as usize;
        }
        self.show(spine, n - before, faces);
        true
    }

    /// Go `percent` of the way into the book: by page when the counts are
    /// known, else by the documents' sizes.
    pub fn go_to_percent(&mut self, percent: u8, faces: &impl Faces) {
        self.complete(faces);
        let percent = percent.min(100) as u64;
        if let Some(total) = self.counts.as_ref().map(PageCounts::total).filter(|&t| t > 0) {
            self.go_to_page((total as u64 * percent / 100) as usize, faces);
            return;
        }
        let total: u64 = self.sizes.iter().sum();
        let target = total * percent / 100;
        let mut before = 0;
        for (spine, &size) in self.sizes.iter().enumerate() {
            if target < before + size || spine + 1 == self.sizes.len() {
                if spine != self.doc.spine {
                    self.load(spine, faces);
                }
                let pages = self.doc.pages.len() as u64;
                let page = ((target.saturating_sub(before)) * pages).checked_div(size).unwrap_or(0);
                self.show(spine, page as usize, faces);
                return;
            }
            before += size;
        }
    }

    /// Go to the page `at` is on (as opening the book at `at` would).
    pub fn go_to(&mut self, at: Position, faces: &impl Faces) {
        self.complete(faces);
        let spine = at.spine.min(self.book.spine_len().saturating_sub(1));
        if spine != self.doc.spine {
            // Lay out only the pages that could hold it.
            let known = self.pages_around(spine, at);
            if !known.is_some_and(|k| self.load_pages(spine, k, faces)) {
                self.load(spine, faces);
            }
        }
        let page = page_holding(&self.doc, at);
        self.show(spine, page, faces);
    }

    /// Show page `page` of document `spine` (clamped to its pages).
    fn show(&mut self, spine: usize, page: usize, faces: &impl Faces) {
        if spine != self.doc.spine && !self.load_pages(spine, page..page + 1, faces) {
            self.load(spine, faces);
        }
        self.page = page.min(self.doc.pages.len().saturating_sub(1));
        self.prepare_images();
    }

    /// The title of the chapter page `n` (from 0) is in, once page counts
    /// are known; `None` before the first chapter.
    pub fn chapter_at_page(&self, n: usize) -> Option<&str> {
        let c = self.counts.as_ref()?;
        let (k, _) = self
            .top
            .iter()
            .enumerate()
            .filter(|&(_, &i)| self.entries[i].spine.is_some_and(|s| c.entry_start(i, s) <= n))
            .last()?;
        self.chapter_title(k + 1)
    }

    /// The images on the page showing, worth a closer look, top to bottom:
    /// (path in the book, where it's drawn on screen). Images under 48 px
    /// both ways (icons, ornaments) aren't listed.
    pub fn page_images(&self) -> Vec<(String, embedded_graphics::primitives::Rectangle)> {
        let mut out = Vec::new();
        let Some(range) = self.doc.pages.get(self.page) else { return out };
        let mut y = self.pbox.top;
        for (i, l) in self.doc.lines[range.clone()].iter().enumerate() {
            if i > 0 {
                y += l.gap_before;
            }
            if let (Some((x, w)), Kind::Image(path)) = (l.image, &self.doc.chapter.blocks[l.block].kind)
                && (w >= 48 || l.height >= 48)
            {
                let at = embedded_graphics::prelude::Point::new(self.pbox.left + x as i32, y);
                out.push((path.clone(), embedded_graphics::primitives::Rectangle::new(at, embedded_graphics::prelude::Size::new(w as u32, l.height.max(1) as u32))));
            }
            // Big inline images too (display equations shrunk to the column).
            for p in self.doc.pieces(l) {
                if let Some(r) = p.range()
                    && let Some(img) = inline_image(&self.doc.chapter, l.block, r.clone())
                    && let Some((bm, drop)) = self.doc.images.get(&(l.block, r.start))
                    && (bm.width >= 48 || bm.height >= 48)
                {
                    let at = embedded_graphics::prelude::Point::new(self.pbox.left + p.x as i32, y + l.ascent + drop - bm.height as i32);
                    out.push((img.path.clone(), embedded_graphics::primitives::Rectangle::new(at, embedded_graphics::prelude::Size::new(bm.width, bm.height))));
                }
            }
            y += l.height;
        }
        out
    }

    /// The link nearest a tap at (`x`, `y`) on the page showing, if one is
    /// close enough: note markers are small, so a tap within a few pixels
    /// counts. An index into the document's links, for [`follow`](Self::follow).
    pub fn link_at(&self, x: i32, y: i32, faces: &impl Faces) -> Option<usize> {
        const SLACK_X: i32 = 20;
        const SLACK_Y: i32 = 10;
        let range = self.doc.pages.get(self.page)?.clone();
        let mut top = self.pbox.top;
        let mut best: Option<(i32, usize)> = None;
        for (i, l) in self.doc.lines[range].iter().enumerate() {
            if i > 0 {
                top += l.gap_before;
            }
            let dy = if y < top { top - y } else { (y - (top + l.height)).max(0) };
            if dy <= SLACK_Y {
                for (k, lx, w) in line_links(&self.doc, l, faces) {
                    let (x0, x1) = (self.pbox.left + lx, self.pbox.left + lx + w);
                    let dx = if x < x0 { x0 - x } else { (x - x1).max(0) };
                    if dx <= SLACK_X && best.is_none_or(|b| dx + dy < b.0) {
                        best = Some((dx + dy, k));
                    }
                }
            }
            top += l.height;
        }
        best.map(|b| b.1)
    }

    /// The word under a press at (`x`, `y`) on the page showing, for the
    /// dictionary, and where it's drawn (a box per line it's on: a word
    /// hyphenated across lines is whole, from the block's text). `None`
    /// off the text, or on punctuation.
    pub fn word_at(&self, x: i32, y: i32, faces: &impl Faces) -> Option<(crate::dict::Picked, Vec<embedded_graphics::primitives::Rectangle>)> {
        const SLACK_Y: i32 = 6;
        const SLACK_X: i32 = 4;
        let range = self.doc.pages.get(self.page)?.clone();
        let lines = &self.doc.lines[range];
        // Each line's top on screen.
        let mut tops = Vec::with_capacity(lines.len());
        let mut top = self.pbox.top;
        for (i, l) in lines.iter().enumerate() {
            if i > 0 {
                top += l.gap_before;
            }
            tops.push(top);
            top += l.height;
        }
        let dist = |i: usize| {
            let t = tops[i];
            if y < t { t - y } else { (y - (t + lines[i].height)).max(0) }
        };
        let i = (0..lines.len()).filter(|&i| dist(i) <= SLACK_Y && lines[i].image.is_none()).min_by_key(|&i| dist(i))?;
        let l = &lines[i];
        let text = &self.doc.chapter.blocks[l.block].text;
        // The byte under x.
        let mut at = None;
        for p in self.doc.pieces(l) {
            let Some(r) = p.range() else { continue };
            let Some(piece) = text.get(r.clone()) else { continue };
            let style = faces.face(p.style).style(span_px(l.px, p.style));
            let x0 = self.pbox.left + p.x as i32;
            if x < x0 - SLACK_X || x > x0 + style.measure(piece) + SLACK_X {
                continue;
            }
            let mut found = r.end.saturating_sub(1);
            for (k, c) in piece.char_indices() {
                if x0 + style.measure(&piece[..k + c.len_utf8()]) > x {
                    found = r.start + k;
                    break;
                }
            }
            at = Some(found);
            break;
        }
        let at = at?;
        let (ws, we) = word_bounds(text, at)?;
        let word = |r: (usize, usize)| String::from(&text[r.0..r.1]);
        // Parts joined by hyphens ("sea-going"): the compound.
        let (mut cs, mut ce) = (ws, we);
        while let Some(prev) = text[..cs].strip_suffix('-').and_then(|t| word_bounds(text, t.len().checked_sub(1)?)) {
            cs = prev.0;
        }
        while let Some(next) = text[ce..].strip_prefix('-').and_then(|_| word_bounds(text, ce + 1)) {
            ce = next.1;
        }
        // The words beside it, across a space but not punctuation.
        let before = text[..ws].strip_suffix(' ').and_then(|t| word_bounds(text, t.len().checked_sub(1)?)).map(word);
        let after = text[we..].strip_prefix(' ').and_then(|_| word_bounds(text, we + 1)).map(word);
        let picked = crate::dict::Picked {
            word: word((ws, we)),
            compound: ((cs, ce) != (ws, we)).then(|| word((cs, ce))),
            before,
            after,
        };
        // Where it's drawn: on every line of the page showing a part of it.
        let mut boxes = Vec::new();
        for (k, l2) in lines.iter().enumerate() {
            if l2.block != l.block {
                continue;
            }
            for p in self.doc.pieces(l2) {
                let Some(r) = p.range() else { continue };
                let (a, b) = (r.start.max(ws), r.end.min(we));
                if a >= b {
                    continue;
                }
                let (Some(lead), Some(part)) = (text.get(r.start..a), text.get(a..b)) else { continue };
                let style = faces.face(p.style).style(span_px(l2.px, p.style));
                let x0 = self.pbox.left + p.x as i32 + style.measure(lead);
                let at = embedded_graphics::prelude::Point::new(x0 - 2, tops[k]);
                boxes.push(embedded_graphics::primitives::Rectangle::new(at, embedded_graphics::prelude::Size::new(style.measure(part).max(1) as u32 + 4, l2.height.max(1) as u32)));
            }
        }
        Some((picked, boxes))
    }

    /// The page showing, or with `next` the one [`next`](Self::next) would
    /// show (if it's laid out yet).
    fn view(&self, next: bool) -> Option<(&Doc, usize)> {
        if next { self.next_view() } else { Some((&self.doc, self.page)) }
    }

    /// The text of the page showing (or, with `next`, the one after it):
    /// each paragraph's part on the page as it is in the book, hyphenation
    /// and line breaks undone, paragraphs on lines of their own. Images
    /// leave nothing.
    pub fn page_text(&self, next: bool) -> Option<String> {
        let (doc, page) = self.view(next)?;
        let range = doc.pages.get(page)?.clone();
        // (block, start, end) of the text on the page, in order.
        let mut parts: Vec<(usize, usize, usize)> = Vec::new();
        for l in &doc.lines[range] {
            for r in doc.pieces(l).iter().filter_map(|p| p.range()) {
                match parts.last_mut() {
                    Some((b, s, e)) if *b == l.block => {
                        *s = (*s).min(r.start);
                        *e = (*e).max(r.end);
                    }
                    _ => parts.push((l.block, r.start, r.end)),
                }
            }
        }
        let mut out = String::new();
        for (b, s, e) in parts {
            let Some(t) = doc.chapter.blocks.get(b).and_then(|blk| blk.text.get(s..e)) else { continue };
            if !out.is_empty() {
                out.push('\n');
            }
            out.extend(t.chars().filter(|&c| c != inkfall_epub::content::OBJECT && c != '\u{ad}'));
        }
        Some(out)
    }

    /// Every word on the page showing (or, with `next`, the one after it)
    /// and where it's drawn: a word hyphenated across lines is two, each
    /// with the part on its line.
    pub fn page_words(&self, next: bool, faces: &impl Faces) -> Option<Vec<(String, embedded_graphics::primitives::Rectangle)>> {
        let (doc, page) = self.view(next)?;
        let range = doc.pages.get(page)?.clone();
        let mut out = Vec::new();
        let mut top = self.pbox.top;
        for (i, l) in doc.lines[range].iter().enumerate() {
            if i > 0 {
                top += l.gap_before;
            }
            let text = &doc.chapter.blocks[l.block].text;
            for p in doc.pieces(l) {
                let Some(r) = p.range() else { continue };
                let Some(piece) = text.get(r.clone()) else { continue };
                let style = faces.face(p.style).style(span_px(l.px, p.style));
                let x0 = self.pbox.left + p.x as i32;
                let mut k = 0;
                while k < piece.len() {
                    let Some((ws, we)) = word_bounds(piece, k) else {
                        k += piece[k..].chars().next().map_or(1, char::len_utf8);
                        continue;
                    };
                    let x = x0 + style.measure(&piece[..ws]);
                    let w = style.measure(&piece[ws..we]).max(1);
                    let at = embedded_graphics::prelude::Point::new(x, top);
                    out.push((piece[ws..we].replace('\u{ad}', ""), embedded_graphics::primitives::Rectangle::new(at, embedded_graphics::prelude::Size::new(w as u32, l.height.max(1) as u32))));
                    k = we.max(k + 1);
                }
            }
            top += l.height;
        }
        Some(out)
    }

    /// The document showing, as text: its paragraphs one to a line.
    pub fn chapter_text(&self) -> String {
        chapter_text(&self.doc.chapter)
    }

    /// Document `n` of the book (0 is the first in reading order), as
    /// text; parsed from the book unless it's the one showing.
    pub fn document_text(&mut self, n: usize) -> Option<String> {
        if n == self.doc.spine {
            return Some(self.chapter_text());
        }
        self.book.chapter(n).ok().map(|c| chapter_text(&c))
    }

    /// How many documents the book has, in reading order.
    pub fn documents(&self) -> usize {
        self.book.spine_len()
    }

    /// The document showing: its number in reading order.
    pub fn document(&self) -> usize {
        self.doc.spine
    }

    /// How many links the current document has (for [`follow`](Self::follow)).
    pub fn link_count(&self) -> usize {
        self.doc.chapter.links.len()
    }

    /// Where link `i` of the page's document leads (see
    /// [`link_at`](Self::link_at)): a note to show over the page, or a
    /// place to go. A link counts as a note when the book says so (a note
    /// reference, or a note it points to) or when it reads like a marker
    /// ("12", "[3]", "*"). `None` if it points nowhere in the book.
    pub fn follow(&mut self, i: usize) -> Option<LinkTarget> {
        let link = self.doc.chapter.links.get(i)?.clone();
        let spine = match &link.path {
            None => self.doc.spine,
            Some(p) => self.book.spine_index(p)?,
        };
        let other;
        let ch = if spine == self.doc.spine {
            &self.doc.chapter
        } else {
            other = self.book.chapter(spine).ok()?;
            &other
        };
        let (blocks, marked) = match link.fragment.as_deref().and_then(|f| ch.anchor_extent(f)) {
            Some(e) => e,
            None => (0..1, false),
        };
        let at = Position::block(spine, blocks.start);
        let text = self.doc.chapter.blocks.get(link.block).and_then(|b| b.text.get(link.start..link.end)).unwrap_or("");
        if link.noteref || marked || looks_like_marker(text) {
            let note = note_text(ch, blocks);
            if !note.is_empty() {
                return Some(LinkTarget::Note { text: note, at });
            }
        }
        Some(LinkTarget::Jump(at))
    }

    /// A file from the book (an image's bytes, by its path).
    pub fn read_file(&mut self, path: &str) -> Option<Vec<u8>> {
        self.book.read(path).ok()
    }

    /// Lay out document `spine`. Unreadable documents become empty pages.
    fn layout(&mut self, spine: usize, faces: &impl Faces) -> Doc {
        let chapter = self.book.chapter(spine).unwrap_or_default();
        self.layout_chapter(spine, chapter, faces)
    }

    /// Lay out document `spine`, already parsed.
    fn layout_chapter(&mut self, spine: usize, chapter: Chapter, faces: &impl Faces) -> Doc {
        let lay = lay_out(&mut self.book, &chapter, faces, self.pbox, self.hyphenate);
        self.doc_of(spine, chapter, lay)
    }

    /// Document `spine`, laid out whole as `lay`, paginated.
    fn doc_of(&self, spine: usize, chapter: Chapter, lay: Layout) -> Doc {
        let Layout { lines, pieces, .. } = lay;
        let mut pages = paginate(&lines, self.pbox.height);
        pages.shrink_to_fit();
        let known = 0..pages.len();
        Doc { spine, chapter, lines, pieces, pages, images: BTreeMap::new(), partial: false, known, places: Vec::new(), skipped: 0, next_start: None }
    }

    /// Lay out only pages `known` of document `spine` (of `pages`): the
    /// blocks they span, cut to their lines. `places` are where each starts,
    /// as (block, line within the block), then the next page's (unless they
    /// end the document). `None` if they don't fit the document.
    fn layout_pages(&mut self, spine: usize, chapter: Chapter, known: Range<usize>, pages: usize, places: Vec<(usize, usize)>, faces: &impl Faces) -> Option<Doc> {
        let n = known.len();
        if n == 0 || known.end > pages || places.len() != n + usize::from(known.end < pages) {
            return None;
        }
        let end = places.get(n).copied();
        let (b0, _) = places[0];
        let b1 = end.map_or(chapter.blocks.len(), |(b, l)| if l > 0 { b + 1 } else { b });
        if b0 >= b1 || b1 > chapter.blocks.len() {
            return None;
        }
        let blocks = b0..b1;
        let sizes = image_sizes_in(&mut self.book, &chapter, blocks.clone(), self.pbox);
        let g = Geometry { width: self.pbox.width, px: self.pbox.px, hyphenate: self.hyphenate, leading: self.pbox.leading };
        let Layout { mut lines, mut pieces, .. } = typeset_blocks(&chapter, faces, &g, |p| sizes.get(p).copied(), blocks, known.start == 0);
        drop(sizes);
        let firsts: Vec<usize> = places[..n].iter().map(|&p| line_index(&lines, p)).collect::<Option<_>>()?;
        // A run ending where a block starts ends with what was laid out.
        let last = match end {
            Some((_, 0)) | None => lines.len(),
            Some(e) => line_index(&lines, e)?,
        };
        if firsts.windows(2).any(|w| w[0] >= w[1]) || firsts[n - 1] >= last {
            return None;
        }
        let next_start = match end {
            Some((b, 0)) => Some((b, 0)),
            Some(_) => text_start(&lines, &pieces, &chapter, last, lines[last - 1].block != lines[last].block),
            None => None,
        };
        let start = firsts[0];
        lines.truncate(last);
        lines.drain(..start);
        lines.shrink_to_fit();
        pieces.shrink_to_fit();
        let mut ranges = alloc::vec![0..0; pages];
        for (k, &f) in firsts.iter().enumerate() {
            ranges[known.start + k] = f - start..firsts.get(k + 1).copied().unwrap_or(last) - start;
        }
        let skipped = places[0].1;
        Some(Doc { spine, chapter, lines, pieces, pages: ranges, images: BTreeMap::new(), partial: true, known, places, skipped, next_start })
    }

    /// Where pages `known` of document `spine` start, from the page counts,
    /// with the next page's (for [`layout_pages`](Self::layout_pages)); and
    /// the document's pages.
    fn counted_places(&self, spine: usize, known: &Range<usize>) -> Option<(usize, Vec<(usize, usize)>)> {
        let c = self.counts.as_ref().filter(|c| c.has_starts())?;
        let pages = *c.docs.get(spine)? as usize;
        if known.is_empty() || known.end > pages {
            return None;
        }
        let base = c.before(spine);
        let places = c.starts[base + known.start..base + (known.end + 1).min(pages)].iter().map(|&(b, l)| (b as usize, l as usize)).collect();
        Some((pages, places))
    }

    /// The pages of document `spine` that could hold `at` (see
    /// [`page_holding`]), from the page counts: from the last starting at
    /// or before its block's start to the last starting in its block (the
    /// byte where those start is only known once laid out).
    fn pages_around(&self, spine: usize, at: Position) -> Option<Range<usize>> {
        let c = self.counts.as_ref().filter(|c| c.has_starts())?;
        let base = c.before(spine);
        let starts = &c.starts[base..base + *c.docs.get(spine)? as usize];
        let b = at.block as u32;
        let first = starts.iter().rposition(|&s| s <= (b, 0)).unwrap_or(0);
        let last = starts.iter().rposition(|&s| s.0 <= b).unwrap_or(0).max(first);
        (!starts.is_empty()).then_some(first..last + 1)
    }

    /// Make pages `known` of document `spine` the current document, laid
    /// out alone (the rest by [`complete`](Self::complete)), at the first
    /// of them. False if the page counts can't say where they are, or the
    /// document is laid out ahead already ([`load`](Self::load) takes it):
    /// then nothing changed, or the current document is let go.
    fn load_pages(&mut self, spine: usize, known: Range<usize>, faces: &impl Faces) -> bool {
        if self.ahead.as_ref().is_some_and(|d| d.spine == spine) {
            return false;
        }
        let Some((pages, places)) = self.counted_places(spine, &known) else { return false };
        // Let the old ones go first, as `load` does.
        self.doc = Doc::empty();
        self.ahead = None;
        self.looked_ahead = false;
        self.job = None;
        let chapter = self.book.chapter(spine).unwrap_or_default();
        let Some(doc) = self.layout_pages(spine, chapter, known.clone(), pages, places, faces) else { return false };
        self.doc = doc;
        self.page = known.start;
        true
    }

    /// Is only the page showing laid out (opened from a [`PageHint`])?
    pub fn partial(&self) -> bool {
        self.doc.partial
    }

    /// Lay out the rest of the document a partial page is in (from the
    /// chapter already parsed). Nothing to do otherwise.
    pub fn complete(&mut self, faces: &impl Faces) {
        if !self.doc.partial {
            return;
        }
        // Begun in the background: finish that.
        if matches!(&self.job, Some((Purpose::Complete, j)) if j.spine() == self.doc.spine) {
            self.complete_within(faces, &mut || false);
            return;
        }
        let Doc { spine, chapter, images, .. } = core::mem::replace(&mut self.doc, Doc::empty());
        let mut doc = self.layout_chapter(spine, chapter, faces);
        doc.images = images;
        self.doc = doc;
        self.page = self.page.min(self.doc.pages.len().saturating_sub(1));
        self.prepare_images();
    }

    /// Where the page showing lies in its document (see [`PageHint`]).
    pub fn hint(&self) -> Option<PageHint> {
        if self.doc.partial {
            let d = &self.doc;
            let k = self.page.checked_sub(d.known.start)?;
            return Some(PageHint { spine: d.spine, page: self.page, pages: d.pages.len(), start: *d.places.get(k)?, end: d.places.get(k + 1).copied() });
        }
        let r = self.doc.pages.get(self.page)?;
        Some(PageHint {
            spine: self.doc.spine,
            page: self.page,
            pages: self.doc.pages.len(),
            start: line_place(&self.doc.lines, r.start)?,
            end: line_place(&self.doc.lines, r.end),
        })
    }

    /// Draw text at `darkness` from now on (see [`crate::font::darken`]).
    pub fn set_text_darkness(&mut self, darkness: u8) {
        self.pbox.darkness = darkness;
    }

    /// Draw images in `depth` from now on: those decoded already are
    /// decoded again. Returns whether it changed.
    pub fn set_image_depth(&mut self, depth: Depth) -> bool {
        if self.pbox.images == depth {
            return false;
        }
        self.pbox.images = depth;
        self.doc.images.clear();
        if let Some(d) = self.ahead.as_mut() {
            d.images.clear();
        }
        self.prepare_images();
        true
    }

    /// Decode the images of the page showing (it can't be drawn without
    /// them), and drop the rest but the next page's. The next page's are
    /// decoded by [`prepare_next_images`](Self::prepare_next_images), once
    /// this one is on its way to the panel: decoding is slow, and a page
    /// turn shouldn't wait for the page after.
    fn prepare_images(&mut self) {
        let (page, pages) = (self.page, self.doc.pages.clone());
        let keep = |b: &usize, l: &[TLine]| [page, page + 1].iter().any(|&p| pages.get(p).is_some_and(|r| l[r.clone()].iter().any(|l| l.block == *b)));
        let lines = core::mem::take(&mut self.doc.lines);
        self.doc.images.retain(|(b, _), _| keep(b, &lines));
        self.doc.lines = lines;
        decode_images(&mut self.book, &mut self.doc, page, self.pbox);
    }

    /// Decode the images of the page after this one (the next document's
    /// first, at the end of this one), so it can be drawn ahead: call while
    /// the page showing refreshes. [`render_next`](Self::render_next) draws
    /// what's decoded.
    pub fn prepare_next_images(&mut self) {
        let page = self.page + 1;
        decode_images(&mut self.book, &mut self.doc, page, self.pbox);
        if page >= self.doc.pages.len()
            && let Some(d) = self.ahead.as_mut()
        {
            decode_images(&mut self.book, d, 0, self.pbox);
        }
    }

    /// Make `spine` the current document (using the one laid out ahead if it
    /// is that one), at its first page.
    fn load(&mut self, spine: usize, faces: &impl Faces) {
        let job = self.job.take();
        self.doc = match self.ahead.take() {
            Some(d) if d.spine == spine => d,
            _ => {
                // Let the old one go first: two chapters at once is what
                // runs the heap short.
                self.doc = Doc::empty();
                match job {
                    // Begun in the background: finish that.
                    Some((Purpose::Ahead { .. }, mut j)) if j.spine() == spine => {
                        j.step(&mut self.book, faces, self.pbox, self.hyphenate, &mut || false);
                        let (chapter, lay) = j.finish();
                        self.doc_of(spine, chapter, lay)
                    }
                    // Further on: still wanted if the documents up to it
                    // have nothing to show (the next turn finishes it).
                    Some(j @ (Purpose::Ahead { .. }, _)) if j.1.spine() > spine => {
                        self.job = Some(j);
                        self.layout(spine, faces)
                    }
                    _ => self.layout(spine, faces),
                }
            }
        };
        self.looked_ahead = false;
        self.page = 0;
    }

    /// Are this document and the next, laid out ahead, big enough
    /// together ([`HEAVY_AHEAD`]) that other layout work should wait?
    pub fn heavy_ahead(&self) -> bool {
        self.ahead.as_ref().is_some_and(|a| self.doc.heap() + a.heap() > HEAVY_AHEAD)
    }

    /// Is the reader close enough to the end of this document that the next
    /// should be laid out now (in idle time)?
    pub fn wants_look_ahead(&self) -> bool {
        !self.doc.partial && !self.looked_ahead && self.page + 3 >= self.doc.pages.len()
    }

    /// Lay out the next document that has something to show. Background work:
    /// call when idle and [`wants_look_ahead`](Self::wants_look_ahead).
    pub fn look_ahead(&mut self, faces: &impl Faces) {
        self.complete(faces);
        self.look_ahead_within(faces, &mut || false);
    }

    /// Is there background layout to do (see [`work`](Self::work))?
    pub fn has_work(&self) -> bool {
        self.doc.partial || self.wants_look_ahead()
    }

    /// Background layout, until done or `out_of_time` (asked between small
    /// pieces: a few dozen elements parsed, a block typeset): the rest of
    /// the document a partial page is in, then the next document, ahead.
    /// What's begun is kept for the next call, or finished by whatever
    /// needs it sooner (a page turn, a jump).
    pub fn work(&mut self, faces: &impl Faces, out_of_time: &mut dyn FnMut() -> bool) {
        if self.doc.partial {
            self.complete_within(faces, out_of_time);
        } else if self.wants_look_ahead() {
            self.look_ahead_within(faces, out_of_time);
        }
    }

    /// [`complete`](Self::complete), a piece at a time. The partial page
    /// keeps showing meanwhile, so the job works on a copy of its chapter.
    fn complete_within(&mut self, faces: &impl Faces, out_of_time: &mut dyn FnMut() -> bool) {
        let spine = self.doc.spine;
        let mut job = match self.job.take() {
            Some((Purpose::Complete, j)) if j.spine() == spine => j,
            _ => DocJob::of_chapter(spine, self.doc.chapter.clone(), false),
        };
        if !job.step(&mut self.book, faces, self.pbox, self.hyphenate, out_of_time) {
            self.job = Some((Purpose::Complete, job));
            return;
        }
        let (chapter, lay) = job.finish();
        let images = core::mem::take(&mut self.doc.images);
        // Let the partial one go first.
        self.doc = Doc::empty();
        let mut doc = self.doc_of(spine, chapter, lay);
        doc.images = images;
        self.doc = doc;
        self.page = self.page.min(self.doc.pages.len().saturating_sub(1));
        self.prepare_images();
    }

    /// Lay out the next document with something to show, a piece at a time.
    fn look_ahead_within(&mut self, faces: &impl Faces, out_of_time: &mut dyn FnMut() -> bool) {
        let from = self.doc.spine;
        let mut job = match self.job.take() {
            Some((Purpose::Ahead { from: f }, j)) if f == from => j,
            _ if from + 1 >= self.book.spine_len() => {
                self.looked_ahead = true;
                return;
            }
            _ => DocJob::new(&mut self.book, from + 1, false),
        };
        loop {
            if !job.step(&mut self.book, faces, self.pbox, self.hyphenate, out_of_time) {
                self.job = Some((Purpose::Ahead { from }, job));
                return;
            }
            let s = job.spine();
            let (chapter, lay) = job.finish();
            let d = self.doc_of(s, chapter, lay);
            if !d.lines.is_empty() {
                self.ahead = Some(d);
                self.looked_ahead = true;
                self.prepare_images();
                return;
            }
            if s + 1 >= self.book.spine_len() {
                self.looked_ahead = true;
                return;
            }
            job = DocJob::new(&mut self.book, s + 1, false);
            if out_of_time() {
                self.job = Some((Purpose::Ahead { from }, job));
                return;
            }
        }
    }

    /// Next page, moving into the next document at the end of this one.
    /// Returns false at the end of the book.
    pub fn next(&mut self, faces: &impl Faces) -> bool {
        self.complete(faces);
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
        self.complete(faces);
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
        // Counted: the previous document with pages, its last laid out alone.
        if let Some(c) = self.counts.as_ref().filter(|c| c.has_starts())
            && let Some(s) = (0..spine).rev().find(|&s| c.docs.get(s).is_some_and(|&n| n > 0))
        {
            let last = c.docs[s] as usize - 1;
            if self.load_pages(s, last..last + 1, faces) {
                return true;
            }
        }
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
        let (block, offset) = self.doc.page_start(self.page).unwrap_or((0, 0));
        Position { spine: self.doc.spine, block, offset }
    }

    /// Is `at` on the page showing (or, with `next`, the one after it): the
    /// page reopening at `at` would show?
    pub fn holds(&self, at: Position, next: bool) -> bool {
        let view = if next { self.next_view() } else { Some((&self.doc, self.page)) };
        let Some((doc, page)) = view else { return false };
        if doc.partial {
            // Only this page is known: it holds from its first line to
            // before the next page's (the first page, anything before).
            let here = (at.block, at.offset);
            let next = if doc.known.contains(&(page + 1)) { doc.page_start(page + 1) } else { doc.next_start };
            return at.spine == doc.spine && (doc.page_start(page).is_none_or(|s| here >= s) || page == 0) && next.is_none_or(|e| here < e);
        }
        at.spine == doc.spine && page_holding(doc, at) == page
    }

    /// The text the page showing starts with, about `chars` characters,
    /// cut at a word (for a bookmark's label).
    pub fn page_snippet(&self, chars: usize) -> String {
        let mut out = String::new();
        let Some(range) = self.doc.pages.get(self.page) else { return out };
        let Some(first) = self.doc.lines.get(range.start) else { return out };
        let start = self.doc.pieces(first).iter().find_map(|p| p.range().map(|r| r.start));
        let blocks = &self.doc.chapter.blocks[first.block..];
        for (i, b) in blocks.iter().enumerate().take(8) {
            let text = if i == 0 { b.text.get(start.unwrap_or(0)..).unwrap_or("") } else { b.text.as_str() };
            for word in text.split_whitespace().map(|w| w.trim_matches(inkfall_epub::content::OBJECT)).filter(|w| !w.is_empty()) {
                if out.chars().count() + word.chars().count() > chars && !out.is_empty() {
                    out.push('…');
                    return out;
                }
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(word);
            }
        }
        out
    }

    /// The page showing now, as (document, page): identifies a screen.
    pub fn key(&self) -> (usize, usize) {
        (self.doc.spine, self.page)
    }

    /// The page [`next`](Self::next) would show, if it's already laid out.
    fn next_view(&self) -> Option<(&Doc, usize)> {
        if self.doc.partial {
            None
        } else if self.page + 1 < self.doc.pages.len() {
            Some((&self.doc, self.page + 1))
        } else {
            self.ahead.as_ref().map(|d| (d, 0))
        }
    }

    pub fn next_key(&self) -> Option<(usize, usize)> {
        self.next_view().map(|(d, p)| (d.spine, p))
    }

    /// Give the reader the book's page counts (from the layout cache).
    /// Ignored if they don't fit this book.
    pub fn set_page_counts(&mut self, counts: PageCounts) {
        if counts.docs.len() == self.book.spine_len() && counts.entries.len() == self.entries.len() {
            let mut counts = counts;
            if !counts.has_starts() {
                counts.starts = Vec::new();
            }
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
            let total = c.total();
            (total > 0).then(|| ((c.before(spine) + page + 1).min(total), total))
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
            .top
            .iter()
            .filter(|&&i| match self.entries[i].spine {
                Some(s) if s < spine => true,
                Some(s) if s == spine => chapter_block(&doc.chapter, self.entries[i].frag.as_deref()) <= block,
                _ => false,
            })
            .count();
        Footer { chapter: (current, self.top.len()), percent, page: page_number, chapter_page: self.chapter_page(doc, page, current) }
    }

    /// Where `page` of `doc` is in its chapter, the first `current` entries
    /// of the contents having started: (page from 1, pages). The chapter runs
    /// from where the last of those starts to where the next one does (or the
    /// book's start and end). Exact from page counts; before they're known,
    /// only when the whole chapter is in this document.
    fn chapter_page(&self, doc: &Doc, page: usize, current: usize) -> Option<(usize, usize)> {
        // (index into `entries`, document, fragment) of top-level chapter `n`.
        let entry = |n: usize| {
            let i = *self.top.get(n)?;
            Some((i, self.entries[i].spine?, self.entries[i].frag.as_deref()))
        };
        let this = (0..current.min(self.top.len())).rev().find_map(entry);
        let next = (current..self.top.len()).find_map(entry);
        let (here, start, end) = match &self.counts {
            Some(c) => {
                let at = |(i, s, _): (usize, usize, Option<&str>)| c.entry_start(i, s);
                (c.before(doc.spine) + page, this.map_or(0, at), next.map_or(c.total(), at))
            }
            None if doc.partial => return None,
            None => {
                let in_doc = |frag| start_page(&doc.lines, &doc.pages, chapter_block(&doc.chapter, frag));
                let start = match this {
                    Some((_, s, frag)) if s == doc.spine => in_doc(frag),
                    None if doc.spine == 0 => 0,
                    _ => return None,
                };
                let end = match next {
                    Some((_, s, frag)) if s == doc.spine => in_doc(frag),
                    None if doc.spine + 1 == self.book.spine_len() => doc.pages.len(),
                    _ => return None,
                };
                (page, start, end)
            }
        };
        let start = start.min(here);
        Some((here - start + 1, end.max(here + 1) - start))
    }

    /// Page number within the current document, and its page count.
    pub fn page_in_document(&self) -> (usize, usize) {
        (self.page, self.doc.pages.len())
    }

    pub fn render(&self, fb: &mut Framebuffer, faces: &impl Faces) {
        render_page(fb, faces, &self.doc, self.page, self.pbox, true);
    }

    /// Draw the page [`next`](Self::next) would show, with the images
    /// [`prepare_next_images`](Self::prepare_next_images) decoded. False if
    /// it isn't laid out yet.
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
        if let (Some((x, _)), Some((bm, _))) = (l.image, doc.images.get(&(l.block, BLOCK_IMAGE))) {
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
        // Links are underlined, just below the baseline.
        for (_, x, w) in line_links(doc, l, faces) {
            fill(fb, pbox.left + x, baseline + (l.px as i32 / 8).max(2), w.max(1) as u32, 2);
        }
        for p in doc.pieces(l) {
            // An inline image: its bottom `drop` below the baseline.
            if let Some(r) = p.range().filter(|r| r.len() == 3 && !doc.chapter.inline_images.is_empty())
                && l.text(p, &doc.chapter) == "\u{fffc}"
            {
                if let Some((bm, drop)) = doc.images.get(&(l.block, r.start)) {
                    bm.draw(fb, Point::new(pbox.left + p.x as i32, baseline + drop - bm.height as i32));
                }
                continue;
            }
            let style = faces.face(p.style).style(span_px(l.px, p.style)).with_darkness(pbox.darkness);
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

    /// [`crate::testbooks::long_book`], opened.
    fn long() -> Book<Vec<u8>> {
        Book::open(crate::testbooks::long_book()).unwrap()
    }

    const PBOX: PageBox = PageBox { left: 28, top: 30, width: 424, height: 700, px: 24, leading: crate::typeset::NORMAL_LEADING, images: Depth::Bw, darkness: 0 };

    /// [`crate::testbooks::long_book`] has the cases the tests use it for,
    /// so changing it can't quietly drop one.
    #[test]
    fn long_book_has_its_hard_cases() {
        let mut b = long();
        assert!(hyphenates(&b), "English, so hyphenated");
        assert!(b.toc.iter().any(|t| t.depth > 0), "nested contents");
        let entries = |b: &Book<Vec<u8>>, i: usize| b.toc.iter().filter(|t| b.spine_index(&t.path) == Some(i)).count();
        assert!((1..b.spine_len()).any(|i| entries(&b, i) == 0), "a chapter running on into a document of no entry");
        let chapters: Vec<_> = (0..b.spine_len()).map(|i| b.chapter(i).unwrap()).collect();
        assert!(chapters.iter().any(|c| !c.inline_images.is_empty()), "an inline image");
        assert!(chapters[0].inline_images.is_empty(), "not on the first page");
        let longest = chapters.iter().flat_map(|c| &c.blocks).map(|b| b.text.len()).max().unwrap();
        assert!(longest > 6_000, "a paragraph of several pages: {longest} bytes");
        let f = One(Font::from_bytes(TEST_FONT).unwrap());
        let counts = PageCounts::build(&mut b, &f, PBOX);
        assert!(counts.docs.iter().any(|&n| n >= 50), "a document of many pages: {:?}", counts.docs);
        assert!((121..400).contains(&counts.total()), "{} pages", counts.total());
    }

    #[test]
    fn pages_through_documents_and_back() {
        let book = long();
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
        let book = long();
        let f = One(Font::from_bytes(TEST_FONT).unwrap());
        let mut counter = long();
        let counts = PageCounts::build(&mut counter, &f, PBOX);
        let mut r = EpubReader::open(book, Position::default(), &f, PBOX);
        assert_eq!(r.page_number(), None, "unknown until counts arrive");
        r.set_page_counts(counts.clone());
        let total = counts.total();
        assert_eq!(r.page_number(), Some((1, total)));
        // Walk a few documents: numbering follows every turn, across boundaries.
        let mut n = 1;
        while r.position().spine < 4 {
            assert!(r.next(&f));
            n += 1;
            assert_eq!(r.page_number(), Some((n, total)));
            assert_eq!(r.page_in_document().1 as u32, counts.docs[r.position().spine], "cached count = live layout");
        }
    }

    /// The page within the chapter counts up by one a turn, from 1 to the
    /// chapter's length, through the book `name` (up to `turns` pages; a
    /// longer book is checked as far as that).
    fn chapter_pages_count_up(name: &str, bytes: Vec<u8>, turns: usize) {
        let f = One(Font::from_bytes(TEST_FONT).unwrap());
        let mut counter = Book::open(bytes.clone()).unwrap();
        let counts = PageCounts::build(&mut counter, &f, PBOX);
        let mut r = EpubReader::open(Book::open(bytes).unwrap(), Position::default(), &f, PBOX);
        r.set_page_counts(counts);
        let mut prev = r.footer();
        let mut turned = 0;
        while turned < turns && r.next(&f) {
            turned += 1;
            let now = r.footer();
            let ((n, t), (pn, pt)) = (now.chapter_page.expect("counts are known"), prev.chapter_page.unwrap());
            let at = || format!("{name} turn {turned}: {prev:?} -> {now:?}");
            if now.chapter == prev.chapter {
                assert_eq!((n, t), (pn + 1, pt), "{}", at());
            } else {
                assert_eq!((pn, n), (pt, 1), "chapter changed early or late: {}", at());
            }
            prev = now;
        }
        if turned < turns {
            let (n, t) = prev.chapter_page.unwrap();
            assert_eq!(n, t, "{name}: the book's last page");
        }
    }

    /// Through nested contents and a chapter that runs over two documents.
    #[test]
    fn pages_in_chapter_count_up() {
        chapter_pages_count_up("long_book", crate::testbooks::long_book(), usize::MAX);
    }

    /// The same through every book on the card (or in `INKFALL_BOOKS`):
    /// `cargo test -p inkfall-core -- --ignored pages_in_chapter_count_up_on_the_card`.
    #[test]
    #[ignore]
    fn pages_in_chapter_count_up_on_the_card() {
        for path in speed::sd_books() {
            chapter_pages_count_up(&path.display().to_string(), std::fs::read(&path).unwrap(), 3000);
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
                    let (bm, _) = &doc.images[&(l.block, BLOCK_IMAGE)];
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

    /// A page starting inside a block reopens there, not at the block's
    /// last page; at another text size, at the page holding the same text.
    #[test]
    fn resumes_inside_long_blocks_at_any_size() {
        let book = long();
        let f = One(Font::from_bytes(TEST_FONT).unwrap());
        let mut r = EpubReader::open(book, Position::default(), &f, PBOX);
        // A page that starts inside a block, with more pages starting in it.
        while r.position().offset == 0 || !r.hint().unwrap().end.is_some_and(|e| e.0 == r.position().block) {
            assert!(r.next(&f), "no page inside a long block");
        }
        let at = r.position();
        let again = EpubReader::open(long(), at, &f, PBOX);
        assert_eq!((again.key(), again.position()), (r.key(), at), "same page");
        // Smaller text: the page holding that byte.
        let small = PageBox { px: 18, ..PBOX };
        let mut s = EpubReader::open(long(), at, &f, small);
        let p = s.position();
        assert!((p.spine, p.block, p.offset) <= (at.spine, at.block, at.offset), "{p:?} starts after {at:?}");
        s.next(&f);
        let n = s.position();
        assert!((n.spine, n.block, n.offset) > (at.spine, at.block, at.offset), "{n:?}: the next page should start after {at:?}");
    }

    #[test]
    fn resumes_at_a_saved_position_and_counts_chapters() {
        let book = long();
        let f = One(Font::from_bytes(TEST_FONT).unwrap());
        let mut r = EpubReader::open(book, Position::default(), &f, PBOX);
        for _ in 0..120 {
            r.next(&f);
        }
        let (pos, pct, ch) = (r.position(), r.percent(), r.chapter_number());
        assert!(ch.0 > 0 && ch.0 <= ch.1, "{ch:?}");
        assert!((1..100).contains(&pct), "{pct}% after 120 pages");
        let r2 = EpubReader::open(long(), pos, &f, PBOX);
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
        /// The repo's card's `fonts/` folder.
        struct Sd;
        impl crate::app::FontFiles for Sd {
            fn list(&mut self, dir: &str) -> Vec<String> {
                let path = format!("{}/../../sdcard/fonts/{dir}", env!("CARGO_MANIFEST_DIR"));
                let entries = std::fs::read_dir(path).into_iter().flatten().flatten();
                entries.map(|e| format!("{}{}", e.file_name().to_string_lossy(), if e.path().is_dir() { "/" } else { "" })).collect()
            }
            fn open(&mut self, name: &str) -> Result<Option<Font>, String> {
                let path = format!("{}/../../sdcard/fonts/{name}.ifnt", env!("CARGO_MANIFEST_DIR"));
                Ok(std::fs::read(path).ok().and_then(|b| Font::from_bytes(&b).ok()))
            }
        }
        Fonts::load(&mut Sd).ok()
    }

    /// The tests' face in every style, for the tests that don't need the
    /// card's fonts.
    pub fn test_fonts() -> Fonts {
        let face = || Font::from_bytes(crate::font::tests::TEST_FONT).unwrap();
        Fonts::new(face(), face(), crate::app::BookFaces::regular(face()))
    }

    /// The books in sdcard/, or in `INKFALL_BOOKS` (a folder) if it's set.
    pub fn sd_books() -> Vec<std::path::PathBuf> {
        let dir = std::env::var("INKFALL_BOOKS").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdcard").into());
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
                let lines = typeset(&ch, &fonts, &Geometry { width: PBOX_SPEED.width, px: PBOX_SPEED.px, hyphenate, leading: PBOX_SPEED.leading }).lines;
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
    /// every page of the book `name` (up to 400).
    fn fast_drawing_matches(name: &str, bytes: Vec<u8>, fonts: &Fonts) {
        let mut r = EpubReader::open(Book::open(bytes).unwrap(), Position::default(), fonts, PBOX_SPEED);
        let (mut a, mut b) = (Framebuffer::new(), Framebuffer::new());
        for page in 0..400 {
            let _ = a.clear(PAPER);
            let _ = b.clear(PAPER);
            r.render_with(&mut a, fonts, true);
            r.render_with(&mut b, fonts, false);
            assert!(a.as_bytes() == b.as_bytes() && a.gray_plane() == b.gray_plane(), "{name} page {page} differs");
            if !r.next(fonts) {
                break;
            }
        }
    }

    /// With the card's bitmap fonts (skipped without them).
    #[test]
    fn fast_drawing_matches_reference() {
        let Some(fonts) = sd_fonts() else { return };
        fast_drawing_matches("long_book", crate::testbooks::long_book(), &fonts);
    }

    /// On every book on the card (all faces, sizes, code, frames):
    /// `cargo test -p inkfall-core -- --ignored fast_drawing_matches_reference_on_the_card`.
    #[test]
    #[ignore]
    fn fast_drawing_matches_reference_on_the_card() {
        let Some(fonts) = sd_fonts() else { return };
        for path in sd_books() {
            fast_drawing_matches(&path.display().to_string(), std::fs::read(&path).unwrap(), &fonts);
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

    /// Real faces with English hyphenation, as the app typesets.
    struct Hyphenated(Fonts, crate::hyphen::Hyphenator);
    impl Faces for Hyphenated {
        fn face(&self, s: inkfall_epub::content::Style) -> &Font {
            self.0.face(s)
        }
        fn hyphenator(&self) -> Option<&crate::hyphen::Hyphenator> {
            Some(&self.1)
        }
    }

    /// Every page of the book `name` reopened from its hint, laid out alone,
    /// looks as it does laid out with its whole document (text, footer,
    /// what it holds), and completing it lands on the same page. Reopened
    /// without one (laid out whole), it's the same page too, even when it
    /// starts mid-block. Returns the pages checked.
    fn hints_match_whole_layouts<F: Faces>(name: &str, bytes: &[u8], f: &F) -> usize {
        let open = || Book::open(bytes.to_vec()).unwrap();
        let counts = PageCounts::build(&mut open(), f, PBOX_SPEED);
        let mut r = EpubReader::open(open(), Position::default(), f, PBOX_SPEED);
        r.set_page_counts(counts.clone());
        let (mut a, mut b) = (Framebuffer::new(), Framebuffer::new());
        let mut n = 0;
        loop {
            let (at, h) = (r.position(), r.hint().unwrap());
            assert_eq!(at.block, h.start.0);
            let whole = EpubReader::open(open(), at, f, PBOX_SPEED);
            assert_eq!(whole.key(), r.key(), "{name} {at:?}: reopened elsewhere");
            {
                let mut p = EpubReader::open_with(open(), at, Some(h), f, PBOX_SPEED);
                p.set_page_counts(counts.clone());
                let what = format!("{name} {h:?}");
                assert!(p.partial(), "{what}: not laid out from the hint");
                assert_eq!(p.hint(), Some(h), "{what}");
                let _ = a.clear(PAPER);
                let _ = b.clear(PAPER);
                r.render(&mut a, f);
                p.render(&mut b, f);
                assert!(a.as_bytes() == b.as_bytes() && a.gray_plane() == b.gray_plane(), "{what}: drawn differently");
                assert_eq!(p.footer(), r.footer(), "{what}");
                assert_eq!((p.position(), p.key(), p.current_entry()), (r.position(), r.key(), r.current_entry()), "{what}");
                assert_eq!(p.page_snippet(70), r.page_snippet(70), "{what}");
                for block in at.block.saturating_sub(2)..at.block + 40 {
                    for offset in [0, 1, 30, 200, 1000, 5000] {
                        let q = Position { spine: at.spine, block, offset };
                        assert_eq!(p.holds(q, false), r.holds(q, false), "{what}: holds {q:?}");
                    }
                }
                p.complete(f);
                assert!(!p.partial());
                assert_eq!((p.key(), p.hint(), p.next_key()), (r.key(), r.hint(), r.next_key()), "{what}: completed");
                n += 1;
            }
            if !r.next(f) {
                break;
            }
        }
        n
    }

    /// The test face with English hyphenation: pages starting mid-paragraph,
    /// in a long document, after hyphenated breaks.
    #[test]
    fn pages_opened_from_hints_match_whole_layouts() {
        let f = Hyphenated(test_fonts(), crate::hyphen::Hyphenator::english());
        let n = hints_match_whole_layouts("long_book", &crate::testbooks::long_book(), &f);
        assert!(n > 100, "only {n} pages reopened");
    }

    /// The same on every book on the card, in its fonts:
    /// `cargo test -p inkfall-core -- --ignored pages_opened_from_hints_match_whole_layouts_on_the_card`.
    #[test]
    #[ignore]
    fn pages_opened_from_hints_match_whole_layouts_on_the_card() {
        let Some(fonts) = sd_fonts() else { return };
        let f = Hyphenated(fonts, crate::hyphen::Hyphenator::english());
        for path in sd_books() {
            let n = hints_match_whole_layouts(&path.display().to_string(), &std::fs::read(&path).unwrap(), &f);
            std::eprintln!("{}: {n} pages reopened from hints", path.display());
        }
    }

    /// Jumps into another document of the book `name` lay out only the
    /// pages they need, from the counted page starts, and show what a whole
    /// layout shows: Go to page, contents entries, places (bookmarks, links,
    /// mid-block), and turning back into the previous document. Completing
    /// lands on the same page.
    fn jumps_match_whole_layouts<F: Faces>(name: &str, bytes: &[u8], f: &F) {
        let (mut a, mut b) = (Framebuffer::new(), Framebuffer::new());
        {
            let open = || Book::open(bytes.to_vec()).unwrap();
            let counts = PageCounts::build(&mut open(), f, PBOX_SPEED);
            let total = counts.total();
            assert_eq!(counts.starts.len(), total);
            // `w` lays out whole documents (no starts), `p` only the pages.
            let mut w = EpubReader::open(open(), Position::default(), f, PBOX_SPEED);
            w.set_page_counts(PageCounts { starts: Vec::new(), ..counts.clone() });
            let mut p = EpubReader::open(open(), Position::default(), f, PBOX_SPEED);
            p.set_page_counts(counts.clone());
            // Somewhere in another document than `spine`.
            let away = |p: &mut EpubReader<_>, spine: usize| {
                let n = if counts.docs[..=spine].iter().all(|&d| d == 0) || counts.before(spine) > 0 { 0 } else { total - 1 };
                p.go_to_page(n, f);
                p.complete(f);
                assert_ne!(p.key().0, spine, "nowhere else to go");
            };
            let mut same = |p: &EpubReader<_>, w: &EpubReader<_>, what: &str| {
                assert_eq!((p.key(), p.position()), (w.key(), w.position()), "{what}");
                let _ = a.clear(PAPER);
                let _ = b.clear(PAPER);
                w.render(&mut a, f);
                p.render(&mut b, f);
                assert!(a.as_bytes() == b.as_bytes() && a.gray_plane() == b.gray_plane(), "{what}: drawn differently");
                assert_eq!((p.footer(), p.current_entry(), p.hint()), (w.footer(), w.current_entry(), w.hint()), "{what}");
                assert_eq!(p.page_snippet(70), w.page_snippet(70), "{what}");
                let at = w.position();
                for block in at.block.saturating_sub(2)..at.block + 20 {
                    for offset in [0, 1, 30, 200, 1000] {
                        let q = Position { spine: at.spine, block, offset };
                        assert_eq!(p.holds(q, false), w.holds(q, false), "{what}: holds {q:?}");
                    }
                }
            };
            let (mut jumps, mut partial) = (0, 0);
            let multi = counts.docs.iter().filter(|&&d| d > 0).count() > 1;
            if !multi {
                return;
            }
            for n in 0..total {
                w.go_to_page(n, f);
                let what = format!("{name} page {n}");
                away(&mut p, w.key().0);
                p.go_to_page(n, f);
                partial += p.partial() as usize;
                same(&p, &w, &format!("{what}: go to page"));
                // Turning back into the previous document.
                if w.page_in_document().0 == 0 && n > 0 {
                    let mut w2 = EpubReader::open(open(), w.position(), f, PBOX_SPEED);
                    w2.set_page_counts(PageCounts { starts: Vec::new(), ..counts.clone() });
                    assert!(w2.prev(f) && p.prev(f));
                    assert!(p.partial(), "{what}: back laid out whole");
                    same(&p, &w2, &format!("{what}: back"));
                }
                // The place it starts at, as a bookmark or link would.
                let at = w.position();
                away(&mut p, at.spine);
                p.go_to(at, f);
                same(&p, &w, &format!("{what}: go to {at:?}"));
                p.complete(f);
                same(&p, &w, &format!("{what}: completed"));
                jumps += 3;
            }
            for i in 0..p.contents_len() {
                let what = format!("{name} entry {i}");
                let ok = w.go_to_entry(i, f);
                if !ok {
                    continue;
                }
                away(&mut p, w.key().0);
                assert!(p.go_to_entry(i, f), "{what}");
                same(&p, &w, &what);
                jumps += 1;
            }
            std::eprintln!("{name}: {jumps} jumps, {partial} of {total} pages laid out alone");
            assert!(partial * 10 >= total * 9, "{name}: most jumps should be partial");
        }
    }

    /// The test face with hyphenation, through the long synthetic book.
    #[test]
    fn jumps_lay_out_their_pages_alone_and_match_whole_layouts() {
        let f = Hyphenated(test_fonts(), crate::hyphen::Hyphenator::english());
        jumps_match_whole_layouts("long_book", &crate::testbooks::long_book(), &f);
    }

    /// The same on every book on the card, in its fonts:
    /// `cargo test -p inkfall-core -- --ignored jumps_lay_out_their_pages_alone_and_match_whole_layouts_on_the_card`.
    #[test]
    #[ignore]
    fn jumps_lay_out_their_pages_alone_and_match_whole_layouts_on_the_card() {
        let Some(fonts) = sd_fonts() else { return };
        let f = Hyphenated(fonts, crate::hyphen::Hyphenator::english());
        for path in sd_books() {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            jumps_match_whole_layouts(&name, &std::fs::read(&path).unwrap(), &f);
        }
    }

    /// What a jump into another document costs, laid out whole and alone:
    /// Go to page into each document's middle, and turning back into each
    /// document's last page.
    /// `cargo test --release -p inkfall-core -- --ignored jump_speed --nocapture`
    #[test]
    #[ignore]
    fn jump_speed() {
        let Some(fonts) = sd_fonts() else { return };
        let f = Hyphenated(fonts, crate::hyphen::Hyphenator::english());
        let (mut all_whole, mut all_alone) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
        for path in sd_books() {
            let bytes = std::fs::read(&path).unwrap();
            let open = || Book::open(bytes.clone()).unwrap();
            let counts = PageCounts::build(&mut open(), &f, PBOX_SPEED);
            let mut row = [(std::time::Duration::ZERO, std::time::Duration::ZERO); 2];
            for (k, starts) in [Vec::new(), counts.starts.clone()].into_iter().enumerate() {
                let mut r = EpubReader::open(open(), Position::default(), &f, PBOX_SPEED);
                r.set_page_counts(PageCounts { starts, ..counts.clone() });
                let (mut sum, mut worst) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
                for spine in (0..counts.docs.len()).filter(|&s| counts.docs[s] > 0) {
                    let n = counts.before(spine) + counts.docs[spine] as usize / 2;
                    // Start elsewhere, laid out whole.
                    r.go_to_page(if spine == 0 || counts.before(spine) == 0 { counts.total() - 1 } else { 0 }, &f);
                    r.complete(&f);
                    let t = Instant::now();
                    r.go_to_page(n, &f);
                    let took = t.elapsed();
                    // Back from the next document's first page.
                    let after = counts.before(spine) + counts.docs[spine] as usize;
                    let back = (after < counts.total()).then(|| {
                        r.go_to_page(after, &f);
                        r.complete(&f);
                        let t = Instant::now();
                        r.prev(&f);
                        t.elapsed()
                    });
                    for d in [Some(took), back].into_iter().flatten() {
                        sum += d;
                        worst = worst.max(d);
                    }
                }
                row[k] = (sum, worst);
            }
            all_whole += row[0].0;
            all_alone += row[1].0;
            std::eprintln!(
                "{}: whole {:>9.2?} (worst {:>8.2?}), alone {:>9.2?} (worst {:>8.2?})",
                path.file_name().unwrap().to_string_lossy(),
                row[0].0,
                row[0].1,
                row[1].0,
                row[1].1
            );
        }
        std::eprintln!("all: whole {all_whole:.2?}, alone {all_alone:.2?}");
    }

    const PBOX_SPEED: PageBox = PageBox { left: 28, top: 30, width: 424, height: 706, px: 24, leading: crate::typeset::NORMAL_LEADING, images: Depth::Bw, darkness: 0 };
}


#[cfg(test)]
mod background {
    use super::speed::*;
    use super::*;
    use std::time::{Duration, Instant};

    const PBOX: PageBox = PageBox { left: 28, top: 30, width: 424, height: 706, px: 24, leading: crate::typeset::NORMAL_LEADING, images: Depth::Bw, darkness: 0 };

    struct H(crate::app::Fonts, crate::hyphen::Hyphenator);
    impl Faces for H {
        fn face(&self, s: inkfall_epub::content::Style) -> &crate::font::Font {
            self.0.face(s)
        }
        fn hyphenator(&self) -> Option<&crate::hyphen::Hyphenator> {
            Some(&self.1)
        }
    }

    /// Every document of `bytes` laid out by a [`DocJob`] in the smallest
    /// pieces (always out of time) matches laying it out at once; returns
    /// the longest piece.
    fn job_matches_whole(name: &str, bytes: Vec<u8>, f: &impl Faces) -> (Duration, String) {
        let mut book = Book::open(bytes).unwrap();
        let hy = hyphenates(&book);
        let mut worst = (Duration::ZERO, String::new());
        for spine in 0..book.spine_len() {
            for lines_only in [false, true] {
                let t = Instant::now();
                let mut job = DocJob::new(&mut book, spine, lines_only);
                let mut piece = t.elapsed();
                let mut pieces = 1;
                loop {
                    let t = Instant::now();
                    let done = job.step(&mut book, f, PBOX, hy, &mut || true);
                    piece = piece.max(t.elapsed());
                    if done {
                        break;
                    }
                    pieces += 1;
                }
                if piece > worst.0 {
                    worst = (piece, format!("document {spine}, {pieces} pieces"));
                }
                let (ch, lay) = job.finish();
                let whole = book.chapter(spine).unwrap_or_default();
                assert!(ch == whole, "{name} document {spine}: chapter differs");
                let g = Geometry { width: PBOX.width, px: PBOX.px, hyphenate: hy, leading: PBOX.leading };
                let sizes = image_sizes(&mut book, &whole, PBOX);
                let (lines, pieces) = if lines_only {
                    (crate::typeset::typeset_lines(&whole, f, &g, |p| sizes.get(p).copied()), Vec::new())
                } else {
                    let l = typeset_with_images(&whole, f, &g, |p| sizes.get(p).copied());
                    (l.lines, l.pieces)
                };
                assert!(lay.lines == lines && lay.pieces == pieces, "{name} document {spine} (lines only: {lines_only}): layout differs");
            }
        }
        worst
    }

    /// On the card's books (skipped without its fonts).
    #[test]
    fn jobs_in_pieces_match_whole_layouts() {
        let Some(fonts) = sd_fonts() else { return };
        let f = H(fonts, crate::hyphen::Hyphenator::english());
        job_matches_whole("long_book", crate::testbooks::long_book(), &f);
    }

    /// Every book (`INKFALL_BOOKS` for the stress set), and the longest
    /// piece of background layout in each:
    /// `INKFALL_BOOKS=$PWD/testbooks cargo test --release -p inkfall-core -- --ignored background_pieces --nocapture`
    #[test]
    #[ignore]
    fn background_pieces() {
        let Some(fonts) = sd_fonts() else { return };
        let f = H(fonts, crate::hyphen::Hyphenator::english());
        let mut all = Duration::ZERO;
        for path in sd_books() {
            let (worst, at) = job_matches_whole(&path.display().to_string(), std::fs::read(&path).unwrap(), &f);
            all = all.max(worst);
            eprintln!("{:70} longest piece {worst:>8.2?} ({at})", path.file_name().unwrap().to_string_lossy());
        }
        eprintln!("longest piece in all: {all:.2?}");
    }

    /// A reader's background work in the smallest pieces lands where doing
    /// it at once does: the partial page completed, the next document ahead.
    #[test]
    fn reader_work_in_pieces_matches() {
        let f = super::speed::test_fonts();
        let bytes = crate::testbooks::long_book();
        let open = || Book::open(bytes.clone()).unwrap();
        let counts = PageCounts::build(&mut open(), &f, PBOX);
        let mid = counts.before(2) + 3;
        let mut a = EpubReader::open(open(), Position::default(), &f, PBOX);
        a.set_page_counts(counts.clone());
        a.go_to_page(mid, &f);
        let mut b = EpubReader::open(open(), Position::default(), &f, PBOX);
        b.set_page_counts(counts);
        b.go_to_page(mid, &f);
        assert!(a.partial() && b.partial());
        a.complete(&f);
        let mut steps = 0;
        while b.partial() {
            b.work(&f, &mut || true);
            steps += 1;
        }
        assert!(steps > 1, "done in pieces");
        assert_eq!((a.position(), a.page_number(), a.doc.pages.clone()), (b.position(), b.page_number(), b.doc.pages.clone()));
        // Near the document's end: the next one, ahead.
        while !a.wants_look_ahead() {
            a.next(&f);
            b.next(&f);
        }
        a.look_ahead(&f);
        while b.wants_look_ahead() {
            b.work(&f, &mut || true);
        }
        assert_eq!(a.ahead.as_ref().map(|d| (d.spine, d.pages.clone())), b.ahead.as_ref().map(|d| (d.spine, d.pages.clone())));
        // A turn halfway through looking ahead finishes that job.
        let mut c = EpubReader::open(open(), a.position(), &f, PBOX);
        while !c.wants_look_ahead() {
            c.next(&f);
        }
        c.work(&f, &mut || true);
        assert!(c.job.is_some(), "begun, not done");
        while c.page + 1 < c.doc.pages.len() {
            c.next(&f);
        }
        assert!(c.next(&f));
        a.next(&f);
        while a.page != 0 {
            a.next(&f);
        }
        assert_eq!((c.position(), c.doc.pages.clone()), (a.position(), a.doc.pages.clone()));
    }
}

#[cfg(test)]
mod next_images {
    use super::*;
    use crate::testbooks::{gray_png, stored_zip};

    const PBOX: PageBox = PageBox { left: 28, top: 30, width: 424, height: 706, px: 24, leading: crate::typeset::NORMAL_LEADING, images: Depth::Bw, darkness: 0 };

    /// Two chapters: text, then an image a few pages in; the second opens
    /// with an image.
    fn book() -> Vec<u8> {
        let opf = br#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Figures</dc:title></metadata><manifest><item id="a" href="a.xhtml" media-type="application/xhtml+xml"/><item id="b" href="b.xhtml" media-type="application/xhtml+xml"/><item id="p" href="p.png" media-type="image/png"/></manifest><spine><itemref idref="a"/><itemref idref="b"/></spine></package>"#;
        let para = "<p>Some words to fill a page with text, more than one line of them, so pages turn before the picture.</p>".repeat(30);
        let a = format!(r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>{para}<p><img src="p.png"/></p>{para}</body></html>"#);
        let b = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><p><img src="p.png"/></p><p>After.</p></body></html>"#;
        let png = gray_png(600, 300);
        stored_zip(&[("mimetype", b"application/epub+zip"), ("META-INF/container.xml", crate::testbooks::CONTAINER), ("content.opf", opf), ("a.xhtml", a.as_bytes()), ("b.xhtml", b.as_bytes()), ("p.png", &png)])
    }

    fn has_image(doc: &Doc, page: usize) -> bool {
        doc.pages.get(page).is_some_and(|r| doc.lines[r.clone()].iter().any(|l| l.image.is_some()))
    }

    /// A turn decodes only the page it shows; the next page's images wait
    /// for `prepare_next_images` (drawing ahead), and the page drawn ahead
    /// is the page drawn fresh, across a document boundary too.
    #[test]
    fn the_next_pages_images_wait_for_drawing_ahead() {
        let f = super::speed::test_fonts();
        let mut r = EpubReader::open(Book::open(book()).unwrap(), Position::default(), &f, PBOX);
        let mut checked = 0;
        loop {
            let next_has = has_image(&r.doc, r.page + 1) || (r.page + 1 >= r.doc.pages.len() && r.ahead.as_ref().is_some_and(|d| has_image(d, 0)));
            if next_has {
                // Not decoded by the turn that got here.
                let decoded = |r: &EpubReader<Vec<u8>>| match r.doc.pages.get(r.page + 1) {
                    Some(_) => r.doc.images.len() > usize::from(has_image(&r.doc, r.page)),
                    None => r.ahead.as_ref().is_some_and(|d| !d.images.is_empty()),
                };
                assert!(!decoded(&r), "decoded in the turn, at {:?}", r.key());
                r.prepare_next_images();
                assert!(decoded(&r), "decoded for drawing ahead");
                let (mut ahead, mut fresh) = (Framebuffer::new(), Framebuffer::new());
                assert!(r.render_next(&mut ahead, &f));
                assert!(r.next(&f));
                r.render(&mut fresh, &f);
                assert!(ahead.as_bytes() == fresh.as_bytes() && ahead.gray_plane() == fresh.gray_plane(), "drawn ahead differs at {:?}", r.key());
                checked += 1;
                continue;
            }
            if r.wants_look_ahead() {
                r.look_ahead(&f);
            }
            if !r.next(&f) {
                break;
            }
        }
        assert_eq!(checked, 2, "the image in the first document and the one opening the second");
    }
}
