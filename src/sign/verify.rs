//! Signature integrity checks.

use lopdf::{Document, Object};
use sha2::{Digest, Sha256, Sha384, Sha512};

use super::cms::{
    self, OID_MESSAGE_DIGEST, OID_SHA256, OID_SHA384, OID_SHA512, OID_TIMESTAMP_TOKEN,
};
use super::der::{children, oid_string, read};
use crate::error::Result;
use crate::forms::{FieldKind, field_kind, inherited, terminal_fields};
use crate::objects::{as_dict, get, nums, object_text};

/// The result of checking one signature.
///
/// This checks **integrity** (the signed bytes are unchanged and the CMS
/// signature matches the embedded certificate). It does **not** decide trust:
/// certificate chain building, revocation (OCSP/CRL) and trust-list checks are
/// out of scope and must be done separately.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureInfo {
    pub field_name: String,
    /// Subject of the signing certificate, e.g. `CN=Jane Doe, O=Example`.
    pub signer: Option<String>,
    /// The `/M` entry (claimed signing time, PDF date format).
    pub signing_time: Option<String>,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub sub_filter: Option<String>,
    pub byte_range: Vec<usize>,
    /// The signature covers the whole file, i.e. nothing was appended after signing.
    pub covers_whole_document: bool,
    /// The digest of the signed byte ranges matches the signed `messageDigest`.
    pub digest_valid: bool,
    /// The CMS signature verifies against the embedded certificate.
    /// `None` when the algorithm is not supported by this verifier.
    pub signature_valid: Option<bool>,
    /// An RFC 3161 signature timestamp is embedded (PAdES B-T).
    pub has_timestamp: bool,
}

impl SignatureInfo {
    /// Integrity holds: digest and signature are valid.
    pub fn is_intact(&self) -> bool {
        self.digest_valid && self.signature_valid == Some(true)
    }
}

/// Check every signature in a PDF file.
pub fn verify_signatures(pdf: &[u8]) -> Result<Vec<SignatureInfo>> {
    let doc = Document::load_mem(pdf)?;
    let mut out = Vec::new();
    for node in terminal_fields(&doc) {
        if field_kind(&doc, node.id) != FieldKind::Signature {
            continue;
        }
        let Some(sig) = inherited(&doc, node.id, b"V").and_then(|v| as_dict(&doc, v)) else {
            continue;
        };
        let text = |k: &[u8]| get(&doc, sig, k).and_then(|o| object_text(&doc, o));
        let byte_range: Vec<usize> = get(&doc, sig, b"ByteRange")
            .and_then(|o| o.as_array().ok())
            .map(|a| {
                nums(&doc, a)
                    .into_iter()
                    .map(|v| v.max(0.0) as usize)
                    .collect()
            })
            .unwrap_or_default();
        let contents = match get(&doc, sig, b"Contents") {
            Some(Object::String(b, _)) => b.clone(),
            _ => Vec::new(),
        };
        let mut info = SignatureInfo {
            field_name: node.name.clone(),
            signer: None,
            signing_time: text(b"M"),
            reason: text(b"Reason"),
            location: text(b"Location"),
            sub_filter: get(&doc, sig, b"SubFilter")
                .and_then(|o| o.as_name().ok())
                .map(|n| String::from_utf8_lossy(n).into_owned()),
            covers_whole_document: false,
            digest_valid: false,
            signature_valid: None,
            has_timestamp: false,
            byte_range: byte_range.clone(),
        };
        let ranges_ok = byte_range.len() == 4
            && byte_range[0] == 0
            && byte_range[1] <= byte_range[2]
            && byte_range[2]
                .checked_add(byte_range[3])
                .is_some_and(|e| e <= pdf.len());
        if ranges_ok {
            // What is left out may only be the signature itself. Otherwise the
            // gap could hold unsigned objects.
            let gap = &pdf[byte_range[1]..byte_range[2]];
            info.covers_whole_document =
                byte_range[2] + byte_range[3] == pdf.len() && is_hex_string(gap, &contents);
            let signed: [&[u8]; 2] = [
                &pdf[..byte_range[1]],
                &pdf[byte_range[2]..byte_range[2] + byte_range[3]],
            ];
            check_cms(&contents, &signed, &mut info);
        }
        out.push(info);
    }
    Ok(out)
}

/// Whether `raw` is one hexadecimal string, with this value.
fn is_hex_string(raw: &[u8], value: &[u8]) -> bool {
    let Some(digits) = raw
        .trim_ascii()
        .strip_prefix(b"<")
        .and_then(|r| r.strip_suffix(b">"))
    else {
        return false;
    };
    let digits: Vec<u8> = digits
        .iter()
        .filter(|b| !b.is_ascii_whitespace())
        .copied()
        .collect();
    let nibble = |b: u8| char::from(b).to_digit(16).map(|d| d as u8);
    digits.len() == 2 * value.len()
        && digits
            .as_chunks::<2>()
            .0
            .iter()
            .zip(value)
            .all(|([h, l], v)| nibble(*h) == Some(v >> 4) && nibble(*l) == Some(v & 15))
}

fn hash(oid: &str, parts: &[&[u8]]) -> Option<Vec<u8>> {
    fn run<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
        let mut h = D::new();
        for p in parts {
            h.update(p);
        }
        h.finalize().to_vec()
    }
    match oid {
        OID_SHA256 => Some(run::<Sha256>(parts)),
        OID_SHA384 => Some(run::<Sha384>(parts)),
        OID_SHA512 => Some(run::<Sha512>(parts)),
        _ => None,
    }
}

fn check_cms(contents: &[u8], signed: &[&[u8]], info: &mut SignatureInfo) -> Option<()> {
    let (ci, _) = read(contents)?;
    let ci = children(ci.content)?;
    let signed_data = children(read(ci.get(1)?.content)?.0.content)?;
    let certs: Vec<&[u8]> = signed_data
        .iter()
        .find(|t| t.tag == 0xA0)
        .and_then(|t| children(t.content))
        .map(|v| v.into_iter().map(|c| c.raw).collect())
        .unwrap_or_default();
    let signer_infos = children(signed_data.iter().rev().find(|t| t.tag == 0x31)?.content)?;
    let si = children(signer_infos.first()?.content)?;
    // version, sid, digestAlgorithm, [0] signedAttrs, signatureAlgorithm, signature, [1] unsigned
    let sid = si.get(1)?;
    let digest_oid = oid_string(children(si.get(2)?.content)?.first()?.content);
    let attrs = si.iter().find(|t| t.tag == 0xA0)?;
    let attrs_pos = si.iter().position(|t| t.tag == 0xA0)?;
    let sig_alg = oid_string(children(si.get(attrs_pos + 1)?.content)?.first()?.content);
    let signature = si.get(attrs_pos + 2)?.content;
    info.has_timestamp = si.iter().filter(|t| t.tag == 0xA1).any(|t| {
        children(t.content).unwrap_or_default().iter().any(|a| {
            children(a.content)
                .and_then(|kv| {
                    kv.first()
                        .map(|k| oid_string(k.content) == OID_TIMESTAMP_TOKEN)
                })
                .unwrap_or(false)
        })
    });

    let mut message_digest = None;
    for attr in children(attrs.content)? {
        let kv = children(attr.content)?;
        if oid_string(kv.first()?.content) == OID_MESSAGE_DIGEST {
            message_digest = children(kv.get(1)?.content)?
                .first()
                .map(|v| v.content.to_vec());
        }
    }
    let computed = hash(&digest_oid, signed)?;
    info.digest_valid = message_digest.as_deref() == Some(computed.as_slice());

    // Find the signer certificate by issuer and serial (fall back to the first one).
    let sid_parts = children(sid.content).unwrap_or_default();
    let cert = certs
        .iter()
        .find(|c| {
            cms::parse_cert(c).is_some_and(|ci| {
                sid_parts.len() == 2
                    && ci.issuer.raw == sid_parts[0].raw
                    && ci.serial.raw == sid_parts[1].raw
            })
        })
        .or(certs.first())?;
    let cert_info = cms::parse_cert(cert)?;
    info.signer = Some(cms::name_to_string(&cert_info.subject));

    let mut to_verify = attrs.raw.to_vec();
    to_verify[0] = 0x31;
    info.signature_valid = verify_raw(
        &sig_alg,
        &digest_oid,
        cert_info.spki.raw,
        &to_verify,
        signature,
    );
    Some(())
}

#[cfg(feature = "rsa-signer")]
fn verify_raw(
    sig_alg: &str,
    digest_oid: &str,
    spki: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Option<bool> {
    use rsa::pkcs1v15::{Signature, VerifyingKey};
    use rsa::pkcs8::DecodePublicKey;
    use rsa::signature::Verifier;

    if !matches!(
        sig_alg,
        cms::OID_RSA | cms::OID_SHA256_RSA | "1.2.840.113549.1.1.12" | "1.2.840.113549.1.1.13"
    ) {
        return None;
    }
    let Ok(key) = rsa::PublicKey::from_public_key_der(spki) else {
        return Some(false);
    };
    let Ok(sig) = Signature::try_from(signature) else {
        return Some(false);
    };
    Some(match digest_oid {
        OID_SHA256 => VerifyingKey::<Sha256>::new(key)
            .verify(message, &sig)
            .is_ok(),
        OID_SHA384 => VerifyingKey::<Sha384>::new(key)
            .verify(message, &sig)
            .is_ok(),
        OID_SHA512 => VerifyingKey::<Sha512>::new(key)
            .verify(message, &sig)
            .is_ok(),
        _ => return None,
    })
}

#[cfg(not(feature = "rsa-signer"))]
fn verify_raw(_: &str, _: &str, _: &[u8], _: &[u8], _: &[u8]) -> Option<bool> {
    None
}
