//! Small files made to use up time or memory must be handled quickly.
mod common;

use std::time::{Duration, Instant};

use common::{numbered_pages_pdf, open};
use lopdf::{Object, ObjectId, Stream, dictionary};
use rustpdf::{PdfDocument, Rect, Redaction, RedactionOptions, SearchOptions};

/// Generous, as tests run without optimisation on busy machines. Without
/// limits, these files take from minutes to years.
const LIMIT: Duration = Duration::from_secs(120);

fn first_page(doc: &PdfDocument) -> ObjectId {
    doc.as_lopdf().get_pages()[&1]
}

fn set_content(doc: &mut PdfDocument, content: Stream) {
    let page = first_page(doc);
    let lo = doc.as_lopdf_mut();
    let id = lo.add_object(content);
    lo.get_dictionary_mut(page).unwrap().set("Contents", id);
}

/// Every operation that reads page content either works on all of it or fails.
fn assert_refused(doc: &PdfDocument) {
    let start = Instant::now();
    let area = [Redaction::new(1, Rect::new(0.0, 0.0, 600.0, 800.0))];
    let opts = RedactionOptions::default();
    let search = SearchOptions::default();
    assert!(doc.clone().redact(&area, &opts).is_err());
    assert!(doc.clone().replace_text("Hello", "x", &search).is_err());
    assert!(doc.page_images(1).is_err());
    assert!(doc.find_text("Secret", &search).is_err());
    assert!(start.elapsed() < LIMIT, "{:?}", start.elapsed());
}

/// Eleven forms, each drawing the next ten times: 10^11 texts.
#[test]
fn multiplying_forms() {
    let mut doc = open(&numbered_pages_pdf(1));
    let lo = doc.as_lopdf_mut();
    let mut next = None;
    for _ in 0..11 {
        let (content, xobjects) = match next {
            Some(id) => (
                "/X Do ".repeat(10),
                dictionary! { "X" => Object::Reference(id) },
            ),
            None => ("BT (Hello) Tj ET".into(), dictionary! {}),
        };
        next = Some(lo.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Form",
                "BBox" => vec![0.into(), 0.into(), 600.into(), 800.into()],
                "Resources" => dictionary! { "XObject" => xobjects },
            },
            content.into_bytes(),
        )));
    }
    let page = first_page(&doc);
    let resources = dictionary! { "XObject" => dictionary! { "X" => next.unwrap() } };
    doc.as_lopdf_mut()
        .get_dictionary_mut(page)
        .unwrap()
        .set("Resources", resources);
    set_content(&mut doc, Stream::new(dictionary! {}, b"/X Do".to_vec()));
    assert_refused(&doc);
}

/// A few kilobytes that expand to 200 MB.
#[test]
fn expanding_content() {
    let mut doc = open(&numbered_pages_pdf(1));
    let mut content = Stream::new(dictionary! {}, vec![b' '; 200 << 20]);
    content.compress().unwrap();
    assert!(content.content.len() < 1 << 20);
    set_content(&mut doc, content);
    assert_eq!(doc.pages_with_unreadable_text().unwrap(), [1]);
    assert_refused(&doc);
}

/// A name tree whose node is its own child, twenty times.
#[test]
fn name_trees_with_loops() {
    let mut doc = open(&numbered_pages_pdf(1));
    let lo = doc.as_lopdf_mut();
    let node = lo.new_object_id();
    let kids = vec![Object::Reference(node); 20];
    lo.objects
        .insert(node, Object::Dictionary(dictionary! { "Kids" => kids }));
    lo.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Link", "Dest" => Object::string_literal("x"),
    });
    let names = dictionary! { "EmbeddedFiles" => node, "Dests" => node };
    lo.catalog_mut().unwrap().set("Names", names);
    let start = Instant::now();
    assert!(doc.attachments().is_empty());
    PdfDocument::merge([doc.clone(), doc]).unwrap();
    assert!(start.elapsed() < LIMIT);
}

/// Font tables that repeat the largest possible range.
#[test]
fn expanding_font_tables() {
    let mut doc = open(&numbered_pages_pdf(1));
    let lo = doc.as_lopdf_mut();
    let map = format!(
        "beginbfrange {} endbfrange",
        "<0000> <FFFF> <0041> ".repeat(3000)
    );
    let map = lo.add_object(Stream::new(dictionary! {}, map.into_bytes()));
    let widths: Vec<Object> = [0, 65535, 500]
        .repeat(3000)
        .into_iter()
        .map(Object::Integer)
        .collect();
    let font = dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "X",
        "Encoding" => "Identity-H", "ToUnicode" => map,
        "DescendantFonts" => vec![Object::Dictionary(dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "X", "W" => widths,
        })],
    };
    let page = first_page(&doc);
    let resources = dictionary! { "Font" => dictionary! { "F1" => font } };
    doc.as_lopdf_mut()
        .get_dictionary_mut(page)
        .unwrap()
        .set("Resources", resources);
    let content = b"BT /F1 10 Tf 72 700 Td <00000001> Tj ET".to_vec();
    set_content(&mut doc, Stream::new(dictionary! {}, content));
    let start = Instant::now();
    assert_eq!(doc.page_text(1).unwrap(), "AB");
    assert!(start.elapsed() < LIMIT);
}
