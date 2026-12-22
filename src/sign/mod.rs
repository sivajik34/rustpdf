//! PAdES digital signatures (ETSI EN 319 142-1, baseline B-B, and B-T with a timestamp authority).
//!
//! Signing appends an **incremental update** to the file, so existing
//! signatures stay valid and several people can sign the same document.
//!
//! ```no_run
//! # #[cfg(feature = "rsa-signer")] {
//! use pdf_forge::sign::{RsaSigner, SignOptions, sign_pdf};
//!
//! let signer = RsaSigner::from_pem(
//!     &std::fs::read_to_string("key.pem")?,
//!     &std::fs::read_to_string("cert-chain.pem")?,
//! )?;
//! let pdf = std::fs::read("contract.pdf")?;
//! let signed = sign_pdf(&pdf, &signer, &SignOptions {
//!     reason: Some("I approve this contract".into()),
//!     location: Some("London".into()),
//!     ..Default::default()
//! })?;
//! std::fs::write("contract-signed.pdf", signed)?;
//! # }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod cms;
pub(crate) mod der;
#[cfg(feature = "rsa-signer")]
mod pem;
#[cfg(feature = "rsa-signer")]
mod rsa_signer;
mod verify;

use std::time::SystemTime;

use lopdf::IncrementalDocument;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat, dictionary};
use sha2::{Digest, Sha256};

#[cfg(feature = "rsa-signer")]
pub use rsa_signer::RsaSigner;
pub use verify::{SignatureInfo, verify_signatures};

use crate::document::PdfDocument;
use crate::error::{Error, Result};
use crate::fonts::{FontInfo, encode_win_ansi};
use crate::geometry::Rect;
use crate::objects::{as_dict, catalog_id, fmt_num, hex_string, real, rect_obj, text_string_obj};

/// The signature algorithm a [`Signer`] produces. The digest is always SHA-256.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SignatureAlgorithm {
    /// RSASSA-PKCS1-v1_5 with SHA-256.
    RsaPkcs1v15Sha256,
    /// ECDSA with SHA-256; the signature must be DER-encoded (`Ecdsa-Sig-Value`).
    EcdsaSha256,
}

/// Something that can produce a signature: a key in memory, an HSM, a cloud KMS, a smart card...
///
/// Implement this to plug in your own key storage.
pub trait Signer {
    /// The signing certificate (DER).
    fn certificate(&self) -> &[u8];
    /// Intermediate certificates (DER) to embed, signing certificate excluded.
    fn chain(&self) -> &[Vec<u8>] {
        &[]
    }
    fn algorithm(&self) -> SignatureAlgorithm;
    /// Sign `message` (hash it with SHA-256 and sign the hash).
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>>;
}

/// An RFC 3161 timestamp authority client, for PAdES B-T signatures.
///
/// `request` receives a DER `TimeStampReq` and must return the DER `TimeStampResp`,
/// typically by POSTing it with `Content-Type: application/timestamp-query`.
/// This crate has no HTTP dependency; any closure works:
///
/// ```ignore
/// let tsa = |req: &[u8]| -> pdf_forge::Result<Vec<u8>> {
///     Ok(ureq::post("https://freetsa.org/tsr")
///         .header("Content-Type", "application/timestamp-query")
///         .send(req)?.body_mut().read_to_vec()?)
/// };
/// ```
pub trait TimestampAuthority {
    fn request(&self, request_der: &[u8]) -> Result<Vec<u8>>;
}

impl<F> TimestampAuthority for F
where
    F: Fn(&[u8]) -> Result<Vec<u8>>,
{
    fn request(&self, request_der: &[u8]) -> Result<Vec<u8>> {
        self(request_der)
    }
}

/// What later changes a certification (DocMDP) signature allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertificationLevel {
    /// No changes at all.
    NoChanges = 1,
    /// Filling forms and signing.
    FormFilling = 2,
    /// Form filling, signing and annotations.
    FormFillingAndAnnotations = 3,
}

/// A visible signature box.
#[derive(Debug, Clone)]
pub struct SignatureAppearance {
    /// 1-based page number.
    pub page: u32,
    /// Position in PDF user space.
    pub rect: Rect,
    /// Lines to show. `None` shows signer, date, reason and location.
    pub lines: Option<Vec<String>>,
}

/// Options for [`sign_pdf`].
#[derive(Default)]
pub struct SignOptions<'a> {
    /// Name of the new signature field (default: `Signature1`, `Signature2`, ...).
    pub field_name: Option<String>,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub contact_info: Option<String>,
    /// Signer name written to the signature dictionary (default: certificate CN).
    pub signer_name: Option<String>,
    /// Claimed signing time (default: now).
    pub signing_time: Option<SystemTime>,
    /// A visible signature; `None` creates an invisible one.
    pub appearance: Option<SignatureAppearance>,
    /// Make this a certification (author) signature with the given permissions.
    /// Only valid as the first signature of a document.
    pub certify: Option<CertificationLevel>,
    /// Bytes reserved for the CMS blob (default 16 KiB; raise it for long chains or timestamps).
    pub reserved_size: Option<usize>,
    /// Timestamp authority for PAdES B-T.
    pub timestamp_authority: Option<&'a dyn TimestampAuthority>,
}

impl std::fmt::Debug for SignOptions<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignOptions")
            .field("field_name", &self.field_name)
            .field("reason", &self.reason)
            .field("location", &self.location)
            .field("contact_info", &self.contact_info)
            .field("signer_name", &self.signer_name)
            .field("signing_time", &self.signing_time)
            .field("appearance", &self.appearance)
            .field("certify", &self.certify)
            .field("reserved_size", &self.reserved_size)
            .field(
                "timestamp_authority",
                &self.timestamp_authority.map(|_| "<dyn TimestampAuthority>"),
            )
            .finish()
    }
}

const BYTE_RANGE_PLACEHOLDER: i64 = 9_999_999_999;

/// Sign a PDF, returning the signed file (the input plus an incremental update).
pub fn sign_pdf(pdf: &[u8], signer: &dyn Signer, opts: &SignOptions<'_>) -> Result<Vec<u8>> {
    let prev = Document::load_mem(pdf)?;
    if prev.is_encrypted() {
        return Err(Error::Encrypted);
    }
    let reserved = opts.reserved_size.unwrap_or(16 * 1024).max(64);
    let cert = signer.certificate().to_vec();
    let cert_info = cms::parse_cert(&cert)
        .ok_or_else(|| Error::Signature("cannot parse the signing certificate".into()))?;
    let signer_cn = cms::common_name(&cert_info.subject);
    let time = opts.signing_time.unwrap_or_else(SystemTime::now);

    // Gather what we need from the previous revision.
    let cat_id = catalog_id(&prev)?;
    let pages = prev.get_pages();
    let page_no = opts.appearance.as_ref().map(|a| a.page).unwrap_or(1);
    let page_id = *pages.get(&page_no).ok_or(Error::PageOutOfRange {
        page: page_no,
        count: pages.len() as u32,
    })?;
    let existing: Vec<String> = crate::forms::terminal_fields(&prev)
        .into_iter()
        .map(|n| n.name)
        .collect();
    let field_name = match &opts.field_name {
        Some(n) if existing.contains(n) => {
            return Err(Error::Signature(format!(
                "a field named `{n}` already exists"
            )));
        }
        Some(n) => n.clone(),
        None => (1..)
            .map(|i| format!("Signature{i}"))
            .find(|n| !existing.contains(n))
            .expect("unbounded"),
    };
    if opts.certify.is_some() {
        let already_signed = crate::forms::terminal_fields(&prev).iter().any(|n| {
            crate::forms::field_kind(&prev, n.id) == crate::forms::FieldKind::Signature
                && crate::forms::inherited(&prev, n.id, b"V").is_some()
        });
        if already_signed {
            return Err(Error::Signature(
                "a certification signature must be the first signature".into(),
            ));
        }
    }
    let cat = prev.get_dictionary(cat_id)?;
    let acroform_entry = cat.get(b"AcroForm").ok().cloned();
    let annots_entry = prev.get_dictionary(page_id)?.get(b"Annots").ok().cloned();

    let mut inc = IncrementalDocument::create_from(pdf.to_vec(), prev);
    inc.opt_clone_object_to_new_document(cat_id)?;
    inc.opt_clone_object_to_new_document(page_id)?;
    if let Some(Object::Reference(id)) = &acroform_entry {
        inc.opt_clone_object_to_new_document(*id)?;
    }
    if let Some(Object::Reference(id)) = &annots_entry {
        inc.opt_clone_object_to_new_document(*id)?;
    }
    let fields_ref = acroform_entry
        .as_ref()
        .and_then(|e| as_dict(inc.get_prev_documents(), e))
        .and_then(|af| af.get(b"Fields").ok())
        .and_then(|f| f.as_reference().ok());
    if let Some(id) = fields_ref {
        inc.opt_clone_object_to_new_document(id)?;
    }

    let new = &mut inc.new_document;

    // Signature dictionary with placeholders.
    let mut sig = dictionary! {
        "Type" => "Sig",
        "Filter" => "Adobe.PPKLite",
        "SubFilter" => "ETSI.CAdES.detached",
        "ByteRange" => vec![Object::Integer(0), Object::Integer(BYTE_RANGE_PLACEHOLDER), Object::Integer(BYTE_RANGE_PLACEHOLDER), Object::Integer(BYTE_RANGE_PLACEHOLDER)],
        "Contents" => Object::String(vec![0u8; reserved], StringFormat::Hexadecimal),
        "M" => Object::String(pdf_date(time).into_bytes(), StringFormat::Literal),
    };
    if let Some(n) = opts.signer_name.clone().or_else(|| signer_cn.clone()) {
        sig.set("Name", text_string_obj(&n));
    }
    for (key, value) in [
        ("Reason", &opts.reason),
        ("Location", &opts.location),
        ("ContactInfo", &opts.contact_info),
    ] {
        if let Some(v) = value {
            sig.set(key, text_string_obj(v));
        }
    }
    if let Some(level) = opts.certify {
        sig.set(
            "Reference",
            vec![Object::Dictionary(dictionary! {
                "Type" => "SigRef",
                "TransformMethod" => "DocMDP",
                "TransformParams" => dictionary! { "Type" => "TransformParams", "P" => level as i64, "V" => "1.2" },
            })],
        );
    }
    let sig_id = new.add_object(sig);

    // Widget + field (merged).
    let (rect, ap_stream) = match &opts.appearance {
        Some(a) => {
            let lines = a
                .lines
                .clone()
                .unwrap_or_else(|| default_lines(signer_cn.as_deref(), time, opts));
            (a.rect, appearance_stream(a.rect, &lines))
        }
        None => (
            Rect::new(0.0, 0.0, 0.0, 0.0),
            appearance_stream(Rect::new(0.0, 0.0, 0.0, 0.0), &[]),
        ),
    };
    let ap_id = new.add_object(ap_stream);
    let widget_id = new.add_object(dictionary! {
        "Type" => "Annot",
        "Subtype" => "Widget",
        "FT" => "Sig",
        "T" => text_string_obj(&field_name),
        "V" => sig_id,
        "F" => 132, // Print | Locked
        "Rect" => rect_obj(&rect),
        "P" => page_id,
        "AP" => dictionary! { "N" => ap_id },
    });

    // Page annotations.
    match &annots_entry {
        Some(Object::Reference(id)) => push_array(new.get_object_mut(*id)?, widget_id),
        _ => {
            let page = new.get_dictionary_mut(page_id)?;
            let mut annots = match &annots_entry {
                Some(Object::Array(a)) => a.clone(),
                _ => Vec::new(),
            };
            annots.push(widget_id.into());
            page.set("Annots", annots);
        }
    }

    // AcroForm.
    let update_af = |af: &mut Dictionary, new_fields_in_ref: bool| {
        if !new_fields_in_ref {
            let mut fields = af
                .get(b"Fields")
                .and_then(Object::as_array)
                .cloned()
                .unwrap_or_default();
            fields.push(widget_id.into());
            af.set("Fields", fields);
        }
        af.set("SigFlags", 3);
        af.remove(b"NeedAppearances");
    };
    if let Some(fid) = fields_ref {
        push_array(new.get_object_mut(fid)?, widget_id);
    }
    match &acroform_entry {
        Some(Object::Reference(id)) => {
            update_af(new.get_dictionary_mut(*id)?, fields_ref.is_some())
        }
        Some(Object::Dictionary(d)) => {
            let mut af = d.clone();
            update_af(&mut af, fields_ref.is_some());
            new.get_dictionary_mut(cat_id)?.set("AcroForm", af);
        }
        _ => {
            new.get_dictionary_mut(cat_id)?.set(
                "AcroForm",
                dictionary! { "Fields" => vec![Object::from(widget_id)], "SigFlags" => 3 },
            );
        }
    }
    if opts.certify.is_some() {
        new.get_dictionary_mut(cat_id)?
            .set("Perms", dictionary! { "DocMDP" => sig_id });
    }

    let mut out = Vec::with_capacity(pdf.len() + reserved * 2 + 4096);
    inc.save_to(&mut out)?;

    // Locate placeholders in the appended part only.
    let tail_start = pdf.len();
    let zeros = {
        let mut z = Vec::with_capacity(reserved * 2 + 2);
        z.push(b'<');
        z.resize(reserved * 2 + 1, b'0');
        z.push(b'>');
        z
    };
    let contents_start = find(&out[tail_start..], &zeros)
        .map(|p| p + tail_start)
        .ok_or_else(|| Error::Signature("signature placeholder not found".into()))?;
    let contents_end = contents_start + zeros.len(); // one past '>'
    let br_key = find(&out[tail_start..], b"/ByteRange")
        .map(|p| p + tail_start)
        .ok_or_else(|| Error::Signature("ByteRange not found".into()))?;
    let open = out[br_key..]
        .iter()
        .position(|b| *b == b'[')
        .map(|p| p + br_key)
        .ok_or_else(|| Error::Signature("ByteRange malformed".into()))?;
    let close = out[open..]
        .iter()
        .position(|b| *b == b']')
        .map(|p| p + open)
        .ok_or_else(|| Error::Signature("ByteRange malformed".into()))?;

    let byte_range = [0, contents_start, contents_end, out.len() - contents_end];
    let mut br_text =
        format!("0 {} {} {}", byte_range[1], byte_range[2], byte_range[3]).into_bytes();
    let slot = close - open - 1;
    if br_text.len() > slot {
        return Err(Error::Signature("ByteRange placeholder too small".into()));
    }
    br_text.resize(slot, b' ');
    out[open + 1..close].copy_from_slice(&br_text);

    // Hash the signed ranges and build the CMS.
    let mut hasher = Sha256::new();
    hasher.update(&out[..contents_start]);
    hasher.update(&out[contents_end..]);
    let digest = hasher.finalize();

    let attrs = cms::signed_attributes(&digest, &cert)?;
    let signature = signer.sign(&attrs)?;
    let token = match opts.timestamp_authority {
        Some(tsa) => Some(cms::timestamp_token(
            &tsa.request(&cms::timestamp_request(&signature))?,
        )?),
        None => None,
    };
    let blob = cms::signed_data(
        &cert,
        signer.chain(),
        signer.algorithm(),
        &attrs,
        &signature,
        token.as_deref(),
    )?;
    let hex = hex_string(&blob);
    let hex = &hex.as_bytes()[1..hex.len() - 1];
    if hex.len() > reserved * 2 {
        return Err(Error::Signature(format!(
            "signature is {} bytes but only {reserved} were reserved; increase `reserved_size`",
            blob.len()
        )));
    }
    out[contents_start + 1..contents_start + 1 + hex.len()].copy_from_slice(hex);
    Ok(out)
}

impl PdfDocument {
    /// Save the document and sign it in one step. Returns the signed file.
    ///
    /// Do all other edits (filling, flattening, redaction) first: anything
    /// changed afterwards must be appended as a new incremental update to keep
    /// the signature valid.
    pub fn save_signed(&mut self, signer: &dyn Signer, opts: &SignOptions<'_>) -> Result<Vec<u8>> {
        let bytes = self.to_bytes()?;
        sign_pdf(&bytes, signer, opts)
    }
}

fn push_array(obj: &mut Object, id: ObjectId) {
    if let Object::Array(a) = obj {
        a.push(id.into());
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn default_lines(cn: Option<&str>, time: SystemTime, opts: &SignOptions<'_>) -> Vec<String> {
    let mut lines = vec![format!(
        "Digitally signed by {}",
        opts.signer_name.as_deref().or(cn).unwrap_or("unknown")
    )];
    let (y, mo, d, h, mi, s) = civil(time);
    lines.push(format!(
        "Date: {y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC"
    ));
    if let Some(r) = &opts.reason {
        lines.push(format!("Reason: {r}"));
    }
    if let Some(l) = &opts.location {
        lines.push(format!("Location: {l}"));
    }
    lines
}

fn appearance_stream(rect: Rect, lines: &[String]) -> Stream {
    let (w, h) = (rect.width(), rect.height());
    let mut content = String::new();
    if !lines.is_empty() && w > 0.0 && h > 0.0 {
        let font = FontInfo::helvetica();
        let pad = 3.0;
        let encoded: Vec<Vec<u8>> = lines.iter().map(|l| encode_win_ansi(l).0).collect();
        let widest = encoded
            .iter()
            .map(|l| font.text_width(l, 1.0))
            .fold(0.0, f64::max);
        let mut fs = ((h - 2.0 * pad) / (lines.len() as f64 * 1.2)).min(12.0);
        if widest > 0.0 {
            fs = fs.min((w - 2.0 * pad) / widest);
        }
        let fs = fs.max(2.0);
        content += &format!(
            "q 0.5 G 0.75 w 0.375 0.375 {} {} re S Q\nBT /Helv {} Tf 0 g\n",
            fmt_num(w - 0.75),
            fmt_num(h - 0.75),
            fmt_num(fs)
        );
        let mut y = h - pad - fs;
        for l in &encoded {
            content += &format!(
                "1 0 0 1 {} {} Tm {} Tj\n",
                fmt_num(pad),
                fmt_num(y),
                hex_string(l)
            );
            y -= fs * 1.2;
        }
        content += "ET\n";
    }
    Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![0.into(), 0.into(), real(w), real(h)],
            "Resources" => dictionary! {
                "Font" => dictionary! {
                    "Helv" => dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" },
                },
            },
        },
        content.into_bytes(),
    )
}

/// UTC calendar fields for a time.
fn civil(t: SystemTime) -> (i64, u32, u32, u32, u32, u32) {
    let secs = t
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        (rem % 3600 / 60) as u32,
        (rem % 60) as u32,
    )
}

fn pdf_date(t: SystemTime) -> String {
    let (y, mo, d, h, mi, s) = civil(t);
    format!("D:{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}+00'00'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn dates() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_766_311_200); // 2025-12-21 10:00:00 UTC
        assert_eq!(pdf_date(t), "D:20251221100000+00'00'");
        assert_eq!(
            civil(SystemTime::UNIX_EPOCH + Duration::from_secs(951_782_400)).0,
            2000
        ); // 2000-02-29
    }
}
