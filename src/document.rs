use std::path::Path;

use lopdf::{Document, Object, ObjectId};

use crate::embed::Font;
use crate::error::{Error, Result};
use crate::geometry::Rect;
use crate::objects::{catalog_id, page_media_box};

/// An editable PDF document.
///
/// `PdfDocument` wraps a [`lopdf::Document`] and adds high-level operations:
/// form filling ([`crate::forms`]), flattening, redaction, page manipulation
/// and signing. The underlying `lopdf` document is always reachable through
/// [`PdfDocument::as_lopdf`] / [`PdfDocument::as_lopdf_mut`] for anything this
/// crate does not cover.
#[derive(Debug, Clone)]
pub struct PdfDocument {
    pub(crate) doc: Document,
    pub(crate) fallback_font: Option<Font>,
}

impl PdfDocument {
    /// Open a PDF file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::from_lopdf(Document::load(path)?)
    }

    /// Open a password-protected PDF file and decrypt it.
    pub fn open_with_password(path: impl AsRef<Path>, password: &str) -> Result<Self> {
        Self::from_lopdf(Document::load_with_options(
            path,
            lopdf::LoadOptions::with_password(password),
        )?)
    }

    /// Parse a PDF from memory.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        Self::from_lopdf(Document::load_mem(bytes)?)
    }

    /// Parse a password-protected PDF from memory and decrypt it.
    pub fn from_bytes_with_password(bytes: &[u8], password: &str) -> Result<Self> {
        Self::from_lopdf(Document::load_mem_with_options(
            bytes,
            lopdf::LoadOptions::with_password(password),
        )?)
    }

    /// Wrap an existing `lopdf` document.
    pub fn from_lopdf(mut doc: Document) -> Result<Self> {
        if doc.is_encrypted() {
            return Err(Error::Encrypted);
        }
        // lopdf returns no data for streams with an empty list of filters.
        for object in doc.objects.values_mut() {
            if let Object::Stream(s) = object
                && let Ok(Object::Array(filters)) = s.dict.get(b"Filter")
                && filters.is_empty()
            {
                s.dict.remove(b"Filter");
                s.dict.remove(b"DecodeParms");
            }
        }
        Ok(PdfDocument {
            doc,
            fallback_font: None,
        })
    }

    /// Borrow the underlying `lopdf` document.
    pub fn as_lopdf(&self) -> &Document {
        &self.doc
    }

    /// Mutably borrow the underlying `lopdf` document.
    pub fn as_lopdf_mut(&mut self) -> &mut Document {
        &mut self.doc
    }

    /// Unwrap into the underlying `lopdf` document.
    pub fn into_lopdf(self) -> Document {
        self.doc
    }

    /// Use `font` for form values and stamps that contain characters outside
    /// WinAnsi (Western European), such as Greek, Cyrillic, Chinese or Japanese.
    /// Only the glyphs that are used get embedded.
    ///
    /// Without a fallback font, such form values are left for the viewer to
    /// draw, and such stamps fail. The same goes for text the font does not
    /// [support](Font::supports).
    ///
    /// ```no_run
    /// # let mut doc = rustpdf::PdfDocument::open("in.pdf")?;
    /// doc.set_fallback_font(Some(rustpdf::Font::open("NotoSansJP-Regular.ttf")?));
    /// doc.set_field("name", "山田太郎")?;
    /// # Ok::<(), rustpdf::Error>(())
    /// ```
    pub fn set_fallback_font(&mut self, font: Option<Font>) {
        self.fallback_font = font;
    }

    /// Number of pages.
    pub fn page_count(&self) -> u32 {
        self.doc.get_pages().len() as u32
    }

    /// The MediaBox of a page (1-based), in PDF user space.
    pub fn page_box(&self, page: u32) -> Result<Rect> {
        Ok(page_media_box(&self.doc, self.page_id(page)?))
    }

    /// Write the document to a file. The whole file is rewritten, so data from
    /// earlier incremental revisions (e.g. pre-redaction content) is not kept.
    pub fn save(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let bytes = self.to_bytes()?;
        std::fs::write(path, bytes)?;
        Ok(())
    }

    /// Serialize the document to bytes (full rewrite).
    pub fn to_bytes(&mut self) -> Result<Vec<u8>> {
        if self.doc.version.as_str() < "1.5" {
            // Object streams/xref streams and ETSI sub-filters need 1.5+/1.7.
            self.doc.version = "1.7".to_string();
        }
        let mut out = Vec::new();
        self.doc.save_to(&mut out)?;
        Ok(out)
    }

    /// Remove the document information dictionary and XMP metadata stream.
    ///
    /// Useful after redaction, because titles, subjects and keywords may
    /// repeat the information you removed from the pages.
    pub fn remove_metadata(&mut self) -> Result<()> {
        self.doc.trailer.remove(b"Info");
        let cat = catalog_id(&self.doc)?;
        self.doc.get_dictionary_mut(cat)?.remove(b"Metadata");
        self.doc.prune_objects();
        Ok(())
    }

    pub(crate) fn page_id(&self, page: u32) -> Result<ObjectId> {
        (page as usize)
            .checked_sub(1)
            .and_then(|i| self.doc.page_iter().nth(i))
            .ok_or_else(|| Error::PageOutOfRange {
                page,
                count: self.page_count(),
            })
    }

    pub(crate) fn page_ids(&self) -> Vec<ObjectId> {
        self.doc.get_pages().into_values().collect()
    }

    pub(crate) fn annotation_ids(&self, page_id: ObjectId) -> Vec<ObjectId> {
        let Ok(page) = self.doc.get_dictionary(page_id) else {
            return Vec::new();
        };
        let Ok(annots) = page.get(b"Annots") else {
            return Vec::new();
        };
        match crate::objects::resolve(&self.doc, annots) {
            Object::Array(a) => a.iter().filter_map(|o| o.as_reference().ok()).collect(),
            _ => Vec::new(),
        }
    }
}
