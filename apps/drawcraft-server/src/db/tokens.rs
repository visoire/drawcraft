//! Access/refresh tokens: 256-bit random secrets stored only as SHA-256 hashes.
//!
//! Refresh tokens rotate on every use. A rotated token stays in the table (marked
//! `rotated_at_ms`) until it expires so that a replay of it is detected: the whole token
//! family (one sign-in on one device) is then revoked.

use drawcraft_sync_protocol::{AuthResponse, UserProfile, bytes_to_hex, now_unix_ms, sha256_hex};
use redb::{ReadableDatabase, ReadableTable, Table};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::schema::{ACCESS_TOKENS, REFRESH_TOKENS, USERS};
use super::{DbError, ServerDb, TokenTtls, UserRow, from_json, to_json};

/// Upper bound for presented token strings (ours are 68 characters).
const MAX_TOKEN_LEN: usize = 256;
/// Live (not yet rotated) refresh tokens kept per user; older sessions are dropped.
pub(crate) const MAX_SESSIONS_PER_USER: usize = 64;
/// A rotated refresh token presented again within this window is rejected without revoking
/// its family (two requests of the same client racing each other).
const REFRESH_REUSE_GRACE_MS: i64 = 30_000;

/// The account and token family behind a valid access token.
#[derive(Clone, Debug)]
pub struct AuthenticatedSession {
    pub profile: UserProfile,
    pub family_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AccessTokenRow {
    user_id: String,
    #[serde(default)]
    family_id: String,
    created_at_ms: i64,
    expires_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RefreshTokenRow {
    user_id: String,
    device_name: String,
    #[serde(default)]
    family_id: String,
    created_at_ms: i64,
    expires_at_ms: i64,
    #[serde(default)]
    rotated_at_ms: Option<i64>,
}

type StrTable<'t> = Table<'t, &'static str, &'static str>;

/// Mutable token tables of one write transaction.
pub(crate) struct TokenTables<'a, 't> {
    pub access: &'a mut StrTable<'t>,
    pub refresh: &'a mut StrTable<'t>,
}

/// Hash of a presented token, or `None` for empty/oversized input.
pub(crate) fn presented_token_hash(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TOKEN_LEN {
        return None;
    }
    Some(sha256_hex(trimmed.as_bytes()))
}

fn generate_secret_token(prefix: &str) -> Result<String, DbError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| DbError::Storage(format!("CSPRNG failure generating token: {e}")))?;
    Ok(format!("{prefix}_{}", bytes_to_hex(&bytes)))
}

/// Issues a fresh access/refresh pair. `family_id` continues an existing sign-in on refresh.
pub(crate) fn issue_tokens(
    user: &UserRow,
    device_name: &str,
    family_id: Option<&str>,
    ttls: TokenTtls,
    tables: &mut TokenTables<'_, '_>,
) -> Result<AuthResponse, DbError> {
    let now = now_unix_ms();
    let family_id = family_id.map_or_else(|| Uuid::new_v4().to_string(), str::to_string);
    let access_token = generate_secret_token("dca")?;
    let refresh_token = generate_secret_token("dcr")?;
    let expires_at_ms = now.saturating_add(ttls.access_ttl_ms);
    let refresh_expires_at_ms = now.saturating_add(ttls.refresh_ttl_ms);

    let access_row = AccessTokenRow {
        user_id: user.user_id.clone(),
        family_id: family_id.clone(),
        created_at_ms: now,
        expires_at_ms,
    };
    let refresh_row = RefreshTokenRow {
        user_id: user.user_id.clone(),
        device_name: device_name.to_string(),
        family_id,
        created_at_ms: now,
        expires_at_ms: refresh_expires_at_ms,
        rotated_at_ms: None,
    };
    let access_hash = sha256_hex(access_token.as_bytes());
    let refresh_hash = sha256_hex(refresh_token.as_bytes());
    tables
        .access
        .insert(access_hash.as_str(), to_json(&access_row)?.as_str())?;
    tables
        .refresh
        .insert(refresh_hash.as_str(), to_json(&refresh_row)?.as_str())?;

    Ok(AuthResponse {
        access_token,
        refresh_token,
        expires_at_ms,
        refresh_expires_at_ms,
        user: user.to_profile(),
    })
}

/// Drops expired tokens of `user_id` and caps its live sessions at [`MAX_SESSIONS_PER_USER`]
/// (oldest first, together with their access tokens).
pub(crate) fn prune_user_tokens(
    tables: &mut TokenTables<'_, '_>,
    user_id: &str,
    now: i64,
) -> Result<(), DbError> {
    let mut remove_refresh = Vec::new();
    let mut live: Vec<(i64, String, String)> = Vec::new();
    for item in tables.refresh.iter()? {
        let (k, v) = item?;
        let row: RefreshTokenRow = from_json(v.value())?;
        if row.user_id != user_id {
            continue;
        }
        if row.expires_at_ms <= now {
            remove_refresh.push(k.value().to_string());
        } else if row.rotated_at_ms.is_none() {
            live.push((row.created_at_ms, k.value().to_string(), row.family_id));
        }
    }
    let mut dropped_families = Vec::new();
    if live.len() >= MAX_SESSIONS_PER_USER {
        live.sort_by_key(|(created, _, _)| *created);
        let excess = live.len() + 1 - MAX_SESSIONS_PER_USER;
        for (_, key, family) in live.into_iter().take(excess) {
            remove_refresh.push(key);
            dropped_families.push(family);
        }
    }
    for key in remove_refresh {
        tables.refresh.remove(key.as_str())?;
    }
    let mut remove_access = Vec::new();
    for item in tables.access.iter()? {
        let (k, v) = item?;
        let row: AccessTokenRow = from_json(v.value())?;
        if row.user_id == user_id
            && (row.expires_at_ms <= now || dropped_families.contains(&row.family_id))
        {
            remove_access.push(k.value().to_string());
        }
    }
    for key in remove_access {
        tables.access.remove(key.as_str())?;
    }
    Ok(())
}

/// Revokes every token of `user_id`, except the family `keep_family` when given.
pub(crate) fn revoke_user_tokens(
    tables: &mut TokenTables<'_, '_>,
    user_id: &str,
    keep_family: Option<&str>,
) -> Result<(), DbError> {
    let keep = |family: &str| keep_family.is_some_and(|k| !k.is_empty() && k == family);
    let mut access_keys = Vec::new();
    for item in tables.access.iter()? {
        let (k, v) = item?;
        let row: AccessTokenRow = from_json(v.value())?;
        if row.user_id == user_id && !keep(&row.family_id) {
            access_keys.push(k.value().to_string());
        }
    }
    for key in access_keys {
        tables.access.remove(key.as_str())?;
    }
    let mut refresh_keys = Vec::new();
    for item in tables.refresh.iter()? {
        let (k, v) = item?;
        let row: RefreshTokenRow = from_json(v.value())?;
        if row.user_id == user_id && !keep(&row.family_id) {
            refresh_keys.push(k.value().to_string());
        }
    }
    for key in refresh_keys {
        tables.refresh.remove(key.as_str())?;
    }
    Ok(())
}

fn revoke_family(tables: &mut TokenTables<'_, '_>, family_id: &str) -> Result<(), DbError> {
    if family_id.is_empty() {
        return Ok(());
    }
    let mut access_keys = Vec::new();
    for item in tables.access.iter()? {
        let (k, v) = item?;
        if from_json::<AccessTokenRow>(v.value())?.family_id == family_id {
            access_keys.push(k.value().to_string());
        }
    }
    for key in access_keys {
        tables.access.remove(key.as_str())?;
    }
    let mut refresh_keys = Vec::new();
    for item in tables.refresh.iter()? {
        let (k, v) = item?;
        if from_json::<RefreshTokenRow>(v.value())?.family_id == family_id {
            refresh_keys.push(k.value().to_string());
        }
    }
    for key in refresh_keys {
        tables.refresh.remove(key.as_str())?;
    }
    Ok(())
}

/// What a refresh attempt resolved to inside the write transaction.
enum RefreshOutcome {
    Issued(Box<AuthResponse>),
    Rejected,
    ReuseDetected,
}

impl ServerDb {
    /// Resolves a Bearer access token to its account.
    pub fn authenticate_access_token(
        &self,
        bearer_raw: &str,
    ) -> Result<AuthenticatedSession, DbError> {
        let hash = presented_token_hash(bearer_raw).ok_or(DbError::Unauthorized)?;
        let now = now_unix_ms();
        let rx = self.db.begin_read()?;
        let access = rx.open_table(ACCESS_TOKENS)?;
        let row: AccessTokenRow = match access.get(hash.as_str())? {
            Some(guard) => from_json(guard.value())?,
            None => return Err(DbError::Unauthorized),
        };
        if row.expires_at_ms <= now {
            return Err(DbError::Unauthorized);
        }
        let users = rx.open_table(USERS)?;
        let user: UserRow = match users.get(row.user_id.as_str())? {
            Some(guard) => from_json(guard.value())?,
            None => return Err(DbError::Unauthorized),
        };
        if user.must_change_password {
            return Err(DbError::Unauthorized);
        }
        Ok(AuthenticatedSession {
            profile: user.to_profile(),
            family_id: row.family_id,
        })
    }

    /// Rotates a refresh token. Replaying an already rotated token revokes its family.
    pub fn refresh_session(
        &self,
        refresh_token_raw: &str,
        ttls: TokenTtls,
    ) -> Result<AuthResponse, DbError> {
        self.refresh_session_at(refresh_token_raw, ttls, now_unix_ms())
    }

    /// [`Self::refresh_session`] evaluated at `now` (expiry and replay window).
    pub(crate) fn refresh_session_at(
        &self,
        refresh_token_raw: &str,
        ttls: TokenTtls,
        now: i64,
    ) -> Result<AuthResponse, DbError> {
        let hash = presented_token_hash(refresh_token_raw).ok_or(DbError::Unauthorized)?;
        let tx = self.db.begin_write()?;
        let outcome = {
            let users = tx.open_table(USERS)?;
            let mut access = tx.open_table(ACCESS_TOKENS)?;
            let mut refresh = tx.open_table(REFRESH_TOKENS)?;
            let mut tables = TokenTables {
                access: &mut access,
                refresh: &mut refresh,
            };
            rotate_refresh_token(&users, &mut tables, &hash, now, ttls)?
        };
        tx.commit()?;
        match outcome {
            RefreshOutcome::Issued(auth) => Ok(*auth),
            RefreshOutcome::Rejected => Err(DbError::Unauthorized),
            RefreshOutcome::ReuseDetected => {
                log::warn!("Refresh token replay detected; the affected sign-in was revoked.");
                Err(DbError::Unauthorized)
            }
        }
    }

    /// Ends the sign-in behind the presented tokens (the whole token family).
    pub fn logout(
        &self,
        access_token_raw: Option<&str>,
        refresh_token_raw: Option<&str>,
    ) -> Result<(), DbError> {
        let tx = self.db.begin_write()?;
        {
            let mut access = tx.open_table(ACCESS_TOKENS)?;
            let mut refresh = tx.open_table(REFRESH_TOKENS)?;
            let mut families = Vec::new();
            if let Some(hash) = access_token_raw.and_then(presented_token_hash)
                && let Some(guard) = access.remove(hash.as_str())?
            {
                families.push(from_json::<AccessTokenRow>(guard.value())?.family_id);
            }
            if let Some(hash) = refresh_token_raw.and_then(presented_token_hash)
                && let Some(guard) = refresh.remove(hash.as_str())?
            {
                families.push(from_json::<RefreshTokenRow>(guard.value())?.family_id);
            }
            let mut tables = TokenTables {
                access: &mut access,
                refresh: &mut refresh,
            };
            for family in families {
                revoke_family(&mut tables, &family)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Removes expired access and refresh tokens of every user. Returns how many were removed.
    pub fn prune_expired_tokens(&self) -> Result<usize, DbError> {
        let now = now_unix_ms();
        let tx = self.db.begin_write()?;
        let removed = {
            let mut access = tx.open_table(ACCESS_TOKENS)?;
            let mut refresh = tx.open_table(REFRESH_TOKENS)?;
            let mut expired_access = Vec::new();
            for item in access.iter()? {
                let (k, v) = item?;
                if from_json::<AccessTokenRow>(v.value())?.expires_at_ms <= now {
                    expired_access.push(k.value().to_string());
                }
            }
            let mut expired_refresh = Vec::new();
            for item in refresh.iter()? {
                let (k, v) = item?;
                if from_json::<RefreshTokenRow>(v.value())?.expires_at_ms <= now {
                    expired_refresh.push(k.value().to_string());
                }
            }
            for key in &expired_access {
                access.remove(key.as_str())?;
            }
            for key in &expired_refresh {
                refresh.remove(key.as_str())?;
            }
            expired_access.len() + expired_refresh.len()
        };
        tx.commit()?;
        Ok(removed)
    }
}

fn rotate_refresh_token(
    users: &impl ReadableTable<&'static str, &'static str>,
    tables: &mut TokenTables<'_, '_>,
    hash: &str,
    now: i64,
    ttls: TokenTtls,
) -> Result<RefreshOutcome, DbError> {
    let row: RefreshTokenRow = match tables.refresh.get(hash)? {
        Some(guard) => from_json(guard.value())?,
        None => return Ok(RefreshOutcome::Rejected),
    };
    if row.expires_at_ms <= now {
        tables.refresh.remove(hash)?;
        return Ok(RefreshOutcome::Rejected);
    }
    if let Some(rotated_at) = row.rotated_at_ms {
        if now.saturating_sub(rotated_at) <= REFRESH_REUSE_GRACE_MS {
            return Ok(RefreshOutcome::Rejected);
        }
        revoke_family(tables, &row.family_id)?;
        return Ok(RefreshOutcome::ReuseDetected);
    }
    let user: UserRow = match users.get(row.user_id.as_str())? {
        Some(guard) => from_json(guard.value())?,
        None => return Ok(RefreshOutcome::Rejected),
    };
    if user.must_change_password {
        return Ok(RefreshOutcome::Rejected);
    }
    let rotated = RefreshTokenRow {
        rotated_at_ms: Some(now),
        ..row.clone()
    };
    tables.refresh.insert(hash, to_json(&rotated)?.as_str())?;
    prune_user_tokens(tables, &user.user_id, now)?;
    let family = if row.family_id.is_empty() {
        None
    } else {
        Some(row.family_id.as_str())
    };
    let auth = issue_tokens(&user, &row.device_name, family, ttls, tables)?;
    Ok(RefreshOutcome::Issued(Box::new(auth)))
}

#[cfg(test)]
mod tests {
    use crate::db::DbError;
    use crate::db::test_support::{TTLS, temp_db};

    #[test]
    fn refresh_rotates_and_replay_revokes_the_family() {
        let t = temp_db("tokens_reuse");
        let first =
            t.db.register_user(
                &crate::db::users::Registration {
                    email: Some("ada@example.org"),
                    username: "",
                    password: "correct horse battery",
                    display_name: None,
                    device_name: Some("Laptop"),
                },
                true,
                TTLS,
            )
            .unwrap();
        let second = t.db.refresh_session(&first.refresh_token, TTLS).unwrap();
        assert_ne!(second.refresh_token, first.refresh_token);
        assert!(t.db.authenticate_access_token(&second.access_token).is_ok());

        // An immediate replay (client race) is only rejected.
        assert!(matches!(
            t.db.refresh_session(&first.refresh_token, TTLS),
            Err(DbError::Unauthorized)
        ));
        assert!(t.db.authenticate_access_token(&second.access_token).is_ok());

        // A later replay means the old token leaked: the whole sign-in is revoked.
        let later = drawcraft_sync_protocol::now_unix_ms() + 60_000;
        assert!(matches!(
            t.db.refresh_session_at(&first.refresh_token, TTLS, later),
            Err(DbError::Unauthorized)
        ));
        assert!(
            t.db.authenticate_access_token(&second.access_token)
                .is_err()
        );
        assert!(t.db.refresh_session(&second.refresh_token, TTLS).is_err());
    }

    #[test]
    fn logout_revokes_the_sign_in_but_not_other_devices() {
        let t = temp_db("tokens_logout");
        let reg = crate::db::users::Registration {
            email: Some("bo@example.org"),
            username: "",
            password: "correct horse battery",
            display_name: None,
            device_name: Some("Phone"),
        };
        let phone = t.db.register_user(&reg, true, TTLS).unwrap();
        let laptop =
            t.db.login_user(
                &crate::db::users::Credentials {
                    email: Some("bo@example.org"),
                    username: "",
                    password: "correct horse battery",
                    device_name: Some("Laptop"),
                },
                TTLS,
            )
            .unwrap();
        t.db.logout(Some(&phone.access_token), Some(&phone.refresh_token))
            .unwrap();
        assert!(t.db.authenticate_access_token(&phone.access_token).is_err());
        assert!(t.db.refresh_session(&phone.refresh_token, TTLS).is_err());
        assert!(t.db.authenticate_access_token(&laptop.access_token).is_ok());
    }

    #[test]
    fn oversized_or_empty_tokens_are_rejected() {
        let t = temp_db("tokens_bad");
        assert!(t.db.authenticate_access_token("").is_err());
        assert!(t.db.authenticate_access_token(&"x".repeat(10_000)).is_err());
        assert!(t.db.refresh_session("  ", TTLS).is_err());
    }
}
