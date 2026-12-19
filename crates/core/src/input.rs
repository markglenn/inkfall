//! Input events, already mapped from raw hardware (GPIO buttons, GT911 touch)
//! into logical portrait coordinates.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Left side button (GPIO0).
    Prev,
    /// Right side button (GPIO7).
    Next,
    /// Power button (GPIO3), short press.
    Power,
    /// Capacitive home pad (GT911 key bit).
    Home,
    /// Go to sleep (the runner decides when: a long press of Power, or
    /// idle time). Shows the sleep screen; the next event wakes.
    Sleep,
    /// Touch, in logical coordinates (0..480, 0..800).
    Tap { x: u16, y: u16 },
    /// A touch that moved: down at (`x0`, `y0`), lifted at (`x1`, `y1`).
    /// The runner sends it instead of a tap once the finger has moved
    /// more than a few pixels.
    Swipe { x0: u16, y0: u16, x1: u16, y1: u16 },
}

impl Event {
    /// A swipe down from the top edge of the screen (it opens the quick menu).
    pub fn pulls_down(self) -> bool {
        matches!(self, Event::Swipe { x0, y0, x1, y1 }
            if y0 < 64 && y1 >= y0 + 80 && (y1 - y0) > x0.abs_diff(x1))
    }

    /// A swipe mostly sideways, far enough to turn a page: `Some(true)`
    /// right to left (onwards), `Some(false)` left to right (back).
    pub fn swipe_pages(self) -> Option<bool> {
        match self {
            Event::Swipe { x0, y0, x1, y1 } if x0.abs_diff(x1) >= 60 && x0.abs_diff(x1) > y0.abs_diff(y1) => Some(x1 < x0),
            _ => None,
        }
    }

    /// A swipe mostly upwards (it closes the quick menu).
    pub fn pushes_up(self) -> bool {
        matches!(self, Event::Swipe { x0, y0, x1, y1 }
            if y0 >= y1 + 60 && (y0 - y1) > x0.abs_diff(x1))
    }
}
