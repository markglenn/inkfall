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

use crate::{
    app::TYPEFACE_FILES,
    storage::Storage,
};

/// Percent steps of conversion progress worth telling, and a refresh.
pub const PROGRESS_STEP: u8 = 5;

/// How much of a font file is read or written at once: whoever else wants
/// the card (the other core, turning a page) waits for no more than this.
const CARD_PIECE: usize = 16 * 1024;

/// An `.ifnt` being written, until it's whole (one is made at a time).
const PART: &str = ".inkfall/font.part";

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

/// A typeface folder being converted, a small piece at a time: each style's
/// font file read, converted, and its `.ifnt` written beside it.
pub struct FolderJob<F> {
    name: String,
    styles: Vec<(usize, Source)>,
    /// The style being made: an index into `styles`.
    at: usize,
    stage: Stage<F>,
}

/// How far the style being made is.
enum Stage<F> {
    Open,
    /// Its font file, and the bytes read so far (of a buffer its size).
    Read(F, Vec<u8>, usize),
    /// The converter has it.
    Convert,
    /// The `.ifnt`, and the bytes written so far.
    Write(Vec<u8>, usize),
}

impl<F: crate::storage::Source> FolderJob<F> {
    /// Convert what's missing in `fonts/NAME`; `None` if nothing is.
    pub fn start(storage: &mut impl Storage<File = F>, name: &str) -> Option<Self> {
        let styles = to_convert(&storage.list_dir(&alloc::format!("fonts/{name}")));
        (!styles.is_empty()).then(|| Self { name: name.into(), styles, at: 0, stage: Stage::Open })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// How far it is, in percent: 100 only when it's done.
    pub fn percent(&self, converter: &dyn Converter) -> u8 {
        let part = match self.stage {
            Stage::Open | Stage::Read(..) => 0.0,
            Stage::Convert => {
                let (done, total) = converter.progress();
                done.min(total) as f32 / total.max(1) as f32
            }
            Stage::Write(..) => 1.0,
        };
        let percent = (self.at as f32 + part) / self.styles.len() as f32 * 100.0;
        (percent as u8).min(99)
    }

    /// Do one small piece. True when the whole folder is done.
    pub fn step(&mut self, storage: &mut impl Storage<File = F>, converter: &mut dyn Converter) -> Result<bool, String> {
        let Some((style, src)) = self.styles.get(self.at) else { return Ok(true) };
        let unreadable = || alloc::format!("can't read {}", src.file);
        match &mut self.stage {
            Stage::Open => {
                let mut file = storage.open(&alloc::format!("fonts/{}/{}", self.name, src.file)).ok_or_else(unreadable)?;
                let size = file.size().map_err(|_| unreadable())?;
                self.stage = Stage::Read(file, alloc::vec![0; size as usize], 0);
            }
            Stage::Read(file, data, got) => {
                let end = (*got + CARD_PIECE).min(data.len());
                file.read_at(*got as u64, &mut data[*got..end]).map_err(|_| unreadable())?;
                *got = end;
                if end == data.len() {
                    converter.start(core::mem::take(data), &src.axes)?;
                    self.stage = Stage::Convert;
                }
            }
            Stage::Convert => {
                if let Some(ifnt) = converter.step()? {
                    self.stage = Stage::Write(ifnt, 0);
                }
            }
            Stage::Write(ifnt, put) => {
                let end = (*put + CARD_PIECE).min(ifnt.len());
                let mut ok = storage.write_at(PART, *put as u64, &ifnt[*put..end]);
                *put = end;
                if ok && end == ifnt.len() {
                    ok = storage.rename(PART, &alloc::format!("fonts/{}/{}.ifnt", self.name, TYPEFACE_FILES[*style]));
                    self.at += 1;
                    self.stage = Stage::Open;
                }
                if !ok {
                    storage.delete(PART);
                    return Err("can't write to the card".into());
                }
            }
        }
        Ok(self.at == self.styles.len())
    }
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

    /// A card that notes the biggest piece read or written, and can be full.
    #[derive(Default)]
    struct Card {
        files: alloc::collections::BTreeMap<String, Vec<u8>>,
        biggest: alloc::rc::Rc<core::cell::Cell<usize>>,
        full: bool,
    }
    struct File(Vec<u8>, alloc::rc::Rc<core::cell::Cell<usize>>);
    impl crate::storage::Source for File {
        fn size(&mut self) -> Result<u64, inkfall_epub::Error> {
            self.0.size()
        }
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), inkfall_epub::Error> {
            self.1.set(self.1.get().max(buf.len()));
            self.0.read_at(offset, buf)
        }
    }
    impl Storage for Card {
        type File = File;
        fn list_books(&mut self) -> Vec<String> {
            Vec::new()
        }
        fn read(&mut self, name: &str) -> Option<Vec<u8>> {
            self.files.get(name).cloned()
        }
        fn open(&mut self, name: &str) -> Option<File> {
            Some(File(self.read(name)?, self.biggest.clone()))
        }
        fn list_dir(&mut self, dir: &str) -> Vec<String> {
            crate::dict::tests::list_in(self.files.keys(), dir)
        }
        fn write_at(&mut self, name: &str, offset: u64, data: &[u8]) -> bool {
            if self.full && offset > 0 {
                return false;
            }
            self.biggest.set(self.biggest.get().max(data.len()));
            let f = self.files.entry(name.into()).or_default();
            f.truncate(offset as usize);
            assert_eq!(f.len() as u64, offset, "each piece where the last ended");
            f.extend_from_slice(data);
            true
        }
        fn rename(&mut self, from: &str, to: &str) -> bool {
            self.files.remove(from).map(|f| self.files.insert(to.into(), f)).is_some()
        }
        fn delete(&mut self, name: &str) -> bool {
            self.files.remove(name).is_some()
        }
    }

    /// "Converts" a file into itself, reversed.
    struct Reverse(Vec<u8>);
    impl Converter for Reverse {
        fn start(&mut self, data: Vec<u8>, _: &[([u8; 4], f32)]) -> Result<(), String> {
            self.0 = data;
            Ok(())
        }
        fn step(&mut self) -> Result<Option<Vec<u8>>, String> {
            self.0.reverse();
            Ok(Some(core::mem::take(&mut self.0)))
        }
        fn progress(&self) -> (u64, u64) {
            (0, 1)
        }
    }

    #[test]
    fn a_folder_is_converted_in_small_pieces_of_the_card() {
        // Not a whole number of pieces, exactly two, and empty.
        let sizes = [("X-Regular.ttf", 3 * CARD_PIECE + 5), ("X-Bold.ttf", 2 * CARD_PIECE), ("X-Italic.ttf", 0)];
        let bytes = |n: usize| (0..n).map(|i| (i % 251) as u8).collect::<Vec<u8>>();
        let mut card = Card::default();
        for (name, n) in sizes {
            card.files.insert(alloc::format!("fonts/X/{name}"), bytes(n));
        }
        card.files.insert(PART.into(), bytes(9)); // the power went off
        let mut conv = Reverse(Vec::new());
        let mut job = FolderJob::start(&mut card, "X").expect("three to make");
        let mut last = 0;
        while !job.step(&mut card, &mut conv).unwrap() {
            let p = job.percent(&conv);
            assert!(p >= last && p < 100, "{last} then {p}");
            last = p;
        }
        for (style, (_, n)) in ["regular", "bold", "italic"].iter().zip(sizes) {
            let mut want = bytes(n);
            want.reverse();
            assert!(card.files.get(&alloc::format!("fonts/X/{style}.ifnt")) == Some(&want), "{style}");
        }
        assert!(!card.files.keys().any(|f| f.ends_with(".part")));
        assert_eq!(card.biggest.get(), CARD_PIECE);
        assert!(FolderJob::start(&mut card, "X").is_none(), "nothing left to do");
    }

    #[test]
    fn a_full_card_leaves_nothing_half_written() {
        let mut card = Card { full: true, ..Card::default() };
        card.files.insert("fonts/X/X-Regular.ttf".into(), alloc::vec![1; 2 * CARD_PIECE]);
        let mut job = FolderJob::start(&mut card, "X").unwrap();
        let mut conv = Reverse(Vec::new());
        let e = loop {
            match job.step(&mut card, &mut conv) {
                Ok(done) => assert!(!done, "it can't be done"),
                Err(e) => break e,
            }
        };
        assert_eq!(e, "can't write to the card");
        assert_eq!(card.files.keys().collect::<Vec<_>>(), ["fonts/X/X-Regular.ttf"]);
    }
}
