//! A made-up radio, to try the Wi-Fi screens with (`--wifi`): it finds a few
//! networks and joins some of them. Nothing touches the PC's own Wi-Fi.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use inkfall_core::{
    app::{App, Network, Refused, Secrets, WifiNews, WifiWanted},
    display::RefreshMode,
    storage::Storage,
};

/// Name, bars, and the password, if it takes one.
const AROUND: [(&str, u8, Option<&str>); 5] = [
    ("Lighthouse", 4, Some("inkfall123")),
    ("Corner Cafe", 3, None),
    ("Library Guest", 2, None),
    ("Neighbours 5G", 2, Some("not telling")),
    ("Shed", 1, Some("inkfall123")),
];

/// The reader's own flash, as a file beside the card's folder
/// (`sdcard-flash/wifi` for `sdcard`), not on the card.
pub struct Flash(PathBuf);

impl Flash {
    pub fn beside(card: &Path) -> Self {
        let mut name = card.canonicalize().unwrap_or_else(|_| card.into()).into_os_string();
        name.push("-flash");
        Self(PathBuf::from(name).join("wifi"))
    }
}

impl Secrets for Flash {
    fn load(&mut self) -> Option<Vec<u8>> {
        fs::read(&self.0).ok()
    }
    fn save(&mut self, data: &[u8]) {
        let part = self.0.with_extension("part");
        let done = fs::create_dir_all(self.0.parent().expect("a folder")).and_then(|_| fs::write(&part, data)).and_then(|_| fs::rename(&part, &self.0));
        if let Err(e) = done {
            eprintln!("saving the networks: {e}");
        }
    }
}

pub struct Radio {
    wanted: WifiWanted,
    /// When what's wanted is done.
    due: Option<Instant>,
    takes: Duration,
}

impl Radio {
    /// `takes`: how long it is over everything.
    pub fn new(takes: Duration) -> Self {
        Self { wanted: WifiWanted::Off, due: None, takes }
    }

    /// Do what the app wants, and tell it once done. Returns a refresh if
    /// the screen changed.
    pub fn follow<S: Storage>(&mut self, app: &mut App<S>) -> Option<RefreshMode> {
        let wanted = app.wants_wifi();
        if wanted != self.wanted {
            self.wanted = wanted;
            // It goes off at once; the device keeps it on a while.
            self.due = Some(Instant::now() + if self.wanted == WifiWanted::Off { Duration::ZERO } else { self.takes });
        }
        self.due.take_if(|t| *t <= Instant::now())?;
        let news = match &self.wanted {
            WifiWanted::On => return None,
            WifiWanted::Off => WifiNews::Off,
            WifiWanted::Scan => WifiNews::Found(AROUND.iter().map(|&(ssid, bars, password)| Network { ssid: ssid.into(), bars, secure: password.is_some() }).collect()),
            WifiWanted::Join(l) => {
                let ssid = l.ssid.clone();
                match AROUND.iter().find(|n| n.0 == ssid) {
                    None => WifiNews::Refused { ssid, why: Refused::Gone },
                    // One that never works out.
                    Some(("Library Guest", ..)) => WifiNews::Refused { ssid, why: Refused::Other("It gave the reader no address.".into()) },
                    Some((_, _, Some(password))) if *password != l.password => WifiNews::Refused { ssid, why: Refused::Password },
                    Some(_) => WifiNews::Joined(ssid),
                }
            }
        };
        app.wifi_news(news)
    }
}
