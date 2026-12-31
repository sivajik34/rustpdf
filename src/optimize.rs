//! Making files smaller.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use lopdf::{Object, ObjectId};

use crate::content::Work;
use crate::document::PdfDocument;
use crate::error::{Error, Result};
use crate::geometry::Matrix;
use crate::image::shrink_image;
use crate::objects::{page_content, page_resources};
use crate::picture::visit_images;

/// Options for [`PdfDocument::to_bytes_optimized`]. The default is lossless.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OptimizeOptions {
    /// Also shrink images, which loses quality.
    pub images: Option<ImageQuality>,
}

/// How far to shrink images.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageQuality {
    /// Reduce images with a higher resolution to this one. 150 is good for
    /// screens, 300 for print.
    pub max_dpi: f64,
    /// JPEG quality, 1 to 100.
    pub jpeg_quality: u8,
}

impl Default for ImageQuality {
    fn default() -> Self {
        ImageQuality {
            max_dpi: 150.0,
            jpeg_quality: 75,
        }
    }
}

fn remap(obj: &mut Object, map: &HashMap<ObjectId, ObjectId>) {
    match obj {
        Object::Reference(id) => {
            if let Some(new) = map.get(id) {
                *id = *new;
            }
        }
        Object::Array(a) => a.iter_mut().for_each(|o| remap(o, map)),
        Object::Dictionary(d) => d.iter_mut().for_each(|(_, o)| remap(o, map)),
        Object::Stream(s) => s.dict.iter_mut().for_each(|(_, o)| remap(o, map)),
        _ => {}
    }
}

/// Objects that can be shared freely if they are equal.
fn shareable(obj: &Object) -> bool {
    match obj {
        Object::Stream(_) => true,
        Object::Dictionary(d) => d.has_type(b"Font") || d.has_type(b"FontDescriptor"),
        _ => false,
    }
}

fn same(a: &Object, b: &Object) -> bool {
    match (a, b) {
        (Object::Stream(a), Object::Stream(b)) => a.dict == b.dict && a.content == b.content,
        (Object::Dictionary(a), Object::Dictionary(b)) => a == b,
        _ => false,
    }
}

impl PdfDocument {
    /// Serialize the document in a compact form: unused objects are dropped,
    /// repeated fonts and images are stored once, and everything is compressed.
    /// Optionally shrinks images. This document itself is not changed.
    ///
    /// The result needs a reader for PDF 1.5 (2003) or later. Existing
    /// signatures become invalid, as with any rewrite.
    ///
    /// Shrinking images needs the feature `jpeg` (on by default). It covers
    /// 8-bit gray and RGB images; those that would not get smaller are kept.
    pub fn to_bytes_optimized(&self, opts: &OptimizeOptions) -> Result<Vec<u8>> {
        let mut copy = self.clone();
        if let Some(quality) = opts.images {
            if !(quality.max_dpi > 0.0 && (1..=100).contains(&quality.jpeg_quality)) {
                return Err(Error::InvalidValue {
                    field: "image quality".into(),
                    reason: "needs a positive dpi and a JPEG quality from 1 to 100".into(),
                });
            }
            copy.shrink_images(quality)?;
        }
        copy.doc.prune_objects();
        for obj in copy.doc.objects.values_mut() {
            if let Object::Stream(s) = obj
                // Search tools look for plain XMP metadata.
                && !s.dict.has_type(b"Metadata")
            {
                s.compress()?;
            }
        }
        copy.share_duplicates();
        let mut out = Vec::new();
        copy.doc.save_modern(&mut out)?;
        // Tiny documents can be smaller without the overhead of the compact format.
        let plain = copy.to_bytes()?;
        Ok(if plain.len() < out.len() { plain } else { out })
    }

    fn share_duplicates(&mut self) {
        // Sharing font files makes descriptors equal, then fonts; hence the rounds.
        for _ in 0..5 {
            let mut by_hash: HashMap<u64, Vec<ObjectId>> = HashMap::new();
            let mut map = HashMap::new();
            for (id, obj) in &self.doc.objects {
                if !shareable(obj) {
                    continue;
                }
                let mut hasher = DefaultHasher::new();
                match obj {
                    Object::Stream(s) => {
                        s.content.hash(&mut hasher);
                        format!("{:?}", s.dict).hash(&mut hasher);
                    }
                    other => format!("{other:?}").hash(&mut hasher),
                }
                let candidates = by_hash.entry(hasher.finish()).or_default();
                match candidates
                    .iter()
                    .find(|c| self.doc.objects.get(c).is_some_and(|o| same(o, obj)))
                {
                    Some(first) => {
                        map.insert(*id, *first);
                    }
                    None => candidates.push(*id),
                }
            }
            if map.is_empty() {
                return;
            }
            self.doc.objects.retain(|id, _| !map.contains_key(id));
            for obj in self.doc.objects.values_mut() {
                remap(obj, &map);
            }
        }
    }

    fn shrink_images(&mut self, quality: ImageQuality) -> Result<()> {
        // The largest size each image is drawn at, in points.
        let mut drawn: HashMap<ObjectId, (f64, f64)> = HashMap::new();
        let work = Work::new();
        for page in self.page_ids() {
            work.start_page();
            let content = page_content(&self.doc, page)?;
            let resources = page_resources(&self.doc, page);
            visit_images(
                &self.doc,
                &content,
                &resources,
                Matrix::IDENTITY,
                0,
                &work,
                &mut |id, _, m| {
                    if let Some(id) = id {
                        let size = drawn.entry(id).or_default();
                        size.0 = size.0.max(m.a.hypot(m.b));
                        size.1 = size.1.max(m.c.hypot(m.d));
                    }
                },
            )?;
        }
        for (id, (w, h)) in drawn {
            let Ok(Object::Stream(image)) = self.doc.get_object(id) else {
                continue;
            };
            let max = |points: f64| (points / 72.0 * quality.max_dpi).ceil().max(1.0) as usize;
            if let Some(new) = shrink_image(&self.doc, image, max(w), max(h), quality.jpeg_quality)
            {
                self.doc.objects.insert(id, Object::Stream(new));
            }
        }
        Ok(())
    }
}
