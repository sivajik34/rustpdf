//! Write a demo PDF (text, an image and a form with every field type) to try the other examples on.
//!
//! cargo run --example sample -- form.pdf

#[path = "../tests/common/mod.rs"]
mod common;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "sample-form.pdf".into());
    std::fs::write(&path, common::sample_form_pdf())?;
    println!("wrote {path}");
    Ok(())
}
