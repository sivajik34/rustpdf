//! Permanently redact every occurrence of one or more strings.
//!
//! cargo run --example redact -- input.pdf output.pdf "123-45-6789" "Jane Doe"

use pdf_forge::{PdfDocument, RedactionOptions, SearchOptions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        return Err("usage: redact <input.pdf> <output.pdf> <text> [text ...]".into());
    }
    let mut doc = PdfDocument::open(&args[0])?;
    let search = SearchOptions::default().case_insensitive();
    for needle in &args[2..] {
        let report = doc.redact_text(needle, &search, &RedactionOptions::default())?;
        println!("{needle:?}: {report:?}");
    }
    // Titles and keywords may repeat redacted information.
    doc.remove_metadata()?;
    doc.save(&args[1])?;
    println!("wrote {}", args[1]);
    Ok(())
}
