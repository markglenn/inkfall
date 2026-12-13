//! QEMU's virtual RGB display (`esp_rgb` in Espressif's QEMU), shown in an
//! SDL window. Registers at `0x2100_0000`; the guest writes pixels into the
//! device's VRAM window at `0x2000_0000` and asks for an area to be copied to
//! the screen, which QEMU does on its next display refresh.
//!
//! The device is capped at 800x600, so the portrait page (480x800) does not
//! fit; it is shown as the panel scans it, 800x480 landscape, which is the
//! page turned a quarter to the left. Should a QEMU allow 480x800, the page is
//! shown upright.

use embassy_time::{Duration, Instant, Timer};
use inkfall_core::display::{Framebuffer, HEIGHT, NATIVE_HEIGHT, NATIVE_WIDTH, WIDTH};

const REGS: usize = 0x2100_0000;
const WIN_SIZE: usize = 0x04;
const UPDATE_FROM: usize = 0x08;
const UPDATE_TO: usize = 0x0C;
const UPDATE_CONTENT: usize = 0x10;
const UPDATE_STATUS: usize = 0x14;
const BPP: usize = 0x18;
const VRAM: usize = 0x2000_0000;

/// Ink level 0 (paper) ..= 3 (black) as RGB565, the simulator's colours:
/// between e-paper white (#ECE9E0) and ink (#222222).
const SHADES: [u16; 4] = {
    const fn rgb565(r: u32, g: u32, b: u32) -> u16 {
        (((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3)) as u16
    }
    const fn mix(p: u32, i: u32, level: u32) -> u32 {
        (p * (3 - level) + i * level) / 3
    }
    let mut s = [0; 4];
    let mut l = 0;
    while l < 4 {
        s[l as usize] = rgb565(mix(0xEC, 0x22, l), mix(0xE9, 0x22, l), mix(0xE0, 0x22, l));
        l += 1;
    }
    s
};

pub struct RgbPanel {
    upright: bool,
}

impl RgbPanel {
    pub fn new() -> Self {
        write(BPP, 16);
        write(WIN_SIZE, (WIDTH << 16) | HEIGHT);
        let upright = read(WIN_SIZE) == (WIDTH << 16) | HEIGHT;
        if !upright {
            write(WIN_SIZE, (NATIVE_WIDTH << 16) | NATIVE_HEIGHT);
        }
        Self { upright }
    }

    pub fn width(&self) -> u32 {
        if self.upright { WIDTH } else { NATIVE_WIDTH }
    }

    pub fn height(&self) -> u32 {
        if self.upright { HEIGHT } else { NATIVE_HEIGHT }
    }

    pub fn orientation(&self) -> &'static str {
        if self.upright { "upright" } else { "landscape: the page turned a quarter left" }
    }

    /// Copy the frame to the screen, optionally inverted (the flash of a full
    /// refresh).
    pub async fn draw(&mut self, fb: &Framebuffer, invert: bool) {
        // QEMU copies from VRAM on its next refresh: let it take the last frame
        // first. Without a display (`-display none`) nothing refreshes, so
        // give up waiting after a while.
        let t = Instant::now();
        while read(UPDATE_STATUS) & 1 != 0 && t.elapsed() < Duration::from_millis(100) {
            Timer::after(Duration::from_millis(2)).await;
        }
        let flip = if invert { 3 } else { 0 };
        let vram = VRAM as *mut u16;
        if self.upright {
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let shade = SHADES[(fb.level(x, y) ^ flip) as usize];
                    // SAFETY: inside the 800x600 RGB565 window of VRAM.
                    unsafe { vram.add((y * WIDTH + x) as usize).write_volatile(shade) };
                }
            }
        } else {
            // Native order: straight from the two planes, eight pixels a byte.
            for (i, (&bw, &odd)) in fb.as_bytes().iter().zip(fb.gray_plane()).enumerate() {
                for bit in 0..8 {
                    let mask = 0x80 >> bit;
                    let level = if bw & mask == 0 { 2 } else { 0 } | (odd & mask != 0) as u8;
                    // SAFETY: i * 8 + bit < 800 * 480, inside VRAM.
                    unsafe { vram.add(i * 8 + bit).write_volatile(SHADES[(level ^ flip) as usize]) };
                }
            }
        }
        write(UPDATE_FROM, 0);
        write(UPDATE_TO, (self.width() << 16) | self.height());
        write(UPDATE_CONTENT, VRAM as u32);
        write(UPDATE_STATUS, 1);
    }
}

fn write(reg: usize, value: u32) {
    // SAFETY: a register of QEMU's RGB display; nothing else uses it.
    unsafe { core::ptr::write_volatile((REGS + reg) as *mut u32, value) }
}

fn read(reg: usize) -> u32 {
    // SAFETY: as above.
    unsafe { core::ptr::read_volatile((REGS + reg) as *const u32) }
}
