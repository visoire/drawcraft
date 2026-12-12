//! Text recognition of scanned pages and pictures: the commands `ocr.status` and
//! `ocr.recognizePage`, and the session cache that `search.notebook` reads.
//!
//! Recognized text is derived data: it is never written to the notebook, never synchronised and
//! never changes the notebook hash. A host may keep it on this device (see `ocr_store`). Searching
//! never starts a recognition; the user (or the host) asks for each page explicitly, because one
//! page takes seconds.

use std::io::Cursor;
use std::sync::Arc;

use drawcraft_compose::render_pdf_page_rgba;
use drawcraft_doc::{Document, NotebookPage, PageImage};
use drawcraft_ocr::{
    DETECTION_MODEL, MAX_OCR_IMAGE_PIXELS, OcrError, OcrPage, RECOGNITION_MODEL, Recognizer,
    TARGET_LONG_EDGE,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::commands::{invalid, parse_params};
use crate::ocr_store::{ContentDigest, TextStore};
use crate::{EngineError, Session};

/// Pages of recognized text kept in the session: enough to read a whole long notebook.
pub const OCR_CACHE_PAGES: usize = 500;

/// What on a page is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OcrSource {
    /// The PDF page used as the page background.
    Backdrop,
    /// The picture at this index of the page's pictures.
    Image(usize),
}

/// Identity of the thing that was read. The bytes are held so that their address cannot be reused
/// by other data while the entry lives.
#[derive(Clone, Debug)]
enum OcrKey {
    Backdrop { pdf: Arc<Vec<u8>>, page: usize },
    Image { png: Arc<Vec<u8>> },
}

impl OcrKey {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Backdrop { pdf: a, page: pa }, Self::Backdrop { pdf: b, page: pb }) => {
                Arc::ptr_eq(a, b) && pa == pb
            }
            (Self::Image { png: a }, Self::Image { png: b }) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
struct OcrEntry {
    key: OcrKey,
    page: Arc<OcrPage>,
}

/// The recognizer a host installed and the pages read so far.
#[derive(Clone, Debug, Default)]
pub struct OcrState {
    recognizer: Option<Arc<dyn Recognizer>>,
    entries: Vec<OcrEntry>,
    /// The same text keyed by content, which the host can keep across restarts.
    store: TextStore,
}

impl OcrKey {
    /// The bytes that were read and, for a PDF, which page of them.
    fn content(&self) -> (&Arc<Vec<u8>>, Option<usize>) {
        match self {
            Self::Backdrop { pdf, page } => (pdf, Some(*page)),
            Self::Image { png } => (png, None),
        }
    }
}

impl OcrState {
    fn lookup(&mut self, key: &OcrKey) -> Option<Arc<OcrPage>> {
        let pos = self.entries.iter().position(|e| e.key.same(key))?;
        let entry = self.entries.remove(pos);
        let page = Arc::clone(&entry.page);
        self.entries.push(entry);
        Some(page)
    }

    /// Read-only lookup for search: does not change the order of the entries.
    fn peek(&self, key: &OcrKey) -> Option<&Arc<OcrPage>> {
        self.entries
            .iter()
            .find(|e| e.key.same(key))
            .map(|e| &e.page)
    }

    /// Stores a fresh result.
    fn insert(&mut self, key: OcrKey, page: Arc<OcrPage>) {
        let (bytes, pdf_page) = key.content();
        let digest = self.store.digest(bytes);
        self.store.put(digest, pdf_page, Arc::clone(&page));
        self.cache(key, page);
    }

    fn cache(&mut self, key: OcrKey, page: Arc<OcrPage>) {
        self.entries.retain(|e| !e.key.same(&key));
        if self.entries.len() >= OCR_CACHE_PAGES {
            self.entries.remove(0);
        }
        self.entries.push(OcrEntry { key, page });
    }

    /// Number of pages with recognized text.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no page has been read.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Names the thing that a recognition job reads, so that its result can be stored when it comes
/// back later.
#[derive(Clone, Debug)]
pub struct OcrTicket {
    key: OcrKey,
}

/// Pixels to be recognized by a host that runs the recognizer elsewhere (the web worker).
#[derive(Clone, Debug)]
pub struct OcrJob {
    /// Pass this back to [`Session::ocr_store`] with the result.
    pub ticket: OcrTicket,
    /// `width * height * 4` bytes, at most [`TARGET_LONG_EDGE`] on the long side for PDF pages.
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// What [`Session::ocr_prepare`] found.
#[derive(Clone, Debug)]
pub enum OcrPrepared {
    /// The page was read before; this many lines are in the session.
    Cached { lines: usize },
    /// The page has to be read by the host.
    Job(OcrJob),
}

impl Session {
    /// Installs the recognizer that `ocr.recognizePage` uses. Without one the command refuses and
    /// `ocr.status` reports `available: false`.
    pub fn set_recognizer(&mut self, recognizer: Option<Arc<dyn Recognizer>>) {
        self.ocr.recognizer = recognizer;
    }

    /// Whether `ocr.recognizePage` can run in this session.
    #[must_use]
    pub fn has_recognizer(&self) -> bool {
        self.ocr.recognizer.is_some()
    }

    /// Prepares the pixels of a page for a host that recognizes text outside the session. Reads
    /// the PDF background of the page, else its first picture. Nothing is changed.
    ///
    /// # Errors
    /// A plain-English reason when the page has nothing to read or cannot be drawn.
    pub fn ocr_prepare(&mut self, page: usize) -> Result<OcrPrepared, String> {
        self.restore_recognized_text();
        let pages = self.doc.resolved_pages();
        let page_data = pages
            .get(page)
            .ok_or_else(|| format!("page {page} does not exist"))?;
        let source = sources_of(page_data)
            .into_iter()
            .next()
            .ok_or_else(|| "the page has no PDF background and no picture".to_string())?;
        let key = key_for(self, page_data, source)
            .ok_or_else(|| "the page has nothing of that kind to read".to_string())?;
        if let Some(found) = self.ocr.lookup(&key) {
            return Ok(OcrPrepared::Cached {
                lines: found.lines.len(),
            });
        }
        let (rgba, width, height) = read_source(self, page_data, source)?;
        Ok(OcrPrepared::Job(OcrJob {
            ticket: OcrTicket { key },
            rgba,
            width,
            height,
        }))
    }

    /// Stores the result of a job from [`Session::ocr_prepare`]. Returns the number of lines.
    pub fn ocr_store(&mut self, ticket: OcrTicket, text: OcrPage) -> usize {
        let lines = text.lines.len();
        self.ocr.insert(ticket.key, Arc::new(text));
        lines
    }
}

impl Session {
    /// Grows whenever recognized text was added or removed; a host writes it out then.
    #[must_use]
    pub fn recognized_text_revision(&self) -> u64 {
        self.ocr.store.revision()
    }

    /// Recognized text in the form that [`Session::load_recognized_text`] reads back.
    #[must_use]
    pub fn recognized_text_json(&self) -> String {
        self.ocr.store.to_json()
    }

    /// Takes over text stored by an earlier session and returns the number of pages. Damaged,
    /// oversized or foreign data is ignored.
    pub fn load_recognized_text(&mut self, json: &str) -> usize {
        self.ocr.store.load_json(json)
    }

    /// Attaches stored text to the pages of the open notebook whose content it was read from.
    pub(crate) fn restore_recognized_text(&mut self) {
        if self.ocr.store.is_empty() {
            return;
        }
        let mut missing = Vec::new();
        for page in self.doc.resolved_pages().iter() {
            for source in sources_of(page) {
                if let Some(key) = key_for(self, page, source)
                    && self.ocr.peek(&key).is_none()
                {
                    missing.push(key);
                }
            }
        }
        for key in missing {
            let (bytes, pdf_page) = key.content();
            let digest = self.ocr.store.digest(bytes);
            if let Some(text) = self.ocr.store.get(&digest, pdf_page) {
                self.ocr.cache(key, text);
            }
        }
    }

    /// Removes the stored text of notebooks that were deleted for good, unless a remaining one
    /// has the same PDF or picture.
    pub(crate) fn forget_recognized_text(&mut self, removed: &[Arc<Document>]) {
        if self.ocr.store.is_empty() || removed.is_empty() {
            return;
        }
        let kept: Vec<Arc<Document>> = std::iter::once(&self.doc)
            .chain(&self.notebooks)
            .chain(self.trashed_notebooks.iter().map(|t| &t.doc))
            .cloned()
            .collect();
        let kept = self.content_digests(&kept);
        let mut gone = self.content_digests(removed);
        gone.retain(|digest| !kept.contains(digest));
        self.ocr.store.forget(&gone);
        self.ocr.entries.clear();
    }

    /// Digests of every PDF and picture in these notebooks.
    fn content_digests(&mut self, docs: &[Arc<Document>]) -> Vec<ContentDigest> {
        let mut out = Vec::new();
        for doc in docs {
            for pdf in &doc.pdf_documents {
                out.push(self.ocr.store.digest(&pdf.bytes));
            }
            for page in doc.resolved_pages().iter() {
                for image in &page.images {
                    out.push(self.ocr.store.digest(&image.png_bytes));
                }
            }
        }
        out
    }

    /// Text recognized on the given 0-based pages, as invisible-text runs in page pixels. Pages
    /// and pictures that were not read, and rotated ones, give nothing.
    pub(crate) fn recognized_text_runs(
        &self,
        pages: &[usize],
    ) -> std::collections::HashMap<usize, Vec<drawcraft_compose::HiddenTextRun>> {
        let mut out = std::collections::HashMap::new();
        if self.ocr.is_empty() {
            return out;
        }
        let resolved = self.doc.resolved_pages();
        for &index in pages {
            let Some(page) = resolved.get(index) else {
                continue;
            };
            let mut runs = Vec::new();
            for source in sources_of(page) {
                let Some(text) = cached_text(self, page, source) else {
                    continue;
                };
                for line in &text.lines {
                    let pieces: Vec<(&str, [f32; 4])> = if line.words.is_empty() {
                        vec![(line.text.as_str(), line.rect)]
                    } else {
                        line.words
                            .iter()
                            .map(|w| (w.text.as_str(), w.rect))
                            .collect()
                    };
                    for (piece, rect) in pieces {
                        if let Some(rect) = to_page_rect(page, source, &text, rect) {
                            runs.push(drawcraft_compose::HiddenTextRun {
                                text: piece.to_string(),
                                rect,
                            });
                        }
                    }
                }
            }
            if !runs.is_empty() {
                out.insert(index, runs);
            }
        }
        out
    }
}

/// Key of `source` on `page`, when that thing exists.
fn key_for(session: &Session, page: &NotebookPage, source: OcrSource) -> Option<OcrKey> {
    match source {
        OcrSource::Backdrop => {
            let backdrop = page.pdf_backdrop?;
            let pdf = session.doc.pdf_documents.get(backdrop.pdf_index)?;
            Some(OcrKey::Backdrop {
                pdf: Arc::clone(&pdf.bytes),
                page: backdrop.page_index,
            })
        }
        OcrSource::Image(index) => {
            let image = page.images.get(index)?;
            Some(OcrKey::Image {
                png: Arc::clone(&image.png_bytes),
            })
        }
    }
}

/// Recognized text of `source` on `page`, if it was read before. Never starts a recognition.
pub(crate) fn cached_text(
    session: &Session,
    page: &NotebookPage,
    source: OcrSource,
) -> Option<Arc<OcrPage>> {
    let key = key_for(session, page, source)?;
    session.ocr.peek(&key).cloned()
}

/// Maps a rectangle in pixels of the recognized image to page points. `None` for rotated
/// backgrounds and rotated pictures, where a plain rectangle would be wrong.
pub(crate) fn to_page_rect(
    page: &NotebookPage,
    source: OcrSource,
    text: &OcrPage,
    rect: [f32; 4],
) -> Option<[f32; 4]> {
    if text.width == 0 || text.height == 0 {
        return None;
    }
    match source {
        OcrSource::Backdrop => {
            if !page.backdrop_rotation.is_multiple_of(4) {
                return None;
            }
            let sx = page.width as f32 / text.width as f32;
            let sy = page.height as f32 / text.height as f32;
            Some([rect[0] * sx, rect[1] * sy, rect[2] * sx, rect[3] * sy])
        }
        OcrSource::Image(index) => {
            let image = page.images.get(index)?;
            if image.angle_degrees.rem_euclid(360.0) != 0.0 {
                return None;
            }
            let sx = image.width as f32 / text.width as f32;
            let sy = image.height as f32 / text.height as f32;
            Some([
                image.x as f32 + rect[0] * sx,
                image.y as f32 + rect[1] * sy,
                rect[2] * sx,
                rect[3] * sy,
            ])
        }
    }
}

/// Every source on `page` that can be read: the PDF background, then each picture.
pub(crate) fn sources_of(page: &NotebookPage) -> Vec<OcrSource> {
    let mut out = Vec::new();
    if page.pdf_backdrop.is_some() {
        out.push(OcrSource::Backdrop);
    }
    out.extend((0..page.images.len()).map(OcrSource::Image));
    out
}

fn ocr_error(id: &str, err: &OcrError) -> EngineError {
    invalid(id, err.to_string())
}

/// RGBA pixels of a picture, after checking its real size against the limit.
fn decode_picture(image: &PageImage) -> Result<(Vec<u8>, u32, u32), String> {
    let unreadable = || "the picture cannot be read".to_string();
    let reader = image::ImageReader::new(Cursor::new(image.png_bytes.as_slice()))
        .with_guessed_format()
        .map_err(|_| unreadable())?;
    let (w, h) = reader.into_dimensions().map_err(|_| unreadable())?;
    let pixels = u64::from(w) * u64::from(h);
    if pixels > MAX_OCR_IMAGE_PIXELS {
        return Err(OcrError::ImageTooLarge { pixels }.to_string());
    }
    let decoded = image::load_from_memory(&image.png_bytes)
        .map_err(|_| unreadable())?
        .to_rgba8();
    let (w, h) = decoded.dimensions();
    Ok((decoded.into_raw(), w, h))
}

fn read_source(
    session: &Session,
    page: &NotebookPage,
    source: OcrSource,
) -> Result<(Vec<u8>, u32, u32), String> {
    match source {
        OcrSource::Backdrop => {
            let backdrop = page
                .pdf_backdrop
                .ok_or_else(|| "the page has no PDF background".to_string())?;
            let pdf = session
                .doc
                .pdf_documents
                .get(backdrop.pdf_index)
                .ok_or_else(|| "the PDF of the page is missing".to_string())?;
            let rendered = render_pdf_page_rgba(
                Arc::clone(&pdf.bytes),
                backdrop.page_index,
                TARGET_LONG_EDGE,
                TARGET_LONG_EDGE,
            )
            .map_err(|err| format!("the PDF page cannot be drawn: {err}"))?;
            Ok((rendered.rgba, rendered.width, rendered.height))
        }
        OcrSource::Image(index) => {
            let image = page
                .images
                .get(index)
                .ok_or_else(|| "the page has no such picture".to_string())?;
            decode_picture(image)
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecognizeParams {
    page: u32,
    /// `backdrop` or `image`; the PDF background when the page has one, else the first picture.
    source: Option<String>,
    image_index: Option<u32>,
    /// Read again even when the page was read before.
    force: Option<bool>,
}

fn parse_source(
    id: &str,
    page: &NotebookPage,
    p: &RecognizeParams,
) -> Result<OcrSource, EngineError> {
    match p.source.as_deref() {
        Some("backdrop") => Ok(OcrSource::Backdrop),
        Some("image") => Ok(OcrSource::Image(p.image_index.unwrap_or(0) as usize)),
        Some(other) => Err(invalid(
            id,
            format!("unknown source `{other}`; use backdrop or image"),
        )),
        None => sources_of(page)
            .into_iter()
            .next()
            .ok_or_else(|| invalid(id, "the page has no PDF background and no picture")),
    }
}

pub(crate) fn cmd_ocr_status(session: &Session) -> Result<Value, EngineError> {
    let model = |m: &drawcraft_ocr::ModelFile| json!({"name": m.name, "bytes": m.bytes, "sha256": m.sha256});
    Ok(json!({
        "available": session.ocr.recognizer.is_some(),
        "cached_pages": session.ocr.len(),
        "models": [model(&DETECTION_MODEL), model(&RECOGNITION_MODEL)],
        "max_image_pixels": MAX_OCR_IMAGE_PIXELS,
    }))
}

pub(crate) fn cmd_ocr_recognize_page(
    session: &mut Session,
    id: &str,
    params: &Value,
) -> Result<Value, EngineError> {
    let p: RecognizeParams = parse_params(id, params)?;
    session.restore_recognized_text();
    let pages = session.doc.resolved_pages();
    let page_index = p.page as usize;
    let page = pages
        .get(page_index)
        .ok_or_else(|| invalid(id, format!("page {page_index} does not exist")))?;
    let source = parse_source(id, page, &p)?;
    let key = key_for(session, page, source)
        .ok_or_else(|| invalid(id, "the page has nothing of that kind to read"))?;
    let force = p.force.unwrap_or(false);
    if !force && let Some(found) = session.ocr.lookup(&key) {
        return Ok(summary(page_index, source, &found, true));
    }
    let recognizer = session
        .ocr
        .recognizer
        .clone()
        .ok_or_else(|| invalid(id, "text recognition is not available on this device"))?;
    let (rgba, w, h) = read_source(session, page, source).map_err(|reason| invalid(id, reason))?;
    let text = recognizer
        .recognize(&rgba, w, h)
        .map_err(|err| ocr_error(id, &err))?;
    let text = Arc::new(text);
    let out = summary(page_index, source, &text, false);
    session.ocr.insert(key, text);
    Ok(out)
}

fn summary(page: usize, source: OcrSource, text: &OcrPage, cached: bool) -> Value {
    let (name, image_index) = match source {
        OcrSource::Backdrop => ("backdrop", Value::Null),
        OcrSource::Image(i) => ("image", json!(i)),
    };
    json!({
        "page": page,
        "source": name,
        "image_index": image_index,
        "lines": text.lines.len(),
        "words": text.lines.iter().map(|l| l.words.len()).sum::<usize>(),
        "truncated": text.truncated,
        "cached": cached,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use drawcraft_doc::{Document, EmbeddedPdf, PdfPageBackdrop};
    use drawcraft_ocr::{OcrLine, OcrWord};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Returns a fixed text and counts how often it was asked.
    #[derive(Debug)]
    struct Fake {
        calls: AtomicUsize,
        fail: bool,
    }

    impl Recognizer for Fake {
        fn recognize(&self, rgba: &[u8], width: u32, height: u32) -> Result<OcrPage, OcrError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(OcrError::Recognition("model runtime failed".into()));
            }
            assert_eq!(rgba.len(), (width * height * 4) as usize);
            let word = |text: &str, x: f32| OcrWord {
                text: text.to_string(),
                rect: [x, 10.0, 40.0, 12.0],
            };
            Ok(OcrPage::from_lines(
                width,
                height,
                vec![OcrLine {
                    text: "Gr??e Zelle".to_string(),
                    rect: [0.0, 10.0, 90.0, 12.0],
                    words: vec![word("Gr??e", 0.0), word("Zelle", 50.0)],
                }],
            ))
        }
    }

    fn fake(fail: bool) -> Arc<Fake> {
        Arc::new(Fake {
            calls: AtomicUsize::new(0),
            fail,
        })
    }

    fn png(w: u32, h: u32) -> Arc<Vec<u8>> {
        let rgba = vec![255u8; (w * h * 4) as usize];
        Arc::new(drawcraft_raster::png_encode(w, h, &rgba).unwrap())
    }

    fn picture(w: u32, h: u32) -> PageImage {
        PageImage {
            x: 100.0,
            y: 200.0,
            width: 300.0,
            height: 150.0,
            pixel_width: w,
            pixel_height: h,
            png_bytes: png(w, h),
            ..PageImage::default()
        }
    }

    fn session_with_images(images: Vec<PageImage>) -> Session {
        let mut doc = Document {
            images: images.into_iter().map(Arc::new).collect(),
            ..Document::default()
        };
        doc.sync_active_to_pages();
        Session::new(doc)
    }

    fn session_with_picture() -> Session {
        session_with_images(vec![picture(60, 30)])
    }

    fn run(session: &mut Session, params: Value) -> Result<Value, EngineError> {
        session.execute("ocr.recognizePage", &params)
    }

    #[test]
    fn status_says_whether_a_recognizer_is_installed() {
        let mut s = session_with_picture();
        let v = s.execute("ocr.status", &json!({})).unwrap();
        assert_eq!(v["available"], false);
        assert_eq!(v["models"][0]["name"], "text-detection.onnx");
        s.set_recognizer(Some(fake(false)));
        let v = s.execute("ocr.status", &json!({})).unwrap();
        assert_eq!(v["available"], true);
        assert_eq!(v["cached_pages"], 0);
    }

    #[test]
    fn recognizing_without_a_recognizer_is_refused_with_a_clear_message() {
        let mut s = session_with_picture();
        let err = run(&mut s, json!({"page": 0})).unwrap_err().to_string();
        assert!(err.contains("not available on this device"), "{err}");
    }

    #[test]
    fn a_picture_is_read_once_and_then_served_from_the_cache() {
        let mut s = session_with_picture();
        let rec = fake(false);
        s.set_recognizer(Some(rec.clone()));
        let first = run(&mut s, json!({"page": 0, "source": "image"})).unwrap();
        assert_eq!(first["cached"], false);
        assert_eq!(first["lines"], 1);
        assert_eq!(first["words"], 2);
        let again = run(&mut s, json!({"page": 0})).unwrap();
        assert_eq!(again["cached"], true);
        assert_eq!(rec.calls.load(Ordering::SeqCst), 1);
        let forced = run(&mut s, json!({"page": 0, "force": true})).unwrap();
        assert_eq!(forced["cached"], false);
        assert_eq!(rec.calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            s.execute("ocr.status", &json!({})).unwrap()["cached_pages"],
            1
        );
    }

    #[test]
    fn recognizing_changes_nothing_in_the_notebook() {
        let mut s = session_with_picture();
        s.set_recognizer(Some(fake(false)));
        let before = Arc::clone(&s.doc);
        let revision = s.revision;
        run(&mut s, json!({"page": 0})).unwrap();
        assert!(Arc::ptr_eq(&before, &s.doc));
        assert_eq!(*before, *s.doc);
        assert_eq!(revision, s.revision);
    }

    #[test]
    fn a_failing_recognizer_gives_an_error_and_caches_nothing() {
        let mut s = session_with_picture();
        s.set_recognizer(Some(fake(true)));
        let err = run(&mut s, json!({"page": 0})).unwrap_err().to_string();
        assert!(err.contains("text recognition failed"), "{err}");
        assert!(s.ocr.is_empty());
    }

    #[test]
    fn bad_parameters_are_refused() {
        let mut s = session_with_picture();
        s.set_recognizer(Some(fake(false)));
        for params in [
            json!({"page": 5}),
            json!({"page": 0, "source": "scan"}),
            json!({"page": 0, "source": "image", "image_index": 3}),
            json!({"page": 0, "source": "backdrop"}),
            json!({"page": 0, "extra": true}),
        ] {
            assert!(run(&mut s, params.clone()).is_err(), "{params}");
        }
    }

    #[test]
    fn a_page_with_nothing_to_read_is_refused() {
        let mut s = Session::default();
        s.set_recognizer(Some(fake(false)));
        let err = run(&mut s, json!({"page": 0})).unwrap_err().to_string();
        assert!(err.contains("no PDF background and no picture"), "{err}");
    }

    #[test]
    fn an_unreadable_picture_is_an_error_not_a_panic() {
        let mut s = session_with_images(vec![PageImage {
            png_bytes: Arc::new(b"not an image".to_vec()),
            ..PageImage::default()
        }]);
        s.set_recognizer(Some(fake(false)));
        let err = run(&mut s, json!({"page": 0})).unwrap_err().to_string();
        assert!(err.contains("cannot be read"), "{err}");
    }

    #[test]
    fn the_cache_keeps_only_the_most_recent_pages() {
        let mut state = OcrState::default();
        let page = Arc::new(OcrPage::from_lines(1, 1, Vec::new()));
        let keys: Vec<OcrKey> = (0..OCR_CACHE_PAGES + 3)
            .map(|_| OcrKey::Image { png: png(2, 2) })
            .collect();
        for key in &keys {
            state.insert(key.clone(), Arc::clone(&page));
        }
        assert_eq!(state.len(), OCR_CACHE_PAGES);
        assert!(state.peek(&keys[0]).is_none());
        assert!(state.peek(&keys[keys.len() - 1]).is_some());
    }

    #[test]
    fn picture_text_is_placed_inside_the_picture_box() {
        let s = session_with_picture();
        let pages = s.doc.resolved_pages();
        let page = &pages[0];
        let text = OcrPage::from_lines(60, 30, Vec::new());
        // A rectangle covering the whole recognized image maps to the picture's box.
        let rect = to_page_rect(page, OcrSource::Image(0), &text, [0.0, 0.0, 60.0, 30.0]).unwrap();
        assert_eq!(rect, [100.0, 200.0, 300.0, 150.0]);
        let half =
            to_page_rect(page, OcrSource::Image(0), &text, [30.0, 15.0, 30.0, 15.0]).unwrap();
        assert_eq!(half, [250.0, 275.0, 150.0, 75.0]);
    }

    #[test]
    fn a_rotated_picture_has_no_rectangle() {
        let mut image = picture(60, 30);
        image.angle_degrees = 30.0;
        let s = session_with_images(vec![image]);
        let pages = s.doc.resolved_pages();
        let text = OcrPage::from_lines(60, 30, Vec::new());
        assert!(
            to_page_rect(&pages[0], OcrSource::Image(0), &text, [0.0, 0.0, 6.0, 3.0]).is_none()
        );
    }

    fn search(session: &mut Session, params: Value) -> Value {
        session.execute("search.notebook", &params).unwrap()
    }

    fn read_picture(s: &mut Session) {
        s.set_recognizer(Some(fake(false)));
        run(s, json!({"page": 0})).unwrap();
    }

    #[test]
    fn search_finds_recognized_text_with_a_rectangle_on_the_page() {
        let mut s = session_with_picture();
        read_picture(&mut s);
        let r = search(&mut s, json!({"query": "zelle"}));
        let hits = r["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{r}");
        assert_eq!(hits[0]["source"], "ocr");
        assert_eq!(hits[0]["page"], 0);
        // Word 2 sits at x 50..90, y 10..22 of a 60 x 30 image drawn in a 300 x 150 box at (100, 200).
        assert_eq!(hits[0]["rect"], json!([350.0, 250.0, 200.0, 60.0]));
        assert_eq!(r["ocr_pages_searched"], 1);
    }

    #[test]
    fn search_matches_umlauts_against_the_question_marks_of_the_model() {
        let mut s = session_with_picture();
        read_picture(&mut s);
        let r = search(&mut s, json!({"query": "Größe"}));
        let hits = r["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{r}");
        assert_eq!(hits[0]["rect"], json!([100.0, 250.0, 200.0, 60.0]));
        // An ASCII query does not match a question mark: "grose" is a different word.
        assert!(
            search(&mut s, json!({"query": "grose"}))["hits"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        // A literal question mark in the query still matches itself.
        assert_eq!(
            search(&mut s, json!({"query": "gr??e"}))["hits"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    fn exported_page_text(bytes: Vec<u8>) -> Vec<(String, [f32; 4])> {
        drawcraft_compose::pdf_text::extract_pdf_page_text(Arc::new(bytes), 0)
            .unwrap()
            .runs
            .into_iter()
            .map(|r| (r.text, r.rect))
            .collect()
    }

    #[test]
    fn recognized_text_goes_into_the_exported_pdf_as_invisible_text_unless_switched_off() {
        let mut s = session_with_picture();
        let before = s.export_pdf_bytes().unwrap();
        assert!(exported_page_text(before.clone()).is_empty());

        read_picture(&mut s);
        let after = s.export_pdf_bytes().unwrap();
        assert!(after.len() > before.len());
        let runs = exported_page_text(after.clone());
        let all: String = runs
            .iter()
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(all.contains("Zelle"), "{all}");
        // The line starts at page pixel x 100 and a page pixel is half a point; a reader joins
        // the words of a line into one run.
        let line = runs
            .iter()
            .find(|(t, _)| t.contains("Zelle"))
            .expect("line");
        assert!((line.1[0] - 50.0).abs() < 3.0, "{:?}", line.1);
        assert!(line.1[2] > 100.0, "{:?}", line.1);

        // The command writes the same bytes, and the switch turns the text off.
        let on = s
            .execute("export.pdf", &json!({"in_memory": true}))
            .unwrap();
        assert_eq!(on["bytes"], after.len());
        let off = s
            .execute(
                "export.pdf",
                &json!({"in_memory": true, "recognized_text": false}),
            )
            .unwrap();
        assert_eq!(off["bytes"], before.len());

        // Annotation mode and a page selection keep the text too.
        let (annotated, _) = s.export_pdf_bytes_with_mode(Some(&[0]), true).unwrap();
        assert!(!exported_page_text(annotated).is_empty());
    }
    #[test]
    fn search_never_starts_a_recognition() {
        let mut s = session_with_picture();
        let rec = fake(false);
        s.set_recognizer(Some(rec.clone()));
        let r = search(&mut s, json!({"query": "zelle"}));
        assert!(r["hits"].as_array().unwrap().is_empty());
        assert_eq!(r["ocr_pages_searched"], 0);
        assert_eq!(rec.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_ocr_source_can_be_switched_off_or_asked_for_alone() {
        let mut s = session_with_picture();
        read_picture(&mut s);
        let off = search(
            &mut s,
            json!({"query": "zelle", "sources": ["text", "pdf"]}),
        );
        assert!(off["hits"].as_array().unwrap().is_empty());
        let only = search(&mut s, json!({"query": "zelle", "sources": ["ocr"]}));
        assert_eq!(only["hits"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_host_can_read_a_page_elsewhere_and_hand_the_result_back() {
        let mut s = session_with_picture();
        assert!(!s.has_recognizer());
        let OcrPrepared::Job(job) = s.ocr_prepare(0).unwrap() else {
            panic!("expected a job");
        };
        assert_eq!((job.width, job.height), (60, 30));
        assert_eq!(job.rgba.len(), 60 * 30 * 4);
        // Nothing is stored until the result comes back, and the notebook is untouched.
        assert!(s.ocr.is_empty());
        let result = fake(false)
            .recognize(&job.rgba, job.width, job.height)
            .unwrap();
        assert_eq!(s.ocr_store(job.ticket, result), 1);
        let hits = search(&mut s, json!({"query": "zelle"}));
        assert_eq!(hits["hits"].as_array().unwrap().len(), 1);
        match s.ocr_prepare(0).unwrap() {
            OcrPrepared::Cached { lines } => assert_eq!(lines, 1),
            OcrPrepared::Job(_) => panic!("the page was read already"),
        }
    }

    #[test]
    fn preparing_a_page_with_nothing_to_read_or_out_of_range_is_an_error() {
        let mut s = Session::default();
        assert!(s.ocr_prepare(0).unwrap_err().contains("no PDF background"));
        assert!(s.ocr_prepare(9).unwrap_err().contains("does not exist"));
    }

    #[test]
    fn the_pdf_background_is_rendered_and_read() {
        let mut doc = Document::default();
        doc.pdf_documents.push(EmbeddedPdf {
            name: "t.pdf".to_string(),
            bytes: Arc::new(crate::search::tests::pdf_with_text("Hello")),
        });
        doc.pdf_backdrop = Some(PdfPageBackdrop {
            pdf_index: 0,
            page_index: 0,
        });
        doc.sync_active_to_pages();
        let mut s = Session::new(doc);
        s.set_recognizer(Some(fake(false)));
        let v = run(&mut s, json!({"page": 0})).unwrap();
        assert_eq!(v["source"], "backdrop");
        assert_eq!(v["lines"], 1);
    }

    #[test]
    fn recognized_text_survives_a_restart_and_follows_the_content() {
        let mut first = session_with_picture();
        first.set_recognizer(Some(fake(false)));
        assert_eq!(first.recognized_text_revision(), 0);
        first
            .execute("ocr.recognizePage", &json!({"page": 0}))
            .unwrap();
        assert!(first.recognized_text_revision() > 0);
        let stored = first.recognized_text_json();

        // A new session with its own copy of the same picture and no recognizer at all.
        let mut second = session_with_picture();
        assert_eq!(second.load_recognized_text(&stored), 1);
        assert_eq!(
            second.recognized_text_revision(),
            0,
            "loading is not a change"
        );
        let found = second
            .execute("search.notebook", &json!({"query": "zelle"}))
            .unwrap();
        assert_eq!(found["hits"].as_array().unwrap().len(), 1, "{found}");
    }
    #[test]
    fn stored_text_that_is_damaged_or_foreign_is_ignored() {
        let mut s = session_with_picture();
        for bad in [
            "",
            "not json",
            r#"{"version":2,"pages":[]}"#,
            r#"{"version":1,"pages":[{"sha256":"zz","width":1,"height":1,"lines":[]}]}"#,
        ] {
            assert_eq!(s.load_recognized_text(bad), 0, "{bad}");
        }
    }

    #[test]
    fn deleting_a_notebook_for_good_drops_its_stored_text() {
        let mut s = session_with_picture();
        s.set_recognizer(Some(fake(false)));
        s.execute("ocr.recognizePage", &json!({"page": 0})).unwrap();
        let read = Arc::clone(&s.doc);
        let before = s.recognized_text_revision();

        // Still part of the open notebook: kept.
        s.forget_recognized_text(std::slice::from_ref(&read));
        assert_eq!(s.recognized_text_revision(), before);

        s.doc = Arc::new(Document::default());
        s.notebooks = vec![Arc::clone(&s.doc)];
        s.forget_recognized_text(&[read]);
        assert!(s.recognized_text_revision() > before);
        assert!(s.recognized_text_json().contains("\"pages\":[]"));
    }
}
