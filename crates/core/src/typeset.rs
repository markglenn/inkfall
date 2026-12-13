//! Typesetting EPUB chapters: styled blocks to positioned lines, then pages.
//!
//! Each block becomes lines of words placed at absolute x positions (already
//! justified or centred), so drawing a page is just drawing its pieces. A word
//! can mix styles ("*Pequod*'s"); each style run is a separate piece.

use alloc::{collections::BTreeMap, vec::Vec};
use core::ops::Range;

use inkfall_epub::{
    content::{Block, Chapter, Kind, Style},
    css::TextAlign,
};

use crate::{
    font::Font,
    hyphen::Hyphenator,
    text::{Item, Join, break_items, words},
};

/// What typesetting needs from the outside: the font for a text style
/// (falling back when a style is missing) and, optionally, a hyphenator.
pub trait Faces {
    fn face(&self, style: Style) -> &Font;
    fn hyphenator(&self) -> Option<&Hyphenator> {
        None
    }
}

/// Where a piece's text comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Byte range in the block's text.
    Text { start: u32, end: u32 },
    /// Fixed text the typesetter adds (scene-break ornaments, placeholders).
    Fixed(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    /// Left edge, relative to the text column.
    pub x: i16,
    pub source: Source,
    pub style: Style,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TLine {
    /// Index of the block this line belongs to.
    pub block: usize,
    pub px: u16,
    /// Distance from the line's top to its baseline.
    pub ascent: i32,
    /// Baseline-to-baseline height.
    pub height: i32,
    /// Extra space above, dropped at the top of a page.
    pub gap_before: i32,
    /// Start a new page here (chapter headings).
    pub page_break_before: bool,
    /// Don't leave this line last on a page (headings).
    pub keep_with_next: bool,
    pub pieces: Vec<Piece>,
}

impl TLine {
    pub fn text<'a>(&self, piece: &Piece, chapter: &'a Chapter) -> &'a str {
        match piece.source {
            Source::Text { start, end } => &chapter.blocks[self.block].text[start as usize..end as usize],
            Source::Fixed(s) => s,
        }
    }
}

pub struct Geometry {
    /// Text column width in pixels.
    pub width: i32,
    /// Body text size.
    pub px: u16,
    /// Hyphenate justified text (when the book's language has patterns).
    pub hyphenate: bool,
}

/// Widest word gap justification may make, as a fraction of the font size
/// (1 em, as in print). Lines that would need more are set ragged.
pub fn max_gap(px: u16) -> i32 {
    px as i32
}

fn leading(px: u16) -> i32 {
    px as i32 * 145 / 100
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Justify,
    Left,
    Center,
    Right,
}

/// What the book's CSS changes about a block, resolved to pixels; unset
/// values fall back to the kind's built-in defaults.
struct Resolved {
    px: Option<u16>,
    align: Option<Align>,
    indent: Option<i32>,
    left: Option<i32>,
    right: Option<i32>,
    gap: Option<i32>,
}

/// Nearest whole pixel (`f32::round` needs std).
fn px_round(v: f32) -> i32 {
    if v < 0.0 { (v - 0.5) as i32 } else { (v + 0.5) as i32 }
}

/// Bitmap fonts come in even sizes from 16 to 40 px.
fn snap_px(px: f32) -> u16 {
    ((px / 2.0 + 0.5) as u16 * 2).clamp(16, 40)
}

fn resolve(b: &Block, body: u16, width: i32) -> Resolved {
    let c = &b.css;
    let px = c.font_size.map(|f| snap_px(f * body as f32));
    let em = px.unwrap_or(body) as f32;
    let w = width as f32;
    let side = |m: inkfall_epub::content::Margin| m.set.then(|| px_round(m.to_px(em, w)));
    Resolved {
        px,
        align: c.align.map(|a| match a {
            TextAlign::Left => Align::Left,
            TextAlign::Right => Align::Right,
            TextAlign::Center => Align::Center,
            TextAlign::Justify => Align::Justify,
        }),
        indent: c.indent.map(|l| px_round(l.to_px(em, w))),
        left: side(c.margin_left),
        right: side(c.margin_right),
        gap: c.margin_top.map(|l| px_round(l.to_px(em, w))),
    }
}

/// Lay out a whole chapter.
pub fn typeset(ch: &Chapter, faces: &impl Faces, g: &Geometry) -> Vec<TLine> {
    let mut out = Vec::new();
    // Break points per distinct word: most words repeat many times in a chapter.
    let mut cache: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let cache = &mut cache;
    let mut prev: Option<&Kind> = None;
    for (bi, b) in ch.blocks.iter().enumerate() {
        let body = g.px;
        let em = body as i32;
        let first = out.is_empty();
        let r = resolve(b, body, g.width);
        // Side margins: CSS's if given, else the kind's; never squeeze the
        // column below half its width.
        let (def_left, def_right) = if b.kind == Kind::Quote { (em, em) } else { (0, 0) };
        let (mut left, mut right) = (r.left.unwrap_or(def_left).max(0), r.right.unwrap_or(def_right).max(0));
        let indent_of = |default: i32| r.indent.unwrap_or(default);
        let squeeze = |left: &mut i32, right: &mut i32| {
            let excess = *left + *right - g.width / 2;
            if excess > 0 {
                let cut_l = excess * *left / (*left + *right);
                *left -= cut_l;
                *right -= excess - cut_l;
            }
        };
        squeeze(&mut left, &mut right);
        let start = out.len();
        match &b.kind {
            Kind::Heading(level) => {
                let px = r.px.unwrap_or(match level {
                    1 => body + 8,
                    2 => body + 4,
                    3 => body + 2,
                    _ => body,
                });
                let indent = indent_of(0);
                let left = left.max(-indent);
                set_block(&mut out, cache, bi, b, faces, g, px, g.width - left - right, indent, left, r.align.unwrap_or(Align::Center));
                if let Some(l) = out.get_mut(start) {
                    l.gap_before = if first { 0 } else { r.gap.unwrap_or(leading(body)) };
                    l.page_break_before = *level <= 2 && !matches!(prev, Some(Kind::Heading(_)));
                }
                for l in &mut out[start..] {
                    l.keep_with_next = true;
                }
                // A little air between a heading and the text after it.
                if let Some(l) = out.last_mut() {
                    l.height += leading(body) / 2;
                }
            }
            Kind::Para | Kind::Quote => {
                let px = r.px.unwrap_or(body);
                let align = r.align.unwrap_or(Align::Justify);
                let after_para = matches!(prev, Some(k) if *k == b.kind);
                // No indent on the first paragraph after a heading, break or
                // quote (even if the CSS asks for one), and none on centred or
                // right-aligned text; hanging (negative) indents always apply.
                let indent = match indent_of(if b.kind == Kind::Para { em * 3 / 2 } else { 0 }) {
                    i if i < 0 => i,
                    _ if !after_para || matches!(align, Align::Center | Align::Right) => 0,
                    i => i,
                };
                let left = left.max(-indent);
                set_block(&mut out, cache, bi, b, faces, g, px, g.width - left - right, indent, left, align);
                let default_gap = if b.kind == Kind::Quote && !after_para { leading(body) / 2 } else { 0 };
                if let Some(l) = out.get_mut(start) {
                    l.gap_before = if first { 0 } else { r.gap.unwrap_or(default_gap) };
                }
            }
            Kind::Pre => set_block(&mut out, cache, bi, b, faces, g, r.px.unwrap_or(body), g.width - left - right, 0, left, Align::Left),
            Kind::Break => out.push(fixed_line(bi, "*     *     *", Style::default(), faces, body, g.width, leading(body) / 2)),
            Kind::Image(_) => out.push(fixed_line(bi, "[illustration]", Style { italic: true, ..Style::default() }, faces, body, g.width, leading(body) / 2)),
        }
        if b.css.break_before
            && let Some(l) = out.get_mut(start)
        {
            l.page_break_before = true;
        }
        prev = Some(&b.kind);
    }
    out
}

fn fixed_line(block: usize, text: &'static str, style: Style, faces: &impl Faces, px: u16, width: i32, gap: i32) -> TLine {
    let f = faces.face(style);
    let w = f.measure(text, px);
    TLine {
        block,
        px,
        ascent: f.vertical_metrics(px).0,
        height: leading(px),
        gap_before: gap,
        page_break_before: false,
        keep_with_next: false,
        pieces: alloc::vec![Piece { x: ((width - w) / 2) as i16, source: Source::Fixed(text), style }],
    }
}

/// Part of a word between break opportunities: its style runs (byte range,
/// style, width), total width, and what joins it to the next fragment.
struct Frag {
    pieces: Vec<(Range<usize>, Style, i32)>,
    width: i32,
    join: Join,
}

/// Set one block's text into lines and append them. `\n` forces a break.
#[allow(clippy::too_many_arguments)]
fn set_block<'t>(
    out: &mut Vec<TLine>,
    cache: &mut BTreeMap<&'t str, Vec<usize>>,
    bi: usize,
    b: &'t Block,
    faces: &impl Faces,
    g: &Geometry,
    px: u16,
    width: i32,
    indent: i32,
    margin: i32,
    align: Align,
) {
    let regular = faces.face(Style::default());
    let space = regular.measure(" ", px);
    let ascent = regular.vertical_metrics(px).0;
    let hyph = if g.hyphenate && align == Align::Justify { faces.hyphenator() } else { None };
    let mut offset = 0;
    let segments: Vec<&str> = b.text.split('\n').collect();
    for (si, seg) in segments.iter().enumerate() {
        let base = offset;
        offset += seg.len() + 1;
        let mut frags: Vec<Frag> = Vec::new();
        for (start, w) in words(seg) {
            let breaks: &[usize] = match hyph {
                Some(h) if !w.contains('\u{ad}') => cache.entry(w).or_insert_with(|| h.breaks(w)),
                _ => &[],
            };
            fragments(b, base + start, w, faces, px, breaks, &mut frags);
        }
        if frags.is_empty() {
            // An empty segment (two <br>s in a row) is a blank line.
            out.push(TLine { block: bi, px, ascent, height: leading(px), gap_before: 0, page_break_before: false, keep_with_next: false, pieces: Vec::new() });
            continue;
        }
        let items: Vec<Item> = frags.iter().map(|f| Item { width: f.width, break_before: false, hard_after: false, join: f.join }).collect();
        let first_indent = if si == 0 { indent } else { 0 };
        for (li, br) in break_items(&items, space, width - first_indent, width).iter().enumerate() {
            let x0 = margin + if li == 0 { first_indent } else { 0 };
            let avail = width - if li == 0 { first_indent } else { 0 };
            let line = &frags[br.items.clone()];
            let last = line.last().expect("lines are never empty");
            let last_style = last.pieces.last().map_or(Style::default(), |p| p.1);
            let hyphen_w = if br.hyphen { faces.face(last_style).measure("-", px) } else { 0 };
            // Spaces inside the line: after every fragment that ends a word, but the last.
            let gaps = line[..line.len() - 1].iter().filter(|f| f.join == Join::Space).count() as i32;
            let natural: i32 = line.iter().map(|f| f.width).sum::<i32>() + space * gaps + hyphen_w;
            let extra = avail - natural;
            let (start_x, stretch) = match align {
                // Gaps over 1 em look broken (a long word or URL couldn't fit);
                // leave such lines ragged, as printed books do.
                Align::Justify if br.justify && gaps > 0 && space * gaps + extra <= max_gap(px) * gaps => (x0, extra.max(0)),
                Align::Center => (x0 + extra.max(0) / 2, 0),
                Align::Right => (x0 + extra.max(0), 0),
                _ => (x0, 0),
            };
            let mut pieces = Vec::new();
            let mut x = start_x;
            let mut gap_i = 0;
            for (k, f) in line.iter().enumerate() {
                for (range, style, pw) in &f.pieces {
                    pieces.push(Piece { x: x as i16, source: Source::Text { start: range.start as u32, end: range.end as u32 }, style: *style });
                    x += pw;
                }
                if k + 1 < line.len() && f.join == Join::Space {
                    // Spread the stretch over the gaps without rounding drift.
                    let share = stretch * (gap_i + 1) / gaps.max(1) - stretch * gap_i / gaps.max(1);
                    x += space + share;
                    gap_i += 1;
                }
            }
            if br.hyphen {
                pieces.push(Piece { x: x as i16, source: Source::Fixed("-"), style: last_style });
            }
            out.push(TLine { block: bi, px, ascent, height: leading(px), gap_before: 0, page_break_before: false, keep_with_next: false, pieces });
        }
    }
}

/// Split the word at `start` (byte offset in the block) into fragments at its
/// break opportunities: hyphenation points, soft hyphens (which are never
/// drawn) and after dashes already in the text. The last fragment joins the
/// next word with a space.
fn fragments(b: &Block, start: usize, word: &str, faces: &impl Faces, px: u16, breaks: &[usize], out: &mut Vec<Frag>) {
    const SHY: char = '\u{ad}';
    // Most words have nowhere to break: measure them whole.
    if breaks.is_empty() && !word.contains(['\u{ad}', '-', '—', '–', '/']) {
        out.push(measure_range(b, start..start + word.len(), faces, px));
        return;
    }
    // (cut offset in the word, bytes to skip there, join before the cut)
    let mut cuts: Vec<(usize, usize, Join)> = Vec::new();
    if word.contains(SHY) {
        for (i, _) in word.match_indices(SHY) {
            cuts.push((i, SHY.len_utf8(), Join::Hyphen(0)));
        }
    } else {
        cuts.extend(breaks.iter().map(|&i| (i, 0, Join::Hyphen(0))));
    }
    // Break after dashes, and after slashes (URLs, "and/or"), like browsers do.
    for (i, d) in word.match_indices(['-', '—', '–', '/']) {
        let after = i + d.len();
        if i > 0 && after < word.len() {
            cuts.push((after, 0, Join::Dash));
        }
    }
    cuts.sort_unstable_by_key(|c| c.0);
    cuts.dedup_by_key(|c| c.0);

    let mut from = 0;
    for (at, skip, join) in cuts.into_iter().chain(core::iter::once((word.len(), 0, Join::Space))) {
        if at > from {
            let mut f = measure_range(b, start + from..start + at, faces, px);
            f.join = match join {
                Join::Hyphen(_) => Join::Hyphen(faces.face(f.pieces.last().map_or(Style::default(), |p| p.1)).measure("-", px)),
                j => j,
            };
            out.push(f);
        }
        from = at + skip;
    }
    // A soft hyphen at the very end would leave the word joined to nothing.
    if let Some(f) = out.last_mut() {
        f.join = Join::Space;
    }
}

/// Split a byte range into its style runs and measure them.
fn measure_range(b: &Block, r: Range<usize>, faces: &impl Faces, px: u16) -> Frag {
    let mut pieces = Vec::new();
    for (i, span) in b.spans.iter().enumerate() {
        let end = b.spans.get(i + 1).map_or(b.text.len(), |n| n.start);
        let (s, e) = (span.start.max(r.start), end.min(r.end));
        if s < e {
            let w = faces.face(span.style).measure(&b.text[s..e], px);
            pieces.push((s..e, span.style, w));
        }
    }
    let width = pieces.iter().map(|p| p.2).sum();
    Frag { pieces, width, join: Join::Space }
}

/// Split lines into pages of at most `height` pixels: each page is a range of
/// line indices.
pub fn paginate(lines: &[TLine], height: i32) -> Vec<Range<usize>> {
    let mut pages = Vec::new();
    let mut start = 0;
    let mut y = 0;
    for (i, l) in lines.iter().enumerate() {
        let gap = if i == start { 0 } else { l.gap_before };
        let mut need = gap + l.height;
        // Keep headings with at least two lines of what follows.
        if l.keep_with_next {
            need += lines[i + 1..].iter().take_while(|n| n.keep_with_next).map(|n| n.height).sum::<i32>();
            need += lines[i + 1..].iter().skip_while(|n| n.keep_with_next).take(2).map(|n| n.height).sum::<i32>();
        }
        let breaks = i > start && (l.page_break_before || (y + need > height && !(i > 0 && lines[i - 1].keep_with_next)));
        if breaks {
            pages.push(start..i);
            start = i;
            y = 0;
        }
        y += if i == start { 0 } else { l.gap_before } + l.height;
    }
    if start < lines.len() || pages.is_empty() {
        pages.push(start..lines.len());
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::tests::TEST_FONT;

    struct One(Font);
    impl Faces for One {
        fn face(&self, _: Style) -> &Font {
            &self.0
        }
    }

    struct Hyph(Font, crate::hyphen::Hyphenator);
    impl Faces for Hyph {
        fn face(&self, _: Style) -> &Font {
            &self.0
        }
        fn hyphenator(&self) -> Option<&crate::hyphen::Hyphenator> {
            Some(&self.1)
        }
    }

    /// Each line's text, with a trailing "-" where it was hyphenated.
    fn texts(lines: &[TLine], ch: &Chapter) -> alloc::vec::Vec<alloc::string::String> {
        lines.iter().map(|l| l.pieces.iter().map(|p| l.text(p, ch)).collect::<alloc::vec::Vec<_>>().join("|")).collect()
    }

    /// Parse a snippet; XML needs one root element, so wrap it in a body.
    fn chapter(html: &str) -> Chapter {
        Chapter::parse(&alloc::format!("<body>{html}</body>"), "")
    }

    fn faces() -> One {
        One(Font::from_bytes(TEST_FONT).unwrap())
    }

    #[test]
    fn justifies_to_the_column_and_styles_pieces() {
        let f = faces();
        let ch = chapter(&alloc::format!("<p>{}<i>whale</i>, the end.</p>", "word ".repeat(40)));
        let lines = typeset(&ch, &f, &Geometry { width: 300, px: 20, hyphenate: false });
        assert!(lines.len() > 2);
        // A justified middle line ends at the right edge (within rounding).
        let mid = &lines[1];
        let last = mid.pieces.last().unwrap();
        let right = last.x as i32 + f.0.measure(mid.text(last, &ch), 20);
        assert!((298..=300).contains(&right), "right edge {right}");
        // The italic run is its own piece, and the comma after it is not italic.
        let ch = &ch;
        let all: Vec<_> = lines.iter().flat_map(|l| l.pieces.iter().map(move |p| (l.text(p, ch), p.style.italic))).collect();
        assert!(all.contains(&("whale", true)) && all.contains(&(",", false)), "{all:?}");
    }

    #[test]
    fn headings_center_break_pages_and_skip_indent() {
        let f = faces();
        let ch = chapter("<p>Before.</p><p>Second para.</p><h2>CHAPTER 2</h2><p>After.</p><hr/><p>Scene.</p>");
        let lines = typeset(&ch, &f, &Geometry { width: 400, px: 20, hyphenate: false });
        let first_x = |block: usize| lines.iter().find(|l| l.block == block).unwrap().pieces[0].x;
        assert_eq!(first_x(0), 0, "first paragraph: no indent");
        assert_eq!(first_x(1), 30, "following paragraph: 1.5em indent");
        assert!(first_x(2) > 100, "heading is centred");
        assert_eq!(first_x(3), 0, "no indent after a heading");
        assert_eq!(first_x(5), 0, "no indent after a scene break");
        let pages = paginate(&lines, 700);
        assert_eq!(pages.len(), 2, "chapter heading starts a page");
        assert_eq!(lines[pages[1].start].block, 2);
    }

    #[test]
    fn follows_book_css() {
        let f = faces();
        let css = inkfall_epub::css::Stylesheet::parse(
            ".hang { text-indent: -2em; margin-left: 2em } .r { text-align: right } .c { text-align: center; text-indent: 3em }
             .big { font-size: 150%; margin-top: 1em } .brk { page-break-before: always } p { text-indent: 1em }",
        );
        let html = "<body><p>Lead.</p><p>Second.</p><p class='hang'>Hanging indent paragraph that wraps onto more lines than one.</p>\
                    <p class='r'>Right.</p><p class='c'>Centred.</p><p class='big'>Big.</p><p class='brk'>New page.</p></body>";
        let ch = Chapter::parse_styled(html, "", &css);
        let lines = typeset(&ch, &f, &Geometry { width: 400, px: 20, hyphenate: false });
        let of = |block: usize| lines.iter().filter(move |l| l.block == block);
        let x = |block: usize, n: usize| of(block).nth(n).unwrap().pieces[0].x as i32;
        assert_eq!(x(0, 0), 0, "no indent after the start, even with CSS asking");
        assert_eq!(x(1, 0), 20, "CSS 1em indent replaces the default 1.5em");
        assert_eq!((x(2, 0), x(2, 1)), (0, 40), "hanging indent");
        let right = of(3).next().unwrap();
        let end = right.pieces[0].x as i32 + f.face(Style::default()).measure("Right.", 20);
        assert!((396..=400).contains(&end), "right-aligned ends at the margin: {end}");
        assert!(x(4, 0) > 150, "centred, and centred text gets no indent");
        let big = of(5).next().unwrap();
        assert_eq!((big.px, big.gap_before), (30, 30), "150% of 20px; 1em at that size");
        assert!(of(6).next().unwrap().page_break_before);
    }

    #[test]
    fn pages_fill_and_keep_headings_with_text() {
        let f = faces();
        let html = alloc::format!("{}<h3>Section</h3><p>Text after the heading.</p>", "<p>Line.</p>".repeat(20));
        let lines = typeset(&chapter(&html), &f, &Geometry { width: 400, px: 20, hyphenate: false });
        let h = lines[0].height;
        // Room for exactly 21 lines: the heading would be last on page 1, so it moves.
        let pages = paginate(&lines, h * 21 + 5);
        assert_eq!(lines[pages[1].start].block, 20, "heading moved to the next page");
        assert!(pages.iter().all(|p| !p.is_empty()));
        assert_eq!(paginate(&[], 100), alloc::vec![0..0], "empty chapter still has a page");
    }

    #[test]
    fn hopelessly_loose_lines_stay_ragged() {
        let f = faces();
        // "and formats:" then a word too long to join them: justifying would
        // leave a huge gap, so the line is set ragged instead.
        let ch = chapter("<p>Other information and formats: www.gutenberg.org/ebooks/2701/extra/long/path</p>");
        let lines = typeset(&ch, &f, &Geometry { width: 400, px: 20, hyphenate: false });
        let space = f.0.measure(" ", 20);
        let first = &lines[0];
        let gaps: Vec<i32> = first.pieces.windows(2).map(|w| w[1].x as i32 - w[0].x as i32 - f.0.measure(first.text(&w[0], &ch), 20)).collect();
        assert!(gaps.iter().all(|&g| g == space), "{gaps:?}");
    }

    #[test]
    fn hyphenates_justified_text() {
        let f = Hyph(Font::from_bytes(TEST_FONT).unwrap(), crate::hyphen::Hyphenator::english());
        let html = "<p>The circumnavigation of extraordinary oceans demonstrated unquestionable determination, \
                    notwithstanding considerable uncertainty regarding navigational responsibilities.</p>";
        let ch = chapter(html);
        let on = typeset(&ch, &f, &Geometry { width: 260, px: 20, hyphenate: true });
        let t = texts(&on, &ch);
        let hyphenated: alloc::vec::Vec<_> = t.iter().filter(|l| l.ends_with("|-")).collect();
        assert!(!hyphenated.is_empty(), "{t:#?}");
        // Every line except the last fills the column: hyphenation evens the spacing.
        let off = typeset(&ch, &f, &Geometry { width: 260, px: 20, hyphenate: false });
        assert!(texts(&off, &ch).iter().all(|l| !l.ends_with("|-")), "no hyphens when off");
        // Headings are never hyphenated (they are centred, not justified).
        let h = chapter("<h1>Circumnavigational responsibilities</h1>");
        let ht = texts(&typeset(&h, &f, &Geometry { width: 200, px: 20, hyphenate: true }), &h);
        assert!(ht.iter().all(|l| !l.ends_with("|-")), "{ht:?}");
    }

    #[test]
    fn soft_hyphens_and_dashes_break_without_drawing_extra() {
        let f = faces();
        let ch = chapter("<p>aaaa bbbb cccc whale\u{ad}bone sperm-whale ddd&#8212;eee</p>");
        // Narrow enough that every break opportunity is needed.
        let lines = typeset(&ch, &f, &Geometry { width: 60, px: 20, hyphenate: false });
        let t = texts(&lines, &ch).join(" / ");
        assert!(!t.contains('\u{ad}'), "soft hyphens are never drawn: {t}");
        assert!(t.contains("whale|-"), "a soft hyphen breaks with a visible hyphen: {t}");
        assert!(t.contains("sperm-") && !t.contains("sperm-|-"), "an existing hyphen breaks without another: {t}");
    }

    #[test]
    fn line_breaks_and_quotes() {
        let f = faces();
        let ch = chapter("<blockquote><p>one<br/>two</p></blockquote>");
        let lines = typeset(&ch, &f, &Geometry { width: 400, px: 20, hyphenate: false });
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].pieces[0].x, 20, "quotes are inset by 1em");
        assert_eq!(lines[1].text(&lines[1].pieces[0], &ch), "two");
    }
}


