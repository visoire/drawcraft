//! Text extraction from PDF pages, for search.
//!
//! The text is read from the page's content stream through the PDF interpreter, so it follows the
//! document's own fonts and `ToUnicode` maps. Glyphs without a known Unicode value are skipped.
//! Invisible text (render mode 3, as written by text-recognition layers) is included.
//!
//! The result is a derived cache entry: it is never stored in a notebook and never synchronised.
//! Coordinates are PDF points with the origin at the top left of the displayed (rotated) page.

use std::sync::Arc;

use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::util::TransformExt;
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
    InterpreterCache, InterpreterSettings, SoftMask, interpret_page,
};
use hayro::kurbo::{BezPath, Point, Rect, Shape};

use crate::pdf::{PdfError, open_pdf};

/// Most text runs (lines) kept per page.
pub const MAX_RUNS_PER_PAGE: usize = 20_000;
/// Most UTF-8 bytes of text kept per page.
pub const MAX_TEXT_BYTES_PER_PAGE: usize = 1024 * 1024;
/// Most glyphs read per page; further glyphs are ignored and the page is marked truncated.
pub const MAX_GLYPHS_PER_PAGE: usize = 200_000;

/// Glyph space of the interpreter has 1000 units per em.
const UNITS_PER_EM: f64 = 1000.0;
/// A gap wider than this many em inside a line becomes a space.
const SPACE_GAP_EM: f64 = 0.2;
/// A gap wider than this many em, or a jump backwards, starts a new run.
const RUN_BREAK_EM: f64 = 3.0;
/// A baseline shift of more than this many em starts a new run.
const LINE_SHIFT_EM: f64 = 0.5;

/// One line of text on a PDF page.
#[derive(Clone, Debug, PartialEq)]
pub struct PdfTextRun {
    /// The text of the run, with spaces inserted at wide gaps.
    pub text: String,
    /// `[x, y, width, height]` of the whole run.
    pub rect: [f32; 4],
    /// Right edge (x) of every character of `text`, in order. Same length as `text.chars()`.
    pub char_ends: Vec<f32>,
}

impl PdfTextRun {
    /// Left edge of the character at `index` (the previous character's right edge).
    #[must_use]
    pub fn char_start(&self, index: usize) -> f32 {
        if index == 0 {
            self.rect[0]
        } else {
            self.char_ends
                .get(index - 1)
                .copied()
                .unwrap_or(self.rect[0])
        }
    }

    /// Rectangle covering the characters `from..to` (character indexes, `to` exclusive).
    #[must_use]
    pub fn span_rect(&self, from: usize, to: usize) -> [f32; 4] {
        let count = self.char_ends.len();
        let from = from.min(count.saturating_sub(1));
        let to = to.clamp(from + 1, count.max(1));
        let x0 = self.char_start(from);
        let x1 = self
            .char_ends
            .get(to - 1)
            .copied()
            .unwrap_or(self.rect[0] + self.rect[2]);
        [x0, self.rect[1], (x1 - x0).max(0.0), self.rect[3]]
    }
}

/// The text of one page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PdfPageText {
    /// Page size in points as displayed.
    pub page_size: [f32; 2],
    /// Lines in content-stream order.
    pub runs: Vec<PdfTextRun>,
    /// `true` when a limit cut the text off.
    pub truncated: bool,
}

/// One positioned character before grouping.
struct RawChar {
    ch: char,
    x0: f64,
    x1: f64,
    baseline: f64,
    em: f64,
}

#[derive(Default)]
struct Collector {
    chars: Vec<RawChar>,
    glyphs_seen: usize,
    truncated: bool,
}

impl Device<'_> for Collector {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'_>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'_>>, _: BlendMode) {}
    fn draw_image(&mut self, _: Image<'_, '_>, _: ImageDrawProps<'_>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, '_>, props: DrawProps<'_>, _: &DrawMode) {
        let glyphs = run.glyphs();
        for (index, glyph) in glyphs.iter().enumerate() {
            if self.glyphs_seen >= MAX_GLYPHS_PER_PAGE {
                self.truncated = true;
                return;
            }
            self.glyphs_seen += 1;
            let Some(text) = glyph.as_unicode() else {
                continue;
            };
            let m = props.transform * glyph.transform();
            let origin = m * Point::new(0.0, 0.0);
            let top = m * Point::new(0.0, UNITS_PER_EM);
            let em = (top - origin).hypot();
            // Width: distance to the next glyph of the run, else the glyph's own extent.
            let next_x = glyphs.get(index + 1).map(|next| {
                let n = props.transform * next.transform() * Point::new(0.0, 0.0);
                n.x - origin.x
            });
            let own = match &**glyph {
                Glyph::Outline(outline) => {
                    (m * outline.outline()).bounding_box().max_x() - origin.x
                }
                Glyph::Type3(t3) => {
                    f64::from(t3.advance_width().unwrap_or(500.0)) * em / UNITS_PER_EM
                }
            };
            let width = match next_x {
                Some(dx) if dx > 0.0 && dx < RUN_BREAK_EM * em => dx,
                _ => own.max(0.0),
            };
            if ![origin.x, origin.y, em, width]
                .iter()
                .all(|v| v.is_finite())
                || em <= 0.0
            {
                continue;
            }
            let chars: Vec<char> = match text {
                BfString::Char(c) => vec![c],
                BfString::String(s) => s.chars().collect(),
            };
            let n = chars.len().max(1) as f64;
            for (i, ch) in chars.into_iter().enumerate() {
                let part = width / n;
                let x0 = origin.x + part * i as f64;
                self.chars.push(RawChar {
                    ch,
                    x0,
                    x1: x0 + part,
                    baseline: origin.y,
                    em,
                });
            }
        }
    }
}
/// Groups raw characters into lines.
fn group(chars: &[RawChar]) -> (Vec<PdfTextRun>, bool) {
    let mut runs: Vec<PdfTextRun> = Vec::new();
    let mut truncated = false;
    let mut total_bytes = 0usize;
    let mut cur: Option<RunBuilder> = None;
    for c in chars {
        let start_new = match &cur {
            None => true,
            Some(b) => {
                let gap = c.x0 - b.last_x1;
                (c.baseline - b.baseline).abs() > LINE_SHIFT_EM * b.em
                    || gap > RUN_BREAK_EM * b.em
                    || gap < -RUN_BREAK_EM * b.em
            }
        };
        if start_new {
            if let Some(b) = cur.take()
                && !push_run(&mut runs, b, &mut total_bytes)
            {
                return (runs, true);
            }
            cur = Some(RunBuilder::new(c));
            continue;
        }
        if let Some(b) = cur.as_mut() {
            b.push(c);
        }
    }
    if let Some(b) = cur.take()
        && !push_run(&mut runs, b, &mut total_bytes)
    {
        truncated = true;
    }
    (runs, truncated)
}

/// Adds a finished run. Returns `false` when a limit was hit.
fn push_run(runs: &mut Vec<PdfTextRun>, builder: RunBuilder, total_bytes: &mut usize) -> bool {
    let Some(run) = builder.finish() else {
        return true;
    };
    if runs.len() >= MAX_RUNS_PER_PAGE || *total_bytes + run.text.len() > MAX_TEXT_BYTES_PER_PAGE {
        return false;
    }
    *total_bytes += run.text.len();
    runs.push(run);
    true
}

struct RunBuilder {
    text: String,
    ends: Vec<f64>,
    x_start: f64,
    last_x1: f64,
    baseline: f64,
    em: f64,
    top: f64,
}

impl RunBuilder {
    fn new(first: &RawChar) -> Self {
        let mut b = Self {
            text: String::new(),
            ends: Vec::new(),
            x_start: first.x0,
            last_x1: first.x0,
            baseline: first.baseline,
            em: first.em,
            top: first.baseline - first.em,
        };
        b.push(first);
        b
    }

    fn push(&mut self, c: &RawChar) {
        let gap = c.x0 - self.last_x1;
        if gap > SPACE_GAP_EM * self.em && !self.text.ends_with(' ') && !c.ch.is_whitespace() {
            self.text.push(' ');
            self.ends.push(c.x0);
        }
        self.text.push(c.ch);
        self.ends.push(c.x1.max(c.x0));
        self.last_x1 = self.last_x1.max(c.x1);
        self.top = self.top.min(c.baseline - c.em);
    }

    fn finish(self) -> Option<PdfTextRun> {
        let trimmed = self.text.trim_end().chars().count();
        let leading = self.text.chars().take_while(|c| c.is_whitespace()).count();
        if trimmed == leading {
            return None;
        }
        let text: String = self.text.chars().take(trimmed).skip(leading).collect();
        let ends: Vec<f64> = self
            .ends
            .iter()
            .copied()
            .take(trimmed)
            .skip(leading)
            .collect();
        let x0 = if leading == 0 {
            self.x_start
        } else {
            self.ends.get(leading - 1).copied().unwrap_or(self.x_start)
        };
        let x1 = ends.last().copied().unwrap_or(x0);
        let height = (self.baseline - self.top).max(self.em);
        Some(PdfTextRun {
            text,
            rect: [
                x0 as f32,
                self.top as f32,
                (x1 - x0).max(0.0) as f32,
                height as f32,
            ],
            char_ends: ends.into_iter().map(|e| e as f32).collect(),
        })
    }
}

/// Reads the text of page `page_index` (0-based) of a PDF.
///
/// # Errors
/// [`PdfError`] when the bytes are not a readable PDF or the page does not exist. Text beyond the
/// limits is dropped and reported through [`PdfPageText::truncated`], not as an error.
pub fn extract_pdf_page_text(
    bytes: Arc<Vec<u8>>,
    page_index: usize,
) -> Result<PdfPageText, PdfError> {
    let pdf = open_pdf(bytes)?;
    let pages = pdf.pages();
    let page_count = pages.len();
    let Some(page) = pages.get(page_index) else {
        return Err(PdfError::PageOutOfBounds {
            page_index,
            page_count,
        });
    };
    let (w, h) = page.render_dimensions();
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return Err(PdfError::Invalid("page has no usable size".to_string()));
    }
    let cache = InterpreterCache::new();
    let mut context = Context::new(
        page.initial_transform(true).to_kurbo(),
        Rect::new(0.0, 0.0, f64::from(w), f64::from(h)),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut collector = Collector::default();
    interpret_page(page, &mut context, &mut collector);
    let (runs, grouped_truncated) = group(&collector.chars);
    Ok(PdfPageText {
        page_size: [w, h],
        runs,
        truncated: collector.truncated || grouped_truncated,
    })
}

/// Most pictures reported per page.
pub const MAX_PICTURES_PER_PAGE: usize = 256;
/// Pictures that together cover more of the page than this are taken to be a scan of it.
const SCAN_COVERAGE: f64 = 0.5;

struct Pictures {
    page: Rect,
    found: Vec<Rect>,
}

impl Device<'_> for Pictures {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'_>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'_>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, '_>, _: DrawProps<'_>, _: &DrawMode) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_image(&mut self, image: Image<'_, '_>, props: ImageDrawProps<'_>) {
        // A stencil is painted in the current colour like text, so it is filtered like text.
        if matches!(image, Image::Stencil(_)) || self.found.len() >= MAX_PICTURES_PER_PAGE {
            return;
        }
        let pixels = Rect::new(
            0.0,
            0.0,
            f64::from(image.width()),
            f64::from(image.height()),
        );
        let area = props
            .transform
            .transform_rect_bbox(pixels)
            .intersect(self.page);
        if area.width() > 0.0 && area.height() > 0.0 {
            self.found.push(area);
        }
    }
}

/// Where the pictures of a page are, as `[x, y, width, height]` fractions of the displayed page
/// with the origin at its top left. Empty for a scanned page, where the picture is the page.
///
/// # Errors
/// [`PdfError`] when the bytes are not a readable PDF or the page does not exist.
pub fn pdf_picture_rects(
    bytes: Arc<Vec<u8>>,
    page_index: usize,
) -> Result<Vec<[f32; 4]>, PdfError> {
    let pdf = open_pdf(bytes)?;
    let pages = pdf.pages();
    let page_count = pages.len();
    let Some(page) = pages.get(page_index) else {
        return Err(PdfError::PageOutOfBounds {
            page_index,
            page_count,
        });
    };
    let (w, h) = page.render_dimensions();
    let (w, h) = (f64::from(w), f64::from(h));
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
        return Err(PdfError::Invalid("page has no usable size".to_string()));
    }
    let bounds = Rect::new(0.0, 0.0, w, h);
    let cache = InterpreterCache::new();
    let mut context = Context::new(
        page.initial_transform(true).to_kurbo(),
        bounds,
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut pictures = Pictures {
        page: bounds,
        found: Vec::new(),
    };
    interpret_page(page, &mut context, &mut pictures);
    let covered: f64 = pictures.found.iter().map(Rect::area).sum();
    if covered > SCAN_COVERAGE * bounds.area() {
        return Ok(Vec::new());
    }
    Ok(pictures
        .found
        .iter()
        .map(|r| {
            [
                (r.x0 / w) as f32,
                (r.y0 / h) as f32,
                (r.width() / w) as f32,
                (r.height() / h) as f32,
            ]
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_located_and_a_scan_is_not() {
        let image = "BI /W 1 /H 1 /CS /G /BPC 8 ID A EI";
        let small = pdf_with_content(&format!("q 100 0 0 50 72 600 cm {image} Q"));
        let found = pdf_picture_rects(Arc::new(small), 0).unwrap();
        assert_eq!(found.len(), 1);
        let want = [72.0 / 612.0, 142.0 / 792.0, 100.0 / 612.0, 50.0 / 792.0];
        for (got, want) in found[0].iter().zip(want) {
            assert!((got - want).abs() < 0.002, "{:?}", found[0]);
        }

        let scan = pdf_with_content(&format!("q 612 0 0 792 0 0 cm {image} Q"));
        assert!(pdf_picture_rects(Arc::new(scan), 0).unwrap().is_empty());
        assert!(pdf_picture_rects(Arc::new(b"nonsense".to_vec()), 0).is_err());
    }

    /// Builds a one-page PDF (US-letter-ish 612x792) around `content`.
    fn pdf_with_content(content: &str) -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), content),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", i + 1, body).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
                objects.len() + 1,
                xref
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn lines_come_back_in_order_with_positions_in_top_left_points() {
        let pdf = pdf_with_content(
            "BT /F1 12 Tf 72 700 Td (Hello World) Tj 0 -20 Td (Second line) Tj ET",
        );
        let page = extract_pdf_page_text(Arc::new(pdf), 0).unwrap();
        let texts: Vec<&str> = page.runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["Hello World", "Second line"]);
        let first = &page.runs[0];
        assert!(
            (first.rect[0] - 72.0).abs() < 1.0,
            "x was {}",
            first.rect[0]
        );
        // Baseline at 792 - 700 = 92 from the top; the rectangle sits just above it.
        assert!(
            first.rect[1] > 70.0 && first.rect[1] < 92.0,
            "y was {}",
            first.rect[1]
        );
        assert!(
            first.rect[2] > 40.0 && first.rect[2] < 80.0,
            "w was {}",
            first.rect[2]
        );
        assert!(
            page.runs[1].rect[1] > first.rect[1],
            "second line must be lower"
        );
        assert_eq!(first.char_ends.len(), first.text.chars().count());
        assert!(!page.truncated);
    }

    #[test]
    fn a_span_rect_covers_only_the_matched_characters() {
        let pdf = pdf_with_content("BT /F1 12 Tf 72 700 Td (Hello World) Tj ET");
        let page = extract_pdf_page_text(Arc::new(pdf), 0).unwrap();
        let run = &page.runs[0];
        let word = run.span_rect(6, 11);
        assert!(
            word[0] > run.rect[0] + 20.0,
            "word starts after Hello: {word:?}"
        );
        assert!((word[0] + word[2] - (run.rect[0] + run.rect[2])).abs() < 0.5);
    }

    #[test]
    fn invisible_text_is_extracted() {
        let pdf = pdf_with_content("BT 3 Tr /F1 12 Tf 72 700 Td (Scanned words) Tj ET");
        let page = extract_pdf_page_text(Arc::new(pdf), 0).unwrap();
        assert_eq!(page.runs[0].text, "Scanned words");
    }

    #[test]
    fn a_wide_gap_starts_a_new_run_and_a_small_gap_is_a_space() {
        let pdf =
            pdf_with_content("BT /F1 12 Tf 72 700 Td (A) Tj 15 0 Td (B) Tj 200 0 Td (C) Tj ET");
        let page = extract_pdf_page_text(Arc::new(pdf), 0).unwrap();
        let texts: Vec<&str> = page.runs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["A B", "C"]);
    }

    #[test]
    fn damaged_input_is_an_error_not_a_panic() {
        let good = pdf_with_content("BT /F1 12 Tf 72 700 Td (Hi) Tj ET");
        for cut in [0, 4, 20, good.len() / 2, good.len() - 10] {
            let _ = extract_pdf_page_text(Arc::new(good[..cut].to_vec()), 0);
        }
        assert!(extract_pdf_page_text(Arc::new(b"not a pdf at all".to_vec()), 0).is_err());
        assert!(extract_pdf_page_text(Arc::new(Vec::new()), 0).is_err());
        let mut flipped = good.clone();
        for i in (0..flipped.len()).step_by(7) {
            flipped[i] ^= 0x5a;
        }
        let _ = extract_pdf_page_text(Arc::new(flipped), 0);
    }

    #[test]
    fn a_page_past_the_end_is_reported_with_the_page_count() {
        let pdf = pdf_with_content("BT /F1 12 Tf 72 700 Td (Hi) Tj ET");
        match extract_pdf_page_text(Arc::new(pdf), 3) {
            Err(PdfError::PageOutOfBounds {
                page_index: 3,
                page_count: 1,
            }) => {}
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn text_past_the_glyph_limit_is_cut_and_marked() {
        let long = "A".repeat(MAX_GLYPHS_PER_PAGE + 50);
        let pdf = pdf_with_content(&format!("BT /F1 1 Tf 0 700 Td ({long}) Tj ET"));
        let page = extract_pdf_page_text(Arc::new(pdf), 0).unwrap();
        assert!(page.truncated);
        let kept: usize = page.runs.iter().map(|r| r.text.chars().count()).sum();
        assert!(kept <= MAX_GLYPHS_PER_PAGE + 20_000, "kept {kept}");
    }
}
