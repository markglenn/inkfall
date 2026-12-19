//! Runs the UI scripts: one Lua state holding `prelude.lua` (the node
//! constructors) and a screens file, asked for one screen's tree at a time.

use alloc::{
    format,
    rc::Rc,
    string::{String, ToString},
};

use lua_nostd::{Error, Integer, Libs, Lua, Table, Value};

use super::{FontId, Node};
use crate::{
    app::Fonts,
    display::{HEIGHT, WIDTH},
};

const PRELUDE: &str = include_str!("../../ui/prelude.lua");

/// The screens built into the firmware.
pub const BUILTIN: &str = include_str!("../../ui/screens.lua");
pub const BUILTIN_NAME: &str = "screens.lua";

/// Where the loaded screens came from: what to do when they fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// Compiled in. A failure is a bug: shown on screen.
    Builtin,
    /// From the card. A failure falls back to the built-in screens.
    Card,
    /// Being edited (the simulator's hot reload). A failure is shown.
    Dev,
}

pub struct Ui {
    lua: Lua,
    origin: Origin,
    fonts: Rc<Fonts>,
}

impl Ui {
    /// The built-in screens.
    pub fn builtin(fonts: Rc<Fonts>) -> Result<Self, String> {
        Self::load(fonts, BUILTIN, BUILTIN_NAME, Origin::Builtin)
    }

    /// Screens from `source`, in a fresh state (nothing carries over).
    pub fn load(fonts: Rc<Fonts>, source: &str, name: &str, origin: Origin) -> Result<Self, String> {
        let mut lua = Lua::new(Libs::SAFE);
        lua.set_global("__WIDTH", WIDTH as Integer);
        lua.set_global("__HEIGHT", HEIGHT as Integer);
        let f = fonts.clone();
        lua.register("__measure", move |c| {
            let text = c.str(0).ok_or_else(|| Error::runtime("ui.measure: text must be a string"))?;
            let font = match c.str(1).unwrap_or("ui") {
                "ui" => FontId::Ui,
                "ui_bold" => FontId::UiBold,
                "reader" => FontId::Reader,
                "reader_bold" => FontId::ReaderBold,
                "reader_italic" => FontId::ReaderItalic,
                "mono" => FontId::Mono,
                other => return Err(Error::runtime(format!("ui.measure: unknown font \"{other}\""))),
            };
            let size = c.integer(2).unwrap_or(22).clamp(6, 200) as u16;
            let w = f.by_id(font).measure(text, size);
            c.push_integer(w as Integer);
            Ok(())
        });
        lua.exec(PRELUDE, "prelude.lua").map_err(|e| e.to_string())?;
        lua.exec(source, name).map_err(|e| e.to_string())?;
        Ok(Ui { lua, origin, fonts })
    }

    pub fn origin(&self) -> Origin {
        self.origin
    }

    pub fn fonts(&self) -> &Rc<Fonts> {
        &self.fonts
    }

    /// The tree for `screen` (a function in the script's `screens` table),
    /// built from `state`. Not laid out yet.
    pub fn build(&mut self, screen: &str, state: Table) -> Result<Node, String> {
        let out = self
            .lua
            .call("__screen", &[Value::from(screen), Value::Table(state)])
            .map_err(|e| e.to_string())?;
        let v = out.into_iter().next().unwrap_or(Value::Nil);
        Node::from_value(&v).map_err(|e| format!("screen \"{screen}\": {e}"))
    }

    /// What `screen` (a function in the script's `screens` table) returns
    /// for `state`, as it is: for screens' questions that aren't trees,
    /// such as how many covers a page of the library holds.
    pub fn call_screen(&mut self, screen: &str, state: Table) -> Result<Value, String> {
        let out = self
            .lua
            .call("__screen", &[Value::from(screen), Value::Table(state)])
            .map_err(|e| e.to_string())?;
        Ok(out.into_iter().next().unwrap_or(Value::Nil))
    }

    /// Bytes the scripts' state is using.
    pub fn memory_used(&self) -> usize {
        self.lua.memory_used()
    }
}
