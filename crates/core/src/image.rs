//! Grayscale images for a 1-bit panel: JPEG, PNG and SVG (see [`crate::svg`])
//! decoding, area-averaged downscaling, and Atkinson dithering (the halftone
//! look in the mockup).

use alloc::{vec, vec::Vec};

use embedded_graphics::prelude::*;
use miniz_oxide::{
    DataFormat, MZFlush, MZStatus,
    inflate::stream::{InflateState, inflate},
};
use zune_jpeg::{JpegDecoder, RawImcuRowStatus};
use zune_png::{
    PngDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

use crate::display::Framebuffer;

/// 8-bit grayscale, row-major, 0 = black, 255 = white.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gray {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// [`Gray::enhanced`] and [`Gray::leveled`]: the share of pixels
/// (numerator, denominator) let go to pure black at the dark end, and to
/// white at the light end.
const CLIP: (usize, usize) = (1, 100);
/// [`Gray::leveled`]: how near black (or white) a picture's darkest (or
/// lightest) pixels must be for them to be made black (white).
const NEAR: i32 = 64;
/// [`Gray::enhanced`]: how much of each pixel's difference from its
/// neighbours' average is added back (numerator, denominator).
const SHARPEN: (i32, i32) = (3, 4);

/// Largest image dimension we'll decode. Bigger files are rejected rather than
/// risking the heap: a 4096x4096 grayscale decode is already 16 MiB.
const MAX_DECODE: usize = 4096;

const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Most heap one image decode may take, from start to finish. Bigger images
/// are refused (drawn blank) instead of risking the heap: on the device a
/// failed allocation aborts the firmware, and 8 MB of PSRAM also holds the
/// fonts, the book and the screens. The simulator keeps the same limit, so it
/// shows what the device would.
pub const DECODE_BUDGET: usize = 2 << 20;

/// Peak heap a decode of `bytes` takes, worked out from its headers: what
/// zune-jpeg and zune-png allocate, measured on real files, rounded up.
/// `None` if the headers can't be read.
pub fn decode_cost(bytes: &[u8]) -> Option<usize> {
    if crate::svg::is_svg(bytes) {
        // The canvas at its intrinsic size; one shape's edges are small.
        let (w, h) = crate::svg::size(bytes)?;
        return (w as usize).checked_mul(h as usize)?.checked_add(64 << 10);
    }
    if bytes.starts_with(PNG_MAGIC) { png_cost(bytes) } else { jpeg_cost(bytes) }
}

/// A PNG decode holds the inflated scanlines (one filter byte a row), the
/// 8-bit pixels they expand to, and our gray copy; growing the inflate buffer
/// adds up to a quarter. Measured: 3.5x (gray) to 9x (RGBA) the pixel count.
fn png_cost(bytes: &[u8]) -> Option<usize> {
    let (w, h, depth, color) = png_header(bytes)?;
    // Samples per pixel as stored, and as decoded to 8 bits (a palette
    // expands to RGB, or RGBA with transparency: count the larger).
    let (stored, expanded) = match color {
        0 => (1, 1),
        2 => (3, 3),
        3 => (1, 4),
        4 => (2, 2),
        6 => (4, 4),
        _ => return None,
    };
    let inflated = h.checked_mul(1 + w.checked_mul(stored * depth)?.div_ceil(8))?;
    let pixels = w.checked_mul(h)?;
    let held = inflated.max(pixels.checked_mul(expanded)?);
    held.checked_mul(2)?.checked_add(pixels)?.checked_mul(5).map(|n| n / 4)
}

/// Width, height, bit depth and color type from a PNG's IHDR, which always
/// comes first.
fn png_header(bytes: &[u8]) -> Option<(usize, usize, usize, u8)> {
    let ihdr = bytes.strip_prefix(PNG_MAGIC)?.get(..8 + 13)?;
    if &ihdr[4..8] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(ihdr[8..12].try_into().ok()?) as usize;
    let h = u32::from_be_bytes(ihdr[12..16].try_into().ok()?) as usize;
    Some((w, h, ihdr[16] as usize, ihdr[17]))
}

/// A baseline JPEG decodes in MCU rows into the output: about the pixel count
/// (1.05x measured). A progressive one first keeps every DCT coefficient of
/// every component, two bytes each, then converts: 3x the pixel count for
/// gray, 4.1x for 4:2:0 color, 7x for 4:4:4.
fn jpeg_cost(bytes: &[u8]) -> Option<usize> {
    let f = jpeg_frame(bytes)?;
    let pixels = (f.width as usize).checked_mul(f.height as usize)?;
    if !f.progressive {
        return pixels.checked_mul(11).map(|n| n / 10 + (64 << 10));
    }
    let (hmax, vmax) = f.sampling[..f.components].iter().fold((1, 1), |(h, v), &(ch, cv)| (h.max(ch), v.max(cv)));
    // Each component's plane, padded to whole MCUs.
    let mcu_cols = (f.width as usize).div_ceil(8 * hmax);
    let mcu_rows = (f.height as usize).div_ceil(8 * vmax);
    let mut coefficients = 0usize;
    for &(ch, cv) in &f.sampling[..f.components] {
        coefficients = coefficients.checked_add((mcu_cols * ch * 8).checked_mul(mcu_rows * cv * 8)?)?;
    }
    // Plus the output, and an eighth more for the color conversion's buffers
    // (4:2:0 measured 0.16 MB over coefficients + output at 1663x2560).
    coefficients.checked_mul(2)?.checked_add(pixels + pixels / 8)?.checked_add(64 << 10)
}

/// Size of a `width` x `height` image shrunk (or grown) to fit `max_w` x
/// `max_h`, keeping its aspect ratio.
fn fit_size(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    // Compare aspect ratios with integers: w/h vs max_w/max_h.
    if width as u64 * max_h as u64 > height as u64 * max_w as u64 {
        (max_w, (height as u64 * max_w as u64 / width as u64).max(1) as u32)
    } else {
        ((width as u64 * max_h as u64 / height as u64).max(1) as u32, max_h)
    }
}

/// Area-averaging resize, fed the source one row at a time from the top, so
/// a decoder can hand over strips and the full-size image never exists. Each
/// output pixel is the mean of the source pixels it covers (rounded down);
/// when enlarging, a source row or column is repeated.
struct Shrink {
    src_h: u32,
    h: u32,
    /// Output column `ox` covers source columns `cols[ox]..cols[ox + 1]`
    /// (at least one).
    cols: Vec<(u32, u32)>,
    /// Sums for the output row being gathered.
    sums: Vec<u32>,
    /// Next source row expected, and the output row it belongs to.
    y: u32,
    oy: u32,
    out: Gray,
}

impl Shrink {
    fn new(src_w: u32, src_h: u32, w: u32, h: u32) -> Self {
        let cols = (0..w as u64)
            .map(|ox| {
                let x0 = (ox * src_w as u64 / w as u64) as u32;
                let x1 = (((ox + 1) * src_w as u64 / w as u64) as u32).max(x0 + 1);
                (x0, x1)
            })
            .collect();
        Self { src_h, h, cols, sums: vec![0; w as usize], y: 0, oy: 0, out: Gray::new(w, h, 255) }
    }

    /// Source rows covered by output row `oy`.
    fn rows(&self, oy: u32) -> (u32, u32) {
        let y0 = (oy as u64 * self.src_h as u64 / self.h as u64) as u32;
        let y1 = (((oy + 1) as u64 * self.src_h as u64 / self.h as u64) as u32).max(y0 + 1);
        (y0, y1)
    }

    /// The next source row (`src_w` pixels).
    fn row(&mut self, row: &[u8]) {
        let y = self.y;
        self.y += 1;
        // Enlarging, one source row can make several output rows.
        while self.oy < self.h {
            let (y0, y1) = self.rows(self.oy);
            if y < y0 {
                return;
            }
            for (sum, &(x0, x1)) in self.sums.iter_mut().zip(&self.cols) {
                *sum += row[x0 as usize..x1 as usize].iter().map(|&p| p as u32).sum::<u32>();
            }
            if y + 1 < y1 {
                return;
            }
            let w = self.cols.len();
            let line = &mut self.out.pixels[self.oy as usize * w..][..w];
            for ((px, sum), &(x0, x1)) in line.iter_mut().zip(&mut self.sums).zip(&self.cols) {
                *px = (*sum / ((y1 - y0) * (x1 - x0))) as u8;
                *sum = 0;
            }
            self.oy += 1;
        }
    }

    fn finish(self) -> Gray {
        self.out
    }
}

struct JpegFrame {
    width: u16,
    height: u16,
    progressive: bool,
    components: usize,
    /// Horizontal and vertical sampling factor of each component.
    sampling: [(usize, usize); 4],
}

/// The frame header (SOFn) of a JPEG: size, kind and components.
fn jpeg_frame(bytes: &[u8]) -> Option<JpegFrame> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut i = 2;
    loop {
        // Markers may be padded with extra 0xFF bytes.
        while bytes.get(i)? == &0xFF && bytes.get(i + 1)? == &0xFF {
            i += 1;
        }
        if bytes.get(i)? != &0xFF {
            return None;
        }
        let marker = *bytes.get(i + 1)?;
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2; // standalone, no length
            continue;
        }
        let len = u16::from_be_bytes([*bytes.get(i + 2)?, *bytes.get(i + 3)?]) as usize;
        // SOF0..SOF15, minus DHT (C4), JPG (C8) and DAC (CC).
        if (0xC0..=0xCF).contains(&marker) && ![0xC4, 0xC8, 0xCC].contains(&marker) {
            let seg = bytes.get(i + 4..i + 2 + len)?;
            let height = u16::from_be_bytes([*seg.get(1)?, *seg.get(2)?]);
            let width = u16::from_be_bytes([*seg.get(3)?, *seg.get(4)?]);
            let components = *seg.get(5)? as usize;
            if components == 0 || components > 4 {
                return None;
            }
            let mut sampling = [(1, 1); 4];
            for (c, s) in sampling.iter_mut().enumerate().take(components) {
                let hv = *seg.get(6 + 3 * c + 1)?;
                *s = (((hv >> 4) as usize).max(1), ((hv & 15) as usize).max(1));
            }
            let progressive = matches!(marker, 0xC2 | 0xC6 | 0xCA | 0xCE);
            return Some(JpegFrame { width, height, progressive, components, sampling });
        }
        if marker == 0xDA || marker == 0xD9 {
            return None; // image data before any frame header
        }
        i += 2 + len;
    }
}

/// What the row-at-a-time PNG decode needs from the chunks before the
/// image data.
struct PngInfo<'a> {
    width: usize,
    height: usize,
    depth: u8,
    color: u8,
    /// The PLTE chunk's RGB triples, and the tRNS chunk: alphas for palette
    /// entries, or the one transparent gray or RGB value (16 bits a sample).
    palette: &'a [u8],
    trns: &'a [u8],
    /// Where the first IDAT chunk starts.
    idat: usize,
}

/// The chunks up to the image data of a PNG that is not interlaced, with a
/// valid color type and bit depth.
fn png_info(bytes: &[u8]) -> Option<PngInfo<'_>> {
    let (width, height, depth, color) = png_header(bytes)?;
    // IHDR: compression, filter method and interlace after depth and color.
    let (compression, filter, interlace) = (bytes[26], bytes[27], bytes[28]);
    let depth_ok = match color {
        0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(depth, 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(depth, 8 | 16),
        _ => false,
    };
    let fits = width > 0 && height > 0 && width <= MAX_DECODE && height <= MAX_DECODE;
    if !depth_ok || !fits || compression != 0 || filter != 0 || interlace != 0 {
        return None;
    }
    let (mut palette, mut trns): (&[u8], &[u8]) = (&[], &[]);
    let mut at = PNG_MAGIC.len();
    loop {
        let (kind, data) = png_chunk(bytes, at)?;
        match kind {
            b"PLTE" => palette = data,
            b"tRNS" => trns = data,
            b"IDAT" => break,
            b"IEND" => return None,
            _ => {}
        }
        at = at.checked_add(12 + data.len())?;
    }
    if color == 3 && palette.is_empty() {
        return None;
    }
    Some(PngInfo { width, height, depth: depth as u8, color, palette, trns, idat: at })
}

/// The type and data of the chunk at `at`; a chunk cut short by the end of
/// the file keeps what is there.
fn png_chunk(bytes: &[u8], at: usize) -> Option<(&[u8], &[u8])> {
    let len = u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize;
    let kind = bytes.get(at + 4..at + 8)?;
    let data = bytes.get(at + 8..)?;
    Some((kind, &data[..len.min(data.len())]))
}

/// The data of each IDAT chunk in the run starting at `at`, in order.
struct IdatChunks<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Iterator for IdatChunks<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let (kind, data) = png_chunk(self.bytes, self.at)?;
        if kind != b"IDAT" {
            return None;
        }
        // Past the end once the file runs out: the next call finds nothing.
        self.at = self.at.saturating_add(12 + data.len());
        Some(data)
    }
}

impl PngInfo<'_> {
    fn channels(&self) -> usize {
        match self.color {
            2 => 3,
            4 => 2,
            6 => 4,
            _ => 1,
        }
    }

    /// Sample `i` of an unfiltered scanline, as stored: an index or level
    /// below 8 bits, 16 bits whole.
    fn sample(&self, row: &[u8], i: usize) -> u16 {
        match self.depth {
            16 => u16::from_be_bytes([row[2 * i], row[2 * i + 1]]),
            8 => row[i] as u16,
            d => {
                let bit = i * d as usize;
                ((row[bit / 8] >> (8 - d as usize - bit % 8)) & ((1 << d) - 1)) as u16
            }
        }
    }

    /// A gray or color level as 8 bits: the top byte of 16, levels below 8
    /// bits stretched to 0..=255 (as zune-png does).
    fn level(&self, v: u16) -> u32 {
        match self.depth {
            16 => (v >> 8) as u32,
            8 => v as u32,
            d => v as u32 * 255 / ((1 << d) - 1),
        }
    }

    /// The transparent value of tRNS sample `c`, cut to the bit depth as
    /// zune-png does.
    fn transparent(&self, c: usize) -> Option<u16> {
        let v = u16::from_be_bytes(self.trns.get(2 * c..2 * c + 2)?.try_into().ok()?);
        Some(if self.depth == 16 { v } else { v & ((1 << self.depth) - 1) & 255 })
    }

    /// An unfiltered scanline to gray, as `from_png` converts: Rec. 601 luma,
    /// composited onto white paper.
    fn to_gray(&self, row: &[u8], out: &mut [u8]) {
        let n = self.channels();
        for (x, px) in out.iter_mut().enumerate() {
            let s = |c: usize| self.sample(row, x * n + c);
            let rgb = |r: u32, g: u32, b: u32| (r * 299 + g * 587 + b * 114) / 1000;
            let (luma, a) = match self.color {
                0 => {
                    let v = s(0);
                    (self.level(v), if self.transparent(0) == Some(v) { 0 } else { 255 })
                }
                2 => {
                    let (r, g, b) = (s(0), s(1), s(2));
                    let clear = self.trns.len() >= 6 && [r, g, b] == [0, 1, 2].map(|c| self.transparent(c).unwrap_or(0));
                    (rgb(self.level(r), self.level(g), self.level(b)), if clear { 0 } else { 255 })
                }
                3 => {
                    let i = s(0) as usize;
                    // Entries past the palette are black, as in zune-png.
                    let e = self.palette.get(3 * i..3 * i + 3).unwrap_or(&[0, 0, 0]);
                    (rgb(e[0] as u32, e[1] as u32, e[2] as u32), self.trns.get(i).copied().unwrap_or(255) as u32)
                }
                4 => (self.level(s(0)), self.level(s(1))),
                _ => (rgb(self.level(s(0)), self.level(s(1)), self.level(s(2))), self.level(s(3))),
            };
            *px = ((luma * a + 255 * (255 - a)) / 255) as u8;
        }
    }
}

/// Undo a PNG scanline's filter, given the unfiltered row above (zeros for
/// the first). `false` for an unknown filter.
fn unfilter(filter: u8, row: &mut [u8], prev: &[u8], bpp: usize) -> bool {
    match filter {
        0 => {}
        1 => {
            for i in bpp..row.len() {
                row[i] = row[i].wrapping_add(row[i - bpp]);
            }
        }
        2 => {
            for (p, &up) in row.iter_mut().zip(prev) {
                *p = p.wrapping_add(up);
            }
        }
        3 => {
            for i in 0..row.len() {
                let left = if i >= bpp { row[i - bpp] } else { 0 };
                row[i] = row[i].wrapping_add(((left as u16 + prev[i] as u16) / 2) as u8);
            }
        }
        4 => {
            for i in 0..row.len() {
                let (a, c) = if i >= bpp { (row[i - bpp], prev[i - bpp]) } else { (0, 0) };
                let b = prev[i];
                let p = a as i16 + b as i16 - c as i16;
                let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
                let predictor = if pa <= pb && pa <= pc {
                    a
                } else if pb <= pc {
                    b
                } else {
                    c
                };
                row[i] = row[i].wrapping_add(predictor);
            }
        }
        _ => return false,
    }
    true
}

fn within_budget(bytes: &[u8]) -> bool {
    decode_cost(bytes).is_some_and(|c| c <= DECODE_BUDGET)
}

impl Gray {
    pub fn new(width: u32, height: u32, fill: u8) -> Self {
        Self { width, height, pixels: vec![fill; (width * height) as usize] }
    }

    /// Decode a baseline or progressive JPEG straight to grayscale.
    ///
    /// Memory: the full-size decode, at least `width * height` bytes (see
    /// [`decode_cost`]). Images over [`DECODE_BUDGET`] are refused: Moby
    /// Dick's 1663x2560 cover would take 4.3 MB.
    pub fn from_jpeg(bytes: &[u8]) -> Option<Self> {
        if !within_budget(bytes) {
            return None;
        }
        let options = DecoderOptions::default()
            .jpeg_set_out_colorspace(ColorSpace::Luma)
            .set_max_width(MAX_DECODE)
            .set_max_height(MAX_DECODE);
        let mut dec = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
        let pixels = dec.decode().ok()?;
        let info = dec.info()?;
        let (width, height) = (info.width as u32, info.height as u32);
        (pixels.len() == (width * height) as usize).then_some(Self { width, height, pixels })
    }

    /// Decode a JPEG or PNG straight to `w` x `h`, area-averaged as
    /// [`resize`](Self::resize) does, with the same result.
    ///
    /// Baseline JPEGs in YCbCr or gray, the usual kind, are decoded a strip of
    /// 8 or 16 rows at a time into the shrinking, so they never exist full
    /// size: Moby Dick's 1663x2560 cover takes about 80 KB on the way instead
    /// of 4.3 MB, and any size works. PNGs that aren't interlaced are
    /// decoded a row at a time the same way (see [`png_rows`](Self::png_rows)).
    /// Everything else is decoded whole first, within [`DECODE_BUDGET`].
    pub fn decode_resized(bytes: &[u8], w: u32, h: u32) -> Option<Self> {
        if w == 0 || h == 0 || (w as usize).saturating_mul(h as usize) > DECODE_BUDGET {
            return None;
        }
        if crate::svg::is_svg(bytes) {
            // Drawn at the size wanted: no full-size image to shrink.
            return crate::svg::render(bytes, w, h);
        }
        let streamed = if bytes.starts_with(PNG_MAGIC) { Self::png_rows(bytes, w, h) } else { Self::jpeg_strips(bytes, w, h) };
        if let Some(streamed) = streamed {
            return streamed;
        }
        Self::decode(bytes).map(|g| g.resize(w, h))
    }

    /// Decode a JPEG or PNG shrunk to fit `max_w` x `max_h`, keeping its
    /// aspect ratio (see [`fit`](Self::fit) and [`decode_resized`](Self::decode_resized)).
    pub fn decode_fit(bytes: &[u8], max_w: u32, max_h: u32) -> Option<Self> {
        let (sw, sh) = Self::size(bytes)?;
        let (w, h) = fit_size(sw, sh, max_w, max_h);
        Self::decode_resized(bytes, w, h)
    }

    /// The strip-at-a-time decode of [`decode_resized`](Self::decode_resized).
    /// `None` if the JPEG is not one it handles (progressive, RGB, CMYK...),
    /// `Some(None)` if it is but does not decode.
    fn jpeg_strips(bytes: &[u8], w: u32, h: u32) -> Option<Option<Self>> {
        if jpeg_frame(bytes)?.progressive {
            return None;
        }
        let options = DecoderOptions::default().set_max_width(MAX_DECODE).set_max_height(MAX_DECODE);
        let mut dec = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
        if dec.decode_headers().is_err() {
            return Some(None);
        }
        // The first plane is the picture's gray only in these two.
        if !matches!(dec.input_colorspace()?, ColorSpace::YCbCr | ColorSpace::Luma) {
            return None;
        }
        let (sw, sh) = dec.dimensions()?;
        let mut raw = dec.raw_output();
        let n = raw.num_components()?;
        let layout = raw.layout()?;
        // One iMCU row of every component (the decoder wants them all); only
        // the first is used.
        let mut storage: Vec<Vec<u8>> =
            layout[..n].iter().map(|p| vec![0; p.stride * p.vertical_sampling_factor * 8]).collect();
        let strides: Vec<usize> = layout[..n].iter().map(|p| p.stride).collect();
        let mut shrink = Shrink::new(sw as u32, sh as u32, w, h);
        let mut y = 0;
        loop {
            let mut planes: Vec<&mut [u8]> = storage.iter_mut().map(Vec::as_mut_slice).collect();
            match raw.decode_next_imcu_row(&mut planes, &strides) {
                Ok(RawImcuRowStatus::RowReady { rows_written }) => {
                    for r in 0..rows_written[0] {
                        if y < sh {
                            shrink.row(&storage[0][r * strides[0]..][..sw]);
                            y += 1;
                        }
                    }
                }
                Ok(RawImcuRowStatus::Complete) => break,
                // Truncated or broken: what arrived is kept, the rest is paper,
                // as a full decode would leave it.
                _ => break,
            }
        }
        if y == 0 {
            return Some(None);
        }
        Some(Some(shrink.finish()))
    }

    /// The row-at-a-time PNG decode of [`decode_resized`](Self::decode_resized):
    /// the image data is inflated a scanline at a time, unfiltered against the
    /// row above, turned to gray as [`from_png`](Self::from_png) does and fed
    /// to the shrinking. It holds the inflate window (about 43 KB), two
    /// scanlines and the output, whatever the image's size. `None` if the PNG
    /// is not one it handles (interlaced, or headers it can't read),
    /// `Some(None)` if it is but no row decodes.
    fn png_rows(bytes: &[u8], w: u32, h: u32) -> Option<Option<Self>> {
        let png = png_info(bytes)?;
        let channels = png.channels();
        let bits = channels * png.depth as usize;
        let stride = png.width.checked_mul(bits)?.div_ceil(8);
        // Bytes per pixel for the filters (a byte, below 8 bits a pixel).
        let bpp = (bits / 8).max(1);
        // The scanline being inflated (its filter byte first) and the one
        // above it, unfiltered: zeros above the first.
        let mut cur = vec![0u8; 1 + stride];
        let mut prev = vec![0u8; 1 + stride];
        let mut gray = vec![0u8; png.width];
        let mut state = InflateState::new_boxed(DataFormat::ZLibIgnoreChecksum);
        let mut chunks = IdatChunks { bytes, at: png.idat };
        let mut input: &[u8] = &[];
        let mut shrink = Shrink::new(png.width as u32, png.height as u32, w, h);
        let mut y = 0;
        // Truncated or broken: the rows that arrived are kept, the rest is
        // paper, as with JPEGs.
        'rows: while y < png.height {
            let mut filled = 0;
            while filled < cur.len() {
                // With the input used up, the window may still hold
                // inflated bytes: keep asking until nothing comes.
                if input.is_empty()
                    && let Some(data) = chunks.next()
                {
                    input = data;
                    continue;
                }
                let r = inflate(&mut state, input, &mut cur[filled..], MZFlush::None);
                input = &input[r.bytes_consumed..];
                filled += r.bytes_written;
                let progress = r.bytes_consumed + r.bytes_written > 0;
                match r.status {
                    Ok(MZStatus::Ok) if progress => {}
                    Ok(MZStatus::StreamEnd) if filled == cur.len() => {}
                    _ => break 'rows,
                }
            }
            if !unfilter(cur[0], &mut cur[1..], &prev[1..], bpp) {
                break;
            }
            png.to_gray(&cur[1..], &mut gray);
            shrink.row(&gray);
            core::mem::swap(&mut cur, &mut prev);
            y += 1;
        }
        Some((y > 0).then(|| shrink.finish()))
    }

    /// Decode a JPEG, PNG or SVG (told apart by their signatures; an SVG is
    /// drawn at its intrinsic size).
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if crate::svg::is_svg(bytes) {
            let (w, h) = crate::svg::size(bytes)?;
            return within_budget(bytes).then(|| crate::svg::render(bytes, w, h)).flatten();
        }
        if bytes.starts_with(PNG_MAGIC) { Self::from_png(bytes) } else { Self::from_jpeg(bytes) }
    }

    /// Width and height of a JPEG or PNG from its headers, or an SVG's
    /// intrinsic size, without decoding it.
    pub fn size(bytes: &[u8]) -> Option<(u32, u32)> {
        if crate::svg::is_svg(bytes) {
            return crate::svg::size(bytes);
        }
        let (w, h) = if bytes.starts_with(PNG_MAGIC) {
            // From the IHDR: zune-png's header pass allocates its buffers.
            let (w, h, _, _) = png_header(bytes)?;
            (w, h)
        } else {
            let mut dec = JpegDecoder::new(ZCursor::new(bytes));
            dec.decode_headers().ok()?;
            dec.dimensions()?
        };
        (w > 0 && h > 0 && w <= MAX_DECODE && h <= MAX_DECODE).then_some((w as u32, h as u32))
    }

    /// Decode a PNG (any color type and depth; the first frame of an APNG)
    /// to grayscale, with transparent parts on white paper. Refused over
    /// [`DECODE_BUDGET`].
    pub fn from_png(bytes: &[u8]) -> Option<Self> {
        if !within_budget(bytes) {
            return None;
        }
        // Not png_set_add_alpha_channel: zune-png 0.5 then leaves 1-4 bit
        // grayscale unexpanded.
        let options = DecoderOptions::default()
            .png_set_strip_to_8bit(true)
            .set_max_width(MAX_DECODE)
            .set_max_height(MAX_DECODE);
        let mut dec = PngDecoder::new_with_options(ZCursor::new(bytes), options);
        let raw = dec.decode_raw().ok()?;
        let (w, h) = dec.dimensions()?;
        let (n, alpha) = match dec.colorspace()? {
            ColorSpace::Luma => (1, false),
            ColorSpace::LumaA => (2, true),
            ColorSpace::RGB => (3, false),
            ColorSpace::RGBA => (4, true),
            _ => return None,
        };
        if raw.len() != w * h * n {
            return None;
        }
        let pixels = raw
            .chunks_exact(n)
            .map(|p| {
                // Rec. 601 luma, composited onto white paper.
                let luma = if n < 3 { p[0] as u32 } else { (p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000 };
                let a = if alpha { p[n - 1] as u32 } else { 255 };
                ((luma * a + 255 * (255 - a)) / 255) as u8
            })
            .collect();
        Some(Self { width: w as u32, height: h as u32, pixels })
    }

    /// Scale to fit inside `max_w` x `max_h`, keeping the aspect ratio. Each
    /// output pixel averages the source pixels it covers, so fine detail turns
    /// into the right gray instead of aliasing.
    pub fn fit(&self, max_w: u32, max_h: u32) -> Self {
        if self.width == 0 || self.height == 0 {
            return Self::new(0, 0, 255);
        }
        let (w, h) = fit_size(self.width, self.height, max_w, max_h);
        self.resize(w, h)
    }

    /// The `w` x `h` part with its top-left corner at (`x`, `y`), clipped
    /// to the image.
    pub fn crop(&self, x: u32, y: u32, w: u32, h: u32) -> Self {
        let (x, y) = (x.min(self.width), y.min(self.height));
        let (w, h) = (w.min(self.width - x), h.min(self.height - y));
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for row in self.pixels.chunks_exact(self.width.max(1) as usize).skip(y as usize).take(h as usize) {
            pixels.extend_from_slice(&row[x as usize..(x + w) as usize]);
        }
        Self { width: w, height: h, pixels }
    }

    /// Turned a quarter clockwise: the top goes to the right-hand side.
    pub fn turned(&self) -> Self {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut pixels = alloc::vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                // (x, y) lands at column h-1-y of row x.
                pixels[x * h + (h - 1 - y)] = self.pixels[y * w + x];
            }
        }
        Self { width: self.height, height: self.width, pixels }
    }

    /// Area-averaging resize (for shrinking; enlarging just repeats pixels).
    pub fn resize(&self, w: u32, h: u32) -> Self {
        if self.width == 0 || self.height == 0 || w == 0 || h == 0 {
            return Self::new(w, h, 255);
        }
        let mut shrink = Shrink::new(self.width, self.height, w, h);
        for row in self.pixels.chunks_exact(self.width as usize) {
            shrink.row(row);
        }
        shrink.finish()
    }

    /// Made to read well small on e-paper, for covers: the levels stretched
    /// so the darkest [`CLIP`] of the pixels go black and the lightest go
    /// white (a pale scan gets its blacks), then sharpened with an unsharp
    /// mask over each pixel's 3x3 neighbourhood, [`SHARPEN`] strong, to win
    /// back the edges shrinking softened. A flat image is left as it is.
    pub fn enhanced(&self) -> Self {
        if self.pixels.is_empty() {
            return self.clone();
        }
        let stretched = self.stretched(false);
        let (w, h) = (self.width as i32, self.height as i32);
        let at = |x: i32, y: i32| stretched[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize];
        let mut pixels = Vec::with_capacity(self.pixels.len());
        for y in 0..h {
            for x in 0..w {
                let mut sum = 0;
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        sum += at(x + dx, y + dy);
                    }
                }
                let p = at(x, y);
                let detail = p - sum / 9;
                pixels.push((p + detail * SHARPEN.0 / SHARPEN.1).clamp(0, 255) as u8);
            }
        }
        Self { width: self.width, height: self.height, pixels }
    }

    /// For pictures in books: a scan's near-blacks made black and its
    /// near-whites white, so they don't dither into speckle against the
    /// panel's darkest and lightest grays. Unlike [`Self::enhanced`] the
    /// levels only move at an end that's already within [`NEAR`] of black
    /// or white: a picture meant to be pale stays pale, and nothing is
    /// sharpened.
    pub fn leveled(&self) -> Self {
        let pixels = self.stretched(true).into_iter().map(|p| p as u8).collect();
        Self { width: self.width, height: self.height, pixels }
    }

    /// The pixels with the levels stretched from the darkest [`CLIP`] (to
    /// black) to the lightest (to white); if `near_only`, an end moves only
    /// if it's within [`NEAR`] of black or white. Unchanged if the two are
    /// too close (a flat image).
    fn stretched(&self, near_only: bool) -> Vec<i32> {
        let n = self.pixels.len();
        let mut hist = [0usize; 256];
        for &p in &self.pixels {
            hist[p as usize] += 1;
        }
        let clip = n * CLIP.0 / CLIP.1;
        let level = |from_dark: bool| {
            let mut seen = 0;
            let order: &mut dyn Iterator<Item = usize> = if from_dark { &mut (0..256) } else { &mut (0..256).rev() };
            for v in order {
                seen += hist[v];
                if seen > clip {
                    return v as i32;
                }
            }
            if from_dark { 255 } else { 0 }
        };
        let (mut lo, mut hi) = (level(true), level(false));
        if near_only {
            if lo > NEAR {
                lo = 0;
            }
            if hi < 255 - NEAR {
                hi = 255;
            }
        }
        if hi - lo >= 16 {
            self.pixels.iter().map(|&p| ((p as i32 - lo) * 255 / (hi - lo)).clamp(0, 255)).collect()
        } else {
            self.pixels.iter().map(|&p| p as i32).collect()
        }
    }

    /// Atkinson dithering to `depth`. It spreads only 3/4 of the error, which
    /// keeps highlights and shadows clean: well suited to e-paper. In
    /// [`Depth::Gray`] each pixel goes to the nearest of the panel's four
    /// levels, so the dither only fills in between them.
    pub fn dither(&self, depth: Depth) -> Bitmap {
        let (w, h) = (self.width as i32, self.height as i32);
        let mut err: Vec<i16> = self.pixels.iter().map(|&p| p as i16).collect();
        let mut bm = Bitmap::new(self.width, self.height, depth);
        let steps = if depth == Depth::Gray { 3 } else { 1 };
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) as usize;
                let old = err[i];
                // Luma step 0 (black) ..= steps (white), nearest to `old`.
                let q = ((old.clamp(0, 255) * steps + 127) / 255).clamp(0, steps);
                bm.set(x as u32, y as u32, (3 * (steps - q) / steps) as u8);
                let e = (old - q * 255 / steps) / 8;
                for (dx, dy) in [(1, 0), (2, 0), (-1, 1), (0, 1), (1, 1), (0, 2)] {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx >= 0 && nx < w && ny < h {
                        let j = (ny * w + nx) as usize;
                        err[j] = (err[j] + e).clamp(-255, 510);
                    }
                }
            }
        }
        bm
    }
}

/// How many ink levels images are drawn in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Depth {
    /// 1-bit: black and white, dithered. Crisp in a fast refresh.
    #[default]
    Bw,
    /// 2-bit: the panel's four levels. Smoother, but only a grayscale
    /// refresh shows the two grays (a fast one shows 2/3 ink and up as black).
    Gray,
}

/// A dithered image in ink levels 0 (paper) ..= 3 (black), as two 1-bit
/// planes like the framebuffer's: `ink` for levels 2-3 (black in a fast
/// refresh), `odd` for levels 1 and 3 (empty for a [`Depth::Bw`] image,
/// whose pixels are only 0 or 3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    ink: Vec<u8>,
    odd: Vec<u8>,
}

impl Bitmap {
    pub fn new(width: u32, height: u32, depth: Depth) -> Self {
        let n = (width * height).div_ceil(8) as usize;
        Self { width, height, ink: vec![0; n], odd: if depth == Depth::Gray { vec![0; n] } else { Vec::new() } }
    }

    /// The black/white and gray planes, for saving; [`Self::from_planes`]
    /// reads them back. The gray plane is empty for a [`Depth::Bw`] image.
    pub fn planes(&self) -> (&[u8], &[u8]) {
        (&self.ink, &self.odd)
    }

    /// An image from saved [`planes`](Self::planes); `None` if they aren't
    /// the size `width` x `height` needs.
    pub fn from_planes(width: u32, height: u32, ink: Vec<u8>, odd: Vec<u8>) -> Option<Self> {
        let n = (width as usize * height as usize).div_ceil(8);
        (ink.len() == n && (odd.is_empty() || odd.len() == n)).then_some(Self { width, height, ink, odd })
    }

    /// Set ink level `level` (0..=3); without a gray plane it rounds to 0 or 3.
    fn set(&mut self, x: u32, y: u32, level: u8) {
        let i = (y * self.width + x) as usize;
        let (byte, m) = (i / 8, 0x80u8 >> (i % 8));
        let put = |plane: &mut [u8], on: bool| if on { plane[byte] |= m } else { plane[byte] &= !m };
        put(&mut self.ink, level >= 2);
        if self.odd.is_empty() {
            return;
        }
        put(&mut self.odd, level & 1 == 1);
    }

    fn bit(plane: &[u8], i: usize) -> bool {
        plane.get(i / 8).is_some_and(|b| b & (0x80 >> (i % 8)) != 0)
    }

    /// Ink level of a pixel: 0 = paper .. 3 = black.
    pub fn level(&self, x: u32, y: u32) -> u8 {
        let i = (y * self.width + x) as usize;
        match (Self::bit(&self.ink, i), self.odd.is_empty()) {
            (ink, true) => 3 * ink as u8,
            (ink, false) => 2 * ink as u8 + Self::bit(&self.odd, i) as u8,
        }
    }

    /// True if the pixel is black in a fast (1-bit) refresh.
    pub fn ink(&self, x: u32, y: u32) -> bool {
        Self::bit(&self.ink, (y * self.width + x) as usize)
    }

    /// Draw at `at` (top-left), every pixel written (paper too), so it
    /// fully covers what was underneath; a column at a time.
    pub fn draw(&self, fb: &mut Framebuffer, at: Point) {
        let words = (self.height as usize).div_ceil(64);
        let cover: Vec<u64> = (0..words).map(|w| if (w + 1) * 64 <= self.height as usize { !0 } else { (1u64 << (self.height as usize % 64)) - 1 }).collect();
        let (mut ink, mut odd) = (alloc::vec![0u64; words], alloc::vec![0u64; words]);
        let gray = !self.odd.is_empty();
        for x in 0..self.width {
            ink.fill(0);
            odd.fill(0);
            for y in 0..self.height {
                let i = (y * self.width + x) as usize;
                let bit = 1 << (y % 64);
                if Self::bit(&self.ink, i) {
                    ink[y as usize / 64] |= bit;
                }
                if gray && Self::bit(&self.odd, i) {
                    odd[y as usize / 64] |= bit;
                }
            }
            // 1-bit ink is level 3: black in both planes.
            fb.write_column(at.x + x as i32, at.y, self.height as usize, &cover, &ink, if gray { &odd } else { &ink });
        }
    }

    /// The same, a pixel at a time (the reference the fast path is tested against).
    #[cfg(test)]
    pub fn draw_slow(&self, fb: &mut Framebuffer, at: Point) {
        let pixels = (0..self.height).flat_map(move |y| {
            (0..self.width).map(move |x| Pixel(at + Point::new(x as i32, y as i32), embedded_graphics::pixelcolor::Gray2::new(3 - self.level(x, y))))
        });
        let _ = fb.draw_iter(pixels);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(w: u32, h: u32) -> Gray {
        let pixels = (0..h).flat_map(|_| (0..w).map(move |x| (x * 255 / (w - 1)) as u8)).collect();
        Gray { width: w, height: h, pixels }
    }

    #[test]
    fn fast_bitmap_draw_matches_pixels() {
        let (mut a, mut b) = (Framebuffer::new(), Framebuffer::new());
        for (at, depth) in [(Point::new(5, 9), Depth::Bw), (Point::new(-10, 700), Depth::Gray), (Point::new(440, -20), Depth::Bw), (Point::new(200, 300), Depth::Gray)] {
            let bm = ramp(77, 133).dither(depth);
            bm.draw(&mut a, at);
            bm.draw_slow(&mut b, at);
        }
        for y in 0..crate::display::HEIGHT {
            for x in 0..crate::display::WIDTH {
                assert_eq!(a.level(x, y), b.level(x, y), "pixel ({x}, {y})");
            }
        }
        assert!(a.as_bytes() == b.as_bytes() && a.gray_plane() == b.gray_plane());
    }

    #[test]
    fn fit_keeps_aspect_ratio() {
        let g = Gray::new(1663, 2560, 128);
        let t = g.fit(60, 90);
        assert_eq!((t.width, t.height), (58, 90));
        assert!(t.pixels.iter().all(|&p| p == 128), "flat gray stays flat");
        let wide = Gray::new(400, 100, 0).fit(100, 100);
        assert_eq!((wide.width, wide.height), (100, 25));
    }

    #[test]
    fn enhanced_stretches_levels() {
        // A pale ramp, 100..=200, comes out from black to white.
        let g = Gray { width: 101, height: 1, pixels: (100..=200).collect() };
        let e = g.enhanced();
        assert!(e.pixels[0] == 0 && e.pixels[100] == 255, "{:?}", (e.pixels[0], e.pixels[100]));
        assert!(e.pixels.windows(2).all(|w| w[0] <= w[1]), "still a ramp");
    }

    #[test]
    fn leveled_makes_near_black_and_white_pure() {
        // A muddy scan, 30..=220: its ends go to black and white.
        let g = Gray { width: 191, height: 1, pixels: (30..=220).collect() };
        let l = g.leveled();
        assert!(l.pixels[0] == 0 && l.pixels[190] == 255, "{:?}", (l.pixels[0], l.pixels[190]));
        assert!(l.pixels.windows(2).all(|w| w[0] <= w[1]), "still a ramp");
    }

    #[test]
    fn leveled_leaves_pale_pictures_pale() {
        // Light grays only (a pale drawing): nothing's darkened.
        let g = Gray { width: 101, height: 1, pixels: (140..=240).collect() };
        let l = g.leveled();
        assert!(l.pixels.iter().zip(&g.pixels).all(|(a, b)| a >= b), "never darker");
        assert!(l.pixels[0] > 128, "the darkest still a light gray: {}", l.pixels[0]);
        assert_eq!(l.pixels[100], 255, "near white made white");
        // Dark only (a night scene): nothing's lightened.
        let g = Gray { width: 101, height: 1, pixels: (10..=110).collect() };
        let l = g.leveled();
        assert!(l.pixels.iter().zip(&g.pixels).all(|(a, b)| a <= b), "never lighter");
        assert!(l.pixels[0] == 0 && l.pixels[100] > 96, "{:?}", (l.pixels[0], l.pixels[100]));
    }

    #[test]
    fn enhanced_leaves_flat_images_alone() {
        for luma in [0, 90, 255] {
            assert_eq!(Gray::new(8, 8, luma).enhanced(), Gray::new(8, 8, luma));
        }
    }

    #[test]
    fn enhanced_sharpens_edges() {
        // Two grays meeting, with black and white at the ends (so the
        // levels already span the range): each side of the edge is pushed
        // away from the other; away from it nothing changes.
        let row = [0u8, 100, 100, 100, 160, 160, 160, 255];
        let g = Gray { width: 8, height: 3, pixels: row.repeat(3) };
        let mid = &g.enhanced().pixels[8..16];
        assert_eq!((mid[2], mid[5]), (100, 160), "{mid:?}");
        assert!(mid[3] < 100 && mid[4] > 160, "overshoot either side of the edge: {mid:?}");
    }

    #[test]
    fn resize_averages() {
        let g = Gray { width: 2, height: 1, pixels: vec![0, 255] };
        assert_eq!(g.resize(1, 1).pixels, [127]);
    }

    #[test]
    fn dither_tracks_gray_level() {
        let ink_fraction = |level: u8| {
            let bm = Gray::new(64, 64, level).dither(Depth::Bw);
            (0..64).flat_map(|y| (0..64).map(move |x| (x, y))).filter(|&(x, y)| bm.ink(x, y)).count() as f32 / 4096.0
        };
        assert_eq!(ink_fraction(0), 1.0);
        assert_eq!(ink_fraction(255), 0.0);
        let mid = ink_fraction(128);
        assert!((0.35..0.65).contains(&mid), "50% gray gave {mid}");
        // Left (dark) side of a ramp gets more ink than the right.
        let bm = ramp(64, 16).dither(Depth::Bw);
        let count = |xs: core::ops::Range<u32>| xs.flat_map(|x| (0..16).map(move |y| (x, y))).filter(|&(x, y)| bm.ink(x, y)).count();
        assert!(count(0..16) > count(48..64));
    }

    #[test]
    fn gray_dither_uses_four_levels() {
        // Flat tones at the panel's levels come out flat, without dither.
        for (luma, level) in [(0, 3), (85, 2), (170, 1), (255, 0)] {
            let bm = Gray::new(16, 16, luma).dither(Depth::Gray);
            assert!((0..16).all(|y| (0..16).all(|x| bm.level(x, y) == level)), "luma {luma}");
        }
        // In between, only the two neighbouring levels, in about the right mix.
        let bm = Gray::new(64, 64, 128).dither(Depth::Gray);
        let levels: Vec<u8> = (0..64).flat_map(|y| (0..64).map(move |x| (x, y))).map(|(x, y)| bm.level(x, y)).collect();
        assert!(levels.iter().all(|&l| l == 1 || l == 2));
        let mean = levels.iter().map(|&l| l as f32).sum::<f32>() / levels.len() as f32;
        assert!((1.3..1.7).contains(&mean), "mean ink level {mean}");
        // 1-bit has no grays.
        let bw = ramp(64, 16).dither(Depth::Bw);
        assert!((0..16).all(|y| (0..64).all(|x| matches!(bw.level(x, y), 0 | 3))));
    }

    /// Encode a w x h PNG with the reference encoder.
    fn png(w: u32, h: u32, color: png::ColorType, depth: png::BitDepth, palette: Option<&[u8]>, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(color);
        enc.set_depth(depth);
        if let Some(p) = palette {
            enc.set_palette(p.to_vec());
        }
        enc.write_header().unwrap().write_image_data(data).unwrap();
        out
    }

    #[test]
    fn decodes_png_of_every_kind() {
        use png::{BitDepth::*, ColorType::*};
        // 2x1 images: black then white, in each color type and depth.
        type Case<'a> = (png::ColorType, png::BitDepth, Option<&'a [u8]>, &'a [u8]);
        let cases: [Case; 9] = [
            (Grayscale, One, None, &[0b0100_0000]),
            (Grayscale, Four, None, &[0x0F]),
            (Indexed, One, Some(&[0, 0, 0, 255, 255, 255]), &[0b0100_0000]),
            (Indexed, Four, Some(&[0, 0, 0, 255, 255, 255]), &[0x01]),
            (Grayscale, Eight, None, &[0, 255]),
            (Grayscale, Sixteen, None, &[0, 0, 255, 255]),
            (Rgb, Eight, None, &[0, 0, 0, 255, 255, 255]),
            (Indexed, Eight, Some(&[0, 0, 0, 255, 255, 255]), &[0, 1]),
            (GrayscaleAlpha, Eight, None, &[0, 255, 255, 255]),
        ];
        for (color, depth, palette, data) in cases {
            let bytes = png(2, 1, color, depth, palette, data);
            assert_eq!(Gray::size(&bytes), Some((2, 1)));
            let g = Gray::decode(&bytes).unwrap_or_else(|| panic!("{color:?} {depth:?}"));
            assert_eq!(g.pixels, [0, 255], "{color:?} {depth:?}");
        }
        // Transparent ink is paper; half-transparent black is mid gray.
        let g = Gray::from_png(&png(3, 1, Rgba, Eight, None, &[0, 0, 0, 0, 0, 0, 0, 128, 0, 0, 0, 255])).unwrap();
        assert_eq!(g.pixels, [255, 127, 0]);
        // A palette with transparency (tRNS): entry 0 clear, so paper.
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, 2, 1);
        enc.set_color(Indexed);
        enc.set_palette(alloc::vec![0, 0, 0, 0, 0, 0]);
        enc.set_trns(alloc::vec![0, 255]);
        enc.write_header().unwrap().write_image_data(&[0, 1]).unwrap();
        assert_eq!(Gray::from_png(&out).unwrap().pixels, [255, 0]);
        // Color goes to its luma.
        let g = Gray::from_png(&png(1, 1, Rgb, Eight, None, &[255, 0, 0])).unwrap();
        assert_eq!(g.pixels, [76]);
    }

    /// The resize as it was before it took rows one at a time.
    fn reference_resize(g: &Gray, w: u32, h: u32) -> Gray {
        let mut out = Gray::new(w, h, 255);
        for oy in 0..h {
            let y0 = (oy as u64 * g.height as u64 / h as u64) as u32;
            let y1 = (((oy + 1) as u64 * g.height as u64 / h as u64) as u32).max(y0 + 1);
            for ox in 0..w {
                let x0 = (ox as u64 * g.width as u64 / w as u64) as u32;
                let x1 = (((ox + 1) as u64 * g.width as u64 / w as u64) as u32).max(x0 + 1);
                let mut sum = 0u32;
                for y in y0..y1 {
                    let row = (y * g.width) as usize;
                    sum += g.pixels[row + x0 as usize..row + x1 as usize].iter().map(|&p| p as u32).sum::<u32>();
                }
                out.pixels[(oy * w + ox) as usize] = (sum / ((y1 - y0) * (x1 - x0))) as u8;
            }
        }
        out
    }

    #[test]
    fn row_fed_resize_matches_reference() {
        let mut g = Gray::new(37, 23, 0);
        for (i, p) in g.pixels.iter_mut().enumerate() {
            *p = (i * 7919 % 251) as u8;
        }
        for (w, h) in [(37, 23), (10, 7), (1, 1), (36, 22), (5, 23), (37, 4), (80, 50), (100, 9), (3, 60)] {
            assert_eq!(g.resize(w, h), reference_resize(&g, w, h), "{w}x{h}");
        }
    }

    const STRIPS_420: &[u8] = include_bytes!("../tests/fixtures/strips-420.jpg");
    const STRIPS_GRAY: &[u8] = include_bytes!("../tests/fixtures/strips-gray.jpg");
    const STRIPS_PROGRESSIVE: &[u8] = include_bytes!("../tests/fixtures/strips-progressive.jpg");

    #[test]
    fn strip_decode_matches_whole_decode() {
        for (name, jpeg) in [("4:2:0", STRIPS_420), ("gray", STRIPS_GRAY)] {
            let whole = Gray::decode(jpeg).unwrap();
            assert_eq!((whole.width, whole.height), (53, 37));
            for (w, h) in [(53, 37), (20, 14), (7, 5), (1, 1), (100, 70)] {
                // Taken the strip way, and the same as decoding whole.
                let strips = Gray::jpeg_strips(jpeg, w, h).unwrap_or_else(|| panic!("{name} not streamed")).unwrap();
                assert_eq!(strips, whole.resize(w, h), "{name} {w}x{h}");
                assert_eq!(Gray::decode_resized(jpeg, w, h), Some(strips));
            }
        }
    }

    #[test]
    fn progressive_jpegs_decode_whole() {
        assert!(Gray::jpeg_strips(STRIPS_PROGRESSIVE, 20, 14).is_none());
        let whole = Gray::decode(STRIPS_PROGRESSIVE).unwrap();
        assert_eq!(Gray::decode_resized(STRIPS_PROGRESSIVE, 20, 14), Some(whole.resize(20, 14)));
    }

    #[test]
    fn decode_fit_keeps_aspect_ratio() {
        let g = Gray::decode_fit(STRIPS_420, 30, 30).unwrap();
        assert_eq!((g.width, g.height), (30, 20));
        assert_eq!(g, Gray::decode(STRIPS_420).unwrap().fit(30, 30));
        // Too big an output is refused before decoding anything.
        assert_eq!(Gray::decode_resized(STRIPS_420, 3000, 3000), None);
        assert_eq!(Gray::decode_resized(STRIPS_420, 0, 10), None);
    }

    #[test]
    fn truncated_jpegs_do_not_panic() {
        for cut in [3, 40, STRIPS_420.len() / 2, STRIPS_420.len() - 2] {
            let _ = Gray::decode_resized(&STRIPS_420[..cut], 20, 14);
        }
    }

    /// Pseudo-random bytes from a seed (xorshift), with some runs repeated
    /// so the filters and tRNS matches see equal neighbours too.
    fn noise(n: usize, seed: usize) -> Vec<u8> {
        let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ seed as u64;
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let b = (x >> 24) as u8;
            let run = if x & 7 == 0 { 1 + (x >> 40) as usize % 6 } else { 1 };
            out.extend(core::iter::repeat_n(b, run.min(n - out.len())));
        }
        out
    }

    /// Encode with the reference encoder: a filter, optional palette and
    /// tRNS, and IDAT chunks of at most `idat` bytes (0: all in one).
    #[allow(clippy::too_many_arguments)]
    fn png_with(w: u32, h: u32, color: png::ColorType, depth: png::BitDepth, filter: png::Filter, extra: (Option<&[u8]>, Option<&[u8]>), idat: usize, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(color);
        enc.set_depth(depth);
        enc.set_filter(filter);
        if let Some(p) = extra.0 {
            enc.set_palette(p.to_vec());
        }
        if let Some(t) = extra.1 {
            enc.set_trns(t.to_vec());
        }
        let mut writer = enc.write_header().unwrap();
        if idat == 0 {
            writer.write_image_data(data).unwrap();
        } else {
            let mut stream = writer.stream_writer_with_size(idat).unwrap();
            std::io::Write::write_all(&mut stream, data).unwrap();
            stream.finish().unwrap();
        }
        drop(writer);
        out
    }

    extern crate std;

    #[test]
    fn row_decode_matches_whole_png_decode() {
        use png::{BitDepth::*, ColorType::*, Filter};
        let palette: Vec<u8> = (0..=255u8).flat_map(|i| [i, i.wrapping_mul(37), 255 - i]).collect();
        let short_palette: Vec<u8> = palette[..3 * 10].to_vec();
        let alphas: Vec<u8> = (0..=255u8).map(|i| i.wrapping_mul(73)).collect();
        type Case<'a> = (png::ColorType, png::BitDepth, Option<&'a [u8]>, Option<&'a [u8]>);
        let cases: &[Case] = &[
            (Grayscale, One, None, None),
            (Grayscale, Two, None, None),
            (Grayscale, Four, None, None),
            (Grayscale, Eight, None, None),
            (Grayscale, Sixteen, None, None),
            (Grayscale, Four, None, Some(&[0, 5])),
            (Grayscale, Eight, None, Some(&[0, 9])),
            (Rgb, Eight, None, None),
            (Rgb, Sixteen, None, None),
            (Rgb, Eight, None, Some(&[0, 9, 0, 48, 0, 211])),
            (Indexed, One, Some(&palette[..6]), None),
            (Indexed, Two, Some(&palette[..12]), None),
            (Indexed, Four, Some(&palette[..48]), None),
            (Indexed, Eight, Some(&palette), None),
            (Indexed, Eight, Some(&palette), Some(&alphas[..100])),
            (Indexed, Four, Some(&palette[..48]), Some(&alphas[..7])),
            // Indexes past a short palette.
            (Indexed, Eight, Some(&short_palette), None),
            (GrayscaleAlpha, Eight, None, None),
            (GrayscaleAlpha, Sixteen, None, None),
            (Rgba, Eight, None, None),
            (Rgba, Sixteen, None, None),
        ];
        let (sw, sh) = (37u32, 23u32);
        for (k, &(color, depth, plte, trns)) in cases.iter().enumerate() {
            let samples = match color {
                Rgb => 3,
                GrayscaleAlpha => 2,
                Rgba => 4,
                _ => 1,
            };
            let stride = (sw as usize * samples * depth as usize).div_ceil(8);
            let mut data = noise(stride * sh as usize, k);
            // Hit the tRNS value now and then.
            if color == Grayscale && depth == Eight && trns.is_some() {
                data.iter_mut().step_by(5).for_each(|p| *p = 9);
            }
            if color == Rgb && trns.is_some() {
                data.as_chunks_mut::<3>().0.iter_mut().step_by(4).for_each(|p| *p = [9, 48, 211]);
            }
            for filter in [Filter::Adaptive, Filter::NoFilter, Filter::Sub, Filter::Up, Filter::Avg, Filter::Paeth] {
                for idat in [0, 7] {
                    let bytes = png_with(sw, sh, color, depth, filter, (plte, trns), idat, &data);
                    let whole = Gray::decode(&bytes).unwrap_or_else(|| panic!("{color:?} {depth:?}"));
                    for (w, h) in [(sw, sh), (20, 14), (7, 5), (1, 1), (80, 50)] {
                        let rows = Gray::png_rows(&bytes, w, h).unwrap_or_else(|| panic!("{color:?} {depth:?} not streamed")).unwrap();
                        assert_eq!(rows, whole.resize(w, h), "{color:?} {depth:?} {filter:?} idat {idat} at {w}x{h}");
                    }
                    assert_eq!(Gray::decode_resized(&bytes, 20, 14), Some(whole.resize(20, 14)));
                }
            }
        }
    }

    #[test]
    fn row_decode_matches_past_the_inflate_window() {
        // Over 32 KB inflated, so the window fills and drains more than
        // once, and the last of it comes after the input is used up (the
        // Standard Ebooks logo stopped two thirds down this way).
        use png::{BitDepth::Eight, ColorType::*};
        for (k, (color, n)) in [(Grayscale, 1), (GrayscaleAlpha, 2), (Rgb, 3)].into_iter().enumerate() {
            let (sw, sh) = (300u32, 211u32);
            // Compressible, as drawings are: the input runs out well
            // before the output.
            let len = sw as usize * sh as usize * n;
            let speckle = noise(len, 40 + k);
            let data: Vec<u8> = (0..len).map(|i| if i % 97 == 0 { speckle[i] } else { (i / 640) as u8 }).collect();
            // One IDAT, as most files have: the stream writer splits it.
            let bytes = png(sw, sh, color, Eight, None, &data);
            assert_eq!(IdatChunks { bytes: &bytes, at: png_info(&bytes).unwrap().idat }.count(), 1);
            let whole = Gray::decode(&bytes).unwrap();
            for (w, h) in [(sw, sh), (97, 61)] {
                assert_eq!(Gray::png_rows(&bytes, w, h).unwrap().unwrap(), whole.resize(w, h), "{color:?} at {w}x{h}");
            }
        }
    }

    #[test]
    fn row_decode_handles_sixteen_bit_transparency() {
        // zune-png reads a 16-bit tRNS byte-swapped, so check this by hand.
        let bytes = png_with(3, 1, png::ColorType::Grayscale, png::BitDepth::Sixteen, png::Filter::Adaptive, (None, Some(&[0x12, 0x34])), 0, &[0x12, 0x34, 0x34, 0x12, 0, 0]);
        assert_eq!(Gray::decode_resized(&bytes, 3, 1).unwrap().pixels, [255, 0x34, 0]);
    }

    #[test]
    fn row_decode_streams_big_pngs() {
        // Gutenberg's covers: 1600x2400 RGB, 32 MB decoded whole.
        let (w, h) = (1600u32, 2400u32);
        let data: Vec<u8> = (0..h).flat_map(|y| (0..w).flat_map(move |x| [(x / 7) as u8, (y / 9) as u8, ((x + y) / 13) as u8])).collect();
        let bytes = png(w, h, png::ColorType::Rgb, png::BitDepth::Eight, None, &data);
        assert!(decode_cost(&bytes).unwrap() > DECODE_BUDGET);
        assert_eq!(Gray::decode(&bytes), None);
        let g = Gray::decode_fit(&bytes, 120, 180).unwrap();
        // The same as converting and shrinking the whole picture.
        let pixels = data.as_chunks::<3>().0.iter().map(|p| ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u8).collect();
        assert_eq!(g, Gray { width: w, height: h, pixels }.resize(120, 180));
    }

    #[test]
    fn interlaced_pngs_decode_whole() {
        let mut bytes = png(4, 4, png::ColorType::Grayscale, png::BitDepth::Eight, None, &[0; 16]);
        bytes[28] = 1; // the IHDR's interlace method
        assert!(Gray::png_rows(&bytes, 2, 2).is_none());
    }

    #[test]
    fn truncated_pngs_keep_what_arrived() {
        let data = noise(37 * 23, 3);
        let bytes = png_with(37, 23, png::ColorType::Grayscale, png::BitDepth::Eight, png::Filter::Adaptive, (None, None), 64, &data);
        let one_idat = png(37, 23, png::ColorType::Grayscale, png::BitDepth::Eight, None, &data);
        let whole = Gray::decode(&bytes).unwrap();
        for (bytes, cut) in [10, 40, 60, 100, bytes.len() / 2, bytes.len() - 20, bytes.len() - 1].map(|c| (&bytes, c)).into_iter().chain([60, 300, one_idat.len() / 2].map(|c| (&one_idat, c))) {
            if let Some(g) = Gray::decode_resized(&bytes[..cut], 37, 23) {
                // Rows that arrived match; the rest is paper.
                let rows = g.pixels.as_chunks::<37>().0.iter().zip(whole.pixels.as_chunks::<37>().0).take_while(|(a, b)| a == b).count();
                assert!(g.pixels[rows * 37..].iter().all(|&p| p == 255), "cut {cut}");
            }
        }
        // A broken stream doesn't panic either.
        let mut bad = bytes.clone();
        for i in (60..bad.len() - 12).step_by(11) {
            bad[i] ^= 0x5A;
        }
        let _ = Gray::decode_resized(&bad, 20, 14);
    }

    #[test]
    fn rejects_garbage_png() {
        assert_eq!(Gray::decode(b"\x89PNG\r\n\x1a\nnot really"), None);
        assert_eq!(Gray::size(b"\x89PNG\r\n\x1a\nnot really"), None);
    }

    #[test]
    fn rejects_garbage_jpeg() {
        assert_eq!(Gray::from_jpeg(b"\xFF\xD8not really"), None);
    }

    /// A JPEG's start: SOI, an APP0 segment, then a frame header of the
    /// given kind (0xC0 baseline, 0xC2 progressive) with these sampling
    /// factors (0x22 = 2x2). No image data: only the headers are read.
    fn jpeg_header(marker: u8, w: u16, h: u16, sampling: &[u8]) -> Vec<u8> {
        let mut b = alloc::vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, b'h', b'i'];
        b.extend_from_slice(&[0xFF, marker]);
        b.extend_from_slice(&(8 + 3 * sampling.len() as u16).to_be_bytes());
        b.push(8);
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.push(sampling.len() as u8);
        for (i, &s) in sampling.iter().enumerate() {
            b.extend_from_slice(&[i as u8 + 1, s, 0]);
        }
        b
    }

    #[test]
    fn reads_jpeg_frame_headers() {
        let f = jpeg_frame(&jpeg_header(0xC2, 1663, 2560, &[0x22, 0x11, 0x11])).unwrap();
        assert_eq!((f.width, f.height, f.progressive, f.components), (1663, 2560, true, 3));
        assert_eq!(f.sampling[..3], [(2, 2), (1, 1), (1, 1)]);
        assert!(!jpeg_frame(&jpeg_header(0xC0, 10, 10, &[0x11])).unwrap().progressive);
        // A Huffman table (C4) is not a frame header.
        let mut b = jpeg_header(0xC4, 0, 0, &[]);
        b.extend_from_slice(&jpeg_header(0xC0, 7, 9, &[0x11])[2..]);
        assert_eq!(jpeg_frame(&b).map(|f| (f.width, f.height)), Some((7, 9)));
        assert!(jpeg_frame(b"\xFF\xD8not really").is_none());
        assert!(jpeg_frame(&jpeg_header(0xC0, 10, 10, &[0x11])[..12]).is_none());
    }

    /// The formulas, against peaks measured with a counting allocator on
    /// Moby Dick's cover (1663x2560) re-encoded each way.
    #[test]
    fn decode_cost_covers_measured_peaks() {
        let mb = |n: usize| n as f64 / (1 << 20) as f64;
        let cost = |marker, s: &[u8]| mb(decode_cost(&jpeg_header(marker, 1663, 2560, s)).unwrap());
        let cases = [
            (cost(0xC0, &[0x22, 0x11, 0x11]), 4.28), // baseline 4:2:0
            (cost(0xC0, &[0x11]), 4.09),             // baseline gray
            (cost(0xC2, &[0x11]), 12.21),            // progressive gray
            (cost(0xC2, &[0x22, 0x11, 0x11]), 16.47), // progressive 4:2:0
            (cost(0xC2, &[0x11, 0x11, 0x11]), 28.46), // progressive 4:4:4
        ];
        for (estimate, measured) in cases {
            assert!(estimate >= measured && estimate < measured * 1.15, "{estimate} vs {measured}");
        }
        // PNGs at 800x1230: gray 3.32 MB, RGB 6.63, RGBA 8.51.
        use png::ColorType::*;
        for (color, measured) in [(Grayscale, 3.32), (Rgb, 6.63), (Rgba, 8.51)] {
            let mut out = Vec::new();
            let mut enc = png::Encoder::new(&mut out, 800, 1230);
            enc.set_color(color);
            enc.write_header().unwrap(); // the IHDR is all decode_cost reads
            let estimate = mb(decode_cost(&out).unwrap());
            assert!(estimate >= measured && estimate < measured * 1.3, "{color:?}: {estimate} vs {measured}");
        }
    }

    #[test]
    fn refuses_images_over_budget_without_decoding() {
        // 1500x1500 RGB: 2.1 MB decoded as 8-bit RGB alone. Only the header
        // is real; a decode attempt would fail differently (no data).
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, 1500, 1500);
        enc.set_color(png::ColorType::Rgb);
        enc.write_header().unwrap();
        assert!(decode_cost(&out).unwrap() > DECODE_BUDGET);
        assert_eq!(Gray::decode(&out), None);
        // Its size is still known, so layout keeps its place on the page.
        assert_eq!(Gray::size(&out), Some((1500, 1500)));
        assert!(decode_cost(&jpeg_header(0xC2, 1000, 1000, &[0x11])).unwrap() > DECODE_BUDGET);
        assert!(decode_cost(&jpeg_header(0xC0, 1000, 1000, &[0x11])).unwrap() <= DECODE_BUDGET);
    }

    #[test]
    fn turning_moves_the_top_to_the_right() {
        // 3 wide, 2 high: a b c / d e f.
        let g = Gray { width: 3, height: 2, pixels: vec![1, 2, 3, 4, 5, 6] };
        let t = g.turned();
        assert_eq!((t.width, t.height), (2, 3));
        // d a / e b / f c
        assert_eq!(t.pixels, [4, 1, 5, 2, 6, 3]);
    }
}
