//! Bounded GPU texture cache and background rendering helpers for PDF page backdrops.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Condvar, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use drawcraft_color::PdfFilter;
use drawcraft_doc::{
    CustomPaperTemplate, CustomTemplateKind, Document, EmbeddedImageTemplate, EmbeddedPdf,
    NotebookPage, PdfPageBackdrop,
};
use drawcraft_engine::Session;
use egui::{Color32, CornerRadius, Margin, Mesh, Rect, Sense, Shape, Stroke, Vec2, pos2};

use crate::icons::{Icon, paint_icon};
use crate::theme::Tokens;

const MAX_CANVAS_TEXTURES: usize = 16;
const MAX_THUMB_TEXTURES: usize = 96;
const MAX_FAILED_KEYS: usize = 512;
#[cfg(not(target_arch = "wasm32"))]
const MAX_PENDING_CANVAS_JOBS: usize = 8;
#[cfg(not(target_arch = "wasm32"))]
const MAX_PENDING_THUMB_JOBS: usize = 32;
#[cfg(not(target_arch = "wasm32"))]
const PDF_SESSION_IDLE_KEEPALIVE: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PdfTexKey {
    kind: u32,
    fingerprint: u64,
    byte_len: usize,
    page_index: usize,
    max_dim: u32,
}

#[derive(Clone)]
struct PdfTexEntry {
    handle: egui::TextureHandle,
    last_tick: u64,
}

#[derive(Clone, Default)]
struct PdfTexCache {
    entries: HashMap<PdfTexKey, PdfTexEntry>,
    failed: HashSet<PdfTexKey>,
    tick: u64,
}

fn fnv1a_extend(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn pdf_bytes_fingerprint(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64;
    hash = fnv1a_extend(hash, &bytes.len().to_le_bytes());
    let head = &bytes[..bytes.len().min(128)];
    hash = fnv1a_extend(hash, head);
    if bytes.len() > 256 {
        let mid_start = bytes.len() / 2 - 64;
        hash = fnv1a_extend(hash, &bytes[mid_start..mid_start + 128]);
    }
    if bytes.len() > 128 {
        let tail_start = bytes.len() - 128;
        hash = fnv1a_extend(hash, &bytes[tail_start..]);
    }
    hash
}

/// Texture kind for a PDF page rendered normally.
const KIND_PDF: u32 = 0;
/// Texture kinds with this bit set are pages shown with a filter or an adjustment; see
/// [`look_kind`]. Kind `1` is the custom image backdrop and sits below it.
const KIND_LOOK_FLAG: u32 = 1 << 31;

/// How PDF pages are shown: reading filter, its strength, and page contrast and brightness.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PageLook {
    pub(crate) filter: PdfFilter,
    pub(crate) strength: f32,
    pub(crate) contrast: f32,
    pub(crate) brightness: f32,
}

impl PageLook {
    /// Pages exactly as they are in the file.
    pub(crate) const PLAIN: Self = Self {
        filter: PdfFilter::None,
        strength: drawcraft_color::DEFAULT_PDF_FILTER_STRENGTH,
        contrast: 1.0,
        brightness: 1.0,
    };

    fn sanitized(self) -> Self {
        Self {
            filter: self.filter,
            strength: drawcraft_color::sanitize_filter_strength(self.strength),
            contrast: drawcraft_color::sanitize_page_adjust(self.contrast),
            brightness: drawcraft_color::sanitize_page_adjust(self.brightness),
        }
    }

    /// Applies the look to a rendered page, filter first, then contrast, then brightness.
    fn apply_buffer(self, rgba: &mut [u8]) {
        let look = self.sanitized();
        look.filter.apply_buffer(rgba, look.strength);
        drawcraft_color::adjust_buffer(rgba, look.contrast, look.brightness);
    }

    /// Like [`Self::apply_buffer`], but the pictures on the page keep their own colors.
    /// `pictures` are `[x, y, width, height]` fractions of the page.
    fn apply_around(self, rgba: &mut [u8], width: u32, height: u32, pictures: &[[f32; 4]]) {
        let row = width as usize * 4;
        if pictures.is_empty() || rgba.len() != row * height as usize {
            self.apply_buffer(rgba);
            return;
        }
        let pixel =
            |fraction: f32, side: u32| (fraction.clamp(0.0, 1.0) * side as f32).round() as usize;
        let mut kept: Vec<(std::ops::Range<usize>, Vec<u8>)> = Vec::new();
        for [x, y, w, h] in pictures {
            let (x0, x1) = (pixel(*x, width), pixel(x + w, width));
            for line in pixel(*y, height)..pixel(y + h, height) {
                let span = line * row + x0 * 4..line * row + x1 * 4;
                if let Some(pixels) = rgba.get(span.clone()) {
                    kept.push((span, pixels.to_vec()));
                }
            }
        }
        self.apply_buffer(rgba);
        for (span, pixels) in kept {
            if let Some(target) = rgba.get_mut(span) {
                target.copy_from_slice(&pixels);
            }
        }
    }

    /// Color a blank white sheet gets under this look.
    fn sheet_color(self) -> egui::Color32 {
        let mut px = [255_u8, 255, 255, 255];
        self.apply_buffer(&mut px);
        egui::Color32::from_rgb(px[0], px[1], px[2])
    }
}

/// Texture kind of a page shown with `look`. Every part of the look is part of the kind, so
/// changing any of them makes the pages render again instead of reusing old ones.
fn look_kind(look: PageLook) -> u32 {
    let look = look.sanitized();
    let pct = (look.strength * 100.0).round() as u32;
    let contrast = (look.contrast * 100.0).round() as u32;
    let brightness = (look.brightness * 100.0).round() as u32;
    let code: u32 = match look.filter {
        PdfFilter::None => 0,
        _ if pct == 0 => 0,
        PdfFilter::Dark => 1,
        PdfFilter::Oled => 2,
        PdfFilter::Sepia => 3,
    };
    if code == 0 && contrast == 100 && brightness == 100 {
        return KIND_PDF;
    }
    KIND_LOOK_FLAG | pct.min(100) | (code << 7) | (contrast << 9) | (brightness << 18)
}

/// Reverse of [`look_kind`]; `None` for a page shown as it is.
fn decode_look_kind(kind: u32) -> Option<PageLook> {
    if kind & KIND_LOOK_FLAG == 0 {
        return None;
    }
    let filter = match (kind >> 7) & 0b11 {
        1 => PdfFilter::Dark,
        2 => PdfFilter::Oled,
        3 => PdfFilter::Sepia,
        _ => PdfFilter::None,
    };
    Some(PageLook {
        filter,
        strength: (kind & 0x7F) as f32 / 100.0,
        contrast: ((kind >> 9) & 0x1FF) as f32 / 100.0,
        brightness: ((kind >> 18) & 0x1FF) as f32 / 100.0,
    })
}

/// Records how PDF pages are shown (set once per frame from the preferences).
pub(crate) fn set_pdf_look(ctx: &egui::Context, look: PageLook) {
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::unique("drawcraft_pdf_look"), look.sanitized());
    });
}

fn pdf_look(ctx: &egui::Context) -> PageLook {
    ctx.data(|d| d.get_temp::<PageLook>(egui::Id::unique("drawcraft_pdf_look")))
        .unwrap_or(PageLook::PLAIN)
}
thread_local! {
    /// Filter whose page the canvas is drawing ink on; `None` for pages that are not PDF-backed.
    static INK_FILTER: std::cell::Cell<PdfFilter> = const { std::cell::Cell::new(PdfFilter::None) };
}

/// Records which filter tints the page the canvas draws ink on (call once per frame, before ink
/// is built). Pass [`PdfFilter::None`] for a page that is not backed by a PDF.
pub(crate) fn set_ink_filter(filter: PdfFilter) {
    INK_FILTER.with(|cell| cell.set(filter));
}

/// Sets the ink filter while one thumbnail is built and restores the previous one afterwards.
pub(crate) struct InkFilterScope(PdfFilter);

impl InkFilterScope {
    /// The filter in force while this scope lives.
    pub(crate) fn filter(&self) -> PdfFilter {
        ink_filter()
    }

    /// The filter that applies to a page: only pages backed by a PDF are tinted.
    pub(crate) fn for_page(ctx: &egui::Context, page_has_pdf: bool) -> Self {
        let previous = ink_filter();
        set_ink_filter(if page_has_pdf {
            pdf_look(ctx).filter
        } else {
            PdfFilter::None
        });
        Self(previous)
    }
}

impl Drop for InkFilterScope {
    fn drop(&mut self) {
        set_ink_filter(self.0);
    }
}

/// The filter set by [`set_ink_filter`].
pub(crate) fn ink_filter() -> PdfFilter {
    INK_FILTER.with(std::cell::Cell::get)
}

/// Ink resolution for the canvas: the usual paper adaption, then the readable-on-filtered-page
/// mapping. The stored color is never changed.
pub(crate) trait DisplayInk {
    fn display_ink_color(
        self,
        theme: drawcraft_doc::UiTheme,
        auto_contrast: bool,
        color: drawcraft_color::Color,
        is_highlighter: bool,
    ) -> drawcraft_color::Color;
}

impl DisplayInk for drawcraft_doc::PaperColor {
    fn display_ink_color(
        self,
        theme: drawcraft_doc::UiTheme,
        auto_contrast: bool,
        color: drawcraft_color::Color,
        is_highlighter: bool,
    ) -> drawcraft_color::Color {
        let base = self.resolve_ink_color(theme, auto_contrast, color, is_highlighter);
        match ink_filter() {
            PdfFilter::None => base,
            filter => filter.ink_on_page(base),
        }
    }
}

/// Color a blank page sheet has under the current look; the sheet shows while a page renders.
pub(crate) fn pdf_sheet_color(ctx: &egui::Context) -> egui::Color32 {
    pdf_look(ctx).sheet_color()
}

fn cache_id_for_backdrop(is_thumb: bool) -> egui::Id {
    egui::Id::unique(("drawcraft_pdf_tex_cache", is_thumb))
}

/// Pictures of the page that the look of this texture must leave alone.
fn pictures_to_keep(key: PdfTexKey, bytes: &Arc<Vec<u8>>, page_index: usize) -> Vec<[f32; 4]> {
    let tinted = decode_look_kind(key.kind).is_some_and(|look| look.filter != PdfFilter::None);
    if !tinted {
        return Vec::new();
    }
    drawcraft_engine::pdf_picture_rects(Arc::clone(bytes), page_index).unwrap_or_default()
}

fn insert_rendered_texture(
    ctx: &egui::Context,
    key: PdfTexKey,
    rgba: Option<drawcraft_engine::RenderedPdfPage>,
    pictures: &[[f32; 4]],
) {
    let is_thumb = key.max_dim <= 300;
    let cache_id = cache_id_for_backdrop(is_thumb);
    let cap = if is_thumb {
        MAX_THUMB_TEXTURES
    } else {
        MAX_CANVAS_TEXTURES
    };

    let Some(mut rendered) = rgba else {
        ctx.data_mut(|d| {
            let cache = d.get_temp_mut_or_default::<PdfTexCache>(cache_id);
            if cache.failed.len() >= MAX_FAILED_KEYS {
                cache.failed.clear();
            }
            cache.failed.insert(key);
        });
        return;
    };

    if let Some(look) = decode_look_kind(key.kind) {
        look.apply_around(
            &mut rendered.rgba,
            rendered.width,
            rendered.height,
            pictures,
        );
    }
    let color_image = egui::ColorImage::from_rgba_unmultiplied(
        [rendered.width as usize, rendered.height as usize],
        &rendered.rgba,
    );
    let handle = ctx.load_texture(
        format!(
            "drawcraft_pdf_{:016x}_{}_{}_{}",
            key.fingerprint, key.page_index, key.max_dim, key.kind
        ),
        color_image,
        egui::TextureOptions::LINEAR,
    );

    ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_default::<PdfTexCache>(cache_id);
        cache.tick = cache.tick.saturating_add(1);
        let now = cache.tick;
        while cache.entries.len() >= cap {
            let Some(oldest) = cache
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_tick)
                .map(|(k, _)| *k)
            else {
                break;
            };
            cache.entries.remove(&oldest);
        }
        cache.entries.insert(
            key,
            PdfTexEntry {
                handle,
                last_tick: now,
            },
        );
    });
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct PdfDocIdentity {
    fingerprint: u64,
    byte_len: usize,
}

#[cfg(not(target_arch = "wasm32"))]
struct PendingRenderJob {
    key: PdfTexKey,
    bytes: Arc<Vec<u8>>,
    page_index: usize,
    max_dim: u32,
    ctx: egui::Context,
    seq: u64,
}

#[cfg(not(target_arch = "wasm32"))]
struct CompletedRender {
    key: PdfTexKey,
    rgba: Option<drawcraft_engine::RenderedPdfPage>,
    pictures: Vec<[f32; 4]>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
struct RenderQueueState {
    pending_canvas: Vec<PendingRenderJob>,
    pending_thumbs: Vec<PendingRenderJob>,
    in_flight: Option<PdfTexKey>,
    completed: Vec<CompletedRender>,
    next_seq: u64,
    shutdown: bool,
}

#[cfg(not(target_arch = "wasm32"))]
struct RenderShared {
    state: Mutex<RenderQueueState>,
    condvar: Condvar,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct PdfRenderCoordinator {
    inner: Arc<PdfRenderCoordinatorInner>,
}

#[cfg(not(target_arch = "wasm32"))]
struct PdfRenderCoordinatorInner {
    shared: Arc<RenderShared>,
    handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PdfRenderCoordinatorInner {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.state.lock() {
            guard.shutdown = true;
            guard.pending_canvas.clear();
            guard.pending_thumbs.clear();
        }
        self.shared.condvar.notify_all();
        if let Ok(mut h) = self.handle.lock()
            && let Some(join) = h.take()
        {
            let _ = join.join();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl PdfRenderCoordinator {
    fn new() -> Self {
        let shared = Arc::new(RenderShared {
            state: Mutex::new(RenderQueueState::default()),
            condvar: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let handle = std::thread::Builder::new()
            .name("drawcraft-pdf-render".to_string())
            .spawn(move || run_pdf_render_worker(worker_shared))
            .ok();
        Self {
            inner: Arc::new(PdfRenderCoordinatorInner {
                shared,
                handle: Mutex::new(handle),
            }),
        }
    }

    fn enqueue(
        &self,
        key: PdfTexKey,
        bytes: Arc<Vec<u8>>,
        page_index: usize,
        max_dim: u32,
        ctx: &egui::Context,
    ) {
        let Ok(mut state) = self.inner.shared.state.lock() else {
            return;
        };
        if state.shutdown
            || state.in_flight == Some(key)
            || state.completed.iter().any(|c| c.key == key)
        {
            return;
        }
        state.next_seq = state.next_seq.saturating_add(1);
        let seq = state.next_seq;
        let is_thumb = max_dim <= 300;
        let (queue, cap) = if is_thumb {
            (&mut state.pending_thumbs, MAX_PENDING_THUMB_JOBS)
        } else {
            (&mut state.pending_canvas, MAX_PENDING_CANVAS_JOBS)
        };
        if let Some(existing) = queue.iter_mut().find(|job| job.key == key) {
            existing.seq = seq;
            return;
        }
        if queue.len() >= cap
            && let Some((oldest_idx, _)) = queue.iter().enumerate().min_by_key(|(_, j)| j.seq)
        {
            queue.swap_remove(oldest_idx);
        }
        queue.push(PendingRenderJob {
            key,
            bytes,
            page_index,
            max_dim,
            ctx: ctx.clone(),
            seq,
        });
        self.inner.shared.condvar.notify_one();
    }

    fn drain_completed(&self) -> Vec<CompletedRender> {
        let Ok(mut state) = self.inner.shared.state.lock() else {
            return Vec::new();
        };
        if state.completed.is_empty() {
            return Vec::new();
        }
        std::mem::take(&mut state.completed)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn pop_highest_seq(
    queue: &mut Vec<PendingRenderJob>,
    doc_filter: Option<PdfDocIdentity>,
) -> Option<PendingRenderJob> {
    let idx = queue
        .iter()
        .enumerate()
        .filter(|(_, job)| {
            doc_filter.is_none_or(|id| {
                job.key.fingerprint == id.fingerprint && job.key.byte_len == id.byte_len
            })
        })
        .max_by_key(|(_, job)| job.seq)
        .map(|(i, _)| i)?;
    Some(queue.swap_remove(idx))
}

#[cfg(not(target_arch = "wasm32"))]
fn pop_next_render_job(
    state: &mut RenderQueueState,
    preferred: Option<PdfDocIdentity>,
) -> Option<PendingRenderJob> {
    if let Some(id) = preferred
        && let Some(job) = pop_highest_seq(&mut state.pending_canvas, Some(id))
    {
        return Some(job);
    }
    if let Some(job) = pop_highest_seq(&mut state.pending_canvas, None) {
        return Some(job);
    }
    if let Some(id) = preferred
        && let Some(job) = pop_highest_seq(&mut state.pending_thumbs, Some(id))
    {
        return Some(job);
    }
    pop_highest_seq(&mut state.pending_thumbs, None)
}

#[cfg(not(target_arch = "wasm32"))]
fn take_session_followup_job(
    shared: &RenderShared,
    doc_id: PdfDocIdentity,
) -> Option<PendingRenderJob> {
    let Ok(mut state) = shared.state.lock() else {
        return None;
    };
    state.in_flight = None;
    let deadline = std::time::Instant::now() + PDF_SESSION_IDLE_KEEPALIVE;
    loop {
        if state.shutdown {
            return None;
        }
        if let Some(job) = pop_highest_seq(&mut state.pending_canvas, Some(doc_id)) {
            state.in_flight = Some(job.key);
            return Some(job);
        }
        if !state.pending_canvas.is_empty() {
            // Yield current PDF session immediately when another PDF's canvas page is waiting.
            return None;
        }
        if let Some(job) = pop_highest_seq(&mut state.pending_thumbs, Some(doc_id)) {
            state.in_flight = Some(job.key);
            return Some(job);
        }
        if !state.pending_thumbs.is_empty() {
            return None;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return None;
        }
        let Ok((next_state, wait_res)) = shared.condvar.wait_timeout(state, deadline - now) else {
            return None;
        };
        state = next_state;
        if wait_res.timed_out()
            && state.pending_canvas.is_empty()
            && state.pending_thumbs.is_empty()
        {
            return None;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn record_completed_job(
    shared: &RenderShared,
    key: PdfTexKey,
    ctx: &egui::Context,
    rgba: Option<drawcraft_engine::RenderedPdfPage>,
    pictures: Vec<[f32; 4]>,
) {
    if let Ok(mut state) = shared.state.lock() {
        state.in_flight = None;
        state.completed.push(CompletedRender {
            key,
            rgba,
            pictures,
        });
    }
    ctx.request_repaint();
}

#[cfg(not(target_arch = "wasm32"))]
fn run_pdf_render_worker(shared: Arc<RenderShared>) {
    loop {
        let first_job = {
            let Ok(mut state) = shared.state.lock() else {
                return;
            };
            while !state.shutdown
                && state.pending_canvas.is_empty()
                && state.pending_thumbs.is_empty()
            {
                let Ok(next) = shared.condvar.wait(state) else {
                    return;
                };
                state = next;
            }
            if state.shutdown {
                return;
            }
            let Some(job) = pop_next_render_job(&mut state, None) else {
                continue;
            };
            state.in_flight = Some(job.key);
            job
        };

        let doc_id = PdfDocIdentity {
            fingerprint: first_job.key.fingerprint,
            byte_len: first_job.key.byte_len,
        };
        let first_key = first_job.key;
        let first_ctx = first_job.ctx.clone();
        let open_res = Session::with_pdf_renderer(Arc::clone(&first_job.bytes), |renderer| {
            let mut job = Some(first_job);
            while let Some(current) = job {
                let rgba = renderer
                    .render_page_rgba(current.page_index, current.max_dim, current.max_dim)
                    .ok();
                let pictures = pictures_to_keep(current.key, &current.bytes, current.page_index);
                record_completed_job(&shared, current.key, &current.ctx, rgba, pictures);
                job = take_session_followup_job(&shared, doc_id);
            }
        });
        if open_res.is_err() {
            record_completed_job(&shared, first_key, &first_ctx, None, Vec::new());
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn pdf_coordinator(ctx: &egui::Context) -> PdfRenderCoordinator {
    let id = egui::Id::unique("drawcraft_pdf_render_coordinator");
    ctx.data_mut(|d| {
        if let Some(existing) = d.get_temp::<PdfRenderCoordinator>(id) {
            existing
        } else {
            let created = PdfRenderCoordinator::new();
            d.insert_temp(id, created.clone());
            created
        }
    })
}

/// Uploads completed background PDF renders into the texture cache for `ctx`.
pub(crate) fn pump_completed_renders(ctx: &egui::Context) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let coord = pdf_coordinator(ctx);
        for done in coord.drain_completed() {
            insert_rendered_texture(ctx, done.key, done.rgba, &done.pictures);
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = ctx;
    }
}

fn lookup_cached_texture(
    ctx: &egui::Context,
    key: PdfTexKey,
    is_thumb: bool,
) -> Option<egui::TextureId> {
    let cache_id = cache_id_for_backdrop(is_thumb);
    ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_default::<PdfTexCache>(cache_id);
        cache.tick = cache.tick.saturating_add(1);
        let now = cache.tick;
        cache.entries.get_mut(&key).map(|entry| {
            entry.last_tick = now;
            entry.handle.id()
        })
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn lookup_fallback_canvas_texture(
    ctx: &egui::Context,
    fingerprint: u64,
    byte_len: usize,
    page_index: usize,
    kind: u32,
) -> Option<egui::TextureId> {
    for is_thumb in [false, true] {
        let cache_id = cache_id_for_backdrop(is_thumb);
        let found = ctx.data_mut(|d| {
            let cache = d.get_temp_mut_or_default::<PdfTexCache>(cache_id);
            cache
                .entries
                .iter()
                .filter(|(k, _)| {
                    k.kind == kind
                        && k.fingerprint == fingerprint
                        && k.byte_len == byte_len
                        && k.page_index == page_index
                })
                .max_by_key(|(k, _)| k.max_dim)
                .map(|(_, entry)| entry.handle.id())
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

fn is_failed_key(ctx: &egui::Context, key: PdfTexKey, is_thumb: bool) -> bool {
    let cache_id = cache_id_for_backdrop(is_thumb);
    ctx.data(|d| {
        d.get_temp::<PdfTexCache>(cache_id)
            .is_some_and(|cache| cache.failed.contains(&key))
    })
}

fn resolve_backdrop_texture(
    ctx: &egui::Context,
    pdf: &EmbeddedPdf,
    page_index: usize,
    max_dim: u32,
) -> Option<egui::TextureId> {
    pump_completed_renders(ctx);
    let fp = pdf_bytes_fingerprint(&pdf.bytes);
    let kind = look_kind(pdf_look(ctx));
    let key = PdfTexKey {
        kind,
        fingerprint: fp,
        byte_len: pdf.bytes.len(),
        page_index,
        max_dim,
    };
    let is_thumb = max_dim <= 300;
    if let Some(hit) = lookup_cached_texture(ctx, key, is_thumb) {
        return Some(hit);
    }
    if is_failed_key(ctx, key, is_thumb) {
        return None;
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let coord = pdf_coordinator(ctx);
        coord.enqueue(key, Arc::clone(&pdf.bytes), page_index, max_dim, ctx);
        if !is_thumb {
            return lookup_fallback_canvas_texture(ctx, fp, pdf.bytes.len(), page_index, kind);
        }
        None
    }

    #[cfg(target_arch = "wasm32")]
    {
        let rendered =
            Session::render_pdf_page_rgba(Arc::clone(&pdf.bytes), page_index, max_dim, max_dim)
                .ok();
        let pictures = pictures_to_keep(key, &pdf.bytes, page_index);
        insert_rendered_texture(ctx, key, rendered, &pictures);
        lookup_cached_texture(ctx, key, is_thumb)
    }
}

fn resolve_custom_image_texture(
    ctx: &egui::Context,
    tpl: &EmbeddedImageTemplate,
) -> Option<egui::TextureId> {
    if tpl.png_bytes.is_empty() {
        return None;
    }
    let fp = pdf_bytes_fingerprint(&tpl.png_bytes);
    let key = PdfTexKey {
        kind: 1,
        fingerprint: fp,
        byte_len: tpl.png_bytes.len(),
        page_index: 0,
        max_dim: 0,
    };
    let cache_id = egui::Id::unique("drawcraft_custom_tpl_tex_cache");
    if let Some(hit) = ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_default::<PdfTexCache>(cache_id);
        cache.tick = cache.tick.saturating_add(1);
        let now = cache.tick;
        cache.entries.get_mut(&key).map(|entry| {
            entry.last_tick = now;
            entry.handle.id()
        })
    }) {
        return Some(hit);
    }

    let decoded = image::load_from_memory(&tpl.png_bytes).ok()?;
    let rgba = decoded.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let color_image = egui::ColorImage::from_rgba_unmultiplied([w, h], rgba.as_raw());
    let handle = ctx.load_texture(
        format!("drawcraft_custom_tpl_{fp:016x}"),
        color_image,
        egui::TextureOptions::LINEAR,
    );
    let tex_id = handle.id();
    ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_default::<PdfTexCache>(cache_id);
        cache.tick = cache.tick.saturating_add(1);
        let now = cache.tick;
        while cache.entries.len() >= 32 {
            let Some(oldest) = cache
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_tick)
                .map(|(k, _)| *k)
            else {
                break;
            };
            cache.entries.remove(&oldest);
        }
        cache.entries.insert(
            key,
            PdfTexEntry {
                handle,
                last_tick: now,
            },
        );
    });
    Some(tex_id)
}

fn paint_rotated_texture(p: &egui::Painter, rect: Rect, tex_id: egui::TextureId, rotation: u8) {
    let uvs = match rotation % 4 {
        1 => [
            pos2(0.0, 1.0),
            pos2(0.0, 0.0),
            pos2(1.0, 0.0),
            pos2(1.0, 1.0),
        ],
        2 => [
            pos2(1.0, 1.0),
            pos2(0.0, 1.0),
            pos2(0.0, 0.0),
            pos2(1.0, 0.0),
        ],
        3 => [
            pos2(1.0, 0.0),
            pos2(1.0, 1.0),
            pos2(0.0, 1.0),
            pos2(0.0, 0.0),
        ],
        _ => [
            pos2(0.0, 0.0),
            pos2(1.0, 0.0),
            pos2(1.0, 1.0),
            pos2(0.0, 1.0),
        ],
    };
    let corners = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ];
    let mut mesh = Mesh::with_texture(tex_id);
    for (pos, uv) in corners.into_iter().zip(uvs) {
        mesh.vertices.push(egui::epaint::Vertex {
            pos,
            uv,
            color: Color32::WHITE,
        });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    p.with_clip_rect(rect).add(Shape::mesh(mesh));
}

/// Chooses one of three quantized resolution tiers (`900`, `1500`, `2400`) from zoomed canvas dimensions.
#[must_use]
pub(crate) fn canvas_pdf_tier_dim(ctx: &egui::Context, page_rect: Rect) -> u32 {
    let display_max = page_rect.width().max(page_rect.height()).max(64.0) * ctx.pixels_per_point();
    if display_max <= 900.0 {
        900
    } else if display_max <= 1500.0 {
        1500
    } else {
        2400
    }
}

fn paint_backdrop(
    ctx: &egui::Context,
    p: &egui::Painter,
    rect: Rect,
    pdfs: &[EmbeddedPdf],
    backdrop: Option<PdfPageBackdrop>,
    rotation: u8,
    max_dim: u32,
) -> bool {
    let Some(backdrop) = backdrop else {
        return false;
    };
    let Some(pdf) = pdfs.get(backdrop.pdf_index) else {
        return false;
    };
    let Some(tex_id) = resolve_backdrop_texture(ctx, pdf, backdrop.page_index, max_dim) else {
        return false;
    };
    paint_rotated_texture(p, rect, tex_id, rotation);
    true
}

/// Paints the active document's PDF or custom image backdrop texture into `rect` with
/// an extra clockwise `quarter_turns` offset (used by modal previews).
pub(crate) fn paint_doc_pdf_backdrop_with_rotation(
    ctx: &egui::Context,
    p: &egui::Painter,
    rect: Rect,
    doc: &Document,
    max_dim: u32,
    extra_quarter_turns: u8,
) -> bool {
    let rotation = doc.backdrop_rotation.wrapping_add(extra_quarter_turns) % 4;
    if paint_backdrop(
        ctx,
        p,
        rect,
        &doc.pdf_documents,
        doc.pdf_backdrop,
        rotation,
        max_dim,
    ) {
        return true;
    }
    if let Some(img_idx) = doc.custom_image_backdrop
        && let Some(tpl) = doc.image_templates.get(img_idx)
        && let Some(tex_id) = resolve_custom_image_texture(ctx, tpl)
    {
        paint_rotated_texture(p, rect, tex_id, rotation);
        return true;
    }
    false
}

/// Paints a saved [`CustomPaperTemplate`] preview into `rect` rotated by `rotation` quarter turns.
pub(crate) fn paint_custom_template_preview_rotated(
    ctx: &egui::Context,
    p: &egui::Painter,
    rect: Rect,
    tpl: &CustomPaperTemplate,
    max_dim: u32,
    rotation: u8,
) -> bool {
    let rot = rotation % 4;
    match tpl.kind {
        CustomTemplateKind::Image => {
            let tpl_img = EmbeddedImageTemplate {
                name: tpl.name.clone(),
                png_bytes: Arc::clone(&tpl.bytes),
            };
            if let Some(tex_id) = resolve_custom_image_texture(ctx, &tpl_img) {
                paint_rotated_texture(p, rect, tex_id, rot);
                return true;
            }
            false
        }
        CustomTemplateKind::Pdf => {
            let pdf = EmbeddedPdf {
                name: tpl.name.clone(),
                bytes: Arc::clone(&tpl.bytes),
            };
            if let Some(tex_id) = resolve_backdrop_texture(ctx, &pdf, tpl.pdf_page_index, max_dim) {
                paint_rotated_texture(p, rect, tex_id, rot);
                return true;
            }
            false
        }
    }
}

/// Paints the active document's PDF or custom image backdrop texture into `rect` when present.
pub(crate) fn paint_doc_pdf_backdrop_if_present(
    ctx: &egui::Context,
    p: &egui::Painter,
    rect: Rect,
    doc: &Document,
    max_dim: u32,
) -> bool {
    paint_doc_pdf_backdrop_with_rotation(ctx, p, rect, doc, max_dim, 0)
}

/// Paints a specific `NotebookPage`'s PDF or custom image backdrop texture into `rect` when present.
pub(crate) fn paint_page_pdf_backdrop_if_present(
    ctx: &egui::Context,
    p: &egui::Painter,
    rect: Rect,
    doc: &Document,
    page: &NotebookPage,
    max_dim: u32,
) -> bool {
    if paint_backdrop(
        ctx,
        p,
        rect,
        &doc.pdf_documents,
        page.pdf_backdrop,
        page.backdrop_rotation,
        max_dim,
    ) {
        return true;
    }
    if let Some(img_idx) = page.custom_image_backdrop
        && let Some(tpl) = doc.image_templates.get(img_idx)
        && let Some(tex_id) = resolve_custom_image_texture(ctx, tpl)
    {
        paint_rotated_texture(p, rect, tex_id, page.backdrop_rotation);
        return true;
    }
    false
}

/// Renders a dismissible floating canvas error banner; returns `true` when dismissed.
pub(crate) fn render_floating_error_banner(
    ctx: &egui::Context,
    avail: Rect,
    id_salt: &str,
    message: &str,
    t: &Tokens,
) -> bool {
    let mut dismiss = false;
    let max_w = (avail.width() - 32.0).clamp(180.0, 520.0);
    egui::Area::new(egui::Id::unique(id_salt))
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::CENTER_TOP)
        .fixed_pos(pos2(avail.center().x, avail.top() + 12.0))
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(t.danger_bg)
                .stroke(Stroke::new(1.0, t.danger_border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_max_width(max_w);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let (icon_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        paint_icon(ui.painter(), icon_rect, Icon::AlertCircle, t.danger_fg);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(message).size(12.0).color(t.danger_fg),
                            )
                            .wrap(),
                        );
                        let (close_rect, close_resp) =
                            ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
                        if close_resp.hovered() {
                            ui.painter().rect_filled(
                                close_rect,
                                CornerRadius::same(4),
                                t.danger_border.gamma_multiply(0.35),
                            );
                        }
                        paint_icon(
                            ui.painter(),
                            close_rect.shrink(3.0),
                            Icon::Close,
                            t.danger_fg,
                        );
                        if close_resp.on_hover_text("Dismiss error").clicked() {
                            dismiss = true;
                        }
                    });
                });
        });
    dismiss
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_keep_their_colors_under_a_reading_filter() {
        let dark = look(PdfFilter::Dark, 1.0, 1.0, 1.0);
        // A white 4x4 page with a picture in the lower right quarter.
        let mut page = vec![255_u8; 4 * 4 * 4];
        dark.apply_around(&mut page, 4, 4, &[[0.5, 0.5, 0.5, 0.5]]);
        let pixel = |x: usize, y: usize| page[(y * 4 + x) * 4];
        assert!(pixel(0, 0) < 128, "the page is darkened");
        assert_eq!(pixel(3, 3), 255, "the picture is not");
        assert_eq!(pixel(2, 2), 255);
        assert!(pixel(1, 3) < 128);
    }

    fn look(filter: PdfFilter, strength: f32, contrast: f32, brightness: f32) -> PageLook {
        PageLook {
            filter,
            strength,
            contrast,
            brightness,
        }
    }

    #[test]
    fn every_look_has_its_own_texture_kind_that_decodes_back() {
        assert_eq!(look_kind(PageLook::PLAIN), KIND_PDF);
        assert_eq!(look_kind(look(PdfFilter::None, 0.3, 1.0, 1.0)), KIND_PDF);
        assert_eq!(
            look_kind(look(PdfFilter::Dark, 0.0, 1.0, 1.0)),
            KIND_PDF,
            "zero strength shows the page as it is"
        );
        let mut seen = std::collections::HashSet::new();
        for filter in [PdfFilter::Dark, PdfFilter::Oled, PdfFilter::Sepia] {
            for pct in 1..=100_u16 {
                let strength = f32::from(pct) / 100.0;
                let kind = look_kind(look(filter, strength, 1.0, 1.0));
                assert!(kind & KIND_LOOK_FLAG != 0);
                assert!(seen.insert(kind), "{filter:?} {pct}% repeats a kind");
                let back = decode_look_kind(kind).expect("decodes");
                assert_eq!(back.filter, filter);
                assert!((back.strength - strength).abs() < 0.006);
                assert!((back.contrast - 1.0).abs() < 0.006);
                assert!((back.brightness - 1.0).abs() < 0.006);
            }
        }
    }

    #[test]
    fn contrast_and_brightness_alone_have_their_own_kinds_and_hostile_kinds_are_safe() {
        let mut adjust = std::collections::HashSet::new();
        for c in 50..=200_u16 {
            for b in [50_u16, 100, 137, 200] {
                let kind = look_kind(look(
                    PdfFilter::None,
                    1.0,
                    f32::from(c) / 100.0,
                    f32::from(b) / 100.0,
                ));
                if c == 100 && b == 100 {
                    assert_eq!(kind, KIND_PDF);
                    continue;
                }
                assert!(adjust.insert(kind), "{c}/{b} repeats a kind");
                let back = decode_look_kind(kind).expect("decodes");
                assert_eq!(back.filter, PdfFilter::None);
                assert!((back.contrast - f32::from(c) / 100.0).abs() < 0.006);
                assert!((back.brightness - f32::from(b) / 100.0).abs() < 0.006);
            }
        }
        assert_eq!(decode_look_kind(KIND_PDF), None);
        assert_eq!(decode_look_kind(1), None, "custom image kind is not a look");
        // Hostile kinds decode to something sanitized, never panic.
        for kind in [u32::MAX, KIND_LOOK_FLAG, KIND_LOOK_FLAG | 0x7FFF_FFFF] {
            let back = decode_look_kind(kind)
                .expect("flagged kinds decode")
                .sanitized();
            assert!((0.5..=2.0).contains(&back.contrast));
            assert!((0.5..=2.0).contains(&back.brightness));
            assert!((0.0..=1.0).contains(&back.strength));
        }
    }

    #[test]
    fn the_page_sheet_follows_the_look() {
        let ctx = egui::Context::default();
        assert_eq!(pdf_sheet_color(&ctx), egui::Color32::WHITE);
        set_pdf_look(&ctx, look(PdfFilter::Dark, 1.0, 1.0, 1.0));
        assert_eq!(pdf_sheet_color(&ctx), egui::Color32::from_gray(26));
        set_pdf_look(&ctx, look(PdfFilter::Oled, 1.0, 1.0, 1.0));
        assert_eq!(pdf_sheet_color(&ctx), egui::Color32::BLACK);
        set_pdf_look(&ctx, look(PdfFilter::Dark, 0.5, 1.0, 1.0));
        let half = pdf_sheet_color(&ctx);
        assert!(half.r() > 26 && half.r() < 255, "{half:?}");
        set_pdf_look(&ctx, look(PdfFilter::Sepia, f32::NAN, 1.0, 1.0));
        let sepia = pdf_sheet_color(&ctx);
        assert!(sepia.b() < sepia.r(), "{sepia:?}");
        set_pdf_look(&ctx, look(PdfFilter::None, 1.0, 1.0, 0.5));
        let dim = pdf_sheet_color(&ctx);
        assert!(dim.r() < 200, "brightness dims the sheet: {dim:?}");
        set_pdf_look(&ctx, look(PdfFilter::None, 1.0, f32::NAN, f32::NAN));
        assert_eq!(pdf_sheet_color(&ctx), egui::Color32::WHITE);
    }
    #[test]
    fn ink_on_a_filtered_pdf_page_stays_readable_and_the_default_page_is_untouched() {
        use drawcraft_color::{Color, contrast_ratio};
        use drawcraft_doc::{PaperColor, UiTheme};
        let black = Color::from_rgba8(0, 0, 0, 255);
        set_ink_filter(PdfFilter::None);
        assert_eq!(
            PaperColor::PureWhite.display_ink_color(UiTheme::Light, false, black, false),
            black
        );
        for filter in [PdfFilter::Dark, PdfFilter::Oled, PdfFilter::Sepia] {
            set_ink_filter(filter);
            let page = filter.page_color();
            let page = Color::from_rgba8(page[0], page[1], page[2], 255);
            let shown =
                PaperColor::PureWhite.display_ink_color(UiTheme::Light, false, black, false);
            assert!(
                contrast_ratio(shown.with_alpha(1.0), page) >= 4.5,
                "{filter:?}: {shown:?} on {page:?}"
            );
        }
        // Another page after a PDF page must not inherit the filter.
        set_ink_filter(PdfFilter::None);
        assert_eq!(ink_filter(), PdfFilter::None);
    }
}
