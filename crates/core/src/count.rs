//! Page counting, apart from the app: a book's documents laid out one
//! after another, in small pieces, to learn how many pages each has (see
//! [`PageCounts`]). The app runs it in its own idle time ([`Counter`], with
//! the app's fonts), or hands it to another thread or core ([`Worker`]),
//! which owns everything counting needs (its own card access, fonts and
//! hyphenator) and talks to the app only in messages: [`ToWorker`] in,
//! [`Counted`] out, over a [`CountLine`]. Nothing else is shared, so the
//! firmware runs it on the second core while the first turns pages, and the
//! simulator on a thread of its own.
//!
//! The same [`Worker`] converts typefaces ([`crate::convert`]), given a
//! converter: the other long job, and ahead of counting, as someone is
//! waiting for the typeface. It writes the `.ifnt` files itself (the app
//! doesn't touch a folder still waiting) and tells how far it is
//! ([`FontNews`]).

use alloc::{boxed::Box, string::String};
use core::cell::RefCell;

use embassy_sync::{
    blocking_mutex::{Mutex, raw::CriticalSectionRawMutex},
    signal::Signal,
};

use inkfall_epub::{Book, Source};

use crate::{
    app::{Fonts, layout_fingerprint},
    convert::{Converter, FolderJob, PROGRESS_STEP},
    hyphen::Hyphenator,
    reader::{DocJob, PageBox, PageCounts},
    storage::Storage,
    typeset::Faces,
};

/// Count one book's pages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountRequest {
    /// Told back in [`Counted`], so a result for a request since withdrawn
    /// is known for what it is.
    pub id: u32,
    pub file: String,
    /// The page shape: [`layout_fingerprint`] of the fonts and `pbox`.
    pub layout: u64,
    pub pbox: PageBox,
    /// The typeface book text is set in, by name.
    pub typeface: String,
}

/// What a [`Worker`] is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToWorker {
    /// Count this book (dropping any other in progress).
    Count(CountRequest),
    /// Drop the book in progress.
    Cancel,
    /// Convert this folder of `fonts/`. One at a time: the next is asked
    /// for once this one is done or has failed.
    Convert(String),
    /// What to hold off from now on.
    Pause(Pause),
}

/// What a [`Worker`] holds off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pause {
    /// Nothing: go on.
    #[default]
    Nothing,
    /// Counting: the app's heap is short (it holds two big chapters), and
    /// counting's chapter would be a third.
    Counting,
    /// Everything: the reader is waiting for the app.
    All,
}

/// What a [`Worker`] tells.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FromWorker {
    Counted(Counted),
    Font(FontNews),
}

/// How the conversion of typeface folder `name` goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontNews {
    pub name: String,
    pub state: FontState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontState {
    /// This many percent done, told every [`PROGRESS_STEP`].
    Percent(u8),
    /// Its `.ifnt` files are on the card.
    Done,
    /// Why it couldn't be.
    Failed(String),
}

/// A book counted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Counted {
    pub id: u32,
    pub file: String,
    pub layout: u64,
    /// The book file's stamp when it was counted (see [`Storage::stamp`]).
    pub stamp: Option<u64>,
    /// `None` if it couldn't be counted (not an EPUB after all, or the
    /// typeface couldn't be matched).
    pub counts: Option<PageCounts>,
}

/// How the app reaches a [`Worker`] on another thread or core: messages
/// sent, results collected (each without waiting).
pub trait CountService {
    fn send(&mut self, msg: ToWorker);
    fn poll(&mut self) -> Option<FromWorker>;
}

/// A [`CountService`] between two threads or cores: a `static` that the app
/// sends through and a [`Worker`] serves ([`work`](Self::work)) on the
/// other. Both sides sleep until told something.
///
/// Nothing queues, so nothing overflows: a request or cancel replaces one
/// not yet taken, as it would when taken, and so does a result (one left
/// there is for a request since withdrawn). News of a typeface replaces
/// older news of it; the next typeface is asked for only once the app has
/// taken the last news of this one.
pub struct CountLine {
    mail: Mutex<CriticalSectionRawMutex, RefCell<Mail>>,
    /// There's mail.
    told: Signal<CriticalSectionRawMutex, ()>,
    result: Signal<CriticalSectionRawMutex, Counted>,
    font: Signal<CriticalSectionRawMutex, FontNews>,
    /// There's a result or news: wakes the app's loop, which takes it when idle.
    ready: Signal<CriticalSectionRawMutex, ()>,
}

/// What the worker has yet to be told.
struct Mail {
    /// The book to count, or none (`Some(None)`: a cancel).
    count: Option<Option<CountRequest>>,
    convert: Option<String>,
    pause: Option<Pause>,
}

impl Mail {
    const NONE: Self = Self { count: None, convert: None, pause: None };
}

impl CountLine {
    #[allow(clippy::new_without_default, reason = "made in a static")]
    pub const fn new() -> Self {
        Self { mail: Mutex::new(RefCell::new(Mail::NONE)), told: Signal::new(), result: Signal::new(), font: Signal::new(), ready: Signal::new() }
    }

    /// Sleep until there's a result or news. Then [`App::collect`] (the runner's
    /// idle) takes it.
    ///
    /// [`App::collect`]: crate::app::App::collect
    pub async fn ready(&self) {
        self.ready.wait().await;
    }

    /// Has a result come since last asked? For a runner that can't await
    /// [`ready`](Self::ready).
    pub fn take_ready(&self) -> bool {
        self.ready.try_take().is_some()
    }

    /// Be the worker: do what's asked for, sleep in between, forever.
    /// Work stops for new mail within a small piece, so there are no
    /// time slices.
    pub async fn work<S: Storage>(&self, worker: &mut Worker<S>) {
        loop {
            if !worker.busy() {
                self.told.wait().await;
            }
            // Before the mail: what's sent after is told again.
            self.told.reset();
            let mail = self.mail.lock(|m| m.replace(Mail::NONE));
            if let Some(p) = mail.pause {
                worker.handle(ToWorker::Pause(p));
            }
            match mail.count {
                Some(Some(req)) => worker.handle(ToWorker::Count(req)),
                Some(None) => worker.handle(ToWorker::Cancel),
                None => {}
            }
            if let Some(name) = mail.convert {
                worker.handle(ToWorker::Convert(name));
            }
            if let Some(news) = worker.step(&mut || self.told.signaled()) {
                match news {
                    FromWorker::Counted(c) => self.result.signal(c),
                    FromWorker::Font(f) => self.font.signal(f),
                }
                self.ready.signal(());
            }
            // Whatever else runs on this core.
            embassy_futures::yield_now().await;
        }
    }
}

impl CountService for &CountLine {
    fn send(&mut self, msg: ToWorker) {
        self.mail.lock(|m| {
            let mut m = m.borrow_mut();
            match msg {
                ToWorker::Count(req) => m.count = Some(Some(req)),
                ToWorker::Cancel => m.count = Some(None),
                ToWorker::Convert(name) => m.convert = Some(name),
                ToWorker::Pause(p) => m.pause = Some(p),
            }
        });
        self.told.signal(());
    }

    fn poll(&mut self) -> Option<FromWorker> {
        self.result.try_take().map(FromWorker::Counted).or_else(|| self.font.try_take().map(FromWorker::Font))
    }
}

/// Fonts plus the hyphenator: everything book typesetting needs.
pub(crate) struct Typeset<'a> {
    pub fonts: &'a Fonts,
    pub hyph: &'a Hyphenator,
}

impl Faces for Typeset<'_> {
    fn face(&self, s: inkfall_epub::content::Style) -> &crate::font::Font {
        self.fonts.face(s)
    }
    fn hyphenator(&self) -> Option<&Hyphenator> {
        Some(self.hyph)
    }
}

/// One book being counted, a piece at a time.
pub struct Counter<F> {
    req: CountRequest,
    stamp: Option<u64>,
    epub: Book<F>,
    counts: PageCounts,
    /// The document being counted, as far as it got.
    doc: Option<DocJob>,
}

impl<F: Source> Counter<F> {
    /// Open the book. If it can't be, the (empty) result at once.
    pub fn start(storage: &mut impl Storage<File = F>, req: CountRequest) -> Result<Self, Box<Counted>> {
        let stamp = storage.stamp(&req.file);
        match storage.open(&req.file).and_then(|f| Book::open(f).ok()) {
            Some(epub) => Ok(Self { req, stamp, epub, counts: PageCounts::default(), doc: None }),
            None => Err(Box::new(Counted { id: req.id, file: req.file, layout: req.layout, stamp, counts: None })),
        }
    }

    pub fn request(&self) -> &CountRequest {
        &self.req
    }

    /// Count the next document, until done or `out_of_time` (asked between
    /// small pieces). True when every document is counted: then
    /// [`finish`](Self::finish).
    pub fn step(&mut self, faces: &impl Faces, out_of_time: &mut dyn FnMut() -> bool) -> bool {
        if !self.counts.done(&self.epub) {
            self.counts.count_document(&mut self.doc, &mut self.epub, faces, self.req.pbox, out_of_time);
        }
        self.counts.done(&self.epub)
    }

    pub fn finish(self) -> Counted {
        let Self { req, stamp, counts, .. } = self;
        Counted { id: req.id, file: req.file, layout: req.layout, stamp, counts: Some(counts) }
    }
}

/// Page counting (and converting typefaces) with everything it needs of its
/// own, to run on another thread or core: feed it [`ToWorker`] messages and call
/// [`step`](Self::step) while it's [`busy`](Self::busy).
pub struct Worker<S: Storage> {
    storage: S,
    /// Loaded at the first request, and again when a request's layout
    /// can't be matched (a typeface converted since).
    fonts: Option<Fonts>,
    hyph: Hyphenator,
    job: Option<Counter<S::File>>,
    /// The result of a request that couldn't start, to hand out.
    failed: Option<Counted>,
    /// Converts typefaces; without one, asking fails.
    converter: Option<Box<dyn Converter>>,
    font: Option<FontWork<S::File>>,
    paused: Pause,
}

/// The typeface folder a [`Worker`] is converting.
struct FontWork<F> {
    name: String,
    /// `None` if there's nothing to convert in it (any more).
    job: Option<FolderJob<F>>,
    /// The percent last told.
    told: u8,
}

impl<S: Storage> Worker<S> {
    /// Counting the books on `storage`, with fonts loaded from it.
    pub fn new(storage: S) -> Self {
        Self { storage, fonts: None, hyph: Hyphenator::english(), job: None, failed: None, converter: None, font: None, paused: Pause::Nothing }
    }

    /// Counting with `fonts` (made where the worker runs) until a request
    /// needs others: then they're loaded from `storage`.
    pub fn with_fonts(storage: S, fonts: Fonts) -> Self {
        Self { fonts: Some(fonts), ..Self::new(storage) }
    }

    /// Converting typefaces with `c` too.
    pub fn converting(self, c: Box<dyn Converter>) -> Self {
        Self { converter: Some(c), ..self }
    }

    pub fn handle(&mut self, msg: ToWorker) {
        match msg {
            ToWorker::Count(req) => {
                self.job = None;
                if !self.match_fonts(&req) {
                    self.failed = Some(Counted { id: req.id, file: req.file, layout: req.layout, stamp: None, counts: None });
                    return;
                }
                match Counter::start(&mut self.storage, req) {
                    Ok(c) => self.job = Some(c),
                    Err(done) => self.failed = Some(*done),
                }
            }
            ToWorker::Cancel => {
                self.job = None;
                self.failed = None;
            }
            ToWorker::Convert(name) => {
                let job = FolderJob::start(&mut self.storage, &name);
                self.font = Some(FontWork { name, job, told: 0 });
            }
            ToWorker::Pause(p) => self.paused = p,
        }
    }

    /// Is there work to do (or a result to hand out)?
    pub fn busy(&self) -> bool {
        self.failed.is_some()
            || (self.font.is_some() && self.paused != Pause::All)
            || (self.job.is_some() && self.paused == Pause::Nothing)
    }

    /// Work until there's something to tell or `out_of_time`: a book
    /// counted, or how far a typeface is.
    pub fn step(&mut self, out_of_time: &mut dyn FnMut() -> bool) -> Option<FromWorker> {
        if let Some(done) = self.failed.take() {
            return Some(FromWorker::Counted(done));
        }
        if self.font.is_some() && self.paused != Pause::All {
            return self.convert(out_of_time).map(FromWorker::Font);
        }
        if self.paused != Pause::Nothing {
            return None;
        }
        let fonts = self.fonts.as_ref()?;
        let job = self.job.as_mut()?;
        if !job.step(&Typeset { fonts, hyph: &self.hyph }, out_of_time) {
            return None;
        }
        self.job.take().map(|j| FromWorker::Counted(j.finish()))
    }

    /// Convert the typeface asked for until there's news or `out_of_time`.
    fn convert(&mut self, out_of_time: &mut dyn FnMut() -> bool) -> Option<FontNews> {
        let work = self.font.as_mut()?;
        let end = loop {
            let Some(job) = &mut work.job else { break FontState::Done };
            let Some(converter) = self.converter.as_deref_mut() else { break FontState::Failed("no converter".into()) };
            match job.step(&mut self.storage, converter) {
                Ok(true) => break FontState::Done,
                Ok(false) => {}
                Err(e) => break FontState::Failed(e),
            }
            let percent = job.percent(converter) / PROGRESS_STEP * PROGRESS_STEP;
            if percent != work.told {
                work.told = percent;
                return Some(FontNews { name: work.name.clone(), state: FontState::Percent(percent) });
            }
            if out_of_time() {
                return None;
            }
        };
        self.font.take().map(|w| FontNews { name: w.name, state: end })
    }

    /// Set the fonts up as the request's layout needs: its typeface, and
    /// the same page shape. False if they can't be.
    fn match_fonts(&mut self, req: &CountRequest) -> bool {
        for reload in [false, true] {
            if reload || self.fonts.is_none() {
                self.fonts = Fonts::load(&mut self.storage).ok();
            }
            let Some(fonts) = &self.fonts else { return false };
            if let Some(t) = fonts.find_typeface(&req.typeface) {
                fonts.set_typeface(t);
                if layout_fingerprint(fonts, &req.pbox) == req.layout {
                    return true;
                }
            }
        }
        false
    }
}
