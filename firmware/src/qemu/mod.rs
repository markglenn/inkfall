//! Running the real app in Espressif's QEMU, which has no e-paper panel, SD
//! card, touch or buttons. Stand-ins:
//!
//! - screen: frames sent over UART1 to the simulator's window (`link`),
//!   which shows them as the simulator does; a full refresh flashes there.
//! - card: the window's folder (`sdcard/`), read and written over the same
//!   UART (`link`, `inkfall_core::link::RemoteCard`).
//! - buttons: keys and the mouse in that window (`link`), or keys typed on
//!   the serial console (`keys`).
//!
//! Timings are logged, but QEMU is not cycle-accurate: they show the order of
//! magnitude, not the device's speed.

mod core1;
mod keys;
mod link;

use alloc::boxed::Box;
use alloc::string::String;
use embassy_futures::select::select4;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::peripherals::{CPU_CTRL, FROM_CPU_INTR2, UART0, UART1};
use inkfall_core::app::{App, Fonts};
use inkfall_core::display::{Framebuffer, RefreshMode};
use inkfall_core::link::RemoteCard;
use inkfall_core::storage::Storage;
use inkfall_core::runner::{Frames, Wait};
use log::{info, warn};


pub async fn run(uart0: UART0<'static>, uart1: UART1<'static>, interrupt: FROM_CPU_INTR2<'static>, cpu: CPU_CTRL<'static>) -> ! {
    paint_stack();
    link::start(uart1, interrupt);
    // Lua's print, as is (it arrives in pieces: text, tabs, the newline).
    inkfall_core::lua::set_output(|_, bytes| esp_println::print!("{}", String::from_utf8_lossy(bytes)));

    match lua_self_test() {
        Ok(()) => info!("qemu: Lua errors, pcall, coroutines and number formatting work"),
        Err(e) => halt(&alloc::format!("Lua self-test failed: {e}")),
    }

    crate::glyph_ram::init();
    // The same fonts, from the same paths, as the simulator. Only the size
    // headers are read here; a size's metrics are copied to RAM when it is
    // first measured, its glyph images when it is first drawn.
    let t = Instant::now();
    let fonts = match Fonts::load(&mut RemoteCard::new(link::Card::new())) {
        Ok(f) => f,
        Err(e) => halt(&e),
    };
    info!("qemu: fonts parsed in {} ms", t.elapsed().as_millis());

    let t = Instant::now();
    let mut card = RemoteCard::new(link::Card::new());
    info!("qemu: the card is the window's folder: {} books", card.list_books().len());
    let mut app = App::new(card, fonts);
    app.set_battery(80);
    // Typefaces on the card as TTF/OTF, converted in the background.
    app.set_converter(Box::new(inkfall_fontconv::vendored::VendoredConverter::default()));
    // Pages are counted on the other core.
    core1::start(cpu);
    app.set_count_service(Box::new(core1::Counting::default()));
    info!("qemu: app ready in {} ms (screens' Lua state {} KB)", t.elapsed().as_millis(), app.ui_memory() / 1024);
    heap_stats();

    let mut frames = Frames::new(new_framebuffer(), new_framebuffer());
    let t = Instant::now();
    frames.render(&app);
    info!("qemu: library rendered in {} ms", t.elapsed().as_millis());
    link::send_frame(frames.shown(), RefreshMode::Full, app.frontlight());
    info!("qemu: keys a/Left prev, d/Right/Space next, Enter/p power, h home, s sleep");

    let mut keys = keys::Keys::new(uart0);
    let mut converting: Option<(String, Instant)> = None;
    // Since the last event: how often the loop slept, to notice polling.
    let (mut sleeps, mut since) = (0u32, Instant::now());
    loop {
        // Log each typeface's conversion: start, and time taken.
        let now = app.font_progress().map(|(name, _)| String::from(name));
        if now.as_deref() != converting.as_ref().map(|(n, _)| n.as_str()) {
            if let Some((name, t)) = converting.take() {
                info!("qemu: typeface {name} converted in {} ms", t.elapsed().as_millis());
                heap_stats();
            }
            if let Some(name) = now {
                info!("qemu: converting typeface {name}");
                converting = Some((name, Instant::now()));
            }
        }
        let ev = link::EVENTS.try_receive().ok();
        if let Some(ev) = ev.or_else(|| keys.poll()) {
            info!("qemu: slept {sleeps} times in {} ms since the last event", since.elapsed().as_millis());
            (sleeps, since) = (0, Instant::now());
            app.set_time(Instant::now().as_millis());
            link::card_use(); // from here on
            let t = Instant::now();
            let Some(mode) = app.handle(ev) else {
                info!("{ev:?}: nothing to redraw");
                continue;
            };
            let handled = t.elapsed().as_millis();
            let (calls, waited, card) = link::card_use();
            info!("qemu: {calls} card requests in {card} ms, {waited} ms of it waiting for core 1's");
            let t = Instant::now();
            let how = if frames.update(&mut app) { "drawn ahead" } else { "rendered" };
            let drawn = t.elapsed().as_millis();
            link::send_frame(frames.shown(), mode, app.frontlight());
            let t = Instant::now();
            let ahead = frames.after_present(&mut app, || t.elapsed() >= Duration::from_millis(300));
            info!(
                "{ev:?} -> {mode:?}: handled {handled} ms, {how} {drawn} ms; next page {} in {} ms",
                if ahead { "drawn" } else { "not drawn" },
                t.elapsed().as_millis()
            );
            if ev == inkfall_core::input::Event::Home {
                heap_stats(); // memory after reading, back in the library
            }
        } else {
            // Background work (page counts, saving) in slices, so keys stay
            // responsive; with none, the next page drawn ahead.
            // The clock first: plugins' timers count on it.
            app.set_time(Instant::now().as_millis());
            let busy = app.busy();
            let t = Instant::now();
            if let Some(mode) = frames.idle(&mut app, || t.elapsed() >= Duration::from_millis(30)) {
                link::send_frame(frames.shown(), mode, app.frontlight());
            }
            if busy && !app.busy() {
                info!("qemu: background work done");
                heap_stats();
            }
            // Nothing left: sleep until the window or the console sends
            // something, the other core has counted a book, or the app's
            // next timer. The UARTs' interrupts
            // stand in for the device's buttons and touch. (Holds are timed
            // in the window.)
            let timer = match frames.wait(&app, None) {
                Wait::No => continue,
                Wait::Until(ms) => Some(Instant::from_millis(ms)),
                Wait::Forever => None,
            };
            let timer = async {
                match timer {
                    Some(at) => Timer::at(at).await,
                    None => core::future::pending().await,
                }
            };
            sleeps += 1;
            select4(link::EVENTS.ready_to_receive(), keys.wait(), core1::LINE.ready(), timer).await;
        }
    }
}

/// Two 48 KB planes: on the heap (PSRAM), built in place, never on the stack.
fn new_framebuffer() -> Box<Framebuffer> {
    let mut fb: Box<Framebuffer> = unsafe { Box::new_zeroed().assume_init() };
    fb.clear_white();
    fb
}

/// Lua raises errors with setjmp/longjmp, here our own (`csrc/setjmp.S`),
/// and uses newlib for numbers. The screens only raise errors when a script
/// is broken, so exercise both on every boot: errors from deep recursion,
/// caught in Lua and in Rust, from a Rust callback, and across coroutines.
fn lua_self_test() -> Result<(), String> {
    use inkfall_core::lua::{Error, Libs, Lua};
    let mut lua = Lua::new(Libs::SAFE);
    lua.register("fail", |_| Err(Error::runtime("from Rust")));
    let checks = r#"
        local function deep(n) if n == 0 then error("deep") end return deep(n - 1) + 1 end
        local ok, e = pcall(deep, 60)
        assert(not ok and e:find("deep"), "error from deep recursion")
        local ok2, e2 = pcall(fail)
        assert(not ok2 and tostring(e2):find("from Rust"), "error from a callback")
        for i = 1, 50 do
            local co = coroutine.wrap(function(x) coroutine.yield(x * 2); error("in coroutine") end)
            assert(co(i) == i * 2)
            assert(not pcall(co), "error inside a coroutine")
        end
        assert(string.format("%.2f|%5.1f|%g", math.sqrt(2), math.pi, 1e20) == "1.41|  3.1|1e+20", "formatting")
        assert(tonumber("3.5") * 2 == 7 and math.floor(-2.5) == -3, "numbers")
    "#;
    lua.exec(checks, "selftest").map_err(|e| alloc::format!("{e}"))?;
    match lua.exec("error('expected')", "selftest") {
        Err(e) if e.message.contains("expected") => Ok(()),
        other => Err(alloc::format!("an error should reach Rust, got {other:?}")),
    }
}

/// Fill the unused part of this core's stack with a pattern, so
/// [`stack_peak`] can tell how deep it has been. Call once, early.
fn paint_stack() {
    // Clear of this frame.
    paint(stack_end(), stack_pointer().saturating_sub(512));
}

/// Fill unused stack from its bottom, `low`, up to `to`.
fn paint(low: usize, to: usize) {
    // Clear of esp-hal's guard word near the bottom (watched for writes).
    let mut a = low + GUARD_ZONE;
    while a < to {
        // SAFETY: the callers' unused stack, word aligned.
        unsafe { (a as *mut u32).write_volatile(STACK_PAINT) };
        a += 4;
    }
}

const STACK_PAINT: u32 = 0x5AC5_5AC5;
/// Bottom bytes of the stack left alone: the guard word is 60 bytes in.
const GUARD_ZONE: usize = 256;

/// (deepest use so far, size) of a painted stack from `low` to `high`.
fn painted_peak(low: usize, high: usize) -> (usize, usize) {
    let mut a = low + GUARD_ZONE;
    // SAFETY: inside the stack; reads only.
    while a < high && unsafe { (a as *const u32).read_volatile() } == STACK_PAINT {
        a += 4;
    }
    (high - a, high - low)
}

/// (deepest stack use so far, stack size) of this core, in bytes.
fn stack_peak() -> (usize, usize) {
    unsafe extern "C" {
        static _stack_start_cpu0: u8;
    }
    painted_peak(stack_end(), (&raw const _stack_start_cpu0) as usize)
}

fn stack_end() -> usize {
    unsafe extern "C" {
        static _stack_end_cpu0: u8;
    }
    (&raw const _stack_end_cpu0) as usize
}

/// About where the stack pointer is: the address of a local.
#[inline(never)]
fn stack_pointer() -> usize {
    let here = 0u32;
    core::hint::black_box(&here) as *const u32 as usize
}

fn heap_stats() {
    let (peak, size) = stack_peak();
    info!("qemu: stack peak {} KB of {} KB", peak / 1024, size / 1024);
    let (peak, size) = core1::stack_peak();
    info!("qemu: core 1's stack peak {} KB of {} KB", peak / 1024, size / 1024);
    info!("qemu: heap {}", esp_alloc::HEAP.stats());
    info!("qemu: glyph RAM {}", crate::glyph_ram::stats());
}

fn halt(why: &str) -> ! {
    warn!("qemu: {why}");
    loop {
        core::hint::spin_loop();
    }
}
