//! The reader's web server on the PC's network: `--web PORT`, on this
//! machine only (127.0.0.1). The server is `inkfall-web`, run by tokio on a
//! thread of its own, as embassy will on the device; what it asks of the app
//! comes to the main loop as messages.

use std::{
    future::Future,
    io::Read,
    net::{Ipv4Addr, TcpListener},
    pin::Pin,
    rc::Rc,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use inkfall_core::{app::App, display::RefreshMode, storage::Storage};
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
        std::thread::Builder::new().name("web".into()).spawn(move || {
            tokio::task::LocalSet::new().block_on(&rt, async {
                if let Err(e) = serve(listener, link, access).await {
                    eprintln!("web server: {e}");
                }
            });
        })?;
        Ok(Self { asked, port, code })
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
