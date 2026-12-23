//! Add a watermark and page numbers.
//!
//! cargo run --example stamp -- input.pdf output.pdf "DRAFT"

use rustpdf::{PdfDocument, StampPosition, TextStamp};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, output, text] = args.as_slice() else {
        return Err("usage: stamp <input.pdf> <output.pdf> <watermark text>".into());
    };
    let mut doc = PdfDocument::open(input)?;
    doc.stamp_all_pages(&TextStamp::watermark(text))?;
    doc.stamp_all_pages(&TextStamp::new(
        "Page {page} of {pages}",
        StampPosition::BottomCenter,
    ))?;
    doc.save(output)?;
    println!("wrote {output}");
    Ok(())
}
