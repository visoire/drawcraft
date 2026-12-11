//! Web live sync: long-polls `/api/v1/sync/wait` with `fetch` and an `AbortController`,
//! pauses while the tab is hidden and reports [`SyncWorkerEvent::RemoteChanged`].
//!
//! Like the desktop waiter it never refreshes tokens; on `401` it stops until the UI sends
//! the session of the next sync.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc;

use drawcraft_sync::live::{LIVE_WAIT_TRANSPORT_SLACK_MS, jitter_permille_from_byte};
use drawcraft_sync::{LiveWaitBackoff, SyncError, server_supports_live_wait};
use drawcraft_sync_protocol::{DEFAULT_WAIT_TIMEOUT_MS, SyncWaitResponse, clamp_wait_timeout_ms};
use drawcraft_ui::sync_worker::{SyncWorkerEvent, WaitTarget};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::web_sync::{fetch_json_with_signal, web_health};

type EventSink = (mpsc::Sender<SyncWorkerEvent>, Option<egui::Context>);

#[derive(Default)]
struct LiveState {
    /// Bumped on every retarget, hide and show; a loop runs only while its generation is current.
    generation: u64,
    target: Option<WaitTarget>,
    controller: Option<web_sys::AbortController>,
    capability: HashMap<String, bool>,
    sink: Option<EventSink>,
    listener_installed: bool,
}

thread_local! {
    static LIVE: RefCell<LiveState> = RefCell::new(LiveState::default());
}

/// Starts, retargets (`Some`) or pauses (`None`) live sync.
pub(crate) fn watch(
    target: Option<WaitTarget>,
    evt_tx: mpsc::Sender<SyncWorkerEvent>,
    ctx: Option<egui::Context>,
) {
    ensure_visibility_listener();
    LIVE.with(|s| {
        let mut s = s.borrow_mut();
        s.target = target;
        s.sink = Some((evt_tx, ctx));
    });
    restart();
}

/// Cancels the running long poll and, when the tab is visible and a target is set, starts a
/// new loop.
fn restart() {
    let (generation, has_target) = LIVE.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(controller) = s.controller.take() {
            controller.abort();
        }
        s.generation = s.generation.wrapping_add(1);
        (s.generation, s.target.is_some())
    });
    if has_target && !page_hidden() {
        spawn_local(live_loop(generation));
    }
}

fn is_current(generation: u64) -> bool {
    LIVE.with(|s| s.borrow().generation == generation)
}

fn current_target() -> Option<WaitTarget> {
    LIVE.with(|s| s.borrow().target.clone())
}

fn page_hidden() -> bool {
    web_sys::window()
        .and_then(|w| w.document())
        .is_some_and(|d| d.visibility_state() == web_sys::VisibilityState::Hidden)
}

fn ensure_visibility_listener() {
    let installed = LIVE.with(|s| s.borrow().listener_installed);
    if installed {
        return;
    }
    let Some(document) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let callback = Closure::<dyn FnMut()>::new(restart);
    if document
        .add_event_listener_with_callback("visibilitychange", callback.as_ref().unchecked_ref())
        .is_ok()
    {
        // One listener for the lifetime of the page.
        callback.forget();
        LIVE.with(|s| s.borrow_mut().listener_installed = true);
    }
}

fn jitter() -> u16 {
    jitter_permille_from_byte((js_sys::Math::random() * 255.0) as u8)
}

async fn sleep_ms(ms: u64) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let delay = i32::try_from(ms).unwrap_or(i32::MAX);
    let promise = js_sys::Promise::new(&mut |resolve, _reject| {
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, delay);
    });
    let _ = JsFuture::from(promise).await;
}

fn notify_changed(generation: u64) {
    let sink = LIVE.with(|s| {
        let mut s = s.borrow_mut();
        if s.generation != generation {
            return None;
        }
        // The UI syncs and then sends the next watermark.
        s.target = None;
        s.sink.clone()
    });
    if let Some((tx, ctx)) = sink {
        let _ = tx.send(SyncWorkerEvent::RemoteChanged);
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }
}

fn stop_if_current(generation: u64) {
    LIVE.with(|s| {
        let mut s = s.borrow_mut();
        if s.generation == generation {
            s.target = None;
        }
    });
}

async fn server_supports(url: &str) -> Result<bool, SyncError> {
    if let Some(known) = LIVE.with(|s| s.borrow().capability.get(url).copied()) {
        return Ok(known);
    }
    let supported = server_supports_live_wait(&web_health(url).await?);
    LIVE.with(|s| s.borrow_mut().capability.insert(url.to_string(), supported));
    Ok(supported)
}

/// One long poll, cancelled by retarget/hide or by a watchdog after the wait budget.
async fn wait_once(generation: u64, target: &WaitTarget) -> Result<SyncWaitResponse, SyncError> {
    let controller = web_sys::AbortController::new()
        .map_err(|_| SyncError::Network("AbortController unavailable".to_string()))?;
    let registered = LIVE.with(|s| {
        let mut s = s.borrow_mut();
        if s.generation != generation {
            return false;
        }
        s.controller = Some(controller.clone());
        true
    });
    if !registered {
        return Err(SyncError::Network("live sync was restarted".to_string()));
    }
    let timeout_ms = clamp_wait_timeout_ms(Some(DEFAULT_WAIT_TIMEOUT_MS));
    let watchdog_ctrl = controller.clone();
    let watchdog = Closure::once_into_js(move || watchdog_ctrl.abort());
    let timer = web_sys::window().and_then(|w| {
        w.set_timeout_with_callback_and_timeout_and_arguments_0(
            watchdog.unchecked_ref(),
            i32::try_from(timeout_ms + LIVE_WAIT_TRANSPORT_SLACK_MS).unwrap_or(i32::MAX),
        )
        .ok()
    });
    let url = format!(
        "{}/api/v1/sync/wait?{}",
        target.session.server_url,
        target.since.wait_query(timeout_ms)
    );
    let signal = controller.signal();
    let result = fetch_json_with_signal::<(), SyncWaitResponse>(
        &url,
        "GET",
        Some(&target.session.access_token),
        None,
        Some(&signal),
    )
    .await;
    if let (Some(window), Some(handle)) = (web_sys::window(), timer) {
        window.clear_timeout_with_handle(handle);
    }
    result
}

async fn live_loop(generation: u64) {
    let mut backoff = LiveWaitBackoff::default();
    loop {
        if !is_current(generation) {
            return;
        }
        let Some(target) = current_target() else {
            return;
        };
        match server_supports(&target.session.server_url).await {
            Ok(true) => {}
            // Older server: the UI keeps polling on its own schedule.
            Ok(false) => return stop_if_current(generation),
            Err(_) => {
                sleep_ms(backoff.next_delay_ms(jitter())).await;
                continue;
            }
        }
        match wait_once(generation, &target).await {
            Ok(resp) if resp.changed => return notify_changed(generation),
            Ok(_) => backoff.reset(),
            Err(SyncError::Unauthorized(_)) => return stop_if_current(generation),
            Err(_) => {
                if !is_current(generation) {
                    return;
                }
                sleep_ms(backoff.next_delay_ms(jitter())).await;
            }
        }
    }
}
