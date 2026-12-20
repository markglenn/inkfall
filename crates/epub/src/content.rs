//! Chapter XHTML to styled text blocks: what an e-reader needs from HTML.
//!
//! Supported: paragraphs and other block elements, headings, block quotes,
//! list items, preformatted text, line breaks, scene breaks (`<hr>`), images
//! (as blocks of their own, or inline in the text: see [`InlineImage`]),
//! inline bold/italic/small caps (lowercase as
//! smaller capitals), and the CSS
//! subset in [`crate::css`] (alignment, indents, margins, font style and size,
//! `display: none`, page breaks). Element ids are recorded so
//! table-of-contents links (`chapter.xhtml#id`) can find their block.

use alloc::borrow::Cow;
use alloc::{rc::Rc, string::String, vec::Vec};

use crate::{
    css::{Decls, Display, Element, Family, Len, Stylesheet, TextAlign},
    xml::{self, Event, Reader},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub small_caps: bool,
    pub family: Family,
    /// Size relative to the block's, in percent; 0 means the same.
    pub size: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Para,
    /// `<h1>`..`<h6>`.
    Heading(u8),
    /// Inside a `<blockquote>`.
    Quote,
    /// `<pre>`: whitespace and line breaks kept.
    Pre,
    /// `<hr>`: a scene break.
    Break,
    /// `<img>`: archive-relative source path (drawn as a placeholder for now).
    Image(String),
}

/// Stands in a block's text for an inline image (U+FFFC, the object
/// replacement character); [`Chapter::inline_images`] says which.
pub const OBJECT: char = '\u{fffc}';

/// An image set in the text like a word: bytes `at..at + 3` of block
/// `block`'s text are an [`OBJECT`]. An `<img>` is inline when CSS sizes it
/// in `em` or `ex` (as MathJax does, so equations sit in the line) or when
/// text comes before it in its block; otherwise it is a block of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct InlineImage {
    pub block: usize,
    pub at: usize,
    /// Archive path.
    pub path: String,
    /// CSS `width` and `height`; with neither, the image's own size.
    pub width: Option<Len>,
    pub height: Option<Len>,
    /// CSS `vertical-align`: raised above the baseline (negative lowers).
    pub valign: Option<Len>,
}

/// A run of text in one style: `text[start..]` up to the next span.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: usize,
    pub style: Style,
}

/// A side margin summed over nested blocks: `em` ems plus `pct` percent of the
/// column. `set` is false when no CSS gave one (the typesetter's default applies).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Margin {
    pub em: f32,
    pub pct: f32,
    pub set: bool,
}

impl Margin {
    fn add(self, l: Option<Len>) -> Self {
        match l {
            Some(Len::Em(e)) => Margin { em: self.em + e, set: true, ..self },
            Some(Len::Pct(p)) => Margin { pct: self.pct + p, set: true, ..self },
            Some(Len::Auto) => Margin { set: true, ..self },
            None => self,
        }
    }

    pub fn to_px(self, px: f32, width: f32) -> f32 {
        self.em * px + self.pct / 100.0 * width
    }
}

/// What CSS says about a block's layout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlockStyle {
    pub align: Option<TextAlign>,
    /// First-line indent; negative for a hanging indent.
    pub indent: Option<Len>,
    pub margin_left: Margin,
    pub margin_right: Margin,
    pub margin_top: Option<Len>,
    pub margin_bottom: Option<Len>,
    /// Font size relative to the body text, if CSS set one.
    pub font_size: Option<f32>,
    /// Start a new page before this block.
    pub break_before: bool,
    /// List marker ("•", "3.") drawn in the margin before the first line.
    pub marker: Option<String>,
    /// Inside a bordered box (outermost only).
    pub frame: Option<FrameBox>,
    /// Draw a horizontal rule above the first line / below the last.
    pub rule_above: bool,
    pub rule_below: bool,
}

/// A bordered box (`border` in CSS) around a run of blocks: where its edges
/// go, and whether this block opens or closes it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameBox {
    pub left: Margin,
    pub right: Margin,
    pub first: bool,
    pub last: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub kind: Kind,
    /// Text with whitespace collapsed; `\n` marks a forced line break (`<br>`).
    pub text: String,
    /// Style changes, in order; the first starts at 0.
    pub spans: Vec<Span>,
    /// Shared between blocks with the same style (most of a chapter's
    /// paragraphs): 8 bytes a block instead of 112.
    pub css: Rc<BlockStyle>,
}

impl Block {
    /// (text, style) runs.
    pub fn runs(&self) -> impl Iterator<Item = (&str, Style)> {
        self.spans.iter().enumerate().map(|(i, s)| {
            let end = self.spans.get(i + 1).map_or(self.text.len(), |n| n.start);
            (&self.text[s.start..end], s.style)
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chapter {
    pub blocks: Vec<Block>,
    /// Element id -> index of the block it starts in.
    pub anchors: Vec<(String, usize)>,
    /// For each anchor, in the same order: the element's extent and kind.
    pub anchor_info: Vec<AnchorInfo>,
    /// Links within the book, in order (links out of it are left out: they
    /// can't be followed here).
    pub links: Vec<Link>,
    /// Images set in the text, by block then position.
    pub inline_images: Vec<InlineImage>,
}

/// What's known of an element with an id, besides where it starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnchorInfo {
    /// The block after its last one.
    pub end: usize,
    /// Marked as a note (`epub:type` footnote, endnote, rearnote or note;
    /// `role` doc-footnote or doc-endnote).
    pub note: bool,
}

/// A link: bytes `start..end` of block `block`'s text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub block: usize,
    pub start: usize,
    pub end: usize,
    /// The document it points to (archive path); `None` for this one.
    pub path: Option<String>,
    pub fragment: Option<String>,
    /// Marked as a note reference (`epub:type="noteref"`, `role="doc-noteref"`).
    pub noteref: bool,
}

/// Archive paths of the stylesheets a document links to, in order.
pub fn stylesheet_links(xhtml: &str, dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    for ev in Reader::new(xhtml) {
        match ev {
            Event::Start { name, attrs } if name.eq_ignore_ascii_case("link") => {
                let rel = xml::attr(&attrs, "rel").unwrap_or("");
                if rel.to_ascii_lowercase().split_whitespace().any(|r| r == "stylesheet")
                    && let Some(href) = xml::attr(&attrs, "href")
                {
                    out.push(crate::path::resolve(dir, href).0);
                }
            }
            Event::Start { name, .. } if name.eq_ignore_ascii_case("body") => break,
            _ => {}
        }
    }
    out
}

impl Chapter {
    pub fn anchor(&self, id: &str) -> Option<usize> {
        self.anchors.iter().find(|(a, _)| a == id).map(|a| a.1)
    }

    /// The blocks the element with id `id` spans, and whether it's marked as
    /// a note.
    pub fn anchor_extent(&self, id: &str) -> Option<(core::ops::Range<usize>, bool)> {
        let i = self.anchors.iter().position(|(a, _)| a == id)?;
        let start = self.anchors[i].1;
        let info = self.anchor_info.get(i).copied().unwrap_or_default();
        Some((start..info.end.max(start + 1).min(self.blocks.len().max(start + 1)), info.note))
    }

    /// Parse an XHTML document with no external stylesheets. `dir` is its
    /// directory in the archive, for resolving image paths.
    pub fn parse(xhtml: &str, dir: &str) -> Self {
        Self::parse_styled(xhtml, dir, &Stylesheet::default())
    }

    /// Parse with `sheet` (the linked stylesheets, combined); `<style>`
    /// elements in the document are added after it.
    pub fn parse_styled(xhtml: &str, dir: &str, sheet: &Stylesheet) -> Self {
        let mut p = Parser { sheet: alloc::borrow::Cow::Borrowed(sheet), ..Parser::default() };
        for ev in Reader::new(xhtml) {
            p.feed(ev, dir);
        }
        p.finish()
    }
}

/// How many XML events [`ChapterParse::step`] reads between asking whether
/// its time is up: a few microseconds' worth.
const EVENTS_PER_CHECK: usize = 64;

/// A chapter being parsed a piece at a time, so a long one doesn't hold up
/// a slow machine (background layout). Gives exactly what
/// [`Chapter::parse_styled`] does: the same parser, fed the same events.
pub struct ChapterParse {
    /// Borrows `xhtml` and `sheet`, as `'static`: declared before them, so
    /// it's dropped first. `None` once finished.
    state: Option<(Reader<'static>, Parser<'static, 'static>)>,
    /// Never changed or dropped while `state` borrows it (a `String` that
    /// moves keeps its bytes where they are).
    #[allow(dead_code)]
    xhtml: String,
    dir: String,
    /// Likewise: `Rc` contents never move.
    #[allow(dead_code)]
    sheet: Rc<Stylesheet>,
}

impl ChapterParse {
    pub fn new(xhtml: String, dir: String, sheet: Rc<Stylesheet>) -> Self {
        // SAFETY: both point into heap memory owned by the value returned
        // (the string's bytes, the `Rc`'s contents), which neither moves
        // nor is freed before `state` is dropped (see the field order), and
        // nothing borrowed leaves this type: `finish` returns an owned
        // `Chapter`.
        let text: &'static str = unsafe { &*(xhtml.as_str() as *const str) };
        let sh: &'static Stylesheet = unsafe { &*(&*sheet as *const Stylesheet) };
        let parser = Parser { sheet: alloc::borrow::Cow::Borrowed(sh), ..Parser::default() };
        Self { state: Some((Reader::new(text), parser)), xhtml, dir, sheet }
    }

    /// Parse until done or `out_of_time` (asked every few dozen events).
    /// True when the whole document has been read.
    pub fn step(&mut self, out_of_time: &mut dyn FnMut() -> bool) -> bool {
        let Some((reader, parser)) = self.state.as_mut() else { return true };
        loop {
            for _ in 0..EVENTS_PER_CHECK {
                match reader.next() {
                    Some(ev) => parser.feed(ev, &self.dir),
                    None => return true,
                }
            }
            if out_of_time() {
                return false;
            }
        }
    }

    /// The chapter, parsing whatever is left first.
    pub fn finish(mut self) -> Chapter {
        let Some((mut reader, mut parser)) = self.state.take() else { return Chapter::default() };
        for ev in reader.by_ref() {
            parser.feed(ev, &self.dir);
        }
        drop(reader);
        parser.finish()
    }
}

impl<'x> Parser<'_, 'x> {
    /// One XML event.
    fn feed(&mut self, ev: Event<'x>, dir: &str) {
        let p = self;
        match ev {
            Event::Start { name, attrs } => {
                if p.skip == 0
                    && let Some(id) = xml::attr(&attrs, "id")
                {
                    let note = xml::attr(&attrs, "type").is_some_and(|t| t.split_whitespace().any(|t| matches!(t, "footnote" | "endnote" | "rearnote" | "note")))
                        || xml::attr(&attrs, "role").is_some_and(|r| matches!(r, "doc-footnote" | "doc-endnote"));
                    p.pending_anchor = Some(p.out.anchors.len());
                    p.out.anchors.push((String::from(id), p.out.blocks.len()));
                    p.out.anchor_info.push(AnchorInfo { end: p.out.blocks.len() + 1, note });
                }
                p.start(lower(name), &attrs, dir);
            }
            Event::End { name } => p.end(&lower(name)),
            Event::Text(t) if p.in_style => p.style_text.push_str(t),
            Event::Text(t) if p.skip == 0 => p.text(&xml::unescape_cow(t)),
            Event::Text(_) => {}
        }
    }

    /// The chapter, after the last event.
    fn finish(mut self) -> Chapter {
        let p = &mut self;
        p.flush();
        // Anchors past the last block (e.g. on an empty trailing div) point at it.
        let last = p.out.blocks.len().saturating_sub(1);
        for (a, info) in p.out.anchors.iter_mut().zip(&mut p.out.anchor_info) {
            a.1 = a.1.min(last);
            info.end = info.end.clamp(a.1 + 1, last + 1);
        }
        // No spare capacity: the chapter is kept while it's read.
        let mut out = core::mem::take(&mut p.out);
        out.blocks.shrink_to_fit();
        out.anchors.shrink_to_fit();
        out.anchor_info.shrink_to_fit();
        out.links.shrink_to_fit();
        out.inline_images.shrink_to_fit();
        out
    }
}

/// An element name in lower case, borrowed when it already is (XHTML's are).
fn lower(name: &str) -> Cow<'_, str> {
    if name.bytes().any(|b| b.is_ascii_uppercase()) { Cow::Owned(name.to_ascii_lowercase()) } else { Cow::Borrowed(name) }
}

/// Inherited style of an open element.
#[derive(Clone, Copy, Debug, Default)]
struct Inherited {
    align: Option<TextAlign>,
    indent: Option<Len>,
    style: Style,
    font_size: Option<f32>,
    margin_left: Margin,
    margin_right: Margin,
    /// Keep line breaks and spaces (`<pre>`, `white-space: pre`).
    pre: bool,
}

struct Frame<'x> {
    elem: Element<'x>,
    inh: Inherited,
    decls: Decls,
    block: bool,
    /// List items seen so far (for `<ol>` numbers).
    items: u32,
    /// The anchor this element's id made, if any.
    anchor: Option<usize>,
}

/// An inline image of the block being read: (byte offset, path, width,
/// height, vertical-align).
type PendingImage = (usize, String, Option<Len>, Option<Len>, Option<Len>);

/// A link being read: where it starts in the text, and its target.
struct OpenLink {
    start: usize,
    path: Option<String>,
    fragment: Option<String>,
    noteref: bool,
    /// Stack depth of its `<a>`.
    depth: usize,
}

#[derive(Default)]
struct Parser<'s, 'x> {
    out: Chapter,
    /// The linked stylesheets; copied only if the document adds `<style>`.
    sheet: alloc::borrow::Cow<'s, Stylesheet>,
    stack: Vec<Frame<'x>>,
    /// Depth inside elements whose text isn't shown (head, script, display:none).
    skip: u32,
    in_style: bool,
    /// `skip` depth of the open `<style>`.
    style_depth: u32,
    style_text: String,
    text: String,
    spans: Vec<Span>,
    space: bool,
    /// Vertical margins and page breaks waiting for the next block.
    pending_top: Option<Len>,
    pending_break: bool,
    /// Bottom margin of the block that just ended.
    last_bottom: Option<Len>,
    /// The current block has text set in `pre` mode.
    block_pre: bool,
    /// Marker for the next block (the first in a list item).
    pending_marker: Option<String>,
    /// Styles of recent blocks, for the next to share if it's the same.
    recent: Vec<Rc<BlockStyle>>,
    /// The open bordered box: edges, stack depth of its element, and whether
    /// no block has been emitted in it yet.
    frame: Option<(Margin, Margin, usize, bool)>,
    /// The anchor the element starting now made.
    pending_anchor: Option<usize>,
    /// The `<a>` open, if it links within the book.
    link: Option<OpenLink>,
    /// Links in the block being built, each with where it ends.
    block_links: Vec<(OpenLink, usize)>,
    /// Inline images in the block being read (their block not yet known).
    block_images: Vec<PendingImage>,
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div" | "section" | "article" | "header" | "footer" | "aside" | "nav" | "main" | "figure" | "figcaption"
            | "blockquote" | "li" | "ul" | "ol" | "dl" | "dt" | "dd" | "pre" | "address" | "center" | "table" | "tr"
            | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "body"
    )
}

/// Built-in defaults per tag, applied before the book's CSS.
fn user_agent(tag: &str) -> Decls {
    let mut d = Decls::default();
    match tag {
        "i" | "em" | "cite" | "var" | "dfn" => d.italic = Some(true),
        "b" | "strong" | "th" => d.bold = Some(true),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            d.bold = Some(true);
            d.text_align = Some(TextAlign::Center);
            d.font_size = Some(match tag {
                "h1" => 4.0 / 3.0,
                "h2" => 7.0 / 6.0,
                "h3" => 13.0 / 12.0,
                _ => 1.0,
            });
        }
        "center" => d.text_align = Some(TextAlign::Center),
        "blockquote" => d.margin = [None, Some(Len::Em(1.0)), None, Some(Len::Em(1.0))],
        "pre" => {
            d.text_align = Some(TextAlign::Left);
            d.pre = Some(true);
            d.family = Some(Family::Mono);
            d.font_size = Some(0.85);
        }
        "code" | "kbd" | "samp" | "tt" => {
            d.family = Some(Family::Mono);
            d.font_size = Some(0.85);
        }
        "ul" | "ol" => d.margin[3] = Some(Len::Em(1.5)),
        "li" => d.display = Some(Display::ListItem),
        _ => {}
    }
    d
}

impl<'x> Parser<'_, 'x> {
    fn top(&self) -> Inherited {
        self.stack.last().map_or_else(Inherited::default, |f| f.inh)
    }

    fn has(&self, tags: &[&str]) -> Option<&str> {
        self.stack.iter().rev().map(|f| &*f.elem.tag).find(|t| tags.contains(t))
    }

    fn kind(&self) -> Kind {
        match self.has(&["h1", "h2", "h3", "h4", "h5", "h6", "blockquote"]) {
            Some(h) if h.starts_with('h') => Kind::Heading(h.as_bytes()[1] - b'0'),
            _ if self.block_pre => Kind::Pre,
            Some(_) => Kind::Quote,
            None => Kind::Para,
        }
    }

    fn start(&mut self, tag: Cow<'x, str>, attrs: &[xml::Attr<'x>], dir: &str) {
        let anchor = self.pending_anchor.take();
        let name: &str = &tag;
        if name == "style" && !self.in_style {
            // Collected even inside <head> (which is otherwise skipped).
            self.in_style = true;
            self.skip += 1;
            self.style_depth = self.skip;
            return;
        }
        if self.skip > 0 {
            self.skip += 1;
            return;
        }
        if matches!(name, "head" | "script" | "title") {
            self.skip += 1;
            return;
        }
        let (id, class) = (xml::attr(attrs, "id"), xml::attr(attrs, "class").unwrap_or(""));
        let elem = Element { tag, id, class };
        let name: &str = &elem.tag;
        let mut decls = user_agent(name);
        decls.apply(&self.sheet.cascade_up(&elem, self.stack.iter().rev().map(|f| &f.elem)));
        if let Some(inline) = xml::attr(attrs, "style") {
            decls.apply(&Decls::parse(inline));
        }
        if decls.display_none == Some(true) {
            self.skip += 1;
            return;
        }
        let block = match decls.display {
            Some(Display::Block | Display::ListItem) => true,
            Some(Display::Inline) => false,
            _ => is_block(name),
        };
        if block {
            self.flush();
        }
        let parent = self.top();
        // Padding (and a border's width) moves the text in, like a margin.
        let framed = block && decls.border == Some(true) && self.frame.is_none();
        let pad = |i: usize| match (decls.padding[i], framed) {
            (Some(p), true) => Some(p),
            (None, true) => Some(Len::Em(0.5)),
            (p, false) => p,
        };
        let border = if framed { Some(Len::Em(0.25)) } else { None };
        // The reader owns page margins: ignore the book's body/html margins.
        let page = matches!(name, "body" | "html");
        let inh = Inherited {
            align: decls.text_align.or(parent.align),
            indent: decls.text_indent.or(parent.indent),
            font_size: match (decls.font_size, parent.font_size) {
                (Some(f), p) => Some(f * p.unwrap_or(1.0)),
                (None, p) => p,
            },
            style: Style {
                bold: decls.bold.unwrap_or(parent.style.bold),
                italic: decls.italic.unwrap_or(parent.style.italic),
                small_caps: decls.small_caps.unwrap_or(parent.style.small_caps),
                family: decls.family.unwrap_or(parent.style.family),
                size: 0, // set below, from font_size
            },
            margin_left: if page || !block { parent.margin_left } else { parent.margin_left.add(decls.margin[3]) },
            margin_right: if page || !block { parent.margin_right } else { parent.margin_right.add(decls.margin[1]) },
            pre: decls.pre.unwrap_or(parent.pre),
        };
        let mut inh = inh;
        // While building, span sizes are absolute (percent of body text);
        // push_block makes them relative to their block.
        inh.style.size = (inh.font_size.unwrap_or(1.0) * 100.0).clamp(1.0, 255.0) as u8;
        if framed {
            self.frame = Some((inh.margin_left, inh.margin_right, self.stack.len() + 1, true));
            self.pending_top = Some(decls.margin[0].unwrap_or(Len::Em(0.5)));
        }
        if block && !page {
            inh.margin_left = inh.margin_left.add(border).add(pad(3));
            inh.margin_right = inh.margin_right.add(border).add(pad(1));
        }
        // List items: a bullet, or the next number in an <ol>.
        if decls.display == Some(Display::ListItem) {
            let depth = self.stack.iter().filter(|f| matches!(&*f.elem.tag, "ul" | "ol")).count();
            let none = self.stack.iter().rev().find(|f| matches!(&*f.elem.tag, "ul" | "ol")).is_some_and(|f| f.decls.list_style_none == Some(true))
                || decls.list_style_none == Some(true);
            if let Some(list) = self.stack.iter_mut().rev().find(|f| matches!(&*f.elem.tag, "ul" | "ol")) {
                list.items += 1;
                if !none {
                    self.pending_marker = Some(if list.elem.tag == "ol" {
                        alloc::format!("{}.", list.items)
                    } else if depth <= 1 {
                        String::from("•")
                    } else {
                        String::from("–")
                    });
                }
            }
        }
        if block && !page {
            // Nested openings' top margins collapse to the largest.
            self.pending_top = match (self.pending_top, decls.margin[0]) {
                (Some(Len::Em(a)), Some(Len::Em(b))) => Some(Len::Em(a.max(b))),
                (a, b) => b.or(a),
            };
            self.pending_break |= decls.break_before == Some(true);
        }
        // (The name moves with the element: keep what's needed below.)
        let special = ["br", "td", "th", "hr", "img", "image"].into_iter().find(|t| *t == name).unwrap_or("");
        // An image sized in font units, or after text, sits in the line.
        let font_sized = || {
            xml::attr(attrs, "style").is_some_and(|st| {
                st.split(';').any(|d| {
                    d.split_once(':').is_some_and(|(k, v)| {
                        matches!(k.trim(), "width" | "height") && (v.trim().ends_with("ex") || v.trim().ends_with("em"))
                    })
                })
            })
        };
        let inline_image = special.starts_with("im")
            && decls.display != Some(Display::Block)
            && (!self.text.trim().is_empty() || font_sized());
        let image_css = (decls.width, decls.height, decls.vertical_align);
        // A link within the book (not to a web page or an address).
        if special.is_empty()
            && &*elem.tag == "a"
            && self.link.is_none()
            && let Some(href) = xml::attr(attrs, "href")
        {
            let href = href.trim();
            let external = href.split(['/', '#', '?']).next().is_some_and(|s| s.contains(':'));
            if !external && !href.is_empty() {
                let (path, fragment) = match href.strip_prefix('#') {
                    Some(f) => (None, Some(String::from(f))),
                    None => {
                        let (p, f) = crate::path::resolve(dir, href);
                        (Some(p), f)
                    }
                };
                let noteref = xml::attr(attrs, "type").is_some_and(|t| t.split_whitespace().any(|t| t == "noteref"))
                    || xml::attr(attrs, "role") == Some("doc-noteref");
                self.link = Some(OpenLink { start: self.text.len(), path, fragment, noteref, depth: self.stack.len() });
            }
        }
        self.stack.push(Frame { elem, inh, decls, block, items: 0, anchor });

        match special {
            "br" => {
                if !self.text.is_empty() {
                    self.push_char('\n');
                    self.space = false;
                }
            }
            // Cells in a row are separated by a space (none before the first).
            "td" | "th" => self.space = !self.text.is_empty(),
            "hr" => {
                self.flush();
                self.push_block(Kind::Break, String::new(), Vec::new());
            }
            "img" | "image" if inline_image => {
                if let Some(src) = xml::attr(attrs, "src").or_else(|| xml::attr(attrs, "href")) {
                    let (path, _) = crate::path::resolve(dir, src);
                    if self.space {
                        self.space = false;
                        self.text.push(' ');
                    }
                    let at = self.text.len();
                    self.push_char(OBJECT);
                    self.block_images.push((at, path, image_css.0, image_css.1, image_css.2));
                }
            }
            "img" | "image" => {
                let src = xml::attr(attrs, "src").or_else(|| xml::attr(attrs, "href"));
                if let Some(src) = src {
                    self.flush();
                    let (path, _) = crate::path::resolve(dir, src);
                    self.push_block(Kind::Image(path), String::new(), Vec::new());
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, name: &str) {
        if self.skip > 0 {
            if self.in_style && self.skip == self.style_depth {
                self.in_style = false;
                let sheet = Stylesheet::parse(&core::mem::take(&mut self.style_text));
                self.sheet.to_mut().extend(&sheet);
            }
            self.skip -= 1;
            return;
        }
        let Some(i) = self.stack.iter().rposition(|f| f.elem.tag == name) else { return };
        if self.stack[i].block {
            self.flush();
        }
        // Pop to the matching element (tolerating sloppy nesting).
        {
            if self.frame.is_some_and(|f| f.2 > i) {
                // The bordered box closes: its last block gets the bottom edge.
                let (.., start) = self.frame.take().unwrap();
                if !start
                    && let Some(b) = self.out.blocks.last_mut()
                    && let Some(fr) = &mut Rc::make_mut(&mut b.css).frame
                {
                    fr.last = true;
                }
                self.last_bottom = Some(Len::Em(0.5));
            }
            // Elements with ids end here; a link closes.
            let blocks = self.out.blocks.len();
            for f in &self.stack[i..] {
                if let Some(a) = f.anchor {
                    let start = self.out.anchors[a].1;
                    self.out.anchor_info[a].end = blocks.max(start + 1);
                }
            }
            if let Some(l) = self.link.take_if(|l| l.depth >= i) {
                self.block_links.push((l, self.text.len()));
            }
            let f = &self.stack[i];
            if f.block && !matches!(name, "body" | "html") {
                if f.decls.margin[2].is_some() {
                    self.last_bottom = f.decls.margin[2];
                }
                self.pending_break |= f.decls.break_after == Some(true);
            }
            self.stack.truncate(i);
        }
    }

    fn push_char(&mut self, c: char) {
        let inh = self.top();
        let mut style = inh.style;
        // Small caps: lowercase letters become capitals at 80% size (in a
        // span still marked `small_caps`); capitals stay as they are.
        if style.small_caps {
            style.small_caps = c.is_lowercase() && !inh.pre;
            if style.small_caps {
                style.size = ((style.size as u32 * 4 + 2) / 5).max(1) as u8;
                for u in c.to_uppercase() {
                    self.push_styled(u, style);
                }
                return;
            }
        }
        self.push_styled(c, style);
    }

    fn push_styled(&mut self, c: char, style: Style) {
        // A combining accent after a letter it composes with: the letter
        // becomes the precomposed one, in the letter's span. The fonts can't
        // place loose marks, and text stored decomposed (NFD: Vietnamese,
        // many headings) would show them detached. One mark at a time, so
        // stacked marks compose in turn (e + dot below + circumflex = ệ).
        if let Some(composed) = compose_onto(&self.text, c) {
            self.text.pop();
            self.text.push(composed);
            return;
        }
        self.block_pre |= self.top().pre && c != '\n';
        if self.spans.last().is_none_or(|s| s.style != style) {
            // A style change right where the previous span began replaces it.
            if self.spans.last().is_some_and(|s| s.start == self.text.len()) {
                self.spans.pop();
            }
            if self.spans.last().is_none_or(|s| s.style != style) {
                self.spans.push(Span { start: self.text.len(), style });
            }
        }
        self.text.push(c);
    }

    fn text(&mut self, t: &str) {
        if self.top().pre {
            // A pending collapsed space (between table cells) only between text.
            if core::mem::take(&mut self.space) && !self.text.is_empty() {
                self.text.push(' ');
            }
            for c in t.chars().filter(|&c| c != '\r') {
                self.push_char(if c == '\t' { ' ' } else { c });
            }
            return;
        }
        for c in t.chars() {
            // Non-breaking spaces stay; other whitespace collapses.
            if c.is_whitespace() && c != '\u{a0}' {
                self.space = !self.text.is_empty() && !self.text.ends_with('\n');
            } else {
                if self.space {
                    // The space belongs to the run before it, not the next word.
                    self.space = false;
                    self.text.push(' ');
                }
                self.push_char(c);
            }
        }
    }

    /// Emit a block with the current element's style and the pending margins.
    fn push_block(&mut self, kind: Kind, text: String, mut spans: Vec<Span>) {
        let inh = self.top();
        // The block takes the size of most of its text (a code row's text is
        // smaller than the row element); spans are relative to that.
        let mut by_size: Vec<(u8, usize)> = Vec::new();
        // Small capitals are smaller on purpose: they don't count.
        for (i, s) in spans.iter().enumerate().filter(|(_, s)| !s.style.small_caps) {
            let len = spans.get(i + 1).map_or(text.len(), |n| n.start) - s.start;
            match by_size.iter_mut().find(|e| e.0 == s.style.size) {
                Some(e) => e.1 += len,
                None => by_size.push((s.style.size, len)),
            }
        }
        let main = by_size.iter().max_by_key(|e| e.1).map(|e| e.0 as f32 / 100.0);
        let font_size = main.or(inh.font_size).filter(|f| (*f - 1.0).abs() > 0.005);
        let block_size = (font_size.unwrap_or(1.0) * 100.0).clamp(1.0, 255.0);
        for s in &mut spans {
            let rel = (s.style.size as f32 * 100.0 / block_size + 0.5) as u32;
            s.style.size = if rel == 100 { 0 } else { rel.min(255) as u8 };
        }
        let frame = self.frame.as_mut().map(|f| {
            let first = core::mem::take(&mut f.3);
            FrameBox { left: f.0, right: f.1, first, last: false }
        });
        let css = BlockStyle {
            align: inh.align,
            indent: inh.indent,
            margin_left: inh.margin_left,
            margin_right: inh.margin_right,
            // Adjacent vertical margins collapse to the larger (or the later, if units differ).
            margin_top: match (self.last_bottom.take(), self.pending_top.take()) {
                (Some(Len::Em(a)), Some(Len::Em(b))) => Some(Len::Em(a.max(b))),
                (a, b) => b.or(a),
            },
            margin_bottom: None,
            font_size,
            break_before: core::mem::take(&mut self.pending_break),
            marker: self.pending_marker.take(),
            frame,
            // Rules belong to the element this block is (it ends here).
            rule_above: self.stack.last().is_some_and(|f| f.block && f.decls.rule_above == Some(true)),
            rule_below: self.stack.last().is_some_and(|f| f.block && f.decls.rule_below == Some(true)),
        };
        let css = match self.recent.iter().find(|r| ***r == css) {
            Some(r) => Rc::clone(r),
            None => {
                let r = Rc::new(css);
                if self.recent.len() == 8 {
                    self.recent.remove(0);
                }
                self.recent.push(Rc::clone(&r));
                r
            }
        };
        self.out.blocks.push(Block { kind, text, spans, css });
    }

    fn flush(&mut self) {
        self.space = false;
        let trimmed = if self.block_pre { self.text.trim_end_matches('\n').len() } else { self.text.trim_end().len() };
        self.text.truncate(trimmed);
        self.spans.retain(|s| s.start < trimmed);
        // A link still open runs on into the next block.
        if let Some(l) = &mut self.link {
            let part = OpenLink { start: l.start, path: l.path.clone(), fragment: l.fragment.clone(), noteref: l.noteref, depth: l.depth };
            self.block_links.push((part, trimmed));
            l.start = 0;
        }
        let links = core::mem::take(&mut self.block_links);
        let images = core::mem::take(&mut self.block_images);
        if !self.text.trim().is_empty() {
            let block = self.out.blocks.len();
            for (at, path, width, height, valign) in images {
                if at < trimmed {
                    self.out.inline_images.push(InlineImage { block, at, path, width, height, valign });
                }
            }
            for (OpenLink { start, path, fragment, noteref, .. }, end) in links {
                let end = end.min(trimmed);
                // Not the space before it.
                let start = start + self.text.get(start..end).map_or(0, |t| t.len() - t.trim_start().len());
                if start < end {
                    self.out.links.push(Link { block, start, end, path, fragment, noteref });
                }
            }
            let kind = self.kind();
            // Exact-size copies: a chapter is kept while it's read, and the
            // buffers grow by doubling (they're reused for the next block).
            let text = String::from(self.text.as_str());
            let spans = self.spans.clone();
            self.text.clear();
            self.spans.clear();
            self.push_block(kind, text, spans);
        }
        self.text.clear();
        self.spans.clear();
        self.block_pre = false;
    }
}


/// `text` with decomposed accents composed (see [`Chapter::parse`]): for
/// plain-text books. Text without combining marks comes back as it is.
pub fn compose_accents(text: String) -> String {
    if !text.chars().any(unicode_normalization::char::is_combining_mark) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match compose_onto(&out, c) {
            Some(composed) => {
                out.pop();
                out.push(composed);
            }
            None => out.push(c),
        }
    }
    out
}

/// The character `mark` and the last character of `text` compose into, if
/// `mark` is a combining mark and they do (canonical composition, as NFC).
fn compose_onto(text: &str, mark: char) -> Option<char> {
    if !unicode_normalization::char::is_combining_mark(mark) {
        return None;
    }
    unicode_normalization::char::compose(text.chars().next_back()?, mark)
}
#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn runs(b: &Block) -> Vec<(&str, bool, bool)> {
        b.runs().map(|(t, s)| (t, s.bold, s.italic)).collect()
    }

    #[test]
    fn decomposed_accents_compose() {
        // "Café" with a loose acute; Vietnamese "Việt" with dot below then
        // circumflex; a mark nothing composes with stays; small caps too;
        // and an accent in a span of its own joins the letter's span.
        let c = Chapter::parse(
            "<html><body><p>Cafe\u{301} Vie\u{323}\u{302}t q\u{301}</p>\
             <p style=\"font-variant: small-caps\">e\u{301}te\u{301}</p>\
             <p>Cafe<b>\u{301}</b>!</p></body></html>",
            "OEBPS",
        );
        assert_eq!(c.blocks[0].text, "Café Việt q\u{301}");
        assert_eq!(c.blocks[1].text, "ÉTÉ");
        assert_eq!(runs(&c.blocks[2]), [("Café!", false, false)]);        assert_eq!(compose_accents("Vie\u{323}\u{302}t".into()), "Việt");
        assert_eq!(compose_accents("plain".into()), "plain");
    }

    #[test]
    fn paragraphs_styles_and_whitespace() {
        let c = Chapter::parse(
            r#"<html><head><title>X</title><style>p{}</style></head><body>
            <h2 id="ch1">CHAPTER 1.
              Loomings.</h2>
            <p>Call me   <i>Ishmael</i>. Some <b>years <i>ago</i></b>&#8212;never mind
            how long.</p>
            <p>  </p>
            <hr/>
            <blockquote><p>A quote,<br/>two lines.</p></blockquote>
            <pre>  keep
  this</pre>
            </body></html>"#,
            "OEBPS",
        );
        let k: Vec<_> = c.blocks.iter().map(|b| b.kind.clone()).collect();
        assert_eq!(k, [Kind::Heading(2), Kind::Para, Kind::Break, Kind::Quote, Kind::Pre]);
        assert_eq!(c.blocks[0].text, "CHAPTER 1. Loomings.");
        assert!(c.blocks[0].spans[0].style.bold, "headings are bold");
        assert_eq!(
            runs(&c.blocks[1]),
            [
                ("Call me ", false, false),
                ("Ishmael", false, true),
                (". Some ", false, false),
                ("years ", true, false),
                ("ago", true, true),
                ("—never mind how long.", false, false)
            ]
        );
        assert_eq!(c.blocks[3].text, "A quote,\ntwo lines.");
        assert_eq!(c.blocks[4].text, "  keep\n  this");
        assert_eq!(c.anchor("ch1"), Some(0));
    }

    #[test]
    fn inline_images_sit_in_the_text() {
        let c = Chapter::parse(
            r#"<body><p>Let <img src="x.svg" style="vertical-align: -0.2ex; width: 1ex; height: 2ex"/> grow.</p>
               <p><img src="fig.png"/></p>
               <p>See <img src="dot.png"/>here.</p>
               <p><img src="eq.svg" style="width: 30ex; height: 4ex; display: block"/></p></body>"#,
            "OEBPS/",
        );
        let kinds: Vec<_> = c.blocks.iter().map(|b| b.kind.clone()).collect();
        assert_eq!(kinds, [Kind::Para, Kind::Image("OEBPS/fig.png".into()), Kind::Para, Kind::Image("OEBPS/eq.svg".into())]);
        assert_eq!(c.blocks[0].text, "Let \u{fffc} grow.");
        assert_eq!(c.blocks[2].text, "See \u{fffc}here.");
        let i = &c.inline_images;
        assert_eq!(i.len(), 2);
        assert_eq!((i[0].block, i[0].at, i[0].path.as_str()), (0, 4, "OEBPS/x.svg"));
        assert_eq!((i[0].width, i[0].height, i[0].valign), (Some(Len::Em(0.5)), Some(Len::Em(1.0)), Some(Len::Em(-0.1))));
        assert_eq!((i[1].block, i[1].at, i[1].width), (2, 4, None));
    }

    #[test]
    fn anchors_images_and_nested_blocks() {
        let c = Chapter::parse(
            r#"<body><div id="a"><p>One</p><div><p id="b">Two <span id="c">three</span></p></div></div>
               <img src="../images/fig 1.jpg" alt=""/><p id="end"></p></body>"#,
            "OEBPS/text/",
        );
        assert_eq!(c.blocks.len(), 3);
        assert_eq!(c.blocks[2].kind, Kind::Image("OEBPS/images/fig 1.jpg".into()));
        assert_eq!(c.anchor("a"), Some(0));
        assert_eq!(c.anchor("b"), Some(1));
        assert_eq!(c.anchor("c"), Some(1));
        assert_eq!(c.anchor("end"), Some(2), "clamped to the last block");
        assert_eq!(c.anchor("zzz"), None);
    }

    #[test]
    fn applies_css() {
        let css = Stylesheet::parse(
            "body { margin-left: 10%; text-align: justify } p { text-indent: 1em; margin-top: .25em; margin-bottom: .25em }
             #hdr p { text-indent: -4em; margin-left: 4em } #hdr strong { font-weight: normal }
             .center { text-align: center } .smcap { font-variant: small-caps } .gone { display: none }
             .big { font-size: 150% } h2 { page-break-before: always }",
        );
        let c = Chapter::parse_styled(
            r#"<html><head><style>.red { font-style: italic }</style></head><body>
               <div id="hdr"><p><strong>Title</strong>: Moby</p></div>
               <p class="center">Centered <span class="smcap">Small</span> <span class="red">it</span></p>
               <p class="gone">hidden</p><p style="text-align: right">right</p>
               <div class="big"><p>Big</p></div><h2>Two</h2></body></html>"#,
            "",
            &css,
        );
        let b = &c.blocks;
        assert_eq!(b.len(), 5, "display:none dropped: {b:#?}");
        assert_eq!(b[0].css.indent, Some(Len::Em(-4.0)));
        assert_eq!((b[0].css.margin_left.em, b[0].css.margin_left.pct), (4.0, 0.0), "body margin ignored");
        assert!(!b[0].spans[0].style.bold, "CSS overrides <strong>");
        assert_eq!(b[1].css.align, Some(TextAlign::Center));
        // Small caps: "S" as it is (joining the text before), "mall" as
        // capitals at 80%.
        assert!(b[1].text.contains("SMALL"));
        assert!(b[1].runs().any(|(t, s)| t == "Centered S" && !s.small_caps && s.size == 0));
        assert!(b[1].runs().any(|(t, s)| t.trim() == "MALL" && s.small_caps && s.size == 80), "{:?}", b[1].runs().collect::<Vec<_>>());
        assert!(b[1].runs().any(|(t, s)| t.trim() == "it" && s.italic), "<style> in head applies");
        assert_eq!(b[2].css.align, Some(TextAlign::Right), "inline style");
        assert_eq!(b[3].css.font_size, Some(1.5));
        assert_eq!(b[1].css.margin_top, Some(Len::Em(0.25)));
        assert!(b[4].css.break_before && b[4].kind == Kind::Heading(2));
        assert_eq!(b[4].css.align, Some(TextAlign::Center), "headings centre by default");
    }

    #[test]
    fn technical_book_markup() {
        // Patterns from a real programming book (and its stylesheet).
        let css = Stylesheet::parse(
            "tt, code { font-family: PPInconsolata, Monaco, monospace; font-size: 80% }
             h1.chapter-title .chapter-number { display: block; font-size: 90% }
             h1.chapter-title .chapter-name { display: block; font-size: 120% }
             .sidebar { padding: 1em; font-family: sans; border: 3px solid #aaa; margin-top: 2em }",
        );
        let c = Chapter::parse_styled(
            r#"<body><h1 class="chapter-title"><span class="chapter-number">Chapter 1</span><br/><span class="chapter-name">Preface</span></h1>
               <p>Run <code class="cf">gem  -v</code> now.</p>
               <table><tr><td> </td><td><code style="white-space: pre-wrap;">sudo  gem update</code></td></tr>
               <tr><td> </td><td><code style="white-space: pre-wrap;">  indented</code></td></tr></table>
               <div class="sidebar"><div>Title</div><p>Inside.</p><ul><li><p>One</p></li><li>Two</li></ul></div>
               <ol><li>First</li><li>Second</li></ol><p>After.</p></body>"#,
            "",
            &css,
        );
        let b = &c.blocks;
        let texts: Vec<&str> = b.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(texts, ["Chapter 1", "Preface", "Run gem -v now.", "sudo  gem update", "  indented", "Title", "Inside.", "One", "Two", "First", "Second", "After."]);
        // Block spans in a heading: separate lines, each with its size (UA h1 4/3 x CSS).
        assert_eq!((b[0].kind.clone(), b[1].kind.clone()), (Kind::Heading(1), Kind::Heading(1)));
        assert!((b[0].css.font_size.unwrap() - 1.2).abs() < 0.01 && (b[1].css.font_size.unwrap() - 1.6).abs() < 0.01);
        // Inline code: monospace, 80% of the paragraph.
        let code = b[2].spans.iter().find(|s| s.style.family == Family::Mono).expect("mono span");
        assert_eq!(code.style.size, 80);
        assert_eq!(b[2].spans[0].style.size, 0, "body text: same size as its block");
        // Code listing rows: preformatted, spaces kept.
        assert_eq!((b[3].kind.clone(), b[4].kind.clone()), (Kind::Pre, Kind::Pre));
        // The bordered sidebar: frame on its blocks, first and last marked, text moved in.
        let framed: Vec<_> = b.iter().map(|b| b.css.frame.map(|f| (f.first, f.last))).collect();
        assert_eq!(&framed[5..9], [Some((true, false)), Some((false, false)), Some((false, false)), Some((false, true))]);
        assert_eq!(framed[9], None);
        assert!(b[6].css.margin_left.em > b[6].css.frame.unwrap().left.em, "padding inside the frame");
        assert!(b[6].spans[0].style.family == Family::Sans);
        // Lists: bullets and numbers, on the first block of each item.
        let markers: Vec<_> = b.iter().map(|b| b.css.marker.as_deref()).collect();
        assert_eq!(&markers[7..11], [Some("•"), Some("•"), Some("1."), Some("2.")]);
        assert!(b[9].css.margin_left.em >= 1.5, "lists are indented");
        let ruled = Chapter::parse_styled(
            r#"<body><h1><span class="n">Chapter 2</span><span class="t">Thanks</span></h1><p>x</p></body>"#,
            "",
            &Stylesheet::parse(".n, .t { display: block } .t { background: url(u.gif) repeat-x bottom }"),
        );
        let r: Vec<_> = ruled.blocks.iter().map(|b| b.css.rule_below).collect();
        assert_eq!(r, [false, true, false], "rule under the title part only");
        assert_eq!(markers[11], None);
    }

    #[test]
    fn links_and_notes() {
        let c = Chapter::parse(
            r##"<body><p>See <a href="#n1" epub:type="noteref">1</a> and <a href="other.xhtml#sec">the next
            chapter</a>, or <a href="https://example.com">the web</a>.</p>
            <p><a href="#n2">Over <b>two</b></a></p>
            <aside epub:type="footnote" id="n1"><p>The note.</p><p>Its second paragraph.</p></aside>
            <p id="n2">After.</p></body>"##,
            "OEBPS/text/",
        );
        let text = |l: &Link| &c.blocks[l.block].text[l.start..l.end];
        assert_eq!(c.links.iter().map(text).collect::<Vec<_>>(), ["1", "the next chapter", "Over two"]);
        assert_eq!((c.links[0].path.as_deref(), c.links[0].fragment.as_deref(), c.links[0].noteref), (None, Some("n1"), true));
        assert_eq!((c.links[1].path.as_deref(), c.links[1].fragment.as_deref(), c.links[1].noteref), (Some("OEBPS/text/other.xhtml"), Some("sec"), false));
        assert_eq!(c.links[2].block, 1);
        // The note spans its two paragraphs and is marked; a plain id is one block.
        assert_eq!(c.anchor_extent("n1"), Some((2..4, true)));
        assert_eq!(c.anchor_extent("n2"), Some((4..5, false)));
        assert_eq!(c.anchor_extent("none"), None);
    }

    #[test]
    fn a_link_across_a_break_marks_both_blocks() {
        let c = Chapter::parse(r##"<body><a href="#x"><p>b c</p><p>d</p></a><p id="x">x</p></body>"##, "");
        let spans: Vec<_> = c.links.iter().map(|l| (l.block, &c.blocks[l.block].text[l.start..l.end])).collect();
        assert_eq!(spans, [(0, "b c"), (1, "d")]);
    }

    #[test]
    fn finds_linked_stylesheets() {
        let x = r#"<html><head><link rel="stylesheet" href="../css/a.css"/><link rel="icon" href="x.png"/>
                   <link href="b.css" rel="Stylesheet" type="text/css"/></head><body><link rel="stylesheet" href="no.css"/></body></html>"#;
        assert_eq!(stylesheet_links(x, "OEBPS/text/"), ["OEBPS/css/a.css", "OEBPS/text/b.css"]);
    }

    #[test]
    fn style_change_at_a_word_boundary_keeps_one_span() {
        let c = Chapter::parse("<p><i>a</i><b>b</b></p>", "");
        assert_eq!(runs(&c.blocks[0]), vec![("a", false, true), ("b", true, false)]);
    }
}
