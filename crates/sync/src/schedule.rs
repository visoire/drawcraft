//! When to start the next automatic sync. Pure timing logic shared by the desktop worker and
//! the web host: small edits go up quickly, large uploads wait a little longer so a burst of
//! edits is sent once, and an idle library is pulled on a slow fallback interval.

use drawcraft_doc::Document;

/// Debounce after the last edit while the pending upload is small.
pub const SYNC_DELAY_SMALL_MS: u64 = 1_500;
/// Debounce once the pending upload reaches [`SYNC_MEDIUM_PENDING_BYTES`].
pub const SYNC_DELAY_MEDIUM_MS: u64 = 3_500;
/// Debounce once the pending upload reaches [`SYNC_LARGE_PENDING_BYTES`].
pub const SYNC_DELAY_LARGE_MS: u64 = 6_000;
/// Fallback pull interval while nothing is pending (live sync usually reports changes sooner).
pub const SYNC_IDLE_PULL_MS: u64 = 12_000;
/// Pending bytes from which the medium debounce applies.
pub const SYNC_MEDIUM_PENDING_BYTES: usize = 4 * 1024 * 1024;
/// Pending bytes from which the large debounce applies.
pub const SYNC_LARGE_PENDING_BYTES: usize = 32 * 1024 * 1024;

/// Approximate encoded size of one stroke sample (position, pressure, tilt, rotation, time).
const SAMPLE_BYTES: usize = 28;
/// Approximate fixed cost of one element (ids, style, bounds).
const ELEMENT_BYTES: usize = 96;

/// Delay before the next automatic sync.
///
/// `idle` means no local change is waiting: the library is then only pulled on the slow
/// fallback interval. Otherwise the debounce after the last edit grows with `pending_bytes`.
#[must_use]
pub const fn next_delay_ms(pending_bytes: usize, idle: bool) -> u64 {
    if idle {
        SYNC_IDLE_PULL_MS
    } else if pending_bytes >= SYNC_LARGE_PENDING_BYTES {
        SYNC_DELAY_LARGE_MS
    } else if pending_bytes >= SYNC_MEDIUM_PENDING_BYTES {
        SYNC_DELAY_MEDIUM_MS
    } else {
        SYNC_DELAY_SMALL_MS
    }
}

/// Cheap estimate of the bytes `doc` adds to an upload: embedded files count in full, ink by
/// its sample count, other elements by a fixed cost. Never serializes the document, so it is
/// safe to call every frame.
#[must_use]
pub fn estimate_document_bytes(doc: &Document) -> usize {
    let mut total = doc
        .pdf_documents
        .iter()
        .map(|p| p.bytes.len())
        .chain(doc.image_templates.iter().map(|t| t.png_bytes.len()))
        .fold(0usize, usize::saturating_add);
    for page in doc.resolved_pages().iter() {
        for stroke in &page.strokes {
            let samples = stroke
                .raw_points
                .len()
                .saturating_add(stroke.smoothed_points.len());
            total = total
                .saturating_add(samples.saturating_mul(SAMPLE_BYTES))
                .saturating_add(ELEMENT_BYTES);
        }
        for image in &page.images {
            total = total
                .saturating_add(image.png_bytes.len())
                .saturating_add(ELEMENT_BYTES);
        }
        for text in &page.texts {
            total = total
                .saturating_add(text.text.len())
                .saturating_add(ELEMENT_BYTES);
        }
        let others = page
            .shapes
            .len()
            .saturating_add(page.study_tapes.len())
            .saturating_add(1);
        total = total.saturating_add(others.saturating_mul(ELEMENT_BYTES));
    }
    total.saturating_add(doc.flashcards.len().saturating_mul(ELEMENT_BYTES))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use drawcraft_doc::{EmbeddedPdf, NotebookPage};
    use std::sync::Arc;

    #[test]
    fn delay_grows_with_the_pending_upload() {
        assert_eq!(next_delay_ms(0, false), 1_500);
        assert_eq!(next_delay_ms(SYNC_MEDIUM_PENDING_BYTES - 1, false), 1_500);
        assert_eq!(next_delay_ms(SYNC_MEDIUM_PENDING_BYTES, false), 3_500);
        assert_eq!(next_delay_ms(SYNC_LARGE_PENDING_BYTES - 1, false), 3_500);
        assert_eq!(next_delay_ms(SYNC_LARGE_PENDING_BYTES, false), 6_000);
        assert_eq!(next_delay_ms(usize::MAX, false), 6_000);
    }

    #[test]
    fn idle_library_uses_the_slow_pull_interval() {
        assert_eq!(next_delay_ms(0, true), 12_000);
        assert_eq!(next_delay_ms(usize::MAX, true), 12_000);
    }

    #[test]
    fn estimate_counts_embedded_files_in_full() {
        let mut doc = Document::new(800, 600);
        let empty = estimate_document_bytes(&doc);
        doc.pdf_documents.push(EmbeddedPdf {
            name: "scan.pdf".to_string(),
            bytes: Arc::new(vec![0; SYNC_MEDIUM_PENDING_BYTES]),
        });
        let with_pdf = estimate_document_bytes(&doc);
        assert!(with_pdf >= empty + SYNC_MEDIUM_PENDING_BYTES);
        assert_eq!(next_delay_ms(with_pdf, false), SYNC_DELAY_MEDIUM_MS);

        // Many pages never overflow.
        doc.sync_active_to_pages();
        let page = NotebookPage::new(800, 600, doc.paper_template, doc.paper_color);
        doc.pages.extend(std::iter::repeat_n(page, 50));
        assert!(estimate_document_bytes(&doc) > with_pdf);
    }
}
