//! Connects [`AudioHost`] to the browser through the `audio_adapter.js` shim.

use drawcraft_ui::{AudioHost, AudioStatus, Playback};
use js_sys::Uint8Array;
use serde::Deserialize;
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::wasm_bindgen;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = drawcraftAudio, catch)]
    fn supported() -> Result<bool, JsValue>;
    #[wasm_bindgen(js_namespace = drawcraftAudio, catch)]
    fn record(id: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(js_namespace = drawcraftAudio, catch)]
    fn stop() -> Result<(), JsValue>;
    #[wasm_bindgen(js_namespace = drawcraftAudio, catch)]
    fn play(id: f64, at_ms: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(js_namespace = drawcraftAudio, catch)]
    fn pause() -> Result<(), JsValue>;
    #[wasm_bindgen(js_namespace = drawcraftAudio, catch)]
    fn close() -> Result<(), JsValue>;
    #[wasm_bindgen(js_namespace = drawcraftAudio, catch)]
    fn remove(id: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(js_namespace = drawcraftAudio, catch)]
    fn store(id: f64, mime: &str, bytes: &Uint8Array) -> Result<(), JsValue>;
    #[wasm_bindgen(js_namespace = drawcraftAudio, catch)]
    fn drain() -> Result<String, JsValue>;
}

#[derive(Deserialize)]
struct Player {
    id: u64,
    position_ms: u64,
    duration_ms: u64,
    paused: bool,
}

#[derive(Deserialize)]
struct News {
    recording: Option<(u64, u64)>,
    finished: Vec<(u64, u64, String)>,
    failed: Vec<(u64, String)>,
    playback: Option<Player>,
}

struct BrowserAudio<F> {
    write_index: F,
}

impl<F: FnMut(String)> AudioHost for BrowserAudio<F> {
    fn record(&mut self, id: u64) {
        let _ = record(id as f64);
    }

    fn stop(&mut self) {
        let _ = stop();
    }

    fn play(&mut self, id: u64, at_ms: u64) {
        let _ = play(id as f64, at_ms as f64);
    }

    fn pause(&mut self) {
        let _ = pause();
    }

    fn close(&mut self) {
        let _ = close();
    }

    fn remove(&mut self, id: u64) {
        let _ = remove(id as f64);
    }

    fn store(&mut self, id: u64, mime: &str, bytes: &[u8]) {
        let _ = store(id as f64, mime, &Uint8Array::from(bytes));
    }

    fn poll(&mut self) -> AudioStatus {
        let Ok(json) = drain() else {
            return AudioStatus::default();
        };
        let Ok(news) = serde_json::from_str::<News>(&json) else {
            return AudioStatus::default();
        };
        AudioStatus {
            recording: news.recording,
            finished: news.finished,
            failed: news.failed,
            playback: news.playback.map(|p| Playback {
                id: p.id,
                position_ms: p.position_ms,
                duration_ms: p.duration_ms,
                paused: p.paused,
            }),
        }
    }

    fn save_index(&mut self, json: String) {
        (self.write_index)(json);
    }
}

/// The sound host, when this browser can record. `write_index` stores the list of recordings.
pub fn host(write_index: impl FnMut(String) + 'static) -> Option<Box<dyn AudioHost>> {
    supported()
        .unwrap_or(false)
        .then(|| Box::new(BrowserAudio { write_index }) as Box<dyn AudioHost>)
}
