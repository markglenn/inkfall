//! What the requests do, once parsed.

use alloc::{borrow::Cow, format, string::String, vec::Vec};

use inkfall_core::{
    app::{App, BooksError},
    display::RefreshMode,
    library::{BookInfo, Kind},
    storage::Storage,
};
use serde::Serialize;

use crate::png_out::png;

/// Shown until the real page (Svelte, docs/plan.md step 15) is built.
const PAGE: &str = include_str!("index.html");

/// `GET /api/books`.
#[derive(Serialize)]
pub struct Library<'a> {
    /// Bytes free on the card, if known.
    pub free: Option<u64>,
    /// By file name.
    pub books: Vec<Book<'a>>,
}

#[derive(Serialize)]
pub struct Book<'a> {
    /// Its file on the card: what the other requests call it by.
    pub file: &'a str,
    pub title: &'a str,
    pub author: Option<&'a str>,
    /// `epub` or `text`.
    pub kind: &'static str,
    pub chapters: usize,
    /// How far it's been read, once opened.
    pub percent: Option<u8>,
    pub favorite: bool,
    /// Being read now: it can't be replaced or deleted.
    pub reading: bool,
    /// Where its cover is, if it has one; another address when the book
    /// changes, so browsers can keep it.
    pub cover: Option<String>,
    /// Why it can't be read, if it can't.
    pub problem: Option<&'a str>,
}

pub struct Reply {
    pub status: &'static str,
    pub kind: &'static str,
    pub body: Cow<'static, [u8]>,
    /// The browser may keep it for good.
    pub keep: bool,
}

impl Reply {
    pub fn error(status: &'static str, error: &str) -> Self {
        Self { status, kind: "application/json", body: format!("{{\"error\":\"{error}\"}}").into_bytes().into(), keep: false }
    }

    fn json(status: &'static str, v: &impl Serialize) -> Self {
        match serde_json::to_vec(v) {
            Ok(body) => Self { status, kind: "application/json", body: body.into(), keep: false },
            Err(_) => Self::error("500 Internal Server Error", "internal"),
        }
    }

    pub fn not_found() -> Self {
        Self::error("404 Not Found", "missing")
    }
}

pub fn error_reply(e: BooksError) -> Reply {
    let (status, error) = match e {
        BooksError::Name => ("400 Bad Request", "name"),
        BooksError::Size => ("400 Bad Request", "size"),
        BooksError::Missing => ("404 Not Found", "missing"),
        BooksError::Busy => ("409 Conflict", "busy"),
        BooksError::Reading => ("409 Conflict", "reading"),
        BooksError::Card => ("500 Internal Server Error", "card"),
        BooksError::Full => ("507 Insufficient Storage", "full"),
    };
    Reply::error(status, error)
}

/// Where a request goes.
pub enum Route {
    Page,
    Books,
    Book(String),
    Cover(String),
    Unknown,
}

impl Route {
    pub fn of(path: &str) -> Self {
        if path == "/" || path == "/index.html" {
            return Self::Page;
        }
        let Some(rest) = path.strip_prefix("/api/books") else { return Self::Unknown };
        // Split before decoding: an encoded slash isn't a separator.
        let mut parts = rest.split('/').skip(1);
        match (rest, parts.next().map(decode), parts.next(), parts.next()) {
            ("", ..) => Self::Books,
            (_, Some(Some(file)), None, _) => Self::Book(file),
            (_, Some(Some(file)), Some("cover"), None) => Self::Cover(file),
            _ => Self::Unknown,
        }
    }
}

/// Undo percent-encoding; `None` if it's broken or not UTF-8.
fn decode(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => {
                let mut hex = || (bytes.next()? as char).to_digit(16);
                (hex()? * 16 + hex()?) as u8
            }
            b => b,
        });
    }
    String::from_utf8(out).ok()
}

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out += &format!("%{b:02X}"),
        }
    }
    out
}

fn version(b: &BookInfo) -> String {
    format!("{:x}", b.stamp.unwrap_or(0))
}

fn describe<'a, S: Storage>(app: &'a App<S>, b: &'a BookInfo) -> Book<'a> {
    Book {
        file: &b.file,
        title: &b.title,
        author: b.author.as_deref(),
        kind: if b.kind == Kind::Epub { "epub" } else { "text" },
        chapters: b.chapters,
        percent: app.percent_read(&b.file),
        favorite: app.is_favorite(&b.file),
        reading: app.is_reading(&b.file),
        cover: b.thumb.is_some().then(|| format!("/api/books/{}/cover?v={}", encode(&b.file), version(b))),
        problem: b.problem.as_deref(),
    }
}

/// Answer a `GET`.
pub fn get<S: Storage>(app: &mut App<S>, route: Route, query: &str) -> Reply {
    match route {
        Route::Page => Reply { status: "200 OK", kind: "text/html; charset=utf-8", body: PAGE.as_bytes().into(), keep: false },
        Route::Books => {
            let free = app.free_space();
            let app = &*app;
            Reply::json("200 OK", &Library { free, books: app.books().iter().map(|b| describe(app, b)).collect() })
        }
        Route::Book(file) => match app.books().iter().find(|b| b.file == file) {
            Some(b) => Reply::json("200 OK", &describe(app, b)),
            None => Reply::not_found(),
        },
        Route::Cover(file) => {
            let keep = app.books().iter().find(|b| b.file == file).is_some_and(|b| query.strip_prefix("v=") == Some(&version(b)));
            match app.cover(&file) {
                Some(c) => Reply { status: "200 OK", kind: "image/png", body: png(&c).into(), keep },
                None => Reply::not_found(),
            }
        }
        Route::Unknown => Reply::not_found(),
    }
}

pub fn delete<S: Storage>(app: &mut App<S>, file: &str) -> (Reply, Option<RefreshMode>) {
    match app.delete_book(file) {
        Ok(refresh) => (Reply { status: "204 No Content", kind: "", body: Cow::Borrowed(&[]), keep: false }, refresh),
        Err(e) => (error_reply(e), None),
    }
}

/// The book sent has all arrived: `new` if it didn't replace one.
pub fn received<S: Storage>(app: &mut App<S>, name: &str, new: bool) -> (Reply, Option<RefreshMode>) {
    match app.finish_upload() {
        Ok(refresh) => {
            let status = if new { "201 Created" } else { "200 OK" };
            let reply = app.find_book(name).map_or_else(Reply::not_found, |b| Reply::json(status, &describe(app, b)));
            (reply, refresh)
        }
        Err(e) => (error_reply(e), None),
    }
}
