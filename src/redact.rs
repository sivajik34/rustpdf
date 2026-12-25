//! Permanent redaction.
//!
//! Unlike drawing a black box over text, redaction here **removes** the
//! underlying content:
//!
//! * glyphs whose boxes fall in a redaction area are deleted from the content
//!   stream (the remaining text keeps its exact position);
//! * the pixels of images in an area are blanked; images in a format that
//!   cannot be edited (e.g. JPEG 2000) and inline images are removed whole;
//! * text inside form XObjects is redacted recursively, on a private copy of
//!   the XObject so other pages that share it are unaffected;
//! * annotations (including form widgets and their field values) that
//!   overlap an area are deleted;
//! * the replaced objects are pruned, so the old content is not left in the
//!   file, and the document is always written as a full rewrite.
//!
//! An opaque box is then painted over each area (configurable).

use std::collections::{BTreeMap, HashMap, HashSet};

use lopdf::content::{Content, Operation};
use lopdf::{Document, Object, ObjectId, Stream, dictionary};

use crate::content::{EventKind, Glyph, analyze, image_bbox, lookup_xobject};
use crate::document::PdfDocument;
use crate::error::{Error, Result};
use crate::geometry::{Matrix, Rect};
use crate::image::{ImageRedaction, add_image, redact_image};
use crate::objects::{
    fmt_num, owned_subdict, page_content, page_resources, rect_of, stream_data, unique_name,
};
use crate::text::{SearchOptions, TextMatch};

/// An area to redact on one page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Redaction {
    /// 1-based page number.
    pub page: u32,
    /// The area in PDF user space (origin bottom-left, unrotated).
    pub rect: Rect,
}

impl Redaction {
    pub fn new(page: u32, rect: Rect) -> Self {
        Redaction { page, rect }
    }
}

/// How redaction areas are treated.
#[derive(Debug, Clone)]
pub struct RedactionOptions {
    /// Fill color (RGB, 0.0–1.0) of the box painted over each area; `None` paints nothing.
    pub fill: Option<[f64; 3]>,
    /// Remove annotations (comments, links, form widgets) overlapping an area. Default: true.
    pub remove_annotations: bool,
    /// Grow each area by this many points on every side. Default: 0.
    pub padding: f64,
    /// Remove every image that touches an area, instead of blanking only the
    /// pixels inside it. Default: false.
    pub remove_whole_images: bool,
}

impl Default for RedactionOptions {
    fn default() -> Self {
        RedactionOptions {
            fill: Some([0.0, 0.0, 0.0]),
            remove_annotations: true,
            padding: 0.0,
            remove_whole_images: false,
        }
    }
}

/// What a redaction removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RedactionReport {
    pub glyphs_removed: usize,
    /// Images removed whole.
    pub images_removed: usize,
    /// Images of which only the pixels inside an area were blanked.
    pub images_redacted: usize,
    pub annotations_removed: usize,
    pub fields_removed: usize,
}

const MAX_FORM_DEPTH: usize = 12;

impl PdfDocument {
    /// Permanently redact the given areas.
    pub fn redact(
        &mut self,
        redactions: &[Redaction],
        opts: &RedactionOptions,
    ) -> Result<RedactionReport> {
        let mut by_page: BTreeMap<u32, Vec<Rect>> = BTreeMap::new();
        for r in redactions {
            by_page
                .entry(r.page)
                .or_default()
                .push(r.rect.inflate(opts.padding));
        }
        let mut report = RedactionReport::default();
        let mut removed_widgets = HashSet::new();
        for (page, regions) in by_page {
            let page_id = self.page_id(page)?;
            self.redact_page(page_id, &regions, opts, &mut report, &mut removed_widgets)?;
        }
        if !removed_widgets.is_empty() {
            report.fields_removed = crate::forms::remove_widgets(&mut self.doc, &removed_widgets)?;
        }
        if report != RedactionReport::default() {
            // XFA data duplicates field values; drop it so it cannot leak them.
            crate::forms::remove_xfa(&mut self.doc);
        }
        self.doc.prune_objects();
        Ok(report)
    }

    /// Find `needle` (see [`PdfDocument::find_text`]) and permanently redact every occurrence.
    pub fn redact_text(
        &mut self,
        needle: &str,
        search: &SearchOptions,
        opts: &RedactionOptions,
    ) -> Result<RedactionReport> {
        let matches = self.find_text(needle, search)?;
        self.redact_matches(&matches, opts)
    }

    /// Permanently redact previously found text matches.
    pub fn redact_matches(
        &mut self,
        matches: &[TextMatch],
        opts: &RedactionOptions,
    ) -> Result<RedactionReport> {
        let redactions: Vec<Redaction> = matches
            .iter()
            .flat_map(|m| m.rects.iter().map(|r| Redaction::new(m.page, *r)))
            .collect();
        if redactions.is_empty() {
            return Ok(RedactionReport::default());
        }
        self.redact(&redactions, opts)
    }

    fn redact_page(
        &mut self,
        page_id: ObjectId,
        regions: &[Rect],
        opts: &RedactionOptions,
        report: &mut RedactionReport,
        removed_widgets: &mut HashSet<ObjectId>,
    ) -> Result<()> {
        let content = page_content(&self.doc, page_id)?;
        let resources = page_resources(&self.doc, page_id);
        let (body, resources, _) = redact_content(
            &mut self.doc,
            &content,
            resources,
            Matrix::IDENTITY,
            regions,
            opts,
            report,
            0,
        )?;

        let mut out = Vec::with_capacity(body.len() + 64);
        out.extend_from_slice(b"q\n");
        out.extend_from_slice(&body);
        out.extend_from_slice(b"\nQ\n");
        if let Some([r, g, b]) = opts.fill {
            for rect in regions {
                out.extend_from_slice(
                    format!(
                        "q {} {} {} rg {} {} {} {} re f Q\n",
                        fmt_num(r),
                        fmt_num(g),
                        fmt_num(b),
                        fmt_num(rect.x0),
                        fmt_num(rect.y0),
                        fmt_num(rect.width()),
                        fmt_num(rect.height())
                    )
                    .as_bytes(),
                );
            }
        }
        let mut stream = Stream::new(dictionary! {}, out);
        let _ = stream.compress();
        let stream_id = self.doc.add_object(stream);

        let annots = if opts.remove_annotations {
            self.annotation_ids(page_id)
        } else {
            Vec::new()
        };
        let mut remove = HashSet::new();
        for id in &annots {
            let Ok(d) = self.doc.get_dictionary(*id) else {
                continue;
            };
            if d.get(b"Rect")
                .ok()
                .and_then(|r| rect_of(&self.doc, r))
                .is_some_and(|r| regions.iter().any(|x| x.intersects(&r)))
            {
                remove.insert(*id);
                if d.get(b"Subtype")
                    .and_then(Object::as_name)
                    .is_ok_and(|s| s == b"Widget")
                {
                    removed_widgets.insert(*id);
                }
                if let Ok(popup) = d.get(b"Popup").and_then(Object::as_reference) {
                    remove.insert(popup);
                }
            }
        }
        // Popups whose parent is removed go too.
        for id in &annots {
            if let Ok(parent) = self
                .doc
                .get_dictionary(*id)
                .and_then(|d| d.get(b"Parent"))
                .and_then(Object::as_reference)
                && remove.contains(&parent)
            {
                remove.insert(*id);
            }
        }
        report.annotations_removed += remove.len();

        let page = self.doc.get_dictionary_mut(page_id)?;
        page.set("Contents", stream_id);
        page.set("Resources", resources);
        // Thumbnails and application data can hold a copy of the original page.
        page.remove(b"Thumb");
        page.remove(b"PieceInfo");
        if !remove.is_empty() {
            let kept: Vec<Object> = annots
                .iter()
                .filter(|id| !remove.contains(id))
                .map(|id| Object::Reference(*id))
                .collect();
            page.set("Annots", kept);
        }
        Ok(())
    }
}

fn glyph_hit(b: &Rect, regions: &[Rect]) -> bool {
    let (cx, cy) = b.center();
    regions.iter().any(|r| {
        r.contains_point(cx, cy)
            || r.intersection(b)
                .is_some_and(|i| i.area() > 0.3 * b.area().max(1e-9))
    })
}

/// Redact one content stream. Returns the new content, the (possibly updated) resources,
/// and whether anything changed.
#[allow(clippy::too_many_arguments)]
fn redact_content(
    doc: &mut Document,
    content: &[u8],
    mut resources: lopdf::Dictionary,
    ctm: Matrix,
    regions: &[Rect],
    opts: &RedactionOptions,
    report: &mut RedactionReport,
    depth: usize,
) -> Result<(Vec<u8>, lopdf::Dictionary, bool)> {
    let parsed = Content::decode(content)
        .map_err(|e| Error::Malformed(format!("cannot parse content stream for redaction: {e}")))?;
    let ops = parsed.operations;
    let events = analyze(doc, &ops, &resources, ctm);

    let mut replace: HashMap<usize, Vec<Operation>> = HashMap::new();
    let mut xobjects: Option<lopdf::Dictionary> = None;
    let mut touched_names: HashSet<Vec<u8>> = HashSet::new();

    for ev in events {
        match ev.kind {
            EventKind::Text {
                glyphs,
                font_size,
                h_scale,
            } => {
                let hits: Vec<bool> = glyphs.iter().map(|g| glyph_hit(&g.bbox, regions)).collect();
                let n = hits.iter().filter(|h| **h).count();
                if n > 0 {
                    report.glyphs_removed += n;
                    replace.insert(
                        ev.op,
                        rewrite_text(&ops[ev.op], &glyphs, &hits, font_size, h_scale),
                    );
                }
            }
            EventKind::InlineImage { ctm } => {
                if regions.iter().any(|r| r.intersects(&image_bbox(&ctm))) {
                    report.images_removed += 1;
                    replace.insert(ev.op, Vec::new());
                }
            }
            EventKind::XObject { name, ctm } => {
                #[allow(clippy::large_enum_variant)]
                enum Action {
                    RemoveImage,
                    ReplaceImage(Box<Stream>),
                    Form {
                        data: Vec<u8>,
                        dict: lopdf::Dictionary,
                        res: lopdf::Dictionary,
                        m: Matrix,
                    },
                    None,
                }
                let action = match lookup_xobject(doc, &resources, &name) {
                    Some(x) if x.is_image() => {
                        if !regions.iter().any(|r| r.intersects(&image_bbox(&ctm))) {
                            Action::None
                        } else if opts.remove_whole_images {
                            Action::RemoveImage
                        } else {
                            match redact_image(doc, x.stream, &ctm, regions) {
                                ImageRedaction::Untouched => Action::None,
                                ImageRedaction::Blanked(s) => Action::ReplaceImage(s),
                                ImageRedaction::Unsupported => Action::RemoveImage,
                            }
                        }
                    }
                    Some(x) if x.is_form() && depth < MAX_FORM_DEPTH => {
                        let m = x.matrix(doc).then(&ctm);
                        let hit = x
                            .bbox(doc)
                            .map(|b| m.apply_rect(&b))
                            .is_none_or(|b| regions.iter().any(|r| r.intersects(&b)));
                        if hit {
                            Action::Form {
                                data: stream_data(x.stream),
                                dict: x.stream.dict.clone(),
                                res: x.resources(doc, &resources),
                                m,
                            }
                        } else {
                            Action::None
                        }
                    }
                    _ => Action::None,
                };
                match action {
                    Action::RemoveImage => {
                        report.images_removed += 1;
                        replace.insert(ev.op, Vec::new());
                        touched_names.insert(name);
                    }
                    Action::ReplaceImage(image) => {
                        report.images_redacted += 1;
                        let new_id = add_image(doc, *image);
                        let xo = xobjects
                            .get_or_insert_with(|| owned_subdict(doc, &resources, b"XObject"));
                        let new_name = unique_name(xo, "RdX");
                        xo.set(new_name.clone(), new_id);
                        replace.insert(
                            ev.op,
                            vec![Operation::new(
                                "Do",
                                vec![Object::Name(new_name.into_bytes())],
                            )],
                        );
                        touched_names.insert(name);
                    }
                    Action::Form {
                        data,
                        mut dict,
                        res,
                        m,
                    } => {
                        let (new_content, new_res, changed) =
                            redact_content(doc, &data, res, m, regions, opts, report, depth + 1)?;
                        if changed {
                            dict.remove(b"Filter");
                            dict.remove(b"DecodeParms");
                            dict.remove(b"Length");
                            dict.set("Resources", new_res);
                            let mut s = Stream::new(dict, new_content);
                            let _ = s.compress();
                            let new_id = doc.add_object(s);
                            let xo = xobjects
                                .get_or_insert_with(|| owned_subdict(doc, &resources, b"XObject"));
                            let new_name = unique_name(xo, "RdX");
                            xo.set(new_name.clone(), new_id);
                            replace.insert(
                                ev.op,
                                vec![Operation::new(
                                    "Do",
                                    vec![Object::Name(new_name.into_bytes())],
                                )],
                            );
                            touched_names.insert(name);
                        }
                    }
                    Action::None => {}
                }
            }
        }
    }

    if replace.is_empty() {
        return Ok((content.to_vec(), resources, false));
    }

    let mut new_ops = Vec::with_capacity(ops.len());
    for (i, op) in ops.into_iter().enumerate() {
        match replace.remove(&i) {
            Some(r) => new_ops.extend(r),
            None => new_ops.push(op),
        }
    }

    // Drop XObjects that are no longer drawn, so their data leaves the file.
    if !touched_names.is_empty() {
        let still_used: HashSet<Vec<u8>> = new_ops
            .iter()
            .filter(|o| o.operator == "Do")
            .filter_map(|o| {
                o.operands
                    .first()
                    .and_then(|n| n.as_name().ok())
                    .map(<[u8]>::to_vec)
            })
            .collect();
        let xo = xobjects.get_or_insert_with(|| owned_subdict(doc, &resources, b"XObject"));
        for name in touched_names {
            if !still_used.contains(&name) {
                xo.remove(&name);
            }
        }
    }
    if let Some(xo) = xobjects {
        resources.set("XObject", xo);
    }
    let encoded = Content {
        operations: new_ops,
    }
    .encode()?;
    Ok((encoded, resources, true))
}

fn push_adjust(arr: &mut Vec<Object>, k: f64) {
    if k == 0.0 {
        return;
    }
    if let Some(last) = arr.last_mut()
        && let Some(v) = crate::objects::num(last)
    {
        *last = Object::Real(v + k);
        return;
    }
    arr.push(Object::Real(k));
}

/// Rebuild a text-showing operation without the hit glyphs, keeping the
/// remaining glyphs at their original positions.
fn rewrite_text(
    op: &Operation,
    glyphs: &[Glyph],
    hits: &[bool],
    font_size: f64,
    h_scale: f64,
) -> Vec<Operation> {
    let elems: Vec<Object> = match (op.operator.as_str(), op.operands.last()) {
        ("TJ", Some(Object::Array(a))) => a.clone(),
        (_, Some(s)) => vec![s.clone()],
        _ => Vec::new(),
    };
    let scale = font_size * h_scale;
    let mut arr = Vec::new();
    let mut gi = 0;
    for (ei, el) in elems.iter().enumerate() {
        match resolve_string(el) {
            Some((bytes, fmt)) => {
                let mut cur = Vec::new();
                while gi < glyphs.len() && glyphs[gi].elem == ei {
                    let g = &glyphs[gi];
                    if hits[gi] {
                        if !cur.is_empty() {
                            arr.push(Object::String(std::mem::take(&mut cur), fmt));
                        }
                        if scale != 0.0 {
                            push_adjust(&mut arr, -g.advance * 1000.0 / scale);
                        }
                    } else {
                        cur.extend_from_slice(&bytes[g.bytes.clone()]);
                    }
                    gi += 1;
                }
                if !cur.is_empty() {
                    arr.push(Object::String(cur, fmt));
                }
            }
            None => {
                if let Some(v) = crate::objects::num(el) {
                    push_adjust(&mut arr, v);
                }
            }
        }
    }
    let mut out = Vec::new();
    match op.operator.as_str() {
        "'" => out.push(Operation::new("T*", vec![])),
        "\"" => {
            out.push(Operation::new(
                "Tw",
                vec![op.operands.first().cloned().unwrap_or(Object::Integer(0))],
            ));
            out.push(Operation::new(
                "Tc",
                vec![op.operands.get(1).cloned().unwrap_or(Object::Integer(0))],
            ));
            out.push(Operation::new("T*", vec![]));
        }
        _ => {}
    }
    out.push(Operation::new("TJ", vec![Object::Array(arr)]));
    out
}

fn resolve_string(o: &Object) -> Option<(&[u8], lopdf::StringFormat)> {
    match o {
        Object::String(b, f) => Some((b.as_slice(), *f)),
        _ => None,
    }
}
