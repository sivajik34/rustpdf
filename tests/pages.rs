mod common;

use common::{numbered_pages_pdf, open, reload, sample_form_pdf};
use pdf_forge::{Error, PdfDocument};

fn page_labels(doc: &PdfDocument) -> Vec<String> {
    (1..=doc.page_count())
        .map(|p| doc.page_text(p).unwrap().trim().to_string())
        .collect()
}

#[test]
fn merges_documents_and_form_fields() {
    let a = open(&sample_form_pdf());
    let b = open(&numbered_pages_pdf(2));
    let c = open(&sample_form_pdf());
    let mut merged = PdfDocument::merge([a, b, c]).unwrap();
    let merged = reload(&mut merged);
    assert_eq!(merged.page_count(), 4);
    assert_eq!(merged.page_text(2).unwrap().trim(), "Page 1");
    assert_eq!(merged.page_text(3).unwrap().trim(), "Page 2");
    let names: Vec<String> = merged
        .fields()
        .unwrap()
        .into_iter()
        .map(|f| f.name)
        .collect();
    assert!(names.contains(&"name".to_string()));
    assert!(names.contains(&"name_2".to_string()), "{names:?}");
    assert!(
        names.contains(&"applicant_2.email".to_string()),
        "{names:?}"
    );
    // Fields of the second copy live on page 4.
    assert_eq!(merged.field("name_2").unwrap().widgets[0].0, 4);
}

#[test]
fn merged_fields_fill_independently() {
    let mut merged =
        PdfDocument::merge([open(&sample_form_pdf()), open(&sample_form_pdf())]).unwrap();
    merged.set_field("name", "First").unwrap();
    merged.set_field("name_2", "Second").unwrap();
    let merged = reload(&mut merged);
    assert!(merged.page_text(1).is_ok());
    assert_eq!(merged.field("name").unwrap().value, Some("First".into()));
    assert_eq!(merged.field("name_2").unwrap().value, Some("Second".into()));
}

#[test]
fn extracts_and_reorders_pages() {
    let doc = open(&numbered_pages_pdf(5));
    let mut part = doc.extract_pages(&[4, 2]).unwrap();
    let part = reload(&mut part);
    assert_eq!(page_labels(&part), vec!["Page 4", "Page 2"]);
    // Inherited resources (fonts on the Pages node) still work.
    assert!(part.as_lopdf().get_pages().len() == 2);
}

#[test]
fn splits_documents() {
    let doc = open(&numbered_pages_pdf(5));
    let parts = doc.split_every(2).unwrap();
    let counts: Vec<u32> = parts.iter().map(PdfDocument::page_count).collect();
    assert_eq!(counts, vec![2, 2, 1]);
    let parts = doc.split(&[1..=1, 2..=5]).unwrap();
    assert_eq!(
        page_labels(&parts[1]),
        vec!["Page 2", "Page 3", "Page 4", "Page 5"]
    );
}

#[test]
fn split_drops_unused_objects() {
    let doc = open(&numbered_pages_pdf(20));
    let mut one = doc.extract_pages(&[7]).unwrap();
    let bytes = one.to_bytes().unwrap();
    assert!(!common::contains(&bytes, b"(Page 8)"));
    assert!(common::contains(&bytes, b"(Page 7)"));
}

#[test]
fn deletes_rotates_and_validates() {
    let mut doc = open(&numbered_pages_pdf(3));
    doc.delete_pages(&[2]).unwrap();
    assert_eq!(page_labels(&doc), vec!["Page 1", "Page 3"]);
    doc.rotate_pages(&[1], 90).unwrap();
    doc.rotate_pages(&[1], 270).unwrap();
    doc.rotate_pages(&[2], -90).unwrap();
    let doc = reload(&mut doc);
    let lo = doc.as_lopdf();
    let rot = |p: u32| {
        lo.get_dictionary(lo.get_pages()[&p])
            .unwrap()
            .get(b"Rotate")
            .unwrap()
            .as_i64()
            .unwrap()
    };
    assert_eq!((rot(1), rot(2)), (0, 270));
    let mut doc = doc;
    assert!(matches!(
        doc.delete_pages(&[9]),
        Err(Error::PageOutOfRange { page: 9, count: 2 })
    ));
    assert!(doc.rotate_pages(&[1], 45).is_err());
}

#[test]
fn removing_a_page_removes_its_fields() {
    let mut doc =
        PdfDocument::merge([open(&numbered_pages_pdf(1)), open(&sample_form_pdf())]).unwrap();
    assert_eq!(doc.fields().unwrap().len(), 8);
    doc.delete_pages(&[2]).unwrap();
    assert!(doc.fields().unwrap().is_empty());
}
