//! Files embedded in the document.

use std::collections::HashSet;

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::document::PdfDocument;
use crate::error::Result;
use crate::image::MAX_DECODED;
use crate::objects::{
    as_dict, catalog_id, decode_text_string, encode_text_string, get, get_array, get_dict,
    object_text, owned_subdict, resolve, text_string_obj,
};

/// A file embedded in a PDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// File name. When read from a document this is untrusted: it may contain
    /// path separators, so do not use it as a path without checking.
    pub name: String,
    pub data: Vec<u8>,
    /// Media type, such as `text/xml`.
    pub mime_type: Option<String>,
    pub description: Option<String>,
}

impl Attachment {
    pub fn new(name: impl Into<String>, data: impl Into<Vec<u8>>) -> Self {
        Attachment {
            name: name.into(),
            data: data.into(),
            mime_type: None,
            description: None,
        }
    }
}

/// An entry of the embedded files name tree.
pub(crate) type Entry = (Vec<u8>, Object);

/// The entries of the document's embedded files name tree.
pub(crate) fn entries(doc: &Document) -> Vec<Entry> {
    fn walk(
        doc: &Document,
        node: &Dictionary,
        depth: usize,
        seen: &mut HashSet<ObjectId>,
        out: &mut Vec<Entry>,
    ) {
        if let Some(names) = get_array(doc, node, b"Names") {
            for [key, value] in names.as_chunks::<2>().0 {
                if let Object::String(key, _) = resolve(doc, key) {
                    out.push((key.clone(), value.clone()));
                }
            }
        }
        if depth > 0 {
            for kid in get_array(doc, node, b"Kids").into_iter().flatten() {
                let new = kid.as_reference().map_or(true, |id| seen.insert(id));
                if let Some(kid) = as_dict(doc, kid).filter(|_| new) {
                    walk(doc, kid, depth - 1, seen, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    let tree = catalog_id(doc)
        .ok()
        .and_then(|id| doc.get_dictionary(id).ok())
        .and_then(|cat| get_dict(doc, cat, b"Names"))
        .and_then(|names| get_dict(doc, names, b"EmbeddedFiles"));
    if let Some(tree) = tree {
        walk(doc, tree, 32, &mut HashSet::new(), &mut out);
    }
    out
}

fn set_entries(doc: &mut Document, mut entries: Vec<Entry>) -> Result<()> {
    let cat = catalog_id(doc)?;
    let mut names = owned_subdict(doc, doc.get_dictionary(cat)?, b"Names");
    if entries.is_empty() {
        names.remove(b"EmbeddedFiles");
    } else {
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let list: Vec<Object> = entries
            .into_iter()
            .flat_map(|(k, v)| [Object::String(k, lopdf::StringFormat::Literal), v])
            .collect();
        names.set("EmbeddedFiles", dictionary! { "Names" => list });
    }
    let cat = doc.get_dictionary_mut(cat)?;
    if names.is_empty() {
        cat.remove(b"Names");
    } else {
        cat.set("Names", names);
    }
    Ok(())
}

/// Add the entries of another document, whose objects are already in `doc`.
pub(crate) fn append_entries(doc: &mut Document, new: Vec<Entry>) -> Result<()> {
    if new.is_empty() {
        return Ok(());
    }
    let mut all = entries(doc);
    let mut keys: HashSet<Vec<u8>> = all.iter().map(|(k, _)| k.clone()).collect();
    for (key, value) in new {
        let base = decode_text_string(&key);
        let mut unique = key;
        let mut i = 2;
        while !keys.insert(unique.clone()) {
            unique = encode_text_string(&format!("{base}_{i}"));
            i += 1;
        }
        all.push((unique, value));
    }
    set_entries(doc, all)
}

/// Read an attachment, taking its size from `budget`.
fn read(doc: &Document, key: &[u8], spec: &Object, budget: &mut usize) -> Option<Attachment> {
    let spec = as_dict(doc, spec)?;
    let files = get_dict(doc, spec, b"EF")?;
    let Some(Object::Stream(file)) = get(doc, files, b"UF").or_else(|| get(doc, files, b"F"))
    else {
        return None;
    };
    let text = |k: &[u8]| object_text(doc, spec.get(k).ok()?);
    let data = if file.dict.has(b"Filter") {
        file.decompressed_content_with_limit(*budget).ok()?
    } else {
        file.content.clone()
    };
    *budget = budget.checked_sub(data.len())?;
    Some(Attachment {
        name: text(b"UF")
            .or_else(|| text(b"F"))
            .unwrap_or_else(|| decode_text_string(key)),
        data,
        mime_type: file
            .dict
            .get(b"Subtype")
            .ok()
            .and_then(|o| object_text(doc, o)),
        description: text(b"Desc"),
    })
}

fn is_file_annotation(doc: &Document, id: ObjectId) -> bool {
    doc.get_dictionary(id)
        .and_then(|d| d.get(b"Subtype"))
        .and_then(Object::as_name)
        .is_ok_and(|s| s == b"FileAttachment")
}

impl PdfDocument {
    /// The files attached to the document, including those attached as a
    /// comment on a page. Unreadable ones are left out, and so are those
    /// that exceed 1 GiB in total.
    pub fn attachments(&self) -> Vec<Attachment> {
        let doc = &self.doc;
        let mut budget = MAX_DECODED;
        let mut out: Vec<Attachment> = entries(doc)
            .iter()
            .filter_map(|(key, spec)| read(doc, key, spec, &mut budget))
            .collect();
        for page in self.page_ids() {
            for id in self.annotation_ids(page) {
                if is_file_annotation(doc, id)
                    && let Ok(spec) = doc.get_dictionary(id).and_then(|d| d.get(b"FS"))
                {
                    out.extend(read(doc, b"attachment", spec, &mut budget));
                }
            }
        }
        out
    }

    /// Attach a file to the document. An attachment of the same name is replaced.
    pub fn add_attachment(&mut self, attachment: &Attachment) -> Result<()> {
        let mut dict = dictionary! {
            "Type" => "EmbeddedFile",
            "Params" => dictionary! { "Size" => attachment.data.len() as i64 },
        };
        if let Some(mime) = &attachment.mime_type {
            dict.set("Subtype", Object::Name(mime.clone().into_bytes()));
        }
        let mut stream = Stream::new(dict, attachment.data.clone());
        stream.compress()?;
        let file = self.doc.add_object(stream);
        let mut spec = dictionary! {
            "Type" => "Filespec",
            "F" => text_string_obj(&attachment.name),
            "UF" => text_string_obj(&attachment.name),
            "EF" => dictionary! { "F" => file, "UF" => file },
        };
        if let Some(text) = &attachment.description {
            spec.set("Desc", text_string_obj(text));
        }
        let spec = self.doc.add_object(spec);
        let mut all = entries(&self.doc);
        all.retain(|(key, old)| {
            read(&self.doc, key, old, &mut { MAX_DECODED })
                .is_none_or(|a| a.name != attachment.name)
        });
        set_entries(&mut self.doc, all)?;
        let key = encode_text_string(&attachment.name);
        append_entries(&mut self.doc, vec![(key, spec.into())])?;
        self.doc.prune_objects();
        Ok(())
    }

    /// Remove all attached files, including those attached as a comment on a
    /// page. Returns how many were removed.
    pub fn remove_attachments(&mut self) -> Result<usize> {
        let mut removed = entries(&self.doc).len();
        set_entries(&mut self.doc, Vec::new())?;
        for page in self.page_ids() {
            let annots = self.annotation_ids(page);
            let kept: Vec<Object> = annots
                .iter()
                .filter(|id| !is_file_annotation(&self.doc, **id))
                .map(|id| Object::Reference(*id))
                .collect();
            if kept.len() < annots.len() {
                removed += annots.len() - kept.len();
                self.doc.get_dictionary_mut(page)?.set("Annots", kept);
            }
        }
        // PDF/A-3 and PDF 2.0 list files as associated with the document or parts of it.
        for object in self.doc.objects.values_mut() {
            match object {
                Object::Dictionary(d) => d.remove(b"AF"),
                Object::Stream(s) => s.dict.remove(b"AF"),
                _ => None,
            };
        }
        self.doc.prune_objects();
        Ok(removed)
    }
}
