//! Typefaces dropped on the card as TTF/OTF files, made into `.ifnt` files
//! in the background (see [`crate::app::App::set_converter`]).
//!
//! A folder of `fonts/` with font files but no `.ifnt` for some style is
//! waiting: it isn't listed as a typeface until every style it has is
//! converted (text quality comes first, so it's never drawn from the
//! outlines meanwhile). The runner supplies the [`Converter`]: FreeType
//! through `inkfall-fontconv`, the same code the PC's `inkfall-fontgen`
//! runs, so the files are the same as made there.

use alloc::{string::String, vec::Vec};

use crate::app::TYPEFACE_FILES;

/// Converts one font file into an `.ifnt` a little at a time.
pub trait Converter {
    /// Start on a TTF/OTF file's bytes, at a variable font's `axes` (none
    /// for a static font).
    fn start(&mut self, data: Vec<u8>, axes: &[([u8; 4], f32)]) -> Result<(), String>;
    /// Do a little of it (some milliseconds). Returns the `.ifnt` file when
    /// it's done.
    fn step(&mut self) -> Result<Option<Vec<u8>>, String>;
    /// (done, total) work on the current file, roughly.
    fn progress(&self) -> (u64, u64);
}

/// Where one style of a typeface comes from: a file in its folder, and the
/// axis values for a variable font.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub file: String,
    pub axes: Vec<([u8; 4], f32)>,
}

/// The weights a variable font's regular and bold are made at.
const REGULAR: f32 = 400.0;
const BOLD: f32 = 700.0;

fn is_font(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with(".ttf") || n.ends_with(".otf")
}

/// The font files in a folder (`files`, as [`crate::storage::Storage::list_dir`]
/// gives them) for each style of [`TYPEFACE_FILES`]: regular, bold, italic,
/// bold italic. Taken by file name, as fonts come: `regular.ttf`, or
/// `*-Regular`, `*-Bold`, `*-Italic`, `*-BoldItalic` (or with `_`); or
/// variable fonts (`*[wght]*` or `*[opsz,wght]*`, the italic one with
/// "Italic" in its name)
/// at weights 400 and 700; or a folder's only font file as the regular.
pub fn sources(files: &[String]) -> [Option<Source>; 4] {
    let fonts: Vec<&String> = files.iter().filter(|f| is_font(f)).collect();
    let stem = |f: &str| f.rsplit_once('.').map_or(f, |(s, _)| s).to_ascii_lowercase();
    // `not`: a word the name mustn't have ("X-Bold-Italic" isn't the italic).
    let find = |names: &[&str], not: &str| -> Option<Source> {
        fonts.iter().find(|f| {
            let s = stem(f);
            (not.is_empty() || !s.contains(not))
                && names.iter().any(|n| s == *n || s.ends_with(&alloc::format!("-{n}")) || s.ends_with(&alloc::format!("_{n}")))
        })
        .map(|f| Source { file: (*f).clone(), axes: Vec::new() })
    };
    let mut out = [
        find(&["regular"], ""),
        find(&["bold"], ""),
        find(&["italic"], "bold"),
        find(&["bold-italic", "bolditalic"], ""),
    ];
    if out[0].is_none() {
        // A wght axis among the bracketed ones: "[wght]", "[opsz,wght]".
        let weights = |s: &str| s.split_once('[').is_some_and(|(_, axes)| axes.contains("wght"));
        let variable = |italic: bool| fonts.iter().find(|f| weights(&stem(f)) && stem(f).contains("italic") == italic);
        let at = |f: &String, w: f32| Some(Source { file: f.clone(), axes: alloc::vec![(*b"wght", w)] });
        if let Some(f) = variable(false) {
            out[0] = at(f, REGULAR);
            out[1] = at(f, BOLD);
        }
        if let Some(f) = variable(true) {
            out[2] = at(f, REGULAR);
            out[3] = at(f, BOLD);
        }
    }
    if out.iter().all(Option::is_none) && fonts.len() == 1 {
        out[0] = Some(Source { file: fonts[0].clone(), axes: Vec::new() });
    }
    out
}

/// The styles of a typeface folder still to convert: those with a source
/// but no `.ifnt`, as (index into [`TYPEFACE_FILES`], source). Empty if
/// it's done, or if it has no regular face either way.
pub fn to_convert(files: &[String]) -> Vec<(usize, Source)> {
    let has = |style: &str| files.iter().any(|f| f.eq_ignore_ascii_case(&alloc::format!("{style}.ifnt")));
    let sources = sources(files);
    if !has(TYPEFACE_FILES[0]) && sources[0].is_none() {
        return Vec::new();
    }
    sources.into_iter().enumerate().filter_map(|(i, s)| Some((i, s?))).filter(|(i, _)| !has(TYPEFACE_FILES[*i])).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    fn files(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    fn picked(names: &[&str]) -> Vec<Option<(String, Vec<([u8; 4], f32)>)>> {
        sources(&files(names)).into_iter().map(|s| s.map(|s| (s.file, s.axes))).collect()
    }

    #[test]
    fn styles_by_file_name() {
        let got = picked(&["OFL.txt", "EBGaramond-Regular.ttf", "EBGaramond-Bold.ttf", "EBGaramond-Italic.ttf", "EBGaramond-BoldItalic.ttf"]);
        let names: Vec<_> = got.iter().map(|s| s.as_ref().map(|s| s.0.as_str())).collect();
        assert_eq!(names, [Some("EBGaramond-Regular.ttf"), Some("EBGaramond-Bold.ttf"), Some("EBGaramond-Italic.ttf"), Some("EBGaramond-BoldItalic.ttf")]);
        // Lower case, underscores, OpenType, and our own names.
        let names: Vec<_> = picked(&["inter_regular.OTF", "bold.ttf"]).into_iter().map(|s| s.map(|s| s.0)).collect();
        assert_eq!(names, [Some("inter_regular.OTF".into()), Some("bold.ttf".into()), None, None]);
        let names: Vec<_> = picked(&["X-Bold-Italic.ttf", "X-Italic.ttf", "X-Regular.ttf"]).into_iter().map(|s| s.map(|s| s.0)).collect();
        assert_eq!(names, [Some("X-Regular.ttf".into()), None, Some("X-Italic.ttf".into()), Some("X-Bold-Italic.ttf".into())]);
        // A lone file is the regular.
        assert_eq!(picked(&["Merriweather.ttf"])[0].as_ref().unwrap().0, "Merriweather.ttf");
        assert!(picked(&["a.ttf", "b.ttf"]).iter().all(Option::is_none), "two unnamed: which is which?");
    }

    #[test]
    fn variable_fonts_at_regular_and_bold() {
        let got = picked(&["Literata[opsz,wght].ttf", "Literata-Italic[opsz,wght].ttf"]);
        assert_eq!(got[0], Some(("Literata[opsz,wght].ttf".into(), alloc::vec![(*b"wght", 400.0)])));
        assert_eq!(got[1], Some(("Literata[opsz,wght].ttf".into(), alloc::vec![(*b"wght", 700.0)])));
        assert_eq!(got[3], Some(("Literata-Italic[opsz,wght].ttf".into(), alloc::vec![(*b"wght", 700.0)])));
    }

    #[test]
    fn what_is_left_to_convert() {
        let all = ["X-Regular.ttf", "X-Bold.ttf"];
        let left = |extra: &[&str]| to_convert(&files(&[&all[..], extra].concat())).into_iter().map(|(i, _)| i).collect::<Vec<_>>();
        assert_eq!(left(&[]), [0, 1]);
        assert_eq!(left(&["regular.ifnt"]), [1], "carried on after a stop");
        assert_eq!(left(&["regular.ifnt", "bold.ifnt"]), [] as [usize; 0]);
        assert!(to_convert(&files(&["X-Bold.ttf"])).is_empty(), "no regular face: nothing to make a typeface of");
    }
}
