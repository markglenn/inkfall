//! Resolving the relative, possibly percent-encoded hrefs inside an EPUB.

use alloc::{string::String, vec::Vec};

/// Directory part of a path inside the archive ("OEBPS/content.opf" -> "OEBPS/").
pub fn dir_of(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..=i])
}

/// Resolve `href` against `base_dir`. Returns the archive path and the fragment
/// (`#id`), if any.
pub fn resolve(base_dir: &str, href: &str) -> (String, Option<String>) {
    let (href, frag) = match href.split_once('#') {
        Some((h, f)) => (h, Some(String::from(f))),
        None => (href, None),
    };
    let decoded = percent_decode(href);
    let joined = if decoded.starts_with('/') { decoded } else { alloc::format!("{base_dir}{decoded}") };
    let mut parts: Vec<&str> = Vec::new();
    for seg in joined.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    (parts.join("/"), frag)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h << 4 | l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_paths() {
        assert_eq!(resolve("OEBPS/", "text/ch1.xhtml#p3"), ("OEBPS/text/ch1.xhtml".into(), Some("p3".into())));
        assert_eq!(resolve("OEBPS/text/", "../images/c.jpg"), ("OEBPS/images/c.jpg".into(), None));
        assert_eq!(resolve("", "./a%20b.xhtml"), ("a b.xhtml".into(), None));
        assert_eq!(dir_of("OEBPS/content.opf"), "OEBPS/");
        assert_eq!(dir_of("content.opf"), "");
    }
}
