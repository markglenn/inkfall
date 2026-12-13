//! What the library shows for each book: title, author, chapter count and
//! cover, read from EPUB metadata (or the file name for plain text).

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

use crate::{image::Gray, storage::Storage};

/// Cover size on the detail screen, and in the library list.
pub const COVER_BOX: (u32, u32) = (240, 360);
pub const THUMB_BOX: (u32, u32) = (60, 88);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Epub,
}

pub struct BookInfo {
    pub file: String,
    pub kind: Kind,
    pub title: String,
    pub author: Option<String>,
    pub chapters: usize,
    pub description: Option<String>,
    pub cover: Option<Gray>,
    pub thumb: Option<Gray>,
    /// Why the book couldn't be read, if it couldn't.
    pub problem: Option<String>,
}

fn stem(file: &str) -> &str {
    file.rsplit_once('.').map_or(file, |(s, _)| s)
}

pub fn scan<S: Storage>(storage: &mut S) -> Vec<BookInfo> {
    storage.list_books().into_iter().map(|file| info(storage, file)).collect()
}

pub fn info<S: Storage>(storage: &mut S, file: String) -> BookInfo {
    let mut b = BookInfo {
        title: stem(&file).to_string(),
        kind: if file.to_ascii_lowercase().ends_with(".epub") { Kind::Epub } else { Kind::Text },
        file,
        author: None,
        chapters: 0,
        description: None,
        cover: None,
        thumb: None,
        problem: None,
    };
    if b.kind == Kind::Text {
        return b;
    }
    let Some(src) = storage.open(&b.file) else {
        b.problem = Some("Can't open file".into());
        return b;
    };
    let mut book = match inkfall_epub::Book::open(src) {
        Ok(book) => book,
        Err(e) => {
            b.problem = Some(format!("Not a readable EPUB ({e:?})"));
            return b;
        }
    };
    let p = &book.package;
    if let Some(t) = &p.title {
        b.title = t.clone();
    }
    if !p.authors.is_empty() {
        b.author = Some(p.authors.join(", "));
    }
    b.description = p.description.clone();
    // Count top-level entries: nested sub-sections would inflate "chapters".
    b.chapters = book.toc.iter().filter(|t| t.depth == 0).count();
    if let Ok(Some((bytes, media))) = book.cover() {
        // PNG covers come later; JPEG is what nearly every EPUB uses.
        if media == "image/jpeg"
            && let Some(full) = Gray::from_jpeg(&bytes)
        {
            b.cover = Some(full.fit(COVER_BOX.0, COVER_BOX.1));
            b.thumb = Some(full.fit(THUMB_BOX.0, THUMB_BOX.1));
        }
    }
    b
}
