//! Deterministic three-way merge of two notebook revisions against their common ancestor, at
//! document, page and element level.
//!
//! Lineage: adapted from PaperCraft v0.10.0 `crates/sync/src/merge.rs` (MIT OR Apache-2.0, see
//! `ATTRIBUTION.md`). DrawCraft additions: page alignment (inserted and deleted pages merge),
//! stroke identity (deleting a stroke the other side moved is a conflict), base-aware line merge
//! for text boxes (edits on different lines merge, edits on the same line conflict), study tapes,
//! flashcards and a consistency check of the stored ancestor.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use drawcraft_doc::{
    Document, EmbeddedImageTemplate, EmbeddedPdf, Flashcard, GeometricShape, InkStroke,
    MAX_DOCUMENT_IMAGE_TEMPLATE_BYTES, MAX_DOCUMENT_IMAGE_TEMPLATES, MAX_FLASHCARDS,
    MAX_STUDY_TAPES_PER_PAGE, MAX_TEXT_CHARS, NotebookPage, PageImage, StrokeId, StudyTapeItem,
    TextItem, TextSpan, sanitize_notebook_title,
};
use drawcraft_sync_protocol::{
    canonical_document_body_hash, canonical_document_hash, canonical_page_hash, now_unix_ms,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const SHORT_HASH_HEX_LEN: usize = 32;
const PAGE_HASH_HEX_LEN: usize = 64;
const SAME_ELEMENT_OVERLAP_MARGIN_PT: f64 = 12.0;
/// Largest dynamic-programming table for one sequence alignment; bigger inputs are a conflict.
const MAX_ALIGN_CELLS: usize = 2_000_000;
const CONFLICT_COPY_SUFFIX: &str = " (conflict copy";

/// Ancestor state of one text box: position, attributes and per-line hashes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextBaseInfo {
    /// Anchor in hundredths of a page point.
    pub x_cpt: i64,
    pub y_cpt: i64,
    /// Hash of every attribute except the text and its spans.
    pub attrs: String,
    pub lines: Vec<String>,
}

/// Ancestor state of one study tape.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudyTapeFingerprint {
    pub id: u64,
    /// Hash of position, size and colour.
    pub geometry: String,
    pub revealed: bool,
}

/// Ancestor state of one flashcard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashcardFingerprint {
    pub id: u64,
    /// Hash of front, back and source page.
    pub content: String,
    /// Hash of the review schedule.
    pub schedule: String,
}

/// Compact per-page fingerprints used as the three-way merge ancestor.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageElementFingerprints {
    pub page_props_hash: String,
    #[serde(default)]
    pub bookmarked: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub strokes: Vec<String>,
    /// Stroke ids, parallel to `strokes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stroke_ids: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub texts: Vec<String>,
    /// Text box details, parallel to `texts`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_info: Vec<TextBaseInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shapes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub study_tapes: Vec<StudyTapeFingerprint>,
    /// Draw order and group of every element where one is set. Kept apart from the content
    /// hashes so a regroup on one side and a move on the other both survive a merge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<LayerFingerprint>,
}

/// Element kinds in [`LayerFingerprint::kind`].
const LAYER_STROKE: u8 = 0;
const LAYER_TEXT: u8 = 1;
const LAYER_SHAPE: u8 = 2;
const LAYER_IMAGE: u8 = 3;

/// Ancestor draw order and group of one element.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerFingerprint {
    /// 0 = stroke, 1 = text, 2 = shape, 3 = image.
    pub kind: u8,
    /// Stroke id for strokes, the element's content hash otherwise.
    pub key: String,
    #[serde(default)]
    pub z_order: u64,
    #[serde(default)]
    pub group_id: u64,
}

/// Common-ancestor state kept per synced notebook for three-way merge and lost-ACK recovery.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentMergeBase {
    /// [`canonical_page_hash`] of every ancestor page; empty when no ancestor is known.
    #[serde(default)]
    pub page_hashes: Vec<String>,
    #[serde(default)]
    pub page_elements: Vec<PageElementFingerprints>,
    #[serde(default)]
    pub flashcards: Vec<FlashcardFingerprint>,
    /// Content hash of the last upload that has not been acknowledged yet.
    #[serde(default)]
    pub pending_push_hash: Option<String>,
    #[serde(default)]
    pub pending_push_page_hashes: Vec<String>,
    #[serde(default)]
    pub pending_push_page_elements: Vec<PageElementFingerprints>,
    #[serde(default)]
    pub pending_push_flashcards: Vec<FlashcardFingerprint>,
}

impl DocumentMergeBase {
    /// Ancestor describing `doc` exactly.
    #[must_use]
    pub fn from_document(doc: &Document) -> Self {
        let pages = doc.resolved_pages();
        Self {
            page_hashes: pages.iter().map(canonical_page_hash).collect(),
            page_elements: pages.iter().map(compute_page_elements).collect(),
            flashcards: doc.flashcards.iter().map(flashcard_fingerprint).collect(),
            ..Self::default()
        }
    }

    /// `true` when no ancestor is known (merges then run without a base).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.page_hashes.is_empty()
    }

    /// Remembers `doc` (hash `content_hash`) as the upload in flight.
    pub fn record_pending_push(&mut self, doc: &Document, content_hash: &str) {
        let pages = doc.resolved_pages();
        self.pending_push_hash = Some(content_hash.to_string());
        self.pending_push_page_hashes = pages.iter().map(canonical_page_hash).collect();
        self.pending_push_page_elements = pages.iter().map(compute_page_elements).collect();
        self.pending_push_flashcards = doc.flashcards.iter().map(flashcard_fingerprint).collect();
    }

    /// Makes the pending upload the ancestor when the server acknowledged `acked_hash`.
    /// Returns `false` (and changes nothing) when the pending upload has another hash.
    pub fn promote_pending_push(&mut self, acked_hash: &str) -> bool {
        if self.pending_push_hash.as_deref() != Some(acked_hash) {
            return false;
        }
        self.page_hashes = std::mem::take(&mut self.pending_push_page_hashes);
        self.page_elements = std::mem::take(&mut self.pending_push_page_elements);
        self.flashcards = std::mem::take(&mut self.pending_push_flashcards);
        self.pending_push_hash = None;
        true
    }

    /// Structural sanity of a stored ancestor (it comes from disk and may be damaged).
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        let pending_ok = self.pending_push_hash.as_deref().is_none_or(is_page_hash)
            && pages_consistent(
                &self.pending_push_page_hashes,
                &self.pending_push_page_elements,
            )
            && flashcards_consistent(&self.pending_push_flashcards);
        pending_ok
            && pages_consistent(&self.page_hashes, &self.page_elements)
            && flashcards_consistent(&self.flashcards)
    }
}

/// Strategy used when reconciling two diverged revisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeKind {
    /// Only title, cover, folder, favourite or tags differed (last writer wins).
    MetadataOnly,
    /// The server copy is this device's own unacknowledged upload.
    RebasedPendingPush,
    /// Different pages (or page order) changed on each side.
    PageLevel,
    /// Different elements of the same page changed on each side.
    ElementLevel,
}

/// Result of [`merge_documents_three_way`].
#[derive(Clone, Debug, PartialEq)]
pub enum MergeDecision {
    /// Both revisions have identical content; timestamps were reconciled.
    FastForward(Document),
    /// Both revisions merged without losing work.
    Merged { doc: Document, kind: MergeKind },
    /// Concurrent edits of the same element (or a damaged ancestor): keep a conflict copy.
    Conflict,
}

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

fn short_digest(hasher: Sha256) -> String {
    let mut full = hex(&hasher.finalize());
    full.truncate(SHORT_HASH_HEX_LEN);
    full
}

fn put_len_slice(hasher: &mut Sha256, bytes: &[u8]) {
    Digest::update(hasher, (bytes.len() as u64).to_le_bytes());
    Digest::update(hasher, bytes);
}

fn put_json<T: Serialize>(hasher: &mut Sha256, value: &T) {
    if let Ok(bytes) = serde_json::to_vec(value) {
        put_len_slice(hasher, &bytes);
    }
}

fn is_hex_of_len(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_page_hash(s: &str) -> bool {
    is_hex_of_len(s, PAGE_HASH_HEX_LEN)
}

fn is_short_hash(s: &str) -> bool {
    is_hex_of_len(s, SHORT_HASH_HEX_LEN)
}

fn page_fingerprint_consistent(fp: &PageElementFingerprints) -> bool {
    is_short_hash(&fp.page_props_hash)
        && fp.stroke_ids.len() == fp.strokes.len()
        && fp.text_info.len() == fp.texts.len()
        && fp
            .strokes
            .iter()
            .chain(&fp.texts)
            .chain(&fp.shapes)
            .chain(&fp.images)
            .all(|h| is_short_hash(h))
        && fp
            .text_info
            .iter()
            .all(|t| is_short_hash(&t.attrs) && t.lines.iter().all(|h| is_short_hash(h)))
        && fp.study_tapes.iter().all(|t| is_short_hash(&t.geometry))
        && fp
            .layers
            .iter()
            .all(|l| l.kind <= LAYER_IMAGE && l.key.len() <= PAGE_HASH_HEX_LEN)
}

fn pages_consistent(hashes: &[String], elements: &[PageElementFingerprints]) -> bool {
    hashes.len() == elements.len()
        && hashes.iter().all(|h| is_page_hash(h))
        && elements.iter().all(page_fingerprint_consistent)
}

fn flashcards_consistent(cards: &[FlashcardFingerprint]) -> bool {
    cards
        .iter()
        .all(|c| is_short_hash(&c.content) && is_short_hash(&c.schedule))
}

// ---------------------------------------------------------------------------------------------
// Fingerprints
// ---------------------------------------------------------------------------------------------

fn page_props_hash(page: &NotebookPage) -> String {
    let mut hasher = Sha256::new();
    Digest::update(&mut hasher, b"drawcraft-page-props-v1");
    Digest::update(&mut hasher, page.width.clamp(64, 8192).to_le_bytes());
    Digest::update(&mut hasher, page.height.clamp(64, 8192).to_le_bytes());
    put_json(&mut hasher, &page.paper_template);
    put_json(&mut hasher, &page.paper_color);
    match page.pdf_backdrop {
        Some(b) => {
            Digest::update(&mut hasher, [1u8]);
            Digest::update(&mut hasher, (b.pdf_index as u64).to_le_bytes());
            Digest::update(&mut hasher, (b.page_index as u64).to_le_bytes());
        }
        None => Digest::update(&mut hasher, [0u8]),
    }
    Digest::update(&mut hasher, [page.backdrop_rotation % 4]);
    match page.custom_image_backdrop {
        Some(idx) => {
            Digest::update(&mut hasher, [1u8]);
            Digest::update(&mut hasher, (idx as u64).to_le_bytes());
        }
        None => Digest::update(&mut hasher, [0u8]),
    }
    match page.custom_template_id.as_deref() {
        Some(id) => {
            Digest::update(&mut hasher, [1u8]);
            put_len_slice(&mut hasher, id.as_bytes());
        }
        None => Digest::update(&mut hasher, [0u8]),
    }
    short_digest(hasher)
}

fn stroke_hash(stroke: &InkStroke) -> String {
    let mut hasher = Sha256::new();
    Digest::update(&mut hasher, b"drawcraft-el-stroke-v1");
    put_json(&mut hasher, &stroke.pen.sanitized());
    Digest::update(
        &mut hasher,
        (stroke.smoothed_points.len() as u64).to_le_bytes(),
    );
    for sample in stroke.smoothed_points.iter() {
        let q = sample.quantize();
        Digest::update(&mut hasher, q.x_centipx.to_le_bytes());
        Digest::update(&mut hasher, q.y_centipx.to_le_bytes());
        Digest::update(&mut hasher, q.pressure_q16.to_le_bytes());
        Digest::update(&mut hasher, q.tilt_x_cdeg.to_le_bytes());
        Digest::update(&mut hasher, q.tilt_y_cdeg.to_le_bytes());
        Digest::update(&mut hasher, q.rot_cdeg.to_le_bytes());
        Digest::update(&mut hasher, q.time_ms.to_le_bytes());
    }
    short_digest(hasher)
}

fn text_hash(text: &TextItem) -> String {
    let mut hasher = Sha256::new();
    Digest::update(&mut hasher, b"drawcraft-el-text-v1");
    put_json(&mut hasher, &without_layer_text(text));
    short_digest(hasher)
}

fn text_attrs_hash(text: &TextItem) -> String {
    let mut clean = without_layer_text(text);
    clean.text.clear();
    clean.spans.clear();
    let mut hasher = Sha256::new();
    Digest::update(&mut hasher, b"drawcraft-el-text-attrs-v1");
    put_json(&mut hasher, &clean);
    short_digest(hasher)
}

fn line_hash(line: &str) -> String {
    let mut hasher = Sha256::new();
    Digest::update(&mut hasher, b"drawcraft-el-text-line-v1");
    put_len_slice(&mut hasher, line.as_bytes());
    short_digest(hasher)
}

/// Page point to hundredths, saturating (fingerprints store integers to stay `Eq`).
fn centi(v: f64) -> i64 {
    if v.is_finite() {
        (v * 100.0).round().clamp(-1e15, 1e15) as i64
    } else {
        0
    }
}

fn text_info(text: &TextItem) -> TextBaseInfo {
    let clean = text.sanitized();
    TextBaseInfo {
        x_cpt: centi(clean.x),
        y_cpt: centi(clean.y),
        attrs: text_attrs_hash(&clean),
        lines: clean.text.split('\n').map(line_hash).collect(),
    }
}

fn shape_hash(shape: &GeometricShape) -> String {
    let mut hasher = Sha256::new();
    Digest::update(&mut hasher, b"drawcraft-el-shape-v1");
    let mut clean = shape.sanitized();
    clean.z_order = 0;
    clean.group_id = 0;
    put_json(&mut hasher, &clean);
    short_digest(hasher)
}

fn image_hash(img: &PageImage) -> String {
    let mut hasher = Sha256::new();
    Digest::update(&mut hasher, b"drawcraft-el-image-v1");
    let clean = img.sanitized();
    Digest::update(&mut hasher, clean.x.to_bits().to_le_bytes());
    Digest::update(&mut hasher, clean.y.to_bits().to_le_bytes());
    Digest::update(&mut hasher, clean.width.to_bits().to_le_bytes());
    Digest::update(&mut hasher, clean.height.to_bits().to_le_bytes());
    Digest::update(&mut hasher, clean.angle_degrees.to_bits().to_le_bytes());
    Digest::update(&mut hasher, clean.pixel_width.to_le_bytes());
    Digest::update(&mut hasher, clean.pixel_height.to_le_bytes());
    put_len_slice(&mut hasher, &clean.png_bytes);
    if clean.is_svg() {
        Digest::update(&mut hasher, b"svg");
        put_len_slice(&mut hasher, &clean.svg_bytes);
    }
    short_digest(hasher)
}

/// Sanitized copy of `text` without its layer values (they are merged separately).
fn without_layer_text(text: &TextItem) -> TextItem {
    let mut clean = text.sanitized();
    clean.z_order = 0;
    clean.group_id = 0;
    clean
}

fn tape_geometry_hash(tape: &StudyTapeItem) -> String {
    let t = tape.sanitized();
    let mut hasher = Sha256::new();
    Digest::update(&mut hasher, b"drawcraft-el-tape-v1");
    for v in [t.x, t.y, t.width, t.height] {
        Digest::update(&mut hasher, v.to_bits().to_le_bytes());
    }
    Digest::update(&mut hasher, t.color_rgba.to_le_bytes());
    short_digest(hasher)
}

fn tape_fingerprint(tape: &StudyTapeItem) -> StudyTapeFingerprint {
    StudyTapeFingerprint {
        id: tape.id,
        geometry: tape_geometry_hash(tape),
        revealed: tape.revealed,
    }
}

fn card_content_hash(card: &Flashcard) -> String {
    let clean = card.clone().sanitized();
    let mut hasher = Sha256::new();
    Digest::update(&mut hasher, b"drawcraft-el-card-content-v1");
    put_len_slice(&mut hasher, clean.front.as_bytes());
    put_len_slice(&mut hasher, clean.back.as_bytes());
    put_json(&mut hasher, &clean.source_page);
    short_digest(hasher)
}

fn card_schedule_hash(card: &Flashcard) -> String {
    let mut hasher = Sha256::new();
    Digest::update(&mut hasher, b"drawcraft-el-card-schedule-v1");
    put_json(&mut hasher, &card.schedule.sanitized());
    short_digest(hasher)
}

fn flashcard_fingerprint(card: &Flashcard) -> FlashcardFingerprint {
    FlashcardFingerprint {
        id: card.id,
        content: card_content_hash(card),
        schedule: card_schedule_hash(card),
    }
}

/// Element-level fingerprints of one resolved page.
#[must_use]
pub fn compute_page_elements(page: &NotebookPage) -> PageElementFingerprints {
    PageElementFingerprints {
        page_props_hash: page_props_hash(page),
        bookmarked: page.bookmarked,
        strokes: page.strokes.iter().map(|s| stroke_hash(s)).collect(),
        stroke_ids: page.strokes.iter().map(|s| s.id.0).collect(),
        texts: page.texts.iter().map(|t| text_hash(t)).collect(),
        text_info: page.texts.iter().map(|t| text_info(t)).collect(),
        shapes: page.shapes.iter().map(|s| shape_hash(s)).collect(),
        images: page.images.iter().map(|im| image_hash(im)).collect(),
        study_tapes: page.study_tapes.iter().map(tape_fingerprint).collect(),
        layers: page_layer_entries(page),
    }
}

/// `(kind, key)` and layer values of every element of `page` that has one set.
fn page_layer_entries(page: &NotebookPage) -> Vec<LayerFingerprint> {
    let mut out = Vec::new();
    let mut push = |kind: u8, key: String, z_order: u64, group_id: u64| {
        if z_order != 0 || group_id != 0 {
            out.push(LayerFingerprint {
                kind,
                key,
                z_order,
                group_id,
            });
        }
    };
    for s in &page.strokes {
        push(LAYER_STROKE, s.id.0.to_string(), s.z_order, s.group_id);
    }
    for t in &page.texts {
        push(LAYER_TEXT, text_hash(t), t.z_order, t.group_id);
    }
    for s in &page.shapes {
        push(LAYER_SHAPE, shape_hash(s), s.z_order, s.group_id);
    }
    for im in &page.images {
        push(LAYER_IMAGE, image_hash(im), im.z_order, im.group_id);
    }
    out
}

type LayerMap<'a> = HashMap<(u8, &'a str), (u64, u64)>;

fn layer_map(layers: &[LayerFingerprint]) -> LayerMap<'_> {
    let mut map = HashMap::with_capacity(layers.len());
    for l in layers {
        map.entry((l.kind, l.key.as_str()))
            .or_insert((l.z_order, l.group_id));
    }
    map
}

/// Three-way pick of one element's `(z_order, group_id)`; a missing entry means `(0, 0)`.
/// When both sides changed it differently the local value wins (layer values never lose
/// content, so this is not treated as a conflict).
fn pick_layer(base: (u64, u64), local: (u64, u64), remote: (u64, u64)) -> (u64, u64) {
    if local == remote || remote == base {
        local
    } else if local == base {
        remote
    } else {
        local
    }
}

/// Re-applies merged draw order and groups to the elements of a merged page.
fn apply_merged_layers(
    base: &[LayerFingerprint],
    local: &[LayerFingerprint],
    remote: &[LayerFingerprint],
    page: &mut NotebookPage,
) {
    if base.is_empty() && local.is_empty() && remote.is_empty() {
        return;
    }
    let (b, l, r) = (layer_map(base), layer_map(local), layer_map(remote));
    let resolve = |kind: u8, key: &str| {
        let get = |m: &LayerMap<'_>| m.get(&(kind, key)).copied().unwrap_or((0, 0));
        pick_layer(get(&b), get(&l), get(&r))
    };
    for s in &mut page.strokes {
        let (z, g) = resolve(LAYER_STROKE, &s.id.0.to_string());
        if (s.z_order, s.group_id) != (z, g) {
            let s = Arc::make_mut(s);
            (s.z_order, s.group_id) = (z, g);
        }
    }
    for t in &mut page.texts {
        let (z, g) = resolve(LAYER_TEXT, &text_hash(t));
        if (t.z_order, t.group_id) != (z, g) {
            let t = Arc::make_mut(t);
            (t.z_order, t.group_id) = (z, g);
        }
    }
    for s in &mut page.shapes {
        let (z, g) = resolve(LAYER_SHAPE, &shape_hash(s));
        if (s.z_order, s.group_id) != (z, g) {
            let s = Arc::make_mut(s);
            (s.z_order, s.group_id) = (z, g);
        }
    }
    for im in &mut page.images {
        let (z, g) = resolve(LAYER_IMAGE, &image_hash(im));
        if (im.z_order, im.group_id) != (z, g) {
            let im = Arc::make_mut(im);
            (im.z_order, im.group_id) = (z, g);
        }
    }
}

/// Element-level fingerprints of every resolved page of `doc`.
#[must_use]
pub fn compute_document_page_elements(doc: &Document) -> Vec<PageElementFingerprints> {
    (0..doc.page_count())
        .filter_map(|idx| doc.with_resolved_page(idx, compute_page_elements))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Conflict copy titles
// ---------------------------------------------------------------------------------------------

/// Splits `"Title (Conflict Copy)"`, `"Title (Conflict Copy) 3"` and `"Title (Conflict Copy 3)"`
/// into the title and the copy number (1 for an unnumbered copy).
fn split_conflict_copy_suffix(title: &str) -> Option<(&str, u32)> {
    let trimmed = title.trim_end();
    let lower = trimmed.to_ascii_lowercase();
    let start = lower.rfind(CONFLICT_COPY_SUFFIX)?;
    let tail = &lower[start + CONFLICT_COPY_SUFFIX.len()..];
    let number = if let Some(after_paren) = tail.strip_prefix(')') {
        let digits = after_paren.trim();
        if digits.is_empty() {
            1
        } else if digits.chars().all(|c| c.is_ascii_digit()) {
            digits.parse().ok()?
        } else {
            return None;
        }
    } else {
        let digits = tail.strip_suffix(')')?.trim();
        if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok()?
    };
    let base = trimmed[..start].trim_end();
    (!base.is_empty()).then_some((base, number))
}

/// Removes trailing conflict-copy suffixes so copies of copies do not pile up suffixes.
#[must_use]
pub fn strip_conflict_copy_suffix(title: &str) -> String {
    let mut cur = sanitize_notebook_title(title);
    for _ in 0..16 {
        match split_conflict_copy_suffix(&cur) {
            Some((base, _)) => cur = base.to_string(),
            None => break,
        }
    }
    sanitize_notebook_title(&cur)
}

/// Title for a conflict copy of a notebook titled `original_title`: `"Title (Conflict Copy)"`,
/// then `"Title (Conflict Copy) 2"`, `"... 3"` for copies of copies (never stacked suffixes).
#[must_use]
pub fn make_conflict_title(original_title: &str) -> String {
    let base = original_title.trim();
    if base.is_empty() {
        return "Untitled Notebook (Conflict Copy)".to_string();
    }
    match split_conflict_copy_suffix(base) {
        Some((stem, n)) => {
            let stem = strip_conflict_copy_suffix(stem);
            format!("{stem} (Conflict Copy) {}", n.saturating_add(1))
        }
        None => format!("{base} (Conflict Copy)"),
    }
}

// ---------------------------------------------------------------------------------------------
// Sequence alignment (shared by pages and text lines)
// ---------------------------------------------------------------------------------------------

/// Longest common subsequence as index pairs; `None` when the table would be too large.
fn lcs_pairs(a: &[&str], b: &[&str]) -> Option<Vec<(usize, usize)>> {
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];
    let mut pairs: Vec<(usize, usize)> = (0..prefix).map(|i| (i, i)).collect();
    if !a_mid.is_empty() && !b_mid.is_empty() {
        pairs.extend(
            lcs_table_pairs(a_mid, b_mid)?
                .into_iter()
                .map(|(i, j)| (i + prefix, j + prefix)),
        );
    }
    let (a_tail, b_tail) = (a.len() - suffix, b.len() - suffix);
    pairs.extend((0..suffix).map(|k| (a_tail + k, b_tail + k)));
    Some(pairs)
}

fn lcs_table_pairs(a: &[&str], b: &[&str]) -> Option<Vec<(usize, usize)>> {
    let (n, m) = (a.len(), b.len());
    let cols = m + 1;
    if (n + 1).checked_mul(cols)? > MAX_ALIGN_CELLS {
        return None;
    }
    let mut dp = vec![0u32; (n + 1) * cols];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * cols + j] = if a[i] == b[j] {
                dp[(i + 1) * cols + j + 1].saturating_add(1)
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + j + 1])
            };
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    Some(pairs)
}

/// One stretch of a three-way alignment.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Region {
    /// Item unchanged on both sides (indices into base, local, remote).
    Stable(usize, usize, usize),
    /// Base, local and remote ranges that differ somewhere.
    Changed(Range<usize>, Range<usize>, Range<usize>),
}

/// Three-way alignment of `local` and `remote` against `base` (the classic diff3 split into
/// stable items and changed regions). `None` when an alignment is too large.
fn diff3_regions(base: &[&str], local: &[&str], remote: &[&str]) -> Option<Vec<Region>> {
    let mut local_of = vec![None; base.len()];
    for (b, l) in lcs_pairs(base, local)? {
        local_of[b] = Some(l);
    }
    let mut remote_of = vec![None; base.len()];
    for (b, r) in lcs_pairs(base, remote)? {
        remote_of[b] = Some(r);
    }
    let mut out = Vec::new();
    let (mut ib, mut il, mut ir) = (0, 0, 0);
    for b in 0..base.len() {
        let (Some(l), Some(r)) = (local_of[b], remote_of[b]) else {
            continue;
        };
        if l < il || r < ir {
            continue;
        }
        if b > ib || l > il || r > ir {
            out.push(Region::Changed(ib..b, il..l, ir..r));
        }
        out.push(Region::Stable(b, l, r));
        (ib, il, ir) = (b + 1, l + 1, r + 1);
    }
    if ib < base.len() || il < local.len() || ir < remote.len() {
        out.push(Region::Changed(
            ib..base.len(),
            il..local.len(),
            ir..remote.len(),
        ));
    }
    Some(out)
}

/// Which side a changed region takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Local,
    Remote,
}

fn resolve_region(base: &[&str], local: &[&str], remote: &[&str]) -> Option<Side> {
    if local == remote || local == base {
        Some(Side::Remote)
    } else if remote == base {
        Some(Side::Local)
    } else {
        None
    }
}

fn as_strs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

// ---------------------------------------------------------------------------------------------
// Element lists
// ---------------------------------------------------------------------------------------------

fn multiset_counts(hashes: &[String]) -> HashMap<&str, usize> {
    let mut counts = HashMap::with_capacity(hashes.len());
    for h in hashes {
        *counts.entry(h.as_str()).or_insert(0) += 1;
    }
    counts
}

fn is_hash_multiset_subset(sub: &[String], sup: &[String]) -> bool {
    if sub.len() > sup.len() {
        return false;
    }
    let sup_counts = multiset_counts(sup);
    multiset_counts(sub)
        .iter()
        .all(|(h, &cnt)| sup_counts.get(h).copied().unwrap_or(0) >= cnt)
}

fn is_page_element_subset(sub: &PageElementFingerprints, sup: &PageElementFingerprints) -> bool {
    sub.page_props_hash == sup.page_props_hash
        && is_hash_multiset_subset(&sub.strokes, &sup.strokes)
        && is_hash_multiset_subset(&sub.texts, &sup.texts)
        && is_hash_multiset_subset(&sub.shapes, &sup.shapes)
        && is_hash_multiset_subset(&sub.images, &sup.images)
        && sub.study_tapes.iter().all(|t| sup.study_tapes.contains(t))
}

#[derive(Clone, Copy)]
struct ElementBounds {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

impl ElementBounds {
    fn from_xywh(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self {
            min_x: x.min(x + w),
            min_y: y.min(y + h),
            max_x: x.max(x + w),
            max_y: y.max(y + h),
        }
    }

    fn overlaps(self, other: Self, margin: f64) -> bool {
        self.min_x - margin <= other.max_x
            && self.max_x + margin >= other.min_x
            && self.min_y - margin <= other.max_y
            && self.max_y + margin >= other.min_y
    }
}

fn text_bounds(text: &TextItem) -> ElementBounds {
    let width = f64::from(text.max_width.unwrap_or(360.0).clamp(40.0, 2000.0));
    let line_count = text.text.lines().count().max(1) as f64;
    let height = (f64::from(text.size.clamp(8.0, 200.0))
        * f64::from(text.line_spacing.clamp(0.8, 3.0))
        * line_count)
        .max(32.0);
    ElementBounds::from_xywh(text.x, text.y, width, height)
}

fn shape_bounds(shape: &GeometricShape) -> ElementBounds {
    let finite: Vec<_> = shape
        .points
        .iter()
        .filter(|p| p.x.is_finite() && p.y.is_finite())
        .collect();
    if finite.is_empty() {
        return ElementBounds {
            min_x: shape.x1.min(shape.x2),
            min_y: shape.y1.min(shape.y2),
            max_x: shape.x1.max(shape.x2),
            max_y: shape.y1.max(shape.y2),
        };
    }
    finite.iter().fold(
        ElementBounds {
            min_x: f64::INFINITY,
            min_y: f64::INFINITY,
            max_x: f64::NEG_INFINITY,
            max_y: f64::NEG_INFINITY,
        },
        |b, p| ElementBounds {
            min_x: b.min_x.min(p.x),
            min_y: b.min_y.min(p.y),
            max_x: b.max_x.max(p.x),
            max_y: b.max_y.max(p.y),
        },
    )
}

fn image_bounds(image: &PageImage) -> ElementBounds {
    ElementBounds::from_xywh(image.x, image.y, image.width, image.height)
}

/// Marks, per base index, whether `side` still contains that base item (multiset semantics).
fn base_presence(base: &[String], side: &[String]) -> Vec<bool> {
    let mut available = multiset_counts(side);
    base.iter()
        .map(|h| match available.get_mut(h.as_str()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        })
        .collect()
}

/// Base items kept by both sides plus each side's additions, as indices.
struct ListSplit {
    /// Remote indices of base items both sides kept (remote order).
    survivors: Vec<usize>,
    remote_added: Vec<usize>,
    local_added: Vec<usize>,
    /// Some base item was removed or replaced on both sides.
    both_removed_base: bool,
}

fn split_list(base: &[String], local: &[String], remote: &[String]) -> ListSplit {
    let base_counts = multiset_counts(base);
    let local_counts = multiset_counts(local);
    let remote_counts = multiset_counts(remote);
    let count = |m: &HashMap<&str, usize>, h: &str| m.get(h).copied().unwrap_or(0);
    let both_removed_base = base_counts
        .iter()
        .any(|(h, &b)| count(&local_counts, h) < b && count(&remote_counts, h) < b);

    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut kept: HashMap<&str, usize> = HashMap::new();
    let (mut survivors, mut remote_added) = (Vec::new(), Vec::new());
    for (idx, h) in remote.iter().enumerate() {
        let h = h.as_str();
        let nth = seen.entry(h).or_insert(0);
        let occurrence = *nth;
        *nth += 1;
        let b = count(&base_counts, h);
        if occurrence >= b {
            remote_added.push(idx);
            continue;
        }
        let keep = b.min(count(&local_counts, h)).min(count(&remote_counts, h));
        let done = kept.entry(h).or_insert(0);
        if *done < keep {
            *done += 1;
            survivors.push(idx);
        }
    }
    let mut seen_local: HashMap<&str, usize> = HashMap::new();
    let mut local_added = Vec::new();
    for (idx, h) in local.iter().enumerate() {
        let h = h.as_str();
        let nth = seen_local.entry(h).or_insert(0);
        let occurrence = *nth;
        *nth += 1;
        if occurrence >= count(&base_counts, h).max(count(&remote_counts, h)) {
            local_added.push(idx);
        }
    }
    ListSplit {
        survivors,
        remote_added,
        local_added,
        both_removed_base,
    }
}

/// Generic element merge (shapes, images): union of additions, deletions applied, overlapping
/// replacements of a base item made on both sides are a conflict.
fn merge_element_list<T: Clone>(
    base: &[String],
    (local_items, local_hashes): (&[T], &[String]),
    (remote_items, remote_hashes): (&[T], &[String]),
    bounds: Option<fn(&T) -> ElementBounds>,
) -> Option<Vec<T>> {
    let split = split_list(base, local_hashes, remote_hashes);
    if split.both_removed_base
        && let Some(bounds) = bounds
    {
        for &l in &split.local_added {
            let lb = bounds(&local_items[l]);
            if split
                .remote_added
                .iter()
                .any(|&r| bounds(&remote_items[r]).overlaps(lb, SAME_ELEMENT_OVERLAP_MARGIN_PT))
            {
                return None;
            }
        }
    }
    let mut out: Vec<T> = split
        .survivors
        .iter()
        .chain(&split.remote_added)
        .map(|&i| remote_items[i].clone())
        .collect();
    out.extend(split.local_added.iter().map(|&i| local_items[i].clone()));
    Some(out)
}

/// What one side did with a base stroke.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StrokeFate<'a> {
    Kept,
    Changed(&'a str),
    Deleted,
}

fn stroke_fate<'a>(id: u64, hash: &str, side: &'a [(u64, String)]) -> StrokeFate<'a> {
    let mut changed = None;
    for (sid, sh) in side {
        if *sid == id {
            if sh == hash {
                return StrokeFate::Kept;
            }
            changed = Some(sh.as_str());
        }
    }
    changed.map_or(StrokeFate::Deleted, StrokeFate::Changed)
}

/// `true` when a base stroke was deleted on one side and changed on the other, or changed
/// differently on both sides (matched by stroke id).
fn strokes_conflict(
    base: &PageElementFingerprints,
    local: &PageElementFingerprints,
    remote: &PageElementFingerprints,
) -> bool {
    let pair = |fp: &PageElementFingerprints| -> Vec<(u64, String)> {
        fp.stroke_ids
            .iter()
            .copied()
            .zip(fp.strokes.iter().cloned())
            .collect()
    };
    let (l, r) = (pair(local), pair(remote));
    base.stroke_ids.iter().zip(&base.strokes).any(|(&id, h)| {
        match (stroke_fate(id, h, &l), stroke_fate(id, h, &r)) {
            (StrokeFate::Changed(_), StrokeFate::Deleted)
            | (StrokeFate::Deleted, StrokeFate::Changed(_)) => true,
            (StrokeFate::Changed(a), StrokeFate::Changed(b)) => a != b,
            _ => false,
        }
    })
}

// ---------------------------------------------------------------------------------------------
// Text boxes
// ---------------------------------------------------------------------------------------------

fn collect_line_slices(text: &str) -> Vec<(&str, usize, usize)> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for line in text.split('\n') {
        let end = offset.saturating_add(line.len());
        out.push((line, offset, end));
        offset = end.saturating_add(1);
    }
    out
}

fn remap_line_spans(
    source: &TextItem,
    (src_start, src_end): (usize, usize),
    dst_start: usize,
    out: &mut Vec<TextSpan>,
) {
    for span in &source.spans {
        let s = span.start.max(src_start);
        let e = span.end.min(src_end);
        if s < e {
            let mut remapped = span.clone();
            remapped.start = dst_start.saturating_add(s - src_start);
            remapped.end = dst_start.saturating_add(e - src_start);
            out.push(remapped);
        }
    }
}

/// Three-way line merge of one text box. `None` when both sides changed the same lines.
fn merge_text_three_way(
    base: &TextBaseInfo,
    local: &TextItem,
    remote: &TextItem,
) -> Option<TextItem> {
    let (l, r) = (local.sanitized(), remote.sanitized());
    let (l_attrs, r_attrs) = (text_attrs_hash(&l), text_attrs_hash(&r));
    let attrs_from_local = if l_attrs == r_attrs || l_attrs == base.attrs {
        false
    } else if r_attrs == base.attrs {
        true
    } else {
        return None;
    };

    let l_lines = collect_line_slices(&l.text);
    let r_lines = collect_line_slices(&r.text);
    let l_hashes: Vec<String> = l_lines.iter().map(|(s, _, _)| line_hash(s)).collect();
    let r_hashes: Vec<String> = r_lines.iter().map(|(s, _, _)| line_hash(s)).collect();
    let (b, lh, rh) = (as_strs(&base.lines), as_strs(&l_hashes), as_strs(&r_hashes));

    // (from local?, line index) for every output line.
    let mut plan: Vec<(bool, usize)> = Vec::new();
    for region in diff3_regions(&b, &lh, &rh)? {
        match region {
            Region::Stable(_, li, _) => plan.push((true, li)),
            Region::Changed(br, lr, rr) => {
                match resolve_region(&b[br], &lh[lr.clone()], &rh[rr.clone()])? {
                    Side::Local => plan.extend(lr.map(|i| (true, i))),
                    Side::Remote => plan.extend(rr.map(|i| (false, i))),
                }
            }
        }
    }

    let mut text = String::with_capacity(l.text.len().max(r.text.len()));
    let mut spans = Vec::new();
    for (n, &(from_local, idx)) in plan.iter().enumerate() {
        let (item, lines) = if from_local {
            (&l, &l_lines)
        } else {
            (&r, &r_lines)
        };
        let (line, start, end) = lines[idx];
        if n > 0 {
            text.push('\n');
        }
        let dst = text.len();
        text.push_str(line);
        remap_line_spans(item, (start, end), dst, &mut spans);
    }
    if text.chars().count() > MAX_TEXT_CHARS {
        return None;
    }
    let mut merged = if attrs_from_local { l } else { r };
    merged.text = text;
    merged.spans = spans;
    Some(merged.sanitized())
}

fn nearest_unpaired(
    candidates: &[usize],
    paired: &[bool],
    mut distance: impl FnMut(usize) -> Option<f64>,
) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for (slot, &c) in candidates.iter().enumerate() {
        if paired[slot] {
            continue;
        }
        if let Some(d) = distance(c)
            && best.is_none_or(|(_, bd)| d < bd)
        {
            best = Some((slot, d));
        }
    }
    best.map(|(slot, _)| slot)
}

/// Text boxes of one page. A box edited on both sides is merged line by line against its
/// ancestor; boxes added by only one side are kept as they are.
fn merge_text_list(
    base: &PageElementFingerprints,
    local: (&[Arc<TextItem>], &[String]),
    remote: (&[Arc<TextItem>], &[String]),
) -> Option<Vec<Arc<TextItem>>> {
    let split = split_list(&base.texts, local.1, remote.1);
    let in_local = base_presence(&base.texts, local.1);
    let in_remote = base_presence(&base.texts, remote.1);
    let removed_both: Vec<usize> = (0..base.texts.len())
        .filter(|&i| !in_local[i] && !in_remote[i] && i < base.text_info.len())
        .collect();

    let mut remote_added: Vec<Arc<TextItem>> = split
        .remote_added
        .iter()
        .map(|&i| Arc::clone(&remote.0[i]))
        .collect();
    let mut paired_remote = vec![false; remote_added.len()];
    let mut paired_base = vec![false; removed_both.len()];
    let mut local_kept = Vec::new();

    for &li in &split.local_added {
        let l_item = &local.0[li];
        let lb = text_bounds(l_item);
        let slots: Vec<usize> = (0..remote_added.len()).collect();
        let r_slot = nearest_unpaired(&slots, &paired_remote, |s| {
            let r = &remote_added[s];
            text_bounds(r)
                .overlaps(lb, SAME_ELEMENT_OVERLAP_MARGIN_PT)
                .then(|| (l_item.x - r.x).abs() + (l_item.y - r.y).abs())
        });
        let base_slot = r_slot.and_then(|rs| {
            let r = &remote_added[rs];
            nearest_unpaired(&removed_both, &paired_base, |bi| {
                let info = &base.text_info[bi];
                let (bx, by) = (info.x_cpt as f64 / 100.0, info.y_cpt as f64 / 100.0);
                Some(
                    (l_item.x - bx).abs().min((r.x - bx).abs())
                        + (l_item.y - by).abs().min((r.y - by).abs()),
                )
            })
        });
        match (r_slot, base_slot) {
            (Some(rs), Some(bs)) => {
                paired_remote[rs] = true;
                paired_base[bs] = true;
                let info = &base.text_info[removed_both[bs]];
                let merged = merge_text_three_way(info, l_item, &remote_added[rs])?;
                remote_added[rs] = Arc::new(merged);
            }
            _ => local_kept.push(Arc::clone(l_item)),
        }
    }

    let mut out: Vec<Arc<TextItem>> = split
        .survivors
        .iter()
        .map(|&i| Arc::clone(&remote.0[i]))
        .collect();
    out.extend(remote_added);
    out.extend(local_kept);
    Some(out)
}

// ---------------------------------------------------------------------------------------------
// Study tapes and flashcards (merged by id)
// ---------------------------------------------------------------------------------------------

/// Picks a field changed on one side; `None` when both sides changed it differently.
fn pick3<T: PartialEq + Clone>(base: &T, local: &T, remote: &T) -> Option<T> {
    if local == remote || local == base {
        Some(remote.clone())
    } else if remote == base {
        Some(local.clone())
    } else {
        None
    }
}

fn merge_one_tape(
    base: &StudyTapeFingerprint,
    local: &StudyTapeItem,
    remote: &StudyTapeItem,
) -> Option<StudyTapeItem> {
    let (lg, rg) = (tape_geometry_hash(local), tape_geometry_hash(remote));
    let geometry_from_local = pick3(&base.geometry, &lg, &rg)? != rg;
    let revealed = pick3(&base.revealed, &local.revealed, &remote.revealed)?;
    let mut merged = if geometry_from_local { *local } else { *remote };
    merged.revealed = revealed;
    Some(merged)
}

fn merge_study_tapes(
    base: &[StudyTapeFingerprint],
    local: &[StudyTapeItem],
    remote: &[StudyTapeItem],
) -> Option<Vec<StudyTapeItem>> {
    let base_by_id: HashMap<u64, &StudyTapeFingerprint> = base.iter().map(|b| (b.id, b)).collect();
    let mut next_id = local
        .iter()
        .chain(remote)
        .map(|t| t.id)
        .chain(base.iter().map(|b| b.id))
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let mut out = Vec::new();
    let mut done = HashSet::new();
    for r in remote {
        let l = local.iter().find(|t| t.id == r.id);
        match (base_by_id.get(&r.id), l) {
            (Some(b), Some(l)) => out.push(merge_one_tape(b, l, r)?),
            // Deleted locally: drop unless remote changed it (an edit beats a delete).
            (Some(b), None) => {
                if tape_fingerprint(r) != **b {
                    out.push(*r);
                }
            }
            (None, Some(l)) if l != r => {
                out.push(*r);
                let mut moved = *l;
                moved.id = next_id;
                next_id = next_id.saturating_add(1);
                out.push(moved);
            }
            (None, _) => out.push(*r),
        }
        done.insert(r.id);
    }
    for l in local.iter().filter(|t| !done.contains(&t.id)) {
        match base_by_id.get(&l.id) {
            Some(b) if tape_fingerprint(l) == **b => {}
            _ => out.push(*l),
        }
    }
    out.truncate(MAX_STUDY_TAPES_PER_PAGE);
    Some(out)
}

/// Review progress, used when both sides reviewed the same card.
fn review_rank(card: &Flashcard) -> (u64, i64) {
    let s = card.schedule;
    (u64::from(s.repetitions) + u64::from(s.lapses), s.due_ms)
}

fn merge_one_card(
    base: Option<&FlashcardFingerprint>,
    local: &Flashcard,
    remote: &Flashcard,
) -> Option<Flashcard> {
    let (lc, rc) = (card_content_hash(local), card_content_hash(remote));
    let (ls, rs) = (card_schedule_hash(local), card_schedule_hash(remote));
    let content_from_local = match base {
        Some(b) => pick3(&b.content, &lc, &rc)? != rc,
        None if lc == rc => false,
        None => return None,
    };
    let schedule_from_local = match base.and_then(|b| pick3(&b.schedule, &ls, &rs)) {
        Some(picked) => picked != rs,
        // Both reviewed (or no ancestor): keep the further progressed schedule.
        None => review_rank(local) > review_rank(remote),
    };
    let mut merged = if content_from_local {
        local.clone()
    } else {
        remote.clone()
    };
    merged.schedule = if schedule_from_local {
        local.schedule
    } else {
        remote.schedule
    };
    Some(merged)
}

fn merge_flashcards(
    base: Option<&[FlashcardFingerprint]>,
    local: &[Flashcard],
    remote: &[Flashcard],
) -> Option<Vec<Flashcard>> {
    let base_by_id: HashMap<u64, &FlashcardFingerprint> =
        base.unwrap_or_default().iter().map(|b| (b.id, b)).collect();
    let unchanged = |card: &Flashcard, b: &FlashcardFingerprint| flashcard_fingerprint(card) == *b;
    let mut next_id = local
        .iter()
        .chain(remote)
        .map(|c| c.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let mut out = Vec::new();
    let mut done = HashSet::new();
    for r in remote {
        let b = base_by_id.get(&r.id).copied();
        match (b, local.iter().find(|c| c.id == r.id)) {
            (Some(b), Some(l)) => out.push(merge_one_card(Some(b), l, r)?),
            (Some(b), None) => {
                if !unchanged(r, b) {
                    out.push(r.clone());
                }
            }
            (None, Some(l)) => match merge_one_card(None, l, r) {
                Some(card) => out.push(card),
                // Two new cards that happen to share an id: keep both.
                None => {
                    out.push(r.clone());
                    let mut moved = l.clone();
                    moved.id = next_id;
                    next_id = next_id.saturating_add(1);
                    out.push(moved);
                }
            },
            (None, None) => out.push(r.clone()),
        }
        done.insert(r.id);
    }
    for l in local.iter().filter(|c| !done.contains(&c.id)) {
        match base_by_id.get(&l.id) {
            Some(b) if unchanged(l, b) => {}
            _ => out.push(l.clone()),
        }
    }
    if out.len() > MAX_FLASHCARDS {
        return None;
    }
    Some(out)
}

// ---------------------------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------------------------

fn merge_page_props<'a>(
    base: &PageElementFingerprints,
    local: (&'a NotebookPage, &PageElementFingerprints),
    remote: (&'a NotebookPage, &PageElementFingerprints),
) -> Option<&'a NotebookPage> {
    let l_changed = local.1.page_props_hash != base.page_props_hash;
    let r_changed = remote.1.page_props_hash != base.page_props_hash;
    if l_changed && r_changed && local.1.page_props_hash != remote.1.page_props_hash {
        return None;
    }
    Some(if l_changed { local.0 } else { remote.0 })
}

/// Merges one page edited on both sides against its ancestor fingerprints.
fn try_merge_single_page(
    local: &NotebookPage,
    remote: &NotebookPage,
    base: &PageElementFingerprints,
) -> Option<NotebookPage> {
    let lf = compute_page_elements(local);
    let rf = compute_page_elements(remote);
    let props = merge_page_props(base, (local, &lf), (remote, &rf))?;
    if strokes_conflict(base, &lf, &rf) {
        return None;
    }
    // Strokes conflict by identity only (`strokes_conflict`), never by overlap: concurrent
    // drawing next to each other must merge.
    let strokes = merge_element_list::<Arc<InkStroke>>(
        &base.strokes,
        (&local.strokes, &lf.strokes),
        (&remote.strokes, &rf.strokes),
        None,
    )?;
    let texts = merge_text_list(base, (&local.texts, &lf.texts), (&remote.texts, &rf.texts))?;
    let shapes = merge_element_list(
        &base.shapes,
        (&local.shapes, &lf.shapes),
        (&remote.shapes, &rf.shapes),
        Some(|s: &Arc<GeometricShape>| shape_bounds(s)),
    )?;
    let images = merge_element_list(
        &base.images,
        (&local.images, &lf.images),
        (&remote.images, &rf.images),
        Some(|im: &Arc<PageImage>| image_bounds(im)),
    )?;
    let study_tapes =
        merge_study_tapes(&base.study_tapes, &local.study_tapes, &remote.study_tapes)?;
    let mut page = props.clone();
    page.strokes = strokes;
    page.texts = texts;
    page.shapes = shapes;
    page.images = images;
    page.study_tapes = study_tapes;
    apply_merged_layers(&base.layers, &lf.layers, &rf.layers, &mut page);
    page.bookmarked = if local.bookmarked == base.bookmarked {
        remote.bookmarked
    } else {
        local.bookmarked
    };
    Some(page)
}

fn try_merge_single_page_without_base(
    local: &NotebookPage,
    remote: &NotebookPage,
) -> Option<NotebookPage> {
    let remote_props = page_props_hash(remote);
    if page_props_hash(local) != remote_props {
        return None;
    }
    let empty_base = PageElementFingerprints {
        page_props_hash: remote_props,
        bookmarked: remote.bookmarked,
        ..PageElementFingerprints::default()
    };
    try_merge_single_page(local, remote, &empty_base)
}

/// Merges one page changed on both sides; falls back to the side that contains the other.
fn merge_changed_page(
    local: &NotebookPage,
    remote: &NotebookPage,
    base: Option<&PageElementFingerprints>,
) -> Option<NotebookPage> {
    let Some(base) = base else {
        return try_merge_single_page_without_base(local, remote);
    };
    if let Some(page) = try_merge_single_page(local, remote, base) {
        return Some(page);
    }
    let (lf, rf) = (compute_page_elements(local), compute_page_elements(remote));
    // A delete-versus-edit collision must stay a conflict: the subset fallback below would
    // silently pick the side that still has the edited stroke.
    if strokes_conflict(base, &lf, &rf) {
        return None;
    }
    if is_page_element_subset(&rf, &lf) {
        Some(local.clone())
    } else if is_page_element_subset(&lf, &rf) {
        Some(remote.clone())
    } else {
        None
    }
}

struct PageSides<'a> {
    local: &'a [NotebookPage],
    local_hashes: Vec<&'a str>,
    remote: &'a [NotebookPage],
    remote_hashes: Vec<&'a str>,
}

struct MergedPages {
    pages: Vec<NotebookPage>,
    used_element_merge: bool,
}

/// `true` when `sub` appears in `sup` in order.
fn is_subsequence(sub: &[&str], sup: &[&str]) -> bool {
    let mut it = sup.iter();
    sub.iter().all(|s| it.any(|x| x == s))
}

/// One side only inserted pages around the ancestor run, the other only edited those pages in
/// place: keep the insertions and the edits.
fn merge_insert_vs_edit(
    base: &[&str],
    inserting: (&[NotebookPage], &[&str]),
    editing: &[NotebookPage],
) -> Option<Vec<NotebookPage>> {
    if editing.len() != base.len() || !is_subsequence(base, inserting.1) {
        return None;
    }
    let mut out = Vec::with_capacity(inserting.0.len());
    let mut next_base = 0;
    for (page, hash) in inserting.0.iter().zip(inserting.1) {
        if next_base < base.len() && *hash == base[next_base] {
            out.push(editing[next_base].clone());
            next_base += 1;
        } else {
            out.push(page.clone());
        }
    }
    Some(out)
}

fn merge_page_region(
    sides: &PageSides<'_>,
    base: (&[&str], &[PageElementFingerprints]),
    (br, lr, rr): (Range<usize>, Range<usize>, Range<usize>),
    out: &mut MergedPages,
) -> Option<()> {
    let (bh, lh, rh) = (
        &base.0[br.clone()],
        &sides.local_hashes[lr.clone()],
        &sides.remote_hashes[rr.clone()],
    );
    let (lp, rp) = (&sides.local[lr.clone()], &sides.remote[rr.clone()]);
    if let Some(side) = resolve_region(bh, lh, rh) {
        out.pages
            .extend_from_slice(if side == Side::Local { lp } else { rp });
        return Some(());
    }
    if br.is_empty() {
        // Both sides inserted pages at the same place: remote first, then new local pages.
        out.pages.extend_from_slice(rp);
        out.pages.extend(
            lp.iter()
                .zip(lh)
                .filter(|(_, h)| !rh.contains(h))
                .map(|(p, _)| p.clone()),
        );
        return Some(());
    }
    if br.len() == lr.len() && br.len() == rr.len() {
        for k in 0..br.len() {
            let page = if lh[k] == bh[k] || lh[k] == rh[k] {
                rp[k].clone()
            } else if rh[k] == bh[k] {
                lp[k].clone()
            } else {
                out.used_element_merge = true;
                merge_changed_page(&lp[k], &rp[k], base.1.get(br.start + k))?
            };
            out.pages.push(page);
        }
        return Some(());
    }
    let pages = merge_insert_vs_edit(bh, (rp, rh), lp)
        .or_else(|| merge_insert_vs_edit(bh, (lp, lh), rp))?;
    out.pages.extend(pages);
    Some(())
}

fn merge_pages_three_way(
    sides: &PageSides<'_>,
    base: (&[String], &[PageElementFingerprints]),
) -> Option<MergedPages> {
    let base_hashes = as_strs(base.0);
    let mut out = MergedPages {
        pages: Vec::with_capacity(sides.local.len().max(sides.remote.len())),
        used_element_merge: false,
    };
    for region in diff3_regions(&base_hashes, &sides.local_hashes, &sides.remote_hashes)? {
        match region {
            Region::Stable(_, _, r) => out.pages.push(sides.remote[r].clone()),
            Region::Changed(br, lr, rr) => {
                merge_page_region(sides, (&base_hashes, base.1), (br, lr, rr), &mut out)?;
            }
        }
    }
    Some(out)
}

/// Without an ancestor pages are matched by position; extra pages of either side are kept.
fn merge_pages_without_base(sides: &PageSides<'_>) -> Option<MergedPages> {
    let shared = sides.local.len().min(sides.remote.len());
    let mut out = MergedPages {
        pages: Vec::with_capacity(sides.local.len().max(sides.remote.len())),
        used_element_merge: false,
    };
    for i in 0..shared {
        if sides.local_hashes[i] == sides.remote_hashes[i] {
            out.pages.push(sides.remote[i].clone());
        } else {
            out.pages.push(try_merge_single_page_without_base(
                &sides.local[i],
                &sides.remote[i],
            )?);
            out.used_element_merge = true;
        }
    }
    let remote_tail = &sides.remote_hashes[shared..];
    out.pages.extend_from_slice(&sides.remote[shared..]);
    out.pages.extend(
        sides.local[shared..]
            .iter()
            .zip(&sides.local_hashes[shared..])
            .filter(|(_, h)| !remote_tail.contains(h))
            .map(|(p, _)| p.clone()),
    );
    Some(out)
}

// ---------------------------------------------------------------------------------------------
// Attachments and documents
// ---------------------------------------------------------------------------------------------

struct MergedAttachments {
    pdfs: Vec<EmbeddedPdf>,
    templates: Vec<EmbeddedImageTemplate>,
    local_pdf_remap: Vec<Option<usize>>,
    local_tpl_remap: Vec<Option<usize>>,
}

fn merge_pdfs(local: &Document, remote: &Document) -> (Vec<EmbeddedPdf>, Vec<Option<usize>>) {
    let mut pdfs: Vec<EmbeddedPdf> = remote
        .pdf_documents
        .iter()
        .map(EmbeddedPdf::sanitized)
        .filter(|p| !p.bytes.is_empty())
        .collect();
    let remap = local
        .pdf_documents
        .iter()
        .map(|raw| {
            let clean = raw.sanitized();
            if clean.bytes.is_empty() {
                return None;
            }
            Some(
                match pdfs
                    .iter()
                    .position(|p| p.name == clean.name && p.bytes == clean.bytes)
                {
                    Some(idx) => idx,
                    None => {
                        pdfs.push(clean);
                        pdfs.len() - 1
                    }
                },
            )
        })
        .collect();
    (pdfs, remap)
}

fn merge_attachments(local: &Document, remote: &Document) -> Option<MergedAttachments> {
    let (pdfs, local_pdf_remap) = merge_pdfs(local, remote);
    let mut templates: Vec<EmbeddedImageTemplate> = remote
        .image_templates
        .iter()
        .map(EmbeddedImageTemplate::sanitized)
        .filter(|t| !t.png_bytes.is_empty())
        .collect();
    let mut total: usize = templates.iter().map(|t| t.png_bytes.len()).sum();
    let mut local_tpl_remap = Vec::with_capacity(local.image_templates.len());
    for raw in &local.image_templates {
        let clean = raw.sanitized();
        if clean.png_bytes.is_empty() {
            local_tpl_remap.push(None);
            continue;
        }
        if let Some(idx) = templates
            .iter()
            .position(|t| t.name == clean.name && t.png_bytes == clean.png_bytes)
        {
            local_tpl_remap.push(Some(idx));
            continue;
        }
        total = total.saturating_add(clean.png_bytes.len());
        if templates.len() >= MAX_DOCUMENT_IMAGE_TEMPLATES
            || total > MAX_DOCUMENT_IMAGE_TEMPLATE_BYTES
        {
            return None;
        }
        templates.push(clean);
        local_tpl_remap.push(Some(templates.len() - 1));
    }
    Some(MergedAttachments {
        pdfs,
        templates,
        local_pdf_remap,
        local_tpl_remap,
    })
}

fn remap_page_attachments(page: &mut NotebookPage, att: &MergedAttachments) {
    if let Some(backdrop) = page.pdf_backdrop.as_mut() {
        match att
            .local_pdf_remap
            .get(backdrop.pdf_index)
            .copied()
            .flatten()
        {
            Some(idx) => backdrop.pdf_index = idx,
            None => page.pdf_backdrop = None,
        }
    }
    if let Some(old) = page.custom_image_backdrop {
        page.custom_image_backdrop = att.local_tpl_remap.get(old).copied().flatten();
    }
}

fn attachments_match(a: &Document, b: &Document) -> bool {
    a.pdf_documents.len() == b.pdf_documents.len()
        && a.image_templates.len() == b.image_templates.len()
        && a.pdf_documents
            .iter()
            .zip(&b.pdf_documents)
            .all(|(x, y)| x.name == y.name && x.bytes == y.bytes)
        && a.image_templates
            .iter()
            .zip(&b.image_templates)
            .all(|(x, y)| x.name == y.name && x.png_bytes == y.png_bytes)
}

/// Every page, element and card of `sub` is also in `sup` (page by page).
fn is_document_element_subset(sub: &Document, sup: &Document) -> bool {
    if !attachments_match(sub, sup) {
        return false;
    }
    let (sub_pages, sup_pages) = (sub.resolved_pages(), sup.resolved_pages());
    sub_pages.len() <= sup_pages.len()
        && sub_pages.iter().zip(&sup_pages).all(|(a, b)| {
            is_page_element_subset(&compute_page_elements(a), &compute_page_elements(b))
        })
        && sub.flashcards.iter().all(|c| sup.flashcards.contains(c))
}

fn is_ancestor_subset_of_remote(
    ancestor: &[PageElementFingerprints],
    remote: &[PageElementFingerprints],
) -> bool {
    ancestor.len() <= remote.len()
        && ancestor
            .iter()
            .zip(remote)
            .all(|(a, r)| is_page_element_subset(a, r))
}

fn reconcile_timestamps_into(target: &mut Document, a: &Document, b: &Document) {
    target.created_at_ms = match (a.created_at_ms, b.created_at_ms) {
        (0, x) | (x, 0) => x,
        (x, y) => x.min(y),
    };
    target.updated_at_ms = a.updated_at_ms.max(b.updated_at_ms);
    target.meta_updated_at_ms = a.meta_updated_at_ms.max(b.meta_updated_at_ms);
}

fn apply_lww_metadata(target: &mut Document, local: &Document, remote: &Document) {
    let winner = if local.meta_updated_at_ms > remote.meta_updated_at_ms {
        local
    } else {
        remote
    };
    target.title = winner.title.clone();
    target.cover = winner.cover;
    target.folder_path = winner.folder_path.clone();
    target.favorite = winner.favorite;
    target.tags = winner.tags.clone();
}

fn keep_viewed_page(doc: &mut Document, local: &Document) {
    let keep = local.current_page.min(doc.page_count().saturating_sub(1));
    let _ = doc.select_page(keep);
}

fn deduplicate_stroke_ids(doc: &mut Document, min_next_id: u64) {
    let max_seen = doc
        .pages
        .iter()
        .flat_map(|p| p.strokes.iter())
        .map(|s| s.id.0)
        .max()
        .unwrap_or(0);
    let mut next_id = min_next_id.max(max_seen.saturating_add(1)).max(1);
    let mut used = HashSet::new();
    for stroke in doc.pages.iter_mut().flat_map(|p| p.strokes.iter_mut()) {
        let sid = stroke.id.0;
        if sid == 0 || !used.insert(sid) {
            used.insert(next_id);
            Arc::make_mut(stroke).id = StrokeId(next_id);
            next_id = next_id.saturating_add(1);
        }
    }
    doc.next_stroke_id = next_id;
}

/// The ancestor to merge against: the stored one, else the unacknowledged upload when the
/// server copy still contains it, else none.
fn effective_ancestor<'a>(
    base: &'a DocumentMergeBase,
    remote: &Document,
) -> Option<(
    &'a [String],
    &'a [PageElementFingerprints],
    &'a [FlashcardFingerprint],
)> {
    if !base.page_hashes.is_empty() {
        return Some((&base.page_hashes, &base.page_elements, &base.flashcards));
    }
    let usable = !base.pending_push_page_hashes.is_empty()
        && is_ancestor_subset_of_remote(
            &base.pending_push_page_elements,
            &compute_document_page_elements(remote),
        );
    usable.then_some((
        base.pending_push_page_hashes.as_slice(),
        base.pending_push_page_elements.as_slice(),
        base.pending_push_flashcards.as_slice(),
    ))
}

fn merge_content(
    local: &Document,
    remote: &Document,
    base: &DocumentMergeBase,
) -> Option<(Document, MergeKind)> {
    let ancestor = effective_ancestor(base, remote);
    let attachments = merge_attachments(local, remote)?;
    let mut local_pages = local.resolved_pages();
    for page in &mut local_pages {
        remap_page_attachments(page, &attachments);
    }
    let remote_pages = remote.resolved_pages();
    let local_hashes: Vec<String> = local_pages.iter().map(canonical_page_hash).collect();
    let remote_hashes: Vec<String> = remote_pages.iter().map(canonical_page_hash).collect();
    let sides = PageSides {
        local: &local_pages,
        local_hashes: as_strs(&local_hashes),
        remote: &remote_pages,
        remote_hashes: as_strs(&remote_hashes),
    };
    let pages = match ancestor {
        Some((hashes, elements, _)) => merge_pages_three_way(&sides, (hashes, elements))?,
        None => merge_pages_without_base(&sides)?,
    };
    let flashcards =
        merge_flashcards(ancestor.map(|a| a.2), &local.flashcards, &remote.flashcards)?;

    let mut merged = if local.meta_updated_at_ms > remote.meta_updated_at_ms {
        local.clone()
    } else {
        remote.clone()
    };
    merged.id = if remote.id.is_empty() {
        local.id.clone()
    } else {
        remote.id.clone()
    };
    apply_lww_metadata(&mut merged, local, remote);
    reconcile_timestamps_into(&mut merged, local, remote);
    merged.updated_at_ms = merged.updated_at_ms.max(now_unix_ms());
    merged.pdf_documents = attachments.pdfs;
    merged.image_templates = attachments.templates;
    merged.flashcards = flashcards;
    merged.pages = pages.pages;
    if merged.pages.is_empty() {
        merged.pages.push(NotebookPage::new(
            merged.width,
            merged.height,
            merged.paper_template,
            merged.paper_color,
        ));
    }
    deduplicate_stroke_ids(&mut merged, local.next_stroke_id.max(remote.next_stroke_id));
    merged.current_page = local.current_page.min(merged.pages.len().saturating_sub(1));
    merged.load_active_from_pages();
    let kind = if pages.used_element_merge {
        MergeKind::ElementLevel
    } else {
        MergeKind::PageLevel
    };
    Some((merged, kind))
}

/// Deterministic three-way merge of `local` and `remote` against `base` across metadata,
/// attachments, pages, page elements, study tapes and flashcards.
#[must_use]
pub fn merge_documents_three_way(
    local: &Document,
    remote: &Document,
    base: &DocumentMergeBase,
) -> MergeDecision {
    let remote_hash = canonical_document_hash(remote);
    if canonical_document_hash(local) == remote_hash {
        let mut doc = remote.clone();
        reconcile_timestamps_into(&mut doc, local, remote);
        keep_viewed_page(&mut doc, local);
        return MergeDecision::FastForward(doc);
    }
    if canonical_document_body_hash(local) == canonical_document_body_hash(remote) {
        let mut doc = remote.clone();
        apply_lww_metadata(&mut doc, local, remote);
        reconcile_timestamps_into(&mut doc, local, remote);
        keep_viewed_page(&mut doc, local);
        return MergeDecision::Merged {
            doc,
            kind: MergeKind::MetadataOnly,
        };
    }
    // A damaged ancestor could resurrect or drop elements: keep both versions instead.
    if !base.is_consistent() {
        return MergeDecision::Conflict;
    }
    // Lost acknowledgement: the server copy is this device's own upload (or, with no ancestor,
    // a prefix of the local copy).
    let remote_is_own_upload = base.pending_push_hash.as_deref() == Some(remote_hash.as_str())
        || (base.is_empty() && is_document_element_subset(remote, local));
    if remote_is_own_upload {
        let mut doc = local.clone();
        reconcile_timestamps_into(&mut doc, local, remote);
        if !remote.id.is_empty() {
            doc.id = remote.id.clone();
        }
        doc.sync_active_to_pages();
        doc.load_active_from_pages();
        return MergeDecision::Merged {
            doc,
            kind: MergeKind::RebasedPendingPush,
        };
    }
    match merge_content(local, remote, base) {
        Some((doc, kind)) => MergeDecision::Merged { doc, kind },
        None => MergeDecision::Conflict,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use drawcraft_doc::{PenSettings, ReviewGrade, StrokeSample};

    fn stroke(id: u64, x: f64, y: f64) -> Arc<InkStroke> {
        let pts = vec![
            StrokeSample::from_xy_pressure(x, y, 0.5),
            StrokeSample::from_xy_pressure(x + 30.0, y + 10.0, 0.5),
        ];
        Arc::new(InkStroke::new(
            StrokeId(id),
            PenSettings::default(),
            pts.clone(),
            pts,
        ))
    }

    fn text(content: &str, x: f64, y: f64) -> Arc<TextItem> {
        Arc::new(TextItem {
            text: content.to_string(),
            x,
            y,
            ..TextItem::default()
        })
    }

    fn page(strokes: Vec<Arc<InkStroke>>) -> NotebookPage {
        let d = Document::new(800, 600);
        let mut p = NotebookPage::new(800, 600, d.paper_template, d.paper_color);
        p.strokes = strokes;
        p
    }

    fn doc_with_pages(pages: Vec<NotebookPage>) -> Document {
        let mut doc = Document::new(800, 600);
        doc.id = "nb".to_string();
        doc.title = "Notes".to_string();
        doc.sync_active_to_pages();
        doc.next_stroke_id = pages
            .iter()
            .flat_map(|p| p.strokes.iter())
            .map(|s| s.id.0)
            .max()
            .unwrap_or(0)
            + 1;
        doc.pages = pages;
        doc.current_page = 0;
        doc.load_active_from_pages();
        doc
    }

    fn edit(doc: &Document, f: impl FnOnce(&mut Document)) -> Document {
        let mut d = doc.clone();
        d.sync_active_to_pages();
        f(&mut d);
        d.load_active_from_pages();
        d
    }

    fn first_stroke_ids(doc: &Document) -> Vec<u64> {
        doc.resolved_pages()
            .iter()
            .map(|p| p.strokes.first().map_or(0, |s| s.id.0))
            .collect()
    }

    fn merged(decision: MergeDecision) -> (Document, MergeKind) {
        match decision {
            MergeDecision::Merged { doc, kind } => (doc, kind),
            other => panic!("expected a merge, got {other:?}"),
        }
    }

    fn three_pages() -> Document {
        doc_with_pages(vec![
            page(vec![stroke(1, 10.0, 10.0)]),
            page(vec![stroke(2, 10.0, 10.0)]),
            page(vec![stroke(3, 10.0, 10.0)]),
        ])
    }

    // §8.2-1
    #[test]
    fn metadata_only_divergence_is_last_writer_wins() {
        let base = three_pages();
        let local = edit(&base, |d| {
            d.title = "Local title".to_string();
            d.meta_updated_at_ms = 200;
        });
        let remote = edit(&base, |d| {
            d.title = "Remote title".to_string();
            d.meta_updated_at_ms = 100;
        });
        let (doc, kind) = merged(merge_documents_three_way(
            &local,
            &remote,
            &DocumentMergeBase::from_document(&base),
        ));
        assert_eq!(kind, MergeKind::MetadataOnly);
        assert_eq!(doc.title, "Local title");
    }

    // §8.2-2
    #[test]
    fn edits_on_different_pages_merge_page_level() {
        let base = three_pages();
        let local = edit(&base, |d| d.pages[0].strokes.push(stroke(10, 50.0, 50.0)));
        let remote = edit(&base, |d| d.pages[2].strokes.push(stroke(11, 50.0, 50.0)));
        let (doc, kind) = merged(merge_documents_three_way(
            &local,
            &remote,
            &DocumentMergeBase::from_document(&base),
        ));
        assert_eq!(kind, MergeKind::PageLevel);
        let pages = doc.resolved_pages();
        assert_eq!(pages[0].strokes.len(), 2);
        assert_eq!(pages[1].strokes.len(), 1);
        assert_eq!(pages[2].strokes.len(), 2);
    }

    // §8.2-3
    #[test]
    fn different_elements_on_the_same_page_merge_element_level() {
        let base = three_pages();
        // Both devices allocated stroke id 10 for their new stroke.
        let local = edit(&base, |d| d.pages[1].strokes.push(stroke(10, 100.0, 100.0)));
        let remote = edit(&base, |d| {
            d.pages[1].strokes.push(stroke(10, 300.0, 300.0));
            d.pages[1].shapes.push(Arc::new(GeometricShape::default()));
        });
        let (doc, kind) = merged(merge_documents_three_way(
            &local,
            &remote,
            &DocumentMergeBase::from_document(&base),
        ));
        assert_eq!(kind, MergeKind::ElementLevel);
        let p = &doc.resolved_pages()[1];
        assert_eq!(p.strokes.len(), 3);
        assert_eq!(p.shapes.len(), 1);
        let ids: HashSet<u64> = p.strokes.iter().map(|s| s.id.0).collect();
        assert_eq!(ids.len(), 3, "stroke ids are made unique");
        assert!(doc.next_stroke_id > *ids.iter().max().unwrap());
    }

    // §8.2-4
    #[test]
    fn deleting_a_stroke_the_other_side_moved_is_a_conflict() {
        let base = three_pages();
        let local = edit(&base, |d| d.pages[0].strokes.clear());
        let remote = edit(&base, |d| d.pages[0].strokes[0] = stroke(1, 200.0, 200.0));
        let base_fp = DocumentMergeBase::from_document(&base);
        assert_eq!(
            merge_documents_three_way(&local, &remote, &base_fp),
            MergeDecision::Conflict
        );
        assert_eq!(
            merge_documents_three_way(&remote, &local, &base_fp),
            MergeDecision::Conflict
        );
    }

    // §8.2-5
    #[test]
    fn inserted_page_and_deleted_page_merge_in_a_stable_order() {
        let base = three_pages();
        let local = edit(&base, |d| {
            d.pages.insert(1, page(vec![stroke(10, 5.0, 5.0)]))
        });
        let remote = edit(&base, |d| {
            d.pages.remove(2);
        });
        let (doc, _) = merged(merge_documents_three_way(
            &local,
            &remote,
            &DocumentMergeBase::from_document(&base),
        ));
        assert_eq!(first_stroke_ids(&doc), vec![1, 10, 2]);
        let (swapped, _) = merged(merge_documents_three_way(
            &remote,
            &local,
            &DocumentMergeBase::from_document(&base),
        ));
        assert_eq!(first_stroke_ids(&swapped), vec![1, 10, 2]);
    }

    #[test]
    fn inserted_page_next_to_a_page_edited_elsewhere_keeps_both() {
        let base = three_pages();
        let local = edit(&base, |d| d.pages[1].strokes.push(stroke(10, 90.0, 90.0)));
        let remote = edit(&base, |d| {
            d.pages.insert(1, page(vec![stroke(11, 5.0, 5.0)]))
        });
        let (doc, _) = merged(merge_documents_three_way(
            &local,
            &remote,
            &DocumentMergeBase::from_document(&base),
        ));
        assert_eq!(first_stroke_ids(&doc), vec![1, 11, 2, 3]);
        assert_eq!(doc.resolved_pages()[2].strokes.len(), 2);
    }

    // §8.2-6
    #[test]
    fn revealed_tape_and_moved_tape_merge() {
        let mut base = three_pages();
        base = edit(&base, |d| {
            d.pages[0]
                .study_tapes
                .push(StudyTapeItem::new(1, 10.0, 10.0, 80.0, 20.0));
        });
        let local = edit(&base, |d| d.pages[0].study_tapes[0].revealed = true);
        let remote = edit(&base, |d| d.pages[0].study_tapes[0].x = 50.0);
        let (doc, _) = merged(merge_documents_three_way(
            &local,
            &remote,
            &DocumentMergeBase::from_document(&base),
        ));
        let tape = doc.resolved_pages()[0].study_tapes[0];
        assert!(tape.revealed);
        assert!((tape.x - 50.0).abs() < f32::EPSILON);

        // Both moved the same tape differently: conflict.
        let other = edit(&base, |d| d.pages[0].study_tapes[0].x = 90.0);
        assert_eq!(
            merge_documents_three_way(&other, &remote, &DocumentMergeBase::from_document(&base)),
            MergeDecision::Conflict
        );
    }

    // §8.2-7
    #[test]
    fn reviewed_card_and_edited_card_keep_remote_content_and_local_review() {
        let base = edit(&three_pages(), |d| {
            d.flashcards
                .push(Flashcard::new(1, "front", "back", None, 0));
        });
        let local = edit(&base, |d| {
            d.flashcards[0].schedule = d.flashcards[0].schedule.review(ReviewGrade::Good, 1_000);
        });
        let remote = edit(&base, |d| {
            d.flashcards[0].front = "edited front".to_string()
        });
        let (doc, _) = merged(merge_documents_three_way(
            &local,
            &remote,
            &DocumentMergeBase::from_document(&base),
        ));
        assert_eq!(doc.flashcards.len(), 1);
        assert_eq!(doc.flashcards[0].front, "edited front");
        assert_eq!(doc.flashcards[0].schedule, local.flashcards[0].schedule);
    }

    #[test]
    fn cards_added_on_both_sides_are_all_kept() {
        let base = three_pages();
        let local = edit(&base, |d| {
            d.flashcards.push(Flashcard::new(1, "a", "1", None, 0))
        });
        let remote = edit(&base, |d| {
            d.flashcards.push(Flashcard::new(1, "b", "2", None, 0))
        });
        let (doc, _) = merged(merge_documents_three_way(
            &local,
            &remote,
            &DocumentMergeBase::from_document(&base),
        ));
        assert_eq!(doc.flashcards.len(), 2);
        assert_ne!(doc.flashcards[0].id, doc.flashcards[1].id);
    }

    // §8.2-8
    #[test]
    fn text_box_edits_merge_by_line_and_collide_on_the_same_line() {
        let base = edit(&three_pages(), |d| {
            d.pages[0]
                .texts
                .push(text("alpha\nbeta\ngamma", 100.0, 300.0));
        });
        let set_text = |content: &'static str| {
            edit(&base, move |d| {
                d.pages[0].texts[0] = text(content, 100.0, 300.0)
            })
        };
        let base_fp = DocumentMergeBase::from_document(&base);

        let local = set_text("ALPHA\nbeta\ngamma");
        let remote = set_text("alpha\nbeta\nGAMMA");
        let (doc, kind) = merged(merge_documents_three_way(&local, &remote, &base_fp));
        assert_eq!(kind, MergeKind::ElementLevel);
        let texts = &doc.resolved_pages()[0].texts;
        assert_eq!(texts.len(), 1);
        assert_eq!(texts[0].text, "ALPHA\nbeta\nGAMMA");

        let same_line = set_text("alpha\nBETA one\ngamma");
        let other_same_line = set_text("alpha\nBETA two\ngamma");
        assert_eq!(
            merge_documents_three_way(&same_line, &other_same_line, &base_fp),
            MergeDecision::Conflict
        );
    }

    // §8.2-9
    #[test]
    fn lost_push_acknowledgement_rebases_instead_of_conflicting() {
        let base = three_pages();
        let pushed = edit(&base, |d| d.pages[0].strokes.push(stroke(10, 70.0, 70.0)));
        let mut merge_base = DocumentMergeBase::from_document(&base);
        merge_base.record_pending_push(&pushed, &canonical_document_hash(&pushed));
        // The upload reached the server but its acknowledgement was lost; the user kept drawing.
        let local = edit(&pushed, |d| d.pages[0].strokes.push(stroke(11, 90.0, 90.0)));
        let (doc, kind) = merged(merge_documents_three_way(&local, &pushed, &merge_base));
        assert_eq!(kind, MergeKind::RebasedPendingPush);
        assert_eq!(
            canonical_document_hash(&doc),
            canonical_document_hash(&local)
        );

        assert!(!merge_base.promote_pending_push("other"));
        assert!(merge_base.promote_pending_push(&canonical_document_hash(&pushed)));
        assert_eq!(merge_base, DocumentMergeBase::from_document(&pushed));
    }

    // §8.2-10
    #[test]
    fn damaged_ancestor_is_a_conflict_not_a_silent_merge() {
        let base = three_pages();
        let local = edit(&base, |d| d.pages[0].strokes.push(stroke(10, 70.0, 70.0)));
        let remote = edit(&base, |d| d.pages[0].strokes.push(stroke(11, 90.0, 90.0)));
        let good = DocumentMergeBase::from_document(&base);
        assert!(good.is_consistent());

        let mut bad_hash = good.clone();
        bad_hash.page_hashes[0] = "not-a-hash".to_string();
        let mut bad_shape = good.clone();
        bad_shape.page_elements.pop();
        let mut bad_ids = good;
        bad_ids.page_elements[0].stroke_ids.clear();
        for damaged in [bad_hash, bad_shape, bad_ids] {
            assert!(!damaged.is_consistent());
            assert_eq!(
                merge_documents_three_way(&local, &remote, &damaged),
                MergeDecision::Conflict
            );
        }
    }

    #[test]
    fn identical_documents_fast_forward() {
        let base = three_pages();
        let decision =
            merge_documents_three_way(&base, &base.clone(), &DocumentMergeBase::default());
        assert!(matches!(decision, MergeDecision::FastForward(_)));
    }

    #[test]
    fn without_an_ancestor_additions_on_both_sides_are_kept() {
        let base = three_pages();
        let local = edit(&base, |d| d.pages[0].strokes.push(stroke(10, 70.0, 70.0)));
        let remote = edit(&base, |d| d.pages[0].strokes.push(stroke(11, 90.0, 90.0)));
        let (doc, _) = merged(merge_documents_three_way(
            &local,
            &remote,
            &DocumentMergeBase::default(),
        ));
        assert_eq!(doc.resolved_pages()[0].strokes.len(), 3);
    }

    #[test]
    fn conflict_copy_titles_never_stack_suffixes() {
        assert_eq!(make_conflict_title("Math"), "Math (Conflict Copy)");
        assert_eq!(
            make_conflict_title("Math (Conflict Copy)"),
            "Math (Conflict Copy) 2"
        );
        assert_eq!(
            make_conflict_title("Math (Conflict Copy) 2"),
            "Math (Conflict Copy) 3"
        );
        assert_eq!(
            strip_conflict_copy_suffix("Math (Conflict Copy) (Conflict Copy 4)"),
            "Math"
        );
        assert_eq!(
            strip_conflict_copy_suffix("(Conflict Copy)"),
            "(Conflict Copy)"
        );
        assert_eq!(strip_conflict_copy_suffix("Math (copy)"), "Math (copy)");
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            usize::try_from(self.next() % n.max(1) as u64).unwrap()
        }
    }

    // §8.2-11
    #[test]
    fn group_formed_locally_survives_a_remote_move_of_a_member() {
        let mut base = three_pages();
        base = edit(&base, |d| d.pages[0].strokes.push(stroke(4, 80.0, 80.0)));
        let local = edit(&base, |d| {
            for s in &mut d.pages[0].strokes {
                Arc::make_mut(s).group_id = 1;
            }
        });
        let remote = edit(&base, |d| d.pages[0].strokes[0] = stroke(1, 200.0, 200.0));
        let base_fp = DocumentMergeBase::from_document(&base);
        for (a, b) in [(&local, &remote), (&remote, &local)] {
            let (doc, kind) = merged(merge_documents_three_way(a, b, &base_fp));
            assert_eq!(kind, MergeKind::ElementLevel);
            let p = &doc.resolved_pages()[0];
            assert_eq!(p.strokes.len(), 2);
            let moved = p.strokes.iter().find(|s| s.id.0 == 1).unwrap();
            assert!(
                (moved.smoothed_points[0].x - 200.0).abs() < 1e-9,
                "move kept"
            );
            assert!(p.strokes.iter().all(|s| s.group_id == 1), "group kept");
        }
    }

    #[test]
    fn layer_values_merge_three_way_per_element() {
        assert_eq!(pick_layer((0, 0), (0, 1), (0, 0)), (0, 1));
        assert_eq!(pick_layer((0, 0), (0, 0), (5, 0)), (5, 0));
        assert_eq!(
            pick_layer((0, 1), (0, 0), (0, 1)),
            (0, 0),
            "local ungroup wins"
        );
        assert_eq!(
            pick_layer((0, 0), (0, 2), (0, 3)),
            (0, 2),
            "both changed: local"
        );
    }

    fn stroke_multiset(doc: &Document) -> Vec<Vec<String>> {
        doc.resolved_pages()
            .iter()
            .map(|p| {
                let mut v: Vec<String> = p.strokes.iter().map(|s| stroke_hash(s)).collect();
                v.sort();
                v
            })
            .collect()
    }

    /// One side's random edit: deletes some base strokes and adds new ones on every page.
    fn random_side(base: &Document, rng: &mut Rng, first_id: u64) -> Document {
        edit(base, |d| {
            let mut next = first_id;
            for p in &mut d.pages {
                if !p.strokes.is_empty() && rng.below(3) == 0 {
                    let victim = rng.below(p.strokes.len());
                    p.strokes.remove(victim);
                }
                for _ in 0..rng.below(3) {
                    let (x, y) = (rng.below(700) as f64, rng.below(500) as f64);
                    p.strokes.push(stroke(next, x, y));
                    next += 1;
                }
            }
        })
    }

    #[test]
    fn property_disjoint_stroke_edits_always_merge_without_loss() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for round in 0..150 {
            let mut id = 1;
            let pages: Vec<NotebookPage> = (0..1 + rng.below(4))
                .map(|_| {
                    let strokes = (0..1 + rng.below(4))
                        .map(|_| {
                            id += 1;
                            stroke(id, rng.below(700) as f64, rng.below(500) as f64)
                        })
                        .collect();
                    page(strokes)
                })
                .collect();
            let base = doc_with_pages(pages);
            // Both sides allocate ids from the same counter, like two real devices.
            let local = random_side(&base, &mut rng, base.next_stroke_id);
            let remote = random_side(&base, &mut rng, base.next_stroke_id);
            let base_fp = DocumentMergeBase::from_document(&base);

            let decision = merge_documents_three_way(&local, &remote, &base_fp);
            let doc = match decision {
                MergeDecision::Merged { doc, .. } | MergeDecision::FastForward(doc) => doc,
                MergeDecision::Conflict => panic!("round {round}: unexpected conflict"),
            };

            // Expected per page: base minus anything either side deleted, plus both sides' additions.
            let (b, l, r) = (
                stroke_multiset(&base),
                stroke_multiset(&local),
                stroke_multiset(&remote),
            );
            let got = stroke_multiset(&doc);
            for p in 0..b.len() {
                let count = |v: &[String], h: &str| v.iter().filter(|x| *x == h).count();
                let mut expected = Vec::new();
                let all: HashSet<&String> = b[p].iter().chain(&l[p]).chain(&r[p]).collect();
                for h in all {
                    let (bc, lc, rc) = (count(&b[p], h), count(&l[p], h), count(&r[p], h));
                    let n =
                        bc.min(lc).min(rc) + lc.saturating_sub(bc.max(rc)) + rc.saturating_sub(bc);
                    for _ in 0..n {
                        expected.push(h.clone());
                    }
                }
                expected.sort();
                assert_eq!(got[p], expected, "round {round} page {p}");
            }
            let ids: Vec<u64> = doc
                .resolved_pages()
                .iter()
                .flat_map(|p| p.strokes.iter().map(|s| s.id.0).collect::<Vec<_>>())
                .collect();
            let unique: HashSet<u64> = ids.iter().copied().collect();
            assert_eq!(
                unique.len(),
                ids.len(),
                "round {round}: duplicate stroke ids"
            );

            // Merging the other way round yields the same content.
            let swapped = match merge_documents_three_way(&remote, &local, &base_fp) {
                MergeDecision::Merged { doc, .. } | MergeDecision::FastForward(doc) => doc,
                MergeDecision::Conflict => panic!("round {round}: swapped conflict"),
            };
            assert_eq!(
                stroke_multiset(&swapped),
                got,
                "round {round}: not symmetric"
            );
        }
    }
}
