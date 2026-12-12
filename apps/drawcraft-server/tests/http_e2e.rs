//! End-to-end: the real sync client against a server on an ephemeral loopback port.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use drawcraft_doc::{Document, TextItem};
use drawcraft_server::ServerRuntime;
use drawcraft_server::config::ServerOptions;
use drawcraft_sync::{ActiveAccountSession, SyncError, SyncHttpClient};
use drawcraft_sync_protocol::{
    FEATURE_SYNC_WAIT, LocalNotebookChange, LoginRequest, RegisterRequest, SERVICE_NAME,
    SearchResponse, SyncPullResponse, SyncPushRequest, SyncWaitResponse, canonical_document_hash,
    canonical_document_hash_v2,
};

struct TestServer {
    runtime: Option<ServerRuntime>,
    dir: PathBuf,
}

impl TestServer {
    fn start(label: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("drawcraft_server_e2e_{label}_{nanos}"));
        let opts = ServerOptions::new(dir.clone(), "127.0.0.1:0".parse().unwrap());
        let runtime = ServerRuntime::start(opts).unwrap();
        Self {
            runtime: Some(runtime),
            dir,
        }
    }

    fn url(&self) -> String {
        self.runtime.as_ref().unwrap().base_url()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(rt) = self.runtime.take() {
            rt.stop().unwrap();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn register(client: &SyncHttpClient, url: &str, email: &str) -> ActiveAccountSession {
    client
        .register(
            url,
            &RegisterRequest {
                email: Some(email.to_string()),
                username: String::new(),
                password: "correct horse battery".to_string(),
                display_name: None,
                device_name: Some("e2e".to_string()),
            },
            "e2e",
        )
        .unwrap()
}

fn notebook(id: &str, text: &str) -> Document {
    let mut doc = Document::new(800, 600);
    doc.id = id.to_string();
    doc.title = "E2E".to_string();
    doc.updated_at_ms = 1_000;
    doc.texts.push(Arc::new(TextItem {
        text: text.to_string(),
        x: 40.0,
        y: 40.0,
        ..TextItem::default()
    }));
    doc
}

fn push_request(doc: &Document, base_version: u64) -> SyncPushRequest {
    SyncPushRequest {
        client_cursor: 0,
        device_name: "e2e".to_string(),
        changes: vec![LocalNotebookChange {
            notebook_id: doc.id.clone(),
            base_version,
            deleted: false,
            updated_at_ms: doc.updated_at_ms,
            deleted_at_ms: None,
            content_hash: canonical_document_hash(doc),
            body_hash: String::new(),
            meta_hash: String::new(),
            meta_updated_at_ms: doc.meta_updated_at_ms,
            document: Some(doc.clone()),
        }],
        folders: Vec::new(),
        studio_prefs: None,
        force_overwrite: false,
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .build(),
    )
}

#[test]
fn health_identifies_the_server_and_its_capabilities() {
    let server = TestServer::start("health");
    let info = SyncHttpClient::new().health(&server.url()).unwrap();
    assert_eq!(info.service, SERVICE_NAME);
    assert!(info.is_drawcraft_server());
    assert_eq!(info.hash_scheme, 3);
    assert!(info.supports(FEATURE_SYNC_WAIT));
    assert!(info.supports(drawcraft_sync_protocol::FEATURE_MERGE_V1));
    assert!(info.registration_open);
}

#[test]
fn pushed_notebooks_round_trip_with_matching_hashes() {
    let server = TestServer::start("roundtrip");
    let client = SyncHttpClient::new();
    let mut session = register(&client, &server.url(), "ada@example.org");
    let doc = notebook("nb-e2e", "hello server");

    let (pushed, _) = client
        .push_with_refresh(&mut session, &push_request(&doc, 0))
        .unwrap();
    assert!(pushed.conflicts.is_empty());
    let accepted = &pushed.accepted[0];
    assert_eq!(accepted.new_version, 1);

    let (pulled, _) = client.pull_with_refresh(&mut session, 0).unwrap();
    let record = &pulled.notebooks[0];
    let received = record.document.clone().unwrap();
    // The client acknowledges uploads by comparing these: they must agree.
    assert_eq!(accepted.content_hash, canonical_document_hash(&received));
    assert_eq!(record.content_hash, accepted.content_hash);
    assert_eq!(received.texts.len(), 1);
    assert_eq!(received.texts[0].text, "hello server");

    // A client without the scheme header (DrawCraft 1.0) gets scheme-2 hashes.
    let mut legacy = agent()
        .get(&format!("{}/api/v1/sync/pull?since=0", server.url()))
        .header("Authorization", &format!("Bearer {}", session.access_token))
        .call()
        .unwrap();
    assert_eq!(legacy.status().as_u16(), 200);
    let legacy: SyncPullResponse = legacy.body_mut().read_json().unwrap();
    assert_eq!(
        legacy.notebooks[0].content_hash,
        canonical_document_hash_v2(&received)
    );

    // A second device with a stale base version gets a conflict, not an overwrite.
    let stale = notebook("nb-e2e", "other device");
    let mut second = client
        .login(
            &server.url(),
            &LoginRequest {
                email: Some("ada@example.org".to_string()),
                username: String::new(),
                password: "correct horse battery".to_string(),
                device_name: None,
            },
            "second",
        )
        .unwrap();
    client
        .push_with_refresh(&mut session, &push_request(&notebook("nb-e2e", "v2"), 1))
        .unwrap();
    let (conflicted, _) = client
        .push_with_refresh(&mut second, &push_request(&stale, 1))
        .unwrap();
    assert_eq!(conflicted.conflicts.len(), 1);
    assert_eq!(conflicted.conflicts[0].server_record.version, 2);
}

#[test]
fn refresh_rotates_and_logout_ends_the_sign_in() {
    let server = TestServer::start("tokens");
    let client = SyncHttpClient::new();
    let session = register(&client, &server.url(), "bob@example.org");

    let rotated = client
        .refresh(&server.url(), &session.refresh_token, "e2e")
        .unwrap();
    assert_ne!(rotated.refresh_token, session.refresh_token);
    // The old refresh token is single-use.
    assert!(matches!(
        client.refresh(&server.url(), &session.refresh_token, "e2e"),
        Err(SyncError::Unauthorized(_))
    ));

    assert!(client.pull(&rotated, 0).is_ok());
    client.logout(&rotated).unwrap();
    assert!(matches!(
        client.pull(&rotated, 0),
        Err(SyncError::Unauthorized(_))
    ));
    assert!(matches!(
        client.refresh(&server.url(), &rotated.refresh_token, "e2e"),
        Err(SyncError::Unauthorized(_))
    ));
}

#[test]
fn sync_wait_wakes_on_push_and_times_out_otherwise() {
    let server = TestServer::start("wait");
    let client = SyncHttpClient::new();
    let mut session = register(&client, &server.url(), "cy@example.org");
    let url = server.url();
    let token = session.access_token.clone();

    let quiet_start = Instant::now();
    let mut quiet = agent()
        .get(&format!("{url}/api/v1/sync/wait?since=0&timeout_ms=1000"))
        .header("Authorization", &format!("Bearer {token}"))
        .call()
        .unwrap();
    let quiet: SyncWaitResponse = quiet.body_mut().read_json().unwrap();
    assert!(!quiet.changed);
    assert!(quiet_start.elapsed() >= Duration::from_millis(900));

    let waiter = std::thread::spawn(move || {
        let mut resp = agent()
            .get(&format!("{url}/api/v1/sync/wait?since=0&timeout_ms=20000"))
            .header("Authorization", &format!("Bearer {token}"))
            .call()
            .unwrap();
        resp.body_mut().read_json::<SyncWaitResponse>().unwrap()
    });
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    client
        .push_with_refresh(&mut session, &push_request(&notebook("nb-w", "wake"), 0))
        .unwrap();
    let woke = waiter.join().unwrap();
    assert!(woke.changed);
    assert!(woke.server_cursor >= 1);
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn second_device_long_poll_sees_a_push_within_a_second() {
    let server = TestServer::start("live");
    let client = SyncHttpClient::new();
    let mut device_a = register(&client, &server.url(), "dee@example.org");
    let device_b = client
        .login(
            &server.url(),
            &LoginRequest {
                email: Some("dee@example.org".to_string()),
                username: String::new(),
                password: "correct horse battery".to_string(),
                device_name: None,
            },
            "device-b",
        )
        .unwrap();
    let info = client.health(&server.url()).unwrap();
    assert!(drawcraft_sync::server_supports_live_wait(&info));

    let since = drawcraft_sync::RemoteWatermark::default();
    let waiter = std::thread::spawn(move || {
        let resp = SyncHttpClient::new()
            .wait(&device_b, since, 20_000)
            .unwrap();
        (resp, Instant::now())
    });
    // Let B's long poll reach the server before A pushes.
    std::thread::sleep(Duration::from_millis(300));
    let pushed_at = Instant::now();
    client
        .push_with_refresh(
            &mut device_a,
            &push_request(&notebook("nb-live", "live"), 0),
        )
        .unwrap();
    let (resp, woke_at) = waiter.join().unwrap();
    assert!(resp.changed);
    assert!(resp.server_cursor >= 1);
    assert!(woke_at.duration_since(pushed_at) < Duration::from_secs(1));
}

#[test]
fn responses_carry_security_and_cors_headers() {
    let server = TestServer::start("headers");
    let preflight = agent()
        .options(&format!("{}/api/v1/sync/pull", server.url()))
        .header("Origin", "http://localhost:5173")
        .header("Access-Control-Request-Method", "GET")
        .call()
        .unwrap();
    assert_eq!(preflight.status().as_u16(), 204);
    let headers = preflight.headers();
    assert_eq!(
        headers
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("*"),
        "a loopback server with no allowlist accepts any origin"
    );
    assert!(
        headers
            .get("access-control-allow-headers")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("X-DrawCraft-Hash-Scheme"))
    );
    let health = agent()
        .get(&format!("{}/api/v1/health", server.url()))
        .call()
        .unwrap();
    assert_eq!(
        health
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(
        health
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
}

#[test]
fn unauthenticated_sync_is_rejected() {
    let server = TestServer::start("unauth");
    let resp = agent()
        .get(&format!("{}/api/v1/sync/pull?since=0", server.url()))
        .header("Authorization", "Bearer dca_not_a_real_token")
        .call()
        .unwrap();
    assert_eq!(resp.status().as_u16(), 401);
}

#[test]
fn search_finds_text_in_own_notebooks_only_and_follows_changes() {
    let server = TestServer::start("search");
    let client = SyncHttpClient::new();
    let url = server.url();
    let mut ada = register(&client, &url, "ada@example.org");
    let bob = register(&client, &url, "bob@example.org");
    let doc = notebook("nb-search", "The mitochondria is the powerhouse");
    client
        .push_with_refresh(&mut ada, &push_request(&doc, 0))
        .unwrap();

    let ask = |token: &str, q: &str| {
        let mut response = agent()
            .get(&format!("{url}/api/v1/search?q={q}"))
            .header("Authorization", &format!("Bearer {token}"))
            .call()
            .unwrap();
        let status = response.status().as_u16();
        let body = response.body_mut().read_to_string().unwrap();
        (status, body)
    };
    let found = |token: &str, q: &str| {
        let (status, body) = ask(token, q);
        assert_eq!(status, 200, "{body}");
        serde_json::from_str::<SearchResponse>(&body).unwrap()
    };

    let info = SyncHttpClient::new().health(&url).unwrap();
    assert!(info.supports(drawcraft_sync_protocol::FEATURE_SEARCH));

    let answer = found(&ada.access_token, "MITOCHONDRIA");
    assert!(answer.complete && !answer.more);
    assert_eq!(answer.hits.len(), 1);
    let hit = &answer.hits[0];
    assert_eq!(hit.anchor.notebook_id, "nb-search");
    assert_eq!((hit.anchor.page, hit.source.as_str()), (0, "text"));
    assert_eq!(hit.anchor.char_span, Some([4, 16]));
    assert!(hit.snippet.contains("powerhouse"));

    // Another account sees nothing of it, and nobody searches without signing in.
    assert!(found(&bob.access_token, "mitochondria").hits.is_empty());
    assert_eq!(ask("not-a-token", "mitochondria").0, 401);
    assert_eq!(ask(&ada.access_token, "%20").0, 400);

    // A changed notebook is read again.
    let mut changed = notebook("nb-search", "Ribosomes build proteins");
    changed.updated_at_ms = 2_000;
    client
        .push_with_refresh(&mut ada, &push_request(&changed, 1))
        .unwrap();
    assert!(found(&ada.access_token, "mitochondria").hits.is_empty());
    assert_eq!(found(&ada.access_token, "ribosomes").hits.len(), 1);
}
