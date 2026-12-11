//! Library folder sync (path and color per folder id).

use std::collections::HashSet;

use drawcraft_doc::sanitize_folder_path;
use drawcraft_sync_protocol::{AcceptedFolderSync, LocalFolderChange, RemoteFolderRecord};
use redb::{ReadableTable, Table};
use serde::{Deserialize, Serialize};

use super::{DbError, from_json, to_json, user_key, user_prefix, user_prefix_end};

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredFolderRow {
    folder_id: String,
    user_id: String,
    path: String,
    #[serde(default)]
    color_hex: Option<String>,
    version: u64,
    cursor: u64,
    deleted: bool,
    updated_at_ms: i64,
    #[serde(default)]
    deleted_at_ms: Option<i64>,
}

impl StoredFolderRow {
    fn to_remote(&self) -> RemoteFolderRecord {
        RemoteFolderRecord {
            folder_id: self.folder_id.clone(),
            version: self.version,
            cursor: self.cursor,
            path: self.path.clone(),
            color_hex: self.color_hex.clone(),
            deleted: self.deleted,
            updated_at_ms: self.updated_at_ms,
            deleted_at_ms: self.deleted_at_ms,
        }
    }
}

type StrTable<'t> = Table<'t, &'static str, &'static str>;

/// Write-transaction state for the folder part of one push.
pub(crate) struct FolderPushCtx<'a, 't> {
    pub user_id: &'a str,
    pub now: i64,
    pub force_overwrite: bool,
    pub cursor: &'a mut u64,
    pub folders: &'a mut StrTable<'t>,
    pub accepted: Vec<AcceptedFolderSync>,
    pub conflicts: Vec<RemoteFolderRecord>,
}

/// Keeps a client color only if it is `#RRGGBB` or `#RRGGBBAA` (case preserved, since
/// clients compare the string as sent).
fn sanitize_color_hex(raw: Option<String>) -> Option<String> {
    let value = raw?;
    let trimmed = value.trim();
    let hex = trimmed.strip_prefix('#')?;
    ((hex.len() == 6 || hex.len() == 8) && hex.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| trimmed.to_string())
}

pub(crate) fn apply_folder_change(
    ctx: &mut FolderPushCtx<'_, '_>,
    folder_id: &str,
    change: LocalFolderChange,
) -> Result<(), DbError> {
    let key = user_key(ctx.user_id, folder_id);
    let path = sanitize_folder_path(&change.path);
    let color_hex = sanitize_color_hex(change.color_hex);
    let existing: Option<StoredFolderRow> = ctx
        .folders
        .get(key.as_str())?
        .map(|g| from_json(g.value()))
        .transpose()?;
    if let Some(row) = &existing {
        let same = row.deleted == change.deleted
            && (row.deleted || (row.path == path && row.color_hex == color_hex));
        if same {
            ctx.accepted.push(AcceptedFolderSync {
                folder_id: folder_id.to_string(),
                new_version: row.version,
                cursor: row.cursor,
                deleted: row.deleted,
            });
            return Ok(());
        }
        if !ctx.force_overwrite
            && change.base_version != row.version
            && change.updated_at_ms <= row.updated_at_ms
        {
            ctx.conflicts.push(row.to_remote());
            return Ok(());
        }
    } else if change.deleted {
        ctx.accepted.push(AcceptedFolderSync {
            folder_id: folder_id.to_string(),
            new_version: 0,
            cursor: *ctx.cursor,
            deleted: true,
        });
        return Ok(());
    }

    *ctx.cursor = ctx.cursor.saturating_add(1);
    let version = existing.map_or(0, |r| r.version).saturating_add(1);
    let row = StoredFolderRow {
        folder_id: folder_id.to_string(),
        user_id: ctx.user_id.to_string(),
        path,
        color_hex,
        version,
        cursor: *ctx.cursor,
        deleted: change.deleted,
        // Server receive time orders concurrent folder edits (clients send `max(local, now)`).
        updated_at_ms: change.updated_at_ms.max(ctx.now),
        deleted_at_ms: change
            .deleted
            .then(|| change.deleted_at_ms.unwrap_or(ctx.now)),
    };
    ctx.folders.insert(key.as_str(), to_json(&row)?.as_str())?;
    ctx.accepted.push(AcceptedFolderSync {
        folder_id: folder_id.to_string(),
        new_version: version,
        cursor: row.cursor,
        deleted: row.deleted,
    });
    Ok(())
}

pub(crate) fn load_pulled_folders(
    table: &impl ReadableTable<&'static str, &'static str>,
    user_id: &str,
    since_cursor: u64,
) -> Result<Vec<RemoteFolderRecord>, DbError> {
    let (start, end) = (user_prefix(user_id), user_prefix_end(user_id));
    let mut out = Vec::new();
    for item in table.range(start.as_str()..end.as_str())? {
        let (_, v) = item?;
        let row: StoredFolderRow = from_json(v.value())?;
        if row.cursor <= since_cursor || (since_cursor == 0 && row.deleted) {
            continue;
        }
        out.push(row.to_remote());
    }
    out.sort_by_key(|r| r.cursor);
    Ok(out)
}

pub(crate) fn prune_folders(
    folders: &mut StrTable<'_>,
    user_id: &str,
    keep: &HashSet<String>,
    (cursor, now): (&mut u64, i64),
) -> Result<usize, DbError> {
    let (start, end) = (user_prefix(user_id), user_prefix_end(user_id));
    let mut stale = Vec::new();
    for item in folders.range(start.as_str()..end.as_str())? {
        let (k, v) = item?;
        let row: StoredFolderRow = from_json(v.value())?;
        if !row.deleted && !keep.contains(&row.folder_id) {
            stale.push((k.value().to_string(), row));
        }
    }
    let count = stale.len();
    for (key, mut row) in stale {
        *cursor = cursor.saturating_add(1);
        row.version = row.version.saturating_add(1);
        row.cursor = *cursor;
        row.deleted = true;
        row.updated_at_ms = now;
        row.deleted_at_ms = Some(now);
        folders.insert(key.as_str(), to_json(&row)?.as_str())?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::sanitize_color_hex;

    #[test]
    fn folder_colors_are_sanitized() {
        assert_eq!(
            sanitize_color_hex(Some(" #AABBCC ".to_string())),
            Some("#AABBCC".to_string())
        );
        assert_eq!(
            sanitize_color_hex(Some("#12345678".to_string())).map(|s| s.len()),
            Some(9)
        );
        assert_eq!(sanitize_color_hex(Some("red".to_string())), None);
        assert_eq!(sanitize_color_hex(Some("#12345".to_string())), None);
        assert_eq!(sanitize_color_hex(None), None);
    }
}
