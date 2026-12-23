//! Screens as trees of boxes, text and widgets, laid out and drawn here.
//!
//! The UI scripts (`crates/core/ui/*.lua`, run by [`script`]) build a tree
//! for each screen from the app's state; this module turns it into pixels.
//! The layout model is a small flexbox:
//!
//! - `column` and `row` stack their children along one axis, with `gap`
//!   between them and `pad` inside their edges.
//! - A child's size along that axis is its `width`/`height` if given, else
//!   its natural size; a child with `grow` starts from zero and shares the
//!   room left over, in proportion to `grow`. With no growing child,
//!   `justify` places the children (`start`, `center`, `end`, `between`).
//! - Across the axis, `align` (or the child's `self_align`) places each
//!   child: `stretch` (the default) fills the parent; `start`, `center` and
//!   `end` keep the natural size. A single line of text centred in a row is
//!   centred on its ink (ascent and descent), not its line box.
//! - Centring rounds like `center - size / 2` everywhere.
//!
//! - A node with `at = {x, y, w, h}` is out of the flow: it takes no room
//!   in its parent and is placed at that rectangle of the screen (marks
//!   over words on a page, say). It is drawn in its place among its
//!   siblings, so earlier siblings are under it and later ones over it.
//!
//! Text is one line, ellipsized to fit, unless `wrap` is set; wrapped text
//! stops at `max_lines` (a number, or `"fit"` for as many as fit) and ends
//! the last line with " …" when there is more.

pub mod script;

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

use embedded_graphics::{
    pixelcolor::Gray2,
    prelude::*,
    primitives::{PrimitiveStyle, Rectangle, RoundedRectangle},
    text::Baseline,
};
use lua_nostd::{Table, Value};

use crate::{
    app::Fonts,
    display::{DARK, Framebuffer, INK, LIGHT, PAPER, WIDTH},
    font::{Font, FontStyle},
    icons::{self, Icon},
    image::{Bitmap, Depth, Gray},
    library::{BookInfo, COVER_BOX, THUMB_BOX},
    svg,
    text::Layout,
};

/// What a screen is drawn with: the fonts, and the books (for covers).
pub struct Ctx<'a> {
    pub fonts: &'a Fonts,
    pub books: &'a [BookInfo],
    /// What `cover{size = "full"}` shows: the sleep screen's cover, or the
    /// image viewer's picture.
    pub full_cover: Option<&'a Gray>,
    /// The one large cover loaded (the detail page's), and its book.
    pub large_cover: Option<(usize, &'a Bitmap)>,
    /// How the full cover and pictures are drawn (thumbnails and the large
    /// cover come dithered already).
    pub images: Depth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoverSize {
    /// A library row's thumbnail.
    Thumb,
    /// The detail page's cover.
    Large,
    /// A picture as big as the screen allows: [`Ctx::full_cover`], whatever
    /// `book` says, at its own size (the screen made it to fit).
    Full,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edges {
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Justify {
    Start,
    Center,
    End,
    Between,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    Ink,
    Paper,
    /// 50% checkerboard: the 1-bit stand-in for a light tone.
    Gray,
    /// What's drawn under it, ink and paper swapped (a word marked on the
    /// page).
    Invert,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontId {
    Ui,
    UiBold,
    Reader,
    ReaderBold,
    ReaderItalic,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Start,
    Center,
    End,
    /// Centred on the screen, kept inside the text's own box (a footer's
    /// middle item, balanced between unequal sides).
    Screen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MaxLines {
    All,
    Count(usize),
    /// As many as fit the box's height.
    Fit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    pub text: String,
    pub font: FontId,
    pub size: u16,
    pub color: Gray2,
    pub wrap: bool,
    pub max_lines: MaxLines,
    pub align: TextAlign,
    /// Wrapped lines' spacing in percent of `size`, instead of the font's
    /// own line height.
    pub leading: Option<u16>,
    /// Text darkness (see [`crate::font::darken`]): 0, 1 or 2.
    pub darkness: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Column,
    Row,
    /// Empty room: this many pixels along the parent's axis.
    Space(i32),
    Text(Text),
    Icon { icon: Icon, size: u16, filled: bool, invert: bool },
    Battery { percent: u8, width: u32, invert: bool },
    /// A book's cover at `size`, or a framed `label` without one.
    Cover { book: usize, size: CoverSize, label: String },
    /// A progress bar: dithered track, solid `done` of `total`.
    Progress { done: usize, total: usize },
    /// The Inkfall logo, `height` pixels tall.
    Logo { height: u32 },
    /// A QR code, its squares all the same whole number of pixels.
    Qr { code: Qr, scale: u32 },
}

/// A QR code's squares.
#[derive(Clone, Debug, PartialEq)]
pub struct Qr {
    side: u32,
    /// Row by row; true is ink.
    ink: Vec<bool>,
}

impl Qr {
    /// The largest made: 57 squares a side, up to 213 bytes at the error
    /// correction used (medium).
    const MAX: qrcodegen_no_heap::Version = qrcodegen_no_heap::Version::new(10);

    /// `text` as a code, or `None` if it's too long for one that phones
    /// still read off the screen.
    fn new(text: &str) -> Option<Self> {
        use qrcodegen_no_heap::{QrCode, QrCodeEcc, Version};
        let mut work = alloc::vec![0; Self::MAX.buffer_len()];
        let mut out = work.clone();
        let q = QrCode::encode_text(text, &mut work, &mut out, QrCodeEcc::Medium, Version::MIN, Self::MAX, None, true).ok()?;
        let n = q.size();
        let ink = (0..n * n).map(|i| q.get_module(i % n, i / n)).collect();
        Some(Self { side: n as u32, ink })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub kind: Kind,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub grow: i32,
    pub pad: Edges,
    pub gap: i32,
    pub align: Align,
    pub self_align: Option<Align>,
    pub justify: Justify,
    pub fill: Option<Fill>,
    pub border: u32,
    pub radius: u32,
    /// What a tap on this node means, for the app to act on.
    pub tap: Option<String>,
    /// Out of the flow, at this rectangle of the screen.
    pub at: Option<Rectangle>,
    pub children: Vec<Node>,
    /// Where layout put it.
    pub rect: Rectangle,
}

impl Node {
    pub fn new(kind: Kind) -> Self {
        Node {
            kind,
            width: None,
            height: None,
            grow: 0,
            pad: Edges::default(),
            gap: 0,
            align: Align::Stretch,
            self_align: None,
            justify: Justify::Start,
            fill: None,
            border: 0,
            radius: 0,
            tap: None,
            at: None,
            children: Vec::new(),
            rect: Rectangle::zero(),
        }
    }

    pub fn text(s: impl Into<String>, font: FontId, size: u16) -> Self {
        Node::new(Kind::Text(Text {
            text: s.into(),
            font,
            size,
            color: INK,
            wrap: false,
            max_lines: MaxLines::All,
            align: TextAlign::Start,
            leading: None,
            darkness: 0,
        }))
    }

    /// Lays the tree out in `rect` (the whole screen, usually), from its
    /// top-left corner; a `width` or `height` on the root is kept.
    pub fn layout(&mut self, ctx: &Ctx<'_>, rect: Rectangle) {
        let w = self.width.map_or(rect.size.width, |w| w.max(0) as u32);
        let h = self.height.map_or(rect.size.height, |h| h.max(0) as u32);
        place(self, ctx, Rectangle::new(rect.top_left, Size::new(w, h)));
    }

    pub fn draw(&self, fb: &mut Framebuffer, ctx: &Ctx<'_>) {
        draw(self, fb, ctx);
    }

    /// The `tap` of the innermost node at (`x`, `y`) that has one.
    pub fn hit(&self, x: i32, y: i32) -> Option<&str> {
        if !self.rect.contains(Point::new(x, y)) {
            return None;
        }
        self.children.iter().rev().find_map(|c| c.hit(x, y)).or(self.tap.as_deref())
    }
}

// ---------------------------------------------------------------------------
// From script values

fn kind_name(k: &Kind) -> &'static str {
    match k {
        Kind::Column => "column",
        Kind::Row => "row",
        Kind::Space(_) => "space",
        Kind::Text(_) => "text",
        Kind::Icon { .. } => "icon",
        Kind::Battery { .. } => "battery",
        Kind::Cover { .. } => "cover",
        Kind::Progress { .. } => "progress",
        Kind::Logo { .. } => "logo",
        Kind::Qr { .. } => "qr",
    }
}

const COMMON: &[&str] =
    &["type", "width", "height", "grow", "pad", "gap", "align", "self_align", "justify", "fill", "border", "radius", "tap", "at"];

impl Node {
    /// Builds a tree from what a UI script returned. Errors name the node
    /// (`row > column > text`) and the property.
    pub fn from_value(v: &Value) -> Result<Node, String> {
        let mut path = Vec::new();
        node_from(v, &mut path).map_err(|e| if path.is_empty() { e } else { format!("{}: {e}", path.join(" > ")) })
    }
}

fn describe(v: &Value) -> String {
    match v {
        Value::String(_) => format!("\"{}\"", v.as_str().unwrap_or("?")),
        Value::Integer(i) => i.to_string(),
        Value::Number(n) => format!("{n}"),
        other => String::from(other.ty().name()),
    }
}

fn node_from(v: &Value, path: &mut Vec<&'static str>) -> Result<Node, String> {
    let t = v.as_table().ok_or_else(|| format!("expected a node, got {}", describe(v)))?;
    let ty = t.get("type").and_then(Value::as_str).ok_or("node without a type (use row{}, text{}…)")?;
    let kind = match ty {
        "column" => Kind::Column,
        "row" => Kind::Row,
        "space" => Kind::Space(t.index(1).map(|v| int(v, "size")).transpose()?.unwrap_or(0)),
        "text" => Kind::Text(text_from(t)?),
        "icon" => {
            let name = t.index(1).and_then(Value::as_str).ok_or("icon needs a name")?;
            let icon = icon_named(name).ok_or_else(|| format!("unknown icon \"{name}\""))?;
            Kind::Icon {
                icon,
                size: opt_int(t, "size")?.unwrap_or(24).clamp(1, 255) as u16,
                filled: flag(t, "filled"),
                invert: flag(t, "invert"),
            }
        }
        "battery" => Kind::Battery {
            percent: t.index(1).map(|v| int(v, "percent")).transpose()?.ok_or("battery needs a percent")?.clamp(0, 100) as u8,
            width: opt_int(t, "size")?.unwrap_or(40).clamp(8, 200) as u32,
            invert: flag(t, "invert"),
        },
        "cover" => Kind::Cover {
            book: opt_int(t, "book")?.ok_or("cover needs a book")?.max(0) as usize,
            size: match t.get("size").and_then(Value::as_str) {
                None | Some("thumb") => CoverSize::Thumb,
                Some("large") => CoverSize::Large,
                Some("full") => CoverSize::Full,
                Some(o) => return Err(format!("cover size \"{o}\": use \"thumb\", \"large\" or \"full\"")),
            },
            label: t.get("label").and_then(Value::as_str).unwrap_or("").into(),
        },
        "progress" => Kind::Progress {
            done: opt_int(t, "done")?.unwrap_or(0).max(0) as usize,
            total: opt_int(t, "total")?.unwrap_or(100).max(0) as usize,
        },
        "logo" => Kind::Logo { height: opt_int(t, "size")?.unwrap_or(200).clamp(16, 800) as u32 },
        "qr" => {
            let words = t.index(1).and_then(Value::as_str).ok_or("qr needs words")?;
            let code = Qr::new(words).ok_or("too long for a qr code")?;
            let size = opt_int(t, "size")?.unwrap_or(200).clamp(16, WIDTH as i32) as u32;
            Kind::Qr { scale: (size / code.side).max(1), code }
        }
        other => return Err(format!("unknown node type \"{other}\"")),
    };
    path.push(kind_name(&kind));

    let extra: &[&str] = match kind {
        Kind::Text(_) => &["font", "size", "color", "wrap", "max_lines", "leading", "darkness"],
        Kind::Icon { .. } => &["size", "filled", "invert"],
        Kind::Battery { .. } => &["size", "invert"],
        Kind::Cover { .. } => &["book", "size", "label"],
        Kind::Progress { .. } => &["done", "total"],
        Kind::Logo { .. } | Kind::Qr { .. } => &["size"],
        _ => &[],
    };
    let container = matches!(kind, Kind::Column | Kind::Row);
    for (k, _) in t.pairs() {
        match k {
            Value::String(_) => {
                let k = k.as_str().unwrap_or("");
                if !COMMON.contains(&k) && !extra.contains(&k) {
                    return Err(format!("unknown property \"{k}\""));
                }
            }
            Value::Integer(i) if container || *i == 1 => {}
            other => return Err(format!("unexpected key {}", describe(other))),
        }
    }

    let mut n = Node::new(kind);
    n.width = opt_int(t, "width")?;
    n.height = opt_int(t, "height")?;
    n.grow = opt_int(t, "grow")?.unwrap_or(0).max(0);
    n.pad = match t.get("pad") {
        None => Edges::default(),
        Some(v) => edges(v)?,
    };
    n.gap = opt_int(t, "gap")?.unwrap_or(0);
    if !matches!(n.kind, Kind::Text(_)) {
        n.align = match t.get("align").and_then(Value::as_str) {
            None => Align::Stretch,
            Some(s) => align(s)?,
        };
    }
    n.self_align = t.get("self_align").and_then(Value::as_str).map(align).transpose()?;
    n.justify = match t.get("justify").and_then(Value::as_str) {
        None | Some("start") => Justify::Start,
        Some("center") => Justify::Center,
        Some("end") => Justify::End,
        Some("between") => Justify::Between,
        Some(o) => return Err(format!("justify \"{o}\": use start, center, end or between")),
    };
    n.fill = match t.get("fill").and_then(Value::as_str) {
        None => None,
        Some("ink") => Some(Fill::Ink),
        Some("paper") => Some(Fill::Paper),
        Some("gray") => Some(Fill::Gray),
        Some("invert") => Some(Fill::Invert),
        Some(o) => return Err(format!("fill \"{o}\": use ink, paper, gray or invert")),
    };
    n.at = match t.get("at") {
        None | Some(Value::Nil) => None,
        Some(Value::Table(r)) => {
            let get = |k: &str, i| r.get(k).or_else(|| r.index(i)).map(|v| int(v, "at")).transpose();
            match (get("x", 1)?, get("y", 2)?, get("w", 3)?, get("h", 4)?) {
                (Some(x), Some(y), Some(w), Some(h)) => Some(Rectangle::new(Point::new(x, y), Size::new(w.max(0) as u32, h.max(0) as u32))),
                _ => return Err(String::from("at needs {x, y, w, h}")),
            }
        }
        Some(v) => return Err(format!("at must be {{x, y, w, h}}, got {}", describe(v))),
    };
    n.border = opt_int(t, "border")?.unwrap_or(0).max(0) as u32;
    n.radius = opt_int(t, "radius")?.unwrap_or(0).max(0) as u32;
    n.tap = match t.get("tap") {
        None | Some(Value::Nil) => None,
        Some(v @ Value::String(_)) => Some(v.as_str().ok_or("tap must be UTF-8")?.into()),
        Some(v @ (Value::Integer(_) | Value::Number(_))) => Some(describe(v)),
        Some(v) => return Err(format!("tap must be a string, got {}", describe(v))),
    };
    if container {
        for c in t.array() {
            // `cond and node` leaves false (or nil) when the node is not wanted.
            if matches!(c, Value::Boolean(false) | Value::Nil) {
                continue;
            }
            n.children.push(node_from(c, path)?);
        }
    }
    path.pop();
    Ok(n)
}

/// The icon a script names (`icon{"book"}`).
pub fn icon_named(name: &str) -> Option<Icon> {
    Some(match name {
        "back" => Icon::Back,
        "bookmark" => Icon::Bookmark,
        "book" => Icon::Book,
        "compass" => Icon::Compass,
        "folder" => Icon::Folder,
        "settings" => Icon::Settings,
        "contents" => Icon::Contents,
        "text" => Icon::Text,
        "info" => Icon::Info,
        "library" => Icon::Library,
        "image" => Icon::Image,
        "hash" => Icon::Hash,
        "bookmark_add" => Icon::BookmarkAdd,
        "bookmark_remove" => Icon::BookmarkRemove,
        "bookmarks" => Icon::Bookmarks,
        "delete" => Icon::Delete,
        "sun" => Icon::Sun,
        "sun_dim" => Icon::SunDim,
        "flame" => Icon::Flame,
        "refresh" => Icon::Refresh,
        "moon" => Icon::Moon,
        "light" => Icon::Light,
        "light_off" => Icon::LightOff,
        "receive" => Icon::Receive,
        "search" => Icon::Search,
        "shift" => Icon::Shift,
        "wifi" => Icon::Wifi,
        "sort" => Icon::Sort,
        _ => return None,
    })
}

fn text_from(t: &Table) -> Result<Text, String> {
    let text = match t.index(1) {
        Some(v @ Value::String(_)) => v.as_str().ok_or("text must be UTF-8")?.into(),
        Some(v @ (Value::Integer(_) | Value::Number(_))) => describe(v),
        None | Some(Value::Nil) => String::new(),
        Some(v) => return Err(format!("text needs a string, got {}", describe(v))),
    };
    let font = match t.get("font").and_then(Value::as_str) {
        None | Some("ui") => FontId::Ui,
        Some("ui_bold") => FontId::UiBold,
        Some("reader") => FontId::Reader,
        Some("reader_bold") => FontId::ReaderBold,
        Some("reader_italic") => FontId::ReaderItalic,
        Some("mono") => FontId::Mono,
        Some(o) => return Err(format!("unknown font \"{o}\"")),
    };
    let color = match t.get("color").and_then(Value::as_str) {
        None | Some("ink") => INK,
        Some("paper") => PAPER,
        Some("gray") => crate::display::DARK,
        Some(o) => return Err(format!("text color \"{o}\": use ink, paper or gray")),
    };
    let max_lines = match t.get("max_lines") {
        None => MaxLines::All,
        Some(Value::String(s)) if s == b"fit" => MaxLines::Fit,
        Some(v) => MaxLines::Count(int(v, "max_lines")?.max(0) as usize),
    };
    let align = match t.get("align").and_then(Value::as_str) {
        None | Some("start") => TextAlign::Start,
        Some("center") => TextAlign::Center,
        Some("end") => TextAlign::End,
        Some("screen") => TextAlign::Screen,
        Some(o) => return Err(format!("text align \"{o}\": use start, center, end or screen")),
    };
    Ok(Text {
        text,
        font,
        size: opt_int(t, "size")?.unwrap_or(22).clamp(6, 200) as u16,
        color,
        wrap: flag(t, "wrap"),
        max_lines,
        align,
        leading: opt_int(t, "leading")?.map(|l| l.clamp(50, 400) as u16),
        darkness: opt_int(t, "darkness")?.unwrap_or(0).clamp(0, 2) as u8,
    })
}

fn int(v: &Value, what: &str) -> Result<i32, String> {
    match v.as_number() {
        Some(n) => Ok(n as i32),
        None => Err(format!("{what} must be a number, got {}", describe(v))),
    }
}

fn opt_int(t: &Table, key: &str) -> Result<Option<i32>, String> {
    match t.get(key) {
        None | Some(Value::Nil) => Ok(None),
        Some(v) => int(v, key).map(Some),
    }
}

fn flag(t: &Table, key: &str) -> bool {
    t.get(key).is_some_and(Value::truthy)
}

/// `pad = 8`, `{vertical, horizontal}` or `{top, right, bottom, left}`.
fn edges(v: &Value) -> Result<Edges, String> {
    if let Some(n) = v.as_number() {
        let n = n as i32;
        return Ok(Edges { top: n, right: n, bottom: n, left: n });
    }
    let t = v.as_table().ok_or_else(|| format!("pad must be a number or a list, got {}", describe(v)))?;
    let n: Vec<i32> = t.array().into_iter().map(|v| int(v, "pad")).collect::<Result<_, _>>()?;
    Ok(match n[..] {
        [v, h] => Edges { top: v, right: h, bottom: v, left: h },
        [t, r, b, l] => Edges { top: t, right: r, bottom: b, left: l },
        _ => return Err("pad takes 1, 2 or 4 numbers".into()),
    })
}

fn align(s: &str) -> Result<Align, String> {
    Ok(match s {
        "start" => Align::Start,
        "center" => Align::Center,
        "end" => Align::End,
        "stretch" => Align::Stretch,
        o => return Err(format!("align \"{o}\": use start, center, end or stretch")),
    })
}

// ---------------------------------------------------------------------------
// Layout

impl Fonts {
    pub(crate) fn by_id(&self, id: FontId) -> &Font {
        match id {
            FontId::Ui => &self.ui,
            FontId::UiBold => &self.ui_bold,
            // Book text: the typeface chosen in the settings.
            FontId::Reader => &self.book().regular,
            FontId::ReaderBold => self.book().bold.as_ref().unwrap_or(&self.book().regular),
            FontId::ReaderItalic => self.book().italic.as_ref().unwrap_or(&self.book().regular),
            FontId::Mono => self.mono.as_ref().unwrap_or(&self.book().regular),
        }
    }
}

impl Text {
    fn style<'f>(&self, fonts: &'f Fonts) -> FontStyle<'f> {
        fonts.by_id(self.font).style(self.size).with_color(self.color).with_darkness(self.darkness)
    }

    fn line_height(&self, fonts: &Fonts) -> i32 {
        match self.leading {
            Some(l) => (self.size as i32 * l as i32 + 50) / 100,
            None => fonts.by_id(self.font).vertical_metrics(self.size).2,
        }
    }

    /// Lines of wrapped text at `width`, as they are drawn.
    fn lines(&self, fonts: &Fonts, width: i32, max: usize) -> Vec<String> {
        let style = self.style(fonts);
        let layout = Layout { width, indent: 0, space: style.measure(" ") };
        let lines = layout.wrap(&self.text, |w| style.measure(w));
        let mut out = Vec::new();
        for (i, ln) in lines.iter().take(max).enumerate() {
            let mut t = String::from(&self.text[ln.range.clone()]);
            if i + 1 == max && lines.len() > max {
                t.push_str(" …");
                t = ellipsize(&t, &style, width);
            }
            out.push(t);
        }
        out
    }
}

fn cover_box(size: CoverSize) -> (u32, u32) {
    match size {
        CoverSize::Thumb => THUMB_BOX,
        CoverSize::Large => COVER_BOX,
        CoverSize::Full => (WIDTH, crate::display::HEIGHT),
    }
}

/// A thumbnail or large cover, dithered already. Not the full cover.
fn cover_bitmap<'a>(ctx: &Ctx<'a>, book: usize, size: CoverSize) -> Option<&'a Bitmap> {
    match size {
        CoverSize::Thumb => ctx.books.get(book)?.thumb.as_ref(),
        CoverSize::Large => ctx.large_cover.filter(|&(b, _)| b == book).map(|(_, c)| c),
        CoverSize::Full => None,
    }
}

/// Natural size, padding included, given `avail` width.
fn measure(n: &Node, ctx: &Ctx<'_>, avail: i32) -> (i32, i32) {
    let avail = n.width.unwrap_or(avail);
    let inner = avail - n.pad.left - n.pad.right;
    let (w, h) = match &n.kind {
        Kind::Column | Kind::Row => {
            let row = n.kind == Kind::Row;
            let (mut main, mut cross) = (0, 0);
            for (i, c) in n.children.iter().filter(|c| c.at.is_none()).enumerate() {
                let (cw, ch) = child_size(c, ctx, inner, row);
                let (m, x) = if row { (cw, ch) } else { (ch, cw) };
                main += m + if i > 0 { n.gap } else { 0 };
                cross = cross.max(x);
            }
            if row { (main, cross) } else { (cross, main) }
        }
        Kind::Space(_) => (0, 0),
        Kind::Text(t) => {
            let lh = t.line_height(ctx.fonts);
            if t.wrap {
                let max = match t.max_lines {
                    MaxLines::Count(m) => m,
                    MaxLines::All | MaxLines::Fit => usize::MAX,
                };
                let lines = t.lines(ctx.fonts, inner, max);
                let w = lines.iter().map(|l| t.style(ctx.fonts).measure(l)).max().unwrap_or(0);
                (w, lines.len() as i32 * lh)
            } else {
                (t.style(ctx.fonts).measure(&t.text), lh)
            }
        }
        Kind::Icon { size, .. } => (*size as i32, *size as i32),
        Kind::Battery { width, .. } => (*width as i32, icons::battery_height(*width) as i32),
        Kind::Cover { size: CoverSize::Full, .. } => {
            // Its own size: placed (centred) by its parent like any node.
            ctx.full_cover.map_or((0, 0), |g| (g.width as i32, g.height as i32))
        }
        Kind::Cover { book, size, .. } => {
            let bx = cover_box(*size);
            let h = cover_bitmap(ctx, *book, *size).map_or(bx.1, |b| b.height);
            (bx.0 as i32, h as i32)
        }
        Kind::Progress { .. } => (0, 8),
        Kind::Logo { height } => (logo_width(*height) as i32, *height as i32),
        Kind::Qr { code, scale } => ((code.side * scale) as i32, (code.side * scale) as i32),
    };
    (
        n.width.unwrap_or(w + n.pad.left + n.pad.right),
        n.height.unwrap_or(h + n.pad.top + n.pad.bottom),
    )
}

/// A child's size inside a parent laid out along `row` (or a column):
/// growing children start at zero along the axis, and a space is only as
/// long as it says, along the axis.
fn child_size(c: &Node, ctx: &Ctx<'_>, avail: i32, row: bool) -> (i32, i32) {
    if let Kind::Space(s) = c.kind {
        let s = if c.grow > 0 { 0 } else { s };
        return if row { (c.width.unwrap_or(s), 0) } else { (0, c.height.unwrap_or(s)) };
    }
    let (w, h) = measure(c, ctx, avail);
    match (c.grow > 0, row) {
        (true, true) => (c.width.unwrap_or(0), h),
        (true, false) => (w, c.height.unwrap_or(0)),
        _ => (w, h),
    }
}

fn place(n: &mut Node, ctx: &Ctx<'_>, rect: Rectangle) {
    n.rect = rect;
    if !matches!(n.kind, Kind::Column | Kind::Row) {
        return;
    }
    // Out of the flow: where they say.
    for c in n.children.iter_mut() {
        if let Some(r) = c.at {
            c.layout(ctx, r);
        }
    }
    let row = n.kind == Kind::Row;
    let (x0, y0) = (rect.top_left.x + n.pad.left, rect.top_left.y + n.pad.top);
    let cw = rect.size.width as i32 - n.pad.left - n.pad.right;
    let ch = rect.size.height as i32 - n.pad.top - n.pad.bottom;
    let (main_len, cross_len) = if row { (cw, ch) } else { (ch, cw) };

    // Sizes along the axis, then the room left for growing children.
    let flow = n.children.iter().filter(|c| c.at.is_none()).count();
    let sizes: Vec<(i32, i32)> = n.children.iter().filter(|c| c.at.is_none()).map(|c| child_size(c, ctx, cw, row)).collect();
    let mut mains: Vec<i32> = sizes.iter().map(|&(w, h)| if row { w } else { h }).collect();
    let gaps = n.gap * (flow as i32 - 1).max(0);
    let left = main_len - mains.iter().sum::<i32>() - gaps;
    let total_grow: i32 = n.children.iter().filter(|c| c.at.is_none()).map(|c| c.grow).sum();
    let (mut pos, mut between) = (0, n.gap);
    if total_grow > 0 && left > 0 {
        let mut given = 0;
        let last = n.children.iter().filter(|c| c.at.is_none()).enumerate().filter(|(_, c)| c.grow > 0).last().map_or(0, |(i, _)| i);
        for (i, c) in n.children.iter().filter(|c| c.at.is_none()).enumerate() {
            if c.grow > 0 {
                let share = if i == last { left - given } else { left * c.grow / total_grow };
                mains[i] += share;
                given += share;
            }
        }
    } else if total_grow == 0 {
        // Centring and end-alignment apply to overflowing children too, so
        // something too wide for its slot spills out evenly on both sides.
        let used = main_len - left;
        match n.justify {
            Justify::Start => {}
            Justify::Center => pos = main_len / 2 - used / 2,
            Justify::End => pos = left,
            Justify::Between if flow > 1 && left > 0 => {
                between = n.gap + left / (flow as i32 - 1);
            }
            Justify::Between => {}
        }
    }

    for (i, c) in n.children.iter_mut().filter(|c| c.at.is_none()).enumerate() {
        let main = mains[i];
        let natural_cross = if row { sizes[i].1 } else { sizes[i].0 };
        let fixed_cross = if row { c.height } else { c.width };
        let how = c.self_align.unwrap_or(n.align);
        let cross = match (fixed_cross, how) {
            (Some(f), _) => f,
            (None, Align::Stretch) => cross_len,
            (None, _) if row => natural_cross,
            (None, _) => natural_cross.min(cross_len),
        };
        let offset = match how {
            Align::Start | Align::Stretch => 0,
            Align::End => cross_len - cross,
            Align::Center => match (&c.kind, row) {
                // On the ink: the baseline sits (ascent + descent) / 2 below the middle.
                (Kind::Text(t), true) if !t.wrap => {
                    let (a, d, _) = ctx.fonts.by_id(t.font).vertical_metrics(t.size);
                    cross_len / 2 + (a + d) / 2 - a
                }
                _ => cross_len / 2 - cross / 2,
            },
        };
        let r = if row {
            Rectangle::new(Point::new(x0 + pos, y0 + offset), Size::new(main.max(0) as u32, cross.max(0) as u32))
        } else {
            Rectangle::new(Point::new(x0 + offset, y0 + pos), Size::new(cross.max(0) as u32, main.max(0) as u32))
        };
        place(c, ctx, r);
        pos += main + between;
    }
}

// ---------------------------------------------------------------------------
// Drawing

fn draw(n: &Node, fb: &mut Framebuffer, ctx: &Ctx<'_>) {
    let r = n.rect;
    let corners = Size::new(n.radius, n.radius);
    match n.fill {
        Some(Fill::Gray) => gray_fill(fb, r),
        Some(Fill::Invert) => fb.invert(r),
        Some(f) => {
            let c = if f == Fill::Ink { INK } else { PAPER };
            let _ = RoundedRectangle::with_equal_corners(r, corners).into_styled(PrimitiveStyle::with_fill(c)).draw(fb);
        }
        None => {}
    }
    if n.border > 0 {
        let _ = RoundedRectangle::with_equal_corners(r, corners)
            .into_styled(PrimitiveStyle::with_stroke(INK, n.border))
            .draw(fb);
    }
    // Leaves draw inside their padding.
    let inner = Rectangle::new(
        r.top_left + Point::new(n.pad.left, n.pad.top),
        Size::new(
            (r.size.width as i32 - n.pad.left - n.pad.right).max(0) as u32,
            (r.size.height as i32 - n.pad.top - n.pad.bottom).max(0) as u32,
        ),
    );
    let at = inner.top_left;
    match &n.kind {
        Kind::Column | Kind::Row | Kind::Space(_) => {}
        Kind::Text(t) => draw_text_node(t, fb, ctx, inner),
        Kind::Icon { icon, size, filled, invert } => icon.draw(fb, ctx.fonts.icons.as_ref(), at, *size, *filled, *invert),
        Kind::Battery { percent, width, invert } => icons::draw_battery(fb, at, *width, *percent, *invert),
        Kind::Cover { size: CoverSize::Full, .. } => {
            // No frame: the picture is all there is.
            if let Some(g) = ctx.full_cover {
                g.dither(ctx.images).draw(fb, at);
            }
        }
        Kind::Cover { book, size, label } => {
            draw_cover(fb, cover_bitmap(ctx, *book, *size), at, cover_box(*size), &ctx.fonts.ui, label);
        }
        Kind::Progress { done, total } => progress_bar(fb, inner, (*done, *total)),
        Kind::Logo { height } => draw_logo(fb, at, *height),
        Kind::Qr { code, scale } => draw_qr(fb, at, code, *scale),
    }
    for c in &n.children {
        draw(c, fb, ctx);
    }
}

fn draw_text_node(t: &Text, fb: &mut Framebuffer, ctx: &Ctx<'_>, r: Rectangle) {
    let style = t.style(ctx.fonts);
    let (left, width) = (r.top_left.x, r.size.width as i32);
    let x_for = |w: i32| match t.align {
        TextAlign::Start => left,
        TextAlign::Center => left + width / 2 - w / 2,
        TextAlign::End => left + width - w,
        TextAlign::Screen => (WIDTH as i32 / 2 - w / 2).clamp(left, (left + width - w).max(left)),
    };
    if t.wrap {
        let lh = t.line_height(ctx.fonts);
        let max = match t.max_lines {
            MaxLines::All => usize::MAX,
            MaxLines::Count(m) => m,
            MaxLines::Fit => (r.size.height as i32 / lh).max(0) as usize,
        };
        for (i, line) in t.lines(ctx.fonts, width, max).iter().enumerate() {
            let y = r.top_left.y + i as i32 * lh;
            draw_text(fb, line, Point::new(x_for(style.measure(line)), y), style, Baseline::Top);
        }
    } else {
        let s = ellipsize(&t.text, &style, width);
        draw_text(fb, &s, Point::new(x_for(style.measure(&s)), r.top_left.y), style, Baseline::Top);
    }
}

pub(crate) fn draw_text(fb: &mut Framebuffer, s: &str, at: Point, style: FontStyle<'_>, baseline: Baseline) {
    style.draw_fast(fb, s, at, baseline);
}

/// The logo's width at `height`, from its aspect ratio.
fn logo_width(height: u32) -> u32 {
    let (w, h) = svg::size(svg::LOGO).unwrap_or((1, 1));
    (height * w).div_ceil(h)
}

/// The logo at `at`, `height` tall, in the four ink levels: black with gray
/// edges, like the text, and clear where it has no ink.
fn draw_logo(fb: &mut Framebuffer, at: Point, height: u32) {
    let Some(g) = svg::render(svg::LOGO, logo_width(height), height) else { return };
    let pixels = g.pixels.iter().enumerate().filter_map(|(i, &v)| {
        let level = match v {
            0..96 => INK,
            96..160 => DARK,
            160..224 => LIGHT,
            _ => return None,
        };
        let (x, y) = ((i as u32 % g.width) as i32, (i as u32 / g.width) as i32);
        Some(Pixel(at + Point::new(x, y), level))
    });
    let _ = fb.draw_iter(pixels);
}

fn draw_qr(fb: &mut Framebuffer, at: Point, code: &Qr, scale: u32) {
    for (i, _) in code.ink.iter().enumerate().filter(|(_, ink)| **ink) {
        let (x, y) = (i as u32 % code.side, i as u32 / code.side);
        let r = Rectangle::new(at + Point::new((x * scale) as i32, (y * scale) as i32), Size::new(scale, scale));
        let _ = fb.fill_solid(&r, INK);
    }
}

/// A dithered cover centred in `bx` at `at`, or a framed placeholder with `label`.
fn draw_cover(fb: &mut Framebuffer, cover: Option<&Bitmap>, at: Point, bx: (u32, u32), font: &Font, label: &str) {
    match cover {
        Some(g) => {
            let off = Point::new((bx.0 - g.width) as i32 / 2, 0);
            g.draw(fb, at + off);
            let _ = Rectangle::new(at + off, Size::new(g.width, g.height))
                .into_styled(PrimitiveStyle::with_stroke(INK, 1))
                .draw(fb);
        }
        None => {
            let r = Rectangle::new(at, Size::new(bx.0, bx.1));
            let _ = RoundedRectangle::with_equal_corners(r, Size::new(6, 6))
                .into_styled(PrimitiveStyle::with_stroke(INK, 2))
                .draw(fb);
            let st = font.style(if bx.0 < 100 { 16 } else { 22 });
            let w = st.measure(label);
            draw_text(fb, label, at + Point::new((bx.0 as i32 - w) / 2, bx.1 as i32 / 2), st, Baseline::Middle);
        }
    }
}

/// 50% gray by checkerboard dither: the 1-bit panel's stand-in for a light tone.
fn gray_fill(fb: &mut Framebuffer, r: Rectangle) {
    let _ = fb.draw_iter(r.points().filter(|p| (p.x + p.y) % 2 == 0).map(|p| Pixel(p, INK)));
}

/// Dithered track with a solid fill for `done` of `total`.
fn progress_bar(fb: &mut Framebuffer, r: Rectangle, (done, total): (usize, usize)) {
    gray_fill(fb, r);
    let w = (r.size.width as usize * done.min(total) / total.max(1)) as u32;
    let _ = Rectangle::new(r.top_left, Size::new(w, r.size.height))
        .into_styled(PrimitiveStyle::with_fill(INK))
        .draw(fb);
}

/// Shorten `s` with an ellipsis so it fits in `max` pixels.
pub(crate) fn ellipsize(s: &str, style: &FontStyle<'_>, max: i32) -> String {
    if style.measure(s) <= max {
        return String::from(s);
    }
    let ell = style.measure("…");
    let mut end = 0;
    for (i, c) in s.char_indices() {
        if style.measure(&s[..i + c.len_utf8()]) + ell > max {
            break;
        }
        end = i + c.len_utf8();
    }
    format!("{}…", s[..end].trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::font::tests::TEST_FONT;
    use alloc::rc::Rc;
    use script::{Origin, Ui};

    fn fonts() -> Rc<Fonts> {
        let f = || Font::from_bytes(TEST_FONT).unwrap();
        Rc::new(Fonts::new(f(), f(), crate::app::BookFaces::regular(f())))
    }

    /// Lays out what `screens.t(s)` returns for a script, on a 480x800 screen.
    fn tree(src: &str) -> Result<Node, String> {
        let fonts = fonts();
        let mut ui = Ui::load(fonts.clone(), src, "test.lua", Origin::Dev)?;
        let mut n = ui.build("t", Table::new())?;
        n.layout(&Ctx { fonts: &fonts, books: &[], full_cover: None, large_cover: None, images: Depth::Bw }, Rectangle::new(Point::zero(), Size::new(480, 800)));
        Ok(n)
    }

    fn rect(n: &Node) -> (i32, i32, u32, u32) {
        (n.rect.top_left.x, n.rect.top_left.y, n.rect.size.width, n.rect.size.height)
    }

    #[test]
    fn growing_children_share_what_is_left() {
        let n = tree(
            "function screens.t() return row{ height = 10, pad = {0, 20}, gap = 10,
               space(40), space{ grow = 1 }, space{ grow = 2 } } end",
        )
        .unwrap();
        // 440 inside the padding, 40 fixed, two gaps: 380 left, split 1:2.
        let r: Vec<_> = n.children.iter().map(rect).collect();
        assert_eq!(r, [(20, 0, 40, 10), (70, 0, 126, 10), (206, 0, 254, 10)]);
    }

    #[test]
    fn centring_rounds_like_old_code_and_spills_evenly() {
        let n = tree("function screens.t() return row{ justify = 'center', space(101), } end").unwrap();
        assert_eq!(n.children[0].rect.top_left.x, 240 - 101 / 2);
        let n = tree("function screens.t() return row{ width = 100, justify = 'center', space(110) } end").unwrap();
        assert_eq!(n.children[0].rect.top_left.x, -5, "too wide: 5 px out on each side");
    }

    #[test]
    fn text_centred_in_a_row_sits_on_its_ink() {
        let n = tree("function screens.t() return row{ height = 60, align = 'center', text{'Hi', size = 24} } end").unwrap();
        let (a, d, _) = fonts().ui.vertical_metrics(24);
        // Drawn with its top at y, the baseline is at y + ascent; it should
        // be where Baseline::Middle at the row's middle would put it.
        assert_eq!(n.children[0].rect.top_left.y + a, 30 + (a + d) / 2);
    }

    #[test]
    fn taps_find_the_innermost_node() {
        let n = tree(
            "function screens.t() return column{ tap = 'outer',
               row{ height = 50, tap = 'row', space{ width = 100, tap = 'inner' } } } end",
        )
        .unwrap();
        assert_eq!(n.hit(10, 10), Some("inner"));
        assert_eq!(n.hit(200, 10), Some("row"));
        assert_eq!(n.hit(200, 100), Some("outer"));
        assert_eq!(n.hit(-1, 10), None);
    }

    #[test]
    fn false_and_nil_children_are_left_out() {
        let n = tree("function screens.t() return column{ false and text{'no'}, nil, text{'yes'} } end").unwrap();
        assert_eq!(n.children.len(), 1);
    }

    #[test]
    fn mistakes_name_the_node_and_property() {
        let e = tree("function screens.t() return column{ row{ text{'x', sise = 3} } } end").unwrap_err();
        assert!(e.contains("column > row > text: unknown property \"sise\""), "{e}");
        let e = tree("function screens.t() return column{ { type = 'blob' } } end").unwrap_err();
        assert!(e.contains("unknown node type \"blob\""), "{e}");
        let e = tree("function screens.t() return text{'x', align = 'middle'} end").unwrap_err();
        assert!(e.contains("align \"middle\""), "{e}");
        let e = tree("function screens.x() end").unwrap_err();
        assert!(e.contains("no screen \"t\""), "{e}");
    }

    #[test]
    fn builtin_screens_load() {
        Ui::builtin(fonts()).unwrap();
    }

    fn texts(n: &Node, out: &mut Vec<String>) {
        if let Kind::Text(t) = &n.kind {
            out.push(t.text.clone());
        }
        n.children.iter().for_each(|c| texts(c, out));
    }

    #[test]
    fn builtin_footer_words_the_time_left() {
        let mut ui = Ui::builtin(fonts()).unwrap();
        let mut footer = |minutes: Option<i64>| {
            let mut s = Table::new();
            s.set("title", "Moby Dick").set("chapter", "Loomings").set("percent", 2 as lua_nostd::Integer);
            s.set("chapter_page", 3 as lua_nostd::Integer).set("chapter_pages", 12 as lua_nostd::Integer);
            s.set("minutes_left", minutes.map(|m| m as lua_nostd::Integer));
            let mut out = Vec::new();
            texts(&ui.build("epub_footer", s).unwrap(), &mut out);
            out
        };
        assert_eq!(footer(None), ["3/12", "Loomings", "2%"]);
        assert_eq!(footer(Some(77))[2], "2%  •  1h 17m left");
        assert_eq!(footer(Some(60))[2], "2%  •  1h left");
        assert_eq!(footer(Some(5))[2], "2%  •  5m left");
    }

    #[test]
    fn measure_is_available_to_scripts() {
        let n = tree("function screens.t() return space(ui.measure('Hello', 'ui', 22)) end").unwrap();
        assert_eq!(n.kind, Kind::Space(fonts().ui.measure("Hello", 22)));
    }

    #[test]
    fn qr_codes_keep_whole_squares() {
        let q = Qr::new("http://192.168.1.42").unwrap();
        assert_eq!(q.side, 25, "version 2");
        // A finder pattern in three corners: a 7x7 frame around a 3x3 block.
        let n = q.side as usize;
        for (x0, y0) in [(0, 0), (n - 7, 0), (0, n - 7)] {
            for (x, y) in (0..49).map(|i| (i % 7, i / 7)) {
                let ink = x == 0 || x == 6 || y == 0 || y == 6 || ((2..5).contains(&x) && (2..5).contains(&y));
                assert_eq!(q.ink[(y0 + y) * n + x0 + x], ink);
            }
        }
        assert!(Qr::new(&"x".repeat(213)).is_some() && Qr::new(&"x".repeat(214)).is_none());
    }
}
