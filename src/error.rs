use std::fmt;

/// Errors produced by `pdf-forge`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The underlying PDF parser/writer failed.
    #[error("PDF error: {0}")]
    Pdf(#[from] lopdf::Error),

    /// An I/O error while reading or writing a file.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// The document has no interactive form (`/AcroForm`).
    #[error("the document has no interactive form (AcroForm)")]
    NoForm,

    /// No form field has the requested fully-qualified name.
    #[error("form field not found: `{0}`")]
    FieldNotFound(String),

    /// The operation does not apply to this kind of field.
    #[error("field `{name}` is a {actual} field; cannot {operation}")]
    WrongFieldType {
        name: String,
        actual: FieldKindName,
        operation: &'static str,
    },

    /// The value is not valid for the field (unknown option, too long, ...).
    #[error("invalid value for field `{field}`: {reason}")]
    InvalidValue { field: String, reason: String },

    /// A page number was outside `1..=page_count`.
    #[error("page {page} is out of range (the document has {count} pages)")]
    PageOutOfRange { page: u32, count: u32 },

    /// The PDF is structurally broken in a way this operation cannot work around.
    #[error("malformed PDF: {0}")]
    Malformed(String),

    /// The document is encrypted; decrypt it before modifying it.
    #[error("the document is encrypted; decrypt it first")]
    Encrypted,

    /// Creating or verifying a digital signature failed.
    #[error("signature error: {0}")]
    Signature(String),
}

/// Human-readable name of a field kind, used in error messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldKindName(pub &'static str);

impl fmt::Display for FieldKindName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// Convenience alias for results returned by this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

pub(crate) fn malformed(msg: impl Into<String>) -> Error {
    Error::Malformed(msg.into())
}
