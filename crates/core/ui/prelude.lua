-- Loaded before the screens: the node constructors and the `ui` table.
-- The layout model is described in crates/core/src/ui/mod.rs.

ui = {
  width = __WIDTH,
  height = __HEIGHT,
  -- Width in pixels of `text` in a font ("ui", "ui_bold", "reader", "mono"…) at `size`.
  measure = __measure,
}

local function kind(name)
  return function(t)
    t = t or {}
    t.type = name
    return t
  end
end

column   = kind("column")    -- children top to bottom
row      = kind("row")       -- children left to right
text     = kind("text")      -- text{"words", font=, size=, color=, wrap=, max_lines=, align=, leading=percent}
icon     = kind("icon")      -- icon{"book", size=, filled=, invert=}: back, bookmark, book,
                             -- compass, folder, settings, contents, text, info, library, image,
                             -- hash, bookmark_add, bookmark_remove, bookmarks, delete,
                             -- sun, sun_dim, flame, refresh, moon, light, light_off, receive,
                             -- search, shift, wifi, sort
battery  = kind("battery")   -- battery{percent, size=}
cover    = kind("cover")     -- cover{book=index, size="thumb"|"large"|"full", label=}
                             -- ("full": the sleep cover or the viewed image, at its own size)
progress = kind("progress")  -- progress{done=, total=, height=}
logo     = kind("logo")      -- logo{size=height}: the Inkfall falling quill and wordmark
qr       = kind("qr")        -- qr{"words", size=}: a QR code, at most `size` a side. Leave
                             -- paper around it, four of its squares wide, for phones to find it.

-- Empty room along the parent's axis: space(16), or space{grow = 1} to take what's left.
function space(n)
  if type(n) == "table" then
    n.type = "space"
    return n
  end
  return { type = "space", n }
end

-- A horizontal line: rule{} is 1 px; rule{height = 2, pad = {0, 24}}.
function rule(t)
  t = t or {}
  t.type = "column"
  t.height = t.height or 1
  -- The padding insets the line: draw it as a child.
  local line = { type = "column", fill = t.fill or "ink", grow = 1 }
  t.fill = nil
  t[1] = line
  return t
end

screens = {}

-- Called by the app: one screen's tree.
function __screen(name, state)
  local f = screens[name]
  if not f then
    error("no screen \"" .. tostring(name) .. "\" in screens", 0)
  end
  return f(state)
end
