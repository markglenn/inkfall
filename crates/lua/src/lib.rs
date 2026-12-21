//! Lua 5.5 for `no_std` + `alloc` targets.
//!
//! The vendored C Lua (see `vendor/lua/VERSION`) is compiled by `build.rs`;
//! [`sys`] has the raw API and the rest of this crate is a small safe layer:
//! a [`Lua`] state, running source text, globals, calling Lua functions and
//! registering Rust callbacks.
//!
//! # How errors stay safe
//!
//! Lua raises errors with `longjmp`, which must never cross a Rust frame.
//! This crate keeps to three rules:
//!
//! 1. Lua code only runs inside `lua_pcall` (or the protected parser).
//! 2. Outside that, the safe layer only uses API calls that cannot raise:
//!    raw table access, pushes, type checks. The one remaining source of
//!    errors, a failed allocation, is turned into [`handle_alloc_error`]
//!    (an abort) rather than a Lua memory error. While Lua code runs, the
//!    allocator may fail normally, which is how the memory limit works.
//! 3. A Rust callback never calls `lua_error`: it returns an error, and the
//!    C trampoline in `csrc/lua_nostd.c` raises it after the Rust frame is gone.
//!
//! A panic inside a callback aborts: callbacks are called from C.
//!
//! # Output and seeding
//!
//! `print` and Lua's warnings go to the function set with [`set_output`]
//! (by default they are dropped). Lua's hash seed and `math.random`'s
//! default seed come from [`set_seed_source`].

#![no_std]

extern crate alloc;

pub mod sys;

use alloc::alloc::{Layout, alloc, dealloc, handle_alloc_error, realloc};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_int, c_uint, c_void};
use core::fmt;
use core::marker::PhantomData;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use sys::*;

/// Lua's integer type: `i64`, or `i32` with the `lua32` feature.
pub type Integer = lua_Integer;
/// Lua's float type: `f64`, or `f32` with the `lua32` feature.
pub type Number = lua_Number;

// ---------------------------------------------------------------------------
// Output and seed hooks (global: they are what the C side calls)

/// Where Lua output goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    /// `print`.
    Out,
    /// Warnings and messages Lua writes before giving up.
    Err,
}

static OUTPUT: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());
static SEED_SOURCE: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());
static SEED_COUNTER: AtomicU32 = AtomicU32::new(0);

/// Sends Lua's output (`print`, warnings) to `f`. Applies to every state.
pub fn set_output(f: fn(Stream, &[u8])) {
    OUTPUT.store(f as *mut (), Ordering::Release);
}

/// Sets where seeds come from: Lua's string-hash seed, `math.random`'s
/// default seed and `table.sort`'s pivot choice. Give it a hardware RNG
/// where there is one. Without it, seeds are fixed but differ per call.
pub fn set_seed_source(f: fn() -> u32) {
    SEED_SOURCE.store(f as *mut (), Ordering::Release);
}

fn seed() -> u32 {
    let f = SEED_SOURCE.load(Ordering::Acquire);
    if f.is_null() {
        // Not random: just distinct per call.
        let n = SEED_COUNTER.fetch_add(1, Ordering::Relaxed);
        n.wrapping_mul(0x9E37_79B9) ^ 0x5EED_1A55
    } else {
        // SAFETY: only ever stored from a `fn() -> u32` in `set_seed_source`.
        let f: fn() -> u32 = unsafe { core::mem::transmute(f) };
        f()
    }
}

#[unsafe(no_mangle)]
extern "C" fn lua_nostd_output(stream: c_int, s: *const c_char, len: usize) {
    let f = OUTPUT.load(Ordering::Acquire);
    if f.is_null() || s.is_null() {
        return;
    }
    // SAFETY: only ever stored from a `fn(Stream, &[u8])` in `set_output`;
    // Lua passes a valid buffer of `len` bytes.
    let f: fn(Stream, &[u8]) = unsafe { core::mem::transmute(f) };
    let bytes = unsafe { core::slice::from_raw_parts(s.cast::<u8>(), len) };
    f(if stream == 2 { Stream::Err } else { Stream::Out }, bytes);
}

#[unsafe(no_mangle)]
extern "C" fn lua_nostd_seed() -> c_uint {
    seed()
}

// ---------------------------------------------------------------------------
// Allocator: Lua allocates through Rust's global allocator

/// Lua expects memory aligned for any C type it stores.
const ALIGN: usize = if size_of::<usize>() == 8 { 16 } else { 8 };

struct Heap {
    used: usize,
    limit: usize,
    /// True while Lua code runs (protected), when an allocation may fail:
    /// Lua then raises a memory error that `pcall` catches.
    may_fail: bool,
}

unsafe extern "C" fn lua_alloc(
    ud: *mut c_void,
    p: *mut c_void,
    osize: usize,
    nsize: usize,
) -> *mut c_void {
    // SAFETY: `ud` is the `Heap` this state was created with.
    let heap = unsafe { &mut *ud.cast::<Heap>() };
    // With a null pointer, `osize` is a type tag, not a size.
    let old = if p.is_null() { 0 } else { osize };

    if nsize == 0 {
        if !p.is_null() {
            // SAFETY: allocated here with this size and alignment.
            unsafe { dealloc(p.cast(), Layout::from_size_align_unchecked(old, ALIGN)) };
            heap.used -= old;
        }
        return ptr::null_mut();
    }

    let growing = nsize > old;
    if growing && heap.may_fail && heap.used - old + nsize > heap.limit {
        return ptr::null_mut();
    }
    let Ok(layout) = Layout::from_size_align(nsize, ALIGN) else {
        return ptr::null_mut();
    };
    // SAFETY: `p` was allocated here with `old` bytes at `ALIGN`.
    let q = unsafe {
        if p.is_null() {
            alloc(layout)
        } else {
            realloc(p.cast(), Layout::from_size_align_unchecked(old, ALIGN), nsize)
        }
    };
    if q.is_null() {
        // Lua assumes shrinking never fails, and outside protected code a
        // failure would raise an error across Rust frames.
        if growing && heap.may_fail {
            return ptr::null_mut();
        }
        handle_alloc_error(layout);
    }
    heap.used = heap.used - old + nsize;
    q.cast()
}

/// SAFETY: `l` must be a state created by [`Lua::new`].
unsafe fn heap_of<'a>(l: *mut lua_State) -> &'a mut Heap {
    let mut ud = ptr::null_mut();
    unsafe {
        lua_getallocf(l, &mut ud);
        &mut *ud.cast::<Heap>()
    }
}

// ---------------------------------------------------------------------------
// Values and errors

/// A Lua type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    None,
    Nil,
    Boolean,
    LightUserdata,
    Number,
    String,
    Table,
    Function,
    Userdata,
    Thread,
}

impl Type {
    fn from_raw(t: c_int) -> Type {
        match t {
            LUA_TNIL => Type::Nil,
            LUA_TBOOLEAN => Type::Boolean,
            LUA_TLIGHTUSERDATA => Type::LightUserdata,
            LUA_TNUMBER => Type::Number,
            LUA_TSTRING => Type::String,
            LUA_TTABLE => Type::Table,
            LUA_TFUNCTION => Type::Function,
            LUA_TUSERDATA => Type::Userdata,
            LUA_TTHREAD => Type::Thread,
            _ => Type::None,
        }
    }

    /// The name Lua uses for this type.
    pub fn name(self) -> &'static str {
        match self {
            Type::None => "no value",
            Type::Nil => "nil",
            Type::Boolean => "boolean",
            Type::LightUserdata | Type::Userdata => "userdata",
            Type::Number => "number",
            Type::String => "string",
            Type::Table => "table",
            Type::Function => "function",
            Type::Thread => "thread",
        }
    }
}

/// A Lua value copied out of (or into) a state. Values that cannot be
/// copied out (functions, userdata…) are reported as [`Value::Other`].
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Nil,
    Boolean(bool),
    Integer(Integer),
    Number(Number),
    /// Lua strings are bytes; see [`Value::as_str`].
    String(Vec<u8>),
    /// A deep copy of a table (see [`Table`] for the limits).
    Table(Table),
    Other(Type),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(b) => core::str::from_utf8(b).ok(),
            _ => None,
        }
    }

    pub fn as_integer(&self) -> Option<Integer> {
        match *self {
            Value::Integer(i) => Some(i),
            _ => None,
        }
    }

    /// Integers, and floats with an exact integer value.
    pub fn as_number(&self) -> Option<Number> {
        match *self {
            Value::Integer(i) => Some(i as Number),
            Value::Number(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_table(&self) -> Option<&Table> {
        match self {
            Value::Table(t) => Some(t),
            _ => None,
        }
    }

    /// False only for nil and false, as in Lua.
    pub fn truthy(&self) -> bool {
        !matches!(self, Value::Nil | Value::Boolean(false))
    }

    /// The Lua type of the value.
    pub fn ty(&self) -> Type {
        match self {
            Value::Nil => Type::Nil,
            Value::Boolean(_) => Type::Boolean,
            Value::Integer(_) | Value::Number(_) => Type::Number,
            Value::String(_) => Type::String,
            Value::Table(_) => Type::Table,
            Value::Other(t) => *t,
        }
    }
}

/// A table as key/value pairs, copied out of Lua or built to push into it.
///
/// Copies are deep, with limits: nesting deeper than [`Table::MAX_DEPTH`],
/// or more than [`Table::MAX_ENTRIES`] entries in one copy, come out as
/// [`Value::Other`]`(`[`Type::Table`]`)`. That also stops cycles.
/// Lookups are linear: meant for the small tables of a UI or a config.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    pairs: Vec<(Value, Value)>,
}

impl Table {
    pub const MAX_DEPTH: usize = 32;
    pub const MAX_ENTRIES: usize = 100_000;

    pub fn new() -> Self {
        Self::default()
    }

    /// Sets `key` (replacing an earlier value). Nil keys are ignored.
    pub fn set(&mut self, key: impl Into<Value>, value: impl Into<Value>) -> &mut Self {
        let (key, value) = (key.into(), value.into());
        if key == Value::Nil {
            return self;
        }
        match self.pairs.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => self.pairs.push((key, value)),
        }
        self
    }

    /// Appends at the end of the array part (key `len() + 1`).
    pub fn push(&mut self, value: impl Into<Value>) -> &mut Self {
        let n = self.len() as Integer + 1;
        self.set(n, value)
    }

    /// The value at a string key.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.pairs.iter().find(|(k, _)| matches!(k, Value::String(s) if s == key.as_bytes())).map(|(_, v)| v)
    }

    /// The value at an integer key.
    pub fn index(&self, i: Integer) -> Option<&Value> {
        self.pairs.iter().find(|(k, _)| *k == Value::Integer(i)).map(|(_, v)| v)
    }

    /// Length of the array part: the largest `n` with keys `1..=n` all present.
    pub fn len(&self) -> usize {
        let mut n = 0;
        while self.index(n as Integer + 1).is_some() {
            n += 1;
        }
        n
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    /// Values at integer keys from 1 up, in key order, skipping gaps: the
    /// array part as Lua code usually means it.
    pub fn array(&self) -> Vec<&Value> {
        let mut keyed: Vec<(Integer, &Value)> =
            self.pairs.iter().filter_map(|(k, v)| Some((k.as_integer().filter(|&i| i >= 1)?, v))).collect();
        keyed.sort_by_key(|&(i, _)| i);
        keyed.into_iter().map(|(_, v)| v).collect()
    }

    /// Every key/value pair, in no particular order.
    pub fn pairs(&self) -> impl Iterator<Item = (&Value, &Value)> {
        self.pairs.iter().map(|(k, v)| (k, v))
    }
}

impl From<Table> for Value {
    fn from(t: Table) -> Self {
        Value::Table(t)
    }
}

impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Value::Nil, Into::into)
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Boolean(b)
    }
}
impl From<Integer> for Value {
    fn from(i: Integer) -> Self {
        Value::Integer(i)
    }
}
impl From<Number> for Value {
    fn from(n: Number) -> Self {
        Value::Number(n)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::String(s.as_bytes().to_vec())
    }
}
impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::String(s.into_bytes())
    }
}

/// What kind of failure an [`Error`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The source did not compile.
    Syntax,
    /// An error raised while running, including by a Rust callback.
    Runtime,
    /// An allocation failed, or the memory limit was reached.
    Memory,
    /// The error handler itself failed.
    Handler,
    /// The instruction budget ran out (see [`Lua::set_instruction_limit`]).
    Budget,
}

/// The message of an error raised when the instruction budget runs out.
pub const BUDGET_EXCEEDED: &str = "instruction budget exceeded";

/// A Lua error, with its message (and, for runtime errors, a traceback).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}

impl Error {
    /// An error for a Rust callback to return.
    pub fn runtime(message: impl Into<String>) -> Self {
        Error { kind: ErrorKind::Runtime, message: message.into() }
    }

    /// Takes the error object on top of the stack (does not pop it).
    unsafe fn from_stack(l: *mut lua_State, status: c_int) -> Self {
        let kind = match status {
            LUA_ERRSYNTAX => ErrorKind::Syntax,
            LUA_ERRMEM => ErrorKind::Memory,
            LUA_ERRERR => ErrorKind::Handler,
            _ => ErrorKind::Runtime,
        };
        let message = match unsafe { string_at(l, -1) } {
            Some(b) => String::from_utf8_lossy(b).into_owned(),
            None => {
                let t = Type::from_raw(unsafe { lua_type(l, -1) });
                alloc::format!("(error object is a {} value)", t.name())
            }
        };
        let kind = if kind == ErrorKind::Runtime && message.starts_with(BUDGET_EXCEEDED) { ErrorKind::Budget } else { kind };
        Error { kind, message }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl core::error::Error for Error {}

// ---------------------------------------------------------------------------
// Stack helpers (none of these can raise while allocation cannot fail)

/// The bytes of the string at `idx`, without converting numbers.
unsafe fn string_at<'a>(l: *mut lua_State, idx: c_int) -> Option<&'a [u8]> {
    unsafe {
        if lua_type(l, idx) != LUA_TSTRING {
            return None;
        }
        let mut len = 0;
        let p = lua_tolstring(l, idx, &mut len);
        Some(core::slice::from_raw_parts(p.cast::<u8>(), len))
    }
}

unsafe fn push_bytes(l: *mut lua_State, b: &[u8]) {
    unsafe {
        lua_pushlstring(l, b.as_ptr().cast(), b.len());
    }
}

/// Pushes a copy of `v`. Nested tables past the stack's room become nil;
/// pairs with a nil or NaN key (which `rawset` would reject) are skipped.
unsafe fn push_value(l: *mut lua_State, v: &Value) {
    unsafe {
        match v {
            Value::Nil | Value::Other(_) => lua_pushnil(l),
            Value::Boolean(b) => lua_pushboolean(l, *b as c_int),
            Value::Integer(i) => lua_pushinteger(l, *i),
            Value::Number(n) => lua_pushnumber(l, *n),
            Value::String(s) => push_bytes(l, s),
            Value::Table(t) => {
                if lua_checkstack(l, 3) == 0 {
                    lua_pushnil(l);
                    return;
                }
                let n = c_int::try_from(t.pairs.len()).unwrap_or(c_int::MAX);
                lua_createtable(l, 0, n);
                for (k, v) in &t.pairs {
                    let bad_key = matches!(k, Value::Nil | Value::Other(_))
                        || matches!(k, Value::Number(n) if n.is_nan());
                    if bad_key {
                        continue;
                    }
                    push_value(l, k);
                    push_value(l, v);
                    lua_rawset(l, -3);
                }
            }
        }
    }
}

unsafe fn value_at(l: *mut lua_State, idx: c_int) -> Value {
    let mut budget = Table::MAX_ENTRIES;
    unsafe { value_at_limited(l, idx, 0, &mut budget) }
}

unsafe fn value_at_limited(l: *mut lua_State, idx: c_int, depth: usize, budget: &mut usize) -> Value {
    unsafe {
        match lua_type(l, idx) {
            LUA_TNIL => Value::Nil,
            LUA_TBOOLEAN => Value::Boolean(lua_toboolean(l, idx) != 0),
            LUA_TNUMBER if lua_isinteger(l, idx) != 0 => {
                Value::Integer(lua_tointegerx(l, idx, ptr::null_mut()))
            }
            LUA_TNUMBER => Value::Number(lua_tonumberx(l, idx, ptr::null_mut())),
            LUA_TSTRING => Value::String(string_at(l, idx).unwrap_or_default().to_vec()),
            LUA_TTABLE if depth < Table::MAX_DEPTH && lua_checkstack(l, 3) != 0 => {
                let t = lua_absindex(l, idx);
                let mut table = Table::new();
                lua_pushnil(l);
                // Raw traversal, and keys are only read (never converted in
                // place), so `lua_next` cannot raise.
                while lua_next(l, t) != 0 {
                    if *budget == 0 {
                        lua_pop(l, 2);
                        return Value::Other(Type::Table);
                    }
                    *budget -= 1;
                    let k = value_at_limited(l, -2, depth + 1, budget);
                    let v = value_at_limited(l, -1, depth + 1, budget);
                    table.pairs.push((k, v));
                    lua_pop(l, 1);
                }
                Value::Table(table)
            }
            t => Value::Other(Type::from_raw(t)),
        }
    }
}

/// Pushes the global named `name`, read raw (no metamethods).
unsafe fn push_global(l: *mut lua_State, name: &str) {
    unsafe {
        lua_pushglobaltable(l);
        push_bytes(l, name.as_bytes());
        lua_rawget(l, -2);
        lua_remove(l, -2);
    }
}

// ---------------------------------------------------------------------------
// Callbacks

type Callback = dyn Fn(&mut Call<'_>) -> Result<(), Error>;

/// Registry key of the metatable shared by callback userdata.
static CALLBACK_META: u8 = 0;

fn callback_meta_key() -> *const c_void {
    ptr::addr_of!(CALLBACK_META).cast()
}

/// `__gc` of a callback's userdata: drops the Rust closure.
unsafe extern "C" fn drop_callback(l: *mut lua_State) -> c_int {
    unsafe {
        let slot = lua_touserdata(l, 1).cast::<*mut Box<Callback>>();
        if !slot.is_null() && !(*slot).is_null() {
            drop(Box::from_raw(*slot));
            *slot = ptr::null_mut();
        }
    }
    0
}

/// Called by the C trampoline for every callback. Returns the number of
/// results, or -1 with the error object on top of the stack.
#[unsafe(no_mangle)]
unsafe extern "C" fn lua_nostd_dispatch(l: *mut lua_State) -> c_int {
    unsafe {
        let heap = heap_of(l);
        let was = heap.may_fail;
        heap.may_fail = false;

        let slot = lua_touserdata(l, lua_upvalueindex(1)).cast::<*mut Box<Callback>>();
        let n = if slot.is_null() || (*slot).is_null() {
            push_bytes(l, b"Rust callback called after it was freed");
            -1
        } else {
            let f: &Callback = &**(*slot);
            let nargs = lua_gettop(l);
            let mut call = Call { l, nargs, overflow: false, _state: PhantomData };
            match f(&mut call) {
                Ok(()) if !call.overflow => lua_gettop(l) - nargs,
                Ok(()) => {
                    lua_settop(l, nargs);
                    push_bytes(l, b"stack overflow in Rust callback");
                    -1
                }
                Err(e) => {
                    push_bytes(l, e.message.as_bytes());
                    -1
                }
            }
        };

        heap.may_fail = was;
        n
    }
}

/// The arguments of a call into Rust, and where its results go.
///
/// Arguments are numbered from 0. Results are whatever the callback pushes.
pub struct Call<'a> {
    l: *mut lua_State,
    nargs: c_int,
    overflow: bool,
    _state: PhantomData<&'a mut Lua>,
}

impl Call<'_> {
    fn index(&self, i: usize) -> Option<c_int> {
        let i = c_int::try_from(i).ok()?;
        (i < self.nargs).then_some(i + 1)
    }

    /// Number of arguments.
    pub fn len(&self) -> usize {
        self.nargs as usize
    }

    pub fn is_empty(&self) -> bool {
        self.nargs == 0
    }

    /// Type of argument `i` ([`Type::None`] past the end).
    pub fn ty(&self, i: usize) -> Type {
        match self.index(i) {
            Some(idx) => Type::from_raw(unsafe { lua_type(self.l, idx) }),
            None => Type::None,
        }
    }

    /// Argument `i` as an integer: integers, floats with an exact integer
    /// value, and strings that convert to one.
    pub fn integer(&self, i: usize) -> Option<Integer> {
        let idx = self.index(i)?;
        let mut ok = 0;
        let v = unsafe { lua_tointegerx(self.l, idx, &mut ok) };
        (ok != 0).then_some(v)
    }

    /// Argument `i` as a float: numbers and strings that convert to one.
    pub fn number(&self, i: usize) -> Option<Number> {
        let idx = self.index(i)?;
        let mut ok = 0;
        let v = unsafe { lua_tonumberx(self.l, idx, &mut ok) };
        (ok != 0).then_some(v)
    }

    /// Argument `i` by Lua truthiness: false only for nil, false and absent.
    pub fn boolean(&self, i: usize) -> bool {
        self.index(i).is_some_and(|idx| unsafe { lua_toboolean(self.l, idx) } != 0)
    }

    /// Argument `i` if it is a string (numbers are not converted).
    pub fn bytes(&self, i: usize) -> Option<&[u8]> {
        let idx = self.index(i)?;
        unsafe { string_at(self.l, idx) }
    }

    /// Argument `i` if it is a string of valid UTF-8.
    pub fn str(&self, i: usize) -> Option<&str> {
        core::str::from_utf8(self.bytes(i)?).ok()
    }

    /// Argument `i` copied out.
    pub fn value(&self, i: usize) -> Value {
        match self.index(i) {
            Some(idx) => unsafe { value_at(self.l, idx) },
            None => Value::Nil,
        }
    }

    fn room(&mut self) -> bool {
        if !self.overflow && unsafe { lua_checkstack(self.l, 1) } == 0 {
            self.overflow = true;
        }
        !self.overflow
    }

    pub fn push_nil(&mut self) {
        if self.room() {
            unsafe { lua_pushnil(self.l) }
        }
    }

    pub fn push_bool(&mut self, b: bool) {
        if self.room() {
            unsafe { lua_pushboolean(self.l, b as c_int) }
        }
    }

    pub fn push_integer(&mut self, i: Integer) {
        if self.room() {
            unsafe { lua_pushinteger(self.l, i) }
        }
    }

    pub fn push_number(&mut self, n: Number) {
        if self.room() {
            unsafe { lua_pushnumber(self.l, n) }
        }
    }

    pub fn push_bytes(&mut self, b: &[u8]) {
        if self.room() {
            unsafe { push_bytes(self.l, b) }
        }
    }

    pub fn push_str(&mut self, s: &str) {
        self.push_bytes(s.as_bytes());
    }

    pub fn push_value(&mut self, v: &Value) {
        if self.room() {
            unsafe { push_value(self.l, v) }
        }
    }
}

// ---------------------------------------------------------------------------
// Libraries

/// Which standard libraries to open, combined with `|`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Libs(u32);

impl Libs {
    pub const NONE: Libs = Libs(0);
    /// `print`, `pairs`, `pcall`, `tostring`… `load` only accepts source
    /// text, and `dofile`/`loadfile` are removed unless [`Libs::IO`] is open.
    pub const BASE: Libs = Libs(1 << 0);
    pub const COROUTINE: Libs = Libs(1 << 1);
    pub const TABLE: Libs = Libs(1 << 2);
    pub const STRING: Libs = Libs(1 << 3);
    pub const MATH: Libs = Libs(1 << 4);
    pub const UTF8: Libs = Libs(1 << 5);
    #[cfg(feature = "lib-debug")]
    pub const DEBUG: Libs = Libs(1 << 6);
    #[cfg(feature = "lib-io")]
    pub const IO: Libs = Libs(1 << 7);
    #[cfg(feature = "lib-os")]
    pub const OS: Libs = Libs(1 << 8);
    #[cfg(feature = "lib-package")]
    pub const PACKAGE: Libs = Libs(1 << 9);

    /// Every library that cannot reach files, the system or VM internals.
    pub const SAFE: Libs = Libs(
        Self::BASE.0 | Self::COROUTINE.0 | Self::TABLE.0 | Self::STRING.0 | Self::MATH.0 | Self::UTF8.0,
    );

    pub const fn contains(self, other: Libs) -> bool {
        self.0 & other.0 == other.0
    }
}

impl core::ops::BitOr for Libs {
    type Output = Libs;
    fn bitor(self, rhs: Libs) -> Libs {
        Libs(self.0 | rhs.0)
    }
}

fn library_list() -> Vec<(Libs, &'static CStr, lua_CFunction)> {
    #[allow(unused_mut)]
    let mut list: Vec<(Libs, &'static CStr, lua_CFunction)> = alloc::vec![
        (Libs::BASE, c"_G", luaopen_base as lua_CFunction),
        (Libs::COROUTINE, c"coroutine", luaopen_coroutine),
        (Libs::TABLE, c"table", luaopen_table),
        (Libs::STRING, c"string", luaopen_string),
        (Libs::MATH, c"math", luaopen_math),
        (Libs::UTF8, c"utf8", luaopen_utf8),
    ];
    #[cfg(feature = "lib-debug")]
    list.push((Libs::DEBUG, c"debug", luaopen_debug));
    #[cfg(feature = "lib-io")]
    list.push((Libs::IO, c"io", luaopen_io));
    #[cfg(feature = "lib-os")]
    list.push((Libs::OS, c"os", luaopen_os));
    #[cfg(feature = "lib-package")]
    list.push((Libs::PACKAGE, c"package", luaopen_package));
    list
}

// ---------------------------------------------------------------------------
// The state

/// Lua raised an error where nothing could catch it. The safe layer is built
/// so this cannot happen; if it does, it is a bug, and the only safe move is
/// to stop.
unsafe extern "C" fn on_panic(l: *mut lua_State) -> c_int {
    let msg = unsafe { string_at(l, -1) }.map(String::from_utf8_lossy);
    panic!("unprotected Lua error: {}", msg.as_deref().unwrap_or("(not a string)"));
}

/// Lua's warnings (`warn(...)`, errors in `__gc`) go to [`Stream::Err`], one
/// line each. A message can arrive in pieces: `tocont` is set on all but the
/// last. Control messages (`@on`, `@off`) are ignored: warnings are always on.
/// `ud` is the state, so the handler can switch itself while a message
/// continues.
unsafe extern "C" fn on_warning_start(ud: *mut c_void, msg: *const c_char, tocont: c_int) {
    if msg.is_null() {
        return;
    }
    let bytes = unsafe { CStr::from_ptr(msg) }.to_bytes();
    if tocont == 0 && bytes.first() == Some(&b'@') {
        return;
    }
    write_err(b"Lua warning: ");
    unsafe { on_warning_cont(ud, msg, tocont) }
}

unsafe extern "C" fn on_warning_cont(ud: *mut c_void, msg: *const c_char, tocont: c_int) {
    if !msg.is_null() {
        write_err(unsafe { CStr::from_ptr(msg) }.to_bytes());
    }
    let next: lua_WarnFunction = if tocont != 0 {
        on_warning_cont
    } else {
        write_err(b"\n");
        on_warning_start
    };
    unsafe { lua_setwarnf(ud.cast(), Some(next), ud) };
}

fn write_err(b: &[u8]) {
    lua_nostd_output(2, b.as_ptr().cast(), b.len());
}

/// A Lua state. Not `Send`: keep it on the thread that made it.
pub struct Lua {
    l: *mut lua_State,
    heap: *mut Heap,
}

impl Lua {
    /// A new state with the given standard libraries open.
    pub fn new(libs: Libs) -> Lua {
        let heap = Box::into_raw(Box::new(Heap { used: 0, limit: usize::MAX, may_fail: false }));
        // SAFETY: the allocator aborts rather than fail here, so neither
        // creating the state nor opening libraries can raise.
        unsafe {
            let l = lua_newstate(lua_alloc, heap.cast(), seed());
            if l.is_null() {
                handle_alloc_error(Layout::new::<usize>());
            }
            lua_atpanic(l, on_panic);
            lua_setwarnf(l, Some(on_warning_start), l.cast());

            // Metatable for callback userdata: frees the closure, and hides
            // itself from getmetatable().
            lua_createtable(l, 0, 2);
            push_bytes(l, b"__gc");
            lua_pushcfunction(l, drop_callback);
            lua_rawset(l, -3);
            push_bytes(l, b"__metatable");
            lua_pushboolean(l, 0);
            lua_rawset(l, -3);
            lua_rawsetp(l, LUA_REGISTRYINDEX, callback_meta_key());

            for (lib, name, open) in library_list() {
                if libs.contains(lib) {
                    luaL_requiref(l, name.as_ptr(), open, 1);
                    lua_pop(l, 1);
                }
            }
            if libs.contains(Libs::BASE) {
                #[cfg(feature = "lib-io")]
                let keep_files = libs.contains(Libs::IO);
                #[cfg(not(feature = "lib-io"))]
                let keep_files = false;
                lua_nostd_harden_base(l, keep_files as c_int);
            }

            // Generational mode suits many small, short-lived objects.
            lua_gc(l, LUA_GCGEN);

            Lua { l, heap }
        }
    }

    /// The raw state, for using [`sys`] directly. Keep to the rules in the
    /// crate documentation.
    pub fn as_ptr(&self) -> *mut lua_State {
        self.l
    }

    /// Bytes Lua has allocated.
    pub fn memory_used(&self) -> usize {
        unsafe { (*self.heap).used }
    }

    /// Caps what Lua code may allocate. Past the limit, Lua first collects
    /// garbage, then fails with [`ErrorKind::Memory`]. Allocations made by
    /// the Rust side (including in callbacks) are not refused.
    pub fn set_memory_limit(&mut self, limit: Option<usize>) {
        unsafe { (*self.heap).limit = limit.unwrap_or(usize::MAX) }
    }

    /// Caps how many VM instructions Lua code may run before it is stopped
    /// with [`ErrorKind::Budget`]; `None` lifts the cap. The count starts
    /// over at each call to this. Once stopped, every further instruction
    /// fails too (so `pcall` can't carry on) until the cap is set again or
    /// lifted. Time spent inside Rust callbacks and C library functions
    /// isn't counted. Coroutines created while a cap is set keep it.
    pub fn set_instruction_limit(&mut self, limit: Option<u32>) {
        let count = limit.map_or(0, |n| c_int::try_from(n.max(1)).unwrap_or(c_int::MAX));
        unsafe { lua_nostd_set_budget(self.l, count) }
    }

    /// Runs a full garbage collection.
    pub fn collect_garbage(&mut self) {
        unsafe {
            lua_gc(self.l, LUA_GCCOLLECT);
        }
    }

    /// Runs `f` with allocation failures turned into Lua memory errors.
    fn protected<T>(&mut self, f: impl FnOnce(*mut lua_State) -> T) -> T {
        unsafe { (*self.heap).may_fail = true };
        let r = f(self.l);
        unsafe { (*self.heap).may_fail = false };
        r
    }

    /// Compiles and runs Lua source. `name` shows up in error messages.
    /// Precompiled (binary) chunks are refused.
    pub fn exec(&mut self, source: &str, name: &str) -> Result<(), Error> {
        let mut chunkname = Vec::with_capacity(name.len() + 2);
        chunkname.push(b'=');
        chunkname.extend(name.bytes().filter(|&b| b != 0));
        chunkname.push(0);

        unsafe {
            let l = self.l;
            let top = lua_gettop(l);
            lua_pushcfunction(l, lua_nostd_msgh);
            let status = self.protected(|l| {
                let s = luaL_loadbufferx(
                    l,
                    source.as_ptr().cast(),
                    source.len(),
                    chunkname.as_ptr().cast(),
                    c"t".as_ptr(),
                );
                if s == LUA_OK { lua_pcall(l, 0, 0, top + 1) } else { s }
            });
            let result =
                if status == LUA_OK { Ok(()) } else { Err(Error::from_stack(l, status)) };
            lua_settop(l, top);
            result
        }
    }

    /// Calls the global function `name` with `args` and returns its results.
    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<Vec<Value>, Error> {
        let nargs = c_int::try_from(args.len()).map_err(|_| Error::runtime("too many arguments"))?;
        unsafe {
            let l = self.l;
            if lua_checkstack(l, nargs.saturating_add(2)) == 0 {
                return Err(Error::runtime("too many arguments"));
            }
            let top = lua_gettop(l);
            lua_pushcfunction(l, lua_nostd_msgh);
            push_global(l, name);
            if lua_type(l, -1) != LUA_TFUNCTION {
                let t = Type::from_raw(lua_type(l, -1));
                lua_settop(l, top);
                return Err(Error::runtime(alloc::format!(
                    "global '{name}' is not a function (a {} value)",
                    t.name()
                )));
            }
            for a in args {
                push_value(l, a);
            }
            let status = self.protected(|l| lua_pcall(l, nargs, LUA_MULTRET, top + 1));
            let result = if status == LUA_OK {
                Ok((top + 2..=lua_gettop(l)).map(|i| value_at(l, i)).collect())
            } else {
                Err(Error::from_stack(l, status))
            };
            lua_settop(l, top);
            result
        }
    }

    /// Reads a global (raw: no metamethods).
    pub fn global(&self, name: &str) -> Value {
        unsafe {
            push_global(self.l, name);
            let v = value_at(self.l, -1);
            lua_pop(self.l, 1);
            v
        }
    }

    /// Sets a global (raw: no metamethods).
    pub fn set_global(&mut self, name: &str, value: impl Into<Value>) {
        let value = value.into();
        unsafe {
            let l = self.l;
            lua_pushglobaltable(l);
            push_bytes(l, name.as_bytes());
            push_value(l, &value);
            lua_rawset(l, -3);
            lua_pop(l, 1);
        }
    }

    /// Makes `f` callable from Lua as the global function `name`.
    ///
    /// `f` reads its arguments from the [`Call`] and pushes its results onto
    /// it. Returning `Err` raises a Lua error with the message. The closure
    /// lives until Lua collects the function.
    pub fn register<F>(&mut self, name: &str, f: F)
    where
        F: Fn(&mut Call<'_>) -> Result<(), Error> + 'static,
    {
        let callback: Box<Box<Callback>> = Box::new(Box::new(f));
        unsafe {
            let l = self.l;
            lua_pushglobaltable(l);
            push_bytes(l, name.as_bytes());
            let slot = lua_newuserdatauv(l, size_of::<*mut Box<Callback>>(), 0)
                .cast::<*mut Box<Callback>>();
            slot.write(Box::into_raw(callback));
            lua_rawgetp(l, LUA_REGISTRYINDEX, callback_meta_key());
            lua_setmetatable(l, -2);
            lua_nostd_pushcallback(l);
            lua_rawset(l, -3);
            lua_pop(l, 1);
        }
    }
}

impl Drop for Lua {
    fn drop(&mut self) {
        unsafe {
            // Runs the __gc of every callback, so the closures drop here.
            lua_close(self.l);
            drop(Box::from_raw(self.heap));
        }
    }
}
