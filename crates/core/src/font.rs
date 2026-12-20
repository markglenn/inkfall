//! Text for a 1-bit panel, exposed to embedded-graphics as a `TextRenderer`, so
//! `Text::new(..., font.style(px))` works like any other font.
//!
//! Two kinds of font file:
//! - `.ifnt` bitmap fonts (see [`crate::bitfont`]): hinted and pre-rendered on
//!   the PC at fixed sizes. Crisp; the normal case. `style(px)` uses the
//!   nearest size in the file.
//! - TrueType/OpenType outlines, rasterized by `fontdue` (unhinted) and cached
//!   per size. A fallback for fonts that haven't been converted.

use alloc::{collections::BTreeMap, vec::Vec};
use core::cell::RefCell;

use crate::bitfont::{self, LazyFont};
use inkfall_epub::Source;
use embedded_graphics::{
    pixelcolor::Gray2,
    prelude::*,
    primitives::Rectangle,
    text::{
        Baseline,
        renderer::{TextMetrics, TextRenderer},
    },
};


struct Glyph {
    xmin: i32,
    ymin: i32,
    width: usize,
    height: usize,
    advance: f32,
    coverage: Vec<u8>,
}

pub struct Font {
    kind: Kind,
}

enum Kind {
    Outline { inner: fontdue::Font, cache: RefCell<BTreeMap<(char, u16), Glyph>> },
    Bitmap(LazyFont),
}

impl Font {
    /// Load an `.ifnt` bitmap font or a TrueType/OpenType font, by content.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.starts_with(bitfont::MAGIC) {
            return Self::open(bytes.to_vec());
        }
        let inner = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default())?;
        Ok(Self { kind: Kind::Outline { inner, cache: RefCell::new(BTreeMap::new()) } })
    }

    /// Open a font file, by content. A bitmap font keeps `src` and reads each
    /// size from it on first use (see [`LazyFont`]); an outline font is read
    /// whole.
    pub fn open(mut src: impl Source + 'static) -> Result<Self, &'static str> {
        let mut magic = [0u8; 4];
        src.read_at(0, &mut magic).map_err(|_| "cannot read font file")?;
        if &magic == bitfont::MAGIC {
            return Ok(Self { kind: Kind::Bitmap(LazyFont::open(src)?) });
        }
        let len = src.size().map_err(|_| "cannot read font file")?;
        let mut bytes = alloc::vec![0u8; usize::try_from(len).map_err(|_| "font file too large")?];
        src.read_at(0, &mut bytes).map_err(|_| "cannot read font file")?;
        Self::from_bytes(&bytes)
    }

    /// For bitmap fonts, a hash of everything in the file that decides where
    /// text breaks (see [`bitfont::BitmapFont::layout_hash`]).
    pub fn layout_hash(&self) -> Option<u64> {
        match &self.kind {
            Kind::Bitmap(b) => Some(b.layout_hash()),
            Kind::Outline { .. } => None,
        }
    }

    /// For bitmap fonts: sizes whose glyph images are in memory, and the
    /// bytes of those images.
    pub fn loaded(&self) -> Option<(usize, usize)> {
        self.bitmap().map(LazyFont::loaded)
    }

    /// The bitmap font, if this is one (icons read their glyphs directly;
    /// [`bitfont::trim`] takes these).
    pub fn bitmap(&self) -> Option<&LazyFont> {
        match &self.kind {
            Kind::Bitmap(b) => Some(b),
            Kind::Outline { .. } => None,
        }
    }

    /// Keep this font's glyph images in fast memory while there's room (see
    /// [`bitfont::FastMemory`]). For the faces drawn most: book text.
    pub fn prefer_fast_memory(&self) {
        if let Some(b) = self.bitmap() {
            b.prefer_fast_memory();
        }
    }

    /// Style for drawing this font at `px` pixels per em.
    pub fn style(&self, px: u16) -> FontStyle<'_> {
        FontStyle { font: self, px, color: crate::display::INK, darkness: 0 }
    }

    /// Number of cached glyphs (for diagnostics / memory budgeting).
    pub fn cached_glyphs(&self) -> usize {
        match &self.kind {
            Kind::Outline { cache, .. } => cache.borrow().len(),
            Kind::Bitmap(_) => 0,
        }
    }

    fn with_glyph<R>(&self, c: char, px: u16, f: impl FnOnce(&Glyph) -> R) -> R {
        let Kind::Outline { inner, cache } = &self.kind else { unreachable!("outline glyph from a bitmap font") };
        let mut cache = cache.borrow_mut();
        let g = cache.entry((c, px)).or_insert_with(|| {
            let (m, coverage) = inner.rasterize(c, px as f32);
            Glyph { xmin: m.xmin, ymin: m.ymin, width: m.width, height: m.height, advance: m.advance_width, coverage }
        });
        f(g)
    }

    /// (ascent, descent, line height) in pixels; descent is negative.
    pub fn vertical_metrics(&self, px: u16) -> (i32, i32, i32) {
        let inner = match &self.kind {
            Kind::Bitmap(b) => {
                let (a, d, l) = b.vertical_metrics(px);
                return (a as i32, d as i32, l as i32);
            }
            Kind::Outline { inner, .. } => inner,
        };
        match inner.horizontal_line_metrics(px as f32) {
            Some(m) => (round(m.ascent), round(m.descent), round(m.new_line_size)),
            None => (px as i32, -(px as i32) / 4, px as i32 * 5 / 4),
        }
    }

    fn kern(&self, a: char, b: char, px: u16) -> f32 {
        match &self.kind {
            Kind::Outline { inner, .. } => inner.horizontal_kern(a, b, px as f32).unwrap_or(0.0),
            Kind::Bitmap(_) => 0.0,
        }
    }

    /// Advance width of `text` in pixels, including kerning.
    pub fn measure(&self, text: &str, px: u16) -> i32 {
        if let Some(b) = self.bitmap() {
            return bitmap_run(b.metrics(px), text, |_, _| {});
        }
        let mut x = 0.0;
        let mut prev = None;
        for c in text.chars() {
            if let Some(p) = prev {
                x += self.kern(p, c, px);
            }
            x += self.with_glyph(c, px, |g| g.advance);
            prev = Some(c);
        }
        round(x)
    }
}

/// Walk `text` with its advances, ligatures and kerning, calling
/// `f(glyph index, pen_x)` for each glyph drawn (a character the font lacks
/// draws as `?`, else nothing). Returns the total advance. The pen moves in
/// 64ths of a pixel and is rounded only for each glyph's position, so
/// rounding never piles up along the text.
fn bitmap_run(m: &bitfont::Metrics, text: &str, mut f: impl FnMut(usize, i32)) -> i32 {
    let px = |pen: i32| (pen + 32) >> 6;
    let mut pen = 0;
    // The previous character's own glyph: kerning is between real glyphs,
    // never a `?` stand-in.
    let mut prev = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let mut own = m.index(c);
        // Ligatures, as many as chain ("f" "f" "i" -> "ﬀ" "i" -> "ﬃ").
        while let (Some(a), Some(b)) = (own, chars.peek().and_then(|&n| m.index(n))) {
            let Some(l) = m.ligature_at(a, b) else { break };
            own = Some(l);
            chars.next();
        }
        if let (Some(p), Some(i)) = (prev, own) {
            pen += m.kern_at(p, i) as i32;
        }
        if let Some(i) = own.or_else(|| m.lookup(c)) {
            f(i, px(pen));
            pen += m.advance(i) as i32;
        }
        prev = own;
    }
    px(pen)
}

/// A glyph's ink `level` (0..=3) drawn at text darkness `darkness`
/// (0 Normal, 1 Dark, 2 Darker): Dark takes the lightest gray up a level,
/// Darker every in-between gray. Paper stays paper and solid ink stays solid,
/// so a glyph never grows and the layout doesn't change, as in CrossInk.
pub const fn darken(level: u8, darkness: u8) -> u8 {
    match (level, darkness) {
        (1, 1) => 2,
        (1 | 2, d) if d >= 2 => level + 1,
        _ => level,
    }
}

fn round(v: f32) -> i32 {
    // `f32::round` needs std; this is enough for pixel positions.
    if v >= 0.0 { (v + 0.5) as i32 } else { (v - 0.5) as i32 }
}

#[derive(Clone, Copy)]
pub struct FontStyle<'a> {
    pub font: &'a Font,
    pub px: u16,
    /// Text color. Partly covered pixels blend toward the opposite of it, which
    /// is the paper for black text and the ink for white text.
    pub color: Gray2,
    /// Text darkness (see [`darken`]): 0 for UI text, the setting for book text.
    pub darkness: u8,
}

impl FontStyle<'_> {
    pub fn with_color(mut self, color: Gray2) -> Self {
        self.color = color;
        self
    }

    pub fn with_darkness(mut self, darkness: u8) -> Self {
        self.darkness = darkness;
        self
    }

    pub fn measure(&self, text: &str) -> i32 {
        self.font.measure(text, self.px)
    }

    /// Draw `text` straight into the framebuffer: the same pixels as drawing
    /// it through embedded-graphics, a glyph column at a time instead of a
    /// pixel at a time. Returns the x after the text.
    pub fn draw_fast(&self, fb: &mut crate::display::Framebuffer, text: &str, position: Point, baseline: Baseline) -> i32 {
        let Some(b) = self.font.bitmap() else {
            // Outline fonts (a fallback) keep the generic path.
            return embedded_graphics::text::Text::with_baseline(text, position, *self, baseline).draw(fb).map_or(position.x, |p| p.x);
        };
        let base = self.baseline_y(position.y, baseline);
        // Ink level each glyph level becomes in this color (white text on a
        // black button inverts them).
        let eff = [0u8, 3 - self.shade(1).luma(), 3 - self.shade(2).luma(), 3 - self.shade(3).luma()];
        let eff = [0, eff[darken(1, self.darkness) as usize], eff[darken(2, self.darkness) as usize], eff[3]];
        let images = b.images(self.px);
        let width = bitmap_run(b.metrics(self.px), text, |i, pen| {
            let Some(g) = images.glyph(i) else { return };
            let (left, top) = (position.x + pen + g.left as i32, base - g.top as i32);
            let h = g.height as usize;
            let words = h.div_ceil(64);
            if words > 2 {
                return; // taller than any text size we make
            }
            for x in 0..g.width as usize {
                let (mut c, mut i, mut o) = ([0u64; 2], [0u64; 2], [0u64; 2]);
                for y in 0..h {
                    let l = g.level(x, y);
                    if l == 0 {
                        continue;
                    }
                    let (w, bit) = (y / 64, 1u64 << (y % 64));
                    let e = eff[l as usize];
                    c[w] |= bit;
                    if e >= 2 {
                        i[w] |= bit;
                    }
                    if e & 1 == 1 {
                        o[w] |= bit;
                    }
                }
                if c[0] | c[1] != 0 {
                    fb.write_column(left + x as i32, top, h, &c[..words], &i[..words], &o[..words]);
                }
            }
        });
        position.x + width
    }

    /// Color for a pixel at glyph level `level` (1..=3) of this text, after
    /// the darkness.
    fn dark_shade(&self, level: u8) -> Gray2 {
        self.shade(darken(level, self.darkness))
    }

    /// Color for a pixel at ink `level` (1..=3) of this text.
    fn shade(&self, level: u8) -> Gray2 {
        let ink = self.color.luma() as i32;
        let bg = 3 - ink;
        Gray2::new((bg + (ink - bg) * level as i32 / 3) as u8)
    }

    /// y of the alphabetic baseline for text positioned at `y` with `baseline`.
    fn baseline_y(&self, y: i32, baseline: Baseline) -> i32 {
        let (ascent, descent, _) = self.font.vertical_metrics(self.px);
        match baseline {
            Baseline::Top => y + ascent,
            Baseline::Bottom => y + descent,
            Baseline::Middle => y + (ascent + descent) / 2,
            Baseline::Alphabetic => y,
        }
    }
}

impl TextRenderer for FontStyle<'_> {
    type Color = Gray2;

    fn draw_string<D>(&self, text: &str, position: Point, baseline: Baseline, target: &mut D) -> Result<Point, D::Error>
    where
        D: DrawTarget<Color = Gray2>,
    {
        let base = self.baseline_y(position.y, baseline);
        if let Some(b) = self.font.bitmap() {
            let mut result = Ok(());
            let images = b.images(self.px);
            let width = bitmap_run(b.metrics(self.px), text, |i, pen| {
                let Some(g) = images.glyph(i).filter(|_| result.is_ok()) else { return };
                let (left, top) = (position.x + pen + g.left as i32, base - g.top as i32);
                let pixels = (0..g.height as usize).flat_map(move |y| {
                    (0..g.width as usize).filter_map(move |x| {
                        let level = g.level(x, y);
                        (level > 0).then(|| Pixel(Point::new(left + x as i32, top + y as i32), self.dark_shade(level)))
                    })
                });
                result = target.draw_iter(pixels);
            });
            result?;
            return Ok(Point::new(position.x + width, position.y));
        }
        let mut pen = position.x as f32;
        let mut prev = None;
        for c in text.chars() {
            if let Some(p) = prev {
                pen += self.font.kern(p, c, self.px);
            }
            let origin_x = round(pen);
            let advance = self.font.with_glyph(c, self.px, |g| {
                let top = base - g.ymin - g.height as i32;
                let left = origin_x + g.xmin;
                // Coverage to ink level, rounding: under 1/6 is paper.
                let pixels = g.coverage.iter().enumerate().filter_map(|(i, &a)| {
                    let level = ((a as u32 * 3 + 127) / 255) as u8;
                    let (x, y) = ((i % g.width) as i32, (i / g.width) as i32);
                    (level > 0).then(|| Pixel(Point::new(left + x, top + y), self.dark_shade(level)))
                });
                target.draw_iter(pixels).map(|_| g.advance)
            })?;
            pen += advance;
            prev = Some(c);
        }
        Ok(Point::new(round(pen), position.y))
    }

    fn draw_whitespace<D>(&self, width: u32, position: Point, _: Baseline, _: &mut D) -> Result<Point, D::Error>
    where
        D: DrawTarget<Color = Gray2>,
    {
        Ok(position + Point::new(width as i32, 0))
    }

    fn measure_string(&self, text: &str, position: Point, baseline: Baseline) -> TextMetrics {
        let width = self.measure(text);
        let (ascent, descent, _) = self.font.vertical_metrics(self.px);
        let top = self.baseline_y(position.y, baseline) - ascent;
        TextMetrics {
            bounding_box: Rectangle::new(Point::new(position.x, top), Size::new(width.max(0) as u32, (ascent - descent) as u32)),
            next_position: position + Point::new(width, 0),
        }
    }

    fn line_height(&self) -> u32 {
        self.font.vertical_metrics(self.px).2 as u32
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::display::Framebuffer;
    use embedded_graphics::text::Text;

    /// Liberation Sans (SIL OFL 1.1), vendored for hermetic tests.
    pub(crate) const TEST_FONT: &[u8] = include_bytes!("../tests/fixtures/LiberationSans-Regular.ttf");

    #[test]
    fn ligatures_apply_in_measuring_and_drawing() {
        let font = Font::from_bytes(&crate::bitfont::tests::with_ligatures().encode()).unwrap();
        // ﬁ 6; ﬀ 7; ﬀ+i chains to ﬃ 9; f+l has no ligature: 4 + 3.
        assert_eq!(font.measure("fi", 24), 6);
        assert_eq!(font.measure("ff", 24), 7);
        assert_eq!(font.measure("ffi", 24), 9);
        assert_eq!(font.measure("fl", 24), 7);
        assert_eq!(font.measure("ifi", 24), 3 + 6);
        // Drawing walks the same glyphs.
        let b = font.bitmap().unwrap();
        let m = b.metrics(24);
        let mut drawn = Vec::new();
        bitmap_run(m, "affix", |i, pen| drawn.push((i, pen)));
        let at = |c| m.lookup(c).unwrap();
        // "a" and "x" aren't in the font (drawn as ?); "ffi" chains to ﬃ.
        assert_eq!(drawn, [(at('?'), 0), (at('\u{FB03}'), 7), (at('?'), 16)]);
    }

    #[test]
    fn fractional_advances_add_up_before_rounding() {
        // 'V' 6.5 px and kerning -0.25 px: three in a row are at 0, 6.25
        // and 12.5, drawn at 0, 6 and 13 (no error piling up), 19 wide.
        let mut sample = crate::bitfont::tests::sample();
        for s in &mut sample.sizes {
            s.glyphs.iter_mut().filter(|g| g.codepoint == 'V' as u32).for_each(|g| g.advance = 416);
            s.kerning = alloc::vec![('V' as u32, 'V' as u32, -16)];
        }
        let font = Font::from_bytes(&sample.encode()).unwrap();
        let m = font.bitmap().unwrap().metrics(24);
        let mut pens = Vec::new();
        assert_eq!(bitmap_run(m, "VVV", |_, pen| pens.push(pen)), 19);
        assert_eq!(pens, [0, 6, 13]);
        assert_eq!(font.measure("VVV", 24), 19);
    }

    #[test]
    fn measures_and_kerns() {
        let f = Font::from_bytes(TEST_FONT).unwrap();
        assert!(f.measure("WWW", 20) > f.measure("iii", 20));
        assert_eq!(f.measure("", 20), 0);
        // Kerning: "AV" is tighter than "A" + "V" measured apart.
        assert!(f.measure("AV", 40) < f.measure("A", 40) + f.measure("V", 40));
    }

    #[test]
    fn draws_ink_and_caches_glyphs() {
        let f = Font::from_bytes(TEST_FONT).unwrap();
        let mut fb = Framebuffer::new();
        let end = Text::with_baseline("Hello", Point::new(10, 10), f.style(24), Baseline::Top).draw(&mut fb).unwrap();
        assert!(end.x > 10 + 40);
        assert!(fb.as_bytes().iter().any(|b| *b != 0xFF), "something was drawn");
        assert_eq!(f.cached_glyphs(), 4, "H, e, l, o");
    }

    #[test]
    fn darkness_darkens_only_the_soft_edges() {
        let row = |d| [0, 1, 2, 3].map(|l| darken(l, d));
        assert_eq!(row(0), [0, 1, 2, 3]);
        assert_eq!(row(1), [0, 2, 2, 3], "Dark: the lightest gray up a level");
        assert_eq!(row(2), [0, 2, 3, 3], "Darker: every in-between gray");
    }

    #[test]
    fn bitmap_fonts_measure_kern_and_draw() {
        let f = Font::from_bytes(&crate::bitfont::tests::sample().encode()).unwrap();
        // A=10, V=6, kern -1; unknown chars fall back to '?' (7).
        assert_eq!(f.measure("AV", 24), 15);
        assert_eq!(f.measure("A~", 24), 17);
        assert_eq!(f.vertical_metrics(22), (24, -6, 30), "nearest size");
        let mut fb = Framebuffer::new();
        let end = Text::with_baseline("A", Point::new(10, 30), f.style(24), Baseline::Alphabetic).draw(&mut fb).unwrap();
        // The fast path agrees, in black and in white-on-black, at every baseline.
        for (color, bg) in [(crate::display::INK, crate::display::PAPER), (crate::display::PAPER, crate::display::INK)] {
            for (baseline, darkness) in [Baseline::Top, Baseline::Middle, Baseline::Bottom, Baseline::Alphabetic].into_iter().flat_map(|b| (0..3).map(move |d| (b, d))) {
                let (mut a, mut b) = (Framebuffer::new(), Framebuffer::new());
                a.clear(bg).unwrap();
                b.clear(bg).unwrap();
                let st = f.style(24).with_color(color).with_darkness(darkness);
                let x = st.draw_fast(&mut a, "Wave, jig & quiz!", Point::new(-3, 30), baseline);
                let p = Text::with_baseline("Wave, jig & quiz!", Point::new(-3, 30), st, baseline).draw(&mut b).unwrap();
                assert!(a.as_bytes() == b.as_bytes() && a.gray_plane() == b.gray_plane(), "{baseline:?} darkness {darkness}");
                assert_eq!(x, p.x);
            }
        }
        assert_eq!(end.x, 20);
        // 'A' is an 8x8 box from x=11 (left 1), rows 22..30 (top 8 above baseline 30).
        assert!(fb.is_ink(11, 22) && fb.is_ink(18, 29));
        assert!(!fb.is_ink(10, 22) && !fb.is_ink(19, 29) && !fb.is_ink(11, 30));
    }
}
