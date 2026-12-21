//! The second core: one worker for heavy background jobs, one at a time, so
//! they never hold up a page turn on the first. Pages are counted here
//! (`inkfall_core::count`): the worker has its own card handle and fonts, and
//! hears from the app only through [`LINE`]. With nothing to do, the core
//! sleeps.

use alloc::string::String;
use core::sync::atomic::{AtomicUsize, Ordering};

use embassy_executor::Spawner;
use embassy_time::Instant;
use esp_hal::peripherals::CPU_CTRL;
use esp_hal::system::Stack;
use inkfall_core::count::{CountLine, CountService, Counted, ToWorker, Worker};
use inkfall_core::link::RemoteCard;
use log::info;
use static_cell::{ConstStaticCell, StaticCell};

use super::link::Card;

/// Between the app and the worker.
pub static LINE: CountLine = CountLine::new();

/// Internal RAM, taken from what is otherwise the first core's stack.
const STACK_SIZE: usize = 64 * 1024;
static STACK: ConstStaticCell<Stack<STACK_SIZE>> = ConstStaticCell::new(Stack::new());
/// Where [`STACK`] starts, once painted.
static STACK_LOW: AtomicUsize = AtomicUsize::new(0);

/// Start the core and its worker. Call once, with the card's link up.
pub fn start(cpu: CPU_CTRL<'static>) {
    let stack = STACK.take();
    let low = stack.bottom() as usize;
    super::paint(low, low + STACK_SIZE);
    STACK_LOW.store(low, Ordering::Relaxed);
    esp_rtos::start_second_core(cpu, stack, || {
        static EXECUTOR: StaticCell<esp_rtos::embassy::Executor> = StaticCell::new();
        EXECUTOR.init(esp_rtos::embassy::Executor::new()).run(|spawner: Spawner| {
            spawner.spawn(count().expect("started once"));
        })
    });
}

#[embassy_executor::task]
async fn count() {
    LINE.work(&mut Worker::new(RemoteCard::new(Card::new()))).await
}

/// (deepest use of the core's stack so far, its size), in bytes.
pub fn stack_peak() -> (usize, usize) {
    let low = STACK_LOW.load(Ordering::Relaxed);
    if low == 0 { (0, STACK_SIZE) } else { super::painted_peak(low, low + STACK_SIZE) }
}

/// [`LINE`], logging what goes over it.
#[derive(Default)]
pub struct Counting {
    asked: Option<(u32, Instant)>,
}

impl CountService for Counting {
    fn send(&mut self, msg: ToWorker) {
        match &msg {
            ToWorker::Count(r) => {
                info!("core 1: counting {}", r.file);
                self.asked = Some((r.id, Instant::now()));
            }
            ToWorker::Cancel => info!("core 1: told to stop"),
            ToWorker::Pause(_) => {} // around every event
        }
        (&LINE).send(msg);
    }

    fn poll(&mut self) -> Option<Counted> {
        let done = (&LINE).poll()?;
        let pages = done.counts.as_ref().map_or(String::from("no"), |c| alloc::format!("{}", c.total()));
        let ms = self.asked.filter(|(id, _)| *id == done.id).map_or(0, |(_, t)| t.elapsed().as_millis());
        info!("core 1: {} has {pages} pages, counted in {ms} ms", done.file);
        Some(done)
    }
}
