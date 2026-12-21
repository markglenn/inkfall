-- Word list: the words looked up in the dictionary, newest first, with the
-- book each came from, under "Looked-up words" in the book's menu. Tap one
-- to see its definition again.
--
-- An example plugin: it hears the dictionary's "looked_up" event, keeps
-- the words in its data, and calls the dictionary plugin to show one.

local P = { name = "Word list", version = "1.0", api = 1 }

local MAX = 300   -- words kept, newest
local ROWS = 9    -- words on a page of the list

data.words = data.words or {}   -- { word =, book =, definition = }, oldest first

function P.on_looked_up(w)
  local word = w.found or w.word
  -- The same word again moves to the top.
  for i = #data.words, 1, -1 do
    if data.words[i].word:lower() == word:lower() then
      table.remove(data.words, i)
    end
  end
  local def = w.definition and w.definition:gsub("%s+", " "):sub(1, 160) or nil
  data.words[#data.words + 1] = { word = word, book = w.book, definition = def }
  while #data.words > MAX do
    table.remove(data.words, 1)
  end
  inkfall.save()
end

local function list()
  local page = 1
  local view = {}

  local function pages()
    return math.max(1, (#data.words + ROWS - 1) // ROWS)
  end

  function view.draw()
    page = math.min(page, pages())
    local rows = { gap = 0 }
    local n = #data.words
    for k = 1, ROWS do
      local i = n - ((page - 1) * ROWS + k) + 1
      local w = data.words[i]
      if not w then
        break
      end
      rows[#rows + 1] = column{ height = 72, pad = { 8, 24 }, gap = 4, tap = "word:" .. i,
        text{ w.word, font = "ui_bold", size = 24 },
        text{ w.definition or w.book or "", font = "reader", size = 18, max_lines = 1 },
      }
      rows[#rows + 1] = rule{ pad = { 0, 24 } }
    end
    if n == 0 then
      rows[#rows + 1] = text{ "Words you look up in the dictionary (hold a word on the page) are listed here.",
                              size = 22, wrap = true, pad = { 8, 24 } }
    end
    local paged = pages() > 1
    return column{
      row{ height = 64, pad = { 0, 24, 0, 18 }, align = "center", tap = "back",
        icon{ "back", size = 28 },
        text{ "Book", size = 24 },
      },
      row{ height = 56, pad = { 0, 24 }, align = "center",
        text{ "Looked-up words", font = "ui_bold", size = 36, grow = 1 },
        n > 0 and text{ tostring(n), size = 22 } or false,
      },
      space(8),
      column(rows),
      space{ grow = 1 },
      paged and row{ height = 64, justify = "center", align = "center", gap = 24,
        row{ width = 64, height = 56, justify = "center", align = "center", tap = "page:-1",
          text{ page > 1 and "‹" or "", font = "ui_bold", size = 36 } },
        text{ page .. " of " .. pages(), size = 22 },
        row{ width = 64, height = 56, justify = "center", align = "center", tap = "page:1",
          text{ page < pages() and "›" or "", font = "ui_bold", size = 36 } },
      } or false,
    }
  end

  -- Prev and Next turn the list's pages; Back goes back to the book.
  function view.handle(a)
    if a.action == "back" or a.tap == "back" then
      inkfall.close()
    elseif a.action == "next" or a.tap == "page:1" then
      page = math.min(page + 1, pages())
    elseif a.action == "prev" or a.tap == "page:-1" then
      page = math.max(page - 1, 1)
    elseif a.tap and a.tap:match("^word:") then
      local w = data.words[tonumber(a.tap:sub(6))]
      if w and plugins.dictionary then
        plugins.dictionary.define(w.word)
      end
    else
      return false
    end
    return true
  end

  inkfall.show(view)
end

function P.menu()
  local n = #data.words
  return { { label = n > 0 and ("Looked-up words (" .. n .. ")") or "Looked-up words", icon = "bookmarks", run = list } }
end

return P
