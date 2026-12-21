//! The wire between the firmware running in QEMU and the simulator's window
//! (`inkfall-sim --qemu`), over the emulated chip's UART1.
//!
//! Firmware to window, a frame: [`FRAME_MAGIC`], the refresh (`F` full, `f`
//! fast), the frontlight's cool and warm duty (little-endian u16 each), then
//! the black/white plane and the gray plane, [`BUFFER_LEN`] bytes each.
//!
//! Window to firmware, an event: [`EVENT_LEN`] bytes, a tag and four
//! little-endian u16 arguments (unused ones zero). The window turns keys and
//! the mouse into events itself, with the host's clock, so holds last as
//! long as they look.
//!
//! The card is the window's folder too: the firmware's [`RemoteCard`] sends
//! a request ([`REQUEST_MAGIC`], a little-endian u32 length, the request)
//! and waits; the window answers it from its folder with [`serve`], as a
//! reply ([`REPLY_TAG`], a u32 length, four zero bytes: the size of an
//! event, then the reply). Events that arrive meanwhile are kept.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::display::{BUFFER_LEN, RefreshMode};
use crate::input::{Button, Event};
use crate::settings::Frontlight;
use crate::storage::{Source, Storage};

pub const FRAME_MAGIC: [u8; 4] = *b"IKF1";
/// Header bytes after the magic: refresh, cool, warm.
pub const FRAME_HEADER: usize = 5;
pub const FRAME_LEN: usize = FRAME_MAGIC.len() + FRAME_HEADER + 2 * BUFFER_LEN;
pub const EVENT_LEN: usize = 9;

pub fn frame_header(mode: RefreshMode, light: Frontlight) -> [u8; FRAME_MAGIC.len() + FRAME_HEADER] {
    let [c0, c1] = light.cool.to_le_bytes();
    let [w0, w1] = light.warm.to_le_bytes();
    let m = FRAME_MAGIC;
    let r = if mode == RefreshMode::Full { b'F' } else { b'f' };
    [m[0], m[1], m[2], m[3], r, c0, c1, w0, w1]
}

/// The refresh and frontlight of a frame header (the bytes after the magic).
pub fn parse_frame_header(h: &[u8; FRAME_HEADER]) -> (RefreshMode, Frontlight) {
    let mode = if h[0] == b'F' { RefreshMode::Full } else { RefreshMode::Fast };
    let light = Frontlight { cool: u16::from_le_bytes([h[1], h[2]]), warm: u16::from_le_bytes([h[3], h[4]]) };
    (mode, light)
}

fn button_code(b: Button) -> u16 {
    match b {
        Button::Prev => 0,
        Button::Next => 1,
        Button::Power => 2,
        Button::Home => 3,
    }
}

fn button_of(c: u16) -> Option<Button> {
    Some(match c {
        0 => Button::Prev,
        1 => Button::Next,
        2 => Button::Power,
        3 => Button::Home,
        _ => return None,
    })
}

pub fn encode_event(ev: Event) -> [u8; EVENT_LEN] {
    let (tag, args) = match ev {
        Event::Prev => (b'<', [0; 4]),
        Event::Next => (b'>', [0; 4]),
        Event::Power => (b'p', [0; 4]),
        Event::Home => (b'h', [0; 4]),
        Event::Sleep => (b's', [0; 4]),
        Event::Hold(b) => (b'H', [button_code(b), 0, 0, 0]),
        Event::Tap { x, y } => (b't', [x, y, 0, 0]),
        Event::HoldAt { x, y } => (b'T', [x, y, 0, 0]),
        Event::Swipe { x0, y0, x1, y1 } => (b'w', [x0, y0, x1, y1]),
    };
    let mut out = [0; EVENT_LEN];
    out[0] = tag;
    for (i, a) in args.iter().enumerate() {
        out[1 + 2 * i..3 + 2 * i].copy_from_slice(&a.to_le_bytes());
    }
    out
}

pub fn decode_event(b: &[u8; EVENT_LEN]) -> Option<Event> {
    let a = |i: usize| u16::from_le_bytes([b[1 + 2 * i], b[2 + 2 * i]]);
    Some(match b[0] {
        b'<' => Event::Prev,
        b'>' => Event::Next,
        b'p' => Event::Power,
        b'h' => Event::Home,
        b's' => Event::Sleep,
        b'H' => Event::Hold(button_of(a(0))?),
        b't' => Event::Tap { x: a(0), y: a(1) },
        b'T' => Event::HoldAt { x: a(0), y: a(1) },
        b'w' => Event::Swipe { x0: a(0), y0: a(1), x1: a(2), y1: a(3) },
        _ => return None,
    })
}

pub const REQUEST_MAGIC: [u8; 4] = *b"IKQ1";
/// First byte of a reply's header; no event starts with it.
pub const REPLY_TAG: u8 = b'R';

/// A reply's header: as long as an event, so the firmware reads both alike.
pub fn reply_header(len: usize) -> [u8; EVENT_LEN] {
    let [a, b, c, d] = (len as u32).to_le_bytes();
    [REPLY_TAG, a, b, c, d, 0, 0, 0, 0]
}

/// The length of a reply from its header; `None` for an event.
pub fn parse_reply_header(h: &[u8; EVENT_LEN]) -> Option<usize> {
    (h[0] == REPLY_TAG).then(|| u32::from_le_bytes([h[1], h[2], h[3], h[4]]) as usize)
}

/// A request as sent: magic, length, request.
pub fn request_message(req: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(8 + req.len());
    m.extend_from_slice(&REQUEST_MAGIC);
    m.extend_from_slice(&(req.len() as u32).to_le_bytes());
    m.extend_from_slice(req);
    m
}

// Requests: an op, the path's length (u16) and the path, then arguments.
// Replies: 1 and the result, or 0 for none.
const LIST_BOOKS: u8 = b'B';
const READ: u8 = b'R';
const OPEN: u8 = b'O';
const READ_AT: u8 = b'A';
const LIST_DIR: u8 = b'D';
const WRITE: u8 = b'W';
const WRITE_AT: u8 = b'P';
const RENAME: u8 = b'N';
const DELETE: u8 = b'X';
const FREE_SPACE: u8 = b'F';
const STAMP: u8 = b'T';
const READ_CACHE: u8 = b'c';
const WRITE_CACHE: u8 = b'C';

fn request(op: u8, path: &str, args: &[u8]) -> Vec<u8> {
    let mut r = Vec::with_capacity(3 + path.len() + args.len());
    r.push(op);
    r.extend_from_slice(&(path.len() as u16).to_le_bytes());
    r.extend_from_slice(path.as_bytes());
    r.extend_from_slice(args);
    r
}

fn some(data: &[u8]) -> Vec<u8> {
    let mut r = Vec::with_capacity(1 + data.len());
    r.push(1);
    r.extend_from_slice(data);
    r
}

fn reply_of(found: Option<&[u8]>) -> Vec<u8> {
    found.map_or_else(|| alloc::vec![0], some)
}

fn names(list: &[String]) -> Vec<u8> {
    some(list.join("\n").as_bytes())
}

fn parse_names(data: &[u8]) -> Vec<String> {
    let s = String::from_utf8_lossy(data);
    s.split('\n').filter(|n| !n.is_empty()).map(String::from).collect()
}

fn u64_at(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

/// Answer a request from `card` (the window's folder); the reply to send.
pub fn serve<S: Storage>(card: &mut S, req: &[u8]) -> Vec<u8> {
    let none = || alloc::vec![0];
    let Some((&op, rest)) = req.split_first() else { return none() };
    let Some(len) = rest.get(..2).map(|l| u16::from_le_bytes([l[0], l[1]]) as usize) else { return none() };
    let Some(path) = rest.get(2..2 + len).and_then(|p| core::str::from_utf8(p).ok()) else { return none() };
    let args = &rest[2 + len..];
    match op {
        LIST_BOOKS => names(&card.list_books()),
        LIST_DIR => names(&card.list_dir(path)),
        READ => reply_of(card.read(path).as_deref()),
        READ_CACHE => reply_of(card.read_cache(path).as_deref()),
        OPEN => match card.open(path).map(|mut f| f.size()) {
            Some(Ok(size)) => some(&size.to_le_bytes()),
            _ => none(),
        },
        READ_AT => {
            let (Some(offset), Some(n)) = (u64_at(args, 0), u64_at(args, 8)) else { return none() };
            let mut buf = alloc::vec![0; n as usize];
            match card.open(path).map(|mut f| f.read_at(offset, &mut buf)) {
                Some(Ok(())) => some(&buf),
                _ => none(),
            }
        }
        STAMP => reply_of(card.stamp(path).map(u64::to_le_bytes).as_ref().map(|b| &b[..])),
        WRITE => reply_of(card.write(path, args).then_some(&[][..])),
        WRITE_AT => {
            let Some(offset) = u64_at(args, 0) else { return none() };
            reply_of(card.write_at(path, offset, &args[8..]).then_some(&[][..]))
        }
        RENAME => {
            let Ok(to) = core::str::from_utf8(args) else { return none() };
            reply_of(card.rename(path, to).then_some(&[][..]))
        }
        DELETE => reply_of(card.delete(path).then_some(&[][..])),
        FREE_SPACE => reply_of(card.free_space().map(u64::to_le_bytes).as_ref().map(|b| &b[..])),
        WRITE_CACHE => {
            card.write_cache(path, args);
            some(&[])
        }
        _ => none(),
    }
}

/// How the firmware reaches the window: send a request, wait for its reply.
/// `None` if no reply came.
pub trait Transport {
    fn call(&mut self, request: &[u8]) -> Option<Vec<u8>>;
}

/// The window's folder as the card, through a [`Transport`].
pub struct RemoteCard<T: Transport> {
    link: Rc<RefCell<T>>,
}

impl<T: Transport> RemoteCard<T> {
    pub fn new(link: Rc<RefCell<T>>) -> Self {
        Self { link }
    }

    fn call(&self, op: u8, path: &str, args: &[u8]) -> Option<Vec<u8>> {
        call(&self.link, op, path, args)
    }
}

fn call<T: Transport>(link: &RefCell<T>, op: u8, path: &str, args: &[u8]) -> Option<Vec<u8>> {
    let mut reply = link.borrow_mut().call(&request(op, path, args))?;
    (reply.first() == Some(&1)).then(|| {
        reply.remove(0);
        reply
    })
}

/// How much a [`RemoteFile`] reads at once: one round trip for many small
/// reads (an EPUB's zip headers, a font's glyphs). Small, as the link is
/// slow (QEMU's UART, about 400 KB/s) and font headers are scattered: 4 KB
/// loads the fonts in a quarter of the time 16 KB does.
const WINDOW: u64 = 4 * 1024;

/// A file of the window's folder, read in [`WINDOW`]s.
pub struct RemoteFile<T: Transport> {
    link: Rc<RefCell<T>>,
    path: String,
    size: u64,
    /// The bytes from `start` last read.
    start: u64,
    window: Vec<u8>,
}

impl<T: Transport> Source for RemoteFile<T> {
    fn size(&mut self) -> Result<u64, inkfall_epub::Error> {
        Ok(self.size)
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), inkfall_epub::Error> {
        let end = offset + buf.len() as u64;
        if end > self.size {
            return Err(inkfall_epub::Error::Io);
        }
        let cached = self.start..self.start + self.window.len() as u64;
        if !(cached.contains(&offset) && end <= cached.end) {
            let n = (buf.len() as u64).max(WINDOW).min(self.size - offset);
            let mut args = [0; 16];
            args[..8].copy_from_slice(&offset.to_le_bytes());
            args[8..].copy_from_slice(&n.to_le_bytes());
            let data = call(&self.link, READ_AT, &self.path, &args).ok_or(inkfall_epub::Error::Io)?;
            if data.len() as u64 != n {
                return Err(inkfall_epub::Error::Io);
            }
            self.start = offset;
            self.window = data;
        }
        let from = (offset - self.start) as usize;
        buf.copy_from_slice(&self.window[from..from + buf.len()]);
        Ok(())
    }
}

impl<T: Transport + 'static> Storage for RemoteCard<T> {
    type File = RemoteFile<T>;

    fn list_books(&mut self) -> Vec<String> {
        self.call(LIST_BOOKS, "", &[]).map(|d| parse_names(&d)).unwrap_or_default()
    }

    fn read(&mut self, name: &str) -> Option<Vec<u8>> {
        self.call(READ, name, &[])
    }

    fn open(&mut self, name: &str) -> Option<Self::File> {
        let size = u64_at(&self.call(OPEN, name, &[])?, 0)?;
        Some(RemoteFile { link: self.link.clone(), path: name.into(), size, start: 0, window: Vec::new() })
    }

    fn list_dir(&mut self, dir: &str) -> Vec<String> {
        self.call(LIST_DIR, dir, &[]).map(|d| parse_names(&d)).unwrap_or_default()
    }

    fn write(&mut self, name: &str, data: &[u8]) -> bool {
        self.call(WRITE, name, data).is_some()
    }

    fn write_at(&mut self, name: &str, offset: u64, data: &[u8]) -> bool {
        let mut args = Vec::with_capacity(8 + data.len());
        args.extend_from_slice(&offset.to_le_bytes());
        args.extend_from_slice(data);
        self.call(WRITE_AT, name, &args).is_some()
    }

    fn rename(&mut self, from: &str, to: &str) -> bool {
        self.call(RENAME, from, to.as_bytes()).is_some()
    }

    fn delete(&mut self, name: &str) -> bool {
        self.call(DELETE, name, &[]).is_some()
    }

    fn free_space(&mut self) -> Option<u64> {
        u64_at(&self.call(FREE_SPACE, "", &[])?, 0)
    }

    fn stamp(&mut self, name: &str) -> Option<u64> {
        u64_at(&self.call(STAMP, name, &[])?, 0)
    }

    fn read_cache(&mut self, key: &str) -> Option<Vec<u8>> {
        self.call(READ_CACHE, key, &[])
    }

    fn write_cache(&mut self, key: &str, data: &[u8]) {
        self.call(WRITE_CACHE, key, data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_round_trip() {
        for ev in [
            Event::Prev,
            Event::Next,
            Event::Power,
            Event::Home,
            Event::Sleep,
            Event::Hold(Button::Power),
            Event::Hold(Button::Home),
            Event::Tap { x: 479, y: 799 },
            Event::HoldAt { x: 3, y: 700 },
            Event::Swipe { x0: 240, y0: 4, x1: 240, y1: 360 },
        ] {
            assert_eq!(decode_event(&encode_event(ev)), Some(ev));
        }
    }

    #[test]
    fn frame_header_round_trips() {
        let light = Frontlight { cool: 400, warm: 999 };
        let h = frame_header(RefreshMode::Full, light);
        assert_eq!(h[..4], FRAME_MAGIC);
        assert_eq!(parse_frame_header(h[4..].try_into().unwrap()), (RefreshMode::Full, light));
    }

    /// A card in memory, served through [`serve`] as the window does.
    #[derive(Default)]
    struct Mem(alloc::collections::BTreeMap<String, Vec<u8>>);

    impl Storage for Mem {
        type File = Vec<u8>;
        fn list_books(&mut self) -> Vec<String> {
            self.0.keys().filter(|k| k.ends_with(".epub")).cloned().collect()
        }
        fn read(&mut self, name: &str) -> Option<Vec<u8>> {
            self.0.get(name).cloned()
        }
        fn open(&mut self, name: &str) -> Option<Vec<u8>> {
            self.0.get(name).cloned()
        }
        fn list_dir(&mut self, dir: &str) -> Vec<String> {
            self.0.keys().filter_map(|k| k.strip_prefix(dir)?.strip_prefix('/')).map(String::from).collect()
        }
        fn write(&mut self, name: &str, data: &[u8]) -> bool {
            self.0.insert(name.into(), data.to_vec());
            true
        }
        fn write_at(&mut self, name: &str, offset: u64, data: &[u8]) -> bool {
            let f = self.0.entry(name.into()).or_default();
            f.truncate(offset as usize);
            f.extend_from_slice(data);
            true
        }
        fn rename(&mut self, from: &str, to: &str) -> bool {
            self.0.remove(from).map(|d| self.0.insert(to.into(), d)).is_some()
        }
        fn delete(&mut self, name: &str) -> bool {
            self.0.remove(name).is_some()
        }
        fn free_space(&mut self) -> Option<u64> {
            Some(5_000_000_000)
        }
        fn stamp(&mut self, name: &str) -> Option<u64> {
            self.0.get(name).map(|d| d.len() as u64)
        }
        fn read_cache(&mut self, key: &str) -> Option<Vec<u8>> {
            self.0.get(&alloc::format!(".inkfall/{key}")).cloned()
        }
        fn write_cache(&mut self, key: &str, data: &[u8]) {
            self.0.insert(alloc::format!(".inkfall/{key}"), data.to_vec());
        }
    }

    struct Loopback {
        card: Mem,
        calls: usize,
    }

    impl Transport for Loopback {
        fn call(&mut self, request: &[u8]) -> Option<Vec<u8>> {
            self.calls += 1;
            Some(serve(&mut self.card, request))
        }
    }

    #[test]
    fn remote_card_reads_and_writes_through_serve() {
        let mut card = Mem::default();
        let book: Vec<u8> = (0..40_000u32).map(|i| (i * 7) as u8).collect();
        card.0.insert("a.epub".into(), book.clone());
        card.0.insert("fonts/ui.ifnt".into(), b"font".to_vec());
        let link = Rc::new(RefCell::new(Loopback { card, calls: 0 }));
        let mut remote = RemoteCard::new(link.clone());

        assert_eq!(remote.list_books(), ["a.epub"]);
        assert_eq!(remote.list_dir("fonts"), ["ui.ifnt"]);
        assert_eq!(remote.read("fonts/ui.ifnt").as_deref(), Some(&b"font"[..]));
        assert_eq!(remote.read("missing"), None);
        assert_eq!(remote.stamp("a.epub"), Some(40_000));
        assert!(remote.open("missing").is_none());

        let mut f = remote.open("a.epub").unwrap();
        assert_eq!(f.size(), Ok(40_000));
        let before = link.borrow().calls;
        let mut buf = [0u8; 100];
        let w = WINDOW as usize;
        for off in [0, 100, w / 2, w - 50] {
            f.read_at(off as u64, &mut buf).unwrap();
            assert_eq!(buf[..], book[off..off + 100]);
        }
        // Small reads inside one window: one round trip, until one crosses it.
        assert_eq!(link.borrow().calls - before, 2);
        let mut big = alloc::vec![0u8; 30_000];
        f.read_at(9_000, &mut big).unwrap();
        assert_eq!(big[..], book[9_000..39_000]);
        assert!(f.read_at(39_950, &mut buf).is_err(), "past the end");

        assert!(remote.write("fonts/new.ifnt", b"made"));
        assert_eq!(remote.read("fonts/new.ifnt").as_deref(), Some(&b"made"[..]));
        assert!(remote.write_at("up.part", 0, b"one "));
        assert!(remote.write_at("up.part", 4, b"two"));
        assert!(remote.rename("up.part", "b.epub"));
        assert!(!remote.rename("up.part", "c.epub"), "moved already");
        assert_eq!(remote.read("b.epub").as_deref(), Some(&b"one two"[..]));
        assert!(remote.delete("b.epub"));
        assert!(!remote.delete("b.epub"));
        assert_eq!(remote.free_space(), Some(5_000_000_000));
        remote.write_cache("pos", b"42");
        assert_eq!(remote.read_cache("pos").as_deref(), Some(&b"42"[..]));
        assert_eq!(remote.read_cache("none"), None);
    }

    #[test]
    fn reply_headers_are_not_events() {
        let h = reply_header(123_456);
        assert_eq!(parse_reply_header(&h), Some(123_456));
        assert_eq!(decode_event(&h), None);
        assert_eq!(parse_reply_header(&encode_event(Event::Next)), None);
    }
}
