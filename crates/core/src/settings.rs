//! Reader settings: font size, margins, line spacing, what the footer
//! shows, how often the panel does a full refresh, and the frontlight. Saved on the card (`.inkfall/settings`) as
//! `key=value` lines, so a newer or older file still reads: unknown keys
//! are skipped, and values snap to the nearest option.

use alloc::{format, string::String, vec::Vec};

use crate::typeset::NORMAL_LEADING;

/// One setting the Settings screen lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    FontSize,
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
}

impl Setting {
    pub const ALL: [Setting; 9] = [
        Setting::FontSize,
        Setting::Margins,
        Setting::LineSpacing,
        Setting::Footer,
        Setting::Refresh,
        Setting::Brightness,
        Setting::Warmth,
        Setting::Light,
        Setting::Images,
    ];
    /// The ones the Settings screen lists; the light is in the quick menu.
    pub const TEXT: [Setting; 6] = [Setting::FontSize, Setting::Margins, Setting::LineSpacing, Setting::Footer, Setting::Refresh, Setting::Images];

    /// The name the UI scripts and the settings file use.
    pub fn key(self) -> &'static str {
        match self {
            Setting::FontSize => "font_size",
            Setting::Margins => "margins",
            Setting::LineSpacing => "line_spacing",
            Setting::Footer => "footer",
            Setting::Refresh => "refresh",
            Setting::Brightness => "brightness",
            Setting::Warmth => "warmth",
            Setting::Light => "light",
            Setting::Images => "images",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }

    /// The values it can take, in order, with how the screen shows them.
    pub fn options(self) -> &'static [(u16, &'static str)] {
        match self {
            // The sizes the reading fonts are rendered at (make-fonts.sh).
            Setting::FontSize => &[(16, "16"), (18, "18"), (20, "20"), (22, "22"), (24, "24"), (26, "26"), (28, "28"), (32, "32"), (40, "40")],
            // Left and right margin, in pixels.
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
        }
    }

    /// Whether it changes where pages break (and so the page counts). The
    /// footer does only when it's turned off or back on.
    pub fn changes_layout(self) -> bool {
        matches!(self, Setting::FontSize | Setting::Margins | Setting::LineSpacing | Setting::Footer)
    }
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
    /// Reading font size in pixels.
    pub font_px: u16,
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
}

impl Default for Settings {
    fn default() -> Self {
        Self { font_px: 24, margin: 28, leading: NORMAL_LEADING, footer: 0, full_every: 10, brightness: 40, warmth: 30, light: false, image_bits: 2 }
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
            Setting::FontSize => self.font_px,
            Setting::Margins => self.margin,
            Setting::LineSpacing => self.leading,
            Setting::Footer => self.footer,
            Setting::Refresh => self.full_every,
            Setting::Brightness => self.brightness,
            Setting::Warmth => self.warmth,
            Setting::Light => self.light as u16,
            Setting::Images => self.image_bits,
        }
    }

    /// Set `s` to the option nearest `v`.
    pub fn set(&mut self, s: Setting, v: u16) {
        let v = nearest(s, v);
        match s {
            Setting::FontSize => self.font_px = v,
            Setting::Margins => self.margin = v,
            Setting::LineSpacing => self.leading = v,
            Setting::Footer => self.footer = v,
            Setting::Refresh => self.full_every = v,
            Setting::Brightness => self.brightness = v,
            Setting::Warmth => self.warmth = v,
            Setting::Light => self.light = v != 0,
            Setting::Images => self.image_bits = v,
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

    pub fn label(&self, s: Setting) -> &'static str {
        s.options()[self.index(s)].1
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = String::from("inkfall-settings 1\n");
        for s in Setting::ALL {
            out += &format!("{}={}\n", s.key(), self.get(s));
        }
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
        assert_eq!(Settings::decode(&s.encode()), s);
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
        assert_eq!(Settings::decode(&s.encode()), s);
        assert!(!Setting::Brightness.changes_layout() && !Setting::Light.changes_layout());
    }

    #[test]
    fn image_depth_saves_and_defaults_to_grayscale() {
        let mut s = Settings::default();
        assert_eq!((s.label(Setting::Images), s.image_depth()), ("Grayscale", crate::image::Depth::Gray));
        s.cycle(Setting::Images);
        assert_eq!((s.label(Setting::Images), s.image_depth()), ("Black & white", crate::image::Depth::Bw));
        assert_eq!(Settings::decode(&s.encode()), s);
        assert!(!Setting::Images.changes_layout(), "same size either way");
    }
}
