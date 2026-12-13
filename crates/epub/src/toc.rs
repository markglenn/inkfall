//! Table of contents: the EPUB 3 navigation document, falling back to the EPUB 2 NCX.

use alloc::{string::String, vec::Vec};

use crate::{
    Source, Zip,
    opf::Package,
    path::{dir_of, resolve},
    xml::{Event, Reader, attr, collapse, unescape},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocEntry {
    pub title: String,
    /// Resolved archive path of the content document.
    pub path: String,
    /// Element id inside that document, if the entry points mid-file.
    pub fragment: Option<String>,
    /// Nesting depth, 0 for top level.
    pub depth: u8,
}

pub fn load<S: Source>(zip: &mut Zip<S>, pkg: &Package) -> Vec<TocEntry> {
    let read = |zip: &mut Zip<S>, p: &str| zip.read(p).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
    if let Some(nav) = &pkg.nav
        && let Some(text) = read(zip, nav)
    {
        let toc = parse_nav(&text, dir_of(nav));
        if !toc.is_empty() {
            return toc;
        }
    }
    if let Some(ncx) = &pkg.ncx
        && let Some(text) = read(zip, ncx)
    {
        return parse_ncx(&text, dir_of(ncx));
    }
    Vec::new()
}

/// EPUB 3: the `<nav epub:type="toc">` list in the navigation document.
pub fn parse_nav(text: &str, base: &str) -> Vec<TocEntry> {
    let mut out = Vec::new();
    let mut in_toc = false;
    let mut nav_depth = 0; // nested <nav> elements while inside the toc nav
    let mut ol_depth: u8 = 0;
    let mut link: Option<(String, String)> = None; // (href, text so far)

    for ev in Reader::new(text) {
        match ev {
            Event::Start { name: "nav", attrs } => {
                if in_toc {
                    nav_depth += 1;
                } else if attrs.iter().any(|a| a.local == "type" && a.value.split_whitespace().any(|v| v == "toc")) {
                    in_toc = true;
                }
            }
            Event::End { name: "nav" } if in_toc => {
                if nav_depth == 0 {
                    break;
                }
                nav_depth -= 1;
            }
            Event::Start { name: "ol", .. } if in_toc => ol_depth += 1,
            Event::End { name: "ol" } if in_toc => ol_depth = ol_depth.saturating_sub(1),
            Event::Start { name: "a", attrs } if in_toc => {
                link = attr(&attrs, "href").map(|h| (String::from(h), String::new()));
            }
            Event::Text(t) => {
                if let Some((_, buf)) = link.as_mut() {
                    buf.push_str(t);
                }
            }
            Event::End { name: "a" } => {
                if let Some((href, buf)) = link.take() {
                    let (path, fragment) = resolve(base, &unescape(&href));
                    out.push(TocEntry { title: collapse(&unescape(&buf)), path, fragment, depth: ol_depth.saturating_sub(1) });
                }
            }
            _ => {}
        }
    }
    out
}

/// EPUB 2: nested `<navPoint>`s, each with a `<navLabel><text>` and a `<content src>`.
pub fn parse_ncx(text: &str, base: &str) -> Vec<TocEntry> {
    let mut out = Vec::new();
    let mut depth: u8 = 0;
    let mut in_label = false;
    let mut label = String::new();

    for ev in Reader::new(text) {
        match ev {
            Event::Start { name: "navPoint", .. } => {
                depth += 1;
                label.clear();
            }
            Event::End { name: "navPoint" } => depth = depth.saturating_sub(1),
            Event::Start { name: "text", .. } => in_label = true,
            Event::End { name: "text" } => in_label = false,
            Event::Text(t) if in_label => label.push_str(t),
            Event::Start { name: "content", attrs } if depth > 0 => {
                if let Some(src) = attr(&attrs, "src") {
                    let (path, fragment) = resolve(base, &unescape(src));
                    out.push(TocEntry { title: collapse(&unescape(&label)), path, fragment, depth: depth - 1 });
                }
            }
            _ => {}
        }
    }
    out
}
