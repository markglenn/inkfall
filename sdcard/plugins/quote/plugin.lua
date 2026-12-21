-- A quote on the sleep screen: a sentence from the page you were reading,
-- over the bottom of the cover, with the book's title.
--
-- An example plugin: it reads the page's text when the reader goes to
-- sleep and draws on the sleep screen.

local P = { name = "Sleep quote", version = "1.0", api = 1 }

local quote, title

-- The sentences of `text` between `lo` and `hi` characters long that
-- start with a capital (or an opening quote and one). Patterns work on
-- bytes: quotes are matched whole, never in a character class, so a
-- sentence never ends inside a character.
local function sentences(text, lo, hi)
  local out = {}
  for found in text:gsub("\n", " "):gmatch("[^%.!?]+[%.!?]+") do
    -- What closed the sentence before goes with it, not this one.
    local s = found
    repeat
      local before = s
      s = s:gsub("^%s+", ""):gsub("^”", ""):gsub("^’", ""):gsub('^"', "")
    until s == before
    if s:find("^“") and not s:find("”") then
      s = s .. "”"
    end
    local n = utf8.len(s)
    if n and n >= lo and n <= hi and (s:find("^%u") or s:find("^“%u")) then
      out[#out + 1] = s
    end
  end
  return out
end

function P.on_sleep()
  quote, title = nil, nil
  local book = inkfall.book()
  local text = book and inkfall.page_text()
  if not text then
    return
  end
  local found = sentences(text, 40, 220)
  if #found == 0 then
    return
  end
  -- A different one each time.
  quote = found[(inkfall.time() or 0) // 1000 % #found + 1]
  title = book.title
end

function P.on_wake()
  quote, title = nil, nil
end

function P.sleep_screen(s)
  if not quote then
    return nil
  end
  return column{
    space{ grow = 1 },
    column{ pad = { 0, 24, 96, 24 },
      column{ fill = "paper", border = 2, radius = 14, pad = { 16, 22 }, gap = 10,
        text{ quote, font = "reader_italic", size = 24, wrap = true, max_lines = 6 },
        text{ "— " .. title, size = 20, align = "end" },
      },
    },
  }
end

return P
