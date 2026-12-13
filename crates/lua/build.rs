//! Compiles the vendored Lua and the C glue with the `cc` crate.
//!
//! Hosted targets use the system C compiler and libc. Bare-metal targets need
//! a cross C compiler (found below for ESP32 Xtensa chips, or set `CC_<target>`)
//! and a libc at link time, supplied by the final binary: see the README.

use std::env;
use std::path::PathBuf;

/// Always built: the core, the auxiliary library and the libraries that do
/// not touch the operating system. `linit.c` is left out on purpose: it
/// references every library, and Rust opens the chosen ones itself.
const CORE: &[&str] = &[
    "lapi.c", "lcode.c", "lctype.c", "ldebug.c", "ldo.c", "ldump.c", "lfunc.c", "lgc.c",
    "llex.c", "lmem.c", "lobject.c", "lopcodes.c", "lparser.c", "lstate.c", "lstring.c",
    "ltable.c", "ltm.c", "lundump.c", "lvm.c", "lzio.c", "lauxlib.c", "lbaselib.c",
    "lcorolib.c", "lmathlib.c", "lstrlib.c", "ltablib.c", "lutf8lib.c",
];

/// Optional libraries, each behind a cargo feature.
const OPTIONAL: &[(&str, &str)] = &[
    ("CARGO_FEATURE_LIB_DEBUG", "ldblib.c"),
    ("CARGO_FEATURE_LIB_IO", "liolib.c"),
    ("CARGO_FEATURE_LIB_OS", "loslib.c"),
    ("CARGO_FEATURE_LIB_PACKAGE", "loadlib.c"),
];

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let lua_src = root.join("vendor/lua/src");
    let csrc = root.join("csrc");
    let target = env::var("TARGET").unwrap();

    let mut build = cc::Build::new();
    build
        .include(&lua_src)
        .include(&csrc)
        // Our hooks: print, error output and the hash seed go to Rust.
        .define("LUA_USER_H", "\"lua_nostd_user.h\"")
        // Numbers always use '.', so there is no need for localeconv().
        .define("lua_getlocaledecpoint()", "'.'")
        // Vendored code is not ours to fix; keep the build log readable.
        .warnings(false);

    if env::var_os("CARGO_FEATURE_LUA32").is_some() {
        build.define("LUA_32BITS", None);
    }

    if let Some(chip) = target
        .strip_prefix("xtensa-")
        .and_then(|t| t.strip_suffix("-none-elf"))
    {
        let cc_var = format!("CC_{}", target.replace('-', "_"));
        if env::var_os(&cc_var).is_none() && env::var_os("CC").is_none() {
            build.compiler(format!("xtensa-{chip}-elf-gcc"));
        }
        // Code and data can end up far apart in an ESP32's address map.
        build.flag("-mlongcalls");
    }

    let mut files: Vec<PathBuf> = CORE.iter().map(|f| lua_src.join(f)).collect();
    for (feature, file) in OPTIONAL {
        if env::var_os(feature).is_some() {
            files.push(lua_src.join(file));
        }
    }
    files.push(csrc.join("lua_nostd.c"));

    for file in &files {
        println!("cargo:rerun-if-changed={}", file.display());
    }
    println!("cargo:rerun-if-changed={}", csrc.join("lua_nostd_user.h").display());
    println!("cargo:rerun-if-changed={}", lua_src.display());

    build.files(&files).compile("lua_nostd");
}
