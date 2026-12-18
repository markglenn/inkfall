//! Buttons from the serial console. QEMU puts the terminal in raw mode, so
//! each key arrives as it is pressed; arrows come as `ESC [ A` to `ESC [ D`.
//! The keys match the simulator's: Down and Up stand in for a swipe down
//! from the top edge (the quick menu) and back up. A terminal sends no key
//! releases, so holds are their own keys: P holds Power (sleep), H holds
//! Home.

use inkfall_core::input::{Button, Event};

/// UART0, which QEMU connects to its stdio.
const UART0: usize = 0x6000_0000;
const FIFO: usize = UART0;
const STATUS: usize = UART0 + 0x1C;

pub struct Keys {
    /// Bytes of an escape sequence seen so far.
    escape: u8,
}

impl Keys {
    pub fn new() -> Self {
        Self { escape: 0 }
    }

    pub fn poll(&mut self) -> Option<Event> {
        while let Some(b) = read_byte() {
            if let Some(ev) = self.feed(b) {
                return Some(ev);
            }
        }
        None
    }

    fn feed(&mut self, b: u8) -> Option<Event> {
        match (self.escape, b) {
            (0, 0x1B) => self.escape = 1,
            (1, b'[') => self.escape = 2,
            (2, b'D') => return self.end(Event::Prev),
            (2, b'C') => return self.end(Event::Next),
            (2, b'B') => return self.end(Event::Swipe { x0: 240, y0: 4, x1: 240, y1: 360 }),
            (2, b'A') => return self.end(Event::Swipe { x0: 240, y0: 500, x1: 240, y1: 100 }),
            (1 | 2, _) => self.escape = 0,
            (_, b'a') => return Some(Event::Prev),
            (_, b'd' | b' ') => return Some(Event::Next),
            (_, b'\r' | b'\n' | b'p') => return Some(Event::Power),
            (_, b'h' | 0x7F) => return Some(Event::Home),
            (_, b's') => return Some(Event::Sleep),
            (_, b'P') => return Some(Event::Hold(Button::Power)),
            (_, b'H') => return Some(Event::Hold(Button::Home)),
            _ => {}
        }
        None
    }

    fn end(&mut self, ev: Event) -> Option<Event> {
        self.escape = 0;
        Some(ev)
    }
}

fn read_byte() -> Option<u8> {
    // SAFETY: UART0's status and FIFO registers; reading the FIFO pops a byte.
    // Logging only writes to the TX side.
    unsafe {
        let count = core::ptr::read_volatile(STATUS as *const u32) & 0x3FF;
        (count > 0).then(|| core::ptr::read_volatile(FIFO as *const u32) as u8)
    }
}
