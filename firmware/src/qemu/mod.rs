//! Running the real app in Espressif's QEMU, which has no e-paper panel, SD
//! card, touch or buttons. Stand-ins:
//!
//! - screen: QEMU's virtual RGB display (`panel`), in the panel's four gray
//!   levels; a full refresh flashes inverted, as the waveform does.
//! - card: the simulator's card folder compiled into the image (`card`).
//! - buttons: keys typed on the serial console (`keys`).
//!
//! Timings are logged, but QEMU is not cycle-accurate: they show the order of
//! magnitude, not the device's speed.

mod card;
mod keys;
mod panel;

use alloc::boxed::Box;
use alloc::string::String;
use embassy_time::{Duration, Instant, Timer};
use inkfall_core::app::{App, Fonts};
use inkfall_core::display::{Framebuffer, RefreshMode};
use inkfall_core::font::Font;
use log::{info, warn};

use card::Card;
use panel::RgbPanel;

/// How long the inverted frame of a full refresh stays up.
const FLASH: Duration = Duration::from_millis(150);

pub async fn run() -> ! {
    paint_stack();
    let mut panel = RgbPanel::new();
    info!("qemu: screen {}x{} ({})", panel.width(), panel.height(), panel.orientation());
    // Lua's print, as is (it arrives in pieces: text, tabs, the newline).
    inkfall_core::lua::set_output(|_, bytes| esp_println::print!("{}", String::from_utf8_lossy(bytes)));

    match lua_self_test() {
        Ok(()) => info!("qemu: Lua errors, pcall, coroutines and number formatting work"),
        Err(e) => halt(&alloc::format!("Lua self-test failed: {e}")),
    }

    crate::glyph_ram::init();
    let t = Instant::now();
    let fonts = match load_fonts() {
        Ok(f) => f,
        Err(e) => halt(&e),
    };
    info!("qemu: fonts parsed in {} ms", t.elapsed().as_millis());

    let t = Instant::now();
    let mut app = App::new(Card::new(), fonts);
    app.set_battery(80);
    info!("qemu: app ready in {} ms (screens' Lua state {} KB)", t.elapsed().as_millis(), app.ui_memory() / 1024);
    heap_stats();

    let mut fb = new_framebuffer();
    let mut spare = new_framebuffer();
    let t = Instant::now();
    app.render(&mut fb);
    info!("qemu: library rendered in {} ms", t.elapsed().as_millis());
    show(&mut panel, &fb, RefreshMode::Full).await;
    info!("qemu: keys a/Left prev, d/Right/Space next, Enter/p power, h home, s sleep");

    let mut keys = keys::Keys::new();
    loop {
        if let Some(ev) = keys.poll() {
            app.set_time(Instant::now().as_millis());
            let t = Instant::now();
            let Some(mode) = app.handle(ev) else { continue };
            let handled = t.elapsed().as_millis();
            let t = Instant::now();
            let how = if app.prepared() {
                core::mem::swap(&mut fb, &mut spare);
                "drawn ahead"
            } else {
                app.render(&mut fb);
                "rendered"
            };
            let drawn = t.elapsed().as_millis();
            show(&mut panel, &fb, mode).await;
            let t = Instant::now();
            app.tick();
            let ahead = app.draw_ahead(&mut spare);
            info!(
                "{ev:?} -> {mode:?}: handled {handled} ms, {how} {drawn} ms; next page {} in {} ms",
                if ahead { "drawn" } else { "not drawn" },
                t.elapsed().as_millis()
            );
            if ev == inkfall_core::input::Event::Home {
                heap_stats(); // memory after reading, back in the library
            }
        } else if app.busy() {
            // Background work (page counts, saving) in slices, so keys stay responsive.
            let t = Instant::now();
            while app.busy() && t.elapsed() < Duration::from_millis(30) {
                if let Some(mode) = app.tick() {
                    app.render(&mut fb);
                    show(&mut panel, &fb, mode).await;
                }
            }
            if !app.busy() {
                info!("qemu: background work done");
                heap_stats();
            }
        } else {
            app.draw_ahead(&mut spare);
            Timer::after(Duration::from_millis(20)).await;
        }
    }
}

/// Put a frame on the screen; a full refresh first flashes it inverted.
async fn show(panel: &mut RgbPanel, fb: &Framebuffer, mode: RefreshMode) {
    let t = Instant::now();
    if mode == RefreshMode::Full {
        panel.draw(fb, true).await;
        Timer::after(FLASH).await;
    }
    panel.draw(fb, false).await;
    log::debug!("qemu: presented in {} ms", t.elapsed().as_millis());
}

/// Two 48 KB planes: on the heap (PSRAM), built in place, never on the stack.
fn new_framebuffer() -> Box<Framebuffer> {
    let mut fb: Box<Framebuffer> = unsafe { Box::new_zeroed().assume_init() };
    fb.clear_white();
    fb
}

/// The same fonts, from the same paths, as the simulator. Only the size
/// headers are read here; a size's metrics are copied to RAM when it is
/// first measured, its glyph images when it is first drawn.
fn load_fonts() -> Result<Fonts, String> {
    let load = |name: &str| -> Result<Option<Font>, String> {
        let path = alloc::format!("fonts/{name}.ifnt");
        match card::file(&path) {
            None => Ok(None),
            Some(bytes) => Font::open(bytes).map(Some).map_err(|e| alloc::format!("{path}: {e}")),
        }
    };
    let required = |name: &str| load(name)?.ok_or_else(|| alloc::format!("fonts/{name}.ifnt is not on the card (run make-fonts.sh, then rebuild)"));
    Ok(Fonts {
        ui: required("ui-regular")?,
        ui_bold: required("ui-bold")?,
        reader: required("reader")?,
        reader_bold: load("reader-bold")?,
        reader_italic: load("reader-italic")?,
        reader_bold_italic: load("reader-bold-italic")?,
        mono: load("mono")?,
        mono_bold: load("mono-bold")?,
        icons: load("icons")?,
    })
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

/// Fill the unused part of the stack with a pattern, so [`stack_peak`] can
/// tell how deep it has been. Call once, early.
fn paint_stack() {
    let (low, sp) = (stack_end(), stack_pointer());
    // Clear of esp-hal's guard word near the bottom (watched for writes),
    // and of this frame.
    let (from, to) = (low + GUARD_ZONE, sp.saturating_sub(512));
    let mut a = from;
    while a < to {
        // SAFETY: unused stack below the current frame, word aligned.
        unsafe { (a as *mut u32).write_volatile(STACK_PAINT) };
        a += 4;
    }
}

const STACK_PAINT: u32 = 0x5AC5_5AC5;
/// Bottom bytes of the stack left alone: the guard word is 60 bytes in.
const GUARD_ZONE: usize = 256;

/// (deepest stack use so far, stack size), in bytes.
fn stack_peak() -> (usize, usize) {
    unsafe extern "C" {
        static _stack_start_cpu0: u8;
    }
    let low = stack_end();
    let high = (&raw const _stack_start_cpu0) as usize;
    let mut a = low + GUARD_ZONE;
    // SAFETY: inside the stack; reads only.
    while a < high && unsafe { (a as *const u32).read_volatile() } == STACK_PAINT {
        a += 4;
    }
    (high - a, high - low)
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
    info!("qemu: heap {}", esp_alloc::HEAP.stats());
    info!("qemu: glyph RAM {}", crate::glyph_ram::stats());
}

fn halt(why: &str) -> ! {
    warn!("qemu: {why}");
    loop {
        core::hint::spin_loop();
    }
}
