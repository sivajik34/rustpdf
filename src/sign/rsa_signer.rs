use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{SignatureEncoding, Signer as _};
use sha2::Sha256;

use super::{SignatureAlgorithm, Signer, pem};
use crate::error::{Error, Result};

/// A software RSA signer (PKCS#1 v1.5, SHA-256).
///
/// Load an unencrypted PKCS#8 (`BEGIN PRIVATE KEY`) or PKCS#1
/// (`BEGIN RSA PRIVATE KEY`) key and a certificate chain. To use a `.p12` /
/// `.pfx` file, convert it first:
///
/// ```text
/// openssl pkcs12 -in id.p12 -nocerts -nodes -out key.pem
/// openssl pkcs12 -in id.p12 -nokeys -out chain.pem
/// ```
///
/// For keys in an HSM or cloud KMS, implement [`Signer`] instead.
pub struct RsaSigner {
    key: SigningKey<Sha256>,
    certificate: Vec<u8>,
    chain: Vec<Vec<u8>>,
}

impl std::fmt::Debug for RsaSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RsaSigner")
            .field("chain_len", &self.chain.len())
            .finish_non_exhaustive()
    }
}

impl RsaSigner {
    /// `key_pem`: the private key. `certs_pem`: the signing certificate first, then intermediates.
    pub fn from_pem(key_pem: &str, certs_pem: &str) -> Result<Self> {
        let blocks = pem::blocks(key_pem)?;
        let (label, der) = blocks
            .into_iter()
            .find(|(l, _)| l.contains("PRIVATE KEY"))
            .ok_or_else(|| Error::Signature("no private key found in PEM".into()))?;
        if label == "ENCRYPTED PRIVATE KEY" {
            return Err(Error::Signature(
                "encrypted private keys are not supported; decrypt with `openssl pkcs8`".into(),
            ));
        }
        let mut certs = pem::certificates(certs_pem)?;
        if certs.is_empty() {
            return Err(Error::Signature("no certificate found in PEM".into()));
        }
        let cert = certs.remove(0);
        Self::from_der(&der, cert, certs)
    }

    /// DER private key (PKCS#8 or PKCS#1), DER signing certificate and DER intermediates.
    pub fn from_der(key_der: &[u8], certificate: Vec<u8>, chain: Vec<Vec<u8>>) -> Result<Self> {
        let key = rsa::PrivateKey::from_pkcs8_der(key_der)
            .or_else(|_| rsa::PrivateKey::from_pkcs1_der(key_der))
            .map_err(|e| Error::Signature(format!("cannot read RSA private key: {e}")))?;
        if super::cms::parse_cert(&certificate).is_none() {
            return Err(Error::Signature(
                "cannot parse the signing certificate".into(),
            ));
        }
        Ok(RsaSigner {
            key: SigningKey::<Sha256>::new(key),
            certificate,
            chain,
        })
    }
}

impl Signer for RsaSigner {
    fn certificate(&self) -> &[u8] {
        &self.certificate
    }

    fn chain(&self) -> &[Vec<u8>] {
        &self.chain
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::RsaPkcs1v15Sha256
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        let sig = self
            .key
            .try_sign(message)
            .map_err(|e| Error::Signature(format!("RSA signing failed: {e}")))?;
        Ok(sig.to_vec())
    }
}
