//! Text extraction with glyph positions, and text search.

use std::rc::Rc;

use lopdf::content::Content;
use lopdf::{Dictionary, Document};

use crate::content::{EventKind, analyze, lookup_xobject};
use crate::document::PdfDocument;
use crate::error::Result;
use crate::fonts::FontInfo;
use crate::geometry::{Matrix, Rect};
use crate::objects::{page_content, page_resources, stream_data};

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

pub(crate) fn collect_glyphs(
    doc: &Document,
    content: &[u8],
    resources: &Dictionary,
    ctm: Matrix,
    depth: usize,
    out: &mut Vec<TextGlyph>,
) {
    let mut found = Vec::new();
    collect_with_fonts(doc, content, resources, ctm, depth, &mut found);
    out.extend(found.into_iter().map(|(g, _)| g));
}

/// All glyphs drawn by a content stream and its form XObjects, in drawing order.
pub(crate) fn collect_with_fonts(
    doc: &Document,
    content: &[u8],
    resources: &Dictionary,
    ctm: Matrix,
    depth: usize,
    out: &mut Vec<(TextGlyph, Rc<FontInfo>)>,
) {
    let Ok(parsed) = Content::decode(content) else {
        return;
    };
    for ev in analyze(doc, &parsed.operations, resources, ctm) {
        match ev.kind {
            EventKind::Text { glyphs, font, .. } => out.extend(glyphs.into_iter().map(|g| {
                let glyph = TextGlyph {
                    text: g.text,
                    bbox: g.bbox,
                    size: g.size,
                };
                (glyph, font.clone())
            })),
            EventKind::XObject { name, ctm } if depth < MAX_FORM_DEPTH => {
                if let Some(x) = lookup_xobject(doc, resources, &name).filter(|x| x.is_form()) {
                    let res = x.resources(doc, resources);
                    let m = x.matrix(doc).then(&ctm);
                    collect_with_fonts(doc, &stream_data(x.stream), &res, m, depth + 1, out);
                }
            }
            _ => {}
        }
    }
}

/// Lay glyphs out as text. Returns the text and, per char, the index of the glyph it came from.
fn layout(glyphs: &[TextGlyph]) -> (Vec<char>, Vec<Option<usize>>) {
    let mut chars = Vec::new();
    let mut map = Vec::new();
    let mut prev: Option<&TextGlyph> = None;
    for (i, g) in glyphs.iter().enumerate() {
        if g.text.is_empty() {
            continue;
        }
        if let Some(p) = prev {
            let size = p.size.min(g.size).max(1.0);
            let (_, py) = p.bbox.center();
            let (_, gy) = g.bbox.center();
            let same_line = (py - gy).abs() < 0.5 * size && g.bbox.x0 > p.bbox.x0 - 0.5 * size;
            let ws = |s: &str, end: bool| {
                let c = if end {
                    s.chars().last()
                } else {
                    s.chars().next()
                };
                c.is_some_and(char::is_whitespace)
            };
            if !same_line {
                chars.push('\n');
                map.push(None);
            } else if g.bbox.x0 - p.bbox.x1 > 0.15 * size
                && !ws(&p.text, true)
                && !ws(&g.text, false)
            {
                chars.push(' ');
                map.push(None);
            }
        }
        for c in g.text.chars() {
            chars.push(c);
            map.push(Some(i));
        }
        prev = Some(g);
    }
    (chars, map)
}

fn fold(c: char, ci: bool) -> char {
    if c.is_whitespace() {
        ' '
    } else if ci {
        c.to_lowercase().next().unwrap_or(c)
    } else {
        c
    }
}

/// Find all occurrences of `needle` in the glyph run. Returns glyph index lists.
pub(crate) fn search(
    glyphs: &[TextGlyph],
    needle: &str,
    opts: &SearchOptions,
) -> Vec<(String, Vec<usize>)> {
    let (chars, map) = layout(glyphs);
    // Collapse whitespace runs in the haystack, keeping the char → glyph map aligned.
    let mut hay: Vec<char> = Vec::with_capacity(chars.len());
    let mut hmap: Vec<Option<usize>> = Vec::with_capacity(chars.len());
    for (c, m) in chars.iter().zip(&map) {
        let f = fold(*c, opts.case_insensitive);
        if f == ' ' && hay.last() == Some(&' ') {
            continue;
        }
        hay.push(f);
        hmap.push(*m);
    }
    let mut pat: Vec<char> = Vec::new();
    for c in needle.trim().chars() {
        let f = fold(c, opts.case_insensitive);
        if f == ' ' && pat.last() == Some(&' ') {
            continue;
        }
        pat.push(f);
    }
    let mut out = Vec::new();
    if pat.is_empty() || pat.len() > hay.len() {
        return out;
    }
    let mut i = 0;
    while i + pat.len() <= hay.len() {
        if hay[i..i + pat.len()] == pat[..] {
            let boundary_ok = !opts.whole_word
                || ((i == 0 || !hay[i - 1].is_alphanumeric())
                    && (i + pat.len() == hay.len() || !hay[i + pat.len()].is_alphanumeric()));
            if boundary_ok {
                let mut idx: Vec<usize> =
                    hmap[i..i + pat.len()].iter().flatten().copied().collect();
                idx.dedup();
                let text: String = idx.iter().map(|&g| glyphs[g].text.as_str()).collect();
                out.push((text, idx));
                i += pat.len();
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Merge glyph boxes into one rectangle per line.
pub(crate) fn line_rects(glyphs: &[TextGlyph], idx: &[usize]) -> Vec<Rect> {
    let mut rects: Vec<(Rect, f64)> = Vec::new();
    for &i in idx {
        let g = &glyphs[i];
        let (_, gy) = g.bbox.center();
        match rects.last_mut() {
            Some((r, size))
                if (r.center().1 - gy).abs() < 0.5 * size.max(1.0) && g.bbox.x0 >= r.x0 - *size =>
            {
                *r = r.union(&g.bbox);
            }
            _ => rects.push((g.bbox, g.size)),
        }
    }
    rects.into_iter().map(|(r, _)| r).collect()
}

impl PdfDocument {
    /// All glyphs on a page (1-based), in content-stream order, including text inside form XObjects.
    pub fn page_glyphs(&self, page: u32) -> Result<Vec<TextGlyph>> {
        let id = self.page_id(page)?;
        let content = page_content(&self.doc, id)?;
        let res = page_resources(&self.doc, id);
        let mut out = Vec::new();
        collect_glyphs(&self.doc, &content, &res, Matrix::IDENTITY, 0, &mut out);
        Ok(out)
    }

    /// The text of a page (1-based), with line breaks and spaces inferred from glyph positions.
    pub fn page_text(&self, page: u32) -> Result<String> {
        Ok(layout(&self.page_glyphs(page)?).0.into_iter().collect())
    }

    /// Find every occurrence of `needle` across all pages.
    ///
    /// Whitespace in `needle` matches any run of whitespace (or an inferred
    /// gap between words) in the document.
    pub fn find_text(&self, needle: &str, opts: &SearchOptions) -> Result<Vec<TextMatch>> {
        let mut out = Vec::new();
        for page in 1..=self.page_count() {
            out.extend(self.find_text_on_page(page, needle, opts)?);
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
        let glyphs = self.page_glyphs(page)?;
        Ok(search(&glyphs, needle, opts)
            .into_iter()
            .map(|(text, idx)| TextMatch {
                page,
                text,
                rects: line_rects(&glyphs, &idx),
            })
            .collect())
    }
}
