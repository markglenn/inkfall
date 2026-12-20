//! Convert a TrueType/OpenType font into an Inkfall bitmap font (`.ifnt`):
//! the command line around `inkfall-fontconv`, which does the converting
//! (the device will run the same code), over the system's FreeType.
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

use freetype::{Library, RenderMode, face::LoadFlag, ffi};
use inkfall_core::bitfont::BitmapFont;
use inkfall_fontconv::{FreeType, GlyphRef, Hint, Metrics, Options, Progress, Render, Slot, charset};

struct Args {
    input: String,
    output: String,
    opts: Options,
}

fn parse_args() -> Result<Args, String> {
    let mut pos = Vec::new();
    let Options { mut sizes, mut hint, mut render, mut levels, mut bpp, mut axes, mut ranges } = Options::default();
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
    let opts = Options { sizes, hint, render, levels, bpp, axes, ranges };
    opts.check()?;
    Ok(Args { input, output, opts })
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
    let face = lib.new_memory_face(data.clone(), 0).map_err(|e| format!("loading {}: {e}", args.input))?;
    let mut face = Face { lib: &lib, face };
    let font = inkfall_fontconv::convert(&mut face, &data, &args.opts, |p| match p {
        Progress::Axis { tag, value } => eprintln!("axis {}: {value}", String::from_utf8_lossy(&tag).trim()),
        Progress::Ligatures(ligatures) => {
            let shown: Vec<String> = ligatures
                .iter()
                .map(|&(a, b, l)| format!("{}{}>{}", char::from_u32(a).unwrap_or('?'), char::from_u32(b).unwrap_or('?'), char::from_u32(l).unwrap_or('?')))
                .collect();
            eprintln!("ligatures: {}", shown.join(" "));
        }
        Progress::Size { size: s, .. } => eprintln!(
            "{:>3}px: {} glyphs, {} kerning pairs, ascent {}, descent {}, line {}",
            s.px,
            s.glyphs.len(),
            s.kerning.len(),
            s.ascent,
            s.descent,
            s.line_height
        ),
    })?;
    let bytes = font.encode();
    BitmapFont::parse(&bytes).map_err(|e| format!("self-check failed: {e}"))?;
    std::fs::write(&args.output, &bytes).map_err(|e| format!("writing {}: {e}", args.output))?;
    eprintln!("wrote {} ({} KB)", args.output, bytes.len().div_ceil(1024));
    Ok(())
}

/// A face in the system's FreeType (freetype-rs).
struct Face<'l> {
    lib: &'l Library,
    face: freetype::Face,
}

impl FreeType for Face<'_> {
    fn em_size(&self) -> i32 {
        self.face.em_size() as i32
    }

    fn char_index(&self, c: char) -> u32 {
        self.face.get_char_index(c as usize).unwrap_or(0)
    }

    fn set_axes(&mut self, axes: &[([u8; 4], f32)]) -> Result<Vec<([u8; 4], f64)>, String> {
        set_axes(self.lib, &mut self.face, axes)
    }

    fn set_pixel_size(&mut self, px: u16) -> Result<Metrics, String> {
        self.face.set_pixel_sizes(0, px as u32).map_err(|e| e.to_string())?;
        let m = self.face.size_metrics().ok_or("no size metrics")?;
        Ok(Metrics { ascender: m.ascender as i64, descender: m.descender as i64, height: m.height as i64 })
    }

    fn load(&mut self, glyph: GlyphRef, flags: u32, render: bool) -> Result<Slot<'_>, String> {
        let flags = LoadFlag::from_bits(flags as _).ok_or("unknown load flags")?;
        match glyph {
            GlyphRef::Char(c) => self.face.load_char(c as usize, flags),
            GlyphRef::Index(i) => self.face.load_glyph(i, flags),
        }
        .map_err(|e| e.to_string())?;
        let slot = self.face.glyph();
        if render {
            slot.render_glyph(RenderMode::Normal).map_err(|e| format!("rendering: {e}"))?;
        }
        let raw = slot.raw();
        let bm = &raw.bitmap;
        let pitch = bm.pitch.unsigned_abs() as usize;
        let len = pitch * bm.rows as usize;
        // SAFETY: FreeType's bitmap is `rows` rows of `pitch` bytes, and
        // lives until the next load on this face, which needs `&mut self`:
        // not while the returned slot is held.
        let buffer = if bm.buffer.is_null() || len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(bm.buffer, len) } };
        Ok(Slot {
            buffer,
            width: bm.width as usize,
            rows: bm.rows as usize,
            pitch,
            left: raw.bitmap_left,
            top: raw.bitmap_top,
            advance_x: raw.advance.x as i64,
            linear_hori_advance: raw.linearHoriAdvance as i64,
        })
    }
}

/// Pick a variable font's instance: each named axis gets its value (clamped to
/// the axis range), the rest keep their defaults.
fn set_axes(lib: &Library, face: &mut freetype::Face, axes: &[([u8; 4], f32)]) -> Result<Vec<([u8; 4], f64)>, String> {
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
        let mut set = Vec::new();
        for (tag, value) in axes {
            let want = u32::from_be_bytes(*tag) as ffi::FT_ULong;
            let i = list.iter().position(|a| a.tag == want).ok_or_else(|| {
                let have: Vec<String> = list.iter().map(|a| String::from_utf8_lossy(&(a.tag as u32).to_be_bytes()).into_owned()).collect();
                format!("font has no {:?} axis (it has {})", String::from_utf8_lossy(tag), have.join(", "))
            })?;
            let a = &list[i];
            coords[i] = ((*value as f64 * 65536.0) as ffi::FT_Fixed).clamp(a.minimum, a.maximum);
            set.push((*tag, coords[i] as f64 / 65536.0));
        }
        // SAFETY: `coords` has one entry per axis.
        if unsafe { ffi::FT_Set_Var_Design_Coordinates(raw, coords.len() as u32, coords.as_ptr()) } != 0 {
            return Err("FreeType refused the axis values".to_string());
        }
        Ok(set)
    })();
    // SAFETY: `mm` came from FT_Get_MM_Var on this library.
    unsafe { ffi::FT_Done_MM_Var(lib.raw(), mm) };
    result
}

#[cfg(test)]
mod tests {
    use freetype::face::LoadFlag;
    use inkfall_fontconv::{Job, Options, Render, load};

    /// Step by step, the job makes what `convert` makes, in small steps,
    /// with progress that only grows and ends at the total.
    #[test]
    fn a_job_in_steps_matches_convert() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fonts-src/AtkinsonHyperlegible-Regular.ttf");
        let data = std::fs::read(path).unwrap();
        let lib = freetype::Library::init().unwrap();
        let opts = Options { render: Render::Aa, sizes: vec![16, 24], ..Options::default() };
        let mut face = super::Face { lib: &lib, face: lib.new_memory_face(data.clone(), 0).unwrap() };
        let whole = inkfall_fontconv::convert(&mut face, &data, &opts, |_| {}).unwrap();

        let mut face = super::Face { lib: &lib, face: lib.new_memory_face(data.clone(), 0).unwrap() };
        let mut job = Job::new(opts).unwrap();
        let (mut last, mut steps, mut slowest) = (0, 0, std::time::Duration::ZERO);
        let font = loop {
            let t = std::time::Instant::now();
            let out = job.step(&mut face, &data, |_| {}).unwrap();
            slowest = slowest.max(t.elapsed());
            steps += 1;
            let (done, total) = job.progress();
            assert!(done >= last && done <= total, "{done} after {last}, of {total}");
            last = done;
            if let Some(f) = out {
                assert_eq!(done, total, "all done");
                break f;
            }
        };
        assert_eq!(font.encode(), whole.encode(), "the same file");
        assert!(steps > 100, "small steps: {steps}");
        eprintln!("{steps} steps, slowest {slowest:?}");
    }

    #[test]
    fn load_flags_are_freetype_s() {
        assert_eq!(LoadFlag::NO_HINTING.bits() as u32, load::NO_HINTING);
        assert_eq!(LoadFlag::RENDER.bits() as u32, load::RENDER);
        assert_eq!(LoadFlag::FORCE_AUTOHINT.bits() as u32, load::FORCE_AUTOHINT);
        assert_eq!(LoadFlag::TARGET_LIGHT.bits() as u32, load::TARGET_LIGHT);
        assert_eq!(LoadFlag::TARGET_MONO.bits() as u32, load::TARGET_MONO);
    }
}
