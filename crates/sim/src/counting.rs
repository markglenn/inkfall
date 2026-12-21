//! Page counting on a thread of its own (window mode), as the firmware
//! counts on its second core: the same worker, over the same line, run by
//! embassy on both.

use std::path::PathBuf;

use embassy_executor::Executor;
use inkfall_core::count::{CountLine, Worker};

use crate::host::DirStorage;

/// Between the app and the worker.
pub static LINE: CountLine = CountLine::new();

/// Start the thread, counting books in card folder `sd`. Call once.
pub fn start(sd: PathBuf) {
    std::thread::Builder::new()
        .name("counting".into())
        .spawn(move || {
            let executor: &'static mut Executor = Box::leak(Box::new(Executor::new()));
            executor.run(|spawner| spawner.spawn(count(sd).expect("started once")));
        })
        .expect("starting the counting thread");
}

#[embassy_executor::task]
async fn count(sd: PathBuf) {
    LINE.work(&mut Worker::new(DirStorage(sd))).await
}
