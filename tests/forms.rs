mod common;

use common::{contains, open, reload, sample_form_pdf};
use pdf_forge::{Error, FieldKind, FieldValue};

#[test]
fn lists_all_fields_with_kinds_and_options() {
    let doc = open(&sample_form_pdf());
    assert!(doc.has_form());
    let fields = doc.fields().unwrap();
    let kinds: Vec<(&str, FieldKind)> = fields.iter().map(|f| (f.name.as_str(), f.kind)).collect();
    assert_eq!(
        kinds,
        vec![
            ("name", FieldKind::Text),
            ("address", FieldKind::Text),
            ("zip", FieldKind::Text),
            ("agree", FieldKind::Checkbox),
            ("color", FieldKind::Radio),
            ("country", FieldKind::ComboBox),
            ("langs", FieldKind::ListBox),
            ("applicant.email", FieldKind::Text),
        ]
    );
    let color = doc.field("color").unwrap();
    assert_eq!(color.options, vec!["red", "blue"]);
    assert_eq!(color.widgets.len(), 2);
    assert_eq!(color.widgets[0].0, 1);
    let country = doc.field("country").unwrap();
    assert_eq!(country.options, vec!["US", "GB", "IN"]);
    assert_eq!(country.option_labels[2], "India");
    assert_eq!(doc.field("zip").unwrap().max_len, Some(5));
    assert_eq!(
        doc.field("agree").unwrap().value,
        Some(FieldValue::Bool(false))
    );
}

#[test]
fn fills_every_field_type_and_persists() {
    let mut doc = open(&sample_form_pdf());
    doc.fill_form([
        ("name", FieldValue::from("Jane Doe")),
        ("address", "1 Long Street\nSpringfield, Some State".into()),
        ("zip", "12345".into()),
        ("agree", true.into()),
        ("color", "blue".into()),
        ("country", "India".into()), // by label
        ("langs", vec!["Rust", "Go"].into()),
        ("applicant.email", "jane@example.com".into()),
    ])
    .unwrap();

    let doc = reload(&mut doc);
    let get = |n: &str| doc.field(n).unwrap().value;
    assert_eq!(get("name"), Some(FieldValue::Text("Jane Doe".into())));
    assert_eq!(
        get("address"),
        Some(FieldValue::Text(
            "1 Long Street\nSpringfield, Some State".into()
        ))
    );
    assert_eq!(get("agree"), Some(FieldValue::Bool(true)));
    assert_eq!(get("color"), Some(FieldValue::Text("blue".into())));
    assert_eq!(get("country"), Some(FieldValue::Text("IN".into())));
    assert_eq!(
        get("langs"),
        Some(FieldValue::Many(vec!["Rust".into(), "Go".into()]))
    );
    assert_eq!(
        get("applicant.email"),
        Some(FieldValue::Text("jane@example.com".into()))
    );

    // Radio kids: only the chosen one is on.
    let mut states: Vec<Vec<u8>> = doc
        .as_lopdf()
        .objects
        .values()
        .filter_map(|o| o.as_dict().ok())
        .filter(|d| d.has(b"Parent") && d.has(b"AS"))
        .map(|d| d.get(b"AS").unwrap().as_name().unwrap().to_vec())
        .collect();
    states.sort();
    assert_eq!(states, vec![b"Off".to_vec(), b"blue".to_vec()]);
}

#[test]
fn generates_appearance_streams() {
    let mut doc = open(&sample_form_pdf());
    doc.set_field("name", "Jane Doe").unwrap();
    let bytes = doc.to_bytes().unwrap();
    // "Jane Doe" in WinAnsi hex inside the appearance stream.
    let all = common::all_decoded_bytes(&bytes);
    assert!(contains(&all, b"<4A616E6520446F65> Tj"));
    assert!(contains(&all, b"/Tx BMC"));
}

#[test]
fn reports_errors() {
    let mut doc = open(&sample_form_pdf());
    assert!(matches!(
        doc.set_field("nope", "x"),
        Err(Error::FieldNotFound(_))
    ));
    assert!(matches!(
        doc.set_field("zip", "123456"),
        Err(Error::InvalidValue { .. })
    ));
    assert!(matches!(
        doc.set_field("country", "France"),
        Err(Error::InvalidValue { .. })
    ));
    assert!(matches!(
        doc.set_field("color", "green"),
        Err(Error::InvalidValue { .. })
    ));
    assert!(matches!(
        doc.set_field("name", true),
        Err(Error::InvalidValue { .. })
    ));
}

#[test]
fn checkbox_accepts_text_aliases_and_clears() {
    let mut doc = open(&sample_form_pdf());
    doc.set_field("agree", "yes").unwrap();
    assert_eq!(
        doc.field("agree").unwrap().value,
        Some(FieldValue::Bool(true))
    );
    doc.set_field("agree", false).unwrap();
    assert_eq!(
        doc.field("agree").unwrap().value,
        Some(FieldValue::Bool(false))
    );
    doc.set_field("color", "red").unwrap();
    doc.set_field("color", false).unwrap();
    assert_eq!(doc.field("color").unwrap().value, None);
}

#[test]
fn non_latin_text_requests_viewer_appearances() {
    let mut doc = open(&sample_form_pdf());
    doc.set_field("name", "日本語").unwrap();
    let doc = reload(&mut doc);
    assert_eq!(
        doc.field("name").unwrap().value,
        Some(FieldValue::Text("日本語".into()))
    );
    let bytes = {
        let mut d = doc.clone();
        d.to_bytes().unwrap()
    };
    assert!(contains(&bytes, b"/NeedAppearances true"));
}

#[test]
fn flatten_turns_fields_into_page_content() {
    let mut doc = open(&sample_form_pdf());
    doc.fill_form([
        ("name", FieldValue::from("Jane Doe")),
        ("agree", true.into()),
        ("country", "GB".into()),
    ])
    .unwrap();
    doc.flatten_form().unwrap();
    let doc = reload(&mut doc);
    assert!(!doc.has_form());
    assert!(doc.fields().unwrap().is_empty());
    let text = doc.page_text(1).unwrap();
    assert!(text.contains("Jane Doe"), "{text}");
    assert!(text.contains("United Kingdom"), "{text}");
    assert!(
        text.contains("Name: John Smith"),
        "original content kept: {text}"
    );
    // No widget annotations left.
    let page = doc.as_lopdf().get_pages()[&1];
    assert!(
        doc.as_lopdf()
            .get_dictionary(page)
            .unwrap()
            .get(b"Annots")
            .is_err()
    );
}

#[test]
fn flatten_selected_fields_only() {
    let mut doc = open(&sample_form_pdf());
    doc.set_field("name", "Jane Doe").unwrap();
    doc.flatten_fields(&["name"]).unwrap();
    let doc = reload(&mut doc);
    let names: Vec<String> = doc.fields().unwrap().into_iter().map(|f| f.name).collect();
    assert!(!names.contains(&"name".to_string()));
    assert!(names.contains(&"address".to_string()));
    assert!(doc.page_text(1).unwrap().contains("Jane Doe"));
}
