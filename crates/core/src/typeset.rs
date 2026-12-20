//! Typesetting EPUB chapters: styled blocks to positioned lines, then pages.
//!
//! Each block becomes lines of words placed at absolute x positions (already
//! justified or centred), so drawing a page is just drawing its pieces. A word
//! can mix styles ("*Pequod*'s"); each style run is a separate piece.

use alloc::{collections::BTreeMap, vec::Vec};
use core::ops::Range;

use inkfall_epub::{
    content::{Block, Chapter, InlineImage, Kind, OBJECT, Style},
    css::{Len, TextAlign},
};

use crate::{
    font::Font,
    hyphen::Hyphenator,
    text::{Item, Join, break_items_into, closes, opens, words},
};

/// What typesetting needs from the outside: the font for a text style
/// (falling back when a style is missing) and, optionally, a hyphenator.
pub trait Faces {
    fn face(&self, style: Style) -> &Font;
    fn hyphenator(&self) -> Option<&Hyphenator> {
        None
    }
}

/// Where a piece's text comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Bytes `start..start + len` of the block's text. A piece is one style
    /// run of one word: never near 64 KB (longer is cut short).
    Text { start: u32, len: u16 },
    /// Fixed text the typesetter adds (scene-break ornaments, placeholders).
    Fixed(Fixed),
    /// The block's list marker.
    Marker,
}

/// The texts the typesetter adds of its own (as an index: a piece stays
/// 16 bytes, where a `&str` would make it 32).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fixed {
    /// After a word broken at the line's end.
    Hyphen,
    /// A scene break (`<hr>`).
    SceneBreak,
    /// An image that couldn't be sized.
    Illustration,
}

impl Fixed {
    pub fn text(self) -> &'static str {
        match self {
            Fixed::Hyphen => "-",
            Fixed::SceneBreak => "*     *     *",
            Fixed::Illustration => "[illustration]",
        }
    }
}

impl Source {
    fn text(start: usize, end: usize) -> Self {
        Source::Text { start: start as u32, len: (end - start).min(u16::MAX as usize) as u16 }
    }
}

/// A bordered box's edges on one line: x of the left and right edges
/// (relative to the text column), and whether the box opens or closes here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineFrame {
    pub x0: i16,
    pub x1: i16,
    pub top: bool,
    pub bottom: bool,
    /// Space between the edge and the text above/below, at top and bottom.
    pub pad: i16,
}

/// An inline image's box in a line: width, height, and how far its bottom
/// sits below the baseline (negative: above).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InlineBox {
    pub width: i32,
    pub height: i32,
    pub drop: i32,
}

/// Where an inline image goes and how big it is, at font size `px` in a
/// column `column` wide. Its CSS size wins (`em`/`ex` against `px`, so math
/// scales with the text); a missing side follows the image's own aspect
/// ratio (`natural`, the size it would be shown at alone), and with no CSS
/// size it is `natural`. Never wider than the column. `None` without
/// enough to size it.
pub fn inline_box(img: &InlineImage, px: u16, column: i32, natural: Option<(u32, u32)>) -> Option<InlineBox> {
    let (em, col) = (px as f32, column as f32);
    let len = |l: Option<Len>| l.map(|l| l.to_px(em, col)).filter(|v| *v > 0.0);
    let (w, h) = match (len(img.width), len(img.height), natural) {
        (Some(w), Some(h), _) => (w, h),
        (Some(w), None, Some((nw, nh))) => (w, w * nh as f32 / nw.max(1) as f32),
        (None, Some(h), Some((nw, nh))) => (h * nw as f32 / nh.max(1) as f32, h),
        (None, None, Some((nw, nh))) => (nw as f32, nh as f32),
        _ => return None,
    };
    let (w, h) = if w > col { (col, h * col / w) } else { (w, h) };
    let (w, h) = (px_round(w).max(1), px_round(h).max(1));
    // Raised by vertical-align: the bottom goes up (a drop below the baseline
    // is negative), never more than the image's own height either way.
    let drop = img.valign.map_or(0, |l| px_round(-l.to_px(em, col))).clamp(-h, h);
    Some(InlineBox { width: w, height: h, drop })
}

/// An inline image of the block being set: its byte offset and box.
#[derive(Clone, Copy, Debug)]
struct Obj {
    at: usize,
    b: InlineBox,
}

/// Pixel size of a span: its relative size applied to the line's.
pub fn span_px(px: u16, style: Style) -> u16 {
    if style.size == 0 { px } else { snap_px(px as f32 * style.size as f32 / 100.0) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    /// Left edge, relative to the text column.
    pub x: i16,
    pub source: Source,
    pub style: Style,
}

impl Piece {
    /// The byte range of the block's text it shows, if it's from the text.
    pub fn range(&self) -> Option<Range<usize>> {
        match self.source {
            Source::Text { start, len } => Some(start as usize..start as usize + len as usize),
            _ => None,
        }
    }
}

/// A laid-out chapter: its lines, and every line's pieces in one list (a
/// list per line would cost an allocation and 24 bytes each, for thousands
/// of lines).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub lines: Vec<TLine>,
    pub pieces: Vec<Piece>,
    /// Lines only (for counting pages): no pieces are kept.
    lines_only: bool,
}

impl Layout {
    /// A line's pieces, left to right.
    pub fn pieces(&self, l: &TLine) -> &[Piece] {
        &self.pieces[l.pieces.start as usize..l.pieces.end as usize]
    }

    fn push_piece(&mut self, p: Piece) {
        if !self.lines_only {
            self.pieces.push(p);
        }
    }

    /// Where the next line's pieces start (none yet).
    fn here(&self) -> Range<u32> {
        let n = self.pieces.len() as u32;
        n..n
    }

    /// No spare capacity: a chapter's layout is kept while it's read.
    fn shrink(&mut self) {
        self.lines.shrink_to_fit();
        self.pieces.shrink_to_fit();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TLine {
    /// Index of the block this line belongs to.
    pub block: usize,
    pub px: u16,
    /// Distance from the line's top to its baseline.
    pub ascent: i32,
    /// Baseline-to-baseline height.
    pub height: i32,
    /// Extra space above, dropped at the top of a page.
    pub gap_before: i32,
    /// Start a new page here (chapter headings).
    pub page_break_before: bool,
    /// Don't leave this line last on a page (headings).
    pub keep_with_next: bool,
    /// Its pieces in [`Layout::pieces`].
    pub pieces: Range<u32>,
    pub frame: Option<LineFrame>,
    /// Horizontal rules: (x0, x1) relative to the column, above this line's
    /// text / below it.
    pub rule_above: Option<(i16, i16)>,
    pub rule_below: Option<(i16, i16)>,
    /// An image fills this line: its left edge (relative to the column) and
    /// width; its height is the line's.
    pub image: Option<(i16, u16)>,
}

impl TLine {
    pub fn text<'a>(&self, piece: &Piece, chapter: &'a Chapter) -> &'a str {
        match piece.source {
            Source::Text { start, len } => chapter.blocks[self.block].text.get(start as usize..start as usize + len as usize).unwrap_or(""),
            Source::Fixed(f) => f.text(),
            Source::Marker => chapter.blocks[self.block].css.marker.as_deref().unwrap_or(""),
        }
    }
}

pub struct Geometry {
    /// Text column width in pixels.
    pub width: i32,
    /// Body text size.
    pub px: u16,
    /// Hyphenate justified text (when the book's language has patterns).
    pub hyphenate: bool,
    /// Baseline-to-baseline distance of body text, in percent of its size
    /// (see [`NORMAL_LEADING`]). Paragraph gaps follow it.
    pub leading: u16,
}

/// The reader's default line spacing, in percent of the font size.
pub const NORMAL_LEADING: u16 = 145;

/// Widest word gap justification may make, as a fraction of the font size
/// (1 em, as in print). Lines that would need more are set ragged.
pub fn max_gap(px: u16) -> i32 {
    px as i32
}

fn leading(px: u16, percent: u16) -> i32 {
    px as i32 * percent as i32 / 100
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Justify,
    Left,
    Center,
    Right,
}

/// What the book's CSS changes about a block, resolved to pixels; unset
/// values fall back to the kind's built-in defaults.
struct Resolved {
    px: Option<u16>,
    align: Option<Align>,
    indent: Option<i32>,
    left: Option<i32>,
    right: Option<i32>,
    gap: Option<i32>,
}

/// Nearest whole pixel (`f32::round` needs std).
fn px_round(v: f32) -> i32 {
    if v < 0.0 { (v - 0.5) as i32 } else { (v + 0.5) as i32 }
}

/// Bitmap fonts come in even sizes from 16 to 40 px.
fn snap_px(px: f32) -> u16 {
    ((px / 2.0 + 0.5) as u16 * 2).clamp(16, 40)
}

fn resolve(b: &Block, body: u16, width: i32) -> Resolved {
    let c = &b.css;
    let px = c.font_size.map(|f| snap_px(f * body as f32));
    let em = px.unwrap_or(body) as f32;
    let w = width as f32;
    let side = |m: inkfall_epub::content::Margin| m.set.then(|| px_round(m.to_px(em, w)));
    Resolved {
        px,
        align: c.align.map(|a| match a {
            TextAlign::Left => Align::Left,
            TextAlign::Right => Align::Right,
            TextAlign::Center => Align::Center,
            TextAlign::Justify => Align::Justify,
        }),
        indent: c.indent.map(|l| px_round(l.to_px(em, w))),
        left: side(c.margin_left),
        right: side(c.margin_right),
        gap: c.margin_top.map(|l| px_round(l.to_px(em, w))),
    }
}

/// Lay out a whole chapter, with a placeholder for every image.
pub fn typeset(ch: &Chapter, faces: &impl Faces, g: &Geometry) -> Layout {
    typeset_with_images(ch, faces, g, |_| None)
}

/// Lay out a whole chapter. `image_size` gives the size to show an image at
/// (by its path in the book); images it has no size for get a placeholder.
pub fn typeset_with_images(ch: &Chapter, faces: &impl Faces, g: &Geometry, image_size: impl Fn(&str) -> Option<(u32, u32)>) -> Layout {
    typeset_into(ch, faces, g, image_size, 0..ch.blocks.len(), true, false)
}

/// Lay out only `blocks` of a chapter: their lines are exactly those a
/// whole-chapter layout gives them (blocks are set independently; only the
/// previous block's kind and whether any line came before matter).
/// `at_start`: nothing before `blocks` has a line (it starts the first page).
pub fn typeset_blocks(
    ch: &Chapter,
    faces: &impl Faces,
    g: &Geometry,
    image_size: impl Fn(&str) -> Option<(u32, u32)>,
    blocks: Range<usize>,
    at_start: bool,
) -> Layout {
    typeset_into(ch, faces, g, image_size, blocks, at_start, false)
}

/// The lines alone, without what's drawn on them: all page counting needs,
/// at about half the memory.
pub fn typeset_lines(ch: &Chapter, faces: &impl Faces, g: &Geometry, image_size: impl Fn(&str) -> Option<(u32, u32)>) -> Vec<TLine> {
    typeset_into(ch, faces, g, image_size, 0..ch.blocks.len(), true, true).lines
}

/// The inline images of block `bi` (the chapter keeps them in block order).
fn block_images(ch: &Chapter, bi: usize) -> &[InlineImage] {
    let imgs = &ch.inline_images;
    &imgs[imgs.partition_point(|i| i.block < bi)..imgs.partition_point(|i| i.block <= bi)]
}

fn typeset_into(
    ch: &Chapter,
    faces: &impl Faces,
    g: &Geometry,
    image_size: impl Fn(&str) -> Option<(u32, u32)>,
    blocks: Range<usize>,
    at_start: bool,
    lines_only: bool,
) -> Layout {
    let mut run = Underway::new(ch, blocks, at_start, lines_only);
    set_blocks(ch, &mut run, &mut Scratch::default(), faces, g, &image_size, &mut || false);
    run.lay.shrink();
    run.lay
}

/// How far typesetting a run of blocks has got: the lines so far, and the
/// blocks left.
struct Underway {
    lay: Layout,
    next: usize,
    end: usize,
    /// Nothing before the run has a line (it starts the first page).
    at_start: bool,
}

impl Underway {
    fn new(ch: &Chapter, blocks: Range<usize>, at_start: bool, lines_only: bool) -> Self {
        let blocks = blocks.start.min(ch.blocks.len())..blocks.end.min(ch.blocks.len());
        // Room for a little more than books need (a line per ~30 bytes of text
        // at the default size, a piece per ~5): growing by doubling would peak
        // at twice that, and then some, while it copies.
        let text: usize = ch.blocks[blocks.clone()].iter().map(|b| b.text.len()).sum();
        let lines = text / 24 + blocks.len();
        let pieces = if lines_only { 0 } else { text / 4 + blocks.len() };
        let lay = Layout { lines: Vec::with_capacity(lines), pieces: Vec::with_capacity(pieces), lines_only };
        Self { lay, next: blocks.start, end: blocks.end, at_start }
    }
}

/// A whole chapter being typeset a few blocks at a time, so a long one
/// doesn't hold up a slow machine (background layout). Gives exactly what
/// [`typeset_with_images`] (or [`typeset_lines`]) does: the same code,
/// stopped and resumed between blocks.
pub struct Typesetter {
    /// Its hyphenation memo borrows words of `chapter`'s text: declared
    /// first, so it's dropped first.
    scratch: Scratch<'static>,
    /// Never changed while `scratch` borrows from it (its blocks' text
    /// stays where it is when the chapter moves).
    chapter: Chapter,
    run: Underway,
}

impl Typesetter {
    /// Typeset `chapter`: its lines alone if `lines_only` (as page counting needs).
    pub fn new(chapter: Chapter, lines_only: bool) -> Self {
        let run = Underway::new(&chapter, 0..chapter.blocks.len(), true, lines_only);
        Self { scratch: Scratch::default(), chapter, run }
    }

    pub fn chapter(&self) -> &Chapter {
        &self.chapter
    }

    /// Set blocks until done or `out_of_time` (asked after each block).
    /// True when every block is set.
    pub fn step(&mut self, faces: &impl Faces, g: &Geometry, image_size: impl Fn(&str) -> Option<(u32, u32)>, out_of_time: &mut dyn FnMut() -> bool) -> bool {
        // SAFETY: `scratch` keeps only slices of the blocks' text, which
        // live on the heap as long as `chapter` does and never change; it
        // is dropped (or cleared, in `finish`) before `chapter` is.
        let ch: &'static Chapter = unsafe { &*(&self.chapter as *const Chapter) };
        set_blocks(ch, &mut self.run, &mut self.scratch, faces, g, &image_size, out_of_time)
    }

    pub fn done(&self) -> bool {
        self.run.next >= self.run.end
    }

    /// The chapter and its layout (call when [`done`](Self::done)).
    pub fn finish(self) -> (Chapter, Layout) {
        let Self { scratch, chapter, mut run } = self;
        drop(scratch);
        run.lay.shrink();
        (chapter, run.lay)
    }
}

/// Set the blocks left in `run`, asking `out_of_time` after each. True
/// when none is left.
fn set_blocks<'t>(
    ch: &'t Chapter,
    run: &mut Underway,
    cache: &mut Scratch<'t>,
    faces: &impl Faces,
    g: &Geometry,
    image_size: &impl Fn(&str) -> Option<(u32, u32)>,
    out_of_time: &mut dyn FnMut() -> bool,
) -> bool {
    let image_size = |p: &str| image_size(p);
    let at_start = run.at_start;
    while run.next < run.end {
        let bi = run.next;
        let b = &ch.blocks[bi];
        let prev: Option<&Kind> = bi.checked_sub(1).map(|i| &ch.blocks[i].kind);
        let lay = &mut run.lay;
        let body = g.px;
        let em = body as i32;
        let first = at_start && lay.lines.is_empty();
        let r = resolve(b, body, g.width);
        // Side margins: CSS's if given, else the kind's; never squeeze the
        // column below half its width.
        let (def_left, def_right) = if b.kind == Kind::Quote { (em, em) } else { (0, 0) };
        let (mut left, mut right) = (r.left.unwrap_or(def_left).max(0), r.right.unwrap_or(def_right).max(0));
        let indent_of = |default: i32| r.indent.unwrap_or(default);
        let squeeze = |left: &mut i32, right: &mut i32| {
            let excess = *left + *right - g.width / 2;
            if excess > 0 {
                let cut_l = excess * *left / (*left + *right);
                *left -= cut_l;
                *right -= excess - cut_l;
            }
        };
        squeeze(&mut left, &mut right);
        let start = lay.lines.len();
        match &b.kind {
            Kind::Heading(level) => {
                let px = r.px.unwrap_or(match level {
                    1 => body + 8,
                    2 => body + 4,
                    3 => body + 2,
                    _ => body,
                });
                let indent = indent_of(0);
                let left = left.max(-indent);
                set_block(lay, cache, bi, b, block_images(ch, bi), &image_size, faces, g, px, g.width - left - right, indent, left, r.align.unwrap_or(Align::Center));
                if let Some(l) = lay.lines.get_mut(start) {
                    // A heading in parts ("Chapter 1" / its title) stays together.
                    let after_heading = matches!(prev, Some(Kind::Heading(_)));
                    l.gap_before = if first || after_heading { 0 } else { r.gap.unwrap_or(leading(body, g.leading)) };
                    l.page_break_before = *level <= 2 && !matches!(prev, Some(Kind::Heading(_)));
                }
                for l in &mut lay.lines[start..] {
                    l.keep_with_next = true;
                }
                // A little air between a heading and the text after it.
                if let Some(l) = lay.lines.last_mut() {
                    l.height += leading(body, g.leading) / 2;
                }
            }
            Kind::Para | Kind::Quote => {
                let px = r.px.unwrap_or(body);
                let align = r.align.unwrap_or(Align::Justify);
                let after_para = matches!(prev, Some(k) if *k == b.kind);
                // A book that doesn't style its paragraphs gets what a browser
                // would show: no indent, a gap between paragraphs (half a
                // line: the screen is small). One that does gets its CSS, with
                // our book-typography touches.
                let unstyled = b.css.indent.is_none();
                // No indent on the first paragraph after a heading, break or
                // quote (even if the CSS asks for one), and none on centred or
                // right-aligned text; hanging (negative) indents always apply.
                let indent = match indent_of(0) {
                    i if i < 0 => i,
                    _ if !after_para || matches!(align, Align::Center | Align::Right) => 0,
                    i => i,
                };
                let left = left.max(-indent);
                set_block(lay, cache, bi, b, block_images(ch, bi), &image_size, faces, g, px, g.width - left - right, indent, left, align);
                let default_gap = match () {
                    _ if b.css.marker.is_some() => em / 4,
                    _ if unstyled => em / 2,
                    _ if b.kind == Kind::Quote && !after_para => leading(body, g.leading) / 2,
                    _ => 0,
                };
                if let Some(l) = lay.lines.get_mut(start) {
                    l.gap_before = if first { 0 } else if unstyled { r.gap.unwrap_or(0).max(default_gap) } else { r.gap.unwrap_or(default_gap) };
                }
            }
            Kind::Pre => {
                set_block(lay, cache, bi, b, block_images(ch, bi), &image_size, faces, g, r.px.unwrap_or(body), g.width - left - right, 0, left, Align::Left);
                if let Some(l) = lay.lines.get_mut(start) {
                    l.gap_before = if first { 0 } else { r.gap.unwrap_or(0) };
                }
            }
            Kind::Break => fixed_line(lay, bi, Fixed::SceneBreak, Style::default(), faces, g, body, leading(body, g.leading) / 2),
            Kind::Image(path) => match image_size(path) {
                Some((w, h)) => {
                    let w = (w as i32).min(g.width);
                    let pieces = lay.here();
                    lay.lines.push(TLine {
                        block: bi,
                        px: body,
                        ascent: 0,
                        height: h as i32,
                        gap_before: if first { 0 } else { leading(body, g.leading) / 2 },
                        page_break_before: false,
                        keep_with_next: false,
                        pieces,
                        frame: None,
                        rule_above: None,
                        rule_below: None,
                        image: Some((((g.width - w) / 2) as i16, w as u16)),
                    });
                }
                None => fixed_line(lay, bi, Fixed::Illustration, Style { italic: true, ..Style::default() }, faces, g, body, leading(body, g.leading) / 2),
            },
        }
        if b.css.break_before
            && let Some(l) = lay.lines.get_mut(start)
        {
            l.page_break_before = true;
        }
        // A list marker hangs in the margin left of the first line.
        if let (Some(m), Some(l), false) = (b.css.marker.as_deref(), lay.lines.get(start), lay.lines_only) {
            let style = b.spans.first().map_or(Style::default(), |s| Style { family: Default::default(), size: 0, ..s.style });
            let mw = faces.face(style).measure(m, l.px);
            let x = (left - mw - em * 2 / 5).max(0);
            // First on the block's first line: the block's later lines
            // (all after it in the list) move along one.
            lay.pieces.insert(l.pieces.start as usize, Piece { x: x as i16, source: Source::Marker, style });
            lay.lines[start].pieces.end += 1;
            for l in &mut lay.lines[start + 1..] {
                l.pieces.start += 1;
                l.pieces.end += 1;
            }
        }
        // Rules above and below the block, across its text width.
        if start < lay.lines.len() && (b.css.rule_above || b.css.rule_below) {
            let span = Some((left as i16, (g.width - right) as i16));
            let pad = em / 4;
            if b.css.rule_above {
                lay.lines[start].rule_above = span;
                lay.lines[start].gap_before += pad;
            }
            if b.css.rule_below {
                let last = lay.lines.len() - 1;
                lay.lines[last].rule_below = span;
                lay.lines[last].height += pad;
            }
        }
        // A bordered box: edges on every line, padding above and below.
        if let Some(fr) = b.css.frame {
            let w = g.width as f32;
            let x0 = px_round(fr.left.to_px(em as f32, w)).clamp(0, g.width);
            let x1 = (g.width - px_round(fr.right.to_px(em as f32, w))).clamp(x0, g.width);
            let pad = em / 2;
            let n = lay.lines.len();
            for (k, l) in lay.lines[start..].iter_mut().enumerate() {
                let (top, bottom) = (fr.first && k == 0, fr.last && start + k + 1 == n);
                if top {
                    l.gap_before += pad;
                }
                if bottom {
                    l.height += pad;
                }
                l.frame = Some(LineFrame { x0: x0 as i16, x1: x1 as i16, top, bottom, pad: pad as i16 });
            }
        }
        run.next = bi + 1;
        if run.next < run.end && out_of_time() {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn fixed_line(lay: &mut Layout, block: usize, text: Fixed, style: Style, faces: &impl Faces, g: &Geometry, px: u16, gap: i32) {
    let width = g.width;
    let f = faces.face(style);
    let w = f.measure(text.text(), px);
    let start = lay.pieces.len() as u32;
    lay.push_piece(Piece { x: ((width - w) / 2) as i16, source: Source::Fixed(text), style });
    lay.lines.push(TLine {
        block,
        px,
        ascent: f.vertical_metrics(px).0,
        height: leading(px, g.leading),
        gap_before: gap,
        page_break_before: false,
        keep_with_next: false,
        pieces: start..lay.pieces.len() as u32,
        frame: None,
        rule_above: None,
        rule_below: None,
        image: None,
    });
}

/// One style run of a fragment: byte range in the block, style, width.
type Run = (Range<usize>, Style, i32);

/// Part of a word between break opportunities: its style runs (a range of
/// [`Scratch::runs`]), total width, and what joins it to the next fragment.
struct Frag {
    runs: Range<u32>,
    width: i32,
    join: Join,
}

/// Buffers reused by every block of a chapter, so layout allocates little
/// beyond the lines it returns.
#[derive(Default)]
struct Scratch<'t> {
    /// Break points per distinct word: most words repeat many times in a chapter.
    /// Each is a range of `breaks_at` (a list per word would be an
    /// allocation per distinct word: a megabyte, in a long chapter).
    hyph: BTreeMap<&'t str, (u32, u8)>,
    /// Break points (byte offsets in their word) of the words in `hyph`.
    breaks_at: Vec<u8>,
    frags: Vec<Frag>,
    runs: Vec<Run>,
    items: Vec<Item>,
    best: Vec<(i64, usize)>,
    breaks: Vec<crate::text::Break>,
    starts: Vec<usize>,
    /// A line's runs, a word's pieces joined where the line doesn't break
    /// it: (text, style, width, a space follows).
    line_runs: Vec<(Range<usize>, Style, i32, bool)>,
    cuts: Vec<(usize, usize, Join)>,
    /// The block's inline images, sized.
    objs: Vec<Obj>,
}

/// Set one block's text into lines and append them. `\n` forces a break.
#[allow(clippy::too_many_arguments)]
fn set_block<'t>(
    out: &mut Layout,
    sc: &mut Scratch<'t>,
    bi: usize,
    b: &'t Block,
    images: &[InlineImage],
    image_size: &dyn Fn(&str) -> Option<(u32, u32)>,
    faces: &impl Faces,
    g: &Geometry,
    px: u16,
    width: i32,
    indent: i32,
    margin: i32,
    align: Align,
) {
    let mut objs = core::mem::take(&mut sc.objs);
    objs.clear();
    for img in images {
        let style = style_runs(b, img.at..img.at + OBJECT.len_utf8()).next().map_or(Style::default(), |r| r.2);
        if let Some(bx) = inline_box(img, span_px(px, style), width, image_size(&img.path)) {
            objs.push(Obj { at: img.at, b: bx });
        }
    }
    let objs_v = objs;
    let objs: &[Obj] = &objs_v;
    // Spaces and the baseline come from the block's main face (a code
    // listing is all monospace; prose, the regular face).
    let main = b.spans.first().map_or(Style::default(), |s| Style { bold: false, italic: false, ..s.style });
    let regular = faces.face(main);
    let space = regular.measure(" ", span_px(px, main));
    let ascent = regular.vertical_metrics(span_px(px, main)).0;
    // Code is set tighter than prose, as books do (about 1.25 lines).
    let line_h = if b.kind == Kind::Pre { px as i32 * 5 / 4 } else { leading(px, g.leading) };
    let hyph = if g.hyphenate && align == Align::Justify { faces.hyphenator() } else { None };
    let mut offset = 0;
    for (si, seg) in b.text.split('\n').enumerate() {
        let base = offset;
        offset += seg.len() + 1;
        // Wrapped code hangs under its own indentation, two characters in.
        let hang = if b.kind == Kind::Pre {
            let lead = seg.len() - seg.trim_start_matches([' ', '\u{a0}']).len();
            let lead_w = if lead > 0 { range_width(b, base..base + lead, faces, px, objs) } else { 0 };
            (lead_w + 2 * space).min(width / 2)
        } else {
            0
        };
        sc.frags.clear();
        sc.runs.clear();
        if b.kind == Kind::Pre {
            // Keep every space: each fragment runs from a word to the next
            // (leading spaces included), joined without adding any.
            // Long words may also wrap after '/' (paths, URLs) and, failing
            // that, anywhere: code is never cut off at the edge.
            let mut starts = core::mem::take(&mut sc.starts);
            starts.clear();
            starts.extend(words(seg).map(|(st, _)| st));
            for (k, &st) in starts.iter().enumerate() {
                let from = if k == 0 { 0 } else { st };
                let to = starts.get(k + 1).copied().unwrap_or(seg.trim_end().len());
                let cuts = seg[st..to].match_indices('/').map(|(i, _)| st + i + 1).filter(|&c| c < to).chain(core::iter::once(to));
                let mut a = from;
                for c in cuts {
                    pre_pieces(b, base, seg, a..c, faces, px, objs, width - hang, &mut sc.frags, &mut sc.runs);
                    a = c;
                }
            }
            sc.starts = starts;
        }
        for (start, w) in words(seg).filter(|_| b.kind != Kind::Pre) {
            let breaks: &[u8] = match hyph {
                // Never hyphenate code, nor a "word" too long for a line anyway.
                Some(_) if is_mono_at(b, base + start) || w.len() > u8::MAX as usize || (!objs.is_empty() && w.contains(OBJECT)) => &[],
                Some(h) if !w.contains('\u{ad}') => {
                    let at = &mut sc.breaks_at;
                    let &mut (from, n) = sc.hyph.entry(w).or_insert_with(|| {
                        let from = at.len() as u32;
                        at.extend(h.breaks(w).into_iter().map(|i| i as u8));
                        (from, (at.len() - from as usize) as u8)
                    });
                    &sc.breaks_at[from as usize..from as usize + n as usize]
                }
                _ => &[],
            };
            // Lone punctuation stays with its word: no line starts "— word"
            // or ends "« ".
            if closes(w)
                && let Some(f) = sc.frags.last_mut().filter(|f| f.join == Join::Space)
            {
                f.join = Join::NoBreak;
            }
            fragments(b, base + start, w, faces, px, objs, breaks, &mut sc.frags, &mut sc.runs, &mut sc.cuts);
            if opens(w)
                && let Some(f) = sc.frags.last_mut()
            {
                f.join = Join::NoBreak;
            }
        }
        if sc.frags.is_empty() {
            // An empty segment (two <br>s in a row) is a blank line.
            let pieces = out.here();
            out.lines.push(TLine { block: bi, px, ascent, height: line_h, gap_before: 0, page_break_before: false, keep_with_next: false, pieces, frame: None, rule_above: None, rule_below: None, image: None });
            continue;
        }
        sc.items.clear();
        sc.items.extend(sc.frags.iter().map(|f| Item { width: f.width, break_before: false, hard_after: false, join: f.join }));
        let first_indent = if si == 0 { indent } else { 0 };
        break_items_into(&sc.items, space, width - first_indent, width - hang, &mut sc.best, &mut sc.breaks);
        let (frags, runs) = (&sc.frags, &sc.runs);
        let mut line_runs = core::mem::take(&mut sc.line_runs);
        for (li, br) in sc.breaks.iter().enumerate() {
            let x0 = margin + if li == 0 { first_indent } else { hang };
            let avail = width - if li == 0 { first_indent } else { hang };
            let line = &frags[br.items.clone()];
            let last = line.last().expect("lines are never empty");
            let last_style = runs[last.runs.start as usize..last.runs.end as usize].last().map_or(Style::default(), |p| p.1);
            let hyphen_w = if br.hyphen { faces.face(last_style).measure("-", span_px(px, last_style)) } else { 0 };
            // Spaces inside the line: after every fragment that ends a word, but the last.
            let gaps = line[..line.len() - 1].iter().filter(|f| f.join.spaced()).count() as i32;
            // A word cut only at hyphenation points or after dashes the line
            // doesn't break at is one run again, measured whole: its
            // ligatures and kerning hold across the cuts ("dif|fi|cult" has
            // "ﬃ"). Breaking was decided on the pieces' widths; joined, a
            // word is at most a pixel or two narrower.
            line_runs.clear();
            for (k, f) in line.iter().enumerate() {
                let joined = k > 0 && matches!(line[k - 1].join, Join::Hyphen(_) | Join::Dash);
                for (j, (range, style, pw)) in runs[f.runs.start as usize..f.runs.end as usize].iter().enumerate() {
                    if joined
                        && j == 0
                        && objs.is_empty()
                        && let Some(last) = line_runs.last_mut()
                        && last.1 == *style
                        && last.0.end == range.start
                    {
                        last.0.end = range.end;
                        last.2 = faces.face(*style).measure(&b.text[last.0.clone()], span_px(px, *style));
                        continue;
                    }
                    line_runs.push((range.clone(), *style, *pw, false));
                }
                if k + 1 < line.len()
                    && f.join.spaced()
                    && let Some(last) = line_runs.last_mut()
                {
                    last.3 = true;
                }
            }
            let natural: i32 = line_runs.iter().map(|r| r.2).sum::<i32>() + space * gaps + hyphen_w;
            let extra = avail - natural;
            let (start_x, stretch) = match align {
                // Gaps over 1 em look broken (a long word or URL couldn't fit);
                // leave such lines ragged, as printed books do.
                Align::Justify if br.justify && gaps > 0 && space * gaps + extra <= max_gap(px) * gaps => (x0, extra.max(0)),
                Align::Center => (x0 + extra.max(0) / 2, 0),
                Align::Right => (x0 + extra.max(0), 0),
                _ => (x0, 0),
            };
            let first_piece = out.pieces.len() as u32;
            let mut x = start_x;
            let mut gap_i = 0;
            for (range, style, pw, spaced) in &line_runs {
                out.push_piece(Piece { x: x as i16, source: Source::text(range.start, range.end), style: *style });
                x += pw;
                if *spaced {
                    // Spread the stretch over the gaps without rounding drift.
                    let share = stretch * (gap_i + 1) / gaps.max(1) - stretch * gap_i / gaps.max(1);
                    x += space + share;
                    gap_i += 1;
                }
            }
            if br.hyphen {
                out.push_piece(Piece { x: x as i16, source: Source::Fixed(Fixed::Hyphen), style: last_style });
            }
            let pieces = first_piece..out.pieces.len() as u32;
            // Inline images taller than the text make room above or below it.
            let (mut above, mut below) = (ascent, line_h - ascent);
            if !objs.is_empty() {
                for (range, ..) in line_runs.iter() {
                    if let Some(o) = object_at(objs, b, range) {
                        above = above.max(o.b.height - o.b.drop);
                        below = below.max(o.b.drop);
                    }
                }
            }
            out.lines.push(TLine { block: bi, px, ascent: above, height: above + below, gap_before: 0, page_break_before: false, keep_with_next: false, pieces, frame: None, rule_above: None, rule_below: None, image: None });
        }
        sc.line_runs = line_runs;
    }
    sc.objs = objs_v;
}

/// Is the text at byte `at` of the block set in monospace?
fn is_mono_at(b: &Block, at: usize) -> bool {
    let i = b.spans.partition_point(|s| s.start <= at).saturating_sub(1);
    b.spans.get(i).is_some_and(|s| s.style.family == inkfall_epub::css::Family::Mono)
}

/// Preformatted text `seg[r]` as glue-joined fragments, split at character
/// boundaries where a piece is wider than the line.
#[allow(clippy::too_many_arguments)]
fn pre_pieces(b: &Block, base: usize, seg: &str, r: Range<usize>, faces: &impl Faces, px: u16, objs: &[Obj], width: i32, out: &mut Vec<Frag>, runs: &mut Vec<Run>) {
    let mut a = r.start;
    while a < r.end {
        let mut end = r.end;
        if range_width(b, base + a..base + end, faces, px, objs) > width {
            // The longest prefix that fits (at least one character).
            let mut fit = a + seg[a..].chars().next().map_or(1, char::len_utf8);
            for (i, c) in seg[a..r.end].char_indices().skip(1) {
                if range_width(b, base + a..base + a + i + c.len_utf8(), faces, px, objs) > width {
                    break;
                }
                fit = a + i + c.len_utf8();
            }
            end = fit;
        }
        let mut f = measure_range(b, base + a..base + end, faces, px, objs, runs);
        f.join = Join::Glue;
        out.push(f);
        a = end;
    }
}

/// Split the word at `start` (byte offset in the block) into fragments at its
/// break opportunities: hyphenation points, soft hyphens (which are never
/// drawn) and after dashes already in the text. The last fragment joins the
/// next word with a space.
#[allow(clippy::too_many_arguments)]
fn fragments(b: &Block, start: usize, word: &str, faces: &impl Faces, px: u16, objs: &[Obj], breaks: &[u8], out: &mut Vec<Frag>, runs: &mut Vec<Run>, cuts: &mut Vec<(usize, usize, Join)>) {
    const SHY: char = '\u{ad}';
    // Most words have nowhere to break: measure them whole.
    if breaks.is_empty() && !word.contains(['\u{ad}', '-', '—', '–', '/']) {
        out.push(measure_range(b, start..start + word.len(), faces, px, objs, runs));
        return;
    }
    // (cut offset in the word, bytes to skip there, join before the cut)
    cuts.clear();
    if word.contains(SHY) {
        for (i, _) in word.match_indices(SHY) {
            cuts.push((i, SHY.len_utf8(), Join::Hyphen(0)));
        }
    } else {
        cuts.extend(breaks.iter().map(|&i| (i as usize, 0, Join::Hyphen(0))));
    }
    // Break after dashes, and after slashes (URLs, "and/or"), like browsers do.
    for (i, d) in word.match_indices(['-', '—', '–', '/']) {
        let after = i + d.len();
        if i > 0 && after < word.len() {
            cuts.push((after, 0, Join::Dash));
        }
    }
    cuts.sort_unstable_by_key(|c| c.0);
    cuts.dedup_by_key(|c| c.0);

    let mut from = 0;
    for &(at, skip, join) in cuts.iter().chain(core::iter::once(&(word.len(), 0, Join::Space))) {
        if at > from {
            let mut f = measure_range(b, start + from..start + at, faces, px, objs, runs);
            f.join = match join {
                Join::Hyphen(_) => Join::Hyphen(faces.face(runs.last().map_or(Style::default(), |p| p.1)).measure("-", px)),
                j => j,
            };
            out.push(f);
        }
        from = at + skip;
    }
    // A soft hyphen at the very end would leave the word joined to nothing.
    if let Some(f) = out.last_mut() {
        f.join = Join::Space;
    }
}

/// The style runs covering a byte range: (start, end, style) for each.
fn style_runs(b: &Block, r: Range<usize>) -> impl Iterator<Item = (usize, usize, Style)> + '_ {
    // Spans are sorted by start: begin at the one containing r.start.
    let first = b.spans.partition_point(|s| s.start <= r.start).saturating_sub(1);
    b.spans[first..].iter().enumerate().map_while(move |(k, span)| {
        let end = b.spans.get(first + k + 1).map_or(b.text.len(), |n| n.start);
        (span.start < r.end || k == 0).then(|| (span.start.max(r.start), end.min(r.end), span.style))
    }).filter(|(s, e, _)| s < e)
}

/// The style runs of a byte range, each inline image a run of its own:
/// (start, end, style). Only for blocks with inline images.
fn object_runs(b: &Block, r: Range<usize>) -> impl Iterator<Item = (usize, usize, Style)> + '_ {
    style_runs(b, r).flat_map(move |(s, e, style)| {
        let cuts = b.text[s..e].match_indices(OBJECT).flat_map(|(i, o)| [s + i, s + i + o.len()]);
        let mut edges = Vec::with_capacity(4);
        edges.push(s);
        edges.extend(cuts);
        edges.push(e);
        edges.dedup();
        (0..edges.len() - 1).map(move |k| (edges[k], edges[k + 1], style)).collect::<Vec<_>>()
    })
}

/// The inline image a run shows, if it is one.
fn object_at<'a>(objs: &'a [Obj], b: &Block, r: &Range<usize>) -> Option<&'a Obj> {
    if objs.is_empty() || b.text.get(r.clone()) != Some("\u{fffc}") {
        return None;
    }
    objs.iter().find(|o| o.at == r.start)
}

/// Width of one run: an inline image's, or its text's.
fn run_width(b: &Block, r: Range<usize>, style: Style, faces: &impl Faces, px: u16, objs: &[Obj]) -> i32 {
    match object_at(objs, b, &r) {
        Some(o) => o.b.width,
        // An image that couldn't be sized takes no room.
        None if !objs.is_empty() && b.text[r.clone()].contains(OBJECT) => 0,
        None => faces.face(style).measure(&b.text[r], span_px(px, style)),
    }
}

/// Split a byte range into its style runs (appended to `runs`) and measure them.
fn measure_range(b: &Block, r: Range<usize>, faces: &impl Faces, px: u16, objs: &[Obj], runs: &mut Vec<Run>) -> Frag {
    let from = runs.len();
    let mut width = 0;
    if objs.is_empty() {
        // Nearly every block: no inline images, no detour.
        for (s, e, style) in style_runs(b, r) {
            let w = faces.face(style).measure(&b.text[s..e], span_px(px, style));
            runs.push((s..e, style, w));
            width += w;
        }
    } else {
        for (s, e, style) in object_runs(b, r) {
            let w = run_width(b, s..e, style, faces, px, objs);
            runs.push((s..e, style, w));
            width += w;
        }
    }
    Frag { runs: from as u32..runs.len() as u32, width, join: Join::Space }
}

/// Width of a byte range, without keeping its runs.
fn range_width(b: &Block, r: Range<usize>, faces: &impl Faces, px: u16, objs: &[Obj]) -> i32 {
    if objs.is_empty() {
        return style_runs(b, r).map(|(s, e, style)| faces.face(style).measure(&b.text[s..e], span_px(px, style))).sum();
    }
    object_runs(b, r).map(|(s, e, style)| run_width(b, s..e, style, faces, px, objs)).sum()
}

/// Split lines into pages of at most `height` pixels: each page is a range of
/// line indices.
///
/// A paragraph's last line never starts a page alone (a widow) and its
/// first never ends one alone (an orphan): the break moves up a line or two,
/// leaving the page a little short, as printed books do.
pub fn paginate(lines: &[TLine], height: i32) -> Vec<Range<usize>> {
    let first_of_block = |i: usize| i == 0 || lines[i - 1].block != lines[i].block;
    let last_of_block = |i: usize| i + 1 == lines.len() || lines[i + 1].block != lines[i].block;
    let mut pages = Vec::new();
    let mut start = 0;
    let mut y = 0;
    let mut i = 0;
    while i < lines.len() {
        let l = &lines[i];
        let gap = if i == start { 0 } else { l.gap_before };
        let mut need = gap + l.height;
        // Keep headings with at least two lines of what follows.
        if l.keep_with_next {
            need += lines[i + 1..].iter().take_while(|n| n.keep_with_next).map(|n| n.height).sum::<i32>();
            need += lines[i + 1..].iter().skip_while(|n| n.keep_with_next).take(2).map(|n| n.height).sum::<i32>();
        }
        let full = y + need > height && !(i > 0 && lines[i - 1].keep_with_next);
        if i > start && (l.page_break_before || full) {
            let mut at = i;
            if !l.page_break_before {
                if !first_of_block(at) && last_of_block(at) {
                    at -= 1; // widow
                }
                if at > start && first_of_block(at - 1) && !first_of_block(at) {
                    at -= 1; // orphan
                }
                // Not if that empties the page, leaves a heading last on
                // it, or moves an image.
                let ok = at > start && !lines[at - 1].keep_with_next && lines[at..=i].iter().all(|l| l.image.is_none());
                if !ok {
                    at = i;
                }
            }
            pages.push(start..at);
            start = at;
            y = 0;
            i = at;
            continue;
        }
        y += gap + l.height;
        i += 1;
    }
    if start < lines.len() || pages.is_empty() {
        pages.push(start..lines.len());
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::tests::TEST_FONT;

    struct One(Font);
    impl Faces for One {
        fn face(&self, _: Style) -> &Font {
            &self.0
        }
    }

    struct Hyph(Font, crate::hyphen::Hyphenator);
    impl Faces for Hyph {
        fn face(&self, _: Style) -> &Font {
            &self.0
        }
        fn hyphenator(&self) -> Option<&crate::hyphen::Hyphenator> {
            Some(&self.1)
        }
    }

    /// Each line's text, with a trailing "-" where it was hyphenated.
    fn texts(lay: &Layout, ch: &Chapter) -> alloc::vec::Vec<alloc::string::String> {
        lay.lines.iter().map(|l| lay.pieces(l).iter().map(|p| l.text(p, ch)).collect::<alloc::vec::Vec<_>>().join("|")).collect()
    }

    /// Parse a snippet; XML needs one root element, so wrap it in a body.
    /// A chapter styled like a typical novel (indented paragraphs).
    fn chapter(html: &str) -> Chapter {
        let css = inkfall_epub::css::Stylesheet::parse("p { text-indent: 1.5em }");
        Chapter::parse_styled(&alloc::format!("<body>{html}</body>"), "", &css)
    }

    fn faces() -> One {
        One(Font::from_bytes(TEST_FONT).unwrap())
    }

    #[test]
    fn justifies_to_the_column_and_styles_pieces() {
        let f = faces();
        let ch = chapter(&alloc::format!("<p>{}<i>whale</i>, the end.</p>", "word ".repeat(40)));
        let lay = typeset(&ch, &f, &Geometry { width: 300, px: 20, hyphenate: false, leading: NORMAL_LEADING });
        let lines = &lay.lines;
        assert!(lines.len() > 2);
        // A justified middle line ends at the right edge (within rounding).
        let mid = &lines[1];
        let last = lay.pieces(mid).last().unwrap();
        let right = last.x as i32 + f.0.measure(mid.text(last, &ch), 20);
        assert!((298..=300).contains(&right), "right edge {right}");
        // The italic run is its own piece, and the comma after it is not italic.
        let ch = &ch;
        let all: Vec<_> = lines.iter().flat_map(|l| lay.pieces(l).iter().map(move |p| (l.text(p, ch), p.style.italic))).collect();
        assert!(all.contains(&("whale", true)) && all.contains(&(",", false)), "{all:?}");
    }

    #[test]
    fn inline_images_take_room_in_the_line() {
        let f = faces();
        let g = Geometry { width: 300, px: 20, hyphenate: false, leading: NORMAL_LEADING };
        let plain = typeset(&chapter("<p>Let it grow.</p>"), &f, &g);
        // 2ex = 20 px wide; 6ex = 60 px tall, 1ex = 10 px of it below the baseline.
        let ch = chapter(r#"<p>Let <img src="a.svg" style="width: 2ex; height: 6ex; vertical-align: -1ex"/> grow.</p>"#);
        let lay = typeset(&ch, &f, &g);
        let (l, p0) = (&lay.lines[0], &plain.lines[0]);
        let pieces = lay.pieces(l);
        let img = pieces.iter().find(|p| l.text(p, &ch) == "\u{fffc}").expect("the image is a piece");
        let after = pieces.iter().find(|p| l.text(p, &ch) == "grow.").unwrap();
        let space = f.0.measure(" ", 20);
        assert_eq!(after.x - img.x, (20 + space) as i16);
        assert_eq!(l.ascent, 50.max(p0.ascent));
        assert_eq!(l.height, l.ascent + 10.max(p0.height - p0.ascent));
        // Lines without images are untouched, and an image needing no more
        // room than the text leaves the line as it was.
        let small = chapter(r#"<p>Let <img src="a.svg" style="width: 1ex; height: 1ex"/> grow.</p>"#);
        let s = typeset(&small, &f, &g);
        assert_eq!((s.lines[0].ascent, s.lines[0].height), (p0.ascent, p0.height));
        // With no CSS size, the image's own size (as given) is used.
        let own = chapter(r#"<p>Let it <img src="b.png"/> grow.</p>"#);
        let o = typeset_with_images(&own, &f, &g, |_| Some((40, 30)));
        assert_eq!(o.lines[0].ascent, 30.max(p0.ascent));
        let none = typeset(&own, &f, &g);
        assert_eq!((none.lines[0].ascent, none.lines[0].height), (p0.ascent, p0.height), "unsized: no room");
    }

    #[test]
    fn headings_center_break_pages_and_skip_indent() {
        let f = faces();
        let ch = chapter("<p>Before.</p><p>Second para.</p><h2>CHAPTER 2</h2><p>After.</p><hr/><p>Scene.</p>");
        let lay = typeset(&ch, &f, &Geometry { width: 400, px: 20, hyphenate: false, leading: NORMAL_LEADING });
        let lines = &lay.lines;
        let first_x = |block: usize| lay.pieces(lines.iter().find(|l| l.block == block).unwrap())[0].x;
        assert_eq!(first_x(0), 0, "first paragraph: no indent");
        assert_eq!(first_x(1), 30, "following paragraph: the CSS indent");
        assert!(first_x(2) > 100, "heading is centred");
        assert_eq!(first_x(3), 0, "no indent after a heading");
        assert_eq!(first_x(5), 0, "no indent after a scene break");
        let pages = paginate(lines, 700);
        assert_eq!(pages.len(), 2, "chapter heading starts a page");
        assert_eq!(lines[pages[1].start].block, 2);
    }

    #[test]
    fn follows_book_css() {
        let f = faces();
        let css = inkfall_epub::css::Stylesheet::parse(
            ".hang { text-indent: -2em; margin-left: 2em } .r { text-align: right } .c { text-align: center; text-indent: 3em }
             .big { font-size: 150%; margin-top: 1em } .brk { page-break-before: always } p { text-indent: 1em }",
        );
        let html = "<body><p>Lead.</p><p>Second.</p><p class='hang'>Hanging indent paragraph that wraps onto more lines than one.</p>\
                    <p class='r'>Right.</p><p class='c'>Centred.</p><p class='big'>Big.</p><p class='brk'>New page.</p></body>";
        let ch = Chapter::parse_styled(html, "", &css);
        let lay = typeset(&ch, &f, &Geometry { width: 400, px: 20, hyphenate: false, leading: NORMAL_LEADING });
        let lines = &lay.lines;
        let of = |block: usize| lines.iter().filter(move |l| l.block == block);
        let x = |block: usize, n: usize| lay.pieces(of(block).nth(n).unwrap())[0].x as i32;
        assert_eq!(x(0, 0), 0, "no indent after the start, even with CSS asking");
        assert_eq!(x(1, 0), 20, "CSS 1em indent replaces the default 1.5em");
        assert_eq!((x(2, 0), x(2, 1)), (0, 40), "hanging indent");
        let right = of(3).next().unwrap();
        let end = lay.pieces(right)[0].x as i32 + f.face(Style::default()).measure("Right.", 20);
        assert!((396..=400).contains(&end), "right-aligned ends at the margin: {end}");
        assert!(x(4, 0) > 150, "centred, and centred text gets no indent");
        let big = of(5).next().unwrap();
        assert_eq!((big.px, big.gap_before), (30, 30), "150% of 20px; 1em at that size");
        assert!(of(6).next().unwrap().page_break_before);
    }

    #[test]
    fn technical_book_layout() {
        let f = faces();
        let css = inkfall_epub::css::Stylesheet::parse(".sb { border: 1px solid; padding: 1em }");
        let html = "<body><p>Plain one.</p><p>Plain two.</p>\
                    <pre>a   b\n    indented</pre>\
                    <pre>/very/long/path/that/cannot/possibly/fit/on/one/line/of/text</pre>\
                    <ul><li>Item</li></ul><div class='sb'><p>Boxed text.</p><p>More.</p></div></body>";
        let ch = Chapter::parse_styled(html, "", &css);
        let g = Geometry { width: 300, px: 20, hyphenate: false, leading: NORMAL_LEADING };
        let lay = typeset(&ch, &f, &g);
        let lines = &lay.lines;
        let of = |b: usize| lines.iter().filter(move |l| l.block == b);
        // Unstyled paragraphs: no indent, a gap.
        let p2 = of(1).next().unwrap();
        assert_eq!((lay.pieces(p2)[0].x, p2.gap_before), (0, 10));
        // Preformatted: spaces kept (pieces start where the text says).
        let pre = of(2).next().unwrap();
        let sp = f.face(Style::default()).measure(" ", span_px(pre.px, ch.blocks[2].spans[0].style));
        assert_eq!(lay.pieces(pre)[1].x as i32 - lay.pieces(pre)[0].x as i32, f.face(Style::default()).measure("a   ", span_px(pre.px, ch.blocks[2].spans[0].style)));
        assert_eq!(lay.pieces(of(2).nth(1).unwrap())[0].x as i32, 0, "indent is part of the first piece");
        assert!(sp > 0);
        // A word longer than the line wraps instead of running off.
        let long: alloc::vec::Vec<_> = of(3).collect();
        assert!(long.len() > 1);
        for l in &long {
            let last = lay.pieces(l).last().unwrap();
            let w = f.face(last.style).measure(l.text(last, &ch), span_px(l.px, last.style));
            assert!(last.x as i32 + w <= 300, "fits: {}", l.text(last, &ch));
        }
        // List item: a marker piece left of the text.
        let li = of(4).next().unwrap();
        assert_eq!(lay.pieces(li)[0].source, Source::Marker);
        assert!(lay.pieces(li)[0].x < lay.pieces(li)[1].x);
        // Box: edges on its lines, opened on the first and closed on the last.
        let boxed: alloc::vec::Vec<_> = lines.iter().filter(|l| l.frame.is_some()).collect();
        assert_eq!(boxed.len(), 2);
        assert!(boxed[0].frame.unwrap().top && boxed[1].frame.unwrap().bottom);
        assert!(boxed[0].frame.unwrap().x0 < lay.pieces(boxed[0])[0].x, "text inside the frame");
    }

    #[test]
    fn lines_alone_paginate_the_same() {
        let f = Hyph(Font::from_bytes(TEST_FONT).unwrap(), crate::hyphen::Hyphenator::english());
        let css = inkfall_epub::css::Stylesheet::parse(".sb { border: 1px solid; padding: 1em }");
        let html = alloc::format!(
            "<body><h1>Title</h1>{}<ul><li>Item one</li><li>Item two</li></ul><hr/><div class='sb'><p>Boxed.</p></div><pre>code   here</pre><img src='x.png'/></body>",
            "<p>Considerable navigational uncertainty regarding extraordinary circumstances.</p>".repeat(30)
        );
        let ch = Chapter::parse_styled(&html, "", &css);
        let g = Geometry { width: 300, px: 20, hyphenate: true, leading: NORMAL_LEADING };
        let full = typeset(&ch, &f, &g);
        let alone = typeset_lines(&ch, &f, &g, |_| None);
        assert!(!full.pieces.is_empty());
        assert_eq!(alone.len(), full.lines.len());
        let strip = |l: &TLine| TLine { pieces: 0..0, ..l.clone() };
        assert!(full.lines.iter().zip(&alone).all(|(a, b)| strip(a) == *b), "the same lines, without pieces");
        assert_eq!(paginate(&full.lines, 300), paginate(&alone, 300));
    }

    #[test]
    fn code_is_never_hyphenated() {
        let f = Hyph(Font::from_bytes(TEST_FONT).unwrap(), crate::hyphen::Hyphenator::english());
        let ch = Chapter::parse("<body><p>Set the <code>configuration</code> configuration configuration configuration value now please.</p></body>", "");
        for width in 120..260 {
            let lay = typeset(&ch, &f, &Geometry { width, px: 20, hyphenate: true, leading: NORMAL_LEADING });
            let lines = &lay.lines;
            for l in lines {
                if let Some(Piece { source: Source::Fixed(Fixed::Hyphen), .. }) = lay.pieces(l).last() {
                    let before = &lay.pieces(l)[lay.pieces(l).len() - 2];
                    assert_ne!(before.style.family, inkfall_epub::css::Family::Mono, "hyphenated code at width {width}");
                }
            }
        }
    }

    #[test]
    fn pages_fill_and_keep_headings_with_text() {
        let f = faces();
        let html = alloc::format!("{}<h3>Section</h3><p>Text after the heading.</p>", "<p>Line.</p>".repeat(20));
        let lay = typeset(&chapter(&html), &f, &Geometry { width: 400, px: 20, hyphenate: false, leading: NORMAL_LEADING });
        let lines = &lay.lines;
        let h = lines[0].height;
        // Room for exactly 21 lines: the heading would be last on page 1, so it moves.
        let pages = paginate(lines, h * 21 + 5);
        assert_eq!(lines[pages[1].start].block, 20, "heading moved to the next page");
        assert!(pages.iter().all(|p| !p.is_empty()));
        assert_eq!(paginate(&[], 100), alloc::vec![0..0], "empty chapter still has a page");
    }

    /// Lines of blocks with these line counts, each 10 px high.
    fn blocks(counts: &[usize]) -> Vec<TLine> {
        let line = |block| TLine { block, px: 10, ascent: 8, height: 10, gap_before: 0, page_break_before: false, keep_with_next: false, pieces: 0..0, frame: None, rule_above: None, rule_below: None, image: None };
        counts.iter().enumerate().flat_map(|(b, &n)| core::iter::repeat_n(b, n).map(line)).collect()
    }

    #[test]
    fn no_widows_or_orphans() {
        // Five lines a page.
        let pages = |counts: &[usize]| paginate(&blocks(counts), 50);
        // 4 + 2: the 2-line paragraph would split 1/1; it moves whole.
        assert_eq!(pages(&[4, 2]), [0..4, 4..6]);
        // 4 + 3: its first line alone at the bottom: moves too.
        assert_eq!(pages(&[4, 3]), [0..4, 4..7]);
        // 2 + 4: 3|1 would widow the second; it splits 2|2.
        assert_eq!(pages(&[2, 4]), [0..4, 4..6]);
        // A long paragraph breaks normally, leaving two lines each side.
        assert_eq!(pages(&[10]), [0..5, 5..10]);
        // 6 lines: 5|1 would widow; 4|2 instead.
        assert_eq!(pages(&[6]), [0..4, 4..6]);
        // One-line paragraphs: nothing to keep together.
        assert_eq!(pages(&[1; 7]), [0..5, 5..7]);
        // Never an empty page, even if one paragraph fills it.
        assert_eq!(pages(&[2, 2, 2]).len(), 2);
        let tall = blocks(&[1, 1]);
        assert_eq!(paginate(&tall, 5), [0..1, 1..2], "a line taller than the page");
    }

    #[test]
    fn lone_punctuation_stays_with_its_word() {
        let f = faces();
        let w = f.0.measure("x", 20);
        let space = f.0.measure(" ", 20);
        // At every width, no line starts with "—" or "!" and none ends "«".
        for width in (20..60).map(|k| k * (w + space) / 2) {
            let ch = chapter("<p>He said — slowly — that the whale was gone ! And then « again » he said it, … twice.</p>");
            let lay = typeset(&ch, &f, &Geometry { width, px: 20, hyphenate: false, leading: NORMAL_LEADING });
            for t in texts(&lay, &ch) {
                let first = t.split('|').next().unwrap().trim_start();
                assert!(!first.starts_with(['—', '!', '»', '…']), "width {width}: line starts {t:?}");
                assert!(!t.trim_end().ends_with('«'), "width {width}: line ends {t:?}");
            }
        }
    }

    #[test]
    fn hopelessly_loose_lines_stay_ragged() {
        let f = faces();
        // "and formats:" then a word too long to join them: justifying would
        // leave a huge gap, so the line is set ragged instead.
        let ch = chapter("<p>Other information and formats: www.gutenberg.org/ebooks/2701/extra/long/path</p>");
        let lay = typeset(&ch, &f, &Geometry { width: 400, px: 20, hyphenate: false, leading: NORMAL_LEADING });
        let lines = &lay.lines;
        let space = f.0.measure(" ", 20);
        let first = &lines[0];
        let gaps: Vec<i32> = lay.pieces(first).windows(2).map(|w| w[1].x as i32 - w[0].x as i32 - f.0.measure(first.text(&w[0], &ch), 20)).collect();
        assert!(gaps.iter().all(|&g| g == space), "{gaps:?}");
    }

    #[test]
    fn hyphenates_justified_text() {
        let f = Hyph(Font::from_bytes(TEST_FONT).unwrap(), crate::hyphen::Hyphenator::english());
        let html = "<p>The circumnavigation of extraordinary oceans demonstrated unquestionable determination, \
                    notwithstanding considerable uncertainty regarding navigational responsibilities.</p>";
        let ch = chapter(html);
        let on = typeset(&ch, &f, &Geometry { width: 260, px: 20, hyphenate: true, leading: NORMAL_LEADING });
        let t = texts(&on, &ch);
        let hyphenated: alloc::vec::Vec<_> = t.iter().filter(|l| l.ends_with("|-")).collect();
        assert!(!hyphenated.is_empty(), "{t:#?}");
        // Every line except the last fills the column: hyphenation evens the spacing.
        let off = typeset(&ch, &f, &Geometry { width: 260, px: 20, hyphenate: false, leading: NORMAL_LEADING });
        assert!(texts(&off, &ch).iter().all(|l| !l.ends_with("|-")), "no hyphens when off");
        // Headings are never hyphenated (they are centred, not justified).
        let h = chapter("<h1>Circumnavigational responsibilities</h1>");
        let ht = texts(&typeset(&h, &f, &Geometry { width: 200, px: 20, hyphenate: true, leading: NORMAL_LEADING }), &h);
        assert!(ht.iter().all(|l| !l.ends_with("|-")), "{ht:?}");
    }

    #[test]
    fn soft_hyphens_and_dashes_break_without_drawing_extra() {
        let f = faces();
        let ch = chapter("<p>aaaa bbbb cccc whale\u{ad}bone sperm-whale ddd&#8212;eee</p>");
        // Narrow enough that every break opportunity is needed.
        let lay = typeset(&ch, &f, &Geometry { width: 60, px: 20, hyphenate: false, leading: NORMAL_LEADING });
        let t = texts(&lay, &ch).join(" / ");
        assert!(!t.contains('\u{ad}'), "soft hyphens are never drawn: {t}");
        assert!(t.contains("whale|-"), "a soft hyphen breaks with a visible hyphen: {t}");
        assert!(t.contains("sperm-") && !t.contains("sperm-|-"), "an existing hyphen breaks without another: {t}");
    }

    #[test]
    fn words_unbroken_at_hyphenation_points_keep_their_ligatures() {
        // "dif-fi-cult" may break inside "ffi": unbroken, the word is one
        // piece, drawn and measured whole (ﬃ, 9 px, not f + ﬁ, 4 + 6).
        let font = Font::from_bytes(&crate::bitfont::tests::with_ligatures().encode()).unwrap();
        let f = Hyph(font, crate::hyphen::Hyphenator::english());
        assert!(f.1.breaks("difficult").contains(&3), "dif-ficult: a break inside ffi");
        let ch = chapter("<p>difficult difficult</p>");
        let wide = typeset(&ch, &f, &Geometry { width: 400, px: 24, hyphenate: true, leading: NORMAL_LEADING });
        assert_eq!(texts(&wide, &ch), ["difficult|difficult"]);
        let ps = wide.pieces(&wide.lines[0]);
        let space = f.0.measure(" ", 24);
        assert_eq!(ps[1].x - ps[0].x, (f.0.measure("difficult", 24) + space) as i16, "measured whole");
        assert!(f.0.measure("difficult", 24) < f.0.measure("dif", 24) + f.0.measure("ficult", 24), "the ligature is narrower");
        // Broken there, each part is its own piece on its own line.
        let w = f.0.measure("difficult", 24) - 1;
        let narrow = typeset(&ch, &f, &Geometry { width: w, px: 24, hyphenate: true, leading: NORMAL_LEADING });
        let t = texts(&narrow, &ch);
        assert!(t.iter().any(|l| l.ends_with("|-")), "{t:?}");
        assert!(t.iter().all(|l| !l.contains("|f")), "pieces on a line are joined: {t:?}");
    }

    #[test]
    fn line_breaks_and_quotes() {
        let f = faces();
        let ch = chapter("<blockquote><p>one<br/>two</p></blockquote>");
        let lay = typeset(&ch, &f, &Geometry { width: 400, px: 20, hyphenate: false, leading: NORMAL_LEADING });
        let lines = &lay.lines;
        assert_eq!(lines.len(), 2);
        assert_eq!(lay.pieces(&lines[0])[0].x, 20, "quotes are inset by 1em");
        assert_eq!(lines[1].text(&lay.pieces(&lines[1])[0], &ch), "two");
    }
}


