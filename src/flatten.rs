//! Form flattening: draw each widget's appearance into the page and remove the field.

use std::collections::{BTreeMap, HashSet};

use lopdf::{Object, ObjectId};

use crate::document::PdfDocument;
use crate::error::{Error, Result};
use crate::forms::{
    FieldKind, FieldValue, Node, acroform, field_kind, remove_widgets, terminal_fields,
};
use crate::geometry::{Matrix, Rect};
use crate::objects::wrap_page_content;
use crate::objects::{
    as_dict, catalog_id, fmt_num, get, get_dict, owned_subdict, page_resources, rect_of, resolve,
    unique_name,
};

const F_INVISIBLE: i64 = 1;
const F_HIDDEN: i64 = 1 << 1;
const F_NO_VIEW: i64 = 1 << 5;

impl PdfDocument {
    /// Flatten every field except signature fields: their current appearance
    /// becomes ordinary page content and the fields are removed. When no
    /// fields remain, the AcroForm is removed.
    ///
    /// Fails if a value contains characters that cannot be drawn. A
    /// [fallback font](PdfDocument::set_fallback_font) that has them solves this.
    pub fn flatten_form(&mut self) -> Result<()> {
        let nodes: Vec<Node> = terminal_fields(&self.doc)
            .into_iter()
            .filter(|n| field_kind(&self.doc, n.id) != FieldKind::Signature)
            .collect();
        self.flatten_nodes(nodes)
    }

    /// Flatten only the named fields.
    pub fn flatten_fields(&mut self, names: &[&str]) -> Result<()> {
        let all = terminal_fields(&self.doc);
        let mut nodes = Vec::new();
        for name in names {
            let node = all
                .iter()
                .find(|n| n.name == *name)
                .ok_or_else(|| Error::FieldNotFound((*name).into()))?;
            nodes.push(node.clone());
        }
        self.flatten_nodes(nodes)
    }

    fn refresh_appearances(&mut self, nodes: &[Node]) -> Result<()> {
        let need = acroform(&self.doc)
            .and_then(|af| get(&self.doc, af, b"NeedAppearances"))
            .and_then(|o| o.as_bool().ok())
            .unwrap_or(false);
        let fields = self.fields().unwrap_or_default();
        for node in nodes {
            let kind = field_kind(&self.doc, node.id);
            if !matches!(
                kind,
                FieldKind::Text | FieldKind::ComboBox | FieldKind::ListBox
            ) {
                continue;
            }
            let missing_ap = node.widgets.iter().any(|w| {
                self.doc
                    .get_dictionary(*w)
                    .map(|d| !d.has(b"AP"))
                    .unwrap_or(false)
            });
            if !(need || missing_ap) {
                continue;
            }
            if let Some(value) = fields
                .iter()
                .find(|f| f.name == node.name)
                .and_then(|f| f.value.clone())
            {
                let value = match value {
                    FieldValue::Many(v) if kind != FieldKind::ListBox => {
                        FieldValue::Text(v.join(", "))
                    }
                    v => v,
                };
                // Other errors mean the stored value is invalid; keep what is there.
                if let Ok(false) = self.set_field_value(&node.name, value) {
                    return Err(Error::InvalidValue {
                        field: node.name.clone(),
                        reason: "contains characters that the available fonts cannot show; \
                                 set a fallback font before flattening"
                            .into(),
                    });
                }
            }
        }
        if need && let Some(af) = crate::forms::acroform_mut(&mut self.doc) {
            af.remove(b"NeedAppearances");
        }
        Ok(())
    }

    fn flatten_nodes(&mut self, nodes: Vec<Node>) -> Result<()> {
        if nodes.is_empty() {
            return Ok(());
        }
        self.refresh_appearances(&nodes)?;
        let widgets: HashSet<ObjectId> = nodes
            .iter()
            .flat_map(|n| n.widgets.iter().copied())
            .collect();
        let pages = crate::forms::widget_pages(self);
        let mut by_page: BTreeMap<ObjectId, Vec<ObjectId>> = BTreeMap::new();
        for w in &widgets {
            if let Some(p) = pages.get(w) {
                by_page.entry(*p).or_default().push(*w);
            }
        }
        for (page_id, ws) in by_page {
            self.flatten_page(page_id, &ws)?;
        }
        remove_widgets(&mut self.doc, &widgets)?;

        let empty = acroform(&self.doc)
            .and_then(|af| get(&self.doc, af, b"Fields"))
            .and_then(|f| f.as_array().ok())
            .is_none_or(|a| a.is_empty());
        if empty {
            let cat = catalog_id(&self.doc)?;
            self.doc.get_dictionary_mut(cat)?.remove(b"AcroForm");
        }
        self.doc.prune_objects();
        Ok(())
    }

    fn flatten_page(&mut self, page_id: ObjectId, widgets: &[ObjectId]) -> Result<()> {
        // Keep annotation order stable for deterministic output.
        let order = self.annotation_ids(page_id);
        let mut widgets: Vec<ObjectId> = widgets.to_vec();
        widgets.sort_by_key(|w| order.iter().position(|a| a == w).unwrap_or(usize::MAX));

        let mut resources = page_resources(&self.doc, page_id);
        let mut xobjects = owned_subdict(&self.doc, &resources, b"XObject");
        let dr = acroform(&self.doc)
            .and_then(|af| get_dict(&self.doc, af, b"DR"))
            .cloned();
        let mut ops = String::new();

        for w in &widgets {
            let Some((ap_id, cm)) = self.appearance_placement(*w, dr.as_ref())? else {
                continue;
            };
            let name = unique_name(&xobjects, "FlatF");
            xobjects.set(name.clone(), ap_id);
            ops += &format!(
                "q {} {} {} {} {} {} cm /{name} Do Q\n",
                fmt_num(cm.a),
                fmt_num(cm.b),
                fmt_num(cm.c),
                fmt_num(cm.d),
                fmt_num(cm.e),
                fmt_num(cm.f)
            );
        }

        resources.set("XObject", xobjects);
        wrap_page_content(&mut self.doc, page_id, "", &ops)?;

        let remaining: Vec<Object> = order
            .iter()
            .filter(|a| !widgets.contains(a))
            .map(|a| Object::Reference(*a))
            .collect();
        let page = self.doc.get_dictionary_mut(page_id)?;
        page.set("Resources", resources);
        if remaining.is_empty() {
            page.remove(b"Annots");
        } else {
            page.set("Annots", remaining);
        }
        Ok(())
    }

    /// The appearance XObject to draw for a widget and the matrix placing it on the page.
    fn appearance_placement(
        &mut self,
        widget: ObjectId,
        dr: Option<&lopdf::Dictionary>,
    ) -> Result<Option<(ObjectId, Matrix)>> {
        let doc = &self.doc;
        let w = doc.get_dictionary(widget)?;
        let flags = w.get(b"F").and_then(Object::as_i64).unwrap_or(0);
        if flags & (F_INVISIBLE | F_HIDDEN | F_NO_VIEW) != 0 {
            return Ok(None);
        }
        let Some(rect) = w.get(b"Rect").ok().and_then(|r| rect_of(doc, r)) else {
            return Ok(None);
        };
        let Some(normal) = w
            .get(b"AP")
            .ok()
            .and_then(|ap| as_dict(doc, ap))
            .and_then(|ap| ap.get(b"N").ok())
        else {
            return Ok(None);
        };
        // Pick the stream: directly, or by appearance state for buttons.
        let chosen: Object = match resolve(doc, normal) {
            Object::Stream(_) => normal.clone(),
            Object::Dictionary(states) => {
                let Some(state) = w.get(b"AS").ok().and_then(|s| s.as_name().ok()) else {
                    return Ok(None);
                };
                match states.get(state) {
                    Ok(o) => o.clone(),
                    Err(_) => return Ok(None),
                }
            }
            _ => return Ok(None),
        };
        let Object::Stream(stream) = resolve(doc, &chosen) else {
            return Ok(None);
        };
        let bbox = stream
            .dict
            .get(b"BBox")
            .ok()
            .and_then(|b| rect_of(doc, b))
            .unwrap_or(Rect::new(0.0, 0.0, rect.width(), rect.height()));
        let matrix = stream
            .dict
            .get(b"Matrix")
            .ok()
            .and_then(|m| resolve(doc, m).as_array().ok())
            .and_then(|a| Matrix::from_operands(&crate::objects::nums(doc, a)))
            .unwrap_or_default();
        let t = matrix.apply_rect(&bbox);
        if t.width() <= 0.0 || t.height() <= 0.0 {
            return Ok(None);
        }
        // ISO 32000-1, 12.5.5: map the transformed bbox onto the annotation rectangle.
        let sx = rect.width() / t.width();
        let sy = rect.height() / t.height();
        let cm = Matrix::new(sx, 0.0, 0.0, sy, rect.x0 - t.x0 * sx, rect.y0 - t.y0 * sy);

        let needs_resources = !stream.dict.has(b"Resources") && dr.is_some();
        let direct = chosen.as_reference().is_err();
        let id = if needs_resources || direct {
            let mut s = stream.clone();
            if needs_resources && let Some(dr) = dr {
                s.dict.set("Resources", dr.clone());
            }
            self.doc.add_object(s)
        } else {
            chosen.as_reference()?
        };
        Ok(Some((id, cm)))
    }
}
