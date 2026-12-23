//! The second core: one worker for heavy background jobs, one at a time, so
//! they never hold up a page turn on the first. Pages are counted and
//! typefaces converted here (`inkfall_core::count`): the worker has its own
//! card handle and fonts, and hears from the app only through [`LINE`].
//! With nothing to do, the core sleeps.

use alloc::boxed::Box;
use alloc::string::String;
use core::sync::atomic::{AtomicUsize, Ordering};

use embassy_executor::Spawner;
use embassy_time::Instant;
use esp_hal::peripherals::CPU_CTRL;
use esp_hal::system::Stack;
use inkfall_core::count::{CountLine, CountService, FontState, FromWorker, ToWorker, Worker};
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
    let converter = inkfall_fontconv::vendored::VendoredConverter::default();
    LINE.work(&mut Worker::new(RemoteCard::new(Card::new())).converting(Box::new(converter))).await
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
    converting: Option<Instant>,
}

impl CountService for Counting {
    fn send(&mut self, msg: ToWorker) {
        match &msg {
            ToWorker::Count(r) => {
                info!("core 1: counting {}", r.file);
                self.asked = Some((r.id, Instant::now()));
            }
            ToWorker::Cancel => info!("core 1: told to stop"),
            ToWorker::Convert(name) => {
                info!("core 1: converting typeface {name}");
                self.converting = Some(Instant::now());
            }
            ToWorker::Pause(_) => {} // around every event
        }
        (&LINE).send(msg);
    }

    fn poll(&mut self) -> Option<FromWorker> {
        let news = (&LINE).poll()?;
        match &news {
            FromWorker::Counted(done) => {
                let pages = done.counts.as_ref().map_or(String::from("no"), |c| alloc::format!("{}", c.total()));
                let ms = self.asked.filter(|(id, _)| *id == done.id).map_or(0, |(_, t)| t.elapsed().as_millis());
                info!("core 1: {} has {pages} pages, counted in {ms} ms", done.file);
            }
            FromWorker::Font(f) => {
                let ms = self.converting.map_or(0, |t| t.elapsed().as_millis());
                match &f.state {
                    FontState::Percent(_) => return Some(news),
                    FontState::Done => info!("core 1: typeface {} converted in {ms} ms", f.name),
                    FontState::Failed(e) => info!("core 1: typeface {} not converted: {e}", f.name),
                }
                super::heap_stats();
            }
        }
        Some(news)
    }
}
