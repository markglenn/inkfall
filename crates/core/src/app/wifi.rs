//! Joining a Wi-Fi network: the networks saved in the reader, and the screen
//! that lists those in range and asks for a password.
//!
//! The radio is the runner's. It looks at what's wanted of it
//! ([`App::wants_wifi`]) after each event, and tells what came of it
//! ([`App::wifi_news`]).

use alloc::{boxed::Box, string::String, vec::Vec};
use core::fmt;

use lua_nostd::{Integer, Table};

use super::{App, Screen};
use crate::{
    cache::{Reader, Writer},
    controls::Action,
    display::RefreshMode,
    keyboard::{Keyboard, Pressed},
    storage::Storage,
};

/// Where the networks joined before are kept, with their passwords: in the
/// reader itself, never on the card, which can be lost or copied. One small
/// record, written only when a network is added, changed or forgotten.
pub trait Secrets {
    fn load(&mut self) -> Option<Vec<u8>>;
    /// Replace it, whole or not at all.
    fn save(&mut self, data: &[u8]);
}

/// Nowhere: they're forgotten when the reader restarts.
impl Secrets for () {
    fn load(&mut self) -> Option<Vec<u8>> {
        None
    }
    fn save(&mut self, _: &[u8]) {}
}

const MAGIC: &[u8; 4] = b"IKWF";
const MOST_SAVED: usize = 20;

/// A network in range.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub ssid: String,
    /// How strong it is, 1 to 4.
    pub bars: u8,
    /// It takes a password.
    pub secure: bool,
}

/// What to join a network with; no password for an open one.
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    pub ssid: String,
    pub password: String,
}

/// Without the password: this may end up in a log.
impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Login({:?})", self.ssid)
    }
}

/// What the app wants of the radio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WifiWanted {
    /// Nothing: it may go off, now or after a while. Say so when it does.
    Off,
    /// To stay as it is.
    On,
    /// A list of the networks in range.
    Scan,
    /// To join this network, leaving any other.
    Join(Login),
}

/// What the radio did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WifiNews {
    /// It's off, or lost the network it was on.
    Off,
    Found(Vec<Network>),
    /// On the network of this name, with an address.
    Joined(String),
    Refused { ssid: String, why: Refused },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    Password,
    /// Not in range any more.
    Gone,
    Other(String),
}

impl Refused {
    fn words(&self) -> &str {
        match self {
            Refused::Password => "The password wasn't accepted.",
            Refused::Gone => "It's out of range.",
            Refused::Other(why) => why,
        }
    }
}

#[derive(Default)]
enum Link {
    #[default]
    None,
    Joining(Login),
    Joined(String),
    Refused(String, Refused),
}

pub(super) struct Wifi {
    keep: Box<dyn Secrets>,
    /// The last one joined first.
    saved: Vec<Login>,
    /// The networks in range; `None` until looked for.
    found: Option<Vec<Network>>,
    link: Link,
}

/// What the Wi-Fi screen is doing.
pub(super) enum Step {
    /// The networks, `page` by page. `forget`: the saved one whose Forget
    /// was tapped once; again forgets it.
    List { page: usize, forget: Option<String> },
    Password { ssid: String, board: Keyboard, note: Option<&'static str> },
}

const LIST: Step = Step::List { page: 0, forget: None };

/// A line of the list.
struct Row {
    ssid: String,
    /// 0: saved, but not in range.
    bars: u8,
    secure: bool,
    saved: bool,
    joined: bool,
}

impl Wifi {
    fn login(&self, ssid: &str) -> Option<&Login> {
        self.saved.iter().find(|l| l.ssid == ssid)
    }

    pub(super) fn joined(&self) -> Option<&str> {
        match &self.link {
            Link::Joined(ssid) => Some(ssid),
            _ => None,
        }
    }

    /// Look again, and forget what went wrong before.
    fn look_again(&mut self) {
        self.found = None;
        if let Link::Refused(..) = self.link {
            self.link = Link::None;
        }
    }

    /// The network joined, then the saved ones, then the rest, each the
    /// strongest first.
    fn rows(&self) -> Vec<Row> {
        let Some(found) = &self.found else { return Vec::new() };
        let mut rows: Vec<Row> = Vec::new();
        let missing = self.saved.iter().map(|l| (l.ssid.as_str(), 0, !l.password.is_empty()));
        for (ssid, bars, secure) in found.iter().map(|n| (n.ssid.as_str(), n.bars, n.secure)).chain(missing) {
            // A network with several access points is listed once.
            match rows.iter_mut().find(|r| r.ssid == ssid) {
                Some(r) => r.bars = r.bars.max(bars),
                None if ssid.is_empty() => {} // hidden
                None => rows.push(Row { ssid: ssid.into(), bars, secure, saved: self.login(ssid).is_some(), joined: self.joined() == Some(ssid) }),
            }
        }
        rows.sort_by_key(|r| (!r.joined, !r.saved, core::cmp::Reverse(r.bars)));
        rows
    }
}

impl<S: Storage> App<S> {
    /// This runner has a radio: Wi-Fi is in the settings from now on, and
    /// Send books joins a network first. The networks joined are kept in
    /// `keep`.
    pub fn offer_wifi(&mut self, mut keep: Box<dyn Secrets>) {
        let read = |d: Vec<u8>| {
            let mut r = Reader::state(&d, MAGIC)?;
            (0..r.u16()?).map(|_| Some(Login { ssid: r.str()?, password: r.str()? })).collect::<Option<Vec<_>>>()
        };
        let saved = keep.load().and_then(read).unwrap_or_default();
        self.wifi = Some(Wifi { keep, saved, found: None, link: Link::None });
    }

    fn save_wifi(&mut self) {
        let Some(w) = &mut self.wifi else { return };
        w.saved.truncate(MOST_SAVED);
        let mut out = Writer::state(MAGIC);
        out.u16(w.saved.len() as u16);
        for l in &w.saved {
            out.str(&l.ssid);
            out.str(&l.password);
        }
        w.keep.save(&out.0);
    }

    /// Is the Wi-Fi screen showing (or under the quick menu)?
    fn choosing_wifi(&self) -> bool {
        match &self.screen {
            Screen::Quick { back, .. } => matches!(**back, Screen::Wifi { .. }),
            s => matches!(s, Screen::Wifi { .. }),
        }
    }

    /// What the radio should do now. Look after each event and each
    /// [`wifi_news`](Self::wifi_news).
    pub fn wants_wifi(&self) -> WifiWanted {
        let Some(w) = &self.wifi else { return WifiWanted::Off };
        let sending = self.sending();
        if !sending && !self.choosing_wifi() {
            return WifiWanted::Off;
        }
        match &w.link {
            Link::Joining(l) => WifiWanted::Join(l.clone()),
            Link::Joined(_) if sending => WifiWanted::On,
            _ if w.found.is_none() => WifiWanted::Scan,
            _ => WifiWanted::On,
        }
    }

    /// What the radio did. Returns a refresh if what's on screen changed.
    pub fn wifi_news(&mut self, news: WifiNews) -> Option<RefreshMode> {
        let shown = self.sending() || self.choosing_wifi();
        let w = self.wifi.as_mut()?;
        let mut joined = false;
        match news {
            WifiNews::Off => {
                w.found = None;
                w.link = Link::None;
            }
            WifiNews::Found(found) => {
                // On to the strongest one saved.
                let best = found.iter().filter(|n| w.login(&n.ssid).is_some()).max_by_key(|n| n.bars);
                if let (Link::None, Some(l)) = (&w.link, best.and_then(|n| w.login(&n.ssid))) {
                    w.link = Link::Joining(l.clone());
                }
                w.found = Some(found);
            }
            // Of a network not wanted any more: nothing.
            WifiNews::Joined(ref ssid) | WifiNews::Refused { ref ssid, .. } if !matches!(&w.link, Link::Joining(l) if l.ssid == *ssid) => return None,
            WifiNews::Joined(ssid) => {
                let Link::Joining(l) = core::mem::take(&mut w.link) else { return None };
                w.link = Link::Joined(ssid);
                if w.saved.first() != Some(&l) {
                    w.saved.retain(|s| s.ssid != l.ssid);
                    w.saved.insert(0, l);
                    self.save_wifi();
                }
                joined = true;
            }
            WifiNews::Refused { ssid, why } => {
                let Link::Joining(l) = core::mem::take(&mut w.link) else { return None };
                // Ask again, with what was typed.
                if let (Refused::Password, Screen::Wifi { step: step @ Step::List { .. }, .. }) = (&why, &mut self.screen) {
                    *step = Step::Password { ssid: ssid.clone(), board: Keyboard::new(&l.password), note: Some("The password wasn't accepted.") };
                }
                w.link = Link::Refused(ssid, why);
            }
        }
        // Send books was waiting for a network: back to it.
        if joined
            && let Screen::Wifi { step: Step::List { .. }, back } = &mut self.screen
            && matches!(**back, Screen::Send { .. })
        {
            let back = core::mem::replace(&mut **back, Screen::Library { anchor: 0 });
            self.screen = back;
            return Some(self.policy.decide(RefreshMode::Full));
        }
        shown.then(|| self.policy.decide(RefreshMode::Fast))
    }

    /// Before a screen that needs a network: look for one, if not on one.
    pub(super) fn need_wifi(&mut self) {
        if let Some(w) = &mut self.wifi
            && w.joined().is_none()
        {
            w.look_again();
        }
    }

    /// The Wi-Fi screen, over the one showing.
    pub(super) fn go_wifi(&mut self) -> Option<RefreshMode> {
        let w = self.wifi.as_mut()?;
        // Send books has just looked.
        if !matches!(self.screen, Screen::Send { .. }) {
            w.look_again();
        }
        let back = core::mem::replace(&mut self.screen, Screen::Library { anchor: 0 });
        self.screen = Screen::Wifi { step: LIST, back: Box::new(back) };
        Some(RefreshMode::Full)
    }

    pub(super) fn wifi_event(&mut self, action: Action) -> Option<RefreshMode> {
        let tap = match action {
            Action::Tap { x, y } => self.tap_action(x, y)?,
            Action::Back => String::from("back"),
            _ => String::new(),
        };
        let per = self.page_size_of("wifi_page_size", Table::new(), 6);
        let w = self.wifi.as_mut()?;
        let Screen::Wifi { step, back } = &mut self.screen else { return None };
        match step {
            Step::Password { ssid, board, note } => {
                if tap == "back" {
                    *step = LIST;
                    return Some(RefreshMode::Full);
                }
                let pressed = if let Action::Select = action { Pressed::Done } else { board.press(&tap)? };
                if pressed == Pressed::Text {
                    *note = None;
                }
                if pressed == Pressed::Done {
                    // What WPA takes; the radio would only say no.
                    if board.text().len() < 8 {
                        *note = Some("Wi-Fi passwords have at least 8 characters.");
                    } else {
                        w.link = Link::Joining(Login { ssid: core::mem::take(ssid), password: board.text().into() });
                        *step = LIST;
                        return Some(RefreshMode::Full);
                    }
                }
            }
            Step::List { page, forget } => {
                let asked = forget.take();
                let was_asked = asked.is_some();
                let rows = w.rows();
                let row = |n: &str| rows.get(n.parse::<usize>().ok()?);
                match action {
                    Action::Prev => *page = page.checked_sub(1)?,
                    Action::Next if (*page + 1) * per < rows.len() => *page += 1,
                    _ if tap == "back" => {
                        let back = core::mem::replace(&mut **back, Screen::Library { anchor: 0 });
                        self.screen = back;
                        return Some(RefreshMode::Full);
                    }
                    _ if tap == "scan" => {
                        *page = 0;
                        w.look_again();
                    }
                    _ => {
                        if let Some(r) = tap.strip_prefix("forget:").and_then(row) {
                            if asked.as_ref() != Some(&r.ssid) {
                                *forget = Some(r.ssid.clone());
                                return Some(RefreshMode::Fast);
                            }
                            w.saved.retain(|l| l.ssid != r.ssid);
                            // Off it too, if it's the one in use.
                            if r.joined || matches!(&w.link, Link::Joining(l) if l.ssid == r.ssid) {
                                w.link = Link::None;
                            }
                            *page = 0;
                            self.save_wifi();
                            return Some(RefreshMode::Fast);
                        }
                        let r = tap.strip_prefix("net:").and_then(row).filter(|r| !r.joined && r.bars > 0);
                        match r {
                            None => return was_asked.then_some(RefreshMode::Fast),
                            Some(r) if r.secure && !r.saved => {
                                *step = Step::Password { ssid: r.ssid.clone(), board: Keyboard::default(), note: None };
                                return Some(RefreshMode::Full);
                            }
                            Some(r) => {
                                let login = w.login(&r.ssid).cloned().unwrap_or_else(|| Login { ssid: r.ssid.clone(), password: String::new() });
                                w.link = Link::Joining(login);
                            }
                        }
                    }
                }
            }
        }
        Some(RefreshMode::Fast)
    }

    /// The Wi-Fi screen. A password asked for: `asking` (the network), the
    /// keyboard's state and a `note`. Else the page of `networks`, `count`
    /// and `first`, and what's going on: `looking`, `joining` (a name), or
    /// `refused` (a name) and `why`.
    pub(super) fn wifi_state(&self, step: &Step, over: &Screen<S::File>) -> Table {
        let mut t = Table::new();
        if let Step::Password { ssid, board, note } = step {
            t = board.state();
            t.set("asking", ssid.as_str()).set("note", *note);
        }
        t.set("battery", self.battery.map(|b| b as Integer)).set("back", if matches!(over, Screen::Send { .. }) { "send" } else { "settings" });
        let Some(w) = &self.wifi else { return t };
        if let Step::List { page, forget } = step {
            let rows = w.rows();
            let per = self.page_size_of("wifi_page_size", Table::new(), 6);
            // Fewer may be found the next time.
            let first = (page * per).min(rows.len().saturating_sub(1) / per * per);
            let mut list = Table::new();
            for (i, r) in rows.iter().enumerate().skip(first).take(per) {
                let mut n = Table::new();
                n.set("index", i as Integer)
                    .set("name", r.ssid.as_str())
                    .set("bars", r.bars as Integer)
                    .set("secure", r.secure)
                    .set("saved", r.saved)
                    .set("joined", r.joined)
                    .set("forget", forget.as_ref() == Some(&r.ssid));
                list.push(n);
            }
            t.set("networks", list).set("count", rows.len() as Integer).set("first", first as Integer + 1);
        }
        self.link_state(&mut t);
        t
    }

    /// How the connection is, for the Wi-Fi screen and Send books.
    pub(super) fn link_state(&self, t: &mut Table) {
        let Some(w) = &self.wifi else { return };
        t.set("looking", w.found.is_none());
        match &w.link {
            Link::None => {}
            Link::Joining(l) => {
                t.set("joining", l.ssid.as_str());
            }
            Link::Joined(ssid) => {
                t.set("network", ssid.as_str());
            }
            Link::Refused(ssid, why) => {
                t.set("refused", ssid.as_str()).set("why", why.words());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        Server,
        tests::{Mem, app, find_tap, screen_text, tap},
    };
    use super::*;
    use crate::input::Event;
    use alloc::{format, rc::Rc, vec};
    use core::cell::RefCell;

    /// The reader's own memory, there after a restart.
    #[derive(Clone, Default)]
    struct Inside(Rc<RefCell<Option<Vec<u8>>>>);

    impl Secrets for Inside {
        fn load(&mut self) -> Option<Vec<u8>> {
            self.0.borrow().clone()
        }
        fn save(&mut self, data: &[u8]) {
            *self.0.borrow_mut() = Some(data.to_vec());
        }
    }

    fn net(ssid: &str, bars: u8, secure: bool) -> Network {
        Network { ssid: ssid.into(), bars, secure }
    }

    fn around() -> WifiNews {
        WifiNews::Found(vec![net("Cafe", 2, false), net("Home", 1, true), net("Home", 3, true), net("", 4, true)])
    }

    fn shown(a: &App<Mem>) -> String {
        screen_text(&a.current_tree().unwrap())
    }

    fn keys(a: &mut App<Mem>, s: &str) {
        for c in s.chars() {
            tap(a, &format!("key:{c}"));
        }
    }

    fn login(ssid: &str, password: &str) -> Login {
        Login { ssid: ssid.into(), password: password.into() }
    }

    #[test]
    fn joins_a_network_from_the_settings() {
        let mut a = app();
        tap(&mut a, "nav:settings");
        assert!(find_tap(&a.current_tree().unwrap(), "nav:wifi").is_none(), "no radio");
        assert_eq!(a.wants_wifi(), WifiWanted::Off);
        let inside = Inside::default();
        a.offer_wifi(Box::new(inside.clone()));
        assert_eq!(a.wants_wifi(), WifiWanted::Off, "off until something needs it");
        tap(&mut a, "nav:wifi");
        assert_eq!(a.wants_wifi(), WifiWanted::Scan);
        assert!(shown(&a).contains("Looking for networks"));
        assert!(a.wifi_news(around()).is_some());
        assert_eq!(a.wants_wifi(), WifiWanted::On);
        let names: Vec<String> = a.wifi.as_ref().unwrap().rows().into_iter().map(|r| format!("{} {}", r.ssid, r.bars)).collect();
        assert_eq!(names, ["Home 3", "Cafe 2"], "once each, the strongest first; hidden ones aren't listed");

        tap(&mut a, "net:0");
        assert!(shown(&a).contains("Home"));
        keys(&mut a, "secret");
        tap(&mut a, "board:done");
        assert!(shown(&a).contains("at least 8"), "too short to try");
        assert_eq!(a.wants_wifi(), WifiWanted::On);
        keys(&mut a, "ly");
        tap(&mut a, "board:done");
        assert_eq!(a.wants_wifi(), WifiWanted::Join(login("Home", "secretly")));
        assert!(shown(&a).contains("Connecting to Home"));
        assert!(!format!("{:?}", a.wants_wifi()).contains("secretly"), "not for logs");
        // Wrong: asked again, with what was typed, and not saved.
        a.wifi_news(WifiNews::Refused { ssid: "Home".into(), why: Refused::Password });
        assert!(shown(&a).contains("wasn't accepted") && shown(&a).contains("secretly"));
        assert!(a.wifi.as_ref().unwrap().saved.is_empty());
        keys(&mut a, "x");
        tap(&mut a, "board:done");
        assert_eq!(a.wifi_news(WifiNews::Joined("Cafe".into())), None, "not the one wanted");
        assert!(a.wifi_news(WifiNews::Joined("Home".into())).is_some());
        assert!(shown(&a).contains("Connected"));

        // Saved: a new start joins it by itself, once it's in range.
        let mut b = app();
        b.offer_wifi(Box::new(inside));
        assert_eq!(b.wifi.as_ref().unwrap().saved, [login("Home", "secretlyx")]);
        // And not a word of it on the card.
        let has = |d: &[u8], w: &[u8]| d.windows(w.len()).any(|x| x == w);
        assert!(a.storage.1.borrow().iter().all(|(name, d)| name != "wifi" && !has(d, b"secretly") && !has(d, b"Home")));

        // Back in the settings, which name it; the radio may go off.
        a.handle(Event::Home);
        assert!(matches!(a.screen, Screen::Settings { .. }) && shown(&a).contains("Home"));
        assert_eq!(a.wants_wifi(), WifiWanted::Off);
        assert_eq!(a.wifi_news(WifiNews::Off), None);
        tap(&mut a, "nav:wifi");
        a.wifi_news(WifiNews::Found(vec![net("Cafe", 4, false)]));
        assert_eq!(a.wants_wifi(), WifiWanted::On, "never on to one not joined before");
        assert!(shown(&a).contains("Not in range"));
        // Forget: asked for twice, another tap calls it off.
        tap(&mut a, "forget:0");
        tap(&mut a, "net:0");
        tap(&mut a, "forget:0");
        assert_eq!(a.wifi.as_ref().unwrap().saved.len(), 1);
        tap(&mut a, "forget:0");
        assert!(a.wifi.as_ref().unwrap().saved.is_empty() && !shown(&a).contains("Home"));
        // An open one is joined without asking.
        tap(&mut a, "net:0");
        assert_eq!(a.wants_wifi(), WifiWanted::Join(login("Cafe", "")));
        a.wifi_news(WifiNews::Refused { ssid: "Cafe".into(), why: Refused::Other("It gave no address.".into()) });
        assert!(shown(&a).contains("It gave no address."));
    }

    #[test]
    fn send_books_joins_a_network_first() {
        let mut a = app();
        a.offer_wifi(Box::new(()));
        a.set_server(Server::Off);
        tap(&mut a, "nav:send");
        assert!(a.wants_wifi() == WifiWanted::Scan && !a.wants_server());
        assert!(shown(&a).contains("Looking for a network"));
        a.wifi_news(around());
        assert!(shown(&a).contains("Choose a network"));
        tap(&mut a, "nav:wifi");
        assert_eq!(a.wants_wifi(), WifiWanted::On, "it has just looked");
        tap(&mut a, "net:0");
        keys(&mut a, "password");
        tap(&mut a, "board:done");
        // On it: back to Send books by itself, and the server's turn.
        assert_eq!(a.wifi_news(WifiNews::Joined("Home".into())), Some(RefreshMode::Full));
        assert!(matches!(a.screen, Screen::Send { .. }) && a.wants_server());
        assert_eq!(a.wants_wifi(), WifiWanted::On);
        a.set_server(Server::On { address: "10.0.0.7".into(), name: None, code: "123456".into() });
        assert!(shown(&a).contains("10.0.0.7") && shown(&a).contains("Home"));

        // Lost: no server; it looks, and joins it again by itself.
        a.wifi_news(WifiNews::Off);
        assert!(!a.wants_server() && a.wants_wifi() == WifiWanted::Scan);
        a.set_server(Server::Off);
        a.wifi_news(around());
        assert_eq!(a.wants_wifi(), WifiWanted::Join(login("Home", "password")));
        assert!(shown(&a).contains("Connecting to Home"));
        // Asleep it's off.
        a.handle(Event::Sleep);
        assert_eq!(a.wants_wifi(), WifiWanted::Off);
        a.wifi_news(WifiNews::Off);
        a.handle(Event::Power);
        assert_eq!(a.wants_wifi(), WifiWanted::Scan);
        a.wifi_news(around());
        a.wifi_news(WifiNews::Refused { ssid: "Home".into(), why: Refused::Password });
        assert!(shown(&a).contains("wasn't accepted") && find_tap(&a.current_tree().unwrap(), "nav:wifi").is_some());
    }

    #[test]
    fn long_lists_have_pages() {
        let mut a = app();
        a.offer_wifi(Box::new(()));
        tap(&mut a, "nav:settings");
        tap(&mut a, "nav:wifi");
        a.wifi_news(WifiNews::Found((0..23).map(|i| net(&format!("Net {i:02}"), 1, true)).collect()));
        let mut seen = 0;
        loop {
            seen += shown(&a).lines().filter(|l| l.starts_with("Net ")).count();
            if a.handle(Event::Next).is_none() {
                break;
            }
        }
        assert_eq!(seen, 23, "each on one page");
        // From Settings opened in a book, all the way out.
        a.handle(Event::Hold(crate::input::Button::Home));
        assert!(matches!(a.screen, Screen::Library { .. }));
    }
}
