//! CMS `SignedData` (RFC 5652) for PAdES (ETSI EN 319 142-1) signatures,
//! plus the X.509 and RFC 3161 pieces it needs.

use sha2::{Digest, Sha256};

use super::SignatureAlgorithm;
use super::der::{self, Tlv, children, read, tag};
use crate::error::{Error, Result};

pub(crate) const OID_SIGNED_DATA: &str = "1.2.840.113549.1.7.2";
pub(crate) const OID_DATA: &str = "1.2.840.113549.1.7.1";
pub(crate) const OID_SHA256: &str = "2.16.840.1.101.3.4.2.1";
pub(crate) const OID_SHA384: &str = "2.16.840.1.101.3.4.2.2";
pub(crate) const OID_SHA512: &str = "2.16.840.1.101.3.4.2.3";
pub(crate) const OID_RSA: &str = "1.2.840.113549.1.1.1";
#[cfg_attr(not(feature = "rsa-signer"), allow(dead_code))]
pub(crate) const OID_SHA256_RSA: &str = "1.2.840.113549.1.1.11";
pub(crate) const OID_ECDSA_SHA256: &str = "1.2.840.10045.4.3.2";
pub(crate) const OID_CONTENT_TYPE: &str = "1.2.840.113549.1.9.3";
pub(crate) const OID_MESSAGE_DIGEST: &str = "1.2.840.113549.1.9.4";
pub(crate) const OID_SIGNING_CERT_V2: &str = "1.2.840.113549.1.9.16.2.47";
pub(crate) const OID_TIMESTAMP_TOKEN: &str = "1.2.840.113549.1.9.16.2.14";

/// The parts of an X.509 certificate a signer needs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CertInfo<'a> {
    pub serial: Tlv<'a>,
    pub issuer: Tlv<'a>,
    pub subject: Tlv<'a>,
    pub spki: Tlv<'a>,
}

pub(crate) fn parse_cert(der_bytes: &[u8]) -> Option<CertInfo<'_>> {
    let (cert, _) = read(der_bytes)?;
    let parts = children(cert.content)?;
    let tbs = children(parts.first()?.content)?;
    let mut i = 0;
    if tbs.first()?.tag == 0xA0 {
        i = 1; // explicit version
    }
    Some(CertInfo {
        serial: *tbs.get(i)?,
        issuer: *tbs.get(i + 2)?,
        subject: *tbs.get(i + 4)?,
        spki: *tbs.get(i + 5)?,
    })
}

/// Render an X.501 Name as `CN=..., O=..., C=...`.
pub(crate) fn name_to_string(name: &Tlv<'_>) -> String {
    let mut parts = Vec::new();
    for rdn in children(name.content).unwrap_or_default() {
        for atv in children(rdn.content).unwrap_or_default() {
            let Some(kv) = children(atv.content) else {
                continue;
            };
            let (Some(k), Some(v)) = (kv.first(), kv.get(1)) else {
                continue;
            };
            let key = match der::oid_string(k.content).as_str() {
                "2.5.4.3" => "CN".to_string(),
                "2.5.4.6" => "C".to_string(),
                "2.5.4.7" => "L".to_string(),
                "2.5.4.8" => "ST".to_string(),
                "2.5.4.10" => "O".to_string(),
                "2.5.4.11" => "OU".to_string(),
                "2.5.4.5" => "SERIALNUMBER".to_string(),
                "1.2.840.113549.1.9.1" => "E".to_string(),
                other => other.to_string(),
            };
            let value = match v.tag {
                0x1E => {
                    let units: Vec<u16> = v
                        .content
                        .chunks(2)
                        .map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]))
                        .collect();
                    String::from_utf16_lossy(&units)
                }
                _ => String::from_utf8_lossy(v.content).into_owned(),
            };
            parts.push(format!("{key}={value}"));
        }
    }
    parts.join(", ")
}

/// The common name (CN) of a Name, if present.
pub(crate) fn common_name(name: &Tlv<'_>) -> Option<String> {
    name_to_string(name)
        .split(", ")
        .find_map(|p| p.strip_prefix("CN=").map(str::to_string))
}

fn attribute(oid: &str, value: &[u8]) -> Vec<u8> {
    der::seq(&[&der::oid(oid), &der::set(&[value])])
}

/// The DER `SET OF Attribute` to be signed (tag 0x31).
pub(crate) fn signed_attributes(content_digest: &[u8], cert: &[u8]) -> Result<Vec<u8>> {
    let info = parse_cert(cert)
        .ok_or_else(|| Error::Signature("cannot parse the signing certificate".into()))?;
    let cert_hash = Sha256::digest(cert);
    // ESSCertIDv2 { certHash, issuerSerial { GeneralNames { [4] issuer }, serial } }, hashAlgorithm defaults to SHA-256.
    let general_names = der::seq(&[&der::context(4, info.issuer.raw)]);
    let issuer_serial = der::seq(&[&general_names, info.serial.raw]);
    let ess_cert_id = der::seq(&[&der::octet_string(&cert_hash), &issuer_serial]);
    let signing_cert_v2 = der::seq(&[&der::seq(&[&ess_cert_id])]);

    Ok(der::set_of_sorted(vec![
        attribute(OID_CONTENT_TYPE, &der::oid(OID_DATA)),
        attribute(OID_MESSAGE_DIGEST, &der::octet_string(content_digest)),
        attribute(OID_SIGNING_CERT_V2, &signing_cert_v2),
    ]))
}

/// Assemble a detached CMS `ContentInfo` wrapping `SignedData`.
pub(crate) fn signed_data(
    cert: &[u8],
    chain: &[Vec<u8>],
    algorithm: SignatureAlgorithm,
    signed_attrs: &[u8],
    signature: &[u8],
    timestamp_token: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let info = parse_cert(cert)
        .ok_or_else(|| Error::Signature("cannot parse the signing certificate".into()))?;
    let digest_alg = der::algorithm(OID_SHA256, false);
    let sig_alg = match algorithm {
        SignatureAlgorithm::RsaPkcs1v15Sha256 => der::algorithm(OID_RSA, true),
        SignatureAlgorithm::EcdsaSha256 => der::algorithm(OID_ECDSA_SHA256, false),
    };
    // [0] IMPLICIT SET OF Attribute: same content, context tag.
    let mut implicit_attrs = signed_attrs.to_vec();
    implicit_attrs[0] = 0xA0;

    let mut signer_info_parts: Vec<Vec<u8>> = vec![
        der::small_uint(1),
        der::seq(&[info.issuer.raw, info.serial.raw]),
        digest_alg.clone(),
        implicit_attrs,
        sig_alg,
        der::octet_string(signature),
    ];
    if let Some(token) = timestamp_token {
        let unsigned = der::seq(&[&der::oid(OID_TIMESTAMP_TOKEN), &der::set(&[token])]);
        signer_info_parts.push(der::context(1, &unsigned));
    }
    let signer_info = der::tlv(tag::SEQUENCE, &signer_info_parts.concat());

    let mut certs: Vec<u8> = cert.to_vec();
    for c in chain {
        certs.extend_from_slice(c);
    }
    let signed = der::seq(&[
        &der::small_uint(1),
        &der::set(&[&digest_alg]),
        &der::seq(&[&der::oid(OID_DATA)]),
        &der::context(0, &certs),
        &der::set(&[&signer_info]),
    ]);
    Ok(der::seq(&[
        &der::oid(OID_SIGNED_DATA),
        &der::context(0, &signed),
    ]))
}

/// An RFC 3161 `TimeStampReq` for the SHA-256 hash of `signature`.
pub(crate) fn timestamp_request(signature: &[u8]) -> Vec<u8> {
    let imprint = der::seq(&[
        &der::algorithm(OID_SHA256, false),
        &der::octet_string(&Sha256::digest(signature)),
    ]);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64 ^ (signature.len() as u64).rotate_left(32))
        .unwrap_or(1);
    der::seq(&[
        &der::small_uint(1),
        &imprint,
        &der::small_uint(nonce),
        &der::boolean(true),
    ])
}

/// Extract the `TimeStampToken` from an RFC 3161 `TimeStampResp`.
pub(crate) fn timestamp_token(response: &[u8]) -> Result<Vec<u8>> {
    let bad = || Error::Signature("malformed timestamp response".into());
    let (resp, _) = read(response).ok_or_else(bad)?;
    let parts = children(resp.content).ok_or_else(bad)?;
    let status_info = children(parts.first().ok_or_else(bad)?.content).ok_or_else(bad)?;
    let status = status_info
        .first()
        .ok_or_else(bad)?
        .content
        .iter()
        .fold(0u64, |a, b| (a << 8) | *b as u64);
    if status > 1 {
        return Err(Error::Signature(format!(
            "timestamp authority refused the request (status {status})"
        )));
    }
    Ok(parts.get(1).ok_or_else(bad)?.raw.to_vec())
}
