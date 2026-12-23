//! Desktop simulator for Inkfall: runs the exact `inkfall-core` app the
//! firmware runs, with a directory standing in for the SD card.
//!
//!   cargo run -p inkfall-sim                         # window, ./sdcard
//!   cargo run -p inkfall-sim -- --sd ~/books
//!   cargo run -p inkfall-sim -- --keys next,power,next --shot out.png   # headless
//!   cargo run -p inkfall-sim -- --bw    # black/white only, as a fast refresh shows it
//!   cargo run -p inkfall-sim -- --keys ... --turn-secs 40   # headless, 40 s between keys (reading speed)
//!   cargo run -p inkfall-sim -- --background 500 --keys pull --shot q.png   # stop background work after 500 pieces
//!   cargo run -p inkfall-sim -- --battery 15          # battery charge to show (default 92)
//!   cargo run -p inkfall-sim -- --ui my-screens.lua   # use (and watch) another screens file
//!   cargo run -p inkfall-sim -- --web 8080            # its web server on all along, at http://localhost:8080
//!   cargo run -p inkfall-sim -- --wifi                # with a made-up Wi-Fi radio (password inkfall123)
//!   inkfall-sim --qemu -- qemu-system-xtensa ...      # the window for the firmware in QEMU (qemu.sh)
//!   inkfall-sim --keys tap:80:230 --shot q.png --qemu -- qemu-system-xtensa ...   # QEMU, headless
//!
//! In a window, the screens script (`crates/core/ui/screens.lua`, or `--ui`)
//! is watched: save it and the screen redraws with the new version. A script
//! error shows on screen. `print` from scripts goes to the terminal.
//!
//! Window keys: Left/A = Prev button, Right/D/Space = Next button,
//! Enter/P = Power, H/Backspace = Home pad, S = sleep (any key wakes),
//! mouse click = touch, mouse drag = swipe (from the top edge down: the
//! quick menu), Down/Up = swipe down from the top / up, Esc/Q = quit.
//! Power and Home can be held (Power held sleeps), and so can the mouse
//! button, still: a long touch. Keys and the mouse go through the same
//! [`Gestures`] as the device's buttons and touch, so holds fire as soon as
//! their time is up.
//! Headless keys: also hold:power, hold:home, hold:X:Y (a long touch).
//!
//! The paper is tinted by the frontlight (brighter, warmer), roughly as
//! it would look in a dim room.

use std::{
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::{Duration, Instant},
};

use embedded_graphics::{
    pixelcolor::Rgb888,
    prelude::*,
};
use embedded_graphics_simulator::{
    OutputSettings, OutputSettingsBuilder, SimulatorDisplay, SimulatorEvent, Window,
    sdl2::Keycode,
};
use inkfall_core::{
    app::{App, Server},
    display::{Framebuffer, HEIGHT, Panel, RefreshMode, WIDTH},
    input::{Button, Event},
    runner::{Frames, Gestures, Raw},
    settings::Frontlight,
};

mod counting;
mod host;
mod qemu;
mod web;
mod wifi;

/// Background work right after a turn stops after this long (about a
/// fast refresh on the panel), so input never waits much longer.
const AFTER_TURN_MS: u64 = 300;
use host::{DirStorage, load_fonts};

/// Simulated panel: copies the framebuffer to a simulator display and keeps
/// stats. With `flash` on, a full refresh briefly shows the inverted frame,
/// roughly what the real waveform looks like.
struct SimPanel {
    display: SimulatorDisplay<Rgb888>,
    window: Option<Window>,
    /// Show only the black/white plane, as a fast refresh would.
    bw_only: bool,
    full: u32,
    fast: u32,
    /// The display changed since the window last showed it.
    dirty: bool,
    /// The frontlight, which tints the paper (window only: screenshots
    /// show the page as printed).
    light: Frontlight,
    /// The last frame presented, to redraw it when the light changes.
    last: Option<Box<Framebuffer>>,
}

impl SimPanel {
    fn blit(&mut self, fb: &Framebuffer, invert: bool) {
        let light = if self.window.is_some() { self.light } else { Frontlight::default() };
        let colors = [0, 1, 2, 3].map(|l| shade(l, light));
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let mut level = if self.bw_only { if fb.is_ink(x, y) { 3 } else { 0 } } else { fb.level(x, y) };
                if invert {
                    level = 3 - level;
                }
                let _ = Pixel(Point::new(x as i32, y as i32), colors[level as usize]).draw(&mut self.display);
            }
        }
    }

    /// Show the frontlight at `light`, redrawing the last frame if it changed.
    fn set_light(&mut self, light: Frontlight) {
        if light == self.light {
            return;
        }
        self.light = light;
        if let Some(fb) = self.last.take() {
            self.blit(&fb, false);
            self.last = Some(fb);
            self.dirty = true;
        }
    }
}

impl Panel for SimPanel {
    type Error = std::convert::Infallible;

    fn present(&mut self, fb: &Framebuffer, mode: RefreshMode) -> Result<(), Self::Error> {
        match mode {
            RefreshMode::Full => self.full += 1,
            RefreshMode::Fast => self.fast += 1,
        }
        if mode == RefreshMode::Full && self.window.is_some() {
            self.blit(fb, true);
            let display = self.display.clone();
            self.window.as_mut().unwrap().update(&display);
            thread::sleep(Duration::from_millis(120));
        }
        self.blit(fb, false);
        self.dirty = true;
        if self.window.is_some() {
            let last = self.last.get_or_insert_with(|| Box::new(Framebuffer::new()));
            (**last).clone_from(fb);
        }
        Ok(())
    }
}

/// Ink level 0..=3 as a screen color, between e-paper white and ink. The
/// frontlight lifts the paper: its cool LEDs toward white, its warm ones
/// toward amber (in thousandths of full duty).
fn shade(level: u8, light: Frontlight) -> Rgb888 {
    const UNLIT: [f32; 3] = [0xEC as f32, 0xE9 as f32, 0xE0 as f32];
    const COOL: [f32; 3] = [0x13 as f32, 0x16 as f32, 0x1F as f32];
    const WARM: [f32; 3] = [0x13 as f32, 0x00 as f32, -0x40 as f32];
    const INK: [f32; 3] = [0x22 as f32, 0x22 as f32, 0x22 as f32];
    // Duty is roughly the square of what the eye sees.
    let (c, w) = ((light.cool as f32 / 1000.0).sqrt(), (light.warm as f32 / 1000.0).sqrt());
    let paper = [0, 1, 2].map(|i| (UNLIT[i] + COOL[i] * c + WARM[i] * w).clamp(0.0, 255.0));
    let mix = |i: usize| (paper[i] + (INK[i] - paper[i]) * level as f32 / 3.0) as u8;
    Rgb888::new(mix(0), mix(1), mix(2))
}

fn output_settings() -> OutputSettings {
    OutputSettingsBuilder::new().scale(1).pixel_spacing(0).build()
}

fn parse_key(s: &str) -> Result<Event, String> {
    Ok(match s {
        "prev" => Event::Prev,
        "next" => Event::Next,
        "power" => Event::Power,
        "home" => Event::Home,
        "sleep" => Event::Sleep,
        "hold:power" => Event::Hold(Button::Power),
        "hold:home" => Event::Hold(Button::Home),
        "pull" => PULL_DOWN,
        "push" => PUSH_UP,
        _ => {
            let num = |v: &str| v.parse::<u16>().map_err(|_| format!("bad number in {s}"));
            if let Some(r) = s.strip_prefix("tap:") {
                let (x, y) = r.split_once(':').ok_or_else(|| format!("tap needs X:Y in {s}"))?;
                Event::Tap { x: num(x)?, y: num(y)? }
            } else if let Some(r) = s.strip_prefix("hold:") {
                let (x, y) = r.split_once(':').ok_or_else(|| format!("hold needs power, home or X:Y in {s}"))?;
                Event::HoldAt { x: num(x)?, y: num(y)? }
            } else if let Some(r) = s.strip_prefix("swipe:") {
                let v: Vec<&str> = r.split(':').collect();
                let [x0, y0, x1, y1] = v[..] else { return Err(format!("swipe needs X0:Y0:X1:Y1 in {s}")) };
                Event::Swipe { x0: num(x0)?, y0: num(y0)?, x1: num(x1)?, y1: num(y1)? }
            } else {
                return Err(format!("unknown key {s:?} (prev|next|power|home|sleep|hold:power|hold:home|hold:X:Y|pull|push|tap:X:Y|swipe:X0:Y0:X1:Y1)"));
            }
        }
    })
}

/// A swipe down from the top edge, and back up: the quick menu.
const PULL_DOWN: Event = Event::Swipe { x0: 240, y0: 4, x1: 240, y1: 360 };
const PUSH_UP: Event = Event::Swipe { x0: 240, y0: 500, x1: 240, y1: 100 };

/// What a window key stands for: a device button (pressed and released,
/// so it can be held), or an event of its own.
enum Key {
    Button(Button),
    Event(Event),
}

fn map_key(k: Keycode) -> Option<Key> {
    Some(match k {
        Keycode::Left | Keycode::A => Key::Button(Button::Prev),
        Keycode::Right | Keycode::D | Keycode::Space => Key::Button(Button::Next),
        Keycode::Return | Keycode::P => Key::Button(Button::Power),
        Keycode::H | Keycode::Backspace => Key::Button(Button::Home),
        Keycode::S => Key::Event(Event::Sleep),
        Keycode::Down => Key::Event(PULL_DOWN),
        Keycode::Up => Key::Event(PUSH_UP),
        _ => return None,
    })
}

/// A window point as a touch: clamped to the screen.
fn touch_at(p: Point) -> (u16, u16) {
    (p.x.clamp(0, WIDTH as i32 - 1) as u16, p.y.clamp(0, HEIGHT as i32 - 1) as u16)
}

fn main() -> ExitCode {
    let mut sd = PathBuf::from("sdcard");
    let mut keys: Option<Vec<Event>> = None;
    let mut shot: Option<PathBuf> = None;
    let mut bw_only = false;
    // Headless: simulated seconds between keys (else the real clock).
    let mut turn_secs: Option<u64> = None;
    let mut background: Option<usize> = None;
    // The desktop has no battery of its own: show this charge.
    let mut battery: u8 = 92;
    // Screens script to load and watch (window mode defaults to the repo's).
    let mut ui_path: Option<PathBuf> = None;
    // The firmware in QEMU instead of the app here: QEMU's command line.
    let mut qemu: Option<Vec<String>> = None;

    // The port to keep the reader's web server on (window only); without,
    // it's on while Send books is open.
    let mut web_port: Option<u16> = None;

    // A made-up radio: Send books joins a network first.
    let mut with_wifi = false;

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let r: Result<(), String> = (|| {
            match a.as_str() {
                "--sd" => sd = args.next().ok_or("--sd needs a path")?.into(),
                "--bw" => bw_only = true,
                "--battery" => battery = args.next().and_then(|s| s.parse().ok()).ok_or("--battery needs a percent")?,
                "--turn-secs" => turn_secs = Some(args.next().and_then(|s| s.parse().ok()).ok_or("--turn-secs needs a number")?),
                "--background" => background = Some(args.next().and_then(|s| s.parse().ok()).ok_or("--background needs a number")?),
                "--shot" => shot = Some(args.next().ok_or("--shot needs a path")?.into()),
                "--ui" => ui_path = Some(args.next().ok_or("--ui needs a path")?.into()),
                "--wifi" => with_wifi = true,
                "--web" => web_port = Some(args.next().and_then(|s| s.parse().ok()).ok_or("--web needs a port")?),
                "--qemu" => qemu = Some(args.by_ref().skip_while(|a| a == "--").collect()),
                "--keys" => {
                    let list = args.next().ok_or("--keys needs a list")?;
                    keys = Some(list.split(',').filter(|s| !s.is_empty()).map(parse_key).collect::<Result<_, _>>()?);
                }
                "-h" | "--help" => {
                    println!("usage: inkfall-sim [--sd DIR] [--keys k1,k2,...] [--turn-secs N] [--background N] [--battery PCT] [--ui FILE] [--shot out.png] [--bw] [--web PORT] [--wifi]\n       inkfall-sim [--sd DIR] [--bw] [--keys ...] [--shot out.png] --qemu -- QEMU_COMMAND...");
                    std::process::exit(0);
                }
                _ => return Err(format!("unknown argument {a:?}")),
            }
            Ok(())
        })();
        if let Err(e) = r {
            eprintln!("inkfall-sim: {e}");
            return ExitCode::FAILURE;
        }
    }

    if let Some(cmd) = qemu {
        // Headless: the keys sent, then a screenshot, without a window.
        let script = (keys.is_some() || shot.is_some()).then(|| qemu::Script { keys: keys.unwrap_or_default(), shot });
        return qemu::run(&cmd, bw_only, sd, script);
    }

    let fonts = match load_fonts(&sd) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("inkfall-sim: {e}");
            return ExitCode::FAILURE;
        }
    };
    let headless = keys.is_some() || shot.is_some();
    inkfall_core::lua::set_output(|_, bytes| eprint!("[lua] {}", String::from_utf8_lossy(bytes)));
    let clock = Instant::now();
    let t = Instant::now();
    let mut app = App::new(DirStorage(sd.clone()), fonts);
    // In a window, pages are counted, and typefaces dropped on the card as
    // TTF/OTF converted, on a thread of their own, as the device does on its
    // second core. Headless, here, between steps, so screenshots don't
    // depend on timing.
    let card = std::path::PathBuf::from(&sd);
    if headless {
        // The FreeType the device runs, so the files come out the same.
        app.set_converter(Box::new(inkfall_fontconv::vendored::VendoredConverter::default()));
    } else {
        counting::start(sd);
        app.set_count_service(Box::new(&counting::LINE));
        app.convert_away();
    }
    app.set_battery(battery);
    let web = match web_port.filter(|_| !headless).map(|p| web::Web::listen(p, &mut app)).transpose() {
        Ok(w) => w,
        Err(e) => {
            eprintln!("inkfall-sim: --web: {e}");
            return ExitCode::FAILURE;
        }
    };
    if headless {
        // Not started: an address and a code that are the same each time,
        // for screenshots of Send books.
        app.set_server(Server::On { address: "192.168.1.42".into(), name: Some("inkfall.local".into()), code: "314159".into() });
    } else {
        app.set_server(web.as_ref().map_or(Server::Off, web::Web::state));
    }
    let mut radio = with_wifi.then(|| {
        app.offer_wifi(Box::new(wifi::Flash::beside(&card)));
        // Headless, done by the next key.
        wifi::Radio::new(Duration::from_millis(if headless { 0 } else { 1500 }))
    });
    let mut web = web::Switch { always: web.is_some(), web };
    if let Some(w) = &web.web {
        eprintln!("web server at http://localhost:{}, code {}", w.port(), w.code());
    }
    eprintln!("library ready in {:?}", t.elapsed());
    // While developing, the screens come from the repo's file, not the copy
    // compiled in, so edits show without rebuilding.
    if ui_path.is_none() && !headless {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/ui/screens.lua");
        ui_path = repo.exists().then_some(repo);
    }
    let mut ui_stamp = None;
    if let Some(p) = &ui_path {
        ui_stamp = load_ui(&mut app, p);
    }
    // Two buffers: the one on screen, and the next page drawn ahead.
    let mut frames = Frames::new(Box::new(Framebuffer::new()), Box::new(Framebuffer::new()));
    let mut panel = SimPanel {
        display: SimulatorDisplay::new(Size::new(WIDTH, HEIGHT)),
        window: (!headless).then(|| Window::new("Inkfall — X4 Pro simulator", &output_settings())),
        bw_only,
        full: 0,
        fast: 0,
        dirty: true,
        light: Frontlight::default(),
        last: None,
    };
    panel.set_light(app.frontlight());

    frames.render(&app);
    let _ = panel.present(frames.shown(), RefreshMode::Full);

    // The turn itself is the shared runner's (`Frames`): the page drawn
    // ahead or rendered, presented, then the next one drawn ahead.
    let step = |app: &mut App<DirStorage>, frames: &mut Frames, panel: &mut SimPanel, web: &mut web::Switch, told: Option<RefreshMode>, ev: Event| {
        let refresh = match (told, app.handle(ev)) {
            (Some(RefreshMode::Full), _) => told,
            (_, r) => r.or(told),
        };
        if !headless {
            web.follow(app);
        }
        if let Some(mode) = refresh {
            let t = Instant::now();
            let how = if frames.update(app) { "drawn ahead" } else { "rendered" };
            let shown = t.elapsed();
            let _ = panel.present(frames.shown(), mode);
            panel.set_light(app.frontlight());
            let t = Instant::now();
            // Within a fast refresh's time, as on the device.
            let ahead = frames.after_present(app, || t.elapsed() >= Duration::from_millis(AFTER_TURN_MS));
            eprintln!("{ev:?} -> {mode:?} refresh ({how} in {shown:?}; next page {} in {:?})", if ahead { "drawn" } else { "not drawn" }, t.elapsed());
        }
    };

    if headless {
        // Finish background work first, so screenshots don't depend on timing.
        let t = Instant::now();
        let busy = app.busy();
        let mut ticks = 0;
        while app.busy() && background.is_none_or(|n| ticks < n) {
            app.tick();
            ticks += 1;
        }
        if busy {
            eprintln!("background work: {ticks} pieces in {:?}{}", t.elapsed(), if app.busy() { " (stopped there)" } else { "" });
        }
        for (i, ev) in keys.unwrap_or_default().into_iter().enumerate() {
            app.set_time(match turn_secs {
                Some(s) => i as u64 * s * 1000,
                None => clock.elapsed().as_millis() as u64,
            });
            let told = radio.as_mut().and_then(|r| r.follow(&mut app));
            step(&mut app, &mut frames, &mut panel, &mut web, told, ev);
        }
        if let Some(path) = shot {
            if let Err(e) = panel.display.to_rgb_output_image(&output_settings()).save_png(&path) {
                eprintln!("inkfall-sim: writing {}: {e}", path.display());
                return ExitCode::FAILURE;
            }
            eprintln!("wrote {}", path.display());
        }
        eprintln!("refreshes: {} full, {} fast", panel.full, panel.fast);
        return ExitCode::SUCCESS;
    }

    // Idle costs next to nothing: the window is redrawn only when the
    // picture changed (and once a second, in case the desktop lost it), the
    // screens file is looked at twice a second, and between events the loop
    // sleeps. SDL has to be asked for its events, so that is every 30 ms;
    // the app itself is left alone until what would wake the device: input,
    // a worker's result, the web server, or the time `Frames::wait` gave.
    // So a wake-up forgotten there shows here too.
    let mut woken = true;
    let mut shown_at = Instant::now();
    let mut checked_ui = Instant::now();
    // Keys and the mouse as the device's buttons and touch.
    let mut gestures = Gestures::new();
    let now = || clock.elapsed().as_millis() as u64;
    loop {
        let window = panel.window.as_mut().expect("window mode");
        if panel.dirty || shown_at.elapsed() >= Duration::from_secs(1) {
            window.update(&panel.display);
            panel.dirty = false;
            shown_at = Instant::now();
        }
        let events: Vec<_> = window.events().collect();
        woken |= counting::LINE.take_ready();
        for e in events {
            let raw = match e {
                SimulatorEvent::Quit
                | SimulatorEvent::KeyDown { keycode: Keycode::Escape | Keycode::Q, .. } => {
                    eprintln!("refreshes: {} full, {} fast", panel.full, panel.fast);
                    return ExitCode::SUCCESS;
                }
                SimulatorEvent::KeyDown { keycode, repeat: false, .. } => match map_key(keycode) {
                    Some(Key::Button(b)) => Some(Raw::ButtonDown(b)),
                    Some(Key::Event(ev)) => {
                        app.set_time(now());
                        step(&mut app, &mut frames, &mut panel, &mut web, None, ev);
                        woken = true;
                        None
                    }
                    None => None,
                },
                SimulatorEvent::KeyUp { keycode, .. } => match map_key(keycode) {
                    Some(Key::Button(b)) => Some(Raw::ButtonUp(b)),
                    _ => None,
                },
                SimulatorEvent::MouseButtonDown { point, .. } => {
                    let (x, y) = touch_at(point);
                    Some(Raw::TouchDown { x, y })
                }
                SimulatorEvent::MouseMove { point } => {
                    let (x, y) = touch_at(point);
                    Some(Raw::TouchMove { x, y })
                }
                SimulatorEvent::MouseButtonUp { point, .. } => {
                    let (x, y) = touch_at(point);
                    Some(Raw::TouchUp { x, y })
                }
                _ => None,
            };
            if let Some(ev) = raw.and_then(|r| gestures.feed(r, now())) {
                app.set_time(now());
                step(&mut app, &mut frames, &mut panel, &mut web, None, ev);
                woken = true;
            }
        }
        // A hold whose time is up, still pressed.
        if let Some(ev) = gestures.poll(now()) {
            app.set_time(now());
            step(&mut app, &mut frames, &mut panel, &mut web, None, ev);
            woken = true;
        }
        // Hot reload: a saved screens file redraws the screen.
        if let Some(p) = &ui_path
            && checked_ui.elapsed() >= Duration::from_millis(500)
            && {
                checked_ui = Instant::now();
                modified(p) != ui_stamp
            }
        {
            ui_stamp = load_ui(&mut app, p);
            frames.render(&app);
            let _ = panel.present(frames.shown(), RefreshMode::Fast);
            woken = true;
        }
        // Idle: background work in small slices, so input stays responsive.
        // The clock first: plugins' timers count on it.
        if woken || frames.wait(&app, None).left(now()) == Some(0) {
            woken = false;
            app.set_time(now());
            let t = Instant::now();
            if let Some(mode) = frames.idle(&mut app, || t.elapsed() >= Duration::from_millis(30)) {
                let _ = panel.present(frames.shown(), mode);
            }
        }
        // What the radio did, and the web server with it.
        if let Some(mode) = radio.as_mut().and_then(|r| r.follow(&mut app)) {
            web.follow(&mut app);
            frames.render(&app);
            let _ = panel.present(frames.shown(), mode);
            woken = true;
        }
        // Until the next look at the window, or sooner for a hold or a timer.
        let wait = frames.wait(&app, gestures.deadline()).left(now()).map_or(30, |ms| ms.min(30));
        let wait = Duration::from_millis(wait);
        match &web.web {
            // What the web server asks meanwhile, as much as fits a slice.
            Some(w) => {
                let (asked, refresh) = w.answer(&mut app, wait, Duration::from_millis(30));
                woken |= asked;
                if let Some(mode) = refresh {
                    frames.render(&app);
                    let _ = panel.present(frames.shown(), mode);
                }
            }
            None => thread::sleep(wait),
        }
    }
}

fn modified(p: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Load the screens at `p` into the app (an error shows on screen); returns
/// the file's stamp, to notice the next save.
fn load_ui(app: &mut App<DirStorage>, p: &Path) -> Option<std::time::SystemTime> {
    let stamp = modified(p);
    let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
    match fs::read_to_string(p) {
        Ok(src) => match app.load_ui(&src, &name) {
            Ok(()) => eprintln!("screens loaded from {} ({} KB in Lua)", p.display(), app.ui_memory() / 1024),
            Err(e) => eprintln!("screens: {e}"),
        },
        Err(e) => eprintln!("screens: reading {}: {e}", p.display()),
    }
    stamp
}
