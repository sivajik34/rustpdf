//! Document information: title, author, subject, ...

use lopdf::{Dictionary, Object};

use crate::document::PdfDocument;
use crate::error::Result;
use crate::objects::{as_dict, catalog_id, object_text, text_string_obj};

/// The descriptive entries of the document information dictionary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metadata {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    /// The application the original document was written in.
    pub creator: Option<String>,
    /// The application that produced the PDF.
    pub producer: Option<String>,
}

impl PdfDocument {
    fn info(&self) -> Option<&Dictionary> {
        as_dict(&self.doc, self.doc.trailer.get(b"Info").ok()?)
    }

    /// Read the document information dictionary. XMP metadata is not consulted.
    pub fn metadata(&self) -> Metadata {
        let info = self.info();
        let text = |key: &[u8]| object_text(&self.doc, info?.get(key).ok()?);
        Metadata {
            title: text(b"Title"),
            author: text(b"Author"),
            subject: text(b"Subject"),
            keywords: text(b"Keywords"),
            creator: text(b"Creator"),
            producer: text(b"Producer"),
        }
    }

    /// Replace the entries covered by [`Metadata`]; `None` removes an entry.
    /// Start from [`PdfDocument::metadata`] to change only some of them.
    ///
    /// Other information entries, such as dates, are kept. The document's XMP
    /// metadata is removed, because it would repeat the old values.
    pub fn set_metadata(&mut self, metadata: &Metadata) -> Result<()> {
        let mut info = self.info().cloned().unwrap_or_default();
        for (key, value) in [
            ("Title", &metadata.title),
            ("Author", &metadata.author),
            ("Subject", &metadata.subject),
            ("Keywords", &metadata.keywords),
            ("Creator", &metadata.creator),
            ("Producer", &metadata.producer),
        ] {
            match value {
                Some(v) => info.set(key, text_string_obj(v)),
                None => {
                    info.remove(key.as_bytes());
                }
            }
        }
        let cat = catalog_id(&self.doc)?;
        self.doc.get_dictionary_mut(cat)?.remove(b"Metadata");
        let id = self.doc.add_object(Object::Dictionary(info));
        self.doc.trailer.set("Info", id);
        self.doc.prune_objects(); // the old values leave the file
        Ok(())
    }
}
