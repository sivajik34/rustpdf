//! Blanking the pixels of an image that fall in redaction areas.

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
const MAX_DECODED: usize = 1 << 30;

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
fn encode_jpeg(data: &[u8], w: usize, h: usize, comps: usize) -> Option<Vec<u8>> {
    use jpeg_encoder::{ColorType, Encoder};
    let color = if comps == 1 {
        ColorType::Luma
    } else {
        ColorType::Rgb
    };
    let mut out = Vec::new();
    Encoder::new(&mut out, 92)
        .encode(data, w.try_into().ok()?, h.try_into().ok()?, color)
        .ok()?;
    Some(out)
}

#[cfg(not(feature = "jpeg"))]
fn decode_jpeg(_: &Stream, _: usize, _: usize, _: usize) -> Option<Vec<u8>> {
    None
}

#[cfg(not(feature = "jpeg"))]
fn encode_jpeg(_: &[u8], _: usize, _: usize, _: usize) -> Option<Vec<u8>> {
    None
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

    let bpp = bpc.checked_mul(comps)?;
    let row_len = w.checked_mul(bpp)?.div_ceil(8);
    let len = row_len.checked_mul(h).filter(|l| *l <= MAX_DECODED)?;
    let jpeg = is_jpeg(image);
    let mut data = if jpeg {
        if bpc != 8 {
            return None;
        }
        decode_jpeg(image, w, h, comps)?
    } else if dict.has(b"Filter") {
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
        Stream::new(dict, encode_jpeg(&data, w, h, comps)?)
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
