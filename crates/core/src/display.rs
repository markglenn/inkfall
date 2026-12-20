//! 4-level grayscale framebuffer in the panel's native layout, drawn to in
//! logical (portrait) coordinates.
//!
//! Stored as two 1-bit planes, the way the controllers want it: the
//! black/white plane is the image a fast (1-bit) refresh shows, with every
//! pixel at least 2/3 ink drawn black; the gray plane adds the in-between
//! levels for a grayscale refresh (anti-aliased text, smoother covers).
//!
//! The X4 Pro panel is 800x480 native (landscape scan). We hold the device in
//! portrait, so drawing happens on a 480x800 logical canvas and is rotated into
//! native RAM order here. The rotation direction is a guess until checked on
//! hardware: if the image comes out upside down, flip `to_native`.

use core::convert::Infallible;
use embedded_graphics::{pixelcolor::Gray2, prelude::*};

/// Drawing colors. `Gray2` is luma: 0 = black ink, 3 = white paper.
pub const INK: Gray2 = Gray2::BLACK;
pub const PAPER: Gray2 = Gray2::WHITE;
/// One-third and two-thirds ink.
pub const LIGHT: Gray2 = Gray2::new(2);
pub const DARK: Gray2 = Gray2::new(1);

/// Native panel width (controller "X", source lines).
pub const NATIVE_WIDTH: u32 = 800;
/// Native panel height (controller "Y", gate lines).
pub const NATIVE_HEIGHT: u32 = 480;
/// Logical (portrait) canvas the UI draws on.
pub const WIDTH: u32 = NATIVE_HEIGHT;
pub const HEIGHT: u32 = NATIVE_WIDTH;

const ROW_BYTES: usize = (NATIVE_WIDTH / 8) as usize;
pub const BUFFER_LEN: usize = ROW_BYTES * NATIVE_HEIGHT as usize;

/// How the panel should repaint. Mirrors the controller's update modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshMode {
    /// Full waveform: flashes, clears ghosting. Slow (~1-2 s).
    Full,
    /// Fast/partial waveform: no flash, leaves some ghosting.
    Fast,
}

/// Anything that can put a framebuffer on glass: the real EPD driver or the
/// simulator window.
pub trait Panel {
    type Error;
    fn present(&mut self, fb: &Framebuffer, mode: RefreshMode) -> Result<(), Self::Error>;
}

/// Two packed 1bpp planes, MSB first, row-major in native orientation.
///
/// A pixel's ink level runs 0 (paper) to 3 (black). `bw` holds bit 0 for
/// levels 2-3 and bit 1 for 0-1 (the SSD1677/UC81xx convention, so it streams
/// to controller RAM unchanged); `odd` holds bit 1 for levels 1 and 3.
#[derive(Clone)]
pub struct Framebuffer {
    bw: [u8; BUFFER_LEN],
    odd: [u8; BUFFER_LEN],
}

impl Default for Framebuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Framebuffer {
    pub const fn new() -> Self {
        Self { bw: [0xFF; BUFFER_LEN], odd: [0; BUFFER_LEN] }
    }

    /// The black/white plane, as a fast refresh shows it.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bw
    }

    /// The low bit of each pixel's ink level (1 = level 1 or 3).
    pub fn gray_plane(&self) -> &[u8] {
        &self.odd
    }

    /// Both planes to write, black/white then gray: a frame received whole,
    /// as the simulator's window gets one from QEMU.
    pub fn planes_mut(&mut self) -> (&mut [u8], &mut [u8]) {
        (&mut self.bw, &mut self.odd)
    }

    pub fn clear_white(&mut self) {
        self.bw.fill(0xFF);
        self.odd.fill(0);
    }

    /// Logical (portrait) -> native (landscape) coordinates.
    #[inline]
    fn to_native(x: u32, y: u32) -> (u32, u32) {
        // 90 degrees clockwise. Unverified on hardware.
        (y, NATIVE_HEIGHT - 1 - x)
    }

    #[inline]
    fn index(x: u32, y: u32) -> (usize, u8) {
        let (nx, ny) = Self::to_native(x, y);
        (ny as usize * ROW_BYTES + (nx / 8) as usize, 0x80 >> (nx % 8))
    }

    /// True if the logical pixel is black in the black/white plane.
    pub fn is_ink(&self, x: u32, y: u32) -> bool {
        let (i, m) = Self::index(x, y);
        self.bw[i] & m == 0
    }

    /// Swap ink and paper in a logical rectangle (clipped to the screen):
    /// every level `l` becomes `3 - l`, so gray edges stay gray.
    pub fn invert(&mut self, r: embedded_graphics::primitives::Rectangle) {
        let x0 = r.top_left.x.max(0) as u32;
        let y0 = r.top_left.y.max(0) as u32;
        let x1 = ((r.top_left.x + r.size.width as i32).max(0) as u32).min(WIDTH);
        let y1 = ((r.top_left.y + r.size.height as i32).max(0) as u32).min(HEIGHT);
        for y in y0..y1 {
            for x in x0..x1 {
                let (i, m) = Self::index(x, y);
                self.bw[i] ^= m;
                self.odd[i] ^= m;
            }
        }
    }

    /// Ink level of the logical pixel: 0 = paper .. 3 = black.
    pub fn level(&self, x: u32, y: u32) -> u8 {
        let (i, m) = Self::index(x, y);
        (if self.bw[i] & m == 0 { 2 } else { 0 }) | (self.odd[i] & m != 0) as u8
    }

    /// Write one logical column at `x`, rows `top..top + len`, from bit masks
    /// (bit j of the masks = row `top + j`): `cover` marks pixels to write,
    /// `ink` those at level 2-3, `odd` those at level 1 or 3. Pixels outside the
    /// screen are skipped.
    ///
    /// A logical column is a run of consecutive bits in one native row (the
    /// panel is rotated), so this works a byte at a time: the fast path for
    /// glyphs and images.
    pub fn write_column(&mut self, x: i32, top: i32, len: usize, cover: &[u64], ink: &[u64], odd: &[u64]) {
        if !(0..WIDTH as i32).contains(&x) {
            return;
        }
        let ny = NATIVE_HEIGHT as i32 - 1 - x;
        let row = ny as usize * ROW_BYTES;
        let (start, end) = (top.max(0), (top + len as i32).min(NATIVE_WIDTH as i32));
        if start >= end {
            return;
        }
        // Bits k of the result are rows j..j+8 of the mask (zero past its ends),
        // then reversed: native bytes are MSB first.
        let take = |m: &[u64], j: i32| -> u8 {
            let at = |w: i32| if w >= 0 { m.get(w as usize).copied().unwrap_or(0) } else { 0 };
            let (w, off) = (j.div_euclid(64), j.rem_euclid(64) as u32);
            let lo = at(w) >> off;
            let hi = if off == 0 { 0 } else { at(w + 1) << (64 - off) };
            ((lo | hi) as u8).reverse_bits()
        };
        for byte in start / 8..=(end - 1) / 8 {
            let j = byte * 8 - top;
            // Only the bits inside [start, end) of this byte.
            let lo_bit = (start - byte * 8).max(0) as u32;
            let hi_bit = ((end - byte * 8).min(8)) as u32;
            let window = ((0xFFu16 >> (8 - (hi_bit - lo_bit))) << (8 - hi_bit)) as u8;
            let c = take(cover, j) & window;
            if c == 0 {
                continue;
            }
            let (i, o) = (take(ink, j) & c, take(odd, j) & c);
            let k = row + byte as usize;
            self.bw[k] = (self.bw[k] & !c) | (c & !i);
            self.odd[k] = (self.odd[k] & !c) | o;
        }
    }

    #[inline]
    fn set_level(&mut self, x: u32, y: u32, level: u8) {
        let (i, m) = Self::index(x, y);
        if level >= 2 {
            self.bw[i] &= !m;
        } else {
            self.bw[i] |= m;
        }
        if level & 1 == 1 {
            self.odd[i] |= m;
        } else {
            self.odd[i] &= !m;
        }
    }
}

impl OriginDimensions for Framebuffer {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

/// Colors are luma ([`INK`] = black, [`PAPER`] = white).
impl DrawTarget for Framebuffer {
    type Color = Gray2;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(p, c) in pixels {
            if p.x >= 0 && p.y >= 0 && (p.x as u32) < WIDTH && (p.y as u32) < HEIGHT {
                self.set_level(p.x as u32, p.y as u32, 3 - c.luma());
            }
        }
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        let level = 3 - color.luma();
        self.bw.fill(if level >= 2 { 0x00 } else { 0xFF });
        self.odd.fill(if level & 1 == 1 { 0xFF } else { 0x00 });
        Ok(())
    }
}

/// Fast refreshes accumulate ghosting; force a full refresh every N of them.
pub struct RefreshPolicy {
    fast_since_full: u16,
    pub full_every: u16,
}

impl RefreshPolicy {
    pub const fn new(full_every: u16) -> Self {
        Self { fast_since_full: 0, full_every }
    }

    pub fn decide(&mut self, requested: RefreshMode) -> RefreshMode {
        match requested {
            RefreshMode::Fast if self.fast_since_full + 1 < self.full_every => {
                self.fast_since_full += 1;
                RefreshMode::Fast
            }
            _ => {
                self.fast_since_full = 0;
                RefreshMode::Full
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_and_read_back_corners() {
        let mut fb = Framebuffer::new();
        for (x, y) in [(0, 0), (WIDTH - 1, 0), (0, HEIGHT - 1), (WIDTH - 1, HEIGHT - 1)] {
            assert!(!fb.is_ink(x, y));
            fb.set_level(x, y, 3);
            assert!(fb.is_ink(x, y));
        }
        assert_eq!(fb.as_bytes().iter().filter(|b| **b != 0xFF).count(), 4);
    }

    #[test]
    fn four_levels_split_into_planes() {
        let mut fb = Framebuffer::new();
        for (x, level) in [(0, 0u8), (1, 1), (2, 2), (3, 3)] {
            Pixel(Point::new(x, 5), Gray2::new(3 - level)).draw(&mut fb).unwrap();
            assert_eq!(fb.level(x as u32, 5), level);
            assert_eq!(fb.is_ink(x as u32, 5), level >= 2, "fast refresh shows levels 2-3 as black");
        }
        fb.clear(LIGHT).unwrap();
        assert_eq!(fb.level(100, 100), 1);
    }

    #[test]
    fn columns_match_pixel_writes() {
        // Every level, odd offsets, clipping at the top and bottom edges.
        for (x, top) in [(0, 0), (7, 3), (100, -5), (479, 790), (200, 17)] {
            let levels: Vec<u8> = (0..70).map(|j| ((j * 7 + x as usize) % 5).min(3) as u8).collect();
            let (mut c, mut i, mut o) = ([0u64; 2], [0u64; 2], [0u64; 2]);
            for (j, &l) in levels.iter().enumerate() {
                let bit = 1u64 << (j % 64);
                if l > 0 {
                    c[j / 64] |= bit;
                }
                if l >= 2 {
                    i[j / 64] |= bit;
                }
                if l & 1 == 1 {
                    o[j / 64] |= bit;
                }
            }
            let (mut a, mut b) = (Framebuffer::new(), Framebuffer::new());
            a.clear(LIGHT).unwrap();
            b.clear(LIGHT).unwrap();
            a.write_column(x, top, levels.len(), &c, &i, &o);
            for (j, &l) in levels.iter().enumerate() {
                let y = top + j as i32;
                if l > 0 && (0..HEIGHT as i32).contains(&y) {
                    b.set_level(x as u32, y as u32, l);
                }
            }
            assert!(a.bw == b.bw && a.odd == b.odd, "column at x={x} top={top}");
        }
    }

    #[test]
    fn policy_forces_full_periodically() {
        let mut p = RefreshPolicy::new(3);
        let got: Vec<_> = (0..6).map(|_| p.decide(RefreshMode::Fast)).collect();
        use RefreshMode::*;
        assert_eq!(got, [Fast, Fast, Full, Fast, Fast, Full]);
        assert_eq!(p.decide(Full), Full);
    }
}
