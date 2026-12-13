use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    linker_be_nice();
    check_xtensa_linker_available();
    // Lua (through inkfall-core) is C: it needs newlib's string, number and
    // math functions. The S3 gcc picks the esp32s3 build of each; the system
    // calls behind them are stubbed in `src/libc.rs`.
    assemble_setjmp(); // before -lc, so newlib's is never pulled in
    println!("cargo:rustc-link-arg=-lc");
    println!("cargo:rustc-link-arg=-lm");
    println!("cargo:rustc-link-arg=-lgcc"); // the window spill setjmp calls
    if std::env::var_os("CARGO_FEATURE_QEMU").is_some() {
        bake_card();
    }
    // make sure linkall.x is the last linker script (otherwise might cause problems with flip-link)
    println!("cargo:rustc-link-arg=-Tlinkall.x");
}

#[cfg(unix)]
fn check_xtensa_linker_available() {
    println!("cargo:rerun-if-env-changed=PATH");

    let target = std::env::var("TARGET").unwrap_or_default();
    println!(
        "cargo:rerun-if-env-changed={}",
        cargo_linker_env_var(&target)
    );

    let linker = xtensa_linker(&target);

    let error = match std::process::Command::new(&linker)
        .arg("--version")
        .output()
    {
        Ok(_) => return,
        Err(error) => error,
    };

    panic!(
        "Xtensa linker `{linker}` was not found in PATH or could not be executed: {error}.\n\n\
         Its folder is added to PATH by your shell config (~/.bashrc, ~/.zshenv,\n\
         ~/.config/fish/config.fish): open a new terminal. If the folder\n\
         ~/.rustup/toolchains/esp/xtensa-esp-elf/ is missing, run `espup install --targets esp32s3`."
    );
}

#[cfg(not(unix))]
fn check_xtensa_linker_available() {}

#[cfg(unix)]
fn xtensa_linker(target: &str) -> String {
    if let Some(linker) = cargo_configured_linker(target) {
        return linker;
    }

    target
        .strip_prefix("xtensa-")
        .and_then(|target| target.strip_suffix("-none-elf"))
        .map(|chip| format!("xtensa-{chip}-elf-gcc"))
        .unwrap_or_else(|| "xtensa-esp32-elf-gcc".to_string())
}

#[cfg(unix)]
fn cargo_configured_linker(target: &str) -> Option<String> {
    std::env::var(cargo_linker_env_var(target)).ok()
}

#[cfg(unix)]
fn cargo_linker_env_var(target: &str) -> String {
    let target = target.replace('-', "_").to_ascii_uppercase();
    format!("CARGO_TARGET_{target}_LINKER")
}

fn linker_be_nice() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        let kind = &args[1];
        let what = &args[2];

        match kind.as_str() {
            "undefined-symbol" => match what.as_str() {
                what if what.starts_with("_defmt_") => {
                    eprintln!();
                    eprintln!(
                        "💡 `defmt` not found - make sure `defmt.x` is added as a linker script and you have included `use defmt_rtt as _;`"
                    );
                    eprintln!();
                }
                "_stack_start" => {
                    eprintln!();
                    eprintln!("💡 Is the linker script `linkall.x` missing?");
                    eprintln!();
                }
                what if what.starts_with("esp_rtos_") => {
                    eprintln!();
                    eprintln!(
                        "💡 `esp-radio` has no scheduler enabled. Make sure you have initialized `esp-rtos` or provided an external scheduler."
                    );
                    eprintln!();
                }
                "embedded_test_linker_file_not_added_to_rustflags" => {
                    eprintln!();
                    eprintln!(
                        "💡 `embedded-test` not found - make sure `embedded-test.x` is added as a linker script for tests"
                    );
                    eprintln!();
                }
                "free"
                | "malloc"
                | "calloc"
                | "get_free_internal_heap_size"
                | "malloc_internal"
                | "realloc_internal"
                | "calloc_internal"
                | "free_internal" => {
                    eprintln!();
                    eprintln!(
                        "💡 Did you forget the `esp-alloc` dependency or didn't enable the `compat` feature on it?"
                    );
                    eprintln!();
                }
                _ => (),
            },
            // we don't have anything helpful for "missing-lib" yet
            _ => {
                std::process::exit(1);
            }
        }

        std::process::exit(0);
    }

    println!(
        "cargo:rustc-link-arg=-Wl,--error-handling-script={}",
        std::env::current_exe().unwrap().display()
    );
}

/// Lua raises errors with setjmp/longjmp; newlib's need an OS to handle a
/// trap (see `csrc/setjmp.S`). Passed to the linker as an object, so it is
/// always in and newlib's never is.
fn assemble_setjmp() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("csrc/setjmp.S");
    let obj = Path::new(&std::env::var("OUT_DIR").unwrap()).join("setjmp.o");
    println!("cargo:rerun-if-changed={}", src.display());
    let target = std::env::var("TARGET").unwrap_or_default();
    let status = std::process::Command::new(xtensa_linker(&target))
        .args(["-c", "-mlongcalls", "-mtext-section-literals", "-o"])
        .arg(&obj)
        .arg(&src)
        .status()
        .expect("running the Xtensa gcc to assemble csrc/setjmp.S");
    assert!(status.success(), "assembling csrc/setjmp.S failed");
    println!("cargo:rustc-link-arg={}", obj.display());
}

/// The QEMU build has no SD card: the files of the simulator's card folder
/// (`INKFALL_CARD`, default `../sdcard`) are compiled into the image instead.
/// Inkfall's own `.inkfall/` folder is left out (a fresh card), and so are
/// files too big for the app partition.
fn bake_card() {
    const MAX_FILE: u64 = 4 << 20;
    println!("cargo:rerun-if-env-changed=INKFALL_CARD");
    let root = std::env::var_os("INKFALL_CARD")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../sdcard"));
    let root = root.canonicalize().unwrap_or_else(|e| panic!("card folder {}: {e}", root.display()));
    let mut files = Vec::new();
    let mut dirs = vec![root.clone()];
    while let Some(dir) = dirs.pop() {
        println!("cargo:rerun-if-changed={}", dir.display());
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let meta = entry.metadata().unwrap();
            if meta.is_dir() {
                dirs.push(path);
            } else if meta.len() > MAX_FILE {
                let mb = meta.len() as f64 / (1 << 20) as f64;
                println!("cargo:warning=card: left out {name} ({mb:.1} MB; the limit is {} MB)", MAX_FILE >> 20);
            } else {
                let rel = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
                files.push((rel, path));
            }
        }
    }
    files.sort();
    let mut out = String::from("/// Files of the baked-in card: path relative to the card, contents.\n");
    out.push_str("pub static FILES: &[(&str, &[u8])] = &[\n");
    for (rel, path) in &files {
        println!("cargo:rerun-if-changed={}", path.display());
        writeln!(out, "    ({rel:?}, include_bytes!({:?})),", path.display().to_string()).unwrap();
    }
    out.push_str("];\n");
    let dest = Path::new(&std::env::var("OUT_DIR").unwrap()).join("card.rs");
    std::fs::write(dest, out).unwrap();
}
