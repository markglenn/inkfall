//! What newlib (linked for Lua's C code, see `build.rs`) needs from the
//! system it runs on. There is none, so:
//!
//! - memory: newlib's allocator hooks go to esp-alloc's `malloc` family (its
//!   `compat` feature), so newlib's own allocator and `_sbrk` stay out;
//! - per-thread state (`errno`, number conversion scratch): a
//!   `struct _reent` for each core. The first runs Lua while the second runs
//!   FreeType, and neither is interrupted by code that uses newlib;
//! - files: every call fails. Lua only reaches them through `luaL_loadfile`,
//!   which Inkfall does not use;
//! - `abort` and `exit`: a panic, which logs a backtrace.
#![allow(non_upper_case_globals)]

use core::ffi::{c_char, c_int, c_long, c_void};

use esp_hal::system::Cpu;

unsafe extern "C" {
    fn malloc(size: usize) -> *mut u8;
    fn free(ptr: *mut u8);
    fn calloc(number: u32, size: usize) -> *mut u8;
    fn realloc(ptr: *mut u8, size: usize) -> *mut u8;
}

/// Newlib's `struct _reent` in the toolchain's small-reent build: 240 bytes.
/// Zeroed is a valid start: every part of it newlib needs is made on first
/// use.
#[repr(C, align(8))]
pub struct Reent([u8; 240]);

/// One for each core.
static mut REENT: [Reent; Cpu::COUNT] = [const { Reent([0; 240]) }; Cpu::COUNT];

#[unsafe(no_mangle)]
extern "C" fn __getreent() -> *mut Reent {
    let core = Cpu::current() as usize;
    // SAFETY: only an address, in bounds: there's one for every core.
    unsafe { (&raw mut REENT).cast::<Reent>().add(core) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn _malloc_r(_: *mut Reent, size: usize) -> *mut u8 {
    unsafe { malloc(size) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn _free_r(_: *mut Reent, ptr: *mut u8) {
    unsafe { free(ptr) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn _calloc_r(_: *mut Reent, number: usize, size: usize) -> *mut u8 {
    unsafe { calloc(number as u32, size) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn _realloc_r(_: *mut Reent, ptr: *mut u8, size: usize) -> *mut u8 {
    unsafe { realloc(ptr, size) }
}

/// Newlib's C code is built with the stack protector; esp-hal supplies
/// `__stack_chk_fail`, and this is the canary it checks.
#[unsafe(no_mangle)]
static mut __stack_chk_guard: u32 = 0x1ead_f00d;

#[unsafe(no_mangle)]
extern "C" fn abort() -> ! {
    panic!("abort() called from C");
}

#[unsafe(no_mangle)]
extern "C" fn _exit(status: c_int) -> ! {
    panic!("exit({status}) called from C");
}

// Files: nothing to open.

#[unsafe(no_mangle)]
extern "C" fn fopen(_: *const c_char, _: *const c_char) -> *mut c_void {
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn freopen(_: *const c_char, _: *const c_char, _: *mut c_void) -> *mut c_void {
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn fclose(_: *mut c_void) -> c_int {
    -1
}

#[unsafe(no_mangle)]
extern "C" fn fread(_: *mut c_void, _: usize, _: usize, _: *mut c_void) -> usize {
    0
}

#[unsafe(no_mangle)]
extern "C" fn getc(_: *mut c_void) -> c_int {
    -1 // EOF
}

#[unsafe(no_mangle)]
extern "C" fn feof(_: *mut c_void) -> c_int {
    1
}

#[unsafe(no_mangle)]
extern "C" fn ferror(_: *mut c_void) -> c_int {
    1
}

// System calls under newlib's stdio, in case anything still reaches them.

#[unsafe(no_mangle)]
extern "C" fn _write(_: c_int, _: *const c_void, len: usize) -> isize {
    len as isize
}

#[unsafe(no_mangle)]
extern "C" fn _read(_: c_int, _: *mut c_void, _: usize) -> isize {
    0
}

#[unsafe(no_mangle)]
extern "C" fn _open(_: *const c_char, _: c_int, _: c_int) -> c_int {
    -1
}

#[unsafe(no_mangle)]
extern "C" fn _close(_: c_int) -> c_int {
    -1
}

#[unsafe(no_mangle)]
extern "C" fn _lseek(_: c_int, _: c_long, _: c_int) -> c_long {
    -1
}

#[unsafe(no_mangle)]
extern "C" fn _fstat(_: c_int, _: *mut c_void) -> c_int {
    -1
}

#[unsafe(no_mangle)]
extern "C" fn _fcntl(_: c_int, _: c_int, _: c_int) -> c_int {
    -1
}

#[unsafe(no_mangle)]
extern "C" fn _getpid() -> c_int {
    1
}

#[unsafe(no_mangle)]
extern "C" fn _kill(_: c_int, _: c_int) -> c_int {
    -1
}

#[unsafe(no_mangle)]
extern "C" fn _sbrk(_: isize) -> *mut c_void {
    usize::MAX as *mut c_void // (void *)-1: no memory this way
}
