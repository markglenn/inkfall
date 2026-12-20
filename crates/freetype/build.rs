//! Compiles the vendored FreeType's chosen modules and the C glue with `cc`.
//!
//! Hosted targets use the system C compiler and libc. Bare-metal targets need
//! a cross C compiler (found below for ESP32 Xtensa chips, or set
//! `CC_<target>`) and a libc with `malloc` at link time, supplied by the final
//! binary (Inkfall's firmware links newlib, its allocation going to esp-alloc).

use std::env;
use std::path::PathBuf;

/// Each module's single-file build, plus the base layer's.
const SOURCES: &[&str] = &[
    "base/ftbase.c", "base/ftinit.c", "base/ftsystem.c", "base/ftdebug.c", "base/ftmm.c",
    "base/ftbitmap.c", "base/ftglyph.c",
    "autofit/autofit.c", "truetype/truetype.c", "cff/cff.c", "sfnt/sfnt.c", "smooth/smooth.c",
    "raster/raster.c", "psaux/psaux.c", "pshinter/pshinter.c", "psnames/psnames.c",
];

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ft = root.join("vendor/freetype");
    let csrc = root.join("csrc");
    let target = env::var("TARGET").unwrap();

    let mut build = cc::Build::new();
    build
        .include(&csrc)
        .include(ft.join("include"))
        // The glue reads the auto-hinter's style tables.
        .include(ft.join("src/autofit"))
        .define("FT2_BUILD_LIBRARY", None)
        .define("FT_CONFIG_OPTIONS_H", "<inkfall_ftoption.h>")
        .define("FT_CONFIG_MODULES_H", "<inkfall_ftmodule.h>")
        // FreeType at -O2 on every profile: it's the slow part of converting.
        .opt_level(2)
        // Vendored code is not ours to fix; keep the build log readable.
        .warnings(false);

    if let Some(chip) = target.strip_prefix("xtensa-").and_then(|t| t.strip_suffix("-none-elf")) {
        let cc_var = format!("CC_{}", target.replace('-', "_"));
        if env::var_os(&cc_var).is_none() && env::var_os("CC").is_none() {
            build.compiler(format!("xtensa-{chip}-elf-gcc"));
        }
        // Code and data can end up far apart in an ESP32's address map.
        build.flag("-mlongcalls");
    }

    let mut files: Vec<PathBuf> = SOURCES.iter().map(|f| ft.join("src").join(f)).collect();
    files.push(csrc.join("inkfall_ft.c"));
    println!("cargo:rerun-if-changed={}", csrc.display());
    println!("cargo:rerun-if-changed={}", ft.display());
    build.files(&files).compile("freetype_nostd");
}
