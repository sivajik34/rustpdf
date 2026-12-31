#![cfg(feature = "rsa-signer")]

mod common;

use std::process::Command;

use common::{open, sample_form_pdf};
use rustpdf::sign::{
    CertificationLevel, RsaSigner, SignOptions, SignatureAppearance, sign_pdf, verify_signatures,
};
use rustpdf::{FieldKind, Rect};

fn signer() -> RsaSigner {
    RsaSigner::from_pem(
        include_str!("fixtures/test-key.pem"),
        include_str!("fixtures/test-cert.pem"),
    )
    .unwrap()
}

#[test]
fn signs_and_verifies() {
    let pdf = sample_form_pdf();
    let signed = sign_pdf(
        &pdf,
        &signer(),
        &SignOptions {
            reason: Some("Approval".into()),
            location: Some("Remote".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        signed.starts_with(&pdf),
        "incremental update keeps original bytes"
    );

    let sigs = verify_signatures(&signed).unwrap();
    assert_eq!(sigs.len(), 1);
    let s = &sigs[0];
    assert_eq!(s.field_name, "Signature1");
    assert!(s.digest_valid, "{s:?}");
    assert_eq!(s.signature_valid, Some(true));
    assert!(s.covers_whole_document);
    assert!(s.is_intact());
    assert_eq!(s.sub_filter.as_deref(), Some("ETSI.CAdES.detached"));
    assert_eq!(s.reason.as_deref(), Some("Approval"));
    assert!(
        s.signer
            .as_deref()
            .unwrap()
            .contains("CN=pdf-forge Test Signer")
    );

    // The signed file is still a valid, fillable document.
    let doc = open(&signed);
    assert!(
        doc.fields()
            .unwrap()
            .iter()
            .any(|f| f.kind == FieldKind::Signature && f.name == "Signature1")
    );
    assert_eq!(doc.fields().unwrap().len(), 9);
}

#[test]
fn detects_tampering() {
    let signed = sign_pdf(&sample_form_pdf(), &signer(), &SignOptions::default()).unwrap();
    let mut tampered = signed.clone();
    let pos = tampered
        .windows(10)
        .position(|w| w == b"John Smith")
        .unwrap();
    tampered[pos] = b'X';
    let s = &verify_signatures(&tampered).unwrap()[0];
    assert!(!s.digest_valid);
    assert!(!s.is_intact());
}

/// The signature is padded with zeros, which no digest covers. Replacing them
/// with other entries must not go unnoticed.
#[test]
fn detects_content_hidden_next_to_the_signature() {
    let mut signed = sign_pdf(&sample_form_pdf(), &signer(), &SignOptions::default()).unwrap();
    let padding = [b'0'; 200];
    let end = 1
        + signed
            .windows(201)
            .rposition(|w| w[..200] == padding && w[200] == b'>')
            .unwrap()
        + 200;
    let hidden = format!("{:<201}", "> /Location (Forged)");
    signed[end - 201..end].copy_from_slice(hidden.as_bytes());

    let s = &verify_signatures(&signed).unwrap()[0];
    assert_eq!(s.location.as_deref(), Some("Forged"));
    assert!(s.digest_valid);
    assert!(!s.covers_whole_document);
}

#[test]
fn multiple_signatures_stay_valid() {
    let once = sign_pdf(&sample_form_pdf(), &signer(), &SignOptions::default()).unwrap();
    let twice = sign_pdf(
        &once,
        &signer(),
        &SignOptions {
            field_name: Some("Counter-signature".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let sigs = verify_signatures(&twice).unwrap();
    assert_eq!(sigs.len(), 2);
    assert!(sigs.iter().all(|s| s.is_intact()), "{sigs:?}");
    let first = sigs.iter().find(|s| s.field_name == "Signature1").unwrap();
    let second = sigs
        .iter()
        .find(|s| s.field_name == "Counter-signature")
        .unwrap();
    assert!(!first.covers_whole_document);
    assert!(second.covers_whole_document);
}

#[test]
fn visible_certification_signature() {
    let mut doc = open(&sample_form_pdf());
    doc.set_field("name", "Jane Doe").unwrap();
    doc.flatten_form().unwrap();
    let signed = doc
        .save_signed(
            &signer(),
            &SignOptions {
                appearance: Some(SignatureAppearance {
                    page: 1,
                    rect: Rect::from_xywh(350.0, 50.0, 200.0, 50.0),
                    lines: None,
                }),
                certify: Some(CertificationLevel::FormFilling),
                reason: Some("Author".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(verify_signatures(&signed).unwrap()[0].is_intact());
    assert!(common::contains(&signed, b"/DocMDP"));
    assert!(
        common::contains(&signed, b"/TransformMethod /DocMDP")
            || common::contains(&signed, b"/TransformMethod/DocMDP")
    );
    // Certification must be first.
    let err = sign_pdf(
        &signed,
        &signer(),
        &SignOptions {
            certify: Some(CertificationLevel::NoChanges),
            ..Default::default()
        },
    );
    assert!(err.is_err());
}

#[test]
fn reserved_size_too_small_is_reported() {
    let err = sign_pdf(
        &sample_form_pdf(),
        &signer(),
        &SignOptions {
            reserved_size: Some(100),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("reserved"), "{err}");
}

#[test]
fn timestamp_authority_is_called_with_a_valid_request() {
    use std::cell::RefCell;
    let seen = RefCell::new(Vec::new());
    let tsa = |req: &[u8]| -> rustpdf::Result<Vec<u8>> {
        seen.borrow_mut().push(req.to_vec());
        // A rejection response: PKIStatusInfo { status 2 (rejection) }.
        Ok(vec![0x30, 0x05, 0x30, 0x03, 0x02, 0x01, 0x02])
    };
    let err = sign_pdf(
        &sample_form_pdf(),
        &signer(),
        &SignOptions {
            timestamp_authority: Some(&tsa),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("refused"), "{err}");
    let req = &seen.borrow()[0];
    assert_eq!(req[0], 0x30);
    // Contains the SHA-256 OID.
    assert!(common::contains(
        req,
        &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01]
    ));
}

/// Cross-check with OpenSSL when it is installed: an independent CMS implementation
/// must accept the signature over the ByteRange.
#[test]
fn openssl_accepts_signature() {
    if Command::new("openssl").arg("version").output().is_err() {
        eprintln!("openssl not found; skipping");
        return;
    }
    let signed = sign_pdf(&sample_form_pdf(), &signer(), &SignOptions::default()).unwrap();
    let br = &verify_signatures(&signed).unwrap()[0].byte_range;
    let doc = lopdf::Document::load_mem(&signed).unwrap();
    let cms = doc
        .objects
        .values()
        .filter_map(|o| o.as_dict().ok())
        .find(|d| {
            d.get(b"Type")
                .and_then(|t| t.as_name())
                .map(|n| n == b"Sig")
                .unwrap_or(false)
        })
        .and_then(|d| d.get(b"Contents").ok())
        .and_then(|c| c.as_str().ok())
        .unwrap()
        .to_vec();
    let (der_obj, _) = (cms.as_slice(), ());
    // Trim the zero padding using the DER length.
    let len = match der_obj[1] {
        0x82 => 4 + ((der_obj[2] as usize) << 8 | der_obj[3] as usize),
        0x83 => {
            5 + ((der_obj[2] as usize) << 16 | (der_obj[3] as usize) << 8 | der_obj[4] as usize)
        }
        n => 2 + n as usize,
    };
    let dir = std::env::temp_dir().join(format!("rustpdf-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sig_path = dir.join("sig.der");
    let data_path = dir.join("data.bin");
    std::fs::write(&sig_path, &der_obj[..len]).unwrap();
    let mut data = signed[..br[1]].to_vec();
    data.extend_from_slice(&signed[br[2]..br[2] + br[3]]);
    std::fs::write(&data_path, data).unwrap();
    let out = Command::new("openssl")
        .args([
            "cms",
            "-verify",
            "-binary",
            "-inform",
            "DER",
            "-noverify",
            "-purpose",
            "any",
        ])
        .arg("-in")
        .arg(&sig_path)
        .arg("-content")
        .arg(&data_path)
        .arg("-out")
        .arg(dir.join("out.bin"))
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stderr.contains("Verification successful"),
        "openssl: {stderr}"
    );
}
