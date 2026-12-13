//! Pre-rendered bitmap fonts (`.ifnt`), made on the PC by `inkfall-fontgen`
//! with FreeType's hinting, so every stem lands on whole pixels. Drawing is a
//! copy of 1-bit glyph images: crisper and cheaper than rasterizing outlines.
//!
//! Format (little-endian), one file holds several sizes of one face:
//!
//! ```text
//! "IFNT" u16 version(=2) u16 size_count
//! per size:
//!   u16 px  i16 ascent  i16 descent(neg)  i16 line_height  u16 bpp (1 or 2; absent in v1 = 1)
//!   u32 glyph_count  u32 kern_count  u32 bitmap_bytes
//!   glyph_count x { u32 codepoint  i16 advance  i16 left  i16 top  u16 w  u16 h  u32 offset }
//!   kern_count  x { u32 left_cp  u32 right_cp  i16 dx }      (sorted by (left, right))
//!   bitmap_bytes   (each glyph: rows of ceil(w*bpp/8) bytes, MSB first)
//! ```
//! Pixels are ink levels: 1 bpp is 0 or 1 (= level 3); 2 bpp is 0 (paper) to 3
//! (black). In 2-bpp fonts, levels 2-3 are exactly the hinted black-and-white
//! rendering, and levels 1-2 only soften its edges, so a fast 1-bit refresh
//! (which shows levels 2-3 as black) still gets crisp text.
//! Glyphs are sorted by codepoint. `top` is the distance from the baseline up to
//! the glyph's first row; `left` is the offset from the pen position.

use alloc::vec::Vec;

pub const MAGIC: &[u8; 4] = b"IFNT";
pub const VERSION: u16 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glyph {
    pub codepoint: u32,
    pub advance: i16,
    pub left: i16,
    pub top: i16,
    pub width: u16,
    pub height: u16,
    /// Bits per pixel: 1 or 2.
    pub bpp: u8,
    /// Rows of `ceil(width * bpp / 8)` bytes, MSB first.
    pub bits: Vec<u8>,
}

impl Glyph {
    pub fn stride(&self) -> usize {
        (self.width as usize * self.bpp as usize).div_ceil(8)
    }

    /// Ink level 0 (paper) to 3 (black).
    pub fn level(&self, x: usize, y: usize) -> u8 {
        let row = &self.bits[y * self.stride()..];
        if self.bpp == 2 {
            (row[x / 4] >> (6 - 2 * (x % 4))) & 3
        } else {
            (row[x / 8] >> (7 - x % 8) & 1) * 3
        }
    }

    /// Black in a 1-bit rendering.
    pub fn ink(&self, x: usize, y: usize) -> bool {
        self.level(x, y) >= 2
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Size {
    pub px: u16,
    pub ascent: i16,
    pub descent: i16,
    pub line_height: i16,
    /// Bits per pixel of every glyph in this size: 1 or 2.
    pub bpp: u8,
    /// Sorted by codepoint.
    pub glyphs: Vec<Glyph>,
    /// Sorted by (left, right).
    pub kerning: Vec<(u32, u32, i16)>,
}

impl Size {
    pub fn glyph(&self, c: char) -> Option<&Glyph> {
        let cp = c as u32;
        self.glyphs.binary_search_by_key(&cp, |g| g.codepoint).ok().map(|i| &self.glyphs[i])
    }

    pub fn kern(&self, a: char, b: char) -> i16 {
        let key = (a as u32, b as u32);
        self.kerning.binary_search_by_key(&key, |k| (k.0, k.1)).map_or(0, |i| self.kerning[i].2)
    }
}

/// All sizes of one face, smallest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitmapFont {
    pub sizes: Vec<Size>,
}

impl BitmapFont {
    /// The size closest to `px` (ties go to the smaller one).
    pub fn size(&self, px: u16) -> &Size {
        self.sizes.iter().min_by_key(|s| (s.px as i32 - px as i32).abs()).expect("font has no sizes")
    }

    pub fn parse(data: &[u8]) -> Result<Self, &'static str> {
        let mut r = Reader { data, pos: 0 };
        if r.take(4)? != MAGIC {
            return Err("not an .ifnt file");
        }
        let version = r.u16()?;
        if !(1..=VERSION).contains(&version) {
            return Err("unsupported .ifnt version");
        }
        let count = r.u16()?;
        let mut sizes = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let (px, ascent, descent, line_height) = (r.u16()?, r.i16()?, r.i16()?, r.i16()?);
            let bpp = if version >= 2 { r.u16()? as u8 } else { 1 };
            if !matches!(bpp, 1 | 2) {
                return Err("unsupported bits per pixel");
            }
            let (ng, nk, nbytes) = (r.u32()? as usize, r.u32()? as usize, r.u32()? as usize);
            let mut heads = Vec::with_capacity(ng);
            for _ in 0..ng {
                heads.push((r.u32()?, r.i16()?, r.i16()?, r.i16()?, r.u16()?, r.u16()?, r.u32()? as usize));
            }
            let mut kerning = Vec::with_capacity(nk);
            for _ in 0..nk {
                kerning.push((r.u32()?, r.u32()?, r.i16()?));
            }
            let bitmap = r.take(nbytes)?;
            let mut glyphs = Vec::with_capacity(ng);
            for (codepoint, advance, left, top, width, height, off) in heads {
                let len = (width as usize * bpp as usize).div_ceil(8) * height as usize;
                let bits = bitmap.get(off..off + len).ok_or("glyph bitmap out of range")?.to_vec();
                glyphs.push(Glyph { codepoint, advance, left, top, width, height, bpp, bits });
            }
            if !glyphs.windows(2).all(|w| w[0].codepoint < w[1].codepoint) {
                return Err("glyphs not sorted");
            }
            sizes.push(Size { px, ascent, descent, line_height, bpp, glyphs, kerning });
        }
        if sizes.is_empty() {
            return Err("font has no sizes");
        }
        sizes.sort_by_key(|s| s.px);
        Ok(Self { sizes })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(self.sizes.len() as u16).to_le_bytes());
        for s in &self.sizes {
            for v in [s.px as i16, s.ascent, s.descent, s.line_height, s.bpp as i16] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            let nbytes: usize = s.glyphs.iter().map(|g| g.bits.len()).sum();
            for v in [s.glyphs.len(), s.kerning.len(), nbytes] {
                out.extend_from_slice(&(v as u32).to_le_bytes());
            }
            let mut off = 0u32;
            for g in &s.glyphs {
                out.extend_from_slice(&g.codepoint.to_le_bytes());
                for v in [g.advance, g.left, g.top] {
                    out.extend_from_slice(&v.to_le_bytes());
                }
                out.extend_from_slice(&g.width.to_le_bytes());
                out.extend_from_slice(&g.height.to_le_bytes());
                out.extend_from_slice(&off.to_le_bytes());
                off += g.bits.len() as u32;
            }
            for &(a, b, dx) in &s.kerning {
                out.extend_from_slice(&a.to_le_bytes());
                out.extend_from_slice(&b.to_le_bytes());
                out.extend_from_slice(&dx.to_le_bytes());
            }
            for g in &s.glyphs {
                out.extend_from_slice(&g.bits);
            }
        }
        out
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let s = self.data.get(self.pos..self.pos + n).ok_or("truncated .ifnt file")?;
        self.pos += n;
        Ok(s)
    }
    fn u16(&mut self) -> Result<u16, &'static str> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn i16(&mut self) -> Result<i16, &'static str> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, &'static str> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use alloc::vec;

    /// A tiny two-size font: 'A' is a filled box, 'V' a column; "AV" kerns by -1.
    pub(crate) fn sample() -> BitmapFont {
        let size = |px: u16| Size {
            px,
            ascent: px as i16,
            descent: -(px as i16) / 4,
            line_height: px as i16 * 5 / 4,
            bpp: 1,
            glyphs: vec![
                Glyph { codepoint: ' ' as u32, advance: px as i16 / 4, left: 0, top: 0, width: 0, height: 0, bpp: 1, bits: vec![] },
                Glyph { codepoint: 'A' as u32, advance: 10, left: 1, top: 8, width: 8, height: 8, bpp: 1, bits: vec![0xFF; 8] },
                Glyph { codepoint: 'V' as u32, advance: 6, left: 0, top: 8, width: 3, height: 8, bpp: 1, bits: vec![0xE0; 8] },
                Glyph { codepoint: '?' as u32, advance: 7, left: 0, top: 8, width: 1, height: 1, bpp: 1, bits: vec![0x80] },
            ]
            .into_iter()
            .fold(Vec::new(), |mut v: Vec<Glyph>, g| {
                v.push(g);
                v.sort_by_key(|g| g.codepoint);
                v
            }),
            kerning: vec![('A' as u32, 'V' as u32, -1)],
        };
        BitmapFont { sizes: vec![size(16), size(24)] }
    }

    #[test]
    fn round_trips_and_looks_up() {
        let f = sample();
        let parsed = BitmapFont::parse(&f.encode()).unwrap();
        assert_eq!(parsed, f);
        assert_eq!(parsed.size(23).px, 24);
        assert_eq!(parsed.size(20).px, 16, "ties go smaller");
        let s = parsed.size(24);
        assert_eq!(s.kern('A', 'V'), -1);
        assert_eq!(s.kern('V', 'A'), 0);
        assert!(s.glyph('A').unwrap().ink(7, 7));
        assert!(!s.glyph('V').unwrap().ink(3, 0));
        assert!(s.glyph('Z').is_none());
    }

    #[test]
    fn two_bit_glyphs_and_version_1_files() {
        // 4 pixels: levels 0, 1, 2, 3.
        let g = Glyph { codepoint: 'x' as u32, advance: 5, left: 0, top: 1, width: 4, height: 1, bpp: 2, bits: vec![0b00_01_10_11] };
        assert_eq!((0..4).map(|x| g.level(x, 0)).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!((0..4).map(|x| g.ink(x, 0)).collect::<Vec<_>>(), [false, false, true, true]);
        let mut f = sample();
        f.sizes[0].bpp = 2;
        f.sizes[0].glyphs = vec![g];
        assert_eq!(BitmapFont::parse(&f.encode()).unwrap(), f);

        // A version 1 file has no bpp field and means 1 bpp.
        let mut v1 = sample();
        v1.sizes.truncate(1);
        let mut bytes = v1.encode();
        bytes[4..6].copy_from_slice(&1u16.to_le_bytes());
        bytes.drain(16..18); // the bpp field after px, ascent, descent, line_height
        assert_eq!(BitmapFont::parse(&bytes).unwrap(), v1);
    }

    #[test]
    fn rejects_bad_files() {
        assert!(BitmapFont::parse(b"nope").is_err());
        let mut bytes = sample().encode();
        bytes.truncate(bytes.len() - 3);
        assert!(BitmapFont::parse(&bytes).is_err());
    }
}
