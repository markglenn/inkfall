//! The auto-hinter's styles for glyphs only GSUB reaches, as FreeType
//! works them out when built with HarfBuzz.
//!
//! FreeType's auto-hinter picks each glyph's hinting by its script. Without
//! HarfBuzz it knows a glyph's script only from the character map, so a
//! glyph no character maps to (the "ff" and "ffi" ligatures, contextual
//! alternates, arrows made from "->") gets no hinting at all: soft stems,
//! crossbars off the x-height. With HarfBuzz, it follows the font's
//! substitutions from each script's characters (HarfBuzz's "closure") and
//! hints every glyph reached like that script's letters.
//!
//! The device's FreeType has no HarfBuzz, so this does the same with
//! ttf-parser: [`assign`] follows `af_face_globals_compute_style_coverage`
//! and `af_shaper_get_coverage_hb` (FreeType 2.15) for the default coverage
//! of each script, and the closure follows
//! `hb_ot_layout_lookups_substitute_closure` (HarfBuzz 11): the same glyphs
//! reached, in the same order, so the same glyphs end up in each style.
//!
//! Not done: the styles of OpenType features (small caps, superscripts,
//! ...). Their hinting also needs shaping while measuring blue zones, which
//! FreeType only does with HarfBuzz; their glyphs keep the default style.
//! Of the characters Inkfall makes, that changes superscript digits in
//! fonts with a `sups` feature by a pixel at some sizes.

use alloc::{vec, vec::Vec};

use rustybuzz::ttf_parser::{
    self, GlyphId, Tag,
    gsub::SubstitutionSubtable,
    opentype_layout::{ChainedContextLookup, ClassDefinition, ContextLookup, Coverage, LayoutTable, SequenceLookupRecord},
};

/// HarfBuzz's limits (`HB_CLOSURE_MAX_STAGES`, `HB_MAX_NESTING_LEVEL`,
/// `HB_MAX_LOOKUP_VISIT_COUNT`).
const MAX_STAGES: u32 = 12;
const MAX_NESTING: u32 = 64;
const MAX_LOOKUP_VISITS: u32 = 35000;

/// One of the auto-hinter's styles (see `freetype_nostd::autohint_styles`).
#[derive(Clone, Copy, Debug)]
pub struct Style<'a> {
    pub script: &'a str,
    pub default_coverage: bool,
}

const STYLE_MASK: u16 = 0x1FFF;

/// Give the glyphs left unhinted (style `fallback`, not reached by the
/// character map) the style HarfBuzz's closure would: for each script's
/// default style in order, the glyphs its lookups reach from the glyphs
/// already in it; last, the default script's (Latin's) again with the
/// `DFLT` script's lookups too. `map` is the auto-hinter's glyph-to-style
/// map for `font`; `default` is the default script's default style.
pub fn assign(font: &[u8], map: &mut [u16], styles: &[Style], fallback: u16, default: u16) {
    let Ok(face) = ttf_parser::Face::parse(font, 0) else { return };
    let Some(gsub) = face.tables().gsub else { return };
    let num_glyphs = (map.len() as u32).min(face.number_of_glyphs() as u32);
    let variations = feature_variations(face.raw_face().table(Tag::from_bytes(b"GSUB")));
    // FreeType gives unassigned glyphs the fallback style once it's done;
    // they're those with it and no flags (the fallback script's own glyphs
    // have the cmap flag). What this assigns, it takes off.
    let mut unassigned = Set::new(num_glyphs);
    for (g, &s) in map.iter().enumerate().take(num_glyphs as usize) {
        if s == fallback {
            unassigned.insert(g as u32);
        }
    }
    let mut cover = |style: u16, tags: &[Tag]| {
        let lookups = collect_lookups(&gsub, &variations, tags);
        if lookups.is_empty() {
            return;
        }
        let mut glyphs = Set::new(num_glyphs);
        for (g, &s) in map.iter().enumerate().take(num_glyphs as usize) {
            if s & STYLE_MASK == style && !unassigned.has(g as u32) {
                glyphs.insert(g as u32);
            }
        }
Closure::new(&gsub, num_glyphs, &mut glyphs).run(&lookups);
        for g in glyphs.iter() {
            if unassigned.has(g) {
                map[g as usize] = style;
                unassigned.remove(g);
            }
        }
    };
    for (i, s) in styles.iter().enumerate() {
        if s.default_coverage {
            let tags = script_tags(s.script);
            if tags.first() != Some(&DFLT) && !tags.is_empty() {
                cover(i as u16, &tags);
            }
        }
    }
    let Some(d) = styles.get(default as usize) else { return };
    let mut tags = script_tags(d.script);
    if tags.is_empty() {
        tags.push(DFLT);
    } else if tags.len() == 1 {
        tags.push(DFLT);
    } else if tags[1] != DFLT {
        tags.truncate(2);
        tags.push(DFLT);
    }
    cover(default, &tags);
}

const DFLT: Tag = Tag::from_bytes(b"DFLT");

/// HarfBuzz's OpenType script tags for one of FreeType's scripts
/// (`hb_ot_tags_from_script_and_language`, at most three), by FreeType's
/// short name; none for FreeType's own pseudo-scripts.
fn script_tags(script: &str) -> Vec<Tag> {
    let indic = |new3: &[u8; 4], new2: &[u8; 4], old: &[u8; 4]| vec![Tag::from_bytes(new3), Tag::from_bytes(new2), Tag::from_bytes(old)];
    match script {
        // HB_SCRIPT_INVALID in FreeType's table: Latin subscripts and
        // superscripts, Khmer symbols, Georgian Khutsuri, no script.
        "latb" | "latp" | "khms" | "geok" | "none" => Vec::new(),
        "beng" => indic(b"bng3", b"bng2", b"beng"),
        "deva" => indic(b"dev3", b"dev2", b"deva"),
        "gujr" => indic(b"gjr3", b"gjr2", b"gujr"),
        "guru" => indic(b"gur3", b"gur2", b"guru"),
        "knda" => indic(b"knd3", b"knd2", b"knda"),
        "mlym" => indic(b"mlm3", b"mlm2", b"mlym"),
        "orya" => indic(b"ory3", b"ory2", b"orya"),
        "taml" => indic(b"tml3", b"tml2", b"taml"),
        "telu" => indic(b"tel3", b"tel2", b"telu"),
        "mymr" => vec![Tag::from_bytes(b"mym2"), Tag::from_bytes(b"mymr")],
        "lao" => vec![Tag::from_bytes(b"lao ")],
        "nkoo" => vec![Tag::from_bytes(b"nko ")],
        "vaii" => vec![Tag::from_bytes(b"vai ")],
        s if s.len() == 4 => vec![Tag::from_bytes(s.as_bytes().try_into().unwrap())],
        _ => Vec::new(),
    }
}

/// `FeatureVariations`' substitutions: (feature index, its lookups) for
/// every record, as `hb_ot_layout_collect_lookups` adds them.
fn feature_variations(gsub: Option<&[u8]>) -> Vec<(u16, Vec<u16>)> {
    fn u16_at(d: &[u8], at: usize) -> Option<u16> {
        Some(u16::from_be_bytes(d.get(at..at + 2)?.try_into().ok()?))
    }
    fn u32_at(d: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_be_bytes(d.get(at..at + 4)?.try_into().ok()?))
    }
    let parse = |d: &[u8]| -> Option<Vec<(u16, Vec<u16>)>> {
        if u16_at(d, 0)? != 1 || u16_at(d, 2)? < 1 {
            return None;
        }
        let fv = u32_at(d, 10)? as usize;
        if fv == 0 {
            return None;
        }
        let fvd = d.get(fv..)?;
        let mut out = Vec::new();
        for r in 0..u32_at(fvd, 4)? as usize {
            let subst = u32_at(fvd, 8 + r * 8 + 4)? as usize;
            let Some(sd) = fvd.get(subst..) else { continue };
            for k in 0..u16_at(sd, 4)? as usize {
                let feature = u16_at(sd, 6 + k * 6)?;
                let Some(fd) = sd.get(u32_at(sd, 6 + k * 6 + 2)? as usize..) else { continue };
                let lookups = (0..u16_at(fd, 2)? as usize).filter_map(|j| u16_at(fd, 4 + j * 2)).collect();
                out.push((feature, lookups));
            }
        }
        Some(out)
    };
    gsub.and_then(parse).unwrap_or_default()
}

/// The lookups of every feature (and required feature) of every language
/// of the scripts `tags` (those the font has), with their variations'
/// substitutes: `hb_ot_layout_collect_lookups` with no languages or
/// features given. Sorted.
fn collect_lookups(table: &LayoutTable, variations: &[(u16, Vec<u16>)], tags: &[Tag]) -> Vec<u16> {
    let mut features = Vec::new();
    let mut seen_scripts = Vec::new();
    for &tag in tags {
        let Some(index) = table.scripts.index(tag) else { continue };
        if seen_scripts.contains(&index) {
            continue;
        }
        seen_scripts.push(index);
        let Some(script) = table.scripts.get(index) else { continue };
        let langs = script.default_language.into_iter().chain(script.languages);
        for lang in langs {
            features.extend(lang.required_feature);
            features.extend(lang.feature_indices);
        }
    }
    let mut lookups = Vec::new();
    for &f in &features {
        if let Some(feature) = table.features.get(f) {
            lookups.extend(feature.lookup_indices);
        }
    }
    for (f, l) in variations {
        if features.contains(f) {
            lookups.extend(l);
        }
    }
    lookups.sort_unstable();
    lookups.dedup();
    lookups
}

/// A set of glyph indices below a bound: a bit set.
#[derive(Clone, PartialEq, Eq)]
struct Set {
    words: Vec<u64>,
    population: u32,
}

impl Set {
    fn new(bound: u32) -> Self {
        Self { words: vec![0; (bound as usize).div_ceil(64)], population: 0 }
    }

    fn has(&self, g: u32) -> bool {
        self.words.get(g as usize / 64).is_some_and(|w| w >> (g % 64) & 1 != 0)
    }

    /// Adds `g` if it's below the bound (glyphs past it are dropped, as
    /// HarfBuzz drops glyphs past the font's).
    fn insert(&mut self, g: u32) {
        if let Some(w) = self.words.get_mut(g as usize / 64) {
            let bit = 1 << (g % 64);
            if *w & bit == 0 {
                *w |= bit;
                self.population += 1;
            }
        }
    }

    fn remove(&mut self, g: u32) {
        if let Some(w) = self.words.get_mut(g as usize / 64) {
            let bit = 1 << (g % 64);
            if *w & bit != 0 {
                *w &= !bit;
                self.population -= 1;
            }
        }
    }

    fn clear(&mut self) {
        self.words.iter_mut().for_each(|w| *w = 0);
        self.population = 0;
    }

    fn union(&mut self, other: &Set) {
        for (a, b) in self.words.iter_mut().zip(&other.words) {
            *a |= b;
        }
        self.population = self.words.iter().map(|w| w.count_ones()).sum();
    }

    fn is_subset(&self, of: &Set) -> bool {
        self.words.iter().zip(&of.words).all(|(a, b)| a & !b == 0)
    }

    fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.words.iter().enumerate().flat_map(|(i, &w)| {
            let mut w = w;
            core::iter::from_fn(move || {
                (w != 0).then(|| {
                    let b = w.trailing_zeros();
                    w &= w - 1;
                    i as u32 * 64 + b
                })
            })
        })
    }
}

/// A coverage table's glyphs, with their coverage indices, in order.
fn coverage_glyphs<'a>(c: &Coverage<'a>) -> impl Iterator<Item = (u32, u16)> + 'a {
    let (list, ranges) = match *c {
        Coverage::Format1 { glyphs } => (Some(glyphs), None),
        Coverage::Format2 { records } => (None, Some(records)),
    };
    let singles = list.into_iter().flat_map(|l| l.into_iter().enumerate().map(|(i, g)| (g.0 as u32, i as u16)));
    let ranges = ranges.into_iter().flat_map(|r| {
        r.into_iter().flat_map(|rec| (rec.start.0 as u32..=rec.end.0 as u32).map(move |g| (g, rec.value.wrapping_add((g - rec.start.0 as u32) as u16))))
    });
    singles.chain(ranges)
}

fn coverage_intersects(c: &Coverage, glyphs: &Set) -> bool {
    coverage_glyphs(c).any(|(g, _)| glyphs.has(g))
}

/// `c`'s glyphs in `glyphs`.
fn coverage_intersect(c: &Coverage, glyphs: &Set, bound: u32) -> Set {
    let mut out = Set::new(bound);
    for (g, _) in coverage_glyphs(c) {
        if glyphs.has(g) {
            out.insert(g);
        }
    }
    out
}

fn class_intersects(cd: &ClassDefinition, glyphs: &Set, class: u16) -> bool {
    glyphs.iter().any(|g| cd.get(GlyphId(g as u16)) == class)
}

fn class_glyphs(cd: &ClassDefinition, glyphs: &Set, class: u16, out: &mut Set) {
    for g in glyphs.iter() {
        if cd.get(GlyphId(g as u16)) == class {
            out.insert(g);
        }
    }
}

/// How a context rule names its input: glyphs, classes or coverages.
#[derive(Clone, Copy)]
enum Input<'a> {
    Glyphs,
    Classes(ClassDefinition<'a>),
    Coverages,
}

/// HarfBuzz's `hb_closure_context_t`, for GSUB.
struct Closure<'a, 't> {
    gsub: &'t LayoutTable<'a>,
    bound: u32,
    glyphs: &'t mut Set,
    output: Set,
    active: Vec<Set>,
    done_count: Vec<Option<u32>>,
    done_set: Vec<Option<Set>>,
    visits: u32,
    nesting_left: u32,
}

impl<'a, 't> Closure<'a, 't> {
    fn new(gsub: &'t LayoutTable<'a>, bound: u32, glyphs: &'t mut Set) -> Self {
        let n = gsub.lookups.len() as usize;
        Self {
            gsub,
            bound,
            glyphs,
            output: Set::new(bound),
            active: Vec::new(),
            done_count: vec![None; n],
            done_set: vec![None; n],
            visits: 0,
            nesting_left: MAX_NESTING,
        }
    }

    /// `hb_ot_layout_lookups_substitute_closure`.
    fn run(&mut self, lookups: &[u16]) {
        let mut stage = 0;
        loop {
            self.visits = 0;
            let before = self.glyphs.population;
            for &l in lookups {
                self.closure_lookup(l);
            }
            let again = stage <= MAX_STAGES && before != self.glyphs.population;
            stage += 1;
            if !again {
                break;
            }
        }
    }

    fn parent_active(&self) -> &Set {
        self.active.last().unwrap_or(self.glyphs)
    }

    fn previous_parent_active(&self) -> &Set {
        match self.active.len() {
            0 | 1 => self.glyphs,
            n => &self.active[n - 2],
        }
    }

    fn lookup_limit_exceeded(&self) -> bool {
        self.visits > MAX_LOOKUP_VISITS
    }

    fn should_visit(&mut self, lookup: u16) -> bool {
        let over = self.visits > MAX_LOOKUP_VISITS;
        self.visits += 1;
        !over && !self.is_done(lookup)
    }

    fn is_done(&mut self, lookup: u16) -> bool {
        let i = lookup as usize;
        if i >= self.done_count.len() {
            return true;
        }
        if self.done_count[i] != Some(self.glyphs.population) {
            self.done_count[i] = Some(self.glyphs.population);
            match &mut self.done_set[i] {
                Some(s) => s.clear(),
                none => *none = Some(Set::new(self.bound)),
            }
        }
        let active = self.active.last().unwrap_or(self.glyphs).clone();
        let covered = self.done_set[i].as_mut().unwrap();
        if active.is_subset(covered) {
            return true;
        }
        covered.union(&active);
        false
    }

    /// `SubstLookup::closure`: a lookup from the list, then the glyphs it
    /// made join the set.
    fn closure_lookup(&mut self, lookup: u16) {
        if !self.should_visit(lookup) {
            return;
        }
        self.dispatch(lookup);
        // flush
        let out = core::mem::replace(&mut self.output, Set::new(self.bound));
        self.glyphs.union(&out);
        self.active.clear();
    }

    /// `dispatch_closure_recurse_func`: a lookup a context rule calls.
    fn recurse(&mut self, lookup: u16, covered: &mut Set, seq: u16, end: u16) {
        if self.nesting_left == 0 {
            return;
        }
        self.nesting_left -= 1;
        if self.should_visit(lookup) {
            if self.may_have_non_1to1(lookup) {
                // hb_set_add_range: both ends.
                for i in seq..=end {
                    covered.insert(i as u32);
                }
            }
            self.dispatch(lookup);
        }
        self.nesting_left += 1;
    }

    fn subtables(&self, lookup: u16) -> Vec<SubstitutionSubtable<'a>> {
        let Some(l) = self.gsub.lookups.get(lookup) else { return Vec::new() };
        (0..l.subtables.len()).filter_map(|i| l.subtables.get::<SubstitutionSubtable>(i)).collect()
    }

    fn may_have_non_1to1(&self, lookup: u16) -> bool {
        self.subtables(lookup).iter().any(|s| {
            matches!(s, SubstitutionSubtable::Multiple(_) | SubstitutionSubtable::Ligature(_) | SubstitutionSubtable::Context(_) | SubstitutionSubtable::ChainContext(_))
        })
    }

    fn dispatch(&mut self, lookup: u16) {
        for sub in self.subtables(lookup) {
            self.closure_subtable(&sub);
        }
    }

    fn closure_subtable(&mut self, sub: &SubstitutionSubtable<'a>) {
        use rustybuzz::ttf_parser::gsub::SingleSubstitution;
        match sub {
            SubstitutionSubtable::Single(SingleSubstitution::Format1 { coverage, delta }) => {
                let hits: Vec<u32> = coverage_glyphs(coverage).filter(|&(g, _)| self.parent_active().has(g)).map(|(g, _)| g).collect();
                for g in hits {
                    self.output.insert((g as i32 + *delta as i32) as u32 & 0xFFFF);
                }
            }
            SubstitutionSubtable::Single(SingleSubstitution::Format2 { coverage, substitutes }) => {
                let hits: Vec<u16> = coverage_glyphs(coverage).filter(|&(g, _)| self.parent_active().has(g)).map(|(_, i)| i).collect();
                for i in hits {
                    if let Some(s) = substitutes.get(i) {
                        self.output.insert(s.0 as u32);
                    }
                }
            }
            SubstitutionSubtable::Multiple(m) => {
                let hits: Vec<u16> = coverage_glyphs(&m.coverage).filter(|&(g, _)| self.parent_active().has(g)).map(|(_, i)| i).collect();
                for i in hits {
                    if let Some(seq) = m.sequences.get(i) {
                        for g in seq.substitutes {
                            self.output.insert(g.0 as u32);
                        }
                    }
                }
            }
            SubstitutionSubtable::Alternate(a) => {
                let hits: Vec<u16> = coverage_glyphs(&a.coverage).filter(|&(g, _)| self.parent_active().has(g)).map(|(_, i)| i).collect();
                for i in hits {
                    if let Some(set) = a.alternate_sets.get(i) {
                        for g in set.alternates {
                            self.output.insert(g.0 as u32);
                        }
                    }
                }
            }
            SubstitutionSubtable::Ligature(l) => {
                let hits: Vec<u16> = coverage_glyphs(&l.coverage).filter(|&(g, _)| self.parent_active().has(g)).map(|(_, i)| i).collect();
                for i in hits {
                    let Some(set) = l.ligature_sets.get(i) else { continue };
                    for lig in set {
                        if lig.components.into_iter().all(|c| self.glyphs.has(c.0 as u32)) {
                            self.output.insert(lig.glyph.0 as u32);
                        }
                    }
                }
            }
            SubstitutionSubtable::ReverseChainSingle(r) => {
                let ok = coverage_intersects(&r.coverage, self.glyphs)
                    && r.backtrack_coverages.into_iter().all(|c| coverage_intersects(&c, self.glyphs))
                    && r.lookahead_coverages.into_iter().all(|c| coverage_intersects(&c, self.glyphs));
                if !ok {
                    return;
                }
                let hits: Vec<u16> = coverage_glyphs(&r.coverage).filter(|&(g, _)| self.parent_active().has(g)).map(|(_, i)| i).collect();
                for i in hits {
                    if let Some(s) = r.substitutes.get(i) {
                        self.output.insert(s.0 as u32);
                    }
                }
            }
            SubstitutionSubtable::Context(c) => self.context(c),
            SubstitutionSubtable::ChainContext(c) => self.chain_context(c),
        }
    }

    /// Push the active glyphs for a context subtable: its coverage's glyphs
    /// among the parent's.
    fn push_active(&mut self, coverage: &Coverage) {
        let cur = coverage_intersect(coverage, self.parent_active(), self.bound);
        self.active.push(cur);
    }

    fn context(&mut self, c: &ContextLookup<'a>) {
        match *c {
            ContextLookup::Format1 { coverage, sets } => {
                self.push_active(&coverage);
                let firsts: Vec<(u32, u16)> = coverage_glyphs(&coverage).filter(|&(g, _)| self.previous_parent_active().has(g)).collect();
                for (g, i) in firsts {
                    let Some(set) = sets.get(i) else { continue };
                    for rule in set {
                        if self.lookup_limit_exceeded() {
                            break;
                        }
                        let input: Vec<u16> = rule.input.into_iter().collect();
                        if input.iter().all(|&x| self.glyphs.has(x as u32)) {
                            self.recurse_lookups(&input, Input::Glyphs, &[], rule.lookups.into_iter().collect(), g);
                        }
                    }
                }
                self.active.pop();
            }
            ContextLookup::Format2 { coverage, classes, sets } => {
                if !coverage_intersects(&coverage, self.glyphs) {
                    return;
                }
                self.push_active(&coverage);
                let retained = coverage_intersect(&coverage, self.glyphs, self.bound);
                let mut coverage_classes: Vec<u16> = retained.iter().map(|g| classes.get(GlyphId(g as u16))).collect();
                coverage_classes.sort_unstable();
                coverage_classes.dedup();
                for (class, set) in (0..sets.len()).map(|i| (i, sets.get(i))) {
                    let Some(set) = set else { continue };
                    if !(class_intersects(&classes, self.parent_active(), class) && coverage_classes.binary_search(&class).is_ok()) {
                        continue;
                    }
                    for rule in set {
                        if self.lookup_limit_exceeded() {
                            break;
                        }
                        let input: Vec<u16> = rule.input.into_iter().collect();
                        if input.iter().all(|&k| class_intersects(&classes, self.glyphs, k)) {
                            self.recurse_lookups(&input, Input::Classes(classes), &[], rule.lookups.into_iter().collect(), class as u32);
                        }
                    }
                }
                self.active.pop();
            }
            ContextLookup::Format3 { coverage, coverages, lookups } => {
                let rest: Vec<Coverage> = coverages.into_iter().collect();
                if !coverage_intersects(&coverage, self.glyphs) || !rest.iter().all(|c| coverage_intersects(c, self.glyphs)) {
                    return;
                }
                self.push_active(&coverage);
                let input: Vec<u16> = (0..rest.len() as u16).collect();
                self.recurse_lookups(&input, Input::Coverages, &rest, lookups.into_iter().collect(), 0);
                self.active.pop();
            }
        }
    }

    fn chain_context(&mut self, c: &ChainedContextLookup<'a>) {
        match *c {
            ChainedContextLookup::Format1 { coverage, sets } => {
                self.push_active(&coverage);
                let firsts: Vec<(u32, u16)> = coverage_glyphs(&coverage).filter(|&(g, _)| self.previous_parent_active().has(g)).collect();
                for (g, i) in firsts {
                    let Some(set) = sets.get(i) else { continue };
                    for rule in set {
                        if self.lookup_limit_exceeded() {
                            break;
                        }
                        let has = |x: u16| self.glyphs.has(x as u32);
                        let input: Vec<u16> = rule.input.into_iter().collect();
                        if rule.backtrack.into_iter().all(has) && input.iter().all(|&x| has(x)) && rule.lookahead.into_iter().all(has) {
                            self.recurse_lookups(&input, Input::Glyphs, &[], rule.lookups.into_iter().collect(), g);
                        }
                    }
                }
                self.active.pop();
            }
            ChainedContextLookup::Format2 { coverage, backtrack_classes, input_classes, lookahead_classes, sets } => {
                if !coverage_intersects(&coverage, self.glyphs) {
                    return;
                }
                self.push_active(&coverage);
                let retained = coverage_intersect(&coverage, self.glyphs, self.bound);
                let mut coverage_classes: Vec<u16> = retained.iter().map(|g| input_classes.get(GlyphId(g as u16))).collect();
                coverage_classes.sort_unstable();
                coverage_classes.dedup();
                for (class, set) in (0..sets.len()).map(|i| (i, sets.get(i))) {
                    let Some(set) = set else { continue };
                    if !(class_intersects(&input_classes, self.parent_active(), class) && coverage_classes.binary_search(&class).is_ok()) {
                        continue;
                    }
                    for rule in set {
                        if self.lookup_limit_exceeded() {
                            break;
                        }
                        let input: Vec<u16> = rule.input.into_iter().collect();
                        let ok = rule.backtrack.into_iter().all(|k| class_intersects(&backtrack_classes, self.glyphs, k))
                            && input.iter().all(|&k| class_intersects(&input_classes, self.glyphs, k))
                            && rule.lookahead.into_iter().all(|k| class_intersects(&lookahead_classes, self.glyphs, k));
                        if ok {
                            self.recurse_lookups(&input, Input::Classes(input_classes), &[], rule.lookups.into_iter().collect(), class as u32);
                        }
                    }
                }
                self.active.pop();
            }
            ChainedContextLookup::Format3 { coverage, backtrack_coverages, input_coverages, lookahead_coverages, lookups } => {
                let rest: Vec<Coverage> = input_coverages.into_iter().collect();
                let ok = coverage_intersects(&coverage, self.glyphs)
                    && backtrack_coverages.into_iter().all(|c| coverage_intersects(&c, self.glyphs))
                    && rest.iter().all(|c| coverage_intersects(c, self.glyphs))
                    && lookahead_coverages.into_iter().all(|c| coverage_intersects(&c, self.glyphs));
                if !ok {
                    return;
                }
                self.push_active(&coverage);
                let input: Vec<u16> = (0..rest.len() as u16).collect();
                self.recurse_lookups(&input, Input::Coverages, &rest, lookups.into_iter().collect(), 0);
                self.active.pop();
            }
        }
    }

    /// `context_closure_recurse_lookups`: each lookup a matched rule calls,
    /// with the glyphs that can be at its position active. `input` is the
    /// rule's input after the first (glyphs, classes, or indices into
    /// `coverages`); `value` the first glyph (or class).
    fn recurse_lookups(&mut self, input: &[u16], kind: Input<'a>, coverages: &[Coverage<'a>], records: Vec<SequenceLookupRecord>, value: u32) {
        let input_count = input.len() as u16 + 1;
        let mut covered = Set::new(input_count as u32 + 2);
        for r in records {
            let seq = r.sequence_index;
            if seq >= input_count {
                continue;
            }
            let pos = if covered.has(seq as u32) {
                None
            } else {
                let mut pos = Set::new(self.bound);
                if seq == 0 {
                    match kind {
                        Input::Glyphs => pos.insert(value),
                        Input::Classes(cd) => class_glyphs(&cd, self.parent_active(), value as u16, &mut pos),
                        Input::Coverages => pos = self.parent_active().clone(),
                    }
                } else {
                    let x = input[seq as usize - 1];
                    match kind {
                        Input::Glyphs => pos.insert(x as u32),
                        Input::Classes(cd) => class_glyphs(&cd, self.glyphs, x, &mut pos),
                        Input::Coverages => {
                            if let Some(c) = coverages.get(x as usize) {
                                pos = coverage_intersect(c, self.glyphs, self.bound);
                            }
                        }
                    }
                }
                Some(pos)
            };
            covered.insert(seq as u32);
            let cur = pos.unwrap_or_else(|| self.glyphs.clone());
            self.active.push(cur);
            let end = if matches!(kind, Input::Coverages) { input_count + 1 } else { input_count };
            self.recurse(r.lookup_list_index, &mut covered, seq, end);
            self.active.pop();
        }
    }
}
