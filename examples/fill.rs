//! Fill form fields, optionally flatten.
//!
//! cargo run --example fill -- input.pdf output.pdf name="Jane Doe" agree=true country=GB [--flatten]

use pdf_forge::{FieldKind, FieldValue, PdfDocument};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        return Err("usage: fill <input.pdf> <output.pdf> [field=value ...] [--flatten]".into());
    }
    let mut doc = PdfDocument::open(&args[0])?;
    let fields = doc.fields()?;

    for pair in args[2..].iter().filter(|a| !a.starts_with("--")) {
        let (name, value) = pair
            .split_once('=')
            .ok_or_else(|| format!("expected field=value, got `{pair}`"))?;
        let kind = fields.iter().find(|f| f.name == name).map(|f| f.kind);
        let value = match (kind, value) {
            (Some(FieldKind::Checkbox), "true") => FieldValue::Bool(true),
            (Some(FieldKind::Checkbox), "false") => FieldValue::Bool(false),
            (Some(FieldKind::ListBox), v) if v.contains(',') => {
                FieldValue::Many(v.split(',').map(String::from).collect())
            }
            (_, v) => FieldValue::Text(v.to_string()),
        };
        doc.set_field(name, value)?;
    }
    if args.iter().any(|a| a == "--flatten") {
        doc.flatten_form()?;
    }
    doc.save(&args[1])?;
    println!("wrote {}", args[1]);
    Ok(())
}
