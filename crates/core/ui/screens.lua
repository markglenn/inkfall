-- Inkfall's screens. Each takes the app's state for that screen and returns
-- a tree of nodes (see prelude.lua); Rust lays it out and draws it.
--
-- Taps: a node's `tap` is what the app is told when it's tapped:
--   "tab:<library|reading|favorites>", "book:<index>", "nav:settings",
--   "back", "read", "favorite", "set:<setting>:<+1|-1>".

local SIDE = 24          -- left and right margin
local NAV_H = 104        -- bottom bar
local ROW_H = 112        -- one book in the library list
local LIST_TOP = 134     -- where the list starts (header, tabs and rule above)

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

local TABS = {
  { id = "library", label = "Library" },
  { id = "reading", label = "Reading" },
  { id = "favorites", label = "Favorites" },
}

local NAV = {
  { icon = "book", label = "Library" },
  { icon = "compass", label = "Discover" },
  { icon = "folder", label = "Collections" },
  { icon = "settings", label = "Settings", tap = "nav:settings" },
}

-- The selected tab is white on a black pill.
local function tab(t, current)
  local here = t.id == current
  local label = text{ t.label, size = 24,
    font = here and "ui_bold" or "ui",
    color = here and "paper" or "ink" }
  return row{ grow = 1, justify = "center", align = "center", tap = "tab:" .. t.id,
    here and row{ height = 44, pad = { 0, 18 }, fill = "ink", radius = 12, align = "center", label }
      or label,
  }
end

-- One book: thumbnail; title; author (or the problem) with the percent read;
-- a progress bar. The selected book is framed; others are divided by a rule.
local function book_row(b, selected, divider, pct_col)
  local sub = b.problem or b.author or (b.kind == "text" and "Plain text" or "Unknown author")
  return column{ height = ROW_H, tap = "book:" .. b.index,
    row{ height = ROW_H - 1, pad = { 3, 8, 2, 8 },
      row{ grow = 1, border = selected and 3 or 0, radius = 12, pad = { 5, SIDE, 0, SIDE },
           gap = 18, align = "start",
        cover{ book = b.index, label = b.kind == "text" and "TXT" or "EPUB" },
        column{ grow = 1, pad = { 6, 0, 0, 0 },
          text{ b.title, font = "ui_bold", size = 28, height = 36 },
          row{ height = 34, gap = 12,
            text{ sub, size = 22, grow = 1 },
            text{ b.percent and (b.percent .. "%") or "—", size = 22, width = pct_col, align = "end" },
          },
          row{ gap = 12,
            progress{ done = b.percent or 0, total = 100, height = 8, grow = 1 },
            space(pct_col),
          },
        },
      },
    },
    divider and rule{ pad = { 0, SIDE, 0, 118 } },
  }
end

local function book_list(s)
  local books = s.books
  if #books == 0 then
    local msg = "No books on the SD card."
    if not s.no_books then
      if s.tab == "reading" then
        msg = "Books you've started show here."
      elseif s.tab == "favorites" then
        msg = "No favorites yet."
      end
    end
    return column{ grow = 1, pad = { 24, SIDE }, text{ msg, size = 22 } }
  end

  -- Keep the selection on screen: scroll by whole pages of rows.
  local per_page = (ui.height - NAV_H - LIST_TOP) // ROW_H
  local first = ((s.selected or 1) - 1) // per_page * per_page + 1
  local last = math.min(first + per_page - 1, #books)
  local pct_col = ui.measure("100%", "ui", 22)
  local list = { grow = 1 }
  for i = first, last do
    local selected = i == s.selected
    local next_selected = i + 1 == s.selected
    list[#list + 1] = book_row(books[i], selected, not selected and not next_selected and i < last, pct_col)
  end
  return column(list)
end

-- The bottom bar: Library (where we are), Discover, Collections, Settings.
local function nav()
  local items = { grow = 1 }
  for k, item in ipairs(NAV) do
    local here = k == 1
    items[#items + 1] = column{ grow = 1, align = "center", pad = { 10, 0, 0, 0 }, tap = item.tap,
      icon{ item.icon, size = 40, filled = here },
      space(8),
      text{ item.label, size = 22, font = here and "ui_bold" or "ui" },
    }
  end
  return column{ height = NAV_H, rule{ height = 2 }, row(items) }
end

function screens.library(s)
  local tabs = { height = 44, pad = { 0, SIDE } }
  for _, t in ipairs(TABS) do
    tabs[#tabs + 1] = tab(t, s.tab)
  end
  return column{ pad = { 16, 0, 0, 0 },
    row{ height = 44, pad = { 0, SIDE }, align = "center",
      text{ "Inkfall", font = "ui_bold", size = 40, self_align = "start" },
      space{ grow = 1 },
      status(s),
    },
    space(16),
    row(tabs),
    space(8),
    rule{},
    space(5),
    book_list(s),
    nav(),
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
  font_size = "Font size",
  margins = "Margins",
  line_spacing = "Line spacing",
  refresh = "Full refresh",
}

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

-- One setting: its name, then − value +. The focused one is framed.
local function setting_row(st)
  return row{ height = 76, pad = { 4, 12 },
    row{ grow = 1, border = st.selected and 3 or 0, radius = 12, pad = { 0, 12 },
         align = "center", gap = 10,
      text{ SETTING_NAMES[st.key] or st.key, size = 24, grow = 1 },
      stepper("–", st.key, "-1", st.first),
      text{ st.value, font = "ui_bold", size = 22, width = 150, align = "center" },
      stepper("+", st.key, "+1", st.last),
    },
  }
end

function screens.settings(s)
  local list = { gap = 0 }
  for _, st in ipairs(s.settings) do
    list[#list + 1] = setting_row(st)
  end
  -- The sample is set as the book would be: the reading font, its size,
  -- margins and line spacing (wrapped, not justified).
  return column{
    row{ height = 64, pad = { 0, SIDE, 0, 18 }, align = "center", tap = "back",
      icon{ "back", size = 28 },
      text{ "Library", size = 24 },
      space{ grow = 1 },
      status(s),
    },
    row{ height = 56, pad = { 0, SIDE }, align = "center",
      text{ "Settings", font = "ui_bold", size = 36 },
    },
    space(6),
    column(list),
    space(10),
    rule{ pad = { 0, SIDE } },
    space(16),
    text{ SAMPLE, font = "reader", size = s.font_size, leading = s.line_spacing,
          wrap = true, max_lines = "fit", grow = 1, pad = { 0, s.margin } },
  }
end

-- Sleep ----------------------------------------------------------------------

-- The cover of the book open or last read, the whole screen. Without one,
-- its title page; without a book, the name.
function screens.sleep(s)
  local b = s.book
  if s.cover then
    return column{ cover{ book = b.index, size = "full" } }
  end
  local page = column{ grow = 1, justify = "center", align = "center", pad = { 0, 40 } }
  if b then
    page[#page + 1] = text{ b.title, font = "ui_bold", size = 40, wrap = true, align = "center", max_lines = 4 }
    if b.author then
      page[#page + 1] = space(24)
      page[#page + 1] = text{ b.author, size = 28, wrap = true, align = "center", max_lines = 2 }
    end
  else
    page[#page + 1] = text{ "Inkfall", font = "ui_bold", size = 40 }
  end
  return column{ page,
    row{ height = 80, justify = "center", align = "center", text{ "Sleeping", size = 22 } },
  }
end

-- Reading footers ------------------------------------------------------------

-- Left, middle (centred on the page if it fits) and right, with a bar below.
local function footer(left, middle, right, done, total)
  return column{
    space{ grow = 1 },
    column{ height = 64, pad = { 10, 28, 0, 28 },
      row{ height = 32, gap = 20,
        left and text{ left, size = 20 },
        text{ middle, size = 20, grow = 1, align = "screen" },
        text{ right, size = 20 },
      },
      progress{ done = done, total = total, height = 6 },
    },
  }
end

-- EPUB: page within the chapter, the chapter's name (the book's title before
-- the first), percent and time left.
function screens.epub_footer(s)
  local right = s.percent .. "%"
  if s.minutes_left then
    right = right .. "  •  " .. time_left(s.minutes_left)
  end
  local left = s.chapter_page and (s.chapter_page .. "/" .. s.chapter_pages)
  return footer(left, s.chapter or s.title, right, s.percent, 100)
end

-- Plain text: page of pages, the title, percent.
function screens.text_footer(s)
  return footer("Page " .. s.page .. " of " .. s.pages, s.title, s.percent .. "%", s.page, s.pages)
end
