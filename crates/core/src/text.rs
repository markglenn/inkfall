//! Paragraph layout for proportional fonts: whole-paragraph line breaking by
//! measured width, first-line indents, and justification. Lines are byte ranges into the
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
        let tokens = self.tokens(para, measure);
        if tokens.is_empty() {
            out.push(Line { range: base..base, indent: false, justify: false });
            return;
        }

        let mut items: Vec<Item> =
            tokens.iter().map(|t| Item { width: t.width, break_before: t.break_before, hard_after: t.hard_after, join: Join::Space }).collect();
        // Keep lone punctuation with its word.
        for k in 0..items.len().saturating_sub(1) {
            let (t, next) = (&tokens[k], &tokens[k + 1]);
            if !t.hard_after && !next.break_before && (opens(&para[t.start..t.end]) || closes(&para[next.start..next.end])) {
                items[k].join = Join::NoBreak;
            }
        }
        for b in break_items(&items, self.space, self.width - self.indent, self.width) {
            out.push(Line {
                range: base + tokens[b.items.start].start..base + tokens[b.items.end - 1].end,
                indent: b.items.start == 0,
                justify: b.justify,
            });
        }
    }

    /// Words of a paragraph with their widths. A word too wide for a line is cut
    /// into pieces that each fill a line (URLs, very long compounds).
    fn tokens(&self, para: &str, measure: &impl Fn(&str) -> i32) -> Vec<Token> {
        let mut out = Vec::new();
        for (ws, word) in words(para) {
            let we = ws + word.len();
            let w = measure(word);
            let avail = self.width - if out.is_empty() { self.indent } else { 0 };
            if w <= avail {
                out.push(Token { start: ws, end: we, width: w, break_before: false, hard_after: false });
                continue;
            }
            let mut start = ws;
            let mut avail = avail;
            loop {
                let mut end = start;
                for (i, c) in para[start..we].char_indices() {
                    let next = start + i + c.len_utf8();
                    if measure(&para[start..next]) > avail && end > start {
                        break;
                    }
                    end = next;
                }
                let done = end == we;
                out.push(Token {
                    start,
                    end,
                    width: measure(&para[start..end]),
                    break_before: start == ws,
                    hard_after: !done,
                });
                if done {
                    break;
                }
                start = end;
                avail = self.width;
            }
        }
        out
    }
}

/// A piece of text to set: a word, or part of one between hyphenation points.
#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub width: i32,
    /// Always starts a line.
    pub break_before: bool,
    /// Always ends a line (and that line isn't justified).
    pub hard_after: bool,
    /// What follows when the line doesn't break here.
    pub join: Join,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Join {
    /// A space: the end of a word.
    Space,
    /// A hyphenation point: breaking here adds a hyphen this wide.
    Hyphen(i32),
    /// After a hyphen already in the text ("whale-bone"): may break, adds nothing.
    Dash,
    /// Preformatted text: the spaces are in the items; may break, at no cost.
    Glue,
    /// A space that shouldn't break: before a lone closing mark ("word —",
    /// "word !") or after a lone opening one ("« word"), so no line starts
    /// with punctuation. Breaks only when nothing else fits.
    NoBreak,
}

impl Join {
    /// Followed by a space when the line doesn't break here.
    pub fn spaced(self) -> bool {
        matches!(self, Join::Space | Join::NoBreak)
    }
}

/// Breaking at a [`Join::NoBreak`]: far worse than any spacing, so it only
/// happens when the alternative is a word sticking out of the column.
const NO_BREAK_COST: i64 = 1 << 40;

/// A word that is only punctuation that belongs to what comes before it:
/// it shouldn't start a line.
pub fn closes(word: &str) -> bool {
    word.starts_with([',', '.', ';', ':', '!', '?', ')', ']', '}', '»', '›', '”', '’', '…', '—', '–', '%'])
        && !word.chars().any(char::is_alphanumeric)
}

/// A word that is only punctuation that belongs to what comes after it:
/// it shouldn't end a line.
pub fn opens(word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| matches!(c, '(' | '[' | '{' | '«' | '‹' | '“' | '‘' | '„' | '¿' | '¡'))
}

/// One line chosen by [`break_items`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Break {
    pub items: Range<usize>,
    /// Stretch the spaces to fill the line (false on a paragraph's last line
    /// and before a forced break).
    pub justify: bool,
    /// The line ends at a hyphenation point: draw a hyphen after it.
    pub hyphen: bool,
}

/// Choose all of a paragraph's line breaks together (a small version of TeX's
/// algorithm): minimise the summed squared slack of every line except the
/// last, plus a penalty per hyphen, so spacing is even down the paragraph
/// instead of one tight line followed by a loose one.
///
/// The first line is `first_avail` wide, the rest `avail`. An item wider than
/// the line gets a line of its own.
pub fn break_items(items: &[Item], space: i32, first_avail: i32, avail: i32) -> Vec<Break> {
    let mut out = Vec::new();
    break_items_into(items, space, first_avail, avail, &mut Vec::new(), &mut out);
    out
}

/// [`break_items`] into `out`, with `best` as working space (both reused).
pub fn break_items_into(items: &[Item], space: i32, first_avail: i32, avail: i32, best: &mut Vec<(i64, usize)>, out: &mut Vec<Break>) {
    let n = items.len();
    // A hyphen costs about as much as two spaces of slack: used when it helps.
    let hyphen_cost = 4 * (space as i64) * (space as i64);
    // best[i] = (cost of setting items i.., end of the line starting at i).
    best.clear();
    best.resize(n + 1, (i64::MAX, n));
    best[n] = (0, n);
    for i in (0..n).rev() {
        let room = if i == 0 { first_avail } else { avail };
        let mut width = 0;
        for j in i + 1..=n {
            let t = &items[j - 1];
            if j > i + 1 && t.break_before {
                break;
            }
            if j > i + 1 && items[j - 2].join.spaced() {
                width += space;
            }
            width += t.width;
            let (end_extra, penalty) = match t.join {
                Join::Hyphen(w) if j < n => (w, hyphen_cost),
                Join::Dash if j < n => (0, hyphen_cost / 2),
                Join::NoBreak if j < n => (0, NO_BREAK_COST),
                _ => (0, 0),
            };
            if width + end_extra > room && j > i + 1 {
                break;
            }
            let slack = (room - width - end_extra).max(0) as i64;
            let cost = if j == n || t.hard_after { 0 } else { slack * slack + penalty };
            if best[j].0 != i64::MAX && best[j].0 + cost < best[i].0 {
                best[i] = (best[j].0 + cost, j);
            }
            if t.hard_after {
                break;
            }
        }
    }
    out.clear();
    let mut i = 0;
    while i < n {
        let j = best[i].1;
        let last = &items[j - 1];
        out.push(Break { items: i..j, justify: j < n && !last.hard_after, hyphen: j < n && matches!(last.join, Join::Hyphen(_)) });
        i = j;
    }
}

struct Token {
    start: usize,
    end: usize,
    width: i32,
    /// First piece of a split word: always starts a line.
    break_before: bool,
    /// Non-final piece of a split word: always ends a line.
    hard_after: bool,
}

/// Non-whitespace runs with their byte offsets.
pub fn words(s: &str) -> impl Iterator<Item = (usize, &str)> {
    s.split(char::is_whitespace).filter(|w| !w.is_empty()).map(move |w| (w.as_ptr() as usize - s.as_ptr() as usize, w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn punctuation_classes() {
        for w in [",", "—", "!", "?»", "…", "”", "),"] {
            assert!(closes(w), "{w}");
        }
        for w in ["word", "—the", "1.", "(", "«"] {
            assert!(!closes(w), "{w}");
        }
        assert!(opens("«") && opens("“") && opens("(") && !opens("(a") && !opens(""));
    }

    #[test]
    fn plain_text_keeps_punctuation_on_the_line() {
        // "aaaa bbbb —": the dash would fit only on the next line; it
        // takes "bbbb" with it.
        let l = layout(10, 0);
        let text = "aaaa bbbb — cccc";
        let lines = l.wrap(text, |s| s.chars().count() as i32 * 10);
        for ln in &lines {
            assert!(!text[ln.range.clone()].starts_with('—'), "{lines:?}");
        }
        // Nothing else fits: a dash too wide to join may still break.
        let lines = layout(4, 0).wrap("aaaa —", |s| s.chars().count() as i32 * 10);
        assert_eq!(lines.len(), 2);
    }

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
    fn balances_spacing_across_lines() {
        // Greedy would give "aaa bb" / "c dd" / ... with ragged slack; the
        // whole-paragraph breaker evens it out.
        let l = layout(6, 0);
        let got = texts("aaa b cc dd e ff", &l);
        let slack: Vec<i32> = got[..got.len() - 1].iter().map(|t| 6 - t.chars().count() as i32).collect();
        assert!(slack.iter().max().unwrap() - slack.iter().min().unwrap() <= 1, "{got:?}");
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
