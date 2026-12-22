//! Merge PDFs, or extract a page range.
//!
//! cargo run --example merge -- output.pdf a.pdf b.pdf c.pdf
//! cargo run --example merge -- output.pdf input.pdf --pages 2-4

use pdf_forge::PdfDocument;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        return Err("usage: merge <output.pdf> <input.pdf>... [--pages A-B]".into());
    }
    let pages = args
        .iter()
        .position(|a| a == "--pages")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let inputs: Vec<&String> = args[1..].iter().take_while(|a| *a != "--pages").collect();
    let docs = inputs
        .iter()
        .map(PdfDocument::open)
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = PdfDocument::merge(docs)?;
    if let Some(range) = pages {
        let (a, b) = range.split_once('-').unwrap_or((&range, &range));
        let list: Vec<u32> = (a.parse::<u32>()?..=b.parse::<u32>()?).collect();
        out = out.extract_pages(&list)?;
    }
    out.save(&args[0])?;
    println!("wrote {} ({} pages)", args[0], out.page_count());
    Ok(())
}
