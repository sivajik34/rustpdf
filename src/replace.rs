//! Replacing text in place.

use std::collections::{HashMap, HashSet};

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};

use crate::content::{EventKind, Work, analyze, lookup_xobject};
use crate::document::PdfDocument;
use crate::embed::Encoder;
use crate::error::{Error, Result};
use crate::fonts::{FontInfo, encode_win_ansi};
use crate::geometry::Matrix;
use crate::objects::{form_content, owned_subdict, page_content, page_resources, unique_name};
use crate::redact::{Edit, drop_undrawn, rewrite_text, strip_hidden_text, strip_structure_text};
use crate::release::{drawn_xobjects, release};
use crate::text::{MAX_FORM_DEPTH, SearchOptions, collect_glyphs, fold, search};

/// What [`PdfDocument::replace_text`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReplaceReport {
    /// Occurrences replaced.
    pub replaced: usize,
    /// How many of those are drawn in Helvetica or the fallback font, because
    /// the original font does not contain all needed characters.
    pub substituted: usize,
    /// Occurrences left alone because they start or end within a ligature.
    pub skipped: usize,
}

/// How a replacement is drawn.
#[derive(Clone)]
enum Drawing {
    /// Operands for `TJ`, in the font of the replaced text.
    SameFont(Vec<Object>),
    /// Encoded for the substitute font.
    Substitute,
}

struct Plan<'a> {
    /// Glyph index -> number of the match it belongs to.
    glyphs: HashMap<usize, usize>,
    /// The first glyph of each match.
    starts: HashSet<usize>,
    drawings: Vec<Drawing>,
    /// Font object and encoded text, if any match needs it.
    substitute: Option<(ObjectId, &'a [u8])>,
}

impl PdfDocument {
    /// Replace every occurrence of `find` on all pages.
    ///
    /// The new text takes the position, size and colour of the old. It also
    /// keeps the font if that has the needed characters; many PDFs only embed
    /// the characters they use, in which case Helvetica or the
    /// [fallback font](PdfDocument::set_fallback_font) is used.
    ///
    /// Text that directly follows in the same text run moves along, but PDFs
    /// have no paragraphs: lines are not wrapped again, and a longer
    /// replacement may run into separately placed text. Form fields and
    /// annotations are not searched.
    ///
    /// To remove confidential text, use [`PdfDocument::redact_text`].
    pub fn replace_text(
        &mut self,
        find: &str,
        replacement: &str,
        opts: &SearchOptions,
    ) -> Result<ReplaceReport> {
        let mut report = ReplaceReport::default();
        let mut substitute: Option<(ObjectId, Vec<u8>)> = None;
        let mut replaced = HashSet::new();
        let work = Work::new();
        let mut changed_pages = HashSet::new();
        for page_id in self.page_ids() {
            work.start_page();
            let content = page_content(&self.doc, page_id)?;
            let resources = page_resources(&self.doc, page_id);
            let mut glyphs = Vec::new();
            collect_glyphs(
                &self.doc,
                &content,
                &resources,
                Matrix::IDENTITY,
                0,
                &work,
                &mut glyphs,
            );
            work.check()?;

            let mut plan = Plan {
                glyphs: HashMap::new(),
                starts: HashSet::new(),
                drawings: Vec::new(),
                substitute: None,
            };
            let visible = |s: &str| {
                let chars = s.chars().flat_map(|c| fold(c, false));
                chars.filter(|c| *c != ' ').count()
            };
            for (text, idx) in search(&glyphs, find, opts) {
                let Some(first) = idx.first() else { continue };
                if visible(&text) != visible(find) {
                    report.skipped += 1;
                    continue;
                }
                let drawing = match glyphs[*first].font.encode_text(replacement) {
                    Some(operands) => Drawing::SameFont(operands),
                    None => {
                        if substitute.is_none() {
                            substitute = Some(self.substitute_font(replacement)?);
                        }
                        report.substituted += 1;
                        Drawing::Substitute
                    }
                };
                report.replaced += 1;
                plan.starts.insert(*first);
                plan.glyphs
                    .extend(idx.into_iter().map(|g| (g, plan.drawings.len())));
                plan.drawings.push(drawing);
            }
            if plan.drawings.is_empty() {
                continue;
            }
            plan.substitute = substitute.as_ref().map(|(id, b)| (*id, b.as_slice()));

            replaced.extend(drawn_xobjects(&self.doc, page_id));
            work.start_page();
            let mut counter = 0;
            let changed = replace_content(
                &mut self.doc,
                &content,
                resources,
                Matrix::IDENTITY,
                &plan,
                &mut counter,
                0,
                &work,
            )?;
            if let Some((content, resources)) = changed {
                let mut stream = Stream::new(dictionary! {}, content);
                stream.compress()?;
                let id = self.doc.add_object(stream);
                let page = self.doc.get_dictionary_mut(page_id)?;
                page.set("Contents", id);
                page.set("Resources", resources);
                changed_pages.insert(page_id);
            }
        }
        if report.replaced > 0 {
            strip_structure_text(&mut self.doc, &changed_pages);
            release(&mut self.doc, &replaced);
            self.doc.prune_objects();
        }
        Ok(report)
    }

    /// A font that can draw `text`, and `text` encoded for it.
    fn substitute_font(&mut self, text: &str) -> Result<(ObjectId, Vec<u8>)> {
        let fallback = self.fallback_font.as_ref();
        if let Some(enc) = Encoder::fallback(&mut self.doc, fallback, text)?
            && let Some(id) = enc.embedded_id()
        {
            return Ok((id, enc.encode(text).0));
        }
        let (bytes, lossless) = encode_win_ansi(text);
        if !lossless {
            return Err(Error::InvalidValue {
                field: "replacement".into(),
                reason: "contains characters that neither the document's font, Helvetica nor the \
                         fallback font can show"
                    .into(),
            });
        }
        let id = self.doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        });
        Ok((id, bytes))
    }
}

#[allow(clippy::too_many_arguments)]
/// Apply the plan to one content stream. Visits glyphs in the same order as
/// [`collect_glyphs`]. Returns the new content and resources if changed.
fn replace_content(
    doc: &mut Document,
    content: &[u8],
    mut resources: Dictionary,
    ctm: Matrix,
    plan: &Plan<'_>,
    counter: &mut usize,
    depth: usize,
    work: &Work,
) -> Result<Option<(Vec<u8>, Dictionary)>> {
    let Ok(parsed) = Content::decode(content) else {
        return Ok(None);
    };
    let ops = parsed.operations;
    let events = analyze(doc, &ops, &resources, ctm, work);
    let mut replace: HashMap<usize, Vec<Operation>> = HashMap::new();
    let mut font_name: Option<Vec<u8>> = None;
    let mut xobjects: Option<Dictionary> = None;
    let mut replaced_forms = Vec::new();

    for ev in events {
        match ev.kind {
            EventKind::Text {
                glyphs,
                font_size,
                h_scale,
                font_name: old_font,
                ..
            } => {
                let start = *counter;
                *counter += glyphs.len();
                let matches: Vec<Option<usize>> = (start..*counter)
                    .map(|g| plan.glyphs.get(&g).copied())
                    .collect();
                if matches.iter().all(Option::is_none) {
                    continue;
                }
                let mut edits = Vec::with_capacity(glyphs.len());
                for (i, m) in matches.iter().enumerate() {
                    let Some(m) = m else {
                        edits.push(Edit::Keep);
                        continue;
                    };
                    edits.push(if plan.starts.contains(&(start + i)) {
                        match (&plan.drawings[*m], plan.substitute) {
                            (Drawing::Substitute, Some((id, bytes))) => {
                                let name = font_name.get_or_insert_with(|| {
                                    let mut fonts = owned_subdict(doc, &resources, b"Font");
                                    let name = unique_name(&fonts, "RplF");
                                    fonts.set(name.clone(), id);
                                    resources.set("Font", fonts);
                                    name.into_bytes()
                                });
                                let font = |name: &[u8]| {
                                    Operation::new(
                                        "Tf",
                                        vec![Object::Name(name.to_vec()), font_size.into()],
                                    )
                                };
                                Edit::InsertOps(vec![
                                    font(name),
                                    Operation::new(
                                        "Tj",
                                        vec![Object::String(
                                            bytes.to_vec(),
                                            StringFormat::Hexadecimal,
                                        )],
                                    ),
                                    font(&old_font),
                                ])
                            }
                            (Drawing::SameFont(operands), _) => Edit::Insert(operands.clone()),
                            (Drawing::Substitute, None) => Edit::Keep,
                        }
                    } else if matches[..i].contains(&Some(*m)) {
                        Edit::Drop
                    } else {
                        // The match began in an earlier operator; leave the rest in place.
                        Edit::Blank
                    });
                }
                replace.insert(
                    ev.op,
                    rewrite_text(&ops[ev.op], &glyphs, &edits, font_size, h_scale),
                );
            }
            EventKind::XObject { name, ctm } if depth < MAX_FORM_DEPTH => {
                let Some(x) = lookup_xobject(doc, &resources, &name).filter(|x| x.is_form()) else {
                    continue;
                };
                let (data, mut dict) = (form_content(x.stream)?, x.stream.dict.clone());
                let res = x.resources(doc, &resources);
                let m = x.matrix(doc).then(&ctm);
                if let Some((content, res)) =
                    replace_content(doc, &data, res, m, plan, counter, depth + 1, work)?
                {
                    // A private copy: other pages may draw the same XObject.
                    for key in [&b"Filter"[..], b"DecodeParms", b"Length"] {
                        dict.remove(key);
                    }
                    dict.set("Resources", res);
                    let mut stream = Stream::new(dict, content);
                    stream.compress()?;
                    let id = doc.add_object(stream);
                    let xo =
                        xobjects.get_or_insert_with(|| owned_subdict(doc, &resources, b"XObject"));
                    let new_name = unique_name(xo, "RplX");
                    xo.set(new_name.clone(), id);
                    replace.insert(
                        ev.op,
                        vec![Operation::new(
                            "Do",
                            vec![Object::Name(new_name.into_bytes())],
                        )],
                    );
                    replaced_forms.push(name);
                }
            }
            _ => {}
        }
    }
    if replace.is_empty() {
        return Ok(None);
    }
    let mut operations = Vec::with_capacity(ops.len());
    for (i, op) in ops.into_iter().enumerate() {
        match replace.remove(&i) {
            Some(new) => operations.extend(new),
            None => operations.push(op),
        }
    }
    if let Some(mut xo) = xobjects {
        drop_undrawn(&mut xo, replaced_forms, &operations);
        resources.set("XObject", xo);
    }
    strip_hidden_text(doc, &mut operations, &mut resources);
    let encoded = Content { operations }.encode()?;
    Ok(Some((encoded, resources)))
}

impl FontInfo {
    /// `TJ` operands that show `text`, or `None` if the font may lack a character.
    fn encode_text(&self, text: &str) -> Option<Vec<Object>> {
        let mut out = Vec::new();
        let mut bytes = Vec::new();
        for c in text.chars() {
            match self.code_for(c) {
                Some(code) => bytes.extend(self.bytes_of(code)),
                // Many fonts have no space; producers move the cursor instead.
                None if c == ' ' => {
                    if !bytes.is_empty() {
                        out.push(Object::String(
                            std::mem::take(&mut bytes),
                            StringFormat::Literal,
                        ));
                    }
                    out.push(Object::Integer(-250));
                }
                None => return None,
            }
        }
        if !bytes.is_empty() {
            out.push(Object::String(bytes, StringFormat::Literal));
        }
        Some(out)
    }
}
