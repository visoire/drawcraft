//! Live sync over long polling (`GET /api/v1/sync/wait`): capability detection, the watched
//! watermark and retry backoff. Pure logic shared by the desktop worker and the web host.

use drawcraft_sync_protocol::{FEATURE_SYNC_WAIT, ServerInfoResponse};

/// First retry delay after a failed wait.
pub const LIVE_WAIT_MIN_BACKOFF_MS: u64 = 1_000;
/// Longest retry delay after repeated failures.
pub const LIVE_WAIT_MAX_BACKOFF_MS: u64 = 60_000;
/// Extra time a client allows beyond the requested wait before treating the request as hung.
pub const LIVE_WAIT_TRANSPORT_SLACK_MS: u64 = 5_000;

/// `true` when the server is a DrawCraft server that answers `/sync/wait`. Servers without
/// the capability keep the regular polling schedule.
pub fn server_supports_live_wait(info: &ServerInfoResponse) -> bool {
    info.is_drawcraft_server() && info.supports(FEATURE_SYNC_WAIT)
}

/// The account state a client has already applied: server cursor and preferences version.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RemoteWatermark {
    pub cursor: u64,
    pub prefs_version: u64,
}

impl RemoteWatermark {
    /// Query string for `GET /api/v1/sync/wait`.
    pub fn wait_query(self, timeout_ms: u64) -> String {
        format!(
            "since={}&prefs_version={}&timeout_ms={timeout_ms}",
            self.cursor, self.prefs_version
        )
    }
}

/// Exponential retry delay (1 s doubling to 60 s) with +-20 % jitter, so many clients that
/// lost the server at the same moment do not reconnect in lockstep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LiveWaitBackoff {
    failures: u32,
}

impl LiveWaitBackoff {
    pub fn reset(&mut self) {
        self.failures = 0;
    }

    pub fn failures(self) -> u32 {
        self.failures
    }

    /// Records a failure and returns the delay before the next attempt.
    /// `jitter_permille` (0..=1000) picks a point in the +-20 % band.
    pub fn next_delay_ms(&mut self, jitter_permille: u16) -> u64 {
        let exponent = self.failures.min(6);
        self.failures = self.failures.saturating_add(1);
        let base = (LIVE_WAIT_MIN_BACKOFF_MS << exponent).min(LIVE_WAIT_MAX_BACKOFF_MS);
        let jitter = u64::from(jitter_permille.min(1000));
        let factor_permille = 800 + jitter * 400 / 1000;
        (base * factor_permille / 1000).clamp(LIVE_WAIT_MIN_BACKOFF_MS, LIVE_WAIT_MAX_BACKOFF_MS)
    }
}

/// Maps one random byte to a jitter in permille.
pub fn jitter_permille_from_byte(byte: u8) -> u16 {
    // 255 * 1000 does not fit in u16: compute in u32 (result is at most 1000).
    u16::try_from(u32::from(byte) * 1000 / 255).unwrap_or(1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use drawcraft_sync_protocol::{
        FEATURE_PRUNE_TO_LOCAL, LocalDiscoverySummary, SERVICE_NAME, ServerInfoResponse,
    };

    fn info(service: &str, features: &[&str]) -> ServerInfoResponse {
        ServerInfoResponse {
            status: "ok".to_string(),
            service: service.to_string(),
            version: "1.1.0".to_string(),
            protocol_version: 1,
            registration_open: true,
            storage_engine: "redb".to_string(),
            max_notebook_bytes: 1,
            local_discovery: LocalDiscoverySummary::default(),
            hash_scheme: 3,
            features: features.iter().map(|f| (*f).to_string()).collect(),
        }
    }

    #[test]
    fn live_wait_needs_a_drawcraft_server_with_the_capability() {
        assert!(server_supports_live_wait(&info(
            SERVICE_NAME,
            &[FEATURE_SYNC_WAIT]
        )));
        // Older servers without `features` fall back to polling.
        assert!(!server_supports_live_wait(&info(SERVICE_NAME, &[])));
        assert!(!server_supports_live_wait(&info(
            SERVICE_NAME,
            &[FEATURE_PRUNE_TO_LOCAL]
        )));
        assert!(!server_supports_live_wait(&info(
            "other-server",
            &[FEATURE_SYNC_WAIT]
        )));
        let legacy: ServerInfoResponse = serde_json::from_str(
            r#"{"status":"ok","service":"drawcraft-server","version":"1.0.0","protocol_version":1,
                "registration_open":true,"storage_engine":"redb","max_notebook_bytes":1}"#,
        )
        .unwrap();
        assert!(!server_supports_live_wait(&legacy));
    }

    #[test]
    fn backoff_doubles_with_jitter_and_caps_at_sixty_seconds() {
        let mut b = LiveWaitBackoff::default();
        assert_eq!(b.next_delay_ms(500), 1_000);
        assert_eq!(b.next_delay_ms(500), 2_000);
        assert_eq!(b.next_delay_ms(500), 4_000);
        for _ in 0..10 {
            b.next_delay_ms(500);
        }
        assert_eq!(b.next_delay_ms(1000), 60_000);
        assert_eq!(b.next_delay_ms(0), 48_000);
        b.reset();
        assert_eq!(b.failures(), 0);
        // Jitter never leaves the 1..60 s window.
        assert_eq!(b.next_delay_ms(0), 1_000);
    }

    #[test]
    fn wait_query_carries_the_watermark() {
        let w = RemoteWatermark {
            cursor: 7,
            prefs_version: 2,
        };
        assert_eq!(
            w.wait_query(20_000),
            "since=7&prefs_version=2&timeout_ms=20000"
        );
        assert_eq!(jitter_permille_from_byte(255), 1000);
        assert_eq!(jitter_permille_from_byte(0), 0);
    }
}
