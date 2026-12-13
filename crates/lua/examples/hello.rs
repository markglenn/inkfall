//! `cargo run -p lua-nostd --example hello`
use lua_nostd::{Libs, Lua, Stream};

fn main() {
    lua_nostd::set_output(|stream, bytes| {
        let text = String::from_utf8_lossy(bytes);
        match stream {
            Stream::Out => print!("{text}"),
            Stream::Err => eprint!("{text}"),
        }
    });

    let mut lua = Lua::new(Libs::SAFE);
    lua.register("twice", |c| {
        let n = c.integer(0).unwrap_or(0);
        c.push_integer(n * 2);
        Ok(())
    });

    let script = r#"
        print("hello from " .. _VERSION)
        print("twice(21) = " .. twice(21))
    "#;
    if let Err(e) = lua.exec(script, "hello") {
        eprintln!("{e}");
    }
    println!("Lua is using {} bytes", lua.memory_used());
}
