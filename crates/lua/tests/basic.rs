use std::cell::{Cell, RefCell};
use std::rc::Rc;

use lua_nostd::{Error, ErrorKind, Libs, Lua, Stream, Type, Value};

thread_local! {
    static OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static ERR: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Output goes to per-thread buffers, so tests running in parallel don't mix.
fn capture(stream: Stream, bytes: &[u8]) {
    let buf = if stream == Stream::Out { &OUT } else { &ERR };
    buf.with(|b| b.borrow_mut().extend_from_slice(bytes));
}

fn take(buf: &'static std::thread::LocalKey<RefCell<Vec<u8>>>) -> String {
    buf.with(|b| String::from_utf8(std::mem::take(&mut *b.borrow_mut())).unwrap())
}

fn lua() -> Lua {
    lua_nostd::set_output(capture);
    Lua::new(Libs::SAFE)
}

#[test]
fn print_goes_to_the_output_hook() {
    let mut lua = lua();
    lua.exec("print('hello', 1 + 2, 2^-1)", "t").unwrap();
    assert_eq!(take(&OUT), "hello\t3\t0.5\n");
}

#[test]
fn warnings_go_to_the_error_stream() {
    let mut lua = lua();
    lua.exec("warn('@on') warn('low ', 'battery')", "t").unwrap();
    assert_eq!(take(&ERR), "Lua warning: low battery\n");
}

#[test]
fn syntax_errors() {
    let mut lua = lua();
    let e = lua.exec("x = = 1", "bad").unwrap_err();
    assert_eq!(e.kind, ErrorKind::Syntax);
    assert!(e.message.starts_with("bad:1:"), "{}", e.message);
}

#[test]
fn runtime_errors_carry_a_traceback() {
    let mut lua = lua();
    let e = lua.exec("local function f() error('boom') end f()", "chunk").unwrap_err();
    assert_eq!(e.kind, ErrorKind::Runtime);
    assert!(e.message.starts_with("chunk:1: boom"), "{}", e.message);
    assert!(e.message.contains("stack traceback"), "{}", e.message);
}

#[test]
fn globals_round_trip() {
    let mut lua = lua();
    lua.set_global("n", 41 as lua_nostd::Integer);
    lua.set_global("s", "text");
    lua.exec("n = n + 1; f = 1.5; b = s == 'text'; t = {}", "t").unwrap();
    assert_eq!(lua.global("n"), Value::Integer(42));
    assert_eq!(lua.global("f"), Value::Number(1.5));
    assert_eq!(lua.global("b"), Value::Boolean(true));
    assert_eq!(lua.global("s").as_str(), Some("text"));
    assert_eq!(lua.global("t"), Value::Table(lua_nostd::Table::new()));
    assert_eq!(lua.global("missing"), Value::Nil);
}

#[test]
fn calling_lua_functions() {
    let mut lua = lua();
    lua.exec("function divmod(a, b) return a // b, a % b end", "t").unwrap();
    let r = lua.call("divmod", &[Value::Integer(17), Value::Integer(5)]).unwrap();
    assert_eq!(r, vec![Value::Integer(3), Value::Integer(2)]);

    let e = lua.call("divmod", &[Value::Integer(1), Value::Integer(0)]).unwrap_err();
    assert!(e.message.contains("divide by zero") || e.message.contains("'n%%0'"), "{}", e.message);
    assert!(lua.call("nope", &[]).is_err());
}

#[test]
fn rust_callbacks() {
    let mut lua = lua();
    lua.register("add", |c| {
        let (Some(a), Some(b)) = (c.integer(0), c.integer(1)) else {
            return Err(Error::runtime("add: expected two integers"));
        };
        c.push_integer(a + b);
        Ok(())
    });
    lua.register("greet", |c| {
        let name = c.str(0).unwrap_or("nobody").to_owned();
        c.push_str(&format!("hi {name}"));
        c.push_bool(true);
        Ok(())
    });
    lua.exec("x = add(2, 3); g, ok = greet('ink')", "t").unwrap();
    assert_eq!(lua.global("x"), Value::Integer(5));
    assert_eq!(lua.global("g").as_str(), Some("hi ink"));
    assert_eq!(lua.global("ok"), Value::Boolean(true));

    // A callback error is a normal Lua error: catchable from Lua…
    lua.exec("ok, msg = pcall(add, 'a')", "t").unwrap();
    assert_eq!(lua.global("ok"), Value::Boolean(false));
    assert_eq!(lua.global("msg").as_str(), Some("add: expected two integers"));
    // …and reported to Rust when not caught.
    let e = lua.exec("add()", "t").unwrap_err();
    assert!(e.message.starts_with("add: expected two integers"), "{}", e.message);
}

#[test]
fn callbacks_can_hold_state_and_are_dropped_with_the_state() {
    let calls = Rc::new(Cell::new(0));
    {
        let mut lua = lua();
        let counter = calls.clone();
        lua.register("tick", move |_| {
            counter.set(counter.get() + 1);
            Ok(())
        });
        lua.exec("for i = 1, 10 do tick() end", "t").unwrap();
        assert_eq!(Rc::strong_count(&calls), 2);
    }
    assert_eq!(calls.get(), 10);
    assert_eq!(Rc::strong_count(&calls), 1, "closure must drop when the state closes");
}

#[test]
fn callback_metatable_is_hidden() {
    let mut lua = lua();
    lua.register("f", |_| Ok(()));
    lua.exec("assert(getmetatable(f) == nil)", "t").unwrap();
}

#[test]
fn memory_limit_is_a_catchable_error() {
    let mut lua = lua();
    let base = lua.memory_used();
    lua.set_memory_limit(Some(base + 64 * 1024));
    let e = lua
        .exec("local t = {} for i = 1, 1e7 do t[i] = ('x'):rep(100) .. i end", "hog")
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Memory);

    // The state is still usable, and the garbage can be reclaimed.
    lua.collect_garbage();
    assert!(lua.memory_used() < base + 64 * 1024);
    lua.exec("ok = pcall(function() return ('y'):rep(1e6) end)", "t").unwrap();
    assert_eq!(lua.global("ok"), Value::Boolean(false));
    lua.set_memory_limit(None);
    lua.exec("big = ('y'):rep(1e6)", "t").unwrap();
}

#[test]
fn instruction_limit_stops_endless_loops_even_under_pcall() {
    let mut lua = lua();
    lua.set_instruction_limit(Some(100_000));
    let e = lua.exec("while true do end", "spin").unwrap_err();
    assert_eq!(e.kind, ErrorKind::Budget);

    // Catching it doesn't help: everything after fails too.
    lua.set_instruction_limit(Some(100_000));
    let e = lua.exec("for i = 1, 3 do pcall(function() while true do end end) end done = true", "sly").unwrap_err();
    assert_eq!(e.kind, ErrorKind::Budget);
    assert_eq!(lua.global("done"), Value::Nil);

    // Lifted, or set again, code runs.
    lua.set_instruction_limit(None);
    lua.exec("n = 0 for i = 1, 1e6 do n = n + 1 end", "t").unwrap();
    lua.set_instruction_limit(Some(1_000));
    lua.exec("m = 1 + 1", "t").unwrap();
    assert_eq!(lua.global("m"), Value::Integer(2));
    lua.set_instruction_limit(None);
}

#[test]
fn only_source_text_loads() {
    let mut lua = lua();
    lua.exec(
        "local f, msg = load(string.dump(function() return 1 end), 'bin', 'b')
         assert(f == nil and msg:find('binary'), msg)
         assert(load('return 7')() == 7)
         assert(load('return x', 'c', 'bt', {x = 8})() == 8)
         assert(dofile == nil and loadfile == nil)",
        "t",
    )
    .unwrap();
}

#[test]
fn chosen_libraries_only() {
    let mut lua = Lua::new(Libs::BASE | Libs::MATH);
    lua.exec("assert(math and not string and not table and not io and not os)", "t").unwrap();
    let mut bare = Lua::new(Libs::NONE);
    assert!(bare.exec("print('x')", "t").is_err());
}

#[test]
fn version() {
    let mut lua = lua();
    lua.exec("assert(_VERSION == 'Lua 5.5', _VERSION)", "t").unwrap();
}

#[test]
fn tables_cross_both_ways() {
    use lua_nostd::Table;
    let mut lua = lua();
    lua.exec(
        "function shape(s)
           return { kind = 'row', gap = s.gap * 2, s.items[2], s.items[1], nested = { deep = true } }
         end",
        "t",
    )
    .unwrap();
    let mut items = Table::new();
    items.push("a").push("b");
    let mut s = Table::new();
    s.set("gap", 5 as lua_nostd::Integer).set("items", items);
    let r = lua.call("shape", &[s.into()]).unwrap();
    let t = r[0].as_table().unwrap();
    assert_eq!(t.get("kind").and_then(Value::as_str), Some("row"));
    assert_eq!(t.get("gap"), Some(&Value::Integer(10)));
    let arr: Vec<_> = t.array().into_iter().filter_map(Value::as_str).collect();
    assert_eq!(arr, ["b", "a"]);
    let nested = t.get("nested").and_then(Value::as_table).unwrap();
    assert_eq!(nested.get("deep"), Some(&Value::Boolean(true)));
}

#[test]
fn cyclic_tables_are_cut_off() {
    let mut lua = lua();
    lua.exec("t = {} t.self = t", "t").unwrap();
    let mut v = lua.global("t");
    let mut depth = 0;
    while let Value::Table(t) = v {
        v = t.get("self").cloned().unwrap();
        depth += 1;
    }
    assert_eq!(v, Value::Other(Type::Table));
    assert_eq!(depth, lua_nostd::Table::MAX_DEPTH);
}

#[test]
fn callbacks_receive_tables() {
    let mut lua = lua();
    lua.register("sum", |c| {
        let t = c.value(0);
        let total: lua_nostd::Integer =
            t.as_table().map(|t| t.array().iter().filter_map(|v| v.as_integer()).sum()).unwrap_or(0);
        c.push_integer(total);
        Ok(())
    });
    lua.exec("n = sum({1, 2, 3, 4})", "t").unwrap();
    assert_eq!(lua.global("n"), Value::Integer(10));
}
