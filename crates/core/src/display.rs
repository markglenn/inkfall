//! 1-bit framebuffer in the panel's native layout, drawn to in logical
//! (portrait) coordinates.
//!
//! The X4 Pro panel is 800x480 native (landscape scan). We hold the device in
//! portrait, so drawing happens on a 480x800 logical canvas and is rotated into
//! native RAM order here. The rotation direction is a guess until checked on
//! hardware: if the image comes out upside down, flip `to_native`.

use core::convert::Infallible;
use embedded_graphics::{pixelcolor::BinaryColor, prelude::*};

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

/// Packed 1bpp buffer, MSB first, row-major in native orientation.
/// Bit = 1 is white paper, bit = 0 is black ink (the SSD1677/UC81xx convention),
/// so the buffer can be streamed to the controller RAM unchanged.
pub struct Framebuffer {
    buf: [u8; BUFFER_LEN],
}

impl Default for Framebuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Framebuffer {
    pub const fn new() -> Self {
        Self { buf: [0xFF; BUFFER_LEN] }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    pub fn clear_white(&mut self) {
        self.buf.fill(0xFF);
    }

    /// Logical (portrait) -> native (landscape) coordinates.
    #[inline]
    fn to_native(x: u32, y: u32) -> (u32, u32) {
        // 90 degrees clockwise. Unverified on hardware.
        (y, NATIVE_HEIGHT - 1 - x)
    }

    /// True if the logical pixel is black ink.
    pub fn is_ink(&self, x: u32, y: u32) -> bool {
        let (nx, ny) = Self::to_native(x, y);
        let idx = ny as usize * ROW_BYTES + (nx / 8) as usize;
        self.buf[idx] & (0x80 >> (nx % 8)) == 0
    }

    #[inline]
    fn set(&mut self, x: u32, y: u32, ink: bool) {
        let (nx, ny) = Self::to_native(x, y);
        let idx = ny as usize * ROW_BYTES + (nx / 8) as usize;
        let mask = 0x80 >> (nx % 8);
        if ink {
            self.buf[idx] &= !mask;
        } else {
            self.buf[idx] |= mask;
        }
    }
}

impl OriginDimensions for Framebuffer {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

/// `BinaryColor::On` = ink, `BinaryColor::Off` = paper.
impl DrawTarget for Framebuffer {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(p, c) in pixels {
            if p.x >= 0 && p.y >= 0 && (p.x as u32) < WIDTH && (p.y as u32) < HEIGHT {
                self.set(p.x as u32, p.y as u32, c.is_on());
            }
        }
        Ok(())
    }

    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        self.buf.fill(if color.is_on() { 0x00 } else { 0xFF });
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
            fb.set(x, y, true);
            assert!(fb.is_ink(x, y));
        }
        assert_eq!(fb.as_bytes().iter().filter(|b| **b != 0xFF).count(), 4);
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
