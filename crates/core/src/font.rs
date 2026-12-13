//! TrueType/OpenType text for a 1-bit panel.
//!
//! `fontdue` rasterizes glyph outlines; we cache each glyph per pixel size,
//! threshold its coverage to ink/paper, and expose it to embedded-graphics as a
//! `TextRenderer`, so `Text::new(..., font.style(px))` works like any other font.

use alloc::{collections::BTreeMap, vec::Vec};
use core::cell::RefCell;

use embedded_graphics::{
    pixelcolor::BinaryColor,
    prelude::*,
    primitives::Rectangle,
    text::{
        Baseline,
        renderer::{TextMetrics, TextRenderer},
    },
};

/// Coverage (0-255) at or above which a pixel becomes ink. Slightly below the
/// midpoint keeps thin serifs and hairlines from vanishing at reading sizes.
pub const DEFAULT_THRESHOLD: u8 = 110;

struct Glyph {
    xmin: i32,
    ymin: i32,
    width: usize,
    height: usize,
    advance: f32,
    coverage: Vec<u8>,
}

pub struct Font {
    inner: fontdue::Font,
    cache: RefCell<BTreeMap<(char, u16), Glyph>>,
}

impl Font {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        let inner = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default())?;
        Ok(Self { inner, cache: RefCell::new(BTreeMap::new()) })
    }

    /// Style for drawing this font at `px` pixels per em.
    pub fn style(&self, px: u16) -> FontStyle<'_> {
        FontStyle { font: self, px, color: BinaryColor::On, threshold: DEFAULT_THRESHOLD }
    }

    /// Number of cached glyphs (for diagnostics / memory budgeting).
    pub fn cached_glyphs(&self) -> usize {
        self.cache.borrow().len()
    }

    fn with_glyph<R>(&self, c: char, px: u16, f: impl FnOnce(&Glyph) -> R) -> R {
        let mut cache = self.cache.borrow_mut();
        let g = cache.entry((c, px)).or_insert_with(|| {
            let (m, coverage) = self.inner.rasterize(c, px as f32);
            Glyph { xmin: m.xmin, ymin: m.ymin, width: m.width, height: m.height, advance: m.advance_width, coverage }
        });
        f(g)
    }

    /// (ascent, descent, line height) in pixels; descent is negative.
    pub fn vertical_metrics(&self, px: u16) -> (i32, i32, i32) {
        match self.inner.horizontal_line_metrics(px as f32) {
            Some(m) => (round(m.ascent), round(m.descent), round(m.new_line_size)),
            None => (px as i32, -(px as i32) / 4, px as i32 * 5 / 4),
        }
    }

    fn kern(&self, a: char, b: char, px: u16) -> f32 {
        self.inner.horizontal_kern(a, b, px as f32).unwrap_or(0.0)
    }

    /// Advance width of `text` in pixels, including kerning.
    pub fn measure(&self, text: &str, px: u16) -> i32 {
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

fn round(v: f32) -> i32 {
    // `f32::round` needs std; this is enough for pixel positions.
    if v >= 0.0 { (v + 0.5) as i32 } else { (v - 0.5) as i32 }
}

#[derive(Clone, Copy)]
pub struct FontStyle<'a> {
    pub font: &'a Font,
    pub px: u16,
    pub color: BinaryColor,
    pub threshold: u8,
}

impl FontStyle<'_> {
    pub fn with_color(mut self, color: BinaryColor) -> Self {
        self.color = color;
        self
    }

    pub fn measure(&self, text: &str) -> i32 {
        self.font.measure(text, self.px)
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
    type Color = BinaryColor;

    fn draw_string<D>(&self, text: &str, position: Point, baseline: Baseline, target: &mut D) -> Result<Point, D::Error>
    where
        D: DrawTarget<Color = BinaryColor>,
    {
        let base = self.baseline_y(position.y, baseline);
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
                let pixels = g.coverage.iter().enumerate().filter(|(_, a)| **a >= self.threshold).map(|(i, _)| {
                    let (x, y) = ((i % g.width) as i32, (i / g.width) as i32);
                    Pixel(Point::new(left + x, top + y), self.color)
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
        D: DrawTarget<Color = BinaryColor>,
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
}
