//! UART1, to the simulator's window (`inkfall-sim --qemu`; the wire is
//! `inkfall_core::link`). Three things share it:
//!
//! - the screen: each frame goes out whole, both planes as the panel takes
//!   them; the window shows it upright, pixel for pixel, as the simulator
//!   does;
//! - the buttons and touch: events come back, already made from keys and the
//!   mouse;
//! - the card: the window's folder (`sdcard/`), file by file, on request
//!   (`RemoteCard`, with this port as its transport). Writes land there too,
//!   so reading positions and converted typefaces outlast a run.
//!
//! QEMU's own display is not used: it is capped at 800x600 (the page would
//! be sideways), its window is scaled by the desktop, and its SDL window
//! grabs the keyboard and mouse. Nor is its SD card: the X4 Pro's is on SPI,
//! which Espressif's QEMU does not emulate.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use embassy_time::{Duration, Instant};
use esp_hal::Async;
use esp_hal::peripherals::UART1;
use esp_hal::uart::{Config, Uart};
use inkfall_core::display::{Framebuffer, RefreshMode};
use inkfall_core::input::Event;
use inkfall_core::link::{EVENT_LEN, Transport, decode_event, frame_header, parse_reply_header, request_message};
use inkfall_core::settings::Frontlight;

/// UART1's speed: the S3's top rate (80 MHz APB clock, divider 16).
const BAUD: u32 = 5_000_000;

/// How long to wait for the window to answer.
const TIMEOUT: Duration = Duration::from_secs(30);

pub struct Port {
    uart: Uart<'static, Async>,
    /// The header of the next message from the window (an event, or a
    /// reply's), as far as it has arrived.
    head: [u8; EVENT_LEN],
    got: usize,
    /// Events that arrived while waiting for a reply.
    pending: VecDeque<Event>,
}

impl Port {
    /// UART1 set up by the driver: QEMU passes received bytes on only to a
    /// UART that is clocked and configured, which the ROM does for UART0 only.
    /// It also paces them by the configured baud rate (sending is instant):
    /// the card would come in at 11 KB/s at the usual 115200. At the UART's
    /// top speed it comes in at about 400 KB/s, QEMU's own limit (a FIFO's
    /// worth per turn of its loop; neither a smaller divider nor a bigger
    /// FIFO changes it).
    pub fn new(uart1: UART1<'static>) -> Self {
        let config = Config::default().with_baudrate(BAUD);
        let uart = Uart::new(uart1, config).expect("UART1 at the link's baud rate").into_async();
        Self { uart, head: [0; EVENT_LEN], got: 0, pending: VecDeque::new() }
    }

    /// Send a frame: as the panel will show it, after its refresh.
    pub fn send_frame(&mut self, fb: &Framebuffer, mode: RefreshMode, light: Frontlight) {
        let header = frame_header(mode, light);
        for part in [&header[..], fb.as_bytes(), fb.gray_plane()] {
            self.write_all(part);
        }
    }

    /// An event from the window, if one has arrived whole.
    pub fn poll(&mut self) -> Option<Event> {
        if let Some(ev) = self.pending.pop_front() {
            return Some(ev);
        }
        while self.read_head(None) {
            match parse_reply_header(&self.head) {
                // A reply nobody waits for (its request timed out): skip it.
                Some(len) => {
                    let mut skip = alloc::vec![0; len];
                    self.read_exact(&mut skip, Instant::now() + TIMEOUT);
                }
                None => {
                    if let Some(ev) = decode_event(&self.head) {
                        return Some(ev);
                    }
                }
            }
        }
        None
    }

    /// Sleep until something arrives from the window (or did while waiting
    /// for a reply): then [`Self::poll`]. Nothing is lost if this is dropped.
    pub async fn wait(&mut self) {
        // A header is taken once whole, so there's always room in `head`.
        if self.pending.is_empty()
            && let Ok(n) = self.uart.read_async(&mut self.head[self.got..]).await
        {
            self.got += n;
        }
    }

    fn write_all(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            if let Ok(n) = self.uart.write(data) {
                data = &data[n..];
            }
        }
    }

    /// Complete the next message's header: waiting until `deadline`, or not
    /// at all. True when it is whole (and taken: `got` is reset).
    fn read_head(&mut self, deadline: Option<Instant>) -> bool {
        loop {
            if let Ok(n) = self.uart.read_buffered(&mut self.head[self.got..]) {
                self.got += n;
            }
            if self.got == EVENT_LEN {
                self.got = 0;
                return true;
            }
            if deadline.is_none_or(|d| Instant::now() >= d) {
                return false;
            }
        }
    }

    fn read_exact(&mut self, buf: &mut [u8], deadline: Instant) -> bool {
        let mut got = 0;
        while got < buf.len() {
            if let Ok(n) = self.uart.read_buffered(&mut buf[got..]) {
                got += n;
            }
            if got < buf.len() && Instant::now() >= deadline {
                return false;
            }
        }
        true
    }
}

impl Transport for Port {
    fn call(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        self.write_all(&request_message(request));
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if !self.read_head(Some(deadline)) {
                log::warn!("qemu: the window did not answer a card request");
                return None;
            }
            match parse_reply_header(&self.head) {
                Some(len) => {
                    let mut reply = alloc::vec![0; len];
                    return self.read_exact(&mut reply, deadline).then_some(reply);
                }
                None => {
                    if let Some(ev) = decode_event(&self.head) {
                        self.pending.push_back(ev);
                    }
                }
            }
        }
    }
}
