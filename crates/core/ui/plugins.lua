-- The plugin host, loaded after the screens. Each plugin runs in its own
-- environment (its globals don't collide with anyone's) that falls back on
-- the shared one: the node constructors, `ui`, `screens`, and `plugins`
-- (every plugin's table, by id, so plugins can call each other).
--
-- The app calls the __plugin_* functions below, one plugin at a time, with
-- an instruction budget; an error stops that plugin and Settings > Plugins
-- shows why. What a plugin can do is in docs/plugins.md.

local API = 1
local ask, tell, measure = __ask, __tell, __measure
__ask, __tell = nil, nil

plugins = {}
local envs, views, typing = {}, {}, {}

-- Saved data: a Lua literal of strings, numbers, booleans and tables of
-- them (functions and the like are left out).
local savable = { string = true, number = true, boolean = true, table = true }

local function serialize(v, out, depth)
  local t = type(v)
  if t == "string" then
    out[#out + 1] = string.format("%q", v)
  elseif t == "number" then
    if math.type(v) == "integer" then
      out[#out + 1] = tostring(v)
    elseif v ~= v then
      out[#out + 1] = "0/0"
    elseif v == math.huge or v == -math.huge then
      out[#out + 1] = v > 0 and "1/0" or "-1/0"
    else
      local s = string.format("%.17g", v)
      out[#out + 1] = s:find("[%.eni]") and s or s .. ".0"
    end
  elseif t == "boolean" then
    out[#out + 1] = tostring(v)
  elseif t == "table" then
    if depth > 20 then
      error("data nested too deep to save", 0)
    end
    out[#out + 1] = "{"
    for k, x in pairs(v) do
      if savable[type(k)] and type(k) ~= "table" and savable[type(x)] then
        out[#out + 1] = "["
        serialize(k, out, depth + 1)
        out[#out + 1] = "]="
        serialize(x, out, depth + 1)
        out[#out + 1] = ","
      end
    end
    out[#out + 1] = "}"
  else
    out[#out + 1] = "nil"
  end
end

-- What a plugin calls the app with: `inkfall` in its environment, bound to
-- it (what it shows, saves and sends is its own).
local function api(id)
  local inkfall = { api = API, id = id, measure = measure }
  local function question(what)
    return function(...) return ask(what, ...) end
  end
  for _, what in ipairs{ "book", "books", "position", "page_text", "page_words", "word_at",
                         "chapter_text", "document_text", "dictionaries", "look_up",
                         "time", "battery" } do
    inkfall[what] = question(what)
  end
  function inkfall.show(view)
    if type(view) ~= "table" or type(view.draw) ~= "function" then
      error("inkfall.show: a view is a table with a draw function", 2)
    end
    views[id] = view
    tell("show", id, view.over_page and true or false)
  end
  function inkfall.close()
    views[id] = nil
    tell("close", id)
  end
  function inkfall.type(ask)
    if type(ask) ~= "table" or type(ask.done) ~= "function" then
      error("inkfall.type: give a table with a done function", 2)
    end
    typing[id] = ask.done
    tell("type", id, tostring(ask.title or ""), tostring(ask.text or ""), ask.label and tostring(ask.label))
  end
  function inkfall.refresh(mode)
    tell("refresh", id, mode == "full" and "full" or "fast")
  end
  function inkfall.save()
    tell("save", id)
  end
  function inkfall.emit(event, payload)
    if type(event) ~= "string" then
      error("inkfall.emit: the event is a name", 2)
    end
    tell("emit", id, event, payload)
  end
  return inkfall
end

local function names(t)
  local out = {}
  if type(t) == "table" then
    for k, v in pairs(t) do
      if type(k) == "string" and type(v) == "function" then
        out[#out + 1] = k
      end
    end
  end
  table.sort(out)
  return out
end

-- Load a plugin from its source: returns what the app needs to know of it,
-- or { unusable = why } for one written for another API version.
function __plugin_load(id, source, saved)
  local env = setmetatable({}, { __index = _G })
  env.inkfall = api(id)
  env.data = {}
  if saved then
    local f = load("return " .. saved, "=" .. id .. " data", "t", {})
    local ok, d = false, nil
    if f then
      ok, d = pcall(f)
    end
    if ok and type(d) == "table" then
      env.data = d
    end
  end
  local chunk, err = load(source, "=" .. id .. "/plugin.lua", "t", env)
  if not chunk then
    error(err, 0)
  end
  local p = chunk()
  if type(p) ~= "table" then
    error(id .. "/plugin.lua must return a table", 0)
  end
  local info = {
    name = tostring(p.name or id),
    version = p.version ~= nil and tostring(p.version) or nil,
  }
  if p.api ~= API then
    info.unusable = "Written for plugin API " .. tostring(p.api) .. "; this is " .. API .. "."
    return info
  end
  envs[id], plugins[id] = env, p
  local hooks = {}
  for _, k in ipairs(names(p)) do
    if k:sub(1, 3) == "on_" then
      hooks[#hooks + 1] = k:sub(4)
    end
  end
  info.hooks = hooks
  info.actions = names(p.actions)
  info.page = type(p.page) == "function"
  info.sleep_screen = type(p.sleep_screen) == "function"
  info.menu = type(p.menu) == "table" or type(p.menu) == "function"
  info.every = type(p.every) == "number" and p.every > 0 and math.ceil(p.every) or nil
  return info
end

function __plugin_unload(id)
  plugins[id], envs[id], views[id], typing[id] = nil, nil, nil, nil
end

-- p[field](...), if it's a function.
function __plugin_call(id, field, ...)
  local p = plugins[id]
  local f = p and p[field]
  if type(f) == "function" then
    return f(...)
  end
end

-- p.actions[name](args): true if it took the action.
function __plugin_action(id, name, args)
  local p = plugins[id]
  local f = p and type(p.actions) == "table" and p.actions[name]
  if type(f) == "function" then
    return f(args) and true or false
  end
  return false
end

local function menu_of(p)
  local m = p and p.menu
  if type(m) == "function" then
    m = m()
  end
  return type(m) == "table" and m or {}
end

-- The items a plugin adds to the book's menu: { label =, icon = }.
function __plugin_menu(id)
  local out = {}
  for i, it in ipairs(menu_of(plugins[id])) do
    out[i] = { label = tostring(it.label or "?"), icon = type(it.icon) == "string" and it.icon or nil }
  end
  return out
end

function __plugin_menu_run(id, i)
  local it = menu_of(plugins[id])[i]
  if it and type(it.run) == "function" then
    it.run()
  end
end

-- The tree of a plugin's view, if it has one open.
function __plugin_view_draw(id)
  local v = views[id]
  if v then
    return v.draw()
  end
end

-- An action on a plugin's view: true if it took it.
function __plugin_view_handle(id, action)
  local v = views[id]
  if v and type(v.handle) == "function" then
    return v.handle(action) and true or false
  end
  return false
end

-- What was typed for inkfall.type; nil if it was left.
function __plugin_typed(id, text)
  local done = typing[id]
  typing[id] = nil
  if done then
    done(text)
  end
end

-- A plugin's data, ready to write.
function __plugin_data(id)
  local env = envs[id]
  if not env then
    return nil
  end
  local out = {}
  serialize(type(env.data) == "table" and env.data or {}, out, 0)
  return table.concat(out)
end
