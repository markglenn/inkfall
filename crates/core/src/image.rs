//! Grayscale images for a 1-bit panel: JPEG and PNG decoding, area-averaged
//! downscaling, and Atkinson dithering (the halftone look in the mockup).

use alloc::{vec, vec::Vec};

use embedded_graphics::prelude::*;
use zune_jpeg::{
    JpegDecoder,
    zune_core::{colorspace::ColorSpace, options::DecoderOptions},
};
use zune_png::{
    PngDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace as PngSpace, options::DecoderOptions as PngOptions},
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

impl Gray {
    pub fn new(width: u32, height: u32, fill: u8) -> Self {
        Self { width, height, pixels: vec![fill; (width * height) as usize] }
    }

    /// Decode a baseline or progressive JPEG straight to grayscale.
    ///
    /// Memory: the full-size decode is `width * height` bytes. Moby Dick's
    /// 1663x2560 cover is 4.3 MB, fine on the desktop and in 8 MB PSRAM once,
    /// but covers should be shrunk once and cached on the SD card, not decoded
    /// on every library visit.
    pub fn from_jpeg(bytes: &[u8]) -> Option<Self> {
        let options = DecoderOptions::default()
            .jpeg_set_out_colorspace(ColorSpace::Luma)
            .set_max_width(MAX_DECODE)
            .set_max_height(MAX_DECODE);
        let mut dec = JpegDecoder::new_with_options(bytes, options);
        let pixels = dec.decode().ok()?;
        let info = dec.info()?;
        let (width, height) = (info.width as u32, info.height as u32);
        (pixels.len() == (width * height) as usize).then_some(Self { width, height, pixels })
    }

    /// Decode a JPEG or PNG (told apart by their signatures).
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(PNG_MAGIC) { Self::from_png(bytes) } else { Self::from_jpeg(bytes) }
    }

    /// Width and height of a JPEG or PNG from its headers, without decoding it.
    pub fn size(bytes: &[u8]) -> Option<(u32, u32)> {
        let (w, h) = if bytes.starts_with(PNG_MAGIC) {
            let mut dec = PngDecoder::new(ZCursor::new(bytes));
            dec.decode_headers().ok()?;
            dec.dimensions()?
        } else {
            let mut dec = JpegDecoder::new(bytes);
            dec.decode_headers().ok()?;
            dec.dimensions()?
        };
        (w > 0 && h > 0 && w <= MAX_DECODE && h <= MAX_DECODE).then_some((w as u32, h as u32))
    }

    /// Decode a PNG (any color type and depth; the first frame of an APNG)
    /// to grayscale, with transparent parts on white paper.
    pub fn from_png(bytes: &[u8]) -> Option<Self> {
        // Not png_set_add_alpha_channel: zune-png 0.5 then leaves 1-4 bit
        // grayscale unexpanded.
        let options = PngOptions::default()
            .png_set_strip_to_8bit(true)
            .set_max_width(MAX_DECODE)
            .set_max_height(MAX_DECODE);
        let mut dec = PngDecoder::new_with_options(ZCursor::new(bytes), options);
        let raw = dec.decode_raw().ok()?;
        let (w, h) = dec.dimensions()?;
        let (n, alpha) = match dec.colorspace()? {
            PngSpace::Luma => (1, false),
            PngSpace::LumaA => (2, true),
            PngSpace::RGB => (3, false),
            PngSpace::RGBA => (4, true),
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
        // Compare aspect ratios with integers: w/h vs max_w/max_h.
        let (w, h) = if self.width as u64 * max_h as u64 > self.height as u64 * max_w as u64 {
            (max_w, (self.height as u64 * max_w as u64 / self.width as u64).max(1) as u32)
        } else {
            ((self.width as u64 * max_h as u64 / self.height as u64).max(1) as u32, max_h)
        };
        self.resize(w, h)
    }

    /// Area-averaging resize (for shrinking; enlarging just repeats pixels).
    pub fn resize(&self, w: u32, h: u32) -> Self {
        let mut out = Self::new(w, h, 255);
        for oy in 0..h {
            let y0 = (oy as u64 * self.height as u64 / h as u64) as u32;
            let y1 = (((oy + 1) as u64 * self.height as u64 / h as u64) as u32).max(y0 + 1);
            for ox in 0..w {
                let x0 = (ox as u64 * self.width as u64 / w as u64) as u32;
                let x1 = (((ox + 1) as u64 * self.width as u64 / w as u64) as u32).max(x0 + 1);
                let mut sum = 0u32;
                for y in y0..y1 {
                    let row = (y * self.width) as usize;
                    sum += self.pixels[row + x0 as usize..row + x1 as usize].iter().map(|&p| p as u32).sum::<u32>();
                }
                out.pixels[(oy * w + ox) as usize] = (sum / ((y1 - y0) * (x1 - x0))) as u8;
            }
        }
        out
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

    #[test]
    fn rejects_garbage_png() {
        assert_eq!(Gray::decode(b"\x89PNG\r\n\x1a\nnot really"), None);
        assert_eq!(Gray::size(b"\x89PNG\r\n\x1a\nnot really"), None);
    }

    #[test]
    fn rejects_garbage_jpeg() {
        assert_eq!(Gray::from_jpeg(b"\xFF\xD8not really"), None);
    }
}
