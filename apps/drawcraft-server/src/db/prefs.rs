//! Synced studio preferences (one versioned record per user).

use drawcraft_doc::UserStudioConfig;
use drawcraft_sync_protocol::{LocalPrefsPush, RemotePrefsRecord, canonical_prefs_hash};
use redb::{ReadableTable, Table};
use serde::{Deserialize, Serialize};

use super::schema::USER_PREFS;
use super::{DbError, from_json, to_json};

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredPrefsRow {
    version: u64,
    updated_at_ms: i64,
    content_hash: String,
    prefs: UserStudioConfig,
}

impl StoredPrefsRow {
    fn to_remote(&self) -> RemotePrefsRecord {
        RemotePrefsRecord {
            version: self.version,
            updated_at_ms: self.updated_at_ms,
            content_hash: self.content_hash.clone(),
            prefs: self.prefs.clone(),
        }
    }
}

fn load_row(
    table: &impl ReadableTable<&'static str, &'static str>,
    user_id: &str,
) -> Result<Option<StoredPrefsRow>, DbError> {
    table
        .get(user_id)?
        .map(|g| from_json(g.value()))
        .transpose()
}

pub(crate) fn load_prefs(
    table: &impl ReadableTable<&'static str, &'static str>,
    user_id: &str,
) -> Result<Option<RemotePrefsRecord>, DbError> {
    Ok(load_row(table, user_id)?.map(|row| row.to_remote()))
}

pub(crate) fn stored_prefs_version(
    rx: &redb::ReadTransaction,
    user_id: &str,
) -> Result<u64, DbError> {
    Ok(load_row(&rx.open_table(USER_PREFS)?, user_id)?.map_or(0, |r| r.version))
}

/// Applies a preferences push; returns the resulting version and a conflict record if the
/// client's base version is stale.
pub(crate) fn apply_prefs_push(
    table: &mut Table<'_, &'static str, &'static str>,
    user_id: &str,
    push: Option<LocalPrefsPush>,
    force_overwrite: bool,
    now: i64,
) -> Result<(u64, Option<RemotePrefsRecord>), DbError> {
    let existing = load_row(table, user_id)?;
    let existing_version = existing.as_ref().map_or(0, |r| r.version);
    let Some(push) = push else {
        return Ok((existing_version, None));
    };
    let prefs = push.prefs.sanitized();
    let hash = canonical_prefs_hash(&prefs);
    if let Some(row) = &existing {
        if row.content_hash == hash {
            return Ok((row.version, None));
        }
        if !force_overwrite && push.base_version != row.version {
            return Ok((row.version, Some(row.to_remote())));
        }
    }
    let version = existing_version.saturating_add(1);
    let row = StoredPrefsRow {
        version,
        updated_at_ms: now,
        content_hash: hash,
        prefs,
    };
    table.insert(user_id, to_json(&row)?.as_str())?;
    Ok((version, None))
}
