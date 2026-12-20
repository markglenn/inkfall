//! FreeType for `no_std` + `alloc`: the vendored C library (TrueType and
//! CFF/OpenType fonts, the auto-hinter, the anti-aliased and monochrome
//! renderers), with a small safe [`Face`] over it.
//!
//! FreeType allocates with the C library's `malloc`, which the final binary
//! supplies (on the PC, the system's; Inkfall's firmware sends newlib's to
//! its Rust heap).

#![no_std]

extern crate alloc;

use alloc::{rc::Rc, string::String, vec::Vec};
use core::ffi::{CStr, c_char, c_int, c_uchar, c_void};

mod sys {
    use super::*;

    #[repr(C)]
    pub struct Slot {
        pub buffer: *const c_uchar,
        pub width: u32,
        pub rows: u32,
        pub pitch: u32,
        pub left: i32,
        pub top: i32,
        pub advance_x: i64,
        pub linear_hori_advance: i64,
    }

    unsafe extern "C" {
        pub fn ift_open(data: *const c_uchar, len: i64, lib: *mut *mut c_void, face: *mut *mut c_void) -> c_int;
        pub fn ift_close(lib: *mut c_void, face: *mut c_void);
        pub fn ift_error(err: c_int) -> *const c_char;
        pub fn ift_em_size(face: *mut c_void) -> i32;
        pub fn ift_char_index(face: *mut c_void, c: u32) -> u32;
        pub fn ift_set_pixel_size(face: *mut c_void, px: u32, asc: *mut i64, desc: *mut i64, height: *mut i64) -> c_int;
        pub fn ift_load(face: *mut c_void, glyph: u32, by_index: c_int, flags: i32, render: c_int, out: *mut Slot) -> c_int;
        pub fn ift_axis_count(lib: *mut c_void, face: *mut c_void, count: *mut u32) -> c_int;
        pub fn ift_axes(lib: *mut c_void, face: *mut c_void, tags: *mut u32, min: *mut i64, def: *mut i64, max: *mut i64, count: u32) -> c_int;
        pub fn ift_style_count() -> u32;
        pub fn ift_style_script(style: u32) -> *const c_char;
        pub fn ift_style_is_default(style: u32) -> c_int;
        pub fn ift_fallback_style(lib: *mut c_void) -> c_int;
        pub fn ift_default_style(lib: *mut c_void) -> c_int;
        pub fn ift_style_map(lib: *mut c_void, face: *mut c_void, map: *mut *mut u16, count: *mut u32) -> c_int;
        pub fn ift_set_design(face: *mut c_void, coords: *const i64, count: u32) -> c_int;
    }
}

/// A FreeType error: its number and message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error(pub i32);

impl Error {
    pub fn message(self) -> &'static str {
        // SAFETY: FreeType's error strings are static C strings.
        unsafe { CStr::from_ptr(sys::ift_error(self.0)) }.to_str().unwrap_or("FreeType error")
    }
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "{} (FreeType error {:#x})", self.message(), self.0)
    }
}

impl From<Error> for String {
    fn from(e: Error) -> String {
        alloc::format!("{e}")
    }
}

fn check(err: c_int) -> Result<(), Error> {
    if err == 0 { Ok(()) } else { Err(Error(err)) }
}

/// What to load: a character, or a glyph by index.
#[derive(Clone, Copy, Debug)]
pub enum Glyph {
    Char(char),
    Index(u32),
}

/// A size's metrics, 26.6.
#[derive(Clone, Copy, Debug)]
pub struct SizeMetrics {
    pub ascender: i64,
    pub descender: i64,
    pub height: i64,
}

/// A loaded glyph: its bitmap as FreeType left it, and advances.
pub struct Slot<'a> {
    /// `rows` rows `pitch` bytes apart.
    pub buffer: &'a [u8],
    pub width: u32,
    pub rows: u32,
    pub pitch: u32,
    pub left: i32,
    pub top: i32,
    /// Hinted advance, 26.6.
    pub advance_x: i64,
    /// Unhinted advance, 16.16.
    pub linear_hori_advance: i64,
}

/// A variable font's axis, its values 16.16.
#[derive(Clone, Copy, Debug)]
pub struct Axis {
    pub tag: [u8; 4],
    pub minimum: i64,
    pub default: i64,
    pub maximum: i64,
}

/// A font file opened in its own FreeType library. Not `Send`: FreeType's
/// objects belong to one thread.
pub struct Face {
    lib: *mut c_void,
    face: *mut c_void,
    // FreeType reads the file in place: kept until the face is done.
    _data: Rc<Vec<u8>>,
}

impl Face {
    /// Open a font file's bytes (its first face).
    pub fn open(data: impl Into<Rc<Vec<u8>>>) -> Result<Self, Error> {
        let data = data.into();
        let (mut lib, mut face) = (core::ptr::null_mut(), core::ptr::null_mut());
        // SAFETY: `data` outlives the face (held in it); on failure the glue
        // has freed what it made.
        check(unsafe { sys::ift_open(data.as_ptr(), data.len() as i64, &mut lib, &mut face) })?;
        Ok(Self { lib, face, _data: data })
    }

    /// Font units per em.
    pub fn em_size(&self) -> i32 {
        // SAFETY: a live face.
        unsafe { sys::ift_em_size(self.face) }
    }

    /// The glyph index of `c`; 0 if the font doesn't have it.
    pub fn char_index(&self, c: char) -> u32 {
        // SAFETY: a live face.
        unsafe { sys::ift_char_index(self.face, c as u32) }
    }

    /// `FT_Set_Pixel_Sizes(0, px)`, then the size's metrics.
    pub fn set_pixel_size(&mut self, px: u32) -> Result<SizeMetrics, Error> {
        let mut m = SizeMetrics { ascender: 0, descender: 0, height: 0 };
        // SAFETY: a live face; the glue writes the three numbers.
        check(unsafe { sys::ift_set_pixel_size(self.face, px, &mut m.ascender, &mut m.descender, &mut m.height) })?;
        Ok(m)
    }

    /// `FT_Load_Char` or `FT_Load_Glyph` with `flags` (`FT_LOAD_*`), then,
    /// if `render`, `FT_Render_Glyph` in `FT_RENDER_MODE_NORMAL`.
    pub fn load(&mut self, glyph: Glyph, flags: i32, render: bool) -> Result<Slot<'_>, Error> {
        let (code, by_index) = match glyph {
            Glyph::Char(c) => (c as u32, 0),
            Glyph::Index(i) => (i, 1),
        };
        let mut s = sys::Slot { buffer: core::ptr::null(), width: 0, rows: 0, pitch: 0, left: 0, top: 0, advance_x: 0, linear_hori_advance: 0 };
        // SAFETY: a live face; the glue fills `s`.
        check(unsafe { sys::ift_load(self.face, code, by_index, flags, render as c_int, &mut s) })?;
        let len = s.pitch as usize * s.rows as usize;
        // SAFETY: FreeType's bitmap is `rows` rows of `pitch` bytes, and lives
        // until the next load on this face, which needs `&mut self`: not
        // while the returned slot is held.
        let buffer = if s.buffer.is_null() || len == 0 { &[][..] } else { unsafe { core::slice::from_raw_parts(s.buffer, len) } };
        Ok(Slot {
            buffer,
            width: s.width,
            rows: s.rows,
            pitch: s.pitch,
            left: s.left,
            top: s.top,
            advance_x: s.advance_x,
            linear_hori_advance: s.linear_hori_advance,
        })
    }

    /// A variable font's axes; an error if it isn't one.
    pub fn axes(&self) -> Result<Vec<Axis>, Error> {
        let mut n = 0;
        // SAFETY: a live face and its library.
        check(unsafe { sys::ift_axis_count(self.lib, self.face, &mut n) })?;
        let n = n as usize;
        let (mut tags, mut min, mut def, mut max) = (alloc::vec![0u32; n], alloc::vec![0i64; n], alloc::vec![0i64; n], alloc::vec![0i64; n]);
        // SAFETY: each array has room for `n`.
        check(unsafe { sys::ift_axes(self.lib, self.face, tags.as_mut_ptr(), min.as_mut_ptr(), def.as_mut_ptr(), max.as_mut_ptr(), n as u32) })?;
        Ok((0..n).map(|i| Axis { tag: tags[i].to_be_bytes(), minimum: min[i], default: def[i], maximum: max[i] }).collect())
    }

    /// `FT_Set_Var_Design_Coordinates`: one 16.16 value per axis (at most 16).
    pub fn set_design_coordinates(&mut self, coords: &[i64]) -> Result<(), Error> {
        // SAFETY: a live face; `coords` is `len` values.
        check(unsafe { sys::ift_set_design(self.face, coords.as_ptr(), coords.len() as u32) })
    }
}

/// The auto-hinter's per-glyph styles: the low bits ([`STYLE_MASK`]) are an
/// index into [`autohint_styles`], the high ones flags.
pub const STYLE_MASK: u16 = 0x1FFF;

/// One of the auto-hinter's styles: a script's hinting, for its default
/// coverage or an OpenType feature's (small caps, superscripts, ...).
#[derive(Clone, Copy, Debug)]
pub struct AutohintStyle {
    /// The script's short name in FreeType: "latn", "cyrl", "none", ...
    pub script: &'static str,
    /// The script's default coverage, not a feature's.
    pub default_coverage: bool,
}

/// The auto-hinter's styles, in its order (a style's number is its index).
pub fn autohint_styles() -> Vec<AutohintStyle> {
    // SAFETY: static tables in the glue; the names are static C strings.
    (0..unsafe { sys::ift_style_count() })
        .map(|i| AutohintStyle {
            script: unsafe { CStr::from_ptr(sys::ift_style_script(i)) }.to_str().unwrap_or(""),
            default_coverage: unsafe { sys::ift_style_is_default(i) } != 0,
        })
        .collect()
}

impl Face {
    /// The auto-hinter's style for glyphs of no script it knows (its
    /// "fallback-script": CJK, as built here), and its default script's
    /// (Latin), by index into [`autohint_styles`].
    pub fn autohint_fallback_and_default(&self) -> Option<(u16, u16)> {
        // SAFETY: a live library.
        let (f, d) = unsafe { (sys::ift_fallback_style(self.lib), sys::ift_default_style(self.lib)) };
        (f >= 0 && d >= 0).then_some((f as u16, d as u16))
    }

    /// The auto-hinter's style for each glyph (FreeType's
    /// "glyph-to-script-map"), worked out now if it isn't yet. The
    /// auto-hinter reads it when it hints a glyph, so changes take effect.
    /// It is made again after the variation axes change.
    pub fn autohint_style_map(&mut self) -> Result<&mut [u16], Error> {
        let (mut map, mut count) = (core::ptr::null_mut(), 0);
        // SAFETY: a live face and its library.
        check(unsafe { sys::ift_style_map(self.lib, self.face, &mut map, &mut count) })?;
        if map.is_null() {
            return Ok(&mut []);
        }
        // SAFETY: the auto-hinter's array of one entry per glyph, owned by
        // the face; borrowed mutably from it, so nothing else here can
        // free it (setting axes) meanwhile.
        Ok(unsafe { core::slice::from_raw_parts_mut(map, count as usize) })
    }
}

impl Drop for Face {
    fn drop(&mut self) {
        // SAFETY: made by ift_open, done once.
        unsafe { sys::ift_close(self.lib, self.face) }
    }
}
