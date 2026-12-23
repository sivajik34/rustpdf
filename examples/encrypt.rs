//! Protect a PDF with a password, allowing readers to print but not to edit or copy.
//!
//! The password is read from the environment, so it does not end up in the shell history:
//! PDF_PASSWORD=... cargo run --example encrypt -- input.pdf output.pdf

use rustpdf::{EncryptOptions, PdfDocument, Permissions};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, output] = args.as_slice() else {
        return Err("usage: PDF_PASSWORD=... encrypt <input.pdf> <output.pdf>".into());
    };
    let password = std::env::var("PDF_PASSWORD").map_err(|_| "set PDF_PASSWORD")?;
    let opts = EncryptOptions::new(password)
        .permissions(Permissions::PRINTABLE | Permissions::PRINTABLE_IN_HIGH_QUALITY);
    PdfDocument::open(input)?.save_encrypted(output, &opts)?;
    println!("wrote {output}");
    Ok(())
}
