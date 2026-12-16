//! SVG to grayscale: enough of SVG 1.1 static drawing for logos, icons,
//! diagrams and the vector covers some EPUBs carry.
//!
//! Supported: `path` (every command, arcs included), `rect` (rounded too),
//! `circle`, `ellipse`, `line`, `polyline`, `polygon`, nested `g` and `svg`;
//! `transform` (all six functions); `viewBox` and `preserveAspectRatio`;
//! fill, stroke (round joins and caps), `fill-rule`, opacity, `display` and
//! `visibility`, set by attributes, `style=""` or a `<style>` sheet with
//! element, `.class` and `#id` selectors; `use` (of any element or a
//! `symbol`, as MathJax writes equations). Gradients are painted flat in the
//! average of their stops. Ignored: `text`, `image`, clipping, masks,
//! patterns, filters and markers.
//!
//! Shapes are flattened to polygons in pixel space and filled one at a time
//! with 4 sub-scanlines a row and exact horizontal coverage, then blended
//! onto white paper. Memory is the output plus one shape's edges.

use alloc::{
    string::{String, ToString},
    vec,
    vec::Vec,
};

use inkfall_epub::xml::{self, Attr, Event};
use libm::{acosf, atan2f, ceilf, cosf, fabsf, floorf, roundf, sinf, sqrtf, tanf};

use crate::image::Gray;

/// The Inkfall logo (the falling quill over the wordmark), black on clear.
pub const LOGO: &[u8] = include_bytes!("../assets/logo.svg");

/// Size used when an SVG gives neither a size nor a viewBox (the CSS default
/// for replaced elements).
const DEFAULT_SIZE: (f32, f32) = (300.0, 150.0);

/// Largest intrinsic dimension we report (as for decoded images).
const MAX_SIZE: f32 = 4096.0;

/// Sub-scanlines per pixel row.
const SUB: usize = 4;

/// Curves are flattened until no point strays more than this (pixels).
const TOLERANCE: f32 = 0.2;

/// True if `bytes` looks like an SVG document: markup with an `<svg` element
/// near the start.
pub fn is_svg(bytes: &[u8]) -> bool {
    let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let start = b.iter().position(|c| !c.is_ascii_whitespace()).unwrap_or(b.len());
    b.get(start) == Some(&b'<') && b[start..].iter().take(4096).collect::<Vec<_>>().windows(4).any(|w| w == [&b'<', &b's', &b'v', &b'g'])
}

/// The intrinsic size in pixels: the root's `width` and `height`, else its
/// viewBox, else 300x150. `None` if it isn't an SVG.
pub fn size(bytes: &[u8]) -> Option<(u32, u32)> {
    let text = text_of(bytes)?;
    let root = Root::find(text)?;
    let (w, h) = root.size();
    // Too big: shrunk to fit, keeping the aspect ratio.
    let k = (MAX_SIZE / w.max(h)).min(1.0);
    Some((roundf(w * k).clamp(1.0, MAX_SIZE) as u32, roundf(h * k).clamp(1.0, MAX_SIZE) as u32))
}

/// Draw the SVG at `w` x `h` pixels on white paper.
pub fn render(bytes: &[u8], w: u32, h: u32) -> Option<Gray> {
    if w == 0 || h == 0 {
        return None;
    }
    let text = text_of(bytes)?;
    let root = Root::find(text)?;
    let base = root.matrix(w as f32, h as f32);
    let mut walk = Walk {
        r: Renderer {
            canvas: Gray::new(w, h, 255),
            sheet: Sheet::parse(text),
            acc: vec![0.0; w as usize + 2],
            delta: vec![0.0; w as usize + 2],
        },
        defs: Defs::collect(text),
        stack: vec![Frame { m: base, style: Style::default(), hidden: false }],
        skip: 0,
        uses: 0,
    };
    for ev in xml::Reader::new(text) {
        match ev {
            Event::Start { name, attrs } => walk.start(name, &attrs),
            Event::End { .. } => walk.end(),
            Event::Text(_) => {}
        }
    }
    Some(walk.r.canvas)
}

/// Most `<use>` elements expanded inside one another (a reference cycle
/// stops here).
const MAX_USE_DEPTH: usize = 8;

/// Elements whose content is never drawn where it stands.
fn never_drawn(name: &str) -> bool {
    matches!(
        name,
        "defs" | "clipPath" | "mask" | "symbol" | "pattern" | "marker" | "linearGradient" | "radialGradient" | "style" | "text" | "metadata" | "title" | "desc" | "filter" | "foreignObject"
    )
}

/// The walk through the document's elements, drawing shapes as they come.
struct Walk {
    r: Renderer,
    defs: Defs,
    /// The transform and style each open element set up, and whether it is
    /// drawn at all. The first is the root's viewport.
    stack: Vec<Frame>,
    /// Depth inside an element whose content is never drawn directly.
    skip: usize,
    /// How many `<use>` elements are being expanded, one inside another.
    uses: usize,
}

impl Walk {
    fn start(&mut self, name: &str, attrs: &[Attr<'_>]) {
        if self.skip > 0 || never_drawn(name) {
            self.skip += 1;
            return;
        }
        let parent = self.stack.last().cloned().unwrap_or(Frame { m: Matrix::IDENTITY, style: Style::default(), hidden: false });
        let mut style = parent.style.inherit();
        self.r.sheet.apply(name, attrs, &mut style);
        let mut m = parent.m;
        if let Some(t) = xml::attr(attrs, "transform") {
            m = m.mul(&parse_transform(t));
        }
        // A nested <svg> maps its own viewBox into its x/y/width/height.
        if name == "svg" && self.stack.len() > 1 {
            let (x, y) = (num_attr(attrs, "x").unwrap_or(0.0), num_attr(attrs, "y").unwrap_or(0.0));
            let inner = Root::from_attrs(attrs);
            let (iw, ih) = (num_attr(attrs, "width").unwrap_or(inner.size().0), num_attr(attrs, "height").unwrap_or(inner.size().1));
            m = m.mul(&Matrix::translate(x, y)).mul(&inner.matrix(iw, ih));
        }
        if name == "use" {
            m = m.mul(&Matrix::translate(num_attr(attrs, "x").unwrap_or(0.0), num_attr(attrs, "y").unwrap_or(0.0)));
        }
        let hidden = parent.hidden || style.display_none;
        if !hidden && style.visible {
            let shape = shape(name, attrs);
            if !shape.is_empty() {
                self.r.paint(&shape, &m, &style);
            }
        }
        self.stack.push(Frame { m, style, hidden });
        if name == "use" && !hidden && self.uses < MAX_USE_DEPTH {
            self.expand_use(attrs);
        }
    }

    fn end(&mut self) {
        if self.skip > 0 {
            self.skip -= 1;
        } else {
            self.stack.pop();
        }
    }

    /// Draw what a `<use>` refers to, inside the `<use>`'s frame (already
    /// pushed). A `<symbol>` maps its viewBox into the use's width and height.
    fn expand_use(&mut self, attrs: &[Attr<'_>]) {
        let Some(id) = href(attrs) else { return };
        let Some(events) = self.defs.get(id) else { return };
        // Taken out while it is replayed, so the walk can borrow itself.
        let events = core::mem::take(events);
        self.uses += 1;
        let skip = core::mem::replace(&mut self.skip, 0);
        for (i, ev) in events.iter().enumerate() {
            match ev {
                Owned::Start(name, owned) => {
                    let a: Vec<Attr<'_>> = owned.iter().map(|(p, l, v)| Attr { prefix: p, local: l, value: v }).collect();
                    if i == 0 && name == "symbol" {
                        self.symbol(&a, attrs);
                    } else {
                        self.start(name, &a);
                    }
                }
                Owned::End => self.end(),
            }
        }
        self.skip = skip;
        self.uses -= 1;
        if let Some(slot) = self.defs.get(id) {
            *slot = events;
        }
    }

    /// Open a `<symbol>` expanded by a `<use>` as a group with its viewBox.
    fn symbol(&mut self, attrs: &[Attr<'_>], use_attrs: &[Attr<'_>]) {
        let parent = self.stack.last().cloned().unwrap_or(Frame { m: Matrix::IDENTITY, style: Style::default(), hidden: false });
        let mut style = parent.style.inherit();
        self.r.sheet.apply("symbol", attrs, &mut style);
        let inner = Root::from_attrs(attrs);
        let w = num_attr(use_attrs, "width").or(inner.view_box.map(|v| v[2])).unwrap_or(DEFAULT_SIZE.0);
        let h = num_attr(use_attrs, "height").or(inner.view_box.map(|v| v[3])).unwrap_or(DEFAULT_SIZE.1);
        let m = parent.m.mul(&inner.matrix(w, h));
        let hidden = parent.hidden || style.display_none;
        self.stack.push(Frame { m, style, hidden });
    }
}

/// The id a `<use>` points to: `href` or `xlink:href`, "#id".
fn href<'a>(attrs: &[Attr<'a>]) -> Option<&'a str> {
    xml::attr(attrs, "href")?.strip_prefix('#')
}

/// An element's events, kept to replay when a `<use>` points to it.
enum Owned {
    Start(String, Vec<(String, String, String)>),
    End,
}

/// The elements `<use>` points to, by id, each as its events (itself and its
/// content). Only referenced ids are kept.
struct Defs(Vec<(String, Vec<Owned>)>);

impl Defs {
    fn collect(text: &str) -> Self {
        let mut wanted: Vec<&str> = Vec::new();
        for ev in xml::Reader::new(text) {
            if let Event::Start { name: "use", attrs } = ev
                && let Some(id) = href(&attrs)
                && !wanted.contains(&id)
            {
                wanted.push(id);
            }
        }
        let mut found: Vec<(String, Vec<Owned>)> = Vec::new();
        if wanted.is_empty() {
            return Self(found);
        }
        // Elements being captured: index into `found`, and depth inside it.
        let mut open: Vec<(usize, usize)> = Vec::new();
        for ev in xml::Reader::new(text) {
            match ev {
                Event::Start { name, attrs } => {
                    if let Some(id) = xml::attr(&attrs, "id")
                        && wanted.contains(&id)
                        && !found.iter().any(|(f, _)| f == id)
                    {
                        found.push((id.to_string(), Vec::new()));
                        open.push((found.len() - 1, 0));
                    }
                    for (i, depth) in &mut open {
                        let owned = attrs.iter().map(|a| (a.prefix.to_string(), a.local.to_string(), a.value.to_string())).collect();
                        found[*i].1.push(Owned::Start(name.to_string(), owned));
                        *depth += 1;
                    }
                }
                Event::End { .. } => {
                    for (i, depth) in &mut open {
                        found[*i].1.push(Owned::End);
                        *depth -= 1;
                    }
                    open.retain(|(_, depth)| *depth > 0);
                }
                Event::Text(_) => {}
            }
        }
        Self(found)
    }

    fn get(&mut self, id: &str) -> Option<&mut Vec<Owned>> {
        self.0.iter_mut().find(|(f, _)| f == id).map(|(_, e)| e)
    }
}

fn text_of(bytes: &[u8]) -> Option<&str> {
    if !is_svg(bytes) {
        return None;
    }
    let b = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    core::str::from_utf8(b).ok()
}

#[derive(Clone)]
struct Frame {
    m: Matrix,
    style: Style,
    hidden: bool,
}

// ---------------------------------------------------------------------------
// The root element: size, viewBox and how one maps onto the other.

struct Root {
    width: Option<f32>,
    height: Option<f32>,
    view_box: Option<[f32; 4]>,
    /// (align x, align y) as 0, 0.5 or 1; `None` for "none" (stretch).
    align: Option<(f32, f32)>,
    slice: bool,
}

impl Root {
    fn find(text: &str) -> Option<Self> {
        xml::Reader::new(text).find_map(|ev| match ev {
            Event::Start { name: "svg", attrs } => Some(Self::from_attrs(&attrs)),
            _ => None,
        })
    }

    fn from_attrs(attrs: &[Attr<'_>]) -> Self {
        let view_box = xml::attr(attrs, "viewBox").and_then(|v| {
            let mut n = Nums::new(v);
            let vb = [n.number()?, n.number()?, n.number()?, n.number()?];
            (vb[2] > 0.0 && vb[3] > 0.0).then_some(vb)
        });
        let par = xml::attr(attrs, "preserveAspectRatio").unwrap_or("xMidYMid meet");
        let mut words = par.split_ascii_whitespace();
        let a = words.next().unwrap_or("xMidYMid");
        let align = if a == "none" {
            None
        } else {
            let pos = |s: &str| match s {
                "Min" => 0.0,
                "Max" => 1.0,
                _ => 0.5,
            };
            Some((pos(a.get(1..4).unwrap_or("Mid")), pos(a.get(5..8).unwrap_or("Mid"))))
        };
        Self {
            width: xml::attr(attrs, "width").and_then(length),
            height: xml::attr(attrs, "height").and_then(length),
            view_box,
            align,
            slice: words.next() == Some("slice"),
        }
    }

    fn size(&self) -> (f32, f32) {
        let vb = self.view_box.map(|v| (v[2], v[3]));
        match (self.width, self.height, vb) {
            (Some(w), Some(h), _) => (w, h),
            (Some(w), None, Some((vw, vh))) => (w, w * vh / vw),
            (None, Some(h), Some((vw, vh))) => (h * vw / vh, h),
            (None, None, Some(v)) => v,
            (w, h, None) => (w.unwrap_or(DEFAULT_SIZE.0), h.unwrap_or(DEFAULT_SIZE.1)),
        }
    }

    /// User space to a `w` x `h` viewport.
    fn matrix(&self, w: f32, h: f32) -> Matrix {
        let Some([vx, vy, vw, vh]) = self.view_box else {
            let (iw, ih) = self.size();
            return Matrix::scale(w / iw, h / ih);
        };
        let (sx, sy) = (w / vw, h / vh);
        match self.align {
            None => Matrix::scale(sx, sy).mul(&Matrix::translate(-vx, -vy)),
            Some((ax, ay)) => {
                let s = if self.slice { sx.max(sy) } else { sx.min(sy) };
                let (tx, ty) = ((w - vw * s) * ax, (h - vh * s) * ay);
                Matrix::translate(tx, ty).mul(&Matrix::scale(s, s)).mul(&Matrix::translate(-vx, -vy))
            }
        }
    }
}

/// A length in pixels: a number with an optional absolute unit. Percentages
/// and font-relative units are not resolved.
fn length(s: &str) -> Option<f32> {
    let s = s.trim();
    let mut n = Nums::new(s);
    let v = n.number()?;
    let unit = s[n.i..].trim();
    let k = match unit {
        "" | "px" => 1.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "em" => 16.0,
        _ => return None,
    };
    (v > 0.0).then_some(v * k)
}

fn num_attr(attrs: &[Attr<'_>], name: &str) -> Option<f32> {
    let v = xml::attr(attrs, name)?;
    Nums::new(v).number()
}

// ---------------------------------------------------------------------------
// Affine transforms.

/// `[a c e; b d f; 0 0 1]`, as SVG writes `matrix(a b c d e f)`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Matrix([f32; 6]);

impl Matrix {
    const IDENTITY: Self = Self([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    fn translate(x: f32, y: f32) -> Self {
        Self([1.0, 0.0, 0.0, 1.0, x, y])
    }

    fn scale(x: f32, y: f32) -> Self {
        Self([x, 0.0, 0.0, y, 0.0, 0.0])
    }

    /// `self` after `o`: points go through `o` first.
    fn mul(&self, o: &Self) -> Self {
        let [a, b, c, d, e, f] = self.0;
        let [a2, b2, c2, d2, e2, f2] = o.0;
        Self([a * a2 + c * b2, b * a2 + d * b2, a * c2 + c * d2, b * c2 + d * d2, a * e2 + c * f2 + e, b * e2 + d * f2 + f])
    }

    fn apply(&self, (x, y): (f32, f32)) -> (f32, f32) {
        let [a, b, c, d, e, f] = self.0;
        (a * x + c * y + e, b * x + d * y + f)
    }

    /// How much lengths grow, on average (for stroke widths and tolerances).
    fn scale_factor(&self) -> f32 {
        let [a, b, c, d, ..] = self.0;
        sqrtf(fabsf(a * d - b * c))
    }
}

fn parse_transform(s: &str) -> Matrix {
    let mut m = Matrix::IDENTITY;
    let mut rest = s;
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        let Some(close) = rest[open..].find(')') else { break };
        let mut n = Nums::new(&rest[open + 1..open + close]);
        let mut args = [0.0f32; 6];
        let mut count = 0;
        while count < 6
            && let Some(v) = n.number()
        {
            args[count] = v;
            count += 1;
        }
        let t = match (name, count) {
            ("matrix", 6) => Matrix(args),
            ("translate", 1) => Matrix::translate(args[0], 0.0),
            ("translate", 2) => Matrix::translate(args[0], args[1]),
            ("scale", 1) => Matrix::scale(args[0], args[0]),
            ("scale", 2) => Matrix::scale(args[0], args[1]),
            ("rotate", 1 | 3) => {
                let r = args[0].to_radians();
                let rot = Matrix([cosf(r), sinf(r), -sinf(r), cosf(r), 0.0, 0.0]);
                if count == 3 { Matrix::translate(args[1], args[2]).mul(&rot).mul(&Matrix::translate(-args[1], -args[2])) } else { rot }
            }
            ("skewX", 1) => Matrix([1.0, 0.0, tanf(args[0].to_radians()), 1.0, 0.0, 0.0]),
            ("skewY", 1) => Matrix([1.0, tanf(args[0].to_radians()), 0.0, 1.0, 0.0, 0.0]),
            // A malformed list makes the whole attribute invalid.
            _ => return Matrix::IDENTITY,
        };
        m = m.mul(&t);
        rest = &rest[open + close + 1..];
    }
    m
}

// ---------------------------------------------------------------------------
// Numbers as SVG writes them: "1.5e-3", "-.5.5" (two numbers), flags "01".

struct Nums<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Nums<'a> {
    fn new(s: &'a str) -> Self {
        Self { s: s.as_bytes(), i: 0 }
    }

    fn skip_sep(&mut self) {
        while let Some(&c) = self.s.get(self.i) {
            if c.is_ascii_whitespace() || c == b',' {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    /// The next byte after separators, without taking it.
    fn peek(&mut self) -> Option<u8> {
        self.skip_sep();
        self.s.get(self.i).copied()
    }

    fn number(&mut self) -> Option<f32> {
        self.skip_sep();
        let start = self.i;
        let mut j = self.i;
        if matches!(self.s.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let digits = |j: &mut usize| {
            let from = *j;
            while self.s.get(*j).is_some_and(u8::is_ascii_digit) {
                *j += 1;
            }
            *j > from
        };
        let int = digits(&mut j);
        let mut frac = false;
        if self.s.get(j) == Some(&b'.') {
            j += 1;
            frac = digits(&mut j);
        }
        if !int && !frac {
            return None;
        }
        if matches!(self.s.get(j), Some(b'e' | b'E')) {
            let mut k = j + 1;
            if matches!(self.s.get(k), Some(b'+' | b'-')) {
                k += 1;
            }
            if digits(&mut k) {
                j = k;
            }
        }
        let v: f32 = core::str::from_utf8(&self.s[start..j]).ok()?.parse().ok()?;
        self.i = j;
        v.is_finite().then_some(v)
    }

    /// An arc flag: a single 0 or 1, which may run into what follows.
    fn flag(&mut self) -> Option<bool> {
        let c = self.peek()?;
        if c == b'0' || c == b'1' {
            self.i += 1;
            Some(c == b'1')
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Geometry in user space: subpaths of line segments and curves, flattened
// once the transform is known.

#[derive(Clone, Copy, Debug)]
enum Seg {
    Move(f32, f32),
    Line(f32, f32),
    Quad(f32, f32, f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    /// rx, ry, x-axis rotation (degrees), large arc, sweep, end point.
    Arc(f32, f32, f32, bool, bool, f32, f32),
    Close,
}

fn shape(name: &str, attrs: &[Attr<'_>]) -> Vec<Seg> {
    let n = |k: &str| num_attr(attrs, k).unwrap_or(0.0);
    match name {
        "path" => xml::attr(attrs, "d").map(parse_path).unwrap_or_default(),
        "rect" => {
            let (x, y, w, h) = (n("x"), n("y"), n("width"), n("height"));
            if w <= 0.0 || h <= 0.0 {
                return Vec::new();
            }
            let (mut rx, mut ry) = (num_attr(attrs, "rx"), num_attr(attrs, "ry"));
            if rx.is_none() {
                rx = ry;
            }
            if ry.is_none() {
                ry = rx;
            }
            let (rx, ry) = (rx.unwrap_or(0.0).clamp(0.0, w / 2.0), ry.unwrap_or(0.0).clamp(0.0, h / 2.0));
            if rx == 0.0 || ry == 0.0 {
                return vec![Seg::Move(x, y), Seg::Line(x + w, y), Seg::Line(x + w, y + h), Seg::Line(x, y + h), Seg::Close];
            }
            let arc = |ex, ey| Seg::Arc(rx, ry, 0.0, false, true, ex, ey);
            vec![
                Seg::Move(x + rx, y),
                Seg::Line(x + w - rx, y),
                arc(x + w, y + ry),
                Seg::Line(x + w, y + h - ry),
                arc(x + w - rx, y + h),
                Seg::Line(x + rx, y + h),
                arc(x, y + h - ry),
                Seg::Line(x, y + ry),
                arc(x + rx, y),
                Seg::Close,
            ]
        }
        "circle" | "ellipse" => {
            let (cx, cy) = (n("cx"), n("cy"));
            let (rx, ry) = if name == "circle" { (n("r"), n("r")) } else { (n("rx"), n("ry")) };
            if rx <= 0.0 || ry <= 0.0 {
                return Vec::new();
            }
            let arc = |ex, ey| Seg::Arc(rx, ry, 0.0, false, true, ex, ey);
            vec![Seg::Move(cx + rx, cy), arc(cx, cy + ry), arc(cx - rx, cy), arc(cx, cy - ry), arc(cx + rx, cy), Seg::Close]
        }
        "line" => vec![Seg::Move(n("x1"), n("y1")), Seg::Line(n("x2"), n("y2"))],
        "polyline" | "polygon" => {
            let mut nums = Nums::new(xml::attr(attrs, "points").unwrap_or(""));
            let mut segs = Vec::new();
            while let (Some(x), Some(y)) = (nums.number(), nums.number()) {
                segs.push(if segs.is_empty() { Seg::Move(x, y) } else { Seg::Line(x, y) });
            }
            if name == "polygon" && !segs.is_empty() {
                segs.push(Seg::Close);
            }
            segs
        }
        _ => Vec::new(),
    }
}

/// Path data to absolute segments. Stops at the first error, keeping what
/// came before it (as the spec asks).
fn parse_path(d: &str) -> Vec<Seg> {
    let mut out = Vec::new();
    let mut n = Nums::new(d);
    let (mut cx, mut cy) = (0.0f32, 0.0f32); // current point
    let (mut sx, mut sy) = (0.0f32, 0.0f32); // subpath start
    // The previous curve's second control point, for S and T.
    let mut last_ctrl: Option<(char, f32, f32)> = None;
    let mut cmd = None;
    while let Some(c) = n.peek() {
        if c.is_ascii_alphabetic() {
            n.i += 1;
            cmd = Some(c as char);
            if matches!(c, b'Z' | b'z') {
                out.push(Seg::Close);
                (cx, cy) = (sx, sy);
                last_ctrl = None;
                continue;
            }
        }
        let Some(k) = cmd else { break };
        let rel = k.is_ascii_lowercase();
        let (ox, oy) = if rel { (cx, cy) } else { (0.0, 0.0) };
        macro_rules! num {
            () => {
                match n.number() {
                    Some(v) => v,
                    None => break,
                }
            };
        }
        let mut ctrl = None;
        match k.to_ascii_uppercase() {
            'M' => {
                let (x, y) = (num!() + ox, num!() + oy);
                out.push(Seg::Move(x, y));
                (cx, cy, sx, sy) = (x, y, x, y);
                // Further pairs are lines.
                cmd = Some(if rel { 'l' } else { 'L' });
            }
            'L' => {
                let (x, y) = (num!() + ox, num!() + oy);
                out.push(Seg::Line(x, y));
                (cx, cy) = (x, y);
            }
            'H' => {
                let x = num!() + ox;
                out.push(Seg::Line(x, cy));
                cx = x;
            }
            'V' => {
                let y = num!() + if rel { cy } else { 0.0 };
                out.push(Seg::Line(cx, y));
                cy = y;
            }
            'C' | 'S' => {
                let (x1, y1) = if k.eq_ignore_ascii_case(&'C') {
                    (num!() + ox, num!() + oy)
                } else {
                    match last_ctrl {
                        Some(('C', px, py)) => (2.0 * cx - px, 2.0 * cy - py),
                        _ => (cx, cy),
                    }
                };
                let (x2, y2, x, y) = (num!() + ox, num!() + oy, num!() + ox, num!() + oy);
                out.push(Seg::Cubic(x1, y1, x2, y2, x, y));
                ctrl = Some(('C', x2, y2));
                (cx, cy) = (x, y);
            }
            'Q' | 'T' => {
                let (x1, y1) = if k.eq_ignore_ascii_case(&'Q') {
                    (num!() + ox, num!() + oy)
                } else {
                    match last_ctrl {
                        Some(('Q', px, py)) => (2.0 * cx - px, 2.0 * cy - py),
                        _ => (cx, cy),
                    }
                };
                let (x, y) = (num!() + ox, num!() + oy);
                out.push(Seg::Quad(x1, y1, x, y));
                ctrl = Some(('Q', x1, y1));
                (cx, cy) = (x, y);
            }
            'A' => {
                let (rx, ry, rot) = (num!(), num!(), num!());
                let (Some(large), Some(sweep)) = (n.flag(), n.flag()) else { break };
                let (x, y) = (num!() + ox, num!() + oy);
                out.push(Seg::Arc(rx, ry, rot, large, sweep, x, y));
                (cx, cy) = (x, y);
            }
            _ => break,
        }
        last_ctrl = ctrl;
    }
    out
}

/// Flatten segments through `m` into closed-or-open polylines in pixels.
/// Each polyline carries whether it was closed.
fn flatten(segs: &[Seg], m: &Matrix) -> Vec<(Vec<(f32, f32)>, bool)> {
    let mut out: Vec<(Vec<(f32, f32)>, bool)> = Vec::new();
    let mut cur: Vec<(f32, f32)> = Vec::new();
    // Current point and subpath start, in user space (arcs are worked out there).
    let (mut ux, mut uy) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    let scale = m.scale_factor().max(1e-6);
    let flush = |cur: &mut Vec<(f32, f32)>, out: &mut Vec<(Vec<(f32, f32)>, bool)>, closed: bool| {
        if cur.len() > 1 {
            out.push((core::mem::take(cur), closed));
        } else {
            cur.clear();
        }
    };
    for &s in segs {
        match s {
            Seg::Move(x, y) => {
                flush(&mut cur, &mut out, false);
                (ux, uy, sx, sy) = (x, y, x, y);
                cur.push(m.apply((x, y)));
            }
            Seg::Close => {
                flush(&mut cur, &mut out, true);
                (ux, uy) = (sx, sy);
                cur.push(m.apply((sx, sy)));
            }
            _ => {
                if cur.is_empty() {
                    cur.push(m.apply((ux, uy)));
                }
                match s {
                    Seg::Line(x, y) => {
                        cur.push(m.apply((x, y)));
                        (ux, uy) = (x, y);
                    }
                    Seg::Quad(x1, y1, x, y) => {
                        let p0 = *cur.last().unwrap_or(&(0.0, 0.0));
                        let (p1, p2) = (m.apply((x1, y1)), m.apply((x, y)));
                        let dd = len((p0.0 - 2.0 * p1.0 + p2.0, p0.1 - 2.0 * p1.1 + p2.1));
                        let steps = steps_for(dd / 4.0);
                        for i in 1..=steps {
                            let t = i as f32 / steps as f32;
                            let u = 1.0 - t;
                            cur.push((u * u * p0.0 + 2.0 * u * t * p1.0 + t * t * p2.0, u * u * p0.1 + 2.0 * u * t * p1.1 + t * t * p2.1));
                        }
                        (ux, uy) = (x, y);
                    }
                    Seg::Cubic(x1, y1, x2, y2, x, y) => {
                        let p0 = *cur.last().unwrap_or(&(0.0, 0.0));
                        let (p1, p2, p3) = (m.apply((x1, y1)), m.apply((x2, y2)), m.apply((x, y)));
                        let d1 = len((p0.0 - 2.0 * p1.0 + p2.0, p0.1 - 2.0 * p1.1 + p2.1));
                        let d2 = len((p1.0 - 2.0 * p2.0 + p3.0, p1.1 - 2.0 * p2.1 + p3.1));
                        let steps = steps_for(d1.max(d2) * 0.75);
                        for i in 1..=steps {
                            let t = i as f32 / steps as f32;
                            let u = 1.0 - t;
                            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                            cur.push((a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0, a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1));
                        }
                        (ux, uy) = (x, y);
                    }
                    Seg::Arc(rx, ry, rot, large, sweep, x, y) => {
                        arc(&mut cur, m, scale, (ux, uy), (rx, ry, rot, large, sweep), (x, y));
                        (ux, uy) = (x, y);
                    }
                    Seg::Move(..) | Seg::Close => unreachable!(),
                }
            }
        }
    }
    flush(&mut cur, &mut out, false);
    out
}

fn len((x, y): (f32, f32)) -> f32 {
    sqrtf(x * x + y * y)
}

/// Line segments for a curve whose second difference is `dd` pixels.
fn steps_for(dd: f32) -> usize {
    (ceilf(sqrtf(dd / TOLERANCE)) as usize).clamp(1, 200)
}

/// An elliptical arc from `p0` to `p1`, by the endpoint-to-centre conversion
/// of SVG 1.1 appendix F.6.5, sampled in user space.
fn arc(out: &mut Vec<(f32, f32)>, m: &Matrix, scale: f32, p0: (f32, f32), (rx, ry, rot, large, sweep): (f32, f32, f32, bool, bool), p1: (f32, f32)) {
    let (mut rx, mut ry) = (fabsf(rx), fabsf(ry));
    if rx == 0.0 || ry == 0.0 || p0 == p1 {
        out.push(m.apply(p1));
        return;
    }
    let phi = rot.to_radians();
    let (cp, sp) = (cosf(phi), sinf(phi));
    let (dx, dy) = ((p0.0 - p1.0) / 2.0, (p0.1 - p1.1) / 2.0);
    let (x1, y1) = (cp * dx + sp * dy, -sp * dx + cp * dy);
    let lambda = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
    if lambda > 1.0 {
        let k = sqrtf(lambda);
        rx *= k;
        ry *= k;
    }
    let num = rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1;
    let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
    let mut co = sqrtf((num / den).max(0.0));
    if large == sweep {
        co = -co;
    }
    let (cxp, cyp) = (co * rx * y1 / ry, -co * ry * x1 / rx);
    let (cx, cy) = (cp * cxp - sp * cyp + (p0.0 + p1.0) / 2.0, sp * cxp + cp * cyp + (p0.1 + p1.1) / 2.0);
    let angle = |ux: f32, uy: f32| atan2f(uy, ux);
    let t1 = angle((x1 - cxp) / rx, (y1 - cyp) / ry);
    let mut dt = angle((-x1 - cxp) / rx, (-y1 - cyp) / ry) - t1;
    let tau = core::f32::consts::TAU;
    if sweep && dt < 0.0 {
        dt += tau;
    } else if !sweep && dt > 0.0 {
        dt -= tau;
    }
    // Enough steps that each chord stays within the tolerance.
    let r = rx.max(ry) * scale;
    let step = if r > TOLERANCE { 2.0 * acosf(1.0 - TOLERANCE / r) } else { 1.0 };
    let steps = (ceilf(fabsf(dt) / step.max(1e-3)) as usize).clamp(2, 400);
    for i in 1..=steps {
        let t = t1 + dt * i as f32 / steps as f32;
        let (ex, ey) = (rx * cosf(t), ry * sinf(t));
        out.push(m.apply((cp * ex - sp * ey + cx, sp * ex + cp * ey + cy)));
    }
}

// ---------------------------------------------------------------------------
// Paint and style.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Paint {
    None,
    /// Gray level, 0 = black.
    Gray(u8),
    CurrentColor,
}

#[derive(Clone, Debug)]
struct Style {
    fill: Paint,
    stroke: Paint,
    color: u8,
    stroke_width: f32,
    fill_opacity: f32,
    stroke_opacity: f32,
    /// Product of the `opacity` of this element and its ancestors.
    opacity: f32,
    even_odd: bool,
    visible: bool,
    display_none: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            fill: Paint::Gray(0),
            stroke: Paint::None,
            color: 0,
            stroke_width: 1.0,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            opacity: 1.0,
            even_odd: false,
            visible: true,
            display_none: false,
        }
    }
}

impl Style {
    /// What a child starts with: everything inherits but `display`.
    fn inherit(&self) -> Self {
        Self { display_none: false, ..self.clone() }
    }

    fn set(&mut self, prop: &str, value: &str, gradients: &[(String, u8)]) {
        let v = value.trim().trim_end_matches("!important").trim();
        if v == "inherit" {
            return;
        }
        let opacity = || Nums::new(v).number().map(|n| if v.ends_with('%') { n / 100.0 } else { n }.clamp(0.0, 1.0));
        match prop {
            "fill" => self.fill = paint(v, gradients).unwrap_or(self.fill),
            "stroke" => self.stroke = paint(v, gradients).unwrap_or(self.stroke),
            "color" => {
                if let Some(Paint::Gray(g)) = paint(v, gradients) {
                    self.color = g;
                }
            }
            "stroke-width" => {
                if let Some(w) = length(v).or_else(|| (v == "0").then_some(0.0)) {
                    self.stroke_width = w;
                }
            }
            "fill-opacity" => self.fill_opacity = opacity().unwrap_or(self.fill_opacity),
            "stroke-opacity" => self.stroke_opacity = opacity().unwrap_or(self.stroke_opacity),
            "opacity" => self.opacity *= opacity().unwrap_or(1.0),
            "fill-rule" => self.even_odd = v == "evenodd",
            "visibility" => self.visible = v == "visible",
            "display" => self.display_none = v == "none",
            _ => {}
        }
    }

    fn gray(&self, p: Paint) -> Option<u8> {
        match p {
            Paint::None => None,
            Paint::Gray(g) => Some(g),
            Paint::CurrentColor => Some(self.color),
        }
    }
}

const PROPS: [&str; 10] = ["fill", "stroke", "color", "stroke-width", "fill-opacity", "stroke-opacity", "opacity", "fill-rule", "visibility", "display"];

fn paint(v: &str, gradients: &[(String, u8)]) -> Option<Paint> {
    if v == "none" || v == "transparent" {
        return Some(Paint::None);
    }
    if v == "currentColor" {
        return Some(Paint::CurrentColor);
    }
    if let Some(rest) = v.strip_prefix("url(") {
        let id = rest.split(')').next()?.trim().trim_matches(|c| c == '\'' || c == '"').trim_start_matches('#');
        if let Some((_, g)) = gradients.iter().find(|(gid, _)| gid == id) {
            return Some(Paint::Gray(*g));
        }
        // A fallback colour may follow the url.
        return paint(rest.split_once(')')?.1.trim(), gradients).or(Some(Paint::Gray(128)));
    }
    color(v).map(Paint::Gray)
}

/// A CSS colour as a gray level (Rec. 601 luma).
fn color(v: &str) -> Option<u8> {
    let luma = |r: u32, g: u32, b: u32| ((299 * r + 587 * g + 114 * b) / 1000) as u8;
    if let Some(hex) = v.strip_prefix('#') {
        let d = |i: usize, n: usize| u32::from_str_radix(hex.get(i..i + n)?, 16).ok();
        return match hex.len() {
            3 | 4 => Some(luma(d(0, 1)? * 17, d(1, 1)? * 17, d(2, 1)? * 17)),
            6 | 8 => Some(luma(d(0, 2)?, d(2, 2)?, d(4, 2)?)),
            _ => None,
        };
    }
    if let Some(args) = v.strip_prefix("rgb(").or_else(|| v.strip_prefix("rgba(")) {
        let mut n = Nums::new(args.trim_end_matches(')'));
        let mut c = [0u32; 3];
        for (i, part) in c.iter_mut().enumerate() {
            let x = n.number()?;
            let pct = n.s.get(n.i) == Some(&b'%');
            if pct {
                n.i += 1;
            }
            let _ = i;
            *part = (if pct { x * 2.55 } else { x }).clamp(0.0, 255.0) as u32;
        }
        return Some(luma(c[0], c[1], c[2]));
    }
    let named = match v.to_ascii_lowercase().as_str() {
        "black" => (0, 0, 0),
        "white" => (255, 255, 255),
        "gray" | "grey" => (128, 128, 128),
        "silver" => (192, 192, 192),
        "lightgray" | "lightgrey" => (211, 211, 211),
        "darkgray" | "darkgrey" => (169, 169, 169),
        "dimgray" | "dimgrey" => (105, 105, 105),
        "red" => (255, 0, 0),
        "green" => (0, 128, 0),
        "lime" => (0, 255, 0),
        "blue" => (0, 0, 255),
        "navy" => (0, 0, 128),
        "yellow" => (255, 255, 0),
        "orange" => (255, 165, 0),
        "purple" => (128, 0, 128),
        "maroon" => (128, 0, 0),
        "brown" => (165, 42, 42),
        "teal" => (0, 128, 128),
        "olive" => (128, 128, 0),
        "aqua" | "cyan" => (0, 255, 255),
        "fuchsia" | "magenta" => (255, 0, 255),
        _ => return None,
    };
    Some(luma(named.0, named.1, named.2))
}

/// Gradients by id, each as the average gray of its stops.
fn gradients(text: &str) -> Vec<(String, u8)> {
    let mut out = Vec::new();
    let mut cur: Option<(String, u32, u32)> = None;
    for ev in xml::Reader::new(text) {
        match ev {
            Event::Start { name: "linearGradient" | "radialGradient", attrs } => {
                cur = xml::attr(&attrs, "id").map(|id| (id.to_string(), 0, 0));
            }
            Event::Start { name: "stop", attrs } => {
                if let Some((_, sum, n)) = cur.as_mut() {
                    let mut c = xml::attr(&attrs, "stop-color");
                    if let Some(st) = xml::attr(&attrs, "style") {
                        c = decls(st).find(|(k, _)| *k == "stop-color").map(|(_, v)| v).or(c);
                    }
                    if let Some(g) = c.and_then(|c| color(c.trim())) {
                        *sum += g as u32;
                        *n += 1;
                    }
                }
            }
            Event::End { name: "linearGradient" | "radialGradient" } => {
                if let Some((id, sum, n)) = cur.take()
                    && n > 0
                {
                    out.push((id, (sum / n) as u8));
                }
            }
            _ => {}
        }
    }
    out
}

/// `a: b; c: d` declarations.
fn decls(s: &str) -> impl Iterator<Item = (&str, &str)> {
    s.split(';').filter_map(|d| {
        let (k, v) = d.split_once(':')?;
        Some((k.trim(), v.trim()))
    })
}

/// A `<style>` sheet: rules with simple selectors, in document order.
struct Sheet {
    rules: Vec<(Selector, Vec<(String, String)>)>,
    gradients: Vec<(String, u8)>,
}

enum Selector {
    Element(String),
    Class(String),
    Id(String),
    ElementClass(String, String),
}

impl Sheet {
    fn parse(text: &str) -> Self {
        let mut css = String::new();
        let mut in_style = false;
        for ev in xml::Reader::new(text) {
            match ev {
                Event::Start { name: "style", .. } => in_style = true,
                Event::End { name: "style" } => in_style = false,
                Event::Text(t) if in_style => css.push_str(t),
                _ => {}
            }
        }
        let mut rules = Vec::new();
        let mut rest = css.as_str();
        while let Some(open) = rest.find('{') {
            let Some(close) = rest[open..].find('}') else { break };
            let body: Vec<(String, String)> = decls(&rest[open + 1..open + close]).map(|(k, v)| (k.to_string(), v.to_string())).collect();
            for sel in rest[..open].split(',') {
                let sel = sel.trim();
                // Only simple selectors; anything with combinators is skipped.
                if sel.is_empty() || sel.contains(|c: char| c.is_ascii_whitespace() || ">+~:[*".contains(c)) {
                    continue;
                }
                let s = if let Some(c) = sel.strip_prefix('.') {
                    Selector::Class(c.into())
                } else if let Some(i) = sel.strip_prefix('#') {
                    Selector::Id(i.into())
                } else if let Some((e, c)) = sel.split_once('.') {
                    Selector::ElementClass(e.into(), c.into())
                } else {
                    Selector::Element(sel.into())
                };
                rules.push((s, body.clone()));
            }
            rest = &rest[open + close + 1..];
        }
        Self { rules, gradients: gradients(text) }
    }

    /// Set `style` from an element's presentation attributes, then the sheet,
    /// then its `style=""` (the cascade order, without specificity).
    fn apply(&self, name: &str, attrs: &[Attr<'_>], style: &mut Style) {
        for p in PROPS {
            if let Some(v) = xml::attr(attrs, p) {
                style.set(p, v, &self.gradients);
            }
        }
        let classes = xml::attr(attrs, "class").unwrap_or("");
        let has_class = |c: &str| classes.split_ascii_whitespace().any(|x| x == c);
        let id = xml::attr(attrs, "id");
        for (sel, body) in &self.rules {
            let hit = match sel {
                Selector::Element(e) => e == name,
                Selector::Class(c) => has_class(c),
                Selector::Id(i) => id == Some(i.as_str()),
                Selector::ElementClass(e, c) => e == name && has_class(c),
            };
            if hit {
                for (k, v) in body {
                    style.set(k, v, &self.gradients);
                }
            }
        }
        if let Some(st) = xml::attr(attrs, "style") {
            for (k, v) in decls(st) {
                style.set(k, v, &self.gradients);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Rasterizing.

struct Renderer {
    canvas: Gray,
    sheet: Sheet,
    /// Coverage of the row being filled (partial pixels), and the running
    /// difference for whole pixels.
    acc: Vec<f32>,
    delta: Vec<f32>,
}

#[derive(Clone, Copy)]
struct Edge {
    /// Top and bottom y; x at the top, and its change per unit y.
    y0: f32,
    y1: f32,
    x: f32,
    dxdy: f32,
    dir: i32,
}

impl Renderer {
    fn paint(&mut self, segs: &[Seg], m: &Matrix, style: &Style) {
        let lines = flatten(segs, m);
        if lines.is_empty() {
            return;
        }
        if let Some(g) = style.gray(style.fill) {
            let alpha = style.fill_opacity * style.opacity;
            if alpha > 0.0 {
                // Fills close every subpath.
                let polys: Vec<&[(f32, f32)]> = lines.iter().map(|(p, _)| p.as_slice()).collect();
                self.fill(&polys, style.even_odd, g, alpha);
            }
        }
        if let Some(g) = style.gray(style.stroke) {
            let alpha = style.stroke_opacity * style.opacity;
            let w = style.stroke_width * m.scale_factor();
            if alpha > 0.0 && w > 0.0 {
                let polys = stroke_polys(&lines, w / 2.0);
                let refs: Vec<&[(f32, f32)]> = polys.iter().map(Vec::as_slice).collect();
                self.fill(&refs, false, g, alpha);
            }
        }
    }

    /// Fill polygons (each implicitly closed) with gray `g` at `alpha`.
    fn fill(&mut self, polys: &[&[(f32, f32)]], even_odd: bool, g: u8, alpha: f32) {
        let (w, h) = (self.canvas.width as usize, self.canvas.height as usize);
        let mut edges: Vec<Edge> = Vec::new();
        for p in polys {
            for i in 0..p.len() {
                let (a, b) = (p[i], p[(i + 1) % p.len()]);
                if a.1 == b.1 || !(a.0.is_finite() && a.1.is_finite() && b.0.is_finite() && b.1.is_finite()) {
                    continue;
                }
                let (top, bot, dir) = if a.1 < b.1 { (a, b, 1) } else { (b, a, -1) };
                let dxdy = (bot.0 - top.0) / (bot.1 - top.1);
                edges.push(Edge { y0: top.1, y1: bot.1, x: top.0, dxdy, dir });
            }
        }
        if edges.is_empty() {
            return;
        }
        edges.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
        let ymin = floorf(edges[0].y0).max(0.0) as usize;
        let ymax = (ceilf(edges.iter().map(|e| e.y1).fold(f32::MIN, f32::max)).max(0.0) as usize).min(h);
        let mut next = 0;
        let mut active: Vec<Edge> = Vec::new();
        let mut xs: Vec<(f32, i32)> = Vec::new();
        let weight = 1.0 / SUB as f32;
        for y in ymin..ymax {
            self.acc[..w + 1].fill(0.0);
            self.delta[..w + 1].fill(0.0);
            let mut any = false;
            for s in 0..SUB {
                let sy = y as f32 + (s as f32 + 0.5) / SUB as f32;
                while next < edges.len() && edges[next].y0 <= sy {
                    active.push(edges[next]);
                    next += 1;
                }
                active.retain(|e| e.y1 > sy);
                xs.clear();
                xs.extend(active.iter().filter(|e| e.y0 <= sy).map(|e| (e.x + (sy - e.y0) * e.dxdy, e.dir)));
                if xs.len() < 2 {
                    continue;
                }
                xs.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
                let mut wind = 0;
                for i in 0..xs.len() - 1 {
                    wind += xs[i].1;
                    let inside = if even_odd { wind % 2 != 0 } else { wind != 0 };
                    if inside {
                        self.span(xs[i].0, xs[i + 1].0, weight, w);
                        any = true;
                    }
                }
            }
            if !any {
                continue;
            }
            let row = &mut self.canvas.pixels[y * w..][..w];
            let mut run = 0.0;
            for (x, px) in row.iter_mut().enumerate() {
                run += self.delta[x];
                let c = ((run + self.acc[x]) * alpha).clamp(0.0, 1.0);
                if c > 0.0 {
                    *px = (*px as f32 * (1.0 - c) + g as f32 * c + 0.5) as u8;
                }
            }
        }
    }

    /// Add coverage `weight` over `[a, b)` of the current row.
    fn span(&mut self, a: f32, b: f32, weight: f32, w: usize) {
        let (a, b) = (a.max(0.0), b.min(w as f32));
        if b <= a {
            return;
        }
        let (ia, ib) = (a as usize, b as usize);
        if ia == ib {
            self.acc[ia] += (b - a) * weight;
            return;
        }
        self.acc[ia] += (ia as f32 + 1.0 - a) * weight;
        self.delta[ia + 1] += weight;
        self.delta[ib] -= weight;
        if ib < w {
            self.acc[ib] += (b - ib as f32) * weight;
        }
    }
}

/// A stroke of half-width `r` along polylines, as polygons to fill with the
/// nonzero rule: a quad per segment and a disc at every vertex (round joins
/// and caps). Each is wound the same way, so overlaps add up instead of
/// cancelling.
fn stroke_polys(lines: &[(Vec<(f32, f32)>, bool)], r: f32) -> Vec<Vec<(f32, f32)>> {
    let mut out = Vec::new();
    let disc_steps = ((ceilf(core::f32::consts::PI / acosf((1.0 - TOLERANCE / r).clamp(-1.0, 1.0)).max(1e-3))) as usize).clamp(8, 64);
    let disc = |c: (f32, f32)| -> Vec<(f32, f32)> {
        (0..disc_steps)
            .map(|i| {
                let t = core::f32::consts::TAU * i as f32 / disc_steps as f32;
                (c.0 + r * cosf(t), c.1 + r * sinf(t))
            })
            .collect()
    };
    for (pts, closed) in lines {
        let n = pts.len();
        let segs = if *closed { n } else { n - 1 };
        for i in 0..segs {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            let l = len((b.0 - a.0, b.1 - a.1));
            if l < 1e-6 {
                continue;
            }
            let (nx, ny) = (-(b.1 - a.1) / l * r, (b.0 - a.0) / l * r);
            out.push(vec![(a.0 + nx, a.1 + ny), (b.0 + nx, b.1 + ny), (b.0 - nx, b.1 - ny), (a.0 - nx, a.1 - ny)]);
        }
        // Joins, and caps on open ends; skip them when they'd be invisible.
        if r >= 0.5 {
            for &p in pts {
                out.push(disc(p));
            }
        }
    }
    for p in &mut out {
        let area: f32 = (0..p.len()).map(|i| {
            let (a, b) = (p[i], p[(i + 1) % p.len()]);
            a.0 * b.1 - b.0 * a.1
        }).sum();
        if area < 0.0 {
            p.reverse();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(g: &Gray, x: u32, y: u32) -> u8 {
        g.pixels[(y * g.width + x) as usize]
    }

    #[test]
    fn sniffs_svg() {
        assert!(is_svg(b"<svg xmlns='http://www.w3.org/2000/svg'/>"));
        assert!(is_svg(b"\xEF\xBB\xBF<?xml version=\"1.0\"?>\n<!-- x -->\n<svg/>"));
        assert!(!is_svg(b"\x89PNG\r\n\x1a\n"));
        assert!(!is_svg(b"<html><body/></html>"));
    }

    #[test]
    fn intrinsic_size() {
        assert_eq!(size(br#"<svg width="40" height="20"/>"#), Some((40, 20)));
        assert_eq!(size(br#"<svg viewBox="0 0 862 937"/>"#), Some((862, 937)));
        assert_eq!(size(br#"<svg width="100" viewBox="0 0 200 50"/>"#), Some((100, 25)));
        assert_eq!(size(br#"<svg width="1in" height="72pt"/>"#), Some((96, 96)));
        assert_eq!(size(b"<svg/>"), Some((300, 150)));
        assert_eq!(size(br#"<svg width="29187.1px" height="7193.5px"/>"#), Some((4096, 1010)));
        assert_eq!(size(b"not svg"), None);
    }

    #[test]
    fn numbers_as_svg_writes_them() {
        let mut n = Nums::new("1.5e1-.5.5,3");
        assert_eq!([n.number(), n.number(), n.number(), n.number()], [Some(15.0), Some(-0.5), Some(0.5), Some(3.0)]);
        assert_eq!(n.number(), None);
        let mut f = Nums::new("01 1");
        assert_eq!([f.flag(), f.flag(), f.flag()], [Some(false), Some(true), Some(true)]);
    }

    #[test]
    fn fills_a_rect_with_soft_edges() {
        let g = render(br##"<svg viewBox="0 0 10 10"><rect x="2.5" y="2" width="5" height="6" fill="#000"/></svg>"##, 10, 10).unwrap();
        assert_eq!(px(&g, 4, 4), 0);
        assert_eq!(px(&g, 0, 0), 255);
        // Half covered on the left edge.
        assert!((120..=135).contains(&px(&g, 2, 4)), "{}", px(&g, 2, 4));
        assert_eq!(px(&g, 8, 4), 255);
    }

    #[test]
    fn even_odd_cuts_holes_nonzero_does_not() {
        let d = "M0 0 H10 V10 H0 Z M3 3 H7 V7 H3 Z";
        let eo = render(format!(r#"<svg viewBox="0 0 10 10"><path fill-rule="evenodd" d="{d}"/></svg>"#).as_bytes(), 10, 10).unwrap();
        let nz = render(format!(r#"<svg viewBox="0 0 10 10"><path d="{d}"/></svg>"#).as_bytes(), 10, 10).unwrap();
        assert_eq!(px(&eo, 5, 5), 255);
        assert_eq!(px(&eo, 1, 1), 0);
        assert_eq!(px(&nz, 5, 5), 0);
    }

    #[test]
    fn view_box_scales_and_centres() {
        // A square viewBox in a wide viewport: centred, with paper either side.
        let g = render(br#"<svg viewBox="0 0 10 10"><rect width="10" height="10"/></svg>"#, 30, 10).unwrap();
        assert_eq!(px(&g, 5, 5), 255);
        assert_eq!(px(&g, 15, 5), 0);
        assert_eq!(px(&g, 25, 5), 255);
        let s = render(br#"<svg viewBox="0 0 10 10" preserveAspectRatio="none"><rect width="10" height="10"/></svg>"#, 30, 10).unwrap();
        assert_eq!(px(&s, 1, 5), 0);
    }

    #[test]
    fn circle_area_is_about_right() {
        let g = render(br#"<svg viewBox="0 0 100 100"><circle cx="50" cy="50" r="40" fill="black"/></svg>"#, 100, 100).unwrap();
        let ink: f32 = g.pixels.iter().map(|&p| (255 - p) as f32 / 255.0).sum();
        let want = core::f32::consts::PI * 1600.0;
        assert!((ink - want).abs() / want < 0.01, "{ink} vs {want}");
    }

    #[test]
    fn strokes_transforms_and_styles() {
        let svg = br#"<svg viewBox="0 0 20 20">
            <style>.thick { stroke: #000; stroke-width: 4 } #gone { display: none }</style>
            <g transform="translate(10 0)"><line class="thick" x1="0" y1="2" x2="0" y2="18"/></g>
            <rect id="gone" width="20" height="20"/>
            <rect x="0" y="0" width="4" height="4" style="fill: rgb(255, 255, 255)"/>
        </svg>"#;
        let g = render(svg, 20, 20).unwrap();
        assert_eq!(px(&g, 10, 10), 0);
        assert_eq!(px(&g, 9, 10), 0);
        assert_eq!(px(&g, 4, 10), 255);
        assert_eq!(px(&g, 2, 2), 255);
    }

    #[test]
    fn arcs_and_curves_land_on_their_end_points() {
        let segs = parse_path("M0 0 a5 5 0 0 1 10 0 q5 5 10 0 t10 0 c0 5 5 5 5 0 s5-5 5 0 z");
        let lines = flatten(&segs, &Matrix::IDENTITY);
        let (pts, closed) = &lines[0];
        assert!(*closed);
        for want in [(10.0, 0.0), (20.0, 0.0), (30.0, 0.0), (35.0, 0.0), (40.0, 0.0)] {
            assert!(pts.iter().any(|p| (p.0 - want.0).abs() < 1e-3 && (p.1 - want.1).abs() < 1e-3), "{want:?}");
        }
        // The arc bulges to y = -5 (sweep 1 goes clockwise on screen: up).
        assert!(pts.iter().any(|p| (p.1 + 5.0).abs() < 0.05));
    }

    #[test]
    fn opacity_and_gradients_blend() {
        let g = render(
            br##"<svg viewBox="0 0 4 4"><defs><linearGradient id="g"><stop offset="0" stop-color="#000"/><stop offset="1" stop-color="#fff"/></linearGradient></defs>
            <rect width="2" height="4" fill="black" opacity="0.5"/><rect x="2" width="2" height="4" fill="url(#g)"/></svg>"##,
            4,
            4,
        )
        .unwrap();
        assert!((126..=129).contains(&px(&g, 0, 0)));
        assert!((126..=128).contains(&px(&g, 3, 0)));
    }

    #[test]
    fn use_draws_what_it_points_to() {
        // As MathJax writes equations: glyphs in <defs>, placed by <use>
        // inside flipped groups.
        let svg = br##"<svg xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 -10 20 10">
            <defs><path id="sq" d="M0 0H4V4H0Z"/></defs>
            <g transform="scale(1,-1)"><use xlink:href="#sq" x="2" y="2"/><use href="#sq" x="12" y="2"/></g>
        </svg>"##;
        let g = render(svg, 20, 10).unwrap();
        // y = -2..-6 in user space is rows 4..8.
        assert_eq!(px(&g, 3, 5), 0);
        assert_eq!(px(&g, 13, 5), 0);
        assert_eq!(px(&g, 8, 5), 255);
        assert_eq!(px(&g, 3, 1), 255);
        // A symbol's viewBox maps into the use's size; a cycle stops.
        let sym = br##"<svg viewBox="0 0 10 10"><symbol id="s" viewBox="0 0 1 1"><rect width="1" height="1"/></symbol>
            <g id="loop"><use href="#loop"/></g><use href="#s" x="5" y="5" width="5" height="5"/></svg>"##;
        let g = render(sym, 10, 10).unwrap();
        assert_eq!(px(&g, 7, 7), 0);
        assert_eq!(px(&g, 2, 2), 255);
    }

    #[test]
    fn the_logo_renders() {
        let (w, h) = size(LOGO).unwrap();
        assert_eq!((w, h), (862, 937));
        let g = render(LOGO, 200, 217).unwrap();
        let ink = g.pixels.iter().filter(|&&p| p < 128).count();
        // A quill and a wordmark: some ink, mostly paper.
        assert!(ink > 2000 && ink < 20000, "{ink}");
    }
}
