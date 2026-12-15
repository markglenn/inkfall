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
}
