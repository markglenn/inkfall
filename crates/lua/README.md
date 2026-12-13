# lua-nostd

Lua 5.5 for `no_std` + `alloc` targets: the reference C implementation,
vendored and compiled with `cc`, with small safe Rust bindings.

Generic on purpose: it has no Inkfall dependencies, so it can move to its own
repository later.

```rust
use lua_nostd::{Libs, Lua};

lua_nostd::set_output(|_stream, bytes| { /* print, warnings */ });
let mut lua = Lua::new(Libs::SAFE);
lua.register("twice", |c| {
    let n = c.integer(0).unwrap_or(0);
    c.push_integer(n * 2);
    Ok(())
});
lua.exec("print(twice(21))", "hello")?;
```

`cargo run -p lua-nostd --example hello` runs it on the host.

## Layout

| Path | What |
| --- | --- |
| `vendor/lua/` | Lua 5.5.1, unmodified (`VERSION` has the source and SHA-256) |
| `csrc/lua_nostd_user.h` | Pulled in through `LUA_USER_H`: sends output and seeding to Rust |
| `csrc/lua_nostd.c` | C glue: callback trampoline, traceback handler, text-only `load` |
| `src/sys.rs` | Raw C API, written by hand (only what is used) |
| `src/lib.rs` | Safe layer: `Lua`, `Call`, `Value`, `Table` (deep copies both ways), `Error`, `Libs` |

## What it guarantees

- **No `longjmp` over Rust frames.** Lua code only runs under `lua_pcall`.
  Outside it the safe layer only uses calls that cannot raise, and the
  allocator aborts rather than fail there. Rust callbacks return errors; the
  C trampoline raises them after the Rust frame has returned.
- **Memory.** Lua allocates through Rust's global allocator.
  `set_memory_limit` caps what Lua code allocates: past the limit Lua collects
  garbage and then fails with a catchable memory error.
- **Sandbox by default.** `Libs::SAFE` is base, coroutine, table, string, math
  and utf8. `load` only accepts source text (malformed bytecode can crash the
  VM), and `dofile`/`loadfile` are removed unless the `io` library is open.
  `debug`, `io`, `os` and `package` are each behind a cargo feature.
- **No stdio for output.** `print` and warnings go to `set_output`; seeds come
  from `set_seed_source` (use a hardware RNG where there is one).

## Features

| Feature | Effect |
| --- | --- |
| `lua32` | 32-bit integers and `float`s (`LUA_32BITS`). Use on single-precision FPUs such as the ESP32-S3 |
| `lib-debug`, `lib-io`, `lib-os`, `lib-package` | Compile and allow the optional libraries |

## Bare-metal targets

`build.rs` finds `xtensa-<chip>-elf-gcc` for `xtensa-<chip>-none-elf` targets
(otherwise set `CC_<target>`). The C code compiles against the cross
toolchain's libc headers; the **final binary must link a libc**, such as the
newlib (`libc.a`, `libm.a`) that ships with the Espressif toolchain, plus
stubs for its system calls.

Checked with `cargo +esp build --release --features lua32 --target
xtensa-esp32s3-none-elf -Zbuild-std=core,alloc`. The archive then needs these
symbols from outside:

- string and memory: `memchr memcmp memcpy memmove memset strchr strcmp
  strcoll strlen strpbrk strspn strstr strerror _ctype_`
- numbers: `snprintf strtof`, and `acosf asinf atan2f ceilf cosf expf floorf
  fmodf frexpf ldexpf log10f log2f logf powf sinf sqrtf tanf`
- control: `setjmp longjmp abort __errno __getreent`
- `realloc free` (lauxlib's default allocator; unused, as Lua gets ours)
- stdio, only for lauxlib's file loader: `fopen freopen fclose fread getc
  feof ferror`. They can be stubs that fail.

(`lua_nostd_dispatch`, `lua_nostd_output` and `lua_nostd_seed` come from this
crate's Rust side.)

On the windowed Xtensa ABI (ESP32, ESP32-S2, ESP32-S3), newlib's `setjmp`
spills the register windows with a `syscall` trap (a2 = 0) that it expects an
operating system to handle; bare-metal runtimes such as esp-hal panic on it,
and Lua uses `setjmp` for every error. Link your own `setjmp`/`longjmp` ahead
of `libc.a` that spill by nested calls instead (libgcc's
`__xtensa_libgcc_window_spill`), as Inkfall's firmware does in
`firmware/csrc/setjmp.S`.

## Upgrading Lua

Replace `vendor/lua/src` with the new release's `src/` (minus `lua.c` and
`luac.c`), update `vendor/lua/VERSION`, check `src/sys.rs` against the new
`lua.h`, and run the tests with and without `lua32`.

## Licence

This crate: MIT OR Apache-2.0. Lua: MIT, see `vendor/lua/LICENSE`.
