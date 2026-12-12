//! Text recognition in a web worker.
//!
//! One page takes tens of seconds, so it never runs on the interface thread. The worker
//! (`ocr/ocr_worker.js`) loads a separate WebAssembly module and the two model files on first use;
//! nothing of this is downloaded before the user asks to read a page.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use drawcraft_ocr::OcrPage;
use drawcraft_ui::OcrDone;
use js_sys::{Array, Object, Reflect, Uint8Array};
use wasm_bindgen::prelude::*;
use web_sys::{MessageEvent, Worker, WorkerOptions, WorkerType};

use crate::web_files::SharedEguiCtx;

const WORKER_URL: &str = "ocr/ocr_worker.js";

type Results = Arc<Mutex<Vec<OcrDone>>>;

/// Owns the worker, created on the first job.
pub struct WebOcr {
    ctx: SharedEguiCtx,
    results: Results,
    state: RefCell<Option<Running>>,
}

struct Running {
    worker: Worker,
    /// Ids of the jobs the worker has not answered yet.
    open: Rc<RefCell<Vec<u64>>>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_error: Closure<dyn FnMut(web_sys::Event)>,
}

fn push(results: &Results, ctx: &SharedEguiCtx, done: OcrDone) {
    if let Ok(mut guard) = results.lock() {
        guard.push(done);
    }
    if let Ok(guard) = ctx.lock()
        && let Some(egui_ctx) = guard.as_ref()
    {
        egui_ctx.request_repaint();
    }
}

fn field(object: &JsValue, name: &str) -> JsValue {
    Reflect::get(object, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

/// Turns a message of the worker into a finished job.
fn parse_message(data: &JsValue) -> Option<OcrDone> {
    let id = field(data, "id").as_f64()? as u64;
    let result = match field(data, "type").as_string().as_deref() {
        Some("done") => {
            let json = field(data, "json").as_string().unwrap_or_default();
            serde_json::from_str::<OcrPage>(&json)
                .map_err(|_| "The text recognition result could not be read.".to_string())
        }
        _ => Err(field(data, "message")
            .as_string()
            .unwrap_or_else(|| "Text recognition failed.".to_string())),
    };
    Some(OcrDone { id, result })
}

impl WebOcr {
    pub fn new(ctx: SharedEguiCtx) -> Self {
        Self {
            ctx,
            results: Arc::new(Mutex::new(Vec::new())),
            state: RefCell::new(None),
        }
    }

    fn spawn(&self) -> Result<Running, JsValue> {
        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        let worker = Worker::new_with_options(WORKER_URL, &options)?;
        let open: Rc<RefCell<Vec<u64>>> = Rc::new(RefCell::new(Vec::new()));

        let (results, ctx, pending) = (
            Arc::clone(&self.results),
            Arc::clone(&self.ctx),
            open.clone(),
        );
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            if let Some(done) = parse_message(&event.data()) {
                pending.borrow_mut().retain(|id| *id != done.id);
                push(&results, &ctx, done);
            }
        });
        worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));

        // The worker could not start or crashed: every open job fails, and the next job starts a
        // fresh worker.
        let (results, ctx, pending) = (
            Arc::clone(&self.results),
            Arc::clone(&self.ctx),
            open.clone(),
        );
        let on_error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
            for id in pending.borrow_mut().drain(..) {
                push(
                    &results,
                    &ctx,
                    OcrDone {
                        id,
                        result: Err("Text recognition stopped unexpectedly.".to_string()),
                    },
                );
            }
        });
        worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        Ok(Running {
            worker,
            open,
            _on_message: on_message,
            _on_error: on_error,
        })
    }

    /// Hands one image to the worker. A failure to start is reported as a finished job.
    pub fn start(&self, id: u64, rgba: Vec<u8>, width: u32, height: u32) {
        let fail = |message: &str| {
            push(
                &self.results,
                &self.ctx,
                OcrDone {
                    id,
                    result: Err(message.to_string()),
                },
            );
        };
        let mut state = self.state.borrow_mut();
        if state.is_none() {
            match self.spawn() {
                Ok(running) => *state = Some(running),
                Err(_) => return fail("Text recognition cannot start in this browser."),
            }
        }
        let Some(running) = state.as_ref() else {
            return;
        };
        let pixels = Uint8Array::from(rgba.as_slice());
        let message = Object::new();
        let set = |name: &str, value: JsValue| {
            let _ = Reflect::set(&message, &JsValue::from_str(name), &value);
        };
        set("type", JsValue::from_str("read"));
        set("id", JsValue::from_f64(id as f64));
        set("width", JsValue::from_f64(f64::from(width)));
        set("height", JsValue::from_f64(f64::from(height)));
        set("rgba", pixels.buffer().into());
        let transfer = Array::of1(&pixels.buffer());
        match running
            .worker
            .post_message_with_transfer(&message, &transfer)
        {
            Ok(()) => running.open.borrow_mut().push(id),
            Err(_) => fail("Text recognition cannot start in this browser."),
        }
    }

    /// Takes the jobs that finished since the last call.
    pub fn drain(&self) -> Vec<OcrDone> {
        self.results
            .lock()
            .map(|mut guard| std::mem::take(&mut *guard))
            .unwrap_or_default()
    }
}
