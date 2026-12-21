//! What every runner (the simulator, QEMU, the device) does around the app,
//! kept here so they all behave the same and only the drivers differ:
//!
//! - [`Gestures`]: raw presses, releases and touches, with the time, become
//!   [`Event`]s: taps, swipes and holds, timed the same everywhere. A hold
//!   is sent as soon as its time is up, not on release.
//! - [`Frames`]: the frame on screen and the next one drawn ahead, and the
//!   order of work around a refresh and in idle time.
//!
//! A runner's loop, in outline:
//!
//! ```text
//! loop {
//!     wait for input or a worker's result, at most as long as
//!         frames.wait(&app, gestures.deadline()) says
//!     for each raw input: if let Some(ev) = gestures.feed(raw, now) { show(ev) }
//!     if let Some(ev) = gestures.poll(now) { show(ev) }
//!     app.set_time(now)
//!     if let Some(mode) = frames.idle(&mut app, out_of_time) { present(frames.shown(), mode) }
//! }
//! show(ev): app.set_time(now); if let Some(mode) = app.handle(ev) {
//!     frames.update(&mut app); present(frames.shown(), mode); frames.after_present(&mut app, out_of_time)
//! }
//! ```

use alloc::boxed::Box;

use crate::{
    app::App,
    display::{Framebuffer, RefreshMode},
    input::{Button, Event, HOLD_MS},
    storage::Storage,
};

/// A touch that moves this far (in pixels, either way) from where it went
/// down is a swipe, not a tap or a hold.
pub const SWIPE_MIN: u16 = 24;

/// Input as the hardware reports it, in logical portrait coordinates
/// (0..480, 0..800; the runner clamps and rotates).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Raw {
    ButtonDown(Button),
    ButtonUp(Button),
    TouchDown { x: u16, y: u16 },
    TouchMove { x: u16, y: u16 },
    TouchUp { x: u16, y: u16 },
}

/// Turns [`Raw`] input into [`Event`]s. Times are milliseconds from any
/// fixed start.
///
/// - Prev and Next send their event on press (page turns feel immediate).
/// - Power and Home can be held: [`Event::Hold`] once [`HOLD_MS`] is up, and
///   nothing on release; a shorter press sends the plain event on release.
/// - A touch that stays within [`SWIPE_MIN`] of where it went down sends
///   [`Event::HoldAt`] there once [`HOLD_MS`] is up, and nothing on lifting;
///   lifted sooner, it's a [`Event::Tap`] where it lifted. One that moves
///   further is a [`Event::Swipe`] on lifting, and never a hold.
#[derive(Debug, Default)]
pub struct Gestures {
    touch: Option<Touch>,
    button: Option<Pressed>,
}

#[derive(Debug)]
struct Touch {
    x0: u16,
    y0: u16,
    at: u64,
    moved: bool,
    held: bool,
}

#[derive(Debug)]
struct Pressed {
    button: Button,
    at: u64,
    held: bool,
}

fn holdable(b: Button) -> bool {
    matches!(b, Button::Power | Button::Home)
}

fn plain(b: Button) -> Event {
    match b {
        Button::Prev => Event::Prev,
        Button::Next => Event::Next,
        Button::Power => Event::Power,
        Button::Home => Event::Home,
    }
}

impl Gestures {
    pub const fn new() -> Self {
        Self { touch: None, button: None }
    }

    /// One raw input at `now`; the event it completes, if any.
    pub fn feed(&mut self, raw: Raw, now: u64) -> Option<Event> {
        match raw {
            Raw::ButtonDown(b) if holdable(b) => {
                // One holdable button at a time: a second press replaces the first.
                self.button = Some(Pressed { button: b, at: now, held: false });
                None
            }
            Raw::ButtonDown(b) => Some(plain(b)),
            Raw::ButtonUp(b) => match self.button.take_if(|p| p.button == b) {
                Some(Pressed { held: false, .. }) => Some(plain(b)),
                _ => None,
            },
            Raw::TouchDown { x, y } => {
                self.touch = Some(Touch { x0: x, y0: y, at: now, moved: false, held: false });
                None
            }
            Raw::TouchMove { x, y } => {
                if let Some(t) = &mut self.touch
                    && far(t.x0, t.y0, x, y)
                {
                    t.moved = true;
                }
                None
            }
            Raw::TouchUp { x, y } => match self.touch.take()? {
                Touch { held: true, .. } => None,
                t if t.moved || far(t.x0, t.y0, x, y) => Some(Event::Swipe { x0: t.x0, y0: t.y0, x1: x, y1: y }),
                _ => Some(Event::Tap { x, y }),
            },
        }
    }

    /// A hold whose time is up at `now`, once. Call by [`Self::deadline`].
    pub fn poll(&mut self, now: u64) -> Option<Event> {
        if let Some(p) = &mut self.button
            && !p.held
            && now >= p.at + HOLD_MS
        {
            p.held = true;
            return Some(Event::Hold(p.button));
        }
        if let Some(t) = &mut self.touch
            && !t.moved
            && !t.held
            && now >= t.at + HOLD_MS
        {
            t.held = true;
            return Some(Event::HoldAt { x: t.x0, y: t.y0 });
        }
        None
    }

    /// When [`Self::poll`] may next have a hold to send: wake by then.
    pub fn deadline(&self) -> Option<u64> {
        let b = self.button.as_ref().filter(|p| !p.held).map(|p| p.at + HOLD_MS);
        let t = self.touch.as_ref().filter(|t| !t.moved && !t.held).map(|t| t.at + HOLD_MS);
        match (b, t) {
            (Some(b), Some(t)) => Some(b.min(t)),
            (b, t) => b.or(t),
        }
    }
}

fn far(x0: u16, y0: u16, x1: u16, y1: u16) -> bool {
    x0.abs_diff(x1).max(y0.abs_diff(y1)) >= SWIPE_MIN
}

/// How long a runner may sleep: see [`Frames::wait`]. Input, and results
/// from work done elsewhere, wake it in any case.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Not at all: there's work to do.
    No,
    /// Until this time, on the clock given to [`App::set_time`].
    Until(u64),
    /// Until something wakes it.
    Forever,
}

impl Wait {
    /// The milliseconds left at `now`; `None` is forever.
    pub fn left(self, now: u64) -> Option<u64> {
        match self {
            Wait::No => Some(0),
            Wait::Until(t) => Some(t.saturating_sub(now)),
            Wait::Forever => None,
        }
    }
}

/// The frame on screen and a spare, where the next page is drawn ahead
/// while the panel refreshes. The runner allocates both (on the device, in
/// PSRAM) and presents [`Self::shown`] on its panel.
pub struct Frames {
    shown: Box<Framebuffer>,
    spare: Box<Framebuffer>,
    /// The last [`Self::idle`] found nothing left to do.
    settled: bool,
}

impl Frames {
    pub fn new(shown: Box<Framebuffer>, spare: Box<Framebuffer>) -> Self {
        Self { shown, spare, settled: false }
    }

    /// The frame to present.
    pub fn shown(&self) -> &Framebuffer {
        &self.shown
    }

    /// Draw the app's whole screen, as at start.
    pub fn render<S: Storage>(&mut self, app: &App<S>) {
        app.render(&mut self.shown);
    }

    /// After [`App::handle`] asked for a refresh: make [`Self::shown`] the
    /// new screen, the page drawn ahead if it's the one (a pointer swap),
    /// else rendered. Returns whether it was drawn ahead.
    pub fn update<S: Storage>(&mut self, app: &mut App<S>) -> bool {
        if app.prepared() {
            core::mem::swap(&mut self.shown, &mut self.spare);
            true
        } else {
            app.render(&mut self.shown);
            false
        }
    }

    /// Once the refresh has started (or, without a panel to overlap, has
    /// finished): background work the turn may need (saving the place,
    /// laying out the next document near the end of this one) until
    /// `out_of_time` (on the device, about when the refresh ends: input
    /// waits meanwhile), then the next page drawn ahead. Returns whether it
    /// was drawn.
    pub fn after_present<S: Storage>(&mut self, app: &mut App<S>, mut out_of_time: impl FnMut() -> bool) -> bool {
        app.tick_within(&mut out_of_time);
        app.draw_ahead(&mut self.spare)
    }

    /// Idle time: the app's background work in slices until `out_of_time`
    /// says stop, or, with none, the next page drawn ahead. Returns a
    /// refresh to present when the work changed the screen (already drawn
    /// in [`Self::shown`]). Call it after every wake-up and event, then ask
    /// [`Self::wait`] how long to sleep.
    pub fn idle<S: Storage>(&mut self, app: &mut App<S>, mut out_of_time: impl FnMut() -> bool) -> Option<RefreshMode> {
        self.settled = false;
        // Page counts from another core or thread, if it counts there.
        if let Some(mode) = app.collect() {
            app.render(&mut self.shown);
            return Some(mode);
        }
        if !app.busy() {
            app.draw_ahead(&mut self.spare);
            self.settled = true;
            return None;
        }
        while app.busy() && !out_of_time() {
            if let Some(mode) = app.tick_within(&mut out_of_time) {
                app.render(&mut self.shown);
                return Some(mode);
            }
        }
        None // not settled: the next page is drawn ahead next time
    }

    /// How long the runner may sleep after [`Self::idle`]: not at all while
    /// there's work left, else until the app's next timer or `hold`
    /// ([`Gestures::deadline`]), whichever is first.
    pub fn wait<S: Storage>(&self, app: &App<S>, hold: Option<u64>) -> Wait {
        if !self.settled || app.busy() {
            return Wait::No;
        }
        match (app.deadline(), hold) {
            (Some(a), Some(b)) => Wait::Until(a.min(b)),
            (a, b) => a.or(b).map_or(Wait::Forever, Wait::Until),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g() -> Gestures {
        Gestures::new()
    }

    #[test]
    fn a_still_touch_holds_when_the_time_is_up_not_on_lifting() {
        let mut g = g();
        assert_eq!(g.feed(Raw::TouchDown { x: 100, y: 300 }, 0), None);
        assert_eq!(g.deadline(), Some(HOLD_MS));
        assert_eq!(g.poll(HOLD_MS - 1), None);
        assert_eq!(g.feed(Raw::TouchMove { x: 105, y: 303 }, 300), None, "a small wobble is still");
        assert_eq!(g.poll(HOLD_MS), Some(Event::HoldAt { x: 100, y: 300 }));
        assert_eq!(g.poll(HOLD_MS + 50), None, "once");
        assert_eq!(g.deadline(), None);
        assert_eq!(g.feed(Raw::TouchUp { x: 104, y: 301 }, 2000), None, "lifting sends nothing");
    }

    #[test]
    fn short_touches_tap_and_moving_ones_swipe() {
        let mut g = g();
        g.feed(Raw::TouchDown { x: 10, y: 10 }, 0);
        assert_eq!(g.feed(Raw::TouchUp { x: 12, y: 11 }, 100), Some(Event::Tap { x: 12, y: 11 }));
        g.feed(Raw::TouchDown { x: 400, y: 400 }, 0);
        g.feed(Raw::TouchMove { x: 300, y: 405 }, 200);
        assert_eq!(g.deadline(), None, "moved: no hold");
        assert_eq!(g.poll(5000), None);
        // Slow swipes are swipes, even if they come back.
        assert_eq!(g.feed(Raw::TouchUp { x: 390, y: 400 }, 5000), Some(Event::Swipe { x0: 400, y0: 400, x1: 390, y1: 400 }));
        // A runner that reports no moves still gets swipes from the ends.
        g.feed(Raw::TouchDown { x: 240, y: 4 }, 0);
        assert_eq!(g.feed(Raw::TouchUp { x: 240, y: 360 }, 100), Some(Event::Swipe { x0: 240, y0: 4, x1: 240, y1: 360 }));
    }

    #[test]
    fn buttons_turn_on_press_and_power_and_home_hold() {
        let mut g = g();
        assert_eq!(g.feed(Raw::ButtonDown(Button::Next), 0), Some(Event::Next));
        assert_eq!(g.feed(Raw::ButtonUp(Button::Next), 900), None);
        assert_eq!(g.deadline(), None, "Prev and Next don't hold");
        assert_eq!(g.feed(Raw::ButtonDown(Button::Home), 0), None);
        assert_eq!(g.feed(Raw::ButtonUp(Button::Home), 200), Some(Event::Home), "short: on release");
        g.feed(Raw::ButtonDown(Button::Power), 1000);
        assert_eq!(g.poll(1000 + HOLD_MS), Some(Event::Hold(Button::Power)));
        assert_eq!(g.feed(Raw::ButtonUp(Button::Power), 3000), None, "held: nothing on release");
    }
}
