//! Buttons from the serial console. QEMU puts the terminal in raw mode, so
//! each key arrives as it is pressed; arrows come as `ESC [ A` to `ESC [ D`.
//! The keys match the simulator's: Down and Up stand in for a swipe down
//! from the top edge (the quick menu) and back up. A terminal sends no key
//! releases, so holds are their own keys: P holds Power (sleep), H holds
//! Home.

use esp_hal::Async;
use esp_hal::peripherals::UART0;
use esp_hal::uart::{Config, UartRx};
use inkfall_core::input::{Button, Event};

pub struct Keys {
    /// UART0's receiving half, which QEMU connects to its stdio. The logger
    /// writes to the other half without a driver.
    uart: UartRx<'static, Async>,
    /// A byte [`Self::wait`] woke for.
    next: Option<u8>,
    /// Bytes of an escape sequence seen so far.
    escape: u8,
}

impl Keys {
    pub fn new(uart0: UART0<'static>) -> Self {
        let uart = UartRx::new(uart0, Config::default()).expect("UART0 at its usual settings").into_async();
        Self { uart, next: None, escape: 0 }
    }

    pub fn poll(&mut self) -> Option<Event> {
        while let Some(b) = self.next.take().or_else(|| self.read_byte()) {
            if let Some(ev) = self.feed(b) {
                return Some(ev);
            }
        }
        None
    }

    /// Sleep until a key arrives: then [`Self::poll`]. Nothing is lost if
    /// this is dropped.
    pub async fn wait(&mut self) {
        let mut b = [0];
        if self.next.is_none() && matches!(self.uart.read_async(&mut b).await, Ok(1)) {
            self.next = Some(b[0]);
        }
    }

    fn read_byte(&mut self) -> Option<u8> {
        let mut b = [0];
        matches!(self.uart.read_buffered(&mut b), Ok(1)).then_some(b[0])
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
