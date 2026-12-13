//! Chapter XHTML to styled text blocks: what an e-reader needs from HTML.
//!
//! Supported: paragraphs and other block elements, headings, block quotes,
//! list items, preformatted text, line breaks, scene breaks (`<hr>`), images
//! (as placeholders for now), and inline bold/italic. Element ids are recorded
//! so table-of-contents links (`chapter.xhtml#id`) can find their block.
//! CSS is not read yet; tags decide everything.

use alloc::{string::String, vec::Vec};

use crate::xml::{self, Event, Reader};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub kind: Kind,
    /// Text with whitespace collapsed; `\n` marks a forced line break (`<br>`).
    pub text: String,
    /// Style changes, in order; the first starts at 0.
    pub spans: Vec<Span>,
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chapter {
    pub blocks: Vec<Block>,
    /// Element id -> index of the block it starts in.
    pub anchors: Vec<(String, usize)>,
}

impl Chapter {
    pub fn anchor(&self, id: &str) -> Option<usize> {
        self.anchors.iter().find(|(a, _)| a == id).map(|a| a.1)
    }

    /// Parse an XHTML document. `dir` is its directory in the archive, for
    /// resolving image paths.
    pub fn parse(xhtml: &str, dir: &str) -> Self {
        let mut p = Parser::default();
        for ev in Reader::new(xhtml) {
            match ev {
                Event::Start { name, attrs } => {
                    if let Some(id) = xml::attr(&attrs, "id") {
                        p.out.anchors.push((String::from(id), p.out.blocks.len()));
                    }
                    p.start(&name.to_ascii_lowercase(), &attrs, dir);
                }
                Event::End { name } => p.end(&name.to_ascii_lowercase()),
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

#[derive(Default)]
struct Parser {
    out: Chapter,
    /// Depth inside elements whose text isn't shown (head, script, style).
    skip: u32,
    bold: u32,
    italic: u32,
    quote: u32,
    pre: u32,
    /// Innermost open heading level, if any.
    heading: Vec<u8>,
    text: String,
    spans: Vec<Span>,
    space: bool,
}

fn is_block(name: &str) -> bool {
    matches!(
        name,
        "p" | "div" | "section" | "article" | "header" | "footer" | "aside" | "nav" | "main" | "figure" | "figcaption"
            | "blockquote" | "li" | "ul" | "ol" | "dl" | "dt" | "dd" | "pre" | "address" | "center" | "table" | "tr"
            | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "body"
    )
}

impl Parser {
    fn style(&self) -> Style {
        Style { bold: self.bold > 0 || !self.heading.is_empty(), italic: self.italic > 0 }
    }

    fn kind(&self) -> Kind {
        match (self.heading.last(), self.pre, self.quote) {
            (Some(&h), _, _) => Kind::Heading(h),
            (None, p, _) if p > 0 => Kind::Pre,
            (None, _, q) if q > 0 => Kind::Quote,
            _ => Kind::Para,
        }
    }

    fn start(&mut self, name: &str, attrs: &[xml::Attr<'_>], dir: &str) {
        if self.skip > 0 || matches!(name, "head" | "script" | "style" | "title") {
            self.skip += 1;
            return;
        }
        if is_block(name) {
            self.flush();
        }
        match name {
            "b" | "strong" => self.bold += 1,
            "i" | "em" | "cite" | "var" | "dfn" => self.italic += 1,
            "blockquote" => self.quote += 1,
            "pre" => self.pre += 1,
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => self.heading.push(name.as_bytes()[1] - b'0'),
            "br" => {
                if !self.text.is_empty() {
                    self.push_char('\n');
                    self.space = false;
                }
            }
            "td" | "th" => self.space = true,
            "hr" => {
                self.flush();
                self.out.blocks.push(Block { kind: Kind::Break, text: String::new(), spans: Vec::new() });
            }
            "img" | "image" => {
                let src = xml::attr(attrs, "src").or_else(|| xml::attr(attrs, "href"));
                if let Some(src) = src {
                    self.flush();
                    let (path, _) = crate::path::resolve(dir, src);
                    self.out.blocks.push(Block { kind: Kind::Image(path), text: String::new(), spans: Vec::new() });
                }
            }
            _ => {}
        }
    }

    fn end(&mut self, name: &str) {
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        if is_block(name) {
            self.flush();
        }
        let dec = |n: &mut u32| *n = n.saturating_sub(1);
        match name {
            "b" | "strong" => dec(&mut self.bold),
            "i" | "em" | "cite" | "var" | "dfn" => dec(&mut self.italic),
            "blockquote" => dec(&mut self.quote),
            "pre" => dec(&mut self.pre),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.heading.pop();
            }
            _ => {}
        }
    }

    fn push_char(&mut self, c: char) {
        let style = self.style();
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
        if self.pre > 0 {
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

    fn flush(&mut self) {
        self.space = false;
        if self.pre == 0 {
            let trimmed = self.text.trim_end().len();
            self.text.truncate(trimmed);
            self.spans.retain(|s| s.start < trimmed);
        }
        if !self.text.trim().is_empty() {
            let kind = self.kind();
            let text = core::mem::take(&mut self.text);
            let spans = core::mem::take(&mut self.spans);
            self.out.blocks.push(Block { kind, text, spans });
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
    fn style_change_at_a_word_boundary_keeps_one_span() {
        let c = Chapter::parse("<p><i>a</i><b>b</b></p>", "");
        assert_eq!(runs(&c.blocks[0]), vec![("a", false, true), ("b", true, false)]);
    }
}
