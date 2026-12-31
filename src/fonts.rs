//! Just enough font handling to position glyphs and map them to Unicode.
//!
//! This is not a font renderer: it reads glyph advance widths, ascent/descent
//! and the code → Unicode mapping, which is what text search, redaction and
//! form appearance generation need.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lopdf::{Dictionary, Document, Object};

use crate::glyphnames::text_of;
use crate::objects::{
    as_dict, get, get_array, get_dict, get_name, get_num, num, resolve, stream_data,
};

/// How strings are split into character codes.
#[derive(Debug, Clone)]
enum Codes {
    OneByte,
    TwoBytes,
    /// Codes whose bytes all lie between those of a lower and an upper bound.
    Ranges(Vec<(Vec<u8>, Vec<u8>)>),
}

/// What a code stands for.
#[derive(Debug, Clone)]
pub(crate) struct Known {
    /// See [`FontInfo::width`].
    pub width: f64,
    /// See [`FontInfo::decode`].
    pub text: Rc<str>,
    /// See [`FontInfo::is_certain`].
    pub certain: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct FontInfo {
    codes: Codes,
    /// Glyph selector (CID) for each code, if they differ.
    cids: Option<HashMap<u32, u32>>,
    /// Text for each CID, read from the embedded font.
    cid_text: HashMap<u32, String>,
    /// Codes are UTF-16.
    unicode_codes: bool,
    /// Text runs from top to bottom.
    pub vertical: bool,
    composite: bool,
    /// What is known about codes that were looked up already.
    known: RefCell<Vec<Option<Known>>>,
    widths: HashMap<u32, f64>,
    default_width: f64,
    /// Converts glyph-space widths to text space per unit of font size.
    scale: f64,
    to_unicode: HashMap<u32, String>,
    encoding: Box<[char; 256]>,
    /// Codes that stand for several characters.
    names: HashMap<u32, String>,
    /// Codes whose character is only a guess.
    guessed: HashSet<u32>,
    /// The font has the glyphs that `encoding` promises (it is not a subset).
    complete: bool,
    /// Ascent and descent in text space per unit of font size (e.g. 0.8 and -0.2).
    pub ascent: f64,
    pub descent: f64,
}

impl FontInfo {
    /// Standard Helvetica with WinAnsiEncoding.
    pub fn helvetica() -> FontInfo {
        let mut widths = HashMap::new();
        for (i, w) in HELVETICA_WIDTHS.iter().enumerate() {
            widths.insert(32 + i as u32, *w as f64);
        }
        FontInfo {
            codes: Codes::OneByte,
            cids: None,
            cid_text: HashMap::new(),
            unicode_codes: false,
            vertical: false,
            composite: false,
            known: RefCell::default(),
            names: HashMap::new(),
            guessed: HashSet::new(),
            widths,
            default_width: 556.0,
            scale: 0.001,
            to_unicode: HashMap::new(),
            encoding: Box::new(win_ansi_table()),
            complete: true,
            ascent: 0.718,
            descent: -0.207,
        }
    }

    /// An embedded font whose two-byte codes are glyph ids.
    pub fn cid(widths: HashMap<u32, f64>, ascent: f64, descent: f64) -> FontInfo {
        FontInfo {
            codes: Codes::TwoBytes,
            composite: true,
            known: RefCell::default(),
            widths,
            ascent,
            descent,
            ..FontInfo::helvetica()
        }
    }

    /// Read metrics from a font dictionary. Never fails: unknown data falls back to defaults.
    pub fn load(doc: &Document, font: &Dictionary) -> FontInfo {
        let subtype = get_name(doc, font, b"Subtype").unwrap_or(b"Type1");
        if subtype == b"Type0" {
            return Self::load_type0(doc, font);
        }

        let mut info = FontInfo::helvetica();
        info.widths.clear();
        let base_font = get_name(doc, font, b"BaseFont")
            .map(|n| String::from_utf8_lossy(n).into_owned())
            .unwrap_or_default();

        // Encoding
        let mut enc = if base_font.contains("Symbol") || base_font.contains("Dingbats") {
            latin1_table()
        } else {
            win_ansi_table()
        };
        match get(doc, font, b"Encoding") {
            Some(Object::Name(n)) => enc = named_encoding(n),
            Some(Object::Dictionary(d)) => {
                if let Some(n) = get_name(doc, d, b"BaseEncoding") {
                    enc = named_encoding(n);
                }
                if let Some(diffs) = get_array(doc, d, b"Differences") {
                    let mut code = 0usize;
                    for item in diffs {
                        match resolve(doc, item) {
                            Object::Integer(i) => code = (*i).clamp(0, 255) as usize,
                            Object::Name(n) => {
                                if code < 256 {
                                    let text = std::str::from_utf8(n).ok().and_then(text_of);
                                    let mut chars = text.iter().flat_map(|t| t.chars());
                                    match (chars.next(), chars.next()) {
                                        (Some(c), None) => {
                                            enc[code] = c;
                                            info.names.remove(&(code as u32));
                                        }
                                        (Some(_), _) => {
                                            let text = text.unwrap_or_default();
                                            info.names.insert(code as u32, text);
                                        }
                                        // An unknown name: the code is a good guess.
                                        _ if n != b".notdef" => {
                                            info.guessed.insert(code as u32);
                                        }
                                        _ => {}
                                    }
                                }
                                code += 1;
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
        info.encoding = Box::new(enc);
        let is_subset = base_font.as_bytes().get(6) == Some(&b'+');
        info.complete = !is_subset
            && subtype != b"Type3"
            && !(base_font.contains("Symbol") || base_font.contains("Dingbats"));

        // Widths
        let first = get_num(doc, font, b"FirstChar").unwrap_or(0.0) as u32;
        if let Some(ws) = get_array(doc, font, b"Widths") {
            for (i, w) in ws.iter().enumerate() {
                if let Some(w) = num(resolve(doc, w)) {
                    info.widths.insert(first.saturating_add(i as u32), w);
                }
            }
        }
        let descriptor = get_dict(doc, font, b"FontDescriptor");
        if info.widths.is_empty() {
            // Standard 14 font without explicit widths.
            if base_font.contains("Courier") {
                info.default_width = 600.0;
            } else {
                info.widths = FontInfo::helvetica().widths;
            }
        } else if let Some(mw) = descriptor.and_then(|d| get_num(doc, d, b"MissingWidth")) {
            info.default_width = mw;
        } else {
            info.default_width = 0.0;
        }

        if subtype == b"Type3" {
            let fm = get_array(doc, font, b"FontMatrix")
                .map(|a| crate::objects::nums(doc, a))
                .unwrap_or_default();
            info.scale = fm.first().copied().filter(|v| *v != 0.0).unwrap_or(0.001);
            info.ascent = 0.8;
            info.descent = -0.2;
        } else if let Some(d) = descriptor {
            info.apply_descriptor(doc, d);
        }
        info.to_unicode = load_to_unicode(doc, font);
        info
    }

    fn load_type0(doc: &Document, font: &Dictionary) -> FontInfo {
        let mut info = FontInfo {
            codes: Codes::TwoBytes,
            composite: true,
            widths: HashMap::new(),
            default_width: 1000.0,
            to_unicode: load_to_unicode(doc, font),
            encoding: Box::new(['\0'; 256]),
            complete: false,
            ascent: 0.88,
            descent: -0.12,
            ..FontInfo::helvetica()
        };
        match get(doc, font, b"Encoding") {
            Some(Object::Name(name)) => info.use_predefined_cmap(name),
            Some(Object::Stream(s)) => info.use_embedded_cmap(&stream_data(s)),
            _ => {}
        }
        let desc = get_array(doc, font, b"DescendantFonts")
            .and_then(|a| a.first())
            .and_then(|o| as_dict(doc, o));
        if let Some(cid) = desc {
            if let Some(dw) = get_num(doc, cid, b"DW") {
                info.default_width = dw;
            }
            if let Some(w) = get_array(doc, cid, b"W") {
                let items: Vec<&Object> = w.iter().map(|o| resolve(doc, o)).collect();
                let mut i = 0;
                let mut budget = MAX_TABLE;
                while i < items.len() {
                    let Some(c0) = num(items[i]) else { break };
                    match items.get(i + 1) {
                        Some(Object::Array(ws)) => {
                            for (k, w) in ws.iter().enumerate() {
                                if let Some(w) = num(resolve(doc, w)) {
                                    info.widths.insert((c0 as u32).saturating_add(k as u32), w);
                                }
                            }
                            i += 2;
                        }
                        Some(o) => {
                            let (Some(c1), Some(w)) =
                                (num(o), items.get(i + 2).and_then(|o| num(o)))
                            else {
                                break;
                            };
                            let (c0, c1) = (c0 as u32, c1 as u32);
                            if c1 >= c0 && c1 - c0 <= 65535 && room(&mut budget, c1 - c0) {
                                for c in c0..=c1 {
                                    info.widths.insert(c, w);
                                }
                            }
                            i += 3;
                        }
                        None => break,
                    }
                }
            }
            if let Some(d) = get_dict(doc, cid, b"FontDescriptor") {
                info.apply_descriptor(doc, d);
                if info.to_unicode.is_empty() && !info.unicode_codes {
                    info.cid_text = embedded_text(doc, cid, d);
                }
            }
        }
        info
    }

    fn apply_descriptor(&mut self, doc: &Document, d: &Dictionary) {
        let asc = get_num(doc, d, b"Ascent").unwrap_or(0.0);
        let desc = get_num(doc, d, b"Descent").unwrap_or(0.0);
        if asc > 0.0 {
            self.ascent = asc / 1000.0;
        }
        if desc < 0.0 {
            self.descent = desc / 1000.0;
        }
    }

    /// Set up one of the CMaps every PDF reader knows. Their tables are large,
    /// so only the way they split strings is known here, not the CIDs.
    fn use_predefined_cmap(&mut self, name: &[u8]) {
        let name = String::from_utf8_lossy(name);
        self.vertical = name.ends_with("-V") || name == "V";
        self.unicode_codes = name.contains("UCS2") || name.contains("UTF16");
        // Encodings that mix ASCII with two-byte characters.
        let two_bytes: &[([u8; 2], [u8; 2])] = if name.contains("RKSJ") {
            &[([0x81, 0x40], [0x9F, 0xFC]), ([0xE0, 0x40], [0xFC, 0xFC])]
        } else if ["EUC", "GBK", "GBpc", "B5", "HKscs", "KSC"]
            .iter()
            .any(|s| name.contains(s))
            && name != "KSC-H"
            && name != "KSC-V"
        {
            &[([0x81, 0x30], [0xFE, 0xFE])]
        } else {
            return;
        };
        let mut ranges = vec![(vec![0x00], vec![0x80])];
        if name.contains("RKSJ") {
            ranges.push((vec![0xA0], vec![0xDF]));
        }
        ranges.extend(two_bytes.iter().map(|(lo, hi)| (lo.to_vec(), hi.to_vec())));
        self.codes = Codes::Ranges(ranges);
        for (i, c) in latin1_table().into_iter().enumerate().take(0x7F) {
            self.encoding[i] = c;
        }
    }

    fn use_embedded_cmap(&mut self, data: &[u8]) {
        let toks = tokenize(data);
        let mut ranges = Vec::new();
        let mut cids = HashMap::new();
        let mut budget = MAX_TABLE;
        let mut i = 0;
        while i < toks.len() {
            let Tok::Word(word) = &toks[i] else {
                i += 1;
                continue;
            };
            i += 1;
            match word.as_str() {
                "WMode" => self.vertical = toks.get(i) == Some(&Tok::Word("1".into())),
                "begincodespacerange" => {
                    while let (Some(Tok::Hex(lo)), Some(Tok::Hex(hi))) =
                        (toks.get(i), toks.get(i + 1))
                    {
                        if lo.len() == hi.len() && (1..=4).contains(&lo.len()) {
                            ranges.push((lo.clone(), hi.clone()));
                        }
                        i += 2;
                    }
                }
                "begincidchar" => {
                    while let (Some(Tok::Hex(code)), Some(Tok::Word(cid))) =
                        (toks.get(i), toks.get(i + 1))
                    {
                        if let Ok(cid) = cid.parse() {
                            cids.insert(be_code(code), cid);
                        }
                        i += 2;
                    }
                }
                "begincidrange" => {
                    while let (Some(Tok::Hex(lo)), Some(Tok::Hex(hi)), Some(Tok::Word(cid))) =
                        (toks.get(i), toks.get(i + 1), toks.get(i + 2))
                    {
                        let (lo, hi) = (be_code(lo), be_code(hi));
                        if let Ok(cid) = cid.parse::<u32>()
                            && hi >= lo
                            && hi - lo <= 0xFFFF
                            && room(&mut budget, hi - lo)
                        {
                            cids.extend((lo..=hi).map(|c| (c, cid.saturating_add(c - lo))));
                        }
                        i += 3;
                    }
                }
                _ => {}
            }
        }
        if !ranges.is_empty() {
            self.codes = Codes::Ranges(ranges);
        }
        if !cids.is_empty() {
            self.cids = Some(cids);
        }
    }

    /// Split a string operand into character codes.
    pub fn codes(&self, bytes: &[u8]) -> Vec<(u32, std::ops::Range<usize>)> {
        let mut out = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while at < bytes.len() {
            let rest = &bytes[at..];
            let len = match &self.codes {
                Codes::OneByte => 1,
                Codes::TwoBytes => 2,
                Codes::Ranges(ranges) => (1..=4)
                    .find(|n| rest.len() >= *n && ranges.iter().any(|r| in_range(&rest[..*n], r)))
                    .or_else(|| ranges.iter().map(|(lo, _)| lo.len()).min())
                    .unwrap_or(1),
            };
            let end = (at + len).min(bytes.len());
            out.push((be_code(&bytes[at..end]), at..end));
            at = end;
        }
        out
    }

    /// The bytes that stand for a code.
    pub fn bytes_of(&self, code: u32) -> Vec<u8> {
        let all = code.to_be_bytes();
        let len = match &self.codes {
            Codes::OneByte => 1,
            Codes::TwoBytes => 2,
            Codes::Ranges(ranges) => (1..=4)
                .find(|n| {
                    code.checked_shr(8 * *n as u32).unwrap_or(0) == 0
                        && ranges.iter().any(|r| in_range(&all[4 - n..], r))
                })
                .unwrap_or(1),
        };
        all[4 - len..].to_vec()
    }

    pub fn is_two_byte(&self) -> bool {
        matches!(self.codes, Codes::TwoBytes)
    }

    fn cid_of(&self, code: u32) -> u32 {
        match &self.cids {
            Some(cids) => cids.get(&code).copied().unwrap_or(0),
            None => code,
        }
    }

    /// Width and text of a code. Remembers the result, as text repeats few codes.
    /// Only for fonts that are completely loaded.
    pub fn look_up(&self, code: u32) -> Known {
        let find = || Known {
            width: self.width(code),
            text: self.decode(code).into(),
            certain: self.is_certain(code),
        };
        let index = code as usize;
        if index > 0xFFFF {
            return find();
        }
        let mut known = self.known.borrow_mut();
        if known.len() <= index {
            known.resize(index + 1, None);
        }
        known[index].get_or_insert_with(find).clone()
    }

    /// Advance width of a code, in text space per unit of font size.
    pub fn width(&self, code: u32) -> f64 {
        self.widths
            .get(&self.cid_of(code))
            .copied()
            .unwrap_or(self.default_width)
            * self.scale
    }

    /// Unicode text for a code.
    pub fn decode(&self, code: u32) -> String {
        if let Some(s) = self.to_unicode.get(&code) {
            return s.clone();
        }
        if let Some(s) = self.names.get(&code) {
            return s.clone();
        }
        if let Some(s) = self.cid_text.get(&self.cid_of(code)) {
            return s.clone();
        }
        let ch = if self.unicode_codes {
            char::from_u32(code).unwrap_or('\0')
        } else {
            self.encoding.get(code as usize).copied().unwrap_or('\0')
        };
        if ch == '\0' {
            // Without a map, the text of a composite font cannot be told.
            if self.composite {
                "\u{FFFD}".into()
            } else {
                String::new()
            }
        } else {
            ch.to_string()
        }
    }

    /// Whether [`FontInfo::decode`] gives the right text for sure.
    pub fn is_certain(&self, code: u32) -> bool {
        self.guessed.is_empty()
            || !self.guessed.contains(&code)
            || self.to_unicode.contains_key(&code)
    }

    /// A code that shows `c`, if the font certainly has the glyph.
    pub fn code_for(&self, c: char) -> Option<u32> {
        let mapped = self
            .to_unicode
            .iter()
            .filter(|(code, s)| s.chars().eq([c]) && self.width(**code) > 0.0)
            .map(|(code, _)| *code)
            .min();
        mapped.or_else(|| {
            let code = self.encoding.iter().position(|e| *e == c)? as u32;
            let overridden = self.to_unicode.contains_key(&code) || self.guessed.contains(&code);
            (self.complete && !overridden && self.width(code) > 0.0).then_some(code)
        })
    }

    /// Width of an encoded string at `size` points.
    pub fn text_width(&self, bytes: &[u8], size: f64) -> f64 {
        self.codes(bytes)
            .iter()
            .map(|(c, _)| self.width(*c))
            .sum::<f64>()
            * size
    }
}

/// The most entries that ranges in the tables of a font may expand to. A font
/// has at most 65,536 glyphs.
const MAX_TABLE: u32 = 1 << 18;

fn room(budget: &mut u32, span: u32) -> bool {
    let left = budget.checked_sub(span.saturating_add(1));
    *budget = left.unwrap_or(*budget);
    left.is_some()
}

fn in_range(code: &[u8], (lo, hi): &(Vec<u8>, Vec<u8>)) -> bool {
    code.len() == lo.len()
        && code
            .iter()
            .zip(lo.iter().zip(hi))
            .all(|(b, (lo, hi))| lo <= b && b <= hi)
}

/// The text for each CID of a TrueType or OpenType font, from its own character map.
fn embedded_text(
    doc: &Document,
    cid: &Dictionary,
    descriptor: &Dictionary,
) -> HashMap<u32, String> {
    let mut out = HashMap::new();
    let file = [&b"FontFile2"[..], b"FontFile3"]
        .into_iter()
        .find_map(|key| get(doc, descriptor, key)?.as_stream().ok());
    let Some(data) = file.map(stream_data) else {
        return out;
    };
    let Ok(face) = ttf_parser::Face::parse(&data, 0) else {
        return out;
    };
    let mut glyphs: HashMap<u16, char> = HashMap::new();
    for table in face.tables().cmap.iter().flat_map(|c| c.subtables) {
        if !table.is_unicode() {
            continue;
        }
        table.codepoints(|c| {
            if let (Some(ch), Some(glyph)) = (char::from_u32(c), table.glyph_index(c)) {
                let known = glyphs.entry(glyph.0).or_insert(ch);
                // Several characters may share a glyph; the lowest is the usual one.
                *known = ch.min(*known);
            }
        });
    }
    if let Some(Object::Stream(s)) = get(doc, cid, b"CIDToGIDMap") {
        for (cid, gid) in stream_data(s).as_chunks::<2>().0.iter().enumerate() {
            if let Some(c) = glyphs.get(&u16::from_be_bytes(*gid)) {
                out.insert(cid as u32, c.to_string());
            }
        }
    } else {
        out.extend(glyphs.iter().map(|(g, c)| (u32::from(*g), c.to_string())));
    }
    out
}

/// Encode text in WinAnsiEncoding. Returns the bytes and whether every char was representable.
pub(crate) fn encode_win_ansi(s: &str) -> (Vec<u8>, bool) {
    let table = win_ansi_table();
    let mut lossless = true;
    let bytes = s
        .chars()
        .map(|ch| {
            if (ch as u32) < 0x80 && ch != '\0' {
                return ch as u8;
            }
            match table.iter().position(|&c| c == ch) {
                Some(i) if i >= 0x80 => i as u8,
                _ => {
                    lossless = false;
                    b'?'
                }
            }
        })
        .collect();
    (bytes, lossless)
}

fn named_encoding(name: &[u8]) -> [char; 256] {
    match name {
        b"WinAnsiEncoding" => win_ansi_table(),
        b"MacRomanEncoding" => mac_roman_table(),
        b"StandardEncoding" | b"PDFDocEncoding" => latin1_table(),
        _ => win_ansi_table(),
    }
}

fn latin1_table() -> [char; 256] {
    let mut t = ['\0'; 256];
    for (i, c) in t.iter_mut().enumerate().skip(32) {
        *c = char::from_u32(i as u32).unwrap_or('\0');
    }
    t
}

/// Codes 0x80..=0xFF of MacRomanEncoding.
const MAC_ROMAN_HIGH: &str = "ÄÅÇÉÑÖÜáàâäãåçéèêëíìîïñóòôöõúùûü\
    †°¢£§•¶ß®©™´¨≠ÆØ∞±≤≥¥µ∂∑∏π∫ªºΩæø\
    ¿¡¬√ƒ≈∆«»…\u{A0}ÀÃÕŒœ–—“”‘’÷◊ÿŸ⁄¤‹›\u{FB01}\u{FB02}\
    ‡·‚„‰ÂÊÁËÈÍÎÏÌÓÔ\u{F8FF}ÒÚÛÙıˆ˜¯˘˙˚¸˝˛ˇ";

fn mac_roman_table() -> [char; 256] {
    let mut t = latin1_table();
    for (slot, c) in t[0x80..].iter_mut().zip(MAC_ROMAN_HIGH.chars()) {
        *slot = c;
    }
    t
}

fn win_ansi_table() -> [char; 256] {
    let mut t = latin1_table();
    const HIGH: [u32; 32] = [
        0x20AC, 0, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
        0x0152, 0, 0x017D, 0, 0, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC,
        0x2122, 0x0161, 0x203A, 0x0153, 0, 0x017E, 0x0178,
    ];
    for (i, u) in HIGH.iter().enumerate() {
        t[0x80 + i] = char::from_u32(*u).unwrap_or('\0');
    }
    t
}

fn load_to_unicode(doc: &Document, font: &Dictionary) -> HashMap<u32, String> {
    match font.get(b"ToUnicode").ok().map(|o| resolve(doc, o)) {
        Some(Object::Stream(s)) => parse_cmap(&stream_data(s)),
        _ => HashMap::new(),
    }
}

#[derive(Debug, PartialEq)]
enum Tok {
    Hex(Vec<u8>),
    ArrOpen,
    ArrClose,
    Word(String),
}

fn tokenize(data: &[u8]) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        match b {
            b'%' => {
                while i < data.len() && data[i] != b'\n' && data[i] != b'\r' {
                    i += 1;
                }
            }
            b'<' if data.get(i + 1) == Some(&b'<') => i += 2,
            b'>' if data.get(i + 1) == Some(&b'>') => i += 2,
            b'<' => {
                i += 1;
                let mut digits = Vec::new();
                while i < data.len() && data[i] != b'>' {
                    if data[i].is_ascii_hexdigit() {
                        digits.push(data[i]);
                    }
                    i += 1;
                }
                i += 1;
                if digits.len() % 2 == 1 {
                    digits.push(b'0');
                }
                let bytes = digits
                    .chunks(2)
                    .map(|c| {
                        u8::from_str_radix(std::str::from_utf8(c).unwrap_or("00"), 16).unwrap_or(0)
                    })
                    .collect();
                out.push(Tok::Hex(bytes));
            }
            b'[' => {
                out.push(Tok::ArrOpen);
                i += 1;
            }
            b']' => {
                out.push(Tok::ArrClose);
                i += 1;
            }
            b'(' => {
                // Literal strings are not used for mappings we support; skip balanced.
                let mut depth = 0;
                while i < data.len() {
                    match data[i] {
                        b'\\' => i += 1,
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                i += 1;
            }
            _ if b.is_ascii_whitespace() => i += 1,
            _ => {
                let s = i;
                while i < data.len()
                    && !data[i].is_ascii_whitespace()
                    && !b"<>[]()%/".contains(&data[i])
                {
                    i += 1;
                }
                if s == i {
                    i += 1; // lone '/' etc.
                    continue;
                }
                out.push(Tok::Word(String::from_utf8_lossy(&data[s..i]).into_owned()));
            }
        }
    }
    out
}

fn be_code(b: &[u8]) -> u32 {
    b.iter().take(4).fold(0u32, |acc, x| (acc << 8) | *x as u32)
}

fn utf16be(b: &[u8]) -> Vec<u16> {
    b.chunks(2)
        .map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]))
        .collect()
}

/// Parse the `bfchar` / `bfrange` sections of a ToUnicode CMap.
pub(crate) fn parse_cmap(data: &[u8]) -> HashMap<u32, String> {
    let toks = tokenize(data);
    let mut map = HashMap::new();
    let mut budget = MAX_TABLE;
    let mut i = 0;
    while i < toks.len() {
        match &toks[i] {
            Tok::Word(w) if w == "beginbfchar" => {
                i += 1;
                while i + 1 < toks.len() {
                    match (&toks[i], &toks[i + 1]) {
                        (Tok::Hex(src), Tok::Hex(dst)) => {
                            map.insert(be_code(src), String::from_utf16_lossy(&utf16be(dst)));
                            i += 2;
                        }
                        _ => break,
                    }
                }
            }
            Tok::Word(w) if w == "beginbfrange" => {
                i += 1;
                while i + 2 < toks.len() {
                    let (Tok::Hex(lo), Tok::Hex(hi)) = (&toks[i], &toks[i + 1]) else {
                        break;
                    };
                    let (lo, hi) = (be_code(lo), be_code(hi));
                    let list = toks[i + 2] == Tok::ArrOpen;
                    if hi < lo || hi - lo > 65535 || !list && !room(&mut budget, hi - lo) {
                        i += 3;
                        continue;
                    }
                    match &toks[i + 2] {
                        Tok::Hex(dst) => {
                            let base = utf16be(dst);
                            for (k, code) in (lo..=hi).enumerate() {
                                let mut units = base.clone();
                                if let Some(last) = units.last_mut() {
                                    *last = last.wrapping_add(k as u16);
                                }
                                map.insert(code, String::from_utf16_lossy(&units));
                            }
                            i += 3;
                        }
                        Tok::ArrOpen => {
                            let mut j = i + 3;
                            let mut code = lo;
                            while j < toks.len() && toks[j] != Tok::ArrClose {
                                if let Tok::Hex(dst) = &toks[j] {
                                    if code <= hi {
                                        map.insert(code, String::from_utf16_lossy(&utf16be(dst)));
                                    }
                                    code += 1;
                                }
                                j += 1;
                            }
                            i = j + 1;
                        }
                        _ => break,
                    }
                }
            }
            _ => i += 1,
        }
    }
    map
}

/// Helvetica advance widths for codes 32..=126 (Adobe AFM).
const HELVETICA_WIDTHS: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, // 32-47
    556, 556, 556, 556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, // 48-63
    1015, 667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, 722, 778, // 64-79
    667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, 278, 278, 278, 469, 556, // 80-95
    333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, 556, 556, // 96-111
    556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584, // 112-126
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmap_parsing() {
        let cmap = b"/CIDInit /ProcSet findresource begin\n2 beginbfchar\n<0003> <0020>\n<0024> <0041>\nendbfchar\n\
            1 beginbfrange\n<0044> <0046> <0061>\nendbfrange\n1 beginbfrange\n<0050> <0051> [<0078> <D83DDE00>]\nendbfrange\nend";
        let m = parse_cmap(cmap);
        assert_eq!(m[&3], " ");
        assert_eq!(m[&0x24], "A");
        assert_eq!(m[&0x46], "c");
        assert_eq!(m[&0x50], "x");
        assert_eq!(m[&0x51], "😀");
    }

    #[test]
    fn embedded_cmap() {
        let mut f = FontInfo::cid(HashMap::from([(5, 250.0)]), 0.8, -0.2);
        f.use_embedded_cmap(
            b"/WMode 0 def 2 begincodespacerange <20> <7E> <8140> <9FFC> endcodespacerange \
              1 begincidrange <41> <43> 5 endcidrange 1 begincidchar <8140> 9 endcidchar",
        );
        assert_eq!(
            f.codes(b"A\x81\x40B"),
            [(0x41, 0..1), (0x8140, 1..3), (0x42, 3..4)]
        );
        assert_eq!((f.width(0x41), f.width(0x42)), (0.25, 0.556));
        assert_eq!(
            (f.bytes_of(0x41), f.bytes_of(0x8140)),
            (vec![0x41], vec![0x81, 0x40])
        );
        // Damaged input still advances.
        assert_eq!(f.codes(b"\xFF\x81").len(), 2);
    }

    #[test]
    fn mac_roman() {
        assert_eq!(MAC_ROMAN_HIGH.chars().count(), 128);
        let t = mac_roman_table();
        assert_eq!((t[0x8E], t[0xD5], t[0xFF]), ('é', '’', 'ˇ'));
    }

    #[test]
    fn helvetica_metrics() {
        let f = FontInfo::helvetica();
        assert_eq!(f.text_width(b"A", 1000.0), 667.0);
        let (b, ok) = encode_win_ansi("€5 – ok");
        assert!(ok);
        assert_eq!(b[0], 0x80);
        assert!(!encode_win_ansi("日本").1);
    }
}
