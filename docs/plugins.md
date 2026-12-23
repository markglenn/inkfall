# Plugins

Plugins add to Inkfall without replacing it: they hear what the reader does,
add items to the book's menu, show screens of their own, draw on the reading
page and the sleep screen, and keep data on the card. They're Lua 5.5, run in
the same Lua state as the screens (`crates/core/ui/screens.lua`), and are
built from the same nodes.

The dictionary is a plugin (`crates/core/plugins/dictionary/plugin.lua`,
built in): the long press, the sheet, its pages. Only the search is the
app's. It's the model for what a plugin can do; read it first.

Examples on the card (`sdcard/plugins/`):

- `words`: every word looked up, under "Looked-up words" in the book's
  menu; tap one to see it again. Hears the dictionary's `looked_up` event
  and calls `plugins.dictionary.define`.
- `stats`: time and pages read, per book and in all, under "Reading
  statistics" in the book's menu; this sitting at the top of the page if
  turned on in its settings.
- `quote`: a sentence from the page being read, over the sleep screen.

## A plugin

A folder in `plugins/` on the card, with a `plugin.lua` that returns a
table:

```lua
local P = { name = "Word count", version = "1.0", api = 1 }

function P.on_page_turned(p)
  local _, n = inkfall.page_text():gsub("%S+", "")
  data.words = (data.words or 0) + n
  inkfall.save()
end

return P
```

- `api` is the plugin API version it was written for: `1`. A plugin for
  another version is listed in Settings > Plugins as unusable and never
  called (its file still runs once, to say so).
- The folder's name is the plugin's id. A folder named like a built-in
  plugin (`dictionary`) replaces it.
- Plugins load in order: the built-in ones, then the card's by folder name.
  Settings > Plugins lists them in that order and turns each on or off
  (remembered in `.inkfall/plugins`).

## Its environment

Each plugin has its own globals (so two plugins' `count` don't collide),
falling back on the shared ones:

- `inkfall`: the app, below. Each plugin's is its own: what it shows,
  saves and sends is its.
- `data`: a table saved on the card (`.inkfall/plugin.<id>`) when the plugin
  calls `inkfall.save()`, and given back the next time it's loaded. Strings,
  numbers, booleans and tables of them; anything else is left out. Replacing
  it (`data = {}`) is fine.
- `plugins`: every plugin's table, by id: `plugins.dictionary.define(word)`.
- The node constructors (`column`, `row`, `text`, `icon`, `space`, `rule`,
  `progress`, `cover`, `battery`, `logo`, `qr`), `ui` (`ui.width`, `ui.height`,
  `ui.measure`) and `screens` (the built-in screens, as functions of their
  state: the dictionary's sheet is `screens.define`).
- The safe standard libraries: `string`, `table`, `math`, `utf8`,
  `coroutine`, and the base functions (no files, no `os`, no `debug`; `load`
  takes source text only).

## What the app calls

All are optional.

| Field | Called |
|---|---|
| `on_book_opened(book)` | A book opened (or reopened from its detail page). |
| `on_book_closed(book)` | The book left. |
| `on_page_turned(p)` | A page turned: `p` is `inkfall.position()` then, with `forward`. |
| `on_sleep(ev)` | Going to sleep, before the sleep screen is drawn. Save here: the reader may be switched off. |
| `on_wake(ev)` | Woken. |
| `every`, `on_timer()` | Every `every` seconds, at the next idle moment once due. A timer doesn't wake a sleeping reader. |
| `on_settings()` | The plugin's "›" in Settings > Plugins: show its settings with `inkfall.show`. |
| `on_<event>(payload)` | Another plugin sent `<event>` (`inkfall.emit`). |
| `menu` | Items for the book's menu, before Text settings: `{ { label =, icon =, run = function() … end }, … }`, or a function returning that (labels can change). An item that shows nothing goes back to the book. |
| `actions.<name>(arg)` | An action on a reading page, offered to plugins first; return true to take it (then the app doesn't). See below. |
| `page(p)` | A tree drawn over each reading page, after the text and footer. `p` is what the footer shows. |
| `sleep_screen(s)` | A tree drawn over the sleep screen. `s.book` is the book shown (as `inkfall.book()`, without `file`), `s.cover` whether its cover is. |

Events (`book_opened`, `book_closed`, `page_turned`, `wake`) are told a
moment later, when the reader is idle, so a page turn never waits for them;
`time` in what comes with each says when it happened (`ev.time`, `p.time`,
`book.time`). `sleep` is told at once.

### Actions

On a reading page, an action is offered to the plugins that have it in
`actions`, in load order, before the app does it: `next`, `prev`, `select`,
`back`, `menu`, `bookmark`, `look_up` (a long press, with `{x =, y =}`) and
`tap` (with `{x =, y =}`; before links, images and the tap zones). Return
true to take it. The dictionary takes `look_up`; with it off, a long press
does nothing.

## `inkfall`

Questions (they read the app as it is now; while a page is being drawn,
about that page):

| Call | Answer |
|---|---|
| `inkfall.book()` | The book open: `{ index, file, title, author, kind ("epub" or "text"), chapters, description, favorite, percent }`, or nil. |
| `inkfall.books()` | Every book in the library, the same way. |
| `inkfall.position()` | Where the book open is: `{ page, pages, percent, chapter (its title), chapter_number, chapters, chapter_page, chapter_pages, document, documents, minutes_left, title }` (EPUB; plain text: `page`, `pages`, `percent`, `title`). Pages are nil until they're counted. |
| `inkfall.page_text()` | The page's text: each paragraph's part on the page as in the book (hyphenation and line breaks undone), paragraphs on lines of their own. |
| `inkfall.page_words()` | Every word on the page and where it's drawn: `{ { text, x, y, w, h }, … }` (EPUB). A word hyphenated across lines is two. |
| `inkfall.word_at(x, y)` | The word at a point of the page: `{ word, compound, before, after, boxes = { {x, y, w, h}, … } }`, or nil off the text (EPUB). |
| `inkfall.chapter_text()` | The document showing, paragraphs one to a line. |
| `inkfall.document_text(n)` | Document `n` (from 1, reading order) of the book, parsed from the book. Not while drawing. |
| `inkfall.dictionaries()` | The names of the dictionaries on the card. Not while drawing. |
| `inkfall.look_up(word)` | What the dictionaries say: `{ { dictionary, word, text }, … }`. `word` is a string or `word_at`'s answer (then its compound, its dictionary forms and phrases with the words beside it are tried too). Not while drawing. |
| `inkfall.time()` | Milliseconds on the app's clock (since start), or nil. |
| `inkfall.battery()` | Charge in percent, or nil. |
| `inkfall.measure(text, font, size)` | Width in pixels (as `ui.measure`). |

Requests (done once the plugin's function returns):

| Call | Does |
|---|---|
| `inkfall.show(view)` | Show `view`: `{ draw = function() return tree end, handle = function(action) … end, over_page = bool }`. It replaces the plugin's view if one is showing, else goes over the screen showing (on it with `over_page`, else on a screen of its own). |
| `inkfall.close()` | Back from its view. |
| `inkfall.type{ title =, text =, label =, done = function(text) … end }` | Ask for a line of text on the on-screen keyboard, starting from `text` (up to 200 characters). `label` is what its last key says ("Done"). Then `done` is called, back where it was asked: with the text, or nil if the keyboard was left. |
| `inkfall.refresh("fast"/"full")` | Redraw the screen. |
| `inkfall.save()` | Write `data` to the card (at the next idle moment; at once before sleeping). |
| `inkfall.emit(event, payload)` | `on_<event>(payload)` for the other plugins, after this call. |

A view's `handle` gets `{ action = "next"/"prev"/"select"/"back"/"menu"/"bookmark"/"tap", tap =, x =, y = }`
(`tap` is the `tap` of the node tapped). Return true if it took the action:
the view is redrawn. Back on a view that doesn't take it closes it.

## Drawing

Trees are the screens' nodes (`crates/core/src/ui/mod.rs` has the layout
model). Two properties are mostly for plugins:

- `at = {x, y, w, h}` puts a node at that rectangle of the screen, out of
  its parent's flow: marks over words (`inkfall.word_at`'s boxes and
  `inkfall.page_words()` give rectangles in that form).
- `fill = "invert"` swaps ink and paper under the node.

A tree from `page` is laid out on the whole screen, over the page: use
`space{ grow = 1 }` to reach the bottom, `at` for exact places. Keep it
quick: it's drawn for every page, the next one too (ahead of the turn,
with the state then).

## Limits

Plugins aren't protected from each other (they can call each other and the
screens), but reading is protected from them:

- Each call (loading, an event, an action, a menu item, a view's `draw` or
  `handle`) may run 2,000,000 Lua instructions; `page` 300,000. Past that
  it's stopped, and `pcall` doesn't help.
- The scripts together have 2 MiB. A plugin whose call runs out is stopped
  and its memory collected.
- An error in any call stops the plugin. Settings > Plugins says why
  ("Stopped" and the message); a tap there loads it afresh.
- A tree that isn't a tree (an unknown node, a bad property) stops it too.
- Questions that read the card can't be asked while drawing (`page`,
  `sleep_screen`, a view's `draw`, `menu` as a function).
- Time spent inside the app (a dictionary lookup, parsing a document) isn't
  counted against the budget.
