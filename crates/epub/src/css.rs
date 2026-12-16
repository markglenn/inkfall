//! The slice of CSS an e-reader needs: rules with element, class, id and
//! descendant selectors, and a handful of text and box properties.
//! Everything else (at-rules, pseudo-classes, attribute selectors, unknown
//! properties) is skipped without complaint.

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::{
    string::{String, ToString},
    vec::Vec,
};

/// A length as written. Resolved at layout time, when the font size and column
/// width are known.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Len {
    /// Relative to the font size (`em`; `px` and `pt` are converted at 16 px/em).
    Em(f32),
    /// Percent of the containing column's width.
    Pct(f32),
    /// `auto`: treated as 0.
    Auto,
}

impl Len {
    /// Pixels at font size `px` in a column `width` wide.
    pub fn to_px(self, px: f32, width: f32) -> f32 {
        match self {
            Len::Em(e) => e * px,
            Len::Pct(p) => p / 100.0 * width,
            Len::Auto => 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Family {
    #[default]
    Serif,
    Sans,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    Block,
    Inline,
    ListItem,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Right,
    Center,
    Justify,
}

/// Declared values; `None` means "not set here".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decls {
    pub text_align: Option<TextAlign>,
    pub text_indent: Option<Len>,
    /// top, right, bottom, left
    pub margin: [Option<Len>; 4],
    pub italic: Option<bool>,
    pub bold: Option<bool>,
    pub small_caps: Option<bool>,
    /// Font size relative to the parent's.
    pub font_size: Option<f32>,
    pub display_none: Option<bool>,
    pub display: Option<Display>,
    pub family: Option<Family>,
    /// `white-space: pre`, `pre-wrap` or `pre-line`: keep line breaks (and spaces).
    pub pre: Option<bool>,
    /// top, right, bottom, left
    pub padding: [Option<Len>; 4],
    /// A visible border (any side): draw a frame.
    pub border: Option<bool>,
    pub list_style_none: Option<bool>,
    /// A horizontal rule above / below the element: `border-top`/`-bottom`, or
    /// a background image repeated along the bottom (how some books draw one).
    pub rule_above: Option<bool>,
    pub rule_below: Option<bool>,
    pub break_before: Option<bool>,
    pub break_after: Option<bool>,
    /// An image's size (`width`, `height`; `auto` is left unset).
    pub width: Option<Len>,
    pub height: Option<Len>,
    /// `vertical-align` as a length (raised above the baseline; negative
    /// lowers). `baseline` is 0; keywords are left unset.
    pub vertical_align: Option<Len>,
}

impl Decls {
    /// Overlay `other` on `self`: its set values win.
    pub fn apply(&mut self, other: &Decls) {
        macro_rules! take {
            ($($f:ident),*) => { $( if other.$f.is_some() { self.$f = other.$f.clone(); } )* };
        }
        take!(text_align, text_indent, italic, bold, small_caps, font_size, display_none, display, family, pre, border, list_style_none, rule_above, rule_below, break_before, break_after, width, height, vertical_align);
        for i in 0..4 {
            if other.margin[i].is_some() {
                self.margin[i] = other.margin[i];
            }
            if other.padding[i].is_some() {
                self.padding[i] = other.padding[i];
            }
        }
    }

    /// Parse a declaration block (`a: b; c: d`), as in a rule or `style=""`.
    pub fn parse(text: &str) -> Self {
        let mut d = Decls::default();
        for decl in text.split(';') {
            let Some((name, value)) = decl.split_once(':') else { continue };
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim().trim_end_matches("!important").trim().to_ascii_lowercase();
            d.set(&name, &value);
        }
        d
    }

    fn set(&mut self, name: &str, v: &str) {
        match name {
            "text-align" => {
                self.text_align = match v {
                    "left" | "start" => Some(TextAlign::Left),
                    "right" | "end" => Some(TextAlign::Right),
                    "center" => Some(TextAlign::Center),
                    "justify" => Some(TextAlign::Justify),
                    _ => self.text_align,
                }
            }
            "text-indent" => self.text_indent = len(v).or(self.text_indent),
            "width" => self.width = len(v).filter(|l| *l != Len::Auto).or(self.width),
            "height" => self.height = len(v).filter(|l| *l != Len::Auto).or(self.height),
            "vertical-align" => {
                self.vertical_align = match v {
                    "baseline" => Some(Len::Em(0.0)),
                    _ => len(v).filter(|l| matches!(l, Len::Em(_))).or(self.vertical_align),
                }
            }
            "margin" => {
                if let Some(m) = four(v) {
                    self.margin = m;
                }
            }
            "padding" => {
                if let Some(m) = four(v) {
                    self.padding = m;
                }
            }
            "padding-top" => self.padding[0] = len(v),
            "padding-right" => self.padding[1] = len(v),
            "padding-bottom" => self.padding[2] = len(v),
            "padding-left" => self.padding[3] = len(v),
            "border" | "border-style" | "border-left" | "border-right" | "border-top" | "border-bottom" => {
                // White lines are invisible on paper.
                let none = v.split_whitespace().any(|w| matches!(w, "none" | "hidden" | "0" | "0px" | "white" | "#fff" | "#ffffff"));
                match name {
                    "border" | "border-style" => self.border = Some(!none),
                    "border-top" => self.rule_above = Some(!none),
                    "border-bottom" => self.rule_below = Some(!none),
                    _ => {}
                }
            }
            "background" | "background-image" if v.contains("url(") && v.contains("repeat-x") && v.contains("bottom") => {
                self.rule_below = Some(true);
            }
            "font-family" => {
                for f in v.split(',') {
                    let f = f.trim().trim_matches(['"', '\'']);
                    let fam = if ["mono", "courier", "consol", "menlo", "monaco", "inconsolata", "code"].iter().any(|m| f.contains(m)) {
                        Family::Mono
                    } else if f.contains("sans") || ["arial", "helvetica", "verdana", "trebuchet", "tahoma", "gill"].iter().any(|m| f.contains(m)) {
                        Family::Sans
                    } else if f.contains("serif") || ["times", "georgia", "palatino", "garamond", "book"].iter().any(|m| f.contains(m)) {
                        Family::Serif
                    } else {
                        continue; // a font we can't classify: try the next
                    };
                    self.family = Some(fam);
                    break;
                }
            }
            "white-space" => self.pre = Some(matches!(v, "pre" | "pre-wrap" | "pre-line" | "break-spaces")),
            "list-style" | "list-style-type" => self.list_style_none = Some(v.split_whitespace().any(|w| w == "none")),
            "margin-top" => self.margin[0] = len(v),
            "margin-right" => self.margin[1] = len(v),
            "margin-bottom" => self.margin[2] = len(v),
            "margin-left" => self.margin[3] = len(v),
            "font-style" => self.italic = Some(matches!(v, "italic" | "oblique")),
            "font-weight" => {
                self.bold = match v {
                    "bold" | "bolder" => Some(true),
                    "normal" | "lighter" => Some(false),
                    n => n.parse::<u16>().ok().map(|w| w >= 600).or(self.bold),
                }
            }
            "font-variant" | "font-variant-caps" => self.small_caps = Some(v.contains("small-caps")),
            "font-size" => self.font_size = font_size(v).or(self.font_size),
            "display" => {
                self.display_none = Some(v == "none");
                self.display = Some(match v {
                    "none" => Display::None,
                    "inline" | "inline-block" | "inline-flex" | "contents" => Display::Inline,
                    "list-item" => Display::ListItem,
                    _ => Display::Block,
                });
            }
            // `all: initial` resets what we track to its initial value
            // (`inherit` is what non-inherited properties do anyway here).
            "all" if matches!(v, "initial" | "unset" | "revert") => {
                let zero = Some(Len::Em(0.0));
                *self = Decls {
                    text_align: Some(TextAlign::Left),
                    text_indent: zero,
                    margin: [zero; 4],
                    italic: Some(false),
                    bold: Some(false),
                    small_caps: Some(false),
                    font_size: Some(1.0),
                    ..Decls::default()
                };
            }
            "page-break-before" | "break-before" => self.break_before = Some(matches!(v, "always" | "page" | "left" | "right")),
            "page-break-after" | "break-after" => self.break_after = Some(matches!(v, "always" | "page" | "left" | "right")),
            _ => {}
        }
    }
}

/// `margin`/`padding` shorthand: one to four lengths.
fn four(v: &str) -> Option<[Option<Len>; 4]> {
    let vals: Vec<Option<Len>> = v.split_whitespace().map(len).collect();
    Some(match vals.as_slice() {
        [a] => [*a, *a, *a, *a],
        [a, b] => [*a, *b, *a, *b],
        [a, b, c] => [*a, *b, *c, *b],
        [a, b, c, d, ..] => [*a, *b, *c, *d],
        [] => return None,
    })
}

fn number(s: &str) -> Option<f32> {
    s.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn len(v: &str) -> Option<Len> {
    let v = v.trim();
    if v == "auto" {
        return Some(Len::Auto);
    }
    if v == "0" {
        return Some(Len::Em(0.0));
    }
    let (num, unit) = v.split_at(v.find(|c: char| c.is_ascii_alphabetic() || c == '%').unwrap_or(v.len()));
    let n = number(num)?;
    Some(match unit {
        "em" | "rem" => Len::Em(n),
        "ex" => Len::Em(n / 2.0),
        "px" => Len::Em(n / 16.0),
        "pt" => Len::Em(n / 12.0),
        "%" => Len::Pct(n),
        _ => return None,
    })
}

fn font_size(v: &str) -> Option<f32> {
    Some(match v {
        "xx-small" => 0.6,
        "x-small" => 0.75,
        "small" | "smaller" => 0.89,
        "medium" => 1.0,
        "large" | "larger" => 1.2,
        "x-large" => 1.5,
        "xx-large" => 2.0,
        _ => match len(v)? {
            Len::Em(e) => e,
            Len::Pct(p) => p / 100.0,
            Len::Auto => return None,
        },
    })
}

/// One element in a selector: `tag#id.class.class` (any part optional).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compound {
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
}

/// What a selector is matched against: an element's name, id and classes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Element<'a> {
    pub tag: Cow<'a, str>,
    pub id: Option<&'a str>,
    /// The class attribute as written (space-separated).
    pub class: &'a str,
}

impl Element<'_> {
    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.class.split_ascii_whitespace()
    }
}

impl Compound {
    fn matches(&self, e: &Element) -> bool {
        self.tag.as_ref().is_none_or(|t| *t == e.tag)
            && self.id.as_ref().is_none_or(|i| e.id == Some(i.as_str()))
            && self.classes.iter().all(|c| e.classes().any(|k| k == c))
    }

    fn parse(s: &str) -> Option<Self> {
        if s.is_empty() || s.contains([':', '[', '+', '~', '(']) {
            return None; // unsupported
        }
        let mut c = Compound::default();
        let mut rest = s;
        let head_end = rest.find(['.', '#']).unwrap_or(rest.len());
        let tag = &rest[..head_end];
        if !tag.is_empty() && tag != "*" {
            c.tag = Some(tag.to_ascii_lowercase());
        }
        rest = &rest[head_end..];
        while let Some(kind) = rest.chars().next() {
            let body = &rest[1..];
            let end = body.find(['.', '#']).unwrap_or(body.len());
            let name = body[..end].to_string();
            if name.is_empty() {
                return None;
            }
            if kind == '#' {
                c.id = Some(name);
            } else {
                c.classes.push(name);
            }
            rest = &body[end..];
        }
        Some(c)
    }
}

/// Compounds left to right, joined by descendant (or, approximated, child) combinators.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selector {
    parts: Vec<Compound>,
}

impl Selector {
    pub fn parse(s: &str) -> Option<Self> {
        let parts: Option<Vec<Compound>> = s.replace('>', " ").split_whitespace().map(Compound::parse).collect();
        let parts = parts?;
        (!parts.is_empty()).then_some(Self { parts })
    }

    /// (ids, classes, tags): CSS specificity.
    pub fn specificity(&self) -> (u16, u16, u16) {
        self.parts.iter().fold((0, 0, 0), |(a, b, c), p| {
            (a + p.id.is_some() as u16, b + p.classes.len() as u16, c + p.tag.is_some() as u16)
        })
    }

    /// Does it match the last element of `path` (root first)?
    pub fn matches(&self, path: &[Element]) -> bool {
        path.split_last().is_some_and(|(elem, ancestors)| self.matches_up(elem, ancestors.iter().rev()))
    }

    /// Does this select `elem`, whose ancestors are `up` (innermost first)?
    pub fn matches_up<'e, 'x: 'e>(&self, elem: &Element, mut up: impl Iterator<Item = &'e Element<'x>>) -> bool {
        let Some((last, ancestors_sel)) = self.parts.split_last() else { return false };
        // Each earlier compound must match some ancestor, in order, going up
        // (the nearest match is always the best choice).
        last.matches(elem) && ancestors_sel.iter().rev().all(|sel| up.any(|e| sel.matches(e)))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub selector: Selector,
    pub decls: Decls,
    /// Position in the cascade, for ties in specificity.
    pub order: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stylesheet {
    pub rules: Vec<Rule>,
    /// Rule indices by what their rightmost compound needs, so an element is
    /// only tested against rules that could select it.
    index: Index,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Index {
    by_id: BTreeMap<String, Vec<u32>>,
    by_class: BTreeMap<String, Vec<u32>>,
    by_tag: BTreeMap<String, Vec<u32>>,
    any: Vec<u32>,
}

impl Index {
    fn add(&mut self, i: u32, sel: &Selector) {
        let Some(last) = sel.parts.last() else { return };
        // The most selective requirement: any one of them must hold.
        let list = if let Some(id) = &last.id {
            self.by_id.entry(id.clone()).or_default()
        } else if let Some(c) = last.classes.first() {
            self.by_class.entry(c.clone()).or_default()
        } else if let Some(t) = &last.tag {
            self.by_tag.entry(t.clone()).or_default()
        } else {
            &mut self.any
        };
        list.push(i);
    }

    /// Rules that might select `e` (a superset of those that do).
    fn candidates<'s>(&'s self, e: &'s Element) -> impl Iterator<Item = u32> + 's {
        let get = |m: &'s BTreeMap<String, Vec<u32>>, k: &str| m.get(k).map_or(&[][..], |v| &v[..]);
        let id = e.id.map_or(&[][..], move |id| get(&self.by_id, id));
        let classes = e.classes().flat_map(move |c| get(&self.by_class, c));
        self.any.iter().chain(get(&self.by_tag, &e.tag)).chain(id).chain(classes).copied()
    }
}

impl Stylesheet {
    pub fn parse(css: &str) -> Self {
        let css = strip_comments(css);
        let mut rules = Vec::new();
        let mut rest = css.as_str();
        while let Some(open) = rest.find('{') {
            let prelude = rest[..open].trim();
            let Some(close) = matching_brace(rest, open) else { break };
            let body = &rest[open + 1..close];
            rest = &rest[close + 1..];
            // At-rules (@media, @font-face, @page...) are skipped with their blocks.
            let prelude = prelude.rsplit(';').next().unwrap_or(prelude).trim();
            if prelude.starts_with('@') {
                continue;
            }
            let decls = Decls::parse(body);
            for sel in prelude.split(',').filter_map(|s| Selector::parse(s.trim())) {
                rules.push(Rule { selector: sel, decls: decls.clone(), order: rules.len() as u32 });
            }
        }
        let mut sheet = Self { rules, index: Index::default() };
        for (i, r) in sheet.rules.iter().enumerate() {
            sheet.index.add(i as u32, &r.selector);
        }
        sheet
    }

    /// Append another sheet's rules after this one's (later sheets win ties).
    pub fn extend(&mut self, other: &Stylesheet) {
        let base = self.rules.len() as u32;
        for r in &other.rules {
            self.index.add(self.rules.len() as u32, &r.selector);
            self.rules.push(Rule { order: r.order + base, ..r.clone() });
        }
    }

    /// The declarations for the last element of `path`, in cascade order.
    pub fn cascade(&self, path: &[Element]) -> Decls {
        match path.split_last() {
            Some((elem, ancestors)) => self.cascade_up(elem, ancestors.iter().rev()),
            None => Decls::default(),
        }
    }

    /// [`cascade`](Self::cascade) for `elem` with ancestors `up` (innermost first).
    pub fn cascade_up<'e, 'x: 'e>(&self, elem: &Element, up: impl Iterator<Item = &'e Element<'x>> + Clone) -> Decls {
        if self.rules.is_empty() {
            return Decls::default();
        }
        // (A rule is listed once, under one key, so no duplicates.)
        let mut matched: Vec<&Rule> = self.index.candidates(elem).map(|i| &self.rules[i as usize]).filter(|r| r.selector.matches_up(elem, up.clone())).collect();
        matched.sort_by_key(|r| (r.selector.specificity(), r.order));
        let mut d = Decls::default();
        for r in matched {
            d.apply(&r.decls);
        }
        d
    }
}

fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        rest = rest[start + 2..].find("*/").map_or("", |e| &rest[start + 2 + e + 2..]);
    }
    out.push_str(rest);
    out
}

/// Index of the `}` closing the `{` at `open`, allowing nesting.
fn matching_brace(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in s[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + i);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn el<'a>(tag: &'a str, id: Option<&'a str>, class: &'a str) -> Element<'a> {
        Element { tag: tag.into(), id, class }
    }

    #[test]
    fn parses_rules_and_skips_what_it_cannot_use() {
        let s = Stylesheet::parse(
            "/* c */ @charset \"utf-8\"; body { text-align: justify }
             @media screen { body { margin-left: 10% } }
             p { text-indent: 1em; margin-top: 0.25em; margin-bottom: 0.25em }
             h1, h2 { text-align: center; margin-left: 15% }
             a:hover { color: red } a[href] { x: y }
             .toc { margin: 0 0 .75em 10% } strong.x { font-weight: 700 }",
        );
        let sels: Vec<_> = s.rules.iter().map(|r| r.selector.specificity()).collect();
        assert_eq!(sels, [(0, 0, 1), (0, 0, 1), (0, 0, 1), (0, 0, 1), (0, 1, 0), (0, 1, 1)], "@media and pseudo/attr selectors dropped");
        let p = &s.rules[1].decls;
        assert_eq!(p.text_indent, Some(Len::Em(1.0)));
        assert_eq!(p.margin, [Some(Len::Em(0.25)), None, Some(Len::Em(0.25)), None]);
        assert_eq!(s.rules[4].decls.margin, [Some(Len::Em(0.0)), Some(Len::Em(0.0)), Some(Len::Em(0.75)), Some(Len::Pct(10.0))]);
        assert_eq!(s.rules[5].decls.bold, Some(true));
    }

    #[test]
    fn descendant_selectors_and_specificity() {
        let s = Stylesheet::parse(
            "p { text-indent: 1em } #pg-header #pg-machine-header p { text-indent: -4em; margin-left: 4em }
             .a p { text-align: right } p { text-align: left }",
        );
        let path = vec![el("body", None, ""), el("section", Some("pg-header"), ""), el("div", Some("pg-machine-header"), "a"), el("p", None, "")];
        let d = s.cascade(&path);
        assert_eq!(d.text_indent, Some(Len::Em(-4.0)), "more specific wins");
        assert_eq!(d.margin[3], Some(Len::Em(4.0)));
        assert_eq!(d.text_align, Some(TextAlign::Right), ".a p beats the later p");
        let plain = s.cascade(&[el("body", None, ""), el("p", None, "")]);
        assert_eq!((plain.text_indent, plain.text_align), (Some(Len::Em(1.0)), Some(TextAlign::Left)));
    }

    #[test]
    fn values() {
        let d = Decls::parse("font-size: 120%; font-variant: small-caps; font-style: italic; display: none; page-break-before: always; margin: 2px 3pt");
        assert_eq!(d.font_size, Some(1.2));
        assert_eq!((d.small_caps, d.italic, d.display_none, d.break_before), (Some(true), Some(true), Some(true), Some(true)));
        assert_eq!(d.margin[0], Some(Len::Em(0.125)));
        assert_eq!(d.margin[1], Some(Len::Em(0.25)));
        assert_eq!(Decls::parse("font-size: x-large").font_size, Some(1.5));
        assert_eq!(Decls::parse("font-weight: 400").bold, Some(false));
        assert_eq!(Decls::parse("text-indent: banana").text_indent, None);
        assert_eq!(Decls::parse("font-family: PPInconsolata, Monaco, Courier New, monospace").family, Some(Family::Mono));
        assert_eq!(Decls::parse("font-family: \"Trebuchet MS\", sans-serif").family, Some(Family::Sans));
        assert_eq!(Decls::parse("font-family: MyFancyFont, serif").family, Some(Family::Serif));
        let sb = Decls::parse("border: 3px solid #aaa; padding: 1em; white-space: pre-wrap; display: block");
        assert_eq!((sb.border, sb.padding[3], sb.pre, sb.display), (Some(true), Some(Len::Em(1.0)), Some(true), Some(Display::Block)));
        assert_eq!(Decls::parse("border: none").border, Some(false));
        assert_eq!(Decls::parse("background: url(../images/h1-underline.gif) repeat-x bottom").rule_below, Some(true));
        assert_eq!(Decls::parse("border-bottom: 1px solid #aaa; border-top: 2px solid white").rule_below, Some(true));
        assert_eq!(Decls::parse("border-top: 2px solid white").rule_above, Some(false));
        let reset = Decls::parse("all: initial; margin-top: 1em");
        assert_eq!((reset.margin[0], reset.margin[3], reset.bold), (Some(Len::Em(1.0)), Some(Len::Em(0.0)), Some(false)), "later declarations still apply");
    }
}
