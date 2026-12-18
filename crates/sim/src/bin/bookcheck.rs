//! Reads every EPUB in a folder the way the device would, and reports what
//! breaks, what's slow and what's big: a stress run before flashing.
//!
//!   cargo run --release -p inkfall-sim --bin bookcheck -- testbooks
//!   cargo run --release -p inkfall-sim --bin bookcheck -- testbooks --report report.md
//!   cargo run --release -p inkfall-sim --bin bookcheck -- testbooks --only gibbon
//!
//! For each book, with the fonts from `sdcard/fonts` (or `--fonts DIR`):
//!
//! - The app opens it (detail page, then the book), counts its pages in the
//!   background the way it would on the device (slice by slice), then turns
//!   every page with Next, drawing ahead as the device does. Each turn is
//!   timed; pages with no ink at all are counted.
//! - Every link in every document is followed: notes, jumps, and links
//!   that lead nowhere.
//! - Every image is decoded at the size a page shows it.
//!
//! First, the whole folder as one library: scanned once to build the
//! caches, then again from them as at boot, for what the library holds in
//! memory and what boot reads from the card.
//!
//! Memory is the heap's peak while the book was open, over what was in use
//! before. Times are this machine's: the device is many times slower, so
//! they're for comparing books, and for finding the slow parts.
//!
//! A panic in one book is reported and the run goes on.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::RefCell,
    collections::HashMap,
    fs,
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use inkfall_core::{
    app::App,
    display::{Framebuffer, HEIGHT, WIDTH},
    image::{DECODE_BUDGET, Depth, Gray, decode_cost},
    library,
    input::Event,
    reader::{EpubReader, HEAVY_AHEAD, LinkTarget, PageBox, PageCounts, Position},
    storage::Storage,
    hyphen::Hyphenator,
    typeset::{Faces, NORMAL_LEADING},
};
use inkfall_epub::{Book, content::Kind};

/// The app's faces: fonts and English hyphenation (whose per-word cache
/// is part of a layout's memory).
struct AppFaces(inkfall_core::app::Fonts, Hyphenator);

impl Faces for AppFaces {
    fn face(&self, style: inkfall_epub::content::Style) -> &inkfall_core::font::Font {
        self.0.face(style)
    }
    fn hyphenator(&self) -> Option<&Hyphenator> {
        Some(&self.1)
    }
}

#[path = "../host.rs"]
mod host;
use host::{DirStorage, HostFile, load_fonts};

// ---------------------------------------------------------------------------
// Heap accounting: the current size and the peak since the last reset.

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(n: usize) {
    let now = CURRENT.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            grew(l.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        CURRENT.fetch_sub(l.size(), Ordering::Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            if new > l.size() {
                grew(new - l.size());
            } else {
                CURRENT.fetch_sub(l.size() - new, Ordering::Relaxed);
            }
        }
        q
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// Start measuring a peak from now; returns the heap in use.
fn reset_peak() -> usize {
    let now = CURRENT.load(Ordering::Relaxed);
    PEAK.store(now, Ordering::Relaxed);
    now
}

fn peak_over(base: usize) -> usize {
    PEAK.load(Ordering::Relaxed).saturating_sub(base)
}

// ---------------------------------------------------------------------------
// A card with one book on it, and its cache in memory (so every run counts
// pages from scratch, and nothing is written next to the books).

struct OneBook {
    dir: DirStorage,
    name: String,
    cache: HashMap<String, Vec<u8>>,
}

impl Storage for OneBook {
    type File = HostFile;
    fn list_books(&mut self) -> Vec<String> {
        vec![self.name.clone()]
    }
    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        self.dir.read(name)
    }
    fn open(&mut self, name: &str) -> Option<HostFile> {
        self.dir.open(name)
    }
    fn stamp(&mut self, name: &str) -> Option<u64> {
        self.dir.stamp(name)
    }
    fn read_cache(&mut self, key: &str) -> Option<Vec<u8>> {
        self.cache.get(key).cloned()
    }
    fn write_cache(&mut self, key: &str, data: &[u8]) {
        self.cache.insert(key.to_owned(), data.to_vec());
    }
}

// ---------------------------------------------------------------------------
// The folder as one library, its cache in memory; counts what's read from it.

struct Shelf {
    dir: DirStorage,
    names: Vec<String>,
    cache: HashMap<String, Vec<u8>>,
    read: usize,
}

impl Storage for Shelf {
    type File = HostFile;
    fn list_books(&mut self) -> Vec<String> {
        self.names.clone()
    }
    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        self.dir.read(name)
    }
    fn open(&mut self, name: &str) -> Option<HostFile> {
        self.dir.open(name)
    }
    fn stamp(&mut self, name: &str) -> Option<u64> {
        self.dir.stamp(name)
    }
    fn read_cache(&mut self, key: &str) -> Option<Vec<u8>> {
        let data = self.cache.get(key).cloned();
        self.read += data.as_ref().map_or(0, Vec::len);
        data
    }
    fn write_cache(&mut self, key: &str, data: &[u8]) {
        self.cache.insert(key.to_owned(), data.to_vec());
    }
}

/// The library's scan, cold (reading every book) and from its caches.
struct LibraryReport {
    books: usize,
    cold: Duration,
    cached: Duration,
    /// Heap the scanned library holds, at each image depth.
    held: [usize; 2],
    /// Bytes read from the cache at boot.
    boot_read: usize,
    /// Bytes the covers' cache files take on the card.
    cover_files: usize,
}

fn check_library(dir: &Path, names: &[String]) -> LibraryReport {
    let mut shelf = Shelf { dir: DirStorage(dir.to_path_buf()), names: names.to_vec(), cache: HashMap::new(), read: 0 };
    let t = Instant::now();
    drop(library::scan(&mut shelf, Depth::Bw));
    let cold = t.elapsed();
    let mut held = [0; 2];
    let mut cached = Duration::ZERO;
    let mut boot_read = 0;
    for (i, depth) in [Depth::Bw, Depth::Gray].into_iter().enumerate() {
        shelf.read = 0;
        let before = CURRENT.load(Ordering::Relaxed);
        let t = Instant::now();
        let books = library::scan(&mut shelf, depth);
        if i == 0 {
            (cached, boot_read) = (t.elapsed(), shelf.read);
        }
        held[i] = CURRENT.load(Ordering::Relaxed).saturating_sub(before);
        drop(books);
    }
    let cover_files = shelf.cache.iter().filter(|(k, _)| k.ends_with(".cover")).map(|(_, v)| v.len()).sum();
    LibraryReport { books: names.len(), cold, cached, held, boot_read, cover_files }
}

// ---------------------------------------------------------------------------
// What's found in one book.

#[derive(Default)]
struct Report {
    name: String,
    size: u64,
    panic: Option<String>,
    /// Problems worth a look, in words.
    problems: Vec<String>,
    // Opening.
    documents: usize,
    open_detail: Duration,
    open_book: Duration,
    // Page counts, in the background.
    counting: Duration,
    slowest_slice: Duration,
    // Reading.
    pages: usize,
    turn_total: Duration,
    slowest_turn: Duration,
    slowest_turn_at: usize,
    turns_over: usize,
    drawn_ahead: usize,
    blank_pages: Vec<usize>,
    // Layout of single documents (the biggest cost on the device).
    biggest_doc_blocks: usize,
    slowest_parse: Duration,
    // Links.
    links: usize,
    notes: usize,
    jumps: usize,
    dead_links: usize,
    slowest_follow: Duration,
    // Images.
    images: usize,
    images_failed: Vec<String>,
    slowest_image: Duration,
    // Memory: while reading (the app), and while checking links and images.
    peak_heap: usize,
    peak_checking: usize,
    /// The biggest document, uncompressed (it's held whole while parsed).
    biggest_doc: usize,
    /// Heap over the start, and its peak, after each stage of reading:
    /// app made, detail page, page counts, book opened, every page turned.
    stages: Vec<(&'static str, usize, usize)>,
    /// Opening the biggest document in the reader: the peak while it's
    /// parsed and laid out, and what stays held while it's read.
    doc_peak: usize,
    doc_held: usize,
    /// The document that peaks highest when counted: (spine, peak).
    worst_count: (usize, usize),
    /// The worst that can line up: the app with the book open, the biggest
    /// chapter held twice (showing, and the next laid out ahead), and the
    /// costliest document being counted in the background meanwhile (unless
    /// two such chapters are over [`HEAVY_AHEAD`]: then counting waits).
    worst_case: usize,
}

/// A host turn over this is worth reporting (the device is much slower).
const SLOW_TURN: Duration = Duration::from_millis(40);
/// A background slice over this would make the device feel stuck.
const SLOW_SLICE: Duration = Duration::from_millis(150);
/// Heap over this while reading is worth a look (the device has 8 MB).
const BIG_HEAP: usize = 4 << 20;
/// The worst case over this leaves too little of the 8 MB for safety
/// (a fragmented heap can't always find room for a big list).
const WORST_HEAP: usize = 5 << 20;
/// Pages turned at most (a runaway stops here).
const MAX_PAGES: usize = 60_000;

fn check(dir: &Path, fonts_dir: &Path, name: &str, report: &mut Report) {
    report.size = fs::metadata(dir.join(name)).map_or(0, |m| m.len());
    let base = reset_peak();

    // The app: detail page, the book, its page counts, every page.
    {
        let fonts = load_fonts(fonts_dir).expect("fonts");
        let storage = OneBook { dir: DirStorage(dir.to_path_buf()), name: name.to_owned(), cache: HashMap::new() };
        let mut app = App::new(storage, fonts);
        let mut fb = Box::new(Framebuffer::new());
        let mut spare = Box::new(Framebuffer::new());
        let mut clock = 0u64;
        let stage = |r: &mut Report, name| {
            let now = CURRENT.load(Ordering::Relaxed).saturating_sub(base);
            r.stages.push((name, now, peak_over(base)));
        };
        stage(report, "app");

        let t = Instant::now();
        app.handle(Event::Power); // detail
        app.render(&mut fb);
        report.open_detail = t.elapsed();
        stage(report, "detail");

        // Counting starts with the detail page; the device does it in slices
        // between events.
        let t = Instant::now();
        while app.busy() {
            let s = Instant::now();
            app.tick();
            report.slowest_slice = report.slowest_slice.max(s.elapsed());
        }
        report.counting = t.elapsed();
        stage(report, "counted");

        let t = Instant::now();
        if app.handle(Event::Power).is_none() {
            report.problems.push("doesn't open".into());
            report.peak_heap = peak_over(base);
            return;
        }
        app.render(&mut fb);
        report.open_book = t.elapsed();
        app.draw_ahead(&mut spare);
        stage(report, "opened");

        let mut idle = 0;
        while report.pages < MAX_PAGES {
            clock += 30_000;
            app.set_time(clock);
            let t = Instant::now();
            let Some(_) = app.handle(Event::Next) else {
                idle += 1;
                if idle >= 2 {
                    break;
                }
                continue;
            };
            idle = 0;
            if app.prepared() {
                std::mem::swap(&mut fb, &mut spare);
                report.drawn_ahead += 1;
            } else {
                app.render(&mut fb);
            }
            // What the device does while the panel refreshes.
            app.tick();
            app.draw_ahead(&mut spare);
            let took = t.elapsed();
            report.pages += 1;
            report.turn_total += took;
            if took > report.slowest_turn {
                report.slowest_turn = took;
                report.slowest_turn_at = report.pages + 1;
            }
            if took > SLOW_TURN {
                report.turns_over += 1;
            }
            if blank(&fb) {
                report.blank_pages.push(report.pages + 1);
            }
        }
        if report.pages >= MAX_PAGES {
            report.problems.push(format!("still turning after {MAX_PAGES} pages"));
        }
        stage(report, "read");
        report.peak_heap = peak_over(base);
    }
    let base = reset_peak();

    // Documents, links and images, through the reader directly.
    // The fonts and hyphenation, as the app lays text out.
    let fonts = AppFaces(load_fonts(fonts_dir).expect("fonts"), Hyphenator::english());
    let Ok(file) = fs::File::open(dir.join(name)) else { return };
    let mut book = match Book::open(HostFile(file)) {
        Ok(b) => b,
        Err(e) => {
            report.problems.push(format!("won't open: {e:?}"));
            return;
        }
    };
    report.documents = book.spine_len();
    let mut images: Vec<String> = Vec::new();
    let sizes = book.spine_sizes();
    let biggest = (0..sizes.len()).max_by_key(|&i| sizes[i]).unwrap_or(0);
    for (s, size) in sizes.into_iter().enumerate() {
        report.biggest_doc = report.biggest_doc.max(size as usize);
        let t = Instant::now();
        match book.chapter(s) {
            Ok(ch) => {
                report.slowest_parse = report.slowest_parse.max(t.elapsed());
                report.biggest_doc_blocks = report.biggest_doc_blocks.max(ch.blocks.len());
                let block_images = ch.blocks.iter().filter_map(|b| if let Kind::Image(p) = &b.kind { Some(p) } else { None });
                for p in block_images.chain(ch.inline_images.iter().map(|i| &i.path)) {
                    if !images.contains(p) {
                        images.push(p.clone());
                    }
                }
            }
            Err(e) => report.problems.push(format!("document {s} won't parse: {e:?}")),
        }
    }
    // Counting, a document at a time, as the app does in the background.
    {
        let pbox = PageBox { left: 28, top: 30, width: WIDTH as i32 - 56, height: HEIGHT as i32 - 94, px: 24, leading: NORMAL_LEADING, images: inkfall_core::image::Depth::Bw };
        let mut counts = PageCounts::default();
        while !counts.done(&book) {
            let spine = counts.docs.len();
            let start = reset_peak();
            counts.add_document(&mut book, &fonts, pbox);
            let peak = peak_over(start);
            if peak > report.worst_count.1 {
                report.worst_count = (spine, peak);
            }
        }
    }
    // Images at the size the page gives them (the text column).
    for p in &images {
        report.images += 1;
        let t = Instant::now();
        let why = match book.read(p) {
            Err(_) => Some("missing".to_owned()),
            Ok(bytes) => match Gray::size(&bytes) {
                None if bytes.starts_with(b"<") || bytes.windows(4).take(256).any(|w| w == b"<svg") => Some("unreadable SVG".into()),
                None => Some("unknown format".into()),
                Some((w, h)) => {
                    let scale = (424.0 / w as f32).min(700.0 / h as f32).min(1.0);
                    let shown = Gray::decode_resized(&bytes, ((w as f32 * scale) as u32).max(1), ((h as f32 * scale) as u32).max(1));
                    match (shown, decode_cost(&bytes)) {
                        (Some(_), _) => None,
                        (None, Some(c)) if c > DECODE_BUDGET => Some(format!("{w}x{h}, needs {} to decode", mb(c))),
                        (None, _) => Some(format!("{w}x{h}, doesn't decode")),
                    }
                }
            },
        };
        report.slowest_image = report.slowest_image.max(t.elapsed());
        if let Some(why) = why {
            report.images_failed.push(format!("{} ({why})", p.rsplit('/').next().unwrap_or(p)));
        }
    }
    // Links: every one, from every document.
    let pbox = PageBox { left: 28, top: 30, width: WIDTH as i32 - 56, height: HEIGHT as i32 - 94, px: 24, leading: NORMAL_LEADING, images: inkfall_core::image::Depth::Bw };
    let mut reader = EpubReader::open(book, Position::default(), &fonts, pbox);
    // A small document first, then the biggest from it.
    reader.go_to(Position::block((biggest + 1) % report.documents.max(1), 0), &fonts);
    let before = CURRENT.load(Ordering::Relaxed);
    let start = reset_peak();
    reader.go_to(Position::block(biggest, 0), &fonts);
    report.doc_peak = peak_over(start);
    report.doc_held = CURRENT.load(Ordering::Relaxed).saturating_sub(before);
    let spines = report.documents;
    for s in 0..spines {
        reader.go_to(Position::block(s, 0), &fonts);
        for i in 0..reader.link_count() {
            report.links += 1;
            let t = Instant::now();
            match reader.follow(i) {
                Some(LinkTarget::Note { .. }) => report.notes += 1,
                Some(LinkTarget::Jump(_)) => report.jumps += 1,
                None => report.dead_links += 1,
            }
            report.slowest_follow = report.slowest_follow.max(t.elapsed());
        }
    }
    report.peak_checking = peak_over(base);

    // What's worth a look.
    if report.slowest_slice > SLOW_SLICE {
        report.problems.push(format!("a background slice took {:?} (the device would stall)", report.slowest_slice));
    }
    if report.turns_over > 0 {
        report.problems.push(format!("{} page turns over {SLOW_TURN:?}, slowest {:?} at page {}", report.turns_over, report.slowest_turn, report.slowest_turn_at));
    }
    if !report.blank_pages.is_empty() {
        let shown: Vec<String> = report.blank_pages.iter().take(8).map(usize::to_string).collect();
        report.problems.push(format!("{} blank pages ({}{})", report.blank_pages.len(), shown.join(", "), if report.blank_pages.len() > 8 { ", …" } else { "" }));
    }
    if !report.images_failed.is_empty() {
        report.problems.push(format!("{} of {} images don't show: {}{}", report.images_failed.len(), report.images, report.images_failed.iter().take(4).cloned().collect::<Vec<_>>().join("; "), if report.images_failed.len() > 4 { "; …" } else { "" }));
    }
    if report.dead_links > 0 {
        report.problems.push(format!("{} of {} links lead nowhere", report.dead_links, report.links));
    }
    let open = report.stages.iter().find(|s| s.0 == "opened").map_or(0, |s| s.1);
    let (two, count) = (2 * report.doc_held, report.worst_count.1);
    report.worst_case = open + if two > HEAVY_AHEAD { two.max(report.doc_held + count) } else { two + count };
    if report.worst_case > WORST_HEAP {
        report.problems.push(format!(
            "worst case {}: the app with the book open {}, the biggest chapter held twice ({} each), counting document {} ({})",
            mb(report.worst_case),
            mb(open),
            mb(report.doc_held),
            report.worst_count.0,
            mb(count)
        ));
    }
    if report.peak_heap > BIG_HEAP {
        let stages: Vec<String> = report.stages.iter().map(|(n, now, peak)| format!("{n} {} (peak {})", mb(*now), mb(*peak))).collect();
        report.problems.push(format!(
            "heap peaked at {} while reading; biggest document {}, which peaks at {} to open and holds {}; counting peaks at {} (document {}); by stage: {}",
            mb(report.peak_heap),
            mb(report.biggest_doc),
            mb(report.doc_peak),
            mb(report.doc_held),
            mb(report.worst_count.1),
            report.worst_count.0,
            stages.join(", ")
        ));
    }
    if report.slowest_follow > Duration::from_millis(20) {
        report.problems.push(format!("following a link took {:?}", report.slowest_follow));
    }
}

/// No ink in the text area (the footer aside).
fn blank(fb: &Framebuffer) -> bool {
    for y in (30..HEIGHT - 70).step_by(3) {
        for x in (0..WIDTH).step_by(2) {
            if fb.is_ink(x, y) {
                return false;
            }
        }
    }
    true
}

fn mb(n: usize) -> String {
    format!("{:.2} MB", n as f64 / (1 << 20) as f64)
}

fn ms(d: Duration) -> String {
    format!("{:.1}", d.as_secs_f64() * 1000.0)
}

thread_local! {
    static PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn main() -> ExitCode {
    let mut dir: Option<PathBuf> = None;
    let mut fonts_dir = PathBuf::from("sdcard");
    let mut report_path: Option<PathBuf> = None;
    let mut only: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--fonts" => fonts_dir = args.next().expect("--fonts needs a folder").into(),
            "--report" => report_path = Some(args.next().expect("--report needs a path").into()),
            "--only" => only = Some(args.next().expect("--only needs a name").to_lowercase()),
            "-h" | "--help" => {
                println!("usage: bookcheck DIR [--fonts CARD_DIR] [--report out.md] [--only NAME_PART]");
                return ExitCode::SUCCESS;
            }
            _ => dir = Some(a.into()),
        }
    }
    let Some(dir) = dir else {
        eprintln!("bookcheck: which folder of books?");
        return ExitCode::FAILURE;
    };
    let before = CURRENT.load(Ordering::Relaxed);
    let fonts_heap = match load_fonts(&fonts_dir) {
        Ok(f) => {
            let n = CURRENT.load(Ordering::Relaxed) - before;
            drop(f);
            n
        }
        Err(e) => {
            eprintln!("bookcheck: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut names: Vec<String> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.to_lowercase().ends_with(".epub"))
        .collect();
    names.sort();
    // The library is every book; `--only` picks the ones checked one by one.
    let all = names.clone();
    names.retain(|n| only.as_ref().is_none_or(|o| n.to_lowercase().contains(o.as_str())));
    if names.is_empty() {
        eprintln!("bookcheck: no EPUBs in {}", dir.display());
        return ExitCode::FAILURE;
    }

    // Panics are caught per book; keep their message for the report.
    panic::set_hook(Box::new(|info| {
        let msg = match (info.payload().downcast_ref::<&str>(), info.payload().downcast_ref::<String>()) {
            (Some(s), _) => s.to_string(),
            (_, Some(s)) => s.clone(),
            _ => "panic".into(),
        };
        let at = info.location().map(|l| format!(" at {}:{}", l.file(), l.line())).unwrap_or_default();
        PANIC.with(|p| *p.borrow_mut() = Some(format!("{msg}{at}")));
    }));
    inkfall_core::lua::set_output(|_, _| {});

    eprint!("library of {} books … ", all.len());
    let lib = check_library(&dir, &all);
    eprintln!("{:.1} s", (lib.cold + lib.cached).as_secs_f64());

    let mut reports = Vec::new();
    for (i, name) in names.iter().enumerate() {
        eprint!("[{}/{}] {name} … ", i + 1, names.len());
        let t = Instant::now();
        let mut r = Report { name: name.clone(), ..Report::default() };
        if panic::catch_unwind(AssertUnwindSafe(|| check(&dir, &fonts_dir, name, &mut r))).is_err() {
            r.panic = PANIC.with(|p| p.borrow_mut().take()).or(Some("panic".into()));
        }
        let verdict = if r.panic.is_some() {
            "PANIC"
        } else if r.problems.is_empty() {
            "ok"
        } else {
            "see below"
        };
        eprintln!("{verdict} ({:.1} s, {} pages)", t.elapsed().as_secs_f64(), r.pages);
        reports.push(r);
    }

    let text = render(&lib, &reports, fonts_heap);
    println!("{text}");
    if let Some(p) = report_path {
        if let Err(e) = fs::write(&p, &text) {
            eprintln!("bookcheck: writing {}: {e}", p.display());
        } else {
            eprintln!("wrote {}", p.display());
        }
    }
    if reports.iter().any(|r| r.panic.is_some()) { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

/// The report, in Markdown: a table of every book, then the problems, worst
/// first.
fn render(lib: &LibraryReport, reports: &[Report], fonts_heap: usize) -> String {
    let mut out = String::from("# Book check\n\n");
    out += &format!("The fonts take {} of every heap figure. The device has 8 MB of PSRAM for the heap (and 64 KB of internal RAM).\n\n", mb(fonts_heap));
    let each = |n: usize| format!("{:.1} KB", n as f64 / 1024.0 / lib.books.max(1) as f64);
    out += &format!(
        "Library of {} books: {} ms to scan cold, {} ms from the caches (boot), reading {} from them. It holds {} in black and white ({} a book), {} in grayscale ({} a book). Large covers take {} on the card, read only for the detail page.\n\n",
        lib.books,
        ms(lib.cold),
        ms(lib.cached),
        mb(lib.boot_read),
        mb(lib.held[0]),
        each(lib.held[0]),
        mb(lib.held[1]),
        each(lib.held[1]),
        mb(lib.cover_files),
    );
    out += "Times are this machine's (ms); the device is many times slower. Heap reading is the peak while the app read the book (what the device needs); heap checking is the harness's own checks of every link and image.\n\n";
    out += "| Book | MB | Docs | Pages | Open (ms) | Counting (ms) | Slowest slice | Turn avg | Turn max | Drawn ahead | Links (notes/jumps/dead) | Follow max | Images (failed) | Biggest doc | Its parse peak | It held | Heap reading | Worst case | Heap checking |\n";
    out += "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|---|---:|---:|---:|---:|---:|---:|\n";
    for r in reports {
        let avg = if r.pages > 0 { r.turn_total / r.pages as u32 } else { Duration::ZERO };
        out += &format!(
            "| {}{} | {:.1} | {} | {} | {} | {} | {} | {} | {} | {}% | {} ({}/{}/{}) | {} | {} ({}) | {} | {} | {} | {} | {} | {} |\n",
            if r.panic.is_some() { "💥 " } else { "" },
            r.name.trim_end_matches(".epub"),
            r.size as f64 / (1 << 20) as f64,
            r.documents,
            r.pages,
            ms(r.open_detail + r.open_book),
            ms(r.counting),
            ms(r.slowest_slice),
            ms(avg),
            ms(r.slowest_turn),
            r.drawn_ahead * 100 / r.pages.max(1),
            r.links,
            r.notes,
            r.jumps,
            r.dead_links,
            ms(r.slowest_follow),
            r.images,
            r.images_failed.len(),
            mb(r.biggest_doc),
            mb(r.doc_peak),
            mb(r.doc_held),
            mb(r.peak_heap),
            mb(r.worst_case),
            mb(r.peak_checking),
        );
    }
    let mut worst: Vec<&Report> = reports.iter().filter(|r| r.panic.is_some() || !r.problems.is_empty()).collect();
    worst.sort_by_key(|r| (r.panic.is_none(), std::cmp::Reverse(r.problems.len())));
    out += "\n## Problems\n\n";
    if worst.is_empty() {
        out += "None.\n";
    }
    for r in worst {
        out += &format!("### {}\n\n", r.name);
        if let Some(p) = &r.panic {
            out += &format!("- **panic**: {p}\n");
        }
        for p in &r.problems {
            out += &format!("- {p}\n");
        }
        out += "\n";
    }
    out
}
