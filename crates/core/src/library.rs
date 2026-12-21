//! What the library shows for each book: title, author, chapter count and
//! cover, read from EPUB metadata (or the file name for plain text).
//!
//! Covers are cached already dithered, so drawing them is a copy. They're
//! always in the panel's four grays, whatever the Images setting (the
//! library and the detail page are drawn with grayscale refreshes), with
//! their levels stretched and their edges sharpened ([`Gray::enhanced`]) so
//! they read well small. A book's `.meta` file holds its thumbnail, which
//! stays in memory: about 5.4 KB a book. The large cover (22 KB) has a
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

/// Cover size on the detail screen, and on the library's shelf.
pub const COVER_BOX: (u32, u32) = (240, 360);
pub const THUMB_BOX: (u32, u32) = (120, 180);

/// Record kinds. Earlier ones are no longer read, and their books are read
/// again, once: `IKMD` (8-bit covers), `IKM2` and `IKCV` (covers at both
/// depths, not enhanced), `IKM3` (descriptions with HTML tags in them).
const META: &[u8; 4] = b"IKM4";
const COVER: &[u8; 4] = b"IKC2";

/// Was `b` made for a `bx` box (fits, and fills it one way)? Cached images
/// from before a box size changed aren't, and get made again.
fn made_for(b: &Option<Bitmap>, bx: (u32, u32)) -> bool {
    b.as_ref().is_none_or(|b| b.width <= bx.0 && b.height <= bx.1 && (b.width == bx.0 || b.height == bx.1))
}

/// A cover as it's cached and drawn: enhanced, in four grays.
fn prepare(g: &Gray) -> Bitmap {
    g.enhanced().dither(Depth::Gray)
}

/// A cached cover, if there is one, made for `bx`.
fn read_cover(r: &mut Reader<'_>, bx: (u32, u32)) -> Option<Option<Bitmap>> {
    let b = r.opt_bitmap()?;
    made_for(&b, bx).then_some(b)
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
    /// The shelf's cover, ready to draw. A book has a large cover
    /// ([`cover`]) only if it has this.
    pub thumb: Option<Bitmap>,
    /// The file's stamp when this was read (see [`Storage::stamp`]).
    pub stamp: Option<u64>,
    /// Why the book couldn't be read, if it couldn't.
    pub problem: Option<String>,
}

fn stem(file: &str) -> &str {
    file.rsplit_once('.').map_or(file, |(s, _)| s)
}

/// Every book on the card, with its thumbnail.
pub fn scan<S: Storage>(storage: &mut S) -> Vec<BookInfo> {
    storage.list_books().into_iter().map(|file| info(storage, file)).collect()
}

/// Book info from the cache if it's current, else read from the book (and
/// cached, with its large cover).
pub fn info<S: Storage>(storage: &mut S, file: String) -> BookInfo {
    let stamp = storage.stamp(&file);
    let key = cache::key(&file, "meta");
    if let Some(stamp) = stamp
        && let Some(data) = storage.read_cache(&key)
        && let Some(b) = decode(&data, stamp, &file)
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
    b.thumb = covers.map(|(thumb, _)| thumb);
    b.stamp = stamp;
    b
}

/// The book's large cover, for the detail page: from its
/// `.cover` file, or decoded from the book again (and cached) if that's
/// missing or out of date. Only books with a thumbnail have one.
pub fn cover<S: Storage>(storage: &mut S, b: &BookInfo) -> Option<Bitmap> {
    b.thumb.as_ref()?;
    let stamp = storage.stamp(&b.file);
    let key = cache::key(&b.file, "cover");
    if let Some(stamp) = stamp
        && let Some(data) = storage.read_cache(&key)
        && let Some(c) = decode_cover(&data, stamp)
    {
        return Some(c);
    }
    let src = storage.open(&b.file)?;
    let mut book = inkfall_epub::Book::open(src).ok()?;
    let large = prepare(&book_cover(&mut book)?);
    if let Some(stamp) = stamp {
        storage.write_cache(&key, &encode_cover(&large, stamp));
    }
    Some(large)
}

fn encode(b: &BookInfo, thumb: Option<&Bitmap>, stamp: u64) -> Vec<u8> {
    let mut w = Writer::new(META, stamp);
    w.str(&b.title);
    w.opt_str(b.author.as_deref());
    w.u32(b.chapters as u32);
    w.opt_str(b.description.as_deref());
    w.opt_str(b.problem.as_deref());
    w.opt_bitmap(thumb);
    w.0
}

fn decode(data: &[u8], stamp: u64, file: &str) -> Option<BookInfo> {
    let mut r = Reader::new(data, META, stamp)?;
    let b = BookInfo {
        file: file.to_string(),
        kind: Kind::Epub,
        title: r.str()?,
        author: r.opt_str()?,
        chapters: r.u32()? as usize,
        description: r.opt_str()?,
        stamp: Some(stamp),
        problem: r.opt_str()?,
        thumb: read_cover(&mut r, THUMB_BOX)?,
    };
    r.done().then_some(b)
}

fn encode_cover(large: &Bitmap, stamp: u64) -> Vec<u8> {
    let mut w = Writer::new(COVER, stamp);
    w.opt_bitmap(Some(large));
    w.0
}

fn decode_cover(data: &[u8], stamp: u64) -> Option<Bitmap> {
    let mut r = Reader::new(data, COVER, stamp)?;
    let c = read_cover(&mut r, COVER_BOX)??;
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

/// The book's info, and its cover ready to draw (thumbnail, large).
fn read_info<S: Storage>(storage: &mut S, file: String) -> (BookInfo, Option<(Bitmap, Bitmap)>) {
    let mut b = BookInfo {
        title: stem(&file).to_string(),
        kind: if file.to_ascii_lowercase().ends_with(".epub") { Kind::Epub } else { Kind::Text },
        file,
        author: None,
        chapters: 0,
        description: None,
        thumb: None,
        stamp: None,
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
    // The thumbnail is shrunk from the large cover, then each is enhanced
    // at the size it's drawn.
    let covers = book_cover(&mut book).map(|large| (prepare(&large.fit(THUMB_BOX.0, THUMB_BOX.1)), prepare(&large)));
    (b, covers)
}
