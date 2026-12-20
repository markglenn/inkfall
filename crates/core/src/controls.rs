//! Controls: what an input event does, as an [`Action`], given where it
//! happens ([`Context`]) and the controls settings. Screens act on actions,
//! not on buttons, so remapping a button is one change here.

use crate::{
    display::{HEIGHT, WIDTH},
    input::{Button, Event},
    settings::{HomeHold, HomeKey, LongPress, PowerKey, Settings, TapZones},
};

/// What the reader asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Turn the page forward, or move the focus to the next item.
    Next,
    /// Turn back, or move the focus to the previous item.
    Prev,
    /// Choose the item with the focus.
    Select,
    /// One level back: a book to its detail page (or the library, for
    /// plain text), a menu to its book, a list to the menu it came from.
    /// In the library, the next tab.
    Back,
    /// Straight to the library, from anywhere.
    Library,
    /// The book's menu.
    Menu,
    /// Open the quick menu, or close it.
    QuickMenu,
    /// Bookmark the page, or remove its bookmark.
    Bookmark,
    /// A full refresh, to clear ghosting.
    Refresh,
    Sleep,
    /// Look up the word under (`x`, `y`) in the dictionaries.
    LookUp { x: u16, y: u16 },
    /// A tap the screen resolves itself: what its script put there, or on
    /// a page links, images and the corners before [`page_tap`].
    Tap { x: u16, y: u16 },
}

/// Where an event happens: each has its own table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    /// A page of a book.
    Reading,
    /// The quick menu.
    Quick,
    /// The library's shelf: sideways swipes turn its pages.
    Shelf,
    /// Any other screen: lists and menus.
    Menus,
}

/// What `ev` does in `ctx`, or nothing.
pub fn action(ev: Event, ctx: Context, s: &Settings) -> Option<Action> {
    let (next, prev) = if s.swap_buttons { (Action::Prev, Action::Next) } else { (Action::Next, Action::Prev) };
    Some(match ev {
        Event::Next | Event::Hold(Button::Next) => next,
        Event::Prev | Event::Hold(Button::Prev) => prev,
        Event::Power => match (ctx, s.power()) {
            (Context::Reading, PowerKey::Menu) => Action::Menu,
            (Context::Reading, PowerKey::NextPage) => Action::Next,
            _ => Action::Select,
        },
        Event::Hold(Button::Power) | Event::Sleep => Action::Sleep,
        Event::Home => match s.home() {
            HomeKey::Back => Action::Back,
            HomeKey::Library => Action::Library,
            HomeKey::QuickMenu => Action::QuickMenu,
        },
        Event::Hold(Button::Home) => match s.home_held() {
            HomeHold::Library => Action::Library,
            HomeHold::QuickMenu => Action::QuickMenu,
            HomeHold::Refresh => Action::Refresh,
            HomeHold::Nothing => return None,
        },
        Event::Tap { x, y } => Action::Tap { x, y },
        Event::HoldAt { x, y } => match ctx {
            Context::Reading => match s.long_press() {
                LongPress::LookUp => Action::LookUp { x, y },
                LongPress::Bookmark => Action::Bookmark,
                LongPress::Nothing => return None,
            },
            // Elsewhere a long touch is a tap.
            _ => Action::Tap { x, y },
        },
        Event::Swipe { .. } => match ctx {
            Context::Quick if ev.pushes_up() => Action::Back,
            Context::Quick => return None,
            _ if ev.pulls_down() => Action::QuickMenu,
            Context::Reading if s.swipes => match ev.swipe_pages()? {
                true => Action::Next,
                false => Action::Prev,
            },
            // The shelf turns whatever the setting (it's for book pages).
            Context::Shelf => match ev.swipe_pages()? {
                true => Action::Next,
                false => Action::Prev,
            },
            _ => return None,
        },
    })
}

/// What a tap on a page does once links, images and the corners are
/// ruled out: the middle opens the menu, the rest turns as the tap zones
/// say.
pub fn page_tap(x: u16, y: u16, s: &Settings) -> Action {
    if menu_zone(x, y) {
        return Action::Menu;
    }
    let forward = match s.zones() {
        TapZones::LeftThird => x as u32 >= WIDTH / 3,
        TapZones::Halves => x as u32 >= WIDTH / 2,
        TapZones::Forward => true,
    };
    if forward { Action::Next } else { Action::Prev }
}

/// The middle of a page (a third across, half down): taps there open the
/// book's menu.
pub fn menu_zone(x: u16, y: u16) -> bool {
    centre_column(x) && (HEIGHT / 4..HEIGHT * 3 / 4).contains(&(y as u32))
}

/// The middle third across: taps there don't turn pages. On an image they
/// open it, anywhere down the page.
pub fn centre_column(x: u16) -> bool {
    (WIDTH / 3..WIDTH * 2 / 3).contains(&(x as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_the_old_buttons() {
        let s = Settings::default();
        let r = |ev| action(ev, Context::Reading, &s);
        let m = |ev| action(ev, Context::Menus, &s);
        assert_eq!(r(Event::Next), Some(Action::Next));
        assert_eq!(r(Event::Power), Some(Action::Menu));
        assert_eq!(m(Event::Power), Some(Action::Select));
        assert_eq!(m(Event::Home), Some(Action::Back));
        assert_eq!(m(Event::Hold(Button::Home)), Some(Action::Library));
        assert_eq!(m(Event::Hold(Button::Power)), Some(Action::Sleep));
        assert_eq!(r(Event::HoldAt { x: 10, y: 10 }), Some(Action::LookUp { x: 10, y: 10 }));
        assert_eq!(m(Event::HoldAt { x: 10, y: 10 }), Some(Action::Tap { x: 10, y: 10 }));
        let down = Event::Swipe { x0: 240, y0: 4, x1: 240, y1: 360 };
        let up = Event::Swipe { x0: 240, y0: 500, x1: 240, y1: 100 };
        let left = Event::Swipe { x0: 400, y0: 400, x1: 100, y1: 420 };
        assert_eq!(r(down), Some(Action::QuickMenu));
        assert_eq!(action(up, Context::Quick, &s), Some(Action::Back));
        assert_eq!(action(down, Context::Quick, &s), None);
        assert_eq!(r(left), Some(Action::Next));
        assert_eq!(m(left), None, "sideways swipes only turn pages");
        assert_eq!(page_tap(10, 700, &s), Action::Prev);
        assert_eq!(page_tap(200, 700, &s), Action::Next);
        assert_eq!(page_tap(240, 400, &s), Action::Menu);
    }

    #[test]
    fn settings_remap() {
        let s = Settings { swap_buttons: true, power_key: 1, home_key: 2, home_hold: 3, tap_zones: 1, swipes: false, long_press: 1, ..Settings::default() };
        let r = |ev| action(ev, Context::Reading, &s);
        assert_eq!(r(Event::Next), Some(Action::Prev));
        assert_eq!(r(Event::Power), Some(Action::Next), "the swap is for Prev and Next only");
        assert_eq!(r(Event::Home), Some(Action::QuickMenu));
        assert_eq!(r(Event::Hold(Button::Home)), None);
        assert_eq!(r(Event::HoldAt { x: 10, y: 10 }), None);
        let mark = Settings { long_press: 0, ..s };
        assert_eq!(action(Event::HoldAt { x: 10, y: 10 }, Context::Reading, &mark), Some(Action::Bookmark));
        assert_eq!(r(Event::Swipe { x0: 400, y0: 400, x1: 100, y1: 420 }), None);
        assert_eq!(page_tap(200, 700, &s), Action::Prev);
        assert_eq!(page_tap(250, 700, &s), Action::Next);
        let fwd = Settings { tap_zones: 2, ..s };
        assert_eq!(page_tap(10, 700, &fwd), Action::Next);
    }
}
