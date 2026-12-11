//! Export tests for draw order, highlighters, vector images, PDF pass-through and metadata.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use drawcraft_color::Color;
use drawcraft_compose::export::{
    export_notebook_pdf, export_notebook_pdf_pages, render_document_svg,
};
use drawcraft_compose::render_document;
use drawcraft_doc::{
    Document, EmbeddedPdf, GeometricShape, InkStroke, PageImage, PdfPageBackdrop, PenSettings,
    ShapeKind, StrokeSample,
};
use hayro::hayro_syntax::Pdf;

/// Builds a PDF from object bodies numbered from 1, with optional extra trailer entries.
fn build_pdf(objects: &[String], trailer_extra: &str) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (idx, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", idx + 1).as_bytes());
    }
    let xref = out.len();
    let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for off in offsets {
        let _ = writeln!(tail, "{off:010} 00000 n ");
    }
    let _ = write!(
        tail,
        "trailer\n<< /Size {} /Root 1 0 R{trailer_extra} >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    );
    out.extend_from_slice(tail.as_bytes());
    out
}

fn stream(body: &str) -> String {
    format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len())
}

/// A source PDF with `pages` pages; page `i` fills a blue square and carries the comment
/// `% source page i`. `catalog_extra` and `page_extra(i)` add entries to those dictionaries;
/// `extra_objects` are appended after the pages (numbered from `3 + 2 * pages`).
fn source_pdf(
    pages: usize,
    catalog_extra: &str,
    page_extra: impl Fn(usize) -> String,
    extra_objects: &[String],
    trailer_extra: &str,
) -> Vec<u8> {
    let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + 2 * i)).collect();
    let mut objects = vec![
        format!("<< /Type /Catalog /Pages 2 0 R{catalog_extra} >>"),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {pages} >>",
            kids.join(" ")
        ),
    ];
    for i in 0..pages {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents {} 0 R /Resources << >>{} >>",
            4 + 2 * i,
            page_extra(i)
        ));
        let padding = "%".repeat(600);
        objects.push(stream(&format!(
            "% source page {i}\n0 0 1 rg 10 10 50 50 re f\n{padding}"
        )));
    }
    objects.extend_from_slice(extra_objects);
    build_pdf(&objects, trailer_extra)
}

/// A notebook with one page per source page, each backed by that page.
fn pdf_notebook(pdf: Vec<u8>, pages: usize) -> Document {
    let mut doc = Document::new(400, 400);
    doc.title = "Exported".to_string();
    doc.pdf_documents.push(EmbeddedPdf {
        name: "source.pdf".to_string(),
        bytes: Arc::new(pdf),
    });
    doc.sync_active_to_pages();
    let template = doc.pages[0].clone();
    doc.pages = (0..pages)
        .map(|i| {
            let mut page = template.clone();
            page.pdf_backdrop = Some(PdfPageBackdrop {
                pdf_index: 0,
                page_index: i,
            });
            page
        })
        .collect();
    doc.load_active_from_pages();
    doc
}

fn line_stroke(doc: &mut Document, pen: PenSettings, y: f64) -> Arc<InkStroke> {
    let id = doc.alloc_stroke_id();
    let pts: Vec<StrokeSample> = (0..=36)
        .map(|i| StrokeSample::from_xy_pressure(20.0 + f64::from(i) * 10.0, y, 0.8))
        .collect();
    Arc::new(InkStroke::new(id, pen, pts.clone(), pts))
}

fn open(bytes: &[u8]) -> Pdf {
    Pdf::new(Arc::new(bytes.to_vec())).expect("exported PDF parses")
}

fn page_content(pdf: &Pdf, index: usize) -> String {
    String::from_utf8_lossy(pdf.pages()[index].page_stream().unwrap_or_default()).into_owned()
}

fn check_golden(name: &str, actual: &[u8]) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(name);
    if std::env::var_os("DRAWCRAFT_UPDATE_GOLDEN").is_some() {
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read(&path).unwrap_or_else(|err| panic!("{name}: {err}"));
    assert!(
        expected == actual,
        "{name} differs from the golden file; check the change, then rerun with DRAWCRAFT_UPDATE_GOLDEN=1"
    );
}

#[test]
fn unannotated_pdf_pages_are_copied_and_annotated_pages_get_an_overlay() {
    let mut doc = pdf_notebook(source_pdf(2, "", |_| String::new(), &[], ""), 2);
    let ink = line_stroke(&mut doc, PenSettings::ball_pen(), 100.0);
    doc.strokes.push(ink);
    doc.sync_active_to_pages();

    let bytes = export_notebook_pdf(&doc);
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("/Subtype /Image"), "no page is rasterized");
    let pdf = open(&bytes);
    assert_eq!(pdf.pages().len(), 2);

    let annotated = page_content(&pdf, 0);
    assert!(annotated.starts_with("q\n"));
    assert!(annotated.contains("% source page 0\n0 0 1 rg 10 10 50 50 re f"));
    assert!(annotated.contains("Q\nq "));
    assert!(annotated.contains("/DcNotes Do Q"));

    let plain = page_content(&pdf, 1);
    assert!(plain.starts_with("% source page 1\n"));
    assert!(!plain.contains("DcNotes"));
}

#[test]
fn a_range_of_a_500_page_pdf_copies_only_the_selected_pages() {
    let source = source_pdf(500, "", |_| String::new(), &[], "");
    let source_len = source.len();
    let doc = pdf_notebook(source, 500);

    let bytes = export_notebook_pdf_pages(&doc, &[200, 201, 202]);
    let text = String::from_utf8_lossy(&bytes);
    for kept in [
        "% source page 200\n",
        "% source page 201\n",
        "% source page 202\n",
    ] {
        assert!(text.contains(kept), "missing {kept:?}");
    }
    assert!(!text.contains("% source page 199\n"));
    assert!(!text.contains("% source page 203\n"));
    assert!(
        bytes.len() * 50 < source_len,
        "export of 3 pages is {} bytes for a {source_len}-byte source",
        bytes.len()
    );
    assert_eq!(open(&bytes).pages().len(), 3);
}

#[test]
fn only_web_links_and_links_to_exported_pages_survive() {
    // Objects after the 3 pages start at 9.
    let annots = [
        "<< /Type /Annot /Subtype /Link /Rect [0 0 10 10] /A << /S /URI /URI (https://example.org/a) >> >>".to_string(),
        "<< /Type /Annot /Subtype /Link /Rect [0 0 10 10] /A << /S /JavaScript /JS (app.alert\\(1\\)) >> >>".to_string(),
        "<< /Type /Annot /Subtype /Link /Rect [0 0 10 10] /Dest [5 0 R /Fit] >>".to_string(),
        "<< /Type /Annot /Subtype /Link /Rect [0 0 10 10] /Dest [7 0 R /Fit] >>".to_string(),
        "<< /Type /Annot /Subtype /Widget /Rect [0 0 10 10] /FT /Tx >>".to_string(),
    ];
    let source = source_pdf(
        3,
        "",
        |i| {
            if i == 0 {
                " /Annots [9 0 R 10 0 R 11 0 R 12 0 R 13 0 R]".to_string()
            } else {
                String::new()
            }
        },
        &annots,
        "",
    );
    let doc = pdf_notebook(source, 3);
    // Export source pages 0 and 2: the link to page 1 (object 5) has no target any more.
    let bytes = export_notebook_pdf_pages(&doc, &[0, 2]);
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("(https://example.org/a)"));
    assert!(!text.contains("JavaScript"));
    assert!(!text.contains("/Widget"));
    assert_eq!(text.matches("/Subtype /Link").count(), 2);
    let pdf = open(&bytes);
    assert_eq!(pdf.pages().len(), 2);
}

#[test]
fn bookmarks_become_an_outline_and_source_page_labels_and_info_are_kept() {
    let source = source_pdf(
        4,
        " /PageLabels << /Nums [0 << /S /r >> 2 << /S /D /P (A-) /St 5 >>] >>",
        |_| String::new(),
        &["<< /Author (Ada Example) /Subject (Notes) >>".to_string()],
        " /Info 11 0 R",
    );
    let mut doc = pdf_notebook(source, 4);
    doc.title = "Labelled".to_string();
    doc.pages[2].bookmarked = true;
    doc.load_active_from_pages();

    let bytes = export_notebook_pdf_pages(&doc, &[1, 2, 3]);
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains(
        "/PageLabels << /Nums [ 0 << /S /r /St 2 >> 1 << /S /D /P (A-) /St 5 >> 2 << /S /D /P (A-) /St 6 >> ] >>"
    ));
    assert!(text.contains("/Outlines"));
    assert!(text.contains("/Title (Page 3)"));
    assert!(text.contains("/Title (Labelled)"));
    assert!(text.contains("/Author (Ada Example)"));
    assert!(text.contains("/Subject (Notes)"));
    assert!(text.contains("/Producer (DrawCraft)"));
}

#[test]
fn a_broken_source_pdf_falls_back_to_a_composed_page() {
    let mut doc = pdf_notebook(b"%PDF-1.4\nnot really a pdf".to_vec(), 1);
    let ink = line_stroke(&mut doc, PenSettings::ball_pen(), 100.0);
    doc.strokes.push(ink);
    doc.sync_active_to_pages();
    let bytes = export_notebook_pdf(&doc);
    let pdf = open(&bytes);
    assert_eq!(pdf.pages().len(), 1);
    assert!(page_content(&pdf, 0).contains("cm\n"));
}

fn highlighter_page() -> Document {
    let mut doc = Document::new(400, 300);
    let black_pen = PenSettings {
        color: Color::BLACK,
        ..PenSettings::ball_pen()
    };
    let ink = line_stroke(&mut doc, black_pen, 100.0);
    let marker = line_stroke(&mut doc, PenSettings::highlighter(), 110.0);
    doc.strokes.push(ink);
    doc.strokes.push(marker);
    doc.shapes.push(Arc::new(GeometricShape {
        kind: ShapeKind::Rectangle,
        x1: 60.0,
        y1: 60.0,
        x2: 340.0,
        y2: 160.0,
        color: Color::new(1.0, 0.85, 0.0, 0.5),
        fill_color: Some(Color::new(1.0, 0.85, 0.0, 0.5)),
        width: 6.0,
        is_highlighter: true,
        ..GeometricShape::default()
    }));
    doc.sync_active_to_pages();
    doc
}

#[test]
fn highlighters_are_drawn_below_ink_with_multiply_in_every_format() {
    let doc = highlighter_page();

    let svg = render_document_svg(&doc);
    let shape_at = svg.find("mix-blend-mode:multiply").unwrap();
    let last_group = svg.rfind("class=\"ink-strokes\"").unwrap();
    assert!(shape_at < last_group, "highlighter shape precedes the ink");

    let pdf_bytes = export_notebook_pdf(&doc);
    let pdf = open(&pdf_bytes);
    let content = page_content(&pdf, 0);
    assert!(
        content.contains("cm\nq /GS"),
        "the first thing drawn is a highlighter: {content}"
    );
    assert!(String::from_utf8_lossy(&pdf_bytes).contains("/BM /Multiply"));

    // Multiply keeps black ink black under the yellow highlighter shape.
    let surface = render_document(&doc, None);
    let on_ink = surface.pixel(200, 100);
    assert!(
        on_ink[0] < 0.25 && on_ink[1] < 0.25,
        "ink stays dark: {on_ink:?}"
    );
    let tinted = surface.pixel(200, 140);
    assert!(
        tinted[0] > 0.8 && tinted[2] < 0.75,
        "paper is tinted yellow: {tinted:?}"
    );
}

fn tiny_png() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn svg_image(markup: &str) -> Arc<PageImage> {
    Arc::new(PageImage {
        x: 20.0,
        y: 20.0,
        width: 100.0,
        height: 80.0,
        pixel_width: 4,
        pixel_height: 4,
        png_bytes: Arc::new(tiny_png()),
        svg_bytes: Arc::new(markup.as_bytes().to_vec()),
        ..PageImage::default()
    })
}

#[test]
fn vector_images_stay_vector_in_svg_and_sharp_in_pdf() {
    let markup = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"8\"><rect id=\"paper-dots\" width=\"10\" height=\"8\" fill=\"#123456\"/></svg>";
    let mut doc = Document::new(400, 300);
    doc.images.push(svg_image(markup));
    doc.sync_active_to_pages();

    let svg = render_document_svg(&doc);
    assert!(svg.contains("href=\"data:image/svg+xml;base64,"));
    // The image is a separate document: its ids never enter the page's id space.
    assert!(!svg.contains("<rect id=\"paper-dots\""));

    let pdf = String::from_utf8_lossy(&export_notebook_pdf(&doc)).into_owned();
    assert!(
        pdf.contains("/Width 200 /Height 160"),
        "rendered at twice the page size"
    );
}

#[test]
fn hostile_vector_markup_is_never_exported() {
    let hostile = "<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
    let mut doc = Document::new(400, 300);
    doc.images.push(svg_image(hostile));
    doc.sync_active_to_pages();
    let svg = render_document_svg(&doc);
    assert!(!svg.contains("image/svg+xml"));
    assert!(svg.contains("data:image/png;base64,"));
    let pdf = String::from_utf8_lossy(&export_notebook_pdf(&doc)).into_owned();
    assert!(
        pdf.contains("/Width 4 /Height 4"),
        "falls back to the stored preview"
    );
}

#[test]
fn golden_svg_page_with_ink_highlighters_and_shapes() {
    let doc = highlighter_page();
    check_golden("highlighter_page.svg", render_document_svg(&doc).as_bytes());
}

#[test]
fn golden_pdf_with_a_passed_through_page_and_notes() {
    let mut doc = pdf_notebook(source_pdf(2, "", |_| String::new(), &[], ""), 2);
    let ink = line_stroke(&mut doc, PenSettings::ball_pen(), 100.0);
    doc.strokes.push(ink);
    doc.sync_active_to_pages();
    check_golden("passthrough.pdf", &export_notebook_pdf(&doc));
}

#[test]
fn notes_on_a_passed_through_page_land_where_they_were_drawn() {
    let mut doc = pdf_notebook(source_pdf(1, "", |_| String::new(), &[], ""), 1);
    let black_pen = PenSettings {
        color: Color::BLACK,
        ..PenSettings::ball_pen()
    };
    let ink = line_stroke(&mut doc, black_pen, 100.0);
    doc.strokes.push(ink);
    doc.sync_active_to_pages();
    let bytes = export_notebook_pdf(&doc);
    let page = drawcraft_compose::pdf::render_pdf_page_exact_rgba(Arc::new(bytes), 0, 400, 400)
        .expect("renders");
    let px = |x: usize, y: usize| {
        let i = (y * page.width as usize + x) * 4;
        [page.rgba[i], page.rgba[i + 1], page.rgba[i + 2]]
    };
    // Ink across y = 100 in page pixels; the blue square sits at the source's bottom left.
    assert!(
        px(200, 100).iter().all(|&c| c < 80),
        "ink: {:?}",
        px(200, 100)
    );
    let square = px(60, 330);
    assert!(square[2] > 200 && square[0] < 60, "square: {square:?}");
    assert!(
        px(300, 300).iter().all(|&c| c > 230),
        "paper: {:?}",
        px(300, 300)
    );
}
