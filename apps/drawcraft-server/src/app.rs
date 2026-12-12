//! Router, shared state, error mapping and HTTP middleware (CORS, security headers, timeouts).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use drawcraft_sync::sanitize_client_id;
use drawcraft_sync_protocol::{
    ApiErrorBody, ERR_CODE_ACCOUNT_IN_TRASH, ERR_CODE_EMAIL_IN_TRASH,
    ERR_CODE_PASSWORD_CHANGE_REQUIRED, ERR_CODE_PASSWORD_RESET_REQUIRED,
    ERR_CODE_PAYLOAD_TOO_LARGE, ERR_CODE_RATE_LIMITED, ERR_CODE_REGISTRATION_CLOSED,
    ERR_CODE_USERNAME_IN_TRASH, LocalDiscoveryReport, LocalDiscoverySummary, MAX_WAIT_TIMEOUT_MS,
};

use crate::auth;
use crate::config::ServerConfig;
use crate::db::{DbError, ServerDb, TokenTtls};
use crate::search::{self, SearchIndex};
use crate::sync_routes;

const MAX_RATE_LIMIT_BUCKETS: usize = 4096;
const DISCOVERY_TTL: Duration = Duration::from_secs(120);
const MAX_DISCOVERY_CLIENTS: usize = 1024;
const MAX_REPORTED_ACCOUNTS_PER_CLIENT: usize = 512;
const MAX_REPORTED_NOTEBOOKS_PER_CLIENT: usize = 16_384;
const MAX_SYNC_WATCH_USERS: usize = 1024;
/// Default per-request time budget.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Uploads of large notebooks may take longer (matches the client's global timeout).
const PUSH_TIMEOUT: Duration = Duration::from_secs(300);
/// Long-poll budget: the longest allowed wait plus 5 s.
const WAIT_TIMEOUT: Duration = Duration::from_millis(MAX_WAIT_TIMEOUT_MS + 5_000);
const ALLOWED_HEADERS: &str = "Authorization, Content-Type, X-DrawCraft-Hash-Scheme";

#[derive(Clone, Copy)]
struct ReportedClientDiscovery {
    unsynced_local_accounts: usize,
    total_local_notebooks: usize,
    updated_at: Instant,
}

/// Aggregates ONLY counts of unsynced local accounts and notebooks reported by clients.
/// Off by default (`--local-discovery`).
pub struct LocalDiscoveryRegistry {
    enabled: bool,
    clients: Mutex<HashMap<String, ReportedClientDiscovery>>,
}

impl LocalDiscoveryRegistry {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            clients: Mutex::new(HashMap::new()),
        }
    }

    pub fn record_report(
        &self,
        report: &LocalDiscoveryReport,
    ) -> Result<LocalDiscoverySummary, ApiError> {
        if !self.enabled {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "not_found",
                "Local account discovery is disabled on this server.",
            ));
        }
        let client_id = sanitize_client_id(&report.client_id);
        if client_id.is_empty() {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_client_id",
                "Client identifier cannot be empty.",
            ));
        }
        let now = Instant::now();
        if let Ok(mut guard) = self.clients.lock() {
            guard.retain(|_, v| now.duration_since(v.updated_at) <= DISCOVERY_TTL);
            if guard.len() >= MAX_DISCOVERY_CLIENTS && !guard.contains_key(&client_id) {
                guard.clear();
            }
            guard.insert(
                client_id,
                ReportedClientDiscovery {
                    unsynced_local_accounts: report
                        .unsynced_local_accounts
                        .min(MAX_REPORTED_ACCOUNTS_PER_CLIENT),
                    total_local_notebooks: report
                        .total_local_notebooks
                        .min(MAX_REPORTED_NOTEBOOKS_PER_CLIENT),
                    updated_at: now,
                },
            );
        }
        Ok(self.summary())
    }

    pub fn summary(&self) -> LocalDiscoverySummary {
        let mut total = LocalDiscoverySummary::default();
        if !self.enabled {
            return total;
        }
        let now = Instant::now();
        if let Ok(mut guard) = self.clients.lock() {
            guard.retain(|_, v| now.duration_since(v.updated_at) <= DISCOVERY_TTL);
            for entry in guard.values() {
                total.unsynced_local_accounts = total
                    .unsynced_local_accounts
                    .saturating_add(entry.unsynced_local_accounts);
                total.total_local_notebooks = total
                    .total_local_notebooks
                    .saturating_add(entry.total_local_notebooks);
            }
        }
        total
    }
}

/// Highest cursor and preferences version committed for one user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UserSyncWatermark {
    pub cursor: u64,
    pub prefs_version: u64,
}

/// Wakes long-polling `/sync/wait` requests when a user's data changes.
pub struct SyncNotifier {
    users: Mutex<HashMap<String, tokio::sync::watch::Sender<UserSyncWatermark>>>,
}

impl Default for SyncNotifier {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncNotifier {
    pub fn new() -> Self {
        Self {
            users: Mutex::new(HashMap::new()),
        }
    }

    pub fn subscribe(&self, user_id: &str) -> tokio::sync::watch::Receiver<UserSyncWatermark> {
        if let Ok(mut guard) = self.users.lock() {
            if guard.len() >= MAX_SYNC_WATCH_USERS && !guard.contains_key(user_id) {
                guard.retain(|_, tx| tx.receiver_count() > 0);
                if guard.len() >= MAX_SYNC_WATCH_USERS {
                    guard.clear();
                }
            }
            return guard
                .entry(user_id.to_string())
                .or_insert_with(|| tokio::sync::watch::channel(UserSyncWatermark::default()).0)
                .subscribe();
        }
        tokio::sync::watch::channel(UserSyncWatermark::default()).1
    }

    pub fn notify(&self, user_id: &str, watermark: UserSyncWatermark) {
        let Ok(guard) = self.users.lock() else {
            return;
        };
        if let Some(tx) = guard.get(user_id) {
            tx.send_if_modified(|cur| {
                let changed =
                    watermark.cursor > cur.cursor || watermark.prefs_version > cur.prefs_version;
                cur.cursor = cur.cursor.max(watermark.cursor);
                cur.prefs_version = cur.prefs_version.max(watermark.prefs_version);
                changed
            });
        }
    }
}

#[derive(Clone)]
pub struct AppState {
    pub db: ServerDb,
    pub config: Arc<ServerConfig>,
    pub rate_limiter: Arc<AuthRateLimiter>,
    pub discovery: Arc<LocalDiscoveryRegistry>,
    pub sync_notifier: Arc<SyncNotifier>,
    pub search: Arc<SearchIndex>,
}

impl AppState {
    pub fn new(db: ServerDb, config: ServerConfig) -> Self {
        let discovery = Arc::new(LocalDiscoveryRegistry::new(config.local_discovery));
        Self {
            db,
            config: Arc::new(config),
            rate_limiter: Arc::new(AuthRateLimiter::new(Duration::from_secs(60), 30)),
            discovery,
            sync_notifier: Arc::new(SyncNotifier::new()),
            search: Arc::new(SearchIndex::default()),
        }
    }

    pub fn token_ttls(&self) -> TokenTtls {
        TokenTtls {
            access_ttl_ms: self.config.access_token_ttl_ms,
            refresh_ttl_ms: self.config.refresh_token_ttl_ms,
        }
    }
}

/// Sliding-window limiter for unauthenticated and credential-checking endpoints.
pub struct AuthRateLimiter {
    window: Duration,
    max_attempts: usize,
    buckets: Mutex<HashMap<String, Vec<Instant>>>,
}

impl AuthRateLimiter {
    pub fn new(window: Duration, max_attempts: usize) -> Self {
        Self {
            window,
            max_attempts,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    pub fn check_and_record(&self, key: &str) -> Result<(), ApiError> {
        let now = Instant::now();
        let Ok(mut guard) = self.buckets.lock() else {
            return Ok(());
        };
        if guard.len() >= MAX_RATE_LIMIT_BUCKETS && !guard.contains_key(key) {
            guard.retain(|_, times| {
                times.retain(|t| now.duration_since(*t) < self.window);
                !times.is_empty()
            });
            if guard.len() >= MAX_RATE_LIMIT_BUCKETS {
                guard.clear();
            }
        }
        let entries = guard.entry(key.to_string()).or_default();
        entries.retain(|t| now.duration_since(*t) < self.window);
        if entries.len() >= self.max_attempts {
            return Err(ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                ERR_CODE_RATE_LIMITED,
                "Too many attempts. Please wait a minute and try again.",
            ));
        }
        entries.push(now);
        Ok(())
    }
}

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: String,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
        }
    }

    /// Logs `detail` and returns a generic 500 that leaks nothing internal.
    pub fn internal(detail: &str) -> Self {
        log::error!("Internal error: {detail}");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "Internal server error.",
        )
    }
}

fn trash_message(what: &str, value: &str) -> String {
    format!(
        "{what} `{value}` belongs to an account in the server Trash. Ask the server administrator to restore it, or wait until the 30-day retention period ends."
    )
}

impl From<DbError> for ApiError {
    fn from(err: DbError) -> Self {
        use StatusCode as S;
        match err {
            DbError::Validation(msg) => Self::new(S::BAD_REQUEST, "validation_error", msg),
            DbError::RegistrationClosed => Self::new(
                S::FORBIDDEN,
                ERR_CODE_REGISTRATION_CLOSED,
                "Account registration is disabled on this server.",
            ),
            DbError::UsernameTaken(name) => Self::new(
                S::CONFLICT,
                "username_taken",
                format!("Username `{name}` is already registered."),
            ),
            DbError::EmailTaken(email) => Self::new(
                S::CONFLICT,
                "email_taken",
                format!("An account with email `{email}` already exists."),
            ),
            DbError::AccountInTrash => Self::new(
                S::FORBIDDEN,
                ERR_CODE_ACCOUNT_IN_TRASH,
                "This account is in the server Trash and scheduled for permanent deletion. Ask the server administrator to restore it.",
            ),
            DbError::EmailInTrash(email) => Self::new(
                S::CONFLICT,
                ERR_CODE_EMAIL_IN_TRASH,
                trash_message("Email", &email),
            ),
            DbError::UsernameInTrash(name) => Self::new(
                S::CONFLICT,
                ERR_CODE_USERNAME_IN_TRASH,
                trash_message("Username", &name),
            ),
            DbError::TrashedUserExpired(name) => Self::new(
                S::GONE,
                "trashed_user_expired",
                format!("Trashed account `{name}` has expired and was permanently deleted."),
            ),
            DbError::InvalidCredentials => Self::new(
                S::UNAUTHORIZED,
                "invalid_credentials",
                "Invalid email, username or password.",
            ),
            DbError::IncorrectCurrentPassword => Self::new(
                S::BAD_REQUEST,
                "incorrect_current_password",
                "Current password is incorrect.",
            ),
            DbError::PasswordResetRequired => Self::new(
                S::FORBIDDEN,
                ERR_CODE_PASSWORD_RESET_REQUIRED,
                "Your password was reset on the server. Enter the recovery code from your administrator to choose a new password.",
            ),
            DbError::PasswordChangeRequired => Self::new(
                S::FORBIDDEN,
                ERR_CODE_PASSWORD_CHANGE_REQUIRED,
                "Temporary password verified. Choose a new password to finish signing in.",
            ),
            DbError::Unauthorized => Self::new(
                S::UNAUTHORIZED,
                "unauthorized",
                "Authentication token is missing, expired, or revoked.",
            ),
            DbError::UserNotFound(name) => Self::new(
                S::NOT_FOUND,
                "user_not_found",
                format!("User `{name}` was not found."),
            ),
            DbError::PayloadTooLarge {
                title,
                actual_bytes,
                limit_bytes,
            } => Self::new(
                S::PAYLOAD_TOO_LARGE,
                ERR_CODE_PAYLOAD_TOO_LARGE,
                format!(
                    "Notebook \"{title}\" ({} MiB) exceeds the server limit of {} MiB.",
                    actual_bytes.div_ceil(1024 * 1024),
                    limit_bytes / (1024 * 1024)
                ),
            ),
            err @ (DbError::SchemaTooNew { .. } | DbError::Storage(_)) => {
                Self::internal(&err.to_string())
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ApiErrorBody {
            code: self.code,
            message: self.message,
        };
        (self.status, Json(body)).into_response()
    }
}

/// Runs a database call on the blocking pool.
pub async fn blocking<T, F>(f: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, DbError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError::internal(&format!("worker task failed: {e}")))?
        .map_err(ApiError::from)
}

fn insert_static(headers: &mut HeaderMap, name: header::HeaderName, value: &'static str) {
    headers.insert(name, HeaderValue::from_static(value));
}

async fn cors_middleware(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let mut response = if req.method() == Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(req).await
    };
    let headers = response.headers_mut();
    if let Some(allowed) = state.config.cors.allow_origin(origin.as_deref())
        && let Ok(value) = HeaderValue::from_str(&allowed)
    {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
        insert_static(
            headers,
            header::ACCESS_CONTROL_ALLOW_METHODS,
            "GET, POST, OPTIONS",
        );
        insert_static(
            headers,
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            ALLOWED_HEADERS,
        );
        insert_static(headers, header::ACCESS_CONTROL_MAX_AGE, "86400");
    }
    insert_static(headers, header::VARY, "Origin");
    response
}

/// `nosniff`, `no-referrer`, `DENY` framing and `no-store` (responses carry tokens and
/// private notebooks).
async fn security_headers(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    insert_static(headers, header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    insert_static(headers, header::REFERRER_POLICY, "no-referrer");
    insert_static(headers, header::X_FRAME_OPTIONS, "DENY");
    insert_static(headers, header::CACHE_CONTROL, "no-store");
    response
}

fn timeout_for(path: &str) -> Duration {
    match path {
        "/api/v1/sync/push" => PUSH_TIMEOUT,
        "/api/v1/sync/wait" => WAIT_TIMEOUT,
        _ => REQUEST_TIMEOUT,
    }
}

async fn timeout_middleware(req: Request, next: Next) -> Response {
    let budget = timeout_for(req.uri().path());
    match tokio::time::timeout(budget, next.run(req)).await {
        Ok(response) => response,
        Err(_) => ApiError::new(
            StatusCode::REQUEST_TIMEOUT,
            "request_timeout",
            "The request took too long.",
        )
        .into_response(),
    }
}

pub fn build_router(state: AppState) -> Router {
    let body_limit = state.config.max_request_bytes;
    Router::new()
        .route("/api/v1/health", get(sync_routes::health))
        .route(
            "/api/v1/discovery/local-accounts",
            post(sync_routes::report_local_discovery),
        )
        .route("/api/v1/auth/register", post(auth::register))
        .route("/api/v1/auth/login", post(auth::login))
        .route(
            "/api/v1/auth/complete-password-reset",
            post(auth::complete_password_reset),
        )
        .route("/api/v1/auth/check-email", post(auth::check_email))
        .route("/api/v1/auth/change-email", post(auth::change_email))
        .route("/api/v1/auth/update-profile", post(auth::update_profile))
        .route("/api/v1/auth/change-password", post(auth::change_password))
        .route("/api/v1/auth/refresh", post(auth::refresh))
        .route("/api/v1/auth/logout", post(auth::logout))
        .route("/api/v1/auth/me", get(auth::me))
        .route("/api/v1/search", get(search::search))
        .route("/api/v1/sync/pull", get(sync_routes::sync_pull))
        .route("/api/v1/sync/wait", get(sync_routes::sync_wait))
        .route("/api/v1/sync/push", post(sync_routes::sync_push))
        .route(
            "/api/v1/sync/prune-to-local",
            post(sync_routes::sync_prune_to_local),
        )
        .layer(DefaultBodyLimit::max(body_limit))
        .layer(middleware::from_fn(timeout_middleware))
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            cors_middleware,
        ))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_blocks_after_budget() {
        let limiter = AuthRateLimiter::new(Duration::from_secs(60), 2);
        assert!(limiter.check_and_record("login:1").is_ok());
        assert!(limiter.check_and_record("login:1").is_ok());
        let err = limiter.check_and_record("login:1").unwrap_err();
        assert_eq!(err.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(err.code, ERR_CODE_RATE_LIMITED);
        assert!(limiter.check_and_record("login:2").is_ok());
    }

    #[test]
    fn storage_errors_do_not_leak_details() {
        let err = ApiError::from(DbError::Storage("disk /secret/path failed".to_string()));
        assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!err.message.contains("secret"));
    }

    #[test]
    fn discovery_is_off_by_default() {
        let registry = LocalDiscoveryRegistry::new(false);
        let report = LocalDiscoveryReport {
            client_id: "abc".to_string(),
            unsynced_local_accounts: 2,
            total_local_notebooks: 5,
        };
        assert_eq!(
            registry.record_report(&report).unwrap_err().status,
            StatusCode::NOT_FOUND
        );
        assert_eq!(registry.summary(), LocalDiscoverySummary::default());
        let on = LocalDiscoveryRegistry::new(true);
        assert_eq!(on.record_report(&report).unwrap().total_local_notebooks, 5);
    }

    #[test]
    fn timeouts_depend_on_route() {
        assert_eq!(timeout_for("/api/v1/auth/login"), REQUEST_TIMEOUT);
        assert_eq!(timeout_for("/api/v1/sync/push"), PUSH_TIMEOUT);
        assert!(timeout_for("/api/v1/sync/wait") > Duration::from_millis(MAX_WAIT_TIMEOUT_MS));
    }
}
