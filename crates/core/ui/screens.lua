-- Inkfall's screens. Each takes the app's state for that screen and returns
-- a tree of nodes (see prelude.lua); Rust lays it out and draws it.
--
-- Taps: a node's `tap` is what the app is told when it's tapped:
--   "tab:<library|reading|favorites>", "book:<index>", "back", "read".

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
  { icon = "settings", label = "Settings" },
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
    items[#items + 1] = column{ grow = 1, align = "center", pad = { 10, 0, 0, 0 },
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

local function info_line(s)
  local b, p = s.book, s.progress
  if b.problem then
    return b.problem
  end
  local chapters
  if b.chapters == 0 then
    chapters = "No table of contents"
  elseif b.chapters == 1 then
    chapters = "1 chapter"
  else
    chapters = b.chapters .. " chapters"
  end
  if p and p.page then
    return p.page .. " of " .. p.pages .. " pages  •  " .. p.percent .. "%"
  elseif p then
    return p.percent .. "% read  •  " .. chapters
  elseif s.total_pages then
    return s.total_pages .. " pages  •  " .. chapters
  end
  return chapters
end

function screens.detail(s)
  local b = s.book
  local centred = function(words, t)
    t[1] = words
    t.wrap, t.align, t.pad = true, "center", { 0, SIDE }
    return text(t)
  end
  return column{
    row{ height = 64, pad = { 0, SIDE, 0, 18 }, align = "center", tap = "back",
      icon{ "back", size = 28 },
      text{ "Library", size = 24 },
      space{ grow = 1 },
      status(s),
    },
    space(6),
    cover{ book = b.index, size = "large", label = "No cover", self_align = "center" },
    space(22),
    centred(b.title, { font = "ui_bold", size = 28, max_lines = 2 }),
    b.author and space(4),
    b.author and centred(b.author, { size = 22, max_lines = 1 }),
    space(10),
    centred(info_line(s), { size = 20, max_lines = 1 }),
    space(18),
    b.description and centred(b.description, { size = 20, max_lines = "fit", grow = 1 })
      or space{ grow = 1 },
    space(12),
    -- The one action on this page: a filled button.
    b.problem and space(60) or row{ height = 60, pad = { 0, SIDE },
      row{ grow = 1, fill = "ink", radius = 12, justify = "center", align = "center", tap = "read",
        text{ s.progress and "Continue Reading" or "Start Reading",
              font = "ui_bold", size = 24, color = "paper" },
      },
    },
    space(36),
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
