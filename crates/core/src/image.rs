//! Grayscale images for a 1-bit panel: JPEG and PNG decoding, area-averaged
//! downscaling, and Atkinson dithering (the halftone look in the mockup).

use alloc::{vec, vec::Vec};

use embedded_graphics::prelude::*;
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
    /// of 4.3 MB, and any size works. Everything else is decoded whole first,
    /// within [`DECODE_BUDGET`].
    pub fn decode_resized(bytes: &[u8], w: u32, h: u32) -> Option<Self> {
        if w == 0 || h == 0 || (w as usize).saturating_mul(h as usize) > DECODE_BUDGET {
            return None;
        }
        if !bytes.starts_with(PNG_MAGIC)
            && let Some(streamed) = Self::jpeg_strips(bytes, w, h)
        {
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

    /// Decode a JPEG or PNG (told apart by their signatures).
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(PNG_MAGIC) { Self::from_png(bytes) } else { Self::from_jpeg(bytes) }
    }

    /// Width and height of a JPEG or PNG from its headers, without decoding it.
    pub fn size(bytes: &[u8]) -> Option<(u32, u32)> {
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

    /// Atkinson dithering to 1-bit. It spreads only 3/4 of the error, which keeps
    /// highlights and shadows clean: well suited to e-paper's crisp black/white.
    pub fn dither(&self) -> Bitmap {
        let (w, h) = (self.width as i32, self.height as i32);
        let mut err: Vec<i16> = self.pixels.iter().map(|&p| p as i16).collect();
        let mut bm = Bitmap::new(self.width, self.height);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) as usize;
                let old = err[i];
                let ink = old < 128;
                bm.set(x as u32, y as u32, ink);
                let e = (old - if ink { 0 } else { 255 }) / 8;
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

/// 1-bit image, `true` = ink.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    bits: Vec<u8>,
}

impl Bitmap {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height, bits: vec![0; (width * height).div_ceil(8) as usize] }
    }

    fn set(&mut self, x: u32, y: u32, ink: bool) {
        let i = (y * self.width + x) as usize;
        if ink {
            self.bits[i / 8] |= 0x80 >> (i % 8);
        } else {
            self.bits[i / 8] &= !(0x80 >> (i % 8));
        }
    }

    pub fn ink(&self, x: u32, y: u32) -> bool {
        let i = (y * self.width + x) as usize;
        self.bits[i / 8] & (0x80 >> (i % 8)) != 0
    }

    /// Draw at `at` (top-left), painting both ink and paper so it fully covers
    /// what was underneath.
    /// Draw at `at`, every pixel black or white, a column at a time.
    pub fn draw(&self, fb: &mut Framebuffer, at: Point) {
        let words = (self.height as usize).div_ceil(64);
        let cover: Vec<u64> = (0..words).map(|w| if (w + 1) * 64 <= self.height as usize { !0 } else { (1u64 << (self.height as usize % 64)) - 1 }).collect();
        let mut ink = alloc::vec![0u64; words];
        for x in 0..self.width {
            ink.fill(0);
            for y in 0..self.height {
                if self.ink(x, y) {
                    ink[y as usize / 64] |= 1 << (y % 64);
                }
            }
            // Ink is level 3: black in both planes.
            fb.write_column(at.x + x as i32, at.y, self.height as usize, &cover, &ink, &ink);
        }
    }

    /// The same, a pixel at a time (the reference the fast path is tested against).
    #[cfg(test)]
    pub fn draw_slow(&self, fb: &mut Framebuffer, at: Point) {
        let pixels = (0..self.height).flat_map(move |y| {
            (0..self.width).map(move |x| Pixel(at + Point::new(x as i32, y as i32), if self.ink(x, y) { crate::display::INK } else { crate::display::PAPER }))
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
        let bm = ramp(77, 133).dither();
        let (mut a, mut b) = (Framebuffer::new(), Framebuffer::new());
        for at in [Point::new(5, 9), Point::new(-10, 700), Point::new(440, -20)] {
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
    fn resize_averages() {
        let g = Gray { width: 2, height: 1, pixels: vec![0, 255] };
        assert_eq!(g.resize(1, 1).pixels, [127]);
    }

    #[test]
    fn dither_tracks_gray_level() {
        let ink_fraction = |level: u8| {
            let bm = Gray::new(64, 64, level).dither();
            (0..64).flat_map(|y| (0..64).map(move |x| (x, y))).filter(|&(x, y)| bm.ink(x, y)).count() as f32 / 4096.0
        };
        assert_eq!(ink_fraction(0), 1.0);
        assert_eq!(ink_fraction(255), 0.0);
        let mid = ink_fraction(128);
        assert!((0.35..0.65).contains(&mid), "50% gray gave {mid}");
        // Left (dark) side of a ramp gets more ink than the right.
        let bm = ramp(64, 16).dither();
        let count = |xs: core::ops::Range<u32>| xs.flat_map(|x| (0..16).map(move |y| (x, y))).filter(|&(x, y)| bm.ink(x, y)).count();
        assert!(count(0..16) > count(48..64));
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
