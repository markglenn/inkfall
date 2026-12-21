//! Page counting on a thread of its own (window mode), as the device will
//! count on its second core.

use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::host::DirStorage;

/// Page counting on a thread of its own, as the device will count on its
/// second core: an `inkfall_core::count::Worker` with its own card access
/// and fonts, reached only through messages.
pub struct ThreadCounting {
    to: std::sync::mpsc::Sender<inkfall_core::count::ToWorker>,
    from: std::sync::mpsc::Receiver<inkfall_core::count::Counted>,
}

impl ThreadCounting {
    /// Start the thread, counting books in card folder `sd`. It sets `wake`
    /// when a result is ready, as the second core will signal the first.
    pub fn spawn(sd: PathBuf, wake: Arc<AtomicBool>) -> Self {
        use std::sync::mpsc::{TryRecvError, channel};
        use std::time::{Duration, Instant};
        let (to, inbox) = channel();
        let (outbox, from) = channel();
        std::thread::Builder::new()
            .name("counting".into())
            .spawn(move || {
                let mut worker = inkfall_core::count::Worker::new(DirStorage(sd));
                loop {
                    // Nothing to do: wait for a message.
                    if !worker.busy() {
                        match inbox.recv() {
                            Ok(m) => worker.handle(m),
                            Err(_) => return,
                        }
                    }
                    loop {
                        match inbox.try_recv() {
                            Ok(m) => worker.handle(m),
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => return,
                        }
                    }
                    // In slices, so a cancel or pause is heard soon.
                    let t = Instant::now();
                    if let Some(done) = worker.step(&mut || t.elapsed() >= Duration::from_millis(20))
                    {
                        if outbox.send(done).is_err() {
                            return;
                        }
                        wake.store(true, Ordering::Release);
                    }
                }
            })
            .expect("starting the counting thread");
        Self { to, from }
    }
}

impl inkfall_core::count::CountService for ThreadCounting {
    fn send(&mut self, msg: inkfall_core::count::ToWorker) {
        let _ = self.to.send(msg);
    }
    fn poll(&mut self) -> Option<inkfall_core::count::Counted> {
        self.from.try_recv().ok()
    }
}
