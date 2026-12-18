//! Small binary records for the files in `.inkfall/`: book metadata with
//! thumbnails, and large covers (so the library starts without decoding
//! JPEGs), page counts per
//! document (so page numbers are exact without laying out the whole book),
//! and where each book was left.
//!
//! Every record starts with a magic number, a format version and the stamp of
//! the book file it came from; anything that doesn't match is ignored and
//! rebuilt. Saved state (not rebuildable) has its own version and no stamp,
//! so neither a cache format change nor a re-copied book loses it.

use alloc::{string::String, vec::Vec};

use crate::{
    image::Bitmap,
    reader::{PageCounts, PageHint},
};

/// Bump when any cache record's layout changes.
const VERSION: u16 = 1;
/// Bump when a saved-state record's layout changes (and read the old one:
/// [`Reader::state`] takes every version up to this, and says which).
/// 2: positions in a book have the byte in their block where the page starts.
pub const STATE_VERSION: u16 = 2;

#[derive(Default)]
pub struct Writer(pub Vec<u8>);

impl Writer {
    pub fn new(magic: &[u8; 4], stamp: u64) -> Self {
        Self::with_version(magic, VERSION, stamp)
    }
    /// A saved-state record: its own version, no book stamp.
    pub fn state(magic: &[u8; 4]) -> Self {
        Self::with_version(magic, STATE_VERSION, 0)
    }
    fn with_version(magic: &[u8; 4], version: u16, stamp: u64) -> Self {
        let mut w = Writer(Vec::new());
        w.0.extend_from_slice(magic);
        w.u16(version);
        w.u64(stamp);
        w
    }
    pub fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    pub fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    pub fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    pub fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    pub fn opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(s) => {
                self.0.push(1);
                self.str(s);
            }
            None => self.0.push(0),
        }
    }
    pub fn opt_bitmap(&mut self, b: Option<&Bitmap>) {
        match b {
            Some(b) => {
                self.0.push(1);
                self.u32(b.width);
                self.u32(b.height);
                let (ink, gray) = b.planes();
                self.bytes(ink);
                self.bytes(gray);
            }
            None => self.0.push(0),
        }
    }
}

pub struct Reader<'a>(&'a [u8], u16);

impl<'a> Reader<'a> {
    /// Check the header; `None` if it's another kind of record, an old
    /// version, or from a different file.
    pub fn new(data: &'a [u8], magic: &[u8; 4], stamp: u64) -> Option<Self> {
        let mut r = Reader(data.strip_prefix(magic.as_slice())?, VERSION);
        (r.u16()? == VERSION && r.u64()? == stamp).then_some(r)
    }
    /// A saved-state record written by [`Writer::state`], this version or
    /// an older one ([`version`](Self::version)).
    pub fn state(data: &'a [u8], magic: &[u8; 4]) -> Option<Self> {
        let mut r = Reader(data.strip_prefix(magic.as_slice())?, 0);
        r.1 = r.u16()?;
        ((1..=STATE_VERSION).contains(&r.1) && r.u64()? == 0).then_some(r)
    }
    /// The record's format version.
    pub fn version(&self) -> u16 {
        self.1
    }
    pub fn u8(&mut self) -> Option<u8> {
        self.byte()
    }
    /// Nothing left over (a record of the expected length).
    pub fn done(&self) -> bool {
        self.0.is_empty()
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = b;
        Some(a)
    }
    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    pub fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.take(2)?.try_into().ok()?))
    }
    pub fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    pub fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    pub fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    pub fn str(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }
    pub fn opt_str(&mut self) -> Option<Option<String>> {
        match self.byte()? {
            0 => Some(None),
            _ => Some(Some(self.str()?)),
        }
    }
    pub fn opt_bitmap(&mut self) -> Option<Option<Bitmap>> {
        match self.byte()? {
            0 => Some(None),
            _ => {
                let (width, height) = (self.u32()?, self.u32()?);
                let (ink, gray) = (self.bytes()?.to_vec(), self.bytes()?.to_vec());
                Some(Some(Bitmap::from_planes(width, height, ink, gray)?))
            }
        }
    }
}

/// FNV-1a, for fingerprints of layout settings and cache keys.
#[derive(Clone, Copy)]
pub struct Hash(pub u64);

impl Default for Hash {
    fn default() -> Self {
        Hash(0xcbf2_9ce4_8422_2325)
    }
}

impl Hash {
    pub fn bytes(mut self, bytes: &[u8]) -> Self {
        for &b in bytes {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
        self
    }
    pub fn u64(self, v: u64) -> Self {
        self.bytes(&v.to_le_bytes())
    }
}

/// Cache file name for a book file: readable, and safe on FAT.
pub fn key(file: &str, ext: &str) -> String {
    let stem: String = file.chars().filter(|c| c.is_ascii_alphanumeric()).take(24).collect();
    alloc::format!("{stem}-{:08x}.{ext}", Hash::default().bytes(file.as_bytes()).0 as u32)
}

/// Page counts (per spine document, and where each chapter starts), for
/// one layout.
pub fn write_pages(stamp: u64, layout: u64, counts: &PageCounts) -> Vec<u8> {
    let mut w = Writer::new(b"IKPC", stamp);
    w.u64(layout);
    for list in [&counts.docs, &counts.entries] {
        w.u32(list.len() as u32);
        for &c in list {
            w.u32(c);
        }
    }
    w.0
}

pub fn read_pages(data: &[u8], stamp: u64, layout: u64) -> Option<PageCounts> {
    let mut r = Reader::new(data, b"IKPC", stamp)?;
    if r.u64()? != layout {
        return None;
    }
    let mut list = || -> Option<Vec<u32>> {
        let n = r.u32()? as usize;
        (0..n.min(100_000)).map(|_| r.u32()).collect()
    };
    let (docs, entries) = (list()?, list()?);
    r.done().then_some(PageCounts { docs, entries, starts: Vec::new() })
}

/// Where every page starts (see [`PageCounts::starts`]), for one layout:
/// apart from the counts, which every book keeps, as only the open book
/// needs these.
pub fn write_starts(stamp: u64, layout: u64, starts: &[(u32, u32)]) -> Vec<u8> {
    let mut w = Writer::new(b"IKPS", stamp);
    w.u64(layout);
    w.u32(starts.len() as u32);
    w.0.reserve(starts.len() * 8);
    for &(block, line) in starts {
        w.u32(block);
        w.u32(line);
    }
    w.0
}

pub fn read_starts(data: &[u8], stamp: u64, layout: u64) -> Option<Vec<(u32, u32)>> {
    let mut r = Reader::new(data, b"IKPS", stamp)?;
    if r.u64()? != layout {
        return None;
    }
    let n = r.u32()? as usize;
    let mut out = Vec::with_capacity(n.min(data.len() / 8));
    for _ in 0..n {
        out.push((r.u32()?, r.u32()?));
    }
    r.done().then_some(out)
}

/// Where the page a book was left at lies in its document, for one layout
/// (so reopening lays out only that page; see [`PageHint`]).
pub fn write_hint(stamp: u64, layout: u64, h: &PageHint) -> Vec<u8> {
    let mut w = Writer::new(b"IKPH", stamp);
    w.u64(layout);
    for v in [h.spine, h.page, h.pages, h.start.0, h.start.1] {
        w.u32(v as u32);
    }
    match h.end {
        Some((b, l)) => {
            w.u8(1);
            w.u32(b as u32);
            w.u32(l as u32);
        }
        None => w.u8(0),
    }
    w.0
}

pub fn read_hint(data: &[u8], stamp: u64, layout: u64) -> Option<PageHint> {
    let mut r = Reader::new(data, b"IKPH", stamp)?;
    if r.u64()? != layout {
        return None;
    }
    let mut n = || r.u32().map(|v| v as usize);
    let (spine, page, pages, block, line) = (n()?, n()?, n()?, n()?, n()?);
    let end = match r.u8()? {
        0 => None,
        _ => Some((r.u32()? as usize, r.u32()? as usize)),
    };
    r.done().then_some(PageHint { spine, page, pages, start: (block, line), end })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_round_trip_and_reject_mismatches() {
        let c = PageCounts { docs: alloc::vec![3, 0, 12], entries: alloc::vec![0, 4], starts: Vec::new() };
        let d = write_pages(7, 99, &c);
        assert_eq!(read_pages(&d, 7, 99), Some(c));
        assert_eq!(read_pages(&d, 8, 99), None, "book changed");
        assert_eq!(read_pages(&d, 7, 98), None, "layout changed");
        assert_eq!(read_pages(&d[..d.len() - 1], 7, 99), None, "truncated");
    }

    #[test]
    fn starts_round_trip_and_reject_mismatches() {
        let s = alloc::vec![(0, 0), (3, 12), (3, 40), (70_000, 2)];
        let d = write_starts(7, 99, &s);
        assert_eq!(read_starts(&d, 7, 99), Some(s));
        assert_eq!(read_starts(&d, 8, 99), None, "book changed");
        assert_eq!(read_starts(&d, 7, 98), None, "layout changed");
        assert_eq!(read_starts(&d[..d.len() - 1], 7, 99), None, "truncated");
    }

    #[test]
    fn hints_round_trip_and_reject_mismatches() {
        for end in [Some((40, 2)), None] {
            let h = PageHint { spine: 3, page: 7, pages: 12, start: (31, 5), end };
            let d = write_hint(7, 99, &h);
            assert_eq!(read_hint(&d, 7, 99), Some(h));
            assert_eq!(read_hint(&d, 8, 99), None, "book changed");
            assert_eq!(read_hint(&d, 7, 98), None, "layout changed");
            assert_eq!(read_hint(&d[..d.len() - 1], 7, 99), None, "truncated");
        }
    }

    #[test]
    fn keys_are_fat_safe_and_distinct() {
        let a = key("Moby Dick (1851).epub", "meta");
        assert!(a.starts_with("MobyDick1851epub-") && a.ends_with(".meta"), "{a}");
        assert_ne!(a, key("Moby Dick (1852).epub", "meta"));
    }
}
