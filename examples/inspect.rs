//! Print the form fields, text and signatures of a PDF.
//!
//! cargo run --example inspect -- input.pdf

use pdf_forge::PdfDocument;
use pdf_forge::sign::verify_signatures;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: inspect <input.pdf>")?;
    let bytes = std::fs::read(&path)?;
    let doc = PdfDocument::from_bytes(&bytes)?;

    println!("{path}: {} page(s)", doc.page_count());
    println!("\nForm fields:");
    for f in doc.fields()? {
        println!(
            "  {:<40} {:<10?} value={:?} options={:?}",
            f.name, f.kind, f.value, f.options
        );
    }

    println!("\nSignatures:");
    for s in verify_signatures(&bytes)? {
        println!(
            "  {}: signer={:?} intact={} whole-document={} timestamp={}",
            s.field_name,
            s.signer,
            s.is_intact(),
            s.covers_whole_document,
            s.has_timestamp
        );
    }

    println!("\nText of page 1:\n{}", doc.page_text(1)?);
    Ok(())
}
