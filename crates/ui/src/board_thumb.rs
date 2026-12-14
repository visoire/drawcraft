//! Previews of whiteboards show their content, not the whole 8192 point page.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use drawcraft_doc::NotebookPage;

/// The content of a board page cropped to `aspect`, rebuilt only when the content changes. One
/// copy is kept per notebook page.
pub(crate) fn page(
    ctx: &egui::Context,
    notebook: &str,
    index: usize,
    page: &NotebookPage,
    aspect: f64,
) -> Arc<NotebookPage> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    page.strokes
        .iter()
        .for_each(|s| Arc::as_ptr(s).hash(&mut hasher));
    page.texts
        .iter()
        .for_each(|s| Arc::as_ptr(s).hash(&mut hasher));
    page.shapes
        .iter()
        .for_each(|s| Arc::as_ptr(s).hash(&mut hasher));
    page.images
        .iter()
        .for_each(|s| Arc::as_ptr(s).hash(&mut hasher));
    page.study_tapes.len().hash(&mut hasher);
    page.paper_template.hash(&mut hasher);
    aspect.to_bits().hash(&mut hasher);
    let digest = hasher.finish();

    let id = egui::Id::unique(("drawcraft_board_preview", notebook, index));
    if let Some((seen, cropped)) = ctx.data(|d| d.get_temp::<(u64, Arc<NotebookPage>)>(id))
        && seen == digest
    {
        return cropped;
    }
    let cropped = Arc::new(page.cropped_to_content(Some(aspect)));
    ctx.data_mut(|d| d.insert_temp(id, (digest, Arc::clone(&cropped))));
    cropped
}
