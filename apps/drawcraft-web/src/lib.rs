#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

pub mod storage_model;
pub mod touch_source;
pub mod web_keyboard;

#[cfg(target_arch = "wasm32")]
mod web_audio;
#[cfg(target_arch = "wasm32")]
mod web_files;
#[cfg(target_arch = "wasm32")]
mod web_live_sync;
#[cfg(target_arch = "wasm32")]
mod web_ocr;
#[cfg(target_arch = "wasm32")]
mod web_storage;
#[cfg(target_arch = "wasm32")]
mod web_stylus;
#[cfg(target_arch = "wasm32")]
mod web_sync;

#[cfg(target_arch = "wasm32")]
mod web {
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    use drawcraft_engine::Session;
    use drawcraft_ui::{AsyncFileEvent, DrawCraftApp, PlatformHooks};
    use wasm_bindgen::prelude::wasm_bindgen;
    use wasm_bindgen::{JsCast, JsValue};

    use super::{web_audio, web_files, web_keyboard, web_ocr, web_storage, web_stylus, web_sync};

    /// Starts the DrawCraft web application on the specified HTML canvas and removes
    /// the loading overlay once initialization completes.
    pub async fn start_on_canvas(
        runner: &eframe::WebRunner,
        canvas_id: &str,
    ) -> Result<(), JsValue> {
        console_error_panic_hook::set_once();

        let document = web_sys::window()
            .and_then(|win| win.document())
            .ok_or_else(|| JsValue::from_str("failed to get window document"))?;

        let canvas = document
            .get_element_by_id(canvas_id)
            .ok_or_else(|| {
                JsValue::from_str(&format!("canvas element with id '{canvas_id}' not found"))
            })?
            .dyn_into::<web_sys::HtmlCanvasElement>()
            .map_err(|_| JsValue::from_str("element is not an HtmlCanvasElement"))?;

        // Durable storage first (OPFS, else IndexedDB): the saved workspace must be loaded before the
        // session opens. A missing backend only disables saving; the app still starts.
        let (storage, cached) = web_storage::WebStorage::open_and_load().await;
        let recognized_text = web_storage::load_recognized_text().await;
        let audio_index = web_storage::load_audio_index().await;
        web_keyboard::install();
        let touch_device = web_sys::window().is_some_and(|w| w.navigator().max_touch_points() > 0);

        let stylus_canvas = canvas.clone();
        let web_options = eframe::WebOptions::default();
        runner
            .start(
                canvas,
                web_options,
                Box::new(move |cc| {
                    let mut session = Session::open_web_cache(cached.as_deref());
                    if let Some(json) = &recognized_text {
                        session.load_recognized_text(json);
                    }
                    if let Some(json) = &audio_index {
                        session.load_audio_index(json);
                    }
                    let file_events: web_files::SharedFileEvents = Arc::new(Mutex::new(Vec::new()));
                    let ctx_slot: web_files::SharedEguiCtx =
                        Arc::new(Mutex::new(Some(cc.egui_ctx.clone())));

                    let stylus =
                        web_stylus::WebStylusHandle::install(&stylus_canvas, Arc::clone(&ctx_slot));
                    let stylus_poll = stylus.clone();
                    let stylus_moves = stylus.clone();
                    let stylus_end = stylus.clone();
                    let stylus_barrel = stylus.clone();
                    let stylus_secondary_barrel = stylus.clone();
                    let stylus_barrel_presses = stylus.clone();
                    let stylus_secondary_presses = stylus.clone();
                    let stylus_gestures = stylus.clone();
                    let stylus_touch_sources = stylus.clone();
                    let stylus_direct_touch = stylus.clone();
                    let stylus_contacts = stylus;

                    let save_events = Arc::clone(&file_events);
                    let save_ctx = Arc::clone(&ctx_slot);
                    let open_events = Arc::clone(&file_events);
                    let open_ctx = Arc::clone(&ctx_slot);
                    let drop_events = Arc::clone(&file_events);
                    let drop_ctx = Arc::clone(&ctx_slot);
                    let image_events = Arc::clone(&file_events);
                    let image_ctx = Arc::clone(&ctx_slot);
                    let camera_events = Arc::clone(&file_events);
                    let camera_ctx = Arc::clone(&ctx_slot);
                    let poll_events = Arc::clone(&file_events);
                    let ocr = Rc::new(web_ocr::WebOcr::new(Arc::clone(&ctx_slot)));
                    let ocr_start = Rc::clone(&ocr);
                    let ocr_poll = ocr;
                    web_files::install_clipboard_image_paste_listener(
                        Arc::clone(&file_events),
                        Arc::clone(&ctx_slot),
                    );

                    let hooks = PlatformHooks {
                        tablet_poll: Some(Box::new(move || stylus_poll.drain_samples())),
                        coalesced_moves: Some(Box::new(move || {
                            stylus_moves.drain_coalesced_moves()
                        })),
                        chrome_color: Some(Box::new(set_chrome_color)),
                        pen_end: Some(Box::new(move || stylus_end.pen_end())),
                        barrel_down: Some(Box::new(move || stylus_barrel.barrel_down())),
                        secondary_barrel_down: Some(Box::new(move || {
                            stylus_secondary_barrel.secondary_barrel_down()
                        })),
                        barrel_press_count: Some(Box::new(move || {
                            stylus_barrel_presses.take_barrel_press_count()
                        })),
                        secondary_barrel_press_count: Some(Box::new(move || {
                            stylus_secondary_presses.take_secondary_barrel_press_count()
                        })),
                        pen_contact_events: Some(Box::new(move || {
                            stylus_contacts.drain_contact_events()
                        })),
                        save_bytes_dialog: Some(Box::new(move |kind, default_name, bytes| {
                            web_files::trigger_save_bytes(
                                kind,
                                default_name,
                                bytes,
                                Arc::clone(&save_events),
                                Arc::clone(&save_ctx),
                            );
                        })),
                        pick_open_file: Some(Box::new(move |kind| {
                            web_files::trigger_open_file(
                                kind,
                                Arc::clone(&open_events),
                                Arc::clone(&open_ctx),
                            );
                            None
                        })),
                        pick_image_file: Some(Box::new(move || {
                            web_files::trigger_open_image_file(
                                Arc::clone(&image_events),
                                Arc::clone(&image_ctx),
                            );
                            None
                        })),
                        pick_camera_image: Some(Box::new(move || {
                            web_files::trigger_camera_capture(
                                Arc::clone(&camera_events),
                                Arc::clone(&camera_ctx),
                            );
                            None
                        })),
                        poll_file_events: Some(Box::new(move || {
                            if let Ok(mut guard) = poll_events.lock() {
                                std::mem::take(&mut *guard)
                            } else {
                                Vec::<AsyncFileEvent>::new()
                            }
                        })),
                        ocr_start: Some(Box::new(move |id, rgba, width, height| {
                            ocr_start.start(id, rgba, width, height);
                        })),
                        ocr_poll: Some(Box::new(move || ocr_poll.drain())),
                        save_recognized_text: Some(Box::new(web_storage::recognized_text_writer())),
                        audio: web_audio::host(web_storage::audio_index_writer()),
                        open_dropped_file: Some(Box::new(move |file| {
                            web_files::handle_dropped_file(
                                file,
                                Arc::clone(&drop_events),
                                Arc::clone(&drop_ctx),
                            );
                        })),
                        save_web_cache: storage.clone().map(|store| {
                            Box::new(move |json: &str| store.save(json))
                                as drawcraft_ui::SaveWebCacheFn
                        }),
                        storage_status: storage.clone().map(|store| {
                            Box::new(move || store.indicator()) as drawcraft_ui::StorageStatusFn
                        }),
                        touch_sources: Some(Box::new(move || {
                            stylus_touch_sources.drain_touch_sources()
                        })),
                        pointer_is_direct_touch: Some(Box::new(move || {
                            stylus_direct_touch.pointer_is_direct_touch()
                        })),
                        tablet_gestures: Some(Box::new(move || {
                            stylus_gestures
                                .drain_gestures()
                                .into_iter()
                                .map(|g| match g {
                                    drawcraft_tablet::palm::Gesture::Undo => {
                                        drawcraft_ui::TabletGesture::Undo
                                    }
                                    drawcraft_tablet::palm::Gesture::Redo => {
                                        drawcraft_ui::TabletGesture::Redo
                                    }
                                })
                                .collect()
                        })),
                        web_sync_dispatch: Some(Box::new(|cmd, evt_tx, ctx| {
                            web_sync::dispatch_sync_command(cmd, evt_tx, ctx);
                        })),
                        ..PlatformHooks::default()
                    };
                    let mut app = DrawCraftApp::new(session, hooks);
                    app.set_touch_ui(touch_device);
                    app.init_wgpu(cc.wgpu_render_state.as_ref());
                    Ok(Box::new(app))
                }),
            )
            .await?;

        if let Some(loader) = document.get_element_by_id("loading") {
            loader.remove();
        }
        Ok(())
    }

    /// Replaces the loading overlay with the start-up error from `index.html`, for failures after
    /// the module has loaded (no usable graphics, for example).
    pub fn show_start_error() {
        let Some(document) = web_sys::window().and_then(|win| win.document()) else {
            return;
        };
        if let Some(fatal) = document.get_element_by_id("fatal") {
            let _ = fatal.set_attribute("style", "display: flex");
        }
        if let Some(loader) = document.get_element_by_id("loading") {
            loader.remove();
        }
    }

    /// Paints the page around the canvas (the safe-area strips) and the browser chrome in the
    /// colour of the app theme, which can differ from the system theme.
    fn set_chrome_color(red: u8, green: u8, blue: u8) {
        let Some(document) = web_sys::window().and_then(|win| win.document()) else {
            return;
        };
        let color = format!("#{red:02X}{green:02X}{blue:02X}");
        let style = format!("background-color: {color}");
        if let Some(root) = document.document_element() {
            let _ = root.set_attribute("style", &style);
        }
        if let Ok(Some(body)) = document.query_selector("body") {
            let _ = body.set_attribute("style", &style);
        }
        for scheme in ["light", "dark"] {
            let selector = format!("meta[name=theme-color][media*={scheme}]");
            if let Ok(Some(meta)) = document.query_selector(&selector) {
                let _ = meta.set_attribute("content", &color);
            }
        }
    }

    #[wasm_bindgen]
    pub struct WebHandle {
        runner: eframe::WebRunner,
    }

    #[wasm_bindgen]
    impl WebHandle {
        #[allow(clippy::new_without_default)]
        #[wasm_bindgen(constructor)]
        pub fn new() -> Self {
            Self {
                runner: eframe::WebRunner::new(),
            }
        }

        #[wasm_bindgen]
        pub async fn start(&self, canvas_id: &str) -> Result<(), JsValue> {
            start_on_canvas(&self.runner, canvas_id).await
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub use web::{WebHandle, show_start_error, start_on_canvas};
