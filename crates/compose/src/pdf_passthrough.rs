//! Vector pass-through for PDF-backed pages in PDF export.
//!
//! Copies only the objects reachable from the exported pages of a source PDF, without decoding
//! content, image or font streams. A page without notes is copied as it is; a page with notes
//! wraps its original content in `q`/`Q` and draws the notes from a Form XObject on top.
//! Anything unexpected makes the caller compose the page as before (rendered backdrop).

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::Arc;

use drawcraft_doc::{NotebookPage, PdfPageBackdrop};
use hayro::hayro_syntax::Pdf;
use hayro::hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, Number, Object, ObjectIdentifier, Rect, Stream,
};
use hayro::hayro_syntax::page::{Page, Resources, Rotation};

use crate::export::PdfInkMode;
use crate::pdf_writer::{
    ByteWriter, PdfWriter, write_pdf_f64, write_pdf_literal_string, write_pdf_name,
};

/// Deepest nesting of arrays and dictionaries copied from a source PDF.
const MAX_NESTING_DEPTH: usize = 64;

/// Page keys copied as they are; everything else (annotations, structure, actions) is filtered.
const SAFE_PAGE_KEYS: &[&[u8]] = &[b"BleedBox", b"TrimBox", b"ArtBox", b"Group", b"UserUnit"];

/// A parsed source PDF plus where its pages land in the export.
pub(crate) struct SourcePdf {
    pub(crate) pdf_index: usize,
    pub(crate) pdf: Pdf,
    /// Source page object -> output page object (`None` when that page is not exported).
    page_ids: HashMap<ObjectIdentifier, Option<usize>>,
    /// Page label rules `(first page index, rule)`, sorted by first page.
    pub(crate) labels: Vec<(usize, crate::pdf_metadata::LabelRule)>,
}

impl SourcePdf {
    /// Parses `bytes` and maps the exported `(source page index, output page id)` pairs.
    pub(crate) fn open(
        pdf_index: usize,
        bytes: Arc<Vec<u8>>,
        exported: &[(usize, usize)],
    ) -> Option<Self> {
        if !drawcraft_doc::looks_like_pdf_bytes(&bytes) {
            return None;
        }
        let pdf = Pdf::new(bytes).ok()?;
        let mut first_target: HashMap<usize, usize> = HashMap::new();
        for &(src_page, out_id) in exported {
            first_target.entry(src_page).or_insert(out_id);
        }
        let mut page_ids = HashMap::with_capacity(pdf.pages().len());
        for (idx, page) in pdf.pages().iter().enumerate() {
            if let Some(id) = page.raw().obj_id() {
                page_ids.insert(id, first_target.get(&idx).copied());
            }
        }
        let labels = crate::pdf_metadata::parse_page_labels(&pdf);
        Some(Self {
            pdf_index,
            pdf,
            page_ids,
            labels,
        })
    }
}

/// What a passed-through page contains besides the copied source content.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PageOutcome {
    /// Strokes written as `/Ink` annotations instead of page content.
    pub(crate) annotated_strokes: usize,
}

/// How one passed-through page is written.
#[derive(Clone, Copy)]
pub(crate) struct PageOptions<'a> {
    pub(crate) mode: PdfInkMode,
    /// Recognized text to add as invisible text over the page.
    pub(crate) hidden: &'a [crate::export::HiddenTextRun],
}

/// Why a page could not be passed through; the caller composes it instead.
#[derive(Debug)]
pub(crate) struct Unsupported;

/// Emits `page` as page object `page_id` by copying its source page. On error nothing written
/// for this page remains in `w`.
pub(crate) fn try_emit_page(
    w: &mut PdfWriter,
    src: &SourcePdf,
    page_id: usize,
    pages_id: usize,
    page: &NotebookPage,
    backdrop: PdfPageBackdrop,
    options: PageOptions<'_>,
) -> Result<PageOutcome, Unsupported> {
    let src_page = src
        .pdf
        .pages()
        .get(backdrop.page_index)
        .ok_or(Unsupported)?;
    let checkpoint = w.checkpoint();
    let result = emit_page_inner(w, src, src_page, page_id, pages_id, page, options);
    if result.is_err() {
        w.rollback(checkpoint);
    }
    result
}

fn page_has_notes(page: &NotebookPage) -> bool {
    !(page.strokes.is_empty()
        && page.texts.is_empty()
        && page.shapes.is_empty()
        && page.images.is_empty())
}

fn emit_page_inner(
    w: &mut PdfWriter,
    src: &SourcePdf,
    src_page: &Page<'_>,
    page_id: usize,
    pages_id: usize,
    page: &NotebookPage,
    options: PageOptions<'_>,
) -> Result<PageOutcome, Unsupported> {
    let PageOptions { mode, hidden } = options;
    let original = original_contents(&src.pdf, src_page)?;
    let mut annotations = crate::pdf_annots::InkAnnotations::default();
    let mut stripped: Option<NotebookPage> = None;
    if mode == PdfInkMode::Annotations && !page.strokes.is_empty() {
        let matrix = overlay_matrix(src_page, page).ok_or(Unsupported)?;
        annotations = crate::pdf_annots::emit_ink_annotations(w, &page.strokes, matrix, page_id);
        if !annotations.emitted.is_empty() {
            let mut rest = page.clone();
            rest.strokes
                .retain(|s| !annotations.emitted.contains(&s.id));
            stripped = Some(rest);
        }
    }
    let page = stripped.as_ref().unwrap_or(page);
    let overlay = if page_has_notes(page) || !hidden.is_empty() {
        let matrix = overlay_matrix(src_page, page).ok_or(Unsupported)?;
        Some(emit_overlay(
            w,
            src_page,
            page,
            matrix,
            !original.is_empty(),
            hidden,
        ))
    } else {
        None
    };

    let mut copier = Copier {
        w,
        src,
        queue: VecDeque::new(),
        current_page: src_page.raw().obj_id().map(|id| (id, page_id)),
        refuse_unexported_pages: false,
    };

    let rotation = match src_page.rotation() {
        Rotation::None => 0,
        Rotation::Horizontal => 90,
        Rotation::Flipped => 180,
        Rotation::FlippedHorizontal => 270,
    };
    let rotation = (rotation + i32::from(page.backdrop_rotation % 4) * 90) % 360;

    let mut dict = Vec::with_capacity(512);
    let _ = write!(
        ByteWriter(&mut dict),
        "<< /Type /Page /Parent {pages_id} 0 R /MediaBox "
    );
    write_rect(&mut dict, src_page.media_box());
    dict.extend_from_slice(b" /CropBox ");
    write_rect(&mut dict, src_page.intersected_crop_box());
    if rotation != 0 {
        let _ = write!(ByteWriter(&mut dict), " /Rotate {rotation}");
    }
    for (key, value) in src_page.raw().entries() {
        if SAFE_PAGE_KEYS.contains(&key.as_ref()) {
            dict.push(b' ');
            write_pdf_name(key.as_ref(), &mut dict);
            dict.push(b' ');
            copier.write_value(value, &mut dict, 0)?;
        }
    }
    copier.write_resources(src_page, overlay.as_ref(), &mut dict)?;
    copier.write_contents(src_page, &original, overlay.as_ref(), &mut dict)?;
    copier.drain()?;
    copier.write_links(src_page, &annotations.ids, &mut dict);
    dict.extend_from_slice(b" >>");
    w.emit_raw(page_id, &dict);
    Ok(PageOutcome {
        annotated_strokes: annotations.emitted.len(),
    })
}

struct Overlay {
    name: String,
    xobject_id: usize,
    invoke_id: usize,
}

/// Writes the notes of `page` as a Form XObject in page pixel space plus the content stream
/// that places it on the source page.
fn emit_overlay(
    w: &mut PdfWriter,
    src_page: &Page<'_>,
    page: &NotebookPage,
    matrix: [f64; 6],
    wraps_original: bool,
    hidden: &[crate::export::HiddenTextRun],
) -> Overlay {
    let name = free_xobject_name(src_page);
    let mut images = crate::export::prepare_pdf_page_images(page, &mut 0);
    crate::export::assign_image_ids(w, &mut images);
    let mut body = String::with_capacity(2048);
    let states = crate::export::append_pdf_page_body(&mut body, page, &images);
    crate::export::append_hidden_text(&mut body, hidden);
    let resources = crate::export::format_pdf_resources(&states, None, &images);
    let xobject_id = w.alloc();
    let width = page.width.clamp(64, 8192);
    let height = page.height.clamp(64, 8192);
    w.emit_stream(
        xobject_id,
        &format!(
            "/Type /XObject /Subtype /Form /FormType 1 /BBox [0 0 {width} {height}] /Resources {resources} "
        ),
        body.as_bytes(),
    );
    crate::export::emit_image_entries(w, &images);

    let mut invoke = Vec::with_capacity(96);
    if wraps_original {
        invoke.extend_from_slice(b"Q\n");
    }
    invoke.extend_from_slice(b"q ");
    for coeff in matrix {
        write_pdf_f64(coeff, &mut invoke);
        invoke.push(b' ');
    }
    invoke.extend_from_slice(b"cm ");
    write_pdf_name(name.as_bytes(), &mut invoke);
    invoke.extend_from_slice(b" Do Q\n");
    let invoke_id = w.alloc();
    w.emit_stream(invoke_id, "", &invoke);
    Overlay {
        name,
        xobject_id,
        invoke_id,
    }
}

/// Maps page pixel space (y down, page size, backdrop rotation) to the source page's user space.
fn overlay_matrix(src_page: &Page<'_>, page: &NotebookPage) -> Option<[f64; 6]> {
    let (raw_w, raw_h) = src_page.render_dimensions();
    let rw = if raw_w.is_finite() && raw_w > 1.0 {
        f64::from(raw_w)
    } else {
        return None;
    };
    let rh = if raw_h.is_finite() && raw_h > 1.0 {
        f64::from(raw_h)
    } else {
        return None;
    };
    let w = f64::from(page.width.clamp(64, 8192));
    let h = f64::from(page.height.clamp(64, 8192));
    let render_to_page = match page.backdrop_rotation % 4 {
        1 => [0.0, h / rw, -w / rh, 0.0, w, 0.0],
        2 => [-w / rw, 0.0, 0.0, -h / rh, w, h],
        3 => [0.0, -h / rw, w / rh, 0.0, 0.0, h],
        _ => [w / rw, 0.0, 0.0, h / rh, 0.0, 0.0],
    };
    let user_to_render = src_page.initial_transform(true).as_coeffs();
    invert_affine(mul_affine(render_to_page, user_to_render))
}

fn mul_affine(m1: [f64; 6], m2: [f64; 6]) -> [f64; 6] {
    [
        m1[0] * m2[0] + m1[2] * m2[1],
        m1[1] * m2[0] + m1[3] * m2[1],
        m1[0] * m2[2] + m1[2] * m2[3],
        m1[1] * m2[2] + m1[3] * m2[3],
        m1[0] * m2[4] + m1[2] * m2[5] + m1[4],
        m1[1] * m2[4] + m1[3] * m2[5] + m1[5],
    ]
}

fn invert_affine(m: [f64; 6]) -> Option<[f64; 6]> {
    let [a, b, c, d, e, f] = m;
    let det = a * d - b * c;
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let out = [
        d * inv,
        -b * inv,
        -c * inv,
        a * inv,
        (c * f - d * e) * inv,
        (b * e - a * f) * inv,
    ];
    out.iter().all(|v| v.is_finite()).then_some(out)
}

fn original_contents(pdf: &Pdf, src_page: &Page<'_>) -> Result<Vec<ObjectIdentifier>, Unsupported> {
    let Some(raw) = src_page.raw().get_raw::<Object<'_>>(b"Contents") else {
        return Ok(Vec::new());
    };
    match raw {
        MaybeRef::Ref(r) => {
            let id: ObjectIdentifier = r.into();
            match pdf.xref().get::<Object<'_>>(id) {
                Some(Object::Stream(_)) => Ok(vec![id]),
                Some(Object::Array(arr)) => stream_refs(&arr),
                _ => Err(Unsupported),
            }
        }
        MaybeRef::NotRef(Object::Array(arr)) => stream_refs(&arr),
        MaybeRef::NotRef(_) => Err(Unsupported),
    }
}

fn stream_refs(arr: &Array<'_>) -> Result<Vec<ObjectIdentifier>, Unsupported> {
    arr.raw_iter()
        .map(|item| match item {
            MaybeRef::Ref(r) => Ok(r.into()),
            MaybeRef::NotRef(_) => Err(Unsupported),
        })
        .collect()
}

fn free_xobject_name(src_page: &Page<'_>) -> String {
    let own = src_page
        .raw()
        .get::<Dict<'_>>(b"Resources")
        .and_then(|res| res.get::<Dict<'_>>(b"XObject"));
    let taken = |name: &str| {
        src_page.resources().x_objects.contains_key(name)
            || own.as_ref().is_some_and(|d| d.contains_key(name))
    };
    (0..10_000usize)
        .map(|n| {
            if n == 0 {
                "DcNotes".to_string()
            } else {
                format!("DcNotes{n}")
            }
        })
        .find(|name| !taken(name))
        .unwrap_or_else(|| "DcNotesOverlay".to_string())
}

fn write_rect(out: &mut Vec<u8>, r: Rect) {
    out.push(b'[');
    for (idx, v) in [r.x0, r.y0, r.x1, r.y1].into_iter().enumerate() {
        if idx > 0 {
            out.push(b' ');
        }
        write_pdf_f64(v, out);
    }
    out.push(b']');
}

fn write_pdf_number(n: Number, out: &mut Vec<u8>) {
    let shown = n.to_string();
    if !shown.contains(['.', 'e', 'E']) && shown.parse::<i64>().is_ok() {
        out.extend_from_slice(shown.as_bytes());
    } else {
        write_pdf_f64(n.as_f64(), out);
    }
}

/// Copies objects from one source PDF, renumbering them into the writer.
struct Copier<'w, 's> {
    w: &'w mut PdfWriter,
    src: &'s SourcePdf,
    queue: VecDeque<(ObjectIdentifier, usize)>,
    current_page: Option<(ObjectIdentifier, usize)>,
    /// Fail instead of writing `null` for a reference to a page that is not exported.
    refuse_unexported_pages: bool,
}

impl Copier<'_, '_> {
    fn copy_ref(&mut self, src: ObjectIdentifier) -> Result<usize, Unsupported> {
        if let Some(id) = self.w.remapped(self.src.pdf_index, src) {
            return Ok(id);
        }
        let id = self
            .w
            .reserve_copy(self.src.pdf_index, src)
            .ok_or(Unsupported)?;
        self.queue.push_back((src, id));
        Ok(id)
    }

    fn drain(&mut self) -> Result<(), Unsupported> {
        while let Some((src, id)) = self.queue.pop_front() {
            let Some(obj) = self.src.pdf.xref().get::<Object<'_>>(src) else {
                // An unresolvable reference means `null`.
                self.w.emit_raw(id, b"null");
                continue;
            };
            if is_structural(&obj) {
                return Err(Unsupported);
            }
            let mut body = Vec::with_capacity(128);
            self.write_object(obj, &mut body, 0)?;
            self.w.emit_raw(id, &body);
        }
        Ok(())
    }

    fn write_value(
        &mut self,
        value: MaybeRef<Object<'_>>,
        out: &mut Vec<u8>,
        depth: usize,
    ) -> Result<(), Unsupported> {
        match value {
            MaybeRef::Ref(r) => {
                let src: ObjectIdentifier = r.into();
                if let Some((cur_src, cur_id)) = self.current_page
                    && src == cur_src
                {
                    let _ = write!(ByteWriter(out), "{cur_id} 0 R");
                    return Ok(());
                }
                if let Some(target) = self.src.page_ids.get(&src) {
                    match target {
                        Some(id) => {
                            let _ = write!(ByteWriter(out), "{id} 0 R");
                        }
                        None if self.refuse_unexported_pages => return Err(Unsupported),
                        None => out.extend_from_slice(b"null"),
                    }
                    return Ok(());
                }
                if src == self.src.pdf.xref().root_id() {
                    out.extend_from_slice(b"null");
                    return Ok(());
                }
                let id = self.copy_ref(src)?;
                let _ = write!(ByteWriter(out), "{id} 0 R");
                Ok(())
            }
            MaybeRef::NotRef(obj) => self.write_object(obj, out, depth),
        }
    }

    fn write_object(
        &mut self,
        obj: Object<'_>,
        out: &mut Vec<u8>,
        depth: usize,
    ) -> Result<(), Unsupported> {
        if depth >= MAX_NESTING_DEPTH {
            return Err(Unsupported);
        }
        match obj {
            Object::Null(_) => out.extend_from_slice(b"null"),
            Object::Boolean(b) => out.extend_from_slice(if b { b"true" } else { b"false" }),
            Object::Number(n) => write_pdf_number(n, out),
            Object::Name(name) => write_pdf_name(name.as_ref(), out),
            Object::String(s) => write_pdf_literal_string(s.as_bytes(), out),
            Object::Array(arr) => {
                out.push(b'[');
                for (idx, item) in arr.raw_iter().enumerate() {
                    if idx > 0 {
                        out.push(b' ');
                    }
                    self.write_value(item, out, depth + 1)?;
                }
                out.push(b']');
            }
            Object::Dict(dict) => self.write_dict(&dict, out, depth + 1)?,
            Object::Stream(stream) => self.write_stream(&stream, out, depth + 1)?,
        }
        Ok(())
    }

    fn write_dict(
        &mut self,
        dict: &Dict<'_>,
        out: &mut Vec<u8>,
        depth: usize,
    ) -> Result<(), Unsupported> {
        if depth >= MAX_NESTING_DEPTH {
            return Err(Unsupported);
        }
        out.extend_from_slice(b"<<");
        for (key, value) in dict.entries() {
            let k = key.as_ref();
            // Structure-tree links are dropped: the structure tree itself is not copied.
            if k == b"Encrypt" || k == b"StructParent" || k == b"StructParents" {
                continue;
            }
            out.push(b' ');
            write_pdf_name(k, out);
            out.push(b' ');
            self.write_value(value, out, depth)?;
        }
        out.extend_from_slice(b" >>");
        Ok(())
    }

    fn write_stream(
        &mut self,
        stream: &Stream<'_>,
        out: &mut Vec<u8>,
        depth: usize,
    ) -> Result<(), Unsupported> {
        let dict = stream.dict();
        // Streams kept in external files cannot be copied.
        if dict.contains_key(b"F") {
            return Err(Unsupported);
        }
        // `raw_data` is already decrypted; any `/Crypt` filter step must go with it.
        let filters = crypt_free_filters(dict)?;
        let raw = stream.raw_data();
        out.extend_from_slice(b"<<");
        for (key, value) in dict.entries() {
            let k = key.as_ref();
            if k == b"Length" || k == b"Encrypt" {
                continue;
            }
            if filters.is_some() && (k == b"Filter" || k == b"DecodeParms" || k == b"DP") {
                continue;
            }
            out.push(b' ');
            write_pdf_name(k, out);
            out.push(b' ');
            self.write_value(value, out, depth)?;
        }
        if let Some(kept) = filters {
            self.write_kept_filters(dict, &kept, out, depth)?;
        }
        let _ = write!(ByteWriter(out), " /Length {} >>\nstream\n", raw.len());
        out.extend_from_slice(raw.as_ref());
        out.extend_from_slice(b"\nendstream");
        Ok(())
    }

    fn write_kept_filters(
        &mut self,
        dict: &Dict<'_>,
        kept: &[bool],
        out: &mut Vec<u8>,
        depth: usize,
    ) -> Result<(), Unsupported> {
        if !kept.iter().any(|&k| k) {
            return Ok(());
        }
        for key in [&b"Filter"[..], b"DecodeParms", b"DP"] {
            let Some(arr) = dict.get::<Array<'_>>(key) else {
                continue;
            };
            out.push(b' ');
            write_pdf_name(key, out);
            out.extend_from_slice(b" [");
            let mut first = true;
            for (idx, item) in arr.raw_iter().enumerate() {
                if !kept.get(idx).copied().unwrap_or(true) {
                    continue;
                }
                if !first {
                    out.push(b' ');
                }
                first = false;
                self.write_value(item, out, depth)?;
            }
            out.push(b']');
        }
        Ok(())
    }

    fn write_resources(
        &mut self,
        src_page: &Page<'_>,
        overlay: Option<&Overlay>,
        out: &mut Vec<u8>,
    ) -> Result<(), Unsupported> {
        let raw = src_page.raw().get_raw::<Object<'_>>(b"Resources");
        if overlay.is_none()
            && let Some(raw) = raw
        {
            out.extend_from_slice(b" /Resources ");
            return self.write_value(raw, out, 0);
        }
        out.extend_from_slice(b" /Resources <<");
        if let Some(own) = src_page.raw().get::<Dict<'_>>(b"Resources") {
            let mut saw_xobject = false;
            for (key, value) in own.entries() {
                if key.as_ref() == b"XObject" {
                    saw_xobject = true;
                    let existing = own.get::<Dict<'_>>(b"XObject");
                    self.write_xobjects(existing.as_ref(), overlay, out)?;
                    continue;
                }
                out.push(b' ');
                write_pdf_name(key.as_ref(), out);
                out.push(b' ');
                self.write_value(value, out, 1)?;
            }
            if !saw_xobject {
                self.write_xobjects(None, overlay, out)?;
            }
        } else {
            self.write_inherited_resources(src_page.resources(), overlay, out)?;
        }
        out.extend_from_slice(b" >>");
        Ok(())
    }

    fn write_inherited_resources(
        &mut self,
        res: &Resources<'_>,
        overlay: Option<&Overlay>,
        out: &mut Vec<u8>,
    ) -> Result<(), Unsupported> {
        let parts: [(&[u8], &Dict<'_>); 6] = [
            (b"ExtGState", &res.ext_g_states),
            (b"Font", &res.fonts),
            (b"Properties", &res.properties),
            (b"ColorSpace", &res.color_spaces),
            (b"Pattern", &res.patterns),
            (b"Shading", &res.shadings),
        ];
        for (name, dict) in parts {
            if !dict.is_empty() {
                out.push(b' ');
                write_pdf_name(name, out);
                out.push(b' ');
                self.write_dict(dict, out, 1)?;
            }
        }
        let existing = (!res.x_objects.is_empty()).then_some(&res.x_objects);
        if existing.is_some() || overlay.is_some() {
            self.write_xobjects(existing, overlay, out)?;
        }
        Ok(())
    }

    fn write_xobjects(
        &mut self,
        existing: Option<&Dict<'_>>,
        overlay: Option<&Overlay>,
        out: &mut Vec<u8>,
    ) -> Result<(), Unsupported> {
        out.extend_from_slice(b" /XObject <<");
        if let Some(dict) = existing {
            for (key, value) in dict.entries() {
                out.push(b' ');
                write_pdf_name(key.as_ref(), out);
                out.push(b' ');
                self.write_value(value, out, 2)?;
            }
        }
        if let Some(ov) = overlay {
            out.push(b' ');
            write_pdf_name(ov.name.as_bytes(), out);
            let _ = write!(ByteWriter(out), " {} 0 R", ov.xobject_id);
        }
        out.extend_from_slice(b" >>");
        Ok(())
    }

    fn write_contents(
        &mut self,
        src_page: &Page<'_>,
        original: &[ObjectIdentifier],
        overlay: Option<&Overlay>,
        out: &mut Vec<u8>,
    ) -> Result<(), Unsupported> {
        let Some(ov) = overlay else {
            if let Some(raw) = src_page.raw().get_raw::<Object<'_>>(b"Contents") {
                out.extend_from_slice(b" /Contents ");
                self.write_value(raw, out, 0)?;
            }
            return Ok(());
        };
        out.extend_from_slice(b" /Contents [");
        if !original.is_empty() {
            let q = self.w.shared_q_stream();
            let _ = write!(ByteWriter(out), "{q} 0 R ");
            for &src in original {
                let id = self.copy_ref(src)?;
                let _ = write!(ByteWriter(out), "{id} 0 R ");
            }
        }
        let _ = write!(ByteWriter(out), "{} 0 R]", ov.invoke_id);
        Ok(())
    }

    /// Keeps link annotations whose target survives the export: web and mail links, and links
    /// to exported pages. Every other annotation (forms, media, scripts, comments) is dropped.
    fn write_links(&mut self, src_page: &Page<'_>, extra: &[usize], out: &mut Vec<u8>) {
        let mut kept = Vec::new();
        let source = src_page.raw().get::<Array<'_>>(b"Annots");
        for item in source.iter().flat_map(Array::raw_iter) {
            let (dict, src_id) = match item {
                MaybeRef::Ref(r) => {
                    let id: ObjectIdentifier = r.into();
                    match self.src.pdf.xref().get::<Dict<'_>>(id) {
                        Some(d) => (d, Some(id)),
                        None => continue,
                    }
                }
                MaybeRef::NotRef(Object::Dict(d)) => (d, None),
                MaybeRef::NotRef(_) => continue,
            };
            if !self.is_safe_link(&dict) {
                continue;
            }
            let checkpoint = self.w.checkpoint();
            self.refuse_unexported_pages = true;
            let mut one = Vec::new();
            let copied = match src_id {
                Some(id) => self.copy_ref(id).map(|dest| {
                    let _ = write!(ByteWriter(&mut one), "{dest} 0 R");
                }),
                None => self.write_dict(&dict, &mut one, 1),
            }
            .and_then(|()| self.drain());
            self.refuse_unexported_pages = false;
            if copied.is_ok() {
                kept.push(one);
            } else {
                self.queue.clear();
                self.w.rollback(checkpoint);
            }
        }
        kept.extend(extra.iter().map(|id| format!("{id} 0 R").into_bytes()));
        if !kept.is_empty() {
            out.extend_from_slice(b" /Annots [");
            out.extend_from_slice(&kept.join(&b' '));
            out.push(b']');
        }
    }

    fn is_safe_link(&self, annot: &Dict<'_>) -> bool {
        if annot
            .get::<Name<'_>>(b"Subtype")
            .is_none_or(|s| s.as_ref() != b"Link")
        {
            return false;
        }
        if let Some(action) = annot.get::<Dict<'_>>(b"A") {
            if action.contains_key(b"Next") {
                return false;
            }
            return match action.get::<Name<'_>>(b"S").as_ref().map(AsRef::as_ref) {
                Some(b"URI") => action
                    .get::<hayro::hayro_syntax::object::String<'_>>(b"URI")
                    .is_some_and(|uri| is_web_or_mail_uri(uri.as_bytes())),
                Some(b"GoTo") => action
                    .get::<Array<'_>>(b"D")
                    .is_some_and(|dest| self.targets_exported_page(&dest)),
                _ => false,
            };
        }
        annot
            .get::<Array<'_>>(b"Dest")
            .is_some_and(|dest| self.targets_exported_page(&dest))
    }

    fn targets_exported_page(&self, dest: &Array<'_>) -> bool {
        match dest.raw_iter().next() {
            Some(MaybeRef::Ref(r)) => {
                let id: ObjectIdentifier = r.into();
                self.current_page.is_some_and(|(cur, _)| cur == id)
                    || matches!(self.src.page_ids.get(&id), Some(Some(_)))
            }
            _ => false,
        }
    }
}

fn is_web_or_mail_uri(uri: &[u8]) -> bool {
    let lower: Vec<u8> = uri.iter().take(8).map(u8::to_ascii_lowercase).collect();
    lower.starts_with(b"https://") || lower.starts_with(b"http://") || lower.starts_with(b"mailto:")
}

/// Returns `None` when the stream has no `/Crypt` filter (keep the filters as they are), or
/// which entries of the filter array survive once the crypt step is removed.
fn crypt_free_filters(dict: &Dict<'_>) -> Result<Option<Vec<bool>>, Unsupported> {
    match dict.get::<Object<'_>>(b"Filter") {
        Some(Object::Name(n)) if n.as_ref() == b"Crypt" => Ok(Some(vec![false])),
        Some(Object::Array(arr)) => {
            let kept: Vec<bool> = arr
                .iter::<Object<'_>>()
                .map(|item| !matches!(item, Object::Name(ref n) if n.as_ref() == b"Crypt"))
                .collect();
            if kept.iter().all(|&k| k) {
                Ok(None)
            } else {
                Ok(Some(kept))
            }
        }
        Some(Object::Name(_)) | None => Ok(None),
        Some(_) => Err(Unsupported),
    }
}

/// Page tree nodes and the catalog are never copied as plain objects.
fn is_structural(obj: &Object<'_>) -> bool {
    let Object::Dict(dict) = obj else {
        return false;
    };
    dict.get::<Name<'_>>(b"Type")
        .is_some_and(|ty| matches!(ty.as_ref(), b"Pages" | b"Catalog" | b"Page"))
}
