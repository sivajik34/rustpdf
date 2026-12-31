//! Small helpers over `lopdf` objects.

use lopdf::{DecompressError, Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::error::{Error, Result, malformed};
use crate::geometry::Rect;

/// Follow references (bounded, to survive reference cycles).
pub(crate) fn resolve<'a>(doc: &'a Document, mut obj: &'a Object) -> &'a Object {
    for _ in 0..32 {
        match obj {
            Object::Reference(id) => match doc.get_object(*id) {
                Ok(o) => obj = o,
                Err(_) => return &Object::Null,
            },
            _ => return obj,
        }
    }
    &Object::Null
}

/// Resolve `obj` and return it as a dictionary (a stream's dictionary counts).
pub(crate) fn as_dict<'a>(doc: &'a Document, obj: &'a Object) -> Option<&'a Dictionary> {
    match resolve(doc, obj) {
        Object::Dictionary(d) => Some(d),
        Object::Stream(s) => Some(&s.dict),
        _ => None,
    }
}

/// Look up `key` in `dict` and resolve it.
pub(crate) fn get<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
    dict.get(key)
        .ok()
        .map(|o| resolve(doc, o))
        .filter(|o| !matches!(o, Object::Null))
}

pub(crate) fn get_dict<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
    key: &[u8],
) -> Option<&'a Dictionary> {
    dict.get(key).ok().and_then(|o| as_dict(doc, o))
}

pub(crate) fn get_name<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
    key: &[u8],
) -> Option<&'a [u8]> {
    get(doc, dict, key).and_then(|o| o.as_name().ok())
}

pub(crate) fn get_num(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<f64> {
    get(doc, dict, key).and_then(num)
}

pub(crate) fn get_array<'a>(
    doc: &'a Document,
    dict: &'a Dictionary,
    key: &[u8],
) -> Option<&'a Vec<Object>> {
    get(doc, dict, key).and_then(|o| o.as_array().ok())
}

pub(crate) fn num(obj: &Object) -> Option<f64> {
    match obj {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(*r),
        _ => None,
    }
}

pub(crate) fn nums(doc: &Document, arr: &[Object]) -> Vec<f64> {
    arr.iter().filter_map(|o| num(resolve(doc, o))).collect()
}

pub(crate) fn rect_of(doc: &Document, obj: &Object) -> Option<Rect> {
    let arr = resolve(doc, obj).as_array().ok()?;
    let v = nums(doc, arr);
    (v.len() == 4).then(|| Rect::new(v[0], v[1], v[2], v[3]))
}

pub(crate) fn rect_obj(r: &Rect) -> Object {
    Object::Array(vec![real(r.x0), real(r.y0), real(r.x1), real(r.y1)])
}

/// A real number object rounded to 4 decimals (keeps files tidy).
pub(crate) fn real(v: f64) -> Object {
    let r = (v * 10000.0).round() / 10000.0;
    if r.fract() == 0.0 && r.abs() < 1e15 {
        Object::Integer(r as i64)
    } else {
        Object::Real(r)
    }
}

/// Format a number for a content stream.
pub(crate) fn fmt_num(v: f64) -> String {
    let r = (v * 10000.0).round() / 10000.0;
    if r.fract() == 0.0 {
        format!("{}", r as i64)
    } else {
        let s = format!("{r:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Decode a PDF text string (UTF-16BE with BOM, UTF-8 with BOM, or PDFDocEncoding).
pub(crate) fn decode_text_string(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .chunks(2)
            .map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.len() >= 3 && bytes[..3] == [0xEF, 0xBB, 0xBF] {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    bytes.iter().map(|&b| pdfdoc_char(b)).collect()
}

/// Encode a PDF text string: PDFDocEncoding when possible, otherwise UTF-16BE.
pub(crate) fn encode_text_string(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    for ch in s.chars() {
        match pdfdoc_byte(ch) {
            Some(b) => out.push(b),
            None => {
                let mut v = vec![0xFE, 0xFF];
                for u in s.encode_utf16() {
                    v.extend_from_slice(&u.to_be_bytes());
                }
                return v;
            }
        }
    }
    out
}

pub(crate) fn text_string_obj(s: &str) -> Object {
    Object::String(encode_text_string(s), lopdf::StringFormat::Literal)
}

pub(crate) fn object_text(doc: &Document, obj: &Object) -> Option<String> {
    match resolve(doc, obj) {
        Object::String(b, _) => Some(decode_text_string(b)),
        Object::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
        _ => None,
    }
}

// PDFDocEncoding differs from Latin-1 in 0x18..0x1F and 0x80..0xA0.
const PDFDOC_HIGH: [char; 33] = [
    '\u{2022}', '\u{2020}', '\u{2021}', '\u{2026}', '\u{2014}', '\u{2013}', '\u{0192}', '\u{2044}',
    '\u{2039}', '\u{203A}', '\u{2212}', '\u{2030}', '\u{201E}', '\u{201C}', '\u{201D}', '\u{2018}',
    '\u{2019}', '\u{201A}', '\u{2122}', '\u{FB01}', '\u{FB02}', '\u{0141}', '\u{0152}', '\u{0160}',
    '\u{0178}', '\u{017D}', '\u{0131}', '\u{0142}', '\u{0153}', '\u{0161}', '\u{017E}', '\u{FFFD}',
    '\u{20AC}',
];

fn pdfdoc_char(b: u8) -> char {
    match b {
        0x80..=0xA0 => PDFDOC_HIGH[(b - 0x80) as usize],
        _ => b as char,
    }
}

fn pdfdoc_byte(ch: char) -> Option<u8> {
    let c = ch as u32;
    if (c < 0x80 && c != 0x18 && !(0x19..=0x1F).contains(&c)) || (0xA1..=0xFF).contains(&c) {
        return Some(c as u8);
    }
    PDFDOC_HIGH
        .iter()
        .position(|&x| x == ch && x != '\u{FFFD}')
        .map(|i| 0x80 + i as u8)
}

/// The catalog's object id.
pub(crate) fn catalog_id(doc: &Document) -> Result<ObjectId> {
    doc.trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(|_| malformed("trailer has no /Root reference"))
}

/// The root `/Pages` node id.
pub(crate) fn pages_root_id(doc: &Document) -> Result<ObjectId> {
    let cat = doc.get_dictionary(catalog_id(doc)?)?;
    cat.get(b"Pages")
        .and_then(Object::as_reference)
        .map_err(|_| malformed("catalog has no /Pages reference"))
}

/// Look up an inheritable page attribute, walking up the page tree.
pub(crate) fn inherited_page_attr(doc: &Document, page_id: ObjectId, key: &[u8]) -> Option<Object> {
    let mut id = page_id;
    for _ in 0..64 {
        let d = doc.get_dictionary(id).ok()?;
        if let Ok(v) = d.get(key) {
            return Some(v.clone());
        }
        id = d.get(b"Parent").and_then(Object::as_reference).ok()?;
    }
    None
}

/// The page's resource dictionary as an owned value (inheritance resolved).
pub(crate) fn page_resources(doc: &Document, page_id: ObjectId) -> Dictionary {
    inherited_page_attr(doc, page_id, b"Resources")
        .and_then(|o| as_dict(doc, &o).cloned())
        .unwrap_or_default()
}

/// Resolve a sub-dictionary of an owned resource dictionary into an owned value.
pub(crate) fn owned_subdict(doc: &Document, res: &Dictionary, key: &[u8]) -> Dictionary {
    res.get(key)
        .ok()
        .and_then(|o| as_dict(doc, o).cloned())
        .unwrap_or_default()
}

/// The page's MediaBox (inherited), defaulting to US Letter.
pub(crate) fn page_media_box(doc: &Document, page_id: ObjectId) -> Rect {
    inherited_page_attr(doc, page_id, b"MediaBox")
        .and_then(|o| rect_of(doc, &o))
        .unwrap_or(Rect::new(0.0, 0.0, 612.0, 792.0))
}

/// Pick a resource name with the given prefix that is not already used in `dict`.
pub(crate) fn unique_name(dict: &Dictionary, prefix: &str) -> String {
    (1..)
        .map(|i| format!("{prefix}{i}"))
        .find(|n| !dict.has(n.as_bytes()))
        .expect("unbounded iterator")
}

/// Page content and forms larger than this are refused, because a small file
/// can expand to any size.
const MAX_CONTENT: usize = 64 << 20;

/// The decoded content streams of a page.
pub(crate) fn page_content(doc: &Document, page_id: ObjectId) -> Result<Vec<u8>> {
    Ok(checked_page_content(doc, page_id)?.0)
}

/// The decoded content streams of a page, and whether all of it is in the file
/// and could be decompressed.
pub(crate) fn checked_page_content(doc: &Document, page_id: ObjectId) -> Result<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut intact = true;
    let Ok(contents) = doc.get_dictionary(page_id)?.get(b"Contents") else {
        return Ok((out, intact));
    };
    let items = match resolve(doc, contents) {
        Object::Array(a) => a.as_slice(),
        _ => std::slice::from_ref(contents),
    };
    for item in items {
        let Object::Stream(s) = resolve(doc, item) else {
            intact = false;
            continue;
        };
        let (data, ok) = decode(s, MAX_CONTENT.saturating_sub(out.len()))?;
        intact &= ok;
        out.extend_from_slice(&data);
        out.push(b'\n');
    }
    Ok((out, intact))
}

/// Decoded data of a stream and whether decoding worked; if not, the data is
/// as stored. Fails if there is more than `limit`.
fn decode(s: &lopdf::Stream, limit: usize) -> Result<(Vec<u8>, bool)> {
    let too_large = || Error::Malformed("the content of a page is too large".into());
    let (data, ok) = if s.dict.has(b"Filter") {
        match s.decompressed_content_with_limit(limit) {
            Ok(data) => (data, true),
            Err(lopdf::Error::Decompress(DecompressError::MemoryLimitExceeded { .. })) => {
                return Err(too_large());
            }
            Err(_) => (s.content.clone(), false),
        }
    } else {
        (s.content.clone(), true)
    };
    if data.len() > limit {
        return Err(too_large());
    }
    Ok((data, ok))
}

/// Decoded content of a form XObject or another stream with drawing operators.
pub(crate) fn form_content(s: &lopdf::Stream) -> Result<Vec<u8>> {
    Ok(decode(s, MAX_CONTENT)?.0)
}

/// Draw `under` below and `over` above a page's existing content, which is
/// isolated so that its graphics state does not leak into `over`.
pub(crate) fn wrap_page_content(
    doc: &mut Document,
    page_id: ObjectId,
    under: &str,
    over: &str,
) -> Result<()> {
    let pre = doc.add_object(Stream::new(
        dictionary! {},
        format!("{under}q\n").into_bytes(),
    ));
    let mut contents: Vec<Object> = vec![pre.into()];
    if let Ok(c) = doc.get_dictionary(page_id)?.get(b"Contents") {
        match resolve(doc, c) {
            Object::Array(a) => contents.extend(a.iter().cloned()),
            Object::Stream(_) => contents.push(c.clone()),
            _ => {}
        }
    }
    let post = doc.add_object(Stream::new(
        dictionary! {},
        format!("\nQ\n{over}").into_bytes(),
    ));
    contents.push(post.into());
    doc.get_dictionary_mut(page_id)?.set("Contents", contents);
    Ok(())
}

/// Decoded content of a stream object. Empty if it is unreasonably large.
pub(crate) fn stream_data(s: &lopdf::Stream) -> Vec<u8> {
    form_content(s).unwrap_or_default()
}

pub(crate) fn hex_string(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2 + 2);
    s.push('<');
    for b in bytes {
        s.push_str(&format!("{b:02X}"));
    }
    s.push('>');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_string_round_trip() {
        for s in ["Hello", "Café – 5€", "日本語"] {
            assert_eq!(decode_text_string(&encode_text_string(s)), s);
        }
    }

    #[test]
    fn number_format() {
        assert_eq!(fmt_num(12.0), "12");
        assert_eq!(fmt_num(1.50), "1.5");
        assert_eq!(fmt_num(-0.33333), "-0.3333");
    }
}
