//! Finding and redacting text that is harder to read.
mod common;

use common::{numbered_pages_pdf, open, reload, sample_form_pdf};
use lopdf::{Object, Stream, dictionary};
use rustpdf::{PdfDocument, RedactionOptions, SearchOptions};

/// A page with this content; `/F2` is `font`.
fn page(content: &[u8], font: lopdf::Dictionary) -> PdfDocument {
    let mut doc = open(&numbered_pages_pdf(1));
    let lo = doc.as_lopdf_mut();
    let page = lo.get_pages()[&1];
    let content = lo.add_object(Stream::new(dictionary! {}, content.to_vec()));
    let helvetica = lo.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let dict = lo.get_dictionary_mut(page).unwrap();
    dict.set("Contents", content);
    dict.set(
        "Resources",
        dictionary! { "Font" => dictionary! { "F1" => helvetica, "F2" => font } },
    );
    doc
}

fn redacted(mut doc: PdfDocument, needle: &str) -> String {
    doc.redact_text(
        needle,
        &SearchOptions::default(),
        &RedactionOptions::default(),
    )
    .unwrap();
    reload(&mut doc).page_text(1).unwrap()
}

#[test]
fn rotated_text() {
    for matrix in ["0 1 -1 0", "0 -1 1 0", "-1 0 0 -1", "0.7 0.7 -0.7 0.7"] {
        let content =
            format!("BT /F1 12 Tf {matrix} 300 400 Tm (Pay John ) Tj [(S)20(mith)] TJ ET");
        let doc = page(content.as_bytes(), dictionary! {});
        assert_eq!(doc.page_text(1).unwrap(), "Pay John Smith", "{matrix}");
        let found = doc
            .find_text("John Smith", &SearchOptions::default())
            .unwrap();
        assert_eq!(found[0].rects.len(), 1, "{matrix}");
        let left = redacted(doc, "John Smith");
        assert!(left.starts_with("Pay") && !left.contains("ohn"), "{left}");
    }
}

#[test]
fn letter_spacing_is_not_a_gap() {
    let content = b"BT /F1 12 Tf 6 Tc 72 700 Td (SECRET data) Tj ET";
    let doc = page(content, dictionary! {});
    assert_eq!(doc.page_text(1).unwrap(), "SECRET data");
}

/// A gap that may or may not be a space matches both ways. A clear one is a space.
#[test]
fn narrow_gaps_are_optional() {
    let opts = SearchOptions::default();
    let doc = page(
        b"BT /F1 10 Tf 72 700 Td [(SEC)-180(RET)-300(data)] TJ ET",
        dictionary! {},
    );
    for (needle, count) in [
        ("SECRET", 1),
        ("SEC RET", 1),
        ("SECRET data", 1),
        ("SECRETdata", 0),
    ] {
        assert_eq!(
            doc.find_text(needle, &opts).unwrap().len(),
            count,
            "{needle}"
        );
    }
    assert!(!redacted(doc, "SECRET").contains("SEC"));
}

#[test]
fn look_alike_characters_match() {
    let font = dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => dictionary! {
            "Differences" => vec![
                Object::Integer(1), Object::Name(b"fi".to_vec()), Object::Name(b"uni00AD".to_vec()),
                Object::Name(b"quoteright".to_vec()), Object::Name(b"eacute".to_vec()),
            ],
        },
    };
    let content = b"BT /F2 12 Tf 72 700 Td (O\x03Brien, of\x01ce 555\x0212, Ren\x04) Tj ET";
    let doc = page(content, font);
    for needle in ["O'Brien", "office", "555-12", "555\u{2013}12", "René"] {
        let count = doc.find_text(needle, &SearchOptions::default()).unwrap();
        assert_eq!(count.len(), 1, "{needle}");
    }
    assert!(!redacted(doc.clone(), "office").contains("of"));
    let mut doc = doc;
    let report = doc
        .replace_text("office", "desk", &SearchOptions::default())
        .unwrap();
    assert_eq!((report.replaced, report.skipped), (1, 0));
    assert!(doc.page_text(1).unwrap().contains("desk 555"));
}

/// Fonts may define their own codes, here one byte each.
#[test]
fn embedded_character_maps() {
    let mut doc = page(
        b"BT /F2 10 Tf 72 700 Td (ABC) Tj ( A) Tj ET",
        dictionary! {},
    );
    let lo = doc.as_lopdf_mut();
    let encoding = lo.add_object(Stream::new(
        dictionary! {},
        b"1 begincodespacerange <20> <7E> endcodespacerange\n\
          1 begincidrange <20> <7E> 1 endcidrange"
            .to_vec(),
    ));
    let to_unicode = lo.add_object(Stream::new(
        dictionary! {},
        b"1 beginbfrange <41> <43> <0078> endbfrange 1 beginbfchar <20> <0020> endbfchar".to_vec(),
    ));
    let font = lo.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "X",
        "Encoding" => encoding, "ToUnicode" => to_unicode,
        "DescendantFonts" => vec![Object::Dictionary(dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "X", "DW" => 500,
        })],
    });
    let page = lo.get_pages()[&1];
    lo.get_dictionary_mut(page).unwrap().set(
        "Resources",
        dictionary! { "Font" => dictionary! { "F2" => font } },
    );
    assert_eq!(doc.page_text(1).unwrap(), "xyz x");
    assert!(doc.pages_with_unreadable_text().unwrap().is_empty());
    let width = doc.page_glyphs(1).unwrap()[0].bbox.width();
    assert!((width - 5.0).abs() < 1e-9);
    let mut other = doc.clone();
    other
        .replace_text("xyz", "zx", &SearchOptions::default())
        .unwrap();
    assert_eq!(reload(&mut other).page_text(1).unwrap(), "zx x");
    assert_eq!(redacted(doc, "yz"), "x x");
}

#[test]
fn unreadable_text_is_reported() {
    let font = dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "X", "Encoding" => "Identity-H",
        "DescendantFonts" => vec![Object::Dictionary(dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "X",
        })],
    };
    let doc = page(b"BT /F2 10 Tf 72 700 Td <00010002> Tj ET", font);
    assert_eq!(doc.pages_with_unreadable_text().unwrap(), [1]);
    // Glyph names that say nothing: the code is used, but reported.
    let font = dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => dictionary! {
            "Differences" => vec![Object::Integer(65), Object::Name(b"g17".to_vec())],
        },
    };
    let doc = page(b"BT /F2 10 Tf 72 700 Td (AB) Tj ET", font);
    assert_eq!(doc.page_text(1).unwrap(), "AB");
    assert_eq!(doc.pages_with_unreadable_text().unwrap(), [1]);

    let mut doc = open(&sample_form_pdf());
    assert!(doc.pages_with_unreadable_text().unwrap().is_empty());
    // Content that is missing from the file.
    let lo = doc.as_lopdf_mut();
    let page = lo.get_pages()[&1];
    lo.get_dictionary_mut(page)
        .unwrap()
        .set("Contents", Object::Reference((9999, 0)));
    assert_eq!(doc.pages_with_unreadable_text().unwrap(), [1]);
}

#[test]
fn streams_with_an_empty_filter_list() {
    let mut doc = page(b"BT /F1 10 Tf 72 700 Td (Hello) Tj ET", dictionary! {});
    let lo = doc.as_lopdf_mut();
    let page = lo.get_pages()[&1];
    let id = lo.get_dictionary(page).unwrap().get(b"Contents").unwrap();
    let id = id.as_reference().unwrap();
    let content = lo.get_object_mut(id).unwrap().as_stream_mut().unwrap();
    content.dict.set("Filter", Vec::<Object>::new());
    let mut bytes = Vec::new();
    lo.save_to(&mut bytes).unwrap();
    assert_eq!(open(&bytes).page_text(1).unwrap(), "Hello");
}

/// Vertical text, with codes that are Unicode characters.
#[test]
fn vertical_text() {
    let font = dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "X",
        "Encoding" => "UniJIS-UTF16-V",
        "DescendantFonts" => vec![Object::Dictionary(dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType0", "BaseFont" => "X",
        })],
    };
    let doc = page(
        "BT /F2 10 Tf 300 700 Td <5C717530592A90CE> Tj ET".as_bytes(),
        font,
    );
    assert_eq!(doc.page_text(1).unwrap(), "山田太郎");
    let glyphs = doc.page_glyphs(1).unwrap();
    assert!((glyphs[0].bbox.y0 - glyphs[3].bbox.y0 - 30.0).abs() < 1e-9);
    assert!((glyphs[0].bbox.x0 + glyphs[0].bbox.x1 - 600.0).abs() < 1e-9);
    // What remains keeps its place.
    let mut cut = doc.clone();
    cut.redact_text(
        "田",
        &SearchOptions::default(),
        &RedactionOptions::default(),
    )
    .unwrap();
    let left = reload(&mut cut).page_glyphs(1).unwrap();
    assert_eq!(left.len(), 3);
    assert!((left[2].bbox.y0 - glyphs[3].bbox.y0).abs() < 1e-6);
}

/// The page list and the field list may be separate objects.
#[test]
fn merging_with_indirect_lists() {
    let mut doc = open(&sample_form_pdf());
    let lo = doc.as_lopdf_mut();
    let pages = lo.catalog().unwrap().get(b"Pages").unwrap();
    let pages = pages.as_reference().unwrap();
    let form = lo.catalog().unwrap().get(b"AcroForm").unwrap().clone();
    let mut form = match form {
        Object::Reference(id) => lo.get_dictionary(id).unwrap().clone(),
        other => other.as_dict().unwrap().clone(),
    };
    let kids = lo.get_dictionary(pages).unwrap().get(b"Kids").unwrap();
    let kids = lo.add_object(kids.clone());
    lo.get_dictionary_mut(pages).unwrap().set("Kids", kids);
    let fields = lo.add_object(form.get(b"Fields").unwrap().clone());
    form.set("Fields", fields);
    lo.catalog_mut().unwrap().set("AcroForm", form);

    let count = doc.fields().unwrap().len();
    let mut merged = PdfDocument::merge([doc.clone(), doc]).unwrap();
    let merged = reload(&mut merged);
    assert_eq!(merged.page_count(), 2);
    assert_eq!(merged.fields().unwrap().len(), 2 * count);
}
