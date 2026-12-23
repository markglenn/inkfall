-- Inkfall's screens. Each takes the app's state for that screen and returns
-- a tree of nodes (see prelude.lua); Rust lays it out and draws it.
--
-- Taps: a node's `tap` is what the app is told when it's tapped:
--   "tab:<library|reading|favorites>", "book:<index>", "nav:settings", "nav:send", "nav:search", "nav:wifi",
-- "sort" and "sort:<order>" (the library),
-- "net:<index>", "forget:<index>" and "scan" (Wi-Fi),
-- "type" (the search field), the keyboard's (crates/core/src/keyboard.rs),
--   "back", "read", "favorite", "set:<setting>:<+1|-1>",
--   "section:<text|controls|plugins>", "plugin:<index>", "plugin_settings:<id>",
--   "item:<menu item>",
--   "chapter:<index>", "page:<+1|-1>", "turn", "image:<+1|-1>";
--   the quick menu: "<brightness|warmth|font_size|typeface>:<+1|-1|step>", "light",
--   "refresh", "settings", "sleep", "close".

local SIDE = 24          -- left and right margin
local VIEWER_BAR = 64    -- the image viewer's top bar (App's VIEWER_BAR)

-- Battery percent and icon, for the top right corner.
local function status(s)
  if not s.battery then
    return false
  end
  return row{ align = "center", gap = 10,
    text{ s.battery .. "%", size = 24 },
    battery{ s.battery, size = 40 },
  }
end

-- The top bar of a screen with somewhere to go back to: "‹ <label>" on
-- the left (tap "back"), the battery on the right.
local function back_bar(s, label)
  return row{ height = 64, pad = { 0, SIDE, 0, 18 }, align = "center", tap = "back",
    icon{ "back", size = 28 },
    text{ label, size = 24 },
    space{ grow = 1 },
    status(s),
  }
end

local function time_left(minutes)
  local h, m = minutes // 60, minutes % 60
  if h == 0 then
    return m .. "m left"
  elseif m == 0 then
    return h .. "h left"
  end
  return h .. "h " .. m .. "m left"
end

-- Library ---------------------------------------------------------------
--
-- The book being read leads, big: its cover, its title in the book face,
-- how far and how long to go. Under it the shelf is a grid of covers, three
-- across; a filter (All, Reading, Favorites) heads it as words, not tabs.

local FILTERS = {
  { id = "library", label = "All" },
  { id = "reading", label = "Reading" },
  { id = "favorites", label = "Favorites" },
}

-- The shelf's orders (app/sort.rs).
local ORDERS = {
  { id = "title", label = "Title" },
  { id = "author", label = "Author" },
  { id = "opened", label = "Opened" },
  { id = "added", label = "Added" },
}

local COVER_W, COVER_H = 120, 180   -- library.rs THUMB_BOX
local CELL_PAD = 5                  -- around each cover
local CELL_H = COVER_H + 2 * CELL_PAD + 10   -- and the progress line under it
local GRID_GAP = 8                  -- between rows of covers

-- A cover, or for a book without one a plain card with its title set in
-- the book face.
local function book_cover(b, w, h)
  if b.has_cover then
    return cover{ book = b.index }
  end
  return column{ width = w, height = h, border = 2, radius = 6, pad = { 0, 10 },
                 justify = "center", align = "center", gap = 8,
    text{ b.title, font = "reader_bold", size = 20, wrap = true, max_lines = 4, align = "center" },
    b.author and text{ b.author, size = 16, color = "gray", wrap = true, max_lines = 2, align = "center" }
      or text{ b.kind == "text" and "Plain text" or "", size = 16, color = "gray", align = "center" },
  }
end

-- "42%  ·  1h 17m left", or the page, or just the percent.
local function how_far(c)
  local parts = { c.percent .. "%" }
  if c.minutes_left then
    parts[2] = time_left(c.minutes_left)
  elseif c.page then
    parts[2] = "page " .. c.page .. " of " .. c.pages
  end
  return table.concat(parts, "  ·  ")
end

-- The book being read, under a small label: cover on the left; to its
-- right the title large in the book face, the author, and at the foot how far.
local function now_reading(c)
  local b = c.book
  return column{ pad = { 20, SIDE, 0, SIDE }, tap = "book:" .. b.index,
    text{ "Continue reading", size = 18, color = "gray" },
    space(10),
    row{ gap = 22,
      book_cover(b, COVER_W, COVER_H),
      column{ grow = 1, height = COVER_H,
        text{ b.title, font = "reader_bold", size = 32, wrap = true, max_lines = 3, leading = 105 },
        b.author and space(12),
        b.author and text{ b.author, size = 20, color = "gray" },
        space{ grow = 1 },
        text{ how_far(c), font = "ui_bold", size = 20 },
        space(10),
        progress{ done = c.percent, total = 100, height = 6 },
      },
    },
  }
end

-- One filter: a word; the current one bold and underlined. Tapping one
-- sends `prefix` (default "tab:") and its id.
local function filter(f, current, prefix)
  local here = f.id == current
  -- As wide as the word in bold, whichever is current, so choosing one
  -- doesn't move the others.
  local width = math.max(ui.measure(f.label, "ui", 22), ui.measure(f.label, "ui_bold", 22))
  return column{ tap = (prefix or "tab:") .. f.id, gap = 6, width = width,
    text{ f.label, size = 22, font = here and "ui_bold" or "ui", color = here and "ink" or "gray" },
    rule{ height = 3, fill = here and "ink" or "paper" },
  }
end

-- A shelf's cover; a line under it shows how far a started book is.
local function shelf_cell(b)
  return column{ width = COVER_W + 2 * CELL_PAD, pad = CELL_PAD, tap = "book:" .. b.index,
    book_cover(b, COVER_W, COVER_H),
    space(6),
    b.percent and b.percent > 0
      and progress{ done = b.percent, total = 100, height = 4 }
      or space(4),
  }
end

local function empty_shelf(s)
  local msg = "No books on the card yet."
  if not s.no_books then
    if s.tab == "reading" then
      msg = "Books you've started will wait here."
    elseif s.tab == "favorites" then
      msg = "Nothing saved as a favorite yet."
    end
  end
  return column{ grow = 1, pad = { 40, SIDE },
    text{ msg, font = "reader_italic", size = 24, color = "gray", wrap = true, align = "center" },
    s.no_books and s.can_send and space(28),
    s.no_books and s.can_send and row{ height = 52, pad = { 0, 24 }, radius = 10, border = 2,
                                       self_align = "center", align = "center", gap = 14, tap = "nav:send",
      icon{ "receive", size = 28 },
      text{ "Send books", size = 24 },
    },
  }
end

-- Covers on a page of the shelf: as many rows of three as fit under the
-- header (and the book being read). The app asks, to turn the pages.
-- (Header 12 + 52; the book being read 20 + label 24 + 10 + cover;
-- the filter row 22 + 32 + 12.)
function screens.library_page_size(s)
  local top = 64 + (s.current and 54 + COVER_H or 0) + 66
  local rows = math.max(1, (ui.height - top + GRID_GAP) // (CELL_H + GRID_GAP))
  return rows * 3
end

-- No cover is selected: they're tapped. The page shown is the one holding
-- `anchor`; Prev/Next and sideways swipes turn it.
function screens.library(s)
  local books, current = s.books, s.current
  -- The tabs; or, while choosing the order, those.
  local filters = { gap = 24, align = "end" }
  for _, f in ipairs(s.sorting and ORDERS or FILTERS) do
    filters[#filters + 1] = s.sorting and filter(f, s.sort, "sort:") or filter(f, s.tab)
  end

  local per_page = screens.library_page_size(s)
  local first = ((s.anchor or 1) - 1) // per_page * per_page + 1
  local last = math.min(first + per_page - 1, #books)

  local shelf
  if #books == 0 then
    shelf = empty_shelf(s)
  else
    shelf = column{ gap = GRID_GAP, pad = { 0, SIDE - CELL_PAD } }
    for r = first, last, 3 do
      local line = { justify = "between" }
      for i = r, math.min(r + 2, last) do
        line[#line + 1] = shelf_cell(books[i])
      end
      -- Keep a short last row on the grid.
      for _ = #line + 1, 3 do
        line[#line + 1] = space(COVER_W + 2 * CELL_PAD)
      end
      shelf[#shelf + 1] = row(line)
    end
  end

  local where = #books > per_page
    and (first .. "–" .. last .. " of " .. #books)
    or (#books == 1 and "1 book" or #books .. " books")

  return column{ pad = { 12, 0, 0, 0 },
    row{ height = 52, pad = { 0, SIDE }, align = "center", gap = 18,
      logo{ size = 52 },
      space{ grow = 1 },
      s.battery and text{ s.battery .. "%", size = 20, color = "gray" },
      s.battery and battery{ s.battery, size = 32 },
      not s.no_books and row{ tap = "nav:search", pad = { 0, 0, 0, 6 }, icon{ "search", size = 28 } },
      s.can_send and row{ tap = "nav:send", pad = { 0, 0, 0, 6 }, icon{ "receive", size = 28 } },
      row{ tap = "nav:settings", pad = { 0, 0, 0, 6 }, icon{ "settings", size = 28 } },
    },
    current and now_reading(current),
    row{ pad = { 22, SIDE, 12, SIDE }, align = "end",
      row(filters),
      space{ grow = 1 },
      #books > 0 and not s.sorting and text{ where, size = 18, color = "gray", pad = { 0, 0, 9, 0 } },
      #books > 1 and row{ tap = "sort", pad = { 6, 0, 5, 12 }, icon{ "sort", size = 24, filled = s.sorting } },
    },
    shelf,
  }
end

-- The keyboard ---------------------------------------------------------------

local KEY_H, KEY_GAP, BOARD_SIDE = 70, 6, 8
local BOARD_PAD = 12   -- above and below the keys
local BOARD_H = 4 * KEY_H + 3 * KEY_GAP + 2 * BOARD_PAD

-- One key, `width` wide.
local function key(content, tap, width, filled)
  return { content = content, tap = tap, width = width, filled = filled }
end

local function word_key(label, tap, width, filled)
  return key(text{ label, font = filled and "ui_bold" or "ui", size = 20, color = filled and "paper" or nil },
             tap, width, filled)
end

-- A line of keys, centred. There's nothing between them to miss: each takes
-- the taps up to halfway to the next, or to the edge of the screen. `above`,
-- `below`: the room it has there.
local function key_line(keys, above, below)
  local total = (#keys - 1) * KEY_GAP
  for _, k in ipairs(keys) do
    total = total + k.width
  end
  local side, half = (ui.width - total) // 2, KEY_GAP // 2
  local line = { height = above + KEY_H + below }
  for i, k in ipairs(keys) do
    local left, right = i == 1 and side or half, i == #keys and ui.width - total - side or half
    line[i] = row{ width = left + k.width + right, height = line.height, pad = { above, right, below, left }, tap = k.tap,
      row{ width = k.width, height = KEY_H, radius = 8, border = not k.filled and 1 or nil,
           fill = k.filled and "ink" or nil, justify = "center", align = "center",
        k.content,
      },
    }
  end
  return row(line)
end

-- The keys of `k` (Keyboard::state), along the bottom of the screen. `done`:
-- the words on the last one.
local function keyboard(k, done)
  local w = (ui.width - 2 * BOARD_SIDE - 9 * KEY_GAP) // 10
  local wide = w + (w + KEY_GAP) // 2
  local half = KEY_GAP // 2
  local lines = { height = BOARD_H }
  for i, chars in ipairs(k.rows) do
    local line = {}
    if i == 3 then
      if k.layer == "letters" then
        line[1] = key(icon{ "shift", size = 28, filled = k.shift == "lock", invert = k.shift ~= nil },
                      "board:shift", wide, k.shift ~= nil)
      elseif k.layer == "symbols" then
        line[1] = word_key("=\\<", "board:more", wide)
      else
        line[1] = word_key("123", "board:symbols", wide)
      end
    end
    for _, c in ipairs(chars) do
      line[#line + 1] = key(text{ c, size = 26 }, "key:" .. c, w)
    end
    if i == 3 then
      line[#line + 1] = key(icon{ "delete", size = 28 }, "board:delete", wide)
    end
    lines[i] = key_line(line, i == 1 and BOARD_PAD or half, half)
  end
  local last = 2 * w + KEY_GAP
  lines[4] = key_line({
    k.layer == "letters" and word_key("123", "board:symbols", wide) or word_key("abc", "board:letters", wide),
    key(text{ ",", size = 26 }, "key:,", w),
    key(text{ "space", size = 18, color = "gray" }, "key: ",
        ui.width - 2 * BOARD_SIDE - wide - 2 * w - last - 4 * KEY_GAP),
    key(text{ ".", size = 26 }, "key:.", w),
    word_key(done or "Done", "board:done", last, true),
  }, half, BOARD_PAD)
  return column(lines)
end

-- What's typed, with a caret after it while `typing`: its end, if it's
-- longer than the field. `hint` shows while there's nothing.
local function field(typed, typing, hint)
  local room = ui.width - 2 * SIDE - 28 - 60   -- less the padding and "Clear"
  local shown = typed
  while ui.measure(shown, "ui", 26) > room do
    local second = utf8.offset(shown, 2)   -- (it returns the end too)
    shown = shown:sub(second)
  end
  -- Spaces at the end are measured, so the caret moves for them too.
  return row{ height = 56, pad = { 0, 14 }, radius = 10, border = 2, align = "center", tap = "type",
    typed ~= "" and text{ shown, size = 26, width = ui.measure(shown, "ui", 26) },
    typing and column{ width = 2, height = 32, fill = "ink" },
    typed == "" and hint and text{ hint, size = 22, color = "gray", pad = { 0, 0, 0, 8 } },
    space{ grow = 1 },
    typed ~= "" and row{ height = 52, align = "center", tap = "board:clear",
      text{ "Clear", size = 18, color = "gray" },
    },
  }
end

-- A line of text for a plugin (inkfall.type).
function screens.typing(s)
  return column{
    back_bar(s, "Cancel"),
    column{ grow = 1, pad = { 12, SIDE }, gap = 14,
      s.title ~= "" and text{ s.title, font = "ui_bold", size = 28, wrap = true, max_lines = 4 },
      field(s.text, true),
    },
    keyboard(s, s.done),
  }
end

-- Wi-Fi ----------------------------------------------------------------------

local NET_H = 72
local WIFI_TOP = 64 + 56 + 48   -- the back bar, the title, what's going on

-- How many networks fit; the app turns the pages.
function screens.wifi_page_size()
  return (ui.height - WIFI_TOP - 60) // NET_H
end

-- How strong: four bars, those it lacks only a line.
local function bars(n)
  local out = { width = 32, height = 24, gap = 3, align = "end" }
  for i = 1, 4 do
    out[i] = column{ width = 5, height = i <= n and 6 * i or 2, fill = "ink" }
  end
  return row(out)
end

local function network_row(n)
  local about = n.joined and "Connected"
    or n.bars == 0 and "Not in range"
    or n.saved and "Saved"
    or n.secure and "Needs a password"
    or "Open: no password"
  return column{ height = NET_H,
    row{ grow = 1, align = "center", gap = 14,
      row{ grow = 1, height = NET_H - 1, align = "center", gap = 14, tap = "net:" .. n.index,
        bars(n.bars),
        column{ grow = 1, gap = 2,
          text{ n.name, font = "ui_bold", size = 22, max_lines = 1 },
          text{ about, size = 18, color = not n.joined and "gray" or nil },
        },
      },
      n.saved and row{ height = 44, pad = { 0, 14 }, radius = 8, border = not n.forget and 2 or nil,
                       fill = n.forget and "ink" or nil, align = "center", tap = "forget:" .. n.index,
        text{ n.forget and "Forget it?" or "Forget", size = 18, color = n.forget and "paper" or nil },
      },
    },
    rule{ fill = "gray" },
  }
end

function screens.wifi(s)
  if s.asking then
    return column{
      back_bar(s, "Networks"),
      column{ grow = 1, pad = { 12, SIDE }, gap = 14,
        text{ "Password for " .. s.asking, font = "ui_bold", size = 28, wrap = true, max_lines = 3 },
        field(s.text, true),
        s.note and text{ s.note, size = 20, wrap = true },
      },
      keyboard(s, "Join"),
    }
  end
  local list = column{ grow = 1, pad = { 0, SIDE } }
  for _, n in ipairs(s.networks) do
    list[#list + 1] = network_row(n)
  end
  local now
  if s.joining then
    now = "Connecting to " .. s.joining .. "…"
  elseif s.looking then
    now = "Looking for networks…"
  elseif s.refused then
    now = "Couldn't connect to " .. s.refused .. ". " .. s.why
  elseif s.count == 0 then
    now = "No networks found."
  elseif s.network then
    now = "Connected to " .. s.network .. "."
  else
    now = "Choose a network to connect to."
  end
  return column{
    back_bar(s, s.back == "send" and "Send books" or "Settings"),
    row{ height = 56, pad = { 0, SIDE }, align = "center",
      text{ "Wi-Fi", font = "ui_bold", size = 36 },
      space{ grow = 1 },
      not s.looking and not s.joining and row{ height = 44, pad = { 0, 14 }, radius = 8, border = 2,
                                               align = "center", gap = 10, tap = "scan",
        icon{ "refresh", size = 24 },
        text{ "Look again", size = 20 },
      },
    },
    row{ height = 48, pad = { 0, SIDE }, align = "center",
      text{ now, size = 20, wrap = true, max_lines = 2, grow = 1 },
    },
    list,
    row{ height = 60, pad = { 0, SIDE }, align = "center",
      s.count > #s.networks and text{ s.first .. "–" .. (s.first + #s.networks - 1) .. " of " .. s.count,
                                      size = 18, color = "gray" },
    },
  }
end

-- Search ---------------------------------------------------------------------

local FOUND_H = 72
local SEARCH_TOP = 64 + 56 + 44   -- the back bar, the field, the count

-- How many books found fit; the app turns the pages.
function screens.search_page_size(s)
  return math.max(1, (ui.height - SEARCH_TOP - (s.typing and BOARD_H or 12)) // FOUND_H)
end

local function found_row(b)
  return column{ height = FOUND_H, tap = "book:" .. b.index,
    column{ grow = 1, justify = "center", gap = 2,
      text{ b.title, font = "ui_bold", size = 22, max_lines = 1 },
      b.author and text{ b.author, size = 18, color = "gray", max_lines = 1 },
    },
    rule{ fill = "gray" },
  }
end

function screens.search(s)
  local list = column{ grow = 1, pad = { 0, SIDE } }
  for _, b in ipairs(s.books) do
    list[#list + 1] = found_row(b)
  end
  local where = " "
  if s.count > #s.books then
    where = s.first .. "–" .. (s.first + #s.books - 1) .. " of " .. s.count
  elseif s.count > 0 then
    where = s.count == 1 and "1 book" or s.count .. " books"
  elseif s.text:find("%S") then
    where = "Nothing found"
  end
  return column{
    back_bar(s, "Library"),
    column{ pad = { 0, SIDE }, field(s.text, s.typing, "Title or author") },
    row{ height = 44, pad = { 0, SIDE }, align = "center",
      text{ where, size = 18, color = "gray" },
    },
    list,
    s.typing and keyboard(s),
  }
end

-- Send books ----------------------------------------------------------------

-- "314 159": easier to carry over to a phone than six in a row.
local function code_text(code)
  return code:sub(1, 3) .. " " .. code:sub(4)
end

-- One step of what to do, numbered.
local function send_step(n, words)
  return row{ gap = 14, align = "center",
    row{ width = 32, height = 32, radius = 16, border = 2, justify = "center", align = "center",
      text{ n, font = "ui_bold", size = 18 },
    },
    text{ words, size = 22, grow = 1 },
  }
end

-- Send books before there's a network to do it on.
local function no_network(s)
  local words, choose = "Looking for a network…", false
  if s.joining then
    words = "Connecting to " .. s.joining .. "…"
  elseif s.refused then
    words, choose = "Couldn't connect to " .. s.refused .. ". " .. s.why, true
  elseif not s.looking then
    words, choose = "The reader needs a Wi-Fi network to receive books.", true
  end
  return column{ grow = 1, justify = "center", pad = { 0, 40 }, gap = 28,
    text{ words, size = 24, wrap = true, align = "center" },
    choose and row{ height = 52, pad = { 0, 24 }, radius = 10, border = 2, self_align = "center",
                    align = "center", gap = 14, tap = "nav:wifi",
      icon{ "wifi", size = 28 },
      text{ "Choose a network", size = 24 },
    },
  }
end

-- Where a browser finds the reader, and the code it asks for. The QR code has
-- the address, not the name: nobody types it, and some phones and networks
-- can't find names. The server is
-- on while this shows.
function screens.send(s)
  local body
  if s.looking ~= nil and not s.network then
    body = no_network(s)
  elseif s.address then
    body = column{ grow = 1, pad = { 8, SIDE, 0, SIDE },
      send_step(1, "Scan this, or browse to the address"),
      space(24),
      qr{ "http://" .. s.address, size = 232, self_align = "center" },
      space(22),
      text{ s.name or s.address, font = "ui_bold", size = 28, align = "center" },
      s.name and space(4),
      s.name and text{ "or " .. s.address, size = 20, color = "gray", align = "center" },
      space(s.name and 22 or 32),
      send_step(2, "Enter this code"),
      space(12),
      text{ code_text(s.code), font = "ui_bold", size = 40, align = "center" },
      space(28),
      send_step(3, "Choose the books to send"),
      space{ grow = 1 },
      rule{},
      space(14),
      text{ s.received == 0 and "Nothing received yet."
              or s.received == 1 and "Received “" .. s.last .. "”"
              or s.received .. " books received, last “" .. s.last .. "”",
            size = 20, max_lines = 1 },
      space(6),
      text{ "Your phone or computer must be on " .. (s.network and "“" .. s.network .. "”" or "the same network")
              .. ". Leaving this screen stops it.",
            size = 18, color = "gray", wrap = true },
      space(18),
    }
  else
    body = column{ grow = 1, justify = "center", pad = { 0, 40 },
      text{ s.error and "Can't receive books: " .. s.error or "Starting…", size = 24, wrap = true, align = "center" },
    }
  end
  return column{
    back_bar(s, "Library"),
    row{ height = 56, pad = { 0, SIDE }, align = "center",
      text{ "Send books", font = "ui_bold", size = 36 },
    },
    body,
  }
end

-- Book detail --------------------------------------------------------------

local function chapters_text(n)
  if n == 0 then
    return "No table of contents"
  elseif n == 1 then
    return "1 chapter"
  end
  return n .. " chapters"
end

-- Under the author: how far, as in "42%  •  161 of 384 pages", with a bar;
-- or, before the first page, the book's size.
local function reading_info(s)
  local b, p = s.book, s.progress
  local line
  if b.problem then
    line = b.problem
  elseif p and p.page then
    line = p.percent .. "%  •  " .. p.page .. " of " .. p.pages .. " pages"
  elseif p then
    line = p.percent .. "%  •  " .. chapters_text(b.chapters)
  elseif s.total_pages then
    line = s.total_pages .. " pages  •  " .. chapters_text(b.chapters)
  else
    line = chapters_text(b.chapters)
  end
  local info = column{ align = "center",
    text{ line, size = 22, align = "center", pad = { 0, SIDE } },
  }
  if p and not b.problem then
    info[#info + 1] = space(8)
    info[#info + 1] = progress{ done = p.percent, total = 100, height = 8, width = 312 }
  end
  return info
end

-- A full-width button with an icon. The one with the focus (what Power
-- does) is filled; the other is outlined.
local function button(label, glyph, filled_icon, focused, tap)
  local color = focused and "paper" or "ink"
  return row{ height = 52, pad = { 0, SIDE },
    row{ grow = 1, radius = 10, tap = tap, justify = "center", align = "center", gap = 14,
         fill = focused and "ink" or nil, border = focused and 0 or 2,
      icon{ glyph, size = 28, filled = filled_icon, invert = focused },
      text{ label, font = focused and "ui_bold" or "ui", size = 24, color = color },
    },
  }
end

function screens.detail(s)
  local b = s.book
  local centred = function(words, t)
    t[1] = words
    t.wrap, t.align, t.pad = true, "center", { 0, SIDE }
    return text(t)
  end
  local can_read = not b.problem
  local fav_focus = s.focus == "favorite" or not can_read
  return column{
    row{ height = 64, pad = { 0, SIDE, 0, 18 }, align = "center", tap = "back",
      icon{ "back", size = 28 },
      text{ "Library", size = 24 },
      space{ grow = 1 },
      status(s),
    },
    space(4),
    cover{ book = b.index, size = "large", label = "No cover", self_align = "center" },
    space(18),
    centred(b.title, { font = "ui_bold", size = 32, max_lines = 2 }),
    b.author and space(2),
    b.author and centred(b.author, { size = 22, max_lines = 1 }),
    space(12),
    reading_info(s),
    space(18),
    can_read and button(s.progress and "Continue Reading" or "Start Reading", "book", false, not fav_focus, "read"),
    can_read and space(12),
    button(b.favorite and "Remove from Favorites" or "Add to Favorites", "bookmark", b.favorite, fav_focus, "favorite"),
    space(16),
    b.description and centred(b.description, { size = 22, max_lines = "fit", grow = 1 })
      or space{ grow = 1 },
    space(16),
  }
end

-- Settings -------------------------------------------------------------------

local SETTING_NAMES = {
  typeface = "Typeface",
  text_darkness = "Text darkness",
  font_size = "Font size",
  margins = "Margins",
  line_spacing = "Line spacing",
  footer = "Footer",
  refresh = "Full refresh",
  images = "Images",
  swap_buttons = "Swap buttons",
  power = "Power button",
  home = "Home button",
  home_hold = "Home held",
  tap_zones = "Tap to turn",
  swipes = "Swipe to turn",
  long_press = "Hold on page",
}

local SECTIONS = {
  { id = "text", label = "Text" },
  { id = "controls", label = "Controls" },
  { id = "plugins", label = "Plugins" },
}

local PLUGIN_STATES = { on = "On", off = "Off", failed = "Stopped", unusable = "Can't run" }

-- A plugin: its name and version, what it is or why it stopped, and a
-- switch (tap: on or off; a stopped one starts again). One with settings
-- of its own has a "›" to them. The focused one is framed.
local function plugin_row(p)
  local about = p.why or (p.builtin and "Built in" or "From the card")
  local on = p.state == "on"
  return row{ height = 84, pad = { 4, 12 },
    row{ grow = 1, border = p.selected and 3 or 0, radius = 12, pad = { 0, 12 }, align = "center", gap = 12,
      column{ grow = 1, gap = 4, tap = "plugin:" .. p.index,
        row{ gap = 8, align = "end",
          text{ p.name, font = "ui_bold", size = 24 },
          p.version and text{ p.version, size = 18 } or false,
        },
        text{ about, size = 18, max_lines = 1 },
      },
      p.has_settings and row{ width = 44, height = 44, justify = "center", align = "center",
                              tap = "plugin_settings:" .. p.id,
        text{ "›", font = "ui_bold", size = 32 },
      } or false,
      row{ width = 96, height = 40, radius = 20, border = on and 0 or 2, fill = on and "ink" or nil,
           justify = "center", align = "center", tap = "plugin:" .. p.index,
        text{ PLUGIN_STATES[p.state] or p.state, font = "ui_bold", size = 18, color = on and "paper" or "ink" },
      },
    },
  }
end

local SAMPLE = "It was larger than she had expected. Not a settlement, but a capital: "
  .. "streets and squares, the broken arches of a bridge, and towers catching "
  .. "the pale light."

-- A round "–" or "+" that steps a setting; dimmed (no frame) at the end.
local function stepper(glyph, key, step, at_end)
  return row{ width = 48, height = 48, radius = 24, border = at_end and 0 or 2,
              justify = "center", align = "center",
              tap = not at_end and ("set:" .. key .. ":" .. step) or nil,
    text{ glyph, font = "ui_bold", size = 28, color = "ink" },
  }
end

-- One setting: its name, then − value +. The focused one is framed. A
-- typeface's name is set in it.
local function setting_row(st)
  return row{ height = 60, pad = { 4, 12 },
    row{ grow = 1, border = st.selected and 3 or 0, radius = 12, pad = { 0, 12 },
         align = "center", gap = 10,
      text{ SETTING_NAMES[st.key] or st.key, size = 24, grow = 1 },
      stepper("–", st.key, "-1", st.first),
      text{ st.value, font = st.key == "typeface" and "reader" or "ui_bold", size = 22, width = 150, align = "center" },
      stepper("+", st.key, "+1", st.last),
    },
  }
end

-- A typeface being made from the font files on the card: its name, how
-- far, and a bar; or why it couldn't be. `small` for quick settings.
local function converting(c, small)
  if c.error then
    return text{ "Couldn't prepare " .. c.error, size = small and 18 or 20, wrap = true, max_lines = 2 }
  end
  return column{ gap = small and 4 or 6,
    row{ align = "center",
      text{ "Preparing " .. c.name .. "…", size = small and 18 or 20, grow = 1 },
      text{ c.percent .. "%", font = "ui_bold", size = small and 18 or 20 },
    },
    progress{ done = c.percent, total = 100, height = small and 4 or 6 },
  }
end

-- Two pages, Text and Controls, under tabs; the focus moves from the last
-- setting of one to the first of the other.
function screens.settings(s)
  local list = { gap = 0 }
  for _, st in ipairs(s.settings) do
    list[#list + 1] = setting_row(st)
  end
  for _, p in ipairs(s.plugins or {}) do
    list[#list + 1] = plugin_row(p)
  end
  local tabs = { height = 44, pad = { 0, SIDE }, gap = 24, align = "end" }
  for _, t in ipairs(SECTIONS) do
    tabs[#tabs + 1] = filter(t, s.section, "section:")
  end
  -- The text page ends with a sample set as the book would be: the
  -- reading font, its size, darkness, margins and line spacing (wrapped,
  -- not justified).
  local foot
  if s.section == "controls" then
    foot = text{ "Holding Power puts the reader to sleep.", size = 20,
                 wrap = true, pad = { 0, SIDE } }
  elseif s.section == "plugins" then
    foot = text{ "Plugins add to the reader. Each is a folder in the plugins folder on the card, "
                 .. "with a plugin.lua in it.", size = 20, wrap = true, pad = { 0, SIDE } }
  else
    foot = text{ SAMPLE, font = "reader", size = s.font_size, leading = s.line_spacing, darkness = s.text_darkness,
                 wrap = true, max_lines = "fit", grow = 1, pad = { 0, s.margin } }
  end
  return column{
    back_bar(s, s.back == "book" and "Book" or "Library"),
    row{ height = 56, pad = { 0, SIDE }, align = "center",
      text{ "Settings", font = "ui_bold", size = 36 },
      space{ grow = 1 },
      s.wifi and row{ height = 44, pad = { 0, 14 }, radius = 8, border = 2, align = "center", gap = 10, tap = "nav:wifi",
        icon{ "wifi", size = 24 },
        text{ s.wifi, size = 20, width = math.min(150, ui.measure(s.wifi, "ui", 20)), max_lines = 1 },
      },
    },
    space(4),
    row(tabs),
    space(6),
    column(list),
    s.section == "text" and s.converting
      and column{ pad = { 8, SIDE, 0, SIDE }, converting(s.converting) } or false,
    space(10),
    rule{ pad = { 0, SIDE } },
    space(16),
    foot,
  }
end

-- Book menu ------------------------------------------------------------------

local MENU_ITEMS = {
  contents = { icon = "contents", label = "Contents" },
  image = { icon = "image", label = "View image" },
  ["goto"] = { icon = "hash", label = "Go to page" },
  bookmarks = { icon = "bookmarks", label = "Bookmarks" },
  bookmark = { icon = "bookmark_add", label = "Bookmark this page" },
  unbookmark = { icon = "bookmark_remove", label = "Remove bookmark" },
  settings = { icon = "text", label = "Text settings" },
  details = { icon = "info", label = "About this book" },
  library = { icon = "library", label = "Library" },
}

-- How far in: "Chapter 3 of 36" and "42%  •  page 161 of 384  •  1h 17m left".
local function where_text(s)
  local parts = { s.percent .. "%" }
  if s.page then
    parts[#parts + 1] = "page " .. s.page .. " of " .. s.pages
  end
  if s.minutes_left then
    parts[#parts + 1] = time_left(s.minutes_left)
  end
  return table.concat(parts, "  •  ")
end

-- One menu item: its icon and name; the focused one is framed.
-- (Compact: up to seven fit under a two-line title.)
local function menu_item(it)
  local m = MENU_ITEMS[it.key] or { icon = it.icon or "book", label = it.label or it.key }
  return row{ height = 58, pad = { 2, 12 },
    row{ grow = 1, border = it.selected and 3 or 0, radius = 12, pad = { 0, 14 },
         align = "center", gap = 16, tap = "item:" .. it.key,
      icon{ m.icon, size = 28 },
      text{ m.label, size = 24, grow = 1 },
    },
  }
end

function screens.menu(s)
  local b = s.book
  local items = { gap = 0 }
  for _, it in ipairs(s.items) do
    items[#items + 1] = menu_item(it)
  end
  local info = column{ pad = { 0, SIDE }, gap = 6,
    text{ b.title, font = "ui_bold", size = 30, wrap = true, max_lines = 2 },
    b.author and text{ b.author, size = 22, max_lines = 1 },
  }
  local here = column{ pad = { 0, SIDE }, gap = 8 }
  if s.chapter then
    local label = s.chapters and s.chapters > 0 and ("Chapter " .. s.chapter_number .. " of " .. s.chapters) or nil
    if label then
      here[#here + 1] = text{ label, size = 20 }
    end
    here[#here + 1] = text{ s.chapter, font = "ui_bold", size = 24, wrap = true, max_lines = 2 }
  end
  here[#here + 1] = text{ where_text(s), size = 22 }
  here[#here + 1] = progress{ done = s.percent, total = 100, height = 8 }
  return column{
    back_bar(s, "Book"),
    space(8),
    info,
    space(20),
    here,
    space(20),
    rule{ pad = { 0, SIDE } },
    space(8),
    column(items),
  }
end

-- Contents -------------------------------------------------------------------

-- A list's pager: "‹  2 of 3  ›", taps "page:-1" and "page:1".
local function pager(s)
  if (s.list_pages or 1) <= 1 then
    return nil
  end
  local first, last = s.list_page == 1, s.list_page == s.list_pages
  return row{ height = 64, pad = { 0, SIDE }, align = "center",
    row{ width = 64, height = 56, justify = "center", align = "center", tap = not first and "page:-1" or nil,
      text{ first and "" or "‹", font = "ui_bold", size = 36 },
    },
    text{ s.list_page .. " of " .. s.list_pages, size = 22, grow = 1, align = "center" },
    row{ width = 64, height = 56, justify = "center", align = "center", tap = not last and "page:1" or nil,
      text{ last and "" or "›", font = "ui_bold", size = 36 },
    },
  }
end

-- One entry: the current chapter has a filled bookmark; the focused entry
-- is framed; its page on the right once page counts are known.
-- Nested entries (sections in a chapter) are indented, a step a level up
-- to three, and a size smaller.
local function contents_entry(e)
  local depth = math.min(e.depth or 0, 3)
  return row{ height = 56, pad = { 2, 12 },
    row{ grow = 1, border = e.selected and 3 or 0, radius = 10, pad = { 0, 12, 0, 12 + depth * 22 },
         align = "center", gap = 10, tap = "chapter:" .. e.index,
      e.current and icon{ "bookmark", size = 24, filled = true } or space(24),
      text{ e.title, font = e.current and "ui_bold" or "ui", size = depth > 0 and 20 or 22, grow = 1, max_lines = 1 },
      e.page and text{ tostring(e.page), size = 20, align = "end", width = 70 } or nil,
    },
  }
end

function screens.contents(s)
  local list = { gap = 0, grow = 1 }
  for _, e in ipairs(s.entries or {}) do
    list[#list + 1] = contents_entry(e)
  end
  return column{
    back_bar(s, "Menu"),
    row{ height = 56, pad = { 0, SIDE }, align = "center",
      text{ "Contents", font = "ui_bold", size = 36 },
    },
    space(6),
    column(list),
    pager(s) or space(16),
  }
end

-- Bookmarks ------------------------------------------------------------------

-- One bookmark: its chapter (once page numbers are known) and the words
-- the page starts with; its page (or percent) on the right, and a button
-- that takes it off.
local function bookmark_entry(e)
  local words = column{ grow = 1, gap = 2,
    e.chapter and text{ e.chapter, font = "ui_bold", size = 18, max_lines = 1 } or nil,
    text{ e.label ~= "" and e.label or "(a page with no text)", size = 20, max_lines = e.chapter and 1 or 2 },
  }
  return row{ height = 70, pad = { 2, 12 }, gap = 4,
    row{ grow = 1, border = e.selected and 3 or 0, radius = 10, pad = { 0, 12 },
         align = "center", gap = 10, tap = "mark:" .. e.index,
      icon{ "bookmark", size = 24, filled = e.current },
      words,
      text{ e.page and tostring(e.page) or (e.percent .. "%"), size = 20, align = "end", width = 64 },
    },
    row{ width = 48, justify = "center", align = "center", tap = "remove:" .. e.index,
      text{ "×", size = 30 },
    },
  }
end

function screens.bookmarks(s)
  local list = { gap = 0, grow = 1 }
  for _, e in ipairs(s.entries or {}) do
    list[#list + 1] = bookmark_entry(e)
  end
  return column{
    back_bar(s, "Menu"),
    row{ height = 56, pad = { 0, SIDE }, align = "center",
      text{ "Bookmarks", font = "ui_bold", size = 36 },
    },
    space(6),
    column(list),
    pager(s) or space(16),
  }
end

-- Go to page -----------------------------------------------------------------

-- One key of the number pad.
local function pad_key(content, tap, filled)
  return row{ grow = 1, height = 62, radius = 12, border = 2, fill = filled and "ink" or nil,
              justify = "center", align = "center", tap = tap,
    content,
  }
end

-- The page chosen (big), what's there, a bar to tap anywhere along, and a
-- number pad. Before page counts are known it works in percent.
function screens.go_to(s)
  local pages = s.unit == "page"
  local shown = (s.typing and s.value == 0) and "" or tostring(s.value)
  local number = row{ height = 72, pad = { 0, SIDE }, align = "end", gap = 12,
    text{ pages and shown or (shown .. "%"), font = "ui_bold", size = 56 },
    pages and text{ "of " .. s.total, size = 26 } or nil,
  }
  local about = column{ pad = { 0, SIDE }, gap = 6 }
  about[#about + 1] = text{ s.chapter or " ", size = 22, max_lines = 1 }
  about[#about + 1] = text{ pages and ("You're on page " .. s.current)
                              or ("You're " .. s.current .. "% in; page numbers are still being counted"),
                            size = 20, wrap = true, max_lines = 2 }
  -- The bar, in stretches: a tap picks the middle of one.
  local bar = row{ height = 48, pad = { 0, SIDE }, align = "center" }
  for k = 0, s.steps - 1 do
    local filled = (k + 0.5) * 1000 / s.steps <= s.fraction
    bar[#bar + 1] = row{ grow = 1, height = 48, align = "center", tap = "seek:" .. k,
      column{ grow = 1, height = filled and 10 or 4, fill = filled and "ink" or "gray" },
    }
  end
  local keys = column{ pad = { 0, SIDE }, gap = 10 }
  for _, r in ipairs({ { "1", "2", "3" }, { "4", "5", "6" }, { "7", "8", "9" } }) do
    local line = row{ gap = 10 }
    for _, d in ipairs(r) do
      line[#line + 1] = pad_key(text{ d, size = 28 }, "digit:" .. d)
    end
    keys[#keys + 1] = line
  end
  keys[#keys + 1] = row{ gap = 10,
    pad_key(icon{ "delete", size = 28 }, "del"),
    pad_key(text{ "0", size = 28 }, "digit:0"),
    pad_key(text{ "Go", font = "ui_bold", size = 26, color = "paper" }, "go", true),
  }
  return column{
    back_bar(s, "Menu"),
    row{ height = 52, pad = { 0, SIDE }, align = "center",
      text{ pages and "Go to page" or "Go to percent", font = "ui_bold", size = 32 },
    },
    number,
    space(4),
    about,
    space(10),
    bar,
    space{ grow = 1 },
    keys,
    space(20),
  }
end

-- Notes ----------------------------------------------------------------------

-- A note over the bottom of the page: tall enough for its length (the
-- longest end in "…"; "Go to note" shows it all). A tap above it closes it.
function screens.note(s)
  local height = s.length < 160 and 250 or s.length < 500 and 400 or 560
  return column{
    space{ grow = 1, tap = "close" },
    column{ height = height, pad = { 0, 10, 10, 10 },
      column{ grow = 1, fill = "paper", border = 2, radius = 14, pad = { 16, 20, 12, 20 }, gap = 10,
        text{ s.text, font = "reader", size = 22, wrap = true, max_lines = "fit", grow = 1 },
        row{ height = 48, gap = 12, justify = "end", align = "center",
          row{ height = 44, pad = { 0, 16 }, radius = 10, border = 2, align = "center", tap = "jump",
            text{ "Go to note", size = 22 },
          },
          row{ height = 44, pad = { 0, 16 }, radius = 10, fill = "ink", align = "center", tap = "close",
            text{ "Close", font = "ui_bold", size = 22, color = "paper" },
          },
        },
      },
    },
  }
end

-- Dictionary -----------------------------------------------------------------

-- What the dictionaries say about a word pressed on the page, on a sheet
-- over the half of the page it isn't on (it shows inverted there). Long
-- entries come in pages; a tap off the sheet closes it.
function screens.define(s)
  local body
  if s.text then
    local head = row{ height = 34, gap = 10, align = "end",
      text{ s.headword, font = "ui_bold", size = 26, grow = 1 },
      text{ s.dictionary, size = 18, color = "gray" },
    }
    body = column{ grow = 1, gap = 8,
      head,
      text{ s.continued and ("…" .. s.text) or s.text, font = "reader", size = 22, wrap = true, max_lines = "fit", grow = 1 },
    }
  else
    local why = s.dictionaries == 0
      and "No dictionaries yet. Put StarDict dictionaries (.ifo, .idx and .dict or .dict.dz files) in the dictionaries folder on the card."
      or ("\u{201c}" .. s.word .. "\u{201d} isn't in the dictionaries.")
    body = column{ grow = 1, gap = 8,
      text{ s.word, font = "ui_bold", size = 26 },
      text{ why, size = 22, wrap = true, max_lines = "fit", grow = 1 },
    }
  end
  local paged, first, last = s.pages > 1, s.page == 1, s.page == s.pages
  local controls = row{ height = 48, gap = 4, align = "center",
    paged and row{ width = 52, height = 44, justify = "center", align = "center", tap = not first and "prev" or nil,
      text{ first and "" or "‹", font = "ui_bold", size = 32 },
    },
    paged and text{ s.page .. " of " .. s.pages, size = 20 },
    paged and row{ width = 52, height = 44, justify = "center", align = "center", tap = not last and "next" or nil,
      text{ last and "" or "›", font = "ui_bold", size = 32 },
    },
    space{ grow = 1 },
    row{ height = 44, pad = { 0, 16 }, radius = 10, fill = "ink", align = "center", tap = "close",
      text{ "Close", font = "ui_bold", size = 22, color = "paper" },
    },
  }
  local height = not s.text and (s.dictionaries == 0 and 260 or 180)
    or s.length < 140 and 260 or s.length < 280 and 380 or 470
  local sheet = column{ height = height, pad = s.top and { 10, 10, 0, 10 } or { 0, 10, 10, 10 },
    column{ grow = 1, fill = "paper", border = 2, radius = 14, pad = { 14, 20, 12, 20 }, gap = 10,
      body,
      controls,
    },
  }
  local rest = space{ grow = 1, tap = "close" }
  if s.top then return column{ sheet, rest } end
  return column{ rest, sheet }
end

-- Quick menu -----------------------------------------------------------------

-- A small square button with an icon or a glyph; no frame at the end of
-- its range.
local function quick_step(content, tap, at_end)
  return row{ width = 52, height = 48, radius = 10, border = at_end and 0 or 2,
              justify = "center", align = "center", tap = not at_end and tap or nil,
    content,
  }
end

-- A level (brightness, warmth) as a bar of steps, each tapped to set it:
-- filled up to the level, solid while the light is on, gray while off.
local function level_bar(key, lv, on)
  local bar = row{ grow = 1, height = 48, align = "center", gap = 3 }
  for k = 1, lv.steps do
    local filled = k <= lv.step
    bar[#bar + 1] = row{ grow = 1, height = 48, align = "center", tap = key .. ":" .. k,
      column{ grow = 1, height = filled and 14 or 4, radius = filled and 3 or 0,
              fill = filled and (on and "ink" or "gray") or "gray" },
    }
  end
  return bar
end

-- One level: its name and value above, then − bar +, framed when focused.
local function level_row(s, key, label, glyph, less, more, sizes)
  local lv, on = s[key], s.light
  return column{ pad = { 2, 12 },
    column{ border = s.focus == key and 3 or 0, radius = 12, pad = { 6, 10, 6, 10 }, gap = 2,
      row{ height = 28, pad = { 0, 4 }, align = "center", gap = 10,
        icon{ glyph, size = 24 },
        text{ label, size = 22, grow = 1 },
        text{ on and lv.value or "Off", font = "ui_bold", size = 22 },
      },
      row{ align = "center", gap = 12,
        quick_step(icon{ less, size = sizes[1] }, key .. ":-1", lv.first),
        level_bar(key, lv, on),
        quick_step(icon{ more, size = sizes[2] }, key .. ":+1", lv.last),
      },
    },
  }
end

-- A square button under the levels: an icon and a word; filled while
-- its thing is on (the light), framed thick when focused.
local function quick_button(s, key, glyph, label, on)
  local focused = s.focus == key
  return column{ grow = 1, height = 84, radius = 12, tap = key,
                 fill = on and "ink" or nil, border = on and 0 or (focused and 3 or 2),
                 justify = "center", align = "center", gap = 6,
    icon{ glyph, size = 28, invert = on },
    text{ label, size = 18, color = on and "paper" or "ink", font = focused and "ui_bold" or "ui" },
  }
end

-- Pulled down from the top over the screen (a swipe down from the top
-- edge): brightness, warmth, the font size and typeface, and buttons for the light, a
-- full refresh, all settings and sleep. The screen below shows through
-- under it; a tap there, a swipe up or Home puts it away.
function screens.quick(s)
  local fs, tf = s.font_size, s.typeface
  local sheet = column{ fill = "paper", pad = { 0, 0, 0, 0 },
    row{ height = 52, pad = { 0, SIDE }, align = "center",
      text{ "Quick settings", font = "ui_bold", size = 26 },
      space{ grow = 1 },
      status(s),
    },
    level_row(s, "brightness", "Brightness", "sun", "sun_dim", "sun", { 20, 28 }),
    level_row(s, "warmth", "Warmth", "flame", "sun", "flame", { 24, 24 }),
    row{ pad = { 2, 12 },
      row{ grow = 1, height = 60, border = s.focus == "font_size" and 3 or 0, radius = 12,
           pad = { 0, 10, 0, 14 }, align = "center", gap = 10,
        icon{ "text", size = 24 },
        text{ "Font size", size = 22, grow = 1 },
        quick_step(text{ "A", size = 18 }, "font_size:-1", fs.first),
        text{ fs.value, font = "ui_bold", size = 22, width = 44, align = "center" },
        quick_step(text{ "A", font = "ui_bold", size = 28 }, "font_size:+1", fs.last),
      },
    },
    -- The typeface's name, set in it.
    row{ pad = { 2, 12 },
      row{ grow = 1, height = 60, border = s.focus == "typeface" and 3 or 0, radius = 12,
           pad = { 0, 10, 0, 14 }, align = "center", gap = 10,
        text{ "Aa", font = "reader", size = 18, width = 24, align = "center" },
        text{ "Typeface", size = 22 },
        quick_step(text{ "‹", font = "ui_bold", size = 28 }, "typeface:-1", tf.first),
        -- The name takes what's left, for long ones ("Atkinson Hyperlegible").
        text{ tf.value, font = "reader", size = 22, grow = 1, align = "center" },
        quick_step(text{ "›", font = "ui_bold", size = 28 }, "typeface:+1", tf.last),
      },
    },
    s.converting and column{ pad = { 2, SIDE, 4, SIDE }, converting(s.converting, true) } or false,
    row{ pad = { 8, SIDE, 0, SIDE }, gap = 12,
      quick_button(s, "light", s.light and "light" or "light_off", s.light and "Light on" or "Light off", s.light),
      quick_button(s, "refresh", "refresh", "Refresh"),
      quick_button(s, "settings", "settings", "Settings"),
      quick_button(s, "sleep", "moon", "Sleep"),
    },
    -- The grabber: a reminder that it slides back up.
    row{ height = 30, justify = "center", align = "center", tap = "close",
      column{ width = 56, height = 5, radius = 3, fill = "ink" },
    },
    rule{ height = 3 },
  }
  return column{
    sheet,
    space{ grow = 1, tap = "close" },
  }
end

-- Image viewer ---------------------------------------------------------------

-- A small outlined button with a word on it.
local function small_button(label, tap)
  return row{ height = 44, pad = { 0, 14 }, radius = 8, border = 2, align = "center", tap = tap,
    text{ label, size = 22 },
  }
end

-- An image from the page, as big as it fits under the bar; "Turn" swaps
-- upright and sideways, "‹ ›" step through the page's images.
function screens.image(s)
  local bar = row{ height = VIEWER_BAR, pad = { 0, SIDE, 0, 18 }, align = "center", gap = 12,
    row{ align = "center", tap = "back", icon{ "back", size = 28 }, text{ "Book", size = 24 } },
    space{ grow = 1 },
  }
  if s.count > 1 then
    bar[#bar + 1] = small_button("‹", "image:-1")
    bar[#bar + 1] = text{ s.index .. " of " .. s.count, size = 22 }
    bar[#bar + 1] = small_button("›", "image:1")
  end
  bar[#bar + 1] = small_button("Turn", "turn")
  local body = column{ grow = 1, justify = "center", align = "center" }
  if s.shown then
    body[1] = cover{ book = 0, size = "full" }
  else
    body[1] = text{ "This image can't be shown.", size = 24 }
  end
  return column{ bar, body }
end

-- Sleep ----------------------------------------------------------------------

-- The cover of the book open or last read, the whole screen. Without one,
-- its title page; without a book, the name.
function screens.sleep(s)
  local b = s.book
  if s.cover then
    return column{ justify = "center", align = "center", cover{ book = b.index, size = "full" } }
  end
  local page = column{ grow = 1, justify = "center", align = "center", pad = { 0, 40 } }
  if b then
    page[#page + 1] = text{ b.title, font = "ui_bold", size = 40, wrap = true, align = "center", max_lines = 4 }
    if b.author then
      page[#page + 1] = space(24)
      page[#page + 1] = text{ b.author, size = 28, wrap = true, align = "center", max_lines = 2 }
    end
  else
    page[#page + 1] = logo{ size = 340 }
  end
  return column{ page,
    row{ height = 80, justify = "center", align = "center", text{ "Sleeping", size = 22 } },
  }
end

-- Reading footers ------------------------------------------------------------

-- Left, middle (centred on the page if it fits) and right, with a bar below.
-- A bookmarked page has a filled bookmark in its top right corner; after
-- following a link, "‹ Back" in the top left goes back. The footer's style
-- (a setting): "minimal" keeps only the right-hand text and the bar, "off"
-- shows nothing.
local function footer(style, left, middle, right, done, total, marked, back)
  local page = column{
    row{ height = 30, pad = { 0, 18, 0, 10 }, align = "center",
      back and row{ align = "center", gap = 2, icon{ "back", size = 20 }, text{ "Back", size = 18 } } or nil,
      space{ grow = 1 },
      marked and icon{ "bookmark", size = 28, filled = true } or nil,
    },
    space{ grow = 1 },
  }
  if style == "off" then
    return page
  end
  if style == "minimal" then
    left, middle = nil, ""
  end
  page[#page + 1] = column{ height = 64, pad = { 10, 28, 0, 28 },
    row{ height = 32, gap = 20,
      left and text{ left, size = 20 },
      text{ middle, size = 20, grow = 1, align = "screen" },
      text{ right, size = 20 },
    },
    progress{ done = done, total = total, height = 6 },
  }
  return page
end

-- EPUB: page within the chapter ("book": within the book), the chapter's
-- name (the book's title before the first), percent and time left.
function screens.epub_footer(s)
  local right = s.percent .. "%"
  if s.minutes_left and s.style ~= "minimal" then
    right = right .. "  •  " .. time_left(s.minutes_left)
  end
  local left
  if s.style == "book" then
    left = s.page and (s.page .. "/" .. s.pages)
  else
    left = s.chapter_page and (s.chapter_page .. "/" .. s.chapter_pages)
  end
  return footer(s.style, left, s.chapter or s.title, right, s.percent, 100, s.bookmarked, s.back)
end

-- Plain text: page of pages, the title, percent.
function screens.text_footer(s)
  return footer(s.style, "Page " .. s.page .. " of " .. s.pages, s.title, s.percent .. "%", s.page, s.pages)
end
