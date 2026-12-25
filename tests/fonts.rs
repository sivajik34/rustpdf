//! Text outside WinAnsi, drawn with an embedded fallback font.
mod common;

use common::{numbered_pages_pdf, open, reload, sample_form_pdf};
use rustpdf::{Font, PdfDocument, StampPosition, TextStamp};

/// A minimal TrueType font: every character is a box, half an em wide.
fn box_font(chars: &str) -> Vec<u8> {
    let mut chars: Vec<u32> = chars.chars().map(u32::from).collect();
    chars.sort_unstable();
    chars.dedup();
    let glyphs = chars.len() as u16 + 1;
    fn be16(v: &[i32]) -> Vec<u8> {
        v.iter().flat_map(|x| (*x as u16).to_be_bytes()).collect()
    }
    let mut head = be16(&[1, 0, 1, 0, 0, 0, 0x5F0F, 0x3CF5, 0, 1000]);
    head.extend([0; 16]);
    head.extend(be16(&[0, 0, 500, 700, 0, 8, 2, 1, 0]));
    let mut hhea = be16(&[1, 0, 800, -200, 0, 500, 0, 0, 500, 1]);
    hhea.extend([0; 14]);
    hhea.extend(glyphs.to_be_bytes());
    let mut maxp = be16(&[1, 0]);
    maxp.extend(glyphs.to_be_bytes());
    maxp.extend(be16(&[4, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]));
    // One contour with four on-curve points.
    let mut outline = be16(&[1, 50, 0, 450, 700, 3, 0]);
    outline.extend([1; 4]);
    outline.extend(be16(&[50, 400, 0, -400, 0, 0, 700, 0]));
    let mut glyf = Vec::new();
    let mut loca = vec![0; 4];
    for _ in 0..glyphs {
        glyf.extend(&outline);
        loca.extend((glyf.len() as u32).to_be_bytes());
    }
    let mut cmap = be16(&[0, 1, 3, 10, 0, 12, 12, 0]);
    cmap.extend((16 + 12 * chars.len() as u32).to_be_bytes());
    cmap.extend(0u32.to_be_bytes());
    cmap.extend((chars.len() as u32).to_be_bytes());
    for (i, c) in chars.iter().enumerate() {
        for v in [*c, *c, i as u32 + 1] {
            cmap.extend(v.to_be_bytes());
        }
    }
    let tables = [
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", be16(&[500, 50]).repeat(glyphs.into())),
        (b"loca", loca),
        (b"maxp", maxp),
    ];
    let mut out = vec![0, 1, 0, 0];
    out.extend(be16(&[tables.len() as i32, 64, 2, 48]));
    let mut offset = 12 + 16 * tables.len();
    for (tag, data) in &tables {
        out.extend(*tag);
        out.extend([0; 4]);
        out.extend((offset as u32).to_be_bytes());
        out.extend((data.len() as u32).to_be_bytes());
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

fn with_font(pdf: &[u8]) -> PdfDocument {
    let mut doc = open(pdf);
    let font = Font::from_bytes(box_font("山田太郎東京 Привет0123456789"), 0).unwrap();
    doc.set_fallback_font(Some(font));
    doc
}

fn needs_viewer(doc: &mut PdfDocument) -> bool {
    common::contains(&doc.to_bytes().unwrap(), b"/NeedAppearances true")
}

#[test]
fn fills_and_flattens_unicode_values() {
    let mut doc = with_font(&sample_form_pdf());
    doc.set_field("name", "山田 太郎").unwrap();
    doc.set_field("zip", "Приве").unwrap(); // comb field
    // Wraps, although there are no spaces to break at.
    doc.set_field("address", "東京".repeat(60)).unwrap();
    assert!(!needs_viewer(&mut doc));
    doc.flatten_form().unwrap();
    let doc = reload(&mut doc);
    let text = doc.page_text(1).unwrap();
    assert!(text.contains("山田 太郎"), "{text}");
    assert_eq!(text.matches('東').count(), 60, "{text}");
    let zip: String = text.split_whitespace().collect();
    assert!(zip.contains("Приве"), "{text}");
    // Everything stays inside the fields.
    for g in doc.page_glyphs(1).unwrap() {
        if "東京".contains(&g.text) {
            assert!(g.bbox.x0 >= 300.0 && g.bbox.x1 <= 520.0, "{g:?}");
        }
    }
}

#[test]
fn stamps_unicode_text() {
    let mut doc = with_font(&numbered_pages_pdf(2));
    doc.stamp_all_pages(&TextStamp::new("東京 {page}", StampPosition::TopLeft))
        .unwrap();
    assert_eq!(reload(&mut doc).page_text(2).unwrap(), "Page 2\n東京 2");
}

#[test]
fn text_the_font_cannot_show_is_not_drawn_wrongly() {
    let mut doc = with_font(&sample_form_pdf());
    doc.set_field("name", "北海道").unwrap(); // not in the font
    assert!(needs_viewer(&mut doc));
    // Flattening would replace the name by question marks for good.
    assert!(doc.flatten_form().is_err());
    assert_eq!(doc.field("name").unwrap().value, Some("北海道".into()));
    let stamp = TextStamp::watermark("北海道");
    assert!(doc.stamp_all_pages(&stamp).is_err());

    // In the font, but unreadable without shaping.
    let font = Font::from_bytes(box_font("हिन्दी"), 0).unwrap();
    assert!(!font.supports("हिन्दी"));
    assert!(Font::from_bytes(b"not a font".to_vec(), 0).is_err());
}
