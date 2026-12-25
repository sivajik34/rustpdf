//! AcroForm inspection and filling.
//!
//! ```no_run
//! use rustpdf::{FieldValue, PdfDocument};
//!
//! let mut doc = PdfDocument::open("w9.pdf")?;
//! for field in doc.fields()? {
//!     println!("{} ({:?}) = {:?}", field.name, field.kind, field.value);
//! }
//! doc.fill_form([
//!     ("name", FieldValue::from("Jane Doe")),
//!     ("agree", true.into()),
//! ])?;
//! doc.save("w9-filled.pdf")?;
//! # Ok::<(), rustpdf::Error>(())
//! ```

mod appearance;

use std::collections::{HashMap, HashSet};

use lopdf::{Dictionary, Document, Object, ObjectId};

pub(crate) use appearance::render_button_states;
use appearance::{ApParams, ChoiceList, render_text_like};

use crate::document::PdfDocument;
use crate::error::{Error, FieldKindName, Result};
use crate::geometry::Rect;
use crate::objects::{
    as_dict, catalog_id, decode_text_string, get, object_text, rect_of, resolve, text_string_obj,
};

// Field flags (ISO 32000-1, tables 221, 226, 228, 230).
pub(crate) const FF_READ_ONLY: u32 = 1;
pub(crate) const FF_REQUIRED: u32 = 1 << 1;
pub(crate) const FF_MULTILINE: u32 = 1 << 12;
pub(crate) const FF_PASSWORD: u32 = 1 << 13;
pub(crate) const FF_RADIO: u32 = 1 << 15;
pub(crate) const FF_PUSHBUTTON: u32 = 1 << 16;
pub(crate) const FF_COMBO: u32 = 1 << 17;
pub(crate) const FF_EDIT: u32 = 1 << 18;
pub(crate) const FF_MULTI_SELECT: u32 = 1 << 21;
pub(crate) const FF_COMB: u32 = 1 << 24;

/// The kind of a form field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FieldKind {
    Text,
    Checkbox,
    Radio,
    PushButton,
    ComboBox,
    ListBox,
    Signature,
    Unknown,
}

impl FieldKind {
    pub(crate) fn display(self) -> FieldKindName {
        FieldKindName(match self {
            FieldKind::Text => "text",
            FieldKind::Checkbox => "checkbox",
            FieldKind::Radio => "radio button",
            FieldKind::PushButton => "push button",
            FieldKind::ComboBox => "combo box",
            FieldKind::ListBox => "list box",
            FieldKind::Signature => "signature",
            FieldKind::Unknown => "unknown",
        })
    }
}

/// A value to put into, or read from, a form field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    /// Text for text fields and combo boxes; an option for radio groups, choices and
    /// multi-state checkboxes; `"Off"` clears a button.
    Text(String),
    /// Checked/unchecked for checkboxes (`false` also clears a radio group).
    Bool(bool),
    /// Several selected options of a multi-select list box.
    Many(Vec<String>),
}

impl From<&str> for FieldValue {
    fn from(s: &str) -> Self {
        FieldValue::Text(s.to_string())
    }
}
impl From<String> for FieldValue {
    fn from(s: String) -> Self {
        FieldValue::Text(s)
    }
}
impl From<&String> for FieldValue {
    fn from(s: &String) -> Self {
        FieldValue::Text(s.clone())
    }
}
impl From<bool> for FieldValue {
    fn from(b: bool) -> Self {
        FieldValue::Bool(b)
    }
}
impl From<Vec<String>> for FieldValue {
    fn from(v: Vec<String>) -> Self {
        FieldValue::Many(v)
    }
}
impl From<Vec<&str>> for FieldValue {
    fn from(v: Vec<&str>) -> Self {
        FieldValue::Many(v.into_iter().map(String::from).collect())
    }
}

/// A form field, as reported by [`PdfDocument::fields`].
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// Fully qualified name (`parent.child`), the key used to fill the field.
    pub name: String,
    pub kind: FieldKind,
    /// Current value, if any.
    pub value: Option<FieldValue>,
    /// For choices: the export values. For checkboxes and radio groups: the "on" state names.
    pub options: Vec<String>,
    /// For choices: the displayed labels (same order as `options`).
    pub option_labels: Vec<String>,
    pub read_only: bool,
    pub required: bool,
    pub max_len: Option<usize>,
    /// Raw `/Ff` flags.
    pub flags: u32,
    /// Where the field's widgets are: (1-based page, rectangle).
    pub widgets: Vec<(u32, Rect)>,
}

/// A terminal field node and its widget annotations.
#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub id: ObjectId,
    pub name: String,
    pub widgets: Vec<ObjectId>,
}

pub(crate) fn acroform(doc: &Document) -> Option<&Dictionary> {
    let cat = doc.get_dictionary(catalog_id(doc).ok()?).ok()?;
    cat.get(b"AcroForm").ok().and_then(|o| as_dict(doc, o))
}

/// Mutable access to the AcroForm dictionary, whether it is inline in the catalog or indirect.
pub(crate) fn acroform_mut(doc: &mut Document) -> Option<&mut Dictionary> {
    let cat_id = catalog_id(doc).ok()?;
    let reference = doc
        .get_dictionary(cat_id)
        .ok()?
        .get(b"AcroForm")
        .ok()?
        .as_reference()
        .ok();
    match reference {
        Some(id) => doc.get_dictionary_mut(id).ok(),
        None => doc
            .get_dictionary_mut(cat_id)
            .ok()?
            .get_mut(b"AcroForm")
            .ok()?
            .as_dict_mut()
            .ok(),
    }
}

/// Make sure the document has an AcroForm and return it mutably.
pub(crate) fn ensure_acroform(doc: &mut Document) -> Result<&mut Dictionary> {
    if acroform(doc).is_none() {
        let id = doc.add_object(lopdf::dictionary! { "Fields" => Vec::<Object>::new() });
        let cat = catalog_id(doc)?;
        doc.get_dictionary_mut(cat)?.set("AcroForm", id);
    }
    acroform_mut(doc).ok_or_else(|| crate::error::malformed("cannot access AcroForm"))
}

pub(crate) fn remove_xfa(doc: &mut Document) {
    if let Some(af) = acroform_mut(doc) {
        af.remove(b"XFA");
    }
}

fn top_level_fields(doc: &Document) -> Vec<ObjectId> {
    acroform(doc)
        .and_then(|af| get(doc, af, b"Fields"))
        .and_then(|f| f.as_array().ok())
        .map(|a| a.iter().filter_map(|o| o.as_reference().ok()).collect())
        .unwrap_or_default()
}

fn kids_of(doc: &Document, d: &Dictionary) -> Vec<ObjectId> {
    get(doc, d, b"Kids")
        .and_then(|k| k.as_array().ok())
        .map(|a| a.iter().filter_map(|o| o.as_reference().ok()).collect())
        .unwrap_or_default()
}

/// All terminal fields of the form, in document order.
pub(crate) fn terminal_fields(doc: &Document) -> Vec<Node> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for id in top_level_fields(doc) {
        walk(doc, id, "", &mut out, &mut seen, 0);
    }
    out
}

fn walk(
    doc: &Document,
    id: ObjectId,
    prefix: &str,
    out: &mut Vec<Node>,
    seen: &mut HashSet<ObjectId>,
    depth: usize,
) {
    if depth > 32 || !seen.insert(id) {
        return;
    }
    let Ok(d) = doc.get_dictionary(id) else {
        return;
    };
    let name = match d.get(b"T").ok().and_then(|t| object_text(doc, t)) {
        Some(t) if prefix.is_empty() => t,
        Some(t) => format!("{prefix}.{t}"),
        None => prefix.to_string(),
    };
    let kids = kids_of(doc, d);
    let (fields, widgets): (Vec<ObjectId>, Vec<ObjectId>) = kids.into_iter().partition(|k| {
        doc.get_dictionary(*k)
            .map(|kd| kd.has(b"T"))
            .unwrap_or(false)
    });
    if fields.is_empty() {
        let widgets = if widgets.is_empty() {
            vec![id]
        } else {
            widgets
        };
        out.push(Node { id, name, widgets });
        return;
    }
    if !widgets.is_empty() {
        out.push(Node {
            id,
            name: name.clone(),
            widgets,
        });
    }
    for k in fields {
        walk(doc, k, &name, out, seen, depth + 1);
    }
}

/// An inheritable field attribute (walks `/Parent`).
pub(crate) fn inherited<'a>(doc: &'a Document, id: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut cur = id;
    for _ in 0..32 {
        let d = doc.get_dictionary(cur).ok()?;
        if let Some(v) = get(doc, d, key) {
            return Some(v);
        }
        cur = d.get(b"Parent").and_then(Object::as_reference).ok()?;
    }
    None
}

pub(crate) fn field_flags(doc: &Document, id: ObjectId) -> u32 {
    inherited(doc, id, b"Ff")
        .and_then(|o| o.as_i64().ok())
        .unwrap_or(0) as u32
}

pub(crate) fn field_kind(doc: &Document, id: ObjectId) -> FieldKind {
    let ff = field_flags(doc, id);
    match inherited(doc, id, b"FT").and_then(|o| o.as_name().ok()) {
        Some(b"Tx") => FieldKind::Text,
        Some(b"Btn") if ff & FF_PUSHBUTTON != 0 => FieldKind::PushButton,
        Some(b"Btn") if ff & FF_RADIO != 0 => FieldKind::Radio,
        Some(b"Btn") => FieldKind::Checkbox,
        Some(b"Ch") if ff & FF_COMBO != 0 => FieldKind::ComboBox,
        Some(b"Ch") => FieldKind::ListBox,
        Some(b"Sig") => FieldKind::Signature,
        _ => FieldKind::Unknown,
    }
}

/// Choice options as (export value, label).
pub(crate) fn choice_options(doc: &Document, id: ObjectId) -> Vec<(String, String)> {
    let Some(Object::Array(opts)) = inherited(doc, id, b"Opt") else {
        return Vec::new();
    };
    opts.iter()
        .filter_map(|o| match resolve(doc, o) {
            Object::Array(pair) if pair.len() >= 2 => {
                Some((object_text(doc, &pair[0])?, object_text(doc, &pair[1])?))
            }
            other => object_text(doc, other).map(|s| (s.clone(), s)),
        })
        .collect()
}

/// "On" appearance state names of a widget.
pub(crate) fn on_states(doc: &Document, widget: ObjectId) -> Vec<String> {
    let Ok(w) = doc.get_dictionary(widget) else {
        return Vec::new();
    };
    let normal = w
        .get(b"AP")
        .ok()
        .and_then(|ap| as_dict(doc, ap))
        .and_then(|ap| ap.get(b"N").ok())
        .map(|n| resolve(doc, n));
    match normal {
        Some(Object::Dictionary(n)) => n
            .iter()
            .map(|(k, _)| String::from_utf8_lossy(k).into_owned())
            .filter(|k| k != "Off")
            .collect(),
        _ => Vec::new(),
    }
}

fn button_options(doc: &Document, node: &Node) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in &node.widgets {
        for s in on_states(doc, *w) {
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    out
}

fn read_value(doc: &Document, node: &Node, kind: FieldKind) -> Option<FieldValue> {
    let v = inherited(doc, node.id, b"V")?;
    match kind {
        FieldKind::Checkbox => match v {
            Object::Name(n) => Some(FieldValue::Bool(n != b"Off")),
            _ => None,
        },
        FieldKind::Radio => match v {
            Object::Name(n) if n != b"Off" => {
                Some(FieldValue::Text(String::from_utf8_lossy(n).into_owned()))
            }
            _ => None,
        },
        FieldKind::ListBox | FieldKind::ComboBox => match v {
            Object::Array(a) => Some(FieldValue::Many(
                a.iter().filter_map(|o| object_text(doc, o)).collect(),
            )),
            other => object_text(doc, other).map(FieldValue::Text),
        },
        FieldKind::Text => match v {
            Object::String(b, _) => Some(FieldValue::Text(decode_text_string(b))),
            Object::Stream(s) => Some(FieldValue::Text(decode_text_string(
                &crate::objects::stream_data(s),
            ))),
            _ => None,
        },
        _ => None,
    }
}

/// Map widget id → page id for every annotation on every page.
pub(crate) fn widget_pages(doc: &PdfDocument) -> HashMap<ObjectId, ObjectId> {
    let mut map = HashMap::new();
    for page_id in doc.page_ids() {
        for a in doc.annotation_ids(page_id) {
            map.insert(a, page_id);
        }
    }
    map
}

impl PdfDocument {
    /// True if the document has an interactive form.
    pub fn has_form(&self) -> bool {
        acroform(&self.doc).is_some()
    }

    /// List all fields of the interactive form (empty if there is none).
    pub fn fields(&self) -> Result<Vec<Field>> {
        let doc = &self.doc;
        let pages = widget_pages(self);
        let numbers: HashMap<ObjectId, u32> =
            doc.get_pages().into_iter().map(|(n, id)| (id, n)).collect();
        Ok(terminal_fields(doc)
            .into_iter()
            .map(|node| {
                let kind = field_kind(doc, node.id);
                let flags = field_flags(doc, node.id);
                let (options, option_labels) = match kind {
                    FieldKind::ComboBox | FieldKind::ListBox => {
                        choice_options(doc, node.id).into_iter().unzip()
                    }
                    FieldKind::Checkbox | FieldKind::Radio => {
                        (button_options(doc, &node), Vec::new())
                    }
                    _ => (Vec::new(), Vec::new()),
                };
                let widgets = node
                    .widgets
                    .iter()
                    .filter_map(|w| {
                        let page = pages.get(w).and_then(|p| numbers.get(p)).copied()?;
                        let rect = doc
                            .get_dictionary(*w)
                            .ok()?
                            .get(b"Rect")
                            .ok()
                            .and_then(|r| rect_of(doc, r))?;
                        Some((page, rect))
                    })
                    .collect();
                Field {
                    value: read_value(doc, &node, kind),
                    name: node.name,
                    kind,
                    options,
                    option_labels,
                    read_only: flags & FF_READ_ONLY != 0,
                    required: flags & FF_REQUIRED != 0,
                    max_len: inherited(doc, node.id, b"MaxLen")
                        .and_then(|o| o.as_i64().ok())
                        .map(|v| v.max(0) as usize),
                    flags,
                    widgets,
                }
            })
            .collect())
    }

    /// Look up one field by its fully qualified name.
    pub fn field(&self, name: &str) -> Result<Field> {
        self.fields()?
            .into_iter()
            .find(|f| f.name == name)
            .ok_or_else(|| Error::FieldNotFound(name.into()))
    }

    /// Set the value of one field and regenerate its appearance.
    ///
    /// * Text fields take text (`"..."`).
    /// * Checkboxes take `true`/`false` (or an "on" state name, or `"Off"`).
    /// * Radio groups take the option's state name or its `/Opt` export value, or `false` to clear.
    /// * Combo boxes take an option (export value or label); editable ones take any text.
    /// * List boxes take one option, or `vec![...]` for multi-select.
    pub fn set_field(&mut self, name: &str, value: impl Into<FieldValue>) -> Result<()> {
        self.set_field_value(name, value.into()).map(|_| ())
    }

    /// [`PdfDocument::set_field`], returning whether the value could be drawn completely.
    pub(crate) fn set_field_value(&mut self, name: &str, value: FieldValue) -> Result<bool> {
        let node = terminal_fields(&self.doc)
            .into_iter()
            .find(|n| n.name == name)
            .ok_or_else(|| Error::FieldNotFound(name.into()))?;
        let kind = field_kind(&self.doc, node.id);
        let lossless = match kind {
            FieldKind::Text => self.set_text(&node, value)?,
            FieldKind::Checkbox | FieldKind::Radio => self.set_button(&node, kind, value)?,
            FieldKind::ComboBox | FieldKind::ListBox => self.set_choice(&node, kind, value)?,
            other => {
                return Err(Error::WrongFieldType {
                    name: name.into(),
                    actual: other.display(),
                    operation: "set a value",
                });
            }
        };
        let af = ensure_acroform(&mut self.doc)?;
        // XFA data would override the AcroForm values in viewers that support XFA.
        af.remove(b"XFA");
        if !lossless {
            // Some characters are not in the built-in font; let the viewer rebuild appearances.
            af.set("NeedAppearances", true);
        }
        Ok(lossless)
    }

    /// Fill many fields at once. Stops at the first error.
    pub fn fill_form<I, K, V>(&mut self, values: I) -> Result<()>
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: Into<FieldValue>,
    {
        for (k, v) in values {
            self.set_field(k.as_ref(), v)?;
        }
        Ok(())
    }

    fn set_text(&mut self, node: &Node, value: FieldValue) -> Result<bool> {
        let text = match value {
            FieldValue::Text(t) => t,
            FieldValue::Many(mut v) if v.len() == 1 => v.remove(0),
            _ => return Err(invalid(&node.name, "text fields take a text value")),
        };
        let flags = field_flags(&self.doc, node.id);
        if let Some(max) = inherited(&self.doc, node.id, b"MaxLen").and_then(|o| o.as_i64().ok())
            && max >= 0
            && text.chars().count() > max as usize
        {
            return Err(invalid(&node.name, &format!("longer than MaxLen {max}")));
        }
        {
            let d = self.doc.get_dictionary_mut(node.id)?;
            d.set("V", text_string_obj(&text));
            d.remove(b"RV");
        }
        let mut lossless = true;
        for w in &node.widgets {
            let params = ApParams::read(&self.doc, node.id, *w, flags);
            lossless &= render_text_like(
                &mut self.doc,
                self.fallback_font.as_ref(),
                *w,
                &params,
                &text,
                None,
            )?;
        }
        Ok(lossless)
    }

    fn set_button(&mut self, node: &Node, kind: FieldKind, value: FieldValue) -> Result<bool> {
        let options = button_options(&self.doc, node);
        let opt_values: Vec<String> = choice_options(&self.doc, node.id)
            .into_iter()
            .map(|(e, _)| e)
            .collect();
        let state: String = match value {
            FieldValue::Bool(false) => "Off".into(),
            FieldValue::Bool(true) if kind == FieldKind::Checkbox => {
                options.first().cloned().unwrap_or_else(|| "Yes".into())
            }
            FieldValue::Bool(true) => {
                return Err(invalid(
                    &node.name,
                    "radio groups take an option name, not `true`",
                ));
            }
            FieldValue::Text(s) => {
                let lower = s.to_ascii_lowercase();
                if s == "Off"
                    || (kind == FieldKind::Checkbox
                        && matches!(lower.as_str(), "" | "false" | "no" | "0" | "off"))
                {
                    "Off".into()
                } else if options.contains(&s) {
                    s
                } else if let Some(i) = opt_values.iter().position(|o| *o == s) {
                    // Widgets of fields with /Opt are commonly named by index.
                    if options.contains(&i.to_string()) {
                        i.to_string()
                    } else {
                        s
                    }
                } else if kind == FieldKind::Checkbox
                    && matches!(lower.as_str(), "true" | "yes" | "on" | "1" | "x")
                {
                    options.first().cloned().unwrap_or_else(|| "Yes".into())
                } else if options.is_empty() && kind == FieldKind::Checkbox {
                    s
                } else {
                    return Err(invalid(
                        &node.name,
                        &format!("`{s}` is not one of {options:?}"),
                    ));
                }
            }
            FieldValue::Many(_) => return Err(invalid(&node.name, "buttons take a single value")),
        };
        let flags = field_flags(&self.doc, node.id);
        self.doc
            .get_dictionary_mut(node.id)?
            .set("V", Object::Name(state.clone().into_bytes()));
        for w in &node.widgets {
            let states = on_states(&self.doc, *w);
            if states.is_empty() {
                // No appearance at all: create one.
                let on = if state == "Off" {
                    "Yes".to_string()
                } else {
                    state.clone()
                };
                let params = ApParams::read(&self.doc, node.id, *w, flags);
                render_button_states(&mut self.doc, *w, &params, &on, kind == FieldKind::Radio)?;
            }
            let has = state != "Off" && on_states(&self.doc, *w).contains(&state);
            let wd = self.doc.get_dictionary_mut(*w)?;
            wd.set(
                "AS",
                Object::Name(if has {
                    state.clone().into_bytes()
                } else {
                    b"Off".to_vec()
                }),
            );
        }
        Ok(true)
    }

    fn set_choice(&mut self, node: &Node, kind: FieldKind, value: FieldValue) -> Result<bool> {
        let flags = field_flags(&self.doc, node.id);
        let opts = choice_options(&self.doc, node.id);
        let wanted: Vec<String> = match value {
            FieldValue::Text(s) => vec![s],
            FieldValue::Many(v) => v,
            FieldValue::Bool(_) => {
                return Err(invalid(&node.name, "choice fields take text values"));
            }
        };
        if wanted.len() > 1 && (kind == FieldKind::ComboBox || flags & FF_MULTI_SELECT == 0) {
            return Err(invalid(
                &node.name,
                "only multi-select list boxes take several values",
            ));
        }
        let editable = kind == FieldKind::ComboBox && flags & FF_EDIT != 0;
        let mut exports = Vec::new();
        let mut indices = Vec::new();
        for w in &wanted {
            match opts.iter().position(|(e, l)| e == w || l == w) {
                Some(i) => {
                    exports.push(opts[i].0.clone());
                    indices.push(i);
                }
                None if editable || opts.is_empty() => exports.push(w.clone()),
                None => {
                    let names: Vec<&str> = opts.iter().map(|(e, _)| e.as_str()).collect();
                    return Err(invalid(
                        &node.name,
                        &format!("`{w}` is not one of {names:?}"),
                    ));
                }
            }
        }
        indices.sort_unstable();
        {
            let d = self.doc.get_dictionary_mut(node.id)?;
            match exports.len() {
                0 => {
                    d.remove(b"V");
                }
                1 => d.set("V", text_string_obj(&exports[0])),
                _ => d.set(
                    "V",
                    exports
                        .iter()
                        .map(|e| text_string_obj(e))
                        .collect::<Vec<_>>(),
                ),
            }
            if indices.is_empty() {
                d.remove(b"I");
            } else {
                d.set(
                    "I",
                    indices
                        .iter()
                        .map(|i| Object::Integer(*i as i64))
                        .collect::<Vec<_>>(),
                );
            }
        }
        let mut lossless = true;
        for w in &node.widgets {
            let params = ApParams::read(&self.doc, node.id, *w, flags);
            if kind == FieldKind::ListBox {
                let labels: Vec<String> = opts.iter().map(|(_, l)| l.clone()).collect();
                let list = ChoiceList {
                    labels: &labels,
                    selected: &indices,
                };
                lossless &= render_text_like(
                    &mut self.doc,
                    self.fallback_font.as_ref(),
                    *w,
                    &params,
                    "",
                    Some(list),
                )?;
            } else {
                let shown = indices
                    .first()
                    .map(|i| opts[*i].1.clone())
                    .unwrap_or_else(|| exports.first().cloned().unwrap_or_default());
                lossless &= render_text_like(
                    &mut self.doc,
                    self.fallback_font.as_ref(),
                    *w,
                    &params,
                    &shown,
                    None,
                )?;
            }
        }
        Ok(lossless)
    }
}

fn invalid(field: &str, reason: &str) -> Error {
    Error::InvalidValue {
        field: field.into(),
        reason: reason.into(),
    }
}

/// Remove the given widget annotations from the field tree, dropping fields left without
/// widgets. Returns the number of terminal fields removed.
pub(crate) fn remove_widgets(doc: &mut Document, widgets: &HashSet<ObjectId>) -> Result<usize> {
    let mut removed = 0;
    let top = top_level_fields(doc);
    let mut kept_top = Vec::new();
    for id in &top {
        if !prune(doc, *id, widgets, &mut removed, 0) {
            kept_top.push(Object::Reference(*id));
        }
    }
    if kept_top.len() != top.len() {
        let removed_ids: HashSet<ObjectId> = top
            .iter()
            .copied()
            .filter(|id| !kept_top.contains(&Object::Reference(*id)))
            .collect();
        if let Some(af) = acroform_mut(doc) {
            af.set("Fields", kept_top);
            if let Ok(Object::Array(co)) = af.get_mut(b"CO") {
                co.retain(|o| {
                    o.as_reference()
                        .map(|r| !removed_ids.contains(&r))
                        .unwrap_or(true)
                });
            }
        }
    }
    Ok(removed)
}

fn prune(
    doc: &mut Document,
    id: ObjectId,
    widgets: &HashSet<ObjectId>,
    removed: &mut usize,
    depth: usize,
) -> bool {
    if depth > 32 {
        return false;
    }
    let Ok(d) = doc.get_dictionary(id) else {
        return true;
    };
    let is_field = d.has(b"T") || d.has(b"FT");
    if widgets.contains(&id) {
        if is_field {
            *removed += 1;
        }
        return true;
    }
    let kids = kids_of(doc, d);
    if kids.is_empty() {
        return false;
    }
    let had_field_kids = kids.iter().any(|k| {
        doc.get_dictionary(*k)
            .map(|kd| kd.has(b"T"))
            .unwrap_or(false)
    });
    let mut kept = Vec::new();
    for k in &kids {
        if !prune(doc, *k, widgets, removed, depth + 1) {
            kept.push(Object::Reference(*k));
        }
    }
    if kept.len() == kids.len() {
        return false;
    }
    if kept.is_empty() {
        if is_field && !had_field_kids {
            *removed += 1;
        }
        return true;
    }
    if let Ok(d) = doc.get_dictionary_mut(id) {
        d.set("Kids", kept);
    }
    false
}
