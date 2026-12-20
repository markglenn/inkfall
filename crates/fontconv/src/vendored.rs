//! [`FreeType`] over FreeType built from source (`freetype-nostd`): the
//! device's, and the PC's when checking that the two agree. Feature
//! `vendored`.

use alloc::{
    format,
    rc::Rc,
    string::{String, ToString},
    vec::Vec,
};

use freetype_nostd::{Face, Glyph};

use crate::{FreeType, GlyphRef, Metrics, Slot};

/// A face in the vendored FreeType, with its own library. Its auto-hinter
/// gets the styles FreeType with HarfBuzz would give glyphs only GSUB
/// reaches ([`crate::gsub_styles`]).
pub struct VendoredFace {
    face: Face,
    data: Rc<Vec<u8>>,
}

impl VendoredFace {
    /// Open a font file's bytes.
    pub fn open(data: impl Into<Rc<Vec<u8>>>) -> Result<Self, String> {
        let data = data.into();
        let mut f = Self { face: Face::open(data.clone())?, data };
        f.style_glyphs();
        Ok(f)
    }

    /// Fill in the auto-hinter's styles, made anew when it's opened and when
    /// the axes change.
    fn style_glyphs(&mut self) {
        let styles = freetype_nostd::autohint_styles();
        let Some((fallback, default)) = self.face.autohint_fallback_and_default() else { return };
        let styles: Vec<crate::gsub_styles::Style> = styles.iter().map(|s| crate::gsub_styles::Style { script: s.script, default_coverage: s.default_coverage }).collect();
        if let Ok(map) = self.face.autohint_style_map() {
            crate::gsub_styles::assign(&self.data, map, &styles, fallback, default);
        }
    }
}

impl crate::OpenFace for VendoredFace {
    fn open(data: Rc<Vec<u8>>) -> Result<Self, String> {
        VendoredFace::open(data)
    }
}

/// Converts typeface files for the app with the vendored FreeType.
pub type VendoredConverter = crate::FaceConverter<VendoredFace>;

impl FreeType for VendoredFace {
    fn em_size(&self) -> i32 {
        self.face.em_size()
    }

    fn char_index(&self, c: char) -> u32 {
        self.face.char_index(c)
    }

    fn set_axes(&mut self, axes: &[([u8; 4], f32)]) -> Result<Vec<([u8; 4], f64)>, String> {
        let list = self.face.axes().map_err(|_| String::from("axes given, but this is not a variable font"))?;
        let mut coords: Vec<i64> = list.iter().map(|a| a.default).collect();
        let mut set = Vec::new();
        for (tag, value) in axes {
            let i = list.iter().position(|a| a.tag == *tag).ok_or_else(|| {
                let have: Vec<String> = list.iter().map(|a| String::from_utf8_lossy(&a.tag).into_owned()).collect();
                format!("font has no {:?} axis (it has {})", String::from_utf8_lossy(tag), have.join(", "))
            })?;
            let a = &list[i];
            // As the system one: f32 to f64, scaled, truncated to 16.16.
            coords[i] = ((*value as f64 * 65536.0) as i64).clamp(a.minimum, a.maximum);
            set.push((*tag, coords[i] as f64 / 65536.0));
        }
        self.face.set_design_coordinates(&coords).map_err(|_| "FreeType refused the axis values".to_string())?;
        self.style_glyphs();
        Ok(set)
    }

    fn set_pixel_size(&mut self, px: u16) -> Result<Metrics, String> {
        let m = self.face.set_pixel_size(px as u32)?;
        Ok(Metrics { ascender: m.ascender, descender: m.descender, height: m.height })
    }

    fn load(&mut self, glyph: GlyphRef, flags: u32, render: bool) -> Result<Slot<'_>, String> {
        let glyph = match glyph {
            GlyphRef::Char(c) => Glyph::Char(c),
            GlyphRef::Index(i) => Glyph::Index(i),
        };
        let s = self.face.load(glyph, flags as i32, render).map_err(|e| if render { format!("rendering: {e}") } else { e.to_string() })?;
        Ok(Slot {
            buffer: s.buffer,
            width: s.width as usize,
            rows: s.rows as usize,
            pitch: s.pitch as usize,
            left: s.left,
            top: s.top,
            advance_x: s.advance_x,
            linear_hori_advance: s.linear_hori_advance,
        })
    }
}

