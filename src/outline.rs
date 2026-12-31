//! Bookmarks (the document outline).

use std::collections::{HashMap, HashSet};

use lopdf::{Dictionary, Document, Object, ObjectId, dictionary};

use crate::document::PdfDocument;
use crate::error::Result;
use crate::objects::{
    as_dict, catalog_id, get, get_array, get_dict, object_text, resolve, text_string_obj,
};

const MAX_DEPTH: usize = 32;

/// An entry in the bookmarks panel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bookmark {
    pub title: String,
    /// 1-based target page. `None` for entries without a target in this
    /// document, such as plain headings and web links.
    pub page: Option<u32>,
    pub children: Vec<Bookmark>,
}

impl Bookmark {
    pub fn new(title: impl Into<String>, page: u32) -> Self {
        Bookmark {
            title: title.into(),
            page: Some(page),
            children: Vec::new(),
        }
    }

    /// Add a nested entry.
    pub fn child(mut self, child: Bookmark) -> Self {
        self.children.push(child);
        self
    }
}

fn outline_root(doc: &Document) -> Option<ObjectId> {
    let cat = doc.get_dictionary(catalog_id(doc).ok()?).ok()?;
    let id = cat.get(b"Outlines").and_then(Object::as_reference).ok()?;
    doc.get_dictionary(id).ok().map(|_| id)
}

/// The outline items directly below `parent`. `seen` guards against cyclic links.
fn items(doc: &Document, parent: ObjectId, seen: &mut HashSet<ObjectId>) -> Vec<ObjectId> {
    let link = |id: ObjectId, key: &[u8]| {
        doc.get_dictionary(id)
            .and_then(|d| d.get(key))
            .and_then(Object::as_reference)
            .ok()
    };
    let mut out = Vec::new();
    let mut next = link(parent, b"First");
    while let Some(id) = next {
        if doc.get_dictionary(id).is_err() || !seen.insert(id) {
            break;
        }
        out.push(id);
        next = link(id, b"Next");
    }
    out
}

/// Look a key up in a name tree. Visits each node once.
fn name_tree<'a>(
    doc: &'a Document,
    node: &'a Dictionary,
    key: &[u8],
    depth: usize,
    seen: &mut HashSet<ObjectId>,
) -> Option<&'a Object> {
    if let Some(names) = get_array(doc, node, b"Names") {
        for pair in names.as_chunks::<2>().0 {
            if matches!(resolve(doc, &pair[0]), Object::String(s, _) if s == key) {
                return Some(resolve(doc, &pair[1]));
            }
        }
    }
    if depth == 0 {
        return None;
    }
    get_array(doc, node, b"Kids")?.iter().find_map(|k| {
        let new = k.as_reference().map_or(true, |id| seen.insert(id));
        let kid = as_dict(doc, k).filter(|_| new)?;
        name_tree(doc, kid, key, depth - 1, seen)
    })
}

/// Resolve a destination (explicit or named) to its explicit array.
fn explicit_dest<'a>(doc: &'a Document, dest: &'a Object) -> Option<&'a Vec<Object>> {
    let cat = doc.get_dictionary(catalog_id(doc).ok()?).ok()?;
    let target = match resolve(doc, dest) {
        Object::Array(a) => return Some(a),
        Object::Name(n) => get(doc, get_dict(doc, cat, b"Dests")?, n)?,
        Object::String(s, _) => {
            let tree = get_dict(doc, get_dict(doc, cat, b"Names")?, b"Dests")?;
            name_tree(doc, tree, s, MAX_DEPTH, &mut HashSet::new())?
        }
        _ => return None,
    };
    match target {
        Object::Array(a) => Some(a),
        Object::Dictionary(d) => get_array(doc, d, b"D"),
        _ => None,
    }
}

/// The destination of an outline item, from `/Dest` or a go-to action.
fn item_dest<'a>(doc: &'a Document, item: &'a Dictionary) -> Option<&'a Object> {
    if let Ok(d) = item.get(b"Dest") {
        return Some(d);
    }
    let action = get_dict(doc, item, b"A")?;
    is_goto(action).then(|| action.get(b"D").ok())?
}

fn is_goto(action: &Dictionary) -> bool {
    action
        .get(b"S")
        .and_then(Object::as_name)
        .is_ok_and(|s| s == b"GoTo")
}

fn dest_page(doc: &Document, item: ObjectId) -> Option<ObjectId> {
    let dest = item_dest(doc, doc.get_dictionary(item).ok()?)?;
    explicit_dest(doc, dest)?.first()?.as_reference().ok()
}

/// Replace named destinations in outline items, links and go-to actions by
/// explicit ones, so that they survive without the document's name tree.
pub(crate) fn inline_named_dests(doc: &mut Document) {
    fn fix(doc: &Document, dict: &Dictionary) -> Option<Dictionary> {
        let mut out = None;
        let mut replace = |key: &str, value: Object| {
            out.get_or_insert_with(|| dict.clone()).set(key, value);
        };
        let named = |o: &Object| matches!(resolve(doc, o), Object::Name(_) | Object::String(..));
        let is_link = dict
            .get(b"Subtype")
            .and_then(Object::as_name)
            .is_ok_and(|s| s == b"Link");
        let key = if is_goto(dict) {
            Some("D")
        } else if is_link || dict.has(b"Title") {
            Some("Dest")
        } else {
            None
        };
        if let Some(key) = key
            && let Ok(dest) = dict.get(key.as_bytes())
            && named(dest)
            && let Some(array) = explicit_dest(doc, dest)
        {
            replace(key, Object::Array(array.clone()));
        }
        if let Ok(Object::Dictionary(action)) = dict.get(b"A")
            && is_goto(action)
            && let Some(action) = fix(doc, action)
        {
            replace("A", Object::Dictionary(action));
        }
        out
    }
    let fixed: Vec<(ObjectId, Dictionary)> = doc
        .objects
        .iter()
        .filter_map(|(id, o)| Some((*id, fix(doc, o.as_dict().ok()?)?)))
        .collect();
    for (id, dict) in fixed {
        doc.objects.insert(id, Object::Dictionary(dict));
    }
}

/// Link `children` below `parent`. Sets everything but `/Count`.
fn link_children(doc: &mut Document, parent: ObjectId, children: &[ObjectId]) -> Result<()> {
    for (i, id) in children.iter().enumerate() {
        let d = doc.get_dictionary_mut(*id)?;
        d.set("Parent", parent);
        d.remove(b"Prev");
        d.remove(b"Next");
        if i > 0 {
            d.set("Prev", children[i - 1]);
        }
        if let Some(next) = children.get(i + 1) {
            d.set("Next", *next);
        }
    }
    let p = doc.get_dictionary_mut(parent)?;
    if let (Some(first), Some(last)) = (children.first(), children.last()) {
        p.set("First", *first);
        p.set("Last", *last);
    } else {
        p.remove(b"First");
        p.remove(b"Last");
        p.remove(b"Count");
    }
    Ok(())
}

fn is_open(doc: &Document, item: ObjectId) -> bool {
    doc.get_dictionary(item)
        .and_then(|d| d.get(b"Count"))
        .and_then(Object::as_i64)
        .is_ok_and(|c| c > 0)
}

/// Set `/Count` on `id` for `visible` entries that show when it is open.
fn set_count(doc: &mut Document, id: ObjectId, visible: i64, open: bool) -> Result<()> {
    if visible > 0 {
        doc.get_dictionary_mut(id)?
            .set("Count", if open { visible } else { -visible });
    }
    Ok(())
}

/// Remove outline entries that point to `dropped` pages. Entries with
/// remaining children are kept as headings.
pub(crate) fn drop_outline_targets(doc: &mut Document, dropped: &HashSet<ObjectId>) -> Result<()> {
    /// Returns the number of entries visible below `parent` when it is open.
    fn walk(
        doc: &mut Document,
        parent: ObjectId,
        dropped: &HashSet<ObjectId>,
        seen: &mut HashSet<ObjectId>,
        depth: usize,
    ) -> Result<i64> {
        let mut kept = Vec::new();
        let mut visible = 0;
        for id in items(doc, parent, seen) {
            let below = if depth > 0 {
                let open = is_open(doc, id);
                let n = walk(doc, id, dropped, seen, depth - 1)?;
                set_count(doc, id, n, open)?;
                if open { n } else { 0 }
            } else {
                0
            };
            if dest_page(doc, id).is_some_and(|p| dropped.contains(&p)) {
                let d = doc.get_dictionary_mut(id)?;
                if !d.has(b"First") {
                    continue;
                }
                d.remove(b"Dest");
                d.remove(b"A");
            }
            kept.push(id);
            visible += 1 + below;
        }
        link_children(doc, parent, &kept)?;
        Ok(visible)
    }
    let Some(root) = outline_root(doc) else {
        return Ok(());
    };
    let visible = walk(doc, root, dropped, &mut HashSet::from([root]), MAX_DEPTH)?;
    if visible == 0 {
        let cat = catalog_id(doc)?;
        doc.get_dictionary_mut(cat)?.remove(b"Outlines");
        return Ok(());
    }
    set_count(doc, root, visible, true)
}

/// Append the outline below `src_root` (an object already in `doc`) to the document's own.
pub(crate) fn append_outline(doc: &mut Document, src_root: ObjectId) -> Result<()> {
    let Some(root) = outline_root(doc) else {
        let cat = catalog_id(doc)?;
        doc.get_dictionary_mut(cat)?.set("Outlines", src_root);
        return Ok(());
    };
    let mut seen = HashSet::from([root, src_root]);
    let mut all = items(doc, root, &mut seen);
    all.extend(items(doc, src_root, &mut seen));
    let count = |id| {
        doc.get_dictionary(id)
            .and_then(|d| d.get(b"Count"))
            .and_then(Object::as_i64)
            .unwrap_or(0)
            .max(0)
    };
    let visible = (count(root) + count(src_root)).max(all.len() as i64);
    link_children(doc, root, &all)?;
    set_count(doc, root, visible, true)
}

pub(crate) fn source_outline(doc: &Document) -> Option<ObjectId> {
    outline_root(doc).filter(|r| !items(doc, *r, &mut HashSet::new()).is_empty())
}

impl PdfDocument {
    /// The document's bookmarks.
    pub fn bookmarks(&self) -> Vec<Bookmark> {
        fn read(
            doc: &Document,
            parent: ObjectId,
            pages: &HashMap<ObjectId, u32>,
            seen: &mut HashSet<ObjectId>,
            depth: usize,
        ) -> Vec<Bookmark> {
            items(doc, parent, seen)
                .into_iter()
                .map(|id| Bookmark {
                    title: doc
                        .get_dictionary(id)
                        .ok()
                        .and_then(|d| object_text(doc, d.get(b"Title").ok()?))
                        .unwrap_or_default(),
                    page: dest_page(doc, id).and_then(|p| pages.get(&p).copied()),
                    children: if depth > 0 {
                        read(doc, id, pages, seen, depth - 1)
                    } else {
                        Vec::new()
                    },
                })
                .collect()
        }
        let Some(root) = outline_root(&self.doc) else {
            return Vec::new();
        };
        let pages = self
            .doc
            .get_pages()
            .into_iter()
            .map(|(n, id)| (id, n))
            .collect();
        read(
            &self.doc,
            root,
            &pages,
            &mut HashSet::from([root]),
            MAX_DEPTH,
        )
    }

    /// Replace all bookmarks. An empty slice removes the outline.
    ///
    /// Formatting, zoom levels and web links of existing bookmarks are not
    /// part of [`Bookmark`], so reading and writing them back drops those.
    pub fn set_bookmarks(&mut self, bookmarks: &[Bookmark]) -> Result<()> {
        fn check(doc: &PdfDocument, list: &[Bookmark]) -> Result<()> {
            for b in list {
                if let Some(p) = b.page {
                    doc.page_id(p)?;
                }
                check(doc, &b.children)?;
            }
            Ok(())
        }
        fn write(
            doc: &mut Document,
            parent: ObjectId,
            list: &[Bookmark],
            pages: &std::collections::BTreeMap<u32, ObjectId>,
        ) -> Result<()> {
            let mut ids = Vec::with_capacity(list.len());
            for b in list {
                let mut d = dictionary! { "Title" => text_string_obj(&b.title) };
                if let Some(page) = b.page {
                    // Top of the page, keeping the reader's zoom level.
                    d.set(
                        "Dest",
                        vec![
                            pages[&page].into(),
                            "XYZ".into(),
                            Object::Null,
                            Object::Null,
                            Object::Null,
                        ],
                    );
                }
                let id = doc.add_object(d);
                write(doc, id, &b.children, pages)?;
                set_count(doc, id, b.children.len() as i64, false)?;
                ids.push(id);
            }
            link_children(doc, parent, &ids)
        }
        check(self, bookmarks)?;
        let cat = catalog_id(&self.doc)?;
        if bookmarks.is_empty() {
            self.doc.get_dictionary_mut(cat)?.remove(b"Outlines");
        } else {
            let pages = self.doc.get_pages();
            let root = self.doc.add_object(dictionary! { "Type" => "Outlines" });
            write(&mut self.doc, root, bookmarks, &pages)?;
            set_count(&mut self.doc, root, bookmarks.len() as i64, true)?;
            self.doc.get_dictionary_mut(cat)?.set("Outlines", root);
        }
        self.doc.prune_objects();
        Ok(())
    }
}
