//! Runs the UI scripts: one Lua state holding `prelude.lua` (the node
//! constructors), a screens file, asked for one screen's tree at a time,
//! and the plugins (`plugins.lua` hosts them; see `docs/plugins.md`).

use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    rc::Rc,
    string::{String, ToString},
    vec::Vec,
};
use core::cell::RefCell;

use lua_nostd::{Error, ErrorKind, Integer, Libs, Lua, Table, Value};

use super::{FontId, Node};
use crate::{
    app::Fonts,
    display::{HEIGHT, WIDTH},
};

const PRELUDE: &str = include_str!("../../ui/prelude.lua");
const HOST: &str = include_str!("../../ui/plugins.lua");

/// What the scripts may allocate, screens and plugins together. Running
/// out is a Lua error: a plugin that does is stopped.
pub const MEMORY: usize = 2 * 1024 * 1024;

/// Instructions a plugin may run in one call: loading, a hook, an action,
/// a menu item, a view's draw or handle. About a tenth of a second on the
/// chip (to measure).
pub const BUDGET: u32 = 2_000_000;
/// Instructions for drawing on a page (each page drawn, even ahead): a
/// page must be drawn within a refresh.
pub const DRAW_BUDGET: u32 = 300_000;

/// The plugins built into the firmware: (id, source). A plugin folder of
/// the same name on the card replaces one.
pub const BUILTIN_PLUGINS: &[(&str, &str)] = &[("dictionary", include_str!("../../plugins/dictionary/plugin.lua"))];

/// A plugin to load: its id (its folder's name) and source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginSource {
    pub id: String,
    pub source: String,
    pub builtin: bool,
}

/// Where a plugin stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginState {
    On,
    /// Turned off in Settings: not loaded.
    Off,
    /// Stopped: it failed (to load, or in a call), ran too long or used too
    /// much memory. The reason, for Settings. Turning it off and on again
    /// loads it afresh.
    Failed(String),
    /// Written for another plugin API version: loaded, never called.
    Unusable(String),
}

/// A plugin, as the app knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plugin {
    pub id: String,
    /// What it calls itself (its id if it doesn't say).
    pub name: String,
    pub version: Option<String>,
    pub builtin: bool,
    pub state: PluginState,
    /// The events it has `on_<event>` for.
    pub hooks: Vec<String>,
    /// The app's actions it may take (`actions.<name>`).
    pub actions: Vec<String>,
    /// It draws on reading pages (`page`).
    pub page: bool,
    /// It draws on the sleep screen (`sleep_screen`).
    pub sleep_screen: bool,
    /// It adds to the book's menu.
    pub menu: bool,
    /// `on_timer` every this many seconds.
    pub every: Option<u32>,
    /// When its timer is next due (ms on the app's clock).
    pub due: Option<u64>,
}

impl Plugin {
    fn new(id: &str, builtin: bool, state: PluginState) -> Self {
        Plugin {
            id: id.into(),
            name: id.into(),
            version: None,
            builtin,
            state,
            hooks: Vec::new(),
            actions: Vec::new(),
            page: false,
            sleep_screen: false,
            menu: false,
            every: None,
            due: None,
        }
    }

    pub fn on(&self) -> bool {
        self.state == PluginState::On
    }
}

/// What a plugin asked the app to do, done once its call has returned.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Its view (`inkfall.show`), over the page if `over_page`.
    Show { plugin: String, over_page: bool },
    Close { plugin: String },
    /// Redraw the screen.
    Refresh { plugin: String, full: bool },
    /// The keyboard (`inkfall.type`): what to ask, what's typed already,
    /// and the words on its last key.
    Type { plugin: String, title: String, text: String, done: Option<String> },
    /// Write its data to the card.
    Save { plugin: String },
    /// `on_<event>(payload)` to the other plugins.
    Emit { plugin: String, event: String, payload: Value },
}

/// The app, as plugins see it while they're called: their questions
/// (`inkfall.book()`, `inkfall.page_text()`…) are answered here.
pub trait Host {
    /// The answer to `inkfall.<what>(args…)`, or why there's none.
    fn ask(&mut self, what: &str, args: &[Value]) -> Result<Value, String>;
}

/// Shared with the Rust callbacks the scripts call.
#[derive(Default)]
struct Bridge {
    /// The host while plugins are called (see [`Ui::with_host`]).
    host: Option<*mut (dyn Host + 'static)>,
    commands: Vec<Command>,
}

/// The first line of an error (the rest is the traceback), and plainer
/// words for running out of time or memory.
fn reason(e: &Error) -> String {
    match e.kind {
        ErrorKind::Budget => String::from("It ran too long and was stopped."),
        ErrorKind::Memory => String::from("It used too much memory and was stopped."),
        _ => String::from(e.message.lines().next().unwrap_or("").trim()),
    }
}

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
    bridge: Rc<RefCell<Bridge>>,
    plugins: Vec<Plugin>,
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
        let bridge = Rc::new(RefCell::new(Bridge::default()));
        let b = bridge.clone();
        lua.register("__ask", move |c| {
            let what = String::from(c.str(0).unwrap_or(""));
            let args: Vec<Value> = (1..c.len()).map(|i| c.value(i)).collect();
            let host = b.borrow().host;
            let Some(host) = host else { return Err(Error::runtime(format!("inkfall.{what}: not available while loading"))) };
            // SAFETY: set by `with_host` for the length of a call into the
            // scripts, from a host that outlives it; nothing else holds it.
            let answer = unsafe { (*host).ask(&what, &args) }.map_err(|e| Error::runtime(format!("inkfall.{what}: {e}")))?;
            c.push_value(&answer);
            Ok(())
        });
        let b = bridge.clone();
        lua.register("__tell", move |c| {
            let plugin = String::from(c.str(1).unwrap_or(""));
            let command = match c.str(0).unwrap_or("") {
                "show" => Command::Show { plugin, over_page: c.boolean(2) },
                "close" => Command::Close { plugin },
                "refresh" => Command::Refresh { plugin, full: c.str(2) == Some("full") },
                "type" => Command::Type {
                    plugin,
                    title: String::from(c.str(2).unwrap_or("")),
                    text: String::from(c.str(3).unwrap_or("")),
                    done: c.str(4).map(String::from),
                },
                "save" => Command::Save { plugin },
                "emit" => Command::Emit { plugin, event: String::from(c.str(2).unwrap_or("")), payload: c.value(3) },
                other => return Err(Error::runtime(format!("unknown request \"{other}\""))),
            };
            b.borrow_mut().commands.push(command);
            Ok(())
        });
        lua.exec(PRELUDE, "prelude.lua").map_err(|e| e.to_string())?;
        lua.exec(source, name).map_err(|e| e.to_string())?;
        lua.exec(HOST, "plugins.lua").map_err(|e| e.to_string())?;
        lua.set_memory_limit(Some(MEMORY));
        Ok(Ui { lua, origin, fonts, bridge, plugins: Vec::new() })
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

    // -----------------------------------------------------------------------
    // Plugins

    /// Load `sources` in order, but not those in `off`; `data` holds what
    /// each saved last time.
    pub fn load_plugins(&mut self, sources: &[PluginSource], off: &BTreeSet<String>, data: &BTreeMap<String, String>) {
        self.plugins.clear();
        for src in sources {
            let p = if off.contains(&src.id) { Plugin::new(&src.id, src.builtin, PluginState::Off) } else { self.load_plugin(src, data.get(&src.id).map(String::as_str)) };
            self.plugins.push(p);
        }
    }

    fn load_plugin(&mut self, src: &PluginSource, data: Option<&str>) -> Plugin {
        let mut p = Plugin::new(&src.id, src.builtin, PluginState::On);
        let args = [Value::from(src.id.as_str()), Value::from(src.source.as_str()), data.map_or(Value::Nil, Value::from)];
        self.lua.set_instruction_limit(Some(BUDGET));
        let loaded = self.lua.call("__plugin_load", &args);
        self.lua.set_instruction_limit(None);
        let info = match loaded {
            Ok(v) => v.into_iter().next().unwrap_or(Value::Nil),
            Err(e) => {
                p.state = PluginState::Failed(reason(&e));
                self.unload(&src.id);
                return p;
            }
        };
        let Value::Table(t) = info else { return p };
        let text = |k: &str| t.get(k).and_then(Value::as_str).map(String::from);
        let list = |k: &str| t.get(k).and_then(Value::as_table).map(|l| l.array().into_iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
        let flag = |k: &str| t.get(k).is_some_and(Value::truthy);
        p.name = text("name").unwrap_or(p.name);
        p.version = text("version");
        if let Some(why) = text("unusable") {
            p.state = PluginState::Unusable(why);
            self.unload(&src.id);
            return p;
        }
        p.hooks = list("hooks");
        p.actions = list("actions");
        p.page = flag("page");
        p.sleep_screen = flag("sleep_screen");
        p.menu = flag("menu");
        p.every = t.get("every").and_then(Value::as_integer).map(|n| n.clamp(1, 86_400) as u32);
        p
    }

    fn unload(&mut self, id: &str) {
        let _ = self.lua.call("__plugin_unload", &[Value::from(id)]);
        self.lua.collect_garbage();
    }

    pub fn plugins(&self) -> &[Plugin] {
        &self.plugins
    }

    pub fn plugin(&self, id: &str) -> Option<&Plugin> {
        self.plugins.iter().find(|p| p.id == id)
    }

    /// Turn a plugin on (loading it afresh, from `src` and its `data`) or off.
    pub fn set_plugin(&mut self, src: &PluginSource, on: bool, data: Option<&str>) {
        let Some(i) = self.plugins.iter().position(|p| p.id == src.id) else { return };
        self.unload(&src.id);
        self.plugins[i] = if on { self.load_plugin(src, data) } else { Plugin::new(&src.id, src.builtin, PluginState::Off) };
    }

    /// Stop plugin `id` for `why`.
    fn fail(&mut self, id: &str, why: String) {
        if let Some(p) = self.plugins.iter_mut().find(|p| p.id == id) {
            p.state = PluginState::Failed(why);
        }
        self.unload(id);
        // What it asked for in the call that failed isn't done.
        self.bridge.borrow_mut().commands.retain(|c| !matches!(c, Command::Show { plugin, .. } | Command::Type { plugin, .. } | Command::Save { plugin } | Command::Emit { plugin, .. } if plugin == id));
    }

    /// Call `func` (one of plugins.lua's `__plugin_*`) for plugin `id` with
    /// `args` after its id, within `budget` instructions. A plugin that
    /// isn't on isn't called; one that fails is stopped. `None` then.
    fn call(&mut self, id: &str, func: &str, args: &[Value], budget: u32) -> Option<Vec<Value>> {
        if !self.plugin(id).is_some_and(Plugin::on) {
            return None;
        }
        let mut all = Vec::with_capacity(args.len() + 1);
        all.push(Value::from(id));
        all.extend_from_slice(args);
        self.lua.set_instruction_limit(Some(budget));
        let out = self.lua.call(func, &all);
        self.lua.set_instruction_limit(None);
        match out {
            Ok(v) => Some(v),
            Err(e) => {
                let why = reason(&e);
                self.fail(id, why);
                None
            }
        }
    }

    /// Run `f` with `host` answering the plugins' questions.
    pub fn with_host<R>(&mut self, host: &mut dyn Host, f: impl FnOnce(&mut Ui) -> R) -> R {
        struct Reset(Rc<RefCell<Bridge>>, Option<*mut (dyn Host + 'static)>);
        impl Drop for Reset {
            fn drop(&mut self) {
                self.0.borrow_mut().host = self.1;
            }
        }
        let ptr: *mut (dyn Host + '_) = host;
        // SAFETY: only the lifetime is erased; `Reset` takes the pointer
        // back out before `host`'s borrow ends.
        let ptr: *mut (dyn Host + 'static) = unsafe { core::mem::transmute(ptr) };
        let before = self.bridge.borrow_mut().host.replace(ptr);
        let _reset = Reset(self.bridge.clone(), before);
        f(self)
    }

    /// What the plugins asked for since this was last called.
    pub fn take_commands(&mut self) -> Vec<Command> {
        core::mem::take(&mut self.bridge.borrow_mut().commands)
    }

    /// `on_<event>(arg)` for every plugin that has it, but `except`.
    pub fn hook(&mut self, event: &str, arg: &Value, except: Option<&str>) {
        let ids: Vec<String> = self.plugins.iter().filter(|p| p.on() && p.hooks.iter().any(|h| h == event) && Some(p.id.as_str()) != except).map(|p| p.id.clone()).collect();
        let field = format!("on_{event}");
        for id in ids {
            self.call(&id, "__plugin_call", &[Value::from(field.as_str()), arg.clone()], BUDGET);
        }
    }

    /// `on_<event>(arg)` for plugin `id` alone, if it has it.
    pub fn hook_one(&mut self, id: &str, event: &str, arg: &Value) {
        if self.plugin(id).is_some_and(|p| p.on() && p.hooks.iter().any(|h| h == event)) {
            self.call(id, "__plugin_call", &[Value::from(format!("on_{event}").as_str()), arg.clone()], BUDGET);
        }
    }

    /// Offer action `name` to the plugins that may take it, in order:
    /// whether one did.
    pub fn action(&mut self, name: &str, arg: &Value) -> bool {
        let ids: Vec<String> = self.plugins.iter().filter(|p| p.on() && p.actions.iter().any(|a| a == name)).map(|p| p.id.clone()).collect();
        ids.iter().any(|id| self.call(id, "__plugin_action", &[Value::from(name), arg.clone()], BUDGET).is_some_and(|v| v.first().is_some_and(Value::truthy)))
    }

    /// Whether any plugin may take action `name`.
    pub fn takes(&self, name: &str) -> bool {
        self.plugins.iter().any(|p| p.on() && p.actions.iter().any(|a| a == name))
    }

    /// The book menu's items from plugins: (plugin, its item from 1, label, icon).
    pub fn menu(&mut self) -> Vec<(String, usize, String, Option<String>)> {
        let ids: Vec<String> = self.plugins.iter().filter(|p| p.on() && p.menu).map(|p| p.id.clone()).collect();
        let mut out = Vec::new();
        for id in ids {
            let Some(v) = self.call(&id, "__plugin_menu", &[], BUDGET) else { continue };
            let Some(Value::Table(items)) = v.into_iter().next() else { continue };
            for (i, it) in items.array().into_iter().enumerate() {
                let Some(it) = it.as_table() else { continue };
                let label = it.get("label").and_then(Value::as_str).unwrap_or("?");
                let icon = it.get("icon").and_then(Value::as_str).map(String::from);
                out.push((id.clone(), i + 1, String::from(label), icon));
            }
        }
        out
    }

    /// Run plugin `id`'s menu item `i` (from 1).
    pub fn menu_run(&mut self, id: &str, i: usize) {
        self.call(id, "__plugin_menu_run", &[Value::Integer(i as Integer)], BUDGET);
    }

    /// The tree of plugin `id`'s view, not laid out; `None` if it has none
    /// open or failed drawing it (then it's stopped).
    /// What was typed for plugin `id`'s `inkfall.type`; `None` if it was
    /// left.
    pub fn typed(&mut self, id: &str, text: Option<&str>) {
        let text = text.map_or(Value::Nil, Value::from);
        self.call(id, "__plugin_typed", &[text], BUDGET);
    }
    pub fn view(&mut self, id: &str) -> Option<Node> {
        let v = self.call(id, "__plugin_view_draw", &[], BUDGET)?.into_iter().next().unwrap_or(Value::Nil);
        self.node(id, &v)
    }

    /// An action on plugin `id`'s view: whether it took it.
    pub fn view_action(&mut self, id: &str, action: Table) -> bool {
        self.call(id, "__plugin_view_handle", &[Value::Table(action)], BUDGET).is_some_and(|v| v.first().is_some_and(Value::truthy))
    }

    /// What the plugins draw over `screen` (`page` or `sleep_screen`), given
    /// `state`: a tree each, not laid out, in plugin order.
    pub fn overlays(&mut self, screen: &str, state: &Table) -> Vec<Node> {
        let page = screen == "page";
        let ids: Vec<String> = self.plugins.iter().filter(|p| p.on() && if page { p.page } else { p.sleep_screen }).map(|p| p.id.clone()).collect();
        let budget = if page { DRAW_BUDGET } else { BUDGET };
        let mut out = Vec::new();
        for id in ids {
            let Some(v) = self.call(&id, "__plugin_call", &[Value::from(screen), Value::Table(state.clone())], budget) else { continue };
            let v = v.into_iter().next().unwrap_or(Value::Nil);
            if v != Value::Nil
                && let Some(n) = self.node(&id, &v)
            {
                out.push(n);
            }
        }
        out
    }

    /// A tree from what plugin `id` returned; a broken one stops it.
    fn node(&mut self, id: &str, v: &Value) -> Option<Node> {
        if *v == Value::Nil {
            return None;
        }
        match Node::from_value(v) {
            Ok(n) => Some(n),
            Err(e) => {
                self.fail(id, e);
                None
            }
        }
    }

    /// Plugin `id`'s data, ready to write; `None` if it isn't loaded.
    pub fn plugin_data(&mut self, id: &str) -> Option<String> {
        let v = self.call(id, "__plugin_data", &[], BUDGET)?;
        v.into_iter().next().and_then(|v| v.as_str().map(String::from))
    }

    /// Whether a plugin's timer is due at `now` (ms). The first time a
    /// timer is seen, it's set going.
    pub fn timer_due(&mut self, now: u64) -> bool {
        let mut due = false;
        for p in self.plugins.iter_mut().filter(|p| p.on()) {
            if let Some(every) = p.every {
                let at = *p.due.get_or_insert(now + every as u64 * 1000);
                due |= now >= at;
            }
        }
        due
    }

    /// When the next plugin's timer is due (ms), if any runs. One not set
    /// going yet (see [`timer_due`](Self::timer_due)) is due at once: it is
    /// then.
    pub fn next_timer(&self) -> Option<u64> {
        self.plugins.iter().filter(|p| p.on() && p.every.is_some()).map(|p| p.due.unwrap_or(0)).min()
    }

    /// `on_timer()` for each plugin whose timer is due at `now` (ms).
    pub fn timers(&mut self, now: u64) {
        let ids: Vec<String> = self.plugins.iter().filter(|p| p.on() && p.every.is_some() && p.due.is_some_and(|d| now >= d)).map(|p| p.id.clone()).collect();
        for id in ids {
            if let Some(p) = self.plugins.iter_mut().find(|p| p.id == id) {
                p.due = Some(now + p.every.unwrap_or(60) as u64 * 1000);
            }
            self.call(&id, "__plugin_call", &[Value::from("on_timer")], BUDGET);
        }
    }
}
