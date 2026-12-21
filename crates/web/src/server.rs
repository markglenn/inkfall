//! The routes, on [`picoserve`]: it reads requests, keeps connections and
//! writes replies; the app answers through a [`Link`], as it runs elsewhere
//! (between frames, where nothing may wait).

use alloc::{boxed::Box, format, rc::Rc, string::String, vec, vec::Vec};
use core::{
    cell::RefCell,
    future::{Future, poll_fn},
    net::{Ipv4Addr, Ipv6Addr},
    pin::Pin,
};

use picoserve::{
    Config, KeepAlive, ResponseSent, Router, Timeouts,
    io::{Read, Write},
    request::{Path, Request, RequestParts},
    response::{Connection, Content, IntoResponse, Response, ResponseWriter, StatusCode},
    routing::{Layer, Next, PathDescription, PathRouter, RequestHandlerService, get_service},
    time::Duration,
};

use crate::{
    access::Access,
    api::{self, Answer, Ask, ErrorCode, Reply},
};

/// What each connection needs for a request's head (cookies included), and
/// for bodies on their way.
pub const HTTP_BUFFER: usize = 8 * 1024;
/// Connections served at once: a browser opens six at most.
pub const CONNECTIONS: usize = 8;
/// A book is handed to the app in pieces of this size.
const PIECE: usize = 16 * 1024;
/// The longest body but a book's.
const MAX_FORM: usize = 1024;

/// The page runs its own script only, and no site may frame it.
const PAGE_POLICY: &str =
    "default-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// How the server reaches the app, and the clock.
pub trait Link: Clone + 'static {
    /// Have the app do something (see [`api::answer`](crate::answer)); its
    /// answer, or `None` if it's gone. What's asked is done in order.
    fn ask(&self, ask: Ask) -> impl Future<Output = Option<Answer>>;
    /// Have it done, without waiting: a connection was lost.
    fn tell(&self, ask: Ask);
    /// Milliseconds on any clock that only goes forward.
    fn now(&self) -> u64;
    /// Done after `seconds`.
    fn wait(&self, seconds: u64) -> Pin<Box<dyn Future<Output = ()>>>;
}

/// How to serve [`router`]: connections kept, each closed once it's quiet
/// for half a minute.
pub fn config() -> Config {
    let quiet = Duration::from_secs(30);
    Config {
        timeouts: Timeouts { start_read_request: quiet, persistent_start_read_request: quiet, read_request: quiet, write: quiet },
        connection: KeepAlive::KeepAlive,
    }
}

/// What the routes share.
pub struct Shared<L> {
    link: L,
    access: RefCell<Access>,
}

/// Everything the server answers.
pub fn router<L: Link>(link: L, access: Access) -> Router<impl PathRouter> {
    // From the inside out: what isn't one of the page's files or signing in
    // needs the key, known to the server or not.
    Router::new()
        .route("/api/books", get_service(Asks(|(), _: &RequestParts| Ask::Books)))
        .route(
            ("/api/books", BookFile),
            get_service(Asks(|(file,), _: &RequestParts| Ask::Book(file))).put_service(Receive).delete_service(Asks(|(file,), _: &RequestParts| Ask::Delete(file))),
        )
        .route(
            ("/api/books", BookFile, "/cover"),
            get_service(Asks(|(file,), r: &RequestParts| Ask::Cover { file, version: query(r).strip_prefix("v=").unwrap_or("").into() })),
        )
        .layer(SignedIn)
        .route("/", get_service(PageFile("text/html; charset=utf-8", api::PAGE)))
        .route("/app.js", get_service(PageFile("text/javascript; charset=utf-8", api::SCRIPT)))
        .route("/app.css", get_service(PageFile("text/css; charset=utf-8", api::STYLE)))
        .route("/api/session", picoserve::routing::post_service(SignIn))
        .layer(OwnPage)
        .with_state(Rc::new(Shared { link, access: RefCell::new(access) }))
}

fn query<'r>(r: &RequestParts<'r>) -> &'r str {
    r.query().map_or("", |q| q.0)
}

/// A path's segment that is a book's file name. picoserve's own path
/// parameters stop at 128 bytes; file names go on to 255 letters.
#[derive(Clone, Copy, Debug)]
struct BookFile;

impl PathDescription<()> for BookFile {
    type NewPathParameters = (String,);

    fn parse_and_validate<'r, T, F: FnOnce((String,), Path<'r>) -> Result<T, (String,)>>(&self, (): (), path: Path<'r>, validate: F) -> Result<T, ()> {
        let (segment, rest) = path.split_first_segment().ok_or(())?;
        let file = segment.try_into_alloc_string().map_err(drop)?;
        validate((file,), rest).map_err(drop)
    }
}

// Replies ------------------------------------------------------------------

struct Bytes(Reply);

impl Content for Bytes {
    fn content_type(&self) -> &'static str {
        self.0.kind
    }
    fn content_length(&self) -> usize {
        self.0.body.len()
    }
    async fn write_content<W: Write>(self, mut writer: W) -> Result<(), W::Error> {
        writer.write_all(&self.0.body).await
    }
}

impl IntoResponse for Reply {
    async fn write_to<R: Read, W: ResponseWriter<Error = R::Error>>(mut self, connection: Connection<'_, R>, writer: W) -> Result<ResponseSent, W::Error> {
        let status = StatusCode::new(self.status);
        let cookie = self.cookie.take();
        let headers = [
            Some(("X-Content-Type-Options", "nosniff")),
            Some(("Cache-Control", if self.keep { "max-age=31536000, immutable" } else { "no-store" })),
            self.gzip.then_some(("Content-Encoding", "gzip")),
            self.kind.starts_with("text/html").then_some(("Content-Security-Policy", PAGE_POLICY)),
            cookie.as_deref().map(|c| ("Set-Cookie", c)),
        ];
        if self.kind.is_empty() {
            Response::empty(status).with_headers(headers).write_to(connection, writer).await
        } else {
            Response::new(status, Bytes(self)).with_headers(headers).write_to(connection, writer).await
        }
    }
}

/// The app is gone: the server is about to be too.
fn reply_of(a: Option<Answer>) -> Reply {
    match a {
        Some(Answer::Reply(r)) => r,
        _ => Reply::error(500, ErrorCode::Card),
    }
}

// Handlers -----------------------------------------------------------------

/// One of the page's files: its type, and it compressed. The page asks for
/// the others with their hash (`?v=`), so a new firmware's are other ones.
struct PageFile(&'static str, &'static [u8]);

impl<S> RequestHandlerService<S> for PageFile {
    async fn call_request_handler_service<R: Read, W: ResponseWriter<Error = R::Error>>(&self, _: &S, (): (), request: Request<'_, R>, writer: W) -> Result<ResponseSent, W::Error> {
        let reply = Reply { gzip: true, keep: query(&request.parts).starts_with("v="), ..Reply::new(200, self.0, self.1) };
        reply.write_to(request.body_connection.finalize().await?, writer).await
    }
}

/// Answered by the app at once: what to ask it, from the path and the rest.
struct Asks<F>(F);

impl<L: Link, P, F: Fn(P, &RequestParts) -> Ask> RequestHandlerService<Rc<Shared<L>>, P> for Asks<F> {
    async fn call_request_handler_service<R: Read, W: ResponseWriter<Error = R::Error>>(&self, s: &Rc<Shared<L>>, path: P, request: Request<'_, R>, writer: W) -> Result<ResponseSent, W::Error> {
        let reply = reply_of(s.link.ask((self.0)(path, &request.parts)).await);
        reply.write_to(request.body_connection.finalize().await?, writer).await
    }
}

struct SignIn;

impl<L: Link> RequestHandlerService<Rc<Shared<L>>> for SignIn {
    async fn call_request_handler_service<R: Read, W: ResponseWriter<Error = R::Error>>(&self, s: &Rc<Shared<L>>, (): (), mut request: Request<'_, R>, writer: W) -> Result<ResponseSent, W::Error> {
        let body = request.body_connection.body();
        let reply = if body.content_length() > MAX_FORM {
            Reply::error(413, ErrorCode::Request)
        } else {
            match body.read_all().await {
                Ok(body) => {
                    let mut access = s.access.borrow_mut();
                    access.set_time(s.link.now());
                    api::sign_in(&mut access, body)
                }
                Err(_) => Reply::error(400, ErrorCode::Request),
            }
        };
        reply.write_to(request.body_connection.finalize().await?, writer).await
    }
}

/// Has the app give up on the book being received, unless it's
/// [`over`](Self::over): the connection may be lost at any await.
struct Receiving<L: Link>(Option<L>);

impl<L: Link> Receiving<L> {
    fn over(&mut self) {
        self.0 = None;
    }
}

impl<L: Link> Drop for Receiving<L> {
    fn drop(&mut self) {
        if let Some(l) = &self.0 {
            l.tell(Ask::Cancel);
        }
    }
}

/// `PUT`: the body is the book.
struct Receive;

impl<L: Link> RequestHandlerService<Rc<Shared<L>>, (String,)> for Receive {
    async fn call_request_handler_service<R: Read, W: ResponseWriter<Error = R::Error>>(&self, s: &Rc<Shared<L>>, (name,): (String,), mut request: Request<'_, R>, writer: W) -> Result<ResponseSent, W::Error> {
        let link = &s.link;
        // picoserve times the whole request, which is right for a small one:
        // here it's each piece that has to come in time.
        let quiet = Rc::new(RefCell::new(link.wait(30)));
        let signal = quiet.clone();
        let mut body = request.body_connection.body().reader().with_different_timeout_signal(poll_fn(move |cx| signal.borrow_mut().as_mut().poll(cx)));
        let mut left = body.content_length();

        // `None` while all is well; then the reply that says why not.
        let mut receiving = Receiving(None);
        let (mut refused, new) = match link.ask(Ask::Start { name: name.clone(), size: left as u64 }).await {
            Some(Answer::Go { new }) => {
                receiving.0 = Some(link.clone());
                (None, new)
            }
            a => (Some(reply_of(a)), false),
        };
        // A book refused is read to its end all the same: browsers listen
        // only once they've sent it, and what's left would be taken for the
        // next request.
        let mut piece = vec![0; PIECE.min(left)];
        while left > 0 {
            *quiet.borrow_mut() = link.wait(30);
            let want = PIECE.min(left);
            let mut got = 0;
            while got < want {
                match body.read(&mut piece[got..want]).await? {
                    0 => break,
                    n => got += n,
                }
            }
            if got < want {
                // Hung up: nobody to tell, but the reply finds that out.
                refused.get_or_insert_with(|| Reply::error(400, ErrorCode::Size));
                break;
            }
            left -= want;
            if refused.is_none() {
                match link.ask(Ask::Piece(Vec::from(&piece[..want]))).await {
                    Some(Answer::Go { .. }) => {}
                    a => {
                        receiving.over(); // the app gave it up itself
                        refused = Some(reply_of(a));
                    }
                }
            }
        }
        let reply = match refused {
            Some(r) => r,
            None => {
                receiving.over();
                reply_of(link.ask(Ask::Finish { name, new }).await)
            }
        };
        drop(receiving);
        reply.write_to(request.body_connection.finalize().await?, writer).await
    }
}

// Who may ask ----------------------------------------------------------------

/// Lets through browsers that have signed in.
struct SignedIn;

impl<L: Link, P> Layer<Rc<Shared<L>>, P> for SignedIn {
    type NextState = Rc<Shared<L>>;
    type NextPathParameters = P;

    async fn call_layer<'a, R: Read + 'a, N: Next<'a, R, Rc<Shared<L>>, P>, W: ResponseWriter<Error = R::Error>>(&self, next: N, s: &Rc<Shared<L>>, path: P, parts: RequestParts<'_>, writer: W) -> Result<ResponseSent, W::Error> {
        let known = parts.headers().get("Cookie").and_then(|c| c.as_str().ok()).is_some_and(|c| s.access.borrow().knows(c));
        if known {
            return next.run(s, path, writer).await;
        }
        Reply::error(401, ErrorCode::SignIn).write_to(next.into_connection().await?, writer).await
    }
}

/// Lets through requests that make sense and come from the reader's own
/// page (see [`problem`]).
struct OwnPage;

impl<S, P> Layer<S, P> for OwnPage {
    type NextState = S;
    type NextPathParameters = P;

    async fn call_layer<'a, R: Read + 'a, N: Next<'a, R, S, P>, W: ResponseWriter<Error = R::Error>>(&self, next: N, s: &S, path: P, parts: RequestParts<'_>, writer: W) -> Result<ResponseSent, W::Error> {
        match problem(&parts) {
            None => next.run(s, path, writer).await,
            Some(status) => Reply::error(status, ErrorCode::Request).write_to(next.into_connection().await?, writer).await,
        }
    }
}

/// The status to refuse a request with, if it's another site's, or its
/// length isn't plain (picoserve takes one it can't read for none).
fn problem(r: &RequestParts) -> Option<u16> {
    let (mut host, mut origin, mut length) = (None, None, None);
    for (name, value) in r.headers().iter() {
        if name == "Transfer-Encoding" {
            return Some(411);
        }
        let which = if name == "Host" {
            &mut host
        } else if name == "Origin" {
            &mut origin
        } else if name == "Content-Length" {
            &mut length
        } else {
            continue;
        };
        let Ok(value) = value.as_str() else { return Some(400) };
        if which.replace(value).is_some_and(|was| was != value) {
            return Some(400);
        }
    }
    if length.is_some_and(|l| !l.bytes().all(|b| b.is_ascii_digit()) || l.parse::<usize>().is_err()) {
        return Some(400);
    }
    let Some(host) = host.filter(|h| own_host(h)) else { return Some(403) };
    if origin.is_some_and(|o| o != format!("http://{host}")) {
        return Some(403);
    }
    (r.method() == "PUT" && length.is_none()).then_some(411)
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

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
