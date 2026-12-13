//! Hyphenation by Liang's algorithm (as in TeX) with the US English patterns
//! from the TeX hyphenation project (`data/hyph-en-us*`, see its LICENSE).
//!
//! Patterns are letters with digits between them ("a1b2c"); for every
//! substring of ".word." that matches a pattern, its digits raise the value of
//! the gap they sit in. A gap with an odd value may break.

use alloc::vec::Vec;

const PATTERNS: &str = include_str!("../data/hyph-en-us.pat.txt");
const EXCEPTIONS: &str = include_str!("../data/hyph-en-us.hyp.txt");

/// Letters that must stay before the first break / after the last one.
pub const LEFT_MIN: usize = 2;
pub const RIGHT_MIN: usize = 3;

/// The patterns as a trie, flattened into arrays: node `n` has children
/// `edges[nodes[n].0 ..][.. nodes[n].1]` (letter, child), sorted by letter,
/// and, if a pattern ends there, its values at `values[nodes[n].2 ..]`.
pub struct Hyphenator {
    nodes: Vec<(u32, u8, u32)>,
    edges: Vec<(u8, u32)>,
    /// All pattern values (one more than each pattern's letter count), concatenated.
    values: Vec<u8>,
    /// Exception words: lowercase letters and their break offsets.
    exceptions: Vec<(Vec<u8>, Vec<usize>)>,
}

const NO_VALUES: u32 = u32::MAX;

impl Default for Hyphenator {
    fn default() -> Self {
        Self::english()
    }
}

impl Hyphenator {
    /// US English (about 5,000 patterns; ~100 KB of RAM once loaded).
    pub fn english() -> Self {
        Self::new(PATTERNS, EXCEPTIONS)
    }

    /// Build from pattern text (whitespace-separated) and exceptions (words with
    /// `-` at the allowed breaks).
    pub fn new(patterns: &str, exceptions: &str) -> Self {
        // Build a plain trie first: children per node, then flatten it.
        let mut kids: Vec<Vec<(u8, u32)>> = alloc::vec![Vec::new()];
        let mut ends: Vec<u32> = alloc::vec![NO_VALUES];
        let mut values = Vec::new();
        for p in patterns.split_whitespace() {
            let vo = values.len() as u32;
            let mut pending = 0u8;
            let mut node = 0usize;
            for b in p.bytes() {
                if b.is_ascii_digit() {
                    pending = b - b'0';
                    continue;
                }
                values.push(pending);
                pending = 0;
                node = match kids[node].iter().find(|e| e.0 == b) {
                    Some(e) => e.1 as usize,
                    None => {
                        let child = kids.len();
                        kids.push(Vec::new());
                        ends.push(NO_VALUES);
                        kids[node].push((b, child as u32));
                        child
                    }
                };
            }
            values.push(pending);
            ends[node] = vo;
        }
        let mut nodes = Vec::with_capacity(kids.len());
        let mut edges = Vec::new();
        for (k, end) in kids.iter_mut().zip(&ends) {
            k.sort_unstable();
            nodes.push((edges.len() as u32, k.len() as u8, *end));
            edges.extend_from_slice(k);
        }
        let mut h = Self { nodes, edges, values, exceptions: Vec::new() };
        for w in exceptions.split_whitespace() {
            let mut word = Vec::new();
            let mut breaks = Vec::new();
            for b in w.bytes() {
                if b == b'-' {
                    breaks.push(word.len());
                } else {
                    word.push(b.to_ascii_lowercase());
                }
            }
            h.exceptions.push((word, breaks));
        }
        h
    }

    fn child(&self, node: usize, letter: u8) -> Option<usize> {
        let (start, n, _) = self.nodes[node];
        let kids = &self.edges[start as usize..start as usize + n as usize];
        kids.binary_search_by_key(&letter, |e| e.0).ok().map(|i| kids[i].1 as usize)
    }

    /// Byte offsets in `word` where it may be broken (a hyphen goes before the
    /// character at that offset). Leading and trailing punctuation is ignored;
    /// words with anything but ASCII letters in between aren't hyphenated.
    pub fn breaks(&self, word: &str) -> Vec<usize> {
        let b = word.as_bytes();
        let start = b.iter().position(|c| c.is_ascii_alphabetic()).unwrap_or(b.len());
        let end = b.iter().rposition(|c| c.is_ascii_alphabetic()).map_or(start, |e| e + 1);
        let core = &b[start..end];
        if core.len() < LEFT_MIN + RIGHT_MIN || !core.iter().all(u8::is_ascii_alphabetic) {
            return Vec::new();
        }
        let lower: Vec<u8> = core.iter().map(u8::to_ascii_lowercase).collect();
        if let Some((_, breaks)) = self.exceptions.iter().find(|(w, _)| *w == lower) {
            return breaks.iter().map(|&p| start + p).collect();
        }

        // ".word." and one value per gap.
        let mut w = Vec::with_capacity(lower.len() + 2);
        w.push(b'.');
        w.extend_from_slice(&lower);
        w.push(b'.');
        let mut vals = alloc::vec![0u8; w.len() + 1];
        // From each start, walk down the trie as far as the letters match.
        for i in 0..w.len() {
            let mut node = 0;
            for (depth, &letter) in w[i..].iter().enumerate() {
                let Some(next) = self.child(node, letter) else { break };
                node = next;
                let vo = self.nodes[node].2;
                if vo != NO_VALUES {
                    let pv = &self.values[vo as usize..vo as usize + depth + 2];
                    for (k, &v) in pv.iter().enumerate() {
                        vals[i + k] = vals[i + k].max(v);
                    }
                }
            }
        }
        // Breaking before core letter p is the gap before w[p + 1].
        (LEFT_MIN..=core.len() - RIGHT_MIN).filter(|&p| vals[p + 1] % 2 == 1).map(|p| start + p).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;

    fn show(h: &Hyphenator, word: &str) -> String {
        let breaks = h.breaks(word);
        let mut out = String::new();
        for (i, c) in word.char_indices() {
            if breaks.contains(&i) {
                out.push('-');
            }
            out.push(c);
        }
        out
    }

    #[test]
    fn hyphenates_like_tex() {
        let h = Hyphenator::english();
        assert_eq!(show(&h, "hyphenation"), "hy-phen-ation");
        assert_eq!(show(&h, "circumnavigation"), "cir-cum-nav-i-ga-tion");
        assert_eq!(show(&h, "Ishmael,"), "Ish-mael,", "capitals and punctuation");
        assert_eq!(show(&h, "whale"), "whale", "too short to break");
        assert_eq!(show(&h, "associate"), "as-so-ciate", "exception list");
        assert_eq!(show(&h, "naïve"), "naïve", "non-ASCII is left alone");
        assert!(h.breaks("").is_empty() && h.breaks("1851").is_empty());
    }

    #[test]
    fn respects_minimums() {
        let h = Hyphenator::english();
        for w in ["unbelievable", "extraordinary", "magnificently", "Pequod"] {
            let n = w.len();
            for &p in &h.breaks(w) {
                assert!(p >= LEFT_MIN && p <= n - RIGHT_MIN, "{w}: {p}");
            }
        }
    }
}
