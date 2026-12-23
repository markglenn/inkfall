//! The on-screen keyboard: what's typed and what its keys show. The screens'
//! script draws it (`keyboard` in `screens.lua`) and says which key was
//! tapped; the screens that use it are the app's.

use alloc::string::String;
use lua_nostd::Table;

/// The longest text typed, in characters.
const MAX: usize = 200;

/// The keys that type, by layer; shift applies to the letters. Together with
/// the bottom row's comma, space and full stop, all of ASCII (passwords).
const LETTERS: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
const SYMBOLS: [&str; 3] = ["1234567890", "@#$_&-+()/", "*\"':;!?"];
const MORE: [&str; 3] = ["~`|^{}[]<>", "=\\%€£°–—“”", "‘’¿¡«»§"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Layer {
    #[default]
    Letters,
    Symbols,
    More,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Shift {
    #[default]
    Off,
    /// The next letter only.
    Once,
    Lock,
}

/// What a key did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    /// The text changed.
    Text,
    /// Only the keys did (shift, another layer).
    Keys,
    Done,
}

#[derive(Clone, Debug, Default)]
pub struct Keyboard {
    text: String,
    layer: Layer,
    shift: Shift,
}

impl Keyboard {
    pub fn new(text: &str) -> Self {
        Self { text: text.chars().filter(|c| !c.is_control()).take(MAX).collect(), ..Self::default() }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The key tapped, by its `tap` name: `key:<character>`, or
    /// `board:<shift|delete|clear|letters|symbols|more|done>`. `None` if it
    /// isn't a key, or did nothing.
    pub fn press(&mut self, tap: &str) -> Option<Pressed> {
        if let Some(c) = tap.strip_prefix("key:").and_then(|k| k.chars().next()) {
            if self.text.chars().count() >= MAX {
                return None;
            }
            self.text.push(c);
            if self.shift == Shift::Once {
                self.shift = Shift::Off;
            }
            // A space after a symbol: words again.
            if c == ' ' {
                self.layer = Layer::Letters;
            }
            return Some(Pressed::Text);
        }
        match tap.strip_prefix("board:")? {
            "delete" => {
                self.text.pop()?;
                return Some(Pressed::Text);
            }
            "clear" if !self.text.is_empty() => {
                self.text.clear();
                return Some(Pressed::Text);
            }
            "shift" => {
                self.shift = match self.shift {
                    Shift::Off => Shift::Once,
                    Shift::Once => Shift::Lock,
                    Shift::Lock => Shift::Off,
                }
            }
            "letters" => self.layer = Layer::Letters,
            "symbols" => self.layer = Layer::Symbols,
            "more" => self.layer = Layer::More,
            "done" => return Some(Pressed::Done),
            _ => return None,
        }
        Some(Pressed::Keys)
    }

    /// As the script draws it: `text`, `rows` (each a list of characters),
    /// `layer`, and `shift` ("once" or "lock", if on).
    pub fn state(&self) -> Table {
        let (name, rows) = match self.layer {
            Layer::Letters => ("letters", LETTERS),
            Layer::Symbols => ("symbols", SYMBOLS),
            Layer::More => ("more", MORE),
        };
        let mut lines = Table::new();
        for r in rows {
            let mut line = Table::new();
            for c in r.chars() {
                let c = if self.shift == Shift::Off { c } else { c.to_ascii_uppercase() };
                line.push(c.encode_utf8(&mut [0; 4]) as &str);
            }
            lines.push(line);
        }
        let mut t = Table::new();
        t.set("text", self.text.as_str()).set("layer", name).set("rows", lines).set(
            "shift",
            match self.shift {
                Shift::Off => None,
                Shift::Once => Some("once"),
                Shift::Lock => Some("lock"),
            },
        );
        t
    }
}

/// `s` for comparing with what someone typed: small letters without their
/// accents, and no apostrophes ("Émile's" is "emiles").
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        let plain = match c {
            '\'' | '’' | '‘' | '\u{300}'..='\u{36f}' => continue,
            'à'..='å' | 'ā' | 'ă' | 'ą' => 'a',
            'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
            'ď' | 'đ' | 'ð' => 'd',
            'è'..='ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
            'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
            'ĥ' | 'ħ' => 'h',
            'ì'..='ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
            'ĵ' => 'j',
            'ķ' => 'k',
            'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
            'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
            'ò'..='ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
            'ŕ' | 'ŗ' | 'ř' => 'r',
            'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
            'ţ' | 'ť' | 'ŧ' | 'ț' => 't',
            'ù'..='ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
            'ŵ' => 'w',
            'ý' | 'ÿ' | 'ŷ' => 'y',
            'ź' | 'ż' | 'ž' => 'z',
            'æ' => {
                out.push('a');
                'e'
            }
            'œ' => {
                out.push('o');
                'e'
            }
            'ß' => {
                out.push('s');
                's'
            }
            c => c,
        };
        out.push(plain);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::{collections::BTreeSet, format};

    #[test]
    fn types_shifts_and_deletes() {
        let mut k = Keyboard::new("");
        assert_eq!(k.press("board:delete"), None, "nothing to delete");
        assert_eq!(k.press("board:shift"), Some(Pressed::Keys));
        assert_eq!(k.press("key:É"), Some(Pressed::Text));
        assert_eq!(k.shift, Shift::Off, "one letter only");
        k.press("board:shift");
        k.press("board:shift");
        k.press("key:A");
        assert_eq!(k.shift, Shift::Lock);
        k.press("board:symbols");
        k.press("key:1");
        assert_eq!(k.layer, Layer::Symbols, "more digits may follow");
        k.press("key: ");
        assert_eq!((k.text(), k.layer), ("ÉA1 ", Layer::Letters));
        for left in ["ÉA1", "ÉA", "É", ""] {
            k.press("board:delete");
            assert_eq!(k.text(), left);
        }
        assert_eq!(k.press("board:done"), Some(Pressed::Done));
        assert_eq!(k.press("back"), None);
        let mut full = Keyboard::new(&"é".repeat(MAX + 5));
        assert_eq!((full.text().chars().count(), full.press("key:x")), (MAX, None));
        full.press("board:clear");
        assert_eq!(full.text(), "");
    }

    /// Any password can be typed.
    #[test]
    fn has_all_of_ascii() {
        let mut keys: BTreeSet<char> = [LETTERS, SYMBOLS, MORE].iter().flatten().flat_map(|r| r.chars()).collect();
        keys.extend(LETTERS.iter().flat_map(|r| r.chars()).map(|c| c.to_ascii_uppercase()));
        keys.extend([' ', ',', '.']);
        let missing: String = (' '..='~').filter(|c| !keys.contains(c)).collect();
        assert_eq!(missing, "");
    }

    #[test]
    fn folds_accents_and_case() {
        assert_eq!(fold("Émile’s ŒUVRE, Straße Łódź"), "emiles oeuvre, strasse lodz");
        assert_eq!(fold(&format!("Zoe{}", '\u{308}')), "zoe");
    }
}
