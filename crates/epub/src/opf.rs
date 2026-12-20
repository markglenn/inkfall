//! `META-INF/container.xml` and the OPF package document.

use alloc::{string::String, vec::Vec};

use crate::{
    path::{dir_of, resolve},
    xml::{Event, Reader, attr, collapse, html_to_text, unescape},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    /// Resolved archive path.
    pub path: String,
    pub media_type: String,
    pub properties: String,
}

#[derive(Debug, Default, Clone)]
pub struct Package {
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub language: Option<String>,
    pub description: Option<String>,
    pub manifest: Vec<Item>,
    /// Reading order: archive paths of the content documents.
    pub spine: Vec<String>,
    pub cover: Option<Item>,
    /// EPUB 3 navigation document.
    pub nav: Option<String>,
    /// EPUB 2 NCX table of contents.
    pub ncx: Option<String>,
}

/// Path of the package document named by `container.xml`.
pub fn rootfile(container: &str) -> Option<String> {
    Reader::new(container).find_map(|ev| match ev {
        Event::Start { name: "rootfile", attrs } => attr(&attrs, "full-path").map(|p| resolve("", p).0),
        _ => None,
    })
}

impl Package {
    pub fn parse(opf: &str, opf_path: &str) -> Self {
        let base = dir_of(opf_path);
        let mut pkg = Package::default();
        let mut cover_meta: Option<String> = None;
        let mut spine_ids: Vec<String> = Vec::new();
        let mut toc_id: Option<String> = None;
        // Metadata element whose text we're collecting, and the text so far.
        let mut capture: Option<(&str, String)> = None;

        for ev in Reader::new(opf) {
            match ev {
                Event::Start { name, attrs } => match name {
                    "title" | "creator" | "language" | "description" => capture = Some((name, String::new())),
                    "meta" if attr(&attrs, "name") == Some("cover") => cover_meta = attr(&attrs, "content").map(String::from),
                    "item" => {
                        let (Some(id), Some(href)) = (attr(&attrs, "id"), attr(&attrs, "href")) else { continue };
                        pkg.manifest.push(Item {
                            id: String::from(id),
                            path: resolve(base, &unescape(href)).0,
                            media_type: String::from(attr(&attrs, "media-type").unwrap_or("")),
                            properties: String::from(attr(&attrs, "properties").unwrap_or("")),
                        });
                    }
                    "spine" => toc_id = attr(&attrs, "toc").map(String::from),
                    "itemref" => {
                        if let Some(id) = attr(&attrs, "idref") {
                            spine_ids.push(String::from(id));
                        }
                    }
                    _ => {}
                },
                Event::Text(t) => {
                    if let Some((_, buf)) = capture.as_mut() {
                        buf.push_str(t);
                    }
                }
                Event::End { name } => {
                    if let Some((field, buf)) = capture.take_if(|(f, _)| *f == name) {
                        let value = unescape(&buf);
                        let value = collapse(&if field == "description" { html_to_text(&value) } else { value });
                        if value.is_empty() {
                            continue;
                        }
                        match field {
                            "title" if pkg.title.is_none() => pkg.title = Some(value),
                            "creator" => pkg.authors.push(value),
                            "language" if pkg.language.is_none() => pkg.language = Some(value),
                            "description" if pkg.description.is_none() => pkg.description = Some(value),
                            _ => {}
                        }
                    }
                }
            }
        }

        let by_id = |id: &str| pkg.manifest.iter().find(|i| i.id == id).cloned();
        pkg.spine = spine_ids.iter().filter_map(|id| by_id(id)).map(|i| i.path).collect();
        let has_prop = |i: &Item, p: &str| i.properties.split_whitespace().any(|x| x == p);
        pkg.nav = pkg.manifest.iter().find(|i| has_prop(i, "nav")).map(|i| i.path.clone());
        pkg.ncx = toc_id
            .and_then(|id| by_id(&id))
            .or_else(|| pkg.manifest.iter().find(|i| i.media_type == "application/x-dtbncx+xml").cloned())
            .map(|i| i.path);
        pkg.cover = pkg
            .manifest
            .iter()
            .find(|i| has_prop(i, "cover-image"))
            .cloned()
            .or_else(|| cover_meta.and_then(|id| by_id(&id)))
            .or_else(|| {
                pkg.manifest
                    .iter()
                    .find(|i| i.media_type.starts_with("image/") && i.id.to_ascii_lowercase().contains("cover"))
                    .cloned()
            });
        pkg
    }
}
