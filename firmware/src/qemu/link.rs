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
//!
//! Both cores use the card, so the port is split by direction: whoever sends
//! takes [`TX`] for one whole message, and what arrives is read by one task,
//! [`receive`], in an interrupt on the first core (so it runs whatever the
//! cores are busy with), which passes events and replies on. Card requests
//! go one at a time ([`CALL`]): the next reply is the caller's.

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU32, Ordering};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::mutex::{Mutex, MutexGuard};
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant};
use esp_hal::{Async, Blocking};
use esp_hal::interrupt::Priority;
use esp_hal::peripherals::{FROM_CPU_INTR2, UART1};
use esp_hal::system::Cpu;
use esp_hal::uart::{Config, Uart, UartRx, UartTx};
use esp_rtos::embassy::InterruptExecutor;
use inkfall_core::display::{Framebuffer, RefreshMode};
use inkfall_core::input::Event;
use inkfall_core::link::{EVENT_LEN, Transport, decode_event, frame_header, parse_reply_header, request_message};
use inkfall_core::settings::Frontlight;
use static_cell::StaticCell;

/// UART1's speed: the S3's top rate (80 MHz APB clock, divider 16).
const BAUD: u32 = 5_000_000;

/// How long to wait for the window to answer.
const TIMEOUT: Duration = Duration::from_secs(30);

type Raw = CriticalSectionRawMutex;

/// The sending half, held for one message.
static TX: Mutex<Raw, Option<UartTx<'static, Blocking>>> = Mutex::new(None);
/// Held for a card request and its reply.
static CALL: Mutex<Raw, ()> = Mutex::new(());
static REPLY: Signal<Raw, Vec<u8>> = Signal::new();
/// Buttons and touch, for the app's loop to await.
pub static EVENTS: Channel<Raw, Event, 32> = Channel::new();

/// UART1 set up by the driver: QEMU passes received bytes on only to a
/// UART that is clocked and configured, which the ROM does for UART0 only.
/// It also paces them by the configured baud rate (sending is instant):
/// the card would come in at 11 KB/s at the usual 115200. At the UART's
/// top speed it comes in at about 400 KB/s, QEMU's own limit (a FIFO's
/// worth per turn of its loop; neither a smaller divider nor a bigger
/// FIFO changes it).
///
/// Call once, before anything uses the card.
pub fn start(uart1: UART1<'static>, interrupt: FROM_CPU_INTR2<'static>) {
    static RECEIVER: StaticCell<InterruptExecutor<2>> = StaticCell::new();
    let config = Config::default().with_baudrate(BAUD);
    let uart = Uart::new(uart1, config).expect("UART1 at the link's baud rate");
    let (rx, tx) = uart.split();
    *lock(&TX) = Some(tx);
    let spawner = RECEIVER.init(InterruptExecutor::new(interrupt)).start(Priority::Priority1);
    spawner.spawn(receive(rx).expect("started once"));
}

/// Pass on what arrives from the window. Takes no locks and never waits for
/// a reader, as whoever holds one may be waiting for a reply.
#[embassy_executor::task]
async fn receive(rx: UartRx<'static, Blocking>) {
    // Here, as its interrupt is served by the core that makes it async.
    let mut rx = rx.into_async();
    let mut head = [0; EVENT_LEN];
    loop {
        read_exact(&mut rx, &mut head).await;
        if let Some(len) = parse_reply_header(&head) {
            let mut reply = alloc::vec![0; len];
            read_exact(&mut rx, &mut reply).await;
            REPLY.signal(reply);
        } else if let Some(ev) = decode_event(&head)
            && EVENTS.try_send(ev).is_err()
        {
            log::warn!("qemu: too many events waiting, {ev:?} dropped");
        }
    }
}

async fn read_exact(rx: &mut UartRx<'static, Async>, buf: &mut [u8]) {
    let mut got = 0;
    while got < buf.len() {
        match rx.read_async(&mut buf[got..]).await {
            Ok(n) => got += n,
            Err(e) => log::warn!("qemu: receiving from the window: {e}"),
        }
    }
}

/// Wait for a lock without an executor: held briefly, or by the other core.
fn lock<T>(m: &'static Mutex<Raw, T>) -> MutexGuard<'static, Raw, T> {
    loop {
        if let Ok(guard) = m.try_lock() {
            return guard;
        }
        core::hint::spin_loop();
    }
}

/// Send a message whole.
fn send(parts: &[&[u8]]) {
    let mut tx = lock(&TX);
    let tx = tx.as_mut().expect("the link is started first");
    for part in parts {
        let mut data = *part;
        while !data.is_empty() {
            if let Ok(n) = tx.write(data) {
                data = &data[n..];
            }
        }
    }
}

/// Send a frame: as the panel will show it, after its refresh.
pub fn send_frame(fb: &Framebuffer, mode: RefreshMode, light: Frontlight) {
    send(&[&frame_header(mode, light), fb.as_bytes(), fb.gray_plane()]);
}

/// What the first core's card requests cost since last asked: how many, ms
/// waiting for the other core's to finish, and ms in all.
pub fn card_use() -> (u32, u32, u32) {
    let take = |a: &AtomicU32| a.swap(0, Ordering::Relaxed);
    (take(&CALLS), take(&WAITED_US) / 1000, take(&CALLED_US) / 1000)
}

static CALLS: AtomicU32 = AtomicU32::new(0);
static WAITED_US: AtomicU32 = AtomicU32::new(0);
static CALLED_US: AtomicU32 = AtomicU32::new(0);

/// The card's end of the link, from either core.
pub struct Card(());

impl Card {
    /// As `RemoteCard` takes it. Each core makes its own.
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> Rc<RefCell<Self>> {
        Rc::new(RefCell::new(Self(())))
    }
}

impl Transport for Card {
    fn call(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        let asked = Instant::now();
        let _turn = lock(&CALL);
        let start = Instant::now();
        REPLY.reset(); // one that came after its request timed out
        send(&[&request_message(request)]);
        let deadline = start + TIMEOUT;
        loop {
            if let Some(reply) = REPLY.try_take() {
                if Cpu::current() == Cpu::ProCpu {
                    CALLS.fetch_add(1, Ordering::Relaxed);
                    WAITED_US.fetch_add((start - asked).as_micros() as u32, Ordering::Relaxed);
                    CALLED_US.fetch_add(asked.elapsed().as_micros() as u32, Ordering::Relaxed);
                }
                return Some(reply);
            }
            if Instant::now() >= deadline {
                log::warn!("qemu: the window did not answer a card request");
                return None;
            }
            core::hint::spin_loop();
        }
    }
}
