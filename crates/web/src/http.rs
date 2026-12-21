//! One connection from a browser: HTTP/1.1 parsed from the bytes that
//! arrive, however they're cut up.

use alloc::{format, string::String, vec::Vec};
use core::net::{Ipv4Addr, Ipv6Addr};

use inkfall_core::{app::App, display::RefreshMode, storage::Storage};

use crate::api::{self, Reply, Route, error_reply};

/// The longest request line and headers.
const MAX_HEAD: usize = 8 * 1024;
const MAX_HEADERS: usize = 64;
/// A book is written to the card in pieces of this size.
const PIECE: usize = 16 * 1024;

enum State {
    /// Waiting for a request, or the rest of its head.
    Head,
    /// Receiving the book `name`, `left` bytes to come.
    Upload { name: String, new: bool, left: u64 },
    /// The answer is given, but the body is still coming: browsers read an
    /// answer only once they've sent it all.
    Skip { left: u64 },
}

/// Feed it what arrives ([`receive`](Self::receive)), send what's in
/// [`output`](Self::output) (taking from its front), close it when
/// [`done`](Self::done), and tell it when it's gone
/// ([`closed`](Self::closed)).
pub struct Connection {
    state: State,
    input: Vec<u8>,
    output: Vec<u8>,
    close: bool,
}

impl Default for Connection {
    fn default() -> Self {
        Self::new()
    }
}

/// A request's head, as far as we care.
struct Head {
    len: usize,
    method: String,
    path: String,
    query: String,
    length: u64,
    /// The client waits for a go-ahead before sending the body.
    expect: bool,
    close: bool,
}

impl Connection {
    pub fn new() -> Self {
        Self { state: State::Head, input: Vec::new(), output: Vec::new(), close: false }
    }

    /// Bytes to send; remove them once sent.
    pub fn output(&mut self) -> &mut Vec<u8> {
        &mut self.output
    }

    /// Everything is said: close it.
    pub fn done(&self) -> bool {
        self.close && self.output.is_empty() && matches!(self.state, State::Head)
    }

    /// The connection is gone, or given up on: so is a book half received.
    pub fn closed<S: Storage>(&mut self, app: &mut App<S>) {
        if matches!(self.state, State::Upload { .. }) {
            app.cancel_upload();
        }
        self.state = State::Head;
        self.close = true;
    }

    /// Bytes arrived. Returns the refresh to perform if what's on the
    /// reader's screen changed.
    pub fn receive<S: Storage>(&mut self, data: &[u8], app: &mut App<S>) -> Option<RefreshMode> {
        self.input.extend_from_slice(data);
        let mut refresh = None;
        while self.step(app, &mut refresh) {}
        refresh
    }

    /// Do one thing with the input; false when it needs more.
    fn step<S: Storage>(&mut self, app: &mut App<S>, refresh: &mut Option<RefreshMode>) -> bool {
        match &mut self.state {
            State::Skip { left } => {
                let n = (*left).min(self.input.len() as u64);
                self.input.drain(..n as usize);
                *left -= n;
                if *left > 0 {
                    return false;
                }
                self.state = State::Head;
                true
            }
            State::Upload { name, new, left } => {
                let n = (*left).min(self.input.len() as u64) as usize;
                if n < PIECE && (n as u64) < *left {
                    return false;
                }
                let n = n.min(PIECE);
                let sent = app.upload(&self.input[..n]);
                self.input.drain(..n);
                *left -= n as u64;
                if let Err(e) = sent {
                    let left = *left;
                    self.state = State::Skip { left };
                    self.close = true;
                    self.reply(error_reply(e), false);
                } else if *left == 0 {
                    let (reply, r) = api::received(app, name, *new);
                    self.state = State::Head;
                    *refresh = stronger(*refresh, r);
                    self.reply(reply, false);
                }
                true
            }
            State::Head if self.close => {
                self.input.clear();
                false
            }
            State::Head => match parse(&self.input) {
                Ok(None) => false,
                Ok(Some(h)) => {
                    self.input.drain(..h.len);
                    self.request(h, app, refresh);
                    true
                }
                Err(reply) => {
                    // Where the next request starts is anyone's guess.
                    self.close = true;
                    self.reply(reply, false);
                    true
                }
            },
        }
    }

    fn request<S: Storage>(&mut self, h: Head, app: &mut App<S>, refresh: &mut Option<RefreshMode>) {
        self.close |= h.close;
        let route = Route::of(&h.path);
        let reply = match (h.method.as_str(), route) {
            ("PUT", Route::Book(name)) => {
                let new = app.find_book(&name).is_none();
                match app.start_upload(&name, h.length) {
                    Ok(()) => {
                        if h.expect {
                            self.output.extend_from_slice(b"HTTP/1.1 100 Continue\r\n\r\n");
                        }
                        self.state = State::Upload { name, new, left: h.length };
                        return;
                    }
                    Err(e) => error_reply(e),
                }
            }
            ("DELETE", Route::Book(file)) => {
                let (reply, r) = api::delete(app, &file);
                *refresh = stronger(*refresh, r);
                reply
            }
            ("GET" | "HEAD", route) => api::get(app, route, &h.query),
            (_, Route::Unknown) => Reply::not_found(),
            _ => Reply::error("405 Method Not Allowed", "method"),
        };
        if h.expect {
            // Refused before it was sent; whether it comes anyway is up to
            // the client.
            self.close = true;
        } else if h.length > 0 {
            self.state = State::Skip { left: h.length };
        }
        self.reply(reply, h.method == "HEAD");
    }

    fn reply(&mut self, r: Reply, head_only: bool) {
        let mut head = format!("HTTP/1.1 {}\r\nX-Content-Type-Options: nosniff\r\n", r.status);
        head += if r.keep { "Cache-Control: max-age=31536000, immutable\r\n" } else { "Cache-Control: no-store\r\n" };
        if !r.kind.is_empty() {
            head += &format!("Content-Type: {}\r\nContent-Length: {}\r\n", r.kind, r.body.len());
        }
        if self.close {
            head += "Connection: close\r\n";
        }
        head += "\r\n";
        self.output.extend_from_slice(head.as_bytes());
        if !head_only {
            self.output.extend_from_slice(&r.body);
        }
    }
}

/// The request head at the start of `input`: `None` if there's more to
/// come, or the answer to one we won't take.
fn parse(input: &[u8]) -> Result<Option<Head>, Reply> {
    let bad = || Reply::error("400 Bad Request", "request");
    let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut req = httparse::Request::new(&mut headers);
    let len = match req.parse(input) {
        Ok(httparse::Status::Complete(len)) if len <= MAX_HEAD => len,
        Ok(httparse::Status::Partial) if input.len() <= MAX_HEAD => return Ok(None),
        Ok(_) | Err(httparse::Error::TooManyHeaders) => return Err(Reply::error("431 Request Header Fields Too Large", "request")),
        Err(_) => return Err(bad()),
    };
    let target = req.path.unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut h = Head {
        len,
        method: req.method.unwrap_or("").into(),
        path: path.into(),
        query: query.into(),
        length: 0,
        expect: false,
        close: req.version == Some(0),
    };
    let (mut host, mut origin, mut length) = (None, None, None);
    for f in req.headers.iter() {
        let value = core::str::from_utf8(f.value).map_err(|_| bad())?.trim();
        let is = |name: &str| f.name.eq_ignore_ascii_case(name);
        if is("Host") {
            host = Some(value);
        } else if is("Origin") {
            origin = Some(value);
        } else if is("Content-Length") {
            // Digits only (not "+5"), and the same if said twice.
            let n = value.bytes().all(|b| b.is_ascii_digit()).then(|| value.parse::<u64>().ok()).flatten().ok_or_else(bad)?;
            if length.replace(n).is_some_and(|was| was != n) {
                return Err(bad());
            }
        } else if is("Transfer-Encoding") {
            return Err(Reply::error("411 Length Required", "length"));
        } else if is("Expect") {
            h.expect = value.eq_ignore_ascii_case("100-continue");
        } else if is("Connection") {
            h.close |= value.split(',').any(|v| v.trim().eq_ignore_ascii_case("close"));
        }
    }
    let host = host.filter(|h| own_host(h)).ok_or_else(|| Reply::error("403 Forbidden", "host"))?;
    if origin.is_some_and(|o| o.strip_prefix("http://") != Some(host)) {
        return Err(Reply::error("403 Forbidden", "origin"));
    }
    if h.method == "PUT" && length.is_none() {
        return Err(Reply::error("411 Length Required", "length"));
    }
    h.length = length.unwrap_or(0);
    h.expect &= h.length > 0;
    Ok(Some(h))
}

/// Is `host` a name only the reader itself would have here: an address,
/// `localhost`, or a `.local` name?
fn own_host(host: &str) -> bool {
    if let Some(v6) = host.strip_prefix('[') {
        return v6.split_once(']').is_some_and(|(a, _)| a.parse::<Ipv6Addr>().is_ok());
    }
    let name = host.split_once(':').map_or(host, |(n, _)| n).to_ascii_lowercase();
    name == "localhost" || name.ends_with(".local") || name.parse::<Ipv4Addr>().is_ok()
}

fn stronger(a: Option<RefreshMode>, b: Option<RefreshMode>) -> Option<RefreshMode> {
    if a == Some(RefreshMode::Full) { a } else { b.or(a) }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use alloc::{collections::BTreeMap, string::ToString, vec};
    use inkfall_core::{app::{BookFaces, Fonts}, font::Font};

    #[derive(Default)]
    struct Card(BTreeMap<String, Vec<u8>>);
    impl Storage for Card {
        type File = Vec<u8>;
        fn list_books(&mut self) -> Vec<String> {
            self.0.keys().filter(|k| !k.contains('/')).cloned().collect()
        }
        fn read(&mut self, name: &str) -> Option<Vec<u8>> {
            self.0.get(name).cloned()
        }
        fn open(&mut self, name: &str) -> Option<Vec<u8>> {
            self.read(name)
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
            Some(1_000_000)
        }
    }

    fn app() -> App<Card> {
        const FONT: &[u8] = include_bytes!("../../core/tests/fixtures/LiberationSans-Regular.ttf");
        let f = || Font::from_bytes(FONT).unwrap();
        let books = [("a b.txt".to_string(), b"one".to_vec()), ("bad.epub".to_string(), b"not a zip".to_vec())];
        App::new(Card(books.into()), Fonts::new(f(), f(), BookFaces::regular(f())))
    }

    fn head(line: &str, more: &str) -> Vec<u8> {
        format!("{line} HTTP/1.1\r\nHost: 192.168.1.5\r\n{more}\r\n").into_bytes()
    }

    fn talk(c: &mut Connection, a: &mut App<Card>, data: &[u8]) -> String {
        c.receive(data, a);
        String::from_utf8(core::mem::take(c.output())).unwrap()
    }

    fn files(a: &App<Card>) -> Vec<&str> {
        a.books().iter().map(|b| b.file.as_str()).collect()
    }

    #[test]
    fn lists_books() {
        let (mut c, mut a) = (Connection::new(), app());
        let r = talk(&mut c, &mut a, &head("GET /api/books", ""));
        assert!(r.starts_with("HTTP/1.1 200 OK\r\n"), "{r}");
        let v: serde_json::Value = serde_json::from_str(r.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(v["free"], 1_000_000);
        assert_eq!(v["books"][0]["file"], "a b.txt");
        assert_eq!(v["books"][0]["kind"], "text");
        assert!(v["books"][1]["problem"].is_string());
        assert!(!c.done(), "kept open");
        assert!(talk(&mut c, &mut a, &head("GET /", "")).contains("Inkfall"));
        assert!(talk(&mut c, &mut a, &head("GET /api/books/a%20b.txt/cover", "")).starts_with("HTTP/1.1 404"));
        let r = talk(&mut c, &mut a, &head("HEAD /", "Connection: close\r\n"));
        assert!(r.ends_with("\r\n\r\n") && r.contains("Connection: close") && c.done());
    }

    #[test]
    fn a_book_arrives_however_its_cut_up() {
        let body: Vec<u8> = (0..50_000).map(|i| b'a' + (i % 26) as u8).collect();
        let mut all = head("PUT /api/books/%C3%89mile%20%E2%80%93%201.txt", &format!("Content-Length: {}\r\n", body.len()));
        all.extend(&body);
        all.extend(head("DELETE /api/books/a%20b.txt", "")); // on its heels
        for cut in [1, 7, 1460, 20_000, all.len()] {
            let (mut c, mut a) = (Connection::new(), app());
            let mut r = String::new();
            let mut refreshed = false;
            for piece in all.chunks(cut) {
                refreshed |= c.receive(piece, &mut a).is_some();
                r += &String::from_utf8(core::mem::take(c.output())).unwrap();
            }
            assert!(refreshed);
            assert!(r.starts_with("HTTP/1.1 201 Created") && r.contains("HTTP/1.1 204 No Content"), "{cut}: {r}");
            assert_eq!(files(&a), ["bad.epub", "Émile – 1.txt"]);
        }
    }

    #[test]
    fn replacing_says_so_and_waits_for_a_go_ahead() {
        let (mut c, mut a) = (Connection::new(), app());
        let r = talk(&mut c, &mut a, &head("PUT /api/books/A%20B.txt", "Content-Length: 3\r\nExpect: 100-continue\r\n"));
        assert_eq!(r, "HTTP/1.1 100 Continue\r\n\r\n");
        let r = talk(&mut c, &mut a, b"two");
        assert!(r.starts_with("HTTP/1.1 200 OK") && r.contains(r#""file":"a b.txt""#), "{r}");
        let r = talk(&mut c, &mut a, &head("PUT /api/books/a.pdf", "Content-Length: 3\r\nExpect: 100-continue\r\n"));
        assert!(r.starts_with("HTTP/1.1 400") && c.done(), "refused before it's sent");
    }

    #[test]
    fn a_refused_book_is_skipped_and_the_connection_goes_on() {
        let (mut c, mut a) = (Connection::new(), app());
        let mut r = talk(&mut c, &mut a, &head("PUT /api/books/big.txt", "Content-Length: 1000001\r\n"));
        assert!(r.starts_with("HTTP/1.1 507") && r.contains(r#"{"error":"full"}"#));
        r = talk(&mut c, &mut a, &vec![b'x'; 1_000_001]);
        assert_eq!(r, "");
        assert!(talk(&mut c, &mut a, &head("GET /api/books", "")).starts_with("HTTP/1.1 200"));
        assert_eq!(files(&a), ["a b.txt", "bad.epub"]);
    }

    #[test]
    fn a_connection_lost_gives_up_its_book_only() {
        let (mut c, mut other, mut a) = (Connection::new(), Connection::new(), app());
        talk(&mut c, &mut a, &head("PUT /api/books/new.txt", "Content-Length: 10\r\n"));
        let r = talk(&mut other, &mut a, &head("PUT /api/books/second.txt", "Content-Length: 1\r\n"));
        assert!(r.starts_with("HTTP/1.1 409") && r.contains("busy"));
        other.closed(&mut a);
        talk(&mut c, &mut a, b"half");
        c.closed(&mut a);
        assert!(c.done());
        assert!(a.start_upload("new.txt", 1).is_ok(), "nothing left in the way");
    }

    #[test]
    fn other_sites_and_broken_requests_are_refused() {
        let ask = |bytes: &[u8]| {
            let (mut c, mut a) = (Connection::new(), app());
            let r = talk(&mut c, &mut a, bytes);
            assert_eq!(files(&a), ["a b.txt", "bad.epub"]);
            assert!(c.done(), "{r}");
            r[9..12].to_string()
        };
        assert_eq!(ask(&head("DELETE /api/books/a%20b.txt", "Origin: http://evil.example\r\n")), "403");
        assert_eq!(ask(b"DELETE /api/books/a%20b.txt HTTP/1.1\r\nHost: evil.example\r\n\r\n"), "403");
        assert_eq!(ask(b"GET / HTTP/1.1\r\n\r\n"), "403");
        assert_eq!(ask(b"nonsense\r\n\r\n"), "400");
        assert_eq!(ask(&head("PUT /api/books/c.txt", "")), "411");
        assert_eq!(ask(&head("PUT /api/books/c.txt", "Transfer-Encoding: chunked\r\n")), "411");
        assert_eq!(ask(&head("PUT /api/books/c.txt", "Content-Length: 1\r\nContent-Length: 2\r\n")), "400");
        assert_eq!(ask(&head("GET /", &format!("X: {}\r\n", "x".repeat(9000)))), "431");
        // Its own page is fine.
        let (mut c, mut a) = (Connection::new(), app());
        let r = talk(&mut c, &mut a, &head("DELETE /api/books/a%20b.txt", "Origin: http://192.168.1.5\r\n"));
        assert!(r.starts_with("HTTP/1.1 204"));
        for (path, status) in [("/api/books/..%2Fx.txt", "400"), ("/api/books/%zz", "404"), ("/api/bookshelf", "404"), ("/api/books/", "400")] {
            let r = talk(&mut c, &mut a, &head(&format!("PUT {path}"), "Content-Length: 0\r\n"));
            assert_eq!(&r[9..12], status, "{path}");
        }
    }

    #[test]
    fn hosts() {
        for ok in ["10.0.0.2", "10.0.0.2:80", "localhost:8080", "[::1]:8080", "Inkfall.local"] {
            assert!(own_host(ok), "{ok}");
        }
        for no in ["", "evil.example", "10.0.0.2.evil.example", "local", "[evil]"] {
            assert!(!own_host(no), "{no}");
        }
    }
}
