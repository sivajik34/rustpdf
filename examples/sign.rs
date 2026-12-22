//! Sign a PDF with a PEM key and certificate chain, then verify it.
//!
//! cargo run --example sign -- input.pdf output.pdf key.pem chain.pem ["Reason"]
//!
//! For a quick try, use the test-only credentials:
//! cargo run --example sign -- in.pdf out.pdf tests/fixtures/test-key.pem tests/fixtures/test-cert.pem

use pdf_forge::Rect;
use pdf_forge::sign::{RsaSigner, SignOptions, SignatureAppearance, sign_pdf, verify_signatures};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 4 {
        return Err("usage: sign <input.pdf> <output.pdf> <key.pem> <chain.pem> [reason]".into());
    }
    let signer = RsaSigner::from_pem(
        &std::fs::read_to_string(&args[2])?,
        &std::fs::read_to_string(&args[3])?,
    )?;
    let input = std::fs::read(&args[0])?;
    let signed = sign_pdf(
        &input,
        &signer,
        &SignOptions {
            reason: args.get(4).cloned(),
            appearance: Some(SignatureAppearance {
                page: 1,
                rect: Rect::from_xywh(36.0, 36.0, 220.0, 54.0),
                lines: None,
            }),
            ..Default::default()
        },
    )?;
    std::fs::write(&args[1], &signed)?;
    for s in verify_signatures(&signed)? {
        println!(
            "{}: intact={} signer={:?}",
            s.field_name,
            s.is_intact(),
            s.signer
        );
    }
    Ok(())
}
