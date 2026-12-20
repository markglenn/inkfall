//! Convert a TrueType/OpenType font into an Inkfall bitmap font (`.ifnt`):
//! the conversion itself, `no_std`, so the PC tool (`inkfall-fontgen`) and,
//! later, the device run the same code and make the same files.
//!
//! Glyphs come from FreeType, through [`FreeType`]: the PC implements it with
//! the system's FreeType, the device with FreeType built for it. Text quality
//! comes first, so it is FreeType, hinting and all, on both.
//!
//! FreeType renders every glyph with hinting in true black-and-white mode, so
//! stems snap to whole pixels and every "i" has the same stem. With 2 bits
//! per pixel it also renders anti-aliased, and the two are merged: the
//! black-and-white rendering decides which pixels are black (levels 2-3), the
//! anti-aliased one only adds soft gray edges (levels 1-2). Fast 1-bit
//! refreshes therefore still show the crisp rendering.
//!
//! With [`Render::Aa`] it renders anti-aliased only, the way CrossPoint and
//! CrossInk do, and sorts each pixel's coverage into the four levels at
//! [`Options::levels`] (out of 255; default a quarter, half and three
//! quarters, like theirs). The black-and-white plane is then levels 2-3: the
//! half-covered pixels and darker. Shapes stay true to the outline instead of
//! snapping to whole pixels.
//!
//! Kerning comes from shaping each letter pair with rustybuzz, which reads
//! modern GPOS kerning as well as the old `kern` table. Shaping plans are
//! made once per script and reused: building one per pair was most of the
//! time.
//!
//! Ligatures, as CrossPoint does them: shaping a letter pair (then a
//! ligature plus a letter) that comes out as one glyph with a codepoint of
//! its own (U+FB01 "ﬁ") gives a pair -> ligature entry, and that glyph is
//! rendered with the rest. Ligatures without a codepoint can't be listed.

#![no_std]

extern crate alloc;

use alloc::{
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::cell::RefCell;

use inkfall_core::bitfont::{BitmapFont, Glyph, Size};
use rustybuzz::{Direction, Language, Script, ShapePlan, UnicodeBuffer, script};

/// FreeType's load flags ([`FreeType::load`]), as in `freetype.h`.
pub mod load {
    pub const NO_HINTING: u32 = 1 << 1;
    pub const RENDER: u32 = 1 << 2;
    pub const FORCE_AUTOHINT: u32 = 1 << 5;
    /// `FT_LOAD_TARGET_LIGHT`.
    pub const TARGET_LIGHT: u32 = 1 << 16;
    /// `FT_LOAD_TARGET_MONO`.
    pub const TARGET_MONO: u32 = 2 << 16;
}

/// A glyph to load: by character, or by glyph index (ligatures the font
/// doesn't map to a codepoint).
#[derive(Clone, Copy, Debug)]
pub enum GlyphRef {
    Char(char),
    Index(u32),
}

/// A size's metrics, in 26.6 fixed point (`FT_Size_Metrics`).
#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub ascender: i64,
    pub descender: i64,
    pub height: i64,
}

/// A loaded glyph (`FT_GlyphSlot`): its bitmap, as FreeType left it, and
/// advances.
pub struct Slot<'a> {
    /// `rows` rows `pitch` bytes apart: 1 bit per pixel MSB first for a
    /// mono rendering, else a byte of coverage each.
    pub buffer: &'a [u8],
    pub width: usize,
    pub rows: usize,
    pub pitch: usize,
    pub left: i32,
    pub top: i32,
    /// Hinted advance, 26.6.
    pub advance_x: i64,
    /// Unhinted advance, 16.16.
    pub linear_hori_advance: i64,
}

/// One face of a font in FreeType: what the conversion needs of it.
pub trait FreeType {
    /// Font units per em.
    fn em_size(&self) -> i32;
    /// The glyph index of `c`; 0 if the font doesn't have it.
    fn char_index(&self, c: char) -> u32;
    /// Pick a variable font's instance: each axis given gets its value,
    /// clamped to its range, the rest keep their defaults. Returns the
    /// values set, in the order given.
    fn set_axes(&mut self, axes: &[([u8; 4], f32)]) -> Result<Vec<([u8; 4], f64)>, String>;
    /// `FT_Set_Pixel_Sizes(0, px)`, then the size's metrics.
    fn set_pixel_size(&mut self, px: u16) -> Result<Metrics, String>;
    /// `FT_Load_Char` or `FT_Load_Glyph` with `flags` (see [`load`]), then,
    /// if `render`, `FT_Render_Glyph` in `FT_RENDER_MODE_NORMAL`.
    fn load(&mut self, glyph: GlyphRef, flags: u32, render: bool) -> Result<Slot<'_>, String>;
}

/// Sizes the UI and reader use today; extra reader sizes for a font-size setting.
pub const DEFAULT_SIZES: &[u16] = &[16, 18, 20, 22, 24, 26, 28, 32, 40];

/// Punctuation and symbols every character set gets.
const COMMON: &[(u32, u32)] = &[(0x20, 0x7E), (0xA0, 0xFF), (0x2010, 0x2027), (0x2030, 0x203A), (0x20AC, 0x20AC), (0x2122, 0x2122), (0x2190, 0x2193)];

/// The ranges of a character set: latin, latin-ext, cyrillic, greek or all.
/// Characters the font lacks are skipped.
pub fn charset(name: &str) -> Result<Vec<(u32, u32)>, String> {
    let latin_ext = [(0x100, 0x17F), (0x180, 0x24F), (0x1E00, 0x1EFF)];
    let cyrillic = [(0x400, 0x4FF)];
    let greek = [(0x370, 0x3FF)];
    let extra: Vec<(u32, u32)> = match name {
        "latin" => vec![(0x100, 0x17F)],
        "latin-ext" => latin_ext.to_vec(),
        "cyrillic" => [&latin_ext[..1], &cyrillic].concat(),
        "greek" => [&latin_ext[..1], &greek].concat(),
        "all" => [&latin_ext[..], &cyrillic, &greek].concat(),
        _ => return Err(format!("unknown charset {name:?} (latin, latin-ext, cyrillic, greek, all)")),
    };
    Ok([COMMON, &extra].concat())
}

/// Characters whose pairs get kerning: letters, digits, common punctuation
/// and the Latin ligatures (ﬀ ﬁ ﬂ ﬃ ﬄ ﬅ ﬆ).
fn kerned(c: char) -> bool {
    c.is_ascii_graphic() || matches!(c, '‘' | '’' | '“' | '”' | '–' | '—' | '…' | '\u{FB00}'..='\u{FB06}')
}

/// Characters that may start or continue a ligature: letters.
fn ligated(c: char) -> bool {
    c.is_alphabetic() && !('\u{FB00}'..='\u{FB06}').contains(&c)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hint {
    /// FreeType's auto-hinter: consistent results for any font.
    Auto,
    /// The font's own TrueType hinting instructions, if it has any.
    Native,
    /// The auto-hinter, vertically only ([`Render::Aa`]).
    Light,
    /// None ([`Render::Aa`]).
    None,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Render {
    /// Hinted black-and-white, with anti-aliased edges added outside it.
    Mono,
    /// Anti-aliased only, coverage sorted into levels.
    Aa,
}

/// How to convert.
#[derive(Clone, Debug)]
pub struct Options {
    /// Pixel sizes, rising.
    pub sizes: Vec<u16>,
    pub hint: Hint,
    pub render: Render,
    /// Coverage (0-255) where levels 1, 2 and 3 start ([`Render::Aa`]).
    pub levels: [u8; 3],
    /// Bits per pixel: 1 or 2.
    pub bpp: u8,
    /// A variable font's axis values.
    pub axes: Vec<([u8; 4], f32)>,
    /// Codepoint ranges, inclusive.
    pub ranges: Vec<(u32, u32)>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            sizes: DEFAULT_SIZES.to_vec(),
            hint: Hint::Auto,
            render: Render::Mono,
            levels: [64, 128, 192],
            bpp: 2,
            axes: Vec::new(),
            ranges: charset("latin").expect("known"),
        }
    }
}

impl Options {
    /// Whether the options go together.
    pub fn check(&self) -> Result<(), String> {
        if self.render == Render::Mono && matches!(self.hint, Hint::Light | Hint::None) {
            return Err("--hint light and none are for --render aa".into());
        }
        if !(0 < self.levels[0] && self.levels[0] < self.levels[1] && self.levels[1] < self.levels[2]) {
            return Err("--levels must rise, from above 0".into());
        }
        if !matches!(self.bpp, 1 | 2) {
            return Err("bits per pixel must be 1 or 2".into());
        }
        Ok(())
    }
}

/// How a conversion is going, for a log or a progress bar.
#[derive(Debug)]
pub enum Progress<'a> {
    /// A variable font's axis was set to this value.
    Axis { tag: [u8; 4], value: f64 },
    /// The ligatures found: (left, right, ligature) codepoints.
    Ligatures(&'a [(u32, u32, u32)]),
    /// A size is done (`done` of `of`).
    Size { size: &'a Size, done: usize, of: usize },
}

/// Convert the font in `data` (its file), open in FreeType as `face`.
pub fn convert(face: &mut impl FreeType, data: &[u8], opts: &Options, mut progress: impl FnMut(Progress)) -> Result<BitmapFont, String> {
    opts.check()?;
    if !opts.axes.is_empty() {
        for (tag, value) in face.set_axes(&opts.axes)? {
            progress(Progress::Axis { tag, value });
        }
    }
    let chars: Vec<char> =
        opts.ranges.iter().flat_map(|&(a, b)| a..=b).filter_map(char::from_u32).filter(|&c| face.char_index(c) != 0).collect();
    let shaper = Shaper::new(data, &opts.axes)?;
    let Ligatures { pairs: ligatures, unmapped } = find_ligatures(&shaper, &chars);
    // Kerning only between glyphs the font maps: shaping can't reach the
    // unmapped ligatures by codepoint.
    let mapped_ligatures: Vec<char> =
        ligatures.iter().filter_map(|l| char::from_u32(l.2)).filter(|c| !unmapped.iter().any(|u| u.0 == *c)).collect();
    let kern_units = kerning_pairs(&shaper, &[&chars[..], &mapped_ligatures].concat());
    let mut chars = chars;
    chars.extend(ligatures.iter().filter_map(|l| char::from_u32(l.2)));
    chars.sort_unstable();
    chars.dedup();
    if !ligatures.is_empty() {
        progress(Progress::Ligatures(&ligatures));
    }
    // A character by codepoint, an unmapped ligature by glyph index.
    let glyph_of = |c: char| match unmapped.iter().find(|u| u.0 == c) {
        Some(&(_, gid)) => GlyphRef::Index(gid),
        None => GlyphRef::Char(c),
    };
    let upem = face.em_size() as f32;

    let auto = if opts.hint == Hint::Auto { load::FORCE_AUTOHINT } else { 0 };
    let mono = load::RENDER | load::TARGET_MONO | auto;
    // The soft edges come from the *same* mono-hinted outline, just rendered
    // with anti-aliasing: a separately (normally) hinted outline sits up to a
    // pixel off at large sizes, which shows as a gray shadow beside stems.
    let gray = load::TARGET_MONO | auto;
    let aa = load::RENDER
        | match opts.hint {
            Hint::Auto => load::FORCE_AUTOHINT,
            Hint::Native => 0,
            Hint::Light => load::TARGET_LIGHT,
            Hint::None => load::NO_HINTING,
        };

    let mut sizes = Vec::new();
    for (done, &px) in opts.sizes.iter().enumerate() {
        let m = face.set_pixel_size(px).map_err(|e| format!("size {px}: {e}"))?;
        let mut glyphs = Vec::new();
        for &c in &chars {
            let err = |e: String| format!("glyph {c:?} at {px}px: {e}");
            if opts.render == Render::Aa {
                let slot = face.load(glyph_of(c), aa, false).map_err(err)?;
                let mut raster = Raster::coverage(&slot, opts.levels);
                // Unhinted, in 64ths of a pixel (16.16 from FreeType): text
                // adds these up exactly, so spacing stays even.
                let advance = ((slot.linear_hori_advance + 512) >> 10) as i16;
                let (w, h, bits) = raster.pack(opts.bpp);
                glyphs.push(Glyph { codepoint: c as u32, advance, left: raster.left as i16, top: raster.top as i16, width: w as u16, height: h as u16, bpp: opts.bpp, bits });
                continue;
            }
            let slot = face.load(glyph_of(c), mono, false).map_err(err)?;
            let m = Raster::from(&slot, true);
            // The hinted advance: whole pixels, in 64ths.
            let (advance, mut raster) = ((((slot.advance_x + 32) >> 6) << 6) as i16, m.clone());
            if opts.bpp == 2 {
                let slot = face.load(glyph_of(c), gray, true).map_err(err)?;
                let g = Raster::from(&slot, false);
                raster = merge(&m, &g);
            }
            let (w, h, bits) = raster.pack(opts.bpp);
            glyphs.push(Glyph { codepoint: c as u32, advance, left: raster.left as i16, top: raster.top as i16, width: w as u16, height: h as u16, bpp: opts.bpp, bits });
        }
        glyphs.sort_by_key(|g| g.codepoint);
        let scale = px as f32 / upem;
        let mut kerning: Vec<(u32, u32, i16)> =
            kern_units.iter().map(|&(a, b, units)| (a as u32, b as u32, kern_dx(units, scale, opts.render))).filter(|k| k.2 != 0).collect();
        kerning.sort_unstable();
        let (ascent, descent, height) = (m.ascender >> 6, m.descender >> 6, m.height >> 6);
        sizes.push(Size { px, ascent: ascent as i16, descent: descent as i16, line_height: height as i16, bpp: opts.bpp, glyphs, kerning });
        progress(Progress::Size { size: sizes.last().expect("just pushed"), done: done + 1, of: opts.sizes.len() });
    }
    Ok(BitmapFont { sizes, ligatures })
}

/// A rustybuzz face at the chosen axis values, with its shaping plans.
struct Shaper<'a> {
    face: rustybuzz::Face<'a>,
    /// A plan per (direction, script, language) met so far: what
    /// `rustybuzz::shape` would build afresh for every call.
    plans: RefCell<Vec<(Direction, Option<Script>, Option<Language>, ShapePlan)>>,
    /// A buffer to shape the next string in, kept between calls.
    spare: RefCell<Option<UnicodeBuffer>>,
}

impl<'a> Shaper<'a> {
    fn new(data: &'a [u8], axes: &[([u8; 4], f32)]) -> Result<Self, String> {
        let mut face = rustybuzz::Face::from_slice(data, 0).ok_or("rustybuzz can't read the font")?;
        let vars: Vec<rustybuzz::Variation> =
            axes.iter().map(|(t, v)| rustybuzz::Variation { tag: rustybuzz::ttf_parser::Tag::from_bytes(t), value: *v }).collect();
        face.set_variations(&vars);
        Ok(Self { face, plans: RefCell::new(Vec::new()), spare: RefCell::new(None) })
    }

    /// Shape `s` with the font's default features: (glyph ids, summed
    /// advance). The same as `rustybuzz::shape`, with the plan reused.
    fn shape(&self, s: &str) -> (Vec<u32>, i32) {
        let mut buf = self.spare.borrow_mut().take().unwrap_or_default();
        buf.push_str(s);
        buf.guess_segment_properties();
        // A buffer whose script can't be guessed (all punctuation) has none:
        // rustybuzz never guesses Unknown itself.
        let (direction, script, language) = (buf.direction(), Some(buf.script()).filter(|&s| s != script::UNKNOWN), buf.language());
        let mut plans = self.plans.borrow_mut();
        let i = match plans.iter().position(|p| p.0 == direction && p.1 == script && p.2 == language) {
            Some(i) => i,
            None => {
                let plan = ShapePlan::new(&self.face, direction, script, language.as_ref(), &[]);
                plans.push((direction, script, language, plan));
                plans.len() - 1
            }
        };
        let out = rustybuzz::shape_with_plan(&self.face, &plans[i].3, buf);
        let result = (out.glyph_infos().iter().map(|g| g.glyph_id).collect(), out.glyph_positions().iter().map(|p| p.x_advance).sum());
        *self.spare.borrow_mut() = Some(out.clear());
        result
    }

    /// The codepoint whose glyph is `glyph`, if any (the lowest).
    fn codepoint_of(&self, glyph: u32) -> Option<char> {
        let cmap = self.face.tables().cmap?;
        let mut found: Option<u32> = None;
        for sub in cmap.subtables.into_iter().filter(|s| s.is_unicode()) {
            sub.codepoints(|cp| {
                if sub.glyph_index(cp).is_some_and(|g| g.0 as u32 == glyph) && found.is_none_or(|f| cp < f) {
                    found = Some(cp);
                }
            });
        }
        found.and_then(char::from_u32)
    }
}

/// The standard codepoints of the common Latin ligatures, for fonts whose
/// ligature glyphs have none of their own (as in CrossPoint's converter).
const STANDARD_LIGATURES: &[(&str, char)] =
    &[("ff", '\u{FB00}'), ("fi", '\u{FB01}'), ("fl", '\u{FB02}'), ("ffi", '\u{FB03}'), ("ffl", '\u{FB04}'), ("ſt", '\u{FB05}'), ("st", '\u{FB06}')];

/// What [`find_ligatures`] found.
struct Ligatures {
    /// (left, right, ligature) codepoints, sorted by (left, right).
    pairs: Vec<(u32, u32, u32)>,
    /// Ligature glyphs filed under a standard codepoint the font doesn't
    /// map: rendered by glyph id.
    unmapped: Vec<(char, u32)>,
}

/// Letter pairs that shape to one glyph, then (ligature, letter) for letter
/// triples that do: each needs a codepoint for that glyph, its own or a
/// standard one ([`STANDARD_LIGATURES`]); others ("Th") are skipped.
fn find_ligatures(shaper: &Shaper, chars: &[char]) -> Ligatures {
    let letters: Vec<char> = chars.iter().copied().filter(|&c| ligated(c)).collect();
    let mut unmapped: Vec<(char, u32)> = Vec::new();
    let mut single = |s: &str| match shaper.shape(s).0[..] {
        [g] => shaper.codepoint_of(g).or_else(|| {
            let (_, c) = STANDARD_LIGATURES.iter().find(|l| l.0 == s)?;
            unmapped.push((*c, g));
            Some(*c)
        }),
        _ => None,
    };
    let mut pairs = Vec::new();
    let mut s = String::new();
    for &a in &letters {
        for &b in &letters {
            s.clear();
            s.extend([a, b]);
            let Some(l) = single(&s) else { continue };
            pairs.push((a as u32, b as u32, l as u32));
            for &c in &letters {
                s.truncate(a.len_utf8() + b.len_utf8());
                s.push(c);
                if let Some(l3) = single(&s) {
                    pairs.push((l as u32, c as u32, l3 as u32));
                }
            }
        }
    }
    pairs.sort_unstable();
    pairs.dedup_by_key(|l| (l.0, l.1));
    unmapped.sort_unstable();
    unmapped.dedup();
    Ligatures { pairs, unmapped }
}

/// Kerning in font units for every pair of kerned characters, found by shaping
/// the pair and comparing with the two glyphs' plain advances.
fn kerning_pairs(shaper: &Shaper, chars: &[char]) -> Vec<(char, char, i32)> {
    let advance = |s: &str| {
        let (glyphs, w) = shaper.shape(s);
        (glyphs.len(), w)
    };
    let kc: Vec<char> = chars.iter().copied().filter(|&c| kerned(c)).collect();
    let single: Vec<i32> = kc.iter().map(|c| advance(&c.to_string()).1).collect();
    let mut out = Vec::new();
    let mut s = String::new();
    for (i, &a) in kc.iter().enumerate() {
        for (j, &b) in kc.iter().enumerate() {
            s.clear();
            s.extend([a, b]);
            // Skip pairs that became a ligature (e.g. "fi"): not a kerning pair.
            if let (2, w) = advance(&s) {
                let k = w - single[i] - single[j];
                if k != 0 {
                    out.push((a, b, k));
                }
            }
        }
    }
    out
}

/// A glyph image in ink levels (0..=3), positioned like FreeType's bitmaps.
#[derive(Clone)]
struct Raster {
    left: i32,
    top: i32,
    width: usize,
    height: usize,
    levels: Vec<u8>,
}

impl Raster {
    fn from(slot: &Slot, mono: bool) -> Self {
        let (width, height, pitch) = (slot.width, slot.rows, slot.pitch);
        let mut levels = Vec::with_capacity(width * height);
        for y in 0..height {
            let row = &slot.buffer[y * pitch..];
            for x in 0..width {
                levels.push(if mono { (row[x / 8] >> (7 - x % 8) & 1) * 3 } else { ((row[x] as u32 * 3 + 127) / 255) as u8 });
            }
        }
        Self { left: slot.left, top: slot.top, width, height, levels }
    }

    /// An anti-aliased bitmap, each pixel's coverage sorted into a level:
    /// 1, 2 and 3 from `cutoffs` up.
    fn coverage(slot: &Slot, cutoffs: [u8; 3]) -> Self {
        let (width, height, pitch) = (slot.width, slot.rows, slot.pitch);
        let levels = (0..height).flat_map(|y| slot.buffer[y * pitch..][..width].iter().map(|&a| level(a, cutoffs))).collect();
        Self { left: slot.left, top: slot.top, width, height, levels }
    }

    fn get(&self, x: i32, y: i32) -> u8 {
        let (cx, cy) = (x - self.left, self.top - y);
        if cx < 0 || cy < 0 || cx as usize >= self.width || cy as usize >= self.height { 0 } else { self.levels[cy as usize * self.width + cx as usize] }
    }

    /// Crop empty borders, then pack rows at `bpp` bits per pixel, MSB first.
    fn pack(&mut self, bpp: u8) -> (usize, usize, Vec<u8>) {
        let ink = |x: usize, y: usize| self.levels[y * self.width + x] > 0;
        let rows: Vec<usize> = (0..self.height).filter(|&y| (0..self.width).any(|x| ink(x, y))).collect();
        let cols: Vec<usize> = (0..self.width).filter(|&x| (0..self.height).any(|y| ink(x, y))).collect();
        let (Some(&y0), Some(&y1), Some(&x0), Some(&x1)) = (rows.first(), rows.last(), cols.first(), cols.last()) else {
            *self = Self { left: 0, top: 0, width: 0, height: 0, levels: vec![] };
            return (0, 0, vec![]);
        };
        let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);
        let stride = (w * bpp as usize).div_ceil(8);
        let mut bits = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                let level = self.levels[(y + y0) * self.width + x + x0];
                if bpp == 2 {
                    bits[y * stride + x / 4] |= level << (6 - 2 * (x % 4));
                } else if level >= 2 {
                    bits[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        self.left += x0 as i32;
        self.top -= y0 as i32;
        (self.width, self.height) = (w, h);
        (w, h, bits)
    }
}

/// Kerning of `units` (font units) at `scale` pixels per unit, in 64ths of
/// a pixel: exact for [`Render::Aa`], whole pixels for mono.
fn kern_dx(units: i32, scale: f32, render: Render) -> i16 {
    let px = units as f32 * scale;
    libm::roundf(if render == Render::Aa { px * 64.0 } else { libm::roundf(px) * 64.0 }) as i16
}

/// The ink level of coverage `a`: how many of `cutoffs` it reaches.
fn level(a: u8, cutoffs: [u8; 3]) -> u8 {
    cutoffs.iter().filter(|&&c| a >= c).count() as u8
}

/// Combine the black-and-white rendering `m` with the anti-aliased `g`: pixels
/// black in `m` stay black (3, or 2 where `g` is light), the rest get at most
/// level 1 from `g`. So levels 2-3 are exactly `m`.
fn merge(m: &Raster, g: &Raster) -> Raster {
    let left = m.left.min(g.left);
    let top = m.top.max(g.top);
    let right = (m.left + m.width as i32).max(g.left + g.width as i32);
    let bottom = (m.top - m.height as i32).min(g.top - g.height as i32);
    let (width, height) = ((right - left).max(0) as usize, (top - bottom).max(0) as usize);
    let mut levels = Vec::with_capacity(width * height);
    for row in 0..height as i32 {
        for col in 0..width as i32 {
            let (x, y) = (left + col, top - row);
            let (mv, gv) = (m.get(x, y), g.get(x, y));
            levels.push(if mv == 3 { gv.max(2) } else { gv.min(1) });
        }
    }
    Raster { left, top, width, height, levels }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raster(left: i32, top: i32, width: usize, levels: &[u8]) -> Raster {
        Raster { left, top, width, height: levels.len() / width, levels: levels.to_vec() }
    }

    #[test]
    fn merge_keeps_mono_black_and_softens_edges() {
        let m = raster(1, 0, 2, &[3, 3]); // black at x=1,2
        let g = raster(0, 0, 4, &[1, 3, 1, 2]); // gray from x=0..3
        let r = merge(&m, &g);
        assert_eq!((r.left, r.width), (0, 4));
        assert_eq!(r.levels, [1, 3, 2, 1], "edges at most 1, black stays >= 2");
    }

    #[test]
    fn coverage_sorts_into_levels() {
        let cut = [64, 128, 192];
        let got: Vec<u8> = [0, 63, 64, 127, 128, 191, 192, 255].iter().map(|&a| level(a, cut)).collect();
        assert_eq!(got, [0, 0, 1, 1, 2, 2, 3, 3]);
    }

    #[test]
    fn pack_crops_and_packs_two_bits() {
        let mut r = raster(0, 2, 3, &[0, 0, 0, 0, 3, 1, 0, 0, 0]);
        let (w, h, bits) = r.pack(2);
        assert_eq!((w, h, r.left, r.top), (2, 1, 1, 1));
        assert_eq!(bits, [0b1101_0000], "levels 3, 1, then padding");
        let mut r = raster(0, 0, 2, &[3, 1]);
        assert_eq!(r.pack(1).2, [0b1000_0000], "1 bpp keeps levels 2-3");
    }

    #[test]
    fn kerning_rounds_like_std() {
        // libm's roundf and std's f32::round both round half away from zero.
        assert_eq!(kern_dx(-15, 0.5, Render::Mono), -8 * 64);
        assert_eq!(kern_dx(5, 0.1, Render::Aa), 32);
        assert_eq!(kern_dx(-5, 0.1, Render::Aa), -32);
    }
}
