//! Validated server configuration and the `server_meta.json` identity file.

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use drawcraft_sync_protocol::{PROTOCOL_VERSION, now_unix_ms};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8787";
pub const DEFAULT_DATA_DIR: &str = "drawcraft-server-data";
pub const DEFAULT_ACCESS_TTL_HOURS: u64 = 24;
pub const DEFAULT_REFRESH_TTL_DAYS: u64 = 30;
pub const DEFAULT_MAX_NOTEBOOK_MB: usize = 128;
pub const DB_FILE_NAME: &str = "drawcraft.redb";
const SERVER_META_FILE: &str = "server_meta.json";
const MIB: usize = 1024 * 1024;

/// Which browser origins may call the API (`Access-Control-Allow-Origin`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CorsPolicy {
    /// `*`: only used when the server is bound to a loopback address.
    AnyOrigin,
    /// Only the listed origins (scheme, host and optional port, no trailing slash).
    Allowlist(Vec<String>),
}

impl CorsPolicy {
    /// Returns the `Access-Control-Allow-Origin` value for a request `origin`, if allowed.
    pub fn allow_origin(&self, origin: Option<&str>) -> Option<String> {
        match self {
            Self::AnyOrigin => Some("*".to_string()),
            Self::Allowlist(list) => {
                let origin = normalize_origin(origin?)?;
                list.iter().find(|o| **o == origin).cloned()
            }
        }
    }
}

/// Raw operator options before validation and clamping.
#[derive(Clone, Debug)]
pub struct ServerOptions {
    pub data_dir: PathBuf,
    pub bind_addr: SocketAddr,
    pub registration_open: bool,
    pub access_ttl_hours: u64,
    pub refresh_ttl_days: u64,
    pub max_notebook_mb: usize,
    /// Explicit browser origins; empty means "loopback: any origin, otherwise none".
    pub cors_origins: Vec<String>,
    /// Whether `POST /auth/check-email` answers (it reveals whether an account exists).
    pub email_check_enabled: bool,
    /// Whether clients may report aggregate counts of unsynced local accounts.
    pub local_discovery: bool,
}

impl ServerOptions {
    /// Default options for `data_dir` and `bind_addr`.
    pub fn new(data_dir: PathBuf, bind_addr: SocketAddr) -> Self {
        Self {
            data_dir,
            bind_addr,
            registration_open: true,
            access_ttl_hours: DEFAULT_ACCESS_TTL_HOURS,
            refresh_ttl_days: DEFAULT_REFRESH_TTL_DAYS,
            max_notebook_mb: DEFAULT_MAX_NOTEBOOK_MB,
            cors_origins: Vec::new(),
            email_check_enabled: true,
            local_discovery: false,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub data_dir: PathBuf,
    pub bind_addr: SocketAddr,
    pub registration_open: bool,
    pub access_token_ttl_ms: i64,
    pub refresh_token_ttl_ms: i64,
    pub max_notebook_bytes: usize,
    /// HTTP body limit: JSON carries binary payloads base64-encoded, so it is larger than
    /// `max_notebook_bytes`.
    pub max_request_bytes: usize,
    pub cors: CorsPolicy,
    pub email_check_enabled: bool,
    pub local_discovery: bool,
}

impl ServerConfig {
    /// Builds a validated [`ServerConfig`] with clamped lifetimes and payload bounds.
    pub fn from_options(opts: ServerOptions) -> Result<Self, String> {
        let access_hours = opts.access_ttl_hours.clamp(1, 24 * 365);
        let refresh_days = opts.refresh_ttl_days.clamp(1, 3650);
        let max_nb_mb = opts.max_notebook_mb.clamp(1, 512);
        let max_notebook_bytes = max_nb_mb.saturating_mul(MIB);
        let max_request_bytes = max_notebook_bytes.saturating_mul(2).saturating_add(MIB);
        let cors = cors_policy(opts.bind_addr, &opts.cors_origins)?;
        Ok(Self {
            data_dir: opts.data_dir,
            bind_addr: opts.bind_addr,
            registration_open: opts.registration_open,
            access_token_ttl_ms: hours_to_ms(access_hours),
            refresh_token_ttl_ms: hours_to_ms(refresh_days.saturating_mul(24)),
            max_notebook_bytes,
            max_request_bytes,
            cors,
            email_check_enabled: opts.email_check_enabled,
            local_discovery: opts.local_discovery,
        })
    }

    pub fn db_path(&self) -> PathBuf {
        db_path_in(&self.data_dir)
    }
}

fn hours_to_ms(hours: u64) -> i64 {
    i64::try_from(hours)
        .unwrap_or(i64::MAX)
        .saturating_mul(3_600_000)
}

/// Path of the redb database inside `data_dir`.
pub fn db_path_in(data_dir: &Path) -> PathBuf {
    data_dir.join(DB_FILE_NAME)
}

fn cors_policy(bind: SocketAddr, raw_origins: &[String]) -> Result<CorsPolicy, String> {
    let loopback = bind.ip().is_loopback();
    let mut list = Vec::new();
    for raw in raw_origins
        .iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if raw == "*" {
            if !loopback {
                return Err(
                    "`--cors-origin *` is only allowed when the server is bound to a loopback address; list the exact origins instead."
                        .to_string(),
                );
            }
            return Ok(CorsPolicy::AnyOrigin);
        }
        let origin = normalize_origin(raw).ok_or_else(|| {
            format!("invalid CORS origin `{raw}` (expected e.g. https://example.org)")
        })?;
        if !list.contains(&origin) {
            list.push(origin);
        }
    }
    if list.is_empty() && loopback {
        return Ok(CorsPolicy::AnyOrigin);
    }
    Ok(CorsPolicy::Allowlist(list))
}

/// Normalizes `scheme://host[:port]` (lowercase, no path, no trailing slash).
pub fn normalize_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))?;
    if rest.is_empty()
        || rest.len() > 253
        || !rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
    {
        return None;
    }
    Some(lower)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerMeta {
    pub server_id: String,
    pub created_at_ms: i64,
    pub protocol_version: u32,
}

/// Ensures `data_dir` exists and loads or initializes `server_meta.json`.
pub fn ensure_data_dir_and_meta(data_dir: &Path) -> Result<ServerMeta, String> {
    fs::create_dir_all(data_dir).map_err(|err| {
        format!(
            "failed to create server data directory `{}`: {err}",
            data_dir.display()
        )
    })?;

    let meta_path = data_dir.join(SERVER_META_FILE);
    if meta_path.exists() {
        let raw = fs::read_to_string(&meta_path)
            .map_err(|err| format!("failed to read `{}`: {err}", meta_path.display()))?;
        return serde_json::from_str(&raw)
            .map_err(|err| format!("invalid `{}`: {err}", meta_path.display()));
    }

    let meta = ServerMeta {
        server_id: Uuid::new_v4().to_string(),
        created_at_ms: now_unix_ms(),
        protocol_version: PROTOCOL_VERSION,
    };
    let json = serde_json::to_string_pretty(&meta)
        .map_err(|err| format!("failed to serialize server metadata: {err}"))?;
    fs::write(&meta_path, json.as_bytes())
        .map_err(|err| format!("failed to write `{}`: {err}", meta_path.display()))?;
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(bind: &str, origins: &[&str]) -> ServerOptions {
        let mut o = ServerOptions::new(PathBuf::from("x"), bind.parse().unwrap());
        o.cors_origins = origins.iter().map(|s| (*s).to_string()).collect();
        o
    }

    #[test]
    fn ranges_are_clamped() {
        let mut o = opts("127.0.0.1:8787", &[]);
        o.access_ttl_hours = 0;
        o.refresh_ttl_days = 99_999;
        o.max_notebook_mb = 10_000;
        let cfg = ServerConfig::from_options(o).unwrap();
        assert_eq!(cfg.access_token_ttl_ms, 3_600_000);
        assert_eq!(cfg.refresh_token_ttl_ms, 3650 * 86_400_000);
        assert_eq!(cfg.max_notebook_bytes, 512 * MIB);
        assert!(cfg.max_request_bytes > cfg.max_notebook_bytes);
    }

    #[test]
    fn wildcard_cors_only_on_loopback() {
        let local = ServerConfig::from_options(opts("127.0.0.1:8787", &[]));
        assert_eq!(local.map(|c| c.cors).ok(), Some(CorsPolicy::AnyOrigin));
        let lan = ServerConfig::from_options(opts("0.0.0.0:8787", &[]));
        assert_eq!(
            lan.map(|c| c.cors).ok(),
            Some(CorsPolicy::Allowlist(Vec::new()))
        );
        assert!(ServerConfig::from_options(opts("0.0.0.0:8787", &["*"])).is_err());
        let listed = ServerConfig::from_options(opts(
            "0.0.0.0:8787",
            &["https://Notes.Example.org/", "http://10.0.0.5:8080"],
        ));
        let cors = listed.map(|c| c.cors).ok();
        assert_eq!(
            cors,
            Some(CorsPolicy::Allowlist(vec![
                "https://notes.example.org".to_string(),
                "http://10.0.0.5:8080".to_string()
            ]))
        );
        assert!(ServerConfig::from_options(opts("0.0.0.0:8787", &["notes.example.org"])).is_err());
    }

    #[test]
    fn allowlist_matches_exact_origin_only() {
        let policy = CorsPolicy::Allowlist(vec!["https://notes.example.org".to_string()]);
        assert_eq!(
            policy.allow_origin(Some("https://notes.example.org")),
            Some("https://notes.example.org".to_string())
        );
        assert_eq!(policy.allow_origin(Some("https://evil.example.org")), None);
        assert_eq!(policy.allow_origin(None), None);
        assert_eq!(
            CorsPolicy::AnyOrigin.allow_origin(None),
            Some("*".to_string())
        );
    }
}
