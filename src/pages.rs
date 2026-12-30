//! Merging, splitting, extracting, reordering, deleting and rotating pages.

use std::collections::HashSet;
use std::ops::RangeInclusive;

use lopdf::{Document, Object, ObjectId};

use crate::attachments::{append_entries, entries};
use crate::document::PdfDocument;
use crate::error::{Error, Result};
use crate::forms::{acroform, ensure_acroform, remove_widgets, terminal_fields};
use crate::objects::{
    as_dict, get, get_dict, inherited_page_attr, object_text, owned_subdict, pages_root_id,
    text_string_obj,
};
use crate::outline::{append_outline, drop_outline_targets, inline_named_dests, source_outline};

const INHERITABLE: [&[u8]; 4] = [b"Resources", b"MediaBox", b"CropBox", b"Rotate"];

/// Copy inherited attributes down to each page so pages can be moved between trees.
fn materialize_inherited(doc: &mut Document) {
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    for id in pages {
        for key in INHERITABLE {
            let has = doc.get_dictionary(id).map(|d| d.has(key)).unwrap_or(true);
            if !has
                && let Some(v) = inherited_page_attr(doc, id, key)
                && let Ok(d) = doc.get_dictionary_mut(id)
            {
                d.set(key.to_vec(), v);
            }
        }
    }
}

fn replace_refs(obj: &mut Object, dropped: &HashSet<ObjectId>) {
    match obj {
        Object::Reference(id) if dropped.contains(id) => *obj = Object::Null,
        Object::Array(a) => a.iter_mut().for_each(|o| replace_refs(o, dropped)),
        Object::Dictionary(d) => d.iter_mut().for_each(|(_, o)| replace_refs(o, dropped)),
        Object::Stream(s) => s
            .dict
            .iter_mut()
            .for_each(|(_, o)| replace_refs(o, dropped)),
        _ => {}
    }
}

impl PdfDocument {
    pub(crate) fn check_pages(&self, pages: &[u32]) -> Result<()> {
        let count = self.page_count();
        match pages.iter().find(|p| **p == 0 || **p > count) {
            Some(p) => Err(Error::PageOutOfRange { page: *p, count }),
            None => Ok(()),
        }
    }

    /// Make `pages` the document's pages, in a flat page tree.
    pub(crate) fn set_page_tree(&mut self, pages: &[ObjectId]) -> Result<()> {
        materialize_inherited(&mut self.doc);
        let root = pages_root_id(&self.doc)?;
        for id in pages {
            self.doc.get_dictionary_mut(*id)?.set("Parent", root);
        }
        {
            let r = self.doc.get_dictionary_mut(root)?;
            r.set(
                "Kids",
                pages
                    .iter()
                    .map(|id| Object::Reference(*id))
                    .collect::<Vec<_>>(),
            );
            r.set("Count", pages.len() as i64);
            for key in INHERITABLE {
                r.remove(key);
            }
        }
        Ok(())
    }

    /// Replace the page list with `order` (1-based numbers; duplicates are ignored).
    /// Pages not listed are removed, with their form fields and bookmarks; links to them become null.
    fn set_page_order(&mut self, order: &[u32]) -> Result<()> {
        self.check_pages(order)?;
        let all = self.doc.get_pages();
        let mut seen = HashSet::new();
        let keep: Vec<ObjectId> = order
            .iter()
            .filter(|p| seen.insert(**p))
            .map(|p| all[p])
            .collect();
        let keep_set: HashSet<ObjectId> = keep.iter().copied().collect();
        let dropped: HashSet<ObjectId> = all
            .values()
            .copied()
            .filter(|id| !keep_set.contains(id))
            .collect();

        // Widgets that live on dropped pages leave the form.
        let kept_annots: HashSet<ObjectId> =
            keep.iter().flat_map(|p| self.annotation_ids(*p)).collect();
        let orphan_widgets: HashSet<ObjectId> = terminal_fields(&self.doc)
            .into_iter()
            .flat_map(|n| n.widgets)
            .filter(|w| !kept_annots.contains(w))
            .collect();

        self.set_page_tree(&keep)?;
        if !orphan_widgets.is_empty() {
            remove_widgets(&mut self.doc, &orphan_widgets)?;
        }
        if !dropped.is_empty() {
            drop_outline_targets(&mut self.doc, &dropped)?;
            for (id, obj) in self.doc.objects.iter_mut() {
                if !dropped.contains(id) {
                    replace_refs(obj, &dropped);
                }
            }
        }
        self.doc.prune_objects();
        Ok(())
    }

    /// A new document containing the given pages (1-based), in the given order.
    pub fn extract_pages(&self, pages: &[u32]) -> Result<PdfDocument> {
        let mut out = self.clone();
        out.set_page_order(pages)?;
        Ok(out)
    }

    /// Split into one document per range, e.g. `&[1..=2, 3..=10]`.
    pub fn split(&self, ranges: &[RangeInclusive<u32>]) -> Result<Vec<PdfDocument>> {
        ranges
            .iter()
            .map(|r| self.extract_pages(&r.clone().collect::<Vec<_>>()))
            .collect()
    }

    /// Split into documents of at most `pages_per_chunk` pages.
    pub fn split_every(&self, pages_per_chunk: u32) -> Result<Vec<PdfDocument>> {
        let n = pages_per_chunk.max(1);
        let count = self.page_count();
        let ranges: Vec<RangeInclusive<u32>> = (0..count.div_ceil(n))
            .map(|i| (i * n + 1)..=((i + 1) * n).min(count))
            .collect();
        self.split(&ranges)
    }

    /// Remove pages (1-based).
    pub fn delete_pages(&mut self, pages: &[u32]) -> Result<()> {
        self.check_pages(pages)?;
        let remove: HashSet<u32> = pages.iter().copied().collect();
        let keep: Vec<u32> = (1..=self.page_count())
            .filter(|p| !remove.contains(p))
            .collect();
        self.set_page_order(&keep)
    }

    /// Reorder pages: `order` lists 1-based page numbers in their new order.
    /// Pages left out are removed.
    pub fn reorder_pages(&mut self, order: &[u32]) -> Result<()> {
        self.set_page_order(order)
    }

    /// Rotate pages clockwise by a multiple of 90 degrees (added to any existing rotation).
    pub fn rotate_pages(&mut self, pages: &[u32], degrees: i32) -> Result<()> {
        if degrees % 90 != 0 {
            return Err(Error::InvalidValue {
                field: "rotation".into(),
                reason: "must be a multiple of 90".into(),
            });
        }
        self.check_pages(pages)?;
        for p in pages {
            let id = self.page_id(*p)?;
            let current = inherited_page_attr(&self.doc, id, b"Rotate")
                .and_then(|o| o.as_i64().ok())
                .unwrap_or(0);
            let new = (current + degrees as i64).rem_euclid(360);
            self.doc.get_dictionary_mut(id)?.set("Rotate", new);
        }
        Ok(())
    }

    /// Append all pages of `other` to this document. Form fields are merged;
    /// top-level fields whose names collide are renamed (`name_2`, `name_3`, ...)
    /// so they keep separate values. Bookmarks and attachments of `other` are added after the existing ones.
    pub fn append(&mut self, other: &PdfDocument) -> Result<()> {
        let mut src = other.doc.clone();
        materialize_inherited(&mut src);
        // Named destinations are looked up in the catalog, which is not copied.
        inline_named_dests(&mut src);
        materialize_inherited(&mut self.doc);
        let start = self
            .doc
            .objects
            .keys()
            .map(|(n, _)| *n)
            .max()
            .unwrap_or(0)
            .max(self.doc.max_id)
            + 1;
        src.renumber_objects_with(start);
        let src_pages: Vec<ObjectId> = src.get_pages().into_values().collect();
        let src_outline = source_outline(&src);
        let src_files = entries(&src);

        // Form data of the source.
        let src_fields: Vec<ObjectId> = acroform(&src)
            .and_then(|af| get(&src, af, b"Fields"))
            .and_then(|f| f.as_array().ok())
            .map(|a| a.iter().filter_map(|o| o.as_reference().ok()).collect())
            .unwrap_or_default();
        let src_dr_fonts = acroform(&src)
            .and_then(|af| get_dict(&src, af, b"DR"))
            .and_then(|dr| get_dict(&src, dr, b"Font"))
            .cloned()
            .unwrap_or_default();
        let src_da = acroform(&src).and_then(|af| af.get(b"DA").ok().cloned());

        let mut names: HashSet<String> = acroform(&self.doc)
            .and_then(|af| get(&self.doc, af, b"Fields"))
            .and_then(|f| f.as_array().ok())
            .map(|a| {
                a.iter()
                    .filter_map(|o| as_dict(&self.doc, o))
                    .filter_map(|d| d.get(b"T").ok().and_then(|t| object_text(&self.doc, t)))
                    .collect()
            })
            .unwrap_or_default();
        for f in &src_fields {
            let Ok(d) = src.get_dictionary_mut(*f) else {
                continue;
            };
            let Some(t) = d.get(b"T").ok().and_then(|t| match t {
                Object::String(b, _) => Some(crate::objects::decode_text_string(b)),
                _ => None,
            }) else {
                continue;
            };
            let mut name = t.clone();
            let mut i = 2;
            while names.contains(&name) {
                name = format!("{t}_{i}");
                i += 1;
            }
            if name != t {
                d.set("T", text_string_obj(&name));
            }
            names.insert(name);
        }

        let src_max = src
            .objects
            .keys()
            .map(|(n, _)| *n)
            .max()
            .unwrap_or(0)
            .max(src.max_id);
        self.doc.objects.extend(std::mem::take(&mut src.objects));
        self.doc.max_id = self.doc.max_id.max(src_max);
        if src.version > self.doc.version {
            self.doc.version = src.version.clone();
        }

        let root = pages_root_id(&self.doc)?;
        for p in &src_pages {
            self.doc.get_dictionary_mut(*p)?.set("Parent", root);
        }
        {
            let r = self.doc.get_dictionary_mut(root)?;
            let mut kids = r
                .get(b"Kids")
                .and_then(Object::as_array)
                .cloned()
                .unwrap_or_default();
            kids.extend(src_pages.iter().map(|id| Object::Reference(*id)));
            r.set("Kids", kids);
            let count = r.get(b"Count").and_then(Object::as_i64).unwrap_or(0);
            r.set("Count", count + src_pages.len() as i64);
        }

        append_entries(&mut self.doc, src_files)?;
        if let Some(outline) = src_outline {
            append_outline(&mut self.doc, outline)?;
        }

        if !src_fields.is_empty() {
            let existing_dr = acroform(&self.doc)
                .and_then(|af| get_dict(&self.doc, af, b"DR"))
                .cloned()
                .unwrap_or_default();
            let mut fonts = owned_subdict(&self.doc, &existing_dr, b"Font");
            for (k, v) in src_dr_fonts.iter() {
                if !fonts.has(k) {
                    fonts.set(k.clone(), v.clone());
                }
            }
            let af = ensure_acroform(&mut self.doc)?;
            let mut fields = af
                .get(b"Fields")
                .and_then(Object::as_array)
                .cloned()
                .unwrap_or_default();
            fields.extend(src_fields.iter().map(|id| Object::Reference(*id)));
            af.set("Fields", fields);
            let mut dr = existing_dr;
            dr.set("Font", fonts);
            af.set("DR", dr);
            if !af.has(b"DA")
                && let Some(da) = src_da
            {
                af.set("DA", da);
            }
            af.remove(b"XFA");
        }
        self.doc.prune_objects();
        Ok(())
    }

    /// Concatenate documents into one.
    pub fn merge<I>(documents: I) -> Result<PdfDocument>
    where
        I: IntoIterator<Item = PdfDocument>,
    {
        let mut iter = documents.into_iter();
        let mut first = iter.next().ok_or_else(|| Error::InvalidValue {
            field: "documents".into(),
            reason: "nothing to merge".into(),
        })?;
        for doc in iter {
            first.append(&doc)?;
        }
        Ok(first)
    }
}
