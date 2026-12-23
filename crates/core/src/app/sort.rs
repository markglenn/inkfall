//! The order of the library's shelf. The books themselves stay in their
//! files' order ([`App::books`]); this is how they're shown.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::fmt::Write;

use super::App;
use crate::{
    keyboard::fold,
    library::BookInfo,
    storage::Storage,
};

/// The order chosen, by name.
const SORT: &str = "sort";
/// The books opened, the last one first, a file name a line. (Once only the
/// last: the first line still is.)
const OPENED: &str = "recent";
/// When each book was first seen, a line each: a number, higher for later,
/// and the file name. There's no clock to date them by; books found together
/// have the same number.
const ADDED: &str = "added";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Sort {
    #[default]
    Title,
    Author,
    Opened,
    Added,
}

impl Sort {
    const ALL: [Sort; 4] = [Sort::Title, Sort::Author, Sort::Opened, Sort::Added];

    /// The name the UI scripts use.
    pub(super) fn name(self) -> &'static str {
        match self {
            Sort::Title => "title",
            Sort::Author => "author",
            Sort::Opened => "opened",
            Sort::Added => "added",
        }
    }

    pub(super) fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }
}

/// The shelf's order, and what it's made from.
#[derive(Default)]
pub(super) struct Shelf {
    pub(super) sort: Sort,
    /// The books (their numbers), in order.
    pub(super) order: Vec<usize>,
    /// Files opened, the last one first.
    pub(super) opened: Vec<String>,
    added: BTreeMap<String, u32>,
}

/// `title` to sort by: "The Time Machine" is under T for Time.
fn title_key(title: &str) -> String {
    let folded = fold(title);
    let t = folded.trim_start_matches(|c: char| !c.is_alphanumeric());
    let rest = ["the ", "a ", "an "].iter().find_map(|a| t.strip_prefix(a)).map(str::trim_start);
    rest.filter(|r| !r.is_empty()).unwrap_or(t).to_string()
}

/// `author` to sort by: the first one's last name, then all of it. "Jane
/// Austen" and "Austen, Jane" are both under Austen.
fn author_key(author: &str) -> String {
    let folded = fold(author);
    let first = folded.split([',', ';', '&']).next().unwrap_or("");
    format!("{} {folded}", first.split_whitespace().last().unwrap_or(""))
}

impl Shelf {
    pub(super) fn load<S: Storage>(storage: &mut S, books: &[BookInfo]) -> Self {
        let mut text = |key| storage.read_cache(key).map(|d| String::from_utf8_lossy(&d).into_owned()).unwrap_or_default();
        let here: BTreeSet<&str> = books.iter().map(|b| b.file.as_str()).collect();
        let added = text(ADDED);
        let added = added.lines().filter_map(|l| l.split_once(' ')).filter(|(_, f)| here.contains(f)).filter_map(|(n, f)| Some((f.to_string(), n.parse().ok()?)));
        Self {
            sort: Sort::from_name(text(SORT).trim()).unwrap_or_default(),
            order: Vec::new(),
            added: added.collect(),
            opened: text(OPENED).lines().filter(|f| here.contains(f)).map(String::from).collect(),
        }
    }

    fn arrange(&mut self, books: &[BookInfo]) {
        let opened: BTreeMap<&str, u32> = self.opened.iter().map(String::as_str).zip(0..).collect();
        let mut order: Vec<usize> = (0..books.len()).collect();
        order.sort_by_cached_key(|&i| {
            let b = &books[i];
            let (group, name) = match self.sort {
                Sort::Title => (0, String::new()),
                // Those without one last.
                Sort::Author => (b.author.is_none() as u32, b.author.as_deref().map(author_key).unwrap_or_default()),
                // Those never opened last.
                Sort::Opened => (opened.get(b.file.as_str()).copied().unwrap_or(u32::MAX), String::new()),
                Sort::Added => (u32::MAX - self.added.get(&b.file).copied().unwrap_or(0), String::new()),
            };
            (group, name, title_key(&b.title), i)
        });
        self.order = order;
    }
}

impl<S: Storage> App<S> {
    /// The books changed: note the new ones, forget those gone, and put the
    /// shelf in order.
    pub(super) fn arrange_shelf(&mut self) {
        let here: BTreeSet<&str> = self.books.iter().map(|b| b.file.as_str()).collect();
        let s = &mut self.shelf;
        let opened = s.opened.len();
        s.opened.retain(|f| here.contains(f.as_str()));
        if s.opened.len() != opened {
            self.storage.write_cache(OPENED, s.opened.join("\n").as_bytes());
        }
        let known = s.added.len();
        s.added.retain(|f, _| here.contains(f.as_str()));
        let gone = s.added.len() != known;
        let next = s.added.values().max().map_or(0, |n| n + 1);
        let new: Vec<String> = here.iter().filter(|f| !s.added.contains_key(**f)).map(|f| f.to_string()).collect();
        if gone || !new.is_empty() {
            s.added.extend(new.into_iter().map(|f| (f, next)));
            let mut out = String::new();
            for (f, n) in &s.added {
                let _ = writeln!(out, "{n} {f}");
            }
            self.storage.write_cache(ADDED, out.as_bytes());
        }
        s.arrange(&self.books);
    }

    /// `file` was opened: it's the last one now.
    pub(super) fn note_opened(&mut self, file: &str) {
        let s = &mut self.shelf;
        if s.opened.first().is_some_and(|f| f == file) {
            return;
        }
        s.opened.retain(|f| f != file);
        s.opened.insert(0, file.into());
        self.storage.write_cache(OPENED, s.opened.join("\n").as_bytes());
        if s.sort == Sort::Opened {
            s.arrange(&self.books);
        }
    }

    /// Show the shelf by `sort` from now on. False if it was already.
    pub(super) fn sort_by(&mut self, sort: Sort) -> bool {
        if self.shelf.sort == sort {
            return false;
        }
        self.shelf.sort = sort;
        self.storage.write_cache(SORT, sort.name().as_bytes());
        self.shelf.arrange(&self.books);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Screen,
        tests::{Mem, find_tap, fonts, screen_text, stamped, tap},
    };
    use super::*;
    use crate::input::Event;

    #[test]
    fn keys_skip_articles_and_find_last_names() {
        assert_eq!(title_key("The Time Machine"), "time machine");
        assert_eq!(title_key("“A Modest Proposal”"), "modest proposal”");
        assert_eq!(title_key("Émile"), "emile");
        assert_eq!((title_key("The"), title_key("A "), title_key("Animal")), ("the".into(), "a ".into(), "animal".into()));
        assert!(author_key("Jane Austen").starts_with("austen "));
        assert!(author_key("Austen, Jane").starts_with("austen "));
        assert!(author_key("Alexandre Dumas, Auguste Maquet").starts_with("dumas "));
        assert_eq!(author_key("Homer"), "homer homer");
    }

    /// Text books, titled by their file names.
    fn shelf_of(files: &[&str]) -> App<Mem> {
        App::new(stamped(files.iter().map(|f| (f.to_string(), b"words".to_vec())).collect()), fonts())
    }

    fn shown(a: &App<Mem>) -> Vec<&str> {
        a.shelf().into_iter().map(|i| a.books[i].file.as_str()).collect()
    }

    fn restart(a: &App<Mem>) -> App<Mem> {
        let mut m = stamped(a.storage.0.clone());
        m.1 = a.storage.1.clone();
        App::new(m, fonts())
    }

    #[test]
    fn sorts_the_shelf_four_ways() {
        let mut a = shelf_of(&["a.txt", "b.txt", "c.txt", "d.txt"]);
        for (b, (title, author)) in a.books.iter_mut().zip([("The Zoo", Some("Ann Young")), ("Moss", None), ("A Bee", Some("Zed Abbot")), ("Kites", Some("Bo Young"))]) {
            (b.title, b.author) = (title.into(), author.map(String::from));
        }
        a.arrange_shelf();
        assert_eq!(shown(&a), ["c.txt", "d.txt", "b.txt", "a.txt"], "by title at first");
        assert!(a.sort_by(Sort::Author) && !a.sort_by(Sort::Author));
        assert_eq!(shown(&a), ["c.txt", "a.txt", "d.txt", "b.txt"]);
        a.sort_by(Sort::Opened);
        assert_eq!(shown(&a), ["c.txt", "d.txt", "b.txt", "a.txt"], "none opened: by title");
        a.note_opened("b.txt");
        a.note_opened("a.txt");
        a.note_opened("b.txt");
        assert_eq!(shown(&a), ["b.txt", "a.txt", "c.txt", "d.txt"]);

        // Added: the latest first, together by title; still so after a
        // restart, with a book dropped on the card meanwhile.
        a.start_upload("e.txt", 3).unwrap();
        a.upload(b"new").unwrap();
        a.finish_upload().unwrap();
        a.sort_by(Sort::Added);
        assert_eq!(shown(&a)[0], "e.txt");
        a.storage.0.push(("f.txt".into(), b"later".to_vec()));
        let mut b = restart(&a);
        assert_eq!(b.shelf.sort, Sort::Added, "remembered");
        assert_eq!(shown(&b), ["f.txt", "e.txt", "a.txt", "b.txt", "c.txt", "d.txt"]);
        b.sort_by(Sort::Opened);
        assert_eq!(shown(&b)[..2], ["b.txt", "a.txt"], "remembered too");
        // A book deleted and sent again is new again.
        b.delete_book("b.txt").unwrap();
        assert_eq!(shown(&b)[0], "a.txt");
        b.sort_by(Sort::Added);
        b.start_upload("b.txt", 1).unwrap();
        b.upload(b"b").unwrap();
        b.finish_upload().unwrap();
        assert_eq!(shown(&b)[0], "b.txt");
    }

    /// Only the last book was kept once: that file still reads.
    #[test]
    fn reads_the_old_recent_file() {
        let a = shelf_of(&["a.txt", "b.txt"]);
        a.storage.1.borrow_mut().insert("recent".into(), b"b.txt".to_vec());
        assert_eq!(restart(&a).shelf.opened, ["b.txt"]);
    }

    #[test]
    fn the_library_offers_the_orders() {
        let files: Vec<String> = (0..12).map(|i| format!("{i:02}.txt")).collect();
        let mut a = shelf_of(&files.iter().map(String::as_str).collect::<Vec<_>>());
        a.note_opened("11.txt");
        a.handle(Event::Next);
        assert!(find_tap(&a.current_tree().unwrap(), "sort:title").is_none());
        tap(&mut a, "sort");
        let tree = a.current_tree().unwrap();
        assert!(find_tap(&tree, "tab:reading").is_none() && screen_text(&tree).contains("Author"));
        // Back only puts the choices away.
        assert!(a.handle(Event::Home).is_some());
        assert!(find_tap(&a.current_tree().unwrap(), "tab:reading").is_some());
        tap(&mut a, "sort");
        assert!(tap(&mut a, "sort:opened").is_some());
        assert!(matches!(a.screen, Screen::Library { anchor: 11 }), "from the first page");
        assert!(find_tap(&a.current_tree().unwrap(), "tab:reading").is_some(), "chosen: the tabs again");
        // A tap on nothing puts them away as well.
        tap(&mut a, "sort");
        assert!(a.handle(Event::Tap { x: 2, y: 798 }).is_some() && !a.sorting);
        // One book needs no order.
        assert!(find_tap(&shelf_of(&["a.txt"]).current_tree().unwrap(), "sort").is_none());
    }
}
