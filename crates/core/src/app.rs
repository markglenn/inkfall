//! The reader UI as a plain state machine: feed it events, it tells you whether
//! (and how) to repaint, then render into a framebuffer.

use alloc::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    rc::Rc,
    string::String,
    vec::Vec,
};
use core::cell::{Cell, RefCell};

use embedded_graphics::{prelude::*, primitives::Rectangle, text::Baseline};
use lua_nostd::{Integer, Table, Value};

use crate::reader::LinkTarget;
use crate::{
    cache,
    controls::{self, Action, Context, centre_column},
    count::{CountRequest, CountService, Counted, Counter, FontNews, FontState, FromWorker, Pause, ToWorker, Typeset},
    convert::{Converter, FolderJob, PROGRESS_STEP},
    dict,
    display::{Framebuffer, HEIGHT, PAPER, RefreshMode, RefreshPolicy, WIDTH},
    font::Font,
    hyphen::Hyphenator,
    input::Event,
    keyboard::{Keyboard, Pressed, fold},
    library::{self, BookInfo, Kind},
    image::{Bitmap, Depth, Gray},
    reader::{self, EpubReader, PageBox, PageCounts, PageHint, Position},
    settings::{Frontlight, Setting, Settings},
    storage::Storage,
    text::{self, Layout, Line},
    typeset::Faces,
    ui::{
        self, Ctx, Edges, FontId, Node,
        script::{self, Command, Host, Origin, PluginSource, PluginState, Ui},
    },
};
use inkfall_epub::{content::Style, css::Family};

mod books;
mod sort;
mod wifi;
pub use books::BooksError;
pub use wifi::{Login, Network, Refused, Secrets, WifiNews, WifiWanted};

/// One typeface for book text. Without bold or italic faces, those styles
/// fall back to the nearest one there is.
pub struct BookFaces {
    pub regular: Font,
    pub bold: Option<Font>,
    pub italic: Option<Font>,
    pub bold_italic: Option<Font>,
}

impl BookFaces {
    /// A typeface with only its regular face.
    pub fn regular(regular: Font) -> Self {
        Self { regular, bold: None, italic: None, bold_italic: None }
    }

    pub fn all(&self) -> impl Iterator<Item = &Font> {
        [Some(&self.regular), self.bold.as_ref(), self.italic.as_ref(), self.bold_italic.as_ref()].into_iter().flatten()
    }

    fn face(&self, bold: bool, italic: bool) -> &Font {
        let (b, i) = (self.bold.as_ref(), self.italic.as_ref());
        let pick = match (bold, italic) {
            (true, true) => self.bold_italic.as_ref().or(b).or(i),
            (true, false) => b,
            (false, true) => i,
            (false, false) => None,
        };
        pick.unwrap_or(&self.regular)
    }
}

/// A book typeface: a folder of `fonts/` on the card, named for it, with
/// `regular.ifnt` and, if it has them, `bold`, `italic` and `bold-italic`.
/// A folder with TTF/OTF files waits to be converted (see [`crate::convert`]).
pub struct Typeface {
    pub name: String,
    pub faces: BookFaces,
}

/// The typeface book text is set in until another is chosen.
pub const DEFAULT_TYPEFACE: &str = "Literata";

/// The most typefaces read from the card; further folders are left out.
pub const MAX_TYPEFACES: usize = 32;

/// A typeface's files in its folder, without the extension: regular, bold,
/// italic, bold italic.
pub const TYPEFACE_FILES: [&str; 4] = ["regular", "bold", "italic", "bold-italic"];

/// The typefaces, in the order found, added to but never removed from while
/// the app runs: one finished converting joins the list without anything
/// that holds the fonts letting go. Each is boxed, so a reference to one
/// stays good as the list grows.
pub struct Typefaces(core::cell::UnsafeCell<Vec<*mut Typeface>>);

impl Typefaces {
    pub fn new(list: Vec<Typeface>) -> Self {
        Self(core::cell::UnsafeCell::new(list.into_iter().map(|t| alloc::boxed::Box::into_raw(alloc::boxed::Box::new(t))).collect()))
    }

    pub fn len(&self) -> usize {
        // SAFETY: no reference to the Vec itself ever leaves these methods.
        unsafe { (&*self.0.get()).len() }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, i: usize) -> Option<&Typeface> {
        // SAFETY: the pointers come from `Box::into_raw` and are freed only
        // on drop, so each lives as long as `self`; `push` moves the
        // pointers, never what they point to.
        unsafe { (&*self.0.get()).get(i).map(|&p| &*p) }
    }

    /// Add one at the end.
    pub fn push(&self, t: Typeface) {
        let p = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(t));
        // SAFETY: as in `len`; the references `get` gave point into the
        // boxes, not the Vec, so they stay good when it grows.
        unsafe { (&mut *self.0.get()).push(p) }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Typeface> {
        (0..self.len()).filter_map(|i| self.get(i))
    }
}

impl core::ops::Index<usize> for Typefaces {
    type Output = Typeface;
    fn index(&self, i: usize) -> &Typeface {
        self.get(i).expect("typeface index out of range")
    }
}

impl Drop for Typefaces {
    fn drop(&mut self) {
        for &p in self.0.get_mut().iter() {
            // SAFETY: from `Box::into_raw`, freed once, here.
            drop(unsafe { alloc::boxed::Box::from_raw(p) });
        }
    }
}

/// Where fonts are loaded from: the card's `fonts/` folder.
pub trait FontFiles {
    /// What's in `fonts/` (`dir` empty) or a folder of it, as
    /// [`Storage::list_dir`] gives it: folders end in `/`.
    fn list(&mut self, dir: &str) -> Vec<String>;
    /// A face by its path in `fonts/` without the extension (`.ifnt`, or
    /// failing that `.ttf`/`.otf`); `None` if it isn't there.
    fn open(&mut self, name: &str) -> Result<Option<Font>, String>;
}

impl<S: Storage> FontFiles for S {
    fn list(&mut self, dir: &str) -> Vec<String> {
        self.list_dir(&if dir.is_empty() { "fonts".into() } else { alloc::format!("fonts/{dir}") })
    }

    fn open(&mut self, name: &str) -> Result<Option<Font>, String> {
        for ext in ["ifnt", "ttf", "otf"] {
            let path = alloc::format!("fonts/{name}.{ext}");
            if let Some(file) = Storage::open(self, &path) {
                return Font::open(file).map(Some).map_err(|e| alloc::format!("{path}: {e}"));
            }
        }
        Ok(None)
    }
}

/// The faces the UI uses, loaded from the SD card's `fonts/` folder (see
/// [`Fonts::load`]).
pub struct Fonts {
    pub ui: Font,
    pub ui_bold: Font,
    /// Book text: the typefaces on the card, in name order (at least one),
    /// then any converted since. [`Setting::Typeface`] is an index into it.
    pub books: Typefaces,
    /// Typeface folders waiting to be converted from TTF/OTF, in name order.
    pub waiting: Vec<String>,
    /// The typeface book text is set in: an index into `books`.
    typeface: Cell<usize>,
    /// Code. Without it, code falls back to the book text faces.
    pub mono: Option<Font>,
    pub mono_bold: Option<Font>,
    /// Interface icons (Lucide). Without them, icons are left out.
    pub icons: Option<Font>,
}

/// Glyph images kept in memory, all faces together: what a few screens
/// draw. Sizes drawn longest ago are dropped past it (and read again from the
/// card if drawn again). Metrics are kept regardless.
pub const GLYPH_BUDGET: usize = 256 * 1024;

impl Fonts {
    /// The interface faces and one book typeface, [`DEFAULT_TYPEFACE`]; no
    /// code faces or icons.
    pub fn new(ui: Font, ui_bold: Font, book: BookFaces) -> Self {
        let books = Typefaces::new(alloc::vec![Typeface { name: DEFAULT_TYPEFACE.into(), faces: book }]);
        Self { ui, ui_bold, books, waiting: Vec::new(), typeface: Cell::new(0), mono: None, mono_bold: None, icons: None }
    }

    /// Every face from the card's `fonts/` folder: the interface's
    /// (`ui-regular`, `ui-bold`, needed), code's (`mono`, `mono-bold`) and
    /// the icons at the top, and a typeface from each folder with a
    /// `regular.ifnt` and nothing waiting to be converted (see
    /// [`Typeface`]; those waiting go in [`Fonts::waiting`]).
    pub fn load(files: &mut impl FontFiles) -> Result<Self, String> {
        let get = |files: &mut dyn FontFiles, name: &str, needed: bool| -> Result<Option<Font>, String> {
            match files.open(name)? {
                None if needed => Err(alloc::format!("fonts/{name} is not on the card (run scripts/make-fonts.sh)")),
                f => Ok(f),
            }
        };
        let ui = get(files, "ui-regular", true)?.expect("needed");
        let ui_bold = get(files, "ui-bold", true)?.expect("needed");
        let listing = files.list("");
        let mut folders: Vec<&str> = listing.iter().filter_map(|e| e.strip_suffix('/')).collect();
        folders.sort_by_cached_key(|n| n.to_lowercase());
        let (mut books, mut waiting) = (Vec::new(), Vec::new());
        for name in folders {
            let inside = files.list(name);
            if !crate::convert::to_convert(&inside).is_empty() {
                waiting.push(name.into());
                continue;
            }
            if books.len() == MAX_TYPEFACES {
                continue;
            }
            if let Some(faces) = Self::typeface_faces(files, name, &inside)? {
                books.push(Typeface { name: name.into(), faces });
            }
        }
        if books.is_empty() {
            return Err("no typeface in fonts/: each is a folder with a regular.ifnt in it (run scripts/make-fonts.sh)".into());
        }
        let mono = get(files, "mono", false)?;
        let mono_bold = get(files, "mono-bold", false)?;
        let icons = get(files, "icons", false)?;
        let fonts = Self { ui, ui_bold, books: Typefaces::new(books), waiting, typeface: Cell::new(0), mono, mono_bold, icons };
        fonts.typeface.set(fonts.default_typeface() as usize);
        Ok(fonts)
    }

    /// The faces in typeface folder `name` (holding `inside`): its `.ifnt`
    /// files only, `None` without a regular one.
    pub fn typeface_faces(files: &mut dyn FontFiles, name: &str, inside: &[String]) -> Result<Option<BookFaces>, String> {
        let mut face = |style: &str| -> Result<Option<Font>, String> {
            let file = alloc::format!("{style}.ifnt");
            if !inside.iter().any(|f| f.eq_ignore_ascii_case(&file)) {
                return Ok(None);
            }
            files.open(&alloc::format!("{name}/{style}"))
        };
        let [regular, bold, italic, bold_italic] = TYPEFACE_FILES;
        let Some(regular) = face(regular)? else { return Ok(None) };
        Ok(Some(BookFaces { regular, bold: face(bold)?, italic: face(italic)?, bold_italic: face(bold_italic)? }))
    }

    /// The typeface book text is set in.
    pub fn book(&self) -> &BookFaces {
        &self.books.get(self.typeface.get()).unwrap_or(&self.books[0]).faces
    }

    /// The typeface book text is set in now (see [`set_typeface`](Self::set_typeface)).
    pub fn current_typeface(&self) -> u16 {
        self.typeface.get() as u16
    }

    /// Whether typeface `t` (a value of [`Setting::Typeface`]) is on the card.
    pub fn has_typeface(&self, t: u16) -> bool {
        (t as usize) < self.books.len()
    }

    /// Typeface `t`'s name ("" if there's no such typeface).
    pub fn typeface_name(&self, t: u16) -> &str {
        self.books.get(t as usize).map_or("", |b| b.name.as_str())
    }

    /// The typeface named `name` (any case), if it's on the card.
    pub fn find_typeface(&self, name: &str) -> Option<u16> {
        self.books.iter().position(|b| b.name.eq_ignore_ascii_case(name)).map(|i| i as u16)
    }

    /// [`DEFAULT_TYPEFACE`] if it's on the card, otherwise the first.
    pub fn default_typeface(&self) -> u16 {
        self.find_typeface(DEFAULT_TYPEFACE).unwrap_or(0)
    }

    /// Set book text in typeface `t`, or the default if `t` isn't on the card.
    pub fn set_typeface(&self, t: u16) {
        self.typeface.set(if self.has_typeface(t) { t } else { self.default_typeface() } as usize);
    }

    /// Every face present.
    pub fn all(&self) -> impl Iterator<Item = &Font> {
        [Some(&self.ui), Some(&self.ui_bold)]
            .into_iter()
            .flatten()
            .chain(self.books.iter().flat_map(|b| b.faces.all()))
            .chain([&self.mono, &self.mono_bold, &self.icons].into_iter().filter_map(Option::as_ref))
    }

    /// Drop glyph images past `budget` bytes (see [`crate::bitfont::trim`]).
    /// Returns the bytes dropped.
    pub fn trim(&self, budget: usize) -> usize {
        let faces: Vec<_> = self.all().filter_map(Font::bitmap).collect();
        crate::bitfont::trim(&faces, budget)
    }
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
        self.book().face(s.bold, s.italic)
    }
}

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

    /// The name the UI scripts use.
    fn name(self) -> &'static str {
        match self {
            Tab::Library => "library",
            Tab::Reading => "reading",
            Tab::Favorites => "favorites",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.name() == name)
    }

    fn next(self) -> Self {
        match self {
            Tab::Library => Tab::Reading,
            Tab::Reading => Tab::Favorites,
            Tab::Favorites => Tab::Library,
        }
    }
}

// Reader geometry; size, margins and spacing come from the settings.
const READER_TOP: i32 = 30;
const FOOTER_H: i32 = 64;

/// The text page for `s`: EPUBs and plain text alike. With the footer off,
/// the text goes down to a margin the size of the top one.
fn page_box(s: &Settings) -> PageBox {
    let margin = s.margin as i32;
    let bottom = if s.footer() == crate::settings::Footer::Off { READER_TOP } else { FOOTER_H };
    PageBox { left: margin, top: READER_TOP, width: WIDTH as i32 - 2 * margin, height: HEIGHT as i32 - READER_TOP - bottom, px: s.font_px, leading: s.leading, images: s.image_depth(), darkness: s.text_darkness as u8 }
}

/// Plain text's baseline-to-baseline distance (rounded: 35 at 24 px, 145%).
fn text_leading(b: &PageBox) -> i32 {
    (b.px as i32 * b.leading as i32 + 50) / 100
}

/// Lines of plain text a page holds.
fn text_rows(b: &PageBox) -> usize {
    (b.height / text_leading(b)).max(1) as usize
}

/// Where the favourite books are listed (file names, one a line).
const FAVORITES: &str = "favorites";

enum Screen<F> {
    /// The shelf, a page of covers at a time: the page holding `anchor`
    /// (a book). Nothing is selected: covers are tapped, and the buttons
    /// and sideways swipes turn the pages.
    Library { anchor: usize },
    /// `favorite`: the Favorites button has the focus, not Read.
    Detail { book: usize, favorite: bool },
    Reader { book: usize, body: String, lines: Vec<Line>, page: usize },
    Epub { book: usize, reader: alloc::boxed::Box<EpubReader<F>> },
    /// `selected`: the setting with the focus. `library`: the book selected
    /// in the library, to return to; `reading`: the book open, if opened
    /// from its menu (then it's where the screen returns).
    Settings { selected: usize, library: usize, before: Settings, reading: Option<alloc::boxed::Box<Screen<F>>> },
    /// Send books: the web server's address and code. It's on while this
    /// screen is up ([`App::wants_server`]). `library`: as in Settings.
    Send { library: usize },
    /// The Wi-Fi networks, or a password for one, over `back` (Settings or
    /// Send books).
    Wifi { step: wifi::Step, back: alloc::boxed::Box<Screen<F>> },
    /// Search the library by title and author: what's typed on `board`, the
    /// books found, `page` by page. `typing`: the keyboard is up. `library`:
    /// as in Settings.
    Search { board: Keyboard, typing: bool, page: usize, library: usize },
    /// Asleep, showing `book`'s cover; any event wakes to `back`.
    Sleep { book: Option<usize>, back: alloc::boxed::Box<Screen<F>> },
    /// The menu of the book open: `reading` is its reader, kept as it was;
    /// `selected` is the item with the focus (see [`menu_items`]).
    Menu { selected: usize, reading: alloc::boxed::Box<Screen<F>> },
    /// The table of contents of the book open; `selected` is the entry with
    /// the focus.
    Contents { selected: usize, reading: alloc::boxed::Box<Screen<F>> },
    /// An image from the page showing, on a screen of its own: `images` are
    /// the page's (paths in the book), `index` the one shown, `sideways`
    /// turned a quarter to fit a wide one bigger. The picture itself is
    /// [`App::picture`].
    Image { images: Vec<String>, index: usize, sideways: bool, reading: alloc::boxed::Box<Screen<F>> },
    /// Go to a page (or, before page counts are known, a percent): `value`
    /// is the one chosen; `typing` once a digit was typed (the next one
    /// adds to it rather than starting over).
    GoTo { value: usize, typing: bool, reading: alloc::boxed::Box<Screen<F>> },
    /// The open book's bookmarks; `selected` has the focus.
    Bookmarks { selected: usize, reading: alloc::boxed::Box<Screen<F>> },
    /// A note, over the page its reference is on: its text, and where it is.
    Note { text: String, at: Position, reading: alloc::boxed::Box<Screen<F>> },
    /// A plugin's view (`inkfall.show`), over `back`: drawn on it if
    /// `over_page`, else on a screen of its own. It's told the actions.
    /// `typing`: the keyboard over it (`inkfall.type`).
    Plugin { id: String, over_page: bool, typing: Option<alloc::boxed::Box<Typing>>, back: alloc::boxed::Box<Screen<F>> },
    /// The quick menu, pulled down from the top over `back`: the light,
    /// the font size and a few buttons. `focus`: the item the buttons are
    /// on (see [`QUICK_ITEMS`]). `opened`: the settings when it opened (it
    /// saves them on closing if they changed); `laid`: the ones the book
    /// underneath, if any, is laid out with.
    Quick { focus: usize, opened: Settings, laid: Settings, back: alloc::boxed::Box<Screen<F>> },
}

/// What the quick menu's items are called, top to bottom, left to right:
/// `screens.quick`'s focus and the taps it sends.
const QUICK_ITEMS: [&str; 8] = ["brightness", "warmth", "font_size", "typeface", "light", "refresh", "settings", "sleep"];

/// The reading screen underneath `screen`: itself, or the book a menu,
/// contents, settings or sleep screen was opened over.
fn underneath<F>(screen: &mut Screen<F>) -> &mut Screen<F> {
    match screen {
        Screen::Menu { reading, .. } | Screen::Contents { reading, .. } | Screen::Image { reading, .. } | Screen::GoTo { reading, .. } | Screen::Bookmarks { reading, .. } | Screen::Note { reading, .. } | Screen::Plugin { back: reading, .. } | Screen::Wifi { back: reading, .. } | Screen::Sleep { back: reading, .. } | Screen::Quick { back: reading, .. } => {
            underneath(reading)
        }
        Screen::Settings { reading: Some(reading), .. } => underneath(reading),
        other => other,
    }
}

/// The reading screen under `screen`, as [`underneath`], to look at.
fn reading_of<F>(screen: &Screen<F>) -> &Screen<F> {
    match screen {
        Screen::Menu { reading, .. } | Screen::Contents { reading, .. } | Screen::Image { reading, .. } | Screen::GoTo { reading, .. } | Screen::Bookmarks { reading, .. } | Screen::Note { reading, .. } | Screen::Plugin { back: reading, .. } | Screen::Wifi { back: reading, .. } | Screen::Sleep { back: reading, .. } | Screen::Quick { back: reading, .. } => {
            reading_of(reading)
        }
        Screen::Settings { reading: Some(reading), .. } => reading_of(reading),
        other => other,
    }
}

/// The book being read on `screen`, or under it.
fn reading_book<F>(screen: &Screen<F>) -> Option<usize> {
    match screen {
        Screen::Reader { book, .. } | Screen::Epub { book, .. } => Some(*book),
        Screen::Menu { reading, .. } | Screen::Contents { reading, .. } | Screen::Image { reading, .. } | Screen::GoTo { reading, .. } | Screen::Bookmarks { reading, .. } | Screen::Note { reading, .. } | Screen::Plugin { back: reading, .. } | Screen::Wifi { back: reading, .. } | Screen::Sleep { back: reading, .. } | Screen::Quick { back: reading, .. } => {
            reading_book(reading)
        }
        Screen::Settings { reading: Some(reading), .. } => reading_book(reading),
        _ => None,
    }
}

/// Does the reader on `screen`, or under it, hold big chapters: this one
/// and the next, laid out ahead? Then counting pages waits: a third
/// chapter's layout at once could run the heap short.
fn holding_ahead<F: inkfall_epub::Source>(screen: &Screen<F>) -> bool {
    match screen {
        Screen::Epub { reader, .. } => reader.heavy_ahead(),
        Screen::Menu { reading, .. } | Screen::Contents { reading, .. } | Screen::Image { reading, .. } | Screen::GoTo { reading, .. } | Screen::Bookmarks { reading, .. } | Screen::Note { reading, .. } | Screen::Plugin { back: reading, .. } | Screen::Wifi { back: reading, .. } | Screen::Sleep { back: reading, .. } | Screen::Quick { back: reading, .. } => {
            holding_ahead(reading)
        }
        Screen::Settings { reading: Some(reading), .. } => holding_ahead(reading),
        _ => false,
    }
}

/// A book menu's items, as `screens.menu` names them: Contents when the
/// book has a table of contents, the page's images when it shows any, Text
/// settings, then leaving the book for its detail page (EPUB) or the
/// library (plain text).
fn menu_items<F: inkfall_epub::Source>(reading: &Screen<F>, marks: &[Bookmark]) -> Vec<&'static str> {
    match reading {
        Screen::Epub { reader, .. } => {
            let mut items = Vec::with_capacity(7);
            if reader.contents_len() > 0 {
                items.push("contents");
            }
            if !marks.is_empty() {
                items.push("bookmarks");
            }
            if !reader.page_images().is_empty() {
                items.push("image");
            }
            let marked = marks.iter().any(|m| reader.holds(m.at, false));
            items.extend(["goto", if marked { "unbookmark" } else { "bookmark" }, "settings", "details"]);
            items
        }
        _ => alloc::vec!["settings", "library"],
    }
}

/// What Go to page counts in for `reader`: pages (from 1) once their
/// counts are known, else percent (from 0).
fn goto_range<F: inkfall_epub::Source>(reader: &EpubReader<F>) -> (usize, usize) {
    match reader.page_number() {
        Some((_, total)) => (1, total),
        None => (0, 100),
    }
}

/// Height of the image viewer's top bar; the picture gets the rest.
const VIEWER_BAR: u32 = 64;

/// How much bigger an image may be shown than it is: past this, enlarged
/// pixels are just blocks.
const VIEWER_ZOOM: f32 = 3.0;

/// The scale an image `w` x `h` is shown at in `aw` x `ah`.
fn viewer_scale((w, h): (u32, u32), (aw, ah): (u32, u32)) -> f32 {
    (aw as f32 / w.max(1) as f32).min(ah as f32 / h.max(1) as f32).min(VIEWER_ZOOM)
}

/// The viewer's room for a picture, upright or turned (before turning).
fn viewer_room(sideways: bool) -> (u32, u32) {
    let h = HEIGHT - VIEWER_BAR;
    if sideways { (h, WIDTH) } else { (WIDTH, h) }
}

/// Whether an image shows clearly bigger turned on its side (a wide one).
fn better_sideways(size: (u32, u32)) -> bool {
    viewer_scale(size, viewer_room(true)) > viewer_scale(size, viewer_room(false)) * 1.15
}

/// An image's picture for the viewer: as big as it fits (at most
/// [`VIEWER_ZOOM`] times), leveled as on the page, turned a quarter
/// clockwise if `sideways`.
fn viewer_picture(bytes: &[u8], sideways: bool) -> Option<Gray> {
    let (sw, sh) = Gray::size(bytes)?;
    let scale = viewer_scale((sw, sh), viewer_room(sideways));
    let (w, h) = (((sw as f32 * scale) as u32).max(1), ((sh as f32 * scale) as u32).max(1));
    let g = Gray::decode_resized(bytes, w, h)?.leveled();
    Some(if sideways { g.turned() } else { g })
}

/// Entries of the table of contents shown at a time.
const CONTENTS_ROWS: usize = 10;

/// Stretches the Go to page bar is tapped in (`seek:0` to `seek:19`).
const SEEK_STEPS: usize = 20;

/// The Settings screen's page the `i`th of [`Setting::LISTED`] is on:
/// 0 for text, 1 for controls; past them, the plugins' page, 2.
fn settings_page(i: usize) -> usize {
    if i >= Setting::LISTED.len() { 2 } else { (i >= Setting::TEXT.len()) as usize }
}

/// Bump whenever typesetting changes what lands on a page: it invalidates
/// every cached page count.
const LAYOUT_VERSION: u64 = 10;

/// Where page counting runs (see [`crate::count`]), and the book it's on.
enum Counting<F> {
    /// Here, in idle time: the book (by index) and how far it got.
    Here(Option<(usize, alloc::boxed::Box<Counter<F>>)>),
    /// On another thread or core: the book asked for (request id, index),
    /// and what it was told to hold off.
    Away { service: alloc::boxed::Box<dyn CountService>, asked: Option<(u32, usize)>, paused: Pause },
}

/// Where typefaces are converted, and the folder it's on.
enum Converting<F> {
    /// Nowhere: they wait.
    Off,
    /// Here, in idle time.
    Here(alloc::boxed::Box<dyn Converter>, Option<FolderJob<F>>),
    /// By the worker that counts pages: the folder asked for, and the
    /// percent it last told.
    Away(Option<(String, u8)>),
}

/// The keyboard, asking something for a plugin.
struct Typing {
    board: Keyboard,
    title: String,
    /// The words on its last key, if not "Done".
    done: Option<String>,
    /// The plugin had no view showing: there's only the keyboard.
    alone: bool,
}

/// The web server that receives books, as the runner tells it (see
/// [`App::set_server`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Server {
    Off,
    /// `address`: where it is, without `http://`; `name`: the same by name
    /// (`inkfall.local`), if the network was told one; `code`: the digits
    /// it asks for.
    On { address: String, name: Option<String>, code: String },
    /// Why it couldn't be started.
    Failed(String),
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
                write_position(&mut w, p);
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
            1 => Spot::Epub(read_position(&mut r)?),
            _ => return None,
        };
        let percent = r.u8()?.min(100);
        let (n, t) = (r.u32()? as usize, r.u32()? as usize);
        r.done().then_some(Self { spot, percent, page: (t > 0).then_some((n, t)) })
    }
}

/// A place in a book, in a saved-state record.
fn write_position(w: &mut cache::Writer, p: Position) {
    w.u32(p.spine as u32);
    w.u32(p.block as u32);
    w.u32(p.offset as u32);
}

/// [`write_position`]'s. Version 1 records have no offset: they meant the
/// last page starting in the block, which the largest offset still gives.
fn read_position(r: &mut cache::Reader) -> Option<Position> {
    let (spine, block) = (r.u32()? as usize, r.u32()? as usize);
    let offset = if r.version() >= 2 { r.u32()? as usize } else { usize::MAX };
    Some(Position { spine, block, offset })
}

/// A page the reader marked in a book.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Bookmark {
    at: Position,
    percent: u8,
    /// (page, total pages), when page counts were known.
    page: Option<(usize, usize)>,
    /// The words the page starts with.
    label: String,
}

impl Bookmark {
    const MAGIC: &[u8; 4] = b"IKBM";

    fn encode_all(marks: &[Bookmark]) -> Vec<u8> {
        let mut w = cache::Writer::state(Self::MAGIC);
        w.u32(marks.len() as u32);
        for m in marks {
            write_position(&mut w, m.at);
            w.u8(m.percent);
            let (n, t) = m.page.unwrap_or((0, 0));
            w.u32(n as u32);
            w.u32(t as u32);
            w.str(&m.label);
        }
        w.0
    }

    fn decode_all(data: &[u8]) -> Option<Vec<Bookmark>> {
        let mut r = cache::Reader::state(data, Self::MAGIC)?;
        let n = r.u32()? as usize;
        let mut out = Vec::with_capacity(n.min(1000));
        for _ in 0..n.min(10_000) {
            let at = read_position(&mut r)?;
            let percent = r.u8()?.min(100);
            let (n, t) = (r.u32()? as usize, r.u32()? as usize);
            out.push(Bookmark { at, percent, page: (t > 0).then_some((n, t)), label: r.str()? });
        }
        r.done().then_some(out)
    }
}

/// Bookmarks listed a page at a time.
const MARK_ROWS: usize = 8;

/// After following a link, a tap in the page's top left corner goes back.
fn back_zone(x: u16, y: u16) -> bool {
    x < 180 && y < 56
}

/// A tap in the page's top right corner bookmarks it (or takes the mark off).
fn mark_zone(x: u16, y: u16) -> bool {
    x as u32 >= WIDTH - 72 && y < 72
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

    /// Minutes to read `pages` more pages (rounded up), once there's
    /// enough to go on. The footer script words it.
    fn minutes_left(&self, pages: usize) -> Option<u64> {
        if self.samples < Self::SHOWN_AFTER || pages == 0 {
            return None;
        }
        Some((pages as u64 * self.ms_per_page as u64).div_ceil(60_000))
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
    fonts: Rc<Fonts>,
    /// The screens' scripts, or why they couldn't be loaded.
    ui: RefCell<Result<Ui, String>>,
    hyph: Hyphenator,
    books: Vec<BookInfo>,
    screen: Screen<S::File>,
    policy: RefreshPolicy,
    /// Where each book (by file) was left, for resuming and library progress.
    progress: BTreeMap<String, Progress>,
    /// Books whose progress changed since it was last written to the card.
    unsaved: BTreeSet<String>,
    /// Where the page each book was left at lies in its document, for books
    /// in `unsaved` (written to the cache with the position).
    hints: BTreeMap<String, PageHint>,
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
    counting: Counting<S::File>,
    /// The last count request's id.
    count_id: u32,
    /// Fingerprint of everything that decides page breaks.
    layout: u64,
    /// The screen `draw_ahead` drew: (book, document, page).
    ahead: Option<(usize, usize, usize)>,
    /// The library tab showing (kept while a book is open).
    tab: Tab,
    /// Battery charge in percent, if known.
    battery: Option<u8>,
    settings: Settings,
    /// Favourite books, by file.
    favorites: BTreeSet<String>,
    /// The shelf's order, and the books opened, the last one first: the sleep
    /// screen's cover, and what's being read.
    shelf: sort::Shelf,
    /// The library offers the orders to choose from, in place of its tabs.
    sorting: bool,
    /// The sleep screen's cover, full screen.
    sleep_cover: Option<Gray>,
    /// The image viewer's picture, while it's open.
    picture: Option<Gray>,
    /// The detail page's large cover (book, cover if it has one), loaded
    /// while that page shows and dropped when it doesn't.
    detail_cover: Option<(usize, Option<Bitmap>)>,
    /// The open EPUB's bookmarks, in reading order.
    marks: Vec<Bookmark>,
    /// Where a followed link was (book, place), to go back to.
    link_back: Option<(usize, Position)>,
    /// The dictionaries on the card, found at the first lookup.
    dicts: Option<Vec<dict::Dictionary>>,
    /// Converts typefaces dropped on the card as TTF/OTF, if the runner
    /// has given a way to.
    converting: Converting<S::File>,
    /// Typeface folders still to convert.
    font_queue: VecDeque<String>,
    /// Why the last conversion failed, for Settings.
    font_error: Option<String>,
    /// The percent of it last drawn: Settings and quick settings redraw
    /// when it has moved on.
    font_shown: Option<u8>,
    /// The plugins found (built in and on the card), in load order: the
    /// order Settings lists them in.
    plugin_sources: Vec<PluginSource>,
    /// Plugins turned off in Settings, by id.
    plugins_off: BTreeSet<String>,
    /// What each plugin saved last, by id: loaded with it.
    plugin_saved: BTreeMap<String, String>,
    /// Plugins that asked to save their data, not written yet.
    plugins_unsaved: BTreeSet<String>,
    /// Events to tell the plugins when idle: (event, what comes with it).
    pending: VecDeque<(&'static str, Value)>,
    /// A book being received (see [`start_upload`](Self::start_upload)).
    upload: Option<books::Upload>,
    /// The web server, if the runner can run one.
    server: Option<Server>,
    /// Wi-Fi, if the runner has a radio.
    wifi: Option<wifi::Wifi>,
    /// Titles of the books received since Send books was opened.
    received: Vec<String>,
}

impl<S: Storage> App<S> {
    pub fn new(mut storage: S, fonts: Fonts) -> Self {
        let saved = storage.read_cache(Settings::FILE);
        let mut settings = saved.as_deref().map(Settings::decode).unwrap_or_default();
        // The typeface by name (its number changes as folders come and go);
        // one that has gone from the card, or none saved: the default.
        settings.typeface = saved.as_deref().and_then(crate::settings::saved_typeface).and_then(|n| fonts.find_typeface(&n)).unwrap_or(fonts.default_typeface());
        fonts.set_typeface(settings.typeface);
        storage.delete(books::PART); // an upload the power went off on
        let books = library::scan(&mut storage);
        let layout = layout_fingerprint(&fonts, &page_box(&settings));
        // Book text is most of what's drawn: its glyphs get the fast memory.
        for f in fonts.books.iter().flat_map(|b| b.faces.all()) {
            f.prefer_fast_memory();
        }
        let fonts = Rc::new(fonts);
        // Screens from the card replace the built-in ones, if they load.
        let ui = storage
            .read(UI_OVERRIDE)
            .and_then(|b| String::from_utf8(b).ok())
            .and_then(|src| Ui::load(fonts.clone(), &src, UI_OVERRIDE, Origin::Card).ok())
            .map_or_else(|| Ui::builtin(fonts.clone()), Ok);
        let plugin_sources = find_plugins(&mut storage);
        let plugins_off: BTreeSet<String> =
            storage.read_cache(PLUGINS_OFF).map(|d| String::from_utf8_lossy(&d).lines().filter(|l| !l.is_empty()).map(String::from).collect()).unwrap_or_default();
        let plugin_saved: BTreeMap<String, String> = plugin_sources
            .iter()
            .filter_map(|p| Some((p.id.clone(), String::from_utf8(storage.read_cache(&plugin_data_key(&p.id))?).ok()?)))
            .collect();
        let mut progress = BTreeMap::new();
        for b in &books {
            if let Some(p) = storage.read_cache(&cache::key(&b.file, "read")).and_then(|d| Progress::decode(&d)) {
                progress.insert(b.file.clone(), p);
            }
        }
        let (pages, queue) = load_page_counts(&mut storage, &books, layout);
        let mut lines = |key| storage.read_cache(key).map(|d| String::from_utf8_lossy(&d).lines().map(String::from).collect::<Vec<_>>());
        let favorites = lines(FAVORITES).unwrap_or_default().into_iter().filter(|f| books.iter().any(|b| &b.file == f)).collect();
        let shelf = sort::Shelf::load(&mut storage, &books);
        let speed = storage.read_cache(Speed::FILE).and_then(|d| Speed::decode(&d)).unwrap_or_default();
        Self {
            storage,
            fonts,
            ui: RefCell::new(ui),
            hyph: Hyphenator::english(),
            books,
            screen: Screen::Library { anchor: 0 },
            policy: RefreshPolicy::new(settings.full_every),
            speed,
            shown_speed: speed,
            progress,
            unsaved: BTreeSet::new(),
            hints: BTreeMap::new(),
            now: None,
            turned_at: None,
            pages,
            queue,
            counting: Counting::Here(None),
            count_id: 0,
            layout,
            ahead: None,
            tab: Tab::Library,
            battery: None,
            settings,
            favorites,
            shelf,
            sorting: false,
            sleep_cover: None,
            picture: None,
            detail_cover: None,
            marks: Vec::new(),
            link_back: None,
            dicts: None,
            converting: Converting::Off,
            font_queue: VecDeque::new(),
            font_error: None,
            font_shown: None,
            plugin_sources,
            plugins_off,
            plugin_saved,
            plugins_unsaved: BTreeSet::new(),
            pending: VecDeque::new(),
            upload: None,
            server: None,
            wifi: None,
            received: Vec::new(),
        }
        .loaded()
    }

    /// With its plugins loaded: they're loaded from what the app found.
    fn loaded(mut self) -> Self {
        let ui = core::mem::replace(self.ui.get_mut(), Err(String::new()));
        *self.ui.get_mut() = self.with_plugins(ui);
        self.arrange_shelf();
        self
    }

    /// Convert typefaces dropped on the card as TTF/OTF with `c`, in the
    /// background (see [`Self::tick`]): those found at start now, each
    /// listed when it's done. Settings and quick settings show how far.
    pub fn set_converter(&mut self, c: alloc::boxed::Box<dyn Converter>) {
        self.font_queue = self.fonts.waiting.iter().cloned().collect();
        self.converting = Converting::Here(c, None);
    }

    /// Have the worker that counts pages convert them instead: call after
    /// [`set_count_service`](Self::set_count_service), with a worker that
    /// can ([`crate::count::Worker::converting`]).
    pub fn convert_away(&mut self) {
        debug_assert!(matches!(self.counting, Counting::Away { .. }), "no worker to convert");
        self.font_queue = self.fonts.waiting.iter().cloned().collect();
        self.converting = Converting::Away(None);
    }

    /// The typeface being converted and how far it is (percent), if any.
    pub fn font_progress(&self) -> Option<(&str, u8)> {
        match &self.converting {
            Converting::Off => None,
            Converting::Here(converter, job) => job.as_ref().map(|j| (j.name(), j.percent(&**converter))),
            Converting::Away(asked) => asked.as_ref().map(|(name, percent)| (name.as_str(), *percent)),
        }
    }

    /// Is converting waiting on work here: a folder to convert, or to hand on?
    fn converting_pending(&self) -> bool {
        match &self.converting {
            Converting::Off => false,
            Converting::Here(_, job) => job.is_some() || !self.font_queue.is_empty(),
            Converting::Away(asked) => asked.is_none() && !self.font_queue.is_empty(),
        }
    }

    /// One small piece of converting typefaces, if there's any to do here
    /// (or a folder to hand on): `Some` with the refresh it needs (Settings
    /// or quick settings showing progress that moved on).
    fn convert_step(&mut self) -> Option<Option<RefreshMode>> {
        if !self.converting_pending() {
            return None;
        }
        let done = match &mut self.converting {
            Converting::Off => return None,
            Converting::Here(converter, Some(job)) => match job.step(&mut self.storage, &mut **converter) {
                Ok(false) => None,
                Ok(true) => Some((String::from(job.name()), Ok(()))),
                Err(e) => Some((String::from(job.name()), Err(e))),
            },
            Converting::Here(_, job) => {
                *job = FolderJob::start(&mut self.storage, &self.font_queue.pop_front()?);
                if job.is_some() {
                    self.font_error = None;
                }
                None
            }
            Converting::Away(asked) => {
                let Counting::Away { service, .. } = &mut self.counting else { return None };
                let name = self.font_queue.pop_front()?;
                service.send(ToWorker::Convert(name.clone()));
                *asked = Some((name, 0));
                self.font_error = None;
                None
            }
        };
        if let Some((name, result)) = done {
            self.converted(&name, result);
        }
        Some(self.font_redraw())
    }

    /// Typeface folder `name` is converted, or couldn't be.
    fn converted(&mut self, name: &str, result: Result<(), String>) {
        match &mut self.converting {
            Converting::Off => {}
            Converting::Here(_, job) => *job = None,
            Converting::Away(asked) => *asked = None,
        }
        match result {
            Ok(()) => self.add_typeface(name),
            Err(e) => self.font_error = Some(alloc::format!("{name}: {e}")),
        }
    }

    /// News from the worker of the typeface it's converting.
    fn font_news(&mut self, news: FontNews) -> Option<RefreshMode> {
        let Converting::Away(Some((name, percent))) = &mut self.converting else { return None };
        if *name != news.name {
            return None;
        }
        match news.state {
            FontState::Percent(p) => *percent = p,
            FontState::Done => self.converted(&news.name, Ok(())),
            FontState::Failed(e) => self.converted(&news.name, Err(e)),
        }
        self.font_redraw()
    }

    /// List typeface folder `name`, just converted.
    fn add_typeface(&mut self, name: &str) {
        let inside = self.storage.list_dir(&alloc::format!("fonts/{name}"));
        match Fonts::typeface_faces(&mut self.storage, name, &inside) {
            Ok(Some(faces)) if self.fonts.books.len() < MAX_TYPEFACES => self.fonts.books.push(Typeface { name: name.into(), faces }),
            Ok(_) => {}
            Err(e) => self.font_error = Some(alloc::format!("{name}: {e}")),
        }
    }

    /// The refresh conversion progress needs: when Settings or quick
    /// settings shows it and it has moved a step, or ended.
    fn font_redraw(&mut self) -> Option<RefreshMode> {
        let now = self.font_progress().map(|(_, p)| p / PROGRESS_STEP * PROGRESS_STEP);
        if now == self.font_shown {
            return None;
        }
        self.font_shown = now;
        matches!(self.screen, Screen::Settings { .. } | Screen::Quick { .. }).then(|| self.policy.decide(RefreshMode::Fast))
    }

    /// What Settings and quick settings say about converting typefaces:
    /// `name` and `percent` while one is, `error` after one failed.
    fn converting_state(&self) -> Option<Table> {
        let mut t = Table::new();
        if let Some((name, percent)) = self.font_progress() {
            t.set("name", name).set("percent", percent as Integer);
        } else if let Some(e) = &self.font_error {
            t.set("error", e.as_str());
        } else {
            return None;
        }
        Some(t)
    }

    /// Is background work (page counting, converting typefaces) still pending?
    pub fn busy(&self) -> bool {
        self.plugins_busy()
            || self.converting_pending()
            || (self.counting_pending() && !holding_ahead(&self.screen))
            || !self.unsaved.is_empty()
            || matches!(&self.screen, Screen::Epub { reader, .. } if reader.partial())
            || matches!(&self.screen, Screen::Epub { reader, .. } if reader.wants_look_ahead())
    }

    /// When the app next has something to do by itself (a plugin's timer),
    /// on [`set_time`](Self::set_time)'s clock: with nothing else to do,
    /// the runner may sleep until then, or until input. None on the sleep
    /// screen: timers don't wake a sleeping reader.
    pub fn deadline(&self) -> Option<u64> {
        if matches!(self.screen, Screen::Sleep { .. }) {
            return None;
        }
        self.ui.borrow().as_ref().ok()?.next_timer()
    }

    /// Draw the screen the next page turn will show into `spare`, while the
    /// panel is busy with this one. Returns false if there's nothing to draw
    /// (not reading, already drawn, or the next page isn't laid out yet).
    ///
    /// After [`handle`](Self::handle), [`prepared`](Self::prepared) says
    /// whether `spare` holds the new screen: then show it instead of rendering.
    pub fn draw_ahead(&mut self, spare: &mut Framebuffer) -> bool {
        let Screen::Epub { book, reader } = &mut self.screen else { return false };
        let Some(key) = reader.next_key() else { return false };
        let key = (*book, key.0, key.1);
        if self.ahead == Some(key) {
            return false;
        }
        // Its images first: decoded here, while the panel is busy, not in
        // the turn that showed this page.
        reader.prepare_next_images();
        let Screen::Epub { book, reader } = &self.screen else { return false };
        let _ = spare.clear(PAPER);
        if !reader.render_next(spare, &*self.fonts) {
            return false;
        }
        if let Some(f) = reader.next_footer() {
            let marked = self.marks.iter().any(|m| reader.holds(m.at, true));
            self.render_footer(spare, &self.books[*book], reader, f, marked, true);
        }
        self.fonts.trim(GLYPH_BUDGET);
        self.ahead = Some(key);
        true
    }

    /// Does the buffer filled by [`draw_ahead`](Self::draw_ahead) show the
    /// current screen? (Call once after `handle`; it forgets the prediction.)
    pub fn prepared(&mut self) -> bool {
        let ahead = self.ahead.take();
        matches!(&self.screen, Screen::Epub { book, reader } if ahead == Some((*book, reader.key().0, reader.key().1)))
    }

    /// Do a piece of background work, all of one step of it (a document
    /// laid out, a book's document counted): [`tick_within`](Self::tick_within)
    /// with no time limit.
    pub fn tick(&mut self) -> Option<RefreshMode> {
        self.tick_within(&mut || false)
    }

    /// Do background work until `out_of_time` says stop, asked between
    /// small pieces (a few dozen elements of a document parsed, a block
    /// typeset), so an event never waits long behind it. Call when idle,
    /// again while [`busy`](Self::busy). Returns a refresh if what's on
    /// screen changed (page numbers became exact).
    pub fn tick_within(&mut self, out_of_time: &mut dyn FnMut() -> bool) -> Option<RefreshMode> {
        // Save where the reader is first: one small write.
        if !self.unsaved.is_empty() {
            self.save_progress();
            return None;
        }
        // Then the plugins: what happened, timers, their data.
        if let Some(refresh) = self.plugin_step() {
            return refresh.map(|m| self.policy.decide(m));
        }
        // A book reopened at a page laid out alone: lay out the rest of
        // its document before anything else needs it.
        if let Screen::Epub { reader, .. } = underneath(&mut self.screen)
            && reader.partial()
        {
            reader.work(&Typeset { fonts: &self.fonts, hyph: &self.hyph }, out_of_time);
            return None;
        }
        // Then reading: lay out the next document before it's needed.
        if let Screen::Epub { reader, .. } = &mut self.screen
            && reader.wants_look_ahead()
        {
            reader.work(&Typeset { fonts: &self.fonts, hyph: &self.hyph }, out_of_time);
            return None;
        }
        // Then a typeface being converted: someone is waiting for it.
        if let Some(refresh) = self.convert_step() {
            return refresh;
        }
        if holding_ahead(&self.screen) {
            return None; // counting resumes in the next chapter
        }
        self.count_step(out_of_time)
    }

    /// Count pages elsewhere from now on (another thread or core: see
    /// [`crate::count::Worker`]), through `service`. A book being counted
    /// here starts over there. Call [`collect`](Self::collect) often (the
    /// runner's idle does) to take its results.
    pub fn set_count_service(&mut self, service: alloc::boxed::Box<dyn CountService>) {
        self.requeue_count();
        self.counting = Counting::Away { service, asked: None, paused: Pause::Nothing };
    }

    /// Is counting waiting on work here: a book to count, or to hand on?
    fn counting_pending(&self) -> bool {
        match &self.counting {
            Counting::Here(job) => job.is_some() || !self.queue.is_empty(),
            Counting::Away { asked, .. } => asked.is_none() && !self.queue.is_empty(),
        }
    }

    /// The book being counted, if any.
    fn counting_book(&self) -> Option<usize> {
        match &self.counting {
            Counting::Here(job) => job.as_ref().map(|(i, _)| *i),
            Counting::Away { asked, .. } => asked.map(|(_, i)| i),
        }
    }

    /// Stop counting the book in progress (the page shape changed).
    fn cancel_count(&mut self) {
        match &mut self.counting {
            Counting::Here(job) => *job = None,
            Counting::Away { service, asked, .. } => {
                if asked.take().is_some() {
                    service.send(ToWorker::Cancel);
                }
            }
        }
    }

    /// Stop counting the book in progress, to count it again later (first).
    fn requeue_count(&mut self) {
        if let Some(i) = self.counting_book() {
            self.cancel_count();
            self.queue.push_front(i);
        }
    }

    /// A request to count book `i` with the page shape now.
    fn count_request(&mut self, i: usize) -> CountRequest {
        self.count_id = self.count_id.wrapping_add(1);
        let typeface = self.fonts.typeface_name(self.fonts.current_typeface()).into();
        CountRequest { id: self.count_id, file: self.books[i].file.clone(), layout: self.layout, pbox: page_box(&self.settings), typeface }
    }

    /// Counting's share of [`tick_within`](Self::tick_within): here, count
    /// until `out_of_time`; away, ask for the next book.
    fn count_step(&mut self, out_of_time: &mut dyn FnMut() -> bool) -> Option<RefreshMode> {
        if self.counting_book().is_none() {
            let i = self.queue.pop_front()?;
            if self.pages.contains_key(&self.books[i].file) {
                return None;
            }
            let req = self.count_request(i);
            match &mut self.counting {
                Counting::Here(job) => match Counter::start(&mut self.storage, req) {
                    Ok(c) => *job = Some((i, alloc::boxed::Box::new(c))),
                    Err(_) => return None, // can't be opened: left uncounted
                },
                Counting::Away { service, asked, .. } => {
                    *asked = Some((req.id, i));
                    service.send(ToWorker::Count(req));
                    return None;
                }
            }
        }
        let Counting::Here(job) = &mut self.counting else { return None };
        let (_, counter) = job.as_mut()?;
        if !counter.step(&Typeset { fonts: &self.fonts, hyph: &self.hyph }, out_of_time) {
            return None;
        }
        let (i, counter) = job.take()?;
        self.counted(i, (*counter).finish())
    }

    /// Have the worker elsewhere pause while an event is handled and its screen
    /// drawn: the cores share the heap's lock, the card and PSRAM, and the
    /// reader is waiting. [`collect`](Self::collect), when idle, lets it go on.
    fn hush_count(&mut self) {
        let converting = matches!(self.converting, Converting::Away(Some(_)));
        if let Counting::Away { service, asked, paused } = &mut self.counting
            && (asked.is_some() || converting)
            && *paused != Pause::All
        {
            *paused = Pause::All;
            service.send(ToWorker::Pause(Pause::All));
        }
    }

    /// Take what the worker elsewhere has to tell (books counted, how a
    /// typeface goes), and have it hold off counting while the heap is
    /// short. Returns a refresh if what's on screen changed. Nothing to do
    /// when counting runs here.
    pub fn collect(&mut self) -> Option<RefreshMode> {
        let hold = if holding_ahead(&self.screen) { Pause::Counting } else { Pause::Nothing };
        if let Counting::Away { service, paused, .. } = &mut self.counting
            && hold != *paused
        {
            *paused = hold;
            service.send(ToWorker::Pause(hold));
        }
        // All of it: the worker wakes the runner once for several.
        let mut refresh = None;
        while let Counting::Away { service, asked, .. } = &mut self.counting
            && let Some(news) = service.poll()
        {
            let more = match news {
                FromWorker::Font(f) => self.font_news(f),
                // Results of requests since withdrawn are dropped.
                FromWorker::Counted(c) => match *asked {
                    Some((id, i)) if c.id == id => {
                        *asked = None;
                        self.counted(i, c)
                    }
                    _ => None,
                },
            };
            refresh = stronger(refresh, more);
        }
        refresh
    }

    /// Book `i` counted: its counts cached, kept, and given to the reader
    /// if it's open. Returns a refresh if what's on screen changed.
    fn counted(&mut self, i: usize, c: Counted) -> Option<RefreshMode> {
        if c.layout != self.layout || c.file != self.books[i].file {
            return None;
        }
        let mut counts = c.counts?;
        let file = c.file;
        if let Some(st) = c.stamp {
            self.storage.write_cache(&cache::key(&file, "pages"), &cache::write_pages(st, self.layout, &counts));
            self.storage.write_cache(&cache::key(&file, "starts"), &cache::write_starts(st, self.layout, &counts.starts));
        }
        // Only the reader keeps where pages start (and only if it's this book).
        let starts = core::mem::take(&mut counts.starts);
        // The reader gets them even under its menu; screens showing page
        // numbers redraw.
        let shown = match &self.screen {
            Screen::Detail { book, .. } => *book == i,
            Screen::Epub { .. } | Screen::Menu { .. } | Screen::Contents { .. } | Screen::GoTo { .. } | Screen::Quick { .. } => {
                reading_book(&self.screen) == Some(i)
            }
            _ => false,
        };
        if let Screen::Epub { book, reader } = underneath(&mut self.screen)
            && *book == i
        {
            reader.set_page_counts(PageCounts { starts, ..counts.clone() });
            self.ahead = None; // its footer had no page numbers
        }
        // Go to page was choosing a percent: now it's a page.
        if let Screen::GoTo { value, reading, .. } = &mut self.screen
            && let Screen::Epub { book, reader } = &**reading
            && *book == i
            && let Some((_, total)) = reader.page_number()
        {
            *value = (total * (*value).min(100) / 100).clamp(1, total);
        }
        self.pages.insert(file, counts);
        shown.then(|| self.policy.decide(RefreshMode::Fast))
    }

    /// Take up the page shape the settings make now, if it changed: page
    /// counts are looked up again (cached ones from an earlier visit to the
    /// same shape are kept), the rest recounted. Returns whether it changed.
    fn use_layout(&mut self) -> bool {
        let layout = layout_fingerprint(&self.fonts, &page_box(&self.settings));
        if layout == self.layout {
            return false;
        }
        self.layout = layout;
        self.cancel_count();
        (self.pages, self.queue) = load_page_counts(&mut self.storage, &self.books, layout);
        true
    }

    /// Count this book's pages next (the reader is looking at it).
    fn prioritize(&mut self, i: usize) {
        if self.pages.contains_key(&self.books[i].file) || self.counting_book() == Some(i) {
            return;
        }
        self.requeue_count();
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
        matches!(
            self.screen,
            Screen::Library { .. }
                | Screen::Detail { .. }
                | Screen::Settings { .. }
                | Screen::Send { .. }
                | Screen::Wifi { .. }
                | Screen::Search { .. }
                | Screen::Menu { .. }
                | Screen::Contents { .. }
                | Screen::Image { .. }
                | Screen::GoTo { .. }
                | Screen::Bookmarks { .. }
                | Screen::Note { .. }
                | Screen::Plugin { .. }
                | Screen::Quick { .. }
        )
            .then(|| self.policy.decide(RefreshMode::Fast))
    }

    /// The books the library's current tab lists, as indices into `books`.
    fn shelf(&self) -> Vec<usize> {
        self.shelf
            .order
            .iter()
            .copied()
            .filter(|&i| match self.tab {
                Tab::Library => true,
                Tab::Reading => self.progress.get(&self.books[i].file).is_some_and(|p| p.percent < 100),
                Tab::Favorites => self.favorites.contains(&self.books[i].file),
            })
            .collect()
    }

    /// An action on the library screen, showing the page that holds `anchor`.
    /// Nothing is selected: Next and Prev turn the shelf's pages.
    fn library_event(&mut self, action: Action, anchor: usize) -> Option<RefreshMode> {
        let tapped = match action {
            Action::Tap { x, y } => self.tap_action(x, y),
            _ => None,
        };
        // Whatever comes next puts the orders away.
        let sorting = core::mem::take(&mut self.sorting);
        if sorting && (action == Action::Back || matches!(action, Action::Tap { .. }) && tapped.is_none()) {
            return Some(RefreshMode::Full);
        }
        match action {
            Action::Next => self.shelf_page(anchor, true),
            Action::Prev => self.shelf_page(anchor, false),
            // There's no level above the library: Back steps through the tabs.
            Action::Back => self.switch_tab(self.tab.next(), anchor),
            // What was tapped is whatever the screen's script put there.
            Action::Tap { .. } => {
                let action = tapped?;
                if action == "sort" {
                    self.sorting = !sorting;
                    return Some(RefreshMode::Full);
                }
                if let Some(sort) = action.strip_prefix("sort:") {
                    // From the first page, unless it's as it was.
                    let first = if self.sort_by(sort::Sort::from_name(sort)?) { self.shelf().first().copied().unwrap_or(anchor) } else { anchor };
                    return Some(self.go_library(first));
                }
                if let Some(tab) = action.strip_prefix("tab:") {
                    return self.switch_tab(Tab::from_name(tab)?, anchor);
                }
                if action == "nav:settings" {
                    return Some(self.go_settings(anchor));
                }
                if action == "nav:search" {
                    self.screen = Screen::Search { board: Keyboard::default(), typing: true, page: 0, library: anchor };
                    return Some(RefreshMode::Full);
                }
                if action == "nav:send" {
                    return self.go_send(anchor);
                }
                let i: usize = action.strip_prefix("book:")?.parse().ok()?;
                if i >= self.books.len() {
                    return None;
                }
                self.activate(i)
            }
            _ => None,
        }
    }

    /// Turn the shelf a page on from the one holding `anchor` (back, if not
    /// `forward`); nothing past either end.
    fn shelf_page(&mut self, anchor: usize, forward: bool) -> Option<RefreshMode> {
        let shelf = self.shelf();
        let per = self.shelf_page_size(anchor);
        let page = shelf.iter().position(|&i| i == anchor).unwrap_or(0) / per;
        let to = if forward { page + 1 } else { page.checked_sub(1)? };
        let first = *shelf.get(to * per)?;
        self.screen = Screen::Library { anchor: first };
        Some(RefreshMode::Full)
    }

    /// Covers on a page of the shelf: the screens script lays them out, so
    /// it says (`screens.library_page_size`); 6 if it can't.
    fn shelf_page_size(&self, anchor: usize) -> usize {
        let state = self.library_state(anchor);
        self.page_size_of("library_page_size", state, 6)
    }

    /// How many fit on a page, as the screens' script says (`or`, if it
    /// doesn't).
    fn page_size_of(&self, f: &str, state: Table, or: usize) -> usize {
        let n = match self.ui.borrow_mut().as_mut() {
            Ok(ui) => ui.call_screen(f, state).ok().and_then(|v| v.as_integer()),
            Err(_) => None,
        };
        n.filter(|&n| n > 0).map_or(or, |n| n as usize)
    }

    /// Show `tab`, on the page holding `selected` if it's listed there.
    fn switch_tab(&mut self, tab: Tab, selected: usize) -> Option<RefreshMode> {
        if tab == self.tab {
            return None;
        }
        self.tab = tab;
        let shelf = self.shelf();
        let keep = shelf.contains(&selected) || shelf.is_empty();
        self.screen = Screen::Library { anchor: if keep { selected } else { shelf[0] } };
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
        self.hush_count();
        let before = self.watch();
        let refresh = self.apply(ev);
        self.load_detail_cover();
        stronger(refresh, self.notice(before))
    }

    /// Have the large cover loaded if the detail page shows (also under the
    /// quick menu); else none.
    fn load_detail_cover(&mut self) {
        let screen = match &self.screen {
            Screen::Quick { back, .. } => &**back,
            s => s,
        };
        let want = match screen {
            Screen::Detail { book, .. } => Some(*book),
            _ => None,
        };
        if self.detail_cover.as_ref().map(|&(b, _)| b) == want {
            return;
        }
        self.detail_cover = None; // drop the old one first
        self.detail_cover = want.map(|b| (b, library::cover(&mut self.storage, &self.books[b])));
    }

    fn apply(&mut self, ev: Event) -> Option<RefreshMode> {
        if ev == Event::Sleep {
            return self.sleep();
        }
        // Whatever the event does, it acts on the whole document.
        if let Screen::Epub { reader, .. } = underneath(&mut self.screen) {
            reader.complete(&Typeset { fonts: &self.fonts, hyph: &self.hyph });
        }
        if let Screen::Sleep { .. } = self.screen {
            // Any event wakes, to the screen as it was.
            let Screen::Sleep { back, .. } = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 }) else { unreachable!() };
            self.screen = *back;
            self.sleep_cover = None;
            self.ahead = None;
            return Some(self.policy.decide(RefreshMode::Full));
        }
        let ctx = match self.screen {
            Screen::Epub { .. } | Screen::Reader { .. } => Context::Reading,
            Screen::Quick { .. } => Context::Quick,
            Screen::Library { .. } => Context::Shelf,
            _ => Context::Menus,
        };
        let action = controls::action(ev, ctx, &self.settings)?;
        self.act(action)
    }

    /// Do what `action` asks on the screen showing.
    fn act(&mut self, action: Action) -> Option<RefreshMode> {
        // Actions that mean the same on every screen.
        match action {
            Action::Sleep => return self.sleep(),
            Action::Refresh => return Some(self.policy.decide(RefreshMode::Full)),
            Action::Library => return self.go_home(),
            Action::QuickMenu => {
                let mode = if matches!(self.screen, Screen::Quick { .. }) { self.close_quick() } else { self.open_quick() };
                return Some(self.policy.decide(mode));
            }
            _ => {}
        }
        // On a page, plugins may take the action first (the dictionary
        // takes a long press: look_up).
        if matches!(self.screen, Screen::Epub { .. } | Screen::Reader { .. })
            && let Some((name, arg)) = plugin_action(action)
            && self.plugin_takes(name)
        {
            let took = self.plugins(|ui| ui.action(name, &arg)).unwrap_or(false);
            let requested = self.obey(0);
            if took {
                return requested.map(|m| self.policy.decide(m));
            }
        }
        if let Action::LookUp { .. } = action {
            return None; // no plugin looks words up
        }
        // A tap on a page: the corners, links and images first, then the
        // tap zones.
        let action = match (action, &self.screen) {
            (Action::Tap { x, y }, Screen::Epub { book, reader }) => {
                let book = *book;
                if mark_zone(x, y) {
                    Action::Bookmark
                } else if back_zone(x, y) && self.link_back.is_some_and(|(b, _)| b == book) {
                    let mode = self.link_return()?;
                    return Some(self.policy.decide(mode));
                } else if let Some(i) = reader.link_at(x as i32, y as i32, &Typeset { fonts: &self.fonts, hyph: &self.hyph }) {
                    let mode = self.follow_link(i)?;
                    return Some(self.policy.decide(mode));
                } else if centre_column(x)
                    && let Some(i) = reader.page_images().iter().position(|(_, r)| r.contains(embedded_graphics::prelude::Point::new(x as i32, y as i32)))
                {
                    // An image opens on its own screen.
                    let mode = self.view_images(i);
                    return Some(self.policy.decide(mode));
                } else {
                    controls::page_tap(x, y, &self.settings)
                }
            }
            (Action::Tap { x, y }, Screen::Reader { .. }) => controls::page_tap(x, y, &self.settings),
            (a, _) => a,
        };
        let requested = match &mut self.screen {
            Screen::Sleep { .. } => return None, // woken in `apply`
            Screen::Quick { focus, .. } => {
                let (f, n) = (*focus, QUICK_ITEMS.len());
                match action {
                    Action::Back => self.close_quick(),
                    Action::Next => self.focus_quick((f + 1) % n),
                    Action::Prev => self.focus_quick((f + n - 1) % n),
                    Action::Select => return self.quick_choose(QUICK_ITEMS[f], None),
                    Action::Tap { x, y } => {
                        let action = self.tap_action(x, y)?;
                        let (item, arg) = match action.split_once(':') {
                            Some((item, arg)) => (item, Some(arg)),
                            None => (action.as_str(), None),
                        };
                        let item = *QUICK_ITEMS.iter().chain(&["close"]).find(|i| **i == item)?;
                        if let (Some(i), Screen::Quick { focus, .. }) = (QUICK_ITEMS.iter().position(|i| *i == item), &mut self.screen) {
                            *focus = i;
                        }
                        return self.quick_choose(item, arg);
                    }
                    _ => return None,
                }
            }
            Screen::Library { anchor } => {
                let a = *anchor;
                self.library_event(action, a)?
            }
            Screen::Detail { book, favorite } => {
                let (b, fav) = (*book, *favorite);
                let can_read = self.books[b].problem.is_none();
                match action {
                    Action::Back => self.go_library(b),
                    // The buttons move the focus between Read and Favorites.
                    Action::Prev | Action::Next if can_read => {
                        self.screen = Screen::Detail { book: b, favorite: !fav };
                        RefreshMode::Fast
                    }
                    Action::Select if fav || !can_read => self.toggle_favorite(b),
                    Action::Select => self.open_epub(b)?,
                    Action::Tap { x, y } => match self.tap_action(x, y)?.as_str() {
                        "back" => self.go_library(b),
                        "read" => self.open_epub(b)?,
                        "favorite" => self.toggle_favorite(b),
                        _ => return None,
                    },
                    _ => return None,
                }
            }
            Screen::Search { .. } => self.search_event(action)?,
            Screen::Wifi { .. } => self.wifi_event(action)?,
            Screen::Send { library } => {
                let library = *library;
                match action {
                    Action::Back => self.go_library(library),
                    Action::Tap { x, y } => match self.tap_action(x, y)?.as_str() {
                        "back" => self.go_library(library),
                        "nav:wifi" => self.go_wifi()?,
                        _ => return None,
                    },
                    _ => return None,
                }
            }
            Screen::Menu { selected, .. } => {
                let sel = *selected;
                let Screen::Menu { reading, .. } = &self.screen else { unreachable!() };
                let items: Vec<String> = self.menu_entries(reading).into_iter().map(|(key, _, _)| key).collect();
                match action {
                    Action::Back => self.resume(None),
                    Action::Next => self.focus_item((sel + 1) % items.len()),
                    Action::Prev => self.focus_item((sel + items.len() - 1) % items.len()),
                    Action::Select => self.menu_choose(&items[sel.min(items.len() - 1)]),
                    Action::Tap { x, y } => match self.tap_action(x, y)?.as_str() {
                        "back" => self.resume(None),
                        a => {
                            let item = a.strip_prefix("item:")?;
                            let item = items.iter().find(|i| *i == item)?;
                            self.menu_choose(item)
                        }
                    },
                    _ => return None,
                }
            }
            Screen::Image { images, index, sideways, .. } => {
                let (n, i, side) = (images.len(), *index, *sideways);
                match action {
                    Action::Back => self.resume(None),
                    Action::Next if n > 1 => self.show_image((i + 1) % n, None),
                    Action::Prev if n > 1 => self.show_image((i + n - 1) % n, None),
                    Action::Select => self.show_image(i, Some(!side)),
                    Action::Tap { x, y } => match self.tap_action(x, y)?.as_str() {
                        "back" => self.resume(None),
                        "turn" => self.show_image(i, Some(!side)),
                        "image:-1" if n > 1 => self.show_image((i + n - 1) % n, None),
                        "image:1" if n > 1 => self.show_image((i + 1) % n, None),
                        _ => return None,
                    },
                    _ => return None,
                }
            }
            Screen::Note { .. } => match action {
                Action::Select => self.jump_to_note()?,
                Action::Tap { x, y } => match self.tap_action(x, y)?.as_str() {
                    "jump" => self.jump_to_note()?,
                    "close" => self.resume_fast(),
                    _ => return None,
                },
                // Anything else puts the note away.
                _ => self.resume_fast(),
            },
            Screen::Plugin { typing: Some(_), .. } => {
                let mode = self.typing_event(action)?;
                return Some(self.policy.decide(mode));
            }
            Screen::Plugin { id, .. } => {
                let id = id.clone();
                return self.view_action(&id, action);
            }
            Screen::Bookmarks { selected, .. } => {
                let (sel, n) = (*selected, self.marks.len());
                if n == 0 {
                    return Some(self.back_to_menu());
                }
                match action {
                    Action::Back => self.back_to_menu(),
                    Action::Next => self.focus_mark((sel + 1) % n),
                    Action::Prev => self.focus_mark((sel + n - 1) % n),
                    Action::Select => self.go_to_mark(sel)?,
                    Action::Tap { x, y } => {
                        let action = self.tap_action(x, y)?;
                        match action.as_str() {
                            "back" => self.back_to_menu(),
                            "page:-1" if sel >= MARK_ROWS => self.focus_mark(sel / MARK_ROWS * MARK_ROWS - MARK_ROWS),
                            "page:1" if (sel / MARK_ROWS + 1) * MARK_ROWS < n => self.focus_mark((sel / MARK_ROWS + 1) * MARK_ROWS),
                            a if a.starts_with("remove:") => self.remove_mark(a[7..].parse().ok()?),
                            a => self.go_to_mark(a.strip_prefix("mark:")?.parse().ok()?)?,
                        }
                    }
                    _ => return None,
                }
            }
            Screen::GoTo { value, typing, reading } => {
                let Screen::Epub { reader, .. } = &**reading else { return None };
                let (lo, hi) = goto_range(reader);
                let (v, typing) = (*value, *typing);
                // Buttons step a hundredth of the book.
                let step = ((hi - lo + 1) / 100).max(1);
                match action {
                    Action::Back => self.back_to_menu(),
                    Action::Next => self.set_goto((v + step).min(hi), false),
                    Action::Prev => self.set_goto(v.saturating_sub(step).max(lo), false),
                    Action::Select => self.go_to_value()?,
                    Action::Tap { x, y } => {
                        let action = self.tap_action(x, y)?;
                        match action.as_str() {
                            "back" => self.back_to_menu(),
                            "go" => self.go_to_value()?,
                            "del" => self.set_goto(if typing { v / 10 } else { 0 }, true),
                            a if a.starts_with("digit:") => {
                                let d: usize = a[6..].parse().ok()?;
                                let n = if typing { v * 10 + d } else { d };
                                self.set_goto(n.min(hi), true)
                            }
                            a if a.starts_with("seek:") => {
                                // One of SEEK_STEPS stretches of the bar: its middle.
                                let k: usize = a[5..].parse().ok()?;
                                self.set_goto(lo + (hi - lo) * (2 * k + 1) / (2 * SEEK_STEPS), false)
                            }
                            _ => return None,
                        }
                    }
                    _ => return None,
                }
            }
            Screen::Contents { selected, reading } => {
                let Screen::Epub { reader, .. } = &**reading else { return None };
                let (sel, n) = (*selected, reader.contents_len());
                match action {
                    Action::Back => self.back_to_menu(),
                    Action::Next => self.focus_entry((sel + 1) % n),
                    Action::Prev => self.focus_entry((sel + n - 1) % n),
                    Action::Select => self.go_to_entry(sel)?,
                    Action::Tap { x, y } => {
                        let action = self.tap_action(x, y)?;
                        match action.as_str() {
                            "back" => self.back_to_menu(),
                            "page:-1" if sel >= CONTENTS_ROWS => self.focus_entry(sel / CONTENTS_ROWS * CONTENTS_ROWS - CONTENTS_ROWS),
                            "page:1" if (sel / CONTENTS_ROWS + 1) * CONTENTS_ROWS < n => self.focus_entry((sel / CONTENTS_ROWS + 1) * CONTENTS_ROWS),
                            a => self.go_to_entry(a.strip_prefix("chapter:")?.parse().ok()?)?,
                        }
                    }
                    _ => return None,
                }
            }
            Screen::Settings { selected, .. } => {
                let sel = *selected;
                // The settings, then a row for each plugin.
                let listed = Setting::LISTED.len();
                let n = listed + self.plugin_count();
                match action {
                    Action::Back => self.leave_settings(),
                    Action::Next => self.focus_setting((sel + 1) % n),
                    Action::Prev => self.focus_setting((sel + n - 1) % n),
                    Action::Select if sel >= listed => self.toggle_plugin(sel - listed),
                    Action::Select => {
                        self.cycle_setting(Setting::LISTED[sel]);
                        self.settings_changed()
                    }
                    Action::Tap { x, y } => {
                        let action = self.tap_action(x, y)?;
                        if action == "back" {
                            self.leave_settings()
                        } else if action == "nav:wifi" {
                            self.go_wifi()?
                        } else if let Some(page) = action.strip_prefix("section:") {
                            // A page's tab: the focus to its first setting.
                            let first = match page {
                                "controls" => Setting::TEXT.len(),
                                "plugins" if n > listed => listed,
                                "plugins" => return None,
                                _ => 0,
                            };
                            if settings_page(first) == settings_page(sel) {
                                return None;
                            }
                            self.focus_setting(first)
                        } else if let Some(i) = action.strip_prefix("plugin:") {
                            let i: usize = i.parse().ok()?;
                            self.focus_setting(listed + i);
                            self.toggle_plugin(i)
                        } else if let Some(id) = action.strip_prefix("plugin_settings:") {
                            let id = String::from(id);
                            self.plugins(|ui| ui.hook_one(&id, "settings", &Value::Nil));
                            self.obey(0).unwrap_or(RefreshMode::Fast)
                        } else {
                            let (key, step) = action.strip_prefix("set:")?.split_once(':')?;
                            let s = Setting::from_key(key)?;
                            let i = Setting::LISTED.iter().position(|&x| x == s)?;
                            let changed = self.step_setting(s, step.parse().ok()?);
                            if let Screen::Settings { selected, .. } = &mut self.screen {
                                *selected = i;
                            }
                            if !changed && i == sel {
                                return None;
                            }
                            self.settings_changed()
                        }
                    }
                    _ => return None,
                }
            }
            Screen::Epub { book, reader } => {
                let forward = match action {
                    Action::Next => true,
                    Action::Prev => false,
                    Action::Menu => {
                        let mode = self.open_menu();
                        return Some(self.policy.decide(mode));
                    }
                    Action::Bookmark => {
                        let mode = self.toggle_bookmark();
                        return Some(self.policy.decide(mode));
                    }
                    Action::Back => {
                        let b = *book;
                        let mode = self.close_epub(b);
                        return Some(self.policy.decide(mode));
                    }
                    _ => return None,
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
                    if left.and_then(|l| self.shown_speed.minutes_left(l)) != left.and_then(|l| self.speed.minutes_left(l)) {
                        self.ahead = None;
                    }
                    self.shown_speed = self.speed;
                }
                RefreshMode::Fast
            }
            Screen::Reader { book, lines, page, .. } => {
                let pages = page_count(lines.len(), text_rows(&page_box(&self.settings)));
                let forward = match action {
                    Action::Next => true,
                    Action::Prev => false,
                    Action::Menu => {
                        let mode = self.open_menu();
                        return Some(self.policy.decide(mode));
                    }
                    Action::Back => {
                        let b = *book;
                        self.note_progress();
                        self.save_progress();
                        let mode = self.go_library(b);
                        return Some(self.policy.decide(mode));
                    }
                    _ => return None,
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

    /// Leave the book open for its detail page, saving where it is.
    fn close_epub(&mut self, book: usize) -> RefreshMode {
        self.note_progress();
        self.save_progress();
        self.storage.write_cache(Speed::FILE, &self.speed.encode());
        self.turned_at = None;
        self.go_detail(book)
    }

    /// Straight to the library: back a level at a time, so each screen
    /// left saves what it saves when left by hand (settings, the place in
    /// a book), and the library's selection is the book that was open.
    fn go_home(&mut self) -> Option<RefreshMode> {
        if matches!(self.screen, Screen::Library { .. }) {
            return None;
        }
        // The deepest stack is a few screens; the bound is in case a
        // screen ever refuses to go back.
        for _ in 0..10 {
            if matches!(self.screen, Screen::Library { .. }) || self.act(Action::Back).is_none() {
                break;
            }
        }
        Some(self.policy.decide(RefreshMode::Full))
    }

    /// Where the open book is now, if one is open.
    fn current_progress(&self) -> Option<(usize, Progress)> {
        match &self.screen {
            Screen::Epub { book, reader } => Some((*book, Progress { spot: Spot::Epub(reader.position()), percent: reader.percent(), page: reader.page_number() })),
            Screen::Reader { book, lines, page, .. } => {
                let pages = page_count(lines.len(), text_rows(&page_box(&self.settings)));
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
        if let Screen::Epub { reader, .. } = &self.screen
            && let Some(h) = reader.hint()
            && self.hints.get(file) != Some(&h)
        {
            self.hints.insert(file.clone(), h);
            self.unsaved.insert(file.clone());
        }
    }

    /// Write every changed position to the card.
    fn save_progress(&mut self) {
        while let Some(file) = self.unsaved.pop_first() {
            if let Some(p) = self.progress.get(&file) {
                self.storage.write_cache(&cache::key(&file, "read"), &p.encode());
            }
            if let Some(h) = self.hints.remove(&file)
                && let Some(st) = self.storage.stamp(&file)
            {
                self.storage.write_cache(&cache::key(&file, "page"), &cache::write_hint(st, self.layout, &h));
            }
        }
    }

    fn go_library(&mut self, selected: usize) -> RefreshMode {
        self.screen = Screen::Library { anchor: selected };
        RefreshMode::Full
    }

    fn go_detail(&mut self, book: usize) -> RefreshMode {
        self.screen = Screen::Detail { book, favorite: false };
        RefreshMode::Full
    }

    /// Add the book to the favourites, or take it off; saved at once.
    fn toggle_favorite(&mut self, book: usize) -> RefreshMode {
        let file = &self.books[book].file;
        if !self.favorites.remove(file) {
            self.favorites.insert(file.clone());
        }
        self.save_favorites();
        RefreshMode::Fast
    }

    /// Remember the book being opened, for the sleep screen.
    fn set_recent(&mut self, book: usize) {
        let file = self.books[book].file.clone();
        self.note_opened(&file);
    }

    fn go_settings(&mut self, library: usize) -> RefreshMode {
        self.screen = Screen::Settings { selected: 0, library, before: self.settings, reading: None };
        RefreshMode::Full
    }

    /// The books whose title and author have every word of `typed`, each at
    /// the start of a word; none for no words.
    fn search(&self, typed: &str) -> Vec<usize> {
        let typed = fold(typed);
        let words: Vec<&str> = typed.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
        if words.is_empty() {
            return Vec::new();
        }
        let has = |b: &BookInfo| {
            let text = fold(&alloc::format!("{} {}", b.title, b.author.as_deref().unwrap_or("")));
            words.iter().all(|w| text.split(|c: char| !c.is_alphanumeric()).any(|t| t.starts_with(w)))
        };
        self.shelf.order.iter().copied().filter(|&i| has(&self.books[i])).collect()
    }

    /// How many books found fit on the search screen, as its script says.
    fn search_page_size(&self, typing: bool) -> usize {
        let mut t = Table::new();
        t.set("typing", typing);
        self.page_size_of("search_page_size", t, 4)
    }

    fn search_event(&mut self, action: Action) -> Option<RefreshMode> {
        let tap = match action {
            Action::Tap { x, y } => self.tap_action(x, y)?,
            _ => String::new(),
        };
        let Screen::Search { board, typing, page, library } = &mut self.screen else { return None };
        match action {
            Action::Back => {
                let library = *library;
                return Some(self.go_library(library));
            }
            Action::Prev => *page = page.checked_sub(1)?,
            Action::Next => {
                let (typing, next, text) = (*typing, *page + 1, String::from(board.text()));
                if next * self.search_page_size(typing) >= self.search(&text).len() {
                    return None;
                }
                let Screen::Search { page, .. } = &mut self.screen else { return None };
                *page = next;
            }
            // The keyboard away, for more of what's found; and back.
            Action::Select => (*typing, *page) = (!*typing, 0),
            Action::Tap { .. } => {
                if tap == "back" {
                    let library = *library;
                    return Some(self.go_library(library));
                }
                if let Some(i) = tap.strip_prefix("book:") {
                    let i = i.parse().ok().filter(|&i: &usize| i < self.books.len())?;
                    return self.activate(i);
                }
                if tap == "type" {
                    if *typing {
                        return None;
                    }
                    (*typing, *page) = (true, 0);
                } else {
                    match board.press(&tap)? {
                        Pressed::Text => *page = 0,
                        Pressed::Keys => {}
                        Pressed::Done => (*typing, *page) = (false, 0),
                    }
                }
            }
            _ => return None,
        }
        Some(RefreshMode::Fast)
    }

    /// The search screen: the keyboard's state (as [`Keyboard::state`]),
    /// `typing`, how many were found (`count`), the page of them showing
    /// (`books`) and the number of its first.
    fn search_state(&self, board: &Keyboard, typing: bool, page: usize) -> Table {
        let found = self.search(board.text());
        let per = self.search_page_size(typing);
        let first = (page * per).min(found.len().saturating_sub(1) / per * per);
        let mut books = Table::new();
        for &i in found.iter().skip(first).take(per) {
            books.push(self.book_state(i));
        }
        let mut t = board.state();
        t.set("battery", self.battery.map(|b| b as Integer))
            .set("typing", typing)
            .set("count", found.len() as Integer)
            .set("first", first as Integer + 1)
            .set("books", books);
        t
    }

    /// The keyboard for plugin `id`, over its view if that's showing.
    fn start_typing(&mut self, id: String, title: String, text: &str, done: Option<String>) -> RefreshMode {
        let new = |alone| Some(alloc::boxed::Box::new(Typing { board: Keyboard::new(text), title: title.clone(), done: done.clone(), alone }));
        if let Screen::Plugin { id: showing, typing, .. } = &mut self.screen
            && *showing == id
        {
            let alone = typing.as_ref().is_some_and(|t| t.alone);
            *typing = new(alone);
            return RefreshMode::Full;
        }
        let back = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 });
        self.screen = Screen::Plugin { id, over_page: false, typing: new(true), back: alloc::boxed::Box::new(back) };
        RefreshMode::Full
    }

    /// An action on the keyboard over a plugin's view.
    fn typing_event(&mut self, action: Action) -> Option<RefreshMode> {
        let tap = match action {
            Action::Tap { x, y } => self.tap_action(x, y)?,
            Action::Back => String::from("back"),
            Action::Select => String::from("board:done"),
            _ => return None,
        };
        let Screen::Plugin { id, typing, .. } = &mut self.screen else { return None };
        let board = &mut typing.as_mut()?.board;
        if tap != "back" && board.press(&tap)? != Pressed::Done {
            return Some(RefreshMode::Fast);
        }
        // Away with it first: what the plugin does next is on its view, or
        // on the screen it asked from.
        let id = id.clone();
        let t = typing.take()?;
        if t.alone {
            self.close_view(&id);
        }
        let text = (tap != "back").then(|| t.board.text());
        self.plugins(|ui| ui.typed(&id, text));
        self.obey(0);
        // Asked from the book's menu, and nothing shown: back to the book,
        // as for its other items.
        if t.alone && matches!(self.screen, Screen::Menu { .. }) {
            self.resume(None);
        }
        Some(RefreshMode::Full)
    }

    fn typing_state(&self, t: &Typing) -> Table {
        let mut s = t.board.state();
        s.set("battery", self.battery.map(|b| b as Integer)).set("title", t.title.as_str()).set("done", t.done.as_deref());
        s
    }

    /// Open Send books, if there's a server to turn on.
    fn go_send(&mut self, library: usize) -> Option<RefreshMode> {
        self.server.as_ref()?;
        self.received.clear();
        self.need_wifi();
        self.screen = Screen::Send { library };
        Some(RefreshMode::Full)
    }

    /// Is Send books showing (or under the quick menu)?
    fn sending(&self) -> bool {
        match &self.screen {
            Screen::Quick { back, .. } => matches!(**back, Screen::Send { .. }),
            s => matches!(s, Screen::Send { .. }),
        }
    }

    /// Should the web server be on? While Send books is up, once on a
    /// network; not asleep.
    /// Look after each event, turn it on or off, and say so with
    /// [`set_server`](Self::set_server). A book half received when it's
    /// turned off is given up with [`cancel_upload`](Self::cancel_upload).
    pub fn wants_server(&self) -> bool {
        self.sending() && self.wifi.as_ref().is_none_or(|w| w.joined().is_some())
    }

    /// How the web server is. The first call, with [`Server::Off`], says
    /// that this runner has one: Send books is offered from then on.
    /// Returns a refresh if what's on screen changed.
    pub fn set_server(&mut self, s: Server) -> Option<RefreshMode> {
        let s = Some(s);
        if self.server == s {
            return None;
        }
        let shown = self.sending() || (self.server.is_none() && matches!(self.screen, Screen::Library { .. }));
        self.server = s;
        shown.then(|| self.policy.decide(RefreshMode::Fast))
    }

    /// The web server, as last told; `None` if the runner has none.
    pub fn server(&self) -> Option<&Server> {
        self.server.as_ref()
    }

    /// What the frontlight should show now: off while asleep.
    pub fn frontlight(&self) -> Frontlight {
        if matches!(self.screen, Screen::Sleep { .. }) {
            return Frontlight::default();
        }
        self.settings.frontlight()
    }

    /// Pull the quick menu down over whatever is showing (saving where
    /// the reader is first, as the book's menu does).
    fn open_quick(&mut self) -> RefreshMode {
        self.note_progress();
        self.save_progress();
        self.turned_at = None;
        let back = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 });
        self.screen = Screen::Quick { focus: 0, opened: self.settings, laid: self.settings, back: alloc::boxed::Box::new(back) };
        RefreshMode::Fast
    }

    /// Put the quick menu away, saving the settings if they changed.
    fn close_quick(&mut self) -> RefreshMode {
        let Screen::Quick { opened, back, .. } = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 }) else { unreachable!("not open") };
        self.screen = *back;
        if self.settings != opened {
            self.save_settings();
        }
        if matches!(self.screen, Screen::Epub { .. } | Screen::Reader { .. }) {
            self.turned_at = self.now;
        }
        RefreshMode::Fast
    }

    fn focus_quick(&mut self, i: usize) -> RefreshMode {
        if let Screen::Quick { focus, .. } = &mut self.screen {
            *focus = i;
        }
        RefreshMode::Fast
    }

    /// Do what a quick menu item says. `arg`: a tap's "+1" or "-1" (step
    /// a level), or a step to set it to (from 1); without one (Power), a
    /// level steps up, round to the first after the last.
    fn quick_choose(&mut self, item: &str, arg: Option<&str>) -> Option<RefreshMode> {
        let mode = match item {
            "brightness" | "warmth" | "font_size" | "typeface" => {
                let s = Setting::from_key(item)?;
                let n = self.option_count(s);
                let before = self.settings;
                match arg {
                    None => self.cycle_setting(s),
                    Some(a) if a.starts_with(['+', '-']) => {
                        self.step_setting(s, a.parse().ok()?);
                    }
                    Some(a) => {
                        let step: usize = a.parse().ok()?;
                        self.settings.set(s, s.options()[step.clamp(1, n) - 1].0);
                    }
                }
                // Changing the light turns it on.
                if matches!(s, Setting::Brightness | Setting::Warmth) {
                    self.settings.light = true;
                }
                if self.settings == before {
                    return None;
                }
                self.fonts.set_typeface(self.settings.typeface);
                if s.changes_layout() {
                    self.quick_relayout();
                }
                RefreshMode::Fast
            }
            "light" => {
                self.settings.light = !self.settings.light;
                RefreshMode::Fast
            }
            // Away, with a full refresh to clear the ghosts.
            "refresh" => {
                self.close_quick();
                RefreshMode::Full
            }
            "settings" => {
                self.close_quick();
                // From Wi-Fi, what's under it: the settings already, or Send books.
                if let Screen::Wifi { back, .. } = &mut self.screen {
                    let back = core::mem::replace(&mut **back, Screen::Library { anchor: 0 });
                    self.screen = back;
                }
                if matches!(self.screen, Screen::Settings { .. }) {
                    return Some(self.policy.decide(RefreshMode::Fast));
                }
                match reading_book(&self.screen) {
                    // From a book: back to it afterwards, as from its menu.
                    Some(book) => {
                        let reading = match self.take_reading() {
                            Some(r) => r,
                            None => core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 }),
                        };
                        self.screen = Screen::Settings { selected: 0, library: book, before: self.settings, reading: Some(alloc::boxed::Box::new(reading)) };
                        RefreshMode::Full
                    }
                    None => {
                        let library = match self.screen {
                            Screen::Library { anchor: selected } | Screen::Detail { book: selected, .. } | Screen::Send { library: selected } | Screen::Search { library: selected, .. } => selected,
                            _ => 0,
                        };
                        self.go_settings(library)
                    }
                }
            }
            "sleep" => return self.sleep(),
            "close" => self.close_quick(),
            _ => return None,
        };
        Some(self.policy.decide(mode))
    }

    /// The font size changed in the quick menu: lay the book underneath
    /// out again at the same place, so the page shows the new size while
    /// the menu is still open; menus over it are closed. Under the
    /// Settings screen nothing happens yet: leaving it does this.
    fn quick_relayout(&mut self) {
        let Screen::Quick { back, laid, .. } = &self.screen else { return };
        if matches!(**back, Screen::Settings { .. }) {
            return;
        }
        let old = *laid;
        if !self.use_layout() {
            return;
        }
        self.ahead = None;
        let Screen::Quick { focus, opened, mut back, .. } = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 }) else { unreachable!() };
        // Plain text keeps its place by the byte its page starts with;
        // EPUBs by the position saved when the menu opened.
        let reopened = match underneath(&mut back) {
            Screen::Epub { book, .. } => {
                let book = *book;
                drop(back);
                self.picture = None;
                self.open_epub(book).map(|_| ())
            }
            Screen::Reader { book, lines, page, .. } => {
                let (book, at) = (*book, lines.get(*page * text_rows(&page_box(&old))).map_or(0, |l| l.range.start));
                drop(back);
                self.picture = None;
                self.open_text_at(book, Some(at)).map(|_| ())
            }
            _ => {
                self.screen = *back;
                Some(())
            }
        };
        if reopened.is_none() {
            self.screen = Screen::Library { anchor: 0 };
        }
        let back = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 });
        self.screen = Screen::Quick { focus, opened, laid: self.settings, back: alloc::boxed::Box::new(back) };
    }

    /// Open the menu of the book being read (saving where it is first).
    fn open_menu(&mut self) -> RefreshMode {
        self.note_progress();
        self.save_progress();
        self.turned_at = None;
        let reading = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 });
        self.screen = Screen::Menu { selected: 0, reading: alloc::boxed::Box::new(reading) };
        RefreshMode::Full
    }

    fn focus_item(&mut self, i: usize) -> RefreshMode {
        if let Screen::Menu { selected, .. } = &mut self.screen {
            *selected = i;
        }
        RefreshMode::Fast
    }

    /// The focus moves within the contents; a new page of entries is a
    /// full refresh.
    fn focus_entry(&mut self, i: usize) -> RefreshMode {
        let Screen::Contents { selected, .. } = &mut self.screen else { return RefreshMode::Fast };
        let same_page = *selected / CONTENTS_ROWS == i / CONTENTS_ROWS;
        *selected = i;
        if same_page { RefreshMode::Fast } else { RefreshMode::Full }
    }

    /// The reading screen out from under the menu (or contents, or
    /// settings), leaving the library in its place for the moment.
    fn take_reading(&mut self) -> Option<Screen<S::File>> {
        match core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 }) {
            Screen::Image { reading, .. } => {
                self.picture = None;
                Some(*reading)
            }
            Screen::Menu { reading, .. }
            | Screen::Contents { reading, .. }
            | Screen::GoTo { reading, .. }
            | Screen::Bookmarks { reading, .. }
            | Screen::Note { reading, .. }
            | Screen::Wifi { back: reading, .. }
            | Screen::Plugin { back: reading, .. } => Some(*reading),
            Screen::Settings { reading: Some(reading), .. } => Some(*reading),
            other => {
                self.screen = other;
                None
            }
        }
    }

    /// Back to the book from its menu, contents or settings. `relayout`:
    /// the settings it was laid out with, if the page has changed shape
    /// since; then it's opened again at the same place.
    fn resume(&mut self, relayout: Option<Settings>) -> RefreshMode {
        let Some(reading) = self.take_reading() else { return RefreshMode::Full };
        match (reading, relayout) {
            (Screen::Epub { book, .. }, Some(_)) => {
                // Its position was saved when the menu opened.
                return self.open_epub(book).unwrap_or_else(|| self.go_detail(book));
            }
            (Screen::Reader { book, lines, page, .. }, Some(old)) => {
                let at = lines.get(page * text_rows(&page_box(&old))).map_or(0, |l| l.range.start);
                return self.open_text_at(book, Some(at)).unwrap_or_else(|| self.go_library(book));
            }
            (mut reading, _) => {
                if let Screen::Epub { reader, .. } = &mut reading {
                    reader.set_image_depth(self.settings.image_depth());
                    reader.set_text_darkness(self.settings.text_darkness as u8);
                }
                self.screen = reading;
            }
        }
        self.turned_at = self.now;
        RefreshMode::Full
    }

    fn back_to_menu(&mut self) -> RefreshMode {
        let Some(reading) = self.take_reading() else { return RefreshMode::Full };
        self.screen = Screen::Menu { selected: 0, reading: alloc::boxed::Box::new(reading) };
        RefreshMode::Full
    }

    /// The book menu's items: [`menu_items`], and the plugins' before Text
    /// settings, as (key, label, icon); the built-in ones are named by the
    /// screens.
    fn menu_entries(&self, reading: &Screen<S::File>) -> Vec<(String, Option<String>, Option<String>)> {
        let mut items: Vec<(String, Option<String>, Option<String>)> = menu_items(reading, &self.marks).into_iter().map(|k| (String::from(k), None, None)).collect();
        let at = items.iter().position(|(k, _, _)| k == "settings").unwrap_or(items.len());
        let plugins = self.plugin_menu().into_iter().map(|(key, label, icon)| (key, Some(label), icon));
        items.splice(at..at, plugins);
        items
    }

    /// Do what a menu item says.
    fn menu_choose(&mut self, item: &str) -> RefreshMode {
        if item.starts_with("plugin:") {
            return self.plugin_menu_run(item);
        }
        let Some(reading) = self.take_reading() else { return RefreshMode::Full };
        match item {
            "contents" => {
                let Screen::Epub { reader, .. } = &reading else { unreachable!("only EPUBs list contents") };
                let current = reader.current_entry().unwrap_or(0);
                self.screen = Screen::Contents { selected: current, reading: alloc::boxed::Box::new(reading) };
            }
            "image" => {
                self.screen = reading;
                return self.view_images(0);
            }
            "bookmark" | "unbookmark" => {
                self.screen = reading;
                return self.toggle_bookmark();
            }
            "bookmarks" => {
                // The focus on the bookmark at or before the page showing.
                let Screen::Epub { reader, .. } = &reading else { unreachable!("only EPUBs have bookmarks") };
                let here = reader.position();
                let selected = self.marks.iter().rposition(|m| (m.at.spine, m.at.block) <= (here.spine, here.block)).unwrap_or(0);
                self.screen = Screen::Bookmarks { selected, reading: alloc::boxed::Box::new(reading) };
            }
            "goto" => {
                let Screen::Epub { reader, .. } = &reading else { unreachable!("only EPUBs go to pages") };
                let value = match reader.page_number() {
                    Some((n, _)) => n,
                    None => reader.percent() as usize,
                };
                self.screen = Screen::GoTo { value, typing: false, reading: alloc::boxed::Box::new(reading) };
            }
            "settings" => {
                let library = reading_book(&reading).unwrap_or(0);
                self.screen = Screen::Settings { selected: 0, library, before: self.settings, reading: Some(alloc::boxed::Box::new(reading)) };
            }
            // Leave the book: "details" (EPUB) or "library" (plain text).
            _ => return self.close_book(reading),
        }
        RefreshMode::Full
    }

    /// Leave the book being read: save where it is and the reading speed,
    /// and go to its detail page (EPUB) or the library (plain text).
    fn close_book(&mut self, reading: Screen<S::File>) -> RefreshMode {
        self.screen = reading;
        self.link_back = None;
        self.note_progress();
        self.save_progress();
        self.turned_at = None;
        match self.screen {
            Screen::Epub { book, .. } => {
                self.storage.write_cache(Speed::FILE, &self.speed.encode());
                self.go_detail(book)
            }
            Screen::Reader { book, .. } => self.go_library(book),
            _ => self.go_library(0),
        }
    }

    /// Open the images of the page showing (the book's reader is the
    /// screen), at image `i`.
    fn view_images(&mut self, i: usize) -> RefreshMode {
        let Screen::Epub { reader, .. } = &self.screen else { return RefreshMode::Full };
        let images: Vec<String> = reader.page_images().into_iter().map(|(p, _)| p).collect();
        if images.is_empty() {
            return RefreshMode::Full;
        }
        self.note_progress();
        self.save_progress();
        self.turned_at = None;
        let reading = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 });
        self.screen = Screen::Image { images, index: 0, sideways: false, reading: alloc::boxed::Box::new(reading) };
        self.show_image(i, None)
    }

    /// Show image `i` of the viewer's page, `sideways` or not (`None`: as
    /// suits its shape).
    fn show_image(&mut self, i: usize, sideways: Option<bool>) -> RefreshMode {
        let Screen::Image { images, index, sideways: side, reading } = &mut self.screen else { return RefreshMode::Full };
        let Screen::Epub { reader, .. } = &mut **reading else { return RefreshMode::Full };
        *index = i.min(images.len() - 1);
        self.picture = None; // the old one goes before the new one is made
        let bytes = reader.read_file(&images[*index]);
        *side = sideways.unwrap_or_else(|| bytes.as_deref().and_then(Gray::size).is_some_and(better_sideways));
        self.picture = bytes.and_then(|b| viewer_picture(&b, *side));
        RefreshMode::Full
    }

    /// Follow link `i` on the page showing (the reader is the screen): a
    /// note opens over the page; anything else is a jump, remembered so the
    /// page's top left corner comes back.
    fn follow_link(&mut self, i: usize) -> Option<RefreshMode> {
        let Screen::Epub { reader, .. } = &mut self.screen else { return None };
        match reader.follow(i)? {
            LinkTarget::Note { text, at } => {
                let reading = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 });
                self.screen = Screen::Note { text, at, reading: alloc::boxed::Box::new(reading) };
                Some(RefreshMode::Fast)
            }
            LinkTarget::Jump(at) => Some(self.jump(at)),
        }
    }

    /// Go to `at` in the book open (the reader is the screen), remembering
    /// where it was.
    fn jump(&mut self, at: Position) -> RefreshMode {
        let Screen::Epub { book, reader } = &mut self.screen else { return RefreshMode::Full };
        self.link_back = Some((*book, reader.position()));
        reader.go_to(at, &Typeset { fonts: &self.fonts, hyph: &self.hyph });
        self.ahead = None;
        self.turned_at = self.now;
        self.note_progress();
        RefreshMode::Full
    }

    /// From a note to where it is in the book.
    fn jump_to_note(&mut self) -> Option<RefreshMode> {
        let Screen::Note { at, .. } = self.screen else { return None };
        self.resume(None);
        Some(self.jump(at))
    }

    /// Back from a note to the page, as it was.
    fn resume_fast(&mut self) -> RefreshMode {
        self.resume(None);
        RefreshMode::Fast
    }

    /// Back to where the last link was followed from.
    fn link_return(&mut self) -> Option<RefreshMode> {
        let (_, at) = self.link_back.take()?;
        let Screen::Epub { reader, .. } = &mut self.screen else { return None };
        reader.go_to(at, &Typeset { fonts: &self.fonts, hyph: &self.hyph });
        self.ahead = None;
        self.turned_at = self.now;
        self.note_progress();
        Some(RefreshMode::Full)
    }

    /// Bookmark the page showing, or take its bookmark off (the reader is
    /// the screen); saved at once. Back to the page.
    fn toggle_bookmark(&mut self) -> RefreshMode {
        let Screen::Epub { book, reader } = &self.screen else { return RefreshMode::Full };
        let before = self.marks.len();
        self.marks.retain(|m| !reader.holds(m.at, false));
        if self.marks.len() == before {
            let at = reader.position();
            let f = reader.footer();
            let mark = Bookmark { at, percent: f.percent, page: f.page, label: reader.page_snippet(70) };
            let i = self.marks.partition_point(|m| (m.at.spine, m.at.block) < (at.spine, at.block));
            self.marks.insert(i, mark);
        }
        let file = &self.books[*book].file;
        self.storage.write_cache(&cache::key(file, "marks"), &Bookmark::encode_all(&self.marks));
        self.ahead = None;
        RefreshMode::Fast
    }

    fn focus_mark(&mut self, i: usize) -> RefreshMode {
        let Screen::Bookmarks { selected, .. } = &mut self.screen else { return RefreshMode::Fast };
        let same_page = *selected / MARK_ROWS == i / MARK_ROWS;
        *selected = i;
        if same_page { RefreshMode::Fast } else { RefreshMode::Full }
    }

    /// Take bookmark `i` off the list (saved at once); with none left, back
    /// to the menu.
    fn remove_mark(&mut self, i: usize) -> RefreshMode {
        let Some(book) = reading_book(&self.screen) else { return RefreshMode::Full };
        if i >= self.marks.len() {
            return RefreshMode::Fast;
        }
        self.marks.remove(i);
        self.storage.write_cache(&cache::key(&self.books[book].file, "marks"), &Bookmark::encode_all(&self.marks));
        if self.marks.is_empty() {
            return self.back_to_menu();
        }
        if let Screen::Bookmarks { selected, .. } = &mut self.screen {
            *selected = (*selected).min(self.marks.len() - 1);
        }
        RefreshMode::Full
    }

    /// Open the book at bookmark `i`.
    fn go_to_mark(&mut self, i: usize) -> Option<RefreshMode> {
        let at = self.marks.get(i)?.at;
        let Screen::Bookmarks { reading, .. } = &mut self.screen else { return None };
        let Screen::Epub { reader, .. } = &mut **reading else { return None };
        reader.go_to(at, &Typeset { fonts: &self.fonts, hyph: &self.hyph });
        self.resume(None);
        self.note_progress();
        Some(RefreshMode::Full)
    }

    /// Change the page (or percent) Go to page has chosen.
    fn set_goto(&mut self, v: usize, typed: bool) -> RefreshMode {
        if let Screen::GoTo { value, typing, .. } = &mut self.screen {
            *value = v;
            *typing = typed;
        }
        RefreshMode::Fast
    }

    /// Go to the page (or percent) chosen and read on from there.
    fn go_to_value(&mut self) -> Option<RefreshMode> {
        let Screen::GoTo { value, reading, .. } = &mut self.screen else { return None };
        let Screen::Epub { reader, .. } = &mut **reading else { return None };
        let (lo, hi) = goto_range(reader);
        let v = (*value).clamp(lo, hi);
        let faces = Typeset { fonts: &self.fonts, hyph: &self.hyph };
        if lo == 1 {
            reader.go_to_page(v - 1, &faces);
        } else {
            reader.go_to_percent(v as u8, &faces);
        }
        self.resume(None);
        self.note_progress();
        Some(RefreshMode::Full)
    }

    /// Jump to entry `i` of the contents and read on from there.
    fn go_to_entry(&mut self, i: usize) -> Option<RefreshMode> {
        let Screen::Contents { reading, .. } = &mut self.screen else { return None };
        let Screen::Epub { reader, .. } = &mut **reading else { return None };
        if !reader.go_to_entry(i, &Typeset { fonts: &self.fonts, hyph: &self.hyph }) {
            return None;
        }
        self.resume(None);
        self.note_progress();
        Some(RefreshMode::Full)
    }

    fn focus_setting(&mut self, i: usize) -> RefreshMode {
        if let Screen::Settings { selected, .. } = &mut self.screen {
            *selected = i;
        }
        RefreshMode::Fast
    }

    /// A setting changed: the refresh interval applies at once, the rest when
    /// the screen is left.
    fn settings_changed(&mut self) -> RefreshMode {
        self.policy.full_every = self.settings.full_every;
        self.fonts.set_typeface(self.settings.typeface);
        RefreshMode::Fast
    }

    fn save_settings(&mut self) {
        let data = self.settings.encode(self.fonts.typeface_name(self.settings.typeface));
        self.storage.write_cache(Settings::FILE, &data);
    }

    /// How the screen shows `s`'s value: the typeface's name, or the
    /// option's label.
    fn label(&self, s: Setting) -> &str {
        if s == Setting::Typeface { self.fonts.typeface_name(self.settings.typeface) } else { self.settings.label(s) }
    }

    /// How many options `s` has that can be chosen: for the typeface, those
    /// on the card (always the first ones).
    fn option_count(&self, s: Setting) -> usize {
        if s == Setting::Typeface { self.fonts.books.len() } else { s.options().len() }
    }

    /// Whether `t` can be chosen: any option of any setting but a typeface
    /// whose files aren't on the card.
    fn usable(&self, s: Setting, value: u16) -> bool {
        s != Setting::Typeface || self.fonts.has_typeface(value)
    }

    /// Move `s` by `step` options like [`Settings::step`], past options that
    /// can't be chosen. Returns whether it changed.
    fn step_setting(&mut self, s: Setting, step: i32) -> bool {
        let before = self.settings;
        while self.settings.step(s, step) {
            if self.usable(s, self.settings.get(s)) {
                return true;
            }
        }
        self.settings = before;
        false
    }

    /// Move `s` to its next option that can be chosen, round to the first.
    fn cycle_setting(&mut self, s: Setting) {
        for _ in 0..s.options().len() {
            self.settings.cycle(s);
            if self.usable(s, self.settings.get(s)) {
                break;
            }
        }
    }

    /// Whether `s` is at the first option that can be chosen, and at the last.
    fn at_ends(&self, s: Setting) -> (bool, bool) {
        let (at, options) = (self.settings.index(s), s.options());
        let usable = |i: &usize| self.usable(s, options[*i].0);
        (!(0..at).any(|i| usable(&i)), !(at + 1..options.len()).any(|i| usable(&i)))
    }

    /// Back to the library, saving the settings. If the page changed shape,
    /// page counts are looked up again for it (cached ones from an earlier
    /// visit to the same settings are kept), and the rest recounted.
    fn leave_settings(&mut self) -> RefreshMode {
        let Screen::Settings { library, before, ref reading, .. } = self.screen else { return RefreshMode::Full };
        let from_book = reading.is_some();
        if self.settings != before {
            self.save_settings();
            self.ahead = None; // drawn with the old settings
        }
        let changed = self.use_layout();
        if from_book {
            // Back to the book, laid out again at the same place if the
            // page changed shape.
            return self.resume(changed.then_some(before));
        }
        self.go_library(library)
    }

    /// Go to sleep: save where the reader is, and show the cover of the book
    /// open or last opened (its title page if it has no cover).
    fn sleep(&mut self) -> Option<RefreshMode> {
        if matches!(self.screen, Screen::Sleep { .. }) {
            return None;
        }
        if matches!(self.screen, Screen::Quick { .. }) {
            self.close_quick();
        }
        self.note_progress();
        self.save_progress();
        let book = match &self.screen {
            Screen::Detail { book, .. } => Some(*book),
            s => reading_book(s).or_else(|| self.shelf.opened.first().and_then(|f| self.books.iter().position(|b| &b.file == f))),
        };
        self.sleep_cover = book.and_then(|b| self.full_cover(b)).map(|g| g.enhanced());
        let back = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 });
        self.screen = Screen::Sleep { book, back: alloc::boxed::Box::new(back) };
        self.ahead = None;
        Some(self.policy.decide(RefreshMode::Full))
    }

    /// A book's cover for the whole screen: filling it, cropped at the edges,
    /// if its shape is close to the screen's; else fitted inside it.
    fn full_cover(&mut self, book: usize) -> Option<Gray> {
        let b = &self.books[book];
        if b.kind != Kind::Epub || b.problem.is_some() {
            return None;
        }
        let file = self.storage.open(&b.file)?;
        let (bytes, media) = inkfall_epub::Book::open(file).ok()?.cover().ok()??;
        if !matches!(media.as_str(), "image/jpeg" | "image/png") {
            return None;
        }
        let (sw, sh) = Gray::size(&bytes)?;
        let (w, h) = (WIDTH, HEIGHT);
        // Scale to cover the screen; crop if that loses under 12% a side.
        let scale = f32::max(w as f32 / sw as f32, h as f32 / sh as f32);
        let (cw, ch) = ((sw as f32 * scale + 0.5) as u32, (sh as f32 * scale + 0.5) as u32);
        if (cw - w.min(cw)) * 100 / cw.max(1) <= 24 && (ch - h.min(ch)) * 100 / ch.max(1) <= 24 {
            let g = Gray::decode_resized(&bytes, cw.max(w), ch.max(h))?;
            Some(g.crop((g.width - w) / 2, (g.height - h) / 2, w, h))
        } else {
            Gray::decode_fit(&bytes, w, h)
        }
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
        // Where that page lies in its document, if it was saved with this
        // book file and layout: then only that page is laid out now (the
        // rest when idle). Only with page counts, which the footer then
        // takes its numbers from.
        let file = &self.books[i].file;
        let hint = match self.pages.contains_key(file) {
            true => self
                .storage
                .stamp(file)
                .and_then(|st| Some((st, self.storage.read_cache(&cache::key(file, "page"))?)))
                .and_then(|(st, data)| cache::read_hint(&data, st, self.layout)),
            false => None,
        };
        let mut reader = EpubReader::open_with(book, at, hint, &Typeset { fonts: &self.fonts, hyph: &self.hyph }, page_box(&self.settings));
        self.marks = self.storage.read_cache(&cache::key(&self.books[i].file, "marks")).and_then(|d| Bookmark::decode_all(&d)).unwrap_or_default();
        self.set_recent(i);
        self.turned_at = self.now;
        self.shown_speed = self.speed;
        match self.pages.get(&self.books[i].file) {
            Some(c) => {
                let file = &self.books[i].file;
                let starts = self
                    .storage
                    .stamp(file)
                    .and_then(|st| Some((st, self.storage.read_cache(&cache::key(file, "starts"))?)))
                    .and_then(|(st, data)| cache::read_starts(&data, st, self.layout))
                    .unwrap_or_default();
                reader.set_page_counts(PageCounts { starts, ..c.clone() });
            }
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
                Some(self.go_detail(i))
            }
            Kind::Text => self.open_text(i),
        }
    }

    fn open_text(&mut self, i: usize) -> Option<RefreshMode> {
        self.open_text_at(i, None)
    }

    /// Open plain text at its saved page, or at the page holding byte `at`.
    fn open_text_at(&mut self, i: usize, at: Option<usize>) -> Option<RefreshMode> {
        let file = self.books[i].file.clone();
        let bytes = self.storage.read(&file)?;
        self.set_recent(i);
        let body = inkfall_epub::compose_accents(String::from_utf8_lossy(&bytes).into_owned());
        let font = &self.fonts.book().regular;
        let pb = page_box(&self.settings);
        let layout = Layout { width: pb.width, indent: pb.px as i32 * 3 / 2, space: font.measure(" ", pb.px) };
        let lines = layout.wrap(&body, |s| font.measure(s, pb.px));
        let saved = match self.progress.get(&file) {
            Some(Progress { spot: Spot::Page(p), .. }) => *p,
            _ => 0,
        };
        let rows = text_rows(&pb);
        let saved = match at {
            Some(at) => lines.partition_point(|l| l.range.start <= at).saturating_sub(1) / rows,
            None => saved,
        };
        let page = saved.min(page_count(lines.len(), rows) - 1);
        self.screen = Screen::Reader { book: i, body, lines, page };
        Some(RefreshMode::Full)
    }

    pub fn render(&self, fb: &mut Framebuffer) {
        let _ = fb.clear(PAPER);
        self.draw(fb, &self.screen);
        self.fonts.trim(GLYPH_BUDGET);
    }

    /// Draw `screen` (the one showing, or one under the quick menu).
    fn draw(&self, fb: &mut Framebuffer, screen: &Screen<S::File>) {
        match screen {
            Screen::Library { anchor } => self.draw_screen(fb, "library", self.library_state(*anchor)),
            Screen::Detail { book, favorite } => self.draw_screen(fb, "detail", self.detail_state(*book, *favorite)),
            Screen::Reader { book, body, lines, page } => self.render_reader(fb, &self.books[*book], body, lines, *page),
            Screen::Epub { book, reader } => self.render_epub(fb, &self.books[*book], reader),
            Screen::Settings { selected, reading, .. } => self.draw_screen(fb, "settings", self.settings_state(*selected, reading.is_some())),
            Screen::Search { board, typing, page, .. } => self.draw_screen(fb, "search", self.search_state(board, *typing, *page)),
            Screen::Plugin { typing: Some(t), .. } => self.draw_screen(fb, "typing", self.typing_state(t)),
            Screen::Wifi { step, back } => self.draw_screen(fb, "wifi", self.wifi_state(step, back)),
            Screen::Send { .. } => self.draw_screen(fb, "send", self.send_state()),
            Screen::Sleep { book, .. } => {
                let state = self.sleep_state(*book);
                self.draw_screen(fb, "sleep", state.clone());
                self.draw_overlays(fb, "sleep_screen", &state, false);
            }
            Screen::Menu { selected, reading } => self.draw_screen(fb, "menu", self.menu_state(*selected, reading)),
            Screen::Contents { selected, reading } => self.draw_screen(fb, "contents", self.contents_state(*selected, reading)),
            Screen::Image { images, index, sideways, .. } => self.draw_screen(fb, "image", self.image_state(images.len(), *index, *sideways)),
            Screen::GoTo { value, typing, reading } => self.draw_screen(fb, "go_to", self.goto_state(*value, *typing, reading)),
            Screen::Bookmarks { selected, reading } => self.draw_screen(fb, "bookmarks", self.bookmarks_state(*selected, reading)),
            Screen::Note { text, reading, .. } => {
                if let Screen::Epub { book, reader } = &**reading {
                    self.render_epub(fb, &self.books[*book], reader);
                }
                self.draw_screen(fb, "note", self.note_state(text));
            }
            Screen::Plugin { id, over_page, back, .. } => {
                if *over_page {
                    self.draw(fb, back);
                }
                match self.view_tree(id) {
                    Some(tree) => tree.draw(fb, &self.ctx()),
                    // Drawing it stopped the plugin: the screen under it,
                    // until the next event takes the view away.
                    None if !*over_page => self.draw(fb, back),
                    None => {}
                }
            }
            Screen::Quick { focus, back, .. } => {
                self.draw(fb, back);
                self.draw_screen(fb, "quick", self.quick_state(*focus));
            }
        }
    }

    /// Replace the screens with `source` (the simulator's hot reload). If it
    /// doesn't load, its error is what the screen shows until the next load.
    pub fn load_ui(&mut self, source: &str, name: &str) -> Result<(), String> {
        let ui = self.with_plugins(Ui::load(self.fonts.clone(), source, name, Origin::Dev));
        let result = ui.as_ref().map(|_| ()).map_err(String::clone);
        *self.ui.borrow_mut() = ui;
        // A plugin's view is gone with the scripts it was in.
        while let Screen::Plugin { id, .. } = &self.screen {
            let id = id.clone();
            self.close_view(&id);
        }
        result
    }

    /// Bytes the UI scripts are using.
    pub fn ui_memory(&self) -> usize {
        self.ui.borrow().as_ref().map_or(0, Ui::memory_used)
    }

    fn ctx(&self) -> Ctx<'_> {
        Ctx {
            fonts: &self.fonts,
            books: &self.books,
            full_cover: self.sleep_cover.as_ref().or(self.picture.as_ref()),
            large_cover: self.detail_cover.as_ref().and_then(|(b, c)| Some((*b, c.as_ref()?))),
            // The sleep screen's cover in grays, as the other covers are
            // (it's shown with a grayscale refresh); pictures as set.
            images: if matches!(self.screen, Screen::Sleep { .. }) { Depth::Gray } else { self.settings.image_depth() },
        }
    }

    /// The script's tree for `name`, laid out on the whole screen. Screens
    /// from the card that fail give way to the built-in ones.
    fn screen_tree(&self, name: &str, state: Table) -> Result<Node, String> {
        let mut slot = self.ui.borrow_mut();
        let built = match slot.as_mut() {
            Ok(ui) => ui.build(name, state.clone()),
            Err(e) => Err(e.clone()),
        };
        let mut tree = match built {
            Err(_) if matches!(slot.as_ref(), Ok(ui) if ui.origin() == Origin::Card) => {
                *slot = self.with_plugins(Ui::builtin(self.fonts.clone()));
                slot.as_mut().map_err(|e| e.clone())?.build(name, state)?
            }
            other => other?,
        };
        tree.layout(&self.ctx(), Rectangle::new(Point::zero(), Size::new(WIDTH, HEIGHT)));
        Ok(tree)
    }

    /// Draw the script screen `name` (over what's there), or its error.
    fn draw_screen(&self, fb: &mut Framebuffer, name: &str, state: Table) {
        match self.screen_tree(name, state) {
            Ok(tree) => tree.draw(fb, &self.ctx()),
            Err(e) => draw_error(fb, &self.fonts, &e),
        }
    }

    /// What the node under a tap on the current screen means, if anything.
    fn tap_action(&self, x: u16, y: u16) -> Option<String> {
        self.current_tree()?.hit(x as i32, y as i32).map(String::from)
    }

    /// The tree of the script screen showing; `None` while reading.
    fn current_tree(&self) -> Option<Node> {
        let tree = match &self.screen {
            Screen::Library { anchor } => self.screen_tree("library", self.library_state(*anchor)),
            Screen::Detail { book, favorite } => self.screen_tree("detail", self.detail_state(*book, *favorite)),
            Screen::Settings { selected, reading, .. } => self.screen_tree("settings", self.settings_state(*selected, reading.is_some())),
            Screen::Search { board, typing, page, .. } => self.screen_tree("search", self.search_state(board, *typing, *page)),
            Screen::Plugin { typing: Some(t), .. } => self.screen_tree("typing", self.typing_state(t)),
            Screen::Wifi { step, back } => self.screen_tree("wifi", self.wifi_state(step, back)),
            Screen::Send { .. } => self.screen_tree("send", self.send_state()),
            Screen::Menu { selected, reading } => self.screen_tree("menu", self.menu_state(*selected, reading)),
            Screen::Contents { selected, reading } => self.screen_tree("contents", self.contents_state(*selected, reading)),
            Screen::Image { images, index, sideways, .. } => self.screen_tree("image", self.image_state(images.len(), *index, *sideways)),
            Screen::GoTo { value, typing, reading } => self.screen_tree("go_to", self.goto_state(*value, *typing, reading)),
            Screen::Bookmarks { selected, reading } => self.screen_tree("bookmarks", self.bookmarks_state(*selected, reading)),
            Screen::Note { text, .. } => self.screen_tree("note", self.note_state(text)),
            Screen::Plugin { id, .. } => return self.view_tree(id),
            Screen::Quick { focus, .. } => self.screen_tree("quick", self.quick_state(*focus)),
            _ => return None,
        };
        tree.ok()
    }

    /// A book as the scripts see it. `index` is what `cover{book=}` and
    /// `tap = "book:<index>"` take.
    fn book_state(&self, i: usize) -> Table {
        let b = &self.books[i];
        let mut t = Table::new();
        t.set("index", i as Integer)
            .set("title", b.title.as_str())
            .set("author", b.author.as_deref())
            .set("problem", b.problem.as_deref())
            .set("kind", if b.kind == Kind::Text { "text" } else { "epub" })
            .set("chapters", b.chapters as Integer)
            .set("description", b.description.as_deref())
            .set("favorite", self.favorites.contains(&b.file))
            .set("has_cover", b.thumb.is_some())
            .set("percent", self.progress.get(&b.file).map(|p| p.percent as Integer));
        t
    }

    /// The book last read, if it's started and not finished: the book, how
    /// far in, and the time left at the reader's pace once that's known.
    fn current_state(&self) -> Option<Table> {
        let file = self.shelf.opened.first()?;
        let i = self.books.iter().position(|b| &b.file == file)?;
        let p = self.progress.get(file).filter(|p| p.percent < 100)?;
        let mut t = Table::new();
        t.set("book", self.book_state(i)).set("percent", p.percent as Integer);
        if let Some((n, total)) = p.page {
            t.set("page", n as Integer)
                .set("pages", total as Integer)
                .set("minutes_left", self.speed.minutes_left(total - n).map(|m| m as Integer));
        }
        Some(t)
    }

    fn library_state(&self, selected: usize) -> Table {
        let shelf = self.shelf();
        let mut books = Table::new();
        for &i in &shelf {
            books.push(self.book_state(i));
        }
        let mut t = Table::new();
        t.set("tab", self.tab.name())
            .set("battery", self.battery.map(|b| b as Integer))
            .set("no_books", self.books.is_empty())
            .set("can_send", self.server.is_some())
            .set("sort", self.shelf.sort.name())
            .set("sorting", self.sorting)
            .set("books", books)
            .set("count", self.books.len() as Integer)
            .set("current", self.current_state())
            .set("anchor", shelf.iter().position(|&i| i == selected).map(|p| p as Integer + 1));
        t
    }

    /// Send books: `address`, `name` (if it has one) and `code` while the server is on, `error` if it
    /// couldn't start, neither while it's starting; how many books came, and
    /// the `last` one's title.
    fn send_state(&self) -> Table {
        let mut t = Table::new();
        t.set("battery", self.battery.map(|b| b as Integer))
            .set("received", self.received.len() as Integer)
            .set("last", self.received.last().map(String::as_str));
        self.link_state(&mut t);
        match &self.server {
            Some(Server::On { address, name, code }) => {
                t.set("address", address.as_str()).set("name", name.as_deref()).set("code", code.as_str());
            }
            Some(Server::Failed(e)) => {
                t.set("error", e.as_str());
            }
            _ => {}
        }
        t
    }

    fn detail_state(&self, book: usize, favorite: bool) -> Table {
        let file = &self.books[book].file;
        let progress = self.progress.get(file).map(|p| {
            let mut t = Table::new();
            t.set("percent", p.percent as Integer);
            if let Some((n, total)) = p.page {
                t.set("page", n as Integer).set("pages", total as Integer);
            }
            t
        });
        let mut t = Table::new();
        t.set("book", self.book_state(book))
            .set("battery", self.battery.map(|b| b as Integer))
            .set("progress", progress)
            .set("focus", if favorite { "favorite" } else { "read" })
            .set("total_pages", self.pages.get(file).map(|c| c.total() as Integer));
        t
    }

    /// Each setting: its key, the value showing, whether it's at either end
    /// of its options; the one with the focus; and the reading font's size,
    /// margins and spacing for the sample.
    fn settings_state(&self, selected: usize, from_book: bool) -> Table {
        let mut list = Table::new();
        let page = settings_page(selected);
        let mut plugins = Table::new();
        if page == 2 {
            for (i, mut p) in self.plugin_rows().into_iter().enumerate() {
                p.set("index", i as Integer).set("selected", Setting::LISTED.len() + i == selected);
                plugins.push(p);
            }
        }
        for (i, &s) in Setting::LISTED.iter().enumerate().filter(|&(i, _)| settings_page(i) == page) {
            let (first, last) = self.at_ends(s);
            let mut t = Table::new();
            t.set("key", s.key())
                .set("value", self.label(s))
                .set("first", first)
                .set("last", last)
                .set("selected", i == selected);
            list.push(t);
        }
        let mut t = Table::new();
        t.set("settings", list)
            .set("plugins", plugins)
            .set("section", ["text", "controls", "plugins"][page])
            .set("wifi", self.wifi.as_ref().map(|w| w.joined().unwrap_or("Wi-Fi")))
            .set("back", if from_book { "book" } else { "library" })
            .set("battery", self.battery.map(|b| b as Integer))
            .set("font_size", self.settings.font_px as Integer)
            .set("margin", self.settings.margin as Integer)
            .set("line_spacing", self.settings.leading as Integer)
            .set("text_darkness", self.settings.text_darkness as Integer);
        if let Some(c) = self.converting_state() {
            t.set("converting", c);
        }
        t
    }

    /// Where the book open is, for its menu: the book, its chapter, how far
    /// in, and the items with the focus on `selected`.
    fn menu_state(&self, selected: usize, reading: &Screen<S::File>) -> Table {
        let mut t = Table::new();
        let book = reading_book(reading).unwrap_or(0);
        t.set("book", self.book_state(book)).set("battery", self.battery.map(|b| b as Integer));
        match reading {
            Screen::Epub { reader, .. } => {
                let f = reader.footer();
                let chapter = if f.chapter.0 == 0 { None } else { reader.chapter_title(f.chapter.0) };
                t.set("chapter", chapter)
                    .set("chapter_number", f.chapter.0 as Integer)
                    .set("chapters", f.chapter.1 as Integer)
                    .set("percent", f.percent as Integer)
                    .set("page", f.page.map(|p| p.0 as Integer))
                    .set("pages", f.page.map(|p| p.1 as Integer))
                    .set("minutes_left", f.page.and_then(|(n, total)| self.speed.minutes_left(total - n)).map(|m| m as Integer));
            }
            Screen::Reader { lines, page, .. } => {
                let pages = page_count(lines.len(), text_rows(&page_box(&self.settings)));
                t.set("percent", percent(*page, pages) as Integer).set("page", (page + 1) as Integer).set("pages", pages as Integer);
            }
            _ => {}
        }
        let mut items = Table::new();
        for (i, (key, label, icon)) in self.menu_entries(reading).into_iter().enumerate() {
            let mut it = Table::new();
            it.set("key", key).set("label", label).set("icon", icon).set("selected", i == selected);
            items.push(it);
        }
        t.set("items", items);
        t
    }

    /// One page of the table of contents, the one holding `selected`.
    fn contents_state(&self, selected: usize, reading: &Screen<S::File>) -> Table {
        let mut t = Table::new();
        t.set("battery", self.battery.map(|b| b as Integer));
        let Screen::Epub { reader, .. } = reading else { return t };
        let all = reader.contents();
        let current = reader.current_entry();
        let first = selected / CONTENTS_ROWS * CONTENTS_ROWS;
        let mut entries = Table::new();
        for (i, entry) in all.iter().enumerate().skip(first).take(CONTENTS_ROWS) {
            let mut e = Table::new();
            e.set("index", i as Integer)
                .set("title", entry.title.as_str())
                .set("depth", entry.depth as Integer)
                .set("page", entry.page.map(|p| p as Integer))
                .set("current", current == Some(i))
                .set("selected", i == selected);
            entries.push(e);
        }
        t.set("entries", entries)
            .set("list_page", (first / CONTENTS_ROWS + 1) as Integer)
            .set("list_pages", all.len().div_ceil(CONTENTS_ROWS) as Integer)
            .set("title", reader.title());
        t
    }

    /// The quick menu: the light's brightness and warmth (as a step of
    /// their options, from 1), whether it's on, the font size and typeface,
    /// and the item with the focus.
    fn quick_state(&self, focus: usize) -> Table {
        let level = |s: Setting| {
            let mut t = Table::new();
            let (at, (first, last)) = (self.settings.index(s), self.at_ends(s));
            t.set("value", self.label(s))
                .set("step", at as Integer + 1)
                .set("steps", self.option_count(s) as Integer)
                .set("first", first)
                .set("last", last);
            t
        };
        let mut t = Table::new();
        t.set("battery", self.battery.map(|b| b as Integer))
            .set("focus", QUICK_ITEMS[focus])
            .set("light", self.settings.light)
            .set("brightness", level(Setting::Brightness))
            .set("warmth", level(Setting::Warmth))
            .set("font_size", level(Setting::FontSize))
            .set("typeface", level(Setting::Typeface))
            .set("reading", reading_book(&self.screen).is_some());
        if let Some(c) = self.converting_state() {
            t.set("converting", c);
        }
        t
    }

    fn note_state(&self, text: &str) -> Table {
        let mut t = Table::new();
        t.set("text", text).set("length", text.chars().count() as Integer);
        t
    }

    fn bookmarks_state(&self, selected: usize, reading: &Screen<S::File>) -> Table {
        let mut t = Table::new();
        t.set("battery", self.battery.map(|b| b as Integer));
        let Screen::Epub { reader, .. } = reading else { return t };
        let total = reader.page_number().map(|(_, t)| t);
        let first = selected / MARK_ROWS * MARK_ROWS;
        let mut entries = Table::new();
        for (i, m) in self.marks.iter().enumerate().skip(first).take(MARK_ROWS) {
            // Its page if it was marked with the counts in use now; else percent.
            let page = m.page.filter(|&(_, t)| Some(t) == total).map(|(n, _)| n);
            let mut e = Table::new();
            e.set("index", i as Integer)
                .set("label", m.label.as_str())
                .set("chapter", page.and_then(|n| reader.chapter_at_page(n - 1)))
                .set("page", page.map(|n| n as Integer))
                .set("percent", m.percent as Integer)
                .set("current", reader.holds(m.at, false))
                .set("selected", i == selected);
            entries.push(e);
        }
        t.set("entries", entries)
            .set("list_page", (first / MARK_ROWS + 1) as Integer)
            .set("list_pages", self.marks.len().div_ceil(MARK_ROWS) as Integer);
        t
    }

    fn goto_state(&self, value: usize, typing: bool, reading: &Screen<S::File>) -> Table {
        let mut t = Table::new();
        t.set("battery", self.battery.map(|b| b as Integer)).set("value", value as Integer).set("typing", typing);
        let Screen::Epub { reader, .. } = reading else { return t };
        let (lo, hi) = goto_range(reader);
        let target = value.clamp(lo, hi);
        t.set("unit", if lo == 1 { "page" } else { "percent" })
            .set("total", hi as Integer)
            .set("fraction", ((target - lo) * 1000 / (hi - lo).max(1)) as Integer)
            .set("steps", SEEK_STEPS as Integer);
        match reader.page_number() {
            Some((n, _)) => {
                t.set("current", n as Integer).set("chapter", reader.chapter_at_page(target - 1));
            }
            None => {
                t.set("current", reader.percent() as Integer);
            }
        }
        t
    }

    fn image_state(&self, count: usize, index: usize, sideways: bool) -> Table {
        let mut t = Table::new();
        t.set("count", count as Integer)
            .set("index", (index + 1) as Integer)
            .set("sideways", sideways)
            .set("shown", self.picture.is_some())
            .set("battery", self.battery.map(|b| b as Integer));
        t
    }

    fn sleep_state(&self, book: Option<usize>) -> Table {
        let mut t = Table::new();
        t.set("book", book.map(|b| self.book_state(b))).set("cover", self.sleep_cover.is_some());
        t
    }

    fn render_epub(&self, fb: &mut Framebuffer, b: &BookInfo, reader: &EpubReader<S::File>) {
        reader.render(fb, &*self.fonts);
        let marked = self.marks.iter().any(|m| reader.holds(m.at, false));
        self.render_footer(fb, b, reader, reader.footer(), marked, false);
    }

    /// The reading footer, drawn by the `epub_footer` script screen, then
    /// what plugins draw on the page (`next`: it's the page after the one
    /// showing, drawn ahead).
    fn render_footer(&self, fb: &mut Framebuffer, b: &BookInfo, reader: &EpubReader<S::File>, f: reader::Footer, marked: bool, next: bool) {
        let mut t = self.footer_state(b, reader, f);
        t.set("bookmarked", marked);
        self.draw_screen(fb, "epub_footer", t.clone());
        self.draw_overlays(fb, "page", &t, next);
    }

    /// What the footer shows for a page.
    fn footer_state(&self, b: &BookInfo, reader: &EpubReader<S::File>, f: reader::Footer) -> Table {
        let chapter = if f.chapter.0 == 0 { None } else { reader.chapter_title(f.chapter.0) };
        let mut t = Table::new();
        t.set("title", b.title.as_str())
            .set("chapter", chapter)
            .set("back", self.link_back.is_some_and(|(book, _)| self.books.get(book).is_some_and(|x| core::ptr::eq(x, b))))
            .set("style", self.settings.footer().key())
            .set("page", f.page.map(|p| p.0 as Integer))
            .set("pages", f.page.map(|p| p.1 as Integer))
            .set("percent", f.percent as Integer)
            .set("minutes_left", f.page.and_then(|(n, total)| self.shown_speed.minutes_left(total - n)).map(|m| m as Integer));
        if let Some((n, total)) = f.chapter_page {
            t.set("chapter_page", n as Integer).set("chapter_pages", total as Integer);
        }
        t
    }

    fn render_reader(&self, fb: &mut Framebuffer, b: &BookInfo, body: &str, lines: &[Line], page: usize) {
        let pb = page_box(&self.settings);
        let rows = text_rows(&pb);
        let font = &self.fonts.book().regular;
        let style = font.style(pb.px).with_darkness(pb.darkness);
        let (ascent, _, _) = font.vertical_metrics(pb.px);
        let space = font.measure(" ", pb.px);
        let indent = pb.px as i32 * 3 / 2;

        for (row, ln) in lines.iter().skip(page * rows).take(rows).enumerate() {
            let baseline = pb.top + ascent + row as i32 * text_leading(&pb);
            let x0 = pb.left + if ln.indent { indent } else { 0 };
            let avail = pb.left + pb.width - x0;
            let words: Vec<&str> = text::words(&body[ln.range.clone()]).map(|(_, w)| w).collect();
            let widths: Vec<i32> = words.iter().map(|w| style.measure(w)).collect();
            let natural: i32 = widths.iter().sum();
            let gaps = words.len() as i32 - 1;
            let loose = gaps > 0 && avail - natural > crate::typeset::max_gap(pb.px) * gaps;
            let gap = if ln.justify && gaps > 0 && !loose { (avail - natural) as f32 / gaps as f32 } else { space as f32 };
            let mut x = x0 as f32;
            for (w, width) in words.iter().zip(&widths) {
                ui::draw_text(fb, w, Point::new(x as i32, baseline), style, Baseline::Alphabetic);
                x += *width as f32 + gap;
            }
        }

        let pages = page_count(lines.len(), rows);
        let mut t = Table::new();
        t.set("title", b.title.as_str())
            .set("style", self.settings.footer().key())
            .set("page", page as Integer + 1)
            .set("pages", pages as Integer)
            .set("percent", percent(page, pages) as Integer);
        self.draw_screen(fb, "text_footer", t.clone());
        self.draw_overlays(fb, "page", &t, false);
    }
}

// ---------------------------------------------------------------------------
// Plugins (see docs/plugins.md)

/// Where plugins live on the card: a folder each, `plugins/<id>/plugin.lua`.
const PLUGINS_DIR: &str = "plugins";
/// The plugins turned off in Settings, one id a line.
const PLUGINS_OFF: &str = "plugins";

/// The cache file holding plugin `id`'s data.
fn plugin_data_key(id: &str) -> String {
    alloc::format!("plugin.{id}")
}

/// The plugins to load, in order: the built-in ones (unless a folder on the
/// card replaces one), then the card's, by folder name.
fn find_plugins(storage: &mut impl Storage) -> Vec<PluginSource> {
    let mut card: Vec<PluginSource> = Vec::new();
    for entry in storage.list_dir(PLUGINS_DIR) {
        let Some(id) = entry.strip_suffix('/') else { continue };
        let Some(source) = storage.read(&alloc::format!("{PLUGINS_DIR}/{id}/plugin.lua")).and_then(|b| String::from_utf8(b).ok()) else { continue };
        card.push(PluginSource { id: id.into(), source, builtin: false });
    }
    card.sort_by(|a, b| a.id.cmp(&b.id));
    let mut out: Vec<PluginSource> = script::BUILTIN_PLUGINS
        .iter()
        .map(|&(id, source)| card.iter().position(|c| c.id == id).map_or_else(|| PluginSource { id: id.into(), source: source.into(), builtin: true }, |i| card.remove(i)))
        .collect();
    out.extend(card);
    out
}

/// What plugins call an action on a page, and what comes with it.
fn plugin_action(action: Action) -> Option<(&'static str, Value)> {
    let at = |x: u16, y: u16| {
        let mut t = Table::new();
        t.set("x", x as Integer).set("y", y as Integer);
        Value::Table(t)
    };
    let none = || Value::Table(Table::new());
    Some(match action {
        Action::Next => ("next", none()),
        Action::Prev => ("prev", none()),
        Action::Select => ("select", none()),
        Action::Back => ("back", none()),
        Action::Menu => ("menu", none()),
        Action::Bookmark => ("bookmark", none()),
        Action::LookUp { x, y } => ("look_up", at(x, y)),
        Action::Tap { x, y } => ("tap", at(x, y)),
        _ => return None,
    })
}

/// The stronger of two refreshes: a full one wins.
fn stronger(a: Option<RefreshMode>, b: Option<RefreshMode>) -> Option<RefreshMode> {
    match (a, b) {
        (Some(RefreshMode::Full), _) | (_, Some(RefreshMode::Full)) => Some(RefreshMode::Full),
        (a, b) => a.or(b),
    }
}

/// A rectangle as plugins see it: `{x =, y =, w =, h =}` (what `at` takes).
fn rect_table(r: Rectangle) -> Table {
    let mut t = Table::new();
    t.set("x", r.top_left.x as Integer).set("y", r.top_left.y as Integer).set("w", r.size.width as Integer).set("h", r.size.height as Integer);
    t
}

/// What a plugin's `inkfall.look_up` was given: a word, or a picked word
/// (`word_at`'s answer).
fn picked_from(v: Option<&Value>) -> Option<dict::Picked> {
    match v? {
        Value::String(_) => Some(dict::Picked { word: v?.as_str()?.into(), ..Default::default() }),
        Value::Table(t) => {
            let get = |k: &str| t.get(k).and_then(Value::as_str).map(String::from);
            Some(dict::Picked { word: get("word")?, compound: get("compound"), before: get("before"), after: get("after") })
        }
        _ => None,
    }
}

/// What the plugins watch between events: the book open, its page, sleep.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Watch {
    book: Option<usize>,
    /// (document, page) of the page showing.
    page: Option<(usize, usize)>,
    asleep: bool,
}

/// The app answering plugins while a screen is drawn: questions that need
/// the card (or change the reader) can't be asked. `next`: the page being
/// drawn is the next one, ahead.
struct Drawing<'a, S: Storage> {
    app: &'a App<S>,
    next: bool,
}

impl<S: Storage> Host for Drawing<'_, S> {
    fn ask(&mut self, what: &str, args: &[Value]) -> Result<Value, String> {
        self.app.answer(what, args, self.next)
    }
}

impl<S: Storage> Host for App<S> {
    fn ask(&mut self, what: &str, args: &[Value]) -> Result<Value, String> {
        match what {
            "document_text" => {
                let n = args.first().and_then(Value::as_integer).ok_or("which document? (from 1)")?;
                let Screen::Epub { reader, .. } = underneath(&mut self.screen) else { return Ok(Value::Nil) };
                Ok(usize::try_from(n).ok().filter(|&n| n >= 1).and_then(|n| reader.document_text(n - 1)).map_or(Value::Nil, Value::from))
            }
            "dictionaries" => {
                let dicts = self.dicts.get_or_insert_with(|| dict::find(&mut self.storage));
                let mut t = Table::new();
                for d in dicts.iter() {
                    t.push(d.name.as_str());
                }
                Ok(Value::Table(t))
            }
            "look_up" => {
                let picked = picked_from(args.first()).ok_or("look up what? (a word, or what word_at gave)")?;
                let dicts = self.dicts.get_or_insert_with(|| dict::find(&mut self.storage));
                let mut t = Table::new();
                for e in dict::look_up(dicts, &mut self.storage, &picked) {
                    let mut x = Table::new();
                    x.set("dictionary", e.dictionary).set("word", e.word).set("text", e.text);
                    t.push(x);
                }
                Ok(Value::Table(t))
            }
            _ => self.answer(what, args, false),
        }
    }
}

impl<S: Storage> App<S> {
    /// Run `f` on the plugins, with the app answering their questions. Then
    /// [`obey`](Self::obey) what they asked. `None` if the scripts failed.
    fn plugins<R>(&mut self, f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
        let mut slot = core::mem::replace(self.ui.get_mut(), Err(String::new()));
        let out = match &mut slot {
            Ok(ui) => Some(ui.with_host(self, f)),
            Err(_) => None,
        };
        *self.ui.get_mut() = slot;
        out
    }

    /// Run `f` on the plugins while drawing (see [`Drawing`]).
    fn plugins_drawing<R>(&self, next: bool, f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
        let mut slot = self.ui.try_borrow_mut().ok()?;
        let ui = slot.as_mut().ok()?;
        Some(ui.with_host(&mut Drawing { app: self, next }, f))
    }

    fn plugin_takes(&self, action: &str) -> bool {
        self.ui.borrow().as_ref().is_ok_and(|ui| ui.takes(action))
    }

    fn plugin_on(&self, id: &str) -> bool {
        self.ui.borrow().as_ref().is_ok_and(|ui| ui.plugin(id).is_some_and(|p| p.on()))
    }

    /// The screens' scripts with the plugins loaded in them.
    fn with_plugins(&self, ui: Result<Ui, String>) -> Result<Ui, String> {
        ui.map(|mut ui| {
            ui.load_plugins(&self.plugin_sources, &self.plugins_off, &self.plugin_saved);
            ui
        })
    }

    /// Do what the plugins asked for: views shown or closed, data to save,
    /// events for the other plugins. Returns the refresh it needs.
    fn obey(&mut self, depth: u8) -> Option<RefreshMode> {
        let commands = match self.ui.get_mut() {
            Ok(ui) => ui.take_commands(),
            Err(_) => return None,
        };
        let mut refresh = None;
        for c in commands {
            let r = match c {
                Command::Show { plugin, over_page } => self.show_view(plugin, over_page),
                Command::Type { plugin, title, text, done } => Some(self.start_typing(plugin, title, &text, done)),
                Command::Close { plugin } => self.close_view(&plugin),
                Command::Refresh { full, .. } => Some(if full { RefreshMode::Full } else { RefreshMode::Fast }),
                Command::Save { plugin } => {
                    self.plugins_unsaved.insert(plugin);
                    None
                }
                // Events sent from events sent from events…: a few levels.
                Command::Emit { plugin, event, payload } if depth < 4 => {
                    self.plugins(|ui| ui.hook(&event, &payload, Some(&plugin)));
                    self.obey(depth + 1)
                }
                Command::Emit { .. } => None,
            };
            refresh = stronger(refresh, r);
        }
        // A view whose plugin has stopped goes away.
        if let Screen::Plugin { id, .. } = &self.screen
            && !self.plugin_on(id)
        {
            let id = id.clone();
            refresh = stronger(refresh, self.close_view(&id));
        }
        refresh
    }

    /// Plugin `id`'s view, over the screen showing (in place of its own
    /// view, if that's showing).
    fn show_view(&mut self, id: String, over_page: bool) -> Option<RefreshMode> {
        if let Screen::Plugin { id: showing, over_page: over, typing, .. } = &mut self.screen
            && *showing == id
        {
            *over = over_page;
            if let Some(t) = typing {
                t.alone = false; // there's a view under it now
            }
            return Some(RefreshMode::Fast);
        }
        let back = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 });
        self.screen = Screen::Plugin { id, over_page, typing: None, back: alloc::boxed::Box::new(back) };
        Some(if over_page { RefreshMode::Fast } else { RefreshMode::Full })
    }

    /// Back from plugin `id`'s view, if it's showing.
    fn close_view(&mut self, id: &str) -> Option<RefreshMode> {
        if !matches!(&self.screen, Screen::Plugin { id: showing, .. } if showing == id) {
            return None;
        }
        let Screen::Plugin { over_page, back, .. } = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 }) else { unreachable!() };
        self.screen = *back;
        Some(if over_page { RefreshMode::Fast } else { RefreshMode::Full })
    }

    /// `action` on plugin `id`'s view, showing: it's told, and does what it
    /// does. Back closes a view that doesn't take it.
    fn view_action(&mut self, id: &str, action: Action) -> Option<RefreshMode> {
        let mut t = Table::new();
        let name = match action {
            Action::Next => "next",
            Action::Prev => "prev",
            Action::Select => "select",
            Action::Back => "back",
            Action::Menu => "menu",
            Action::Bookmark => "bookmark",
            Action::Tap { x, y } => {
                t.set("x", x as Integer).set("y", y as Integer).set("tap", self.tap_action(x, y));
                "tap"
            }
            _ => return None,
        };
        t.set("action", name);
        let took = self.plugins(|ui| ui.view_action(id, t)).unwrap_or(false);
        let requested = self.obey(0);
        let requested = match (took, requested) {
            (_, Some(r)) => Some(r),
            (true, None) => Some(RefreshMode::Fast),
            (false, None) if name == "back" => self.close_view(id),
            (false, None) => None,
        };
        requested.map(|m| self.policy.decide(m))
    }

    /// Plugin `id`'s view, laid out on the screen.
    fn view_tree(&self, id: &str) -> Option<Node> {
        let mut tree = self.plugins_drawing(false, |ui| ui.view(id))??;
        tree.layout(&self.ctx(), Rectangle::new(Point::zero(), Size::new(WIDTH, HEIGHT)));
        Some(tree)
    }

    /// What plugins draw over `screen` ("page" or "sleep_screen"), drawn.
    fn draw_overlays(&self, fb: &mut Framebuffer, screen: &str, state: &Table, next: bool) {
        let page = screen == "page";
        let any = self.ui.try_borrow().is_ok_and(|ui| ui.as_ref().is_ok_and(|ui| ui.plugins().iter().any(|p| p.on() && if page { p.page } else { p.sleep_screen })));
        if !any {
            return;
        }
        let trees = self.plugins_drawing(next, |ui| ui.overlays(screen, state)).unwrap_or_default();
        let ctx = self.ctx();
        for mut t in trees {
            t.layout(&ctx, Rectangle::new(Point::zero(), Size::new(WIDTH, HEIGHT)));
            t.draw(fb, &ctx);
        }
    }

    /// Write the data of a plugin that asked (one a call). Whether one was.
    fn save_plugin_data(&mut self) -> bool {
        let Some(id) = self.plugins_unsaved.pop_first() else { return false };
        if let Some(data) = self.ui.get_mut().as_mut().ok().and_then(|ui| ui.plugin_data(&id)) {
            self.storage.write_cache(&plugin_data_key(&id), data.as_bytes());
            self.plugin_saved.insert(id, data);
        }
        true
    }

    /// What the plugins watch, now.
    fn watch(&self) -> Watch {
        let page = match reading_of(&self.screen) {
            Screen::Epub { reader, .. } => Some(reader.key()),
            Screen::Reader { page, .. } => Some((0, *page)),
            _ => None,
        };
        Watch { book: reading_book(&self.screen), page, asleep: matches!(self.screen, Screen::Sleep { .. }) }
    }

    /// Tell the plugins what changed from `before`: going to sleep now
    /// (before the sleep screen is drawn), the rest when idle.
    fn notice(&mut self, before: Watch) -> Option<RefreshMode> {
        let after = self.watch();
        if after == before {
            return None;
        }
        // Told later, so each says when it happened.
        let time = self.now.map(|t| t as Integer);
        if after.book != before.book {
            if let Some(b) = before.book {
                let mut t = self.plugin_book(b);
                t.set("time", time);
                self.pending.push_back(("book_closed", Value::Table(t)));
            }
            if let Some(b) = after.book {
                let mut t = self.plugin_book(b);
                t.set("time", time);
                self.pending.push_back(("book_opened", Value::Table(t)));
            }
        } else if after.page != before.page
            && let (Some(was), Some(_)) = (before.page, after.page)
        {
            let mut t = self.position_state(false);
            t.set("forward", after.page > Some(was)).set("time", time);
            self.pending.push_back(("page_turned", Value::Table(t)));
        }
        if before.asleep && !after.asleep {
            let mut t = Table::new();
            t.set("time", time);
            self.pending.push_back(("wake", Value::Table(t)));
        }
        if after.asleep && !before.asleep {
            let mut t = Table::new();
            t.set("time", time);
            self.plugins(|ui| ui.hook("sleep", &Value::Table(t), None));
            self.obey(0);
            // Their data first: the reader may be switched off asleep.
            while self.save_plugin_data() {}
        }
        None
    }

    /// One piece of the plugins' idle work: an event to tell them, a timer
    /// due, data to write. `None` if there was none.
    fn plugin_step(&mut self) -> Option<Option<RefreshMode>> {
        if let Some((event, arg)) = self.pending.pop_front() {
            self.plugins(|ui| ui.hook(event, &arg, None));
            return Some(self.obey(0));
        }
        if let Some(now) = self.now
            && self.ui.get_mut().as_mut().is_ok_and(|ui| ui.timer_due(now))
        {
            self.plugins(|ui| ui.timers(now));
            return Some(self.obey(0));
        }
        if self.save_plugin_data() {
            return Some(None);
        }
        None
    }

    /// Whether the plugins have idle work.
    fn plugins_busy(&self) -> bool {
        !self.pending.is_empty()
            || !self.plugins_unsaved.is_empty()
            || self.now.is_some_and(|now| self.ui.try_borrow_mut().is_ok_and(|mut ui| ui.as_mut().is_ok_and(|ui| ui.timer_due(now))))
    }

    /// The plugins, as Settings lists them.
    fn plugin_rows(&self) -> Vec<Table> {
        let ui = self.ui.borrow();
        let Ok(ui) = ui.as_ref() else { return Vec::new() };
        ui.plugins()
            .iter()
            .map(|p| {
                let (state, why) = match &p.state {
                    PluginState::On => ("on", None),
                    PluginState::Off => ("off", None),
                    PluginState::Failed(why) => ("failed", Some(why.as_str())),
                    PluginState::Unusable(why) => ("unusable", Some(why.as_str())),
                };
                let mut t = Table::new();
                t.set("id", p.id.as_str())
                    .set("name", p.name.as_str())
                    .set("version", p.version.as_deref())
                    .set("builtin", p.builtin)
                    .set("state", state)
                    .set("why", why)
                    .set("has_settings", p.on() && p.hooks.iter().any(|h| h == "settings"));
                t
            })
            .collect()
    }

    fn plugin_count(&self) -> usize {
        self.ui.borrow().as_ref().map_or(0, |ui| ui.plugins().len())
    }

    /// Turn the `i`th plugin on or off (a stopped or unusable one: on,
    /// loaded afresh), and remember it.
    fn toggle_plugin(&mut self, i: usize) -> RefreshMode {
        let Some(src) = self.plugin_sources.get(i).cloned() else { return RefreshMode::Fast };
        let on = !self.plugin_on(&src.id);
        if on {
            self.plugins_off.remove(&src.id);
        } else {
            // What it hasn't written yet, first.
            if self.plugins_unsaved.remove(&src.id) {
                self.plugins_unsaved.insert(src.id.clone());
                while self.save_plugin_data() {}
            }
            self.plugins_off.insert(src.id.clone());
        }
        let off: Vec<&str> = self.plugins_off.iter().map(String::as_str).collect();
        self.storage.write_cache(PLUGINS_OFF, off.join("\n").as_bytes());
        let data = self.plugin_saved.get(&src.id).cloned();
        if let Ok(ui) = self.ui.get_mut() {
            ui.set_plugin(&src, on, data.as_deref());
        }
        self.obey(0);
        RefreshMode::Fast
    }

    /// The book menu's items from plugins: (key, label, icon), the key
    /// `plugin:<id>:<item>`.
    fn plugin_menu(&self) -> Vec<(String, String, Option<String>)> {
        let has = self.ui.try_borrow().is_ok_and(|ui| ui.as_ref().is_ok_and(|ui| ui.plugins().iter().any(|p| p.on() && p.menu)));
        if !has {
            return Vec::new();
        }
        let items = self.plugins_drawing(false, |ui| ui.menu()).unwrap_or_default();
        items
            .into_iter()
            .map(|(id, n, label, icon)| (alloc::format!("plugin:{id}:{n}"), label, icon.filter(|i| ui::icon_named(i).is_some())))
            .collect()
    }

    /// Run a plugin's menu item (`plugin:<id>:<item>`), from the book's
    /// menu: what it shows goes over the menu; showing nothing, back to
    /// the book.
    fn plugin_menu_run(&mut self, key: &str) -> RefreshMode {
        let Some((id, n)) = key.strip_prefix("plugin:").and_then(|k| k.rsplit_once(':')) else { return RefreshMode::Fast };
        let (id, n) = (String::from(id), n.parse().unwrap_or(0));
        self.plugins(|ui| ui.menu_run(&id, n));
        let requested = self.obey(0);
        if matches!(self.screen, Screen::Menu { .. }) {
            return stronger(Some(self.resume(None)), requested).unwrap_or(RefreshMode::Full);
        }
        requested.unwrap_or(RefreshMode::Fast)
    }

    /// A book as plugins see it: as the screens do, and its file.
    fn plugin_book(&self, i: usize) -> Table {
        let mut t = self.book_state(i);
        t.set("file", self.books[i].file.as_str());
        t
    }

    /// Where the book open is: as the footer has it, and the document.
    /// `next`: the page after the one showing.
    fn position_state(&self, next: bool) -> Table {
        let mut t = Table::new();
        match reading_of(&self.screen) {
            Screen::Epub { book, reader } => {
                let f = if next { reader.next_footer().unwrap_or(reader.footer()) } else { reader.footer() };
                t = self.footer_state(&self.books[*book], reader, f);
                t.set("chapter_number", f.chapter.0 as Integer)
                    .set("chapters", f.chapter.1 as Integer)
                    .set("document", (if next { reader.next_key().map_or(reader.document(), |k| k.0) } else { reader.document() }) as Integer + 1)
                    .set("documents", reader.documents() as Integer);
            }
            Screen::Reader { book, lines, page, .. } => {
                let pages = page_count(lines.len(), text_rows(&page_box(&self.settings)));
                let page = if next { (*page + 1).min(pages - 1) } else { *page };
                t.set("title", self.books[*book].title.as_str())
                    .set("page", page as Integer + 1)
                    .set("pages", pages as Integer)
                    .set("percent", percent(page, pages) as Integer);
            }
            _ => {}
        }
        t
    }

    /// The answer to a plugin's question that doesn't need the card or to
    /// change anything: those are [`Host::ask`]'s.
    fn answer(&self, what: &str, args: &[Value], next: bool) -> Result<Value, String> {
        let reading = reading_of(&self.screen);
        let ts = Typeset { fonts: &self.fonts, hyph: &self.hyph };
        let arg = |i: usize| args.get(i).and_then(Value::as_integer);
        let reading_any = matches!(reading, Screen::Epub { .. } | Screen::Reader { .. });
        Ok(match what {
            "book" => reading_book(&self.screen).map_or(Value::Nil, |i| Value::Table(self.plugin_book(i))),
            "books" => {
                let mut t = Table::new();
                for i in 0..self.books.len() {
                    t.push(self.plugin_book(i));
                }
                Value::Table(t)
            }
            "position" if reading_any => Value::Table(self.position_state(next)),
            "page_text" => match reading {
                Screen::Epub { reader, .. } => reader.page_text(next).map_or(Value::Nil, Value::from),
                Screen::Reader { body, lines, page, .. } => {
                    let rows = text_rows(&page_box(&self.settings));
                    let page = if next { page + 1 } else { *page };
                    let on_page = lines.iter().skip(page * rows).take(rows);
                    let mut text = String::new();
                    for l in on_page {
                        if !text.is_empty() {
                            text.push(if l.indent { '\n' } else { ' ' });
                        }
                        text.push_str(body.get(l.range.clone()).unwrap_or("").trim());
                    }
                    Value::from(text)
                }
                _ => Value::Nil,
            },
            "page_words" => match reading {
                Screen::Epub { reader, .. } => {
                    let mut t = Table::new();
                    for (word, r) in reader.page_words(next, &ts).unwrap_or_default() {
                        let mut w = rect_table(r);
                        w.set("text", word);
                        t.push(w);
                    }
                    Value::Table(t)
                }
                _ => Value::Nil,
            },
            "word_at" => {
                let (Some(x), Some(y)) = (arg(0), arg(1)) else { return Err(String::from("where? (x, y)")) };
                match reading {
                    Screen::Epub { reader, .. } if !next => match reader.word_at(x as i32, y as i32, &ts) {
                        Some((p, boxes)) => {
                            let mut t = Table::new();
                            let mut b = Table::new();
                            for r in boxes {
                                b.push(rect_table(r));
                            }
                            t.set("word", p.word).set("compound", p.compound).set("before", p.before).set("after", p.after).set("boxes", b);
                            Value::Table(t)
                        }
                        None => Value::Nil,
                    },
                    _ => Value::Nil,
                }
            }
            "chapter_text" => match reading {
                Screen::Epub { reader, .. } => Value::from(reader.chapter_text()),
                Screen::Reader { body, .. } => Value::from(body.as_str()),
                _ => Value::Nil,
            },
            "time" => self.now.map_or(Value::Nil, |t| Value::Integer(t as Integer)),
            "battery" => self.battery.map_or(Value::Nil, |b| Value::Integer(b as Integer)),
            "position" => Value::Nil,
            "document_text" | "dictionaries" | "look_up" => return Err(String::from("can't be asked while drawing")),
            other => return Err(alloc::format!("no such question \"{other}\"")),
        })
    }
}

/// Where the card's own screens live (they replace the built-in ones).
const UI_OVERRIDE: &str = "ui/screens.lua";

/// A script failed: say so, and what it said, instead of the screen.
fn draw_error(fb: &mut Framebuffer, fonts: &Fonts, msg: &str) {
    let _ = fb.clear(PAPER);
    let mut root = Node::new(ui::Kind::Column);
    root.pad = Edges { top: 24, right: 24, bottom: 24, left: 24 };
    root.gap = 12;
    root.children.push(Node::text("UI script error", FontId::UiBold, 24));
    let mut body = Node::text(msg, FontId::Ui, 20);
    if let ui::Kind::Text(t) = &mut body.kind {
        t.wrap = true;
    }
    root.children.push(body);
    let ctx = Ctx { fonts, books: &[], full_cover: None, large_cover: None, images: Default::default() };
    root.layout(&ctx, Rectangle::new(Point::zero(), Size::new(WIDTH, HEIGHT)));
    root.draw(fb, &ctx);
}

fn page_count(lines: usize, rows: usize) -> usize {
    lines.div_ceil(rows).max(1)
}

/// A book's page counts from the card's cache, if they match `layout`.
fn cached_counts<S: Storage>(storage: &mut S, b: &BookInfo, layout: u64) -> Option<PageCounts> {
    let st = storage.stamp(&b.file)?;
    cache::read_pages(&storage.read_cache(&cache::key(&b.file, "pages"))?, st, layout)
}

/// Page counts for every EPUB from the card's caches, where they match
/// `layout`; the books without one, to count.
fn load_page_counts<S: Storage>(storage: &mut S, books: &[BookInfo], layout: u64) -> (BTreeMap<String, PageCounts>, VecDeque<usize>) {
    let (mut pages, mut queue) = (BTreeMap::new(), VecDeque::new());
    for (i, b) in books.iter().enumerate() {
        if b.kind != Kind::Epub || b.problem.is_some() {
            continue;
        }
        match cached_counts(storage, b, layout) {
            Some(c) => {
                pages.insert(b.file.clone(), c);
            }
            None => queue.push_back(i),
        }
    }
    (pages, queue)
}

/// Percent read when `page` (0-based) of `pages` is showing.
fn percent(page: usize, pages: usize) -> usize {
    (page + 1) * 100 / pages.max(1)
}

/// Everything that decides where pages break, hashed: page box, layout
/// version, and the face each text style uses. Bitmap faces by the layout
/// hash in their header (measuring would load every size of every face);
/// outline faces by the widths and heights they give a sample.
pub(crate) fn layout_fingerprint(fonts: &Fonts, b: &PageBox) -> u64 {
    let mut h = cache::Hash::default().u64(LAYOUT_VERSION);
    for v in [b.width, b.height, b.px as i32] {
        h = h.u64(v as u64);
    }
    // Only when it isn't the default, so caches made before it was a
    // setting still match.
    if b.leading != crate::typeset::NORMAL_LEADING {
        h = h.u64(b.leading as u64);
    }
    const SAMPLE: &str = "The quick brown fox jumps over the lazy dog, 1234567890 — “Ahab!” fiﬂ";
    let families = [Family::Serif, Family::Sans, Family::Mono];
    for (family, style) in families.iter().flat_map(|&f| [(false, false), (true, false), (false, true), (true, true)].map(|s| (f, s))) {
        let f = fonts.face(Style { bold: style.0, italic: style.1, family, ..Style::default() });
        if let Some(fh) = f.layout_hash() {
            h = h.u64(fh);
            continue;
        }
        for px in [16, 20, 24, 28, 32, 40] {
            let (a, d, l) = f.vertical_metrics(px);
            h = h.u64(f.measure(SAMPLE, px) as u64).u64(a as u64).u64(d as u64).u64(l as u64);
        }
    }
    h.0
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::font::tests::TEST_FONT;
    use crate::input::Button;
    use crate::ui::ellipsize;

    use alloc::{borrow::ToOwned, vec};
    use crate::testbooks::*;

    /// Books in memory, and an `.inkfall/` folder shared between apps (a
    /// restart is a new app on the same card).
    /// With `stamped`, books have stamps, so caches built from them are
    /// kept and read back.
    pub(crate) struct Mem(pub Vec<(String, Vec<u8>)>, pub alloc::rc::Rc<core::cell::RefCell<BTreeMap<String, Vec<u8>>>>, bool);
    fn mem(books: Vec<(String, Vec<u8>)>) -> Mem {
        Mem(books, Default::default(), false)
    }
    pub(crate) fn stamped(books: Vec<(String, Vec<u8>)>) -> Mem {
        Mem(books, Default::default(), true)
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
        fn list_dir(&mut self, dir: &str) -> Vec<String> {
            let mut names: Vec<String> = self.0.iter().map(|(n, _)| n.clone()).collect();
            names.sort();
            crate::dict::tests::list_in(names.iter(), dir)
        }
        fn stamp(&mut self, name: &str) -> Option<u64> {
            self.2.then(|| self.read(name).map(|b| cache::Hash::default().bytes(&b).0)).flatten()
        }
        fn read_cache(&mut self, key: &str) -> Option<Vec<u8>> {
            self.1.borrow().get(key).cloned()
        }
        fn write_cache(&mut self, key: &str, data: &[u8]) {
            self.1.borrow_mut().insert(key.to_owned(), data.to_vec());
        }
        fn write(&mut self, name: &str, data: &[u8]) -> bool {
            self.0.retain(|(n, _)| n != name);
            self.0.push((name.to_owned(), data.to_vec()));
            true
        }
        // Books are kept apart from `.inkfall/`; books stay sorted.
        fn write_at(&mut self, name: &str, offset: u64, data: &[u8]) -> bool {
            let Some(key) = name.strip_prefix(".inkfall/") else { return false };
            let mut c = self.1.borrow_mut();
            let f = c.entry(key.to_owned()).or_default();
            f.truncate(offset as usize);
            f.extend_from_slice(data);
            true
        }
        fn rename(&mut self, from: &str, to: &str) -> bool {
            let Some(data) = from.strip_prefix(".inkfall/").and_then(|k| self.1.borrow_mut().remove(k)) else { return false };
            self.write(to, &data);
            self.0.sort();
            true
        }
        fn delete(&mut self, name: &str) -> bool {
            if let Some(key) = name.strip_prefix(".inkfall/") {
                return self.1.borrow_mut().remove(key).is_some();
            }
            let n = self.0.len();
            self.0.retain(|(f, _)| f != name);
            self.0.len() < n
        }
        fn free_space(&mut self) -> Option<u64> {
            Some(10_000_000)
        }
    }

    pub(crate) fn fonts() -> Fonts {
        let f = || Font::from_bytes(TEST_FONT).unwrap();
        Fonts::new(f(), f(), BookFaces::regular(f()))
    }

    /// Glyph memory after boot, the library, and pages of a real book, against
    /// all of every face: `cargo test -p inkfall-core -- --ignored font_memory --nocapture`.
    /// Needs the books and built fonts in sdcard/.
    #[test]
    #[ignore]
    fn font_memory() {
        let Some(fonts) = crate::reader::speed::sd_fonts() else { return };
        let books: Vec<(String, Vec<u8>)> = crate::reader::speed::sd_books()
            .iter()
            .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(p).unwrap()))
            .collect();
        let all: usize = [
            "ui-regular", "ui-bold", "Literata/regular", "Literata/bold", "Literata/italic", "Literata/bold-italic", "mono", "mono-bold", "icons",
        ]
        .iter()
        .map(|n| crate::bitfont::BitmapFont::parse(&std::fs::read(alloc::format!("{}/../../sdcard/fonts/{n}.ifnt", env!("CARGO_MANIFEST_DIR"))).unwrap()).unwrap())
        .map(|f| f.sizes.iter().map(|s| s.bitmap_bytes()).sum::<usize>())
        .sum();
        let mut a = App::new(mem(books), fonts);
        let report = |a: &App<Mem>, when: &str| {
            let f = &*a.fonts;
            let book = f.book();
            let faces = [
                ("ui", Some(&f.ui)), ("ui-bold", Some(&f.ui_bold)), ("reader", Some(&book.regular)), ("reader-bold", book.bold.as_ref()),
                ("reader-italic", book.italic.as_ref()), ("reader-bold-italic", book.bold_italic.as_ref()),
                ("mono", f.mono.as_ref()), ("mono-bold", f.mono_bold.as_ref()), ("icons", f.icons.as_ref()),
            ];
            let (mut n, mut bytes, mut metrics, mut detail) = (0, 0, 0, String::new());
            for (name, face) in faces {
                let Some(b) = face.and_then(Font::bitmap) else { continue };
                metrics += b.metrics_bytes();
                let (sn, sb) = b.loaded();
                if sn > 0 {
                    n += sn;
                    bytes += sb;
                    detail += &alloc::format!(" {name}:{sn}");
                }
            }
            std::eprintln!("{when}: images of {n} sizes, {} KB of {} KB ({detail} ); metrics {} KB", bytes / 1024, all / 1024, metrics / 1024);
        };
        report(&a, "boot");
        let mut fb = Framebuffer::new();
        a.render(&mut fb);
        report(&a, "library");
        open_book(&mut a, 0); // detail page of the first book
        a.render(&mut fb);
        a.handle(Event::Power); // read
        for _ in 0..20 {
            a.render(&mut fb);
            a.handle(Event::Next);
        }
        report(&a, "20 pages");
        while a.busy() {
            a.tick();
        }
        report(&a, "whole book counted");
    }

    pub(crate) fn app() -> App<Mem> {
        let long = "word ".repeat(40 * text_rows(&page_box(&Settings::default())) * 3); // several pages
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
        assert_eq!(open_book(&mut a, 1), Some(RefreshMode::Full));
        assert_eq!(a.handle(Event::Prev), None, "already on first page");
        assert_eq!(a.handle(Event::Next), Some(RefreshMode::Fast));
        a.render(&mut Framebuffer::new());
        assert_eq!(a.handle(Event::Home), Some(RefreshMode::Full));
        a.render(&mut Framebuffer::new());
        assert_eq!(a.progress.get("b.txt").map(|p| p.spot), Some(Spot::Page(1)));
        assert!(matches!(a.screen, Screen::Library { anchor: 1 }), "returns to the book's page");
    }

    #[test]
    fn reopening_resumes_page() {
        let mut a = app();
        open_book(&mut a, 1);
        a.handle(Event::Next);
        a.handle(Event::Next);
        a.handle(Event::Home);
        open_book(&mut a, 1);
        assert!(matches!(a.screen, Screen::Reader { page: 2, .. }));
    }

    /// A restart: a new app on the same card.
    fn restart(a: App<Mem>) -> App<Mem> {
        let s = a.storage;
        App::new(Mem(s.0, s.1, s.2), fonts())
    }

    #[test]
    fn positions_survive_a_restart() {
        let mut a = app();
        open_book(&mut a, 1);
        a.handle(Event::Next);
        a.handle(Event::Next);
        a.handle(Event::Home); // leaving writes at once
        let mut a = restart(a);
        assert_eq!(a.progress.get("b.txt").map(|p| (p.spot, p.page.map(|(n, _)| n))), Some((Spot::Page(2), Some(3))));
        assert!(!a.busy(), "nothing left to write");
        open_book(&mut a, 1);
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
            Progress { spot: Spot::Epub(Position { spine: 3, block: 41, offset: 620 }), percent: 55, page: None },
        ];
        for p in ps {
            let d = p.encode();
            assert_eq!(Progress::decode(&d), Some(p));
            assert_eq!(Progress::decode(&d[..d.len() - 1]), None, "truncated");
            assert_eq!(Progress::decode(&[d.as_slice(), &[0]].concat()), None, "trailing bytes");
        }
        // Version 1 had no offset: the block's last page, as it was.
        let mut w = cache::Writer(Vec::new());
        w.0.extend_from_slice(b"IKRD");
        w.u16(1);
        w.u64(0);
        w.u8(1);
        w.u32(3);
        w.u32(41);
        w.u8(55);
        w.u32(0);
        w.u32(0);
        assert_eq!(Progress::decode(&w.0).map(|p| p.spot), Some(Spot::Epub(Position { spine: 3, block: 41, offset: usize::MAX })));
        assert_eq!(Progress::decode(b"IKPGjunk"), None, "another record");
        assert_eq!(Progress::decode(b""), None);
    }

    #[test]
    fn broken_epub_is_listed_with_its_problem_and_has_a_detail_page() {
        let mut a = app();
        let b = &a.books()[2];
        assert_eq!((b.kind, b.title.as_str()), (Kind::Epub, "broken"));
        assert!(b.problem.is_some());
        assert_eq!(open_book(&mut a, 2), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Detail { book: 2, .. }));
        a.render(&mut Framebuffer::new());
        assert_eq!(a.handle(Event::Tap { x: 30, y: 30 }), Some(RefreshMode::Full), "back link");
        assert!(matches!(a.screen, Screen::Library { anchor: 2 }));
    }

    #[test]
    fn tabs_list_what_they_say() {
        let mut a = app();
        assert_eq!(a.shelf(), [0, 1, 2], "Library: every book");
        // Start b.txt, come back: Reading lists only it.
        open_book(&mut a, 1);
        a.handle(Event::Next);
        a.handle(Event::Home);
        assert_eq!(tap(&mut a, "tab:reading"), Some(RefreshMode::Full));
        assert_eq!((a.tab, a.shelf()), (Tab::Reading, alloc::vec![1]));
        assert!(matches!(a.screen, Screen::Library { anchor: 1 }), "on the open book's page");
        assert_eq!(tap(&mut a, "tab:reading"), None, "already showing");
        a.render(&mut Framebuffer::new());
        // One page: Next has nowhere to turn to, and Power selects nothing.
        assert_eq!(a.handle(Event::Next), None);
        assert_eq!(a.handle(Event::Power), None);
        open_book(&mut a, 1);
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
        assert_eq!(a.handle(Event::Tap { x: 100, y: 600 }), None, "no covers to tap");
        a.handle(Event::Home);
        assert_eq!(a.tab, Tab::Library);
        assert!(matches!(a.screen, Screen::Library { anchor: 1 }), "still on that book's page");
    }

    #[test]
    fn favorites_toggle_list_and_survive_a_restart() {
        let mut a = app();
        // broken.epub: its detail page can't read, so Power is Favorites.
        open_book(&mut a, 2);
        assert!(matches!(a.screen, Screen::Detail { book: 2, .. }));
        assert_eq!(a.handle(Event::Next), None, "nothing to move the focus to");
        a.render(&mut Framebuffer::new());
        assert_eq!(a.handle(Event::Power), Some(RefreshMode::Fast));
        assert!(a.favorites.contains("broken.epub"));
        a.handle(Event::Home);
        a.handle(Event::Home);
        a.handle(Event::Home);
        assert_eq!((a.tab, a.shelf()), (Tab::Favorites, alloc::vec![2]));
        let mut a = restart(a);
        assert!(a.favorites.contains("broken.epub"), "saved on the card");
        // And off again, by a tap on the button.
        open_book(&mut a, 2);
        let tree = a.screen_tree("detail", a.detail_state(2, false)).unwrap();
        let at = find_tap(&tree, "favorite").expect("a Favorites button");
        assert_eq!(a.handle(Event::Tap { x: at.0, y: at.1 }), Some(RefreshMode::Fast));
        assert!(restart(a).favorites.is_empty());
    }

    /// The centre of the node whose tap is `tap`.
    pub(crate) fn find_tap(n: &Node, tap: &str) -> Option<(u16, u16)> {
        if n.tap.as_deref() == Some(tap) {
            let c = n.rect.center();
            return Some((c.x as u16, c.y as u16));
        }
        n.children.iter().find_map(|c| find_tap(c, tap))
    }

    const PULL: Event = Event::Swipe { x0: 240, y0: 5, x1: 250, y1: 400 };

    /// Tap what the quick menu's script sends `tap` for.
    fn quick_tap(a: &mut App<Mem>, tap: &str) -> Option<RefreshMode> {
        let at = find_tap(&a.current_tree().expect("a script screen"), tap).unwrap_or_else(|| panic!("no {tap:?}"));
        a.handle(Event::Tap { x: at.0, y: at.1 })
    }

    #[test]
    fn quick_menu_pulls_down_from_the_top_and_goes_away() {
        let mut a = app();
        // Only from the top edge, and down.
        assert_eq!(a.handle(Event::Swipe { x0: 240, y0: 300, x1: 240, y1: 700 }), None);
        assert_eq!(a.handle(Event::Swipe { x0: 20, y0: 10, x1: 400, y1: 120 }), None, "mostly sideways");
        assert_eq!(a.handle(PULL), Some(RefreshMode::Fast));
        assert!(matches!(a.screen, Screen::Quick { .. }));
        a.render(&mut Framebuffer::new());
        assert_eq!(a.handle(PULL), None, "already down");
        // Away: Home, a tap under it, a swipe up.
        assert_eq!(a.handle(Event::Home), Some(RefreshMode::Fast));
        assert!(matches!(a.screen, Screen::Library { .. }));
        a.handle(PULL);
        assert_eq!(a.handle(Event::Tap { x: 240, y: 760 }), Some(RefreshMode::Fast), "below the sheet");
        assert!(matches!(a.screen, Screen::Library { .. }));
        a.handle(PULL);
        assert_eq!(a.handle(Event::Swipe { x0: 240, y0: 600, x1: 230, y1: 200 }), Some(RefreshMode::Fast));
        assert!(matches!(a.screen, Screen::Library { .. }));
    }

    #[test]
    fn quick_menu_sets_the_light_and_keeps_it() {
        let mut a = app();
        assert_eq!(a.frontlight(), Frontlight::default(), "off at first");
        a.handle(PULL);
        quick_tap(&mut a, "light");
        assert!(a.settings.light);
        let on = a.frontlight();
        assert!(on.cool > 0 && on.warm > 0);
        // A step of the bar, then one more.
        quick_tap(&mut a, "brightness:10");
        assert_eq!(a.settings.brightness, 100);
        assert!(find_tap(&a.current_tree().unwrap(), "brightness:+1").is_none(), "already brightest: no +");
        quick_tap(&mut a, "warmth:-1");
        assert_eq!(a.settings.warmth, 20);
        // The buttons: Next moves the focus, Power steps the level (round).
        a.handle(Event::Prev);
        assert!(matches!(a.screen, Screen::Quick { focus: 0, .. }), "the tap focused warmth; back to brightness");
        a.handle(Event::Power);
        assert_eq!(a.settings.brightness, 10, "past the last, the first");
        // Off again keeps the level for next time.
        quick_tap(&mut a, "light");
        assert_eq!(a.frontlight(), Frontlight::default());
        quick_tap(&mut a, "light");
        a.handle(Event::Home);
        let a2 = restart(a);
        assert_eq!((a2.settings.light, a2.settings.brightness, a2.settings.warmth), (true, 10, 20), "saved on closing");
        // Asleep, the light is off.
        let mut a = a2;
        a.handle(Event::Sleep);
        assert_eq!(a.frontlight(), Frontlight::default());
        a.handle(Event::Next);
        assert!(a.frontlight().cool > 0, "back on waking");
    }

    #[test]
    fn quick_font_size_lays_the_page_out_again_in_place() {
        let mut a = app();
        open_book(&mut a, 1); // b.txt
        a.handle(Event::Next);
        a.handle(Event::Next);
        let start = |a: &App<Mem>, s: &Settings| {
            let Screen::Quick { back, .. } = &a.screen else { panic!("not open") };
            let Screen::Reader { lines, page, .. } = &**back else { panic!("not reading") };
            (lines[page * text_rows(&page_box(s))].range.start, lines.len())
        };
        a.handle(PULL);
        let old = a.settings;
        let (at, n) = start(&a, &old);
        quick_tap(&mut a, "font_size:+1");
        assert!(a.settings.font_px > old.font_px);
        let (at2, n2) = start(&a, &a.settings.clone());
        assert!(n2 > n, "bigger text, more lines");
        assert!(at2 <= at && at - at2 < 400, "the page still holds where it was ({at2} vs {at})");
        a.render(&mut Framebuffer::new());
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Reader { .. }));
        assert_eq!(restart(a).settings.font_px, old.font_px + 2, "saved");
    }

    /// [`fonts`] plus a second typeface (the tiny bitmap sample, so its
    /// widths differ).
    fn two_typefaces() -> Fonts {
        let f = fonts();
        let faces = BookFaces::regular(Font::from_bytes(&crate::bitfont::tests::sample().encode()).unwrap());
        f.books.push(Typeface { name: "Atkinson".into(), faces });
        f
    }

    /// A card's `fonts/` folder for [`Fonts::load`]: these paths (in it),
    /// every font file the tests' face.
    pub(crate) struct FontDir(pub Vec<&'static str>);

    impl FontFiles for FontDir {
        fn list(&mut self, dir: &str) -> Vec<String> {
            let prefix = if dir.is_empty() { String::new() } else { alloc::format!("{dir}/") };
            let mut out: Vec<String> = self
                .0
                .iter()
                .filter_map(|p| p.strip_prefix(prefix.as_str()))
                .map(|rest| match rest.split_once('/') {
                    Some((d, _)) => alloc::format!("{d}/"),
                    None => rest.into(),
                })
                .collect();
            out.sort();
            out.dedup();
            out
        }

        fn open(&mut self, name: &str) -> Result<Option<Font>, String> {
            let there = ["ifnt", "ttf", "otf"].iter().any(|e| self.0.contains(&alloc::format!("{name}.{e}").as_str()));
            Ok(there.then(|| Font::from_bytes(TEST_FONT).unwrap()))
        }
    }

    #[test]
    fn typefaces_are_the_card_s_folders() {
        let ui = ["ui-regular.ifnt", "ui-bold.ifnt", "mono.ifnt"];
        let card = |more: &[&'static str]| FontDir([&ui[..], more].concat());
        // Folders with a regular.ifnt, in name order, any case; folders
        // without one left out, and those with font files to convert
        // waiting; Literata first if it's there.
        let mut dir = card(&[
            "Empty/OFL.txt",
            "Literata/regular.ifnt",
            "Literata/italic.ifnt",
            "Zilla/regular.ifnt",
            "inter/regular.ifnt",
            "EB Garamond/EBGaramond-Regular.ttf",
            "Half/regular.ifnt",
            "Half/Half-Bold.ttf",
            "Half/Half-Regular.ttf",
        ]);
        let f = Fonts::load(&mut dir).unwrap();
        let names: Vec<&str> = f.books.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["inter", "Literata", "Zilla"]);
        assert_eq!(f.waiting, ["EB Garamond", "Half"], "bold still to make: not listed yet");
        assert_eq!((f.default_typeface(), f.find_typeface("LITERATA"), f.find_typeface("Empty")), (1, Some(1), None));
        assert!(core::ptr::eq(f.book(), &f.books[1].faces), "set in Literata");
        assert!(f.books[1].faces.italic.is_some() && f.books[1].faces.bold.is_none());
        // Without Literata, the first; with no typeface at all, an error.
        let f = Fonts::load(&mut card(&["Zilla/regular.ifnt", "inter/regular.ifnt"])).unwrap();
        assert_eq!(f.default_typeface(), 0);
        assert!(Fonts::load(&mut card(&["Empty/OFL.txt", "EB/EB-Regular.ttf"])).is_err());
    }

    /// Every text on screen, joined.
    pub(crate) fn screen_text(n: &Node) -> String {
        let mut out = String::new();
        if let crate::ui::Kind::Text(t) = &n.kind {
            out.push_str(&t.text);
            out.push('\n');
        }
        for c in &n.children {
            out.push_str(&screen_text(c));
        }
        out
    }

    /// Converts in `steps` steps into the tests' bitmap sample, noting the
    /// files and axes it was given.
    struct FakeConverter {
        steps: u64,
        at: u64,
        started: alloc::rc::Rc<RefCell<Vec<(Vec<u8>, Vec<([u8; 4], f32)>)>>>,
        fail: bool,
    }

    impl Converter for FakeConverter {
        fn start(&mut self, data: Vec<u8>, axes: &[([u8; 4], f32)]) -> Result<(), String> {
            self.started.borrow_mut().push((data, axes.to_vec()));
            self.at = 0;
            Ok(())
        }
        fn step(&mut self) -> Result<Option<Vec<u8>>, String> {
            if self.fail {
                return Err("not a font".into());
            }
            self.at += 1;
            Ok((self.at == self.steps).then(|| crate::bitfont::tests::sample().encode()))
        }
        fn progress(&self) -> (u64, u64) {
            (self.at, self.steps)
        }
    }

    #[test]
    fn typefaces_dropped_on_the_card_are_converted_in_the_background() {
        let mut files = vec![
            ("a.txt".to_owned(), b"short".to_vec()),
            ("fonts/EB Garamond/EBGaramond-Regular.ttf".to_owned(), b"regular".to_vec()),
            ("fonts/EB Garamond/EBGaramond-Italic.ttf".to_owned(), b"italic".to_vec()),
        ];
        let mut f = fonts();
        f.waiting = vec!["EB Garamond".into()];
        let mut a = App::new(mem(files.clone()), f);
        assert!(!a.busy(), "no converter: it waits");
        let started = alloc::rc::Rc::new(RefCell::new(Vec::new()));
        a.set_converter(Box::new(FakeConverter { steps: 40, at: 0, started: started.clone(), fail: false }));
        assert!(a.busy());
        a.handle(PULL);
        let mut shown = Vec::new();
        let mut refreshes = 0;
        while a.busy() {
            if a.tick().is_some() {
                refreshes += 1;
            }
            if let Some((_, p)) = a.font_progress() {
                shown.push(p);
            }
        }
        assert!(shown.windows(2).all(|w| w[0] <= w[1]), "progress only grows: {shown:?}");
        assert!(shown.first() < Some(&10) && shown.last() > Some(&90), "{shown:?}");
        assert!((15..=22).contains(&refreshes), "a refresh every 5%, not every step: {refreshes}");
        // Both files, in order, as they are; the .ifnt files beside them;
        // the typeface listed, at the end, with its italic.
        let started = started.borrow();
        assert_eq!(started.iter().map(|s| s.0.as_slice()).collect::<Vec<_>>(), [&b"regular"[..], b"italic"]);
        assert!(a.storage.read("fonts/EB Garamond/regular.ifnt").is_some() && a.storage.read("fonts/EB Garamond/italic.ifnt").is_some());
        let t = a.fonts.find_typeface("EB Garamond").expect("listed");
        assert_eq!(t as usize, a.fonts.books.len() - 1);
        assert!(a.fonts.books[t as usize].faces.italic.is_some() && a.fonts.books[t as usize].faces.bold.is_none());
        assert!(find_tap(&a.current_tree().unwrap(), "typeface:+1").is_some(), "something to step to now");
        assert!(!screen_text(&a.current_tree().unwrap()).contains("Preparing"), "the bar has gone");

        // While it runs, quick settings say so; a failure is shown in Settings.
        files.retain(|(n, _)| !n.ends_with("Italic.ttf"));
        let mut f = fonts();
        f.waiting = vec!["EB Garamond".into()];
        let mut a = App::new(mem(files), f);
        a.set_converter(Box::new(FakeConverter { steps: 40, at: 0, started: Default::default(), fail: false }));
        a.handle(PULL);
        for _ in 0..10 {
            a.tick();
        }
        let text = screen_text(&a.current_tree().unwrap());
        assert!(text.contains("Preparing EB Garamond…"), "{text}");
        let mut f = fonts();
        f.waiting = vec!["EB Garamond".into()];
        let mut a = App::new(a.storage, f);
        a.set_converter(Box::new(FakeConverter { steps: 40, at: 0, started: Default::default(), fail: true }));
        while a.busy() {
            a.tick();
        }
        assert_eq!(a.fonts.find_typeface("EB Garamond"), None);
        a.handle(PULL);
        quick_tap(&mut a, "settings");
        let text = screen_text(&a.current_tree().unwrap());
        assert!(text.contains("Couldn't prepare EB Garamond: not a font"), "{text}");
    }

    #[test]
    fn typeface_from_quick_menu_and_settings() {
        // With one typeface on the card there's nothing to step to.
        let mut a = app();
        a.handle(PULL);
        let tree = a.current_tree().unwrap();
        assert!(find_tap(&tree, "typeface:+1").is_none() && find_tap(&tree, "typeface:-1").is_none());
        a.handle(Event::Home);
        // With two: Literata, then Atkinson, laid out again in place.
        let mut a = App::new(a.storage, two_typefaces());
        open_book(&mut a, 1); // b.txt
        a.handle(PULL);
        let layout = a.layout;
        quick_tap(&mut a, "typeface:+1");
        assert_eq!((a.settings.typeface, a.label(Setting::Typeface)), (1, "Atkinson"));
        assert!(core::ptr::eq(a.fonts.book(), &a.fonts.books[1].faces), "book text in it");
        assert_ne!(a.layout, layout, "pages counted again");
        assert!(find_tap(&a.current_tree().unwrap(), "typeface:+1").is_none(), "the last one");
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Reader { .. }));
        // Kept, by name: a typeface added before it doesn't change it.
        let s = a.storage;
        let a = App::new(Mem(s.0, s.1, s.2), two_typefaces());
        assert_eq!(a.settings.typeface, 1, "saved");
        let s = a.storage;
        let mut three = fonts();
        let face = |b: &[u8]| BookFaces::regular(Font::from_bytes(b).unwrap());
        let sample = crate::bitfont::tests::sample().encode();
        three.books = Typefaces::new(alloc::vec![
            Typeface { name: "Aardvark".into(), faces: face(TEST_FONT) },
            Typeface { name: DEFAULT_TYPEFACE.into(), faces: face(TEST_FONT) },
            Typeface { name: "Atkinson".into(), faces: face(&sample) },
        ]);
        let a = App::new(Mem(s.0, s.1, s.2), three);
        assert_eq!(a.label(Setting::Typeface), "Atkinson", "by name");
        // When its files are gone, the default again.
        let mut a = restart(a);
        assert_eq!(a.settings.typeface, 0, "not on the card");
        assert!(core::ptr::eq(a.fonts.book(), &a.fonts.books[0].faces));
        // In Settings, Power on it cycles past typefaces that aren't there.
        a.handle(PULL);
        quick_tap(&mut a, "settings");
        let i = Setting::LISTED.iter().position(|&s| s == Setting::Typeface).unwrap();
        a.focus_setting(i);
        a.handle(Event::Power);
        assert_eq!(a.settings.typeface, 0);
    }

    #[test]
    fn quick_menu_buttons() {
        let mut a = app();
        open_book(&mut a, 1); // reading b.txt
        a.handle(PULL);
        assert_eq!(quick_tap(&mut a, "refresh"), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Reader { .. }), "away, with a full refresh");
        // Settings from a book returns to the book.
        a.handle(PULL);
        quick_tap(&mut a, "settings");
        assert!(matches!(a.screen, Screen::Settings { reading: Some(_), .. }));
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Reader { .. }));
        // Over the book's menu too.
        a.handle(Event::Power);
        a.handle(PULL);
        a.render(&mut Framebuffer::new());
        quick_tap(&mut a, "settings");
        assert!(matches!(a.screen, Screen::Settings { reading: Some(_), .. }));
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Reader { .. }));
        // Sleep puts it away first: waking shows the book.
        a.handle(PULL);
        quick_tap(&mut a, "sleep");
        assert!(matches!(a.screen, Screen::Sleep { .. }));
        a.handle(Event::Next);
        assert!(matches!(a.screen, Screen::Reader { .. }));
        // From the library: the library's settings.
        a.handle(Event::Home);
        a.handle(PULL);
        quick_tap(&mut a, "settings");
        assert!(matches!(a.screen, Screen::Settings { reading: None, library: 1, .. }));
    }

    #[test]
    fn settings_change_the_page_and_are_kept() {
        let mut a = app();
        let pages = |a: &mut App<Mem>| {
            a.screen = Screen::Library { anchor: 1 };
            open_book(a, 1);
            let Screen::Reader { lines, .. } = &a.screen else { panic!("not reading") };
            let n = page_count(lines.len(), text_rows(&page_box(&a.settings)));
            a.handle(Event::Home);
            n
        };
        let before = pages(&mut a);
        // The header's Settings.
        let tree = a.screen_tree("library", a.library_state(1)).unwrap();
        let at = find_tap(&tree, "nav:settings").expect("a Settings button");
        assert_eq!(a.handle(Event::Tap { x: at.0, y: at.1 }), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Settings { selected: 0, .. }));
        a.render(&mut Framebuffer::new());
        // Buttons: Power steps the focused setting; Next moves on. The first
        // is the typeface, with only one here: Power leaves it.
        a.handle(Event::Power);
        assert_eq!(a.settings.typeface, 0, "no other typeface on the card");
        a.handle(Event::Next);
        assert_eq!(a.handle(Event::Power), Some(RefreshMode::Fast));
        assert_eq!(a.settings.font_px, 26);
        for _ in 0..5 {
            a.handle(Event::Next);
        }
        a.handle(Event::Power);
        assert_eq!((a.settings.full_every, a.policy.full_every), (20, 20), "refresh applies at once");
        // A tap on +: line spacing.
        let tree = a.screen_tree("settings", a.settings_state(4, false)).unwrap();
        let at = find_tap(&tree, "set:line_spacing:+1").unwrap();
        a.handle(Event::Tap { x: at.0, y: at.1 });
        assert_eq!(a.settings.label(Setting::LineSpacing), "Relaxed");
        assert!(matches!(a.screen, Screen::Settings { selected: 4, .. }), "the tapped one gets the focus");
        let layout = a.layout;
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Library { anchor: 1 }), "back where it was");
        assert_ne!(a.layout, layout, "page counts are for the new page shape");
        assert!(pages(&mut a) > before, "bigger, wider-spaced text takes more pages");
        let a = restart(a);
        assert_eq!((a.settings.font_px, a.settings.full_every), (26, 20), "saved on the card");
        assert_eq!(a.policy.full_every, 20);
    }

    #[test]
    fn sleep_shows_the_book_and_wakes_where_it_was() {
        let mut a = app();
        open_book(&mut a, 1);
        a.handle(Event::Next);
        assert_eq!(a.handle(Event::Sleep), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Sleep { book: Some(1), .. }));
        assert!(a.unsaved.is_empty(), "the position is saved before sleeping");
        let mut fb = Framebuffer::new();
        a.render(&mut fb);
        assert!(fb.as_bytes().iter().any(|b| *b != 0xFF), "its title page");
        assert_eq!(a.handle(Event::Sleep), None, "already asleep");
        // Any key wakes, without acting: still page 2.
        assert_eq!(a.handle(Event::Next), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Reader { page: 1, .. }));
        // From the library after a restart: the book last opened.
        a.handle(Event::Home);
        let mut a = restart(a);
        a.handle(Event::Sleep);
        assert!(matches!(a.screen, Screen::Sleep { book: Some(1), .. }));
    }

    #[test]
    fn book_menu_opens_resumes_and_leaves() {
        let mut a = app();
        open_book(&mut a, 1); // b.txt
        a.handle(Event::Next);
        assert!(matches!(a.screen, Screen::Reader { page: 1, .. }));
        // Power opens the menu; plain text has no contents.
        assert_eq!(a.handle(Event::Power), Some(RefreshMode::Full));
        let Screen::Menu { selected: 0, reading } = &a.screen else { panic!("no menu") };
        assert_eq!(menu_items(reading, &a.marks), ["settings", "library"]);
        assert!(a.unsaved.is_empty(), "the position is saved on opening it");
        a.render(&mut Framebuffer::new());
        // Home goes back to the same page.
        assert_eq!(a.handle(Event::Home), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Reader { page: 1, .. }));
        // A tap in the middle of the page opens it too; the edges still turn.
        a.handle(Event::Tap { x: 240, y: 400 });
        assert!(matches!(a.screen, Screen::Menu { .. }));
        a.handle(Event::Home);
        a.handle(Event::Tap { x: 450, y: 100 });
        assert!(matches!(a.screen, Screen::Reader { page: 2, .. }));
        // "Library" (by tap) leaves the book where it was.
        a.handle(Event::Power);
        let tree = a.screen_tree("menu", match &a.screen {
            Screen::Menu { selected, reading } => a.menu_state(*selected, reading),
            _ => unreachable!(),
        });
        let at = find_tap(&tree.unwrap(), "item:library").expect("a Library item");
        assert_eq!(a.handle(Event::Tap { x: at.0, y: at.1 }), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Library { anchor: 1 }));
        assert_eq!(a.progress.get("b.txt").map(|p| p.spot), Some(Spot::Page(2)));
    }

    #[test]
    fn text_settings_from_a_book_keep_its_place() {
        let mut a = app();
        open_book(&mut a, 1);
        for _ in 0..3 {
            a.handle(Event::Next);
        }
        let first_byte = |a: &App<Mem>| {
            let Screen::Reader { lines, page, .. } = &a.screen else { panic!("not reading") };
            lines[page * text_rows(&page_box(&a.settings))].range.start
        };
        let before = first_byte(&a);
        a.handle(Event::Power); // menu
        a.handle(Event::Power); // Text settings
        assert!(matches!(a.screen, Screen::Settings { reading: Some(_), .. }));
        a.handle(Event::Power); // font size up
        a.handle(Event::Power);
        assert_eq!(a.handle(Event::Home), Some(RefreshMode::Full));
        // Back in the book, laid out again: the page shows where it was.
        let Screen::Reader { lines, page, .. } = &a.screen else { panic!("not back in the book") };
        let rows = text_rows(&page_box(&a.settings));
        let shown = &lines[page * rows..lines.len().min((page + 1) * rows)];
        assert!(shown.iter().any(|l| l.range.contains(&before) || l.range.start == before), "page {page} doesn't hold byte {before}");
        // Settings only for refresh: the book stays as it was.
        let page_now = *page;
        a.handle(Event::Power);
        a.handle(Event::Power);
        for _ in 0..3 {
            a.handle(Event::Next);
        }
        a.handle(Event::Power); // refresh
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Reader { page, .. } if page == page_now));
    }

    #[test]
    fn contents_jump_to_a_chapter() {
        let mut a = App::new(mem(vec![("m.epub".to_owned(), long_book())]), fonts());
        open_book(&mut a, 0); // detail
        a.handle(Event::Power); // reading
        a.handle(Event::Power); // menu
        let Screen::Menu { reading, .. } = &a.screen else { panic!("no menu") };
        // (Its first page may be a cover: "image" comes second then.)
        let items = menu_items(reading, &a.marks);
        assert_eq!((items[0], &items[items.len() - 2..]), ("contents", &["settings", "details"][..]));
        a.handle(Event::Power); // contents
        let Screen::Contents { selected, .. } = a.screen else { panic!("no contents") };
        a.render(&mut Framebuffer::new());
        // Five entries on, and open it.
        let target = selected + 5;
        for _ in 0..5 {
            a.handle(Event::Next);
        }
        assert_eq!(a.handle(Event::Power), Some(RefreshMode::Full));
        let Screen::Epub { reader, .. } = &a.screen else { panic!("not reading") };
        assert_eq!(reader.current_entry(), Some(target), "at the entry chosen");
        assert!(a.progress.contains_key("m.epub"));
        // The contents open again on that entry; the list pages by tap.
        a.handle(Event::Power);
        a.handle(Event::Power);
        assert!(matches!(a.screen, Screen::Contents { selected, .. } if selected == target));
        let n = match &a.screen {
            Screen::Contents { reading, .. } => match &**reading {
                Screen::Epub { reader, .. } => reader.contents_len(),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };
        if n > CONTENTS_ROWS {
            let tree = a.screen_tree("contents", match &a.screen {
                Screen::Contents { selected, reading } => a.contents_state(*selected, reading),
                _ => unreachable!(),
            });
            let at = find_tap(&tree.unwrap(), "page:1").expect("a next-page arrow");
            assert_eq!(a.handle(Event::Tap { x: at.0, y: at.1 }), Some(RefreshMode::Full));
            assert!(matches!(a.screen, Screen::Contents { selected, .. } if selected == (target / CONTENTS_ROWS + 1) * CONTENTS_ROWS));
        }
        // Home goes back to the menu, as the back bar does; "About this
        // book" (the last item) leaves for the detail page.
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Menu { .. }));
        a.handle(Event::Prev);
        a.handle(Event::Power);
        assert!(matches!(a.screen, Screen::Detail { .. }));
    }

    /// A reader of [`epub_with_chapters`], its page counts done.
    fn reading_chapters() -> App<Mem> {
        let mut a = App::new(mem(vec![("c.epub".to_owned(), epub_with_chapters())]), fonts());
        open_book(&mut a, 0); // detail
        a.handle(Event::Power); // reading
        while a.busy() {
            a.tick();
        }
        a
    }

    fn reader_of(a: &App<Mem>) -> &EpubReader<Vec<u8>> {
        match &a.screen {
            Screen::Epub { reader, .. } => reader,
            _ => panic!("not reading"),
        }
    }

    /// Open book `i` from the library: tap its cover (nothing is selected
    /// there for Power to open).
    pub(crate) fn open_book(a: &mut App<Mem>, i: usize) -> Option<RefreshMode> {
        tap(a, &format!("book:{i}"))
    }

    /// Tap what the screen showing labels `tap`.
    pub(crate) fn tap(a: &mut App<Mem>, tap: &str) -> Option<RefreshMode> {
        let tree = a.current_tree().expect("a script screen");
        let at = find_tap(&tree, tap).unwrap_or_else(|| panic!("nothing to tap for {tap:?}"));
        a.handle(Event::Tap { x: at.0, y: at.1 })
    }

    #[test]
    fn contents_lists_sections_and_jumps_to_them() {
        let mut a = reading_chapters();
        let r = reader_of(&a);
        let all = r.contents();
        assert_eq!(all.iter().map(|e| (e.title.as_str(), e.depth)).collect::<Vec<_>>(), [("One", 0), ("One, first part", 1), ("One, second part", 1), ("Two", 0), ("Three", 0)]);
        assert!(all.windows(2).all(|w| w[0].page <= w[1].page), "pages in order: {all:?}");
        assert_eq!(r.chapter_number(), (1, 3), "sections aren't chapters");
        // Open the contents and choose the second section.
        a.handle(Event::Power); // menu
        a.handle(Event::Power); // contents
        assert!(matches!(a.screen, Screen::Contents { selected: 0, .. }));
        a.handle(Event::Next);
        a.handle(Event::Next);
        a.handle(Event::Power);
        let r = reader_of(&a);
        assert_eq!(r.current_entry(), Some(2));
        assert_eq!(r.page_number().map(|p| p.0), all[2].page);
        assert_eq!(r.chapter_number().0, 1, "still chapter one");
    }

    /// Once counted, a jump into another chapter lays out only its page
    /// (the rest when idle); after a restart too, from the cached starts.
    #[test]
    fn jumps_lay_out_their_page_alone() {
        let mut a = reading_chapters();
        let total = reader_of(&a).page_number().unwrap().1;
        for run in 0..2 {
            a.handle(Event::Power); // menu
            tap(&mut a, "item:goto");
            for _ in 0..4 {
                tap(&mut a, "digit:9");
            }
            tap(&mut a, "go");
            let r = reader_of(&a);
            assert_eq!(r.page_number(), Some((total, total)), "run {run}");
            assert!(r.partial(), "run {run}: the last chapter laid out whole");
            while a.busy() {
                a.tick();
            }
            assert!(!reader_of(&a).partial());
            assert_eq!(reader_of(&a).page_number(), Some((total, total)));
            // Again from the start of the book, after a restart.
            a.handle(Event::Home);
            a = restart(a);
            open_book(&mut a, 0); // detail
            a.handle(Event::Power); // reading, at the last page
            while a.busy() {
                a.tick();
            }
            a.handle(Event::Power); // menu
            tap(&mut a, "item:goto");
            tap(&mut a, "digit:1");
            tap(&mut a, "go");
            assert!(reader_of(&a).partial(), "run {run}: the first chapter laid out whole");
            assert_eq!(reader_of(&a).page_number(), Some((1, total)));
            while a.busy() {
                a.tick();
            }
        }
    }

    #[test]
    fn go_to_a_page_or_a_percent() {
        let mut a = reading_chapters();
        let total = reader_of(&a).page_number().unwrap().1;
        assert!(total > 12, "enough pages: {total}");
        a.handle(Event::Power); // menu
        tap(&mut a, "item:goto");
        assert!(matches!(a.screen, Screen::GoTo { value: 1, typing: false, .. }), "on the page showing");
        // Typed: 1, 2 makes 12; the delete key takes the 2 off and 0 adds one.
        tap(&mut a, "digit:1");
        tap(&mut a, "digit:2");
        assert!(matches!(a.screen, Screen::GoTo { value: 12, typing: true, .. }));
        tap(&mut a, "del");
        tap(&mut a, "digit:0");
        assert!(matches!(a.screen, Screen::GoTo { value: 10, .. }));
        tap(&mut a, "go");
        assert_eq!(reader_of(&a).page_number(), Some((10, total)));
        // Too big a number goes to the last page; the bar's last stretch
        // is near the end.
        a.handle(Event::Power);
        tap(&mut a, "item:goto");
        for _ in 0..4 {
            tap(&mut a, "digit:9");
        }
        assert!(matches!(a.screen, Screen::GoTo { value, .. } if value == total));
        tap(&mut a, &format!("seek:{}", SEEK_STEPS - 1));
        assert!(matches!(a.screen, Screen::GoTo { value, typing: false, .. } if value > total * 9 / 10 && value <= total));
        a.handle(Event::Power);
        assert!(reader_of(&a).page_number().unwrap().0 > total * 9 / 10);
        // Without page counts, by percent.
        let mut b = App::new(mem(vec![("c.epub".to_owned(), epub_with_chapters())]), fonts());
        open_book(&mut b, 0);
        b.handle(Event::Power);
        assert!(reader_of(&b).page_number().is_none());
        b.handle(Event::Power);
        tap(&mut b, "item:goto");
        assert!(matches!(b.screen, Screen::GoTo { value, .. } if value < 10), "percent, from the page showing");
        tap(&mut b, "digit:5");
        tap(&mut b, "digit:0");
        tap(&mut b, "go");
        let p = reader_of(&b).percent();
        assert!((40..=60).contains(&p), "about halfway: {p}%");
    }

    #[test]
    fn bookmarks_mark_list_and_survive_a_restart() {
        let mut a = reading_chapters();
        for _ in 0..3 {
            a.handle(Event::Next);
        }
        let marked = reader_of(&a).position();
        // A tap in the top right corner marks the page.
        a.handle(Event::Tap { x: WIDTH as u16 - 20, y: 20 });
        assert_eq!(a.marks.len(), 1);
        assert_eq!(a.marks[0].at, marked);
        assert!(a.marks[0].label.starts_with("Words enough") || a.marks[0].label.starts_with("over and over"), "{:?}", a.marks[0].label);
        assert!(a.current_tree().is_none(), "the page itself");
        let mut fb = Framebuffer::new();
        a.render(&mut fb);
        // The menu offers to take it off, and lists it.
        a.handle(Event::Power);
        let Screen::Menu { reading, .. } = &a.screen else { panic!() };
        assert_eq!(menu_items(reading, &a.marks), ["contents", "bookmarks", "goto", "unbookmark", "settings", "details"]);
        a.handle(Event::Home);
        for _ in 0..5 {
            a.handle(Event::Next);
        }
        // Mark a second page from the menu: it's listed after the first.
        a.handle(Event::Power);
        tap(&mut a, "item:bookmark");
        assert!(matches!(a.screen, Screen::Epub { .. }), "back to the page");
        assert_eq!(a.marks.len(), 2);
        assert!((a.marks[0].at.spine, a.marks[0].at.block) < (a.marks[1].at.spine, a.marks[1].at.block), "in reading order");
        // Kept on the card.
        a.handle(Event::Home);
        let mut a = restart(a);
        open_book(&mut a, 0);
        a.handle(Event::Power);
        assert_eq!(a.marks.len(), 2);
        // The list opens on the one at or before the page; Power goes there.
        a.handle(Event::Power);
        tap(&mut a, "item:bookmarks");
        assert!(matches!(a.screen, Screen::Bookmarks { selected: 1, .. }));
        a.handle(Event::Prev);
        a.handle(Event::Power);
        assert_eq!(reader_of(&a).position(), marked);
        // Removing both leaves the menu without the list.
        a.handle(Event::Power);
        tap(&mut a, "item:bookmarks");
        tap(&mut a, "remove:1");
        assert_eq!(a.marks.len(), 1);
        tap(&mut a, "remove:0");
        assert!(a.marks.is_empty());
        let Screen::Menu { reading, .. } = &a.screen else { panic!("back to the menu") };
        assert!(!menu_items(reading, &a.marks).contains(&"bookmarks"));
        let a = restart(a);
        assert!(Bookmark::decode_all(&a.storage.1.borrow()[&cache::key("c.epub", "marks")]).unwrap().is_empty());
    }

    #[test]
    fn controls_have_their_own_settings_page_and_are_kept() {
        let mut a = reading_chapters();
        a.handle(Event::Home); // detail
        a.handle(Event::Home); // library
        assert!(matches!(a.screen, Screen::Library { .. }));
        a.screen = Screen::Library { anchor: 0 };
        let a2 = a.go_settings(0);
        assert_eq!(a2, RefreshMode::Full);
        // Prev from the first setting wraps round to the last plugin (the
        // dictionary, built in), then the last control.
        a.handle(Event::Prev);
        assert!(matches!(a.screen, Screen::Settings { selected: 15, .. }));
        assert!(find_tap(&a.current_tree().unwrap(), "plugin:0").is_some(), "the plugins page");
        a.handle(Event::Prev);
        assert!(matches!(a.screen, Screen::Settings { selected: 14, .. }));
        let tree = a.current_tree().unwrap();
        assert!(find_tap(&tree, "set:long_press:+1").is_some(), "the controls page");
        assert!(find_tap(&tree, "set:font_size:+1").is_none(), "not the text page");
        a.render(&mut Framebuffer::new());
        // The tabs move the focus to each page's first setting.
        tap(&mut a, "section:text");
        assert!(matches!(a.screen, Screen::Settings { selected: 0, .. }));
        assert_eq!(tap(&mut a, "section:text"), None, "already there");
        tap(&mut a, "section:controls");
        assert!(matches!(a.screen, Screen::Settings { selected: 8, .. }));
        // Power steps the focused one: Prev and Next swapped.
        a.handle(Event::Power);
        assert!(a.settings.swap_buttons);
        tap(&mut a, "set:tap_zones:+1");
        assert_eq!(a.settings.zones(), crate::settings::TapZones::Halves);
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Library { .. }));
        let mut a = restart(a);
        assert!(a.settings.swap_buttons, "saved on the card");
        // In the book, Next now turns back and Prev forward.
        open_book(&mut a, 0);
        a.handle(Event::Power);
        let start = reader_of(&a).position();
        a.handle(Event::Prev);
        let on = reader_of(&a).position();
        assert_ne!(on, start);
        a.handle(Event::Next);
        assert_eq!(reader_of(&a).position(), start);
    }

    #[test]
    fn home_goes_back_a_level_and_held_goes_to_the_library() {
        let mut a = reading_chapters();
        a.handle(Event::Next);
        a.handle(Event::Next);
        let at = reader_of(&a).position();
        // Contents, from the menu: Home goes back one level at a time.
        a.handle(Event::Power);
        a.handle(Event::Power);
        assert!(matches!(a.screen, Screen::Contents { .. }));
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Menu { .. }));
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Epub { .. }));
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Detail { book: 0, .. }));
        a.handle(Event::Power);
        // Held, from deep down: straight to the library, the place saved.
        a.handle(Event::Power);
        a.handle(Event::Power);
        assert_eq!(a.handle(Event::Hold(Button::Home)), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Library { anchor: 0 }));
        assert!(a.unsaved.is_empty(), "the place is saved");
        assert_eq!(a.handle(Event::Hold(Button::Home)), None, "already there");
        let mut a = restart(a);
        open_book(&mut a, 0); // detail
        a.handle(Event::Power); // reading
        assert_eq!(reader_of(&a).position(), at);
        // From the settings opened in a book: the change is kept.
        a.handle(Event::Power);
        let i = menu_items(match &a.screen { Screen::Menu { reading, .. } => reading, _ => panic!() }, &a.marks).iter().position(|&i| i == "settings").unwrap();
        for _ in 0..i {
            a.handle(Event::Next);
        }
        a.handle(Event::Power);
        assert!(matches!(a.screen, Screen::Settings { .. }));
        a.handle(Event::Next); // past the typeface
        a.handle(Event::Power); // font size up
        a.handle(Event::Hold(Button::Home));
        assert!(matches!(a.screen, Screen::Library { .. }));
        assert_eq!(restart(a).settings.font_px, 26);
        // Home set to the library: one press from the page.
        let mut a = reading_chapters();
        a.settings.home_key = crate::settings::HomeKey::Library as u16;
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Library { .. }));
    }

    #[test]
    fn page_gestures_and_held_power() {
        let mut a = reading_chapters();
        let start = reader_of(&a).position();
        // Sideways swipes turn pages: leftwards forward.
        a.handle(Event::Swipe { x0: 400, y0: 400, x1: 100, y1: 420 });
        assert_ne!(reader_of(&a).position(), start);
        a.handle(Event::Swipe { x0: 100, y0: 400, x1: 400, y1: 380 });
        assert_eq!(reader_of(&a).position(), start);
        // Holding a finger on the page bookmarks it, when set to.
        a.settings.long_press = crate::settings::LongPress::Bookmark as u16;
        a.handle(Event::HoldAt { x: 100, y: 300 });
        assert_eq!(a.marks.len(), 1);
        a.handle(Event::HoldAt { x: 100, y: 300 });
        assert!(a.marks.is_empty(), "and takes it off");
        // Tap zones: everywhere forward.
        a.settings.tap_zones = crate::settings::TapZones::Forward as u16;
        a.handle(Event::Tap { x: 20, y: 700 });
        assert_ne!(reader_of(&a).position(), start);
        // Power as next page; the menu is still a tap in the middle.
        a.settings.power_key = crate::settings::PowerKey::NextPage as u16;
        let at = reader_of(&a).position();
        a.handle(Event::Power);
        assert_ne!(reader_of(&a).position(), at);
        a.handle(Event::Tap { x: 240, y: 400 });
        assert!(matches!(a.screen, Screen::Menu { .. }));
        // Holding Power sleeps, from anywhere.
        assert_eq!(a.handle(Event::Hold(Button::Power)), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Sleep { .. }));
        a.handle(Event::Next);
        assert!(matches!(a.screen, Screen::Menu { .. }), "woken where it was");
    }

    #[test]
    fn footer_off_gives_the_text_more_room() {
        let book = epub_with_chapters_of(80);
        let mut a = App::new(mem(vec![("c.epub".to_owned(), book.clone())]), fonts());
        open_book(&mut a, 0);
        a.handle(Event::Power);
        while a.busy() {
            a.tick();
        }
        let pages = reader_of(&a).page_number().unwrap().1;
        a.settings.set(Setting::Footer, 3);
        assert!(page_box(&a.settings).height > page_box(&Settings::default()).height);
        let mut b = App::new(mem(vec![("c.epub".to_owned(), book)]), fonts());
        b.settings = a.settings;
        b.layout = layout_fingerprint(&b.fonts, &page_box(&b.settings));
        open_book(&mut b, 0);
        b.handle(Event::Power);
        while b.busy() {
            b.tick();
        }
        assert!(reader_of(&b).page_number().unwrap().1 < pages, "fewer pages: {:?} vs {pages}", reader_of(&b).page_number());
        // Every style draws.
        for style in 0..4 {
            a.settings.set(Setting::Footer, style);
            a.render(&mut Framebuffer::new());
        }
    }

    /// Where on the page link `n` (in the page's order) is drawn.
    fn link_point(a: &App<Mem>, n: usize) -> (u16, u16) {
        let r = reader_of(a);
        let faces = Typeset { fonts: &a.fonts, hyph: &a.hyph };
        // Scan the text column for the spots that hit each link, in order.
        let mut seen: Vec<(usize, (u16, u16))> = Vec::new();
        for y in (30..700).step_by(4) {
            for x in (24..456).step_by(4) {
                if let Some(i) = r.link_at(x, y, &faces)
                    && !seen.iter().any(|s| s.0 == i)
                {
                    seen.push((i, (x as u16 + 24, y as u16 + 14)));
                }
            }
        }
        seen.sort_by_key(|s| s.0);
        seen[n].1
    }

    /// Where `word` is on the page showing: a point a long press there picks it.
    fn word_point(a: &App<Mem>, word: &str) -> (u16, u16) {
        let faces = Typeset { fonts: &a.fonts, hyph: &a.hyph };
        for y in (0..HEIGHT as i32).step_by(4) {
            for x in (0..WIDTH as i32).step_by(3) {
                if reader_of(a).word_at(x, y, &faces).is_some_and(|(p, _)| p.word == word) {
                    return (x as u16, y as u16);
                }
            }
        }
        panic!("{word} isn't on the page");
    }

    /// The dictionary sheet's text, and the word's marks on the page.
    fn sheet(a: &App<Mem>) -> (String, Vec<Rectangle>) {
        assert!(matches!(&a.screen, Screen::Plugin { id, over_page: true, .. } if id == "dictionary"), "no sheet");
        let tree = a.current_tree().expect("the sheet draws");
        let marks = tree.children.iter().filter(|c| c.fill == Some(crate::ui::Fill::Invert)).map(|c| c.rect).collect();
        (screen_text(&tree), marks)
    }

    #[test]
    fn a_long_press_looks_the_word_up() {
        // No dictionaries on the card: the sheet says where they go.
        let mut a = reading_chapters();
        let start = reader_of(&a).position();
        let (x, y) = word_point(&a, "lines");
        assert_eq!(a.handle(Event::HoldAt { x, y }), Some(RefreshMode::Fast));
        let (text, marks) = sheet(&a);
        assert!(text.starts_with("lines\n") && text.contains("No dictionaries yet"), "{text}");
        assert_eq!(marks.len(), 1);
        assert!(find_tap(&a.current_tree().unwrap(), "close").is_some());
        a.render(&mut Framebuffer::new());
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Epub { .. }));
        assert_eq!(reader_of(&a).position(), start);

        // A dictionary: "lines" is found as "line", and the word is inverted.
        let long = "Over and over. ".repeat(80);
        let words = [("line", "A long thin mark."), ("over", long.as_str()), ("Page", "One side of a leaf.")];
        let mut a = reading_chapters();
        a.storage.0.extend(crate::dict::tests::stardict("dictionaries/en/en", "English", &words, "m", Some(500)));
        let mut before = Framebuffer::new();
        a.render(&mut before);
        let (x, y) = word_point(&a, "lines");
        a.handle(Event::HoldAt { x, y });
        let (text, marks) = sheet(&a);
        assert!(text.contains("line\nEnglish\nA long thin mark.\n"), "{text}");
        assert!(!text.contains(" of "), "one page: no pager");
        let b = marks[0];
        let mut fb = Framebuffer::new();
        a.render(&mut fb);
        let mid = (b.top_left.x as u32 + b.size.width / 2, b.top_left.y as u32 + 2);
        assert!(!before.is_ink(mid.0, mid.1) && fb.is_ink(mid.0, mid.1), "the word is inverted");
        // Next past the last page closes it, on the same page.
        assert_eq!(a.handle(Event::Next), Some(RefreshMode::Fast));
        assert!(matches!(a.screen, Screen::Epub { .. }));
        assert_eq!(reader_of(&a).position(), start);

        // A long entry comes in pages, all of it, none too long.
        let (x, y) = word_point(&a, "over");
        a.handle(Event::HoldAt { x, y });
        let page_of = |a: &App<Mem>| {
            let (text, _) = sheet(a);
            let pager = text.lines().find(|l| l.contains(" of ")).map(String::from).unwrap_or_default();
            let body = text.lines().nth(2).unwrap_or("").to_owned();
            (pager, body)
        };
        let (pager, _) = page_of(&a);
        let n: usize = pager.rsplit(' ').next().unwrap().parse().unwrap();
        assert!(n >= 3, "{n} pages");
        let mut words = 0;
        for i in 1..=n {
            let (pager, body) = page_of(&a);
            assert_eq!(pager, format!("{i} of {n}"));
            assert!(body.chars().count() <= 421, "{} chars", body.chars().count());
            assert_eq!(body.starts_with('…'), i > 1, "later pages go on");
            words += body.split_whitespace().count();
            if i < n {
                a.handle(Event::Next);
            }
        }
        assert_eq!(words, 240, "all of it");
        tap(&mut a, "prev");
        a.handle(Event::Prev);
        assert_eq!(page_of(&a).0, format!("{} of {n}", n - 2));
        tap(&mut a, "close");
        assert!(matches!(a.screen, Screen::Epub { .. }));
        assert_eq!(reader_of(&a).position(), start);
        // Off the text, nothing happens.
        assert_eq!(a.handle(Event::HoldAt { x: 240, y: 795 }), None);
        assert!(matches!(a.screen, Screen::Epub { .. }));
    }

    /// A book open, with these plugins on the card: (id, plugin.lua).
    fn reading_with(plugins: &[(&str, &str)]) -> App<Mem> {
        let mut files = vec![("c.epub".to_owned(), epub_with_chapters())];
        files.extend(plugins.iter().map(|(id, src)| (format!("plugins/{id}/plugin.lua"), src.as_bytes().to_vec())));
        let mut a = App::new(mem(files), fonts());
        open_book(&mut a, 0);
        a.handle(Event::Power);
        settle(&mut a);
        a
    }

    fn settle(a: &mut App<Mem>) {
        while a.busy() {
            a.tick();
        }
    }

    fn plugin_state(a: &App<Mem>, id: &str) -> PluginState {
        a.ui.borrow().as_ref().unwrap().plugin(id).map(|p| p.state.clone()).expect("listed")
    }

    const PROBE: &str = r#"
        local P = { name = "Probe", version = "0.1", api = 1, every = 60 }
        data.turns = data.turns or 0
        function P.on_book_opened(b) data.opened = b.title end
        function P.on_book_closed(b) data.closed = b.title end
        function P.on_page_turned(p)
          data.turns = data.turns + 1
          data.page, data.forward = p.page or -p.percent, p.forward
          data.text = inkfall.page_text():sub(1, 20)
          inkfall.save()
        end
        function P.on_sleep() data.slept = true; inkfall.save() end
        function P.on_timer() data.ticks = (data.ticks or 0) + 1 end
        function P.on_hello(x) data.hello = x.from end
        P.menu = { { label = "Probe", icon = "compass", run = function()
          inkfall.show{
            draw = function() return column{ text{ "Probe view" }, row{ tap = "x", height = 50, text{ "tap me" } } } end,
            handle = function(a)
              data.handled = a.action .. ":" .. tostring(a.tap)
              if a.tap == "x" then inkfall.close() end
              return true
            end,
          }
        end } }
        function P.page(p)
          return column{ space{ grow = 1 }, row{ height = 90, fill = "ink", text{ "probe", size = 16 } } }
        end
        return P
    "#;

    const HELLO: &str = r#"
        return { api = 1, on_book_opened = function() inkfall.emit("hello", { from = "hello" }) end }
    "#;

    fn probe_data(a: &App<Mem>) -> String {
        String::from_utf8(a.storage.1.borrow().get("plugin.probe").cloned().unwrap_or_default()).unwrap()
    }

    #[test]
    fn plugins_from_the_card_hear_events_keep_data_and_add_to_the_book() {
        let mut a = reading_with(&[("probe", PROBE), ("hello", HELLO)]);
        assert_eq!(plugin_state(&a, "probe"), PluginState::On);
        // Opening the book was heard (when idle), and the other plugin's event.
        a.handle(Event::Next);
        assert!(a.busy(), "the turn waits for idle time");
        settle(&mut a);
        let d = probe_data(&a);
        assert!(d.contains(r#"["turns"]=1"#) && d.contains(r#"["opened"]="#) && d.contains(r#"["hello"]="hello""#), "{d}");
        assert!(d.contains(r#"["forward"]=true"#) && d.contains(r#"["text"]="#), "{d}");
        a.handle(Event::Prev);
        settle(&mut a);
        assert!(probe_data(&a).contains(r#"["forward"]=false"#));

        // The page has what it draws: the bottom inked.
        let mut fb = Framebuffer::new();
        a.render(&mut fb);
        assert!(fb.is_ink(5, HEIGHT - 5), "drawn on the page");
        // Drawn ahead too: the next page comes with it.
        let mut spare = Framebuffer::new();
        assert!(a.draw_ahead(&mut spare));
        assert!(spare.is_ink(5, HEIGHT - 5));

        // Its menu item, before Text settings, opens its view over the menu.
        a.handle(Event::Power);
        let Screen::Menu { reading, .. } = &a.screen else { panic!("no menu") };
        let items: Vec<String> = a.menu_entries(reading).into_iter().map(|e| e.0).collect();
        let at = items.iter().position(|i| i == "plugin:probe:1").expect("listed");
        assert_eq!(items[at + 1], "settings");
        let tree = a.current_tree().unwrap();
        assert!(screen_text(&tree).contains("Probe\n"));
        tap(&mut a, "item:plugin:probe:1");
        assert!(matches!(&a.screen, Screen::Plugin { id, over_page: false, .. } if id == "probe"));
        assert!(screen_text(&a.current_tree().unwrap()).contains("Probe view"));
        a.handle(Event::Next);
        tap(&mut a, "x");
        assert!(matches!(a.screen, Screen::Menu { .. }), "closed, back to the menu");
        // Back on a view it doesn't take closes it.
        a.handle(Event::Home);

        // A timer, once due; the runner is told when to wake for it.
        settle(&mut a);
        a.set_time(1_000);
        assert!(!a.busy());
        assert_eq!(a.deadline(), Some(61_000));
        a.set_time(62_000);
        assert!(a.busy());
        settle(&mut a);
        // Sleep is heard at once, and the data written before sleeping.
        a.handle(Event::Sleep);
        let d = probe_data(&a);
        assert!(d.contains(r#"["slept"]=true"#) && d.contains(r#"["ticks"]=1"#) && d.contains(r#"["handled"]="tap:x""#), "{d}");

        // The data comes back with the plugin after a restart.
        let a = restart(a);
        let a = {
            let mut a = a;
            settle(&mut a);
            a
        };
        let probe = a.ui.borrow_mut().as_mut().unwrap().plugin_data("probe").unwrap();
        assert!(probe.contains(r#"["turns"]=2"#), "{probe}");
    }

    /// Idle until the runner may sleep; how long it may.
    fn idle_out(a: &mut App<Mem>, frames: &mut crate::runner::Frames) -> crate::runner::Wait {
        for _ in 0..100_000 {
            frames.idle(a, || false);
            let wait = frames.wait(a, None);
            if wait != crate::runner::Wait::No {
                return wait;
            }
        }
        panic!("never settled");
    }

    #[test]
    fn a_runner_sleeps_until_the_next_timer_with_the_next_page_drawn() {
        use crate::runner::{Frames, Wait};
        let frames = || Frames::new(Box::new(Framebuffer::new()), Box::new(Framebuffer::new()));
        // No timers: until something wakes it, and only once all is done.
        let mut a = reading_with(&[]);
        let mut f = frames();
        a.set_time(1_000);
        assert_eq!(f.wait(&a, None), Wait::No, "not before the first idle");
        assert_eq!(idle_out(&mut a, &mut f), Wait::Forever);
        assert_eq!(f.wait(&a, Some(1_600)), Wait::Until(1_600), "a hold");
        assert!(a.handle(Event::Next).is_some());
        assert!(f.update(&mut a), "drawn ahead before sleeping");

        // A plugin's timer: until it's due, then again a minute on.
        let mut a = reading_with(&[("probe", PROBE)]);
        let mut f = frames();
        a.set_time(1_000);
        assert_eq!(idle_out(&mut a, &mut f), Wait::Until(61_000));
        assert_eq!(f.wait(&a, Some(1_600)), Wait::Until(1_600), "whichever is first");
        a.set_time(61_000);
        assert_eq!(f.wait(&a, None), Wait::No, "due");
        assert_eq!(idle_out(&mut a, &mut f), Wait::Until(121_000));
        // Asleep, timers don't wake it.
        assert!(a.handle(Event::Sleep).is_some());
        assert_eq!(idle_out(&mut a, &mut f), Wait::Forever);
    }

    #[test]
    fn the_example_plugins_on_the_card_work() {
        let words = include_str!("../../../sdcard/plugins/words/plugin.lua");
        let stats = include_str!("../../../sdcard/plugins/stats/plugin.lua");
        let quote = include_str!("../../../sdcard/plugins/quote/plugin.lua");
        let mut a = reading_with(&[("words", words), ("stats", stats), ("quote", quote)]);
        for id in ["words", "stats", "quote"] {
            assert_eq!(plugin_state(&a, id), PluginState::On, "{id}");
        }
        a.storage.0.extend(crate::dict::tests::stardict("dictionaries/en/en", "English", &[("line", "A long thin mark.")], "m", Some(500)));
        a.set_time(10_000);
        a.handle(Event::Next);
        a.set_time(70_000);
        a.handle(Event::Next);
        settle(&mut a);

        // Word list: a word looked up is listed; tapped, its sheet again.
        a.handle(Event::Prev);
        a.handle(Event::Prev);
        settle(&mut a);
        let (x, y) = word_point(&a, "lines");
        a.handle(Event::HoldAt { x, y });
        a.handle(Event::Home);
        settle(&mut a);
        a.handle(Event::Power);
        tap(&mut a, "item:plugin:words:1");
        let text = screen_text(&a.current_tree().unwrap());
        assert!(text.contains("Looked-up words") && text.contains("line\nA long thin mark."), "{text}");
        tap(&mut a, "word:1");
        assert!(matches!(&a.screen, Screen::Plugin { id, back, .. } if id == "dictionary" && matches!(&**back, Screen::Plugin { id, .. } if id == "words")));
        a.render(&mut Framebuffer::new());
        a.handle(Event::Home);
        assert!(matches!(&a.screen, Screen::Plugin { id, .. } if id == "words"));
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Menu { .. }));

        // Statistics: two pages and a minute read.
        tap(&mut a, "item:plugin:stats:1");
        let text = screen_text(&a.current_tree().unwrap());
        assert!(text.contains("Pages read\n2\n") && text.contains("Time reading\n1 min\n"), "{text}");
        a.handle(Event::Home);
        a.handle(Event::Home);
        // Its own settings, from Settings: this sitting on the page.
        let mut plain = Framebuffer::new();
        a.render(&mut plain);
        a.handle(Event::Power);
        tap(&mut a, "item:settings");
        tap(&mut a, "section:plugins");
        tap(&mut a, "plugin_settings:stats");
        tap(&mut a, "toggle");
        a.handle(Event::Home);
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Epub { .. }));
        let mut fb = Framebuffer::new();
        a.render(&mut fb);
        assert!((0..30).any(|y| (0..WIDTH).any(|x| fb.is_ink(x, y) && !plain.is_ink(x, y))), "the sitting at the top");

        // Sleep: a sentence from the page over the sleep screen.
        a.set_time(123_000);
        a.handle(Event::Sleep);
        let mut asleep = Framebuffer::new();
        a.render(&mut asleep);
        let state = a.sleep_state(Some(0));
        let trees = a.plugins_drawing(false, |ui| ui.overlays("sleep_screen", &state)).unwrap();
        assert_eq!(trees.len(), 1);
        let text = screen_text(&trees[0]);
        assert!(text.contains("— Chapters"), "{text}");
        a.handle(Event::Power);
        settle(&mut a);
        let trees = a.plugins_drawing(false, |ui| ui.overlays("sleep_screen", &state)).unwrap();
        assert!(trees.is_empty(), "gone on waking");
        for id in ["words", "stats", "quote", "dictionary"] {
            assert_eq!(plugin_state(&a, id), PluginState::On, "{id}");
        }
    }

    #[test]
    fn broken_and_greedy_plugins_are_stopped_and_reading_goes_on() {
        let broken = "return { api = 1, on_page_turned = function( end }";
        let erring = r#"return { api = 1, on_page_turned = function() error("boom") end }"#;
        let greedy = "return { api = 1, page = function() while true do end end }";
        let sly = "return { api = 1, on_page_turned = function() for i = 1, 10 do pcall(function() while true do end end) end end }";
        let hog = r#"return { api = 1, on_book_opened = function() local t = {} for i = 1, 1e7 do t[i] = ("x"):rep(200) .. i end end }"#;
        let nosy = "return { api = 1, page = function() return inkfall.look_up('x') end }";
        let bad_tree = "return { api = 1, page = function() return { type = 'blob' } end }";
        let old = "return { name = 'Old', api = 0 }";
        let mut a = reading_with(&[("broken", broken), ("erring", erring), ("greedy", greedy), ("sly", sly), ("hog", hog), ("nosy", nosy), ("bad_tree", bad_tree), ("old", old)]);
        let mut fb = Framebuffer::new();
        a.render(&mut fb);
        let start = reader_of(&a).position();
        a.handle(Event::Next);
        settle(&mut a);
        assert_ne!(reader_of(&a).position(), start, "reading goes on");
        let failed = |a: &App<Mem>, id: &str| match plugin_state(a, id) {
            PluginState::Failed(why) => why,
            other => panic!("{id}: {other:?}"),
        };
        assert!(failed(&a, "broken").contains("plugin.lua:1"), "{}", failed(&a, "broken"));
        assert!(failed(&a, "erring").contains("boom"));
        assert_eq!(failed(&a, "greedy"), "It ran too long and was stopped.");
        assert_eq!(failed(&a, "sly"), "It ran too long and was stopped.");
        assert_eq!(failed(&a, "hog"), "It used too much memory and was stopped.");
        assert!(failed(&a, "nosy").contains("can't be asked while drawing"), "{}", failed(&a, "nosy"));
        assert!(failed(&a, "bad_tree").contains("unknown node type"));
        assert!(matches!(plugin_state(&a, "old"), PluginState::Unusable(_)));
        assert_eq!(plugin_state(&a, "dictionary"), PluginState::On);
        assert!(a.ui_memory() < script::MEMORY / 2, "the hog's memory is back: {} KB", a.ui_memory() / 1024);
        // The dictionary still works.
        let faces = Typeset { fonts: &a.fonts, hyph: &a.hyph };
        let (_, r) = reader_of(&a).page_words(false, &faces).unwrap().into_iter().next().unwrap();
        let (x, y) = ((r.top_left.x + 2) as u16, (r.top_left.y + 4) as u16);
        a.handle(Event::HoldAt { x, y });
        assert!(matches!(&a.screen, Screen::Plugin { id, .. } if id == "dictionary"));
        a.handle(Event::Home);

        // Settings lists them, and why; a tap starts one again, or turns it off.
        a.handle(Event::Power);
        tap(&mut a, "item:settings");
        tap(&mut a, "section:plugins");
        let text = screen_text(&a.current_tree().unwrap());
        assert!(text.contains("Dictionary\n") && text.contains("boom") && text.contains("Written for plugin API 0"), "{text}");
        let i = a.plugin_sources.iter().position(|p| p.id == "erring").unwrap();
        tap(&mut a, &format!("plugin:{i}"));
        assert_eq!(plugin_state(&a, "erring"), PluginState::On);
        tap(&mut a, &format!("plugin:{i}"));
        assert_eq!(plugin_state(&a, "erring"), PluginState::Off);
        let d = a.plugin_sources.iter().position(|p| p.id == "dictionary").unwrap();
        tap(&mut a, &format!("plugin:{d}"));
        // Kept off after a restart; no dictionary, no lookups.
        let mut a = restart(a);
        assert_eq!(plugin_state(&a, "erring"), PluginState::Off);
        assert_eq!(plugin_state(&a, "dictionary"), PluginState::Off);
        open_book(&mut a, 0);
        a.handle(Event::Power);
        assert_eq!(a.handle(Event::HoldAt { x, y }), None);
    }

    #[test]
    fn links_open_notes_and_jump_with_a_way_back() {
        let mut a = App::new(mem(vec![("l.epub".to_owned(), epub_with_links())]), fonts());
        open_book(&mut a, 0);
        a.handle(Event::Power);
        let start = reader_of(&a).position();
        // The footnote: its text over the page.
        let (x, y) = link_point(&a, 0);
        assert_eq!(a.handle(Event::Tap { x, y }), Some(RefreshMode::Fast));
        let Screen::Note { text, .. } = &a.screen else { panic!("no note") };
        assert_eq!(text, "In some editions, at noon.");
        a.render(&mut Framebuffer::new());
        tap(&mut a, "close");
        assert_eq!(reader_of(&a).position(), start);
        // A numbered link to a notes file: the number and the cell after it.
        let (x, y) = link_point(&a, 1);
        a.handle(Event::Tap { x, y });
        let Screen::Note { text, .. } = &a.screen else { panic!("no note") };
        assert_eq!(text, "[2] Nantucket, mostly.");
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Epub { .. }));
        // A cross-reference jumps; the top left corner comes back.
        let (x, y) = link_point(&a, 2);
        assert_eq!(a.handle(Event::Tap { x, y }), Some(RefreshMode::Full));
        let r = reader_of(&a);
        assert_eq!(r.position().spine, 1);
        assert!(r.page_snippet(20).starts_with("Harpoons"), "{:?}", r.page_snippet(20));
        assert!(a.link_back.is_some());
        a.handle(Event::Tap { x: 30, y: 15 });
        assert_eq!(reader_of(&a).position(), start, "back");
        assert!(a.link_back.is_none());
    }

    /// Covers are cached dithered, in grays whatever the Images setting:
    /// the thumbnail stays in memory, and the large cover is read from its
    /// own file only while the detail page shows.
    #[test]
    fn covers_are_cached_in_grays_and_the_large_one_loaded_only_for_its_page() {
        use crate::image::Depth;
        let depth = |b: &Bitmap| if b.planes().1.is_empty() { Depth::Bw } else { Depth::Gray };
        let mut a = App::new(stamped(vec![("f.epub".to_owned(), epub_with_cover())]), fonts());
        a.settings.set(Setting::Images, 1); // black and white, to see covers stay in grays
        assert_eq!(a.settings.image_depth(), Depth::Bw, "pictures in black and white…");
        let file = a.books[0].file.clone();
        let thumb = a.books[0].thumb.clone().expect("a thumbnail");
        assert_eq!((thumb.width, thumb.height, depth(&thumb)), (120, 180, Depth::Gray), "…covers in grays");
        assert!(a.storage.read_cache(&cache::key(&file, "cover")).is_some(), "the large cover cached with the info");
        assert!(a.detail_cover.is_none(), "not loaded for the library");

        open_book(&mut a, 0);
        assert!(matches!(a.screen, Screen::Detail { .. }));
        let large = a.detail_cover.as_ref().and_then(|(_, c)| c.clone()).expect("the large cover loaded");
        assert_eq!((large.width, large.height, depth(&large)), (240, 360, Depth::Gray));
        a.handle(Event::Home);
        assert!(a.detail_cover.is_none(), "dropped on leaving its page");

        // The Images setting is for pictures in books: covers stay as they are.
        let tree = a.current_tree().unwrap();
        let at = find_tap(&tree, "nav:settings").expect("a Settings button");
        a.handle(Event::Tap { x: at.0, y: at.1 });
        let selected = Setting::TEXT.iter().position(|&s| s == Setting::Images).unwrap();
        let tree = a.screen_tree("settings", a.settings_state(selected, false)).unwrap();
        let at = find_tap(&tree, "set:images:+1").expect("an Images stepper");
        a.handle(Event::Tap { x: at.0, y: at.1 });
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Library { .. }));
        assert_eq!(a.settings.image_depth(), Depth::Gray);
        assert_eq!(a.books[0].thumb.as_ref(), Some(&thumb));

        // After a restart, from the caches; a missing .cover file is made again.
        let mut a = restart(a);
        assert_eq!(a.books[0].thumb.as_ref(), Some(&thumb));
        let cover_file = a.storage.1.borrow_mut().remove(&cache::key(&file, "cover")).unwrap();
        open_book(&mut a, 0);
        assert_eq!(a.detail_cover.as_ref().and_then(|(_, c)| c.as_ref()), Some(&large));
        assert_eq!(a.storage.read_cache(&cache::key(&file, "cover")), Some(cover_file), "written again, the same");
    }

    /// The Images setting, changed from inside a book, redraws the page's
    /// images in grays (and back), without laying the page out again.
    #[test]
    fn image_setting_switches_between_one_and_two_bits() {
        let mut a = App::new(mem(vec![("f.epub".to_owned(), epub_with_images())]), fonts());
        open_book(&mut a, 0); // detail
        a.handle(Event::Power); // reading
        // Pixels at the in-between levels inside the images (text has none there).
        let grays = |a: &App<Mem>| {
            let Screen::Epub { reader, .. } = &a.screen else { panic!("not reading") };
            let mut fb = Framebuffer::new();
            a.render(&mut fb);
            let rects: Vec<_> = reader.page_images().iter().map(|(_, r)| *r).collect();
            assert_eq!(rects.len(), 2);
            rects.iter().flat_map(|r| r.points()).filter(|p| matches!(fb.level(p.x as u32, p.y as u32), 1 | 2)).count()
        };
        assert!(grays(&a) > 1000, "the images in four levels by default");
        let page = reader_of(&a).position();
        let set_images = |a: &mut App<Mem>, step: &str| {
            a.handle(PULL);
            quick_tap(a, "settings");
            let selected = Setting::TEXT.iter().position(|&s| s == Setting::Images).unwrap();
            let tree = a.screen_tree("settings", a.settings_state(selected, false)).unwrap();
            let at = find_tap(&tree, &format!("set:images:{step}")).expect("an Images stepper");
            a.handle(Event::Tap { x: at.0, y: at.1 });
            a.handle(Event::Home); // back to the book
        };
        set_images(&mut a, "-1");
        assert_eq!(a.settings.image_depth(), crate::image::Depth::Bw);
        assert_eq!(grays(&a), 0, "black and white");
        assert_eq!(reader_of(&a).position(), page, "the same page");
        assert!(a.storage.read_cache(Settings::FILE).is_some_and(|f| Settings::decode(&f).image_bits == 1), "saved");
        set_images(&mut a, "+1");
        assert!(grays(&a) > 1000, "the four levels again");
    }

    #[test]
    fn images_open_on_their_own_page() {
        let mut a = App::new(mem(vec![("f.epub".to_owned(), epub_with_images())]), fonts());
        open_book(&mut a, 0); // detail
        a.handle(Event::Power); // reading
        let Screen::Epub { reader, .. } = &a.screen else { panic!("not reading") };
        let images = reader.page_images();
        assert_eq!(images.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), ["wide.png", "tall.png"]);
        let page = reader.position();
        // A tap on the second image, in the middle column, opens it upright
        // (tall); the wide one shows turned, nearly the screen's height.
        let r = images[1].1;
        let (cx, cy) = ((WIDTH / 2) as u16, (r.top_left.y + r.size.height as i32 / 2) as u16);
        assert!(r.contains(embedded_graphics::prelude::Point::new(cx as i32, cy as i32)), "the tall image spans the middle: {r:?}");
        assert_eq!(a.handle(Event::Tap { x: cx, y: cy }), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Image { index: 1, sideways: false, .. }));
        let g = a.picture.as_ref().expect("a picture");
        assert_eq!((g.width, g.height), (300, 480), "3x at most, not the whole height");
        a.handle(Event::Next); // the page's next image, wrapping round
        assert!(matches!(a.screen, Screen::Image { index: 0, sideways: true, .. }));
        let g = a.picture.as_ref().unwrap();
        assert_eq!((g.width, g.height), (WIDTH * 150 / 600 * (HEIGHT - VIEWER_BAR) / WIDTH, HEIGHT - VIEWER_BAR));
        a.render(&mut Framebuffer::new());
        // Power turns it upright: the width of the screen.
        a.handle(Event::Power);
        assert!(matches!(a.screen, Screen::Image { sideways: false, .. }));
        assert_eq!(a.picture.as_ref().map(|g| (g.width, g.height)), Some((WIDTH, 120)));
        // Back to the same page, the picture let go.
        let tree = a.screen_tree("image", a.image_state(2, 0, false)).unwrap();
        let at = find_tap(&tree, "back").expect("a back button");
        a.handle(Event::Tap { x: at.0, y: at.1 });
        let Screen::Epub { reader, .. } = &a.screen else { panic!("not back to the book") };
        assert_eq!(reader.position(), page);
        assert!(a.picture.is_none());
        // The menu offers the images too.
        a.handle(Event::Power);
        let Screen::Menu { reading, .. } = &a.screen else { panic!("no menu") };
        assert_eq!(menu_items(reading, &a.marks), ["image", "goto", "bookmark", "settings", "details"]);
        a.handle(Event::Power);
        assert!(matches!(a.screen, Screen::Image { index: 0, .. }));
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Epub { .. }));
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
        open_book(&mut a, 1); // reading: no status corner
        assert_eq!(a.set_battery(79), None);
    }

    #[test]
    fn tap_on_header_does_nothing() {
        let mut a = app();
        assert_eq!(a.handle(Event::Tap { x: 216, y: 29 }), None, "between the logo and the battery");
        assert_eq!(a.handle(Event::Tap { x: 216, y: (HEIGHT - 40) as u16 }), None, "under the shelf: nothing there");
    }

    #[test]
    fn tap_opens_book_cover() {
        let mut a = app();
        // The first cover of the shelf's first row (three books: one row).
        assert_eq!(a.handle(Event::Tap { x: 80, y: 250 }), Some(RefreshMode::Full));
        assert_eq!(a.handle(Event::Next), None, "short book has one page");
    }

    #[test]
    fn counting_waits_while_two_big_chapters_are_held() {
        // Chapters of ~160 KB of text: two laid out are over HEAVY_AHEAD.
        let mut a = App::new(mem(vec![("c.epub".to_owned(), epub_with_chapters_of(400))]), fonts());
        open_book(&mut a, 0); // detail
        a.handle(Event::Power); // reading, counts not started
        while !reader_of(&a).wants_look_ahead() {
            a.handle(Event::Next);
        }
        // Save the place, then lay out chapter two ahead.
        while !reader_of(&a).heavy_ahead() {
            assert!(a.busy());
            a.tick();
        }
        assert!(a.counting_book().is_some() || !a.queue.is_empty(), "counting not done yet");
        assert!(!a.busy(), "counting waits: nothing to do now");
        assert_eq!(a.tick(), None);
        assert!(!a.pages.contains_key("c.epub"));
        // Into chapter two: the one ahead is now the one shown, and counting goes on.
        while reader_of(&a).position().spine == 0 {
            a.handle(Event::Next);
        }
        assert!(!reader_of(&a).heavy_ahead());
        while a.busy() {
            a.tick();
        }
        assert!(a.pages.contains_key("c.epub"), "counted after all");
    }

    #[test]
    fn background_job_counts_pages_and_the_reader_gets_them() {
        let mut a = App::new(mem(vec![("a.txt".to_owned(), b"x".to_vec()), ("m.epub".to_owned(), long_book())]), fonts());
        assert!(a.busy(), "the EPUB needs counting");
        open_book(&mut a, 1); // detail page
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
        // A reader with a known speed and a clock: footers show time left,
        // and every turn changes the measured speed.
        let card = mem(vec![("m.epub".to_owned(), long_book())]);
        card.1.borrow_mut().insert(Speed::FILE.to_owned(), Speed { ms_per_page: 45_000, samples: 9 }.encode());
        let mut a = App::new(card, fonts());
        while a.busy() {
            a.tick(); // page counts, for the estimate
        }
        let mut clock = 0;
        a.set_time(clock);
        open_book(&mut a, 0);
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
        assert_eq!(s.minutes_left(100), None, "not enough to go on yet");
        s.sample(45_000);
        assert_eq!(s.minutes_left(100), Some(75));
        assert_eq!(s.minutes_left(80), Some(60));
        assert_eq!(s.minutes_left(1), Some(1), "rounded up");
        assert_eq!(s.minutes_left(0), None, "the last page");
        // Later samples each count a fifth.
        s.sample(95_000);
        assert_eq!(s.ms_per_page, 55_000);
        assert_eq!(Speed::decode(&s.encode()), Some(s));
        assert_eq!(Speed::decode(&s.encode()[..10]), None);
    }

    #[test]
    fn time_left_is_measured_and_kept() {
        let mut a = App::new(mem(vec![("m.epub".to_owned(), long_book())]), fonts());
        while a.busy() {
            a.tick();
        }
        let mut clock = 1_000;
        a.set_time(clock);
        open_book(&mut a, 0);
        a.handle(Event::Power);
        let shown = |a: &App<Mem>| {
            let Screen::Epub { reader, .. } = &a.screen else { panic!("not reading") };
            let (n, t) = reader.page_number().unwrap();
            a.shown_speed.minutes_left(t - n)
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
        assert!(shown(&a).is_some(), "estimate after a new document");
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
        open_book(&mut a, 0);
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

    /// A card the counting worker reads (its own, as on another core).
    #[derive(Clone)]
    struct Card(Vec<(String, Vec<u8>)>);
    impl Card {
        fn with(books: &[(String, Vec<u8>)]) -> Self {
            Card(books.to_vec())
        }
    }
    impl Storage for Card {
        type File = Vec<u8>;
        fn list_books(&mut self) -> Vec<String> {
            Vec::new()
        }
        fn read(&mut self, name: &str) -> Option<Vec<u8>> {
            self.0.iter().find(|(n, _)| n == name).map(|(_, b)| b.clone())
        }
        fn open(&mut self, name: &str) -> Option<Vec<u8>> {
            self.read(name)
        }
        fn list_dir(&mut self, dir: &str) -> Vec<String> {
            let mut names: Vec<String> = self.0.iter().map(|(n, _)| n.clone()).collect();
            names.sort();
            crate::dict::tests::list_in(names.iter(), dir)
        }
        fn stamp(&mut self, name: &str) -> Option<u64> {
            self.read(name).map(|b| cache::Hash::default().bytes(&b).0)
        }
    }

    /// A worker answered at once, in the test's thread: every message is
    /// handled, and a poll counts until a book is done.
    struct Inline {
        worker: crate::count::Worker<Card>,
        sent: alloc::rc::Rc<RefCell<Vec<ToWorker>>>,
    }
    impl CountService for Inline {
        fn send(&mut self, msg: ToWorker) {
            self.sent.borrow_mut().push(msg.clone());
            self.worker.handle(msg);
        }
        fn poll(&mut self) -> Option<FromWorker> {
            while self.worker.busy() {
                if let Some(c) = self.worker.step(&mut || false) {
                    return Some(c);
                }
            }
            None
        }
    }

    /// Counting handed to a worker gives the same counts as counting here,
    /// cached the same, and the open book's reader gets them.
    #[test]
    fn a_worker_counts_what_counting_here_does() {
        let books = vec![("a.txt".to_owned(), b"x".to_vec()), ("m.epub".to_owned(), long_book()), ("n.epub".to_owned(), epub_with_chapters())];
        let mut here = App::new(stamped(books.clone()), fonts());
        while here.busy() {
            here.tick();
        }
        let mut away = App::new(stamped(books.clone()), fonts());
        let sent = alloc::rc::Rc::new(RefCell::new(Vec::new()));
        away.set_count_service(alloc::boxed::Box::new(Inline { worker: crate::count::Worker::with_fonts(Card::with(&books), fonts()), sent: sent.clone() }));
        open_book(&mut away, 1);
        away.handle(Event::Power); // reading m.epub, before counts exist
        let mut rounds = 0;
        while away.busy() || away.counting_book().is_some() {
            away.tick();
            away.collect();
            rounds += 1;
            assert!(rounds < 100, "counting never ends");
        }
        assert_eq!(away.pages, here.pages);
        assert!(!away.pages.is_empty());
        for f in ["m.epub", "n.epub"] {
            for kind in ["pages", "starts"] {
                let key = cache::key(f, kind);
                assert_eq!(away.storage.1.borrow().get(&key), here.storage.1.borrow().get(&key), "{key}");
            }
        }
        let Screen::Epub { reader, .. } = &away.screen else { panic!("not reading") };
        assert_eq!(reader.page_number().map(|p| p.1), Some(here.pages["m.epub"].total()));
        // The book open was asked for first.
        let first = sent.borrow().iter().find_map(|m| if let ToWorker::Count(r) = m { Some(r.file.clone()) } else { None });
        assert_eq!(first.as_deref(), Some("m.epub"));
    }

    /// A result for a page shape since changed is dropped, and the books
    /// are asked for again with the new one.
    #[test]
    fn a_workers_stale_counts_are_dropped() {
        /// Holds results until told to let them go.
        struct Late {
            inner: Inline,
            held: Vec<FromWorker>,
            release: alloc::rc::Rc<Cell<bool>>,
        }
        impl CountService for Late {
            fn send(&mut self, msg: ToWorker) {
                // Counted before being told to cancel, as a worker on
                // another core may have.
                if let Some(c) = self.inner.poll() {
                    self.held.push(c);
                }
                self.inner.send(msg);
            }
            fn poll(&mut self) -> Option<FromWorker> {
                if let Some(c) = self.inner.poll() {
                    self.held.push(c);
                }
                if self.release.get() && !self.held.is_empty() { Some(self.held.remove(0)) } else { None }
            }
        }
        let books = vec![("m.epub".to_owned(), long_book())];
        let mut a = App::new(stamped(books.clone()), fonts());
        let release = alloc::rc::Rc::new(Cell::new(false));
        let sent = alloc::rc::Rc::new(RefCell::new(Vec::new()));
        let inner = Inline { worker: crate::count::Worker::with_fonts(Card::with(&books), fonts()), sent: sent.clone() };
        a.set_count_service(alloc::boxed::Box::new(Late { inner, held: Vec::new(), release: release.clone() }));
        a.tick(); // asked for m.epub
        assert_eq!(a.counting_book(), Some(0));
        a.collect(); // counted, held back
        // The page shape changes: the request is withdrawn, then made again.
        a.settings.step(Setting::FontSize, 1);
        assert!(a.use_layout());
        assert!(sent.borrow().contains(&ToWorker::Cancel));
        release.set(true);
        let mut rounds = 0;
        while a.busy() || a.counting_book().is_some() {
            a.tick();
            a.collect();
            rounds += 1;
            assert!(rounds < 100, "counting never ends");
        }
        let fresh = {
            let mut b = App::new(stamped(books), fonts());
            b.settings = a.settings;
            assert!(b.use_layout());
            while b.busy() {
                b.tick();
            }
            b.pages["m.epub"].clone()
        };
        assert_eq!(a.pages["m.epub"], fresh, "counted with the new page shape");
    }

    /// The worker needs nothing of the app's: on a thread of its own (the
    /// second core, on the device), over a [`CountLine`].
    #[test]
    fn a_worker_runs_on_another_thread() {
        use crate::count::{CountLine, Worker};
        let books = vec![("m.epub".to_owned(), long_book()), ("n.epub".to_owned(), epub_with_chapters())];
        let line: &'static CountLine = alloc::boxed::Box::leak(alloc::boxed::Box::new(CountLine::new()));
        let card = Card::with(&books);
        std::thread::spawn(move || embassy_futures::block_on(line.work(&mut Worker::with_fonts(card, fonts()))));

        let mut a = App::new(stamped(books.clone()), fonts());
        a.set_count_service(alloc::boxed::Box::new(line));
        a.tick(); // asked for the first
        assert!(a.counting_book().is_some());
        // Withdrawn and asked again, with another page shape, whatever the
        // worker has got to; and paused a while.
        let mut service = line;
        service.send(ToWorker::Pause(Pause::All));
        a.settings.step(Setting::FontSize, 1);
        assert!(a.use_layout());
        a.tick();
        service.send(ToWorker::Pause(Pause::Nothing));
        let start = std::time::Instant::now();
        while a.busy() || a.counting_book().is_some() {
            a.tick();
            if a.counting_book().is_some() {
                embassy_futures::block_on(line.ready()); // sleeps, not polls
            }
            a.collect();
            assert!(start.elapsed().as_secs() < 60, "counting never ends");
        }

        let mut here = App::new(stamped(books), fonts());
        here.settings = a.settings;
        assert!(here.use_layout());
        while here.busy() {
            here.tick();
        }
        assert_eq!(a.pages, here.pages);
    }

    /// Counting elsewhere stands aside for an event, until idle again.
    #[test]
    fn a_worker_pauses_while_an_event_is_handled() {
        let books = vec![("m.epub".to_owned(), long_book())];
        let mut a = App::new(stamped(books.clone()), fonts());
        let sent = alloc::rc::Rc::new(RefCell::new(Vec::new()));
        let worker = crate::count::Worker::with_fonts(Card::with(&books), fonts());
        a.set_count_service(alloc::boxed::Box::new(Inline { worker, sent: sent.clone() }));
        a.handle(Event::Next);
        assert!(sent.borrow().is_empty(), "nothing being counted");
        a.tick(); // asked for m.epub
        a.handle(Event::Next);
        a.handle(Event::Prev);
        assert_eq!(sent.borrow()[1..], [ToWorker::Pause(Pause::All)], "once");
        a.collect();
        assert_eq!(sent.borrow()[2..], [ToWorker::Pause(Pause::Nothing)]);
    }

    /// Background work in the smallest slices (always out of time) ends
    /// where whole ticks do, in many more of them.
    #[test]
    fn ticks_in_slices_match_whole_ticks() {
        let books = vec![("m.epub".to_owned(), long_book()), ("n.epub".to_owned(), epub_with_chapters())];
        let mut whole = App::new(stamped(books.clone()), fonts());
        let mut ticks = 0;
        while whole.busy() {
            whole.tick();
            ticks += 1;
        }
        let mut sliced = App::new(stamped(books), fonts());
        let mut slices = 0;
        while sliced.busy() {
            sliced.tick_within(&mut || true);
            slices += 1;
        }
        assert_eq!(sliced.pages, whole.pages);
        assert!(slices > ticks * 4, "{slices} slices, {ticks} ticks");
    }

    /// A card two threads share, as the cores do.
    #[derive(Clone, Default)]
    struct Shared(alloc::sync::Arc<std::sync::Mutex<BTreeMap<String, Vec<u8>>>>);
    impl Storage for Shared {
        type File = Vec<u8>;
        fn list_books(&mut self) -> Vec<String> {
            self.0.lock().unwrap().keys().filter(|n| n.ends_with(".epub")).cloned().collect()
        }
        fn read(&mut self, name: &str) -> Option<Vec<u8>> {
            self.0.lock().unwrap().get(name).cloned()
        }
        fn open(&mut self, name: &str) -> Option<Vec<u8>> {
            self.read(name)
        }
        fn list_dir(&mut self, dir: &str) -> Vec<String> {
            crate::dict::tests::list_in(self.0.lock().unwrap().keys(), dir)
        }
        fn write_at(&mut self, name: &str, offset: u64, data: &[u8]) -> bool {
            let mut files = self.0.lock().unwrap();
            let f = files.entry(name.into()).or_default();
            f.truncate(offset as usize);
            f.extend_from_slice(data);
            true
        }
        fn rename(&mut self, from: &str, to: &str) -> bool {
            let mut files = self.0.lock().unwrap();
            files.remove(from).map(|f| files.insert(to.into(), f)).is_some()
        }
    }

    /// Typefaces converted by the worker on another thread, along with
    /// counting: the app sleeps until told, shows how far it is, lists the
    /// one that's done and says why the other couldn't be.
    #[test]
    fn a_worker_converts_typefaces_on_another_thread() {
        use crate::count::{CountLine, Worker};
        for fail in [false, true] {
            let card = Shared::default();
            for (name, data) in [("m.epub", long_book()), ("fonts/EB Garamond/X-Regular.ttf", b"regular".to_vec()), ("fonts/EB Garamond/X-Bold.ttf", b"bold".to_vec())] {
                card.0.lock().unwrap().insert(name.into(), data);
            }
            let line: &'static CountLine = Box::leak(Box::new(CountLine::new()));
            let theirs = card.clone();
            std::thread::spawn(move || {
                let conv = FakeConverter { steps: 40, at: 0, started: Default::default(), fail };
                embassy_futures::block_on(line.work(&mut Worker::with_fonts(theirs, fonts()).converting(Box::new(conv))))
            });
            let mut f = fonts();
            f.waiting = vec!["EB Garamond".into()];
            let mut a = App::new(card.clone(), f);
            a.set_count_service(Box::new(line));
            a.convert_away();
            a.handle(PULL);
            let start = std::time::Instant::now();
            let mut last = 0;
            loop {
                while a.busy() {
                    a.tick();
                }
                if a.font_progress().is_none() && a.counting_book().is_none() {
                    break;
                }
                embassy_futures::block_on(line.ready()); // sleeps, not polls
                a.collect();
                if let Some((name, p)) = a.font_progress() {
                    assert_eq!((name, p % PROGRESS_STEP), ("EB Garamond", 0));
                    assert!(p >= last, "{last} then {p}");
                    last = p;
                }
                assert!(start.elapsed().as_secs() < 60, "never ends");
            }
            assert!(a.pages.contains_key("m.epub"), "counted too");
            assert_eq!(a.fonts.find_typeface("EB Garamond").is_some(), !fail);
            assert_eq!(a.font_error.as_deref(), fail.then_some("EB Garamond: not a font"));
            let made = card.0.lock().unwrap().keys().filter(|n| n.ends_with(".ifnt")).count();
            assert_eq!(made, if fail { 0 } else { 2 });
        }
    }

    /// Converting goes before counting, and on while only counting is held
    /// off; everything stops for an event.
    #[test]
    fn what_a_worker_holds_off() {
        use crate::count::Worker;
        let card = Shared::default();
        card.0.lock().unwrap().insert("fonts/X/X-Regular.ttf".into(), b"x".to_vec());
        card.0.lock().unwrap().insert("m.epub".into(), long_book());
        let conv = || Box::new(FakeConverter { steps: 40, at: 0, started: Default::default(), fail: false });
        let mut w = Worker::with_fonts(card.clone(), fonts()).converting(conv());
        assert!(!w.busy());
        let mut a = App::new(card.clone(), fonts());
        w.handle(ToWorker::Count(a.count_request(0)));
        w.handle(ToWorker::Convert("X".into()));
        w.handle(ToWorker::Pause(Pause::All));
        assert!(!w.busy() && w.step(&mut || false).is_none());
        w.handle(ToWorker::Pause(Pause::Counting));
        let mut told = Vec::new();
        while w.busy() {
            told.extend(w.step(&mut || false));
        }
        assert!(told.iter().all(|n| matches!(n, FromWorker::Font(f) if f.name == "X")), "{told:?}");
        assert!(matches!(told.last(), Some(FromWorker::Font(FontNews { state: FontState::Done, .. }))));
        assert!((15..=21).contains(&told.len()), "every 5%: {}", told.len());
        w.handle(ToWorker::Pause(Pause::Nothing));
        assert!(w.busy(), "now the book");
        let counted = core::iter::from_fn(|| w.busy().then(|| w.step(&mut || false))).flatten().next();
        assert!(matches!(counted, Some(FromWorker::Counted(_))));

        // The app has it stop for an event though no book is being counted.
        let sent = alloc::rc::Rc::new(RefCell::new(Vec::new()));
        struct Deaf(alloc::rc::Rc<RefCell<Vec<ToWorker>>>);
        impl CountService for Deaf {
            fn send(&mut self, msg: ToWorker) {
                self.0.borrow_mut().push(msg);
            }
            fn poll(&mut self) -> Option<FromWorker> {
                None
            }
        }
        a.queue.clear();
        a.fonts = Rc::new(Fonts { waiting: vec!["X".into()], ..fonts() });
        a.set_count_service(Box::new(Deaf(sent.clone())));
        a.convert_away();
        a.tick();
        assert!(!a.busy(), "the worker's now");
        a.handle(Event::Next);
        a.collect();
        assert_eq!(*sent.borrow(), [ToWorker::Convert("X".into()), ToWorker::Pause(Pause::All), ToWorker::Pause(Pause::Nothing)]);
    }

    fn type_keys(a: &mut App<Mem>, keys: &str) {
        for c in keys.chars() {
            tap(a, &format!("key:{c}"));
        }
    }

    #[test]
    fn searches_the_library_by_title_and_author() {
        let mut a = app();
        let n = a.books.len();
        for (i, (title, author)) in [("Émile's Garden", "Zoë Łem"), ("The Garden Party", "K. Mansfield")].into_iter().enumerate() {
            a.books[i].title = title.into();
            a.books[i].author = Some(author.into());
        }
        assert_eq!(a.search("garden"), [0, 1]);
        assert_eq!(a.search("GARD emiles"), [0], "every word, from its start, in any order");
        assert_eq!(a.search("zoe lem"), [0], "authors too, accents or not");
        assert!(a.search("arden").is_empty() && a.search(" .").is_empty() && a.search("").is_empty());

        tap(&mut a, "nav:search");
        assert!(matches!(a.screen, Screen::Search { typing: true, .. }));
        type_keys(&mut a, "gard");
        let text = screen_text(&a.current_tree().unwrap());
        assert!(text.contains("2 books") && text.contains("The Garden Party"), "{text}");
        type_keys(&mut a, "x");
        assert!(screen_text(&a.current_tree().unwrap()).contains("Nothing found"));
        tap(&mut a, "board:delete");
        // Done puts the keyboard away; a tap on the field brings it back.
        tap(&mut a, "board:done");
        assert!(find_tap(&a.current_tree().unwrap(), "key:q").is_none());
        tap(&mut a, "type");
        assert!(find_tap(&a.current_tree().unwrap(), "key:q").is_some());
        // Pulled over by the quick menu and back, it's as it was.
        a.handle(Event::Swipe { x0: 240, y0: 4, x1: 240, y1: 360 });
        a.handle(Event::Home);
        assert!(matches!(&a.screen, Screen::Search { board, .. } if board.text() == "gard"));
        tap(&mut a, "book:1");
        assert!(!matches!(a.screen, Screen::Search { .. }), "opened");
        a.screen = Screen::Search { board: Keyboard::new("gard"), typing: true, page: 0, library: 1 };
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Library { anchor: 1 }));

        // More than fit: the buttons turn the pages, and stop at the ends.
        while a.books.len() < 12 {
            let b = library::info(&mut a.storage, a.books[a.books.len() % n].file.clone());
            a.books.push(b);
        }
        for b in &mut a.books {
            b.title = "Same".into();
        }
        a.arrange_shelf();
        a.screen = Screen::Search { board: Keyboard::new("same"), typing: true, page: 0, library: 0 };
        let per = a.search_page_size(true);
        assert!((2..12).contains(&per) && a.search_page_size(false) > per);
        assert_eq!(a.handle(Event::Prev), None);
        assert!(a.handle(Event::Next).is_some());
        assert!(screen_text(&a.current_tree().unwrap()).contains(&format!("{}–", per + 1)));
        while a.handle(Event::Next).is_some() {}
        assert!(screen_text(&a.current_tree().unwrap()).contains(" of 12"));
        let Screen::Search { page, .. } = a.screen else { unreachable!() };
        assert_eq!(page, 11 / per);
    }

    /// Text longer than the field shows its end, where the caret is.
    #[test]
    fn a_long_search_shows_its_end() {
        let mut a = app();
        let typed = format!("{} the énd", "é".repeat(60));
        a.screen = Screen::Search { board: Keyboard::new(&typed), typing: true, page: 0, library: 0 };
        let text = screen_text(&a.current_tree().unwrap());
        let shown = text.lines().find(|l| l.ends_with(" the énd")).expect("its end");
        assert!((15..60).contains(&shown.chars().count()), "{shown}");
    }

    /// Every key of every layer can be hit where it's drawn, and types what
    /// it shows.
    #[test]
    fn keys_are_where_they_are_drawn() {
        fn taps(n: &Node, out: &mut Vec<String>) {
            out.extend(n.tap.clone().filter(|t| t.starts_with("key:")));
            n.children.iter().for_each(|c| taps(c, out));
        }
        let mut a = app();
        for layer in ["letters", "symbols", "more"] {
            let mut board = Keyboard::default();
            board.press(&format!("board:{layer}"));
            let mut keys = Vec::new();
            a.screen = Screen::Search { board: board.clone(), typing: true, page: 0, library: 0 };
            taps(&a.current_tree().unwrap(), &mut keys);
            assert!(keys.len() >= 27, "{keys:?}");
            for k in keys {
                a.screen = Screen::Search { board: board.clone(), typing: true, page: 0, library: 0 };
                tap(&mut a, &k);
                assert!(matches!(&a.screen, Screen::Search { board, .. } if board.text() == &k[4..]), "{k}");
            }
        }
    }

    /// No tap on the keyboard is lost: between keys, the nearest one has it.
    #[test]
    fn there_are_no_gaps_between_keys() {
        for layer in ["letters", "symbols", "more"] {
            let mut board = Keyboard::default();
            board.press(&format!("board:{layer}"));
            let mut a = app();
            a.screen = Screen::Search { board, typing: true, page: 0, library: 0 };
            let tree = a.current_tree().unwrap();
            let (_, first) = find_tap(&tree, if layer == "letters" { "key:q" } else if layer == "symbols" { "key:1" } else { "key:~" }).unwrap();
            for y in (first as i32 - 35)..HEIGHT as i32 {
                for x in 0..WIDTH as i32 {
                    let hit = tree.hit(x, y).unwrap_or("nothing");
                    assert!(hit.starts_with("key:") || hit.starts_with("board:"), "{layer}: {hit} at {x}, {y}");
                }
            }
        }
    }

    const ASKER: &str = r#"
        return { api = 1, menu = {
          { label = "Name it", run = function()
            inkfall.type{ title = "A name", text = "ab", label = "Save", done = function(t)
              data.got = t or "left"
              inkfall.save()
            end }
          end },
          { label = "View", run = function()
            local got = "nothing"
            inkfall.show{
              draw = function() return row{ tap = "ask", height = 80, text{ "got " .. got } } end,
              handle = function(a)
                if a.tap == "ask" then inkfall.type{ done = function(t) got = t or "left" end } return true end
              end,
            }
          end },
        } }
    "#;

    #[test]
    fn plugins_ask_for_text_on_the_keyboard() {
        let mut a = reading_with(&[("asker", ASKER)]);
        let data = |a: &App<Mem>| String::from_utf8(a.storage.1.borrow().get("plugin.asker").cloned().unwrap_or_default()).unwrap();
        // From the menu, with no view: back to the book after.
        a.handle(Event::Power);
        tap(&mut a, "item:plugin:asker:1");
        let text = screen_text(&a.current_tree().unwrap());
        assert!(text.contains("A name") && text.contains("Save"), "{text}");
        type_keys(&mut a, "c");
        tap(&mut a, "board:done");
        assert!(matches!(a.screen, Screen::Epub { .. }));
        settle(&mut a);
        assert!(data(&a).contains(r#"["got"]="abc""#), "{}", data(&a));
        // Left: told so.
        a.handle(Event::Power);
        tap(&mut a, "item:plugin:asker:1");
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Epub { .. }));
        settle(&mut a);
        assert!(data(&a).contains(r#"["got"]="left""#), "{}", data(&a));
        // Over its view: back to that.
        a.handle(Event::Power);
        tap(&mut a, "item:plugin:asker:2");
        tap(&mut a, "ask");
        type_keys(&mut a, "hi");
        a.handle(Event::Sleep);
        a.handle(Event::Power);
        tap(&mut a, "board:done");
        assert!(matches!(a.screen, Screen::Plugin { typing: None, .. }));
        assert!(screen_text(&a.current_tree().unwrap()).contains("got hi"));
        // All the way to the library from the keyboard.
        tap(&mut a, "ask");
        a.handle(Event::Hold(Button::Home));
        assert!(matches!(a.screen, Screen::Library { .. }));
    }
}
