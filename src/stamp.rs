//! Text stamps: watermarks, headers, footers and page numbers.

use lopdf::dictionary;

use crate::document::PdfDocument;
use crate::embed::Encoder;
use crate::error::{Error, Result};
use crate::fonts::{FontInfo, encode_win_ansi};
use crate::geometry::{Matrix, Rect};
use crate::objects::{
    fmt_num, hex_string, inherited_page_attr, owned_subdict, page_media_box, page_resources,
    rect_of, resolve, unique_name, wrap_page_content,
};

/// Where a stamp goes on the page, as the reader sees it (after page rotation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StampPosition {
    TopLeft,
    TopCenter,
    TopRight,
    Center,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

/// A line of text drawn on pages. See [`PdfDocument::stamp_text`].
#[derive(Debug, Clone, PartialEq)]
pub struct TextStamp {
    /// The text. `{page}` and `{pages}` are replaced by the page number and
    /// the page count.
    pub text: String,
    pub position: StampPosition,
    /// Font size in points (the font is Helvetica, unless the text needs the
    /// [fallback font](PdfDocument::set_fallback_font)).
    pub font_size: f64,
    /// RGB, 0.0–1.0.
    pub color: [f64; 3],
    /// 0.0 (invisible) to 1.0 (opaque).
    pub opacity: f64,
    /// Counter-clockwise rotation in degrees, around the middle of the text.
    pub rotation: f64,
    /// Distance from the page edges in points.
    pub margin: f64,
    /// Draw below the page content instead of on top of it.
    pub behind: bool,
}

impl TextStamp {
    /// Small black text, for headers, footers and page numbers.
    pub fn new(text: impl Into<String>, position: StampPosition) -> Self {
        TextStamp {
            text: text.into(),
            position,
            font_size: 10.0,
            color: [0.0; 3],
            opacity: 1.0,
            rotation: 0.0,
            margin: 28.0,
            behind: false,
        }
    }

    /// Large translucent diagonal text across the middle of the page.
    pub fn watermark(text: impl Into<String>) -> Self {
        TextStamp {
            font_size: 60.0,
            color: [0.5; 3],
            opacity: 0.3,
            rotation: 45.0,
            ..TextStamp::new(text, StampPosition::Center)
        }
    }
}

impl PdfDocument {
    /// The CropBox, limited to the MediaBox.
    pub(crate) fn visible_box(&self, page_id: lopdf::ObjectId) -> Rect {
        let media = page_media_box(&self.doc, page_id);
        inherited_page_attr(&self.doc, page_id, b"CropBox")
            .and_then(|o| rect_of(&self.doc, &o))
            .and_then(|c| c.intersection(&media))
            .unwrap_or(media)
    }

    /// The visible area of a page and the matrix from the page as displayed
    /// (origin bottom-left, after `/Rotate`) to PDF user space.
    pub(crate) fn displayed_page(&self, page_id: lopdf::ObjectId) -> (f64, f64, Matrix) {
        let b = self.visible_box(page_id);
        let rotate = inherited_page_attr(&self.doc, page_id, b"Rotate")
            .and_then(|o| resolve(&self.doc, &o).as_i64().ok())
            .unwrap_or(0)
            .rem_euclid(360);
        let (w, h) = (b.width(), b.height());
        match rotate {
            90 => (h, w, Matrix::new(0.0, 1.0, -1.0, 0.0, b.x1, b.y0)),
            180 => (w, h, Matrix::new(-1.0, 0.0, 0.0, -1.0, b.x1, b.y1)),
            270 => (h, w, Matrix::new(0.0, -1.0, 1.0, 0.0, b.x0, b.y1)),
            _ => (w, h, Matrix::translate(b.x0, b.y0)),
        }
    }

    /// Draw a line of text on the given pages (1-based).
    ///
    /// Text with characters outside WinAnsi (Western European) needs a
    /// [fallback font](PdfDocument::set_fallback_font) and fails without one.
    ///
    /// ```no_run
    /// # let mut doc = rustpdf::PdfDocument::open("in.pdf")?;
    /// use rustpdf::{StampPosition, TextStamp};
    /// doc.stamp_all_pages(&TextStamp::watermark("DRAFT"))?;
    /// doc.stamp_all_pages(&TextStamp::new("Page {page} of {pages}", StampPosition::BottomCenter))?;
    /// # Ok::<(), rustpdf::Error>(())
    /// ```
    pub fn stamp_text(&mut self, pages: &[u32], stamp: &TextStamp) -> Result<()> {
        self.check_pages(pages)?;
        if pages.is_empty() {
            return Ok(());
        }
        // What gets drawn: the placeholders become digits.
        let all_text = stamp.text.replace("{pages}", "").replace("{page}", "") + "0123456789";
        let fallback = self.fallback_font.as_ref();
        let enc = match Encoder::fallback(&mut self.doc, fallback, &all_text)? {
            Some(enc) => enc,
            None if encode_win_ansi(&all_text).1 => Encoder::simple(FontInfo::helvetica()),
            None => {
                return Err(Error::InvalidValue {
                    field: "stamp text".into(),
                    reason: "contains characters that neither Helvetica (WinAnsi) nor the \
                             fallback font can show"
                        .into(),
                });
            }
        };
        let count = self.page_count().to_string();
        let font_id = enc.embedded_id().unwrap_or_else(|| {
            self.doc.add_object(dictionary! {
                "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
                "Encoding" => "WinAnsiEncoding",
            })
        });
        let alpha = stamp.opacity.clamp(0.0, 1.0);
        let gs_id = self
            .doc
            .add_object(dictionary! { "Type" => "ExtGState", "ca" => alpha, "CA" => alpha });
        let metrics = &enc.info;

        for page in pages {
            let page_id = self.page_id(*page)?;
            let text = stamp
                .text
                .replace("{pages}", &count)
                .replace("{page}", &page.to_string());
            let (bytes, _) = enc.encode(&text);
            let width = metrics.text_width(&bytes, stamp.font_size);
            let height = metrics.ascent * stamp.font_size;

            let (pw, ph, to_user) = self.displayed_page(page_id);
            use StampPosition::*;
            let m = stamp.margin;
            let cx = match stamp.position {
                TopLeft | BottomLeft => m + width / 2.0,
                TopRight | BottomRight => pw - m - width / 2.0,
                TopCenter | Center | BottomCenter => pw / 2.0,
            };
            let cy = match stamp.position {
                TopLeft | TopCenter | TopRight => ph - m - height / 2.0,
                BottomLeft | BottomCenter | BottomRight => m + height / 2.0,
                Center => ph / 2.0,
            };
            let (sin, cos) = stamp.rotation.to_radians().sin_cos();
            let tm = Matrix::translate(-width / 2.0, -height / 2.0)
                .then(&Matrix::new(cos, sin, -sin, cos, cx, cy))
                .then(&to_user);

            let mut resources = page_resources(&self.doc, page_id);
            let mut fonts = owned_subdict(&self.doc, &resources, b"Font");
            let font = unique_name(&fonts, "StampF");
            fonts.set(font.clone(), font_id);
            resources.set("Font", fonts);
            let mut states = owned_subdict(&self.doc, &resources, b"ExtGState");
            let gs = unique_name(&states, "StampG");
            states.set(gs.clone(), gs_id);
            resources.set("ExtGState", states);

            let [r, g, b] = stamp.color.map(fmt_num);
            let ops = format!(
                "/Artifact BMC q /{gs} gs {r} {g} {b} rg BT /{font} {} Tf {} {} {} {} {} {} Tm {} Tj ET Q EMC\n",
                fmt_num(stamp.font_size),
                fmt_num(tm.a),
                fmt_num(tm.b),
                fmt_num(tm.c),
                fmt_num(tm.d),
                fmt_num(tm.e),
                fmt_num(tm.f),
                hex_string(&bytes),
            );
            let (under, over) = if stamp.behind {
                (ops.as_str(), "")
            } else {
                ("", ops.as_str())
            };
            wrap_page_content(&mut self.doc, page_id, under, over)?;
            self.doc
                .get_dictionary_mut(page_id)?
                .set("Resources", resources);
        }
        Ok(())
    }

    /// [`PdfDocument::stamp_text`] on every page.
    pub fn stamp_all_pages(&mut self, stamp: &TextStamp) -> Result<()> {
        let pages: Vec<u32> = (1..=self.page_count()).collect();
        self.stamp_text(&pages, stamp)
    }
}
