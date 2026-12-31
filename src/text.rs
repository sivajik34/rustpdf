//! Text extraction with glyph positions, and text search.

use std::rc::Rc;

use lopdf::content::Content;
use lopdf::{Dictionary, Document, ObjectId};

use crate::content::{EventKind, Work, analyze, lookup_xobject};
use crate::document::PdfDocument;
use crate::error::Result;
use crate::fonts::FontInfo;
use crate::geometry::{Matrix, Rect};
use crate::objects::{checked_page_content, form_content, page_resources};

/// A glyph on a page, with its Unicode text and bounding box in PDF user space.
#[derive(Debug, Clone, PartialEq)]
pub struct TextGlyph {
    pub text: String,
    pub bbox: Rect,
    /// Approximate font size in user space.
    pub size: f64,
}

/// Options for [`PdfDocument::find_text`].
#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    /// Match regardless of letter case.
    pub case_insensitive: bool,
    /// Only match whole words (the match must not be adjacent to a letter or digit).
    pub whole_word: bool,
}

impl SearchOptions {
    pub fn case_insensitive(mut self) -> Self {
        self.case_insensitive = true;
        self
    }

    pub fn whole_word(mut self) -> Self {
        self.whole_word = true;
        self
    }
}

/// One occurrence of a search string.
#[derive(Debug, Clone, PartialEq)]
pub struct TextMatch {
    /// 1-based page number.
    pub page: u32,
    /// The matched text as it appears in the document.
    pub text: String,
    /// One rectangle per line the match spans, in PDF user space.
    pub rects: Vec<Rect>,
}

pub(crate) const MAX_FORM_DEPTH: usize = 12;

/// A glyph with what is needed to lay it out.
pub(crate) struct Placed {
    text: Rc<str>,
    bbox: Rect,
    size: f64,
    pub font: Rc<FontInfo>,
    certain: bool,
    start: (f64, f64),
    end: (f64, f64),
    dir: (f64, f64),
}

/// All glyphs drawn by a content stream and its form XObjects, in drawing order.
/// Returns false if some content could not be read.
pub(crate) fn collect_glyphs(
    doc: &Document,
    content: &[u8],
    resources: &Dictionary,
    ctm: Matrix,
    depth: usize,
    work: &Work,
    out: &mut Vec<Placed>,
) -> bool {
    let Ok(parsed) = Content::decode(content) else {
        return false;
    };
    let mut complete = true;
    for ev in analyze(doc, &parsed.operations, resources, ctm, work) {
        match ev.kind {
            EventKind::Text { glyphs, font, .. } => {
                out.extend(glyphs.into_iter().map(|g| Placed {
                    text: g.text,
                    bbox: g.bbox,
                    size: g.size,
                    font: font.clone(),
                    certain: g.certain,
                    start: g.start,
                    end: g.end,
                    dir: g.dir,
                }))
            }
            EventKind::XObject { name, ctm } if depth < MAX_FORM_DEPTH && !work.exhausted() => {
                if let Some(x) = lookup_xobject(doc, resources, &name).filter(|x| x.is_form()) {
                    let res = x.resources(doc, resources);
                    let m = x.matrix(doc).then(&ctm);
                    complete &= form_content(x.stream)
                        .is_ok_and(|c| collect_glyphs(doc, &c, &res, m, depth + 1, work, out));
                }
            }
            _ => {}
        }
    }
    complete && !work.exhausted()
}

/// Scripts written from right to left.
fn is_rtl(c: char) -> bool {
    matches!(u32::from(c), 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFC)
}

/// The gap between two glyphs on the same line, or `None` if `g` starts a new
/// line. Works along the direction of the text, so rotated text is fine.
fn gap(p: &Placed, g: &Placed) -> Option<f64> {
    let size = p.size.min(g.size).max(1.0);
    let (dx, dy) = p.dir;
    if dx * g.dir.0 + dy * g.dir.1 < 0.9 {
        return None;
    }
    let along = |from: (f64, f64), to: (f64, f64)| (to.0 - from.0) * dx + (to.1 - from.1) * dy;
    let across = (g.start.0 - p.end.0) * dy - (g.start.1 - p.end.1) * dx;
    if across.abs() >= 0.5 * size {
        return None;
    }
    let gap = along(p.end, g.start);
    if gap > -along(p.start, p.end).abs() - 0.5 * size {
        return Some(gap);
    }
    // Right-to-left text may be placed letter by letter in reading order.
    let back = along(g.end, p.start);
    let rtl = |p: &Placed| p.text.chars().any(is_rtl);
    (rtl(p) && rtl(g) && back > -0.5 * size).then_some(back)
}

/// Where a character of laid out text comes from.
#[derive(Clone, Copy, PartialEq)]
enum Source {
    Glyph(usize),
    /// A gap or a new line.
    Gap,
    /// A gap so narrow that it may be spacing between letters.
    NarrowGap,
}

/// Lay glyphs out as text. Returns the text and, per char, where it comes from.
fn layout(glyphs: &[Placed]) -> (Vec<char>, Vec<Source>) {
    let mut chars: Vec<char> = Vec::new();
    let mut map = Vec::new();
    let mut prev: Option<&Placed> = None;
    for (i, g) in glyphs.iter().enumerate() {
        if g.text.is_empty() {
            continue;
        }
        if let Some(p) = prev {
            let size = p.size.min(g.size).max(1.0);
            let separator = match gap(p, g) {
                None => Some(('\n', Source::Gap)),
                Some(gap) if gap > 0.15 * size => {
                    let spaced = p.text.ends_with(char::is_whitespace)
                        || g.text.starts_with(char::is_whitespace);
                    let source = if gap > 0.2 * size {
                        Source::Gap
                    } else {
                        Source::NarrowGap
                    };
                    (!spaced).then_some((' ', source))
                }
                Some(_) => None,
            };
            if let Some((c, source)) = separator {
                chars.push(c);
                map.push(source);
            }
        }
        for c in g.text.chars() {
            chars.push(c);
            map.push(Source::Glyph(i));
        }
        prev = Some(g);
    }
    (chars, map)
}

/// Bring characters that look alike into one form for searching, and split ligatures.
pub(crate) fn fold(c: char, ci: bool) -> impl Iterator<Item = char> {
    let (one, ligature) = match c {
        c if c.is_whitespace() => (Some(' '), ""),
        // Hyphens and dashes. Many fonts label the hyphen as a soft hyphen.
        '\u{AD}' | '\u{2010}'..='\u{2013}' | '\u{2212}' => (Some('-'), ""),
        '\u{2018}' | '\u{2019}' => (Some('\''), ""),
        '\u{201C}' | '\u{201D}' => (Some('"'), ""),
        // Invisible characters.
        '\u{200B}'..='\u{200F}' | '\u{2060}' | '\u{FEFF}' => (None, ""),
        '\u{FB00}' => (None, "ff"),
        '\u{FB01}' => (None, "fi"),
        '\u{FB02}' => (None, "fl"),
        '\u{FB03}' => (None, "ffi"),
        '\u{FB04}' => (None, "ffl"),
        '\u{FB05}' | '\u{FB06}' => (None, "st"),
        c if ci => (Some(c.to_lowercase().next().unwrap_or(c)), ""),
        c => (Some(c), ""),
    };
    one.into_iter().chain(ligature.chars())
}

/// Find all occurrences of `needle` in the glyph run. Returns glyph index lists.
pub(crate) fn search(
    glyphs: &[Placed],
    needle: &str,
    opts: &SearchOptions,
) -> Vec<(String, Vec<usize>)> {
    let (chars, map) = layout(glyphs);
    // Collapse whitespace runs in the haystack, keeping the char → glyph map aligned.
    let mut hay: Vec<char> = Vec::with_capacity(chars.len());
    let mut hmap: Vec<Source> = Vec::with_capacity(chars.len());
    for (c, m) in chars.iter().zip(&map) {
        for f in fold(*c, opts.case_insensitive) {
            if f == ' ' && hay.last() == Some(&' ') {
                continue;
            }
            hay.push(f);
            hmap.push(*m);
        }
    }
    let mut pat: Vec<char> = Vec::new();
    for f in needle
        .trim()
        .chars()
        .flat_map(|c| fold(c, opts.case_insensitive))
    {
        if f == ' ' && pat.last() == Some(&' ') {
            continue;
        }
        pat.push(f);
    }
    let mut out = Vec::new();
    if pat.is_empty() {
        return out;
    }
    // Right-to-left text is often stored in the order it appears on the page.
    let reversed: Option<Vec<char>> = pat
        .iter()
        .any(|c| is_rtl(*c))
        .then(|| pat.iter().rev().copied().collect());
    // Where a match that starts at `start` ends. It may run over narrow gaps.
    let match_end = |start: usize, pat: &[char]| {
        let mut at = start;
        for c in pat {
            if at > start && hay.get(at) != Some(c) && hmap.get(at) == Some(&Source::NarrowGap) {
                at += 1;
            }
            if hay.get(at) != Some(c) {
                return None;
            }
            at += 1;
        }
        Some(at)
    };
    let mut i = 0;
    while i < hay.len() {
        let end = match_end(i, &pat).or_else(|| match_end(i, reversed.as_deref()?));
        if let Some(end) = end {
            let boundary_ok = !opts.whole_word
                || ((i == 0 || !hay[i - 1].is_alphanumeric())
                    && (end == hay.len() || !hay[end].is_alphanumeric()));
            if boundary_ok {
                let mut idx: Vec<usize> = hmap[i..end]
                    .iter()
                    .filter_map(|s| match s {
                        Source::Glyph(g) => Some(*g),
                        _ => None,
                    })
                    .collect();
                idx.dedup();
                let text = idx.iter().map(|&g| &*glyphs[g].text);
                out.push((text.collect(), idx));
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Merge glyph boxes into one rectangle per line.
fn line_rects(glyphs: &[Placed], idx: &[usize]) -> Vec<Rect> {
    let mut rects: Vec<Rect> = Vec::new();
    let mut prev: Option<&Placed> = None;
    for g in idx.iter().map(|&i| &glyphs[i]) {
        match rects.last_mut() {
            Some(r) if prev.is_some_and(|p| gap(p, g).is_some()) => *r = r.union(&g.bbox),
            _ => rects.push(g.bbox),
        }
        prev = Some(g);
    }
    rects
}

fn matches(
    page: u32,
    glyphs: &[Placed],
    needle: &str,
    opts: &SearchOptions,
) -> impl Iterator<Item = TextMatch> {
    search(glyphs, needle, opts)
        .into_iter()
        .map(move |(text, idx)| TextMatch {
            page,
            text,
            rects: line_rects(glyphs, &idx),
        })
}

impl PdfDocument {
    /// The glyphs of a page, and whether all content could be read.
    fn placed_glyphs(&self, id: ObjectId, work: &Work) -> Result<(Vec<Placed>, bool)> {
        work.start_page();
        let (content, intact) = checked_page_content(&self.doc, id)?;
        let res = page_resources(&self.doc, id);
        let mut out = Vec::new();
        let doc = &self.doc;
        let complete = collect_glyphs(doc, &content, &res, Matrix::IDENTITY, 0, work, &mut out);
        // A partial result would let a search miss text.
        work.check()?;
        Ok((out, complete && intact))
    }

    /// All glyphs on a page (1-based), in content-stream order, including text inside form XObjects.
    pub fn page_glyphs(&self, page: u32) -> Result<Vec<TextGlyph>> {
        let glyphs = self.placed_glyphs(self.page_id(page)?, &Work::new())?.0;
        Ok(glyphs
            .into_iter()
            .map(|p| TextGlyph {
                text: p.text.to_string(),
                bbox: p.bbox,
                size: p.size,
            })
            .collect())
    }

    /// Pages (1-based) with text that cannot be read, because the font does not
    /// say which characters it shows or because the content is damaged.
    ///
    /// Such text looks normal, but search and [`PdfDocument::redact_text`] miss
    /// it. Check these pages by eye and use [`PdfDocument::redact`] with areas.
    /// Text within pictures, such as scans, is not detected.
    pub fn pages_with_unreadable_text(&self) -> Result<Vec<u32>> {
        let mut out = Vec::new();
        let work = Work::new();
        for (page, id) in (1..).zip(self.page_ids()) {
            let Ok((glyphs, complete)) = self.placed_glyphs(id, &work) else {
                out.push(page);
                continue;
            };
            let unsure = |g: &Placed| !g.certain || g.text.contains('\u{FFFD}');
            if !complete || glyphs.iter().any(unsure) {
                out.push(page);
            }
        }
        Ok(out)
    }

    /// The text of a page (1-based), with line breaks and spaces inferred from glyph positions.
    pub fn page_text(&self, page: u32) -> Result<String> {
        let glyphs = self.placed_glyphs(self.page_id(page)?, &Work::new())?.0;
        Ok(layout(&glyphs).0.into_iter().collect())
    }

    /// Find every occurrence of `needle` across all pages.
    ///
    /// Whitespace in `needle` matches any run of whitespace (or an inferred
    /// gap between words) in the document. Straight and typographic quotes match
    /// each other, as do hyphens and dashes, and ligatures match their letters.
    /// See also [`PdfDocument::pages_with_unreadable_text`].
    pub fn find_text(&self, needle: &str, opts: &SearchOptions) -> Result<Vec<TextMatch>> {
        let mut out = Vec::new();
        let work = Work::new();
        for (page, id) in (1..).zip(self.page_ids()) {
            let glyphs = self.placed_glyphs(id, &work)?.0;
            out.extend(matches(page, &glyphs, needle, opts));
        }
        Ok(out)
    }

    /// Find every occurrence of `needle` on one page (1-based).
    pub fn find_text_on_page(
        &self,
        page: u32,
        needle: &str,
        opts: &SearchOptions,
    ) -> Result<Vec<TextMatch>> {
        let glyphs = self.placed_glyphs(self.page_id(page)?, &Work::new())?.0;
        Ok(matches(page, &glyphs, needle, opts).collect())
    }
}
