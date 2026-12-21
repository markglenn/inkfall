-- Reading statistics: time spent reading and pages read, for the book open
-- and for every book, under "Reading statistics" in the book's menu. It can
-- also show this sitting's time and pages at the top of the page (in its
-- settings: Settings > Plugins > ›).
--
-- An example plugin: it hears books open and close, pages turn and the
-- reader sleep, keeps what it counts in its data, has a screen and settings
-- of its own, and draws on the reading page.

local P = { name = "Reading statistics", version = "1.0", api = 1 }

-- A page left longer than this wasn't being read: it counts this long.
local MAX_PAGE_MS = 5 * 60 * 1000

data.books = data.books or {}   -- by file: { title =, ms =, pages =, sittings = }
data.show_on_page = data.show_on_page or false

local file, last, sitting

local function book_stats()
  local b = inkfall.book()
  if not b then
    return nil
  end
  local s = data.books[b.file]
  if not s then
    s = { title = b.title, ms = 0, pages = 0, sittings = 0 }
    data.books[b.file] = s
  end
  return s, b.file
end

-- Events say when they happened (they're told a moment later).
local function start(ev)
  local s
  s, file = book_stats()
  if s then
    s.sittings = s.sittings + 1
    sitting = { ms = 0, pages = 0 }
    last = ev and ev.time or inkfall.time()
  end
end

-- Count the time since the last page turn (or opening) as reading, up to
-- `now`.
local function count(pages, now)
  local s = file and data.books[file]
  now = now or inkfall.time()
  if not s or not sitting then
    return
  end
  if last and now then
    local ms = math.min(now - last, MAX_PAGE_MS)
    s.ms, sitting.ms = s.ms + ms, sitting.ms + ms
  end
  s.pages, sitting.pages = s.pages + pages, sitting.pages + pages
  last = now
end

local function stop(ev)
  count(0, ev and ev.time)
  file, last, sitting = nil, nil, nil
  inkfall.save()
end

P.on_book_opened = start
P.on_wake = start
P.on_book_closed = stop
P.on_sleep = stop

function P.on_page_turned(p)
  count(p.forward and 1 or 0, p.time)
  -- Saved now and then, not on every page.
  if sitting and sitting.pages % 10 == 0 then
    inkfall.save()
  end
end

local function duration(ms)
  local m = ms // 60000
  if m < 60 then
    return m .. " min"
  end
  return (m // 60) .. " h " .. (m % 60) .. " min"
end

-- This sitting, at the top of the page.
function P.page(p)
  if not data.show_on_page or not sitting then
    return nil
  end
  return column{
    row{ height = 30, justify = "center", align = "center",
      text{ duration(sitting.ms) .. "  •  " .. sitting.pages .. (sitting.pages == 1 and " page" or " pages"), size = 16 },
    },
  }
end

local function line(label, value)
  return row{ height = 44, pad = { 0, 24 }, align = "center",
    text{ label, size = 22, grow = 1 },
    text{ value, font = "ui_bold", size = 22 },
  }
end

local function back_bar(label)
  return row{ height = 64, pad = { 0, 24, 0, 18 }, align = "center", tap = "back",
    icon{ "back", size = 28 },
    text{ label, size = 24 },
  }
end

local function heading(label)
  return row{ height = 48, pad = { 0, 24 }, align = "end", text{ label, font = "ui_bold", size = 26 } }
end

local function show_stats()
  count(0)
  local view = {}
  function view.draw()
    local s = file and data.books[file]
    local all = { ms = 0, pages = 0, books = 0 }
    for _, b in pairs(data.books) do
      all.ms, all.pages, all.books = all.ms + b.ms, all.pages + b.pages, all.books + 1
    end
    local body = column{ gap = 0,
      back_bar("Book"),
      row{ height = 56, pad = { 0, 24 }, align = "center", text{ "Reading statistics", font = "ui_bold", size = 36 } },
      space(12),
    }
    if s then
      body[#body + 1] = heading(s.title)
      body[#body + 1] = line("Time reading", duration(s.ms))
      body[#body + 1] = line("Pages read", tostring(s.pages))
      if s.pages > 0 then
        body[#body + 1] = line("Time a page", string.format("%.1f min", s.ms / s.pages / 60000))
      end
      body[#body + 1] = line("Sittings", tostring(s.sittings))
      if sitting then
        body[#body + 1] = line("This sitting", duration(sitting.ms) .. ", " .. sitting.pages .. " pages")
      end
      body[#body + 1] = space(20)
    end
    body[#body + 1] = heading("Every book")
    body[#body + 1] = line("Time reading", duration(all.ms))
    body[#body + 1] = line("Pages read", tostring(all.pages))
    body[#body + 1] = line("Books", tostring(all.books))
    return body
  end
  function view.handle(a)
    if a.action == "back" or a.tap == "back" then
      inkfall.close()
      return true
    end
    return false
  end
  inkfall.show(view)
end

P.menu = { { label = "Reading statistics", icon = "compass", run = show_stats } }

-- Its settings: whether to show this sitting on the page.
function P.on_settings()
  local view = {}
  function view.draw()
    local on = data.show_on_page
    return column{
      back_bar("Settings"),
      row{ height = 56, pad = { 0, 24 }, align = "center", text{ "Reading statistics", font = "ui_bold", size = 36 } },
      space(12),
      row{ height = 64, pad = { 0, 24 }, align = "center", gap = 12, tap = "toggle",
        text{ "This sitting at the top of the page", size = 22, grow = 1, wrap = true, max_lines = 2 },
        row{ width = 96, height = 40, radius = 20, border = on and 0 or 2, fill = on and "ink" or nil,
             justify = "center", align = "center",
          text{ on and "On" or "Off", font = "ui_bold", size = 18, color = on and "paper" or "ink" },
        },
      },
    }
  end
  function view.handle(a)
    if a.action == "back" or a.tap == "back" then
      inkfall.close()
    elseif a.action == "select" or a.tap == "toggle" then
      data.show_on_page = not data.show_on_page
      inkfall.save()
    else
      return false
    end
    return true
  end
  inkfall.show(view)
end

return P
