//! Desktop live sync: a background thread long-polls `/sync/wait` and reports
//! [`SyncWorkerEvent::RemoteChanged`] so the regular sync cycle runs right away instead of
//! after the idle polling interval.
//!
//! The waiter never refreshes tokens (a refresh token is single-use and the UI owns the
//! session). On `401` it pauses until the UI hands it the session of the next sync.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use drawcraft_sync::live::jitter_permille_from_byte;
use drawcraft_sync::{LiveWaitBackoff, SyncError, SyncHttpClient, server_supports_live_wait};
use drawcraft_sync_protocol::DEFAULT_WAIT_TIMEOUT_MS;

use crate::sync_worker::{SyncWorkerEvent, WaitTarget};

pub(crate) struct LiveWaiter {
    tx: Option<mpsc::Sender<Option<WaitTarget>>>,
    handle: Option<JoinHandle<()>>,
}

impl LiveWaiter {
    pub(crate) fn spawn(
        evt_tx: mpsc::Sender<SyncWorkerEvent>,
        repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("drawcraft-live-sync".to_string())
            .spawn(move || waiter_loop(&rx, &evt_tx, &repaint_ctx))
            .ok();
        Self {
            tx: Some(tx),
            handle,
        }
    }

    pub(crate) fn watch(&self, target: Option<WaitTarget>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(target);
        }
    }

    /// Stops the thread without waiting for an in-flight long poll (it ends by itself).
    pub(crate) fn shutdown(&mut self) {
        self.tx = None;
        if let Some(handle) = self.handle.take()
            && handle.is_finished()
        {
            let _ = handle.join();
        }
    }
}

/// Outcome of applying pending messages: keep going, or the UI is gone.
enum Inbox {
    Open,
    Closed,
}

/// Applies every queued message (the newest target wins) without blocking.
fn drain(rx: &mpsc::Receiver<Option<WaitTarget>>, target: &mut Option<WaitTarget>) -> Inbox {
    loop {
        match rx.try_recv() {
            Ok(next) => *target = next,
            Err(mpsc::TryRecvError::Empty) => return Inbox::Open,
            Err(mpsc::TryRecvError::Disconnected) => return Inbox::Closed,
        }
    }
}

/// Blocks up to `timeout` (forever with `None`) for a new target.
fn block_for_target(
    rx: &mpsc::Receiver<Option<WaitTarget>>,
    target: &mut Option<WaitTarget>,
    timeout: Option<Duration>,
) -> Inbox {
    let received = match timeout {
        None => rx.recv().map_err(|_| true),
        Some(t) => rx
            .recv_timeout(t)
            .map_err(|e| matches!(e, mpsc::RecvTimeoutError::Disconnected)),
    };
    match received {
        Ok(next) => {
            *target = next;
            drain(rx, target)
        }
        Err(true) => Inbox::Closed,
        Err(false) => Inbox::Open,
    }
}

/// Jitter from the clock's sub-second nanoseconds (spreads reconnects; not security relevant).
fn jitter() -> u16 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    jitter_permille_from_byte(u8::try_from(nanos % 256).unwrap_or(0))
}

fn notify(
    evt_tx: &mpsc::Sender<SyncWorkerEvent>,
    repaint_ctx: &Arc<Mutex<Option<egui::Context>>>,
) -> bool {
    if evt_tx.send(SyncWorkerEvent::RemoteChanged).is_err() {
        return false;
    }
    if let Ok(guard) = repaint_ctx.lock()
        && let Some(ref ctx) = *guard
    {
        ctx.request_repaint();
    }
    true
}

fn waiter_loop(
    rx: &mpsc::Receiver<Option<WaitTarget>>,
    evt_tx: &mpsc::Sender<SyncWorkerEvent>,
    repaint_ctx: &Arc<Mutex<Option<egui::Context>>>,
) {
    let client = SyncHttpClient::new();
    let mut target: Option<WaitTarget> = None;
    let mut capability: HashMap<String, bool> = HashMap::new();
    let mut backoff = LiveWaitBackoff::default();
    loop {
        let Some(current) = target.clone() else {
            if let Inbox::Closed = block_for_target(rx, &mut target, None) {
                return;
            }
            continue;
        };
        let url = current.session.server_url.clone();
        let supported = match capability.get(&url) {
            Some(known) => *known,
            None => match client.health(&url) {
                Ok(info) => {
                    let s = server_supports_live_wait(&info);
                    capability.insert(url.clone(), s);
                    s
                }
                Err(_) => {
                    let delay = Duration::from_millis(backoff.next_delay_ms(jitter()));
                    if let Inbox::Closed = block_for_target(rx, &mut target, Some(delay)) {
                        return;
                    }
                    continue;
                }
            },
        };
        if !supported {
            // Older server: the UI keeps polling on its own schedule.
            target = None;
            continue;
        }
        match client.wait(&current.session, current.since, DEFAULT_WAIT_TIMEOUT_MS) {
            Ok(resp) => {
                backoff.reset();
                if resp.changed {
                    if !notify(evt_tx, repaint_ctx) {
                        return;
                    }
                    // The UI syncs and then sends the next watermark.
                    target = None;
                }
            }
            Err(SyncError::Unauthorized(_)) => target = None,
            Err(_) => {
                let delay = Duration::from_millis(backoff.next_delay_ms(jitter()));
                if let Inbox::Closed = block_for_target(rx, &mut target, Some(delay)) {
                    return;
                }
                continue;
            }
        }
        if let Inbox::Closed = drain(rx, &mut target) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drawcraft_sync::{ActiveAccountSession, RemoteWatermark};

    #[test]
    fn newest_target_wins_and_pause_clears_it() {
        let (tx, rx) = mpsc::channel();
        let mut target = None;
        let session = ActiveAccountSession {
            server_url: "http://127.0.0.1:1".to_string(),
            user: drawcraft_sync_protocol::UserProfile {
                user_id: "u".to_string(),
                email: None,
                username: "u".to_string(),
                display_name: "u".to_string(),
                created_at_ms: 0,
                must_change_password: false,
            },
            access_token: "a".to_string(),
            refresh_token: "r".to_string(),
            access_expires_at_ms: 0,
            refresh_expires_at_ms: 0,
            device_name: "d".to_string(),
            last_auth_ms: 0,
        };
        for cursor in 1..=3 {
            tx.send(Some(WaitTarget {
                session: session.clone(),
                since: RemoteWatermark {
                    cursor,
                    prefs_version: 0,
                },
            }))
            .unwrap();
        }
        assert!(matches!(drain(&rx, &mut target), Inbox::Open));
        assert_eq!(target.as_ref().map(|t| t.since.cursor), Some(3));
        tx.send(None).unwrap();
        assert!(matches!(
            block_for_target(&rx, &mut target, Some(Duration::from_millis(10))),
            Inbox::Open
        ));
        assert!(target.is_none());
        drop(tx);
        assert!(matches!(drain(&rx, &mut target), Inbox::Closed));
    }
}
