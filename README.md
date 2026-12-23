# rustpdf

**Fill forms, flatten them, redact for real, merge/split and stamp pages, encrypt, and apply PAdES digital signatures to existing PDFs, all in pure Rust.**

Rust already has a solid low-level PDF object library ([`lopdf`](https://crates.io/crates/lopdf)) and good PDF *generators* (`typst`, `printpdf`). The everyday business tasks that *modify* PDFs still push teams to call out to Python, Go or C++ tools (qpdf, pdfium, iText). These include filling in a tax form, removing personal data before sharing, merging a contract pack, and signing it. `rustpdf` handles those tasks with an ergonomic API on top of `lopdf`.

- 🦀 Pure Rust, `#![forbid(unsafe_code)]`, no C libraries, no subprocesses
- 📝 **AcroForms**: list fields, fill text, checkboxes, radio groups, combo and list boxes, with appearance streams generated so values render in every viewer
- 🧱 **Flattening**: bake field appearances into the page content and remove the fields
- ⬛ **True redaction**: glyphs, images and annotations are *removed* from the file, not just covered
- 🔎 **Text search and extraction** with glyph-level positions
- 📚 **Merge, split, extract, reorder, delete, rotate** pages, with form fields carried along
- 🔖 **Bookmarks and metadata**: read, replace, and keep bookmarks when merging and splitting
- 💧 **Stamps**: watermarks, headers, footers and page numbers
- 🔒 **Encryption**: password-protect output with AES-256 and set permissions
- ✍️ **PAdES signatures** (`ETSI.CAdES.detached`): baseline B-B, B-T with your timestamp authority, visible or invisible, certification (DocMDP), multiple signatures via incremental updates
- ✅ **Signature integrity checks**, cross-tested against OpenSSL's CMS implementation

```toml
[dependencies]
rustpdf = "0.2"
```

## Quick tour

```rust
use rustpdf::{FieldValue, PdfDocument, RedactionOptions, SearchOptions};
use rustpdf::sign::{RsaSigner, SignOptions};

let mut doc = PdfDocument::open("application.pdf")?;

// 1. Fill the form
doc.fill_form([
    ("applicant.name", FieldValue::from("Jane Doe")),
    ("consent", true.into()),
    ("country", "GB".into()),             // export value or label
    ("languages", vec!["Rust", "Go"].into()),
])?;

// 2. Flatten it, so nobody can edit the values
doc.flatten_form()?;

// 3. Permanently redact personal data
doc.redact_text("123-45-6789", &SearchOptions::default(), &RedactionOptions::default())?;
doc.remove_metadata()?;

// 4. Sign it
let signer = RsaSigner::from_pem(&std::fs::read_to_string("key.pem")?,
                                 &std::fs::read_to_string("chain.pem")?)?;
let signed = doc.save_signed(&signer, &SignOptions {
    reason: Some("Application approved".into()),
    ..Default::default()
})?;
std::fs::write("application-final.pdf", signed)?;
```

## Forms

```rust
for field in doc.fields()? {
    println!("{} {:?} = {:?} (options: {:?})", field.name, field.kind, field.value, field.options);
}
doc.set_field("zip", "12345")?;
doc.flatten_fields(&["zip"])?;          // or flatten_form() for all fields
```

| Field kind | Accepted values |
|---|---|
| Text | any text. `MaxLen`, multi-line, comb and password fields are laid out accordingly |
| Checkbox | `true` / `false`, an "on" state name, `"Off"` |
| Radio group | the state name or `/Opt` export value of an option, or `false` to clear |
| Combo box | an option's export value or label; any text if the box is editable |
| List box | one option, or `vec![...]` for multi-select |

Appearance streams use the field's `/DA` font when it is a simple font, falling back to Helvetica (WinAnsi). If a value contains characters outside WinAnsi, the value is still stored correctly and `NeedAppearances` is set so viewers rebuild the appearance. Embedding a font for full Unicode appearances is on the roadmap.

Filling a field removes XFA data, if present, so XFA-aware viewers don't show stale values.

## Redaction

```rust
use rustpdf::{Rect, Redaction, RedactionOptions};

// by area (PDF user space: points, origin bottom-left)
doc.redact(&[Redaction::new(1, Rect::from_xywh(72.0, 690.0, 200.0, 16.0))], &RedactionOptions::default())?;

// by text, or review matches first
let matches = doc.find_text("Jane Doe", &SearchOptions::default().case_insensitive())?;
let report = doc.redact_matches(&matches, &RedactionOptions { fill: Some([0.0, 0.0, 0.0]), ..Default::default() })?;
println!("{report:?}"); // glyphs_removed, images_removed, images_redacted, annotations_removed, fields_removed
```

What redaction does:

- **Text**: each glyph whose box falls inside an area is deleted from its `Tj`/`TJ`/`'`/`"` operator. The surviving glyphs keep their exact positions, so layout does not shift.
- **Form XObjects**: their text is redacted recursively, on a private copy, so other pages sharing the XObject are not touched.
- **Images**: the pixels inside an area are blanked, in the image and in its masks. This works for uncompressed, Flate, LZW and run-length images. Images in other formats (JPEG, JPEG 2000, CCITT, JBIG2) and inline images are removed whole. Set `remove_whole_images: true` to always remove the whole image.
- **Annotations**: annotations that overlap an area are removed. That includes form widgets, together with their field values and popups.
- **Leftover objects**: replaced objects are pruned, and saving always rewrites the whole file. Earlier incremental revisions holding the original content are not carried over.
- **Cover box**: an opaque box (configurable, or none) is painted over each area.

Call `remove_metadata()` as well if titles or keywords could repeat redacted text. Bookmarks (see `bookmarks()` and `set_bookmarks()`), embedded files and vector paths are not modified, so review those for sensitive content separately.

## Pages

```rust
let merged = PdfDocument::merge([PdfDocument::open("a.pdf")?, PdfDocument::open("b.pdf")?])?;
let first_two = merged.extract_pages(&[1, 2])?;
let chunks = merged.split_every(10)?;
let parts = merged.split(&[1..=3, 4..=8])?;
let mut doc = merged;
doc.delete_pages(&[5])?;
doc.reorder_pages(&[3, 1, 2, 4])?;
doc.rotate_pages(&[1], 90)?;
```

Merging carries form fields along. Top-level fields whose names collide are renamed (`name` → `name_2`) so they keep independent values. Bookmarks of appended documents are added after the existing ones. Removing a page also removes its bookmarks and the fields whose widgets were on it, and links to removed pages become null.

## Stamps, bookmarks and metadata

```rust
use rustpdf::{Bookmark, Metadata, StampPosition, TextStamp};

doc.stamp_all_pages(&TextStamp::watermark("DRAFT"))?;
doc.stamp_all_pages(&TextStamp::new("Page {page} of {pages}", StampPosition::BottomCenter))?;

let mut bookmarks = doc.bookmarks();
bookmarks.push(Bookmark::new("Appendix", 7).child(Bookmark::new("Price list", 8)));
doc.set_bookmarks(&bookmarks)?;

doc.set_metadata(&Metadata { title: Some("Contract pack".into()), ..doc.metadata() })?;
```

Stamps are placed relative to the page as displayed, so they also land correctly on rotated and cropped pages. They use Helvetica and accept Western European (WinAnsi) characters only; other text is rejected with an error.

## Encryption

```rust
use rustpdf::{EncryptOptions, Permissions};

doc.save_encrypted("protected.pdf", &EncryptOptions::new(user_password)
    .owner_password(owner_password)
    .permissions(Permissions::PRINTABLE))?;
let doc = PdfDocument::open_with_password("protected.pdf", user_password)?;
```

Files are encrypted with AES-256 (PDF 2.0, security handler revision 6). Permissions are a request that viewers follow voluntarily: anyone who can open the file can technically get around them. Encrypted files cannot be signed yet.

## Signatures

```rust
use rustpdf::Rect;
use rustpdf::sign::{CertificationLevel, SignOptions, SignatureAppearance, sign_pdf, verify_signatures};

let signed = sign_pdf(&pdf_bytes, &signer, &SignOptions {
    reason: Some("Contract approval".into()),
    location: Some("London".into()),
    appearance: Some(SignatureAppearance { page: 1, rect: Rect::from_xywh(350.0, 50.0, 200.0, 50.0), lines: None }),
    certify: Some(CertificationLevel::FormFilling),   // optional author signature
    ..Default::default()
})?;

for sig in verify_signatures(&signed)? {
    println!("{}: intact={} signer={:?}", sig.field_name, sig.is_intact(), sig.signer);
}
```

- **Signature format**: signatures are appended as an incremental update, so existing signatures stay valid and documents can be counter-signed. The CMS is detached (`ETSI.CAdES.detached`), with SHA-256 and the `signing-certificate-v2` attribute, following the PAdES baseline structure.
- **Bring your own key**: implement the `Signer` trait to use an HSM, a cloud KMS (AWS KMS, Azure Key Vault, GCP KMS) or a smart card. The built-in `RsaSigner` (feature `rsa-signer`, on by default) loads PKCS#8/PKCS#1 PEM or DER keys.
- **Timestamps (B-T)**: pass any `TimestampAuthority`, including a closure. The crate builds the RFC 3161 request and parses the response, and you send the HTTP request with your own client. `rustpdf` has no network dependency.
- **Verification scope**: `verify_signatures` checks **integrity**: the byte range digest, the CMS signature against the embedded certificate, and whether the signature covers the whole file. It does **not** decide **trust**: certificate chains, revocation and trust lists are out of scope. Use a dedicated validator (e.g. the EU DSS) for that.

> Note: whether a signature meets a legal or regulatory standard (eIDAS, ESIGN, ...) depends on your certificates, processes and jurisdiction, not only on the file format. Check with qualified specialists before relying on it for compliance.

## Examples

```sh
cargo run --example sample  -- form.pdf          # writes a demo form to try the others on
cargo run --example inspect -- form.pdf
cargo run --example fill    -- form.pdf out.pdf name="Jane Doe" agree=true --flatten
cargo run --example redact  -- in.pdf out.pdf "123-45-6789"
cargo run --example merge   -- out.pdf a.pdf b.pdf
cargo run --example stamp   -- in.pdf out.pdf "DRAFT"
PDF_PASSWORD=... cargo run --example encrypt -- in.pdf out.pdf
cargo run --example sign    -- in.pdf out.pdf tests/fixtures/test-key.pem tests/fixtures/test-cert.pem
```

The key and certificate in `tests/fixtures` are **for tests only**. They are public, so never use them for real signatures.

## Escape hatch

`PdfDocument` wraps `lopdf::Document`. Use `as_lopdf()`, `as_lopdf_mut()` or `into_lopdf()` for anything not covered here, and `PdfDocument::from_lopdf()` to come back.

## Limitations and roadmap

`rustpdf` is young. Known gaps:

- **Fonts**: font metrics are approximate for non-embedded standard fonts other than Helvetica/Courier, which affects redaction box precision for Times or Symbol text. Simple-font `/Differences` glyph names are mapped for common Latin glyphs only.
- **CID fonts**: CID-keyed fonts are assumed to use 2-byte codes (true for `Identity-H` and most CJK CMaps), and text search needs a `ToUnicode` map.
- **Encryption**: encrypted documents must be opened with a password (`open_with_password`). Output can be encrypted or signed, but not both.
- **Partial image redaction**: JPEG, JPEG 2000, CCITT, JBIG2 and inline images touching a redaction area are removed whole.
- **Algorithms**: the built-in signer is RSA only. ECDSA works through a custom `Signer`. Verification checks RSA signatures.
- **Roadmap**: embedded-font appearances for full Unicode, PAdES B-LT/B-LTA (DSS dictionary with OCSP/CRL), PKCS#12 loading, partial redaction of JPEG images, signing encrypted files.

Contributions are welcome. Please run `cargo fmt`, `cargo clippy --all-targets` and `cargo test` before opening a PR.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
