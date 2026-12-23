//! Password protection of saved files (AES-256, security handler revision 6).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
use lopdf::{EncryptionState, EncryptionVersion, Object, Permissions, StringFormat};

use crate::document::PdfDocument;
use crate::error::{Error, Result};
use crate::objects::hex_string;

/// How to protect a saved file. See [`PdfDocument::to_bytes_encrypted`].
#[derive(Clone)]
pub struct EncryptOptions {
    /// Password needed to open the file. Empty: the file opens without a
    /// password, and only `permissions` apply.
    pub user_password: String,
    /// Password that lifts the permission restrictions. `None` uses a random
    /// one that is not kept anywhere, so nobody can lift them.
    pub owner_password: Option<String>,
    /// What people who open the file with the user password may do. Viewers
    /// enforce this voluntarily; it is not a security boundary. Default: everything.
    pub permissions: Permissions,
}

impl EncryptOptions {
    /// Require `password` to open the file, without further restrictions.
    pub fn new(password: impl Into<String>) -> Self {
        EncryptOptions {
            user_password: password.into(),
            owner_password: None,
            permissions: Permissions::all(),
        }
    }

    /// Set the password that lifts the permission restrictions.
    pub fn owner_password(mut self, password: impl Into<String>) -> Self {
        self.owner_password = Some(password.into());
        self
    }

    /// Restrict what people who open the file with the user password may do.
    pub fn permissions(mut self, permissions: Permissions) -> Self {
        self.permissions = permissions;
        self
    }
}

// Passwords must not end up in logs.
impl fmt::Debug for EncryptOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncryptOptions")
            .field("permissions", &self.permissions)
            .finish_non_exhaustive()
    }
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
    Ok(buf)
}

impl PdfDocument {
    /// Serialize the document encrypted with AES-256 (PDF 2.0). This document
    /// itself stays unencrypted and editable.
    ///
    /// Encrypted files cannot be signed with [`crate::sign::sign_pdf`], and
    /// encrypting rewrites the file, which invalidates existing signatures.
    pub fn to_bytes_encrypted(&self, opts: &EncryptOptions) -> Result<Vec<u8>> {
        let mut doc = self.doc.clone();
        let key = random::<32>()?;
        let owner = match &opts.owner_password {
            Some(p) => p.clone(),
            None => hex_string(&random::<32>()?),
        };
        let filter: Arc<dyn CryptFilter> = Arc::new(Aes256CryptFilter);
        let state = EncryptionState::try_from(EncryptionVersion::V5 {
            encrypt_metadata: true,
            crypt_filters: BTreeMap::from([(b"StdCF".to_vec(), filter)]),
            file_encryption_key: &key,
            stream_filter: b"StdCF".to_vec(),
            string_filter: b"StdCF".to_vec(),
            owner_password: &owner,
            user_password: &opts.user_password,
            // Must always be set (ISO 32000-2, table 22).
            permissions: opts.permissions | Permissions::COPYABLE_FOR_ACCESSIBILITY,
        })?;
        if !doc.trailer.has(b"ID") {
            let id = Object::String(random::<16>()?.to_vec(), StringFormat::Hexadecimal);
            doc.trailer.set("ID", vec![id.clone(), id]);
        }
        doc.version = "2.0".to_string();
        doc.encrypt(&state)?;
        let mut out = Vec::new();
        doc.save_to(&mut out)?;
        Ok(out)
    }

    /// Write the document to a file, encrypted. See [`PdfDocument::to_bytes_encrypted`].
    pub fn save_encrypted(&self, path: impl AsRef<Path>, opts: &EncryptOptions) -> Result<()> {
        std::fs::write(path, self.to_bytes_encrypted(opts)?)?;
        Ok(())
    }
}
