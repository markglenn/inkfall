//! [`FreeType`] over the system's FreeType (freetype-rs), for the PC tool
//! and the simulator; and a [`Converter`] the simulator's app runs in the
//! background. Feature `system`.

use std::{
    format,
    rc::Rc,
    string::{String, ToString},
    vec::Vec,
};

use freetype::{Library, RenderMode, face::LoadFlag, ffi};
use inkfall_core::convert::Converter;

use crate::{FreeType, GlyphRef, Job, Metrics, Options, Slot};

/// A face in the system's FreeType (freetype-rs), with its own library.
pub struct SystemFace {
    // Before `lib`: a face is done before its library.
    face: freetype::Face,
    lib: Library,
}

impl SystemFace {
    /// Open a font file's bytes.
    pub fn open(data: impl Into<Rc<Vec<u8>>>) -> Result<Self, String> {
        let lib = Library::init().map_err(|e| format!("FreeType: {e}"))?;
        let face = lib.new_memory_face(data, 0).map_err(|e| e.to_string())?;
        Ok(Self { face, lib })
    }
}

impl FreeType for SystemFace {
    fn em_size(&self) -> i32 {
        self.face.em_size() as i32
    }

    fn char_index(&self, c: char) -> u32 {
        self.face.get_char_index(c as usize).unwrap_or(0)
    }

    fn set_axes(&mut self, axes: &[([u8; 4], f32)]) -> Result<Vec<([u8; 4], f64)>, String> {
        set_axes(&self.lib, &mut self.face, axes)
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
        return Err("axes given, but this is not a variable font".into());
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

/// Converts typeface files for the app with the system's FreeType, as
/// `scripts/add-font.sh` does ([`Options::card`]).
#[derive(Default)]
pub struct SystemConverter {
    job: Option<(Job, SystemFace, Rc<Vec<u8>>)>,
}

impl Converter for SystemConverter {
    fn start(&mut self, data: Vec<u8>, axes: &[([u8; 4], f32)]) -> Result<(), String> {
        self.job = None;
        let data = Rc::new(data);
        let face = SystemFace::open(data.clone())?;
        self.job = Some((Job::new(Options::card(axes.to_vec()))?, face, data));
        Ok(())
    }

    fn step(&mut self) -> Result<Option<Vec<u8>>, String> {
        let (job, face, data) = self.job.as_mut().ok_or("nothing to convert")?;
        let font = job.step(face, data, |_| {})?;
        if font.is_some() {
            self.job = None;
        }
        Ok(font.map(|f| f.encode()))
    }

    fn progress(&self) -> (u64, u64) {
        self.job.as_ref().map_or((0, 1), |(job, ..)| job.progress())
    }
}

#[cfg(test)]
mod tests {
    use freetype::face::LoadFlag;

    use crate::load;

    #[test]
    fn load_flags_are_freetype_s() {
        assert_eq!(LoadFlag::NO_HINTING.bits() as u32, load::NO_HINTING);
        assert_eq!(LoadFlag::RENDER.bits() as u32, load::RENDER);
        assert_eq!(LoadFlag::FORCE_AUTOHINT.bits() as u32, load::FORCE_AUTOHINT);
        assert_eq!(LoadFlag::TARGET_LIGHT.bits() as u32, load::TARGET_LIGHT);
        assert_eq!(LoadFlag::TARGET_MONO.bits() as u32, load::TARGET_MONO);
    }
}
