//! The server on real sockets (tokio's), with an app beside it, as in the
//! simulator.

use super::*;
use alloc::{collections::BTreeMap, string::ToString};
use core::cell::Cell;
use std::{
    io::{Read as _, Write as _},
    net::{Shutdown, SocketAddr, TcpStream},
};

use inkfall_core::{
    app::{App, BookFaces, Fonts},
    font::Font,
    storage::Storage,
};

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

#[derive(Clone)]
struct Here {
    app: Rc<RefCell<App<Card>>>,
    refreshed: Rc<Cell<bool>>,
}

impl Link for Here {
    async fn ask(&self, ask: Ask) -> Option<Answer> {
        tokio::task::yield_now().await;
        let (a, refresh) = crate::answer(&mut self.app.borrow_mut(), ask);
        self.refreshed.set(self.refreshed.get() | refresh.is_some());
        Some(a)
    }
    fn tell(&self, ask: Ask) {
        crate::answer(&mut self.app.borrow_mut(), ask);
    }
    fn now(&self) -> u64 {
        0
    }
    fn wait(&self, seconds: u64) -> Pin<Box<dyn Future<Output = ()>>> {
        Box::pin(tokio::time::sleep(std::time::Duration::from_secs(seconds)))
    }
}

/// Run `client` against a server; then its card's books, and whether the
/// reader's screen changed.
fn serve(client: impl FnOnce(SocketAddr) + Send + 'static) -> (Vec<String>, bool) {
    const FONT: &[u8] = include_bytes!("../../core/tests/fixtures/LiberationSans-Regular.ttf");
    let f = || Font::from_bytes(FONT).unwrap();
    let books = [("a b.txt".to_string(), b"one".to_vec()), ("bad.epub".to_string(), b"not a zip".to_vec())];
    let app = App::new(Card(books.into()), Fonts::new(f(), f(), BookFaces::regular(f())));
    let link = Here { app: Rc::new(RefCell::new(app)), refreshed: Rc::default() };
    let router = Rc::new(router(link.clone(), Access::new([7, 0, 0, 0], "secret".into())));
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    tokio::task::LocalSet::new().block_on(&rt, async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::task::spawn_local(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let router = router.clone();
                tokio::task::spawn_local(async move {
                    let mut buffer = vec![0; HTTP_BUFFER];
                    let _ = picoserve::Server::new_tokio(&router, &config(), &mut buffer).serve(socket).await;
                });
            }
        });
        let client = std::thread::spawn(move || client(at));
        while !client.is_finished() {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        if let Err(e) = client.join() {
            std::panic::resume_unwind(e);
        }
    });
    let books = link.app.borrow().books().iter().map(|b| b.file.clone()).collect();
    (books, link.refreshed.get())
}

const UNCHANGED: [&str; 2] = ["a b.txt", "bad.epub"];

/// A request by a browser that has signed in.
fn head(line: &str, more: &str) -> Vec<u8> {
    format!("{line} HTTP/1.1\r\nHost: 192.168.1.5\r\nCookie: inkfall=secret\r\n{more}\r\n").into_bytes()
}

struct Client(TcpStream);

struct Got {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Got {
    fn has(&self, s: &str) -> bool {
        String::from_utf8_lossy(&self.body).contains(s)
    }
}

impl Client {
    fn new(at: SocketAddr) -> Self {
        let s = TcpStream::connect(at).unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        s.set_nodelay(true).unwrap();
        Self(s)
    }

    /// The next reply; `None` if the connection is over.
    fn reply(&mut self) -> Option<Got> {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut b = [0];
            if self.0.read(&mut b).ok()? == 0 {
                return None;
            }
            head.push(b[0]);
        }
        let head = String::from_utf8(head).unwrap();
        let length = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map_or(0, |n| n.parse().unwrap());
        let mut body = vec![0; length];
        self.0.read_exact(&mut body).unwrap();
        Some(Got { status: head[9..12].parse().unwrap(), head, body })
    }

    fn ask(&mut self, bytes: &[u8]) -> Got {
        self.0.write_all(bytes).unwrap();
        self.reply().expect("a reply")
    }
}

fn ask(at: SocketAddr, bytes: &[u8]) -> Got {
    Client::new(at).ask(bytes)
}

#[test]
fn lists_books_on_a_connection_that_stays() {
    serve(|at| {
        let mut c = Client::new(at);
        let r = c.ask(&head("GET /api/books", ""));
        assert_eq!(r.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["free"], 1_000_000);
        assert_eq!(v["books"][0]["file"], "a b.txt");
        assert_eq!(v["books"][0]["kind"], "text");
        assert!(v["books"][1]["problem"].is_string());
        assert_eq!(c.ask(&head("GET /api/books/a%20b.txt", "")).status, 200);
        assert_eq!(c.ask(&head("GET /api/books/a%20b.txt/cover", "")).status, 404);
        assert_eq!(c.ask(&head("POST /api/books", "Content-Length: 0\r\n")).status, 405);
        assert_eq!(c.ask(&head("GET /nothing", "")).status, 404);
        let r = c.ask(&head("GET /", "Connection: close\r\n"));
        assert!(r.head.contains("Content-Encoding: gzip") && r.head.contains("Content-Security-Policy: default-src 'self'"));
        assert!(c.reply().is_none(), "closed when asked");
    });
}

#[test]
fn a_book_arrives_however_its_cut_up() {
    let body: Vec<u8> = (0..50_000).map(|i| b'a' + (i % 26) as u8).collect();
    let mut all = head("PUT /api/books/%C3%89mile%20%E2%80%93%201.txt", &format!("Content-Length: {}\r\n", body.len()));
    all.extend(&body);
    all.extend(head("DELETE /api/books/a%20b.txt", "")); // on its heels
    for cut in [7, 1460, 20_000, all.len()] {
        let all = all.clone();
        let (books, refreshed) = serve(move |at| {
            let mut c = Client::new(at);
            for piece in all.chunks(cut) {
                c.0.write_all(piece).unwrap();
            }
            assert_eq!(c.reply().unwrap().status, 201);
            assert_eq!(c.reply().unwrap().status, 204);
        });
        assert!(refreshed);
        assert_eq!(books, ["bad.epub", "Émile – 1.txt"], "{cut}");
    }
}

#[test]
fn long_names_and_replacing() {
    let long = "é".repeat(200) + ".txt";
    let path = "%C3%A9".repeat(200) + ".txt";
    let (books, _) = serve(move |at| {
        let mut c = Client::new(at);
        let mut put = |name: &str| {
            let mut r = head(&format!("PUT /api/books/{name}"), "Content-Length: 3\r\n");
            r.extend(b"two");
            c.ask(&r)
        };
        assert_eq!(put(&path).status, 201);
        let r = put("A%20B.txt");
        assert!(r.status == 200 && r.has(r#""file":"a b.txt""#), "replaced");
    });
    assert_eq!(books, ["a b.txt", "bad.epub", long.as_str()]);
}

#[test]
fn a_refused_book_is_skipped_and_the_connection_goes_on() {
    let (books, _) = serve(|at| {
        let mut c = Client::new(at);
        let mut big = head("PUT /api/books/big.txt", "Content-Length: 1000001\r\n");
        big.extend(vec![b'x'; 1_000_001]);
        let r = c.ask(&big);
        assert!(r.status == 507 && r.has(r#"{"error":"full"}"#));
        let mut wrong = head("PUT /api/books/a.pdf", "Content-Length: 40000\r\n");
        wrong.extend(vec![b'x'; 40_000]);
        assert_eq!(c.ask(&wrong).status, 400);
        assert_eq!(c.ask(&head("GET /api/books", "")).status, 200);
    });
    assert_eq!(books, UNCHANGED);
}

#[test]
fn a_connection_lost_gives_up_its_book_only() {
    let (books, _) = serve(|at| {
        let mut c = Client::new(at);
        c.0.write_all(&head("PUT /api/books/new.txt", "Content-Length: 40000\r\n")).unwrap();
        c.0.write_all(&[b'x'; 20_000]).unwrap();
        let second = || {
            let mut r = head("PUT /api/books/second.txt", "Content-Length: 1\r\n");
            r.push(b'2');
            ask(at, &r)
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        let r = second();
        assert!(r.status == 409 && r.has("busy"), "and it didn't cancel the first");
        assert_eq!(second().status, 409);
        c.0.shutdown(Shutdown::Both).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(second().status, 201, "nothing left in the way");
    });
    assert_eq!(books, ["a b.txt", "bad.epub", "second.txt"]);
}

#[test]
fn other_sites_and_broken_requests_are_refused() {
    let (books, _) = serve(|at| {
        let status = |bytes: &[u8]| ask(at, bytes).status;
        assert_eq!(status(&head("DELETE /api/books/a%20b.txt", "Origin: http://evil.example\r\n")), 403);
        assert_eq!(status(b"DELETE /api/books/a%20b.txt HTTP/1.1\r\nHost: evil.example\r\nCookie: inkfall=secret\r\n\r\n"), 403);
        assert_eq!(status(b"GET / HTTP/1.1\r\n\r\n"), 403);
        assert_eq!(status(b"nonsense\r\n\r\n"), 400);
        assert_eq!(status(&head("PUT /api/books/c.txt", "")), 411);
        assert_eq!(status(&head("PUT /api/books/c.txt", "Transfer-Encoding: chunked\r\n")), 411);
        let mut two_lengths = head("PUT /api/books/c.txt", "Content-Length: 1\r\nContent-Length: 2\r\n");
        two_lengths.push(b'x');
        assert_eq!(status(&two_lengths), 400);
        let mut plus = head("PUT /api/books/c.txt", "Content-Length: +1\r\n");
        plus.push(b'x');
        assert_eq!(status(&plus), 400);
        assert_eq!(status(&head("PUT /api/books/c.txt", "Content-Length: 99999999999999999999\r\n")), 400);
        for (path, want) in [("/api/books/..%2Fx.txt", 400), ("/api/books/%zz", 404), ("/api/bookshelf", 404), ("/api/books/", 400)] {
            assert_eq!(status(&head(&format!("PUT {path}"), "Content-Length: 0\r\n")), want, "{path}");
        }
    });
    assert_eq!(books, UNCHANGED);
    // Its own page is fine.
    let (books, _) = serve(|at| assert_eq!(ask(at, &head("DELETE /api/books/a%20b.txt", "Origin: http://192.168.1.5\r\n")).status, 204));
    assert_eq!(books, ["bad.epub"]);
}

#[test]
fn signing_in_with_the_code() {
    let (books, _) = serve(|at| {
        let mut c = Client::new(at);
        let mut ask = |line: &str, body: &str| c.ask(format!("{line} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes());
        for line in ["GET /api/books", "GET /api/books/bad.epub/cover", "DELETE /api/books/bad.epub", "PUT /api/books/new.txt", "GET /api/other"] {
            let r = ask(line, "x");
            assert!(r.status == 401 && r.has(r#"{"error":"sign-in"}"#), "{line}: {}", r.head);
        }
        assert_eq!(ask("GET /", "").status, 200);
        assert_eq!(ask("GET /app.js?v=1", "").status, 200);
        assert_eq!(ask("POST /api/session", "{").status, 400);
        assert_eq!(ask("POST /api/session", &"x".repeat(5000)).status, 413);
        let r = ask("POST /api/session", r#"{"code":"123456"}"#);
        assert!(r.status == 401 && !r.head.contains("Set-Cookie"));
        let r = ask("POST /api/session", r#"{"code":"000007"}"#);
        assert!(r.status == 204 && r.head.contains("Set-Cookie: inkfall=secret;"), "{}", r.head);
    });
    assert_eq!(books, UNCHANGED);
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
