//! What the library shows for each book: title, author, chapter count and
//! cover, read from EPUB metadata (or the file name for plain text).
//!
//! Covers are cached already dithered, at both image depths, so drawing
//! them is a copy. A book's `.meta` file holds its thumbnail, and only the
//! depth images are drawn in stays in memory: about 0.8 KB a book in black
//! and white, 1.6 KB in grayscale. The large cover (11 or 22 KB) has a
//! `.cover` file of its own, read by [`cover`] when the detail page opens.

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

use crate::{
    cache::{self, Reader, Writer},
    image::{Bitmap, Depth, Gray},
    storage::{Source, Storage},
};

/// Cover size on the detail screen, and in the library list.
pub const COVER_BOX: (u32, u32) = (240, 360);
pub const THUMB_BOX: (u32, u32) = (68, 96);

/// Record kinds. `IKMD` (version 1 of the metadata, with 8-bit covers) is
/// no longer read: its books are read again, once.
const META: &[u8; 4] = b"IKM2";
const COVER: &[u8; 4] = b"IKCV";

/// Was `b` made for a `bx` box (fits, and fills it one way)? Cached images
/// from before a box size changed aren't, and get made again.
fn made_for(b: &Option<Bitmap>, bx: (u32, u32)) -> bool {
    b.as_ref().is_none_or(|b| b.width <= bx.0 && b.height <= bx.1 && (b.width == bx.0 || b.height == bx.1))
}

/// An image dithered at both depths, black and white first.
type Both = [Bitmap; 2];

fn both(g: &Gray) -> Both {
    [g.dither(Depth::Bw), g.dither(Depth::Gray)]
}

fn pick([bw, gray]: Both, depth: Depth) -> Bitmap {
    match depth {
        Depth::Bw => bw,
        Depth::Gray => gray,
    }
}

/// Two cached bitmaps, black and white then grayscale: the one for `depth`,
/// if both are there and made for `bx`.
fn read_both(r: &mut Reader<'_>, bx: (u32, u32), depth: Depth) -> Option<Option<Bitmap>> {
    let (bw, gray) = (r.opt_bitmap()?, r.opt_bitmap()?);
    if bw.is_some() != gray.is_some() || !made_for(&bw, bx) || !made_for(&gray, bx) {
        return None;
    }
    Some(match depth {
        Depth::Bw => bw,
        Depth::Gray => gray,
    })
}

fn write_both(w: &mut Writer, b: Option<&Both>) {
    w.opt_bitmap(b.map(|[bw, _]| bw));
    w.opt_bitmap(b.map(|[_, gray]| gray));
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
    /// The library list's cover, dithered at the depth images are drawn
    /// in. A book has a large cover ([`cover`]) only if it has this.
    pub thumb: Option<Bitmap>,
    /// Why the book couldn't be read, if it couldn't.
    pub problem: Option<String>,
}

fn stem(file: &str) -> &str {
    file.rsplit_once('.').map_or(file, |(s, _)| s)
}

/// Every book on the card, with thumbnails dithered at `depth`.
pub fn scan<S: Storage>(storage: &mut S, depth: Depth) -> Vec<BookInfo> {
    storage.list_books().into_iter().map(|file| info(storage, file, depth)).collect()
}

/// Swap every book's thumbnail for the one at `depth` (the Images setting
/// changed). Reads the `.meta` files again, not the books.
pub fn set_depth<S: Storage>(storage: &mut S, books: &mut [BookInfo], depth: Depth) {
    for b in books.iter_mut().filter(|b| b.thumb.is_some()) {
        b.thumb = info(storage, b.file.clone(), depth).thumb;
    }
}

/// Book info from the cache if it's current, else read from the book (and
/// cached, with its large cover).
pub fn info<S: Storage>(storage: &mut S, file: String, depth: Depth) -> BookInfo {
    let stamp = storage.stamp(&file);
    let key = cache::key(&file, "meta");
    if let Some(stamp) = stamp
        && let Some(data) = storage.read_cache(&key)
        && let Some(b) = decode(&data, stamp, &file, depth)
    {
        return b;
    }
    let (mut b, covers) = read_info(storage, file);
    if let Some(stamp) = stamp
        && b.kind == Kind::Epub
    {
        storage.write_cache(&key, &encode(&b, covers.as_ref().map(|(thumb, _)| thumb), stamp));
        if let Some((_, large)) = &covers {
            storage.write_cache(&cache::key(&b.file, "cover"), &encode_cover(large, stamp));
        }
    }
    b.thumb = covers.map(|(thumb, _)| pick(thumb, depth));
    b
}

/// The book's large cover at `depth`, for the detail page: from its
/// `.cover` file, or decoded from the book again (and cached) if that's
/// missing or out of date. Only books with a thumbnail have one.
pub fn cover<S: Storage>(storage: &mut S, b: &BookInfo, depth: Depth) -> Option<Bitmap> {
    b.thumb.as_ref()?;
    let stamp = storage.stamp(&b.file);
    let key = cache::key(&b.file, "cover");
    if let Some(stamp) = stamp
        && let Some(data) = storage.read_cache(&key)
        && let Some(c) = decode_cover(&data, stamp, depth)
    {
        return Some(c);
    }
    let src = storage.open(&b.file)?;
    let mut book = inkfall_epub::Book::open(src).ok()?;
    let large = both(&book_cover(&mut book)?);
    if let Some(stamp) = stamp {
        storage.write_cache(&key, &encode_cover(&large, stamp));
    }
    Some(pick(large, depth))
}

fn encode(b: &BookInfo, thumb: Option<&Both>, stamp: u64) -> Vec<u8> {
    let mut w = Writer::new(META, stamp);
    w.str(&b.title);
    w.opt_str(b.author.as_deref());
    w.u32(b.chapters as u32);
    w.opt_str(b.description.as_deref());
    w.opt_str(b.problem.as_deref());
    write_both(&mut w, thumb);
    w.0
}

fn decode(data: &[u8], stamp: u64, file: &str, depth: Depth) -> Option<BookInfo> {
    let mut r = Reader::new(data, META, stamp)?;
    let b = BookInfo {
        file: file.to_string(),
        kind: Kind::Epub,
        title: r.str()?,
        author: r.opt_str()?,
        chapters: r.u32()? as usize,
        description: r.opt_str()?,
        problem: r.opt_str()?,
        thumb: read_both(&mut r, THUMB_BOX, depth)?,
    };
    r.done().then_some(b)
}

fn encode_cover(large: &Both, stamp: u64) -> Vec<u8> {
    let mut w = Writer::new(COVER, stamp);
    write_both(&mut w, Some(large));
    w.0
}

fn decode_cover(data: &[u8], stamp: u64, depth: Depth) -> Option<Bitmap> {
    let mut r = Reader::new(data, COVER, stamp)?;
    let c = read_both(&mut r, COVER_BOX, depth)??;
    r.done().then_some(c)
}

/// The book's cover image shrunk (while decoding: never held full size) to
/// fit the detail page.
fn book_cover<F: Source>(book: &mut inkfall_epub::Book<F>) -> Option<Gray> {
    let (bytes, media) = book.cover().ok()??;
    if !matches!(media.as_str(), "image/jpeg" | "image/png" | "image/svg+xml") {
        return None;
    }
    Gray::decode_fit(&bytes, COVER_BOX.0, COVER_BOX.1)
}

/// The book's info, and its cover dithered at both depths (thumbnail, large).
fn read_info<S: Storage>(storage: &mut S, file: String) -> (BookInfo, Option<(Both, Both)>) {
    let mut b = BookInfo {
        title: stem(&file).to_string(),
        kind: if file.to_ascii_lowercase().ends_with(".epub") { Kind::Epub } else { Kind::Text },
        file,
        author: None,
        chapters: 0,
        description: None,
        thumb: None,
        problem: None,
    };
    if b.kind == Kind::Text {
        return (b, None);
    }
    let Some(src) = storage.open(&b.file) else {
        b.problem = Some("Can't open file".into());
        return (b, None);
    };
    let mut book = match inkfall_epub::Book::open(src) {
        Ok(book) => book,
        Err(e) => {
            b.problem = Some(format!("Not a readable EPUB ({e:?})"));
            return (b, None);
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
    // The thumbnail is made from the large cover, as it's drawn.
    let covers = book_cover(&mut book).map(|large| (both(&large.fit(THUMB_BOX.0, THUMB_BOX.1)), both(&large)));
    (b, covers)
}
