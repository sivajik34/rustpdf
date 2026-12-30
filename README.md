# rustpdf

[![crates.io](https://img.shields.io/crates/v/rustpdf.svg)](https://crates.io/crates/rustpdf)
[![docs.rs](https://img.shields.io/docsrs/rustpdf)](https://docs.rs/rustpdf)
[![CI](https://github.com/sivajik34/rustpdf/actions/workflows/ci.yml/badge.svg)](https://github.com/sivajik34/rustpdf/actions/workflows/ci.yml)

**Redact PDFs so that the data is really gone. Also fill, sign, merge and edit them. In pure Rust, as a library and a command-line tool.**

![Left: a black box drawn over a number, which copy and paste still reveals. Right: the same page redacted with rustpdf, where the number is gone.](docs/redaction.png)

A black box drawn over text hides nothing: the text is still in the file, one copy and paste away. `rustpdf` removes it, together with the copies that PDFs keep elsewhere: in shared page elements, in image pixels, in the text for screen readers and in old revisions of the file.

## Try it

Download the program for Windows, macOS or Linux from the [releases page](https://github.com/sivajik34/rustpdf/releases) and unpack it; it needs nothing else. The programs are not signed, so Windows and macOS may ask you to confirm that you want to run them. Or, with a [Rust toolchain](https://rustup.rs), run `cargo install rustpdf`.

```sh
rustpdf redact record.pdf "123-45-6789" "Jane Example" -o safe.pdf
```

It tells you how many places it found, and warns you about pages with text that software cannot read, so you know where to look yourself.

The same tool does the other everyday jobs:

```sh
rustpdf fill     form.pdf name="Jane Doe" agree=true -o filled.pdf --flatten
rustpdf merge    filled.pdf terms.pdf -o pack.pdf
rustpdf replace  offer.pdf "2025" "2026" -o new.pdf
rustpdf stamp    pack.pdf "Page {page} of {pages}" --at bottom -o numbered.pdf
rustpdf compress scans.pdf --image-dpi 150 -o small.pdf
rustpdf sign     pack.pdf --key key.pem --cert chain.pem -o signed.pdf
RUSTPDF_NEW_PASSWORD=... rustpdf encrypt pack.pdf -o protected.pdf
```

`rustpdf help` lists all commands.

## In your code

```toml
[dependencies]
rustpdf = "0.5"
```

```rust
use rustpdf::{PdfDocument, RedactionOptions, SearchOptions};

let mut doc = PdfDocument::open("record.pdf")?;
let report = doc.redact_text("123-45-6789", &SearchOptions::default(), &RedactionOptions::default())?;
println!("{} glyphs removed", report.glyphs_removed);

// Text that looks normal but cannot be searched: check these pages by eye.
println!("{:?}", doc.pages_with_unreadable_text()?);

doc.remove_metadata()?;
doc.save("safe.pdf")?;
```

| Task | |
|---|---|
| [Redact](#redaction) | text, areas, parts of images, annotations |
| [Fill and flatten forms](#forms) | text, checkboxes, radio groups, lists |
| [Sign and verify](#signatures) | PAdES B-B and B-T, visible or invisible, your own key store |
| [Work with pages](#pages) | merge, split, reorder, rotate, crop |
| [Replace text](#replacing-text) | in place, in the original font where possible |
| [Images, attachments, file size](#images-attachments-and-file-size) | place, extract, attach, compress |
| [Stamps, bookmarks, metadata](#stamps-bookmarks-and-metadata) | watermarks, page numbers |
| [Encrypt](#encryption) | AES-256 |

No C libraries, no subprocesses, no network access, `#![forbid(unsafe_code)]`.

## How it is tested

Besides its own tests, every feature runs over real PDFs from the test suites of other projects, many of them damaged on purpose. In the latest run (December 2026) with 1,048 files:

- 1,004 could be opened. Of the others, 41 need a password and 3 are too damaged. None caused a crash or a hang.
- One word was redacted in each of the 337 files that had a suitable one. PDFium, the engine in Chrome, was then used to look for it. It found the word in 2 results: a page that is damaged on purpose, which `rustpdf` warns about, and a test file filled with runs of the letter "a".
- Of 51,808 words that PDFium reads, `rustpdf` finds 98.9%.

[CI](.github/workflows/ci.yml) repeats this, without the PDFium comparison, on a part of these files. To run it on your own:

```sh
RUSTPDF_CORPUS=path/to/pdfs cargo test --release --test corpus -- --nocapture
```

No tool can promise that a redaction is complete. **Check the result before you share it.** If you find a file that goes wrong, please [open an issue](https://github.com/sivajik34/rustpdf/issues), but do not attach confidential files.

## Is this the right tool?

`rustpdf` changes existing PDFs. For other jobs, these are better choices:

| You want to | Look at |
|---|---|
| create PDFs from scratch | [`typst`](https://crates.io/crates/typst), [`krilla`](https://crates.io/crates/krilla), [`printpdf`](https://crates.io/crates/printpdf) |
| turn pages into images | [`pdfium-render`](https://crates.io/crates/pdfium-render) (C++ library), [`hayro`](https://crates.io/crates/hayro) |
| extract text or Markdown at scale | [`pdf_oxide`](https://crates.io/crates/pdf_oxide), [`oxidize-pdf`](https://crates.io/crates/oxidize-pdf) |
| redact in the browser | [`open-redact-pdf`](https://crates.io/crates/open-redact-pdf) |
| work with raw PDF objects | [`lopdf`](https://crates.io/crates/lopdf), which `rustpdf` is built on |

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
- **Images**: the pixels inside an area are blanked, in the image and in its masks. This works for uncompressed, Flate, LZW, run-length, and gray or RGB JPEG images (JPEGs are re-encoded at quality 92). Images in other formats (CMYK JPEG, JPEG 2000, CCITT, JBIG2) and inline images are removed whole. Set `remove_whole_images: true` to always remove the whole image.
- **Annotations**: annotations that overlap an area are removed. That includes form widgets, together with their field values and popups.
- **Hidden copies**: text copies for screen readers (`/ActualText`, `/Alt`, `/E`) are removed from the changed page.
- **Leftover objects**: replaced objects are pruned, and saving always rewrites the whole file. Earlier incremental revisions holding the original content are not carried over.
- **Cover box**: an opaque box (configurable, or none) is painted over each area.

Search treats straight and curly quotes, hyphens and dashes, and ligatures such as "ﬁ" as equal, and works on rotated text. It cannot find text in pictures (scans) or in fonts that do not say which characters they show; `pages_with_unreadable_text()` lists pages with the latter.

Call `remove_metadata()` as well if titles or keywords could repeat redacted text. Bookmarks (see `bookmarks()` and `set_bookmarks()`), embedded files (see `attachments()` and `remove_attachments()`) and vector paths are not modified, so review those for sensitive content separately.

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

Appearance streams use the field's `/DA` font when it is a simple font, falling back to Helvetica (WinAnsi, i.e. Western European). For other characters, supply a TrueType or OpenType font; only the glyphs used are embedded:

```rust
doc.set_fallback_font(Some(rustpdf::Font::open("NotoSansJP-Regular.ttf")?));
doc.set_field("name", "山田太郎")?;
```

This works for scripts written character by character, such as Greek, Cyrillic, Chinese, Japanese and Korean. Scripts that need shaping or right-to-left layout (Arabic, Hebrew, Devanagari, Thai, ...) are not supported yet. If a value cannot be drawn, it is still stored correctly and `NeedAppearances` is set so viewers draw it, but flattening it returns an error.

Filling a field removes XFA data, if present, so XFA-aware viewers don't show stale values.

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
doc.insert_blank_page(1, 595.0, 842.0)?;                       // A4, in points
doc.set_crop_box(&[2], Rect::new(50.0, 50.0, 545.0, 792.0))?;  // hides the margins, does not remove them
```

Merging carries form fields and attachments along. Top-level fields whose names collide are renamed (`name` → `name_2`) so they keep independent values. Bookmarks of appended documents are added after the existing ones. Removing a page also removes its bookmarks and the fields whose widgets were on it, and links to removed pages become null.

## Replacing text

```rust
let report = doc.replace_text("Old Company Ltd", "New Company Ltd", &SearchOptions::default())?;
println!("{} replaced, {} in a substitute font", report.replaced, report.substituted);
```

The new text keeps the position, size and colour of the old, and its font if that has all needed characters. Many PDFs embed only the characters they use; then Helvetica or the fallback font steps in. PDFs have no paragraphs, so lines are not wrapped again and a much longer text can run into its neighbour. To remove confidential text, use redaction.

## Images, attachments and file size

```rust
use rustpdf::{Attachment, Image, ImageQuality, OptimizeOptions};

let mut doc = PdfDocument::from_images(&[Image::open("scan.jpg")?, Image::open("scan.png")?], 300.0)?;
doc.draw_image(&[1], &Image::open("logo.png")?, Rect::from_xywh(50.0, 750.0, 120.0, 50.0))?;
for image in doc.page_images(1)? {
    println!("{}x{} {:?}", image.width, image.height, image.format);
}

doc.add_attachment(&Attachment::new("data.csv", std::fs::read("data.csv")?))?;

let lossless = doc.to_bytes_optimized(&OptimizeOptions::default())?;
let smaller = doc.to_bytes_optimized(&OptimizeOptions { images: Some(ImageQuality::default()) })?; // 150 dpi
```

JPEG files are embedded unchanged. Attachment names come from the document, so do not use them as file paths without checking.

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

Stamps are placed relative to the page as displayed, so they also land correctly on rotated and cropped pages. They use Helvetica, or the fallback font for text outside Western European; text that neither can show is rejected with an error.

## Encryption

```rust
use rustpdf::{EncryptOptions, Permissions};

doc.save_encrypted("protected.pdf", &EncryptOptions::new(user_password)
    .owner_password(owner_password)
    .permissions(Permissions::PRINTABLE))?;
let doc = PdfDocument::open_with_password("protected.pdf", user_password)?;
```

Files are encrypted with AES-256 (PDF 2.0, security handler revision 6). Permissions are a request that viewers follow voluntarily: anyone who can open the file can technically get around them. Encrypted files cannot be signed yet.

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

## Cargo features

| Feature | Default | Effect |
|---|---|---|
| `rsa-signer` | yes | Built-in RSA signer |
| `jpeg` | yes | Redact parts of JPEG images (without it they are removed whole) and shrink images |
| `png` | yes | Load PNG images and extract images as PNG |

## Limitations and roadmap

`rustpdf` is young. Known gaps:

- **Text without a character map**: some fonts, mostly Chinese, Japanese and Korean ones that are not embedded, do not say which characters they show. Search misses such text and `pages_with_unreadable_text()` reports it.
- **Right-to-left text**: words in Arabic or Hebrew are found in most files, but not in all, and this is not reported.
- **Positions**: glyph sizes are approximate for fonts that are not embedded, other than Helvetica and Courier. That affects redaction by area and the size of the black boxes.
- **Damaged files**: files with a broken object index may open with missing content; such pages are reported as well.
- **Encryption**: encrypted documents must be opened with a password (`open_with_password`). Output can be encrypted or signed, but not both.
- **Partial image redaction**: CMYK JPEG, JPEG 2000, CCITT, JBIG2 and inline images touching a redaction area are removed whole.
- **Algorithms**: the built-in signer is RSA only. ECDSA works through a custom `Signer`. Verification checks RSA signatures.
- **Roadmap**: repairing damaged files, shaping for Arabic, Indic and other complex scripts, PAdES B-LT/B-LTA, PKCS#12 loading, signing encrypted files.

Contributions are welcome. Please run `cargo fmt`, `cargo clippy --all-targets` and `cargo test` before opening a PR.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
