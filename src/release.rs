//! Letting go of replaced content.
//!
//! Pages often share one resource dictionary, or inherit it from the page
//! tree. When a page gets new versions of the images and form XObjects it
//! draws, such a dictionary would keep the originals in the file.

use std::collections::HashSet;

use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId};

use crate::forms::{acroform, acroform_mut};
use crate::objects::{
    as_dict, form_content, get_dict, inherited_page_attr, owned_subdict, page_content,
    page_resources,
};
use crate::redact::has_hidden_text;

/// Resource names a content stream uses.
#[derive(Default)]
struct Used {
    xobjects: HashSet<Vec<u8>>,
    properties: HashSet<Vec<u8>>,
}

impl Used {
    /// Add the names used by `content`. False if it cannot be read.
    fn add(&mut self, content: &[u8]) -> bool {
        let Ok(content) = Content::decode(content) else {
            return false;
        };
        for op in content.operations {
            let (names, operand) = match op.operator.as_str() {
                "Do" => (&mut self.xobjects, op.operands.first()),
                "BDC" | "DP" => (&mut self.properties, op.operands.get(1)),
                _ => continue,
            };
            if let Some(Object::Name(name)) = operand {
                names.insert(name.clone());
            }
        }
        true
    }
}

/// All XObjects a page draws, directly or within form XObjects.
pub(crate) fn drawn_xobjects(doc: &Document, page_id: ObjectId) -> HashSet<ObjectId> {
    let mut drawn = HashSet::new();
    let mut todo = vec![(
        page_content(doc, page_id).unwrap_or_default(),
        page_resources(doc, page_id),
    )];
    while let Some((content, resources)) = todo.pop() {
        let mut used = Used::default();
        used.add(&content);
        let xobjects = owned_subdict(doc, &resources, b"XObject");
        for name in used.xobjects {
            let Ok(id) = xobjects.get(&name).and_then(Object::as_reference) else {
                continue;
            };
            if !drawn.insert(id) {
                continue;
            }
            if let Ok(stream) = doc.get_object(id).and_then(Object::as_stream)
                && is_form(&stream.dict)
            {
                let own = get_dict(doc, &stream.dict, b"Resources");
                todo.push((
                    form_content(stream).unwrap_or_default(),
                    own.unwrap_or(&resources).clone(),
                ));
            }
        }
    }
    drawn
}

fn is_form(dict: &Dictionary) -> bool {
    dict.get(b"Subtype")
        .and_then(Object::as_name)
        .is_ok_and(|s| s == b"Form")
}

/// Remove `replaced` XObjects, and property lists holding text, from all
/// resource dictionaries whose content does not use them.
pub(crate) fn release(doc: &mut Document, replaced: &HashSet<ObjectId>) {
    // Give each page its own resources instead of inherited ones.
    let pages: HashSet<ObjectId> = doc.get_pages().into_values().collect();
    for id in &pages {
        let inherited = inherited_page_attr(doc, *id, b"Resources");
        if let (Some(res), Ok(page)) = (inherited, doc.get_dictionary_mut(*id)) {
            page.set("Resources", res);
        }
    }
    for object in doc.objects.values_mut() {
        if let Object::Dictionary(d) = object
            && d.has(b"Kids")
            && d.has(b"Resources")
        {
            d.remove(b"Resources");
        }
    }

    // Forms without resources use those of the page that draws them.
    let mut shared = Used::default();
    for object in doc.objects.values() {
        if let Object::Stream(s) = object
            && is_form(&s.dict)
            && !s.dict.has(b"Resources")
        {
            shared.add(&form_content(s).unwrap_or_default());
        }
    }

    let mut changes = Vec::new();
    for (id, object) in &doc.objects {
        let dict = match object {
            Object::Stream(s) => &s.dict,
            Object::Dictionary(d) => d,
            _ => continue,
        };
        let Some(resources) = get_dict(doc, dict, b"Resources") else {
            continue;
        };
        let mut used = Used::default();
        let stale = stale_names(doc, resources, replaced, &shared);
        if stale.xobjects.is_empty() && stale.properties.is_empty() {
            continue;
        }
        let readable = match object {
            Object::Stream(s) => form_content(s).is_ok_and(|c| used.add(&c)),
            _ if pages.contains(id) => page_content(doc, *id).is_ok_and(|c| used.add(&c)),
            // Glyphs of a Type 3 font.
            _ => get_dict(doc, dict, b"CharProcs").is_none_or(|procs| {
                procs.iter().all(|(_, p)| {
                    p.as_reference()
                        .and_then(|id| doc.get_object(id))
                        .and_then(Object::as_stream)
                        .is_ok_and(|s| form_content(s).is_ok_and(|c| used.add(&c)))
                })
            }),
        };
        if !readable {
            continue;
        }
        if let Some(new) = without(doc, resources, &stale, &used) {
            changes.push((*id, new));
        }
    }
    for (id, resources) in changes {
        match doc.objects.get_mut(&id) {
            Some(Object::Stream(s)) => s.dict.set("Resources", resources),
            Some(Object::Dictionary(d)) => d.set("Resources", resources),
            _ => {}
        }
    }

    // Form field defaults may be the same dictionary, too.
    let none = Used::default();
    let defaults = acroform(doc)
        .and_then(|af| get_dict(doc, af, b"DR"))
        .and_then(|dr| without(doc, dr, &stale_names(doc, dr, replaced, &none), &none));
    if let Some(dr) = defaults
        && let Some(af) = acroform_mut(doc)
    {
        af.set("DR", dr);
    }
}

/// `resources` without the `stale` entries that are not used, if there are any.
fn without(
    doc: &Document,
    resources: &Dictionary,
    stale: &Used,
    used: &Used,
) -> Option<Dictionary> {
    let mut new = None;
    for (key, stale, used) in [
        ("XObject", &stale.xobjects, &used.xobjects),
        ("Properties", &stale.properties, &used.properties),
    ] {
        let mut entries = owned_subdict(doc, resources, key.as_bytes());
        let before = entries.len();
        for name in stale.difference(used) {
            entries.remove(name);
        }
        if entries.len() < before {
            new.get_or_insert_with(|| resources.clone())
                .set(key, entries);
        }
    }
    new
}

/// Names of the entries that should go unless the content uses them.
fn stale_names(
    doc: &Document,
    resources: &Dictionary,
    replaced: &HashSet<ObjectId>,
    shared: &Used,
) -> Used {
    let names = |key: &[u8], keep: &HashSet<Vec<u8>>, test: &dyn Fn(&Object) -> bool| {
        get_dict(doc, resources, key)
            .into_iter()
            .flat_map(|d| d.iter())
            .filter(|(name, value)| !keep.contains(*name) && test(value))
            .map(|(name, _)| name.clone())
            .collect()
    };
    Used {
        xobjects: names(b"XObject", &shared.xobjects, &|o| {
            o.as_reference().is_ok_and(|id| replaced.contains(&id))
        }),
        properties: names(b"Properties", &shared.properties, &|o| {
            as_dict(doc, o).is_some_and(has_hidden_text)
        }),
    }
}
