mod common;

use common::{open, reload};
use lopdf::{Dictionary, Document, Stream, dictionary};
use rustpdf::{PdfDocument, Rect, Redaction, RedactionOptions, RedactionReport};

/// A 200x200 page drawing one image with `cm`.
fn image_pdf(cm: &str, extra: Dictionary, data: Vec<u8>, smask: Option<Stream>) -> PdfDocument {
    let mut doc = Document::with_version("1.7");
    let mut dict = dictionary! {
        "Type" => "XObject", "Subtype" => "Image", "Width" => 4, "Height" => 4,
        "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
    };
    // Not `Dictionary::extend`, which keeps existing values.
    for (k, v) in extra.iter() {
        dict.set(k.clone(), v.clone());
    }
    if let Some(mask) = smask {
        let id = doc.add_object(mask);
        dict.set("SMask", id);
    }
    let image = doc.add_object(Stream::new(dict, data));
    let content = doc.add_object(Stream::new(
        dictionary! {},
        format!("q {cm} cm /Im Do Q").into_bytes(),
    ));
    let pages = doc.new_object_id();
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => content,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Resources" => dictionary! { "XObject" => dictionary! { "Im" => image } },
    });
    doc.set_object(
        pages,
        dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 },
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    PdfDocument::from_lopdf(doc).unwrap()
}

fn redact(doc: &mut PdfDocument, r: Rect) -> RedactionReport {
    doc.redact(&[Redaction::new(1, r)], &RedactionOptions::default())
        .unwrap()
}

/// Samples of all images left in the saved file, soft masks last.
fn samples(doc: &mut PdfDocument) -> Vec<Vec<u8>> {
    let doc = reload(doc);
    let mut images: Vec<(bool, Vec<u8>)> = doc
        .as_lopdf()
        .objects
        .values()
        .filter_map(|o| o.as_stream().ok())
        .filter(|s| s.dict.get(b"Width").is_ok())
        .map(|s| (!s.dict.has(b"SMask"), s.get_plain_content().unwrap()))
        .collect();
    images.sort();
    images.into_iter().map(|(_, d)| d).collect()
}

#[cfg(feature = "jpeg")]
#[test]
fn blanks_part_of_a_jpeg() {
    use jpeg_encoder::{ColorType, Encoder};
    let encode = |color, comps: usize| {
        let mut out = Vec::new();
        Encoder::new(&mut out, 95)
            .encode(&vec![200; 32 * 32 * comps], 32, 32, color)
            .unwrap();
        out
    };
    for (space, color, comps) in [
        ("DeviceGray", ColorType::Luma, 1),
        ("DeviceRGB", ColorType::Rgb, 3),
    ] {
        let extra = dictionary! {
            "Width" => 32, "Height" => 32, "ColorSpace" => space, "Filter" => "DCTDecode",
        };
        let mut doc = image_pdf(UPRIGHT, extra.clone(), encode(color, comps), None);
        // The left half.
        let report = redact(&mut doc, Rect::new(90.0, 90.0, 120.0, 150.0));
        assert_eq!((report.images_redacted, report.images_removed), (1, 0));
        let doc = reload(&mut doc);
        let image = doc
            .as_lopdf()
            .objects
            .values()
            .filter_map(|o| o.as_stream().ok())
            .find(|s| s.dict.has(b"Width"))
            .unwrap();
        let pixels = jpeg_decoder::Decoder::new(image.content.as_slice())
            .decode()
            .unwrap();
        for row in pixels.chunks(32 * comps) {
            assert!(row[..16 * comps].iter().all(|v| *v < 8));
            assert!(row[16 * comps..].iter().all(|v| v.abs_diff(200) < 8));
        }

        // Dimensions that contradict the file are not trusted.
        let mut wrong = extra;
        wrong.set("Width", 64);
        let mut doc = image_pdf(UPRIGHT, wrong, encode(color, comps), None);
        let report = redact(&mut doc, Rect::new(101.0, 101.0, 109.0, 109.0));
        assert_eq!((report.images_redacted, report.images_removed), (0, 1));
    }
}

fn ramp() -> Vec<u8> {
    (1..=16).collect()
}

// Each pixel is 10x10 points, the image spans 100..140 in both directions.
const UPRIGHT: &str = "40 0 0 40 100 100";

#[test]
fn blanks_only_the_covered_pixels() {
    let mut doc = image_pdf(UPRIGHT, dictionary! {}, ramp(), None);
    // Inside column 1 of the top row; a partly covered pixel is blanked entirely.
    let report = redact(&mut doc, Rect::new(112.0, 132.0, 118.0, 138.0));
    assert_eq!((report.images_redacted, report.images_removed), (1, 0));
    let mut expected = ramp();
    expected[1] = 0;
    assert_eq!(samples(&mut doc), vec![expected]);
}

#[test]
fn follows_rotated_placement() {
    // Rotated by 90 degrees: image x runs up the page, image y to the left.
    let mut doc = image_pdf("0 40 -40 0 140 100", dictionary! {}, ramp(), None);
    redact(&mut doc, Rect::new(102.0, 102.0, 108.0, 108.0));
    let mut expected = ramp();
    expected[0] = 0; // the top-left sample now sits bottom-left
    assert_eq!(samples(&mut doc), vec![expected]);
}

#[test]
fn handles_one_bit_and_compressed_images() {
    let extra = dictionary! { "BitsPerComponent" => 1, "Filter" => "ASCIIHexDecode" };
    let mut doc = image_pdf(UPRIGHT, extra, b"F0F0F0F0>".to_vec(), None);
    redact(&mut doc, Rect::new(121.0, 101.0, 139.0, 109.0));
    assert_eq!(samples(&mut doc), vec![vec![0xF0, 0xF0, 0xF0, 0xC0]]);
}

#[test]
fn blanks_soft_masks_too() {
    let mask = Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 2, "Height" => 2,
            "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8,
        },
        vec![9; 4],
    );
    let mut doc = image_pdf(UPRIGHT, dictionary! {}, ramp(), Some(mask));
    redact(&mut doc, Rect::new(101.0, 131.0, 109.0, 139.0));
    let mut expected = ramp();
    expected[0] = 0;
    assert_eq!(samples(&mut doc), vec![expected, vec![0, 9, 9, 9]]);
}

#[test]
fn removes_images_it_cannot_edit() {
    let area = Rect::new(101.0, 101.0, 109.0, 109.0);
    let cases = [
        (dictionary! { "Filter" => "DCTDecode" }, ramp()),
        // Fewer samples than the dimensions promise.
        (dictionary! {}, vec![1; 7]),
        (dictionary! { "ColorSpace" => "Mystery" }, ramp()),
    ];
    for (extra, data) in cases {
        let mut doc = image_pdf(UPRIGHT, extra, data, None);
        let report = redact(&mut doc, area);
        assert_eq!((report.images_redacted, report.images_removed), (0, 1));
        assert!(samples(&mut doc).is_empty());
    }

    let mut doc = image_pdf(UPRIGHT, dictionary! {}, ramp(), None);
    let opts = RedactionOptions {
        remove_whole_images: true,
        ..Default::default()
    };
    let report = doc.redact(&[Redaction::new(1, area)], &opts).unwrap();
    assert_eq!(report.images_removed, 1);
    assert!(samples(&mut doc).is_empty());
}

#[test]
fn leaves_other_pages_alone() {
    let page = image_pdf(UPRIGHT, dictionary! {}, ramp(), None);
    let mut doc = PdfDocument::merge([page.clone(), page]).unwrap();
    // Make both pages share one image.
    let ids: Vec<_> = doc.as_lopdf().get_pages().into_values().collect();
    let res = doc
        .as_lopdf()
        .get_dictionary(ids[0])
        .unwrap()
        .get(b"Resources")
        .unwrap()
        .clone();
    doc.as_lopdf_mut()
        .get_dictionary_mut(ids[1])
        .unwrap()
        .set("Resources", res);
    redact(&mut doc, Rect::new(101.0, 131.0, 109.0, 139.0));
    let mut blanked = ramp();
    blanked[0] = 0;
    assert_eq!(samples(&mut doc), vec![blanked, ramp()]);
    let bytes = doc.to_bytes().unwrap();
    assert_eq!(open(&bytes).page_count(), 2);
}
