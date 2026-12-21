//! What the requests do, once parsed.

use alloc::{borrow::Cow, format, string::String, vec::Vec};

use inkfall_core::{
    app::{App, BooksError},
    display::RefreshMode,
    library::{BookInfo, Kind},
    storage::Storage,
};
use serde::{Deserialize, Serialize};

use crate::{
    access::{Access, Refused},
    png_out::png,
};

/// The page's files, as `npm run build` in `ui/` leaves them: compressed.
pub const PAGE: &[u8] = include_bytes!("../dist/index.html.gz");
pub const SCRIPT: &[u8] = include_bytes!("../dist/app.js.gz");
pub const STYLE: &[u8] = include_bytes!("../dist/app.css.gz");

/// `GET /api/books`.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, export_to = "../ui/src/bindings/"))]
pub struct Library<'a> {
    /// Bytes free on the card, if known.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub free: Option<u64>,
    /// By file name.
    pub books: Vec<Book<'a>>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, export_to = "../ui/src/bindings/"))]
pub struct Book<'a> {
    /// Its file on the card: what the other requests call it by.
    pub file: &'a str,
    pub title: &'a str,
    pub author: Option<&'a str>,
    #[cfg_attr(test, ts(type = "'epub' | 'text'"))]
    pub kind: &'static str,
    #[cfg_attr(test, ts(type = "number"))]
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

/// `POST /api/session`.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, export_to = "../ui/src/bindings/"))]
pub struct SignIn {
    /// The six digits the reader shows.
    pub code: String,
}

/// What comes with every status of 400 and up.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, export_to = "../ui/src/bindings/"))]
pub struct ApiError {
    pub error: ErrorCode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, export_to = "../ui/src/bindings/"))]
pub enum ErrorCode {
    /// Not a name for a book on the card.
    Name,
    /// More or less arrived than was announced.
    Size,
    /// No such book.
    Missing,
    /// Another book is being received.
    Busy,
    /// It's the book being read.
    Reading,
    /// The card couldn't be written.
    Card,
    /// There isn't room on the card.
    Full,
    /// Sign in first.
    SignIn,
    /// Not the code the reader shows.
    Code,
    /// Too many wrong codes: try again in half a minute.
    Wait,
    /// The request made no sense, or came from another site's page.
    Request,
}

pub struct Reply {
    pub status: u16,
    /// The body's type; empty for none.
    pub kind: &'static str,
    pub body: Cow<'static, [u8]>,
    pub gzip: bool,
    /// The browser may keep it for good.
    pub keep: bool,
    pub cookie: Option<String>,
}

impl Reply {
    pub fn new(status: u16, kind: &'static str, body: impl Into<Cow<'static, [u8]>>) -> Self {
        Self { status, kind, body: body.into(), gzip: false, keep: false, cookie: None }
    }

    fn json(status: u16, v: &impl Serialize) -> Self {
        // Only strings and numbers: it can't fail.
        Self::new(status, "application/json", serde_json::to_vec(v).unwrap_or_default())
    }

    pub fn error(status: u16, error: ErrorCode) -> Self {
        Self::json(status, &ApiError { error })
    }

    pub fn not_found() -> Self {
        Self::error(404, ErrorCode::Missing)
    }

    fn no_content() -> Self {
        Self::new(204, "", &[][..])
    }
}

pub fn error_reply(e: BooksError) -> Reply {
    let (status, error) = match e {
        BooksError::Name => (400, ErrorCode::Name),
        BooksError::Size => (400, ErrorCode::Size),
        BooksError::Missing => (404, ErrorCode::Missing),
        BooksError::Busy => (409, ErrorCode::Busy),
        BooksError::Reading => (409, ErrorCode::Reading),
        BooksError::Card => (500, ErrorCode::Card),
        BooksError::Full => (507, ErrorCode::Full),
    };
    Reply::error(status, error)
}

/// A body sent to `/api/session`: the cookie, if the code is right.
pub fn sign_in(access: &mut Access, body: &[u8]) -> Reply {
    let Ok(s) = serde_json::from_slice::<SignIn>(body) else {
        return Reply::error(400, ErrorCode::Request);
    };
    match access.sign_in(&s.code) {
        Ok(()) => Reply { cookie: Some(access.cookie()), ..Reply::no_content() },
        Err(Refused::Wrong) => Reply::error(401, ErrorCode::Code),
        Err(Refused::Wait) => Reply::error(429, ErrorCode::Wait),
    }
}

/// What the server has the app do.
pub enum Ask {
    Books,
    Book(String),
    /// `version`: the one the browser asked for.
    Cover { file: String, version: String },
    Delete(String),
    /// A book is about to come: then its pieces, then `Finish` (or, any
    /// time, `Cancel`).
    Start { name: String, size: u64 },
    Piece(Vec<u8>),
    /// `new`: it doesn't replace one (what `Start` answered).
    Finish { name: String, new: bool },
    Cancel,
}

pub enum Answer {
    Reply(Reply),
    /// Send the book, or more of it.
    Go { new: bool },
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

/// Do what the server asks. Returns the answer, and the refresh to perform
/// if what's on the reader's screen changed.
pub fn answer<S: Storage>(app: &mut App<S>, ask: Ask) -> (Answer, Option<RefreshMode>) {
    let mut refresh = None;
    let reply = match ask {
        Ask::Books => {
            let free = app.free_space();
            let app = &*app;
            Reply::json(200, &Library { free, books: app.books().iter().map(|b| describe(app, b)).collect() })
        }
        Ask::Book(file) => match app.books().iter().find(|b| b.file == file) {
            Some(b) => Reply::json(200, &describe(app, b)),
            None => Reply::not_found(),
        },
        Ask::Cover { file, version: v } => {
            let keep = app.books().iter().find(|b| b.file == file).is_some_and(|b| v == version(b));
            match app.cover(&file) {
                Some(c) => Reply { keep, ..Reply::new(200, "image/png", png(&c)) },
                None => Reply::not_found(),
            }
        }
        Ask::Delete(file) => match app.delete_book(&file) {
            Ok(r) => {
                refresh = r;
                Reply::no_content()
            }
            Err(e) => error_reply(e),
        },
        Ask::Start { name, size } => {
            let new = app.find_book(&name).is_none();
            match app.start_upload(&name, size) {
                Ok(()) => return (Answer::Go { new }, None),
                Err(e) => error_reply(e),
            }
        }
        Ask::Piece(data) => match app.upload(&data) {
            Ok(()) => return (Answer::Go { new: false }, None),
            Err(e) => error_reply(e),
        },
        Ask::Finish { name, new } => match app.finish_upload() {
            Ok(r) => {
                refresh = r;
                let status = if new { 201 } else { 200 };
                app.find_book(&name).map_or_else(Reply::not_found, |b| Reply::json(status, &describe(app, b)))
            }
            Err(e) => error_reply(e),
        },
        Ask::Cancel => {
            app.cancel_upload();
            Reply::no_content()
        }
    };
    (Answer::Reply(reply), refresh)
}
