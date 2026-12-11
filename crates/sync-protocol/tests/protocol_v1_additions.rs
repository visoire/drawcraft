//! Protocol v1 stays additive: new fields default when absent, old readers ignore them.

use drawcraft_sync_protocol::{
    DEFAULT_WAIT_TIMEOUT_MS, FEATURE_MERGE_V1, FEATURE_SYNC_WAIT, HASH_SCHEME,
    LocalDiscoverySummary, MAX_WAIT_TIMEOUT_MS, MIN_WAIT_TIMEOUT_MS, PROTOCOL_VERSION,
    SERVICE_NAME, ServerInfoResponse, SyncWaitResponse, clamp_wait_timeout_ms,
};
use serde::Deserialize;

fn current_info() -> ServerInfoResponse {
    ServerInfoResponse {
        status: "ok".to_string(),
        service: SERVICE_NAME.to_string(),
        version: "1.1.0".to_string(),
        protocol_version: PROTOCOL_VERSION,
        registration_open: true,
        storage_engine: "redb".to_string(),
        max_notebook_bytes: 64 * 1024 * 1024,
        local_discovery: LocalDiscoverySummary::default(),
        hash_scheme: HASH_SCHEME,
        features: vec![FEATURE_SYNC_WAIT.to_string(), FEATURE_MERGE_V1.to_string()],
    }
}

#[test]
fn old_server_info_without_new_fields_still_parses() {
    let old = serde_json::json!({
        "status": "ok",
        "service": "drawcraft-server",
        "version": "1.0.0",
        "protocol_version": 1,
        "registration_open": false,
        "storage_engine": "redb",
        "max_notebook_bytes": 1024
    });
    let info: ServerInfoResponse = serde_json::from_value(old).unwrap();
    assert_eq!(info.hash_scheme, 2, "missing hash_scheme means scheme 2");
    assert!(info.features.is_empty());
    assert!(!info.supports(FEATURE_SYNC_WAIT));
    assert!(info.is_drawcraft_server());
}

#[test]
fn new_server_info_roundtrips_and_reports_capabilities() {
    let info = current_info();
    let json = serde_json::to_string(&info).unwrap();
    let back: ServerInfoResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(back, info);
    assert!(back.supports(FEATURE_SYNC_WAIT));
    assert!(!back.supports("unknown_feature"));
}

/// The v1.0.0 shape of the struct; serde ignores unknown fields by default.
#[derive(Deserialize)]
struct V100ServerInfo {
    status: String,
    service: String,
    protocol_version: u32,
    max_notebook_bytes: usize,
}

#[test]
fn v1_0_0_reader_ignores_new_fields() {
    let json = serde_json::to_string(&current_info()).unwrap();
    let old: V100ServerInfo = serde_json::from_str(&json).unwrap();
    assert_eq!(old.status, "ok");
    assert_eq!(old.service, SERVICE_NAME);
    assert_eq!(old.protocol_version, 1);
    assert_eq!(old.max_notebook_bytes, 64 * 1024 * 1024);
}

#[test]
fn foreign_service_is_not_a_drawcraft_server() {
    let mut info = current_info();
    info.service = "other-sync-server".to_string();
    assert!(!info.is_drawcraft_server());
}

#[test]
fn wait_response_defaults_prefs_version_and_timeouts_clamp() {
    let wait: SyncWaitResponse =
        serde_json::from_str(r#"{"changed":true,"server_cursor":9}"#).unwrap();
    assert_eq!(
        wait,
        SyncWaitResponse {
            changed: true,
            server_cursor: 9,
            prefs_version: 0
        }
    );
    assert_eq!(clamp_wait_timeout_ms(None), DEFAULT_WAIT_TIMEOUT_MS);
    assert_eq!(clamp_wait_timeout_ms(Some(0)), MIN_WAIT_TIMEOUT_MS);
    assert_eq!(clamp_wait_timeout_ms(Some(u64::MAX)), MAX_WAIT_TIMEOUT_MS);
    assert_eq!(clamp_wait_timeout_ms(Some(5_000)), 5_000);
}
