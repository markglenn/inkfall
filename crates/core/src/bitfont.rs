//! Pre-rendered bitmap fonts (`.ifnt`), made on the PC by `inkfall-fontgen`
//! with FreeType. Drawing is a copy of 2-bit glyph images: crisper and
//! cheaper than rasterizing outlines.
//!
//! Format (little-endian), one file holds several sizes of one face:
//!
//! ```text
//! "IFNT" u16 version(=5) u16 size_count u64 layout_hash
//! u32 ligature_count
//! ligature_count x { u32 pair (left_cp << 16 | right_cp)  u32 ligature_cp }  (sorted by pair)
//! per size:
//!   u16 px  i16 ascent  i16 descent(neg)  i16 line_height  u16 bpp (1 or 2)
//!   u32 glyph_count  u32 kern_count  u32 bitmap_bytes
//!   glyph_count x { u32 codepoint  i16 advance  i16 left  i16 top  u16 w  u16 h  u32 offset }
//!   kern_count  x { u32 left_cp  u32 right_cp  i16 dx }      (sorted by (left, right))
//!   bitmap_bytes   (each glyph: rows of ceil(w*bpp/8) bytes, MSB first)
//! ```
//! Advances and kerning `dx` are in 64ths of a pixel (version 5; earlier
//! versions had whole pixels, and read as 64ths), so text adds them up
//! exactly and rounds only where each glyph is drawn: no rounding error
//! piling up across a word.
//! Pixels are ink levels: 1 bpp is 0 or 1 (= level 3); 2 bpp is 0 (paper) to 3
//! (black). A fast 1-bit refresh shows levels 2-3 as black.
//! Glyphs are sorted by codepoint. `top` is the distance from the baseline up to
//! the glyph's first row; `left` is the offset from the pen position.
//!
//! Ligatures work as in CrossPoint: a table of character pairs, each with the
//! character drawn instead (U+FB01 "ﬁ" for "f" + "i"), applied while walking
//! the text, left to right and repeatedly, so "ffi" is ("f" + "f") + "i" ->
//! "ﬀ" + "i" -> "ﬃ". Only ligatures with a codepoint of their own can be
//! listed; `inkfall-fontgen` finds them by shaping letter pairs and triples.
//! Version 3 files (no ligature table) and version 4 still read.
//!
//! `layout_hash` covers everything that decides where text breaks (sizes,
//! vertical metrics, advances, kerning), so layout caches can be checked
//! against a font without loading its glyphs.
//!
//! A [`LazyFont`] reads only the size headers when opened. A size's
//! [`Metrics`] (advances and kerning, a few KB) are read the first time text
//! in it is measured and kept; its [`Images`] (the pixels, 10-40 KB) are read
//! in one block the first time it is drawn, and dropped by [`trim`] when it
//! hasn't been drawn for a while. Counting a book's pages needs only metrics.

use alloc::{boxed::Box, rc::Rc, vec, vec::Vec};
use core::alloc::Layout;
use core::cell::{Cell, OnceCell, RefCell};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use crate::cache::Hash;
use inkfall_epub::Source;

pub const MAGIC: &[u8; 4] = b"IFNT";
pub const VERSION: u16 = 5;

/// What a file's advances and kerning are multiplied by to make 64ths of a
/// pixel: 1 from version 5, 64 before (whole pixels).
fn unit(version: u16) -> i16 {
    if version >= 5 { 1 } else { 64 }
}
/// Magic, version, size count, layout hash.
const FILE_HEADER: usize = 16;
/// Pair, ligature.
const LIGATURE: usize = 8;
/// px, ascent, descent, line height, bpp; glyph, kerning and bitmap byte counts.
const SIZE_HEADER: usize = 22;
const GLYPH_HEAD: usize = 18;
const KERN_PAIR: usize = 10;

/// Ink level 0 (paper) to 3 (black) of pixel (x, y) of a glyph image.
fn level_at(bits: &[u8], stride: usize, bpp: u8, x: usize, y: usize) -> u8 {
    let row = &bits[y * stride..];
    if bpp == 2 { (row[x / 4] >> (6 - 2 * (x % 4))) & 3 } else { (row[x / 8] >> (7 - x % 8) & 1) * 3 }
}

fn stride_of(width: u16, bpp: u8) -> usize {
    (width as usize * bpp as usize).div_ceil(8)
}

/// One glyph of a [`BitmapFont`], image included: what `inkfall-fontgen` makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Glyph {
    pub codepoint: u32,
    /// In 64ths of a pixel.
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
        stride_of(self.width, self.bpp)
    }

    /// Ink level 0 (paper) to 3 (black).
    pub fn level(&self, x: usize, y: usize) -> u8 {
        level_at(&self.bits, self.stride(), self.bpp, x, y)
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
    /// Sorted by (left, right); `dx` in 64ths of a pixel.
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
/// writes. The app reads fonts through [`LazyFont`] instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitmapFont {
    pub sizes: Vec<Size>,
    /// (left, right, ligature) codepoints, sorted by (left, right). Every
    /// size has the ligatures' glyphs.
    pub ligatures: Vec<(u32, u32, u32)>,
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
        // Only when there are any: a font without ligatures hashes as it
        // did in version 3, so its layout caches stay valid.
        for &(a, b, l) in &self.ligatures {
            h = h.bytes(&a.to_le_bytes()).bytes(&b.to_le_bytes()).bytes(&l.to_le_bytes());
        }
        h.0
    }

    /// Parse a whole file, every size.
    pub fn parse(data: &[u8]) -> Result<Self, &'static str> {
        let mut r = Reader { data, pos: 0 };
        let (count, _, version) = file_header(&mut r)?;
        let unit = unit(version);
        let ligatures = if version >= 4 { ligature_table(&mut r)? } else { Vec::new() };
        let mut sizes = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let h = SizeHead::read(&mut r)?;
            let heads = glyph_heads(&mut r, h.glyphs, unit)?;
            let kerning = kern_pairs(&mut r, h.kerns, unit)?;
            let bitmap = r.take(h.bitmap_bytes)?;
            let mut glyphs = Vec::with_capacity(heads.len());
            for g in heads {
                let len = stride_of(g.width, h.bpp) * g.height as usize;
                let bits = bitmap.get(g.offset as usize..g.offset as usize + len).ok_or("glyph bitmap out of range")?.to_vec();
                glyphs.push(Glyph { codepoint: g.codepoint, advance: g.advance, left: g.left, top: g.top, width: g.width, height: g.height, bpp: h.bpp, bits });
            }
            if !glyphs.windows(2).all(|w| w[0].codepoint < w[1].codepoint) {
                return Err("glyphs not sorted");
            }
            sizes.push(Size { px: h.px, ascent: h.ascent, descent: h.descent, line_height: h.line_height, bpp: h.bpp, glyphs, kerning });
        }
        sizes.sort_by_key(|s| s.px);
        Ok(Self { sizes, ligatures })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(self.sizes.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.layout_hash().to_le_bytes());
        out.extend_from_slice(&(self.ligatures.len() as u32).to_le_bytes());
        for &(a, b, l) in &self.ligatures {
            out.extend_from_slice(&((a << 16) | b).to_le_bytes());
            out.extend_from_slice(&l.to_le_bytes());
        }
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

/// Everything about one size that measuring text needs: vertical metrics,
/// advances and kerning. Small (a few KB), and kept once read: counting a
/// book's pages uses these and never the glyph images.
#[derive(Debug, PartialEq, Eq)]
pub struct Metrics {
    pub px: u16,
    pub ascent: i16,
    pub descent: i16,
    pub line_height: i16,
    /// Sorted.
    codepoints: Vec<u32>,
    /// Parallel to `codepoints`.
    advances: Vec<i16>,
    /// Kerning pairs as glyph indexes, left << 16 | right, sorted. Half the
    /// memory of codepoint pairs: kerning is most of a size's metrics.
    kern_pairs: Vec<u32>,
    /// Parallel to `kern_pairs`.
    kern_dx: Vec<i16>,
    /// Ligatures as glyph indexes, left << 16 | right, sorted; only those
    /// whose three glyphs this size has.
    lig_pairs: Vec<u32>,
    /// Parallel to `lig_pairs`: the ligature's glyph index.
    lig_glyph: Vec<u16>,
}

impl Metrics {
    fn empty(h: &SizeHead) -> Self {
        Self {
            px: h.px,
            ascent: h.ascent,
            descent: h.descent,
            line_height: h.line_height,
            codepoints: Vec::new(),
            advances: Vec::new(),
            kern_pairs: Vec::new(),
            kern_dx: Vec::new(),
            lig_pairs: Vec::new(),
            lig_glyph: Vec::new(),
        }
    }

    /// Index of the glyph for `c`, if the size has one. Indexes are shared
    /// with [`Images::glyph`].
    pub fn index(&self, c: char) -> Option<usize> {
        self.codepoints.binary_search(&(c as u32)).ok()
    }

    /// Index of the glyph drawn for `c`: its own, else `?`, else none.
    pub fn lookup(&self, c: char) -> Option<usize> {
        self.index(c).or_else(|| self.index('?'))
    }

    /// Advance of glyph `i`, in 64ths of a pixel.
    pub fn advance(&self, i: usize) -> i16 {
        self.advances[i]
    }

    /// Kerning between glyphs `a` and `b` (indexes from [`index`](Self::index)),
    /// in 64ths of a pixel.
    pub fn kern_at(&self, a: usize, b: usize) -> i16 {
        let key = ((a as u32) << 16) | b as u32;
        self.kern_pairs.binary_search(&key).map_or(0, |i| self.kern_dx[i])
    }

    /// The ligature glyph drawn for glyphs `a` then `b`, if the font has one.
    pub fn ligature_at(&self, a: usize, b: usize) -> Option<usize> {
        if self.lig_pairs.is_empty() {
            return None;
        }
        let key = ((a as u32) << 16) | b as u32;
        self.lig_pairs.binary_search(&key).ok().map(|i| self.lig_glyph[i] as usize)
    }

    /// Kerning between two characters; 0 if either has no glyph.
    pub fn kern(&self, a: char, b: char) -> i16 {
        match (self.index(a), self.index(b)) {
            (Some(a), Some(b)) => self.kern_at(a, b),
            _ => 0,
        }
    }

    /// Heap bytes held.
    pub fn bytes(&self) -> usize {
        self.codepoints.capacity() * 4 + self.advances.capacity() * 2 + self.kern_pairs.capacity() * 4 + self.kern_dx.capacity() * 2
            + self.lig_pairs.capacity() * 4
            + self.lig_glyph.capacity() * 2
    }
}

/// Where a glyph's image is in its size's block.
#[derive(Clone, Copy, Debug)]
struct ImageHead {
    left: i16,
    top: i16,
    width: u16,
    height: u16,
    offset: u32,
}

/// The glyph images of one size: per-glyph placement and one block of
/// pixels. Read when the size is first drawn and dropped by [`trim`] when
/// it hasn't been drawn for a while.
pub struct Images {
    bpp: u8,
    /// Parallel to the size's [`Metrics`].
    heads: Vec<ImageHead>,
    bits: Block,
}

impl Images {
    fn empty(bpp: u8) -> Self {
        Self { bpp, heads: Vec::new(), bits: Block::new(0, false) }
    }

    /// The image of glyph `i` (an index from [`Metrics::lookup`]).
    pub fn glyph(&self, i: usize) -> Option<GlyphImage<'_>> {
        let h = self.heads.get(i)?;
        let start = h.offset as usize;
        let bits = self.bits.get(start..start + stride_of(h.width, self.bpp) * h.height as usize)?;
        Some(GlyphImage { left: h.left, top: h.top, width: h.width, height: h.height, bpp: self.bpp, bits })
    }

    /// Bytes of pixels.
    pub fn bytes(&self) -> usize {
        self.bits.len()
    }

    /// Whether the pixels are in [`FastMemory`].
    pub fn in_fast_memory(&self) -> bool {
        matches!(self.bits, Block::Fast { .. })
    }
}

/// A glyph image, borrowed from its size's [`Images`].
#[derive(Clone, Copy, Debug)]
pub struct GlyphImage<'a> {
    pub left: i16,
    pub top: i16,
    pub width: u16,
    pub height: u16,
    pub bpp: u8,
    pub bits: &'a [u8],
}

impl GlyphImage<'_> {
    pub fn stride(&self) -> usize {
        stride_of(self.width, self.bpp)
    }

    /// Ink level 0 (paper) to 3 (black).
    pub fn level(&self, x: usize, y: usize) -> u8 {
        level_at(self.bits, self.stride(), self.bpp, x, y)
    }

    /// Black in a 1-bit rendering.
    pub fn ink(&self, x: usize, y: usize) -> bool {
        self.level(x, y) >= 2
    }
}

/// Faster memory for the glyph images drawn most, where the platform has
/// some: on the ESP32-S3, internal SRAM rather than PSRAM, which sits behind
/// a cache that both cores share. Set once at startup by the firmware; only
/// fonts asked to ([`LazyFont::prefer_fast_memory`]) use it, and a size that
/// doesn't fit goes on the ordinary heap.
pub struct FastMemory {
    /// Null when there is no room.
    pub alloc: unsafe fn(Layout) -> *mut u8,
    pub free: unsafe fn(*mut u8, Layout),
}

static FAST_MEMORY: AtomicPtr<FastMemory> = AtomicPtr::new(core::ptr::null_mut());

pub fn set_fast_memory(memory: &'static FastMemory) {
    FAST_MEMORY.store(memory as *const FastMemory as *mut FastMemory, Ordering::Release);
}

fn fast_memory() -> Option<&'static FastMemory> {
    // SAFETY: only ever set from a `&'static FastMemory`.
    unsafe { FAST_MEMORY.load(Ordering::Acquire).as_ref() }
}

/// A size's pixels: one allocation, in fast memory if asked and there's room.
enum Block {
    Heap(Box<[u8]>),
    Fast { ptr: NonNull<u8>, len: usize, memory: &'static FastMemory },
}

impl Block {
    /// `len` zero bytes.
    fn new(len: usize, fast: bool) -> Self {
        if let (true, Some(memory)) = (fast && len > 0, fast_memory()) {
            let layout = Self::layout(len);
            // SAFETY: `len > 0`.
            if let Some(ptr) = NonNull::new(unsafe { (memory.alloc)(layout) }) {
                // SAFETY: `ptr` holds `len` bytes.
                unsafe { ptr.as_ptr().write_bytes(0, len) };
                return Block::Fast { ptr, len, memory };
            }
        }
        Block::Heap(vec![0u8; len].into_boxed_slice())
    }

    fn layout(len: usize) -> Layout {
        Layout::from_size_align(len, 4).expect("glyph block size")
    }

    fn as_mut(&mut self) -> &mut [u8] {
        match self {
            Block::Heap(b) => b,
            // SAFETY: allocated with `len` bytes, owned by this block.
            Block::Fast { ptr, len, .. } => unsafe { core::slice::from_raw_parts_mut(ptr.as_ptr(), *len) },
        }
    }
}

impl core::ops::Deref for Block {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Block::Heap(b) => b,
            // SAFETY: as in `as_mut`.
            Block::Fast { ptr, len, .. } => unsafe { core::slice::from_raw_parts(ptr.as_ptr(), *len) },
        }
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        if let Block::Fast { ptr, len, memory } = self {
            // SAFETY: allocated by `memory.alloc` with this layout.
            unsafe { (memory.free)(ptr.as_ptr(), Self::layout(*len)) };
        }
    }
}

/// A size's header in the file.
#[derive(Clone, Copy, Debug)]
struct SizeHead {
    px: u16,
    ascent: i16,
    descent: i16,
    line_height: i16,
    bpp: u8,
    glyphs: usize,
    kerns: usize,
    bitmap_bytes: usize,
}

impl SizeHead {
    fn read(r: &mut Reader) -> Result<Self, &'static str> {
        let (px, ascent, descent, line_height) = (r.u16()?, r.i16()?, r.i16()?, r.i16()?);
        let bpp = r.u16()?;
        if !matches!(bpp, 1 | 2) {
            return Err("unsupported bits per pixel");
        }
        let (glyphs, kerns, bitmap_bytes) = (r.u32()? as usize, r.u32()? as usize, r.u32()? as usize);
        Ok(Self { px, ascent, descent, line_height, bpp: bpp as u8, glyphs, kerns, bitmap_bytes })
    }

    /// Bytes of glyph heads and kerning pairs, after the header.
    fn tables_len(&self) -> usize {
        self.glyphs * GLYPH_HEAD + self.kerns * KERN_PAIR
    }

    /// The whole section, header included.
    fn len(&self) -> usize {
        SIZE_HEADER + self.tables_len() + self.bitmap_bytes
    }
}

struct GlyphHead {
    codepoint: u32,
    advance: i16,
    left: i16,
    top: i16,
    width: u16,
    height: u16,
    offset: u32,
}

/// Count of sizes, the layout hash and the version, after checking magic
/// and version.
fn file_header(r: &mut Reader) -> Result<(u16, u64, u16), &'static str> {
    if r.take(4)? != MAGIC {
        return Err("not an .ifnt file");
    }
    let version = r.u16()?;
    if !matches!(version, 3 | 4 | VERSION) {
        return Err("unsupported .ifnt version (rebuild fonts with make-fonts.sh)");
    }
    Ok((r.u16()?, r.u64()?, version))
}

/// The ligature table, as (left, right, ligature) codepoints.
fn ligature_table(r: &mut Reader) -> Result<Vec<(u32, u32, u32)>, &'static str> {
    let n = r.u32()? as usize;
    if n > 4096 {
        return Err("too many ligatures");
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let (pair, lig) = (r.u32()?, r.u32()?);
        out.push((pair >> 16, pair & 0xFFFF, lig));
    }
    if !out.windows(2).all(|w| (w[0].0, w[0].1) < (w[1].0, w[1].1)) {
        return Err("ligatures not sorted");
    }
    Ok(out)
}

/// `unit`: see [`unit`].
fn glyph_heads(r: &mut Reader, n: usize, unit: i16) -> Result<Vec<GlyphHead>, &'static str> {
    let mut heads = Vec::with_capacity(n);
    for _ in 0..n {
        let (codepoint, advance, left, top) = (r.u32()?, r.i16()?.saturating_mul(unit), r.i16()?, r.i16()?);
        let (width, height, offset) = (r.u16()?, r.u16()?, r.u32()?);
        heads.push(GlyphHead { codepoint, advance, left, top, width, height, offset });
    }
    Ok(heads)
}

fn kern_pairs(r: &mut Reader, n: usize, unit: i16) -> Result<Vec<(u32, u32, i16)>, &'static str> {
    let mut pairs = Vec::with_capacity(n);
    for _ in 0..n {
        pairs.push((r.u32()?, r.u32()?, r.i16()?.saturating_mul(unit)));
    }
    Ok(pairs)
}

/// Use counter for [`trim`]: higher is more recent.
static CLOCK: AtomicU32 = AtomicU32::new(0);

fn now() -> u32 {
    // Load and store, not `fetch_add`: if both cores ask at once they may get
    // the same time, and `trim` then picks either size first.
    let t = CLOCK.load(Ordering::Relaxed).wrapping_add(1);
    CLOCK.store(t, Ordering::Relaxed);
    t
}

/// One size of a [`LazyFont`]: where it is in the file, its metrics once
/// measured, and its images while they're being drawn.
struct Slot {
    head: SizeHead,
    /// The size's section, header included.
    offset: u64,
    metrics: OnceCell<Metrics>,
    images: RefCell<Option<Rc<Images>>>,
    /// [`CLOCK`] when the images were last asked for.
    used: Cell<u32>,
}

/// An `.ifnt` file read on demand: the size headers when opened, a size's
/// metrics when text in it is first measured, and its glyph images when it
/// is first drawn. Metrics stay; images go when [`trim`] needs the room.
pub struct LazyFont {
    src: RefCell<Box<dyn Source>>,
    layout_hash: u64,
    /// See [`unit`].
    unit: i16,
    /// (left, right, ligature) codepoints; a few entries.
    ligatures: Vec<(u32, u32, u32)>,
    /// Sorted by px.
    slots: Vec<Slot>,
    /// Put images in [`FastMemory`].
    fast: Cell<bool>,
}

impl LazyFont {
    /// Read and check the file's headers. Glyphs are read later.
    pub fn open(src: impl Source + 'static) -> Result<Self, &'static str> {
        let mut src: Box<dyn Source> = Box::new(src);
        let file_len = src.size().map_err(|_| "cannot read .ifnt file")?;
        let mut buf = [0u8; FILE_HEADER + 4];
        read(&mut *src, 0, &mut buf[..FILE_HEADER])?;
        let (count, layout_hash, version) = file_header(&mut Reader { data: &buf, pos: 0 })?;
        let mut offset = FILE_HEADER as u64;
        let mut ligatures = Vec::new();
        if version >= 4 {
            read(&mut *src, offset, &mut buf[..4])?;
            let n = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
            let mut table = vec![0u8; 4 + n.min(4097) * LIGATURE];
            read(&mut *src, offset, &mut table)?;
            ligatures = ligature_table(&mut Reader { data: &table, pos: 0 })?;
            offset += table.len() as u64;
        }
        let mut slots = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let mut buf = [0u8; SIZE_HEADER];
            read(&mut *src, offset, &mut buf)?;
            let head = SizeHead::read(&mut Reader { data: &buf, pos: 0 })?;
            slots.push(Slot { head, offset, metrics: OnceCell::new(), images: RefCell::new(None), used: Cell::new(0) });
            offset += head.len() as u64;
        }
        if offset > file_len {
            return Err("truncated .ifnt file");
        }
        if slots.is_empty() {
            return Err("font has no sizes");
        }
        slots.sort_by_key(|s| s.head.px);
        Ok(Self { src: RefCell::new(src), layout_hash, unit: unit(version), ligatures, slots, fast: Cell::new(false) })
    }

    /// See [`BitmapFont::layout_hash`].
    pub fn layout_hash(&self) -> u64 {
        self.layout_hash
    }

    /// Put this font's glyph images in [`FastMemory`] while there's room:
    /// for the faces drawn most (book text).
    pub fn prefer_fast_memory(&self) {
        self.fast.set(true);
    }

    /// The slot closest to `px` (ties go to the smaller one).
    fn slot(&self, px: u16) -> &Slot {
        self.slots.iter().min_by_key(|s| (s.head.px as i32 - px as i32).abs()).expect("checked at open")
    }

    /// (ascent, descent, line height) of the size used for `px`, from its
    /// header alone.
    pub fn vertical_metrics(&self, px: u16) -> (i16, i16, i16) {
        let h = &self.slot(px).head;
        (h.ascent, h.descent, h.line_height)
    }

    /// Advances and kerning of the size used for `px`, read from the file
    /// the first time. A size that fails to read has no glyphs: its text is
    /// blank, never a crash.
    pub fn metrics(&self, px: u16) -> &Metrics {
        let slot = self.slot(px);
        slot.metrics.get_or_init(|| self.read_metrics(slot).unwrap_or_else(|_| Metrics::empty(&slot.head)))
    }

    /// Glyph images of the size used for `px`, read from the file if they
    /// aren't in memory. Ones that fail to read are blank.
    pub fn images(&self, px: u16) -> Rc<Images> {
        let slot = self.slot(px);
        slot.used.set(now());
        if let Some(images) = &*slot.images.borrow() {
            return images.clone();
        }
        let images = Rc::new(self.read_images(slot).unwrap_or_else(|_| Images::empty(slot.head.bpp)));
        *slot.images.borrow_mut() = Some(images.clone());
        images
    }

    /// Sizes whose images are in memory, and the bytes of those images.
    pub fn loaded(&self) -> (usize, usize) {
        let loaded = self.slots.iter().filter_map(|s| s.images.borrow().as_ref().map(|i| i.bytes()));
        loaded.fold((0, 0), |(n, b), bytes| (n + 1, b + bytes))
    }

    /// Bytes of images in [`FastMemory`].
    pub fn fast_bytes(&self) -> usize {
        self.slots.iter().filter_map(|s| s.images.borrow().as_ref().filter(|i| i.in_fast_memory()).map(|i| i.bytes())).sum()
    }

    /// Bytes held by metrics read so far.
    pub fn metrics_bytes(&self) -> usize {
        self.slots.iter().filter_map(|s| s.metrics.get()).map(Metrics::bytes).sum()
    }

    fn read_metrics(&self, slot: &Slot) -> Result<Metrics, &'static str> {
        let h = &slot.head;
        let mut data = vec![0u8; h.tables_len()];
        read(&mut **self.src.borrow_mut(), slot.offset + SIZE_HEADER as u64, &mut data)?;
        let mut r = Reader { data: &data, pos: 0 };
        let heads = glyph_heads(&mut r, h.glyphs, self.unit)?;
        if !heads.windows(2).all(|w| w[0].codepoint < w[1].codepoint) {
            return Err("glyphs not sorted");
        }
        if heads.len() > 1 << 16 {
            return Err("too many glyphs");
        }
        let mut m = Metrics {
            codepoints: heads.iter().map(|g| g.codepoint).collect(),
            advances: heads.iter().map(|g| g.advance).collect(),
            ..Metrics::empty(h)
        };
        drop(heads);
        // Codepoint pairs to index pairs: indexes follow codepoint order,
        // so the pairs stay sorted. Pairs naming a missing glyph never apply.
        let (mut pairs, mut dxs) = (Vec::with_capacity(h.kerns), Vec::with_capacity(h.kerns));
        for _ in 0..h.kerns {
            let (a, b, dx) = (r.u32()?, r.u32()?, r.i16()?.saturating_mul(self.unit));
            let (Ok(a), Ok(b)) = (m.codepoints.binary_search(&a), m.codepoints.binary_search(&b)) else { continue };
            pairs.push(((a as u32) << 16) | b as u32);
            dxs.push(dx);
        }
        if !pairs.windows(2).all(|w| w[0] < w[1]) {
            return Err("kerning not sorted");
        }
        pairs.shrink_to_fit();
        dxs.shrink_to_fit();
        (m.kern_pairs, m.kern_dx) = (pairs, dxs);
        // Ligatures by glyph index too, sorted again (a ligature's own
        // codepoint, e.g. U+FB00, sorts after the letters).
        let mut ligs: Vec<(u32, u16)> = self
            .ligatures
            .iter()
            .filter_map(|&(a, b, l)| {
                let at = |c| m.codepoints.binary_search(&c).ok();
                Some((((at(a)? as u32) << 16) | at(b)? as u32, at(l)? as u16))
            })
            .collect();
        ligs.sort_unstable();
        (m.lig_pairs, m.lig_glyph) = ligs.into_iter().unzip();
        Ok(m)
    }

    fn read_images(&self, slot: &Slot) -> Result<Images, &'static str> {
        let h = &slot.head;
        let mut src = self.src.borrow_mut();
        let mut data = vec![0u8; h.glyphs * GLYPH_HEAD];
        read(&mut **src, slot.offset + SIZE_HEADER as u64, &mut data)?;
        let mut heads = Vec::with_capacity(h.glyphs);
        for g in glyph_heads(&mut Reader { data: &data, pos: 0 }, h.glyphs, self.unit)? {
            if g.offset as usize + stride_of(g.width, h.bpp) * g.height as usize > h.bitmap_bytes {
                return Err("glyph bitmap out of range");
            }
            heads.push(ImageHead { left: g.left, top: g.top, width: g.width, height: g.height, offset: g.offset });
        }
        drop(data);
        let mut bits = Block::new(h.bitmap_bytes, self.fast.get());
        read(&mut **src, slot.offset + (SIZE_HEADER + h.tables_len()) as u64, bits.as_mut())?;
        Ok(Images { bpp: h.bpp, heads, bits })
    }
}

/// Keep the glyph images of `fonts` within about `budget` bytes: drop the
/// sizes drawn longest ago. The most recently drawn size is always kept, and
/// so is any size whose images are still borrowed (they go when released).
/// Returns the bytes dropped.
pub fn trim(fonts: &[&LazyFont], budget: usize) -> usize {
    let mut loaded: Vec<(u32, usize, &Slot)> = fonts
        .iter()
        .flat_map(|f| f.slots.iter())
        .filter_map(|s| s.images.borrow().as_ref().map(|i| (s.used.get(), i.bytes(), s)))
        .collect();
    loaded.sort_by_key(|l| core::cmp::Reverse(l.0));
    let (mut kept, mut dropped) = (0, 0);
    for (i, (_, bytes, slot)) in loaded.into_iter().enumerate() {
        if i > 0 && kept >= budget {
            slot.images.replace(None);
            dropped += bytes;
        } else {
            kept += bytes;
        }
    }
    dropped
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

    /// A tiny two-size font: 'A' is a filled box, 'V' a column; "AV" kerns by
    /// -1 px. Advances in whole pixels (as 64ths).
    pub(crate) fn sample() -> BitmapFont {
        let size = |px: u16| Size {
            px,
            ascent: px as i16,
            descent: -(px as i16) / 4,
            line_height: px as i16 * 5 / 4,
            bpp: 1,
            glyphs: vec![
                Glyph { codepoint: ' ' as u32, advance: px as i16 / 4 * 64, left: 0, top: 0, width: 0, height: 0, bpp: 1, bits: vec![] },
                Glyph { codepoint: 'A' as u32, advance: 640, left: 1, top: 8, width: 8, height: 8, bpp: 1, bits: vec![0xFF; 8] },
                Glyph { codepoint: 'V' as u32, advance: 384, left: 0, top: 8, width: 3, height: 8, bpp: 1, bits: vec![0xE0; 8] },
                Glyph { codepoint: '?' as u32, advance: 448, left: 0, top: 8, width: 1, height: 1, bpp: 1, bits: vec![0x80] },
            ]
            .into_iter()
            .fold(Vec::new(), |mut v: Vec<Glyph>, g| {
                v.push(g);
                v.sort_by_key(|g| g.codepoint);
                v
            }),
            kerning: vec![('A' as u32, 'V' as u32, -64)],
        };
        BitmapFont { sizes: vec![size(16), size(24)], ligatures: vec![] }
    }

    #[test]
    fn round_trips_and_looks_up() {
        let f = sample();
        let parsed = BitmapFont::parse(&f.encode()).unwrap();
        assert_eq!(parsed, f);
        assert_eq!(parsed.size(23).px, 24);
        assert_eq!(parsed.size(20).px, 16, "ties go smaller");
        let s = parsed.size(24);
        assert_eq!(s.kern('A', 'V'), -64);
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

    /// [`sample`] with "f", "i", "l" and the ligatures ﬀ ﬁ ﬃ (ff, fi, ffi).
    pub(crate) fn with_ligatures() -> BitmapFont {
        let mut f = sample();
        for s in &mut f.sizes {
            for (c, adv) in [('f', 4), ('i', 3), ('l', 3), ('\u{FB00}', 7), ('\u{FB01}', 6), ('\u{FB03}', 9)] {
                s.glyphs.push(Glyph { codepoint: c as u32, advance: adv * 64, left: 0, top: 8, width: 1, height: 1, bpp: 1, bits: vec![0x80] });
            }
            s.glyphs.sort_by_key(|g| g.codepoint);
        }
        let (f_, i_) = ('f' as u32, 'i' as u32);
        f.ligatures = vec![(f_, f_, 0xFB00), (f_, i_, 0xFB01), (0xFB00, i_, 0xFB03)];
        f.ligatures.sort_unstable();
        f
    }

    #[test]
    fn ligatures_round_trip_and_map_to_glyphs() {
        let f = with_ligatures();
        let bytes = f.encode();
        assert_eq!(BitmapFont::parse(&bytes).unwrap(), f);
        assert_ne!(f.layout_hash(), BitmapFont { ligatures: vec![], ..f.clone() }.layout_hash(), "ligatures change layout");
        assert_eq!(sample().layout_hash(), BitmapFont::parse(&sample().encode()).unwrap().layout_hash());
        let lazy = LazyFont::open(bytes).unwrap();
        let m = lazy.metrics(24);
        let at = |c: char| m.index(c).unwrap();
        assert_eq!(m.ligature_at(at('f'), at('i')), Some(at('\u{FB01}')));
        assert_eq!(m.ligature_at(at('\u{FB00}'), at('i')), Some(at('\u{FB03}')));
        assert_eq!(m.ligature_at(at('i'), at('f')), None);
        assert_eq!(m.ligature_at(at('f'), at('l')), None, "no fl in this font");
        // Images line up with the metrics, ligature glyphs included.
        assert!(lazy.images(24).glyph(at('\u{FB03}')).is_some());
    }

    #[test]
    fn version_3_files_read_without_ligatures() {
        // A v3 file is a v4 file without the ligature count, and both have
        // whole pixels where v5 has 64ths.
        let f = sample();
        let mut whole = f.clone();
        for s in &mut whole.sizes {
            s.glyphs.iter_mut().for_each(|g| g.advance /= 64);
            s.kerning.iter_mut().for_each(|k| k.2 /= 64);
        }
        let mut bytes = whole.encode();
        bytes[4..6].copy_from_slice(&4u16.to_le_bytes());
        assert_eq!(BitmapFont::parse(&bytes).unwrap(), f, "v4 reads as 64ths");
        bytes[4..6].copy_from_slice(&3u16.to_le_bytes());
        bytes.drain(FILE_HEADER..FILE_HEADER + 4);
        assert_eq!(BitmapFont::parse(&bytes).unwrap(), f);
        let lazy = LazyFont::open(bytes).unwrap();
        assert_eq!(lazy.metrics(24).kern('A', 'V'), -64);
        assert_eq!(lazy.layout_hash(), whole.layout_hash(), "as the file says");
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
        assert_eq!(lazy.vertical_metrics(23), (24, -6, 30), "from the header");
        // Measuring reads metrics, not images.
        let m = lazy.metrics(23);
        assert_eq!((m.px, m.ascent), (24, 24));
        assert_eq!(m.advance(m.index('A').unwrap()), 640);
        assert_eq!(m.kern('A', 'V'), -64);
        assert_eq!(m.lookup('~'), m.index('?'), "unknown chars draw as ?");
        assert_eq!(lazy.loaded(), (0, 0));
        assert!(lazy.metrics_bytes() > 0);
        // Drawing reads the size's images, once, and they match the file.
        let images = lazy.images(23);
        for g in &f.size(24).glyphs {
            let i = m.index(char::from_u32(g.codepoint).unwrap()).unwrap();
            let img = images.glyph(i).unwrap();
            assert_eq!((img.left, img.top, img.width, img.height, img.bits), (g.left, g.top, g.width, g.height, &g.bits[..]));
        }
        assert!(Rc::ptr_eq(&images, &lazy.images(24)));
        assert_eq!(lazy.loaded(), (1, f.size(24).bitmap_bytes()));
        lazy.images(16);
        assert_eq!(lazy.loaded().0, 2);
    }

    #[test]
    fn trim_drops_the_sizes_drawn_longest_ago() {
        let f = sample();
        let (a, b) = (LazyFont::open(f.encode()).unwrap(), LazyFont::open(f.encode()).unwrap());
        let per = f.size(16).bitmap_bytes();
        a.images(16);
        b.images(16);
        let held = a.images(24); // most recent, and still borrowed
        assert_eq!(trim(&[&a, &b], 10 * per), 0, "all fit");
        assert_eq!(trim(&[&a, &b], 1), 2 * per);
        assert_eq!((a.loaded().0, b.loaded().0), (1, 0), "only a's 24 px is left");
        // Dropped images come back on the next draw; borrowed ones stay valid.
        assert!(held.glyph(0).is_some());
        assert_eq!(b.images(16).bytes(), per);
        // Metrics are never trimmed.
        assert_eq!(b.metrics(24).kern('A', 'V'), -64);
    }

    #[test]
    fn images_go_in_fast_memory_when_asked() {
        use std::alloc::{alloc, dealloc};
        use std::sync::atomic::AtomicUsize;
        static LIVE: AtomicUsize = AtomicUsize::new(0);
        unsafe fn fast_alloc(l: Layout) -> *mut u8 {
            LIVE.fetch_add(l.size(), Ordering::SeqCst);
            unsafe { alloc(l) }
        }
        unsafe fn fast_free(p: *mut u8, l: Layout) {
            LIVE.fetch_sub(l.size(), Ordering::SeqCst);
            unsafe { dealloc(p, l) }
        }
        static FAST: FastMemory = FastMemory { alloc: fast_alloc, free: fast_free };
        set_fast_memory(&FAST);
        let f = sample();
        let plain = LazyFont::open(f.encode()).unwrap();
        assert!(!plain.images(24).in_fast_memory());
        let hot = LazyFont::open(f.encode()).unwrap();
        hot.prefer_fast_memory();
        let images = hot.images(24);
        assert!(images.in_fast_memory());
        assert_eq!(hot.fast_bytes(), f.size(24).bitmap_bytes());
        assert_eq!(images.glyph(hot.metrics(24).index('A').unwrap()).unwrap().bits, &[0xFF; 8]);
        drop(images);
        trim(&[&hot], 0);
        trim(&[&hot], 0);
        assert_eq!(hot.loaded().0, 1, "the most recent size is kept");
        hot.images(16);
        trim(&[&hot], 1);
        assert_eq!(hot.fast_bytes(), f.size(16).bitmap_bytes(), "24 px freed");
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
        assert_eq!(lazy.metrics(24).lookup('A'), None);
        assert_eq!(lazy.metrics(24).ascent, 24);
        assert_eq!(lazy.metrics(16).lookup('A'), Some(2), "' ', '?', 'A', 'V'");
    }
}
