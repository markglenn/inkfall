//! Dictionaries: StarDict files on the card (`dictionaries/`), looked up
//! without loading them.
//!
//! A StarDict dictionary is three files with one base name: `.ifo` (its name
//! and format), `.idx` (every headword, sorted, with where its entry is) and
//! `.dict`, or `.dict.dz` (dictzip: gzip in independent chunks, with a chunk
//! table in the header). `.idx` files run to megabytes, so they are never
//! read whole after the first time: a sparse index (where the entry at or
//! after every [`BLOCK`] bytes starts) is built once and cached in
//! `.inkfall/`, then a lookup binary searches it on the card and reads one
//! block. An entry in a `.dict.dz` costs inflating the chunk (or two) it's in.

use alloc::{
    boxed::Box,
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::cmp::Ordering;

use inkfall_epub::{Source, content::Chapter};
use miniz_oxide::{
    DataFormat, MZFlush,
    inflate::stream::{InflateState, inflate},
};

use crate::storage::Storage;

/// Where dictionaries go on the card: `.ifo` files directly in it, or in
/// a folder each.
pub const FOLDER: &str = "dictionaries";

/// The sparse index's step: one entry offset per this many bytes of `.idx`.
/// A lookup reads about this much (plus a dozen headwords to find it).
const BLOCK: u64 = 4096;

/// StarDict caps headwords at 256 bytes, with the terminating NUL.
const MAX_WORD: usize = 256;

/// The cache file's magic and version.
const CACHE_MAGIC: &[u8; 4] = b"IKDX";
const CACHE_VERSION: u8 = 1;

/// The longest definition kept, in bytes of its text; past this it ends
/// with "…". Long entries (a "set" or "run" in a big dictionary) are tens of
/// KB.
const MAX_TEXT: usize = 16 * 1024;

/// A dictionary on the card, ready for lookups.
#[derive(Clone, Debug)]
pub struct Dictionary {
    /// Its name, from the `.ifo` (`bookname`).
    pub name: String,
    /// Path of its files without the extension (`dictionaries/wn/wn`).
    base: String,
    /// The entries are in `.dict.dz` rather than `.dict`.
    dz: bool,
    /// `.idx` offsets are 64 bits (`idxoffsetbits=64`), not 32.
    offset64: bool,
    /// `sametypesequence`: the field types every entry has, in order (then
    /// entries carry no type bytes).
    types: Option<Vec<u8>>,
    idx_size: u64,
    /// Where the first entry at or after every [`BLOCK`] bytes of `.idx`
    /// starts (the first is 0).
    samples: Vec<u32>,
}

/// An entry found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The dictionary's name.
    pub dictionary: String,
    /// The headword, as the dictionary spells it.
    pub word: String,
    /// The definition as plain text: paragraphs separated by blank lines.
    pub text: String,
}

/// The `.ifo` fields we use.
#[derive(Debug, PartialEq, Eq)]
struct Info {
    name: String,
    idx_size: u64,
    offset64: bool,
    types: Option<Vec<u8>>,
}

fn parse_ifo(text: &str) -> Option<Info> {
    let mut lines = text.lines();
    if !lines.next()?.trim_start_matches('\u{feff}').starts_with("StarDict's dict ifo file") {
        return None;
    }
    let mut info = Info { name: String::new(), idx_size: 0, offset64: false, types: None };
    for l in lines {
        let Some((k, v)) = l.split_once('=') else { continue };
        let v = v.trim();
        match k.trim() {
            "bookname" => info.name = v.to_string(),
            "idxfilesize" => info.idx_size = v.parse().ok()?,
            "idxoffsetbits" => info.offset64 = v == "64",
            "sametypesequence" if !v.is_empty() => info.types = Some(v.as_bytes().to_vec()),
            _ => {}
        }
    }
    Some(info)
}

/// StarDict's order: ASCII case folded first, then bytes (so every
/// spelling of a word, whatever its case, is together).
#[cfg(test)]
fn stardict_cmp(a: &[u8], b: &[u8]) -> Ordering {
    fold_cmp(a, b).then_with(|| a.cmp(b))
}

/// Compare with ASCII letters folded to lower case (`g_ascii_strcasecmp`).
fn fold_cmp(a: &[u8], b: &[u8]) -> Ordering {
    a.iter().map(u8::to_ascii_lowercase).cmp(b.iter().map(u8::to_ascii_lowercase))
}

/// One `.idx` entry: headword, and where its definition is in `.dict`.
struct IdxEntry<'a> {
    word: &'a [u8],
    offset: u64,
    size: u32,
}

/// Parse the entry at the start of `buf`, and its length; `None` if `buf`
/// holds only part of it.
fn idx_entry(buf: &[u8], offset64: bool) -> Option<(IdxEntry<'_>, usize)> {
    let nul = buf.iter().take(MAX_WORD).position(|&b| b == 0)?;
    let word = &buf[..nul];
    let rest = &buf[nul + 1..];
    let (offset, used) = if offset64 {
        (u64::from_be_bytes(rest.get(..8)?.try_into().ok()?), 8)
    } else {
        (u32::from_be_bytes(rest.get(..4)?.try_into().ok()?) as u64, 4)
    };
    let size = u32::from_be_bytes(rest.get(used..used + 4)?.try_into().ok()?);
    Some((IdxEntry { word, offset, size }, nul + 1 + used + 4))
}

/// Reads a file front to back in chunks, for walking `.idx` entries.
struct Walker<F> {
    f: F,
    end: u64,
    /// File offset of `buf[0]`.
    at: u64,
    buf: Vec<u8>,
    pos: usize,
    chunk: usize,
}

impl<F: Source> Walker<F> {
    fn new(f: F, from: u64, end: u64, chunk: usize) -> Self {
        Self { f, end, at: from, buf: Vec::new(), pos: 0, chunk }
    }

    /// The next entry, with its offset in the file; `None` at the end (or
    /// on a read error, or an entry that doesn't parse).
    fn next(&mut self, offset64: bool) -> Option<(u64, IdxEntry<'_>)> {
        if idx_entry(&self.buf[self.pos..], offset64).is_none() {
            // Keep the partial entry, read more after it.
            self.at += self.pos as u64;
            self.buf.drain(..self.pos);
            self.pos = 0;
            let from = self.at + self.buf.len() as u64;
            let n = (self.end.saturating_sub(from) as usize).min(self.chunk);
            if n == 0 {
                return None;
            }
            let old = self.buf.len();
            self.buf.resize(old + n, 0);
            self.f.read_at(from, &mut self.buf[old..]).ok()?;
        }
        let at = self.at + self.pos as u64;
        let (e, len) = idx_entry(&self.buf[self.pos..], offset64)?;
        self.pos += len;
        Some((at, e))
    }
}

impl Dictionary {
    /// Open the dictionary whose `.ifo` is `base.ifo`, building its sparse
    /// index if the cache has none for this `.idx`. `None` if a file is
    /// missing or the `.ifo` isn't StarDict's.
    pub fn open(storage: &mut impl Storage, base: &str) -> Option<Self> {
        let ifo = storage.read(&format!("{base}.ifo"))?;
        let info = parse_ifo(&String::from_utf8_lossy(&ifo))?;
        let idx_path = format!("{base}.idx");
        let mut idx = storage.open(&idx_path)?;
        let idx_size = idx.size().ok()?;
        let dz = match storage.open(&format!("{base}.dict.dz")) {
            Some(_) => true,
            None => {
                storage.open(&format!("{base}.dict"))?;
                false
            }
        };
        let name = if info.name.is_empty() { base.rsplit('/').next().unwrap_or(base).to_string() } else { info.name };
        let key = cache_key(base);
        let stamp = storage.stamp(&idx_path).unwrap_or(idx_size);
        let samples = match storage.read_cache(&key).and_then(|c| decode_samples(&c, stamp, idx_size)) {
            Some(s) => s,
            None => {
                let s = build_samples(idx, idx_size, info.offset64)?;
                storage.write_cache(&key, &encode_samples(&s, stamp, idx_size));
                s
            }
        };
        Some(Self { name, base: base.to_string(), dz, offset64: info.offset64, types: info.types, idx_size, samples })
    }

    /// The entries for `word`, whatever their case: those spelled exactly
    /// so first. Empty if there are none (or the files can't be read).
    pub fn look_up(&self, storage: &mut impl Storage, word: &str) -> Vec<Entry> {
        let key = word.as_bytes();
        if key.is_empty() || key.len() >= MAX_WORD {
            return Vec::new();
        }
        let Some(mut idx) = storage.open(&format!("{}.idx", self.base)) else { return Vec::new() };
        // The last block whose first headword folds before the word: every
        // spelling of it is after there.
        let mut head = [0u8; MAX_WORD + 12];
        let (mut lo, mut hi) = (0, self.samples.len());
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            let at = self.samples[mid] as u64;
            let n = ((self.idx_size - at) as usize).min(head.len());
            if idx.read_at(at, &mut head[..n]).is_err() {
                return Vec::new();
            }
            let before = idx_entry(&head[..n], self.offset64).is_some_and(|(e, _)| fold_cmp(e.word, key) == Ordering::Less);
            if before { lo = mid } else { hi = mid }
        }
        let start = self.samples.get(lo).copied().unwrap_or(0) as u64;
        let mut walk = Walker::new(idx, start, self.idx_size, BLOCK as usize + MAX_WORD + 12);
        let mut hits = Vec::new();
        while let Some((_, e)) = walk.next(self.offset64) {
            match fold_cmp(e.word, key) {
                Ordering::Less => continue,
                Ordering::Greater => break,
                Ordering::Equal => hits.push((e.word == key, String::from_utf8_lossy(e.word).into_owned(), e.offset, e.size)),
            }
        }
        // Exact spellings first, then the dictionary's order.
        hits.sort_by_key(|h| !h.0);
        let mut out = Vec::new();
        for (_, w, offset, size) in hits {
            if let Some(data) = self.read_entry(storage, offset, size) {
                let text = entry_text(&data, self.types.as_deref());
                if !text.is_empty() {
                    out.push(Entry { dictionary: self.name.clone(), word: w, text });
                }
            }
        }
        out
    }

    /// An entry's bytes from `.dict` or `.dict.dz`.
    fn read_entry(&self, storage: &mut impl Storage, offset: u64, size: u32) -> Option<Vec<u8>> {
        let size = (size as usize).min(MAX_TEXT * 4);
        if self.dz {
            let f = storage.open(&format!("{}.dict.dz", self.base))?;
            DictZip::open(f)?.read(offset, size)
        } else {
            let mut f = storage.open(&format!("{}.dict", self.base))?;
            let mut buf = vec![0; size];
            f.read_at(offset, &mut buf).ok()?;
            Some(buf)
        }
    }
}

/// The cache file for the dictionary at `base`: its path, flattened.
fn cache_key(base: &str) -> String {
    let flat: String = base.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect();
    format!("{flat}.sidx")
}

/// Walk all of `.idx` once, keeping where the first entry at or after
/// every [`BLOCK`] bytes starts.
fn build_samples(idx: impl Source, size: u64, offset64: bool) -> Option<Vec<u32>> {
    if size > u32::MAX as u64 {
        return None;
    }
    let mut samples = Vec::with_capacity((size / BLOCK) as usize + 1);
    let mut next = 0;
    let mut walk = Walker::new(idx, 0, size, 64 * 1024);
    let mut last = 0;
    while let Some((at, _)) = walk.next(offset64) {
        if at >= next {
            samples.push(at as u32);
            next = (at / BLOCK + 1) * BLOCK;
        }
        last = at;
    }
    // A walk that stops well short of the end met a broken entry.
    if samples.is_empty() || size - last > MAX_WORD as u64 + 12 {
        return None;
    }
    samples.shrink_to_fit();
    Some(samples)
}

fn encode_samples(s: &[u32], stamp: u64, size: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(21 + s.len() * 4);
    out.extend_from_slice(CACHE_MAGIC);
    out.push(CACHE_VERSION);
    out.extend_from_slice(&stamp.to_le_bytes());
    out.extend_from_slice(&size.to_le_bytes());
    for v in s {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn decode_samples(c: &[u8], stamp: u64, size: u64) -> Option<Vec<u32>> {
    if c.get(..4)? != CACHE_MAGIC || *c.get(4)? != CACHE_VERSION {
        return None;
    }
    let u64_at = |i: usize| c.get(i..i + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));
    if u64_at(5)? != stamp || u64_at(13)? != size {
        return None;
    }
    let body = &c[21..];
    if body.is_empty() || body.len() % 4 != 0 {
        return None;
    }
    Some(body.chunks_exact(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect())
}

/// A `.dict.dz`: gzip whose header lists its chunks (each `chunk_len`
/// bytes once inflated, compressed apart), so any part can be read by
/// inflating the chunks it's in.
struct DictZip<F> {
    f: F,
    chunk_len: usize,
    /// Each chunk's compressed size.
    sizes: Vec<u16>,
    /// Where the first chunk starts.
    data: u64,
}

impl<F: Source> DictZip<F> {
    fn open(mut f: F) -> Option<Self> {
        let mut h = [0u8; 12];
        f.read_at(0, &mut h).ok()?;
        let flags = h[3];
        if h[..3] != [0x1f, 0x8b, 8] || flags & 4 == 0 {
            return None;
        }
        let xlen = u16::from_le_bytes([h[10], h[11]]) as usize;
        let mut extra = vec![0; xlen];
        f.read_at(12, &mut extra).ok()?;
        // Subfields: two id bytes, a length, the data. dictzip's is "RA".
        let mut i = 0;
        let mut table = None;
        while i + 4 <= extra.len() {
            let len = u16::from_le_bytes([extra[i + 2], extra[i + 3]]) as usize;
            let body = extra.get(i + 4..i + 4 + len)?;
            if &extra[i..i + 2] == b"RA" {
                table = Some(body);
            }
            i += 4 + len;
        }
        let t = table?;
        let u16_at = |k: usize| t.get(k..k + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        let (chunk_len, count) = (u16_at(2)? as usize, u16_at(4)? as usize);
        let sizes: Vec<u16> = (0..count).map(|k| u16_at(6 + 2 * k)).collect::<Option<_>>()?;
        if chunk_len == 0 {
            return None;
        }
        // Then the file name and comment (NUL-terminated) and a header CRC.
        let mut data = 12 + xlen as u64;
        for flag in [8u8, 16] {
            if flags & flag != 0 {
                let mut buf = [0u8; 64];
                loop {
                    let n = (f.size().ok()?.saturating_sub(data) as usize).min(buf.len());
                    if n == 0 {
                        return None;
                    }
                    f.read_at(data, &mut buf[..n]).ok()?;
                    match buf[..n].iter().position(|&b| b == 0) {
                        Some(p) => {
                            data += p as u64 + 1;
                            break;
                        }
                        None => data += n as u64,
                    }
                }
            }
        }
        if flags & 2 != 0 {
            data += 2;
        }
        Some(Self { f, chunk_len, sizes, data })
    }

    /// `len` bytes from `offset` of the inflated text. Streamed through
    /// small buffers: beyond what's returned, the heap holds the inflater
    /// (its 32 KB window) and 8 KB.
    fn read(&mut self, offset: u64, len: usize) -> Option<Vec<u8>> {
        const STEP: usize = 4096;
        if len == 0 {
            return Some(Vec::new());
        }
        let cl = self.chunk_len as u64;
        let (first, last) = ((offset / cl) as usize, ((offset + len as u64 - 1) / cl) as usize);
        if last >= self.sizes.len() {
            return None;
        }
        let mut at = self.data + self.sizes[..first].iter().map(|&s| s as u64).sum::<u64>();
        let mut out = Vec::with_capacity(len);
        let mut state: Box<InflateState> = InflateState::new_boxed(DataFormat::Raw);
        let (mut input, mut output) = (vec![0u8; STEP], vec![0u8; STEP]);
        for k in first..=last {
            // What's wanted of this chunk, from its start.
            let base = k as u64 * cl;
            let (from, to) = (offset.max(base) - base, (offset + len as u64).min(base + cl) - base);
            let size = self.sizes[k] as usize;
            // Chunks end on a full flush: each inflates on its own.
            state.reset(DataFormat::Raw);
            let (mut fed, mut pos, mut filled) = (0usize, 0u64, 0..0);
            while pos < to {
                if filled.is_empty() && fed < size {
                    let n = (size - fed).min(STEP);
                    self.f.read_at(at + fed as u64, &mut input[..n]).ok()?;
                    fed += n;
                    filled = 0..n;
                }
                let r = inflate(&mut state, &input[filled.clone()], &mut output, MZFlush::None);
                match r.status {
                    Ok(_) | Err(miniz_oxide::MZError::Buf) => {}
                    Err(_) => return None,
                }
                filled.start += r.bytes_consumed;
                let got = &output[..r.bytes_written];
                let (a, b) = (from.max(pos), to.min(pos + got.len() as u64));
                if a < b {
                    out.extend_from_slice(&got[(a - pos) as usize..(b - pos) as usize]);
                }
                pos += got.len() as u64;
                if r.bytes_written == 0 && r.bytes_consumed == 0 && filled.is_empty() && fed == size {
                    break; // the chunk is shorter than it says
                }
            }
            at += size as u64;
        }
        (out.len() == len).then_some(out)
    }
}

/// An entry's definition as plain text. Each field is text (lower-case
/// type: NUL-terminated, or the rest of the entry when it's the last of a
/// `sametypesequence`) or binary (upper case: a size, then the data;
/// skipped). Markup (HTML, Pango, XDXF) goes through the EPUB parser.
fn entry_text(data: &[u8], types: Option<&[u8]>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut rest = data;
    let mut seq = types.map(|t| t.iter());
    loop {
        if rest.is_empty() {
            break;
        }
        let (ty, last) = match &mut seq {
            Some(it) => match it.next() {
                Some(&t) => (t, it.len() == 0),
                None => break,
            },
            None => {
                let t = rest[0];
                rest = &rest[1..];
                (t, false)
            }
        };
        let field;
        if ty.is_ascii_uppercase() {
            if last {
                break;
            }
            let Some(n) = rest.get(..4).map(|b| u32::from_be_bytes(b.try_into().unwrap()) as usize) else { break };
            rest = rest.get(4 + n..).unwrap_or(&[]);
            continue;
        } else if last {
            field = rest;
            rest = &[];
        } else {
            let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
            field = &rest[..end];
            rest = rest.get(end + 1..).unwrap_or(&[]);
        }
        let s = String::from_utf8_lossy(field);
        let t = match ty {
            b'h' | b'g' | b'x' => markup_text(&s),
            b't' => format!("/{}/", s.trim()),
            b'r' => continue, // resource file names
            _ => plain_text(&s),
        };
        if !t.trim().is_empty() {
            parts.push(t.trim().to_string());
        }
    }
    let mut out = parts.join("\n\n");
    if out.len() > MAX_TEXT {
        let mut cut = MAX_TEXT;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(out[..cut].rfind(char::is_whitespace).unwrap_or(cut));
        out.push('…');
    }
    out
}

/// Plain text with its line breaks kept as paragraphs.
fn plain_text(s: &str) -> String {
    let mut out = String::new();
    for l in s.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(l);
    }
    out
}

/// Markup's text: block elements become paragraphs, line breaks lines.
/// XDXF's `<k>` (the headword again) goes.
fn markup_text(s: &str) -> String {
    let mut src = String::with_capacity(s.len() + 40);
    src.push_str("<html><body><div>");
    // Fragments aren't XML: line breaks as `<br>` and stray ampersands
    // are common.
    let mut rest = s;
    while let Some(i) = rest.find(['<', '&']) {
        src.push_str(&rest[..i]);
        rest = &rest[i..];
        if let Some(r) = rest.strip_prefix("<k>") {
            rest = r.find("</k>").map_or(r, |e| &r[e + 4..]);
        } else if rest.starts_with('&') && !rest[1..].split(';').next().is_some_and(|e| e.len() < 10 && !e.contains([' ', '&', '<'])) {
            src.push_str("&amp;");
            rest = &rest[1..];
        } else if let Some(r) = rest.strip_prefix("<br>").or_else(|| rest.strip_prefix("<BR>")) {
            src.push_str("<br/>");
            rest = r;
        } else {
            src.push_str(&rest[..1]);
            rest = &rest[1..];
        }
    }
    src.push_str(rest);
    src.push_str("</div></body></html>");
    let ch = Chapter::parse(&src, "");
    let mut out = String::new();
    for b in &ch.blocks {
        let t = b.text.trim();
        if t.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.extend(t.chars().filter(|&c| c != inkfall_epub::content::OBJECT));
    }
    out
}

/// The dictionaries on the card, by name: `dictionaries/*.ifo` and
/// `dictionaries/*/*.ifo`. Opening one the first time builds its sparse
/// index (reading its whole `.idx` once).
pub fn find(storage: &mut impl Storage) -> Vec<Dictionary> {
    let mut bases = Vec::new();
    for name in storage.list_dir(FOLDER) {
        if let Some(dir) = name.strip_suffix('/') {
            let sub = format!("{FOLDER}/{dir}");
            for inner in storage.list_dir(&sub) {
                if let Some(b) = inner.strip_suffix(".ifo") {
                    bases.push(format!("{sub}/{b}"));
                }
            }
        } else if let Some(b) = name.strip_suffix(".ifo") {
            bases.push(format!("{FOLDER}/{b}"));
        }
    }
    let mut out: Vec<Dictionary> = bases.iter().filter_map(|b| Dictionary::open(storage, b)).collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

/// A word picked on the page, and the words beside it (for phrases such as
/// "ice cream").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picked {
    /// The word: letters, digits and apostrophes inside it.
    pub word: String,
    /// The word with the parts it's hyphenated to ("sea-going"), if any.
    pub compound: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// What to look up for `p`, in order: the hyphenated compound, the word
/// as it is, its dictionary forms by English endings, then phrases with
/// the words beside it. Case is ignored by the lookup itself (exact
/// spellings come first), so lower case isn't a separate step.
pub fn candidates(p: &Picked) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: String| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };
    if let Some(c) = &p.compound {
        add(normalize(c));
    }
    let w = normalize(&p.word);
    add(w.clone());
    for f in base_forms(&w) {
        add(f);
    }
    if let Some(b) = &p.before {
        add(format!("{} {}", normalize(b), w));
    }
    if let Some(a) = &p.after {
        add(format!("{} {}", w, normalize(a)));
    }
    out
}

/// Curly apostrophes as straight ones, soft hyphens gone.
fn normalize(w: &str) -> String {
    w.chars().filter(|&c| c != '\u{ad}').map(|c| if c == '’' { '\'' } else { c }).collect()
}

/// Dictionary forms of an inflected English word, most likely first:
/// possessives, plurals, past tenses, -ing, comparatives and -ly.
pub fn base_forms(word: &str) -> Vec<String> {
    let lower = word.to_lowercase();
    let w = lower.as_str();
    let mut out = Vec::new();
    let mut push = |s: &str| {
        if s.chars().count() >= 2 && s != w && !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    };
    if let Some(s) = w.strip_suffix("'s").or_else(|| w.strip_suffix("s'")) {
        push(s);
    }
    // Stems with a doubled last consonant ("stopp" -> "stop").
    let undouble = |s: &str| -> Option<String> {
        let b = s.as_bytes();
        let n = b.len();
        (n >= 3 && b[n - 1] == b[n - 2] && !matches!(b[n - 1], b'a' | b'e' | b'i' | b'o' | b'u' | b'l' | b's' | b'z')).then(|| s[..n - 1].to_string())
    };
    let stem = |s: &str, out: &mut dyn FnMut(&str)| {
        out(s);
        out(&format!("{s}e"));
        if let Some(u) = undouble(s) {
            out(&u);
        }
    };
    if let Some(s) = w.strip_suffix("ies") {
        push(&format!("{s}y"));
    }
    if let Some(s) = w.strip_suffix("es") {
        push(s);
    }
    if let Some(s) = w.strip_suffix('s')
        && !s.ends_with('s')
    {
        push(s);
    }
    if let Some(s) = w.strip_suffix("ied") {
        push(&format!("{s}y"));
    }
    if let Some(s) = w.strip_suffix("ed") {
        stem(s, &mut push);
    }
    if let Some(s) = w.strip_suffix("ing") {
        stem(s, &mut push);
    }
    if let Some(s) = w.strip_suffix("ier").or_else(|| w.strip_suffix("iest")).or_else(|| w.strip_suffix("ily")) {
        push(&format!("{s}y"));
    }
    if let Some(s) = w.strip_suffix("est").or_else(|| w.strip_suffix("er")) {
        stem(s, &mut push);
    }
    if let Some(s) = w.strip_suffix("ly") {
        push(s);
    }
    out
}

/// Look `p` up in `dicts`: the entries for the first candidate (see
/// [`candidates`]) any of them has, from every dictionary that has it.
pub fn look_up(dicts: &[Dictionary], storage: &mut impl Storage, p: &Picked) -> Vec<Entry> {
    for c in candidates(p) {
        let found: Vec<Entry> = dicts.iter().flat_map(|d| d.look_up(storage, &c)).collect();
        if !found.is_empty() {
            return found;
        }
    }
    Vec::new()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use alloc::collections::BTreeMap;

    /// A StarDict dictionary from (headword, definition) pairs: its files,
    /// named `base.*`. `chunk`: as a `.dict.dz` with chunks that long.
    pub(crate) fn stardict(base: &str, name: &str, words: &[(&str, &str)], types: &str, chunk: Option<usize>) -> Vec<(String, Vec<u8>)> {
        let mut sorted: Vec<_> = words.to_vec();
        sorted.sort_by(|a, b| stardict_cmp(a.0.as_bytes(), b.0.as_bytes()));
        let (mut idx, mut dict) = (Vec::new(), Vec::new());
        for (w, d) in &sorted {
            idx.extend_from_slice(w.as_bytes());
            idx.push(0);
            idx.extend_from_slice(&(dict.len() as u32).to_be_bytes());
            idx.extend_from_slice(&(d.len() as u32).to_be_bytes());
            dict.extend_from_slice(d.as_bytes());
        }
        let ifo = format!("StarDict's dict ifo file\nversion=2.4.2\nwordcount={}\nidxfilesize={}\nbookname={name}\nsametypesequence={types}\n", sorted.len(), idx.len());
        let mut out = vec![(format!("{base}.ifo"), ifo.into_bytes()), (format!("{base}.idx"), idx)];
        match chunk {
            None => out.push((format!("{base}.dict"), dict)),
            Some(n) => out.push((format!("{base}.dict.dz"), dictzip(&dict, n))),
        }
        out
    }

    /// `data` as dictzip: raw deflate, a full flush after every `n` bytes.
    fn dictzip(data: &[u8], n: usize) -> Vec<u8> {
        use miniz_oxide::deflate::{core::CompressorOxide, stream::deflate};
        let mut c = CompressorOxide::default();
        c.set_format_and_level(DataFormat::Raw, 6);
        let mut chunks = Vec::new();
        for part in data.chunks(n) {
            let mut out = vec![0u8; part.len() + 1024];
            let r = deflate(&mut c, part, &mut out, MZFlush::Full);
            assert_eq!(r.bytes_consumed, part.len());
            out.truncate(r.bytes_written);
            chunks.push(out);
        }
        let mut ra = Vec::new();
        ra.extend_from_slice(&1u16.to_le_bytes());
        ra.extend_from_slice(&(n as u16).to_le_bytes());
        ra.extend_from_slice(&(chunks.len() as u16).to_le_bytes());
        for c in &chunks {
            ra.extend_from_slice(&(c.len() as u16).to_le_bytes());
        }
        let mut f = vec![0x1f, 0x8b, 8, 4 | 8, 0, 0, 0, 0, 2, 3];
        f.extend_from_slice(&((ra.len() + 4) as u16).to_le_bytes());
        f.extend_from_slice(b"RA");
        f.extend_from_slice(&(ra.len() as u16).to_le_bytes());
        f.extend_from_slice(&ra);
        f.extend_from_slice(b"test.dict\0");
        for c in chunks {
            f.extend_from_slice(&c);
        }
        f
    }

    /// A card in memory.
    #[derive(Default)]
    pub(crate) struct Card {
        pub files: BTreeMap<String, Vec<u8>>,
        pub cache: BTreeMap<String, Vec<u8>>,
    }

    impl Storage for Card {
        type File = Vec<u8>;
        fn list_books(&mut self) -> Vec<String> {
            Vec::new()
        }
        fn read(&mut self, name: &str) -> Option<Vec<u8>> {
            self.files.get(name).cloned()
        }
        fn open(&mut self, name: &str) -> Option<Vec<u8>> {
            self.files.get(name).cloned()
        }
        fn list_dir(&mut self, dir: &str) -> Vec<String> {
            list_in(self.files.keys(), dir)
        }
        fn read_cache(&mut self, key: &str) -> Option<Vec<u8>> {
            self.cache.get(key).cloned()
        }
        fn write_cache(&mut self, key: &str, data: &[u8]) {
            self.cache.insert(key.to_string(), data.to_vec());
        }
    }

    /// What's in folder `dir`, from every file's path (as `list_dir`).
    pub(crate) fn list_in<'a>(paths: impl Iterator<Item = &'a String>, dir: &str) -> Vec<String> {
        let mut out: Vec<String> = paths
            .filter_map(|p| p.strip_prefix(dir)?.strip_prefix('/'))
            .map(|r| match r.split_once('/') {
                Some((d, _)) => format!("{d}/"),
                None => r.to_string(),
            })
            .collect();
        out.dedup();
        out
    }

    fn card(files: Vec<(String, Vec<u8>)>) -> Card {
        Card { files: files.into_iter().collect(), ..Card::default() }
    }

    fn many() -> Vec<(String, String)> {
        // Enough words for many blocks.
        (0..6000).map(|i| (format!("word{i:05}"), format!("Definition number {i}."))).collect()
    }

    #[test]
    fn finds_every_word_in_a_big_dictionary_plain_and_dictzip() {
        let owned = many();
        let mut words: Vec<(&str, &str)> = owned.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        words.extend([("Whale", "A large sea mammal."), ("whale", "To hunt whales."), ("WHALE", "Shouting."), ("éclair", "A pastry.")]);
        for chunk in [None, Some(4000), Some(65000)] {
            let mut c = card(stardict("dictionaries/big/big", "Big", &words, "m", chunk));
            let d = find(&mut c);
            assert_eq!(d.len(), 1);
            assert!(d[0].samples.len() > 20, "{} blocks", d[0].samples.len());
            for (w, def) in owned.iter().step_by(97) {
                let e = d[0].look_up(&mut c, w);
                assert_eq!(e, vec![Entry { dictionary: "Big".into(), word: w.clone(), text: def.clone() }], "{w} ({chunk:?})");
            }
            let cases: Vec<String> = d[0].look_up(&mut c, "whale").into_iter().map(|e| e.text).collect();
            assert_eq!(cases[0], "To hunt whales.", "the exact spelling first");
            assert_eq!(cases.len(), 3);
            assert_eq!(d[0].look_up(&mut c, "Whale")[0].text, "A large sea mammal.");
            assert_eq!(d[0].look_up(&mut c, "éclair")[0].text, "A pastry.");
            assert!(d[0].look_up(&mut c, "word99999").is_empty());
            assert!(d[0].look_up(&mut c, "aardvark").is_empty());
            assert!(d[0].look_up(&mut c, "zzz").is_empty());
        }
    }

    #[test]
    fn the_sparse_index_is_cached_and_rebuilt_when_the_idx_changes() {
        let mut c = card(stardict("dictionaries/a", "A", &[("cat", "A small feline.")], "m", None));
        let first = find(&mut c);
        assert_eq!(c.cache.len(), 1);
        let key = c.cache.keys().next().unwrap().clone();
        assert_eq!(decode_samples(&c.cache[&key], first[0].idx_size, first[0].idx_size), Some(first[0].samples.clone()));
        // A new .idx (another size) isn't read with the old samples.
        for (k, v) in stardict("dictionaries/a", "A", &[("cat", "A small feline."), ("dog", "A canine.")], "m", None) {
            c.files.insert(k, v);
        }
        let d = find(&mut c);
        assert_eq!(d[0].look_up(&mut c, "dog")[0].text, "A canine.");
    }

    #[test]
    fn entries_in_html_and_with_typed_fields_read_as_text() {
        let html = "<b>run</b> <i>verb</i><br>1. To move fast &amp; far.<br>2. To flow & spill.<div>Also: <k>run</k>ran</div>";
        let mut c = card(stardict("dictionaries/h", "H", &[("run", html)], "h", None));
        let d = find(&mut c);
        assert_eq!(d[0].look_up(&mut c, "run")[0].text, "run verb\n1. To move fast & far.\n2. To flow & spill.\nAlso: ran");
        // No sametypesequence: a type byte before each field.
        let typed = entry_text(b"tr\xc9\x99n\0mTo move fast.\0", None);
        assert_eq!(typed, "/r\u{259}n/\n\nTo move fast.");
        let with_binary = entry_text(b"P\0\0\0\x03abcmText.\0", None);
        assert_eq!(with_binary, "Text.");
    }

    #[test]
    fn several_dictionaries_and_candidates() {
        let mut files = stardict("dictionaries/en/en", "English", &[("stop", "To halt."), ("ice cream", "A frozen dessert."), ("sea-going", "Made for the sea."), ("whale", "A big mammal.")], "m", None);
        files.extend(stardict("dictionaries/more", "Another", &[("whale", "Cetacean."), ("happy", "Glad.")], "m", Some(10)));
        let mut c = card(files);
        let d = find(&mut c);
        assert_eq!(d.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), ["Another", "English"]);
        let pick = |w: &str| Picked { word: w.into(), ..Picked::default() };
        let texts = |p: &Picked, c: &mut Card| look_up(&d, c, p).into_iter().map(|e| format!("{}: {}", e.dictionary, e.text)).collect::<Vec<_>>();
        assert_eq!(texts(&pick("Whales"), &mut c), ["Another: Cetacean.", "English: A big mammal."]);
        assert_eq!(texts(&pick("stopped"), &mut c), ["English: To halt."]);
        assert_eq!(texts(&pick("happiest"), &mut c), ["Another: Glad."]);
        assert_eq!(texts(&pick("whale’s"), &mut c), ["Another: Cetacean.", "English: A big mammal."]);
        let ice = Picked { word: "ice".into(), after: Some("cream".into()), ..Picked::default() };
        assert_eq!(texts(&ice, &mut c), ["English: A frozen dessert."]);
        let sea = Picked { word: "sea".into(), compound: Some("sea-going".into()), ..Picked::default() };
        assert_eq!(texts(&sea, &mut c), ["English: Made for the sea."]);
        assert!(texts(&pick("xyzzy"), &mut c).is_empty());
    }

    /// Lookups in a dictionary the size of WordNet's (150,000 headwords,
    /// dictzip), counting what's read from the card:
    /// `cargo test --release -p inkfall-core lookup_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn lookup_speed() {
        use std::{cell::Cell, rc::Rc, time::Instant};
        #[derive(Clone)]
        struct Counted(Rc<Vec<u8>>, Rc<Cell<(u32, u64)>>);
        impl Source for Counted {
            fn size(&mut self) -> Result<u64, inkfall_epub::Error> {
                Ok(self.0.len() as u64)
            }
            fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), inkfall_epub::Error> {
                let (n, b) = self.1.get();
                self.1.set((n + 1, b + buf.len() as u64));
                self.0.as_slice().read_at(offset, buf)
            }
        }
        struct Disk(BTreeMap<String, Rc<Vec<u8>>>, BTreeMap<String, Vec<u8>>, Rc<Cell<(u32, u64)>>);
        impl Storage for Disk {
            type File = Counted;
            fn list_books(&mut self) -> Vec<String> {
                Vec::new()
            }
            fn read(&mut self, name: &str) -> Option<Vec<u8>> {
                self.0.get(name).map(|d| d.to_vec())
            }
            fn open(&mut self, name: &str) -> Option<Counted> {
                self.0.get(name).map(|d| Counted(d.clone(), self.2.clone()))
            }
            fn list_dir(&mut self, dir: &str) -> Vec<String> {
                list_in(self.0.keys(), dir)
            }
            fn read_cache(&mut self, key: &str) -> Option<Vec<u8>> {
                self.1.get(key).cloned()
            }
            fn write_cache(&mut self, key: &str, data: &[u8]) {
                self.1.insert(key.into(), data.to_vec());
            }
        }
        let owned: Vec<(String, String)> = (0..150_000u32)
            .map(|i| {
                let w: String = (0..6).map(|k| (b'a' + ((i.wrapping_mul(2654435761) >> (k * 4)) % 26) as u8) as char).collect();
                (format!("{w}{i}"), format!("Definition {i}: ").repeat(8))
            })
            .collect();
        let words: Vec<(&str, &str)> = owned.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let files = stardict("dictionaries/big/big", "Big", &words, "m", Some(58315));
        let io = Rc::new(Cell::new((0, 0)));
        let mut card = Disk(files.into_iter().map(|(k, v)| (k, Rc::new(v))).collect(), BTreeMap::new(), io.clone());
        let t = Instant::now();
        let d = find(&mut card);
        println!("first open (builds the sparse index): {:?}, {} samples ({} bytes)", t.elapsed(), d[0].samples.len(), d[0].samples.len() * 4);
        let t = Instant::now();
        let d = find(&mut card);
        println!("opening again (from the cache): {:?}", t.elapsed());
        io.set((0, 0));
        let n = 300;
        let t = Instant::now();
        for (w, def) in owned.iter().step_by(owned.len() / n) {
            assert_eq!(d[0].look_up(&mut card, w)[0].text, def.trim());
        }
        let (reads, bytes) = io.get();
        println!("lookup: {:?} each, {} reads and {} bytes from the card", t.elapsed() / n as u32, reads / n as u32, bytes / n as u64);
    }

    #[test]
    fn base_forms_cover_common_endings() {
        let has = |w: &str, f: &str| assert!(base_forms(w).iter().any(|x| x == f), "{w} -> {f}: {:?}", base_forms(w));
        has("whales", "whale");
        has("boxes", "box");
        has("cities", "city");
        has("carried", "carry");
        has("walked", "walk");
        has("hoped", "hope");
        has("running", "run");
        has("making", "make");
        has("bigger", "big");
        has("happiest", "happy");
        has("quickly", "quick");
        has("Ishmael's", "ishmael");
        assert!(!base_forms("glass").contains(&"glas".to_string()));
    }
}
