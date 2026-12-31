//! Placing images on pages, building documents from images, and extracting images.

use std::collections::HashSet;
use std::path::Path;

use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use crate::content::{EventKind, Work, analyze, image_bbox, lookup_xobject};
use crate::document::PdfDocument;
use crate::error::{Error, Result};
use crate::geometry::{Matrix, Rect};
use crate::image::raster;
use crate::objects::{
    fmt_num, form_content, owned_subdict, page_content, page_resources, real, unique_name,
    wrap_page_content,
};
use crate::text::MAX_FORM_DEPTH;

fn bad_image(reason: &str) -> Error {
    Error::InvalidValue {
        field: "image".into(),
        reason: reason.into(),
    }
}

/// A JPEG or PNG image to place in a document.
#[derive(Clone)]
pub struct Image {
    width: u32,
    height: u32,
    /// EXIF orientation, 1 to 8.
    orientation: u8,
    stream: Stream,
    /// 8-bit opacity samples.
    alpha: Option<Vec<u8>>,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Image")
            .field("width", &self.width())
            .field("height", &self.height())
            .finish_non_exhaustive()
    }
}

impl Image {
    /// Load a JPEG or PNG file.
    pub fn open(path: impl AsRef<Path>) -> Result<Image> {
        Image::from_bytes(&std::fs::read(path)?)
    }

    /// Read JPEG or PNG data. JPEG data is embedded as it is, without loss.
    /// PNG needs the feature `png` (on by default).
    pub fn from_bytes(data: &[u8]) -> Result<Image> {
        if data.starts_with(&[0xFF, 0xD8]) {
            jpeg(data).ok_or_else(|| bad_image("damaged or unsupported JPEG"))
        } else if data.starts_with(b"\x89PNG") {
            png(data)
        } else {
            Err(bad_image("not a JPEG or PNG"))
        }
    }

    fn new(width: u32, height: u32, comps: usize, data: Vec<u8>) -> Image {
        let space = match comps {
            1 => "DeviceGray",
            3 => "DeviceRGB",
            _ => "DeviceCMYK",
        };
        let dict = dictionary! {
            "Type" => "XObject", "Subtype" => "Image",
            "Width" => i64::from(width), "Height" => i64::from(height),
            "ColorSpace" => space, "BitsPerComponent" => 8,
        };
        Image {
            width,
            height,
            orientation: 1,
            stream: Stream::new(dict, data),
            alpha: None,
        }
    }

    /// Width in pixels, as displayed.
    pub fn width(&self) -> u32 {
        if self.orientation >= 5 {
            self.height
        } else {
            self.width
        }
    }

    /// Height in pixels, as displayed.
    pub fn height(&self) -> u32 {
        if self.orientation >= 5 {
            self.width
        } else {
            self.height
        }
    }

    fn add_to(&self, doc: &mut Document) -> Result<ObjectId> {
        let mut stream = self.stream.clone();
        if let Some(alpha) = &self.alpha {
            let mut mask = Image::new(self.width, self.height, 1, alpha.clone()).stream;
            mask.compress()?;
            stream.dict.set("SMask", doc.add_object(mask));
        }
        stream.compress()?;
        Ok(doc.add_object(stream))
    }

    /// Maps the unit square to itself so that the image is displayed upright.
    fn upright(&self) -> Matrix {
        let [a, b, c, d, e, f] = match self.orientation {
            2 => [-1, 0, 0, 1, 1, 0],
            3 => [-1, 0, 0, -1, 1, 1],
            4 => [1, 0, 0, -1, 0, 1],
            5 => [0, -1, -1, 0, 1, 1],
            6 => [0, -1, 1, 0, 0, 1],
            7 => [0, 1, 1, 0, 0, 0],
            8 => [0, 1, -1, 0, 1, 0],
            _ => [1, 0, 0, 1, 0, 0],
        }
        .map(f64::from);
        Matrix::new(a, b, c, d, e, f)
    }
}

/// Read size, components and orientation from the JPEG headers.
fn jpeg(data: &[u8]) -> Option<Image> {
    let mut pos = 2;
    let mut orientation = 1;
    let mut adobe = false;
    loop {
        while *data.get(pos)? != 0xFF {
            pos += 1;
        }
        while *data.get(pos)? == 0xFF {
            pos += 1;
        }
        let marker = data[pos];
        pos += 1;
        if matches!(marker, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        let len = usize::from(u16::from_be_bytes([*data.get(pos)?, *data.get(pos + 1)?]));
        let body = data.get(pos + 2..pos + len.max(2))?;
        match marker {
            // Start of frame: baseline, extended or progressive Huffman coding.
            0xC0..=0xC2 => {
                let &[bits, h1, h0, w1, w0, comps, ..] = body else {
                    return None;
                };
                let (w, h) = (u16::from_be_bytes([w1, w0]), u16::from_be_bytes([h1, h0]));
                if bits != 8 || w == 0 || h == 0 || ![1, 3, 4].contains(&comps) {
                    return None;
                }
                let mut image = Image::new(w.into(), h.into(), comps.into(), data.to_vec());
                image.orientation = orientation;
                image.stream.dict.set("Filter", "DCTDecode");
                if comps == 4 && adobe {
                    // Adobe applications store CMYK inverted.
                    let decode = [1, 0].repeat(4).into_iter().map(Object::Integer);
                    image.stream.dict.set("Decode", decode.collect::<Vec<_>>());
                }
                return Some(image);
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF | 0xD9 | 0xDA => return None,
            0xE1 => orientation = exif_orientation(body).unwrap_or(orientation),
            0xEE => adobe |= body.starts_with(b"Adobe"),
            _ => {}
        }
        pos += len;
    }
}

fn exif_orientation(body: &[u8]) -> Option<u8> {
    let tiff = body.strip_prefix(b"Exif\0\0")?;
    let little = tiff.starts_with(b"II");
    let u16_at = |p: usize| {
        let b = [*tiff.get(p)?, *tiff.get(p + 1)?];
        Some(if little {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let (a, b) = (usize::from(u16_at(4)?), usize::from(u16_at(6)?));
    let ifd = if little { a | b << 16 } else { a << 16 | b };
    (0..usize::from(u16_at(ifd)?))
        .map(|i| ifd + 2 + i * 12)
        .find(|entry| u16_at(*entry) == Some(0x0112))
        .and_then(|entry| u16_at(entry + 8))
        .and_then(|v| u8::try_from(v).ok())
        .filter(|v| (1..=8).contains(v))
}

#[cfg(feature = "png")]
fn png(data: &[u8]) -> Result<Image> {
    let err = |e: png::DecodingError| bad_image(&format!("damaged PNG: {e}"));
    let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(err)?;
    let size = reader
        .output_buffer_size()
        .filter(|s| *s <= crate::image::MAX_DECODED)
        .ok_or_else(|| bad_image("too large"))?;
    let mut samples = vec![0; size];
    let info = reader.next_frame(&mut samples).map_err(err)?;
    samples.truncate(info.buffer_size());
    let channels = info.color_type.samples();
    if channels % 2 == 1 {
        return Ok(Image::new(info.width, info.height, channels, samples));
    }
    // The last channel is opacity.
    let colors = channels - 1;
    let alpha: Vec<u8> = samples.chunks_exact(channels).map(|p| p[colors]).collect();
    let data = samples
        .chunks_exact(channels)
        .flat_map(|p| p[..colors].iter().copied())
        .collect();
    let mut image = Image::new(info.width, info.height, colors, data);
    image.alpha = alpha.iter().any(|a| *a != 255).then_some(alpha);
    Ok(image)
}

#[cfg(not(feature = "png"))]
fn png(_: &[u8]) -> Result<Image> {
    Err(bad_image("this build cannot read PNG (feature `png`)"))
}

/// File format of an [`ExtractedImage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ImageFormat {
    Jpeg,
    Jpeg2000,
    Png,
    /// The raw stream data; not a usable image file by itself. This is the
    /// case for fax (CCITT) and JBIG2 images, and for uncommon colour spaces.
    Raw,
}

impl ImageFormat {
    /// The usual file name extension.
    pub fn extension(self) -> &'static str {
        match self {
            ImageFormat::Jpeg => "jpg",
            ImageFormat::Jpeg2000 => "jp2",
            ImageFormat::Png => "png",
            ImageFormat::Raw => "bin",
        }
    }
}

/// An image found on a page. See [`PdfDocument::page_images`].
#[derive(Clone, PartialEq)]
pub struct ExtractedImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    pub format: ImageFormat,
    /// The contents of an image file in this format.
    pub data: Vec<u8>,
    /// Where the image is first drawn on the page, in PDF user space.
    pub rect: Rect,
}

impl std::fmt::Debug for ExtractedImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtractedImage")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("format", &self.format)
            .field("bytes", &self.data.len())
            .field("rect", &self.rect)
            .finish()
    }
}

/// Call `f` for every image XObject drawn by a content stream, with the matrix it is drawn under.
pub(crate) fn visit_images(
    doc: &Document,
    content: &[u8],
    resources: &Dictionary,
    ctm: Matrix,
    depth: usize,
    work: &Work,
    f: &mut dyn FnMut(Option<ObjectId>, &Stream, Matrix),
) -> Result<()> {
    let Ok(parsed) = Content::decode(content) else {
        return Ok(());
    };
    let ids = owned_subdict(doc, resources, b"XObject");
    for ev in analyze(doc, &parsed.operations, resources, ctm, work) {
        let EventKind::XObject { name, ctm } = ev.kind else {
            continue;
        };
        let Some(x) = lookup_xobject(doc, resources, &name) else {
            continue;
        };
        if x.is_image() {
            let id = ids.get(&name).and_then(Object::as_reference).ok();
            f(id, x.stream, ctm);
        } else if x.is_form() && depth < MAX_FORM_DEPTH {
            let res = x.resources(doc, resources);
            let m = x.matrix(doc).then(&ctm);
            visit_images(doc, &form_content(x.stream)?, &res, m, depth + 1, work, f)?;
        }
    }
    work.check()
}

fn extract(doc: &Document, image: &Stream, ctm: &Matrix) -> Option<ExtractedImage> {
    let size = |key: &[u8]| {
        crate::objects::get_num(doc, &image.dict, key)
            .filter(|v| *v >= 1.0)
            .map(|v| v as u32)
    };
    let (width, height) = (size(b"Width")?, size(b"Height")?);
    let filters = image.filters().unwrap_or_default();
    let (format, data) = match filters.as_slice() {
        [b"DCTDecode"] => (ImageFormat::Jpeg, image.content.clone()),
        [b"JPXDecode"] => (ImageFormat::Jpeg2000, image.content.clone()),
        _ => match raster(doc, image).and_then(|r| r.to_png()) {
            Some(data) => (ImageFormat::Png, data),
            None => (ImageFormat::Raw, image.content.clone()),
        },
    };
    Some(ExtractedImage {
        width,
        height,
        format,
        data,
        rect: image_bbox(ctm),
    })
}

impl PdfDocument {
    /// A new document with one page per image, each page as large as its
    /// image at `dpi` pixels per inch.
    ///
    /// ```no_run
    /// use rustpdf::{Image, PdfDocument};
    /// let scans = [Image::open("page1.jpg")?, Image::open("page2.png")?];
    /// PdfDocument::from_images(&scans, 200.0)?.save("scans.pdf")?;
    /// # Ok::<(), rustpdf::Error>(())
    /// ```
    pub fn from_images(images: &[Image], dpi: f64) -> Result<PdfDocument> {
        if images.is_empty() || !dpi.is_finite() || dpi <= 0.0 {
            return Err(bad_image("needs at least one image and a positive dpi"));
        }
        let mut doc = Document::with_version("1.7");
        let pages = doc.add_object(
            dictionary! { "Type" => "Pages", "Kids" => Vec::<Object>::new(), "Count" => 0 },
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let mut out = PdfDocument::from_lopdf(doc)?;
        for (i, image) in images.iter().enumerate() {
            let page = i as u32 + 1;
            let (w, h) = (
                f64::from(image.width()) * 72.0 / dpi,
                f64::from(image.height()) * 72.0 / dpi,
            );
            out.insert_blank_page(page, w, h)?;
            out.draw_image(&[page], image, Rect::new(0.0, 0.0, w, h))?;
        }
        Ok(out)
    }

    /// Draw an image on the given pages (1-based), as large as fits into
    /// `area` without distortion, and centred in it.
    ///
    /// `area` is in PDF user space. On rotated pages, the image is turned so
    /// that it appears upright.
    pub fn draw_image(&mut self, pages: &[u32], image: &Image, area: Rect) -> Result<()> {
        self.check_pages(pages)?;
        if area.width() <= 0.0 || area.height() <= 0.0 {
            return Err(bad_image("the area is empty"));
        }
        if pages.is_empty() {
            return Ok(());
        }
        let id = image.add_to(&mut self.doc)?;
        for page in pages {
            let page_id = self.page_id(*page)?;
            let (_, _, to_user) = self.displayed_page(page_id);
            let to_display = to_user
                .inverse()
                .ok_or_else(|| Error::Malformed("the page has no area".into()))?;
            let area = to_display.apply_rect(&area);
            let (iw, ih) = (f64::from(image.width()), f64::from(image.height()));
            let scale = (area.width() / iw).min(area.height() / ih);
            let (w, h) = (iw * scale, ih * scale);
            let (cx, cy) = area.center();
            let m = image
                .upright()
                .then(&Matrix::new(w, 0.0, 0.0, h, cx - w / 2.0, cy - h / 2.0))
                .then(&to_user);

            let mut resources = page_resources(&self.doc, page_id);
            let mut xobjects = owned_subdict(&self.doc, &resources, b"XObject");
            let name = unique_name(&xobjects, "Img");
            xobjects.set(name.clone(), id);
            resources.set("XObject", xobjects);
            let ops = format!(
                "q {} {} {} {} {} {} cm /{name} Do Q\n",
                fmt_num(m.a),
                fmt_num(m.b),
                fmt_num(m.c),
                fmt_num(m.d),
                fmt_num(m.e),
                fmt_num(m.f)
            );
            wrap_page_content(&mut self.doc, page_id, "", &ops)?;
            self.doc
                .get_dictionary_mut(page_id)?
                .set("Resources", resources);
        }
        Ok(())
    }

    /// The images drawn on a page (1-based), each once. JPEG and JPEG 2000
    /// data is returned as stored; most others are converted to PNG (feature
    /// `png`). Transparency masks and inline images are not included.
    pub fn page_images(&self, page: u32) -> Result<Vec<ExtractedImage>> {
        let id = self.page_id(page)?;
        let content = page_content(&self.doc, id)?;
        let resources = page_resources(&self.doc, id);
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        visit_images(
            &self.doc,
            &content,
            &resources,
            Matrix::IDENTITY,
            0,
            &Work::new(),
            &mut |id, stream, ctm| {
                if id.is_none_or(|id| seen.insert(id)) {
                    out.extend(extract(&self.doc, stream, &ctm));
                }
            },
        )?;
        Ok(out)
    }

    /// Insert an empty page so that it becomes page `position` (1-based; one
    /// more than the page count appends it). Sizes are in points; A4 is 595 × 842.
    pub fn insert_blank_page(&mut self, position: u32, width: f64, height: f64) -> Result<()> {
        let count = self.page_count();
        if position == 0 || position > count + 1 {
            return Err(Error::PageOutOfRange {
                page: position,
                count,
            });
        }
        if !(width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite()) {
            return Err(Error::InvalidValue {
                field: "page size".into(),
                reason: "must be positive".into(),
            });
        }
        let page = self.doc.add_object(dictionary! {
            "Type" => "Page",
            "MediaBox" => vec![0.into(), 0.into(), real(width), real(height)],
            "Resources" => Dictionary::new(),
        });
        let mut pages = self.page_ids();
        pages.insert(position as usize - 1, page);
        self.set_page_tree(&pages)
    }

    /// The visible area of a page (1-based), in PDF user space.
    pub fn crop_box(&self, page: u32) -> Result<Rect> {
        Ok(self.visible_box(self.page_id(page)?))
    }

    /// Crop pages (1-based) to `area`, in PDF user space.
    ///
    /// This only hides what is outside; it stays in the file. Use
    /// [`PdfDocument::redact`] to remove confidential content.
    pub fn set_crop_box(&mut self, pages: &[u32], area: Rect) -> Result<()> {
        self.check_pages(pages)?;
        for page in pages {
            if !self.page_box(*page)?.intersects(&area) {
                return Err(Error::InvalidValue {
                    field: "crop box".into(),
                    reason: format!("lies outside page {page}"),
                });
            }
        }
        for page in pages {
            let media = self.page_box(*page)?;
            let id = self.page_id(*page)?;
            if let Some(area) = area.intersection(&media) {
                self.doc
                    .get_dictionary_mut(id)?
                    .set("CropBox", crate::objects::rect_obj(&area));
            }
        }
        Ok(())
    }
}
