//! Health, discovery and sync endpoints (pull, long-poll wait, push, prune-to-local).

use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use drawcraft_sync_protocol::{
    FEATURE_ACCOUNT_TRASH, FEATURE_MERGE_V1, FEATURE_PRUNE_TO_LOCAL, FEATURE_SEARCH,
    FEATURE_SYNC_WAIT, HASH_SCHEME, LocalDiscoveryReport, LocalDiscoverySummary, PROTOCOL_VERSION,
    PruneToLocalRequest, PruneToLocalResponse, SERVICE_NAME, ServerInfoResponse, SyncPullResponse,
    SyncPushRequest, SyncPushResponse, SyncWaitResponse, clamp_wait_timeout_ms,
};
use serde::Deserialize;

use crate::app::{ApiError, AppState, UserSyncWatermark, blocking};
use crate::auth::{AuthenticatedUser, ClientHashScheme};

/// Capabilities this server advertises in `/health`.
pub const SERVER_FEATURES: &[&str] = &[
    FEATURE_SYNC_WAIT,
    FEATURE_PRUNE_TO_LOCAL,
    FEATURE_ACCOUNT_TRASH,
    // Clients three-way merge concurrent edits (the server keeps last-accepted-wins).
    FEATURE_MERGE_V1,
    FEATURE_SEARCH,
];

pub async fn health(State(state): State<AppState>) -> Json<ServerInfoResponse> {
    Json(ServerInfoResponse {
        status: "ok".to_string(),
        service: SERVICE_NAME.to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: PROTOCOL_VERSION,
        registration_open: state.config.registration_open,
        storage_engine: "redb".to_string(),
        max_notebook_bytes: state.config.max_notebook_bytes,
        local_discovery: state.discovery.summary(),
        hash_scheme: HASH_SCHEME,
        features: SERVER_FEATURES.iter().map(|f| (*f).to_string()).collect(),
    })
}

pub async fn report_local_discovery(
    State(state): State<AppState>,
    Json(report): Json<LocalDiscoveryReport>,
) -> Result<Json<LocalDiscoverySummary>, ApiError> {
    Ok(Json(state.discovery.record_report(&report)?))
}

#[derive(Debug, Deserialize)]
pub struct PullQuery {
    #[serde(default)]
    since: u64,
}

pub async fn sync_pull(
    State(state): State<AppState>,
    user: AuthenticatedUser,
    ClientHashScheme(view): ClientHashScheme,
    Query(q): Query<PullQuery>,
) -> Result<Json<SyncPullResponse>, ApiError> {
    let db = state.db.clone();
    let user_id = user.user_id().to_string();
    let resp = blocking(move || db.pull_changes(&user_id, q.since, view)).await?;
    Ok(Json(resp))
}

#[derive(Debug, Deserialize)]
pub struct WaitQuery {
    #[serde(default)]
    since: u64,
    #[serde(default)]
    prefs_version: u64,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

fn changed_since(mark: UserSyncWatermark, q: &WaitQuery) -> bool {
    mark.cursor > q.since || mark.prefs_version > q.prefs_version
}

/// Long poll: returns as soon as the account's cursor or preferences version moves past the
/// values the client sent, or with `changed: false` after the clamped timeout.
pub async fn sync_wait(
    State(state): State<AppState>,
    user: AuthenticatedUser,
    Query(q): Query<WaitQuery>,
) -> Result<Json<SyncWaitResponse>, ApiError> {
    let user_id = user.user_id().to_string();
    // Subscribe before reading the database so a push in between is never missed.
    let mut rx = state.sync_notifier.subscribe(&user_id);
    let db = state.db.clone();
    let uid = user_id.clone();
    let (cursor, prefs_version) = blocking(move || db.sync_watermark(&uid)).await?;
    let mut mark = UserSyncWatermark {
        cursor,
        prefs_version,
    };
    if !changed_since(mark, &q) {
        let budget = Duration::from_millis(clamp_wait_timeout_ms(q.timeout_ms));
        let deadline = tokio::time::Instant::now() + budget;
        // Ends on change, timeout, or a dropped sender (notifier reset).
        while let Ok(Ok(())) = tokio::time::timeout_at(deadline, rx.changed()).await {
            let seen = *rx.borrow_and_update();
            mark.cursor = mark.cursor.max(seen.cursor);
            mark.prefs_version = mark.prefs_version.max(seen.prefs_version);
            if changed_since(mark, &q) {
                break;
            }
        }
    }
    Ok(Json(SyncWaitResponse {
        changed: changed_since(mark, &q),
        server_cursor: mark.cursor,
        prefs_version: mark.prefs_version,
    }))
}

pub async fn sync_push(
    State(state): State<AppState>,
    user: AuthenticatedUser,
    ClientHashScheme(view): ClientHashScheme,
    Json(req): Json<SyncPushRequest>,
) -> Result<Json<SyncPushResponse>, ApiError> {
    let db = state.db.clone();
    let user_id = user.user_id().to_string();
    let uid = user_id.clone();
    let max = state.config.max_notebook_bytes;
    let resp = blocking(move || db.push_changes(&uid, req, max, view)).await?;
    state.sync_notifier.notify(
        &user_id,
        UserSyncWatermark {
            cursor: resp.server_cursor,
            prefs_version: resp.prefs_version,
        },
    );
    Ok(Json(resp))
}

pub async fn sync_prune_to_local(
    State(state): State<AppState>,
    user: AuthenticatedUser,
    Json(req): Json<PruneToLocalRequest>,
) -> Result<Json<PruneToLocalResponse>, ApiError> {
    let db = state.db.clone();
    let user_id = user.user_id().to_string();
    let uid = user_id.clone();
    let resp = blocking(move || db.prune_to_local(&uid, req)).await?;
    let prefs_db = state.db.clone();
    let uid = user_id.clone();
    let prefs_version = blocking(move || prefs_db.sync_watermark(&uid))
        .await
        .map_or(0, |(_, p)| p);
    state.sync_notifier.notify(
        &user_id,
        UserSyncWatermark {
            cursor: resp.server_cursor,
            prefs_version,
        },
    );
    Ok(Json(resp))
}
