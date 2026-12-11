//! Ink strokes as real PDF annotations (`/Subtype /Ink`) for pages copied from a source PDF.
//!
//! Every stroke becomes one annotation with its own appearance stream, so any reader draws it and
//! can select, move or delete it on its own. The `/NM` name `drawcraft:<stroke id>` marks the
//! annotation as ours. Only strokes become annotations; text, shapes and images stay in the
//! overlay that sits under the annotations.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::Arc;

use drawcraft_doc::{InkStroke, StrokeId};
use drawcraft_geom::{Point, rdp_indices};

use crate::pdf_writer::{ByteWriter, PdfWriter, write_pdf_f64, write_pdf_literal_string};

/// Most stroke annotations written for one page; further strokes stay in the flattened overlay.
pub const MAX_ANNOTATIONS_PER_PAGE: usize = 5_000;

/// Most points in the `/InkList` of one annotation. Longer strokes are thinned, never cut.
pub const MAX_INK_POINTS_PER_ANNOTATION: usize = 20_000;

/// Distance, in PDF points, that thinning of `/InkList` points may move the line.
const INK_LIST_TOLERANCE_PT: f64 = 0.1;

/// Prefix of the `/NM` value of every annotation written here.
pub const ANNOTATION_NAME_PREFIX: &str = "drawcraft:";

/// Result of writing the stroke annotations of one page.
#[derive(Debug, Default)]
pub(crate) struct InkAnnotations {
    /// Object ids of the annotation dictionaries, in stroke order.
    pub(crate) ids: Vec<usize>,
    /// Strokes that are now annotations and must not be drawn in the overlay again.
    pub(crate) emitted: HashSet<StrokeId>,
}

fn num(v: f64) -> String {
    let mut out = Vec::with_capacity(16);
    write_pdf_f64(v, &mut out);
    String::from_utf8(out).unwrap_or_else(|_| "0".to_owned())
}

fn apply(m: [f64; 6], x: f64, y: f64) -> Point {
    Point {
        x: m[0] * x + m[2] * y + m[4],
        y: m[1] * x + m[3] * y + m[5],
    }
}

/// Thins `points` to at most `max` points: Ramer-Douglas-Peucker with a growing tolerance, then,
/// only if that is not enough, an even pick. The first and last point always stay.
pub(crate) fn thin_points(points: &[Point], tolerance: f64, max: usize) -> Vec<Point> {
    let max = max.max(2);
    let mut eps = tolerance;
    for _ in 0..40 {
        let kept: Vec<Point> = rdp_indices(points, eps)
            .into_iter()
            .filter_map(|i| points.get(i).copied())
            .collect();
        if kept.len() <= max {
            return kept;
        }
        eps *= 2.0;
    }
    let step = points.len().div_ceil(max).max(1);
    let mut out: Vec<Point> = points.iter().copied().step_by(step).collect();
    if let (Some(&last), Some(out_last)) = (points.last(), out.last_mut())
        && out_last.distance(last) > 0.0
    {
        if out.len() >= max {
            out.pop();
        }
        out.push(last);
    }
    out
}

fn ap_resources(states: &[(bool, u8)]) -> String {
    if states.is_empty() {
        return "<< >>".to_owned();
    }
    let mut res = String::from("<< /ExtGState <<");
    for (idx, &(is_hi, alpha_q)) in states.iter().enumerate() {
        let alpha = f32::from(alpha_q) / 255.0;
        let bm = if is_hi { "/Multiply" } else { "/Normal" };
        let _ = write!(
            res,
            " /GS{idx} << /Type /ExtGState /ca {alpha:.3} /CA {alpha:.3} /BM {bm} >>"
        );
    }
    res.push_str(" >> >>");
    res
}

/// Writes one `/Ink` annotation per stroke (up to [`MAX_ANNOTATIONS_PER_PAGE`]). `matrix` maps
/// page pixel space to the source page's user space. Strokes without a drawable outline are
/// skipped and not reported as emitted.
pub(crate) fn emit_ink_annotations(
    w: &mut PdfWriter,
    strokes: &[Arc<InkStroke>],
    matrix: [f64; 6],
    page_id: usize,
) -> InkAnnotations {
    let mut result = InkAnnotations::default();
    let scale = (matrix[0] * matrix[3] - matrix[1] * matrix[2]).abs().sqrt();
    if !scale.is_finite() || scale <= 0.0 {
        return result;
    }
    for stroke in strokes {
        if result.ids.len() >= MAX_ANNOTATIONS_PER_PAGE {
            break;
        }
        let Some(ap) = crate::export::stroke_appearance(stroke) else {
            continue;
        };
        let b = stroke.bounds;
        let corners = [
            apply(matrix, b.x, b.y),
            apply(matrix, b.x + b.w, b.y),
            apply(matrix, b.x, b.y + b.h),
            apply(matrix, b.x + b.w, b.y + b.h),
        ];
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for c in corners {
            x0 = x0.min(c.x);
            y0 = y0.min(c.y);
            x1 = x1.max(c.x);
            y1 = y1.max(c.y);
        }
        if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
            continue;
        }
        let pad = 1.0;
        let rect = format!(
            "[{} {} {} {}]",
            num(x0 - pad),
            num(y0 - pad),
            num(x1 + pad),
            num(y1 + pad)
        );

        let user_points: Vec<Point> = stroke
            .smoothed_points
            .iter()
            .map(|s| apply(matrix, s.x, s.y))
            .filter(|p| p.x.is_finite() && p.y.is_finite())
            .collect();
        let thinned = thin_points(
            &user_points,
            INK_LIST_TOLERANCE_PT,
            MAX_INK_POINTS_PER_ANNOTATION,
        );

        let mut content = String::with_capacity(ap.body.len() + 96);
        content.push_str("q ");
        for coeff in matrix {
            content.push_str(&num(coeff));
            content.push(' ');
        }
        content.push_str("cm\n");
        content.push_str(&ap.body);
        content.push_str("Q\n");
        let ap_id = w.alloc();
        w.emit_stream(
            ap_id,
            &format!(
                "/Type /XObject /Subtype /Form /FormType 1 /BBox {rect} /Resources {} ",
                ap_resources(&ap.states)
            ),
            content.as_bytes(),
        );

        let mut dict = Vec::with_capacity(256 + thinned.len() * 14);
        let _ = write!(
            ByteWriter(&mut dict),
            "<< /Type /Annot /Subtype /Ink /Rect {rect} /F 4 /NM "
        );
        write_pdf_literal_string(
            format!("{ANNOTATION_NAME_PREFIX}{}", stroke.id.0).as_bytes(),
            &mut dict,
        );
        let color = crate::export::color_rgb_pdf(ap.color);
        let _ = write!(
            ByteWriter(&mut dict),
            " /P {page_id} 0 R /C [{color}] /CA {:.3} /BS << /W {} >> /InkList [[",
            ap.alpha.clamp(0.03, 1.0),
            num(f64::from(stroke.pen.size) * scale),
        );
        for (i, p) in thinned.iter().enumerate() {
            if i > 0 {
                dict.push(b' ');
            }
            write_pdf_f64(p.x, &mut dict);
            dict.push(b' ');
            write_pdf_f64(p.y, &mut dict);
        }
        let _ = write!(ByteWriter(&mut dict), "]] /AP << /N {ap_id} 0 R >> >>");
        let ann_id = w.alloc();
        w.emit_raw(ann_id, &dict);
        result.ids.push(ann_id);
        result.emitted.insert(stroke.id);
    }
    result
}

#[cfg(test)]
mod tests {
    use drawcraft_doc::{Document, EmbeddedPdf, PdfPageBackdrop, PenSettings, StrokeSample};
    use hayro::hayro_syntax::Pdf;
    use hayro::hayro_syntax::object::{Array, Dict, Name, Number};

    use super::*;
    use crate::export::{PdfInkMode, export_notebook_pdf_pages, export_notebook_pdf_pages_with};

    /// A 100 x 100 pt source page with a green background and one web link.
    fn source_pdf() -> Vec<u8> {
        let objects = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Resources << >> /Annots [5 0 R] >>\nendobj\n",
            "4 0 obj\n<< /Length 28 >>\nstream\n0 1 0 rg 0 0 100 100 re f\nendstream\nendobj\n",
            "5 0 obj\n<< /Type /Annot /Subtype /Link /Rect [0 0 50 50] /Border [0 0 0] /A << /S /URI /URI (https://example.org/) >> >>\nendobj\n",
        ];
        let mut raw = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for obj in objects {
            offsets.push(raw.len());
            raw.extend_from_slice(obj.as_bytes());
        }
        let xref = raw.len();
        raw.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for off in offsets {
            raw.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        raw.extend_from_slice(
            format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        raw
    }

    fn stroke(doc: &mut Document, pen: PenSettings, n: usize) -> Arc<InkStroke> {
        let id = doc.alloc_stroke_id();
        let pts: Vec<StrokeSample> = (0..n)
            .map(|i| {
                let x = 20.0 + i as f64 * 160.0 / n as f64;
                let y = 100.0 + (i as f64 * 0.37).sin() * 30.0;
                StrokeSample::from_xy_pressure(x, y, 0.6)
            })
            .collect();
        Arc::new(InkStroke::new(id, pen, pts.clone(), pts))
    }

    /// One page of 200 x 200 px backed by [`source_pdf`], carrying `strokes`.
    fn doc_with(strokes: Vec<Arc<InkStroke>>) -> Document {
        let mut doc = Document::new(200, 200);
        doc.pdf_documents.push(EmbeddedPdf {
            name: "source.pdf".to_owned(),
            bytes: Arc::new(source_pdf()),
        });
        doc.pdf_backdrop = Some(PdfPageBackdrop {
            pdf_index: 0,
            page_index: 0,
        });
        doc.strokes.extend(strokes);
        doc.sync_active_to_pages();
        doc
    }

    struct Annot {
        subtype: String,
        name: Option<String>,
        has_ap: bool,
        ink_points: usize,
    }

    fn annotations_of(bytes: &[u8], page: usize) -> Vec<Annot> {
        let pdf = Pdf::new(Arc::new(bytes.to_vec())).expect("exported PDF must parse");
        let page = pdf.pages().get(page).expect("page exists");
        let Some(annots) = page.raw().get::<Array<'_>>(b"Annots") else {
            return Vec::new();
        };
        annots
            .iter::<Dict<'_>>()
            .map(|d| Annot {
                subtype: d
                    .get::<Name<'_>>(b"Subtype")
                    .map(|n| String::from_utf8_lossy(n.as_ref()).into_owned())
                    .unwrap_or_default(),
                name: d
                    .get::<hayro::hayro_syntax::object::String<'_>>(b"NM")
                    .map(|s| String::from_utf8_lossy(s.as_bytes()).into_owned()),
                has_ap: d
                    .get::<Dict<'_>>(b"AP")
                    .is_some_and(|ap| ap.contains_key(b"N")),
                ink_points: d
                    .get::<Array<'_>>(b"InkList")
                    .map(|lists| {
                        lists
                            .iter::<Array<'_>>()
                            .map(|l| l.iter::<Number>().count() / 2)
                            .sum()
                    })
                    .unwrap_or(0),
            })
            .collect()
    }

    #[test]
    fn every_stroke_becomes_an_ink_annotation_and_the_link_stays() {
        let mut doc = doc_with(Vec::new());
        let strokes = vec![
            stroke(&mut doc, PenSettings::fountain_pen(), 40),
            stroke(&mut doc, PenSettings::highlighter(), 40),
            stroke(&mut doc, PenSettings::ball_pen(), 40),
        ];
        let ids: Vec<u64> = strokes.iter().map(|s| s.id.0).collect();
        let mut doc = doc_with(strokes);
        doc.sync_active_to_pages();

        let out = export_notebook_pdf_pages_with(&doc, &[0], PdfInkMode::Annotations);
        assert!(out.flattened_pages.is_empty(), "{:?}", out.flattened_pages);
        let annots = annotations_of(&out.bytes, 0);
        let ink: Vec<&Annot> = annots.iter().filter(|a| a.subtype == "Ink").collect();
        assert_eq!(ink.len(), 3);
        assert_eq!(annots.iter().filter(|a| a.subtype == "Link").count(), 1);
        for (a, id) in ink.iter().zip(&ids) {
            assert_eq!(a.name.as_deref(), Some(format!("drawcraft:{id}").as_str()));
            assert!(a.has_ap, "annotation without appearance stream");
            assert!(a.ink_points >= 2);
        }
    }

    #[test]
    fn the_annotated_export_renders_and_flatten_stays_unchanged() {
        let mut doc = doc_with(Vec::new());
        let s = stroke(&mut doc, PenSettings::fountain_pen(), 60);
        let h = stroke(&mut doc, PenSettings::highlighter(), 60);
        let doc = doc_with(vec![s, h]);

        let annotated = export_notebook_pdf_pages_with(&doc, &[0], PdfInkMode::Annotations).bytes;
        let rendered = crate::pdf::render_pdf_page_exact_rgba(Arc::new(annotated), 0, 200, 200)
            .expect("annotated export must render");
        assert_eq!((rendered.width, rendered.height), (200, 200));
        let inked = |rgba: &[u8]| {
            rgba.as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[0] > 40 || px[1] < 200)
                .count()
        };
        let annotated_inked = inked(&rendered.rgba);

        let flat = export_notebook_pdf_pages_with(&doc, &[0], PdfInkMode::Flatten);
        let flat_render =
            crate::pdf::render_pdf_page_exact_rgba(Arc::new(flat.bytes.clone()), 0, 200, 200)
                .expect("flattened export must render");
        let flat_inked = inked(&flat_render.rgba);
        assert!(flat_inked > 200, "the flattened strokes must be visible");
        // The annotations must draw the same strokes (anti-aliasing may differ a little).
        assert!(
            annotated_inked.abs_diff(flat_inked) * 4 <= flat_inked,
            "annotated {annotated_inked} px vs flattened {flat_inked} px"
        );
        assert!(flat.flattened_pages.is_empty());
        assert_eq!(flat.bytes, export_notebook_pdf_pages(&doc, &[0]));
        assert!(
            annotations_of(&flat.bytes, 0)
                .iter()
                .all(|a| a.subtype != "Ink")
        );
    }

    #[test]
    fn a_page_without_a_pdf_background_is_flattened_and_reported() {
        let mut doc = doc_with(Vec::new());
        let s = stroke(&mut doc, PenSettings::fountain_pen(), 30);
        let mut doc = doc_with(Vec::new());
        doc.add_page(None, None);
        doc.select_page(1);
        doc.pdf_backdrop = None;
        doc.strokes.push(s);
        doc.sync_active_to_pages();

        let out = export_notebook_pdf_pages_with(&doc, &[0, 1], PdfInkMode::Annotations);
        assert_eq!(out.flattened_pages, vec![1]);
        assert!(
            annotations_of(&out.bytes, 1)
                .iter()
                .all(|a| a.subtype != "Ink")
        );
    }

    #[test]
    fn text_stays_in_the_page_and_only_strokes_are_annotations() {
        let mut doc = doc_with(Vec::new());
        let s = stroke(&mut doc, PenSettings::fountain_pen(), 30);
        let mut doc = doc_with(vec![s]);
        doc.texts.push(Arc::new(drawcraft_doc::TextItem {
            text: "keep me".to_owned(),
            x: 40.0,
            y: 80.0,
            size: 20.0,
            ..drawcraft_doc::TextItem::default()
        }));
        doc.sync_active_to_pages();
        let out = export_notebook_pdf_pages_with(&doc, &[0], PdfInkMode::Annotations);
        assert!(out.flattened_pages.is_empty());
        let annots = annotations_of(&out.bytes, 0);
        assert_eq!(annots.iter().filter(|a| a.subtype == "Ink").count(), 1);
        let page_text = crate::pdf_text::extract_pdf_page_text(Arc::new(out.bytes), 0)
            .expect("text of the exported page");
        assert!(
            page_text.runs.iter().any(|r| r.text.contains("keep me")),
            "{:?}",
            page_text.runs
        );
    }

    #[test]
    fn more_strokes_than_the_limit_keep_the_rest_in_the_page() {
        let mut doc = doc_with(Vec::new());
        let strokes: Vec<Arc<InkStroke>> = (0..MAX_ANNOTATIONS_PER_PAGE + 100)
            .map(|_| stroke(&mut doc, PenSettings::ball_pen(), 3))
            .collect();
        let doc = doc_with(strokes);
        let out = export_notebook_pdf_pages_with(&doc, &[0], PdfInkMode::Annotations);
        assert_eq!(out.flattened_pages, vec![0]);
        let ink = annotations_of(&out.bytes, 0)
            .into_iter()
            .filter(|a| a.subtype == "Ink")
            .count();
        assert_eq!(ink, MAX_ANNOTATIONS_PER_PAGE);
    }

    #[test]
    fn a_very_long_stroke_is_thinned_not_cut() {
        let mut doc = doc_with(Vec::new());
        let long = stroke(&mut doc, PenSettings::fountain_pen(), 150_000);
        let doc = doc_with(vec![long]);
        let out = export_notebook_pdf_pages_with(&doc, &[0], PdfInkMode::Annotations);
        let annots = annotations_of(&out.bytes, 0);
        let ink: Vec<&Annot> = annots.iter().filter(|a| a.subtype == "Ink").collect();
        assert_eq!(ink.len(), 1);
        assert!(ink[0].ink_points >= 2);
        assert!(ink[0].ink_points <= MAX_INK_POINTS_PER_ANNOTATION);
    }

    fn line(n: usize) -> Vec<Point> {
        (0..n)
            .map(|i| Point {
                x: i as f64,
                y: (i as f64 * 0.37).sin() * 5.0,
            })
            .collect()
    }

    #[test]
    fn a_straight_line_thins_to_its_end_points() {
        let pts: Vec<Point> = (0..1000)
            .map(|i| Point {
                x: f64::from(i),
                y: 2.0 * f64::from(i),
            })
            .collect();
        let thin = thin_points(&pts, INK_LIST_TOLERANCE_PT, MAX_INK_POINTS_PER_ANNOTATION);
        assert_eq!(thin.len(), 2);
        assert_eq!(thin[0], pts[0]);
        assert_eq!(thin[1], pts[999]);
    }

    #[test]
    fn thinning_never_exceeds_the_limit_and_keeps_both_ends() {
        let pts = line(50_000);
        for max in [2, 3, 10, 500] {
            let thin = thin_points(&pts, 0.0001, max);
            assert!(thin.len() <= max, "{} > {max}", thin.len());
            assert!(thin.len() >= 2);
            assert_eq!(thin[0], pts[0]);
            assert_eq!(thin[thin.len() - 1], pts[pts.len() - 1]);
        }
    }

    #[test]
    fn short_or_empty_input_is_returned_as_it_is() {
        assert!(thin_points(&[], 0.1, 10).is_empty());
        let one = [Point { x: 1.0, y: 2.0 }];
        assert_eq!(thin_points(&one, 0.1, 10), one.to_vec());
    }

    #[test]
    fn the_limits_are_the_documented_ones() {
        assert_eq!(MAX_ANNOTATIONS_PER_PAGE, 5_000);
        assert_eq!(MAX_INK_POINTS_PER_ANNOTATION, 20_000);
    }
}
