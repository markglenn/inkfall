//! Convert a TrueType/OpenType font into an Inkfall bitmap font (`.ifnt`):
//! the command line around `inkfall-fontconv`, which does the converting
//! (the device runs the same code), over the FreeType built from source that
//! the device runs (`freetype-nostd`), so the files are the same, byte for
//! byte. Built with `--no-default-features --features system`, it uses the
//! system's FreeType instead, to compare against.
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

use inkfall_core::bitfont::BitmapFont;
use inkfall_fontconv::{FreeType, Hint, Options, Progress, Render, charset};

#[cfg(all(feature = "system", feature = "vendored"))]
compile_error!("features `system` and `vendored` both export FreeType's symbols: pick one");
#[cfg(not(any(feature = "system", feature = "vendored")))]
compile_error!("needs a FreeType: feature `vendored` (the default) or `system`");

/// The FreeType that converts.
#[cfg(feature = "vendored")]
type Face = inkfall_fontconv::vendored::VendoredFace;
#[cfg(feature = "system")]
type Face = inkfall_fontconv::system::SystemFace;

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
    let loading = |e| format!("loading {}: {e}", args.input);
    let font = convert(&mut Face::open(data.clone()).map_err(loading)?, &data, &args.opts)?;
    let bytes = font.encode();
    BitmapFont::parse(&bytes).map_err(|e| format!("self-check failed: {e}"))?;
    std::fs::write(&args.output, &bytes).map_err(|e| format!("writing {}: {e}", args.output))?;
    eprintln!("wrote {} ({} KB)", args.output, bytes.len().div_ceil(1024));
    Ok(())
}

/// Convert, telling what's made as it goes.
fn convert(face: &mut impl FreeType, data: &[u8], opts: &Options) -> Result<BitmapFont, String> {
    inkfall_fontconv::convert(face, data, opts, |p| match p {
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
    })
}

#[cfg(test)]
mod tests {
    use super::Face;
    use inkfall_fontconv::{Job, Options, Render};

    /// Step by step, the job makes what `convert` makes, in small steps,
    /// with progress that only grows and ends at the total.
    #[test]
    fn a_job_in_steps_matches_convert() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fonts-src/AtkinsonHyperlegible-Regular.ttf");
        let data = std::fs::read(path).unwrap();
        let opts = Options { render: Render::Aa, sizes: vec![16, 24], ..Options::default() };
        let mut face = Face::open(data.clone()).unwrap();
        let whole = inkfall_fontconv::convert(&mut face, &data, &opts, |_| {}).unwrap();

        let mut face = Face::open(data.clone()).unwrap();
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

}
