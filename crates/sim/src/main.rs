//! Desktop simulator for Inkfall: runs the exact `inkfall-core` app the
//! firmware runs, with a directory standing in for the SD card.
//!
//!   cargo run -p inkfall-sim                         # window, ./sdcard
//!   cargo run -p inkfall-sim -- --sd ~/books
//!   cargo run -p inkfall-sim -- --keys next,power,next --shot out.png   # headless
//!   cargo run -p inkfall-sim -- --bw    # black/white only, as a fast refresh shows it
//!   cargo run -p inkfall-sim -- --keys ... --turn-secs 40   # headless, 40 s between keys (reading speed)
//!   cargo run -p inkfall-sim -- --battery 15          # battery charge to show (default 92)
//!   cargo run -p inkfall-sim -- --ui my-screens.lua   # use (and watch) another screens file
//!
//! In a window, the screens script (`crates/core/ui/screens.lua`, or `--ui`)
//! is watched: save it and the screen redraws with the new version. A script
//! error shows on screen. `print` from scripts goes to the terminal.
//!
//! Window keys: Left/A = Prev button, Right/D/Space = Next button,
//! Enter/P = Power, H/Backspace = Home pad, S = sleep (any key wakes),
//! mouse click = touch, Esc/Q = quit.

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
    app::{App, Fonts},
    display::{Framebuffer, HEIGHT, Panel, RefreshMode, WIDTH},
    font::Font,
    input::Event,
    storage::{Source, Storage},
};

/// A directory of `.txt` and `.epub` files plays the SD card.
struct DirStorage(PathBuf);

/// A host file with random access, standing in for a FAT file on the card.
struct HostFile(fs::File);

impl Source for HostFile {
    fn size(&mut self) -> Result<u64, inkfall_epub::Error> {
        self.0.metadata().map(|m| m.len()).map_err(|_| inkfall_epub::Error::Io)
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), inkfall_epub::Error> {
        use std::os::unix::fs::FileExt;
        self.0.read_exact_at(buf, offset).map_err(|_| inkfall_epub::Error::Io)
    }
}

impl Storage for DirStorage {
    type File = HostFile;

    fn list_books(&mut self) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(&self.0)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| {
                let n = n.to_ascii_lowercase();
                n.ends_with(".txt") || n.ends_with(".epub")
            })
            .collect();
        v.sort();
        v
    }

    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.0.join(name)).ok()
    }

    fn open(&mut self, name: &str) -> Option<HostFile> {
        fs::File::open(self.0.join(name)).ok().map(HostFile)
    }

    fn stamp(&mut self, name: &str) -> Option<u64> {
        let m = fs::metadata(self.0.join(name)).ok()?;
        let mtime = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        Some(m.len() ^ mtime.rotate_left(32))
    }

    fn read_cache(&mut self, key: &str) -> Option<Vec<u8>> {
        fs::read(self.0.join(".inkfall").join(key)).ok()
    }

    fn write_cache(&mut self, key: &str, data: &[u8]) {
        // Write to a temporary file, then rename: never a half-written cache.
        let dir = self.0.join(".inkfall");
        let tmp = dir.join(format!("{key}.tmp"));
        let ok = fs::create_dir_all(&dir).and_then(|_| fs::write(&tmp, data)).and_then(|_| fs::rename(&tmp, dir.join(key)));
        if let Err(e) = ok {
            eprintln!("cache {key}: {e}");
        }
    }
}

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
}

impl SimPanel {
    fn blit(&mut self, fb: &Framebuffer, invert: bool) {
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let mut level = if self.bw_only { if fb.is_ink(x, y) { 3 } else { 0 } } else { fb.level(x, y) };
                if invert {
                    level = 3 - level;
                }
                let _ = Pixel(Point::new(x as i32, y as i32), shade(level)).draw(&mut self.display);
            }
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
        Ok(())
    }
}

/// Fonts live on the card like on the device: `fonts/ui-regular`, `fonts/ui-bold`
/// and `fonts/reader`, each as a hinted bitmap font (`.ifnt`, from
/// `inkfall-fontgen`) or, failing that, a `.ttf`/`.otf` outline font.
fn load_fonts(sd: &std::path::Path) -> Result<Fonts, String> {
    let load = |name: &str| {
        let dir = sd.join("fonts");
        let path = ["ifnt", "ttf", "otf"]
            .iter()
            .map(|ext| dir.join(format!("{name}.{ext}")))
            .find(|p| p.exists())
            .ok_or_else(|| format!("no {name}.ifnt, .ttf or .otf in {}", dir.display()))?;
        // Bitmap fonts keep the file open and read each size on first use.
        let file = fs::File::open(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        Font::open(HostFile(file)).map_err(|e| format!("parsing {}: {e}", path.display()))
    };
    let optional = |name: &str| match load(name) {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.starts_with("no ") => Ok(None),
        Err(e) => Err(e),
    };
    Ok(Fonts {
        ui: load("ui-regular")?,
        ui_bold: load("ui-bold")?,
        reader: load("reader")?,
        reader_bold: optional("reader-bold")?,
        reader_italic: optional("reader-italic")?,
        reader_bold_italic: optional("reader-bold-italic")?,
        mono: optional("mono")?,
        mono_bold: optional("mono-bold")?,
        icons: optional("icons")?,
    })
}

/// Ink level 0..=3 as a screen color, between e-paper white and ink.
fn shade(level: u8) -> Rgb888 {
    const PAPER: [u8; 3] = [0xEC, 0xE9, 0xE0];
    const INK: [u8; 3] = [0x22, 0x22, 0x22];
    let mix = |p: u8, i: u8| (p as i32 + (i as i32 - p as i32) * level as i32 / 3) as u8;
    Rgb888::new(mix(PAPER[0], INK[0]), mix(PAPER[1], INK[1]), mix(PAPER[2], INK[2]))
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
        _ => match s.strip_prefix("tap:").and_then(|r| r.split_once(':')) {
            Some((x, y)) => Event::Tap {
                x: x.parse().map_err(|_| format!("bad tap x in {s}"))?,
                y: y.parse().map_err(|_| format!("bad tap y in {s}"))?,
            },
            None => return Err(format!("unknown key {s:?} (prev|next|power|home|sleep|tap:X:Y)")),
        },
    })
}

fn map_key(k: Keycode) -> Option<Event> {
    Some(match k {
        Keycode::Left | Keycode::A => Event::Prev,
        Keycode::Right | Keycode::D | Keycode::Space => Event::Next,
        Keycode::Return | Keycode::P => Event::Power,
        Keycode::H | Keycode::Backspace => Event::Home,
        Keycode::S => Event::Sleep,
        _ => return None,
    })
}

fn main() -> ExitCode {
    let mut sd = PathBuf::from("sdcard");
    let mut keys: Option<Vec<Event>> = None;
    let mut shot: Option<PathBuf> = None;
    let mut bw_only = false;
    // Headless: simulated seconds between keys (else the real clock).
    let mut turn_secs: Option<u64> = None;
    // The desktop has no battery of its own: show this charge.
    let mut battery: u8 = 92;
    // Screens script to load and watch (window mode defaults to the repo's).
    let mut ui_path: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let r: Result<(), String> = (|| {
            match a.as_str() {
                "--sd" => sd = args.next().ok_or("--sd needs a path")?.into(),
                "--bw" => bw_only = true,
                "--battery" => battery = args.next().and_then(|s| s.parse().ok()).ok_or("--battery needs a percent")?,
                "--turn-secs" => turn_secs = Some(args.next().and_then(|s| s.parse().ok()).ok_or("--turn-secs needs a number")?),
                "--shot" => shot = Some(args.next().ok_or("--shot needs a path")?.into()),
                "--ui" => ui_path = Some(args.next().ok_or("--ui needs a path")?.into()),
                "--keys" => {
                    let list = args.next().ok_or("--keys needs a list")?;
                    keys = Some(list.split(',').filter(|s| !s.is_empty()).map(parse_key).collect::<Result<_, _>>()?);
                }
                "-h" | "--help" => {
                    println!("usage: inkfall-sim [--sd DIR] [--keys k1,k2,...] [--turn-secs N] [--battery PCT] [--ui FILE] [--shot out.png] [--bw]");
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
    let mut app = App::new(DirStorage(sd), fonts);
    app.set_battery(battery);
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
    let mut fb = Box::new(Framebuffer::new());
    let mut spare = Box::new(Framebuffer::new());
    let mut panel = SimPanel {
        display: SimulatorDisplay::new(Size::new(WIDTH, HEIGHT)),
        window: (!headless).then(|| Window::new("Inkfall — X4 Pro simulator", &output_settings())),
        bw_only,
        full: 0,
        fast: 0,
        dirty: true,
    };

    app.render(&mut fb);
    let _ = panel.present(&fb, RefreshMode::Full);

    // A turn shows the page drawn ahead if there is one (a pointer swap),
    // else renders. Then, as the device would while the panel refreshes,
    // the next page is drawn ahead.
    let step = |app: &mut App<DirStorage>, fb: &mut Box<Framebuffer>, spare: &mut Box<Framebuffer>, panel: &mut SimPanel, ev: Event| {
        if let Some(mode) = app.handle(ev) {
            let t = Instant::now();
            let how = if app.prepared() {
                std::mem::swap(fb, spare);
                "drawn ahead"
            } else {
                app.render(fb);
                "rendered"
            };
            let shown = t.elapsed();
            let _ = panel.present(fb, mode);
            let t = Instant::now();
            app.tick(); // e.g. lay out the next document, if near the end of this one
            let ahead = app.draw_ahead(spare);
            eprintln!("{ev:?} -> {mode:?} refresh ({how} in {shown:?}; next page {} in {:?})", if ahead { "drawn" } else { "not drawn" }, t.elapsed());
        }
    };

    if headless {
        // Finish background work first, so screenshots don't depend on timing.
        let t = Instant::now();
        let busy = app.busy();
        while app.busy() {
            app.tick();
        }
        if busy {
            eprintln!("page counts built in {:?}", t.elapsed());
        }
        for (i, ev) in keys.unwrap_or_default().into_iter().enumerate() {
            app.set_time(match turn_secs {
                Some(s) => i as u64 * s * 1000,
                None => clock.elapsed().as_millis() as u64,
            });
            step(&mut app, &mut fb, &mut spare, &mut panel, ev);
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
    // sleeps, as the device will (it waits on its buttons instead).
    let mut shown_at = Instant::now();
    let mut checked_ui = Instant::now();
    loop {
        let window = panel.window.as_mut().expect("window mode");
        if panel.dirty || shown_at.elapsed() >= Duration::from_secs(1) {
            window.update(&panel.display);
            panel.dirty = false;
            shown_at = Instant::now();
        }
        let events: Vec<_> = window.events().collect();
        for e in events {
            let ev = match e {
                SimulatorEvent::Quit
                | SimulatorEvent::KeyDown { keycode: Keycode::Escape | Keycode::Q, .. } => {
                    eprintln!("refreshes: {} full, {} fast", panel.full, panel.fast);
                    return ExitCode::SUCCESS;
                }
                SimulatorEvent::KeyDown { keycode, repeat: false, .. } => map_key(keycode),
                SimulatorEvent::MouseButtonUp { point, .. } if point.x >= 0 && point.y >= 0 => {
                    Some(Event::Tap { x: point.x as u16, y: point.y as u16 })
                }
                _ => None,
            };
            if let Some(ev) = ev {
                app.set_time(clock.elapsed().as_millis() as u64);
                step(&mut app, &mut fb, &mut spare, &mut panel, ev);
            }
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
            app.render(&mut fb);
            let _ = panel.present(&fb, RefreshMode::Fast);
        }
        // Idle: background work in small slices, so input stays responsive.
        if app.busy() {
            let t = Instant::now();
            while app.busy() && t.elapsed() < Duration::from_millis(30) {
                if let Some(mode) = app.tick() {
                    app.render(&mut fb);
                    let _ = panel.present(&fb, mode);
                }
            }
        } else {
            app.draw_ahead(&mut spare);
            thread::sleep(Duration::from_millis(30));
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
