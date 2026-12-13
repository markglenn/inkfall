//! Paragraph layout for proportional fonts: greedy line breaking by measured
//! width, first-line indents, and justification. Lines are byte ranges into the
//! source text, so laying out a chapter doesn't copy it.

use alloc::vec::Vec;
use core::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub range: Range<usize>,
    /// First line of a paragraph: starts after the indent.
    pub indent: bool,
    /// Stretch inter-word space to fill the measure (false for a paragraph's last line).
    pub justify: bool,
}

pub struct Layout {
    /// Line width in pixels.
    pub width: i32,
    /// First-line indent in pixels.
    pub indent: i32,
    /// Width of one space in pixels.
    pub space: i32,
}

impl Layout {
    /// Break `text` into lines. Each source line is a paragraph; blank source
    /// lines are kept as empty lines. `measure` returns a string's width in pixels.
    pub fn wrap(&self, text: &str, measure: impl Fn(&str) -> i32) -> Vec<Line> {
        let mut out = Vec::new();
        let mut base = 0;
        for raw in text.split_inclusive('\n') {
            let para = raw.trim_end_matches(['\n', '\r']);
            self.paragraph(para, base, &measure, &mut out);
            base += raw.len();
        }
        out
    }

    fn paragraph(&self, para: &str, base: usize, measure: &impl Fn(&str) -> i32, out: &mut Vec<Line>) {
        let first = out.len();
        // Line being built: byte range in `para` and its natural width.
        let mut cur: Option<(usize, usize, i32)> = None;

        for (ws, word) in words(para) {
            let we = ws + word.len();
            let w = measure(word);
            let avail = self.width - if out.len() == first { self.indent } else { 0 };
            if let Some((ls, le, lw)) = cur {
                if lw + self.space + w <= avail {
                    cur = Some((ls, we, lw + self.space + w));
                    continue;
                }
                out.push(Line { range: base + ls..base + le, indent: out.len() == first, justify: true });
            }
            // Start a new line with this word, splitting it if it alone is too wide.
            let avail = self.width - if out.len() == first { self.indent } else { 0 };
            cur = Some(self.start_line(para, ws, we, w, avail, base, first, measure, out));
        }

        match cur {
            Some((s, e, _)) => out.push(Line { range: base + s..base + e, indent: out.len() == first, justify: false }),
            None => out.push(Line { range: base..base, indent: false, justify: false }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_line(
        &self,
        para: &str,
        ws: usize,
        we: usize,
        w: i32,
        mut avail: i32,
        base: usize,
        first: usize,
        measure: &impl Fn(&str) -> i32,
        out: &mut Vec<Line>,
    ) -> (usize, usize, i32) {
        if w <= avail {
            return (ws, we, w);
        }
        // Hard-break an over-long word (URLs, very long compounds) at the last
        // character that still fits, always taking at least one character.
        let mut start = ws;
        loop {
            let rest = &para[start..we];
            let mut end = start;
            for (i, c) in rest.char_indices() {
                let next = start + i + c.len_utf8();
                if measure(&para[start..next]) > avail && end > start {
                    break;
                }
                end = next;
            }
            if end == we {
                return (start, we, measure(&para[start..we]));
            }
            out.push(Line { range: base + start..base + end, indent: out.len() == first, justify: false });
            start = end;
            avail = self.width;
        }
    }
}

/// Non-whitespace runs with their byte offsets.
pub fn words(s: &str) -> impl Iterator<Item = (usize, &str)> {
    s.split(char::is_whitespace).filter(|w| !w.is_empty()).map(move |w| (w.as_ptr() as usize - s.as_ptr() as usize, w))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10 px per character, 10 px spaces: widths behave like the old column count.
    fn layout(cols: i32, indent_cols: i32) -> Layout {
        Layout { width: cols * 10, indent: indent_cols * 10, space: 10 }
    }

    fn lines(text: &str, l: &Layout) -> Vec<(String, bool, bool)> {
        l.wrap(text, |s| s.chars().count() as i32 * 10)
            .into_iter()
            .map(|ln| (text[ln.range].to_string(), ln.indent, ln.justify))
            .collect()
    }

    fn texts(text: &str, l: &Layout) -> Vec<String> {
        lines(text, l).into_iter().map(|t| t.0).collect()
    }

    #[test]
    fn wraps_on_word_boundaries() {
        assert_eq!(texts("the quick brown fox jumps", &layout(10, 0)), ["the quick", "brown fox", "jumps"]);
    }

    #[test]
    fn indent_shortens_first_line_only() {
        assert_eq!(texts("the quick brown fox jumps", &layout(10, 2)), ["the", "quick", "brown fox", "jumps"]);
    }

    #[test]
    fn last_line_of_paragraph_is_not_justified() {
        let got = lines("aa bb cc\ndd", &layout(5, 0));
        assert_eq!(
            got,
            [
                ("aa bb".into(), true, true),
                ("cc".into(), false, false),
                ("dd".into(), true, false),
            ]
        );
    }

    #[test]
    fn keeps_paragraph_breaks() {
        assert_eq!(texts("one\n\ntwo\r\nthree", &layout(20, 0)), ["one", "", "two", "three"]);
    }

    #[test]
    fn hard_splits_long_words() {
        assert_eq!(texts("abcdefghij xy", &layout(4, 0)), ["abcd", "efgh", "ij", "xy"]);
    }

    #[test]
    fn measures_chars_not_bytes() {
        assert_eq!(texts("héllo wörld", &layout(5, 0)), ["héllo", "wörld"]);
    }

    #[test]
    fn collapses_runs_of_spaces_at_breaks() {
        assert_eq!(texts("aa    bb", &layout(3, 0)), ["aa", "bb"]);
    }

    #[test]
    fn real_font_lines_fit_the_measure() {
        let font = crate::font::Font::from_bytes(crate::font::tests::TEST_FONT).unwrap();
        let px = 22;
        let l = Layout { width: 300, indent: 30, space: font.measure(" ", px) };
        let text = "It was larger than she had expected. Not a settlement, but a capital.";
        for ln in l.wrap(text, |s| font.measure(s, px)) {
            let w = font.measure(&text[ln.range.clone()], px) + if ln.indent { l.indent } else { 0 };
            assert!(w <= l.width, "{:?} is {w}px", &text[ln.range]);
        }
    }
}
