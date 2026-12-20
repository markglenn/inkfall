//! Convert a TrueType/OpenType font into an Inkfall bitmap font (`.ifnt`).
//!
//! FreeType renders every glyph with hinting in true black-and-white mode, so
//! stems snap to whole pixels and every "i" has the same stem. With `--bpp 2`
//! (the default) it also renders anti-aliased, and the two are merged: the
//! black-and-white rendering decides which pixels are black (levels 2-3), the
//! anti-aliased one only adds soft gray edges (levels 1-2). Fast 1-bit
//! refreshes therefore still show the crisp rendering.
//!
//! With `--render aa` it renders anti-aliased only, the way CrossPoint and
//! CrossInk do, and sorts each pixel's coverage into the four levels at
//! `--levels` (out of 255; default a quarter, half and three quarters, like
//! theirs). The black-and-white plane is then levels 2-3: the half-covered
//! pixels and darker. Shapes stay true to the outline instead of snapping
//! to whole pixels.
//!
//! Kerning comes from shaping each letter pair with rustybuzz, which reads
//! modern GPOS kerning as well as the old `kern` table.
//!
//! Ligatures, as CrossPoint does them: shaping a letter pair (then a
//! ligature plus a letter) that comes out as one glyph with a codepoint of
//! its own (U+FB01 "ﬁ") gives a pair -> ligature entry, and that glyph is
//! rendered with the rest. Ligatures without a codepoint can't be listed.
//!
//! ```text
//! inkfall-fontgen IN.ttf OUT.ifnt [--sizes 16,20,24] [--bpp 1|2]
//!     [--axes wght=500,opsz=12] [--charset latin|latin-ext|cyrillic|greek|all]
//!     [--chars e06e,e060,...] [--hint auto|native|light|none]
//!     [--render mono|aa] [--levels 64,128,192]
//! ```
//!
//! `--chars` takes exactly the listed codepoints (hex), for icon fonts.

use std::process::ExitCode;

use freetype::{Library, RenderMode, face::LoadFlag};
use inkfall_core::bitfont::{BitmapFont, Glyph, Size};

/// Sizes the UI and reader use today; extra reader sizes for a font-size setting.
const DEFAULT_SIZES: &[u16] = &[16, 18, 20, 22, 24, 26, 28, 32, 40];

/// Punctuation and symbols every character set gets.
const COMMON: &[(u32, u32)] = &[(0x20, 0x7E), (0xA0, 0xFF), (0x2010, 0x2027), (0x2030, 0x203A), (0x20AC, 0x20AC), (0x2122, 0x2122), (0x2190, 0x2193)];

/// Extra ranges per `--charset`. Characters the font lacks are skipped.
fn charset(name: &str) -> Result<Vec<(u32, u32)>, String> {
    let latin_ext = [(0x100, 0x17F), (0x180, 0x24F), (0x1E00, 0x1EFF)];
    let cyrillic = [(0x400, 0x4FF)];
    let greek = [(0x370, 0x3FF)];
    let extra: Vec<(u32, u32)> = match name {
        "latin" => vec![(0x100, 0x17F)],
        "latin-ext" => latin_ext.to_vec(),
        "cyrillic" => [&latin_ext[..1], &cyrillic].concat(),
        "greek" => [&latin_ext[..1], &greek].concat(),
        "all" => [&latin_ext[..], &cyrillic, &greek].concat(),
        _ => return Err(format!("unknown charset {name:?} (latin, latin-ext, cyrillic, greek, all)")),
    };
    Ok([COMMON, &extra].concat())
}

/// Characters whose pairs get kerning: letters, digits, common punctuation
/// and the Latin ligatures (ﬀ ﬁ ﬂ ﬃ ﬄ ﬅ ﬆ).
fn kerned(c: char) -> bool {
    c.is_ascii_graphic() || matches!(c, '‘' | '’' | '“' | '”' | '–' | '—' | '…' | '\u{FB00}'..='\u{FB06}')
}

/// Characters that may start or continue a ligature: letters.
fn ligated(c: char) -> bool {
    c.is_alphabetic() && !('\u{FB00}'..='\u{FB06}').contains(&c)
}

#[derive(Clone, Copy, PartialEq)]
enum Hint {
    /// FreeType's auto-hinter: consistent results for any font.
    Auto,
    /// The font's own TrueType hinting instructions, if it has any.
    Native,
    /// The auto-hinter, vertically only (`--render aa`).
    Light,
    /// None (`--render aa`).
    None,
}

#[derive(Clone, Copy, PartialEq)]
enum Render {
    /// Hinted black-and-white, with anti-aliased edges added outside it.
    Mono,
    /// Anti-aliased only, coverage sorted into levels.
    Aa,
}

struct Args {
    input: String,
    output: String,
    sizes: Vec<u16>,
    hint: Hint,
    render: Render,
    /// Coverage (0-255) where levels 1, 2 and 3 start (`--render aa`).
    levels: [u8; 3],
    bpp: u8,
    axes: Vec<([u8; 4], f32)>,
    ranges: Vec<(u32, u32)>,
}

fn parse_args() -> Result<Args, String> {
    let mut pos = Vec::new();
    let mut sizes = DEFAULT_SIZES.to_vec();
    let mut hint = Hint::Auto;
    let mut render = Render::Mono;
    let mut levels = [64, 128, 192];
    let mut bpp = 2;
    let mut axes = Vec::new();
    let mut ranges = charset("latin")?;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--sizes" => {
                let v = it.next().ok_or("--sizes needs a value")?;
                sizes = v.split(',').map(|s| s.trim().parse().map_err(|_| format!("bad size {s:?}"))).collect::<Result<_, _>>()?;
            }
            "--hint" => {
                hint = match it.next().as_deref() {
                    Some("auto") => Hint::Auto,
                    Some("native") => Hint::Native,
                    Some("light") => Hint::Light,
                    Some("none") => Hint::None,
                    _ => return Err("--hint takes auto, native, light or none".into()),
                }
            }
            "--render" => {
                render = match it.next().as_deref() {
                    Some("mono") => Render::Mono,
                    Some("aa") => Render::Aa,
                    _ => return Err("--render takes mono or aa".into()),
                }
            }
            "--levels" => {
                let v = it.next().ok_or("--levels needs three values")?;
                let l: Vec<u8> = v.split(',').map(|s| s.trim().parse().map_err(|_| format!("bad level {s:?}"))).collect::<Result<_, _>>()?;
                levels = <[u8; 3]>::try_from(l).map_err(|_| "--levels needs three values, like 64,128,192".to_string())?;
                if !(0 < levels[0] && levels[0] < levels[1] && levels[1] < levels[2]) {
                    return Err("--levels must rise, from above 0".into());
                }
            }
            "--bpp" => {
                bpp = match it.next().as_deref() {
                    Some("1") => 1,
                    Some("2") => 2,
                    _ => return Err("--bpp takes 1 or 2".into()),
                }
            }
            "--axes" => {
                for kv in it.next().ok_or("--axes needs a value")?.split(',') {
                    let (k, v) = kv.split_once('=').ok_or_else(|| format!("bad axis {kv:?}, want tag=value"))?;
                    let tag: [u8; 4] = format!("{k:<4}").as_bytes().try_into().map_err(|_| format!("axis tag {k:?} is longer than 4"))?;
                    axes.push((tag, v.parse().map_err(|_| format!("bad axis value {v:?}"))?));
                }
            }
            "--charset" => ranges = charset(&it.next().ok_or("--charset needs a value")?)?,
            "--chars" => {
                let v = it.next().ok_or("--chars needs a list of hex codepoints")?;
                ranges = v
                    .split(',')
                    .map(|h| u32::from_str_radix(h.trim().trim_start_matches("0x"), 16).map(|c| (c, c)).map_err(|_| format!("bad codepoint {h:?}")))
                    .collect::<Result<_, _>>()?;
            }
            "-h" | "--help" => return Err(String::new()),
            _ => pos.push(a),
        }
    }
    let [input, output] = <[String; 2]>::try_from(pos).map_err(|_| "need IN.ttf and OUT.ifnt".to_string())?;
    sizes.sort_unstable();
    sizes.dedup();
    if render == Render::Mono && matches!(hint, Hint::Light | Hint::None) {
        return Err("--hint light and none are for --render aa".into());
    }
    Ok(Args { input, output, sizes, hint, render, levels, bpp, axes, ranges })
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("error: {e}");
            }
            eprintln!(
                "usage: inkfall-fontgen IN.ttf OUT.ifnt [--sizes 16,20,24] [--bpp 1|2] [--axes wght=500,opsz=12]\n\
                 \x20      [--charset latin|latin-ext|cyrillic|greek|all] [--chars e06e,e060] [--hint auto|native|light|none]\n\
                 \x20      [--render mono|aa] [--levels 64,128,192]"
            );
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), String> {
    let data = std::fs::read(&args.input).map_err(|e| format!("reading {}: {e}", args.input))?;
    let lib = Library::init().map_err(|e| format!("FreeType: {e}"))?;
    let mut face = lib.new_memory_face(data.clone(), 0).map_err(|e| format!("loading {}: {e}", args.input))?;
    if !args.axes.is_empty() {
        set_axes(&lib, &mut face, &args.axes)?;
    }
    let chars: Vec<char> = args
        .ranges
        .iter()
        .flat_map(|&(a, b)| a..=b)
        .filter_map(char::from_u32)
        .filter(|&c| face.get_char_index(c as usize).is_some_and(|i| i != 0))
        .collect();
    let shaper = Shaper::new(&data, &args.axes)?;
    let Ligatures { pairs: ligatures, unmapped } = find_ligatures(&shaper, &chars);
    // Kerning only between glyphs the font maps: shaping can't reach the
    // unmapped ligatures by codepoint.
    let kern_units = kerning_pairs(&shaper, &[&chars[..], &ligatures.iter().filter_map(|l| char::from_u32(l.2)).filter(|c| !unmapped.iter().any(|u| u.0 == *c)).collect::<Vec<_>>()].concat());
    let mut chars = chars;
    chars.extend(ligatures.iter().filter_map(|l| char::from_u32(l.2)));
    chars.sort_unstable();
    chars.dedup();
    // FreeType loads a character by codepoint, or an unmapped ligature by glyph id.
    let load = |face: &freetype::Face, c: char, flags: LoadFlag| match unmapped.iter().find(|u| u.0 == c) {
        Some(&(_, gid)) => face.load_glyph(gid, flags),
        None => face.load_char(c as usize, flags),
    };
    if !ligatures.is_empty() {
        let shown: Vec<String> = ligatures
            .iter()
            .map(|&(a, b, l)| format!("{}{}>{}", char::from_u32(a).unwrap_or('?'), char::from_u32(b).unwrap_or('?'), char::from_u32(l).unwrap_or('?')))
            .collect();
        eprintln!("ligatures: {}", shown.join(" "));
    }
    let upem = face.em_size() as f32;

    let auto = if args.hint == Hint::Auto { LoadFlag::FORCE_AUTOHINT } else { LoadFlag::empty() };
    let mono = LoadFlag::RENDER | LoadFlag::TARGET_MONO | auto;
    // The soft edges come from the *same* mono-hinted outline, just rendered
    // with anti-aliasing: a separately (normally) hinted outline sits up to a
    // pixel off at large sizes, which shows as a gray shadow beside stems.
    let gray = LoadFlag::TARGET_MONO | auto;
    let aa = LoadFlag::RENDER
        | match args.hint {
            Hint::Auto => LoadFlag::FORCE_AUTOHINT,
            Hint::Native => LoadFlag::empty(),
            Hint::Light => LoadFlag::TARGET_LIGHT,
            Hint::None => LoadFlag::NO_HINTING,
        };

    let mut sizes = Vec::new();
    for &px in &args.sizes {
        face.set_pixel_sizes(0, px as u32).map_err(|e| format!("size {px}: {e}"))?;
        let m = face.size_metrics().ok_or("no size metrics")?;
        let mut glyphs = Vec::new();
        for &c in &chars {
            if args.render == Render::Aa {
                load(&face, c, aa).map_err(|e| format!("glyph {c:?} at {px}px: {e}"))?;
                let slot = face.glyph();
                let mut raster = Raster::coverage(&slot.bitmap(), slot.bitmap_left(), slot.bitmap_top(), args.levels);
                // Unhinted, in 64ths of a pixel (16.16 from FreeType): text
                // adds these up exactly, so spacing stays even.
                let advance = ((slot.linear_hori_advance() + 512) >> 10) as i16;
                let (w, h, bits) = raster.pack(args.bpp);
                glyphs.push(Glyph { codepoint: c as u32, advance, left: raster.left as i16, top: raster.top as i16, width: w as u16, height: h as u16, bpp: args.bpp, bits });
                continue;
            }
            load(&face, c, mono).map_err(|e| format!("glyph {c:?} at {px}px: {e}"))?;
            let slot = face.glyph();
            let m = Raster::from(&slot.bitmap(), slot.bitmap_left(), slot.bitmap_top(), true);
            // The hinted advance: whole pixels, in 64ths.
            let (advance, mut raster) = ((((slot.advance().x + 32) >> 6) << 6) as i16, m.clone());
            if args.bpp == 2 {
                load(&face, c, gray).map_err(|e| format!("glyph {c:?} at {px}px: {e}"))?;
                let slot = face.glyph();
                slot.render_glyph(RenderMode::Normal).map_err(|e| format!("rendering {c:?} at {px}px: {e}"))?;
                let g = Raster::from(&slot.bitmap(), slot.bitmap_left(), slot.bitmap_top(), false);
                raster = merge(&m, &g);
            }
            let (w, h, bits) = raster.pack(args.bpp);
            glyphs.push(Glyph {
                codepoint: c as u32,
                advance,
                left: raster.left as i16,
                top: raster.top as i16,
                width: w as u16,
                height: h as u16,
                bpp: args.bpp,
                bits,
            });
        }
        glyphs.sort_by_key(|g| g.codepoint);
        let scale = px as f32 / upem;
        let mut kerning: Vec<(u32, u32, i16)> = kern_units
            .iter()
            .map(|&(a, b, units)| (a as u32, b as u32, kern_dx(units, scale, args.render)))
            .filter(|k| k.2 != 0)
            .collect();
        kerning.sort_unstable();
        let (ascent, descent, height) = (m.ascender >> 6, m.descender >> 6, m.height >> 6);
        eprintln!("{px:>3}px: {} glyphs, {} kerning pairs, ascent {ascent}, descent {descent}, line {height}", glyphs.len(), kerning.len());
        sizes.push(Size { px, ascent: ascent as i16, descent: descent as i16, line_height: height as i16, bpp: args.bpp, glyphs, kerning });
    }

    let font = BitmapFont { sizes, ligatures };
    let bytes = font.encode();
    BitmapFont::parse(&bytes).map_err(|e| format!("self-check failed: {e}"))?;
    std::fs::write(&args.output, &bytes).map_err(|e| format!("writing {}: {e}", args.output))?;
    eprintln!("wrote {} ({} KB)", args.output, bytes.len().div_ceil(1024));
    Ok(())
}

/// A rustybuzz face at the chosen axis values.
struct Shaper<'a> {
    face: rustybuzz::Face<'a>,
}

impl<'a> Shaper<'a> {
    fn new(data: &'a [u8], axes: &[([u8; 4], f32)]) -> Result<Self, String> {
        let mut face = rustybuzz::Face::from_slice(data, 0).ok_or("rustybuzz can't read the font")?;
        let vars: Vec<rustybuzz::Variation> = axes
            .iter()
            .map(|(t, v)| rustybuzz::Variation { tag: rustybuzz::ttf_parser::Tag::from_bytes(t), value: *v })
            .collect();
        face.set_variations(&vars);
        Ok(Self { face })
    }

    /// Shape `s` with the font's default features: (glyph ids, summed advance).
    fn shape(&self, s: &str) -> (Vec<u32>, i32) {
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(s);
        let out = rustybuzz::shape(&self.face, &[], buf);
        (out.glyph_infos().iter().map(|g| g.glyph_id).collect(), out.glyph_positions().iter().map(|p| p.x_advance).sum())
    }

    /// The codepoint whose glyph is `glyph`, if any (the lowest).
    fn codepoint_of(&self, glyph: u32) -> Option<char> {
        let cmap = self.face.tables().cmap?;
        let mut found: Option<u32> = None;
        for sub in cmap.subtables.into_iter().filter(|s| s.is_unicode()) {
            sub.codepoints(|cp| {
                if sub.glyph_index(cp).is_some_and(|g| g.0 as u32 == glyph) && found.is_none_or(|f| cp < f) {
                    found = Some(cp);
                }
            });
        }
        found.and_then(char::from_u32)
    }
}

/// The standard codepoints of the common Latin ligatures, for fonts whose
/// ligature glyphs have none of their own (as in CrossPoint's converter).
const STANDARD_LIGATURES: &[(&str, char)] =
    &[("ff", '\u{FB00}'), ("fi", '\u{FB01}'), ("fl", '\u{FB02}'), ("ffi", '\u{FB03}'), ("ffl", '\u{FB04}'), ("ſt", '\u{FB05}'), ("st", '\u{FB06}')];

/// What [`find_ligatures`] found.
struct Ligatures {
    /// (left, right, ligature) codepoints, sorted by (left, right).
    pairs: Vec<(u32, u32, u32)>,
    /// Ligature glyphs filed under a standard codepoint the font doesn't
    /// map: rendered by glyph id.
    unmapped: Vec<(char, u32)>,
}

/// Letter pairs that shape to one glyph, then (ligature, letter) for letter
/// triples that do: each needs a codepoint for that glyph, its own or a
/// standard one ([`STANDARD_LIGATURES`]); others ("Th") are skipped.
fn find_ligatures(shaper: &Shaper, chars: &[char]) -> Ligatures {
    let letters: Vec<char> = chars.iter().copied().filter(|&c| ligated(c)).collect();
    let mut unmapped: Vec<(char, u32)> = Vec::new();
    let mut single = |s: &str| match shaper.shape(s).0[..] {
        [g] => shaper.codepoint_of(g).or_else(|| {
            let (_, c) = STANDARD_LIGATURES.iter().find(|l| l.0 == s)?;
            unmapped.push((*c, g));
            Some(*c)
        }),
        _ => None,
    };
    let mut pairs = Vec::new();
    for &a in &letters {
        for &b in &letters {
            let pair: String = [a, b].iter().collect();
            let Some(l) = single(&pair) else { continue };
            pairs.push((a as u32, b as u32, l as u32));
            for &c in &letters {
                if let Some(l3) = single(&format!("{pair}{c}")) {
                    pairs.push((l as u32, c as u32, l3 as u32));
                }
            }
        }
    }
    pairs.sort_unstable();
    pairs.dedup_by_key(|l| (l.0, l.1));
    unmapped.sort_unstable();
    unmapped.dedup();
    Ligatures { pairs, unmapped }
}

/// Kerning in font units for every pair of kerned characters, found by shaping
/// the pair and comparing with the two glyphs' plain advances.
fn kerning_pairs(shaper: &Shaper, chars: &[char]) -> Vec<(char, char, i32)> {
    let advance = |s: &str| {
        let (glyphs, w) = shaper.shape(s);
        (glyphs.len(), w)
    };
    let kc: Vec<char> = chars.iter().copied().filter(|&c| kerned(c)).collect();
    let single: Vec<i32> = kc.iter().map(|c| advance(&c.to_string()).1).collect();
    let mut out = Vec::new();
    for (i, &a) in kc.iter().enumerate() {
        for (j, &b) in kc.iter().enumerate() {
            let s: String = [a, b].iter().collect();
            // Skip pairs that became a ligature (e.g. "fi"): not a kerning pair.
            if let (2, w) = advance(&s) {
                let k = w - single[i] - single[j];
                if k != 0 {
                    out.push((a, b, k));
                }
            }
        }
    }
    out
}

/// Pick a variable font's instance: each named axis gets its value (clamped to
/// the axis range), the rest keep their defaults.
fn set_axes(lib: &Library, face: &mut freetype::Face, axes: &[([u8; 4], f32)]) -> Result<(), String> {
    use freetype::ffi;
    let raw = face.raw_mut() as *mut ffi::FT_FaceRec;
    let mut mm: *mut ffi::FT_MM_Var = std::ptr::null_mut();
    // SAFETY: `raw` is a live face; FreeType allocates `mm`, which we free below.
    if unsafe { ffi::FT_Get_MM_Var(raw, &mut mm) } != 0 || mm.is_null() {
        return Err("--axes given, but this is not a variable font".into());
    }
    let result = (|| {
        // SAFETY: FreeType filled `mm` with `num_axis` axes.
        let list = unsafe { std::slice::from_raw_parts((*mm).axis, (*mm).num_axis as usize) };
        let mut coords: Vec<ffi::FT_Fixed> = list.iter().map(|a| a.def).collect();
        for (tag, value) in axes {
            let want = u32::from_be_bytes(*tag) as ffi::FT_ULong;
            let i = list.iter().position(|a| a.tag == want).ok_or_else(|| {
                let have: Vec<String> = list.iter().map(|a| String::from_utf8_lossy(&(a.tag as u32).to_be_bytes()).into_owned()).collect();
                format!("font has no {:?} axis (it has {})", String::from_utf8_lossy(tag), have.join(", "))
            })?;
            let a = &list[i];
            coords[i] = ((*value as f64 * 65536.0) as ffi::FT_Fixed).clamp(a.minimum, a.maximum);
            eprintln!("axis {}: {}", String::from_utf8_lossy(tag).trim(), coords[i] as f64 / 65536.0);
        }
        // SAFETY: `coords` has one entry per axis.
        if unsafe { ffi::FT_Set_Var_Design_Coordinates(raw, coords.len() as u32, coords.as_ptr()) } != 0 {
            return Err("FreeType refused the axis values".to_string());
        }
        Ok(())
    })();
    // SAFETY: `mm` came from FT_Get_MM_Var on this library.
    unsafe { ffi::FT_Done_MM_Var(lib.raw(), mm) };
    result
}

/// A glyph image in ink levels (0..=3), positioned like FreeType's bitmaps.
#[derive(Clone)]
struct Raster {
    left: i32,
    top: i32,
    width: usize,
    height: usize,
    levels: Vec<u8>,
}

impl Raster {
    fn from(bm: &freetype::Bitmap, left: i32, top: i32, mono: bool) -> Self {
        let (width, height) = (bm.width() as usize, bm.rows() as usize);
        let pitch = bm.pitch().unsigned_abs() as usize;
        let buf = bm.buffer();
        let mut levels = Vec::with_capacity(width * height);
        for y in 0..height {
            let row = &buf[y * pitch..];
            for x in 0..width {
                levels.push(if mono {
                    (row[x / 8] >> (7 - x % 8) & 1) * 3
                } else {
                    ((row[x] as u32 * 3 + 127) / 255) as u8
                });
            }
        }
        Self { left, top, width, height, levels }
    }

    /// An anti-aliased bitmap, each pixel's coverage sorted into a level:
    /// 1, 2 and 3 from `cutoffs` up.
    fn coverage(bm: &freetype::Bitmap, left: i32, top: i32, cutoffs: [u8; 3]) -> Self {
        let (width, height) = (bm.width() as usize, bm.rows() as usize);
        let pitch = bm.pitch().unsigned_abs() as usize;
        let buf = bm.buffer();
        let levels = (0..height).flat_map(|y| buf[y * pitch..][..width].iter().map(|&a| level(a, cutoffs))).collect();
        Self { left, top, width, height, levels }
    }

    fn get(&self, x: i32, y: i32) -> u8 {
        let (cx, cy) = (x - self.left, self.top - y);
        if cx < 0 || cy < 0 || cx as usize >= self.width || cy as usize >= self.height {
            0
        } else {
            self.levels[cy as usize * self.width + cx as usize]
        }
    }

    /// Crop empty borders, then pack rows at `bpp` bits per pixel, MSB first.
    fn pack(&mut self, bpp: u8) -> (usize, usize, Vec<u8>) {
        let ink = |x: usize, y: usize| self.levels[y * self.width + x] > 0;
        let rows: Vec<usize> = (0..self.height).filter(|&y| (0..self.width).any(|x| ink(x, y))).collect();
        let cols: Vec<usize> = (0..self.width).filter(|&x| (0..self.height).any(|y| ink(x, y))).collect();
        let (Some(&y0), Some(&y1), Some(&x0), Some(&x1)) = (rows.first(), rows.last(), cols.first(), cols.last()) else {
            *self = Self { left: 0, top: 0, width: 0, height: 0, levels: vec![] };
            return (0, 0, vec![]);
        };
        let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);
        let stride = (w * bpp as usize).div_ceil(8);
        let mut bits = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                let level = self.levels[(y + y0) * self.width + x + x0];
                if bpp == 2 {
                    bits[y * stride + x / 4] |= level << (6 - 2 * (x % 4));
                } else if level >= 2 {
                    bits[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        self.left += x0 as i32;
        self.top -= y0 as i32;
        (self.width, self.height) = (w, h);
        (w, h, bits)
    }
}

/// Kerning of `units` (font units) at `scale` pixels per unit, in 64ths of
/// a pixel: exact for `--render aa`, whole pixels for mono.
fn kern_dx(units: i32, scale: f32, render: Render) -> i16 {
    let px = units as f32 * scale;
    (if render == Render::Aa { px * 64.0 } else { px.round() * 64.0 }).round() as i16
}

/// The ink level of coverage `a`: how many of `cutoffs` it reaches.
fn level(a: u8, cutoffs: [u8; 3]) -> u8 {
    cutoffs.iter().filter(|&&c| a >= c).count() as u8
}

/// Combine the black-and-white rendering `m` with the anti-aliased `g`: pixels
/// black in `m` stay black (3, or 2 where `g` is light), the rest get at most
/// level 1 from `g`. So levels 2-3 are exactly `m`.
fn merge(m: &Raster, g: &Raster) -> Raster {
    let left = m.left.min(g.left);
    let top = m.top.max(g.top);
    let right = (m.left + m.width as i32).max(g.left + g.width as i32);
    let bottom = (m.top - m.height as i32).min(g.top - g.height as i32);
    let (width, height) = ((right - left).max(0) as usize, (top - bottom).max(0) as usize);
    let mut levels = Vec::with_capacity(width * height);
    for row in 0..height as i32 {
        for col in 0..width as i32 {
            let (x, y) = (left + col, top - row);
            let (mv, gv) = (m.get(x, y), g.get(x, y));
            levels.push(if mv == 3 { gv.max(2) } else { gv.min(1) });
        }
    }
    Raster { left, top, width, height, levels }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raster(left: i32, top: i32, width: usize, levels: &[u8]) -> Raster {
        Raster { left, top, width, height: levels.len() / width, levels: levels.to_vec() }
    }

    #[test]
    fn merge_keeps_mono_black_and_softens_edges() {
        let m = raster(1, 0, 2, &[3, 3]); // black at x=1,2
        let g = raster(0, 0, 4, &[1, 3, 1, 2]); // gray from x=0..3
        let r = merge(&m, &g);
        assert_eq!((r.left, r.width), (0, 4));
        assert_eq!(r.levels, [1, 3, 2, 1], "edges at most 1, black stays >= 2");
    }

    #[test]
    fn coverage_sorts_into_levels() {
        let cut = [64, 128, 192];
        let got: Vec<u8> = [0, 63, 64, 127, 128, 191, 192, 255].iter().map(|&a| level(a, cut)).collect();
        assert_eq!(got, [0, 0, 1, 1, 2, 2, 3, 3]);
    }

    #[test]
    fn pack_crops_and_packs_two_bits() {
        let mut r = raster(0, 2, 3, &[0, 0, 0, 0, 3, 1, 0, 0, 0]);
        let (w, h, bits) = r.pack(2);
        assert_eq!((w, h, r.left, r.top), (2, 1, 1, 1));
        assert_eq!(bits, [0b1101_0000], "levels 3, 1, then padding");
        let mut r = raster(0, 0, 2, &[3, 1]);
        assert_eq!(r.pack(1).2, [0b1000_0000], "1 bpp keeps levels 2-3");
    }
}
