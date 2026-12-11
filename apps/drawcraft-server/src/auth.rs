//! Account endpoints and request extractors (Bearer session, client hash scheme, peer IP).

use std::net::SocketAddr;

use axum::Json;
use axum::extract::{ConnectInfo, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use drawcraft_sync_protocol::{
    AuthResponse, ChangeEmailRequest, ChangePasswordRequest, CheckEmailRequest, CheckEmailResponse,
    CompletePasswordResetRequest, HASH_SCHEME_HEADER, LoginRequest, LogoutRequest, RefreshRequest,
    RegisterRequest, UpdateProfileRequest, UserProfile,
};

use crate::app::{ApiError, AppState, blocking};
use crate::db::users::{Credentials, Registration, ResetCompletion};
use crate::db::{AuthenticatedSession, HashSchemeView};

/// The signed-in account behind a valid Bearer access token.
pub struct AuthenticatedUser(pub AuthenticatedSession);

impl AuthenticatedUser {
    pub fn user_id(&self) -> &str {
        &self.0.profile.user_id
    }
}

fn bearer_token(parts: &Parts) -> Option<String> {
    let value = parts.headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.trim().split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim().to_string())
}

fn unauthorized() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "Authentication token is missing, expired, or revoked.",
    )
}

impl FromRequestParts<AppState> for AuthenticatedUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let token = bearer_token(parts).ok_or_else(unauthorized)?;
        let db = state.db.clone();
        let session = blocking(move || db.authenticate_access_token(&token)).await?;
        Ok(Self(session))
    }
}

/// Hash scheme announced by the client (`X-DrawCraft-Hash-Scheme`).
pub struct ClientHashScheme(pub HashSchemeView);

impl<S: Send + Sync> FromRequestParts<S> for ClientHashScheme {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let raw = parts
            .headers
            .get(HASH_SCHEME_HEADER)
            .and_then(|v| v.to_str().ok());
        Ok(Self(HashSchemeView::from_header(raw)))
    }
}

/// Peer address used as rate-limit key (`unknown` when the transport supplies none).
pub struct ClientIp(pub String);

impl<S: Send + Sync> FromRequestParts<S> for ClientIp {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map_or_else(|| "unknown".to_string(), |c| c.0.ip().to_string());
        Ok(Self(ip))
    }
}

/// Charges one attempt to the client address and, when given, to the account identifier,
/// so neither one client nor many clients can hammer a single account.
fn rate_limit(
    state: &AppState,
    action: &str,
    ip: &ClientIp,
    identifier: Option<&str>,
) -> Result<(), ApiError> {
    state
        .rate_limiter
        .check_and_record(&format!("{action}:ip:{}", ip.0))?;
    if let Some(id) = identifier.map(str::trim).filter(|s| !s.is_empty()) {
        state
            .rate_limiter
            .check_and_record(&format!("{action}:id:{}", id.to_lowercase()))?;
    }
    Ok(())
}

fn login_identifier<'a>(email: Option<&'a str>, username: &'a str) -> &'a str {
    email.filter(|e| !e.trim().is_empty()).unwrap_or(username)
}

pub async fn register(
    State(state): State<AppState>,
    ip: ClientIp,
    Json(req): Json<RegisterRequest>,
) -> Result<Json<AuthResponse>, ApiError> {
    rate_limit(&state, "register", &ip, None)?;
    let (db, open, ttls) = (
        state.db.clone(),
        state.config.registration_open,
        state.token_ttls(),
    );
    let auth = blocking(move || {
        db.register_user(
            &Registration {
                email: req.email.as_deref(),
                username: &req.username,
                password: &req.password,
                display_name: req.display_name.as_deref(),
                device_name: req.device_name.as_deref(),
            },
            open,
            ttls,
        )
    })
    .await?;
    log::info!("Account registered: {}", auth.user.user_id);
    Ok(Json(auth))
}

pub async fn login(
    State(state): State<AppState>,
    ip: ClientIp,
    Json(req): Json<LoginRequest>,
) -> Result<Json<AuthResponse>, ApiError> {
    rate_limit(
        &state,
        "login",
        &ip,
        Some(login_identifier(req.email.as_deref(), &req.username)),
    )?;
    let (db, ttls) = (state.db.clone(), state.token_ttls());
    let auth = blocking(move || {
        db.login_user(
            &Credentials {
                email: req.email.as_deref(),
                username: &req.username,
                password: &req.password,
                device_name: req.device_name.as_deref(),
            },
            ttls,
        )
    })
    .await?;
    Ok(Json(auth))
}

pub async fn complete_password_reset(
    State(state): State<AppState>,
    ip: ClientIp,
    Json(req): Json<CompletePasswordResetRequest>,
) -> Result<Json<AuthResponse>, ApiError> {
    rate_limit(
        &state,
        "reset",
        &ip,
        Some(login_identifier(req.email.as_deref(), &req.username)),
    )?;
    let (db, ttls) = (state.db.clone(), state.token_ttls());
    let auth = blocking(move || {
        db.complete_password_reset(
            &ResetCompletion {
                email: req.email.as_deref(),
                username: &req.username,
                recovery_code: &req.recovery_code,
                new_password: &req.new_password,
                device_name: req.device_name.as_deref(),
            },
            ttls,
        )
    })
    .await?;
    Ok(Json(auth))
}

pub async fn check_email(
    State(state): State<AppState>,
    ip: ClientIp,
    Json(req): Json<CheckEmailRequest>,
) -> Result<Json<CheckEmailResponse>, ApiError> {
    if !state.config.email_check_enabled {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "Email lookup is disabled on this server.",
        ));
    }
    rate_limit(&state, "check-email", &ip, None)?;
    let (db, open) = (state.db.clone(), state.config.registration_open);
    let resp = blocking(move || db.check_email_exists(&req.email, open)).await?;
    Ok(Json(resp))
}

pub async fn change_email(
    State(state): State<AppState>,
    ip: ClientIp,
    user: AuthenticatedUser,
    Json(req): Json<ChangeEmailRequest>,
) -> Result<Json<UserProfile>, ApiError> {
    rate_limit(&state, "change-email", &ip, Some(user.user_id()))?;
    let db = state.db.clone();
    let user_id = user.user_id().to_string();
    let profile =
        blocking(move || db.change_email(&user_id, &req.current_password, &req.new_email)).await?;
    Ok(Json(profile))
}

pub async fn update_profile(
    State(state): State<AppState>,
    user: AuthenticatedUser,
    Json(req): Json<UpdateProfileRequest>,
) -> Result<Json<UserProfile>, ApiError> {
    let db = state.db.clone();
    let user_id = user.user_id().to_string();
    let profile = blocking(move || {
        db.update_profile(
            &user_id,
            req.username.as_deref(),
            req.display_name.as_deref(),
        )
    })
    .await?;
    Ok(Json(profile))
}

pub async fn change_password(
    State(state): State<AppState>,
    ip: ClientIp,
    user: AuthenticatedUser,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<Json<UserProfile>, ApiError> {
    rate_limit(&state, "change-password", &ip, Some(user.user_id()))?;
    let db = state.db.clone();
    let AuthenticatedUser(session) = user;
    let profile = blocking(move || {
        db.change_password(
            &session.profile.user_id,
            &session.family_id,
            &req.current_password,
            &req.new_password,
        )
    })
    .await?;
    Ok(Json(profile))
}

pub async fn refresh(
    State(state): State<AppState>,
    ip: ClientIp,
    Json(req): Json<RefreshRequest>,
) -> Result<Json<AuthResponse>, ApiError> {
    rate_limit(&state, "refresh", &ip, None)?;
    let (db, ttls) = (state.db.clone(), state.token_ttls());
    let auth = blocking(move || db.refresh_session(&req.refresh_token, ttls)).await?;
    Ok(Json(auth))
}

/// Ends the presented sign-in. Always succeeds, so a client can forget its tokens even if
/// they were already revoked.
pub async fn logout(
    State(state): State<AppState>,
    parts: AccessTokenHeader,
    Json(req): Json<LogoutRequest>,
) -> Result<StatusCode, ApiError> {
    let db = state.db.clone();
    let access = parts.0;
    blocking(move || db.logout(access.as_deref(), req.refresh_token.as_deref())).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The raw Bearer token, if any, without validating it.
pub struct AccessTokenHeader(pub Option<String>);

impl<S: Send + Sync> FromRequestParts<S> for AccessTokenHeader {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        Ok(Self(bearer_token(parts)))
    }
}

pub async fn me(user: AuthenticatedUser) -> Json<UserProfile> {
    Json(user.0.profile)
}
