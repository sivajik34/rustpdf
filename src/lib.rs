//! # rustpdf
//!
//! High-level, pure-Rust editing of existing PDFs for everyday business tasks:
//!
//! | Task | API |
//! |------|-----|
//! | Inspect and fill AcroForms | [`PdfDocument::fields`], [`PdfDocument::set_field`], [`PdfDocument::fill_form`] |
//! | Flatten forms | [`PdfDocument::flatten_form`], [`PdfDocument::flatten_fields`] |
//! | Find and extract text | [`PdfDocument::find_text`], [`PdfDocument::page_text`] |
//! | Permanently redact | [`PdfDocument::redact`], [`PdfDocument::redact_text`] |
//! | Merge, split, reorder, rotate | [`PdfDocument::merge`], [`PdfDocument::split`], [`PdfDocument::extract_pages`], ... |
//! | Watermarks, headers, page numbers | [`PdfDocument::stamp_text`], [`PdfDocument::stamp_all_pages`] |
//! | Bookmarks and metadata | [`PdfDocument::bookmarks`], [`PdfDocument::set_bookmarks`], [`PdfDocument::set_metadata`] |
//! | Password protection | [`PdfDocument::save_encrypted`] |
//! | PAdES signatures | [`sign::sign_pdf`], [`sign::verify_signatures`] |
//!
//! ```no_run
//! use rustpdf::{FieldValue, PdfDocument, RedactionOptions, SearchOptions};
//!
//! let mut doc = PdfDocument::open("application.pdf")?;
//! doc.fill_form([("applicant.name", FieldValue::from("Jane Doe")), ("consent", true.into())])?;
//! doc.flatten_form()?;
//! doc.redact_text("123-45-6789", &SearchOptions::default(), &RedactionOptions::default())?;
//! doc.save("application-final.pdf")?;
//! # Ok::<(), rustpdf::Error>(())
//! ```
//!
//! Built on [`lopdf`]; the underlying document is always available via
//! [`PdfDocument::as_lopdf`].

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

mod content;
mod document;
mod embed;
mod encrypt;
mod error;
mod flatten;
mod fonts;
pub mod forms;
mod geometry;
mod image;
mod metadata;
mod objects;
mod outline;
mod pages;
mod redact;
pub mod sign;
mod stamp;
mod text;

pub use document::PdfDocument;
pub use embed::Font;
pub use encrypt::EncryptOptions;
pub use error::{Error, FieldKindName, Result};
pub use forms::{Field, FieldKind, FieldValue};
pub use geometry::{Matrix, Rect};
pub use metadata::Metadata;
pub use outline::Bookmark;
pub use redact::{Redaction, RedactionOptions, RedactionReport};
pub use stamp::{StampPosition, TextStamp};
pub use text::{SearchOptions, TextGlyph, TextMatch};

/// Re-export of the underlying PDF object library.
pub use lopdf;
/// Permission flags for [`EncryptOptions`].
pub use lopdf::Permissions;
