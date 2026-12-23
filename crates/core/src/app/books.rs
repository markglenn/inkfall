//! Books coming and going while the app runs: received in pieces (an
//! upload), deleted, or changed on the card by something else
//! ([`App::rescan`]).
//!
//! Screens, the counting queue and more refer to books by their place in
//! the list, so every change to it goes through `books_changed`, which
//! renumbers them all. The book being read is never replaced or deleted.

use alloc::{collections::BTreeSet, format, string::String, vec::Vec};

use super::{App, Counting, Progress, Screen, FAVORITES, RECENT, cached_counts, reading_book};
use crate::{
    cache,
    display::RefreshMode,
    image::Bitmap,
    library::{self, BookInfo, Kind},
    storage::Storage,
};

/// Where a book is written until it has all arrived.
pub(super) const PART: &str = ".inkfall/upload.part";

const WEB_KEY: &str = "web-key";

/// A book's files in `.inkfall/` that are made from it. Where it was left
/// and its bookmarks aren't: they stay, for when the book comes back.
const MADE_FROM_BOOK: [&str; 5] = ["meta", "cover", "pages", "starts", "page"];

/// The longest file name FAT takes, in UTF-16 units.
const MAX_NAME: usize = 255;

/// Why a book couldn't be received or deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BooksError {
    /// Not a name for a book on the card: not `.epub` or `.txt`, or with
    /// characters FAT can't have.
    Name,
    /// Another book is being received.
    Busy,
    /// It's the book being read.
    Reading,
    /// There isn't room on the card.
    Full,
    /// More or less arrived than was announced.
    Size,
    /// No such book, or none being received.
    Missing,
    /// The card couldn't be written.
    Card,
}

/// A book being received, into [`PART`].
pub(super) struct Upload {
    file: String,
    size: u64,
    written: u64,
}

/// Can a book on the card be called this? No folders, nothing hidden.
fn valid_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".epub") || lower.ends_with(".txt"))
        && !name.starts_with(['.', ' '])
        && name.encode_utf16().count() <= MAX_NAME
        && !name.chars().any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c))
}

/// Renumber the books `screen` and those under it refer to. `same`: a
/// book's new number, if it's still there; `near`: that, or a neighbour's.
/// The page of a book that's gone becomes the library.
fn renumber<F>(screen: &mut Screen<F>, same: &dyn Fn(usize) -> Option<usize>, near: &dyn Fn(usize) -> usize) {
    match screen {
        Screen::Library { anchor } | Screen::Send { library: anchor } | Screen::Search { library: anchor, .. } => *anchor = near(*anchor),
        Screen::Detail { book, .. } | Screen::Reader { book, .. } | Screen::Epub { book, .. } => match same(*book) {
            Some(i) => *book = i,
            None => *screen = Screen::Library { anchor: near(*book) },
        },
        Screen::Settings { library, reading, .. } => {
            *library = near(*library);
            if let Some(r) = reading {
                renumber(r, same, near);
            }
        }
        Screen::Sleep { book, back } => {
            *book = book.and_then(same);
            renumber(back, same, near);
        }
        Screen::Menu { reading: under, .. }
        | Screen::Contents { reading: under, .. }
        | Screen::Image { reading: under, .. }
        | Screen::GoTo { reading: under, .. }
        | Screen::Bookmarks { reading: under, .. }
        | Screen::Note { reading: under, .. }
        | Screen::Plugin { back: under, .. }
        | Screen::Wifi { back: under, .. }
        | Screen::Quick { back: under, .. } => renumber(under, same, near),
    }
}

impl<S: Storage> App<S> {
    /// The key browsers are given once they've shown the web server's code,
    /// kept on the card so they needn't again: made from `random` the first
    /// time.
    pub fn web_key(&mut self, random: [u8; 16]) -> String {
        let kept = self.storage.read_cache(WEB_KEY).and_then(|d| String::from_utf8(d).ok());
        kept.filter(|k| k.len() == 32 && k.bytes().all(|b| b.is_ascii_hexdigit())).unwrap_or_else(|| {
            let key = format!("{:032x}", u128::from_le_bytes(random));
            self.storage.write_cache(WEB_KEY, key.as_bytes());
            key
        })
    }

    /// Bytes free on the card, if known.
    pub fn free_space(&mut self) -> Option<u64> {
        self.storage.free_space()
    }

    /// Start receiving a book of `size` bytes, to be called `name`; then
    /// its bytes, in pieces, to [`upload`](Self::upload), and
    /// [`finish_upload`](Self::finish_upload). It replaces a book of that
    /// name (in any case, as on FAT) once it has all arrived.
    pub fn start_upload(&mut self, name: &str, size: u64) -> Result<(), BooksError> {
        if self.upload.is_some() {
            return Err(BooksError::Busy);
        }
        if !valid_name(name) {
            return Err(BooksError::Name);
        }
        let file = String::from(self.find_book(name).map_or(name, |b| &b.file));
        if self.is_reading(&file) {
            return Err(BooksError::Reading);
        }
        if self.storage.free_space().is_some_and(|free| free < size) {
            return Err(BooksError::Full);
        }
        if !self.storage.write_at(PART, 0, &[]) {
            return Err(BooksError::Card);
        }
        self.upload = Some(Upload { file, size, written: 0 });
        Ok(())
    }

    /// The next piece of the book being received. After an error it's given
    /// up.
    pub fn upload(&mut self, data: &[u8]) -> Result<(), BooksError> {
        let up = self.upload.as_mut().ok_or(BooksError::Missing)?;
        if data.is_empty() {
            return Ok(());
        }
        let end = up.written + data.len() as u64;
        let done = if end > up.size {
            Err(BooksError::Size)
        } else if !self.storage.write_at(PART, up.written, data) {
            Err(BooksError::Card)
        } else {
            up.written = end;
            Ok(())
        };
        if done.is_err() {
            self.cancel_upload();
        }
        done
    }

    /// The book has all arrived: put it in the library. Returns a refresh if
    /// what's on screen changed. After an error it's given up.
    pub fn finish_upload(&mut self) -> Result<Option<RefreshMode>, BooksError> {
        let up = self.upload.as_ref().ok_or(BooksError::Missing)?;
        let (file, whole) = (up.file.clone(), up.written == up.size);
        let refused = if !whole {
            Some(BooksError::Size)
        } else if self.is_reading(&file) {
            Some(BooksError::Reading) // opened since it started
        } else {
            None
        };
        if let Some(e) = refused {
            self.cancel_upload();
            return Err(e);
        }
        self.let_go(&file);
        if !self.storage.rename(PART, &file) {
            self.cancel_upload();
            return Err(BooksError::Card);
        }
        self.upload = None;
        let before = self.files();
        let info = library::info(&mut self.storage, file.clone());
        self.received.push(info.title.clone());
        match self.books.iter().position(|b| b.file == file) {
            Some(i) => self.books[i] = info,
            None => {
                let at = self.books.partition_point(|b| b.file < file);
                self.books.insert(at, info);
            }
        }
        let refresh = self.books_changed(&before, &BTreeSet::from([file]));
        // Send books says what came.
        Ok(refresh.or_else(|| self.sending().then(|| self.policy.decide(RefreshMode::Fast))))
    }

    /// Give up on the book being received, if any.
    pub fn cancel_upload(&mut self) {
        if self.upload.take().is_some() {
            self.storage.delete(PART);
        }
    }

    /// Delete a book from the card. Where it was left and its bookmarks are
    /// kept. Returns a refresh if what's on screen changed.
    pub fn delete_book(&mut self, file: &str) -> Result<Option<RefreshMode>, BooksError> {
        let i = self.books.iter().position(|b| b.file == file).ok_or(BooksError::Missing)?;
        if self.is_reading(file) {
            return Err(BooksError::Reading);
        }
        self.let_go(file);
        if !self.storage.delete(file) {
            return Err(BooksError::Card);
        }
        if self.favorites.remove(file) {
            self.save_favorites();
        }
        if self.recent.as_deref() == Some(file) {
            self.recent = None;
            self.storage.write_cache(RECENT, &[]);
        }
        let before = self.files();
        self.books.remove(i);
        Ok(self.books_changed(&before, &BTreeSet::new()))
    }

    /// Look at the card again: books added, gone or changed by something
    /// other than the app. The book being read stays as it is. Returns a
    /// refresh if what's on screen changed.
    pub fn rescan(&mut self) -> Option<RefreshMode> {
        let before = self.files();
        let open = reading_book(&self.screen).map(|i| self.books[i].file.clone());
        let mut old = core::mem::take(&mut self.books);
        let mut changed = BTreeSet::new();
        for file in self.storage.list_books() {
            let was = old.iter().position(|b| b.file == file).map(|i| old.swap_remove(i));
            let book = match was {
                Some(b) if open.as_ref() == Some(&file) || b.stamp == self.storage.stamp(&file) => b,
                _ => {
                    changed.insert(file.clone());
                    library::info(&mut self.storage, file)
                }
            };
            self.books.push(book);
        }
        // Gone, but still being read.
        if let Some(b) = old.into_iter().find(|b| Some(&b.file) == open.as_ref()) {
            let at = self.books.partition_point(|x| x.file < b.file);
            self.books.insert(at, b);
        }
        self.books_changed(&before, &changed)
    }

    fn files(&self) -> Vec<String> {
        self.books.iter().map(|b| b.file.clone()).collect()
    }

    /// The book in file `name`, in any case, as on FAT.
    pub fn find_book(&self, name: &str) -> Option<&BookInfo> {
        let lower = name.to_lowercase();
        self.books.iter().find(|b| b.file.to_lowercase() == lower)
    }

    /// How far a book has been read, in percent, if it's been opened.
    pub fn percent_read(&self, file: &str) -> Option<u8> {
        self.progress.get(file).map(|p| p.percent)
    }

    pub fn is_favorite(&self, file: &str) -> bool {
        self.favorites.contains(file)
    }

    /// A book's large cover, if it has one.
    pub fn cover(&mut self, file: &str) -> Option<Bitmap> {
        library::cover(&mut self.storage, self.books.iter().find(|b| b.file == file)?)
    }

    /// Is this the book open?
    pub fn is_reading(&self, file: &str) -> bool {
        reading_book(&self.screen).is_some_and(|i| self.books[i].file == file)
    }

    pub(super) fn save_favorites(&mut self) {
        let list: Vec<&str> = self.favorites.iter().map(String::as_str).collect();
        self.storage.write_cache(FAVORITES, list.join("\n").as_bytes());
    }

    /// Before `file` is replaced or deleted: save what's waiting to be, stop
    /// counting it, and drop what was made from it.
    fn let_go(&mut self, file: &str) {
        self.save_progress();
        if self.counting_book().is_some_and(|i| self.books[i].file == file) {
            self.requeue_count();
        }
        for ext in MADE_FROM_BOOK {
            self.storage.delete(&format!(".inkfall/{}", cache::key(file, ext)));
        }
    }

    /// The list of books changed from `before` (their files), and those in
    /// `changed` are new or have new contents: renumber everything that
    /// refers to books by number, and look up what's kept about new ones.
    fn books_changed(&mut self, before: &[String], changed: &BTreeSet<String>) -> Option<RefreshMode> {
        if changed.is_empty() && before.iter().eq(self.books.iter().map(|b| &b.file)) {
            return None;
        }
        let new: Vec<Option<usize>> = before.iter().map(|f| self.books.iter().position(|b| &b.file == f)).collect();
        let same = |i: usize| new.get(i).copied().flatten();
        // The next book still there, or the last one before.
        let near = |i: usize| {
            let i = i.min(new.len());
            new[i..].iter().flatten().next().or_else(|| new[..i].iter().rev().flatten().next()).copied().unwrap_or(0)
        };
        let unchanged = |i: usize| same(i).filter(|_| !changed.contains(&before[i]));

        // Counting: go on, unless the book is gone or another now.
        if let Some(i) = self.counting_book() {
            match unchanged(i) {
                None => self.cancel_count(),
                Some(n) => match &mut self.counting {
                    Counting::Here(Some((b, _))) | Counting::Away { asked: Some((_, b)), .. } => *b = n,
                    _ => {}
                },
            }
        }
        self.queue = self.queue.iter().filter_map(|&i| unchanged(i)).collect();
        self.link_back = self.link_back.and_then(|(b, at)| Some((unchanged(b)?, at)));
        self.detail_cover = self.detail_cover.take().and_then(|(b, c)| Some((unchanged(b)?, c)));
        self.ahead = None;
        renumber(&mut self.screen, &same, &near);

        let gone = |f: &str| !self.books.iter().any(|b| b.file == f);
        self.pages.retain(|f, _| !changed.contains(f) && !gone(f));
        self.hints.retain(|f, _| !changed.contains(f) && !gone(f));
        self.favorites.retain(|f| !gone(f));
        self.recent = self.recent.take().filter(|f| !gone(f));

        for (i, b) in self.books.iter().enumerate().filter(|(_, b)| changed.contains(&b.file)) {
            if !self.progress.contains_key(&b.file)
                && let Some(p) = self.storage.read_cache(&cache::key(&b.file, "read")).and_then(|d| Progress::decode(&d))
            {
                self.progress.insert(b.file.clone(), p);
            }
            if b.kind == Kind::Epub && b.problem.is_none() {
                match cached_counts(&mut self.storage, b, self.layout) {
                    Some(c) => {
                        self.pages.insert(b.file.clone(), c);
                    }
                    None => self.queue.push_back(i),
                }
            }
        }
        self.load_detail_cover();

        let showing = match &self.screen {
            Screen::Quick { back, .. } => &**back,
            s => s,
        };
        let refresh = match showing {
            // Full, as covers' grays need (and as turning the shelf's pages).
            Screen::Library { .. } | Screen::Search { .. } => true,
            Screen::Detail { book, .. } => changed.contains(&self.books[*book].file),
            _ => false,
        };
        refresh.then(|| self.policy.decide(RefreshMode::Full))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Mem, app, fonts, open_book, stamped};
    use super::*;
    use crate::{app::Spot, input::Event, testbooks::*};
    use alloc::{borrow::ToOwned, vec};

    fn send(a: &mut App<Mem>, name: &str, data: &[u8]) -> Result<Option<RefreshMode>, BooksError> {
        a.start_upload(name, data.len() as u64)?;
        for piece in data.chunks(100) {
            a.upload(piece)?;
        }
        a.finish_upload()
    }

    fn files(a: &App<Mem>) -> Vec<&str> {
        a.books().iter().map(|b| b.file.as_str()).collect()
    }

    fn count_all(a: &mut App<Mem>) {
        while a.busy() {
            a.tick();
        }
    }

    #[test]
    fn a_book_received_is_listed_counted_and_opens() {
        let mut a = App::new(stamped(vec![("b.epub".to_owned(), epub_with_images())]), fonts());
        count_all(&mut a);
        let book = epub_with_chapters();
        assert!(send(&mut a, "a.epub", &book).unwrap().is_some(), "the library shows it");
        assert_eq!(files(&a), ["a.epub", "b.epub"]);
        assert_eq!(a.storage.read("a.epub"), Some(book), "whole");
        assert_eq!(a.storage.read_cache("upload.part"), None);
        assert!(matches!(a.screen, Screen::Library { anchor: 1 }), "still at the same book");
        count_all(&mut a);
        assert!(a.pages.contains_key("a.epub") && a.pages.contains_key("b.epub"));
        a.open_epub(0);
        assert!(matches!(a.screen, Screen::Epub { book: 0, .. }));
    }

    #[test]
    fn the_book_open_stays_open_as_others_come_and_go() {
        let mut a = app();
        open_book(&mut a, 1);
        a.handle(Event::Next);
        assert_eq!(send(&mut a, "0.txt", b"first"), Ok(None), "nothing on the page changed");
        assert!(matches!(a.screen, Screen::Reader { book: 2, page: 1, .. }));
        a.handle(Event::Next);
        assert_eq!(a.delete_book("a.txt"), Ok(None));
        assert!(matches!(a.screen, Screen::Reader { book: 1, page: 2, .. }));
        assert_eq!(a.delete_book("b.txt"), Err(BooksError::Reading));
        assert_eq!(a.start_upload("B.TXT", 1), Err(BooksError::Reading), "the same file on FAT");
        a.handle(Event::Home);
        assert_eq!(a.progress.get("b.txt").map(|p| p.spot), Some(Spot::Page(2)));
        assert_eq!(files(&a), ["0.txt", "b.txt", "broken.epub"]);
    }

    #[test]
    fn opened_while_it_was_being_replaced() {
        let mut a = app();
        a.start_upload("b.txt", 3).unwrap();
        a.upload(b"new").unwrap();
        open_book(&mut a, 1);
        assert_eq!(a.finish_upload(), Err(BooksError::Reading));
        assert_ne!(a.storage.read("b.txt").as_deref(), Some(&b"new"[..]));
        assert_eq!(a.storage.read_cache("upload.part"), None);
    }

    #[test]
    fn deleting_the_book_shown_goes_to_the_library_and_keeps_its_place() {
        let mut a = app();
        open_book(&mut a, 1);
        a.handle(Event::Next);
        a.handle(Event::Home);
        a.toggle_favorite(1);
        a.go_detail(1);
        assert_eq!(a.delete_book("b.txt"), Ok(Some(RefreshMode::Full)));
        assert!(matches!(a.screen, Screen::Library { anchor: 1 }), "at the next book");
        assert_eq!(a.delete_book("b.txt"), Err(BooksError::Missing));
        assert!(a.favorites.is_empty() && a.recent.is_none());
        // Back again: where it was left.
        send(&mut a, "b.txt", &b"word ".repeat(5000)).unwrap();
        open_book(&mut a, 1);
        assert!(matches!(a.screen, Screen::Reader { page: 1, .. }));
        // The last books deleted.
        a.handle(Event::Home);
        for f in ["a.txt", "b.txt", "broken.epub"] {
            a.delete_book(f).unwrap();
        }
        assert!(a.books().is_empty());
        a.render(&mut crate::display::Framebuffer::new());
        a.handle(Event::Next);
    }

    #[test]
    fn a_replaced_book_is_read_again() {
        let mut a = App::new(stamped(vec![("a.epub".to_owned(), epub_with_images()), ("b.epub".to_owned(), epub_with_chapters())]), fonts());
        count_all(&mut a);
        let before = a.pages["a.epub"].clone();
        send(&mut a, "A.epub", &epub_with_chapters_of(60)).unwrap();
        assert_eq!(files(&a), ["a.epub", "b.epub"], "no second one in another case");
        assert!(!a.pages.contains_key("a.epub"), "old counts dropped");
        count_all(&mut a);
        assert_ne!(a.pages["a.epub"], before);
    }

    #[test]
    fn replacing_the_book_being_counted() {
        let books = vec![("a.epub".to_owned(), epub_with_chapters_of(60)), ("b.epub".to_owned(), epub_with_chapters_of(60))];
        let mut a = App::new(stamped(books), fonts());
        let mut n = 0;
        a.count_step(&mut || { n += 1; n > 3 });
        assert_eq!(a.counting_book(), Some(0));
        // One before it: counting goes on, renumbered.
        send(&mut a, "0.epub", &epub_with_images()).unwrap();
        assert_eq!(a.counting_book(), Some(1));
        send(&mut a, "a.epub", &epub_with_images()).unwrap();
        assert_eq!(a.counting_book(), None);
        a.delete_book("b.epub").unwrap();
        count_all(&mut a);
        assert_eq!(a.pages.keys().collect::<Vec<_>>(), ["0.epub", "a.epub"]);
    }

    #[test]
    fn uploads_that_are_refused_leave_nothing() {
        let mut a = app();
        for name in ["../a.txt", "a/b.epub", ".hidden.epub", "a.pdf", "a:b.txt", "a\n.txt", "", &("x".repeat(260) + ".txt")] {
            assert_eq!(a.start_upload(name, 1), Err(BooksError::Name), "{name:?}");
        }
        assert_eq!(a.start_upload("big.epub", 10_000_001), Err(BooksError::Full));
        assert_eq!(a.upload(b"x"), Err(BooksError::Missing));
        a.start_upload("Émile – 1.txt", 3).unwrap();
        assert_eq!(a.start_upload("c.txt", 3), Err(BooksError::Busy));
        assert_eq!(a.upload(b"four"), Err(BooksError::Size));
        a.start_upload("c.txt", 3).unwrap();
        a.upload(b"tw").unwrap();
        assert_eq!(a.finish_upload(), Err(BooksError::Size));
        a.start_upload("c.txt", 3).unwrap();
        a.cancel_upload();
        assert_eq!(a.storage.read_cache("upload.part"), None);
        assert_eq!(files(&a), ["a.txt", "b.txt", "broken.epub"]);
    }

    #[test]
    fn the_web_key_is_made_once() {
        let mut a = app();
        let key = a.web_key([7; 16]);
        assert_eq!(key.len(), 32);
        assert_eq!(a.web_key([8; 16]), key);
        a.storage.write_cache(WEB_KEY, b"broken");
        assert_ne!(a.web_key([8; 16]), key);
    }

    #[test]
    fn rescan_finds_what_changed_on_the_card() {
        let long = "word ".repeat(5000).into_bytes();
        let mut a = App::new(stamped(vec![("a.txt".to_owned(), b"a".to_vec()), ("b.txt".to_owned(), long), ("c.epub".to_owned(), epub_with_images())]), fonts());
        count_all(&mut a);
        assert_eq!(a.rescan(), None, "nothing changed");
        assert!(!a.busy());
        open_book(&mut a, 1);
        a.storage.0.retain(|(n, _)| n == "c.epub");
        a.storage.0[0].1 = epub_with_chapters();
        a.storage.0.push(("d.txt".to_owned(), b"d".to_vec()));
        assert_eq!(a.rescan(), None);
        assert_eq!(files(&a), ["b.txt", "c.epub", "d.txt"], "the one open stays");
        assert!(matches!(a.screen, Screen::Reader { book: 0, .. }));
        a.handle(Event::Next);
        a.handle(Event::Home);
        assert!(a.rescan().is_some());
        assert_eq!(files(&a), ["c.epub", "d.txt"]);
        count_all(&mut a);
        assert!(a.pages.contains_key("c.epub"));
    }

    /// Send books: offered once the runner has a server, which is wanted
    /// while the screen is up; it shows how to connect, and what came.
    #[test]
    fn send_books_turns_the_server_on_while_it_shows() {
        use super::super::{Server, tests::{find_tap, screen_text}};
        let mut a = app();
        let shown = |a: &App<Mem>| screen_text(&a.current_tree().unwrap());
        assert!(find_tap(&a.current_tree().unwrap(), "nav:send").is_none(), "no server to turn on");
        assert!(a.set_server(Server::Off).is_some(), "the library offers it now");
        let (x, y) = find_tap(&a.current_tree().unwrap(), "nav:send").expect("offered");
        let open = Event::Tap { x, y };
        assert!(!a.wants_server());
        assert_eq!(a.handle(open), Some(RefreshMode::Full));
        assert!(a.wants_server() && shown(&a).contains("Starting…"));
        assert!(a.set_server(Server::Failed("no network".into())).is_some());
        assert!(shown(&a).contains("Can't receive books: no network"));
        let on = |name: Option<&str>| Server::On { address: "192.168.1.42".into(), name: name.map(Into::into), code: "012345".into() };
        assert!(a.set_server(on(None)).is_some() && a.set_server(on(None)).is_none(), "nothing new the second time");
        assert!(!shown(&a).contains(".local"));
        // Its name, once the network has it; the address stays, for what
        // can't find names.
        assert!(a.set_server(on(Some("inkfall-2.local"))).is_some());
        assert!(shown(&a).contains("inkfall-2.local"));
        let text = shown(&a);
        assert!(text.contains("192.168.1.42") && text.contains("012 345") && text.contains("Nothing received yet."), "{text}");

        // What comes is told, by its title.
        assert_eq!(send(&mut a, "0.epub", &epub_with_chapters()), Ok(Some(RefreshMode::Fast)));
        let title = a.find_book("0.epub").unwrap().title.clone();
        assert!(shown(&a).contains(&format!("Received “{title}”")), "{}", shown(&a));
        assert!(send(&mut a, "1.txt", b"one").unwrap().is_some());
        assert!(shown(&a).contains("2 books received, last “"));

        // On under the quick menu, off asleep, on again after.
        a.handle(Event::Swipe { x0: 240, y0: 4, x1: 240, y1: 360 });
        assert!(matches!(a.screen, Screen::Quick { .. }) && a.wants_server());
        a.handle(Event::Home);
        a.handle(Event::Sleep);
        assert!(!a.wants_server());
        a.handle(Event::Power);
        assert!(a.wants_server());
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Library { .. }) && !a.wants_server());
        // The next time starts from nothing received.
        a.handle(open);
        assert!(shown(&a).contains("Nothing received yet."));
    }

    /// With no books at all, the empty shelf offers it too.
    #[test]
    fn an_empty_card_offers_send_books() {
        use super::super::{Server, tests::screen_text};
        let mut a = App::new(stamped(vec![]), fonts());
        assert!(!screen_text(&a.current_tree().unwrap()).contains("Send books"));
        a.set_server(Server::Off);
        assert!(screen_text(&a.current_tree().unwrap()).contains("Send books"));
    }
}
