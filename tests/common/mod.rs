//! Builds small test PDFs with lopdf so the test suite needs no binary fixtures.
#![allow(dead_code)]

use lopdf::{Document, Object, Stream, StringFormat, dictionary};
use pdf_forge::PdfDocument;

fn s(text: &str) -> Object {
    Object::String(text.as_bytes().to_vec(), StringFormat::Literal)
}

fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Object {
    Object::Array(vec![x0.into(), y0.into(), x1.into(), y1.into()])
}

/// A one-page PDF with text, an image, a form XObject and a complete AcroForm.
pub fn sample_form_pdf() -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding",
    });

    // 2x2 RGB image.
    let image_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 2, "Height" => 2,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
        },
        b"SECRETIMAGEDATA!"
            .iter()
            .copied()
            .cycle()
            .take(12)
            .collect(),
    ));
    // A form XObject with text (e.g. a letterhead).
    let footer_id = doc.add_object(Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Form", "BBox" => rect(0.0, 0.0, 400.0, 30.0),
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        },
        b"BT /F1 10 Tf 0 10 Td (Confidential project Falcon) Tj ET".to_vec(),
    ));

    let content = b"BT /F1 12 Tf 72 720 Td (Name: John Smith) Tj ET\n\
BT /F1 12 Tf 72 700 Td (SSN: 123-45-6789) Tj ET\n\
BT /F1 12 Tf 72 680 Td [(Account) -278 (number) -278 (99887766)] TJ ET\n\
q 100 0 0 100 72 500 cm /Im1 Do Q\n\
q 1 0 0 1 72 100 cm /Fm1 Do Q\n"
        .to_vec();
    let content_id = doc.add_object(Stream::new(dictionary! {}, content));

    let page_id = doc.new_object_id();

    // --- Form fields ---
    let widget = |doc: &mut Document, extra: lopdf::Dictionary| {
        let mut d =
            dictionary! { "Type" => "Annot", "Subtype" => "Widget", "P" => page_id, "F" => 4 };
        d.extend(&extra);
        doc.add_object(d)
    };
    let name_id = widget(
        &mut doc,
        dictionary! {
            "FT" => "Tx", "T" => s("name"), "Rect" => rect(300.0, 715.0, 520.0, 735.0),
            "MK" => dictionary! { "BG" => vec![Object::Real(0.9)], "BC" => vec![0.into()] },
        },
    );
    let address_id = widget(
        &mut doc,
        dictionary! {
            "FT" => "Tx", "T" => s("address"), "Ff" => 1 << 12, "Rect" => rect(300.0, 600.0, 520.0, 660.0),
        },
    );
    let zip_id = widget(
        &mut doc,
        dictionary! {
            "FT" => "Tx", "T" => s("zip"), "MaxLen" => 5, "Ff" => 1 << 24, "Rect" => rect(300.0, 570.0, 400.0, 590.0),
        },
    );

    // Checkbox with existing appearances.
    let on_ap = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => rect(0.0, 0.0, 12.0, 12.0) },
        b"0 g 2 2 8 8 re f".to_vec(),
    ));
    let off_ap = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => rect(0.0, 0.0, 12.0, 12.0) },
        Vec::new(),
    ));
    let agree_id = widget(
        &mut doc,
        dictionary! {
            "FT" => "Btn", "T" => s("agree"), "V" => "Off", "AS" => "Off", "Rect" => rect(300.0, 540.0, 312.0, 552.0),
            "AP" => dictionary! { "N" => dictionary! { "Yes" => on_ap, "Off" => off_ap } },
        },
    );

    // Radio group with two kids.
    let color_id = doc.new_object_id();
    let radio_kid = |doc: &mut Document, state: &str, x: f64| {
        let on = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => rect(0.0, 0.0, 12.0, 12.0) },
            b"0 g 6 6 m 3 0 0 3 6 6 cm 0 0 1 0 0 re f".to_vec(),
        ));
        let off = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => rect(0.0, 0.0, 12.0, 12.0) },
            Vec::new(),
        ));
        let mut normal = lopdf::Dictionary::new();
        normal.set(state, on);
        normal.set("Off", off);
        doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "P" => page_id, "F" => 4, "Parent" => color_id,
            "AS" => "Off", "Rect" => rect(x, 520.0, x + 12.0, 532.0), "AP" => dictionary! { "N" => normal },
        })
    };
    let red = radio_kid(&mut doc, "red", 300.0);
    let blue = radio_kid(&mut doc, "blue", 330.0);
    doc.objects.insert(
        color_id,
        Object::Dictionary(dictionary! {
            "FT" => "Btn", "T" => s("color"), "Ff" => (1 << 15) | (1 << 14), "Kids" => vec![red.into(), blue.into()],
        }),
    );

    let country_id = widget(
        &mut doc,
        dictionary! {
            "FT" => "Ch", "T" => s("country"), "Ff" => 1 << 17, "Rect" => rect(300.0, 480.0, 450.0, 500.0),
            "Opt" => vec![
                Object::Array(vec![s("US"), s("United States")]),
                Object::Array(vec![s("GB"), s("United Kingdom")]),
                Object::Array(vec![s("IN"), s("India")]),
            ],
        },
    );
    let langs_id = widget(
        &mut doc,
        dictionary! {
            "FT" => "Ch", "T" => s("langs"), "Ff" => 1 << 21, "Rect" => rect(300.0, 400.0, 450.0, 470.0),
            "Opt" => vec![s("Rust"), s("Go"), s("Python"), s("C++")],
        },
    );

    // Hierarchical field: applicant.email
    let applicant_id = doc.new_object_id();
    let email_id = widget(
        &mut doc,
        dictionary! {
            "FT" => "Tx", "T" => s("email"), "Parent" => applicant_id, "Rect" => rect(300.0, 360.0, 520.0, 380.0),
        },
    );
    doc.objects.insert(
        applicant_id,
        Object::Dictionary(dictionary! { "T" => s("applicant"), "Kids" => vec![email_id.into()] }),
    );

    let annots: Vec<Object> = [
        name_id, address_id, zip_id, agree_id, red, blue, country_id, langs_id, email_id,
    ]
    .iter()
    .map(|id| (*id).into())
    .collect();

    doc.objects.insert(
        page_id,
        Object::Dictionary(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content_id, "Annots" => annots,
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font_id },
                "XObject" => dictionary! { "Im1" => image_id, "Fm1" => footer_id },
            },
        }),
    );
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => vec![page_id.into()], "Count" => 1, "MediaBox" => rect(0.0, 0.0, 612.0, 792.0),
        }),
    );
    let fields: Vec<Object> = [
        name_id,
        address_id,
        zip_id,
        agree_id,
        color_id,
        country_id,
        langs_id,
        applicant_id,
    ]
    .iter()
    .map(|id| (*id).into())
    .collect();
    let acroform = doc.add_object(dictionary! {
        "Fields" => fields,
        "DA" => s("/Helv 0 Tf 0 g"),
        "DR" => dictionary! { "Font" => dictionary! { "Helv" => font_id } },
    });
    let catalog = doc.add_object(
        dictionary! { "Type" => "Catalog", "Pages" => pages_id, "AcroForm" => acroform },
    );
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

/// A plain multi-page PDF; page N shows "Page N".
pub fn numbered_pages_pdf(n: u32) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(
        dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
    );
    let mut kids = Vec::new();
    for i in 1..=n {
        let content = doc.add_object(Stream::new(
            dictionary! {},
            format!("BT /F1 24 Tf 72 700 Td (Page {i}) Tj ET").into_bytes(),
        ));
        let page = doc.add_object(
            dictionary! { "Type" => "Page", "Parent" => pages_id, "Contents" => content },
        );
        kids.push(Object::from(page));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => kids, "Count" => n,
            "MediaBox" => rect(0.0, 0.0, 612.0, 792.0),
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
        }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    out
}

pub fn open(bytes: &[u8]) -> PdfDocument {
    PdfDocument::from_bytes(bytes).expect("parse test PDF")
}

/// Round-trip through bytes, as a reader would see the saved file.
pub fn reload(doc: &mut PdfDocument) -> PdfDocument {
    let bytes = doc.to_bytes().unwrap();
    PdfDocument::from_bytes(&bytes).unwrap()
}

/// Every stream in the saved file, decompressed and concatenated, plus the raw file.
pub fn all_decoded_bytes(bytes: &[u8]) -> Vec<u8> {
    let doc = Document::load_mem(bytes).unwrap();
    let mut out = bytes.to_vec();
    for obj in doc.objects.values() {
        if let Object::Stream(s) = obj {
            out.extend(
                s.decompressed_content()
                    .unwrap_or_else(|_| s.content.clone()),
            );
        }
    }
    out
}

pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}
