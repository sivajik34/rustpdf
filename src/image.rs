//! Decoding images, to blank or shrink them or convert them to other formats.

use std::ops::Range;

use lopdf::{Document, Object, Stream};

use crate::geometry::{Matrix, Rect};
use crate::objects::{as_dict, get, get_num, resolve};

pub(crate) enum ImageRedaction {
    /// No pixel lies in an area.
    Untouched,
    /// A copy of the image with the affected pixels blanked.
    Blanked(Box<Stream>),
    /// The image cannot be edited safely; the caller must remove it whole.
    Unsupported,
}

/// Bytes one image may decode to; larger ones are removed whole.
pub(crate) const MAX_DECODED: usize = 1 << 30;

/// Number of colour components per pixel, if the colour space is understood.
fn components(doc: &Document, space: &Object) -> Option<usize> {
    match resolve(doc, space) {
        Object::Name(n) => match n.as_slice() {
            b"DeviceGray" => Some(1),
            b"DeviceRGB" => Some(3),
            b"DeviceCMYK" => Some(4),
            _ => None,
        },
        Object::Array(a) => match resolve(doc, a.first()?).as_name().ok()? {
            b"DeviceRGB" => Some(3),
            b"DeviceCMYK" => Some(4),
            b"DeviceGray" | b"CalGray" | b"Indexed" | b"Separation" => Some(1),
            b"CalRGB" | b"Lab" => Some(3),
            b"ICCBased" => get_num(doc, as_dict(doc, a.get(1)?)?, b"N").map(|n| n as usize),
            b"DeviceN" => Some(resolve(doc, a.get(1)?).as_array().ok()?.len()),
            _ => None,
        },
        _ => None,
    }
}

/// `lopdf` ignores filters and decode parameters it reaches through a
/// reference, which would yield wrong pixels, so only accept direct ones.
fn filters_are_direct(image: &Stream) -> bool {
    let direct = |key: &[u8]| match image.dict.get(key) {
        Ok(Object::Array(a)) => !a.iter().any(|o| matches!(o, Object::Reference(_))),
        Ok(Object::Dictionary(d)) => !d.iter().any(|(_, o)| matches!(o, Object::Reference(_))),
        Ok(Object::Reference(_)) => false,
        _ => true,
    };
    direct(b"Filter") && direct(b"DecodeParms")
}

/// Pixel columns and rows touched by `region`. For images that are rotated by
/// other than right angles, this covers more than the region, never less.
fn pixel_range(
    ctm: &Matrix,
    region: &Rect,
    w: usize,
    h: usize,
) -> Option<(Range<usize>, Range<usize>)> {
    let inv = ctm.inverse()?;
    let unit = inv.apply_rect(region);
    let span = |lo: f64, hi: f64, n: usize| {
        let start = (lo * n as f64).floor().clamp(0.0, n as f64) as usize;
        let end = (hi * n as f64).ceil().clamp(0.0, n as f64) as usize;
        start..end
    };
    // Image rows run from the top (y = 1) down.
    Some((
        span(unit.x0, unit.x1, w),
        span(1.0 - unit.y1, 1.0 - unit.y0, h),
    ))
}

/// True if the image is JPEG data without further filters or colour overrides.
fn is_jpeg(image: &Stream) -> bool {
    image.filters().is_ok_and(|f| f == [b"DCTDecode"]) && !image.dict.has(b"DecodeParms")
}

/// Decode to interleaved samples, provided the JPEG is what the dictionary says it is.
#[cfg(feature = "jpeg")]
fn decode_jpeg(image: &Stream, w: usize, h: usize, comps: usize) -> Option<Vec<u8>> {
    use jpeg_decoder::{Decoder, PixelFormat};
    let mut decoder = Decoder::new(image.content.as_slice());
    decoder.set_max_decoding_buffer_size(MAX_DECODED);
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    // CMYK JPEGs come in inverted and plain variants that cannot be told apart reliably.
    let format = match comps {
        1 => PixelFormat::L8,
        3 => PixelFormat::RGB24,
        _ => return None,
    };
    let as_declared =
        info.pixel_format == format && (info.width.into(), info.height.into()) == (w, h);
    as_declared.then(|| decoder.decode().ok())?
}

#[cfg(feature = "jpeg")]
fn encode_jpeg(data: &[u8], w: usize, h: usize, comps: usize, quality: u8) -> Option<Vec<u8>> {
    use jpeg_encoder::{ColorType, Encoder};
    let color = if comps == 1 {
        ColorType::Luma
    } else {
        ColorType::Rgb
    };
    let mut out = Vec::new();
    Encoder::new(&mut out, quality)
        .encode(data, w.try_into().ok()?, h.try_into().ok()?, color)
        .ok()?;
    Some(out)
}

#[cfg(not(feature = "jpeg"))]
fn decode_jpeg(_: &Stream, _: usize, _: usize, _: usize) -> Option<Vec<u8>> {
    None
}

#[cfg(not(feature = "jpeg"))]
fn encode_jpeg(_: &[u8], _: usize, _: usize, _: usize, _: u8) -> Option<Vec<u8>> {
    None
}

/// Decode an image to rows of packed samples.
fn samples(image: &Stream, w: usize, h: usize, bpc: usize, comps: usize) -> Option<Vec<u8>> {
    let row_len = w.checked_mul(bpc.checked_mul(comps)?)?.div_ceil(8);
    let len = row_len.checked_mul(h).filter(|l| *l <= MAX_DECODED)?;
    let mut data = if is_jpeg(image) {
        if bpc != 8 {
            return None;
        }
        decode_jpeg(image, w, h, comps)?
    } else if image.dict.has(b"Filter") {
        image.decompressed_content_with_limit(MAX_DECODED).ok()?
    } else {
        image.content.clone()
    };
    // A stray end-of-line may follow the samples. Any other mismatch means the
    // pixel layout is not what we think it is.
    if data.len() < len || data.len() > len + 2 {
        return None;
    }
    data.truncate(len);
    Some(data)
}

fn clear_bits(row: &mut [u8], bits: Range<usize>) {
    for bit in bits {
        row[bit / 8] &= !(0x80 >> (bit % 8));
    }
}

/// Blank the pixels of `image`, drawn on the unit square under `ctm`, that lie in `regions`.
pub(crate) fn redact_image(
    doc: &Document,
    image: &Stream,
    ctm: &Matrix,
    regions: &[Rect],
) -> ImageRedaction {
    blank(doc, image, ctm, regions, true).unwrap_or(ImageRedaction::Unsupported)
}

fn blank(
    doc: &Document,
    image: &Stream,
    ctm: &Matrix,
    regions: &[Rect],
    with_masks: bool,
) -> Option<ImageRedaction> {
    let dict = &image.dict;
    let size = |key: &[u8]| get_num(doc, dict, key).filter(|v| *v >= 1.0);
    let (w, h) = (size(b"Width")? as usize, size(b"Height")? as usize);
    let is_mask = matches!(get(doc, dict, b"ImageMask"), Some(Object::Boolean(true)));
    let (bpc, comps) = if is_mask {
        (1, 1)
    } else {
        (
            // Optional for JPEG, which is always 8 bits.
            get_num(doc, dict, b"BitsPerComponent").unwrap_or(if is_jpeg(image) {
                8.0
            } else {
                0.0
            }) as usize,
            components(doc, dict.get(b"ColorSpace").ok()?)?,
        )
    };
    if ![1, 2, 4, 8, 16].contains(&bpc) || comps == 0 || !filters_are_direct(image) {
        return None;
    }

    let ranges = regions
        .iter()
        .map(|r| pixel_range(ctm, r, w, h))
        .collect::<Option<Vec<_>>>()?;
    let ranges: Vec<_> = ranges
        .into_iter()
        .filter(|(x, y)| !x.is_empty() && !y.is_empty())
        .collect();

    // Masks have their own resolution and can show the shape of the content too.
    let mut masks = Vec::new();
    for key in ["SMask", "Mask"] {
        let Some(Object::Stream(mask)) = get(doc, dict, key.as_bytes()) else {
            continue;
        };
        if !with_masks {
            return None;
        }
        match blank(doc, mask, ctm, regions, false)? {
            ImageRedaction::Blanked(s) => masks.push((key, s)),
            ImageRedaction::Untouched => {}
            ImageRedaction::Unsupported => return None,
        }
    }
    if ranges.is_empty() && masks.is_empty() {
        return Some(ImageRedaction::Untouched);
    }

    let jpeg = is_jpeg(image);
    let mut data = samples(image, w, h, bpc, comps)?;
    let bpp = bpc * comps;
    let row_len = (w * bpp).div_ceil(8);
    for (x, y) in &ranges {
        for row in data.chunks_exact_mut(row_len).take(y.end).skip(y.start) {
            clear_bits(row, x.start * bpp..x.end * bpp);
        }
    }

    let mut dict = dict.clone();
    for key in [
        &b"Filter"[..],
        b"DecodeParms",
        b"Length",
        // These can hold other copies of the picture.
        b"Alternates",
        b"OPI",
        b"Metadata",
        b"PieceInfo",
    ] {
        dict.remove(key);
    }
    for (key, mask) in masks {
        // Streams must be indirect; the caller adds them to the document.
        dict.set(key, Object::Stream(*mask));
    }
    let out = if jpeg {
        // Samples would be many times larger than the original file.
        dict.set("Filter", "DCTDecode");
        Stream::new(dict, encode_jpeg(&data, w, h, comps, 92)?)
    } else {
        let mut out = Stream::new(dict, data);
        out.compress().ok()?;
        out
    };
    Some(ImageRedaction::Blanked(Box::new(out)))
}

/// Add a blanked image, and the masks embedded in it, to the document.
pub(crate) fn add_image(doc: &mut Document, mut image: Stream) -> lopdf::ObjectId {
    for key in ["SMask", "Mask"] {
        if matches!(image.dict.get(key.as_bytes()), Ok(Object::Stream(_)))
            && let Some(mask) = image.dict.remove(key.as_bytes())
        {
            let id = doc.add_object(mask);
            image.dict.set(key, id);
        }
    }
    doc.add_object(image)
}

/// Decoded samples of an image in a form other formats can hold.
pub(crate) struct Raster {
    pub width: usize,
    pub height: usize,
    /// Bits per component.
    pub bits: usize,
    /// 1 (gray or palette index) or 3 (RGB).
    pub comps: usize,
    /// RGB colours of palette images.
    pub palette: Option<Vec<u8>>,
    /// Rows, each padded to whole bytes.
    pub data: Vec<u8>,
}

/// Decode a gray, RGB or palette image. `None` if it has another colour
/// space or unusual settings that would make the colours wrong.
pub(crate) fn raster(doc: &Document, image: &Stream) -> Option<Raster> {
    let dict = &image.dict;
    let size = |key: &[u8]| get_num(doc, dict, key).filter(|v| *v >= 1.0);
    let (width, height) = (size(b"Width")? as usize, size(b"Height")? as usize);
    let is_mask = matches!(get(doc, dict, b"ImageMask"), Some(Object::Boolean(true)));
    let jpeg = is_jpeg(image);
    let (bits, comps, palette) = if is_mask {
        (1, 1, None)
    } else {
        let space = dict.get(b"ColorSpace").ok()?;
        let bits = get_num(doc, dict, b"BitsPerComponent").unwrap_or(if jpeg { 8.0 } else { 0.0 });
        (
            bits as usize,
            plain_components(doc, space)?,
            palette(doc, space),
        )
    };
    if palette.is_none() && !is_mask && is_indexed(doc, dict.get(b"ColorSpace").ok()?) {
        return None;
    }
    let supported = match comps {
        1 if palette.is_some() => [1, 2, 4, 8].contains(&bits),
        1 => [1, 2, 4, 8, 16].contains(&bits),
        _ => [8, 16].contains(&bits),
    };
    if !supported || !filters_are_direct(image) {
        return None;
    }
    let inverted = match get(doc, dict, b"Decode") {
        None => false,
        Some(decode) => {
            let v = crate::objects::nums(doc, decode.as_array().ok()?);
            let is = |pair: [f64; 2]| v.len() == 2 * comps && v.chunks(2).all(|c| c == pair);
            if is([1.0, 0.0]) && palette.is_none() {
                true
            } else if is([0.0, 1.0]) && palette.is_none() {
                false
            } else {
                return None;
            }
        }
    };
    let mut data = samples(image, width, height, bits, comps)?;
    if inverted {
        data.iter_mut().for_each(|b| *b = !*b);
    }
    Some(Raster {
        width,
        height,
        bits,
        comps,
        palette,
        data,
    })
}

fn is_indexed(doc: &Document, space: &Object) -> bool {
    matches!(resolve(doc, space), Object::Array(a)
        if a.first().is_some_and(|n| matches!(resolve(doc, n), Object::Name(n) if n == b"Indexed")))
}

/// Like [`components`], but only colour spaces that are plain gray, RGB or palettes.
fn plain_components(doc: &Document, space: &Object) -> Option<usize> {
    if let Object::Array(a) = resolve(doc, space) {
        let family = resolve(doc, a.first()?).as_name().ok()?;
        if [&b"Lab"[..], b"Separation", b"DeviceN"].contains(&family) {
            return None;
        }
    }
    components(doc, space).filter(|n| [1, 3].contains(n))
}

/// The palette of an indexed colour space, as RGB.
fn palette(doc: &Document, space: &Object) -> Option<Vec<u8>> {
    if !is_indexed(doc, space) {
        return None;
    }
    let a = resolve(doc, space).as_array().ok()?;
    let table = match resolve(doc, a.get(3)?) {
        Object::String(s, _) => s.clone(),
        Object::Stream(s) => crate::objects::stream_data(s),
        _ => return None,
    };
    let base = a.get(1)?;
    match plain_components(doc, base)? {
        3 => Some(table[..table.len() / 3 * 3].to_vec()),
        _ if is_indexed(doc, base) => None,
        _ => Some(table.iter().flat_map(|g| [*g; 3]).collect()),
    }
    .filter(|p| !p.is_empty() && p.len() <= 768)
}

impl Raster {
    #[cfg(feature = "png")]
    pub fn to_png(&self) -> Option<Vec<u8>> {
        use png::{BitDepth, ColorType};
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(
            &mut out,
            self.width.try_into().ok()?,
            self.height.try_into().ok()?,
        );
        encoder.set_depth(BitDepth::from_u8(self.bits as u8)?);
        encoder.set_color(match (&self.palette, self.comps) {
            (Some(_), _) => ColorType::Indexed,
            (None, 1) => ColorType::Grayscale,
            _ => ColorType::Rgb,
        });
        if let Some(palette) = &self.palette {
            encoder.set_palette(palette.as_slice());
        }
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&self.data).ok()?;
        writer.finish().ok()?;
        Some(out)
    }

    #[cfg(not(feature = "png"))]
    pub fn to_png(&self) -> Option<Vec<u8>> {
        None
    }

    /// Average blocks of 8-bit samples down to a smaller size.
    fn scale_down(&mut self, w: usize, h: usize) {
        let mut out = Vec::with_capacity(w * h * self.comps);
        let span = |i: usize, n: usize, old: usize| {
            let start = i * old / n;
            start..((i + 1) * old).div_ceil(n).max(start + 1).min(old)
        };
        for y in 0..h {
            let rows = span(y, h, self.height);
            for x in 0..w {
                let cols = span(x, w, self.width);
                let count = rows.len() * cols.len();
                for c in 0..self.comps {
                    let sum: usize = rows
                        .clone()
                        .flat_map(|r| cols.clone().map(move |k| (r, k)))
                        .map(|(r, k)| usize::from(self.data[(r * self.width + k) * self.comps + c]))
                        .sum();
                    out.push(((sum + count / 2) / count) as u8);
                }
            }
        }
        (self.width, self.height, self.data) = (w, h, out);
    }
}

/// Re-encode an image as JPEG with at most `max_w` × `max_h` pixels. `None`
/// if it is not suited or would not get at least a tenth smaller.
pub(crate) fn shrink_image(
    doc: &Document,
    image: &Stream,
    max_w: usize,
    max_h: usize,
    quality: u8,
) -> Option<Stream> {
    let dict = &image.dict;
    // Colour-keyed transparency needs exact colours, matte images exact alignment.
    let keyed = matches!(get(doc, dict, b"Mask"), Some(Object::Array(_)));
    let matte =
        as_dict(doc, dict.get(b"SMask").unwrap_or(&Object::Null)).is_some_and(|m| m.has(b"Matte"));
    if keyed || matte || matches!(get(doc, dict, b"ImageMask"), Some(Object::Boolean(true))) {
        return None;
    }
    let mut raster = raster(doc, image).filter(|r| r.bits == 8 && r.palette.is_none())?;
    // Keep the proportions, and do not blur for a marginal gain.
    let factor = (max_w as f64 / raster.width as f64).max(max_h as f64 / raster.height as f64);
    if factor < 0.9 {
        let scaled = |n: usize| ((n as f64 * factor).round() as usize).max(1);
        let (w, h) = (scaled(raster.width), scaled(raster.height));
        raster.scale_down(w, h);
    }
    let data = encode_jpeg(
        &raster.data,
        raster.width,
        raster.height,
        raster.comps,
        quality,
    )?;
    if data.len() * 10 > image.content.len() * 9 {
        return None;
    }
    let mut dict = dict.clone();
    // The samples are already decoded.
    for key in [&b"DecodeParms"[..], b"Decode", b"Length"] {
        dict.remove(key);
    }
    dict.set("Filter", "DCTDecode");
    dict.set("BitsPerComponent", 8);
    dict.set("Width", raster.width as i64);
    dict.set("Height", raster.height as i64);
    Some(Stream::new(dict, data))
}
