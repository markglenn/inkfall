-- The dictionary: hold a word on the page to see what the StarDict
-- dictionaries on the card say about it, on a sheet over the half of the
-- page it isn't on (the word shows inverted). Long entries come in pages.
--
-- Built in, and written on the plugin API like any plugin: a folder
-- plugins/dictionary/ on the card replaces it. The search itself (finding
-- the word's forms in the dictionaries) is the app's: inkfall.look_up.
--
-- For other plugins: plugins.dictionary.define(word) shows the sheet for a
-- word, and each lookup sends the event "looked_up" with
-- { word =, found =, definition =, book = }.

local P = { name = "Dictionary", version = "1.0", api = 1 }

-- The most text on a page of the sheet, in characters.
local CHARS = 420

local function trim(s)
  return (s:gsub("^%s+", ""):gsub("%s+$", ""))
end

-- The sheet's pages: each entry in parts of up to CHARS characters, split
-- between paragraphs where it can (past the first third), else between
-- words.
local function pages_of(entries)
  local out = {}
  for _, e in ipairs(entries) do
    local rest, continued = e.text, false
    while #rest > 0 do
      local cut
      if (utf8.len(rest) or #rest) <= CHARS then
        cut = #rest
      else
        local limit = (utf8.offset(rest, CHARS + 1) or #rest + 1) - 1
        local head = rest:sub(1, limit)
        local nl = head:match(".*()\n")
        local sp = head:match(".*() ")
        if nl and nl - 1 > limit // 3 then
          cut = nl - 1
        elseif sp and sp > 1 then
          cut = sp - 1
        else
          cut = limit
        end
      end
      out[#out + 1] = { dictionary = e.dictionary, word = e.word, text = trim(rest:sub(1, cut)), continued = continued }
      -- The next page goes on mid-paragraph unless this one ended one.
      continued = rest:sub(cut + 1, cut + 1) ~= "\n"
      rest = rest:sub(cut + 1):gsub("^%s+", "")
    end
  end
  return out
end

-- The sheet for `word`: what the dictionaries said (`entries`), with the
-- word marked where it's drawn (`boxes`, none for a word not on the page).
local function show(word, entries, boxes)
  local pages = pages_of(entries)
  local dictionaries = #inkfall.dictionaries()
  -- The sheet covers about the bottom half: a word there gets it on top.
  local bottom = 0
  for _, b in ipairs(boxes) do
    bottom = math.max(bottom, b.y + b.h)
  end
  local top = bottom > ui.height * 9 // 20
  local index = 1

  local view = { over_page = true }

  function view.draw()
    local s = { word = word, top = top, dictionaries = dictionaries, page = index, pages = #pages }
    local p = pages[index]
    if p then
      s.headword, s.dictionary, s.text, s.continued = p.word, p.dictionary, p.text, p.continued
      s.length = utf8.len(p.text) or #p.text
    end
    local layers = {}
    for _, b in ipairs(boxes) do
      layers[#layers + 1] = column{ at = b, fill = "invert" }
    end
    local sheet = screens.define(s)
    sheet.grow = 1 -- the whole screen, as when it's a screen of its own
    layers[#layers + 1] = sheet
    return column(layers)
  end

  -- Prev and Next turn the sheet's pages; past either end, or anything
  -- else, puts it away. A tap off the sheet's buttons does nothing.
  function view.handle(a)
    local step = 0
    if a.action == "next" then
      step = 1
    elseif a.action == "prev" then
      step = -1
    elseif a.action == "tap" then
      if a.tap == "next" then
        step = 1
      elseif a.tap == "prev" then
        step = -1
      elseif a.tap ~= "close" then
        return false
      end
    end
    local j = index + step
    if step ~= 0 and j >= 1 and j <= #pages then
      index = j
    else
      inkfall.close()
    end
    return true
  end

  inkfall.show(view)
  local first = entries[1]
  local book = inkfall.book()
  inkfall.emit("looked_up", {
    word = word,
    found = first and first.word or nil,
    definition = first and first.text:sub(1, 300) or nil,
    book = book and book.title or nil,
  })
end

-- Show what the dictionaries say about `word`.
function P.define(word)
  show(word, inkfall.look_up(word), {})
end

P.actions = {}

-- A long press on the page: the word there, if it's on a word.
function P.actions.look_up(at)
  local w = inkfall.word_at(at.x, at.y)
  if w then
    show(w.word, inkfall.look_up(w), w.boxes)
  end
  return true
end

return P
