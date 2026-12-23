//! The reader's web server on the PC's network, on this machine only
//! (127.0.0.1): on while Send books is open, or all along with `--web PORT`. The server is `inkfall-web`, run by tokio on a
//! thread of its own, as embassy will on the device; what it asks of the app
//! comes to the main loop as messages.

use std::{
    future::Future,
    io::Read,
    net::{Ipv4Addr, TcpListener, TcpStream},
    pin::Pin,
    rc::Rc,
    sync::{Arc, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use inkfall_core::{app::{App, Server}, display::RefreshMode, storage::Storage};
use inkfall_web::{Access, Answer, Ask, CONNECTIONS, HTTP_BUFFER, Link};
use tokio::sync::{Semaphore, oneshot};

/// Something asked of the app, and where the answer goes (if one's wanted).
type Message = (Ask, Option<oneshot::Sender<Answer>>);

#[derive(Clone)]
struct ToApp {
    app: mpsc::Sender<Message>,
    started: Instant,
}

impl Link for ToApp {
    async fn ask(&self, ask: Ask) -> Option<Answer> {
        let (to, answer) = oneshot::channel();
        self.app.send((ask, Some(to))).ok()?;
        answer.await.ok()
    }
    fn tell(&self, ask: Ask) {
        let _ = self.app.send((ask, None));
    }
    fn now(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
    fn wait(&self, seconds: u64) -> Pin<Box<dyn Future<Output = ()>>> {
        Box::pin(tokio::time::sleep(Duration::from_secs(seconds)))
    }
}

pub struct Web {
    asked: mpsc::Receiver<Message>,
    port: u16,
    code: String,
    /// Dropped (or sent), it stops the server's thread.
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

/// The port tried first; if it's taken, any other.
const PORT: u16 = 8080;

/// The server, turned on and off as the app wants.
pub struct Switch {
    pub web: Option<Web>,
    /// On from start to end: `--web`.
    pub always: bool,
}

impl Switch {
    /// Turn it on or off if the app wants that now. Call after each event,
    /// before drawing: what the screen shows is then up to date.
    pub fn follow<S: Storage>(&mut self, app: &mut App<S>) {
        match (app.wants_server() || self.always, &self.web) {
            (true, None) if app.server() == Some(&Server::Off) => {
                // macOS lets two programs have a port, one on every address and
                // one on this: ask whether anything answers there.
                let taken = TcpStream::connect((Ipv4Addr::LOCALHOST, PORT)).is_ok();
                let web = Web::listen(if taken { 0 } else { PORT }, app).or_else(|_| Web::listen(0, app));
                let now = match &web {
                    Ok(w) => w.state(),
                    Err(e) => Server::Failed(e.to_string()),
                };
                app.set_server(now);
                self.web = web.ok();
            }
            (false, on) => {
                if on.is_some() {
                    self.web = None; // stopped, its connections closed
                    app.cancel_upload();
                }
                app.set_server(Server::Off);
            }
            _ => {}
        }
    }
}

impl Drop for Web {
    fn drop(&mut self) {
        self.stop = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Web {
    pub fn listen<S: Storage>(port: u16, app: &mut App<S>) -> std::io::Result<Self> {
        let mut random = std::fs::File::open("/dev/urandom")?;
        let (mut code, mut key) = ([0; 4], [0; 16]);
        random.read_exact(&mut code)?;
        random.read_exact(&mut key)?;
        let access = Access::new(code, app.web_key(key));
        let code = access.code().to_owned();

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let (to, asked) = mpsc::channel();
        let link = ToApp { app: to, started: Instant::now() };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let (stop, stopped) = oneshot::channel();
        let thread = std::thread::Builder::new().name("web".into()).spawn(move || {
            tokio::task::LocalSet::new().block_on(&rt, async {
                tokio::select! {
                    r = serve(listener, link, access) => if let Err(e) = r {
                        eprintln!("web server: {e}");
                    },
                    _ = stopped => {}
                }
            });
        })?;
        Ok(Self { asked, port, code, stop: Some(stop), thread: Some(thread) })
    }

    /// What the reader shows. Not "localhost", which may be another
    /// program's port on IPv6.
    pub fn state(&self) -> Server {
        Server::On { address: format!("{}:{}", Ipv4Addr::LOCALHOST, self.port), name: None, code: self.code.clone() }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn code(&self) -> &str {
        &self.code
    }

    /// Wait up to `wait` for the server to ask something, then answer for
    /// about `time` as long as it keeps asking. Returns whether it
    /// asked anything (the app may have work since), and the refresh to
    /// perform, if the screen changed.
    pub fn answer<S: Storage>(&self, app: &mut App<S>, wait: Duration, time: Duration) -> (bool, Option<RefreshMode>) {
        let mut refresh = None;
        let mut next = self.asked.recv_timeout(wait).ok();
        let asked = next.is_some();
        let start = Instant::now();
        while let Some((ask, to)) = next {
            let (answer, r) = inkfall_web::answer(app, ask);
            if refresh != Some(RefreshMode::Full) {
                refresh = r.or(refresh);
            }
            if let Some(to) = to {
                let _ = to.send(answer); // the connection may be gone
            }
            // An upload's next piece is a moment behind.
            next = (start.elapsed() < time).then(|| self.asked.recv_timeout(Duration::from_millis(1)).ok()).flatten();
        }
        (asked, refresh)
    }
}

async fn serve(listener: TcpListener, link: ToApp, access: Access) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::from_std(listener)?;
    let router = Rc::new(inkfall_web::router(link, access));
    let config = Rc::new(inkfall_web::config());
    let room = Arc::new(Semaphore::new(CONNECTIONS));
    loop {
        let Ok(place) = room.clone().acquire_owned().await else { return Ok(()) };
        let Ok((socket, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await; // it hung up, or we're out of sockets
            continue;
        };
        let _ = socket.set_nodelay(true);
        let (router, config) = (router.clone(), config.clone());
        tokio::task::spawn_local(async move {
            let mut buffer = vec![0; HTTP_BUFFER];
            // An error is the browser's hanging up, or keeping quiet.
            let _ = picoserve::Server::new_tokio(&router, &config, &mut buffer).serve(socket).await;
            drop(place);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inkfall_core::{app::{BookFaces, Fonts}, font::Font, input::Event};
    use std::io::Write;

    struct Empty;
    impl Storage for Empty {
        type File = Vec<u8>;
        fn list_books(&mut self) -> Vec<String> {
            Vec::new()
        }
        fn read(&mut self, _: &str) -> Option<Vec<u8>> {
            None
        }
        fn open(&mut self, _: &str) -> Option<Vec<u8>> {
            None
        }
    }

    /// The server is up while Send books shows, and gone after, its port
    /// free and connections closed.
    #[test]
    fn follows_the_screen() {
        const FONT: &[u8] = include_bytes!("../../core/tests/fixtures/LiberationSans-Regular.ttf");
        let f = || Font::from_bytes(FONT).unwrap();
        let mut app = App::new(Empty, Fonts::new(f(), f(), BookFaces::regular(f())));
        let mut web = Switch { web: None, always: false };
        web.follow(&mut app);
        assert!(web.web.is_none() && app.server() == Some(&Server::Off));
        let mut codes = Vec::new();
        for _ in 0..2 {
            // The icon beside Settings, in the top right corner.
            let opened = (360..470).step_by(6).any(|x| {
                app.handle(Event::Tap { x, y: 38 });
                if !app.wants_server() {
                    app.handle(Event::Hold(inkfall_core::input::Button::Home));
                }
                app.wants_server()
            });
            assert!(opened, "Send books is offered");
            web.follow(&mut app);
            let port = web.web.as_ref().expect("on").port();
            let Some(Server::On { address, code, .. }) = app.server().cloned() else { panic!("the app wasn't told") };
            assert_eq!(address, format!("127.0.0.1:{port}"));
            codes.push(code);
            let at = (Ipv4Addr::LOCALHOST, port);
            let mut c = TcpStream::connect(at).unwrap();
            c.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
            let mut head = [0; 12];
            c.read_exact(&mut head).unwrap();
            assert_eq!(&head, b"HTTP/1.1 200");
            app.handle(Event::Home);
            web.follow(&mut app);
            assert!(web.web.is_none() && app.server() == Some(&Server::Off));
            assert!(TcpStream::connect(at).is_err(), "nobody listens any more");
            let _ = c.read_to_end(&mut Vec::new()); // ends: it was closed
        }
        assert_ne!(codes[0], codes[1], "a new code each time");
    }
}
