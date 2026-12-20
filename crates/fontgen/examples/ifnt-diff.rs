//! Where two `.ifnt` files differ: per size, the glyphs whose metrics or
//! pixels differ, and the kerning pairs that differ.
//!
//! cargo run -p inkfall-fontgen --example ifnt-diff -- A.ifnt B.ifnt [--show]

use inkfall_core::bitfont::{BitmapFont, Glyph};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let show = args.iter().any(|a| a == "--show");
    let files: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let read = |p: &str| BitmapFont::parse(&std::fs::read(p).unwrap()).unwrap();
    let (a, b) = (read(files[0]), read(files[1]));
    if a.ligatures != b.ligatures {
        println!("ligatures differ: {:?} / {:?}", a.ligatures, b.ligatures);
    }
    for (sa, sb) in a.sizes.iter().zip(&b.sizes) {
        let (mut metrics, mut pixels, mut shown) = (Vec::new(), Vec::new(), 0);
        for ga in &sa.glyphs {
            let Some(gb) = sb.glyphs.iter().find(|g| g.codepoint == ga.codepoint) else {
                println!("{}px U+{:04X} only in the first", sa.px, ga.codepoint);
                continue;
            };
            let m = |g: &Glyph| (g.advance, g.left, g.top, g.width, g.height);
            if m(ga) != m(gb) {
                metrics.push(format!("U+{:04X} {:?}/{:?}", ga.codepoint, m(ga), m(gb)));
            } else if ga.bits != gb.bits {
                let differ = ga.bits.iter().zip(&gb.bits).map(|(x, y)| ((x ^ y) as u32).count_ones()).sum::<u32>();
                pixels.push(format!("{}({differ}b)", char::from_u32(ga.codepoint).unwrap_or('?')));
                if show && shown < 3 {
                    shown += 1;
                    println!("{}px {:?}:", sa.px, char::from_u32(ga.codepoint).unwrap());
                    for (ra, rb) in rows(ga).iter().zip(rows(gb)) {
                        println!("  {ra}   {rb}");
                    }
                }
            }
        }
        let kern = sa.kerning.iter().zip(&sb.kerning).filter(|(x, y)| x != y).count() + sa.kerning.len().abs_diff(sb.kerning.len());
        println!(
            "{}px: {} of {} glyphs differ in metrics, {} in pixels, {} kerning pairs{}{}",
            sa.px,
            metrics.len(),
            sa.glyphs.len(),
            pixels.len(),
            kern,
            if metrics.is_empty() { String::new() } else { format!("\n  metrics: {}", metrics.join(", ")) },
            if pixels.is_empty() { String::new() } else { format!("\n  pixels: {}", pixels.join(" ")) },
        );
    }
}

fn rows(g: &Glyph) -> Vec<String> {
    let stride = (g.width as usize * g.bpp as usize).div_ceil(8);
    (0..g.height as usize)
        .map(|y| {
            (0..g.width as usize)
                .map(|x| {
                    let bit = x * g.bpp as usize;
                    let v = (g.bits[y * stride + bit / 8] >> (8 - g.bpp as usize - bit % 8)) & ((1 << g.bpp) - 1);
                    [' ', '.', '+', '#'][if g.bpp == 1 { v as usize * 3 } else { v as usize }]
                })
                .collect()
        })
        .collect()
}
