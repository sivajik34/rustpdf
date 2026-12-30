//! A content-stream interpreter that tracks the graphics and text state and
//! reports where every glyph, image and form XObject lands on the page.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use lopdf::content::Operation;
use lopdf::{Dictionary, Document, Object};

use crate::fonts::FontInfo;
use crate::geometry::{Matrix, Rect};
use crate::objects::{as_dict, get_dict, num, resolve};

/// One glyph drawn by a text-showing operator.
#[derive(Debug, Clone)]
pub(crate) struct Glyph {
    /// Index of the element in the operator's string/array operand (always 0 for `Tj`).
    pub elem: usize,
    /// Byte range of the code inside that string element.
    pub bytes: Range<usize>,
    /// Bounding box in the coordinate space of the caller's initial CTM (page user space).
    pub bbox: Rect,
    /// Horizontal displacement in text space, including char/word spacing and scaling.
    pub advance: f64,
    pub text: String,
    /// The font says which characters the glyph stands for.
    pub certain: bool,
    /// Approximate font size in user space (used for layout heuristics).
    pub size: f64,
    /// Where the glyph starts and ends on its baseline, in user space.
    pub start: (f64, f64),
    pub end: (f64, f64),
    /// Direction of the text, as a unit vector.
    pub dir: (f64, f64),
}

#[derive(Debug, Clone)]
pub(crate) enum EventKind {
    Text {
        glyphs: Vec<Glyph>,
        font_size: f64,
        h_scale: f64,
        font: Rc<FontInfo>,
        /// Resource name of the font.
        font_name: Vec<u8>,
    },
    XObject {
        name: Vec<u8>,
        ctm: Matrix,
    },
    InlineImage {
        ctm: Matrix,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct Event {
    /// Index of the operation in the analysed slice.
    pub op: usize,
    pub kind: EventKind,
}

#[derive(Clone)]
struct GState {
    ctm: Matrix,
    char_spacing: f64,
    word_spacing: f64,
    h_scale: f64,
    leading: f64,
    font: Option<Rc<FontInfo>>,
    font_name: Vec<u8>,
    font_size: f64,
    rise: f64,
}

pub(crate) fn operand_nums(ops: &[Object]) -> Vec<f64> {
    ops.iter().map(|o| num(o).unwrap_or(0.0)).collect()
}

/// Analyse a sequence of operations drawn with `resources` under `ctm`.
pub(crate) fn analyze(
    doc: &Document,
    ops: &[Operation],
    resources: &Dictionary,
    ctm: Matrix,
) -> Vec<Event> {
    let fonts_dict = get_dict(doc, resources, b"Font");
    let mut font_cache: HashMap<Vec<u8>, Rc<FontInfo>> = HashMap::new();
    let mut gs = GState {
        ctm,
        char_spacing: 0.0,
        word_spacing: 0.0,
        h_scale: 1.0,
        leading: 0.0,
        font: None,
        font_name: Vec::new(),
        font_size: 0.0,
        rise: 0.0,
    };
    let mut stack: Vec<GState> = Vec::new();
    let mut tm = Matrix::IDENTITY;
    let mut tlm = Matrix::IDENTITY;
    let mut events = Vec::new();

    for (index, op) in ops.iter().enumerate() {
        let o = &op.operands;
        match op.operator.as_str() {
            "q" => stack.push(gs.clone()),
            "Q" => {
                if let Some(s) = stack.pop() {
                    gs = s;
                }
            }
            "cm" => {
                if let Some(m) = Matrix::from_operands(&operand_nums(o)) {
                    gs.ctm = m.then(&gs.ctm);
                }
            }
            "BT" => {
                tm = Matrix::IDENTITY;
                tlm = Matrix::IDENTITY;
            }
            "Tc" => gs.char_spacing = o.first().and_then(num).unwrap_or(0.0),
            "Tw" => gs.word_spacing = o.first().and_then(num).unwrap_or(0.0),
            "Tz" => gs.h_scale = o.first().and_then(num).unwrap_or(100.0) / 100.0,
            "TL" => gs.leading = o.first().and_then(num).unwrap_or(0.0),
            "Ts" => gs.rise = o.first().and_then(num).unwrap_or(0.0),
            "Tf" => {
                if let (Some(Object::Name(name)), Some(size)) = (o.first(), o.get(1).and_then(num))
                {
                    gs.font_size = size;
                    let info = font_cache.entry(name.clone()).or_insert_with(|| {
                        let dict = fonts_dict
                            .and_then(|f| f.get(name).ok())
                            .and_then(|f| as_dict(doc, f));
                        Rc::new(
                            dict.map(|d| FontInfo::load(doc, d))
                                .unwrap_or_else(FontInfo::helvetica),
                        )
                    });
                    gs.font = Some(info.clone());
                    gs.font_name = name.clone();
                }
            }
            "Td" | "TD" => {
                let n = operand_nums(o);
                if n.len() == 2 {
                    if op.operator == "TD" {
                        gs.leading = -n[1];
                    }
                    tlm = Matrix::translate(n[0], n[1]).then(&tlm);
                    tm = tlm;
                }
            }
            "Tm" => {
                if let Some(m) = Matrix::from_operands(&operand_nums(o)) {
                    tm = m;
                    tlm = m;
                }
            }
            "T*" => {
                tlm = Matrix::translate(0.0, -gs.leading).then(&tlm);
                tm = tlm;
            }
            "Tj" | "'" | "\"" | "TJ" => {
                if op.operator == "'" || op.operator == "\"" {
                    if op.operator == "\"" {
                        let n = operand_nums(&o[..o.len().min(2)]);
                        if n.len() == 2 {
                            gs.word_spacing = n[0];
                            gs.char_spacing = n[1];
                        }
                    }
                    tlm = Matrix::translate(0.0, -gs.leading).then(&tlm);
                    tm = tlm;
                }
                let elems: Vec<&Object> = match (op.operator.as_str(), o.last()) {
                    ("TJ", Some(Object::Array(a))) => a.iter().collect(),
                    (_, Some(s @ Object::String(..))) => vec![s],
                    _ => continue,
                };
                let font = gs
                    .font
                    .clone()
                    .unwrap_or_else(|| Rc::new(FontInfo::helvetica()));
                let glyphs = show_text(&font, &gs, &mut tm, &elems);
                events.push(Event {
                    op: index,
                    kind: EventKind::Text {
                        glyphs,
                        font_size: gs.font_size,
                        // Applies to horizontal text only.
                        h_scale: if font.vertical { 1.0 } else { gs.h_scale },
                        font,
                        font_name: gs.font_name.clone(),
                    },
                });
            }
            "Do" => {
                if let Some(Object::Name(name)) = o.first() {
                    events.push(Event {
                        op: index,
                        kind: EventKind::XObject {
                            name: name.clone(),
                            ctm: gs.ctm,
                        },
                    });
                }
            }
            "BI" => events.push(Event {
                op: index,
                kind: EventKind::InlineImage { ctm: gs.ctm },
            }),
            _ => {}
        }
    }
    events
}

fn show_text(font: &FontInfo, gs: &GState, tm: &mut Matrix, elems: &[&Object]) -> Vec<Glyph> {
    let fs = gs.font_size;
    let th = if font.vertical { 1.0 } else { gs.h_scale };
    let along = |distance: f64| {
        if font.vertical {
            Matrix::translate(0.0, distance)
        } else {
            Matrix::translate(distance, 0.0)
        }
    };
    let mut glyphs: Vec<Glyph> = Vec::new();
    // Where the last glyph ends without the character spacing.
    let mut bare_end = None;
    for (elem, obj) in elems.iter().enumerate() {
        match obj {
            Object::String(bytes, _) => {
                for (code, range) in font.codes(bytes) {
                    let w0 = font.width(code);
                    let trm = Matrix::new(fs * th, 0.0, 0.0, fs, 0.0, gs.rise)
                        .then(tm)
                        .then(&gs.ctm);
                    // Vertical text is centred, and hangs below its origin.
                    let (dx, dy) = if font.vertical {
                        (-w0 / 2.0, -0.88)
                    } else {
                        (0.0, 0.0)
                    };
                    let bbox = trm.apply_rect(&Rect::new(
                        dx,
                        dy + font.descent,
                        dx + w0.max(0.1),
                        dy + font.ascent,
                    ));
                    let m = tm.then(&gs.ctm);
                    let scale = (m.a * m.d - m.b * m.c).abs().sqrt();
                    let word_spacing = if range.len() == 1 && code == 32 {
                        gs.word_spacing
                    } else {
                        0.0
                    };
                    let extent = if font.vertical { -fs } else { w0 * fs };
                    let advance = (extent + gs.char_spacing + word_spacing) * th;
                    let point = |distance: f64| along(distance).then(&m).apply(0.0, 0.0);
                    let start = point(0.0);
                    let ahead = point(if font.vertical { -1.0 } else { 1.0 });
                    let (x, y) = (ahead.0 - start.0, ahead.1 - start.1);
                    let length = x.hypot(y).max(1e-9);
                    bare_end = Some(point(extent * th));
                    glyphs.push(Glyph {
                        elem,
                        bytes: range,
                        bbox,
                        advance,
                        text: font.decode(code),
                        certain: font.is_certain(code),
                        size: (fs * scale).abs(),
                        start,
                        // Letter spacing is not a gap between words.
                        end: point((extent + gs.char_spacing) * th),
                        dir: (x / length, y / length),
                    });
                    *tm = along(advance).then(tm);
                }
            }
            other => {
                if let Some(n) = num(other) {
                    *tm = along(-n / 1000.0 * fs * th).then(tm);
                }
            }
        }
    }
    if let (Some(last), Some(end)) = (glyphs.last_mut(), bare_end) {
        last.end = end;
    }
    glyphs
}

/// An XObject referenced from a resource dictionary.
pub(crate) struct XObjectRef<'a> {
    pub stream: &'a lopdf::Stream,
}

impl XObjectRef<'_> {
    pub fn is_form(&self) -> bool {
        self.stream
            .dict
            .get(b"Subtype")
            .and_then(Object::as_name)
            .map(|n| n == b"Form")
            .unwrap_or(false)
    }

    pub fn is_image(&self) -> bool {
        self.stream
            .dict
            .get(b"Subtype")
            .and_then(Object::as_name)
            .map(|n| n == b"Image")
            .unwrap_or(false)
    }

    /// The form's own matrix (identity when absent).
    pub fn matrix(&self, doc: &Document) -> Matrix {
        self.stream
            .dict
            .get(b"Matrix")
            .ok()
            .and_then(|m| resolve(doc, m).as_array().ok())
            .and_then(|a| Matrix::from_operands(&crate::objects::nums(doc, a)))
            .unwrap_or_default()
    }

    pub fn bbox(&self, doc: &Document) -> Option<Rect> {
        self.stream
            .dict
            .get(b"BBox")
            .ok()
            .and_then(|b| crate::objects::rect_of(doc, b))
    }

    /// Resources of a form XObject, falling back to the parent's.
    pub fn resources(&self, doc: &Document, parent: &Dictionary) -> Dictionary {
        self.stream
            .dict
            .get(b"Resources")
            .ok()
            .and_then(|r| as_dict(doc, r).cloned())
            .unwrap_or_else(|| parent.clone())
    }
}

pub(crate) fn lookup_xobject<'a>(
    doc: &'a Document,
    resources: &'a Dictionary,
    name: &[u8],
) -> Option<XObjectRef<'a>> {
    let xobjects = get_dict(doc, resources, b"XObject")?;
    let entry = xobjects.get(name).ok()?;
    match resolve(doc, entry) {
        Object::Stream(stream) => Some(XObjectRef { stream }),
        _ => None,
    }
}

/// Where a unit-square image lands under `ctm`.
pub(crate) fn image_bbox(ctm: &Matrix) -> Rect {
    ctm.apply_rect(&Rect::new(0.0, 0.0, 1.0, 1.0))
}
