//! Text replacement, attachments, images, page boxes and compression.
mod common;

use common::{all_decoded_bytes, contains, numbered_pages_pdf, open, reload, sample_form_pdf};
use lopdf::{Object, Stream, dictionary};
#[cfg(feature = "jpeg")]
use rustpdf::ImageQuality;
use rustpdf::{
    Attachment, Error, OptimizeOptions, PdfDocument, Rect, Redaction, RedactionOptions,
    SearchOptions,
};
#[cfg(any(feature = "jpeg", feature = "png"))]
use rustpdf::{Image, ImageFormat};

/// Replace the content stream of page 1.
fn with_content(content: &str) -> PdfDocument {
    let mut doc = open(&numbered_pages_pdf(1));
    let lo = doc.as_lopdf_mut();
    let page = lo.get_pages()[&1];
    let id = lo.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
    lo.get_dictionary_mut(page).unwrap().set("Contents", id);
    doc
}

fn page_content(doc: &PdfDocument) -> String {
    let lo = doc.as_lopdf();
    String::from_utf8_lossy(&lo.get_page_content(lo.get_pages()[&1])).into_owned()
}

fn x_of(doc: &PdfDocument, text: &str) -> f64 {
    let found = doc.find_text(text, &SearchOptions::default()).unwrap();
    assert_eq!(found.len(), 1, "{text}");
    found[0].rects[0].x0
}

// --- Replacing text ---

#[test]
fn replaces_text_in_the_original_font() {
    let mut doc = with_content(
        "BT /F1 12 Tf 1 0 0 rg 72 700 Td (Dear John Smith, welcome) Tj ET\n\
         BT /F1 12 Tf 72 680 Td [(Joh) 20 (n) -278 (Smith) -500 (signs)] TJ ET",
    );
    let r = doc
        .replace_text("John Smith", "Al", &SearchOptions::default())
        .unwrap();
    assert_eq!((r.replaced, r.substituted, r.skipped), (2, 0, 0));
    let doc = reload(&mut doc);
    let text = doc.page_text(1).unwrap();
    assert_eq!(text, "Dear Al, welcome\nAl signs");
    assert!(!page_content(&doc).contains("RplF"));
    // What follows closes the gap: "Dear Al, " = 722+556+556+333+278 + 667+222 + 278+278 units.
    let expected = 72.0 + 3890.0 * 0.012;
    assert!((x_of(&doc, "welcome") - expected).abs() < 0.01);
}

#[test]
fn replaces_text_split_over_operators_and_forms() {
    let mut doc = with_content(
        "BT /F1 12 Tf 72 700 Td (Total: 1) Tj (00 EUR) Tj ET BT /F1 12 Tf 72 680 Td (100) Tj ET",
    );
    let r = doc
        .replace_text("100", "2500", &SearchOptions::default())
        .unwrap();
    assert_eq!(r.replaced, 2);
    assert!(doc.page_text(1).unwrap().contains("2500"));
    assert!(!doc.page_text(1).unwrap().contains("100"));

    let mut doc = open(&sample_form_pdf());
    let r = doc
        .replace_text(
            "falcon",
            "Eagle",
            &SearchOptions::default().case_insensitive(),
        )
        .unwrap();
    assert_eq!(r.replaced, 1);
    let bytes = doc.to_bytes().unwrap();
    assert!(!contains(&all_decoded_bytes(&bytes), b"Falcon"));
    assert!(open(&bytes).page_text(1).unwrap().contains("project Eagle"));
}

#[test]
fn substitutes_the_font_when_the_original_is_a_subset() {
    let mut doc = with_content("BT /F1 12 Tf 72 700 Td (Hello old world) Tj ET");
    for o in doc.as_lopdf_mut().objects.values_mut() {
        if let Object::Dictionary(d) = o
            && d.has(b"BaseFont")
        {
            d.set("BaseFont", "ABCDEF+Helvetica");
        }
    }
    let r = doc
        .replace_text("old", "new", &SearchOptions::default())
        .unwrap();
    assert_eq!((r.replaced, r.substituted), (1, 1));
    let mut doc = reload(&mut doc);
    assert_eq!(doc.page_text(1).unwrap(), "Hello new world");
    // The original font is active again afterwards.
    let content = page_content(&doc);
    assert!(
        content.find("RplF1").unwrap() < content.rfind("/F1").unwrap(),
        "{content}"
    );
    let r = doc.replace_text("absent", "x", &SearchOptions::default());
    assert_eq!(r.unwrap().replaced, 0);
    assert!(
        doc.replace_text("new", "新", &SearchOptions::default())
            .is_err()
    );
}

// --- Copies of text for screen readers ---

#[test]
fn redaction_and_replacement_remove_hidden_copies() {
    let content = "/Span <</ActualText (Secret)>> BDC BT /F1 12 Tf 72 700 Td (Secret) Tj ET EMC\n\
                   /Span /P1 BDC BT /F1 12 Tf 72 680 Td (other) Tj ET EMC";
    for replace in [false, true] {
        let mut doc = with_content(content);
        let lo = doc.as_lopdf_mut();
        let page = lo.get_pages()[&1];
        let elem = lo.add_object(dictionary! {
            "Type" => "StructElem", "S" => "Span", "P" => page, "Pg" => page,
            "ActualText" => Object::string_literal("Secret"),
            "Alt" => Object::string_literal("Secret"),
        });
        lo.catalog_mut().unwrap().set("StructTreeRoot", elem);
        lo.get_dictionary_mut(page).unwrap().set(
            "Resources",
            dictionary! { "Properties" => dictionary! {
                "P1" => dictionary! { "ActualText" => Object::string_literal("Secret") },
            }},
        );
        let search = SearchOptions::default();
        if replace {
            doc.replace_text("Secret", "Public", &search).unwrap();
        } else {
            doc.redact_text("Secret", &search, &RedactionOptions::default())
                .unwrap();
        }
        let bytes = doc.to_bytes().unwrap();
        assert!(!contains(&all_decoded_bytes(&bytes), b"Secret"));
    }
}

// --- Attachments ---

#[test]
fn attachments_round_trip_and_merge() {
    let mut doc = open(&numbered_pages_pdf(1));
    let invoice = Attachment {
        mime_type: Some("text/xml".into()),
        description: Some("Rechnung für März".into()),
        ..Attachment::new("rechnung-März.xml", "<invoice/>".repeat(50))
    };
    doc.add_attachment(&Attachment::new("a.txt", "old"))
        .unwrap();
    doc.add_attachment(&invoice).unwrap();
    doc.add_attachment(&Attachment::new("a.txt", "new"))
        .unwrap();
    let doc = reload(&mut doc);
    assert_eq!(
        doc.attachments(),
        [Attachment::new("a.txt", "new"), invoice.clone()]
    );

    let mut merged = PdfDocument::merge([doc.clone(), doc]).unwrap();
    let mut merged = reload(&mut merged);
    let names: Vec<_> = merged.attachments().into_iter().map(|a| a.name).collect();
    assert_eq!(
        names,
        ["a.txt", "a.txt", invoice.name.as_str(), &invoice.name]
    );
    assert_eq!(merged.remove_attachments().unwrap(), 4);
    let bytes = merged.to_bytes().unwrap();
    assert!(open(&bytes).attachments().is_empty());
    assert!(!contains(&all_decoded_bytes(&bytes), b"<invoice/>"));
}

// --- Pages ---

#[test]
fn inserts_blank_pages_and_crops() {
    let mut doc = open(&numbered_pages_pdf(2));
    doc.insert_blank_page(2, 595.0, 842.0).unwrap();
    doc.insert_blank_page(4, 100.0, 50.0).unwrap();
    assert!(doc.insert_blank_page(6, 1.0, 1.0).is_err());
    assert!(doc.insert_blank_page(1, 0.0, 1.0).is_err());
    let mut doc = reload(&mut doc);
    let texts: Vec<_> = (1..=4).map(|p| doc.page_text(p).unwrap()).collect();
    assert_eq!(texts, ["Page 1", "", "Page 2", ""]);
    assert_eq!(doc.page_box(4).unwrap(), Rect::new(0.0, 0.0, 100.0, 50.0));
    assert_eq!(doc.page_box(3).unwrap().width(), 612.0);

    doc.set_crop_box(&[1], Rect::new(50.0, 60.0, 9999.0, 700.0))
        .unwrap();
    assert_eq!(
        reload(&mut doc).crop_box(1).unwrap(),
        Rect::new(50.0, 60.0, 612.0, 700.0)
    );
    let outside = Rect::new(700.0, 0.0, 800.0, 10.0);
    assert!(matches!(
        doc.set_crop_box(&[1], outside),
        Err(Error::InvalidValue { .. })
    ));
}

// --- Images ---

#[cfg(feature = "png")]
fn png(color: png::ColorType, w: u32, h: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(color);
    let mut writer = enc.write_header().unwrap();
    writer.write_image_data(data).unwrap();
    writer.finish().unwrap();
    out
}

#[cfg(feature = "png")]
#[test]
fn png_images_round_trip() {
    let rgb: Vec<u8> = (0..18).map(|v| v * 10).collect();
    let file = png(png::ColorType::Rgb, 3, 2, &rgb);
    let image = Image::from_bytes(&file).unwrap();
    let mut doc = PdfDocument::from_images(std::slice::from_ref(&image), 36.0).unwrap();
    assert_eq!(doc.page_box(1).unwrap(), Rect::new(0.0, 0.0, 6.0, 4.0));
    let found = reload(&mut doc).page_images(1).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].format, ImageFormat::Png);
    let mut reader = png::Decoder::new(std::io::Cursor::new(&found[0].data))
        .read_info()
        .unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut buf).unwrap();
    assert_eq!(buf, rgb);

    // Fitted into the area without distortion, centred, also on rotated pages.
    let mut doc = open(&numbered_pages_pdf(1));
    let area = Rect::new(100.0, 100.0, 400.0, 160.0);
    doc.draw_image(&[1], &image, area).unwrap();
    let r = doc.page_images(1).unwrap()[0].rect;
    assert_eq!(r, Rect::new(205.0, 100.0, 295.0, 160.0));
    let mut doc = open(&numbered_pages_pdf(1));
    doc.rotate_pages(&[1], 90).unwrap();
    doc.draw_image(&[1], &image, area).unwrap();
    let r = doc.page_images(1).unwrap()[0].rect;
    assert_eq!(r, Rect::new(230.0, 100.0, 270.0, 160.0));
}

#[cfg(feature = "png")]
#[test]
fn png_transparency_becomes_a_mask() {
    let file = png(png::ColorType::Rgba, 1, 2, &[1, 2, 3, 255, 4, 5, 6, 77]);
    let mut doc = PdfDocument::from_images(&[Image::from_bytes(&file).unwrap()], 72.0).unwrap();
    let doc = reload(&mut doc);
    let images: Vec<_> = doc
        .as_lopdf()
        .objects
        .values()
        .filter_map(|o| o.as_stream().ok())
        .filter(|s| s.dict.has(b"Width"))
        .collect();
    assert_eq!(images.len(), 2);
    let base = images.iter().find(|s| s.dict.has(b"SMask")).unwrap();
    let mask = images.iter().find(|s| !s.dict.has(b"SMask")).unwrap();
    assert_eq!(base.get_plain_content().unwrap(), [1, 2, 3, 4, 5, 6]);
    assert_eq!(mask.get_plain_content().unwrap(), [255, 77]);
}

#[cfg(feature = "jpeg")]
fn jpeg(w: u16, h: u16, orientation: Option<u8>) -> Vec<u8> {
    let data: Vec<u8> = (0..usize::from(w) * usize::from(h) * 3)
        .map(|i| (i * 7919 % 251) as u8)
        .collect();
    let mut out = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut out, 95);
    if let Some(o) = orientation {
        let exif = [
            b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".as_slice(),
            &[o, 0, 0, 0, 0, 0, 0, 0],
        ]
        .concat();
        enc.add_exif_metadata(&exif).unwrap();
    }
    enc.encode(&data, w, h, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    out
}

#[cfg(feature = "jpeg")]
#[test]
fn jpeg_images_are_kept_as_they_are() {
    let file = jpeg(40, 20, Some(6));
    let image = Image::from_bytes(&file).unwrap();
    // Taken with the camera turned: portrait when displayed.
    assert_eq!((image.width(), image.height()), (20, 40));
    let mut doc = PdfDocument::from_images(&[image], 72.0).unwrap();
    let doc = reload(&mut doc);
    assert_eq!(doc.page_box(1).unwrap(), Rect::new(0.0, 0.0, 20.0, 40.0));
    let found = &doc.page_images(1).unwrap()[0];
    assert_eq!(found.format, ImageFormat::Jpeg);
    assert_eq!(found.data, file);
    assert_eq!(found.rect, Rect::new(0.0, 0.0, 20.0, 40.0));

    // Cut anywhere before the frame header.
    let frame = file.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    for len in 2..frame {
        assert!(Image::from_bytes(&file[..len]).is_err(), "{len}");
    }
    assert!(Image::from_bytes(b"GIF89a").is_err());
}

// --- Compression ---

#[test]
fn optimizing_is_lossless_by_default() {
    // Two copies of the same document share fonts, images and form XObjects.
    let doc = PdfDocument::merge([open(&sample_form_pdf()), open(&sample_form_pdf())]).unwrap();
    let plain = doc.clone().to_bytes().unwrap();
    let small = doc.to_bytes_optimized(&OptimizeOptions::default()).unwrap();
    assert!(
        small.len() * 2 < plain.len(),
        "{} {}",
        small.len(),
        plain.len()
    );
    let mut back = open(&small);
    for page in 1..=2 {
        assert_eq!(back.page_text(page).unwrap(), doc.page_text(page).unwrap());
    }
    assert_eq!(back.fields().unwrap(), doc.fields().unwrap());
    // Shared objects do not tie the copies together.
    back.set_field("name", "One").unwrap();
    back.set_field("name_2", "Two").unwrap();
    let area = Rect::from_xywh(72.0, 100.0, 300.0, 30.0);
    back.redact(&[Redaction::new(1, area)], &RedactionOptions::default())
        .unwrap();
    let back = reload(&mut back);
    assert!(!back.page_text(1).unwrap().contains("Falcon"));
    assert!(back.page_text(2).unwrap().contains("Falcon"));
    assert_eq!(back.field("name").unwrap().value, Some("One".into()));
}

#[cfg(feature = "jpeg")]
#[test]
fn optimizing_can_shrink_images() {
    let image = Image::from_bytes(&jpeg(400, 200, None)).unwrap();
    let doc = PdfDocument::from_images(&[image], 400.0).unwrap(); // 1 x 0.5 inch
    let quality = ImageQuality {
        max_dpi: 100.0,
        jpeg_quality: 60,
    };
    let opts = OptimizeOptions {
        images: Some(quality),
    };
    let small = open(&doc.to_bytes_optimized(&opts).unwrap());
    let found = &small.page_images(1).unwrap()[0];
    assert_eq!((found.width, found.height), (100, 50));
    let pixels = jpeg_decoder::Decoder::new(found.data.as_slice())
        .decode()
        .unwrap();
    assert_eq!(pixels.len(), 100 * 50 * 3);
    // The original document keeps its image.
    assert_eq!(doc.page_images(1).unwrap()[0].width, 400);

    let bad = OptimizeOptions {
        images: Some(ImageQuality {
            jpeg_quality: 0,
            ..quality
        }),
    };
    assert!(doc.to_bytes_optimized(&bad).is_err());
}
