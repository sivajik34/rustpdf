mod common;

use common::{all_decoded_bytes, contains, open, reload, sample_form_pdf};
use rustpdf::{Rect, Redaction, RedactionOptions, SearchOptions};

#[test]
fn extracts_text_with_layout() {
    let doc = open(&sample_form_pdf());
    let text = doc.page_text(1).unwrap();
    assert!(text.contains("Name: John Smith"), "{text}");
    assert!(text.contains("SSN: 123-45-6789"), "{text}");
    assert!(
        text.contains("Account number 99887766"),
        "TJ gaps become spaces: {text}"
    );
    assert!(
        text.contains("Confidential project Falcon"),
        "form XObject text: {text}"
    );
}

#[test]
fn finds_text_with_positions() {
    let doc = open(&sample_form_pdf());
    let m = doc
        .find_text("123-45-6789", &SearchOptions::default())
        .unwrap();
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].page, 1);
    let r = m[0].rects[0];
    // "SSN: " is drawn from x=72 at 12pt Helvetica: S(667) S N(722) :(278) space(278) = 2612 units.
    assert!((r.x0 - (72.0 + 2612.0 * 0.012)).abs() < 0.01, "{r:?}");
    assert!(r.y0 < 700.0 && r.y1 > 700.0);
    assert!(
        doc.find_text("john smith", &SearchOptions::default())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        doc.find_text("john smith", &SearchOptions::default().case_insensitive())
            .unwrap()
            .len(),
        1
    );
    assert!(
        doc.find_text("Smi", &SearchOptions::default().whole_word())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn redacts_text_permanently_and_keeps_neighbours_in_place() {
    let original = sample_form_pdf();
    let mut doc = open(&original);
    let before: Vec<_> = doc.page_glyphs(1).unwrap();
    let report = doc
        .redact_text(
            "123-45-6789",
            &SearchOptions::default(),
            &RedactionOptions::default(),
        )
        .unwrap();
    assert_eq!(report.glyphs_removed, 11);

    let bytes = doc.to_bytes().unwrap();
    let all = all_decoded_bytes(&bytes);
    assert!(!contains(&all, b"123-45-6789"));
    assert!(!contains(&all, b"6789"));

    let doc = open(&bytes);
    let text = doc.page_text(1).unwrap();
    assert!(!text.contains("123"), "{text}");
    assert!(text.contains("SSN:"), "{text}");
    assert!(text.contains("Name: John Smith"), "{text}");

    // Glyphs that were kept did not move.
    let after = doc.page_glyphs(1).unwrap();
    for g in after.iter().filter(|g| g.text == "S" || g.text == "N") {
        assert!(before.iter().any(|b| b.text == g.text
            && (b.bbox.x0 - g.bbox.x0).abs() < 1e-6
            && (b.bbox.y0 - g.bbox.y0).abs() < 1e-6));
    }
}

#[test]
fn redacts_inside_tj_arrays() {
    let mut doc = open(&sample_form_pdf());
    let before = doc
        .find_text("99887766", &SearchOptions::default())
        .unwrap()[0]
        .rects[0];
    doc.redact_text(
        "number",
        &SearchOptions::default(),
        &RedactionOptions::default(),
    )
    .unwrap();
    let doc = reload(&mut doc);
    let text = doc.page_text(1).unwrap();
    assert!(!text.contains("number"), "{text}");
    let after = doc
        .find_text("99887766", &SearchOptions::default())
        .unwrap()[0]
        .rects[0];
    assert!(
        (before.x0 - after.x0).abs() < 1e-3,
        "{before:?} vs {after:?}"
    );
}

#[test]
fn redacts_text_inside_form_xobjects() {
    let mut doc = open(&sample_form_pdf());
    let report = doc
        .redact_text(
            "Falcon",
            &SearchOptions::default(),
            &RedactionOptions::default(),
        )
        .unwrap();
    assert_eq!(report.glyphs_removed, 6);
    let bytes = doc.to_bytes().unwrap();
    assert!(!contains(&all_decoded_bytes(&bytes), b"Falcon"));
    let text = open(&bytes).page_text(1).unwrap();
    assert!(text.contains("Confidential project"), "{text}");
}

#[test]
fn region_redaction_blanks_images_and_removes_widgets() {
    let mut doc = open(&sample_form_pdf());
    doc.set_field("name", "Top Secret Name").unwrap();
    let report = doc
        .redact(
            &[
                Redaction::new(1, Rect::from_xywh(100.0, 520.0, 20.0, 20.0)), // over the image
                Redaction::new(1, Rect::from_xywh(310.0, 710.0, 50.0, 30.0)), // over the "name" widget
            ],
            &RedactionOptions::default(),
        )
        .unwrap();
    assert_eq!((report.images_removed, report.images_redacted), (0, 1));
    assert_eq!(report.annotations_removed, 1);
    assert_eq!(report.fields_removed, 1);
    let bytes = doc.to_bytes().unwrap();
    let all = all_decoded_bytes(&bytes);
    assert!(!contains(&all, b"SECRETIMAGE"));
    assert!(!contains(&all, b"Top Secret Name"));
    let doc = open(&bytes);
    assert!(doc.fields().unwrap().iter().all(|f| f.name != "name"));
}

#[test]
fn draws_redaction_boxes() {
    let mut doc = open(&sample_form_pdf());
    doc.redact(
        &[Redaction::new(1, Rect::from_xywh(10.0, 10.0, 20.0, 5.0))],
        &RedactionOptions {
            fill: Some([1.0, 0.0, 0.0]),
            ..Default::default()
        },
    )
    .unwrap();
    let all = all_decoded_bytes(&doc.to_bytes().unwrap());
    assert!(contains(&all, b"1 0 0 rg 10 10 20 5 re f"));
}

#[test]
fn nothing_to_redact_is_a_no_op() {
    let mut doc = open(&sample_form_pdf());
    let r = doc
        .redact_text(
            "not present",
            &SearchOptions::default(),
            &RedactionOptions::default(),
        )
        .unwrap();
    assert_eq!(r, Default::default());
}

/// Resources that are inherited from the page tree, or shared with a page that
/// does not draw them, must not keep the original image and form XObject alive.
#[test]
fn shared_resources_do_not_keep_redacted_content() {
    for inherit in [true, false] {
        let mut doc = open(&sample_form_pdf());
        doc.insert_blank_page(2, 612.0, 792.0).unwrap();
        let lo = doc.as_lopdf_mut();
        let pages = lo.get_pages();
        let first = lo.get_dictionary_mut(pages[&1]).unwrap();
        let resources = first.remove(b"Resources").unwrap();
        let resources = lo.add_object(resources);
        let holders = if inherit {
            let parent = lo.get_dictionary(pages[&1]).unwrap().get(b"Parent");
            let parent = parent.unwrap().as_reference().unwrap();
            lo.get_dictionary_mut(pages[&2])
                .unwrap()
                .remove(b"Resources");
            vec![parent]
        } else {
            vec![pages[&1], pages[&2]]
        };
        for id in holders {
            lo.get_dictionary_mut(id)
                .unwrap()
                .set("Resources", resources);
        }
        let mut doc = open(&doc.to_bytes().unwrap());
        assert!(doc.page_text(1).unwrap().contains("Falcon"));

        let everything = Rect::new(0.0, 0.0, 612.0, 792.0);
        doc.redact(
            &[Redaction::new(1, everything)],
            &RedactionOptions::default(),
        )
        .unwrap();
        let bytes = all_decoded_bytes(&doc.to_bytes().unwrap());
        for secret in ["Falcon", "SECRETIMAGE", "John Smith"] {
            assert!(!contains(&bytes, secret.as_bytes()), "{inherit} {secret}");
        }
    }
}

/// Content that another page still draws stays there.
#[test]
fn redaction_leaves_other_pages_alone() {
    let mut doc = open(&sample_form_pdf());
    let copy = doc.as_lopdf().get_pages()[&1];
    doc.insert_blank_page(2, 612.0, 792.0).unwrap();
    let lo = doc.as_lopdf_mut();
    let second = lo.get_pages()[&2];
    for key in ["Contents", "Resources"] {
        let value = lo.get_dictionary(copy).unwrap().get(key.as_bytes());
        let value = value.unwrap().clone();
        lo.get_dictionary_mut(second).unwrap().set(key, value);
    }
    let everything = Rect::new(0.0, 0.0, 612.0, 792.0);
    doc.redact(
        &[Redaction::new(1, everything)],
        &RedactionOptions::default(),
    )
    .unwrap();
    let doc = reload(&mut doc);
    assert_eq!(doc.page_text(1).unwrap(), "");
    assert!(doc.page_text(2).unwrap().contains("Falcon"));
    assert_eq!(doc.page_images(2).unwrap().len(), 1);
}
