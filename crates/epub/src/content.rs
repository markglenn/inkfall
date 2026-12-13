//! Chapter XHTML to styled text blocks: what an e-reader needs from HTML.
//!
//! Supported: paragraphs and other block elements, headings, block quotes,
//! list items, preformatted text, line breaks, scene breaks (`<hr>`), images
//! (as placeholders for now), inline bold/italic/small caps, and the CSS
//! subset in [`crate::css`] (alignment, indents, margins, font style and size,
//! `display: none`, page breaks). Element ids are recorded so
//! table-of-contents links (`chapter.xhtml#id`) can find their block.

use alloc::{string::String, vec::Vec};

use crate::{
    css::{Decls, Element, Len, Stylesheet, TextAlign},
    xml::{self, Event, Reader},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub small_caps: bool,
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
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub kind: Kind,
    /// Text with whitespace collapsed; `\n` marks a forced line break (`<br>`).
    pub text: String,
    /// Style changes, in order; the first starts at 0.
    pub spans: Vec<Span>,
    pub css: BlockStyle,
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

    /// Parse an XHTML document with no external stylesheets. `dir` is its
    /// directory in the archive, for resolving image paths.
    pub fn parse(xhtml: &str, dir: &str) -> Self {
        Self::parse_styled(xhtml, dir, &Stylesheet::default())
    }

    /// Parse with `sheet` (the linked stylesheets, combined); `<style>`
    /// elements in the document are added after it.
    pub fn parse_styled(xhtml: &str, dir: &str, sheet: &Stylesheet) -> Self {
        let mut p = Parser { sheet: sheet.clone(), ..Parser::default() };
        for ev in Reader::new(xhtml) {
            match ev {
                Event::Start { name, attrs } => {
                    if p.skip == 0
                        && let Some(id) = xml::attr(&attrs, "id")
                    {
                        p.out.anchors.push((String::from(id), p.out.blocks.len()));
                    }
                    p.start(&name.to_ascii_lowercase(), &attrs, dir);
                }
                Event::End { name } => p.end(&name.to_ascii_lowercase()),
                Event::Text(t) if p.in_style => p.style_text.push_str(t),
                Event::Text(t) if p.skip == 0 => p.text(&xml::unescape(t)),
                Event::Text(_) => {}
            }
        }
        p.flush();
        // Anchors past the last block (e.g. on an empty trailing div) point at it.
        let last = p.out.blocks.len().saturating_sub(1);
        for a in &mut p.out.anchors {
            a.1 = a.1.min(last);
        }
        p.out
    }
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
}

struct Frame {
    elem: Element,
    inh: Inherited,
    decls: Decls,
}

#[derive(Default)]
struct Parser {
    out: Chapter,
    sheet: Stylesheet,
    stack: Vec<Frame>,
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
        }
        "center" => d.text_align = Some(TextAlign::Center),
        "blockquote" => d.margin = [None, Some(Len::Em(1.0)), None, Some(Len::Em(1.0))],
        "pre" => d.text_align = Some(TextAlign::Left),
        _ => {}
    }
    d
}

impl Parser {
    fn top(&self) -> Inherited {
        self.stack.last().map_or_else(Inherited::default, |f| f.inh)
    }

    fn has(&self, tags: &[&str]) -> Option<&str> {
        self.stack.iter().rev().map(|f| f.elem.tag.as_str()).find(|t| tags.contains(t))
    }

    fn kind(&self) -> Kind {
        match self.has(&["h1", "h2", "h3", "h4", "h5", "h6", "pre", "blockquote"]) {
            Some(h) if h.starts_with('h') => Kind::Heading(h.as_bytes()[1] - b'0'),
            Some("pre") => Kind::Pre,
            Some(_) => Kind::Quote,
            None => Kind::Para,
        }
    }

    fn start(&mut self, name: &str, attrs: &[xml::Attr<'_>], dir: &str) {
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
        let elem = Element {
            tag: String::from(name),
            id: xml::attr(attrs, "id").map(String::from),
            classes: xml::attr(attrs, "class").map_or_else(Vec::new, |c| c.split_whitespace().map(String::from).collect()),
        };
        let mut decls = user_agent(name);
        let mut path: Vec<Element> = self.stack.iter().map(|f| f.elem.clone()).collect();
        path.push(elem.clone());
        decls.apply(&self.sheet.cascade(&path));
        if let Some(inline) = xml::attr(attrs, "style") {
            decls.apply(&Decls::parse(inline));
        }
        if decls.display_none == Some(true) {
            self.skip += 1;
            return;
        }
        let block = is_block(name);
        if block {
            self.flush();
        }
        let parent = self.top();
        // The reader owns page margins: ignore the book's body/html margins.
        let page = matches!(name, "body" | "html");
        let inh = Inherited {
            align: decls.text_align.or(parent.align),
            indent: decls.text_indent.or(parent.indent),
            style: Style {
                bold: decls.bold.unwrap_or(parent.style.bold),
                italic: decls.italic.unwrap_or(parent.style.italic),
                small_caps: decls.small_caps.unwrap_or(parent.style.small_caps),
            },
            font_size: match (decls.font_size, parent.font_size) {
                (Some(f), p) => Some(f * p.unwrap_or(1.0)),
                (None, p) => p,
            },
            margin_left: if page || !block { parent.margin_left } else { parent.margin_left.add(decls.margin[3]) },
            margin_right: if page || !block { parent.margin_right } else { parent.margin_right.add(decls.margin[1]) },
        };
        if block && !page {
            if decls.margin[0].is_some() {
                self.pending_top = decls.margin[0];
            }
            self.pending_break |= decls.break_before == Some(true);
        }
        self.stack.push(Frame { elem, inh, decls });

        match name {
            "br" => {
                if !self.text.is_empty() {
                    self.push_char('\n');
                    self.space = false;
                }
            }
            "td" | "th" => self.space = true,
            "hr" => {
                self.flush();
                self.push_block(Kind::Break, String::new(), Vec::new());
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
                self.sheet.extend(&sheet);
            }
            self.skip -= 1;
            return;
        }
        if is_block(name) {
            self.flush();
        }
        // Pop to the matching element (tolerating sloppy nesting).
        if let Some(i) = self.stack.iter().rposition(|f| f.elem.tag == name) {
            let f = &self.stack[i];
            if is_block(name) && !matches!(name, "body" | "html") {
                if f.decls.margin[2].is_some() {
                    self.last_bottom = f.decls.margin[2];
                }
                self.pending_break |= f.decls.break_after == Some(true);
            }
            self.stack.truncate(i);
        }
    }

    fn push_char(&mut self, c: char) {
        let style = self.top().style;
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
        if self.has(&["pre"]).is_some() {
            for c in t.chars() {
                self.push_char(c);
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
    fn push_block(&mut self, kind: Kind, text: String, spans: Vec<Span>) {
        let inh = self.top();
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
            font_size: inh.font_size,
            break_before: core::mem::take(&mut self.pending_break),
        };
        self.out.blocks.push(Block { kind, text, spans, css });
    }

    fn flush(&mut self) {
        self.space = false;
        if self.has(&["pre"]).is_none() {
            let trimmed = self.text.trim_end().len();
            self.text.truncate(trimmed);
            self.spans.retain(|s| s.start < trimmed);
        }
        if !self.text.trim().is_empty() {
            let kind = self.kind();
            let text = core::mem::take(&mut self.text);
            let spans = core::mem::take(&mut self.spans);
            self.push_block(kind, text, spans);
        }
        self.text.clear();
        self.spans.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn runs(b: &Block) -> Vec<(&str, bool, bool)> {
        b.runs().map(|(t, s)| (t, s.bold, s.italic)).collect()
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
        assert!(b[1].runs().any(|(t, s)| t.trim() == "Small" && s.small_caps));
        assert!(b[1].runs().any(|(t, s)| t.trim() == "it" && s.italic), "<style> in head applies");
        assert_eq!(b[2].css.align, Some(TextAlign::Right), "inline style");
        assert_eq!(b[3].css.font_size, Some(1.5));
        assert_eq!(b[1].css.margin_top, Some(Len::Em(0.25)));
        assert!(b[4].css.break_before && b[4].kind == Kind::Heading(2));
        assert_eq!(b[4].css.align, Some(TextAlign::Center), "headings centre by default");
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
