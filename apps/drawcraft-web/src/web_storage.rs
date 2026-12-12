//! Connects [`StorageController`] to the browser: OPFS with an IndexedDB fallback through the
//! small `storage_adapter.js` shim. The workspace is never kept only in `localStorage`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use drawcraft_storage::{FlushOutcome, StorageError};
use drawcraft_ui::StorageIndicator;
use js_sys::Uint8Array;
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::spawn_local;

use crate::storage_model::{StorageController, WORKSPACE_BUDGET, error_from_js};

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = drawcraftStorage, catch)]
    async fn open() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_namespace = drawcraftStorage, catch)]
    async fn get(key: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_namespace = drawcraftStorage, catch)]
    async fn put(key: &str, bytes: &Uint8Array) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_namespace = drawcraftStorage, catch)]
    async fn estimate() -> Result<JsValue, JsValue>;
}

const LEGACY_LOCAL_STORAGE_KEY: &str = "drawcraft_workspace_v1";
/// Text read from scanned pages and pictures, kept for the next visit.
const RECOGNIZED_TEXT_KEY: &str = "drawcraft_recognized_text_v1";
/// The list of audio recordings; the sound itself is kept by `audio_adapter.js`.
const AUDIO_INDEX_KEY: &str = "drawcraft_audio_index_v1";

fn js_error(value: &JsValue) -> StorageError {
    let read = |field: &str| {
        js_sys::Reflect::get(value, &JsValue::from_str(field))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default()
    };
    error_from_js(&read("name"), &read("message"))
}

fn number(value: &JsValue, field: &str) -> u64 {
    js_sys::Reflect::get(value, &JsValue::from_str(field))
        .ok()
        .and_then(|v| v.as_f64())
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map_or(0, |n| n as u64)
}

/// The recognized text of an earlier visit. Call after [`WebStorage::open_and_load`].
pub async fn load_recognized_text() -> Option<String> {
    load_text(RECOGNIZED_TEXT_KEY).await
}

/// The list of recordings of an earlier visit.
pub async fn load_audio_index() -> Option<String> {
    load_text(AUDIO_INDEX_KEY).await
}

async fn load_text(key: &str) -> Option<String> {
    let value = get(key).await.ok()?;
    if value.is_null() || value.is_undefined() {
        return None;
    }
    String::from_utf8(Uint8Array::new(&value).to_vec()).ok()
}

/// Returns a writer for the recognized text.
pub fn recognized_text_writer() -> impl FnMut(String) {
    text_writer(RECOGNIZED_TEXT_KEY)
}

/// Returns a writer for the list of recordings.
pub fn audio_index_writer() -> impl FnMut(String) {
    text_writer(AUDIO_INDEX_KEY)
}

/// Only one write runs at a time; of the texts that arrive meanwhile the newest is written next.
fn text_writer(key: &'static str) -> impl FnMut(String) {
    let next: Rc<RefCell<Option<String>>> = Rc::default();
    let writing = Rc::new(Cell::new(false));
    move |json| {
        *next.borrow_mut() = Some(json);
        if writing.replace(true) {
            return;
        }
        let next = Rc::clone(&next);
        let writing = Rc::clone(&writing);
        spawn_local(async move {
            loop {
                let Some(json) = next.borrow_mut().take() else {
                    break;
                };
                // Without storage the text simply lasts until the page is closed.
                let _ = put(key, &Uint8Array::from(json.as_bytes())).await;
            }
            writing.set(false);
        });
    }
}

/// Shared handle used by the UI hooks and the flush loop.
#[derive(Clone)]
pub struct WebStorage {
    controller: Rc<RefCell<StorageController>>,
    pumping: Rc<Cell<bool>>,
}

impl WebStorage {
    /// Opens the best available backend and loads the saved workspace.
    ///
    /// With no usable backend the app still runs and reports "Not saved". `None` is returned only if
    /// the controller cannot be built (an invalid constant key, which cannot happen).
    pub async fn open_and_load() -> (Option<Self>, Option<String>) {
        let backend = open()
            .await
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_else(|| "none".to_string());
        let Ok(mut controller) = StorageController::new(WORKSPACE_BUDGET, &backend) else {
            return (None, loaded_from_legacy_only());
        };
        if let Ok(est) = estimate().await {
            controller.apply_estimate(number(&est, "quota"), number(&est, "usage"));
        }
        let mut loaded = None;
        if backend != "none"
            && let Ok(value) = get(controller.key().as_str()).await
            && !value.is_null()
            && !value.is_undefined()
        {
            let bytes = Uint8Array::new(&value).to_vec();
            if controller.hydrate(bytes.clone()).is_ok() {
                loaded = String::from_utf8(bytes).ok();
            }
        }
        let storage = Self {
            controller: Rc::new(RefCell::new(controller)),
            pumping: Rc::new(Cell::new(false)),
        };
        if loaded.is_none() {
            loaded = legacy_local_storage_workspace();
            if let Some(json) = &loaded {
                // One-time migration of an earlier localStorage copy into durable storage.
                storage.save(json);
            }
        }
        (Some(storage), loaded)
    }

    /// Step one of a save: accept into the hot mirror, then start persisting.
    pub fn save(&self, json: &str) {
        self.controller.borrow_mut().save(json.as_bytes().to_vec());
        self.pump();
    }

    /// Current state for the toolbar label and the storage-full banner.
    pub fn indicator(&self) -> StorageIndicator {
        self.controller.borrow().indicator()
    }

    fn pump(&self) {
        if self.pumping.replace(true) {
            return;
        }
        let this = self.clone();
        spawn_local(async move {
            this.flush_loop().await;
            this.pumping.set(false);
        });
    }

    async fn flush_loop(&self) {
        loop {
            let batch = self.controller.borrow_mut().next_batch();
            let Some(batch) = batch else { break };
            let mut outcomes = Vec::with_capacity(batch.writes.len());
            for write in &batch.writes {
                let bytes = Uint8Array::from(&write.data[..]);
                let result = put(write.key.as_str(), &bytes)
                    .await
                    .map(|_| ())
                    .map_err(|e| js_error(&e));
                outcomes.push(FlushOutcome {
                    key: write.key.clone(),
                    revision: write.revision,
                    result,
                });
            }
            let needs_retry = self.controller.borrow_mut().finish(batch.id, outcomes);
            if needs_retry {
                self.schedule_retry();
                break;
            }
        }
    }

    fn schedule_retry(&self) {
        let Some(window) = web_sys::window() else {
            return;
        };
        // 1 s, doubling to 32 s while writes keep failing (see RetryBackoff).
        let delay_ms = i32::try_from(self.controller.borrow().retry_delay_ms()).unwrap_or(i32::MAX);
        let this = self.clone();
        let callback = wasm_bindgen::closure::Closure::once_into_js(move || this.pump());
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            callback.unchecked_ref(),
            delay_ms,
        );
    }
}

fn loaded_from_legacy_only() -> Option<String> {
    legacy_local_storage_workspace()
}

fn legacy_local_storage_workspace() -> Option<String> {
    let storage = web_sys::window()?.local_storage().ok()??;
    storage.get_item(LEGACY_LOCAL_STORAGE_KEY).ok().flatten()
}
