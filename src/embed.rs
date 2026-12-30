//! Embedding user-supplied TrueType/OpenType fonts as subsets.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use lopdf::{Document, Object, ObjectId, Stream, dictionary};
use subsetter::GlyphRemapper;
use ttf_parser::{Face, Permissions, Tag};

use crate::error::{Error, Result};
use crate::fonts::{FontInfo, encode_win_ansi};

/// A TrueType or OpenType font for text that the built-in Helvetica cannot show.
///
/// Set it with [`PdfDocument::set_fallback_font`](crate::PdfDocument::set_fallback_font).
/// Cloning is cheap.
#[derive(Clone)]
pub struct Font {
    data: Arc<Vec<u8>>,
    index: u32,
}

impl fmt::Debug for Font {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Font")
            .field("bytes", &self.data.len())
            .field("index", &self.index)
            .finish()
    }
}

fn font_error(reason: impl Into<String>) -> Error {
    Error::InvalidValue {
        field: "font".into(),
        reason: reason.into(),
    }
}

impl Font {
    /// Load a `.ttf` or `.otf` file, or the first font of a `.ttc` collection.
    pub fn open(path: impl AsRef<Path>) -> Result<Font> {
        Font::from_bytes(std::fs::read(path)?, 0)
    }

    /// Use font data from memory. `index` selects a font in a collection (`.ttc`), else 0.
    ///
    /// Fails if the font's embedding flags do not allow it to be embedded as a subset.
    pub fn from_bytes(data: Vec<u8>, index: u32) -> Result<Font> {
        let face = Face::parse(&data, index).map_err(|e| font_error(e.to_string()))?;
        // Without an OS/2 table there are no flags to respect.
        let restricted = face.permissions() == Some(Permissions::Restricted)
            || (face.tables().os2.is_some() && !face.is_subsetting_allowed());
        if restricted {
            return Err(font_error("its license flags forbid embedding"));
        }
        Ok(Font {
            data: Arc::new(data),
            index,
        })
    }

    /// True if every character of `text` can be drawn with this font.
    ///
    /// Scripts that need shaping or right-to-left layout (Arabic, Hebrew,
    /// Devanagari, Thai, ...) are not supported, whatever the font contains.
    pub fn supports(&self, text: &str) -> bool {
        Face::parse(&self.data, self.index).is_ok_and(|face| {
            text.chars()
                .filter(|c| !is_break(*c))
                .all(|c| !needs_shaping(c) && face.glyph_index(c).is_some_and(|g| g.0 != 0))
        })
    }

    /// Embed the glyphs needed for `text`.
    fn embed(&self, doc: &mut Document, text: &str) -> Result<Encoder> {
        let bad = |e: &dyn fmt::Display| font_error(e.to_string());
        let face = Face::parse(&self.data, self.index).map_err(|e| bad(&e))?;
        let mut remapper = GlyphRemapper::new();
        let mut glyphs = HashMap::new();
        // New glyph id -> (character, width); ordered, for stable output.
        let mut used: BTreeMap<u16, (char, f64)> = BTreeMap::new();
        let scale = 1000.0 / f64::from(face.units_per_em());
        for c in text.chars().filter(|c| !is_break(*c)) {
            let old = face
                .glyph_index(c)
                .ok_or_else(|| font_error(format!("no glyph for `{c}`")))?;
            let new = remapper.remap(old.0);
            glyphs.insert(c, new);
            let width = f64::from(face.glyph_hor_advance(old).unwrap_or(0)) * scale;
            used.entry(new).or_insert((c, width.round()));
        }
        let subset = subsetter::subset(&self.data, self.index, &remapper).map_err(|e| bad(&e))?;

        // CFF outlines are embedded as the bare CFF table.
        let cff = Face::parse(&self.data, self.index)
            .ok()
            .and_then(|f| f.raw_face().table(Tag::from_bytes(b"CFF ")))
            .is_some();
        let (program, key, subtype) = if cff {
            let raw = ttf_parser::RawFace::parse(&subset, 0).map_err(|e| bad(&e))?;
            let table = raw
                .table(Tag::from_bytes(b"CFF "))
                .ok_or_else(|| font_error("the font has no usable outlines"))?;
            let stream = Stream::new(dictionary! { "Subtype" => "CIDFontType0C" }, table.to_vec());
            (stream, "FontFile3", "CIDFontType0")
        } else {
            let dict = dictionary! { "Length1" => subset.len() as i64 };
            (Stream::new(dict, subset), "FontFile2", "CIDFontType2")
        };
        let mut program = program;
        program.compress()?;
        let program = doc.add_object(program);

        let name = postscript_name(&face, &used);
        let units = |v: i16| (f64::from(v) * scale).round();
        let bbox = face.global_bounding_box();
        let (ascent, descent) = (units(face.ascender()), units(face.descender()));
        let descriptor = doc.add_object(dictionary! {
            "Type" => "FontDescriptor",
            "FontName" => name.as_str(),
            "Flags" => 4,
            "FontBBox" => [bbox.x_min, bbox.y_min, bbox.x_max, bbox.y_max]
                .map(|v| Object::Real(units(v))).to_vec(),
            "ItalicAngle" => f64::from(face.italic_angle()),
            "Ascent" => ascent,
            "Descent" => descent,
            "CapHeight" => units(face.capital_height().unwrap_or(face.ascender())),
            "StemV" => 80,
            key => program,
        });
        let widths: Vec<Object> = used
            .iter()
            .flat_map(|(gid, (_, w))| [i64::from(*gid).into(), Object::Array(vec![(*w).into()])])
            .collect();
        let mut descendant = dictionary! {
            "Type" => "Font",
            "Subtype" => subtype,
            "BaseFont" => name.as_str(),
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"),
                "Supplement" => 0,
            },
            "FontDescriptor" => descriptor,
            "W" => widths,
        };
        if !cff {
            descendant.set("CIDToGIDMap", "Identity");
        }
        let descendant = doc.add_object(descendant);
        let mut to_unicode = Stream::new(dictionary! {}, to_unicode(&used).into_bytes());
        to_unicode.compress()?;
        let to_unicode = doc.add_object(to_unicode);
        let id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type0",
            "BaseFont" => name.as_str(),
            "Encoding" => "Identity-H",
            "DescendantFonts" => vec![descendant.into()],
            "ToUnicode" => to_unicode,
        });
        let info = FontInfo::cid(
            used.iter().map(|(g, (_, w))| (u32::from(*g), *w)).collect(),
            ascent / 1000.0,
            descent / 1000.0,
        );
        Ok(Encoder {
            info,
            glyphs: Some((id, glyphs)),
        })
    }
}

/// Encodes text for a font that is already in the document.
pub(crate) struct Encoder {
    pub info: FontInfo,
    /// Font object and glyph ids of an embedded font; `None` for WinAnsi fonts.
    glyphs: Option<(ObjectId, HashMap<char, u16>)>,
}

impl Encoder {
    pub fn simple(info: FontInfo) -> Encoder {
        Encoder { info, glyphs: None }
    }

    /// Embed `font` to draw `text`, if WinAnsi is not enough for it and the font is.
    pub fn fallback(
        doc: &mut Document,
        font: Option<&Font>,
        text: &str,
    ) -> Result<Option<Encoder>> {
        match font {
            Some(font) if !encode_win_ansi(text).1 && font.supports(text) => {
                font.embed(doc, text).map(Some)
            }
            _ => Ok(None),
        }
    }

    pub fn embedded_id(&self) -> Option<ObjectId> {
        self.glyphs.as_ref().map(|(id, _)| *id)
    }

    /// Encode text. Returns the bytes and whether every character was representable.
    pub fn encode(&self, text: &str) -> (Vec<u8>, bool) {
        let Some((_, glyphs)) = &self.glyphs else {
            return encode_win_ansi(text);
        };
        let mut lossless = true;
        let bytes = text
            .chars()
            .filter(|c| !is_break(*c))
            .flat_map(|c| {
                let glyph = glyphs.get(&c).copied();
                lossless &= glyph.is_some();
                glyph.unwrap_or(0).to_be_bytes()
            })
            .collect();
        (bytes, lossless)
    }

    /// Bytes per character.
    pub fn unit(&self) -> usize {
        if self.info.is_two_byte() { 2 } else { 1 }
    }
}

fn is_break(c: char) -> bool {
    matches!(c, '\n' | '\r')
}

/// Characters that are only legible after glyph substitution, mark
/// positioning or reordering, none of which is implemented.
fn needs_shaping(c: char) -> bool {
    matches!(u32::from(c),
        0x0300..=0x036F      // combining marks
        | 0x0590..=0x08FF    // Hebrew, Arabic, Syriac, ...
        | 0x0900..=0x109F    // Indic scripts, Thai, Lao, Tibetan, Myanmar
        | 0x1100..=0x11FF    // conjoining Hangul letters
        | 0x1700..=0x18AF    // Philippine scripts, Khmer, Mongolian
        | 0x1900..=0x1CFF    // Limbu ... Vedic
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F // joiners, bidi controls
        | 0x20D0..=0x20FF
        | 0x3099..=0x309A
        | 0xA800..=0xABFF
        | 0xFB1D..=0xFDFF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0xFE70..=0xFEFF
        | 0x10800..=0x11FFF
        | 0x1E800..=0x1EFFF
        | 0xE0000..=0xE0FFF)
}

/// `ABCDEF+Name`: PDF marks subset fonts with a tag that differs per subset.
fn postscript_name(face: &Face<'_>, used: &BTreeMap<u16, (char, f64)>) -> String {
    let base: String = face
        .names()
        .into_iter()
        .filter(|n| n.name_id == ttf_parser::name_id::POST_SCRIPT_NAME)
        .find_map(|n| n.to_string())
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    let mut hash = used.values().fold(0xcbf2_9ce4_8422_2325_u64, |h, (c, _)| {
        (h ^ u64::from(u32::from(*c))).wrapping_mul(0x0100_0000_01b3)
    });
    let mut tag = String::new();
    for _ in 0..6 {
        tag.push(char::from(b'A' + (hash % 26) as u8));
        hash /= 26;
    }
    format!("{tag}+{}", if base.is_empty() { "Font" } else { &base })
}

fn to_unicode(used: &BTreeMap<u16, (char, f64)>) -> String {
    let mut out = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let entries: Vec<_> = used.iter().collect();
    // At most 100 entries per section.
    for chunk in entries.chunks(100) {
        out += &format!("{} beginbfchar\n", chunk.len());
        for (gid, (c, _)) in chunk {
            let utf16: String = c
                .encode_utf16(&mut [0; 2])
                .iter()
                .map(|u| format!("{u:04X}"))
                .collect();
            out += &format!("<{gid:04X}> <{utf16}>\n");
        }
        out += "endbfchar\n";
    }
    out + "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n"
}
