//! A forgiving pull reader over `xmlparser`: start tags with their attributes,
//! end tags and text. It stops quietly at the first syntax error, so a broken
//! file yields whatever came before the damage instead of nothing.

use alloc::{string::String, vec::Vec};
use xmlparser::{ElementEnd, Token, Tokenizer};

#[derive(Debug, Clone, Copy)]
pub struct Attr<'a> {
    pub prefix: &'a str,
    pub local: &'a str,
    pub value: &'a str,
}

#[derive(Debug)]
pub enum Event<'a> {
    Start { name: &'a str, attrs: Vec<Attr<'a>> },
    End { name: &'a str },
    /// Raw text; pass through [`unescape`] before showing it.
    Text(&'a str),
}

pub struct Reader<'a> {
    tok: Tokenizer<'a>,
    open: Option<(&'a str, Vec<Attr<'a>>)>,
    pending_end: Option<&'a str>,
}

impl<'a> Reader<'a> {
    pub fn new(text: &'a str) -> Self {
        Self { tok: Tokenizer::from(text), open: None, pending_end: None }
    }
}

impl<'a> Iterator for Reader<'a> {
    type Item = Event<'a>;

    fn next(&mut self) -> Option<Event<'a>> {
        if let Some(name) = self.pending_end.take() {
            return Some(Event::End { name });
        }
        loop {
            match self.tok.next()?.ok()? {
                Token::ElementStart { local, .. } => self.open = Some((local.as_str(), Vec::new())),
                Token::Attribute { prefix, local, value, .. } => {
                    if let Some((_, attrs)) = self.open.as_mut() {
                        attrs.push(Attr { prefix: prefix.as_str(), local: local.as_str(), value: value.as_str() });
                    }
                }
                Token::ElementEnd { end, .. } => match end {
                    ElementEnd::Open => {
                        let (name, attrs) = self.open.take()?;
                        return Some(Event::Start { name, attrs });
                    }
                    ElementEnd::Empty => {
                        let (name, attrs) = self.open.take()?;
                        self.pending_end = Some(name);
                        return Some(Event::Start { name, attrs });
                    }
                    ElementEnd::Close(_, local) => return Some(Event::End { name: local.as_str() }),
                },
                Token::Text { text } | Token::Cdata { text, .. } => return Some(Event::Text(text.as_str())),
                _ => {}
            }
        }
    }
}

/// Value of the attribute with local name `local`.
pub fn attr<'a>(attrs: &[Attr<'a>], local: &str) -> Option<&'a str> {
    attrs.iter().find(|a| a.local == local).map(|a| a.value)
}

/// [`unescape`], borrowing text that has no entities.
pub fn unescape_cow(s: &str) -> alloc::borrow::Cow<'_, str> {
    if s.contains('&') { alloc::borrow::Cow::Owned(unescape(s)) } else { alloc::borrow::Cow::Borrowed(s) }
}

/// Resolve character and the common named entities. Unknown entities are kept as written.
pub fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        // Bytes, not a slice of the text: the 12th byte can be inside a
        // character (a bare "&" before "’" or Chinese text).
        let Some(semi) = rest.as_bytes()[..rest.len().min(12)].iter().position(|&b| b == b';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..semi];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            // Common HTML names that show up in hand-made EPUBs despite XHTML.
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "hellip" => Some('…'),
            "lsquo" => Some('‘'),
            "rsquo" => Some('’'),
            "ldquo" => Some('“'),
            "rdquo" => Some('”'),
            "copy" => Some('©'),
            "shy" => Some('\u{ad}'),
            _ => {
                let num = if let Some(h) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                    u32::from_str_radix(h, 16).ok()
                } else {
                    ent.strip_prefix('#').and_then(|d| d.parse().ok())
                };
                num.and_then(char::from_u32)
            }
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Collapse runs of whitespace to single spaces and trim the ends.
pub fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for w in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::unescape;

    #[test]
    fn a_bare_ampersand_before_wide_characters() {
        // The 12th byte after "&" falls inside a character: once a panic.
        assert_eq!(unescape("Smith & Co.—’s"), "Smith & Co.—’s");
        assert_eq!(unescape("&紅樓夢頌讚;"), "&紅樓夢頌讚;");
        assert_eq!(unescape("a &amp; b &mdash; c"), "a & b — c");
    }
}
