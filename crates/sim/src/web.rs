//! The reader's web server on the PC's network: `--web PORT`, on this
//! machine only (127.0.0.1). The server itself is `inkfall-web`; this
//! passes bytes between its connections and sockets, between frames.

use std::{
    io::{ErrorKind, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    time::{Duration, Instant},
};

use inkfall_core::{app::App, display::RefreshMode, storage::Storage};
use inkfall_web::Connection;

/// A browser opens six at most.
const MAX_CONNECTIONS: usize = 8;
/// One that says nothing for this long is closed.
const QUIET: Duration = Duration::from_secs(30);

pub struct Web {
    listener: TcpListener,
    open: Vec<(TcpStream, Connection, Instant)>,
}

impl Web {
    pub fn listen(port: u16) -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        listener.set_nonblocking(true)?;
        Ok(Self { listener, open: Vec::new() })
    }

    pub fn port(&self) -> u16 {
        self.listener.local_addr().map_or(0, |a| a.port())
    }

    /// Serve what has arrived, for about `time`. Returns the refresh to
    /// perform, if the screen changed, and whether there was anything to do
    /// (then call again soon).
    pub fn serve<S: Storage>(&mut self, app: &mut App<S>, time: Duration) -> (Option<RefreshMode>, bool) {
        let start = Instant::now();
        let mut worked = false;
        while self.open.len() < MAX_CONNECTIONS
            && let Ok((s, _)) = self.listener.accept()
        {
            worked = true;
            if s.set_nonblocking(true).is_ok() {
                self.open.push((s, Connection::new(), Instant::now()));
            }
        }
        let mut buf = vec![0; 64 * 1024];
        let mut refresh = None;
        self.open.retain_mut(|(s, c, last)| {
            loop {
                match exchange(s, c, &mut buf, app) {
                    Ok(Some(r)) => {
                        worked = true;
                        *last = Instant::now();
                        if refresh != Some(RefreshMode::Full) {
                            refresh = r.or(refresh);
                        }
                    }
                    Ok(None) if last.elapsed() < QUIET => return true,
                    _ => {
                        c.closed(app);
                        return false;
                    }
                }
                if start.elapsed() >= time {
                    return true;
                }
            }
        });
        (refresh, worked)
    }
}

/// Send what's to send, or else receive some. `None` if neither can go on
/// now; an error if the connection is over.
fn exchange<S: Storage>(s: &mut TcpStream, c: &mut Connection, buf: &mut [u8], app: &mut App<S>) -> std::io::Result<Option<Option<RefreshMode>>> {
    let moved = if c.output().is_empty() {
        if c.done() {
            return Err(ErrorKind::ConnectionAborted.into());
        }
        s.read(buf)
    } else {
        s.write(c.output()).inspect(|&n| {
            c.output().drain(..n);
        }).map(|n| if n == 0 { 0 } else { usize::MAX })
    };
    match moved {
        Ok(0) => Err(ErrorKind::ConnectionReset.into()),
        Ok(usize::MAX) => Ok(Some(None)),
        Ok(n) => Ok(Some(c.receive(&buf[..n], app))),
        Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Ok(None),
        Err(e) => Err(e),
    }
}
