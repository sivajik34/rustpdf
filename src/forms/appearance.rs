//! Appearance stream generation for form widgets.
//!
//! Viewers (and flattening) draw a widget from its `/AP` stream, not from its
//! value, so every value change regenerates the appearance here.

use lopdf::{Document, Object, ObjectId, Stream, dictionary};

use super::{FF_COMB, FF_MULTILINE, FF_PASSWORD, acroform, ensure_acroform, inherited};
use crate::embed::{Encoder, Font};
use crate::error::Result;
use crate::fonts::{FontInfo, encode_win_ansi};
use crate::geometry::Rect;
use crate::objects::{
    as_dict, fmt_num, get, get_dict, get_num, hex_string, nums, object_text, owned_subdict, rect_of,
};

/// Parsed default appearance string (`/DA`), e.g. `/Helv 0 Tf 0 g`.
#[derive(Debug, Clone)]
pub(crate) struct Da {
    pub font: Vec<u8>,
    pub size: f64,
    pub color: String,
}

pub(crate) fn parse_da(da: &str) -> Da {
    let toks: Vec<&str> = da.split_whitespace().collect();
    let mut out = Da {
        font: b"Helv".to_vec(),
        size: 0.0,
        color: String::new(),
    };
    let mut skip = std::collections::HashSet::new();
    if let Some(i) = toks.iter().position(|t| *t == "Tf")
        && i >= 2
    {
        out.font = toks[i - 2].trim_start_matches('/').as_bytes().to_vec();
        out.size = toks[i - 1].parse().unwrap_or(0.0);
        skip.extend([i - 2, i - 1, i]);
    }
    out.color = toks
        .iter()
        .enumerate()
        .filter(|(i, _)| !skip.contains(i))
        .map(|(_, t)| *t)
        .collect::<Vec<_>>()
        .join(" ");
    if out.color.is_empty() {
        out.color = "0 g".into();
    }
    out
}

/// Everything needed to draw one widget.
#[derive(Debug, Clone)]
pub(crate) struct ApParams {
    pub rect: Rect,
    pub rotation: i64,
    pub background: Option<Vec<f64>>,
    pub border_color: Option<Vec<f64>>,
    pub border_width: f64,
    pub da: Da,
    pub align: i64,
    pub flags: u32,
    pub max_len: Option<usize>,
    pub caption: Option<String>,
}

impl ApParams {
    pub fn read(doc: &Document, field: ObjectId, widget: ObjectId, flags: u32) -> ApParams {
        let w = doc.get_dictionary(widget).ok();
        let rect = w
            .and_then(|w| w.get(b"Rect").ok())
            .and_then(|r| rect_of(doc, r))
            .unwrap_or(Rect::new(0.0, 0.0, 100.0, 20.0));
        let mk = w.and_then(|w| get_dict(doc, w, b"MK"));
        let color = |key: &[u8]| {
            mk.and_then(|m| get(doc, m, key))
                .and_then(|o| o.as_array().ok())
                .map(|a| nums(doc, a))
                .filter(|v| !v.is_empty())
        };
        let af = acroform(doc);
        let da_str = w
            .and_then(|w| get(doc, w, b"DA"))
            .or_else(|| inherited(doc, field, b"DA"))
            .or_else(|| af.and_then(|a| get(doc, a, b"DA")))
            .and_then(|o| object_text(doc, o))
            .unwrap_or_else(|| "/Helv 0 Tf 0 g".into());
        let align = w
            .and_then(|w| get(doc, w, b"Q"))
            .or_else(|| inherited(doc, field, b"Q"))
            .or_else(|| af.and_then(|a| get(doc, a, b"Q")))
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(0);
        let border_color = color(b"BC");
        let bs_width = w
            .and_then(|w| get_dict(doc, w, b"BS"))
            .and_then(|bs| get_num(doc, bs, b"W"));
        ApParams {
            rect,
            rotation: mk.and_then(|m| get_num(doc, m, b"R")).unwrap_or(0.0) as i64,
            background: color(b"BG"),
            border_width: if border_color.is_some() {
                bs_width.unwrap_or(1.0)
            } else {
                0.0
            },
            border_color,
            da: parse_da(&da_str),
            align,
            flags,
            max_len: inherited(doc, field, b"MaxLen")
                .and_then(|o| o.as_i64().ok())
                .map(|v| v.max(0) as usize),
            caption: mk
                .and_then(|m| get(doc, m, b"CA"))
                .and_then(|o| object_text(doc, o)),
        }
    }

    /// Width and height of the appearance box (swapped for 90/270° rotation).
    fn size(&self) -> (f64, f64) {
        let (w, h) = (self.rect.width(), self.rect.height());
        if self.rotation.rem_euclid(180) == 90 {
            (h, w)
        } else {
            (w, h)
        }
    }

    fn matrix(&self) -> Option<Object> {
        let (w, h) = (self.rect.width(), self.rect.height());
        let m: [f64; 6] = match self.rotation.rem_euclid(360) {
            90 => [0.0, 1.0, -1.0, 0.0, w, 0.0],
            180 => [-1.0, 0.0, 0.0, -1.0, w, h],
            270 => [0.0, -1.0, 1.0, 0.0, 0.0, h],
            _ => return None,
        };
        Some(Object::Array(
            m.iter().map(|v| crate::objects::real(*v)).collect(),
        ))
    }
}

fn color_op(c: &[f64], stroke: bool) -> Option<String> {
    let s: Vec<String> = c.iter().map(|v| fmt_num(*v)).collect();
    let op = match (c.len(), stroke) {
        (1, false) => "g",
        (1, true) => "G",
        (3, false) => "rg",
        (3, true) => "RG",
        (4, false) => "k",
        (4, true) => "K",
        _ => return None,
    };
    Some(format!("{} {op}", s.join(" ")))
}

fn frame(p: &ApParams, w: f64, h: f64) -> String {
    let mut s = String::new();
    if let Some(op) = p.background.as_deref().and_then(|c| color_op(c, false)) {
        s += &format!("{op} 0 0 {} {} re f\n", fmt_num(w), fmt_num(h));
    }
    if p.border_width > 0.0
        && let Some(op) = p.border_color.as_deref().and_then(|c| color_op(c, true))
    {
        let b = p.border_width;
        s += &format!(
            "{op} {} w {} {} {} {} re S\n",
            fmt_num(b),
            fmt_num(b / 2.0),
            fmt_num(b / 2.0),
            fmt_num(w - b),
            fmt_num(h - b)
        );
    }
    s
}

/// Font resource used to draw a widget: (resource name, font object, metrics).
fn pick_font(doc: &mut Document, name: &[u8]) -> Result<(Vec<u8>, Object, FontInfo)> {
    let found = acroform(doc)
        .and_then(|af| get_dict(doc, af, b"DR"))
        .and_then(|dr| get_dict(doc, dr, b"Font"))
        .and_then(|f| f.get(name).ok().cloned());
    if let Some(obj) = found
        && let Some(d) = as_dict(doc, &obj)
    {
        let is_type0 = d
            .get(b"Subtype")
            .and_then(Object::as_name)
            .map(|s| s == b"Type0")
            .unwrap_or(false);
        if !is_type0 {
            let info = FontInfo::load(doc, d);
            return Ok((name.to_vec(), obj, info));
        }
    }
    let (n, obj) = ensure_dr_font(doc, "Helv", "Helvetica")?;
    Ok((n, obj, FontInfo::helvetica()))
}

/// Make sure the AcroForm `/DR` has a standard Type1 font; returns (resource name, reference).
pub(crate) fn ensure_dr_font(
    doc: &mut Document,
    name: &str,
    base_font: &str,
) -> Result<(Vec<u8>, Object)> {
    let dr = acroform(doc)
        .and_then(|af| get_dict(doc, af, b"DR"))
        .cloned()
        .unwrap_or_default();
    let mut fonts = owned_subdict(doc, &dr, b"Font");
    let mut res_name = name.to_string();
    if let Ok(existing) = fonts.get(name.as_bytes()) {
        let ok = as_dict(doc, existing)
            .and_then(|d| d.get(b"BaseFont").ok().and_then(|b| b.as_name().ok()))
            .is_some_and(|b| b == base_font.as_bytes());
        if ok {
            return Ok((name.as_bytes().to_vec(), existing.clone()));
        }
        res_name = crate::objects::unique_name(&fonts, &format!("PF{name}"));
    }
    let mut font = dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => Object::Name(base_font.as_bytes().to_vec()),
    };
    if base_font != "ZapfDingbats" && base_font != "Symbol" {
        font.set("Encoding", "WinAnsiEncoding");
    }
    let id = doc.add_object(font);
    fonts.set(res_name.clone(), id);
    let mut dr = dr;
    dr.set("Font", fonts);
    ensure_acroform(doc)?.set("DR", dr);
    Ok((res_name.into_bytes(), Object::Reference(id)))
}

pub(crate) struct ChoiceList<'a> {
    pub labels: &'a [String],
    pub selected: &'a [usize],
}

fn wrap(text: &str, enc: &Encoder, size: f64, width: f64) -> (Vec<Vec<u8>>, bool) {
    let font = &enc.info;
    let space = enc.encode(" ").0;
    let mut lines = Vec::new();
    let mut lossless = true;
    for para in text.split('\n') {
        let para = para.trim_end_matches('\r');
        let mut line: Vec<u8> = Vec::new();
        for word in para.split(' ') {
            let (wb, ok) = enc.encode(word);
            lossless &= ok;
            let candidate = if line.is_empty() {
                wb.clone()
            } else {
                [line.as_slice(), &space, wb.as_slice()].concat()
            };
            if font.text_width(&candidate, size) <= width
                || line.is_empty() && font.text_width(&wb, size) <= width
            {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            // Break words longer than a line.
            let mut piece = Vec::new();
            for c in wb.chunks(enc.unit()) {
                if !piece.is_empty() && font.text_width(&[&piece, c].concat(), size) > width {
                    lines.push(std::mem::take(&mut piece));
                }
                piece.extend_from_slice(c);
            }
            line = piece;
        }
        lines.push(line);
    }
    (lines, lossless)
}

/// Draw a text field, combo box or list box and install it as the widget's normal appearance.
/// Returns false if some characters could not be encoded in the font.
pub(crate) fn render_text_like(
    doc: &mut Document,
    fallback: Option<&Font>,
    widget: ObjectId,
    p: &ApParams,
    text: &str,
    list: Option<ChoiceList<'_>>,
) -> Result<bool> {
    let shown: String = if p.flags & FF_PASSWORD != 0 {
        "*".repeat(text.chars().count())
    } else {
        text.to_string()
    };
    let all_text = match &list {
        Some(list) => list.labels.concat(),
        // Wrapping re-joins words with spaces.
        None => format!("{shown} "),
    };
    let (font_name, font_obj, enc) = match Encoder::fallback(doc, fallback, &all_text)? {
        Some(enc) => (
            b"Embedded".to_vec(),
            enc.embedded_id().map_or(Object::Null, Object::Reference),
            enc,
        ),
        None => {
            let (name, obj, info) = pick_font(doc, &p.da.font)?;
            (name, obj, Encoder::simple(info))
        }
    };
    let font = &enc.info;
    let (w, h) = p.size();
    let pad = p.border_width.max(1.0) + 1.0;
    let avail_w = (w - 2.0 * pad).max(1.0);
    let (asc, desc) = (font.ascent, font.descent);
    let fname = format!("/{}", String::from_utf8_lossy(&font_name));
    let color = &p.da.color;
    let mut lossless = true;

    let mut body = String::new();
    let line = |x: f64, y: f64, bytes: &[u8]| {
        format!(
            "1 0 0 1 {} {} Tm {} Tj\n",
            fmt_num(x),
            fmt_num(y),
            hex_string(bytes)
        )
    };
    let aligned = |tw: f64| match p.align {
        1 => (w - tw) / 2.0,
        2 => w - pad - tw,
        _ => pad,
    };

    if let Some(list) = list {
        let fs = if p.da.size > 0.0 {
            p.da.size
        } else {
            12.0_f64.min((h - 2.0 * pad) / 1.15).max(4.0)
        };
        let lh = fs * 1.15;
        let mut highlight = String::new();
        let mut y_top = h - pad;
        for (i, label) in list.labels.iter().enumerate() {
            let y = y_top - lh;
            if y < -lh {
                break;
            }
            if list.selected.contains(&i) {
                highlight += &format!(
                    "0.6 0.75 0.86 rg {} {} {} {} re f\n",
                    fmt_num(pad),
                    fmt_num(y),
                    fmt_num(w - 2.0 * pad),
                    fmt_num(lh)
                );
            }
            let (bytes, ok) = enc.encode(label);
            lossless &= ok;
            let baseline = y + (lh - (asc - desc) * fs) / 2.0 - desc * fs;
            body += &line(aligned(font.text_width(&bytes, fs)), baseline, &bytes);
            y_top = y;
        }
        let content = format!(
            "/Tx BMC\nq\n{}{}q {} {} {} {} re W n\nBT\n{fname} {} Tf {color}\n{body}ET\nQ\nQ\nEMC\n",
            frame(p, w, h),
            highlight,
            fmt_num(pad / 2.0),
            fmt_num(pad / 2.0),
            fmt_num(w - pad),
            fmt_num(h - pad),
            fmt_num(fs)
        );
        install(doc, widget, p, &font_name, font_obj, content)?;
        return Ok(lossless);
    }

    let fs;
    if p.flags & FF_MULTILINE != 0 {
        let mut size = if p.da.size > 0.0 { p.da.size } else { 12.0 };
        let mut wrapped = wrap(&shown, &enc, size, avail_w);
        if p.da.size <= 0.0 {
            while size > 4.0 && wrapped.0.len() as f64 * size * 1.15 > h - 2.0 * pad {
                size -= 0.5;
                wrapped = wrap(&shown, &enc, size, avail_w);
            }
        }
        fs = size;
        lossless &= wrapped.1;
        let mut y = h - pad - asc * fs;
        for l in wrapped.0 {
            body += &line(aligned(font.text_width(&l, fs)), y, &l);
            y -= fs * 1.15;
        }
    } else {
        let (bytes, ok) = enc.encode(&shown);
        lossless &= ok;
        let comb = p.max_len.filter(|m| *m > 0 && p.flags & FF_COMB != 0);
        let mut size = p.da.size;
        if size <= 0.0 {
            size = ((h - 2.0 * pad) / 1.15).max(4.0);
            let tw = font.text_width(&bytes, size);
            if comb.is_none() && tw > avail_w && tw > 0.0 {
                size = (size * avail_w / tw).max(4.0);
            }
        }
        fs = size;
        let y = (h - (asc - desc) * fs) / 2.0 - desc * fs;
        if let Some(cells) = comb {
            let cell = w / cells as f64;
            for (i, c) in bytes.chunks(enc.unit()).enumerate().take(cells) {
                let cw = font.text_width(c, fs);
                body += &line(i as f64 * cell + (cell - cw) / 2.0, y, c);
            }
        } else {
            body += &line(aligned(font.text_width(&bytes, fs)), y, &bytes);
        }
    }
    let content = format!(
        "/Tx BMC\nq\n{}q {} {} {} {} re W n\nBT\n{fname} {} Tf {color}\n{body}ET\nQ\nQ\nEMC\n",
        frame(p, w, h),
        fmt_num(pad / 2.0),
        fmt_num(pad / 2.0),
        fmt_num(w - pad),
        fmt_num(h - pad),
        fmt_num(fs)
    );
    install(doc, widget, p, &font_name, font_obj, content)?;
    Ok(lossless)
}

fn form_xobject(p: &ApParams, resources: lopdf::Dictionary, content: String) -> Stream {
    let (w, h) = p.size();
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Form",
        "BBox" => vec![0.into(), 0.into(), crate::objects::real(w), crate::objects::real(h)],
        "Resources" => resources,
    };
    if let Some(m) = p.matrix() {
        dict.set("Matrix", m);
    }
    Stream::new(dict, content.into_bytes())
}

fn install(
    doc: &mut Document,
    widget: ObjectId,
    p: &ApParams,
    font_name: &[u8],
    font: Object,
    content: String,
) -> Result<()> {
    let resources = dictionary! { "Font" => dictionary! { font_name.to_vec() => font } };
    let id = doc.add_object(form_xobject(p, resources, content));
    doc.get_dictionary_mut(widget)?
        .set("AP", dictionary! { "N" => id });
    Ok(())
}

/// Create on/off appearances for a checkbox or radio widget that has none.
pub(crate) fn render_button_states(
    doc: &mut Document,
    widget: ObjectId,
    p: &ApParams,
    on: &str,
    radio: bool,
) -> Result<()> {
    let (font_name, font_obj) = ensure_dr_font(doc, "ZaDb", "ZapfDingbats")?;
    let (w, h) = p.size();
    let glyph = p
        .caption
        .clone()
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| if radio { "l".into() } else { "4".into() });
    let fs = if p.da.size > 0.0 {
        p.da.size
    } else {
        (w.min(h) * 0.8).max(4.0)
    };
    let (x, y) = ((w - 0.8 * fs) / 2.0, (h - 0.7 * fs) / 2.0);
    let (bytes, _) = encode_win_ansi(&glyph);
    let on_content = format!(
        "q\n{}BT /{} {} Tf {} {} {} Td {} Tj ET\nQ\n",
        frame(p, w, h),
        String::from_utf8_lossy(&font_name),
        fmt_num(fs),
        p.da.color,
        fmt_num(x),
        fmt_num(y),
        hex_string(&bytes)
    );
    let off_content = format!("q\n{}Q\n", frame(p, w, h));
    let res = dictionary! { "Font" => dictionary! { font_name.clone() => font_obj } };
    let on_id = doc.add_object(form_xobject(p, res, on_content));
    let off_id = doc.add_object(form_xobject(p, lopdf::Dictionary::new(), off_content));
    let normal = dictionary! { on.as_bytes().to_vec() => on_id, "Off" => off_id };
    doc.get_dictionary_mut(widget)?
        .set("AP", dictionary! { "N" => normal });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn da_parsing() {
        let d = parse_da("/Helv 10 Tf 1 0 0 rg");
        assert_eq!(d.font, b"Helv");
        assert_eq!(d.size, 10.0);
        assert_eq!(d.color, "1 0 0 rg");
        let d = parse_da("0 g /F1 0 Tf");
        assert_eq!(d.font, b"F1");
        assert_eq!(d.color, "0 g");
    }

    #[test]
    fn wrapping() {
        let f = FontInfo::helvetica();
        let enc = Encoder::simple(FontInfo::helvetica());
        let (lines, ok) = wrap("the quick brown fox jumps", &enc, 10.0, 60.0);
        assert!(ok);
        assert!(lines.len() > 1);
        for l in &lines {
            assert!(
                f.text_width(l, 10.0) <= 60.0 + 1e-9,
                "{:?}",
                String::from_utf8_lossy(l)
            );
        }
    }
}
