//! Encryption, metadata, bookmarks and stamps.
mod common;

use common::{all_decoded_bytes, contains, numbered_pages_pdf, open, reload, sample_form_pdf};
use lopdf::{Object, dictionary};
use rustpdf::{
    Bookmark, EncryptOptions, Error, Metadata, PdfDocument, Permissions, SearchOptions,
    StampPosition, TextStamp,
};

// --- Encryption ---

#[test]
fn encrypts_with_user_and_owner_passwords() {
    let mut doc = open(&sample_form_pdf());
    doc.set_field("name", "Jane").unwrap();
    let opts = EncryptOptions::new("user pw")
        .owner_password("owner pw")
        .permissions(Permissions::PRINTABLE);
    let bytes = doc.to_bytes_encrypted(&opts).unwrap();
    assert!(!contains(&bytes, b"John Smith"));
    assert!(matches!(
        PdfDocument::from_bytes(&bytes),
        Err(Error::Encrypted | Error::Pdf(_))
    ));
    assert!(PdfDocument::from_bytes_with_password(&bytes, "wrong").is_err());
    for pw in ["user pw", "owner pw"] {
        let back = PdfDocument::from_bytes_with_password(&bytes, pw).unwrap();
        assert!(back.page_text(1).unwrap().contains("John Smith"));
        assert_eq!(back.field("name").unwrap().value, Some("Jane".into()));
    }
    // The original is still usable, and passwords stay out of debug output.
    assert!(contains(&doc.to_bytes().unwrap(), b"%PDF"));
    let debug = format!("{opts:?}");
    assert!(!debug.contains("user pw") && !debug.contains("owner pw"));
}

#[test]
fn decrypted_documents_save_unencrypted_and_can_be_encrypted_again() {
    let doc = open(&numbered_pages_pdf(1));
    let first = doc.to_bytes_encrypted(&EncryptOptions::new("a")).unwrap();
    let mut doc = PdfDocument::from_bytes_with_password(&first, "a").unwrap();
    assert_eq!(reload(&mut doc).page_text(1).unwrap(), "Page 1");
    let second = doc.to_bytes_encrypted(&EncryptOptions::new("b")).unwrap();
    assert!(PdfDocument::from_bytes_with_password(&second, "a").is_err());
    assert!(PdfDocument::from_bytes_with_password(&second, "b").is_ok());
}

// --- Metadata ---

#[test]
fn metadata_round_trips_and_drops_old_values() {
    let mut doc = open(&numbered_pages_pdf(1));
    assert_eq!(doc.metadata(), Metadata::default());
    doc.set_metadata(&Metadata {
        title: Some("Old secret".into()),
        author: Some("Zoë 日本".into()),
        ..Default::default()
    })
    .unwrap();
    let mut doc = reload(&mut doc);
    let mut meta = doc.metadata();
    assert_eq!(meta.author.as_deref(), Some("Zoë 日本"));
    meta.title = Some("New".into());
    meta.author = None;
    doc.set_metadata(&meta).unwrap();
    let bytes = doc.to_bytes().unwrap();
    assert!(!contains(&all_decoded_bytes(&bytes), b"Old secret"));
    assert_eq!(open(&bytes).metadata(), meta);
}

// --- Bookmarks ---

fn sample_bookmarks() -> Vec<Bookmark> {
    vec![
        Bookmark::new("One", 1),
        Bookmark::new("Part", 2)
            .child(Bookmark::new("Two", 2))
            .child(Bookmark::new("Three", 3)),
    ]
}

#[test]
fn bookmarks_round_trip() {
    let mut doc = open(&numbered_pages_pdf(3));
    assert!(doc.bookmarks().is_empty());
    doc.set_bookmarks(&sample_bookmarks()).unwrap();
    let mut doc = reload(&mut doc);
    assert_eq!(doc.bookmarks(), sample_bookmarks());
    assert!(matches!(
        doc.set_bookmarks(&[Bookmark::new("x", 1).child(Bookmark::new("y", 9))]),
        Err(Error::PageOutOfRange { page: 9, count: 3 })
    ));
    doc.set_bookmarks(&[]).unwrap();
    assert!(reload(&mut doc).bookmarks().is_empty());
}

#[test]
fn merging_keeps_bookmarks_of_all_documents() {
    let with = |n| {
        let mut d = open(&numbered_pages_pdf(n));
        d.set_bookmarks(&sample_bookmarks()).unwrap();
        d
    };
    let plain = open(&numbered_pages_pdf(1));
    let mut merged = PdfDocument::merge([plain, with(3), with(3)]).unwrap();
    let marks = reload(&mut merged).bookmarks();
    let titles: Vec<_> = marks.iter().map(|b| (b.title.as_str(), b.page)).collect();
    assert_eq!(
        titles,
        [
            ("One", Some(2)),
            ("Part", Some(3)),
            ("One", Some(5)),
            ("Part", Some(6))
        ]
    );
    assert_eq!(marks[3].children[1], Bookmark::new("Three", 7));
}

#[test]
fn removing_pages_removes_their_bookmarks() {
    let mut doc = open(&numbered_pages_pdf(3));
    doc.set_bookmarks(&sample_bookmarks()).unwrap();
    let mut part = doc.extract_pages(&[3]).unwrap();
    let bytes = part.to_bytes().unwrap();
    assert!(!contains(&all_decoded_bytes(&bytes), b"(One)"));
    // "Part" pointed to a removed page, but still groups "Three".
    let heading = Bookmark {
        title: "Part".into(),
        page: None,
        children: vec![Bookmark::new("Three", 1)],
    };
    assert_eq!(open(&bytes).bookmarks(), [heading]);

    doc.set_bookmarks(&[Bookmark::new("One", 1)]).unwrap();
    doc.delete_pages(&[1]).unwrap();
    assert!(doc.bookmarks().is_empty());
}

#[test]
fn named_destinations_survive_a_merge() {
    let mut src = open(&numbered_pages_pdf(2));
    src.set_bookmarks(&[Bookmark::new("Named", 1)]).unwrap();
    let lo = src.as_lopdf_mut();
    let page2 = lo.get_pages()[&2];
    let name = Object::string_literal("chapter");
    let tree = lo.add_object(dictionary! {
        "Names" => vec![name.clone(), Object::Array(vec![page2.into(), "Fit".into()])],
    });
    let names = dictionary! { "Dests" => dictionary! { "Kids" => vec![tree.into()] } };
    lo.catalog_mut().unwrap().set("Names", names);
    for o in lo.objects.values_mut() {
        if let Object::Dictionary(d) = o
            && d.has(b"Title")
        {
            d.remove(b"Dest");
            d.set("A", dictionary! { "S" => "GoTo", "D" => name.clone() });
        }
    }
    assert_eq!(src.bookmarks(), [Bookmark::new("Named", 2)]);
    let mut merged = PdfDocument::merge([open(&numbered_pages_pdf(3)), src]).unwrap();
    assert_eq!(reload(&mut merged).bookmarks(), [Bookmark::new("Named", 5)]);
}

#[test]
fn cyclic_outlines_terminate() {
    let mut doc = open(&numbered_pages_pdf(2));
    doc.set_bookmarks(&[Bookmark::new("Loop", 1), Bookmark::new("B", 2)])
        .unwrap();
    for (id, o) in doc.as_lopdf_mut().objects.iter_mut() {
        if let Object::Dictionary(d) = o
            && d.has(b"Title")
        {
            d.set("Next", *id);
            d.set("First", *id);
        }
    }
    assert_eq!(doc.bookmarks()[0].title, "Loop");
    doc.delete_pages(&[2]).unwrap();
    PdfDocument::merge([doc.clone(), doc]).unwrap();
}

// --- Stamps ---

#[test]
fn stamps_page_numbers_on_top_or_below() {
    let mut doc = open(&numbered_pages_pdf(3));
    let footer = TextStamp::new("{page} of {pages}", StampPosition::BottomCenter);
    doc.stamp_all_pages(&footer).unwrap();
    doc.stamp_text(
        &[2],
        &TextStamp {
            behind: true,
            rotation: 0.0,
            ..TextStamp::watermark("DRAFT")
        },
    )
    .unwrap();
    let doc = reload(&mut doc);
    assert_eq!(doc.page_text(1).unwrap(), "Page 1\n1 of 3");
    assert_eq!(doc.page_text(2).unwrap(), "DRAFT\nPage 2\n2 of 3");
    let hit = &doc.find_text("3 of 3", &SearchOptions::default()).unwrap()[0];
    let r = hit.rects[0];
    assert!(((r.x0 + r.x1) / 2.0 - 306.0).abs() < 0.01, "{r:?}");
    assert!(r.y0 > 20.0 && r.y1 < 45.0, "{r:?}");
}

#[test]
fn stamps_follow_page_rotation_and_crop() {
    for (rotation, corner) in [
        (0, (100.0, 700.0)),
        (90, (100.0, 200.0)),
        (180, (500.0, 200.0)),
        (270, (500.0, 700.0)),
    ] {
        let mut doc = open(&numbered_pages_pdf(1));
        let id = doc.as_lopdf().get_pages()[&1];
        doc.as_lopdf_mut().get_dictionary_mut(id).unwrap().set(
            "CropBox",
            vec![100.into(), 200.into(), 500.into(), 700.into()],
        );
        doc.rotate_pages(&[1], rotation).unwrap();
        doc.stamp_all_pages(&TextStamp::new("X", StampPosition::TopLeft))
            .unwrap();
        let r = doc.find_text("X", &SearchOptions::default()).unwrap()[0].rects[0];
        // The displayed top-left corner, 28 points away in both directions.
        let near = |v: f64, edge: f64| ((v - edge).abs() - 32.0).abs() < 5.0;
        assert!(
            near((r.x0 + r.x1) / 2.0, corner.0) && near((r.y0 + r.y1) / 2.0, corner.1),
            "{rotation}: {r:?}"
        );
        assert!(r.x0 > 100.0 && r.x1 < 500.0 && r.y0 > 200.0 && r.y1 < 700.0);
    }
}

#[test]
fn stamp_errors_leave_the_document_unchanged() {
    let mut doc = open(&numbered_pages_pdf(1));
    let before = doc.to_bytes().unwrap();
    let stamp = TextStamp::watermark("草案");
    assert!(matches!(
        doc.stamp_all_pages(&stamp),
        Err(Error::InvalidValue { .. })
    ));
    assert!(doc.stamp_text(&[1, 2], &TextStamp::watermark("x")).is_err());
    assert_eq!(doc.to_bytes().unwrap(), before);
}
