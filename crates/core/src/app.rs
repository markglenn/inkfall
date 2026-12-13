//! The reader UI as a plain state machine: feed it events, it tells you whether
//! (and how) to repaint, then render into a framebuffer.

use alloc::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    format,
    string::String,
    vec::Vec,
};

use embedded_graphics::{
    prelude::*,
    primitives::{Line as GLine, PrimitiveStyle, Rectangle, RoundedRectangle},
    text::Baseline,
};

use crate::{
    cache,
    display::{Framebuffer, HEIGHT, INK, PAPER, RefreshMode, RefreshPolicy, WIDTH},
    font::{Font, FontStyle},
    hyphen::Hyphenator,
    icons::{self, Icon},
    image::Gray,
    input::Event,
    library::{self, BookInfo, COVER_BOX, Kind, THUMB_BOX},
    reader::{self, EpubReader, PageBox, PageCounts, Position},
    storage::Storage,
    text::{self, Layout, Line},
    typeset::Faces,
};
use inkfall_epub::{content::Style, css::Family};

/// The faces the UI uses, loaded from the SD card's `fonts/` folder. Book text
/// styles are optional: without them, bold and italic fall back to `reader`.
pub struct Fonts {
    pub ui: Font,
    pub ui_bold: Font,
    pub reader: Font,
    pub reader_bold: Option<Font>,
    pub reader_italic: Option<Font>,
    pub reader_bold_italic: Option<Font>,
    /// Code. Without it, code falls back to the book text faces.
    pub mono: Option<Font>,
    pub mono_bold: Option<Font>,
    /// Interface icons (Lucide). Without them, icons are left out.
    pub icons: Option<Font>,
}

impl Faces for Fonts {
    /// Book text font for a style, falling back to the nearest one available.
    fn face(&self, s: Style) -> &Font {
        match s.family {
            // Monospace has no italic here: code in italics stays upright.
            Family::Mono if self.mono.is_some() => {
                return if s.bold { self.mono_bold.as_ref().or(self.mono.as_ref()) } else { self.mono.as_ref() }.expect("checked");
            }
            // Sans-serif text (sidebars, notes) uses the interface faces.
            Family::Sans => return if s.bold { &self.ui_bold } else { &self.ui },
            _ => {}
        }
        let (b, i) = (self.reader_bold.as_ref(), self.reader_italic.as_ref());
        let pick = match (s.bold, s.italic) {
            (true, true) => self.reader_bold_italic.as_ref().or(b).or(i),
            (true, false) => b,
            (false, true) => i,
            (false, false) => None,
        };
        pick.unwrap_or(&self.reader)
    }
}

/// Fonts plus the hyphenator: everything book typesetting needs.
struct Typeset<'a> {
    fonts: &'a Fonts,
    hyph: &'a Hyphenator,
}

impl Faces for Typeset<'_> {
    fn face(&self, s: Style) -> &Font {
        self.fonts.face(s)
    }
    fn hyphenator(&self) -> Option<&Hyphenator> {
        Some(self.hyph)
    }
}

// Library screen geometry: header, tabs, list, bottom bar.
const SIDE: i32 = 24;
const TABS_TOP: i32 = 76;
const TABS_H: i32 = 44;
const LIST_TOP: i32 = TABS_TOP + TABS_H + 14;
const NAV_H: i32 = 104;
const ROW_H: i32 = 112;
const ROWS_PER_PAGE: usize = ((HEIGHT as i32 - NAV_H - LIST_TOP) / ROW_H) as usize;
const THUMB_X: i32 = SIDE + 8;
const TEXT_X: i32 = THUMB_X + THUMB_BOX.0 as i32 + 18;

/// The library's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    /// Every book.
    Library,
    /// Started and not finished.
    Reading,
    Favorites,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Library, Tab::Reading, Tab::Favorites];

    fn label(self) -> &'static str {
        match self {
            Tab::Library => "Library",
            Tab::Reading => "Reading",
            Tab::Favorites => "Favorites",
        }
    }

    fn next(self) -> Self {
        match self {
            Tab::Library => Tab::Reading,
            Tab::Reading => Tab::Favorites,
            Tab::Favorites => Tab::Library,
        }
    }
}

/// Horizontal extent of tab `k`: thirds of the width inside the margins.
fn tab_span(k: usize) -> (i32, i32) {
    let w = (WIDTH as i32 - 2 * SIDE) / Tab::ALL.len() as i32;
    (SIDE + w * k as i32, SIDE + w * (k as i32 + 1))
}

// Detail screen geometry.
const BACK_H: i32 = 64;
const BUTTON_H: i32 = 60;
const BUTTON_TOP: i32 = HEIGHT as i32 - BUTTON_H - 36;

// Reader geometry.
const READER_PX: u16 = 24;
const READER_LEADING: i32 = 35; // baseline-to-baseline, ~1.45 em
const READER_SIDE: i32 = 28;
const READER_TOP: i32 = 30;
const FOOTER_H: i32 = 64;

const READER_WIDTH: i32 = WIDTH as i32 - 2 * READER_SIDE;
pub const ROWS: usize = ((HEIGHT as i32 - READER_TOP - FOOTER_H) / READER_LEADING) as usize;

/// Text page box for EPUBs: the same margins as plain text.
const EPUB_BOX: PageBox =
    PageBox { left: READER_SIDE, top: READER_TOP, width: READER_WIDTH, height: HEIGHT as i32 - READER_TOP - FOOTER_H, px: READER_PX };

enum Screen<F> {
    Library { selected: usize },
    Detail { book: usize },
    Reader { book: usize, body: String, lines: Vec<Line>, page: usize },
    Epub { book: usize, reader: alloc::boxed::Box<EpubReader<F>> },
}

/// Bump whenever typesetting changes what lands on a page: it invalidates
/// every cached page count.
const LAYOUT_VERSION: u64 = 5;

/// The background job building a book's page counts, one document per tick.
struct Job<F> {
    book: usize,
    stamp: Option<u64>,
    epub: inkfall_epub::Book<F>,
    counts: PageCounts,
}

/// Where a reader left a book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spot {
    Page(usize),
    Epub(Position),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Progress {
    spot: Spot,
    percent: u8,
    /// (page, total pages), when page counts were known.
    page: Option<(usize, usize)>,
}

impl Progress {
    const MAGIC: &[u8; 4] = b"IKRD";

    fn encode(&self) -> Vec<u8> {
        let mut w = cache::Writer::state(Self::MAGIC);
        match self.spot {
            Spot::Page(p) => {
                w.u8(0);
                w.u32(p as u32);
            }
            Spot::Epub(p) => {
                w.u8(1);
                w.u32(p.spine as u32);
                w.u32(p.block as u32);
            }
        }
        w.u8(self.percent);
        let (n, t) = self.page.unwrap_or((0, 0));
        w.u32(n as u32);
        w.u32(t as u32);
        w.0
    }

    fn decode(data: &[u8]) -> Option<Self> {
        let mut r = cache::Reader::state(data, Self::MAGIC)?;
        let spot = match r.u8()? {
            0 => Spot::Page(r.u32()? as usize),
            1 => Spot::Epub(Position { spine: r.u32()? as usize, block: r.u32()? as usize }),
            _ => return None,
        };
        let percent = r.u8()?.min(100);
        let (n, t) = (r.u32()? as usize, r.u32()? as usize);
        r.done().then_some(Self { spot, percent, page: (t > 0).then_some((n, t)) })
    }
}

/// Reading speed, measured from page turns: smoothed time per page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Speed {
    ms_per_page: u32,
    samples: u32,
}

impl Speed {
    const MAGIC: &[u8; 4] = b"IKSP";
    const FILE: &str = "speed";
    /// Turns faster than this are skimming; slower, the reader stepped away.
    const SAMPLE: core::ops::RangeInclusive<u64> = 2_000..=600_000;
    /// Samples before an estimate is shown.
    const SHOWN_AFTER: u32 = 5;

    /// One page read in `ms`. The first samples are averaged; after that,
    /// each counts a fifth, so the estimate follows the current book.
    fn sample(&mut self, ms: u64) {
        if !Self::SAMPLE.contains(&ms) {
            return;
        }
        let n = (self.samples as u64 + 1).min(5);
        self.ms_per_page = ((self.ms_per_page as u64 * (n - 1) + ms) / n) as u32;
        self.samples = self.samples.saturating_add(1);
    }

    /// "1h 17m left" for `pages` more pages, once there's enough to go on.
    fn time_left(&self, pages: usize) -> Option<String> {
        if self.samples < Self::SHOWN_AFTER || pages == 0 {
            return None;
        }
        let min = (pages as u64 * self.ms_per_page as u64).div_ceil(60_000);
        Some(match (min / 60, min % 60) {
            (0, m) => format!("{m}m left"),
            (h, 0) => format!("{h}h left"),
            (h, m) => format!("{h}h {m}m left"),
        })
    }

    fn encode(&self) -> Vec<u8> {
        let mut w = cache::Writer::state(Self::MAGIC);
        w.u32(self.ms_per_page);
        w.u32(self.samples);
        w.0
    }

    fn decode(data: &[u8]) -> Option<Self> {
        let mut r = cache::Reader::state(data, Self::MAGIC)?;
        let s = Self { ms_per_page: r.u32()?, samples: r.u32()? };
        r.done().then_some(s)
    }
}

pub struct App<S: Storage> {
    storage: S,
    fonts: Fonts,
    hyph: Hyphenator,
    books: Vec<BookInfo>,
    screen: Screen<S::File>,
    policy: RefreshPolicy,
    /// Where each book (by file) was left, for resuming and library progress.
    progress: BTreeMap<String, Progress>,
    /// Books whose progress changed since it was last written to the card.
    unsaved: BTreeSet<String>,
    speed: Speed,
    /// The speed the footer's estimate uses: caught up with `speed` when a
    /// book opens and at each new document, so between those the estimate
    /// changes only with the page (and pages drawn ahead stay right).
    shown_speed: Speed,
    /// The clock, in milliseconds (from [`set_time`](Self::set_time)).
    now: Option<u64>,
    /// When the page showing was turned to, if it was a forward turn
    /// (the next forward turn measures how long it took to read).
    turned_at: Option<u64>,
    /// Page counts, by book file (from the cache or built here).
    pages: BTreeMap<String, PageCounts>,
    /// Books still needing page counts, next first; and the one in progress.
    queue: VecDeque<usize>,
    job: Option<Job<S::File>>,
    /// Fingerprint of everything that decides page breaks.
    layout: u64,
    /// The screen `draw_ahead` drew: (book, document, page).
    ahead: Option<(usize, usize, usize)>,
    /// The library tab showing (kept while a book is open).
    tab: Tab,
    /// Battery charge in percent, if known.
    battery: Option<u8>,
}

impl<S: Storage> App<S> {
    pub fn new(mut storage: S, fonts: Fonts) -> Self {
        let books = library::scan(&mut storage);
        let layout = layout_fingerprint(&fonts);
        let mut pages = BTreeMap::new();
        let mut queue = VecDeque::new();
        let mut progress = BTreeMap::new();
        for (i, b) in books.iter().enumerate() {
            if let Some(p) = storage.read_cache(&cache::key(&b.file, "read")).and_then(|d| Progress::decode(&d)) {
                progress.insert(b.file.clone(), p);
            }
            if b.kind != Kind::Epub || b.problem.is_some() {
                continue;
            }
            let cached = storage
                .stamp(&b.file)
                .and_then(|st| Some((st, storage.read_cache(&cache::key(&b.file, "pages"))?)))
                .and_then(|(st, data)| cache::read_pages(&data, st, layout));
            match cached {
                Some(c) => {
                    pages.insert(b.file.clone(), c);
                }
                None => queue.push_back(i),
            }
        }
        let speed = storage.read_cache(Speed::FILE).and_then(|d| Speed::decode(&d)).unwrap_or_default();
        Self {
            storage,
            fonts,
            hyph: Hyphenator::english(),
            books,
            screen: Screen::Library { selected: 0 },
            policy: RefreshPolicy::new(10),
            speed,
            shown_speed: speed,
            progress,
            unsaved: BTreeSet::new(),
            now: None,
            turned_at: None,
            pages,
            queue,
            job: None,
            layout,
            ahead: None,
            tab: Tab::Library,
            battery: None,
        }
    }

    /// Is background work (page counting) still pending?
    pub fn busy(&self) -> bool {
        self.job.is_some()
            || !self.queue.is_empty()
            || !self.unsaved.is_empty()
            || matches!(&self.screen, Screen::Epub { reader, .. } if reader.wants_look_ahead())
    }

    /// Draw the screen the next page turn will show into `spare`, while the
    /// panel is busy with this one. Returns false if there's nothing to draw
    /// (not reading, already drawn, or the next page isn't laid out yet).
    ///
    /// After [`handle`](Self::handle), [`prepared`](Self::prepared) says
    /// whether `spare` holds the new screen: then show it instead of rendering.
    pub fn draw_ahead(&mut self, spare: &mut Framebuffer) -> bool {
        let Screen::Epub { book, reader } = &self.screen else { return false };
        let Some(key) = reader.next_key() else { return false };
        let key = (*book, key.0, key.1);
        if self.ahead == Some(key) {
            return false;
        }
        let _ = spare.clear(PAPER);
        if !reader.render_next(spare, &self.fonts) {
            return false;
        }
        if let Some(f) = reader.next_footer() {
            self.render_footer(spare, &self.books[*book], reader, f);
        }
        self.ahead = Some(key);
        true
    }

    /// Does the buffer filled by [`draw_ahead`](Self::draw_ahead) show the
    /// current screen? (Call once after `handle`; it forgets the prediction.)
    pub fn prepared(&mut self) -> bool {
        let ahead = self.ahead.take();
        matches!(&self.screen, Screen::Epub { book, reader } if ahead == Some((*book, reader.key().0, reader.key().1)))
    }

    /// Do one small piece of background work: lay out one document of the
    /// book being counted. Call when idle. Returns a refresh if what's on
    /// screen changed (page numbers became exact).
    pub fn tick(&mut self) -> Option<RefreshMode> {
        // Save where the reader is first: one small write.
        if !self.unsaved.is_empty() {
            self.save_progress();
            return None;
        }
        // Then reading: lay out the next document before it's needed.
        if let Screen::Epub { reader, .. } = &mut self.screen
            && reader.wants_look_ahead()
        {
            reader.look_ahead(&Typeset { fonts: &self.fonts, hyph: &self.hyph });
            return None;
        }
        if self.job.is_none() {
            let i = self.queue.pop_front()?;
            let file = &self.books[i].file;
            if self.pages.contains_key(file) {
                return None;
            }
            let stamp = self.storage.stamp(file);
            let epub = self.storage.open(file).and_then(|f| inkfall_epub::Book::open(f).ok())?;
            self.job = Some(Job { book: i, stamp, epub, counts: PageCounts::default() });
        }
        let job = self.job.as_mut()?;
        let ts = Typeset { fonts: &self.fonts, hyph: &self.hyph };
        if !job.counts.done(&job.epub) {
            job.counts.add_document(&mut job.epub, &ts, EPUB_BOX);
            return None;
        }
        let job = self.job.take()?;
        let file = self.books[job.book].file.clone();
        if let Some(st) = job.stamp {
            self.storage.write_cache(&cache::key(&file, "pages"), &cache::write_pages(st, self.layout, &job.counts));
        }
        let shown = match &mut self.screen {
            Screen::Epub { book, reader } if *book == job.book => {
                reader.set_page_counts(job.counts.clone());
                self.ahead = None; // its footer had no page numbers
                true
            }
            Screen::Detail { book } => *book == job.book,
            _ => false,
        };
        self.pages.insert(file, job.counts);
        shown.then(|| self.policy.decide(RefreshMode::Fast))
    }

    /// Count this book's pages next (the reader is looking at it).
    fn prioritize(&mut self, i: usize) {
        if self.pages.contains_key(&self.books[i].file) || self.job.as_ref().is_some_and(|j| j.book == i) {
            return;
        }
        if let Some(j) = self.job.take() {
            self.queue.push_front(j.book);
        }
        self.queue.retain(|&b| b != i);
        self.queue.push_front(i);
    }

    /// Tell the app the battery's charge (percent), for the status corner.
    /// Returns a refresh if it changed what's on screen.
    pub fn set_battery(&mut self, percent: u8) -> Option<RefreshMode> {
        let p = Some(percent.min(100));
        if self.battery == p {
            return None;
        }
        self.battery = p;
        matches!(self.screen, Screen::Library { .. } | Screen::Detail { .. }).then(|| self.policy.decide(RefreshMode::Fast))
    }

    /// The books the library's current tab lists, as indices into `books`.
    fn shelf(&self) -> Vec<usize> {
        (0..self.books.len())
            .filter(|&i| match self.tab {
                Tab::Library => true,
                Tab::Reading => self.progress.get(&self.books[i].file).is_some_and(|p| p.percent < 100),
                Tab::Favorites => false,
            })
            .collect()
    }

    /// An event on the library screen, with `selected` the selected book.
    fn library_event(&mut self, ev: Event, selected: usize) -> Option<RefreshMode> {
        let shelf = self.shelf();
        let pos = shelf.iter().position(|&i| i == selected);
        let select = |p: usize| Screen::Library { selected: shelf[p] };
        match ev {
            Event::Prev | Event::Next if !shelf.is_empty() => {
                let n = shelf.len();
                let p = match (pos, ev) {
                    (None, _) => 0,
                    (Some(p), Event::Next) => (p + 1) % n,
                    (Some(p), _) => (p + n - 1) % n,
                };
                self.screen = select(p);
                Some(RefreshMode::Fast)
            }
            Event::Power => self.activate(shelf[pos?]),
            // Home steps through the tabs.
            Event::Home => self.switch_tab(self.tab.next(), selected),
            Event::Tap { x, y } => {
                let (x, y) = (x as i32, y as i32);
                if (TABS_TOP..TABS_TOP + TABS_H).contains(&y) {
                    let k = Tab::ALL.iter().enumerate().position(|(k, _)| (tab_span(k).0..tab_span(k).1).contains(&x))?;
                    return self.switch_tab(Tab::ALL[k], selected);
                }
                // Check before dividing: integer division rounds toward
                // zero, so a tap just above the list would land on row 0.
                if y < LIST_TOP || y >= HEIGHT as i32 - NAV_H {
                    return None; // the bottom bar's other screens don't exist yet
                }
                let row = ((y - LIST_TOP) / ROW_H) as usize;
                let first = pos.unwrap_or(0) / ROWS_PER_PAGE * ROWS_PER_PAGE;
                let i = *shelf.get(first + row).filter(|_| row < ROWS_PER_PAGE)?;
                self.activate(i)
            }
            _ => None,
        }
    }

    /// Show `tab`, keeping the selected book if it's listed there.
    fn switch_tab(&mut self, tab: Tab, selected: usize) -> Option<RefreshMode> {
        if tab == self.tab {
            return None;
        }
        self.tab = tab;
        let shelf = self.shelf();
        let keep = shelf.contains(&selected) || shelf.is_empty();
        self.screen = Screen::Library { selected: if keep { selected } else { shelf[0] } };
        Some(RefreshMode::Full)
    }

    /// Tell the app the time: a monotonic clock in milliseconds, before each
    /// [`handle`](Self::handle). It measures reading speed for "time left";
    /// without it there is no estimate.
    pub fn set_time(&mut self, ms: u64) {
        self.now = Some(ms);
    }

    pub fn books(&self) -> &[BookInfo] {
        &self.books
    }

    /// Apply an event. Returns the refresh to perform, or `None` if nothing changed.
    pub fn handle(&mut self, ev: Event) -> Option<RefreshMode> {
        let requested = match &mut self.screen {
            Screen::Library { selected } => {
                let s = *selected;
                self.library_event(ev, s)?
            }
            Screen::Detail { book } => {
                let b = *book;
                match ev {
                    Event::Home => self.go_library(b),
                    Event::Tap { y, .. } if (y as i32) < BACK_H => self.go_library(b),
                    Event::Power => self.open_epub(b)?,
                    Event::Tap { y, .. } if (BUTTON_TOP..BUTTON_TOP + BUTTON_H).contains(&(y as i32)) => self.open_epub(b)?,
                    _ => return None,
                }
            }
            Screen::Epub { book, reader } => {
                let forward = match ev {
                    Event::Next => true,
                    Event::Prev => false,
                    Event::Tap { x, .. } => x as u32 >= WIDTH / 3,
                    Event::Home | Event::Power => {
                        let b = *book;
                        self.note_progress();
                        self.save_progress();
                        self.storage.write_cache(Speed::FILE, &self.speed.encode());
                        self.turned_at = None;
                        let mode = self.go_detail(b);
                        return Some(self.policy.decide(mode));
                    }
                };
                let ts = Typeset { fonts: &self.fonts, hyph: &self.hyph };
                let document = reader.key().0;
                let moved = if forward { reader.next(&ts) } else { reader.prev(&ts) };
                if !moved {
                    return None;
                }
                // Reading speed: how long the page just left took to read.
                if let (true, Some(t0), Some(now)) = (forward, self.turned_at, self.now) {
                    self.speed.sample(now.saturating_sub(t0));
                }
                self.turned_at = if forward { self.now } else { None };
                // A new document: the estimate catches up. A page drawn ahead
                // showed the old one, so redraw it if the text changed.
                if reader.key().0 != document && self.shown_speed != self.speed {
                    let left = reader.footer().page.map(|(n, t)| t - n);
                    if left.and_then(|l| self.shown_speed.time_left(l)) != left.and_then(|l| self.speed.time_left(l)) {
                        self.ahead = None;
                    }
                    self.shown_speed = self.speed;
                }
                RefreshMode::Fast
            }
            Screen::Reader { book, lines, page, .. } => {
                let pages = page_count(lines.len());
                let forward = match ev {
                    Event::Next => true,
                    Event::Prev => false,
                    // Tap zones: left third back, rest forward.
                    Event::Tap { x, .. } => x as u32 >= WIDTH / 3,
                    Event::Home | Event::Power => {
                        let b = *book;
                        self.note_progress();
                        self.save_progress();
                        let mode = self.go_library(b);
                        return Some(self.policy.decide(mode));
                    }
                };
                match (forward, *page) {
                    (true, p) if p + 1 < pages => *page += 1,
                    (false, p) if p > 0 => *page -= 1,
                    _ => return None,
                }
                RefreshMode::Fast
            }
        };
        self.note_progress();
        Some(self.policy.decide(requested))
    }

    /// Where the open book is now, if one is open.
    fn current_progress(&self) -> Option<(usize, Progress)> {
        match &self.screen {
            Screen::Epub { book, reader } => Some((*book, Progress { spot: Spot::Epub(reader.position()), percent: reader.percent(), page: reader.page_number() })),
            Screen::Reader { book, lines, page, .. } => {
                let pages = page_count(lines.len());
                Some((*book, Progress { spot: Spot::Page(*page), percent: percent(*page, pages) as u8, page: Some((page + 1, pages)) }))
            }
            _ => None,
        }
    }

    /// Remember where the open book is; it's written to the card when idle
    /// (or on leaving the book).
    fn note_progress(&mut self) {
        let Some((b, p)) = self.current_progress() else { return };
        let file = &self.books[b].file;
        if self.progress.get(file) != Some(&p) {
            self.progress.insert(file.clone(), p);
            self.unsaved.insert(file.clone());
        }
    }

    /// Write every changed position to the card.
    fn save_progress(&mut self) {
        while let Some(file) = self.unsaved.pop_first() {
            if let Some(p) = self.progress.get(&file) {
                self.storage.write_cache(&cache::key(&file, "read"), &p.encode());
            }
        }
    }

    fn go_library(&mut self, selected: usize) -> RefreshMode {
        self.screen = Screen::Library { selected };
        RefreshMode::Full
    }

    fn go_detail(&mut self, book: usize) -> RefreshMode {
        self.screen = Screen::Detail { book };
        RefreshMode::Full
    }

    /// Start or continue reading an EPUB from its detail page.
    fn open_epub(&mut self, i: usize) -> Option<RefreshMode> {
        if self.books[i].problem.is_some() {
            return None;
        }
        let file = self.storage.open(&self.books[i].file)?;
        let book = inkfall_epub::Book::open(file).ok()?;
        let at = match self.progress.get(&self.books[i].file) {
            Some(Progress { spot: Spot::Epub(p), .. }) => *p,
            _ => Position::default(),
        };
        let mut reader = EpubReader::open(book, at, &Typeset { fonts: &self.fonts, hyph: &self.hyph }, EPUB_BOX);
        self.turned_at = self.now;
        self.shown_speed = self.speed;
        match self.pages.get(&self.books[i].file) {
            Some(c) => reader.set_page_counts(c.clone()),
            None => self.prioritize(i),
        }
        self.screen = Screen::Epub { book: i, reader: alloc::boxed::Box::new(reader) };
        Some(RefreshMode::Full)
    }

    /// Open the book at `i`: plain text goes straight to the reader; EPUBs show
    /// their detail page first.
    fn activate(&mut self, i: usize) -> Option<RefreshMode> {
        match self.books[i].kind {
            Kind::Epub => {
                self.prioritize(i);
                self.screen = Screen::Detail { book: i };
                Some(RefreshMode::Full)
            }
            Kind::Text => self.open_text(i),
        }
    }

    fn open_text(&mut self, i: usize) -> Option<RefreshMode> {
        let file = self.books[i].file.clone();
        let bytes = self.storage.read(&file)?;
        let body = String::from_utf8_lossy(&bytes).into_owned();
        let font = &self.fonts.reader;
        let layout = Layout { width: READER_WIDTH, indent: READER_PX as i32 * 3 / 2, space: font.measure(" ", READER_PX) };
        let lines = layout.wrap(&body, |s| font.measure(s, READER_PX));
        let saved = match self.progress.get(&file) {
            Some(Progress { spot: Spot::Page(p), .. }) => *p,
            _ => 0,
        };
        let page = saved.min(page_count(lines.len()) - 1);
        self.screen = Screen::Reader { book: i, body, lines, page };
        Some(RefreshMode::Full)
    }

    pub fn render(&self, fb: &mut Framebuffer) {
        let _ = fb.clear(PAPER);
        match &self.screen {
            Screen::Library { selected } => self.render_library(fb, *selected),
            Screen::Detail { book } => self.render_detail(fb, &self.books[*book]),
            Screen::Reader { book, body, lines, page } => self.render_reader(fb, &self.books[*book], body, lines, *page),
            Screen::Epub { book, reader } => self.render_epub(fb, &self.books[*book], reader),
        }
    }

    fn render_library(&self, fb: &mut Framebuffer, selected: usize) {
        let f = &self.fonts;
        draw_text(fb, "Inkfall", Point::new(SIDE, 16), f.ui_bold.style(40), Baseline::Top);
        self.render_battery(fb, 38);

        // Tabs: the selected one white on a black pill.
        for (k, tab) in Tab::ALL.iter().enumerate() {
            let (x0, x1) = tab_span(k);
            let cx = (x0 + x1) / 2;
            let style = if *tab == self.tab { f.ui_bold.style(24).with_color(PAPER) } else { f.ui.style(24) };
            let w = style.measure(tab.label());
            if *tab == self.tab {
                let r = Rectangle::new(Point::new(cx - w / 2 - 18, TABS_TOP), Size::new((w + 36) as u32, TABS_H as u32));
                let _ = RoundedRectangle::with_equal_corners(r, Size::new(12, 12)).into_styled(PrimitiveStyle::with_fill(INK)).draw(fb);
            }
            draw_text(fb, tab.label(), Point::new(cx - w / 2, TABS_TOP + TABS_H / 2), style, Baseline::Middle);
        }
        hline(fb, LIST_TOP - 6, 0, WIDTH as i32, 1);
        self.render_nav(fb);

        let shelf = self.shelf();
        if shelf.is_empty() {
            let msg = match self.tab {
                _ if self.books.is_empty() => "No books on the SD card.",
                Tab::Library => "No books on the SD card.",
                Tab::Reading => "Books you've started show here.",
                Tab::Favorites => "No favorites yet.",
            };
            draw_text(fb, msg, Point::new(SIDE, LIST_TOP + 24), f.ui.style(22), Baseline::Top);
            return;
        }

        // Keep the selection on screen: scroll by whole pages of rows.
        let pos = shelf.iter().position(|&i| i == selected).unwrap_or(0);
        let first = pos / ROWS_PER_PAGE * ROWS_PER_PAGE;
        let rows = &shelf[first..(first + ROWS_PER_PAGE).min(shelf.len())];
        for (slot, &i) in rows.iter().enumerate() {
            let b = &self.books[i];
            let top = LIST_TOP + slot as i32 * ROW_H;
            let next_selected = rows.get(slot + 1) == Some(&selected);
            if i == selected {
                let r = Rectangle::new(Point::new(8, top + 3), Size::new(WIDTH - 16, (ROW_H - 6) as u32));
                let _ = RoundedRectangle::with_equal_corners(r, Size::new(12, 12))
                    .into_styled(PrimitiveStyle::with_stroke(INK, 3))
                    .draw(fb);
            } else if !next_selected && slot + 1 < rows.len() {
                hline(fb, top + ROW_H - 1, TEXT_X, WIDTH as i32 - SIDE, 1);
            }

            let thumb_at = Point::new(THUMB_X, top + (ROW_H - THUMB_BOX.1 as i32) / 2);
            draw_cover(fb, b.thumb.as_ref(), thumb_at, THUMB_BOX, &self.fonts.ui, if b.kind == Kind::Text { "TXT" } else { "EPUB" });

            // Title; author with the percent read at its right; the bar below.
            let right = WIDTH as i32 - SIDE - 8;
            let title = f.ui_bold.style(28);
            draw_text(fb, &ellipsize(&b.title, &title, right - TEXT_X), Point::new(TEXT_X, top + 14), title, Baseline::Top);
            let meta = f.ui.style(22);
            let (label, frac) = match self.progress.get(&b.file) {
                Some(p) => (format!("{}%", p.percent), (p.percent as usize, 100)),
                None => (String::from("—"), (0, 1)),
            };
            let lw = meta.measure(&label);
            let pct_col = meta.measure("100%");
            draw_text(fb, &label, Point::new(right - lw, top + 50), meta, Baseline::Top);
            let sub = b.problem.as_deref().or(b.author.as_deref()).unwrap_or(if b.kind == Kind::Text { "Plain text" } else { "Unknown author" });
            draw_text(fb, &ellipsize(sub, &meta, right - pct_col - 12 - TEXT_X), Point::new(TEXT_X, top + 50), meta, Baseline::Top);
            let bar_w = (right - pct_col - 12 - TEXT_X).max(20) as u32;
            progress_bar(fb, Rectangle::new(Point::new(TEXT_X, top + 84), Size::new(bar_w, 8)), frac);
        }
    }

    /// Battery percent and icon at the top right, centred on `cy`.
    fn render_battery(&self, fb: &mut Framebuffer, cy: i32) {
        let Some(p) = self.battery else { return };
        let w = 40;
        let x = WIDTH as i32 - SIDE - w as i32;
        icons::draw_battery(fb, Point::new(x, cy - icons::battery_height(w) as i32 / 2), w, p, false);
        let style = self.fonts.ui.style(24);
        let label = format!("{p}%");
        draw_text(fb, &label, Point::new(x - 10 - style.measure(&label), cy), style, Baseline::Middle);
    }

    /// The bottom bar: Library (where we are), Discover, Collections, Settings.
    fn render_nav(&self, fb: &mut Framebuffer) {
        let f = &self.fonts;
        let top = HEIGHT as i32 - NAV_H;
        hline(fb, top, 0, WIDTH as i32, 2);
        let items = [(Icon::Book, "Library"), (Icon::Compass, "Discover"), (Icon::Folder, "Collections"), (Icon::Settings, "Settings")];
        let col = WIDTH as i32 / items.len() as i32;
        for (k, (icon, label)) in items.iter().enumerate() {
            let cx = col * k as i32 + col / 2;
            let here = k == 0;
            icon.draw(fb, f.icons.as_ref(), Point::new(cx - 20, top + 12), 40, here, false);
            let style = if here { f.ui_bold.style(22) } else { f.ui.style(22) };
            let w = style.measure(label);
            draw_text(fb, label, Point::new(cx - w / 2, top + 60), style, Baseline::Top);
        }
    }

    fn render_detail(&self, fb: &mut Framebuffer, b: &BookInfo) {
        let f = &self.fonts;
        let cx = WIDTH as i32 / 2;
        // "< Library" back link; battery on the right.
        Icon::Back.draw(fb, f.icons.as_ref(), Point::new(SIDE - 6, 32 - 14), 28, false, false);
        draw_text(fb, "Library", Point::new(SIDE + 22, 32), f.ui.style(24), Baseline::Middle);
        self.render_battery(fb, 32);

        let mut y = BACK_H + 6;
        let cover_at = Point::new(cx - COVER_BOX.0 as i32 / 2, y);
        draw_cover(fb, b.cover.as_ref(), cover_at, COVER_BOX, &f.ui, "No cover");
        y += b.cover.as_ref().map_or(COVER_BOX.1, |c| c.height) as i32 + 22;

        let title = f.ui_bold.style(28);
        y = draw_centered_wrapped(fb, &b.title, title, WIDTH as i32 - 2 * SIDE, y, 2);
        let meta = f.ui.style(22);
        if let Some(a) = &b.author {
            y = draw_centered_wrapped(fb, a, meta, WIDTH as i32 - 2 * SIDE, y + 4, 1);
        }
        let info = match (&b.problem, b.chapters) {
            (Some(p), _) => p.clone(),
            (None, 0) => String::from("No table of contents"),
            (None, 1) => String::from("1 chapter"),
            (None, n) => format!("{n} chapters"),
        };
        let progress = self.progress.get(&b.file);
        let total = self.pages.get(&b.file).map(|c| c.total());
        let info = match (progress, total) {
            _ if b.problem.is_some() => info,
            (Some(Progress { page: Some((n, t)), percent, .. }), _) => format!("{n} of {t} pages  •  {percent}%"),
            (Some(p), _) => format!("{}% read  •  {info}", p.percent),
            (None, Some(t)) => format!("{t} pages  •  {info}"),
            (None, None) => info,
        };
        y = draw_centered_wrapped(fb, &info, f.ui.style(20), WIDTH as i32 - 2 * SIDE, y + 10, 1);

        if let Some(d) = &b.description {
            let lines = (BUTTON_TOP - y - 30) / 26;
            if lines > 0 {
                draw_centered_wrapped(fb, d, f.ui.style(20), WIDTH as i32 - 2 * SIDE, y + 18, lines as usize);
            }
        }

        if b.problem.is_none() {
            // Filled button, white label: the one action on this page.
            let r = Rectangle::new(Point::new(SIDE, BUTTON_TOP), Size::new(WIDTH - 2 * SIDE as u32, BUTTON_H as u32));
            let _ = RoundedRectangle::with_equal_corners(r, Size::new(12, 12)).into_styled(PrimitiveStyle::with_fill(INK)).draw(fb);
            let label = if progress.is_some() { "Continue Reading" } else { "Start Reading" };
            let st = f.ui_bold.style(24).with_color(PAPER);
            let w = st.measure(label);
            draw_text(fb, label, Point::new((WIDTH as i32 - w) / 2, BUTTON_TOP + BUTTON_H / 2), st, Baseline::Middle);
        }
    }

    fn render_epub(&self, fb: &mut Framebuffer, b: &BookInfo, reader: &EpubReader<S::File>) {
        reader.render(fb, &self.fonts);
        self.render_footer(fb, b, reader, reader.footer());
    }

    /// Footer: page within the chapter ("12/36") on the left, its name in
    /// the middle, percent and time left on the right; bar below.
    fn render_footer(&self, fb: &mut Framebuffer, b: &BookInfo, reader: &EpubReader<S::File>, f: reader::Footer) {
        let meta = self.fonts.ui.style(20);
        let y = HEIGHT as i32 - FOOTER_H + 10;
        let pct = f.percent;
        let right = match f.page.and_then(|(n, t)| self.shown_speed.time_left(t - n)) {
            Some(left) => format!("{pct}%  •  {left}"),
            None => format!("{pct}%"),
        };
        let left = f.chapter_page.map(|(n, t)| format!("{n}/{t}")).unwrap_or_default();
        let (lw, rw) = (meta.measure(&left), meta.measure(&right));
        let (x0, x1) = (READER_SIDE, WIDTH as i32 - READER_SIDE);
        draw_text(fb, &left, Point::new(x0, y), meta, Baseline::Top);
        draw_text(fb, &right, Point::new(x1 - rw, y), meta, Baseline::Top);
        // The chapter (the book's title before the first), centred on the
        // page if it fits, else in the room between the sides.
        const GAP: i32 = 20;
        let (lo, hi) = (if lw > 0 { x0 + lw + GAP } else { x0 }, x1 - rw - GAP);
        let name = if f.chapter.0 == 0 { None } else { reader.chapter_title(f.chapter.0) }.unwrap_or(&b.title);
        let name = ellipsize(name, &meta, hi - lo);
        let w = meta.measure(&name);
        let x = (WIDTH as i32 / 2 - w / 2).clamp(lo, (hi - w).max(lo));
        draw_text(fb, &name, Point::new(x, y), meta, Baseline::Top);
        let bar = Rectangle::new(Point::new(READER_SIDE, HEIGHT as i32 - 22), Size::new(READER_WIDTH as u32, 6));
        progress_bar(fb, bar, (pct as usize, 100));
    }

    fn render_reader(&self, fb: &mut Framebuffer, b: &BookInfo, body: &str, lines: &[Line], page: usize) {
        let font = &self.fonts.reader;
        let style = font.style(READER_PX);
        let (ascent, _, _) = font.vertical_metrics(READER_PX);
        let space = font.measure(" ", READER_PX);
        let indent = READER_PX as i32 * 3 / 2;

        for (row, ln) in lines.iter().skip(page * ROWS).take(ROWS).enumerate() {
            let baseline = READER_TOP + ascent + row as i32 * READER_LEADING;
            let x0 = READER_SIDE + if ln.indent { indent } else { 0 };
            let avail = READER_SIDE + READER_WIDTH - x0;
            let words: Vec<&str> = text::words(&body[ln.range.clone()]).map(|(_, w)| w).collect();
            let widths: Vec<i32> = words.iter().map(|w| style.measure(w)).collect();
            let natural: i32 = widths.iter().sum();
            let gaps = words.len() as i32 - 1;
            let loose = gaps > 0 && avail - natural > crate::typeset::max_gap(READER_PX) * gaps;
            let gap = if ln.justify && gaps > 0 && !loose { (avail - natural) as f32 / gaps as f32 } else { space as f32 };
            let mut x = x0 as f32;
            for (w, width) in words.iter().zip(&widths) {
                draw_text(fb, w, Point::new(x as i32, baseline), style, Baseline::Alphabetic);
                x += *width as f32 + gap;
            }
        }

        // Footer: page on the left, title centred, percent on the right, progress bar below.
        let pages = page_count(lines.len());
        let meta = self.fonts.ui.style(20);
        let y = HEIGHT as i32 - FOOTER_H + 10;
        let pct = format!("{}%", percent(page, pages));
        let pw = meta.measure(&pct);
        let left = format!("Page {} of {}", page + 1, pages);
        draw_text(fb, &left, Point::new(READER_SIDE, y), meta, Baseline::Top);
        let title_room = WIDTH as i32 - 2 * READER_SIDE - meta.measure(&left) - pw - 40;
        let short = ellipsize(&b.title, &meta, title_room);
        let tw = meta.measure(&short);
        draw_text(fb, &short, Point::new((WIDTH as i32 - tw) / 2, y), meta, Baseline::Top);
        draw_text(fb, &pct, Point::new(WIDTH as i32 - READER_SIDE - pw, y), meta, Baseline::Top);
        let bar = Rectangle::new(Point::new(READER_SIDE, HEIGHT as i32 - 22), Size::new(READER_WIDTH as u32, 6));
        progress_bar(fb, bar, (page + 1, pages));
    }
}

fn page_count(lines: usize) -> usize {
    lines.div_ceil(ROWS).max(1)
}

/// Percent read when `page` (0-based) of `pages` is showing.
fn percent(page: usize, pages: usize) -> usize {
    (page + 1) * 100 / pages.max(1)
}

fn draw_text(fb: &mut Framebuffer, s: &str, at: Point, style: FontStyle<'_>, baseline: Baseline) {
    style.draw_fast(fb, s, at, baseline);
}

/// Word-wrap `s` to `width`, centre each line, stop after `max_lines` (ellipsizing
/// the last). Returns the y below the block.
fn draw_centered_wrapped(fb: &mut Framebuffer, s: &str, style: FontStyle<'_>, width: i32, top: i32, max_lines: usize) -> i32 {
    let layout = Layout { width, indent: 0, space: style.measure(" ") };
    let lines = layout.wrap(s, |w| style.measure(w));
    let line_h = style.font.vertical_metrics(style.px).2;
    let mut y = top;
    for (i, ln) in lines.iter().take(max_lines).enumerate() {
        let mut t = String::from(&s[ln.range.clone()]);
        if i + 1 == max_lines && lines.len() > max_lines {
            t.push_str(" …");
            t = ellipsize(&t, &style, width);
        }
        let w = style.measure(&t);
        draw_text(fb, &t, Point::new((WIDTH as i32 - w) / 2, y), style, Baseline::Top);
        y += line_h;
    }
    y
}

/// A dithered cover centred in `bx` at `at`, or a framed placeholder with `label`.
fn draw_cover(fb: &mut Framebuffer, cover: Option<&Gray>, at: Point, bx: (u32, u32), font: &Font, label: &str) {
    match cover {
        Some(g) => {
            let off = Point::new((bx.0 - g.width) as i32 / 2, 0);
            g.dither().draw(fb, at + off);
            let _ = Rectangle::new(at + off, Size::new(g.width, g.height))
                .into_styled(PrimitiveStyle::with_stroke(INK, 1))
                .draw(fb);
        }
        None => {
            let r = Rectangle::new(at, Size::new(bx.0, bx.1));
            let _ = RoundedRectangle::with_equal_corners(r, Size::new(6, 6))
                .into_styled(PrimitiveStyle::with_stroke(INK, 2))
                .draw(fb);
            let st = font.style(if bx.0 < 100 { 16 } else { 22 });
            let w = st.measure(label);
            draw_text(fb, label, at + Point::new((bx.0 as i32 - w) / 2, bx.1 as i32 / 2), st, Baseline::Middle);
        }
    }
}

fn hline(fb: &mut Framebuffer, y: i32, x0: i32, x1: i32, thickness: u32) {
    let _ = GLine::new(Point::new(x0, y), Point::new(x1, y))
        .into_styled(PrimitiveStyle::with_stroke(INK, thickness))
        .draw(fb);
}

/// 50% gray by checkerboard dither: the 1-bit panel's stand-in for a light tone.
fn gray_fill(fb: &mut Framebuffer, r: Rectangle) {
    let _ = fb.draw_iter(r.points().filter(|p| (p.x + p.y) % 2 == 0).map(|p| Pixel(p, INK)));
}

/// Dithered track with a solid fill for `done` of `total`.
fn progress_bar(fb: &mut Framebuffer, r: Rectangle, (done, total): (usize, usize)) {
    gray_fill(fb, r);
    let w = (r.size.width as usize * done.min(total) / total.max(1)) as u32;
    let _ = Rectangle::new(r.top_left, Size::new(w, r.size.height))
        .into_styled(PrimitiveStyle::with_fill(INK))
        .draw(fb);
}

/// Everything that decides where pages break, hashed: page box, layout
/// version, and the fonts (by the widths and heights they give a sample).
fn layout_fingerprint(fonts: &Fonts) -> u64 {
    let b = EPUB_BOX;
    let mut h = cache::Hash::default().u64(LAYOUT_VERSION);
    for v in [b.width, b.height, b.px as i32] {
        h = h.u64(v as u64);
    }
    const SAMPLE: &str = "The quick brown fox jumps over the lazy dog, 1234567890 — “Ahab!” fiﬂ";
    let families = [Family::Serif, Family::Sans, Family::Mono];
    for (family, style) in families.iter().flat_map(|&f| [(false, false), (true, false), (false, true), (true, true)].map(|s| (f, s))) {
        let f = fonts.face(Style { bold: style.0, italic: style.1, family, ..Style::default() });
        for px in [16, 20, 24, 28, 32, 40] {
            let (a, d, l) = f.vertical_metrics(px);
            h = h.u64(f.measure(SAMPLE, px) as u64).u64(a as u64).u64(d as u64).u64(l as u64);
        }
    }
    h.0
}

/// Shorten `s` with an ellipsis so it fits in `max` pixels.
fn ellipsize(s: &str, style: &FontStyle<'_>, max: i32) -> String {
    if style.measure(s) <= max {
        return String::from(s);
    }
    let ell = style.measure("…");
    let mut end = 0;
    for (i, c) in s.char_indices() {
        if style.measure(&s[..i + c.len_utf8()]) + ell > max {
            break;
        }
        end = i + c.len_utf8();
    }
    format!("{}…", s[..end].trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::tests::TEST_FONT;
    use alloc::{borrow::ToOwned, vec};

    /// Books in memory, and an `.inkfall/` folder shared between apps (a
    /// restart is a new app on the same card).
    struct Mem(Vec<(String, Vec<u8>)>, alloc::rc::Rc<core::cell::RefCell<BTreeMap<String, Vec<u8>>>>);
    fn mem(books: Vec<(String, Vec<u8>)>) -> Mem {
        Mem(books, Default::default())
    }
    impl Storage for Mem {
        type File = Vec<u8>;
        fn list_books(&mut self) -> Vec<String> {
            self.0.iter().map(|(n, _)| n.clone()).collect()
        }
        fn read(&mut self, name: &str) -> Option<Vec<u8>> {
            self.0.iter().find(|(n, _)| n == name).map(|(_, b)| b.clone())
        }
        fn open(&mut self, name: &str) -> Option<Vec<u8>> {
            self.read(name)
        }
        fn read_cache(&mut self, key: &str) -> Option<Vec<u8>> {
            self.1.borrow().get(key).cloned()
        }
        fn write_cache(&mut self, key: &str, data: &[u8]) {
            self.1.borrow_mut().insert(key.to_owned(), data.to_vec());
        }
    }

    fn fonts() -> Fonts {
        let f = || Font::from_bytes(TEST_FONT).unwrap();
        Fonts { ui: f(), ui_bold: f(), reader: f(), reader_bold: None, reader_italic: None, reader_bold_italic: None, mono: None, mono_bold: None, icons: None }
    }

    fn app() -> App<Mem> {
        let long = "word ".repeat(40 * ROWS * 3); // several pages
        App::new(
            mem(vec![
                ("a.txt".to_owned(), b"short".to_vec()),
                ("b.txt".to_owned(), long.into_bytes()),
                ("broken.epub".to_owned(), b"not a zip".to_vec()),
            ]),
            fonts(),
        )
    }

    #[test]
    fn open_page_and_return() {
        let mut a = app();
        assert_eq!(a.handle(Event::Next), Some(RefreshMode::Fast));
        assert_eq!(a.handle(Event::Power), Some(RefreshMode::Full));
        assert_eq!(a.handle(Event::Prev), None, "already on first page");
        assert_eq!(a.handle(Event::Next), Some(RefreshMode::Fast));
        a.render(&mut Framebuffer::new());
        assert_eq!(a.handle(Event::Home), Some(RefreshMode::Full));
        a.render(&mut Framebuffer::new());
        assert_eq!(a.progress.get("b.txt").map(|p| p.spot), Some(Spot::Page(1)));
        assert!(matches!(a.screen, Screen::Library { selected: 1 }), "returns to the same row");
    }

    #[test]
    fn reopening_resumes_page() {
        let mut a = app();
        a.handle(Event::Next);
        a.handle(Event::Power);
        a.handle(Event::Next);
        a.handle(Event::Next);
        a.handle(Event::Home);
        a.handle(Event::Power);
        assert!(matches!(a.screen, Screen::Reader { page: 2, .. }));
    }

    /// A restart: a new app on the same card.
    fn restart(a: App<Mem>) -> App<Mem> {
        let s = a.storage;
        App::new(Mem(s.0, s.1), fonts())
    }

    #[test]
    fn positions_survive_a_restart() {
        let mut a = app();
        a.handle(Event::Next);
        a.handle(Event::Power);
        a.handle(Event::Next);
        a.handle(Event::Next);
        a.handle(Event::Home); // leaving writes at once
        let mut a = restart(a);
        assert_eq!(a.progress.get("b.txt").map(|p| (p.spot, p.page.map(|(n, _)| n))), Some((Spot::Page(2), Some(3))));
        assert!(!a.busy(), "nothing left to write");
        a.handle(Event::Next);
        a.handle(Event::Power);
        assert!(matches!(a.screen, Screen::Reader { page: 2, .. }), "resumed");
        // A page turn is written in idle time: a power cut loses nothing.
        a.handle(Event::Next);
        assert!(a.busy());
        while a.busy() {
            a.tick();
        }
        let a = restart(a);
        assert_eq!(a.progress.get("b.txt").map(|p| p.spot), Some(Spot::Page(3)));
        assert_eq!(a.progress.get("a.txt"), None, "never opened: still new");
    }

    #[test]
    fn progress_records_round_trip_and_reject_garbage() {
        let ps = [
            Progress { spot: Spot::Page(7), percent: 12, page: Some((8, 60)) },
            Progress { spot: Spot::Epub(Position { spine: 3, block: 41 }), percent: 55, page: None },
        ];
        for p in ps {
            let d = p.encode();
            assert_eq!(Progress::decode(&d), Some(p));
            assert_eq!(Progress::decode(&d[..d.len() - 1]), None, "truncated");
            assert_eq!(Progress::decode(&[d.as_slice(), &[0]].concat()), None, "trailing bytes");
        }
        assert_eq!(Progress::decode(b"IKPGjunk"), None, "another record");
        assert_eq!(Progress::decode(b""), None);
    }

    #[test]
    fn broken_epub_is_listed_with_its_problem_and_has_a_detail_page() {
        let mut a = app();
        let b = &a.books()[2];
        assert_eq!((b.kind, b.title.as_str()), (Kind::Epub, "broken"));
        assert!(b.problem.is_some());
        a.handle(Event::Prev); // wraps to the last row
        assert_eq!(a.handle(Event::Power), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Detail { book: 2 }));
        a.render(&mut Framebuffer::new());
        assert_eq!(a.handle(Event::Tap { x: 30, y: 30 }), Some(RefreshMode::Full), "back link");
        assert!(matches!(a.screen, Screen::Library { selected: 2 }));
    }

    #[test]
    fn tabs_list_what_they_say() {
        let mut a = app();
        let tab_tap = |k: usize| Event::Tap { x: ((tab_span(k).0 + tab_span(k).1) / 2) as u16, y: (TABS_TOP + TABS_H / 2) as u16 };
        assert_eq!(a.shelf(), [0, 1, 2], "Library: every book");
        // Start b.txt, come back: Reading lists only it.
        a.handle(Event::Next);
        a.handle(Event::Power);
        a.handle(Event::Next);
        a.handle(Event::Home);
        assert_eq!(a.handle(tab_tap(1)), Some(RefreshMode::Full));
        assert_eq!((a.tab, a.shelf()), (Tab::Reading, alloc::vec![1]));
        assert!(matches!(a.screen, Screen::Library { selected: 1 }), "the open book stays selected");
        assert_eq!(a.handle(tab_tap(1)), None, "already showing");
        a.render(&mut Framebuffer::new());
        // Next wraps within the tab; Power opens what's selected there.
        a.handle(Event::Next);
        assert!(matches!(a.screen, Screen::Library { selected: 1 }));
        a.handle(Event::Power);
        assert!(matches!(a.screen, Screen::Reader { book: 1, .. }));
        a.handle(Event::Home);
        assert_eq!(a.tab, Tab::Reading, "the tab is kept while reading");
        // Home steps through the tabs: Favorites is empty (none yet), and
        // nothing can be opened there.
        a.handle(Event::Home);
        assert_eq!((a.tab, a.shelf().len()), (Tab::Favorites, 0));
        a.render(&mut Framebuffer::new());
        assert_eq!(a.handle(Event::Power), None);
        assert_eq!(a.handle(Event::Next), None);
        assert_eq!(a.handle(Event::Tap { x: 100, y: (LIST_TOP + 5) as u16 }), None);
        a.handle(Event::Home);
        assert_eq!(a.tab, Tab::Library);
        assert!(matches!(a.screen, Screen::Library { selected: 1 }), "still the same book");
    }

    #[test]
    fn battery_shows_where_there_is_a_status_corner() {
        let mut a = app();
        let blank = {
            let mut fb = Framebuffer::new();
            a.render(&mut fb);
            fb
        };
        assert_eq!(a.set_battery(80), Some(RefreshMode::Fast));
        assert_eq!(a.set_battery(80), None, "unchanged");
        let mut fb = Framebuffer::new();
        a.render(&mut fb);
        assert!(fb.as_bytes() != blank.as_bytes(), "drawn on the library");
        a.handle(Event::Next);
        a.handle(Event::Power); // reading: no status corner
        assert_eq!(a.set_battery(79), None);
    }

    #[test]
    fn tap_on_header_does_nothing() {
        let mut a = app();
        assert_eq!(a.handle(Event::Tap { x: 216, y: 29 }), None);
        assert_eq!(a.handle(Event::Tap { x: 216, y: (LIST_TOP - 1) as u16 }), None);
        assert_eq!(a.handle(Event::Tap { x: 100, y: (HEIGHT as i32 - NAV_H / 2) as u16 }), None, "bottom bar: nothing there yet");
    }

    #[test]
    fn tap_opens_book_row() {
        let mut a = app();
        assert_eq!(a.handle(Event::Tap { x: 100, y: (LIST_TOP + 5) as u16 }), Some(RefreshMode::Full));
        assert_eq!(a.handle(Event::Next), None, "short book has one page");
    }

    #[test]
    fn background_job_counts_pages_and_the_reader_gets_them() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdcard");
        let Some(path) = std::fs::read_dir(dir).ok().into_iter().flatten().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "epub")) else {
            return;
        };
        let mut a = App::new(mem(vec![("a.txt".to_owned(), b"x".to_vec()), ("m.epub".to_owned(), std::fs::read(path).unwrap())]), fonts());
        assert!(a.busy(), "the EPUB needs counting");
        a.handle(Event::Next);
        a.handle(Event::Power); // detail page
        a.handle(Event::Power); // reading, before counts exist
        let Screen::Epub { reader, .. } = &a.screen else { panic!("not reading") };
        assert_eq!(reader.page_number(), None);
        let mut refreshes = 0;
        while a.busy() {
            refreshes += a.tick().is_some() as u32;
        }
        assert_eq!(refreshes, 1, "one repaint, when the numbers became exact");
        let Screen::Epub { reader, .. } = &a.screen else { panic!("not reading") };
        let (n, total) = reader.page_number().expect("counts delivered");
        assert_eq!(n, 1);
        assert_eq!(total, a.pages["m.epub"].total());
    }

    /// Plays the runner: draw ahead and do background work while "the panel
    /// refreshes", then turn the page. A page drawn ahead must be exactly the
    /// page rendered fresh, across document boundaries too.
    #[test]
    fn drawing_ahead_matches_and_hits() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdcard");
        let Some(path) = std::fs::read_dir(dir).ok().into_iter().flatten().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "epub")) else {
            return;
        };
        // A reader with a known speed and a clock: footers show time left,
        // and every turn changes the measured speed.
        let card = mem(vec![("m.epub".to_owned(), std::fs::read(path).unwrap())]);
        card.1.borrow_mut().insert(Speed::FILE.to_owned(), Speed { ms_per_page: 45_000, samples: 9 }.encode());
        let mut a = App::new(card, fonts());
        while a.busy() {
            a.tick(); // page counts, for the estimate
        }
        let mut clock = 0;
        a.set_time(clock);
        a.handle(Event::Power);
        a.handle(Event::Power);
        let (mut fb, mut spare) = (alloc::boxed::Box::new(Framebuffer::new()), alloc::boxed::Box::new(Framebuffer::new()));
        let (mut hits, mut turns, mut boundaries) = (0, 0, 0);
        for _ in 0..400 {
            // Idle time: look ahead, count pages, draw the next screen.
            for _ in 0..3 {
                a.tick();
            }
            a.draw_ahead(&mut spare);
            let before = match &a.screen {
                Screen::Epub { reader, .. } => reader.key().0,
                _ => unreachable!(),
            };
            clock += 20_000 + 7_000 * (turns % 5);
            a.set_time(clock);
            if a.handle(Event::Next).is_none() {
                break;
            }
            turns += 1;
            if matches!(&a.screen, Screen::Epub { reader, .. } if reader.key().0 != before) {
                boundaries += 1;
            }
            if a.prepared() {
                hits += 1;
                core::mem::swap(&mut fb, &mut spare);
                let mut fresh = Framebuffer::new();
                a.render(&mut fresh);
                assert!(fb.as_bytes() == fresh.as_bytes() && fb.gray_plane() == fresh.gray_plane(), "page drawn ahead differs (turn {turns})");
            } else {
                a.render(&mut fb);
            }
        }
        assert!(boundaries >= 2, "crossed documents: {boundaries}");
        assert!(hits * 10 >= turns * 9, "{hits} of {turns} turns drawn ahead");
        std::eprintln!("drawn ahead: {hits} of {turns} turns, {boundaries} document boundaries");
    }

    #[test]
    fn reading_speed_samples_and_estimates() {
        let mut s = Speed::default();
        s.sample(500);
        s.sample(3_600_000);
        assert_eq!(s.samples, 0, "skims and breaks don't count");
        for ms in [30_000, 60_000, 30_000, 60_000] {
            s.sample(ms);
        }
        assert_eq!((s.ms_per_page, s.samples), (45_000, 4), "early samples are averaged");
        assert_eq!(s.time_left(100), None, "not enough to go on yet");
        s.sample(45_000);
        assert_eq!(s.time_left(100).as_deref(), Some("1h 15m left"));
        assert_eq!(s.time_left(80).as_deref(), Some("1h left"));
        assert_eq!(s.time_left(1).as_deref(), Some("1m left"));
        assert_eq!(s.time_left(0), None, "the last page");
        // Later samples each count a fifth.
        s.sample(95_000);
        assert_eq!(s.ms_per_page, 55_000);
        assert_eq!(Speed::decode(&s.encode()), Some(s));
        assert_eq!(Speed::decode(&s.encode()[..10]), None);
    }

    #[test]
    fn time_left_is_measured_and_kept() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../sdcard");
        let Some(path) = std::fs::read_dir(dir).ok().into_iter().flatten().flatten().map(|e| e.path()).find(|p| p.extension().is_some_and(|x| x == "epub")) else {
            return;
        };
        let mut a = App::new(mem(vec![("m.epub".to_owned(), std::fs::read(path).unwrap())]), fonts());
        while a.busy() {
            a.tick();
        }
        let mut clock = 1_000;
        a.set_time(clock);
        a.handle(Event::Power);
        a.handle(Event::Power);
        let shown = |a: &App<Mem>| {
            let Screen::Epub { reader, .. } = &a.screen else { panic!("not reading") };
            let (n, t) = reader.page_number().unwrap();
            a.shown_speed.time_left(t - n)
        };
        assert_eq!(shown(&a), None, "no speed yet");
        // Read 40 s a page, through to the next document.
        let Screen::Epub { reader, .. } = &a.screen else { panic!() };
        let start = reader.key().0;
        while matches!(&a.screen, Screen::Epub { reader, .. } if reader.key().0 <= start + 1) {
            clock += 40_000;
            a.set_time(clock);
            a.handle(Event::Next);
        }
        assert_eq!(a.speed.ms_per_page, 40_000);
        assert!(shown(&a).is_some_and(|s| s.ends_with("left")), "estimate after a new document");
        // A long pause isn't reading; going back doesn't count either.
        clock += 3_600_000;
        a.set_time(clock);
        a.handle(Event::Next);
        a.handle(Event::Prev);
        clock += 5_000;
        a.set_time(clock);
        a.handle(Event::Next);
        assert_eq!(a.speed.ms_per_page, 40_000);
        // Kept across a restart.
        a.handle(Event::Home);
        let a = restart(a);
        assert_eq!(a.speed.ms_per_page, 40_000);
        assert!(a.speed.samples >= Speed::SHOWN_AFTER);
    }

    /// `cargo test --release -p inkfall-core -- --ignored app_render_speed --nocapture`
    #[test]
    #[ignore]
    fn app_render_speed() {
        let Some(fonts) = crate::reader::speed::sd_fonts() else { return };
        let Some(path) = crate::reader::speed::sd_books().into_iter().next() else { return };
        let mut a = App::new(mem(vec![("m.epub".to_owned(), std::fs::read(path).unwrap())]), fonts);
        while a.busy() {
            a.tick();
        }
        let mut fb = Framebuffer::new();
        let time = |a: &App<Mem>, fb: &mut Framebuffer, what: &str| {
            let t = std::time::Instant::now();
            for _ in 0..50 {
                a.render(fb);
            }
            std::eprintln!("{what}: {:?}", t.elapsed() / 50);
        };
        time(&a, &mut fb, "library");
        a.handle(Event::Power);
        time(&a, &mut fb, "detail");
        a.handle(Event::Power);
        for _ in 0..40 {
            a.handle(Event::Next);
        }
        time(&a, &mut fb, "reader page");
    }

    #[test]
    fn ellipsize_fits() {
        let f = Font::from_bytes(TEST_FONT).unwrap();
        let s = f.style(20);
        let out = ellipsize("A very long title that will not fit", &s, 120);
        assert!(out.ends_with('…') && s.measure(&out) <= 120, "{out}");
        assert_eq!(ellipsize("Short", &s, 120), "Short");
    }
}
