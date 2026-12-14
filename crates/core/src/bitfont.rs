//! Pre-rendered bitmap fonts (`.ifnt`), made on the PC by `inkfall-fontgen`
//! with FreeType's hinting, so every stem lands on whole pixels. Drawing is a
//! copy of 1-bit glyph images: crisper and cheaper than rasterizing outlines.
//!
//! Format (little-endian), one file holds several sizes of one face:
//!
//! ```text
//! "IFNT" u16 version(=3) u16 size_count u64 layout_hash
//! per size:
//!   u16 px  i16 ascent  i16 descent(neg)  i16 line_height  u16 bpp (1 or 2)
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
//!
//! `layout_hash` covers everything that decides where text breaks (sizes,
//! vertical metrics, advances, kerning), so layout caches can be checked
//! against a font without loading its glyphs.
//!
//! A [`LazyFont`] reads only the size headers when opened, and each size's
//! glyphs the first time that size is used: a session needs a few of the
//! ~60 (face, size) pairs on the card, not all 2.5 MB of them.

use alloc::{boxed::Box, vec, vec::Vec};
use core::cell::{OnceCell, RefCell};

use crate::cache::Hash;
use inkfall_epub::Source;

pub const MAGIC: &[u8; 4] = b"IFNT";
pub const VERSION: u16 = 3;
/// Magic, version, size count, layout hash.
const FILE_HEADER: usize = 16;
/// px, ascent, descent, line height, bpp; glyph, kerning and bitmap byte counts.
const SIZE_HEADER: usize = 22;
const GLYPH_HEAD: usize = 18;
const KERN_PAIR: usize = 10;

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

    /// Bytes of glyph images (the bulk of a size's memory).
    pub fn bitmap_bytes(&self) -> usize {
        self.glyphs.iter().map(|g| g.bits.len()).sum()
    }
}

/// All sizes of one face, smallest first, in memory: what `inkfall-fontgen`
/// writes. The firmware reads fonts through [`LazyFont`] instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitmapFont {
    pub sizes: Vec<Size>,
}

impl BitmapFont {
    /// The size closest to `px` (ties go to the smaller one).
    pub fn size(&self, px: u16) -> &Size {
        self.sizes.iter().min_by_key(|s| (s.px as i32 - px as i32).abs()).expect("font has no sizes")
    }

    /// Hash of everything that decides where text breaks: sizes, vertical
    /// metrics, advances (by codepoint) and kerning. Not the glyph images.
    pub fn layout_hash(&self) -> u64 {
        let mut h = Hash::default();
        for s in &self.sizes {
            for v in [s.px as i16, s.ascent, s.descent, s.line_height] {
                h = h.bytes(&v.to_le_bytes());
            }
            for g in &s.glyphs {
                h = h.bytes(&g.codepoint.to_le_bytes()).bytes(&g.advance.to_le_bytes());
            }
            for &(a, b, dx) in &s.kerning {
                h = h.bytes(&a.to_le_bytes()).bytes(&b.to_le_bytes()).bytes(&dx.to_le_bytes());
            }
        }
        h.0
    }

    /// Parse a whole file, every size.
    pub fn parse(data: &[u8]) -> Result<Self, &'static str> {
        let lazy = LazyFont::open(data.to_vec())?;
        let mut sizes = Vec::with_capacity(lazy.slots.len());
        for slot in &lazy.slots {
            sizes.push(lazy.read_size(slot)?);
        }
        Ok(Self { sizes })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(self.sizes.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.layout_hash().to_le_bytes());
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

/// One size of a [`LazyFont`]: where it is in the file, its metrics, and its
/// glyphs once something has used them.
struct Slot {
    px: u16,
    ascent: i16,
    descent: i16,
    line_height: i16,
    bpp: u8,
    /// The size's section, header included.
    offset: u64,
    len: usize,
    loaded: OnceCell<Size>,
}

/// An `.ifnt` file read on demand: the size headers when opened, a size's
/// glyphs on first use. Loaded sizes stay loaded.
pub struct LazyFont {
    src: RefCell<Box<dyn Source>>,
    layout_hash: u64,
    /// Sorted by px.
    slots: Vec<Slot>,
}

impl LazyFont {
    /// Read and check the file's headers. Glyphs are read later.
    pub fn open(src: impl Source + 'static) -> Result<Self, &'static str> {
        let mut src: Box<dyn Source> = Box::new(src);
        let file_len = src.size().map_err(|_| "cannot read .ifnt file")?;
        let mut head = [0u8; FILE_HEADER];
        read(&mut *src, 0, &mut head)?;
        let mut r = Reader { data: &head, pos: 0 };
        if r.take(4)? != MAGIC {
            return Err("not an .ifnt file");
        }
        if r.u16()? != VERSION {
            return Err("unsupported .ifnt version (rebuild fonts with make-fonts.sh)");
        }
        let count = r.u16()?;
        let layout_hash = r.u64()?;
        let mut slots = Vec::with_capacity(count as usize);
        let mut offset = FILE_HEADER as u64;
        for _ in 0..count {
            let mut sh = [0u8; SIZE_HEADER];
            read(&mut *src, offset, &mut sh)?;
            let mut r = Reader { data: &sh, pos: 0 };
            let (px, ascent, descent, line_height) = (r.u16()?, r.i16()?, r.i16()?, r.i16()?);
            let bpp = r.u16()?;
            if !matches!(bpp, 1 | 2) {
                return Err("unsupported bits per pixel");
            }
            let (ng, nk, nbytes) = (r.u32()? as usize, r.u32()? as usize, r.u32()? as usize);
            let len = SIZE_HEADER + ng * GLYPH_HEAD + nk * KERN_PAIR + nbytes;
            slots.push(Slot { px, ascent, descent, line_height, bpp: bpp as u8, offset, len, loaded: OnceCell::new() });
            offset += len as u64;
        }
        if offset > file_len {
            return Err("truncated .ifnt file");
        }
        if slots.is_empty() {
            return Err("font has no sizes");
        }
        slots.sort_by_key(|s| s.px);
        Ok(Self { src: RefCell::new(src), layout_hash, slots })
    }

    /// See [`BitmapFont::layout_hash`].
    pub fn layout_hash(&self) -> u64 {
        self.layout_hash
    }

    /// The slot closest to `px` (ties go to the smaller one).
    fn slot(&self, px: u16) -> &Slot {
        self.slots.iter().min_by_key(|s| (s.px as i32 - px as i32).abs()).expect("checked at open")
    }

    /// (ascent, descent, line height) of the size used for `px`, without
    /// loading its glyphs.
    pub fn metrics(&self, px: u16) -> (i16, i16, i16) {
        let s = self.slot(px);
        (s.ascent, s.descent, s.line_height)
    }

    /// The size closest to `px`, read from the file the first time. A size
    /// that fails to read has no glyphs: its text is blank, never a crash.
    pub fn size(&self, px: u16) -> &Size {
        let slot = self.slot(px);
        slot.loaded.get_or_init(|| {
            self.read_size(slot).unwrap_or_else(|_| Size {
                px: slot.px,
                ascent: slot.ascent,
                descent: slot.descent,
                line_height: slot.line_height,
                bpp: slot.bpp,
                glyphs: Vec::new(),
                kerning: Vec::new(),
            })
        })
    }

    /// Sizes read so far, and the bytes of glyph images they hold.
    pub fn loaded(&self) -> (usize, usize) {
        let loaded = self.slots.iter().filter_map(|s| s.loaded.get());
        loaded.fold((0, 0), |(n, b), s| (n + 1, b + s.bitmap_bytes()))
    }

    fn read_size(&self, slot: &Slot) -> Result<Size, &'static str> {
        let mut data = vec![0u8; slot.len];
        read(&mut **self.src.borrow_mut(), slot.offset, &mut data)?;
        let mut r = Reader { data: &data, pos: 0 };
        let (px, ascent, descent, line_height) = (r.u16()?, r.i16()?, r.i16()?, r.i16()?);
        let bpp = r.u16()? as u8;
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
        Ok(Size { px, ascent, descent, line_height, bpp, glyphs, kerning })
    }
}

fn read(src: &mut dyn Source, offset: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    src.read_at(offset, buf).map_err(|_| "truncated .ifnt file")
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
    fn u64(&mut self) -> Result<u64, &'static str> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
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
    fn two_bit_glyphs_and_old_versions() {
        // 4 pixels: levels 0, 1, 2, 3.
        let g = Glyph { codepoint: 'x' as u32, advance: 5, left: 0, top: 1, width: 4, height: 1, bpp: 2, bits: vec![0b00_01_10_11] };
        assert_eq!((0..4).map(|x| g.level(x, 0)).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!((0..4).map(|x| g.ink(x, 0)).collect::<Vec<_>>(), [false, false, true, true]);
        let mut f = sample();
        f.sizes[0].bpp = 2;
        f.sizes[0].glyphs = vec![g];
        assert_eq!(BitmapFont::parse(&f.encode()).unwrap(), f);

        // Older versions are refused, with a hint to rebuild.
        let mut bytes = sample().encode();
        bytes[4..6].copy_from_slice(&2u16.to_le_bytes());
        assert!(BitmapFont::parse(&bytes).unwrap_err().contains("make-fonts"));
    }

    #[test]
    fn rejects_bad_files() {
        assert!(BitmapFont::parse(b"nope").is_err());
        let mut bytes = sample().encode();
        bytes.truncate(bytes.len() - 3);
        assert!(BitmapFont::parse(&bytes).is_err());
    }

    #[test]
    fn lazy_fonts_load_only_the_sizes_used() {
        let f = sample();
        let lazy = LazyFont::open(f.encode()).unwrap();
        assert_eq!(lazy.layout_hash(), f.layout_hash());
        assert_eq!(lazy.metrics(23), (24, -6, 30), "metrics without loading");
        assert_eq!(lazy.loaded(), (0, 0));
        assert_eq!(lazy.size(23), f.size(24));
        assert_eq!(lazy.size(24), f.size(24));
        assert_eq!(lazy.loaded(), (1, f.size(24).bitmap_bytes()));
        assert_eq!(lazy.size(16), f.size(16));
        assert_eq!(lazy.loaded().0, 2);
    }

    #[test]
    fn layout_hash_follows_advances_not_pixels() {
        let f = sample();
        let mut pixels = f.clone();
        pixels.sizes[0].glyphs[1].bits[0] = 0;
        assert_eq!(pixels.layout_hash(), f.layout_hash());
        let mut wider = f.clone();
        wider.sizes[0].glyphs[1].advance += 1;
        assert_ne!(wider.layout_hash(), f.layout_hash());
    }

    #[test]
    fn a_size_that_fails_to_read_is_blank() {
        let f = sample();
        let mut bytes = f.encode();
        // Unsort the 24 px size's glyphs: its headers still check out at open.
        let at = bytes.len() - f.sizes[1].bitmap_bytes() - f.sizes[1].kerning.len() * KERN_PAIR - f.sizes[1].glyphs.len() * GLYPH_HEAD;
        bytes[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let lazy = LazyFont::open(bytes).unwrap();
        assert!(lazy.size(24).glyphs.is_empty());
        assert_eq!(lazy.size(24).ascent, 24);
        assert_eq!(lazy.size(16), f.size(16));
    }
}
