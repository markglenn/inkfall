//! What the library shows for each book: title, author, chapter count and
//! cover, read from EPUB metadata (or the file name for plain text).

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

use crate::{
    cache::{self, Reader, Writer},
    image::Gray,
    storage::Storage,
};

/// Cover size on the detail screen, and in the library list.
pub const COVER_BOX: (u32, u32) = (240, 360);
pub const THUMB_BOX: (u32, u32) = (68, 96);

/// Was `g` made for a `bx` box (fits, and fills it one way)? Cached images
/// from before a box size changed aren't, and get made again.
fn made_for(g: &Option<Gray>, bx: (u32, u32)) -> bool {
    g.as_ref().is_none_or(|g| g.width <= bx.0 && g.height <= bx.1 && (g.width == bx.0 || g.height == bx.1))
}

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

/// Book info from the cache if it's current, else read from the book (and cached).
pub fn info<S: Storage>(storage: &mut S, file: String) -> BookInfo {
    let stamp = storage.stamp(&file);
    let key = cache::key(&file, "meta");
    if let Some(stamp) = stamp
        && let Some(data) = storage.read_cache(&key)
        && let Some(b) = decode(&data, stamp, &file)
    {
        return b;
    }
    let b = read_info(storage, file);
    if let Some(stamp) = stamp
        && b.kind == Kind::Epub
    {
        storage.write_cache(&key, &encode(&b, stamp));
    }
    b
}

fn encode(b: &BookInfo, stamp: u64) -> alloc::vec::Vec<u8> {
    let mut w = Writer::new(b"IKMD", stamp);
    w.str(&b.title);
    w.opt_str(b.author.as_deref());
    w.u32(b.chapters as u32);
    w.opt_str(b.description.as_deref());
    w.opt_str(b.problem.as_deref());
    w.opt_gray(b.cover.as_ref());
    w.opt_gray(b.thumb.as_ref());
    w.0
}

fn decode(data: &[u8], stamp: u64, file: &str) -> Option<BookInfo> {
    let mut r = Reader::new(data, b"IKMD", stamp)?;
    Some(BookInfo {
        file: file.to_string(),
        kind: Kind::Epub,
        title: r.str()?,
        author: r.opt_str()?,
        chapters: r.u32()? as usize,
        description: r.opt_str()?,
        problem: r.opt_str()?,
        cover: r.opt_gray()?,
        thumb: r.opt_gray()?,
    })
    .filter(|b| made_for(&b.cover, COVER_BOX) && made_for(&b.thumb, THUMB_BOX))
}

fn read_info<S: Storage>(storage: &mut S, file: String) -> BookInfo {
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
    if let Ok(Some((bytes, media))) = book.cover()
        && matches!(media.as_str(), "image/jpeg" | "image/png" | "image/svg+xml")
        && let Some(cover) = Gray::decode_fit(&bytes, COVER_BOX.0, COVER_BOX.1)
    {
        // The cover is shrunk while decoding (never held full size), and the
        // thumbnail from it.
        b.thumb = Some(cover.fit(THUMB_BOX.0, THUMB_BOX.1));
        b.cover = Some(cover);
    }
    b
}
