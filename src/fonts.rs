//! Just enough font handling to position glyphs and map them to Unicode.
//!
//! This is not a font renderer: it reads glyph advance widths, ascent/descent
//! and the code → Unicode mapping, which is what text search, redaction and
//! form appearance generation need.

use std::collections::HashMap;

use lopdf::{Dictionary, Document, Object};

use crate::objects::{
    as_dict, get, get_array, get_dict, get_name, get_num, num, resolve, stream_data,
};

#[derive(Debug, Clone)]
pub(crate) struct FontInfo {
    /// Codes are two bytes wide (Type0/CID fonts).
    pub two_byte: bool,
    widths: HashMap<u32, f64>,
    default_width: f64,
    /// Converts glyph-space widths to text space per unit of font size.
    scale: f64,
    to_unicode: HashMap<u32, String>,
    encoding: Box<[char; 256]>,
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
            two_byte: false,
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
            two_byte: true,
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
                                if code < 256
                                    && let Some(ch) = glyph_name_to_char(n)
                                {
                                    enc[code] = ch;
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
                    info.widths.insert(first + i as u32, w);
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
            two_byte: true,
            widths: HashMap::new(),
            default_width: 1000.0,
            scale: 0.001,
            to_unicode: load_to_unicode(doc, font),
            encoding: Box::new(latin1_table()),
            complete: false,
            ascent: 0.88,
            descent: -0.12,
        };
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
                while i < items.len() {
                    let Some(c0) = num(items[i]) else { break };
                    match items.get(i + 1) {
                        Some(Object::Array(ws)) => {
                            for (k, w) in ws.iter().enumerate() {
                                if let Some(w) = num(resolve(doc, w)) {
                                    info.widths.insert(c0 as u32 + k as u32, w);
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
                            if c1 >= c0 && c1 - c0 <= 65535 {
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

    /// Split a string operand into character codes.
    pub fn codes(&self, bytes: &[u8]) -> Vec<(u32, std::ops::Range<usize>)> {
        if self.two_byte {
            (0..bytes.len().div_ceil(2))
                .map(|i| {
                    let s = i * 2;
                    let e = (s + 2).min(bytes.len());
                    let code = bytes[s..e]
                        .iter()
                        .fold(0u32, |acc, b| (acc << 8) | *b as u32);
                    (code, s..e)
                })
                .collect()
        } else {
            bytes
                .iter()
                .enumerate()
                .map(|(i, b)| (*b as u32, i..i + 1))
                .collect()
        }
    }

    /// Advance width of a code, in text space per unit of font size.
    pub fn width(&self, code: u32) -> f64 {
        self.widths
            .get(&code)
            .copied()
            .unwrap_or(self.default_width)
            * self.scale
    }

    /// Unicode text for a code.
    pub fn decode(&self, code: u32) -> String {
        if let Some(s) = self.to_unicode.get(&code) {
            return s.clone();
        }
        if self.two_byte {
            // Without a ToUnicode map, CIDs usually cannot be mapped; give the replacement char.
            return "\u{FFFD}".into();
        }
        let ch = self.encoding[(code & 0xFF) as usize];
        if ch == '\0' {
            String::new()
        } else {
            ch.to_string()
        }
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
            let overridden = self.to_unicode.contains_key(&code);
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

fn glyph_name_to_char(name: &[u8]) -> Option<char> {
    let n = std::str::from_utf8(name).ok()?;
    if n.len() == 1 {
        return n.chars().next();
    }
    if let Some(hex) = n.strip_prefix("uni").or_else(|| n.strip_prefix('u'))
        && (4..=6).contains(&hex.len())
        && let Some(c) = u32::from_str_radix(&hex[..hex.len().min(6)], 16)
            .ok()
            .and_then(char::from_u32)
    {
        return Some(c);
    }
    let c = match n {
        "space" | "nbspace" => ' ',
        "exclam" => '!',
        "quotedbl" => '"',
        "numbersign" => '#',
        "dollar" => '$',
        "percent" => '%',
        "ampersand" => '&',
        "quotesingle" => '\'',
        "parenleft" => '(',
        "parenright" => ')',
        "asterisk" => '*',
        "plus" => '+',
        "comma" => ',',
        "hyphen" | "minus" => '-',
        "period" => '.',
        "slash" => '/',
        "zero" => '0',
        "one" => '1',
        "two" => '2',
        "three" => '3',
        "four" => '4',
        "five" => '5',
        "six" => '6',
        "seven" => '7',
        "eight" => '8',
        "nine" => '9',
        "colon" => ':',
        "semicolon" => ';',
        "less" => '<',
        "equal" => '=',
        "greater" => '>',
        "question" => '?',
        "at" => '@',
        "bracketleft" => '[',
        "backslash" => '\\',
        "bracketright" => ']',
        "asciicircum" => '^',
        "underscore" => '_',
        "grave" => '`',
        "braceleft" => '{',
        "bar" => '|',
        "braceright" => '}',
        "asciitilde" => '~',
        "quoteleft" => '\u{2018}',
        "quoteright" => '\u{2019}',
        "quotedblleft" => '\u{201C}',
        "quotedblright" => '\u{201D}',
        "bullet" => '\u{2022}',
        "endash" => '\u{2013}',
        "emdash" => '\u{2014}',
        "ellipsis" => '\u{2026}',
        "Euro" => '\u{20AC}',
        "fi" => '\u{FB01}',
        "fl" => '\u{FB02}',
        _ => return None,
    };
    Some(c)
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
                    if hi < lo || hi - lo > 65535 {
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
