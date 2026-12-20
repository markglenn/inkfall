//! Reader settings: typeface, font size, text darkness, margins, line spacing, what the footer
//! shows, how often the panel does a full refresh, the frontlight, and the
//! controls (what buttons, taps and swipes do: see [`crate::controls`]). Saved on the card (`.inkfall/settings`) as
//! `key=value` lines, so a newer or older file still reads: unknown keys
//! are skipped, and values snap to the nearest option.

use alloc::{format, string::String, vec::Vec};

use crate::typeset::NORMAL_LEADING;

/// One setting the Settings screen lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    /// The book text's typeface: a typeface folder on the card (see
    /// [`crate::app::Typeface`]).
    Typeface,
    FontSize,
    /// How dark book text's soft edges draw: an option of [`Setting::options`]
    /// (Normal, Dark, Darker); see [`crate::font::darken`].
    TextDarkness,
    Margins,
    LineSpacing,
    Footer,
    Refresh,
    /// Frontlight brightness, while it's on.
    Brightness,
    /// How much of the frontlight is the warm LEDs.
    Warmth,
    /// The frontlight on (1) or off (0).
    Light,
    /// Images in 1 bit (1) or 2 bits (2): see [`crate::image::Depth`].
    Images,
    /// Prev and Next swapped (1), for the left hand or the device turned round.
    SwapButtons,
    /// What Power does in a book: an option of [`PowerKey`].
    PowerKey,
    /// What a short press of Home does: an option of [`HomeKey`].
    HomeKey,
    /// What holding Home does: an option of [`HomeHold`].
    HomeHold,
    /// Where taps on the page turn it: an option of [`TapZones`].
    TapZones,
    /// Sideways swipes turn pages (1) or not (0).
    Swipes,
    /// What holding a finger on the page does: an option of [`LongPress`].
    LongPress,
}

impl Setting {
    pub const ALL: [Setting; 18] = [
        Setting::Typeface,
        Setting::FontSize,
        Setting::TextDarkness,
        Setting::Margins,
        Setting::LineSpacing,
        Setting::Footer,
        Setting::Refresh,
        Setting::Brightness,
        Setting::Warmth,
        Setting::Light,
        Setting::Images,
        Setting::SwapButtons,
        Setting::PowerKey,
        Setting::HomeKey,
        Setting::HomeHold,
        Setting::TapZones,
        Setting::Swipes,
        Setting::LongPress,
    ];
    /// The Settings screen's first page; the light is in the quick menu.
    pub const TEXT: [Setting; 8] = [Setting::Typeface, Setting::FontSize, Setting::TextDarkness, Setting::Margins, Setting::LineSpacing, Setting::Footer, Setting::Refresh, Setting::Images];
    /// Its second page.
    pub const CONTROLS: [Setting; 7] =
        [Setting::SwapButtons, Setting::PowerKey, Setting::HomeKey, Setting::HomeHold, Setting::TapZones, Setting::Swipes, Setting::LongPress];
    /// Everything the Settings screen lists, page after page: what its
    /// focus counts in.
    pub const LISTED: [Setting; 15] = [
        Setting::Typeface,
        Setting::FontSize,
        Setting::TextDarkness,
        Setting::Margins,
        Setting::LineSpacing,
        Setting::Footer,
        Setting::Refresh,
        Setting::Images,
        Setting::SwapButtons,
        Setting::PowerKey,
        Setting::HomeKey,
        Setting::HomeHold,
        Setting::TapZones,
        Setting::Swipes,
        Setting::LongPress,
    ];

    /// The name the UI scripts and the settings file use.
    pub fn key(self) -> &'static str {
        match self {
            Setting::Typeface => "typeface",
            Setting::FontSize => "font_size",
            Setting::TextDarkness => "text_darkness",
            Setting::Margins => "margins",
            Setting::LineSpacing => "line_spacing",
            Setting::Footer => "footer",
            Setting::Refresh => "refresh",
            Setting::Brightness => "brightness",
            Setting::Warmth => "warmth",
            Setting::Light => "light",
            Setting::Images => "images",
            Setting::SwapButtons => "swap_buttons",
            Setting::PowerKey => "power",
            Setting::HomeKey => "home",
            Setting::HomeHold => "home_hold",
            Setting::TapZones => "tap_zones",
            Setting::Swipes => "swipes",
            Setting::LongPress => "long_press",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }

    /// The values it can take, in order, with how the screen shows them.
    pub fn options(self) -> &'static [(u16, &'static str)] {
        match self {
            // The book typefaces on the card, by their place in
            // `Fonts::books`; the app names them and skips missing ones.
            Setting::Typeface => &TYPEFACE_SLOTS,
            // The sizes the reading fonts are rendered at (make-fonts.sh).
            Setting::FontSize => &[(16, "16"), (18, "18"), (20, "20"), (22, "22"), (24, "24"), (26, "26"), (28, "28"), (32, "32"), (40, "40")],
            // Left and right margin, in pixels.
            // Soft glyph edges drawn one gray level darker: the lightest
            // only (Dark), or every in-between level (Darker).
            Setting::TextDarkness => &[(0, "Normal"), (1, "Dark"), (2, "Darker")],
            Setting::Margins => &[(16, "Narrow"), (28, "Normal"), (44, "Wide")],
            // Baseline to baseline, in percent of the font size.
            Setting::LineSpacing => &[(125, "Tight"), (NORMAL_LEADING, "Normal"), (165, "Relaxed"), (185, "Loose")],
            // What the reading footer shows (see `Footer`).
            Setting::Footer => &[(0, "Chapter"), (1, "Book"), (2, "Minimal"), (3, "Off")],
            // A full refresh (clears ghosting, flashes) every this many pages.
            Setting::Refresh => &[(1, "Each page"), (5, "5 pages"), (10, "10 pages"), (20, "20 pages")],
            // Percent of full brightness: ten steps (off is `Light`).
            Setting::Brightness => &[
                (10, "10%"), (20, "20%"), (30, "30%"), (40, "40%"), (50, "50%"),
                (60, "60%"), (70, "70%"), (80, "80%"), (90, "90%"), (100, "100%"),
            ],
            // Percent of the light from the warm LEDs: eleven steps, cool to warm.
            Setting::Warmth => &[
                (0, "0%"), (10, "10%"), (20, "20%"), (30, "30%"), (40, "40%"), (50, "50%"),
                (60, "60%"), (70, "70%"), (80, "80%"), (90, "90%"), (100, "100%"),
            ],
            Setting::Light => &[(0, "Off"), (1, "On")],
            // Bits per pixel: dithered black and white, or the four grays.
            Setting::Images => &[(1, "Black & white"), (2, "Grayscale")],
            Setting::SwapButtons | Setting::Swipes => &[(0, "Off"), (1, "On")],
            // The values are the enums' (`PowerKey as u16` and so on).
            Setting::PowerKey => &[(0, "Menu"), (1, "Next page")],
            Setting::HomeKey => &[(0, "Back"), (1, "Library"), (2, "Quick menu")],
            Setting::HomeHold => &[(0, "Library"), (1, "Quick menu"), (2, "Refresh"), (3, "Nothing")],
            Setting::TapZones => &[(0, "Left third"), (1, "Halves"), (2, "Forward")],
            Setting::LongPress => &[(2, "Look up"), (0, "Bookmark"), (1, "Nothing")],
        }
    }

    /// Whether it changes where pages break (and so the page counts). The
    /// footer does only when it's turned off or back on.
    pub fn changes_layout(self) -> bool {
        matches!(self, Setting::Typeface | Setting::FontSize | Setting::Margins | Setting::LineSpacing | Setting::Footer)
    }
}

/// What Power does in a book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerKey {
    /// Opens the book's menu.
    Menu = 0,
    /// Turns the page forward (the menu is a tap in the middle).
    NextPage = 1,
}

/// What a short press of Home does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeKey {
    /// One level back: a book to its detail page, a menu to its book.
    Back = 0,
    /// Straight to the library.
    Library = 1,
    /// Opens (or closes) the quick menu.
    QuickMenu = 2,
}

/// What holding Home does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HomeHold {
    Library = 0,
    QuickMenu = 1,
    /// A full refresh of the screen, to clear ghosting.
    Refresh = 2,
    Nothing = 3,
}

/// Which taps on a page turn it. The middle of the page (a third across,
/// half down) opens the menu with any of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TapZones {
    /// The left third turns back, the rest forward.
    LeftThird = 0,
    /// The left half back, the right half forward.
    Halves = 1,
    /// Everywhere forward: back is a button or a swipe.
    Forward = 2,
}

/// What holding a finger on the page does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LongPress {
    /// Bookmarks the page (or removes its bookmark).
    Bookmark = 0,
    Nothing = 1,
    /// Looks the word up in the dictionaries on the card.
    LookUp = 2,
}

/// What the reading footer shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Footer {
    /// The page within the chapter, the chapter's name, percent and time left.
    Chapter,
    /// The page within the book instead.
    Book,
    /// Percent and the bar only.
    Minimal,
    /// Nothing: the text gets the room.
    Off,
}

impl Footer {
    /// The name the UI scripts use.
    pub fn key(self) -> &'static str {
        match self {
            Footer::Chapter => "chapter",
            Footer::Book => "book",
            Footer::Minimal => "minimal",
            Footer::Off => "off",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// The book text's typeface: an option of [`Setting::Typeface`].
    pub typeface: u16,
    /// Reading font size in pixels.
    pub font_px: u16,
    /// How dark book text's soft edges draw: an option of [`Setting::TextDarkness`].
    pub text_darkness: u16,
    /// Left and right page margin in pixels.
    pub margin: u16,
    /// Line spacing in percent of the font size.
    pub leading: u16,
    /// What the footer shows: an option of [`Setting::Footer`].
    pub footer: u16,
    /// Pages between full refreshes.
    pub full_every: u16,
    /// Frontlight brightness in percent, while it's on.
    pub brightness: u16,
    /// Percent of the light from the warm LEDs.
    pub warmth: u16,
    /// The frontlight is on.
    pub light: bool,
    /// Bits per pixel images are drawn in: an option of [`Setting::Images`].
    /// Grayscale (2) unless set to black and white.
    pub image_bits: u16,
    /// Prev and Next swapped.
    pub swap_buttons: bool,
    /// The controls below: each an option of its [`Setting`].
    pub power_key: u16,
    pub home_key: u16,
    pub home_hold: u16,
    pub tap_zones: u16,
    /// Sideways swipes turn pages.
    pub swipes: bool,
    pub long_press: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            typeface: 0,
            font_px: 24,
            text_darkness: 0,
            margin: 28,
            leading: NORMAL_LEADING,
            footer: 0,
            full_every: 10,
            brightness: 40,
            warmth: 30,
            light: false,
            image_bits: 2,
            swap_buttons: false,
            power_key: PowerKey::Menu as u16,
            home_key: HomeKey::Back as u16,
            home_hold: HomeHold::Library as u16,
            tap_zones: TapZones::LeftThird as u16,
            swipes: true,
            long_press: LongPress::LookUp as u16,
        }
    }
}

/// What the frontlight's two LED channels should be driven at, in
/// thousandths of full duty (the stock firmware's PWM is 10-bit).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frontlight {
    /// The cool (white) LEDs, GPIO8.
    pub cool: u16,
    /// The warm LEDs, GPIO9.
    pub warm: u16,
}

impl Settings {
    pub const FILE: &'static str = "settings";

    pub fn get(&self, s: Setting) -> u16 {
        match s {
            Setting::Typeface => self.typeface,
            Setting::FontSize => self.font_px,
            Setting::TextDarkness => self.text_darkness,
            Setting::Margins => self.margin,
            Setting::LineSpacing => self.leading,
            Setting::Footer => self.footer,
            Setting::Refresh => self.full_every,
            Setting::Brightness => self.brightness,
            Setting::Warmth => self.warmth,
            Setting::Light => self.light as u16,
            Setting::Images => self.image_bits,
            Setting::SwapButtons => self.swap_buttons as u16,
            Setting::PowerKey => self.power_key,
            Setting::HomeKey => self.home_key,
            Setting::HomeHold => self.home_hold,
            Setting::TapZones => self.tap_zones,
            Setting::Swipes => self.swipes as u16,
            Setting::LongPress => self.long_press,
        }
    }

    /// Set `s` to the option nearest `v`.
    pub fn set(&mut self, s: Setting, v: u16) {
        let v = nearest(s, v);
        match s {
            Setting::Typeface => self.typeface = v,
            Setting::FontSize => self.font_px = v,
            Setting::TextDarkness => self.text_darkness = v,
            Setting::Margins => self.margin = v,
            Setting::LineSpacing => self.leading = v,
            Setting::Footer => self.footer = v,
            Setting::Refresh => self.full_every = v,
            Setting::Brightness => self.brightness = v,
            Setting::Warmth => self.warmth = v,
            Setting::Light => self.light = v != 0,
            Setting::Images => self.image_bits = v,
            Setting::SwapButtons => self.swap_buttons = v != 0,
            Setting::PowerKey => self.power_key = v,
            Setting::HomeKey => self.home_key = v,
            Setting::HomeHold => self.home_hold = v,
            Setting::TapZones => self.tap_zones = v,
            Setting::Swipes => self.swipes = v != 0,
            Setting::LongPress => self.long_press = v,
        }
    }

    /// Index of the current value among `s`'s options.
    pub fn index(&self, s: Setting) -> usize {
        let v = self.get(s);
        s.options().iter().position(|o| o.0 == v).unwrap_or(0)
    }

    /// Move `s` by `step` options, stopping at the ends. Returns whether it changed.
    pub fn step(&mut self, s: Setting, step: i32) -> bool {
        let n = s.options().len() as i32;
        let i = (self.index(s) as i32 + step).clamp(0, n - 1) as usize;
        let changed = i != self.index(s);
        self.set(s, s.options()[i].0);
        changed
    }

    /// Move `s` to its next option, wrapping around after the last.
    pub fn cycle(&mut self, s: Setting) {
        let i = (self.index(s) + 1) % s.options().len();
        self.set(s, s.options()[i].0);
    }

    /// The frontlight's channels: off, or the brightness split between
    /// cool and warm. Perceived brightness is roughly the square root of
    /// the duty, so the steps follow a square law to look even.
    pub fn frontlight(&self) -> Frontlight {
        if !self.light {
            return Frontlight::default();
        }
        let b = self.brightness.min(100) as u32;
        let duty = b * b / 10; // 0..=1000
        let warm = duty * self.warmth.min(100) as u32 / 100;
        Frontlight { cool: (duty - warm) as u16, warm: warm as u16 }
    }

    pub fn footer(&self) -> Footer {
        match self.footer {
            0 => Footer::Chapter,
            1 => Footer::Book,
            2 => Footer::Minimal,
            _ => Footer::Off,
        }
    }

    /// How images are drawn.
    pub fn image_depth(&self) -> crate::image::Depth {
        if self.image_bits >= 2 { crate::image::Depth::Gray } else { crate::image::Depth::Bw }
    }

    pub fn power(&self) -> PowerKey {
        if self.power_key == 1 { PowerKey::NextPage } else { PowerKey::Menu }
    }

    pub fn home(&self) -> HomeKey {
        match self.home_key {
            1 => HomeKey::Library,
            2 => HomeKey::QuickMenu,
            _ => HomeKey::Back,
        }
    }

    pub fn home_held(&self) -> HomeHold {
        match self.home_hold {
            1 => HomeHold::QuickMenu,
            2 => HomeHold::Refresh,
            3 => HomeHold::Nothing,
            _ => HomeHold::Library,
        }
    }

    pub fn zones(&self) -> TapZones {
        match self.tap_zones {
            1 => TapZones::Halves,
            2 => TapZones::Forward,
            _ => TapZones::LeftThird,
        }
    }

    pub fn long_press(&self) -> LongPress {
        match self.long_press {
            1 => LongPress::Nothing,
            2 => LongPress::LookUp,
            _ => LongPress::Bookmark,
        }
    }

    pub fn label(&self, s: Setting) -> &'static str {
        s.options()[self.index(s)].1
    }

    /// The settings as a file, with `typeface`, the name of the typeface
    /// [`Setting::Typeface`] is set to (its number can change as typefaces
    /// come and go from the card; see [`saved_typeface`]).
    pub fn encode(&self, typeface: &str) -> Vec<u8> {
        let mut out = String::from("inkfall-settings 1\n");
        for s in Setting::ALL {
            out += &format!("{}={}\n", s.key(), self.get(s));
        }
        out += &format!("typeface_name={typeface}\n");
        out.into_bytes()
    }

    /// Settings from a file; anything missing or unreadable is the default.
    pub fn decode(data: &[u8]) -> Self {
        let mut out = Self::default();
        let Ok(text) = core::str::from_utf8(data) else { return out };
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=')
                && let (Some(s), Ok(v)) = (Setting::from_key(k.trim()), v.trim().parse::<u16>())
            {
                out.set(s, v);
            }
        }
        out
    }
}

/// [`Setting::Typeface`]'s options: a place in `Fonts::books` each, unnamed
/// here (the app shows the folder's name).
const TYPEFACE_SLOTS: [(u16, &str); crate::app::MAX_TYPEFACES] = {
    let mut v = [(0, ""); crate::app::MAX_TYPEFACES];
    let mut i = 0;
    while i < v.len() {
        v[i].0 = i as u16;
        i += 1;
    }
    v
};

/// The typefaces of saved settings from before they were saved by name, by
/// their number then.
const OLD_TYPEFACES: [&str; 2] = ["Literata", "Atkinson Hyperlegible"];

/// The typeface's name in a settings file (see [`Settings::encode`]); for
/// a file from before names, the typeface that number meant then.
pub fn saved_typeface(data: &[u8]) -> Option<String> {
    let text = core::str::from_utf8(data).ok()?;
    let value = |key: &str| text.lines().find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == key).map(|(_, v)| v.trim()));
    if let Some(name) = value("typeface_name").filter(|n| !n.is_empty()) {
        return Some(name.into());
    }
    let old = value("typeface")?.parse::<usize>().ok()?;
    OLD_TYPEFACES.get(old).map(|n| String::from(*n))
}

fn nearest(s: Setting, v: u16) -> u16 {
    s.options().iter().map(|o| o.0).min_by_key(|o| (*o as i32 - v as i32).abs()).expect("every setting has options")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_snaps() {
        let mut s = Settings::default();
        s.set(Setting::FontSize, 27);
        assert_eq!(s.font_px, 26, "nearest size, ties to the smaller");
        s.set(Setting::Margins, 44);
        s.set(Setting::Refresh, 1);
        assert_eq!(Settings::decode(&s.encode("")), s);
        // Unknown keys and junk are skipped; missing keys keep the default.
        let d = Settings::decode(b"inkfall-settings 9\nfont_size=31\ncolour=red\nmargins=x\n");
        assert_eq!(d, Settings { font_px: 32, ..Settings::default() });
        assert_eq!(Settings::decode(&[0xff, 0xfe]), Settings::default());
    }

    #[test]
    fn steps_stop_at_the_ends_and_cycles_wrap() {
        let mut s = Settings::default();
        assert!(s.step(Setting::Margins, 1));
        assert_eq!(s.label(Setting::Margins), "Wide");
        assert!(!s.step(Setting::Margins, 1), "already widest");
        s.cycle(Setting::Margins);
        assert_eq!(s.label(Setting::Margins), "Narrow");
        assert!(s.step(Setting::FontSize, -1));
        assert_eq!(s.font_px, 22);
    }

    #[test]
    fn frontlight_mixes_cool_and_warm() {
        let mut s = Settings::default();
        assert_eq!(s.frontlight(), Frontlight::default(), "off by default");
        s.light = true;
        s.brightness = 100;
        s.warmth = 0;
        assert_eq!(s.frontlight(), Frontlight { cool: 1000, warm: 0 });
        s.warmth = 100;
        assert_eq!(s.frontlight(), Frontlight { cool: 0, warm: 1000 });
        s.brightness = 50;
        s.warmth = 30;
        assert_eq!(s.frontlight(), Frontlight { cool: 175, warm: 75 }, "a quarter of the duty at half brightness");
        // Saved and read back with the rest.
        assert_eq!(Settings::decode(&s.encode("")), s);
        assert!(!Setting::Brightness.changes_layout() && !Setting::Light.changes_layout());
    }

    #[test]
    fn image_depth_saves_and_defaults_to_grayscale() {
        let mut s = Settings::default();
        assert_eq!((s.label(Setting::Images), s.image_depth()), ("Grayscale", crate::image::Depth::Gray));
        s.cycle(Setting::Images);
        assert_eq!((s.label(Setting::Images), s.image_depth()), ("Black & white", crate::image::Depth::Bw));
        assert_eq!(Settings::decode(&s.encode("")), s);
        assert!(!Setting::Images.changes_layout(), "same size either way");
    }

    #[test]
    fn typeface_saves_by_name_and_older_files_by_number() {
        let mut s = Settings::default();
        s.cycle(Setting::Typeface);
        assert_eq!(Settings::decode(&s.encode("Inter")), s);
        assert_eq!(saved_typeface(&s.encode("Inter")).as_deref(), Some("Inter"));
        assert_eq!(saved_typeface(b"inkfall-settings 1\ntypeface=1\n").as_deref(), Some("Atkinson Hyperlegible"), "before names");
        assert_eq!(saved_typeface(b"inkfall-settings 1\ntypeface=0\n").as_deref(), Some("Literata"));
        assert_eq!(saved_typeface(b"inkfall-settings 1\nfont_size=20\n"), None, "from before it was a setting");
        assert!(Setting::Typeface.changes_layout());
    }

    #[test]
    fn text_darkness_saves_and_leaves_the_layout_alone() {
        let mut s = Settings::default();
        assert_eq!(s.label(Setting::TextDarkness), "Normal");
        s.cycle(Setting::TextDarkness);
        s.cycle(Setting::TextDarkness);
        assert_eq!((s.text_darkness, s.label(Setting::TextDarkness)), (2, "Darker"));
        assert_eq!(Settings::decode(&s.encode("")), s);
        assert_eq!(Settings::decode(b"inkfall-settings 1
font_size=20
").text_darkness, 0, "from before it was a setting");
        assert!(!Setting::TextDarkness.changes_layout(), "only how glyphs shade: pages break the same");
    }
}
