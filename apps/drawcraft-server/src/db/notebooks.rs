//! Notebook sync: pull, push (optimistic versioning with metadata last-writer-wins) and
//! prune-to-local.
//!
//! The server never trusts client hashes. It decodes every pushed document, sanitizes it,
//! stores it as `DCFT` binary and computes the canonical hashes itself (scheme 3 plus the
//! scheme-2 values for DrawCraft 1.0 clients, see [`HashSchemeView`]).

use std::collections::HashSet;

use drawcraft_doc::{Document, MAX_LIBRARY_FOLDERS, sanitize_notebook_title};
use drawcraft_format::{load_document_bytes, save_document_bytes};
use drawcraft_sync_protocol::{
    AcceptedNotebookSync, ConflictNotebookSync, HASH_SCHEME, LocalNotebookChange,
    MAX_PUSH_BATCH_SIZE, PruneToLocalRequest, PruneToLocalResponse, RemoteNotebookRecord,
    SyncPullResponse, SyncPushRequest, SyncPushResponse, canonical_document_all_hashes,
    canonical_document_body_hash_v2, canonical_document_hash_v2, now_unix_ms, validate_folder_id,
    validate_notebook_id,
};
use redb::{ReadableDatabase, ReadableTable, Table};
use serde::{Deserialize, Serialize};

use super::folders::{FolderPushCtx, apply_folder_change, load_pulled_folders, prune_folders};
use super::prefs::{apply_prefs_push, load_prefs};
use super::schema::{FOLDERS, NOTEBOOK_BLOBS, NOTEBOOKS, USER_CURSORS, USER_PREFS, USERS};
use super::{
    DbError, ServerDb, UserRow, from_json, to_json, user_key, user_prefix, user_prefix_end,
};

const DELETED_HASH: &str = "deleted";

/// Which canonical hash scheme a client understands (`X-DrawCraft-Hash-Scheme` header).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashSchemeView {
    /// DrawCraft 1.0 clients (no header): scheme-2 hashes.
    Legacy,
    /// Scheme 3 (`HASH_SCHEME`).
    Current,
}

impl HashSchemeView {
    pub fn from_header(value: Option<&str>) -> Self {
        match value.and_then(|v| v.trim().parse::<u32>().ok()) {
            Some(v) if v >= HASH_SCHEME => Self::Current,
            _ => Self::Legacy,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct StoredNotebookRow {
    notebook_id: String,
    user_id: String,
    version: u64,
    cursor: u64,
    deleted: bool,
    updated_at_ms: i64,
    #[serde(default)]
    deleted_at_ms: Option<i64>,
    title: String,
    meta_updated_at_ms: i64,
    hashes: RowHashes,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RowHashes {
    content: String,
    body: String,
    meta: String,
    content_v2: String,
    body_v2: String,
}

impl RowHashes {
    fn deleted() -> Self {
        Self {
            content: DELETED_HASH.to_string(),
            body: String::new(),
            meta: String::new(),
            content_v2: DELETED_HASH.to_string(),
            body_v2: String::new(),
        }
    }

    fn of(doc: &Document) -> Self {
        let all = canonical_document_all_hashes(doc);
        Self {
            content: all.content_hash,
            body: all.body_hash,
            meta: all.meta_hash,
            content_v2: canonical_document_hash_v2(doc),
            body_v2: canonical_document_body_hash_v2(doc),
        }
    }

    /// `(content_hash, body_hash, meta_hash)` as seen by a client of `view`.
    fn view(&self, view: HashSchemeView) -> (String, String, String) {
        match view {
            HashSchemeView::Current => (self.content.clone(), self.body.clone(), self.meta.clone()),
            HashSchemeView::Legacy => (
                self.content_v2.clone(),
                self.body_v2.clone(),
                self.meta.clone(),
            ),
        }
    }
}

/// A sanitized, encoded document ready to store.
struct Payload {
    doc: Document,
    bytes: Vec<u8>,
    hashes: RowHashes,
}

impl Payload {
    fn build(mut doc: Document, max_bytes: usize) -> Result<Self, DbError> {
        doc.title = sanitize_notebook_title(&doc.title);
        doc.sanitize_untrusted();
        doc.sync_active_to_pages();
        doc.load_active_from_pages();
        let bytes = save_document_bytes(&doc)
            .map_err(|e| DbError::Validation(format!("invalid notebook `{}`: {e}", doc.id)))?;
        if bytes.len() > max_bytes {
            return Err(DbError::PayloadTooLarge {
                title: doc.title,
                actual_bytes: bytes.len(),
                limit_bytes: max_bytes,
            });
        }
        let hashes = RowHashes::of(&doc);
        Ok(Self { doc, bytes, hashes })
    }
}

struct PreparedChange {
    notebook_id: String,
    base_version: u64,
    deleted_at_ms: Option<i64>,
    meta_updated_at_ms: i64,
    /// `None` for a deletion.
    payload: Option<Payload>,
}

impl PreparedChange {
    fn deleted(&self) -> bool {
        self.payload.is_none()
    }
}

fn prepare_change(
    notebook_id: String,
    change: LocalNotebookChange,
    max_bytes: usize,
) -> Result<PreparedChange, DbError> {
    if change.deleted {
        return Ok(PreparedChange {
            notebook_id,
            base_version: change.base_version,
            deleted_at_ms: Some(change.deleted_at_ms.unwrap_or(change.updated_at_ms)),
            meta_updated_at_ms: change.meta_updated_at_ms,
            payload: None,
        });
    }
    let Some(mut doc) = change.document else {
        return Err(DbError::Validation(format!(
            "notebook `{notebook_id}` update must include the document"
        )));
    };
    doc.id.clone_from(&notebook_id);
    let meta_updated_at_ms = doc
        .meta_updated_at_ms
        .max(change.meta_updated_at_ms)
        .max(doc.updated_at_ms);
    Ok(PreparedChange {
        notebook_id,
        base_version: change.base_version,
        deleted_at_ms: None,
        meta_updated_at_ms,
        payload: Some(Payload::build(doc, max_bytes)?),
    })
}

fn decode_stored(
    row: &StoredNotebookRow,
    blob: Option<&[u8]>,
) -> Result<Option<Document>, DbError> {
    if row.deleted {
        return Ok(None);
    }
    let Some(bytes) = blob else {
        return Err(DbError::Storage(format!(
            "notebook `{}` has no stored payload",
            row.notebook_id
        )));
    };
    let mut doc = load_document_bytes(bytes).map_err(|e| {
        DbError::Storage(format!(
            "corrupted stored notebook `{}`: {e}",
            row.notebook_id
        ))
    })?;
    doc.sync_active_to_pages();
    doc.load_active_from_pages();
    Ok(Some(doc))
}

fn to_remote(
    row: &StoredNotebookRow,
    document: Option<Document>,
    view: HashSchemeView,
) -> RemoteNotebookRecord {
    let (content_hash, body_hash, meta_hash) = row.hashes.view(view);
    RemoteNotebookRecord {
        notebook_id: row.notebook_id.clone(),
        version: row.version,
        cursor: row.cursor,
        deleted: row.deleted,
        updated_at_ms: row.updated_at_ms,
        deleted_at_ms: row.deleted_at_ms,
        title: row.title.clone(),
        content_hash,
        body_hash,
        meta_hash,
        meta_updated_at_ms: row.meta_updated_at_ms,
        document,
    }
}

type StrTable<'t> = Table<'t, &'static str, &'static str>;
type BlobTable<'t> = Table<'t, &'static str, &'static [u8]>;

/// Write-transaction state shared by every notebook change of one push.
struct PushCtx<'a, 't> {
    user_id: &'a str,
    now: i64,
    max_bytes: usize,
    force_overwrite: bool,
    view: HashSchemeView,
    cursor: &'a mut u64,
    notebooks: &'a mut StrTable<'t>,
    blobs: &'a mut BlobTable<'t>,
    accepted: Vec<AcceptedNotebookSync>,
    conflicts: Vec<ConflictNotebookSync>,
}

impl PushCtx<'_, '_> {
    fn load_row(&self, key: &str) -> Result<Option<StoredNotebookRow>, DbError> {
        self.notebooks
            .get(key)?
            .map(|g| from_json(g.value()))
            .transpose()
    }

    fn load_doc(&self, key: &str, row: &StoredNotebookRow) -> Result<Option<Document>, DbError> {
        let blob = self.blobs.get(key)?.map(|g| g.value().to_vec());
        decode_stored(row, blob.as_deref())
    }

    fn accept(&mut self, row: &StoredNotebookRow) {
        let (content_hash, body_hash, meta_hash) = row.hashes.view(self.view);
        self.accepted.push(AcceptedNotebookSync {
            notebook_id: row.notebook_id.clone(),
            new_version: row.version,
            cursor: row.cursor,
            deleted: row.deleted,
            content_hash,
            body_hash,
            meta_hash,
        });
    }

    fn conflict(&mut self, key: &str, row: &StoredNotebookRow) -> Result<(), DbError> {
        let doc = self.load_doc(key, row)?;
        self.conflicts.push(ConflictNotebookSync {
            notebook_id: row.notebook_id.clone(),
            server_record: to_remote(row, doc, self.view),
        });
        Ok(())
    }

    /// Stores `change` as version `prev_version + 1` under a fresh cursor.
    fn write(
        &mut self,
        key: &str,
        change: PreparedChange,
        prev_version: u64,
    ) -> Result<(), DbError> {
        *self.cursor = self.cursor.saturating_add(1);
        let (title, hashes) = match &change.payload {
            Some(p) => (p.doc.title.clone(), p.hashes.clone()),
            None => (String::new(), RowHashes::deleted()),
        };
        let row = StoredNotebookRow {
            notebook_id: change.notebook_id.clone(),
            user_id: self.user_id.to_string(),
            version: prev_version.saturating_add(1),
            cursor: *self.cursor,
            deleted: change.deleted(),
            updated_at_ms: self.now,
            deleted_at_ms: change.deleted_at_ms,
            title,
            meta_updated_at_ms: change.meta_updated_at_ms,
            hashes,
        };
        self.notebooks.insert(key, to_json(&row)?.as_str())?;
        match &change.payload {
            Some(p) => {
                self.blobs.insert(key, p.bytes.as_slice())?;
            }
            None => {
                self.blobs.remove(key)?;
            }
        }
        self.accept(&row);
        Ok(())
    }

    fn apply(&mut self, change: PreparedChange) -> Result<(), DbError> {
        let key = user_key(self.user_id, &change.notebook_id);
        let Some(row) = self.load_row(&key)? else {
            if change.deleted() {
                // Deleting a notebook the server never saw is a successful no-op.
                self.accepted.push(AcceptedNotebookSync {
                    notebook_id: change.notebook_id,
                    new_version: 0,
                    cursor: *self.cursor,
                    deleted: true,
                    content_hash: DELETED_HASH.to_string(),
                    body_hash: String::new(),
                    meta_hash: String::new(),
                });
                return Ok(());
            }
            return self.write(&key, change, 0);
        };
        if same_state(&row, &change) {
            return self.refresh_timestamps(&key, &row, change);
        }
        if self.force_overwrite || change.base_version == row.version {
            return self.write(&key, change, row.version);
        }
        if metadata_only_newer(&row, &change) {
            let merged = self.merge_metadata(&key, &row, change)?;
            return self.write(&key, merged, row.version);
        }
        self.conflict(&key, &row)
    }

    /// Identical content: acknowledge, but still carry strictly newer document timestamps
    /// (they are not part of the content hash).
    fn refresh_timestamps(
        &mut self,
        key: &str,
        row: &StoredNotebookRow,
        change: PreparedChange,
    ) -> Result<(), DbError> {
        let (Some(payload), Some(mut server_doc)) = (&change.payload, self.load_doc(key, row)?)
        else {
            self.accept(row);
            return Ok(());
        };
        let client = &payload.doc;
        let mut touched = false;
        if client.updated_at_ms > server_doc.updated_at_ms {
            server_doc.updated_at_ms = client.updated_at_ms;
            touched = true;
        }
        if client.meta_updated_at_ms > server_doc.meta_updated_at_ms {
            server_doc.meta_updated_at_ms = client.meta_updated_at_ms;
            touched = true;
        }
        if server_doc.created_at_ms == 0 && client.created_at_ms > 0 {
            server_doc.created_at_ms = client.created_at_ms;
            touched = true;
        }
        if !touched {
            self.accept(row);
            return Ok(());
        }
        let merged = PreparedChange {
            meta_updated_at_ms: change.meta_updated_at_ms.max(server_doc.meta_updated_at_ms),
            payload: Some(Payload::build(server_doc, self.max_bytes)?),
            ..change
        };
        self.write(key, merged, row.version)
    }

    /// Same body, newer metadata: apply the client's title, cover, folder, favorite and tags
    /// onto the server body (last writer wins for metadata).
    fn merge_metadata(
        &self,
        key: &str,
        row: &StoredNotebookRow,
        change: PreparedChange,
    ) -> Result<PreparedChange, DbError> {
        let mut server_doc = self.load_doc(key, row)?.unwrap_or_default();
        if let Some(client) = change.payload.as_ref().map(|p| &p.doc) {
            server_doc.title.clone_from(&client.title);
            server_doc.cover = client.cover;
            server_doc.folder_path.clone_from(&client.folder_path);
            server_doc.favorite = client.favorite;
            server_doc.tags.clone_from(&client.tags);
            if server_doc.created_at_ms == 0 {
                server_doc.created_at_ms = client.created_at_ms;
            }
            server_doc.updated_at_ms = server_doc.updated_at_ms.max(client.updated_at_ms);
        }
        server_doc.meta_updated_at_ms = change.meta_updated_at_ms;
        Ok(PreparedChange {
            payload: Some(Payload::build(server_doc, self.max_bytes)?),
            ..change
        })
    }
}

fn same_state(row: &StoredNotebookRow, change: &PreparedChange) -> bool {
    match &change.payload {
        None => row.deleted,
        Some(p) => !row.deleted && row.hashes.content == p.hashes.content,
    }
}

fn metadata_only_newer(row: &StoredNotebookRow, change: &PreparedChange) -> bool {
    match &change.payload {
        Some(p) => {
            !row.deleted
                && !row.hashes.body.is_empty()
                && row.hashes.body == p.hashes.body
                && change.meta_updated_at_ms > row.meta_updated_at_ms
        }
        None => false,
    }
}

fn validate_push(
    req: SyncPushRequest,
    max_bytes: usize,
) -> Result<(Vec<PreparedChange>, ValidatedRest), DbError> {
    if req.changes.len() > MAX_PUSH_BATCH_SIZE {
        return Err(DbError::Validation(format!(
            "push batch exceeds the maximum of {MAX_PUSH_BATCH_SIZE} notebooks"
        )));
    }
    if req.folders.len() > MAX_LIBRARY_FOLDERS {
        return Err(DbError::Validation(
            "folder push batch exceeds the maximum library folder count".to_string(),
        ));
    }
    let mut seen = HashSet::with_capacity(req.changes.len());
    let mut changes = Vec::with_capacity(req.changes.len());
    for change in req.changes {
        let id = validate_notebook_id(&change.notebook_id)?;
        if !seen.insert(id.clone()) {
            return Err(DbError::Validation(format!(
                "duplicate notebook ID `{id}` in push batch"
            )));
        }
        changes.push(prepare_change(id, change, max_bytes)?);
    }
    let mut seen_folders = HashSet::with_capacity(req.folders.len());
    let mut folders = Vec::with_capacity(req.folders.len());
    for folder in req.folders {
        let id = validate_folder_id(&folder.folder_id)?;
        if !seen_folders.insert(id.clone()) {
            return Err(DbError::Validation(format!(
                "duplicate folder ID `{id}` in push batch"
            )));
        }
        folders.push((id, folder));
    }
    Ok((
        changes,
        ValidatedRest {
            folders,
            prefs: req.studio_prefs,
            force_overwrite: req.force_overwrite,
        },
    ))
}

struct ValidatedRest {
    folders: Vec<(String, drawcraft_sync_protocol::LocalFolderChange)>,
    prefs: Option<drawcraft_sync_protocol::LocalPrefsPush>,
    force_overwrite: bool,
}

impl ServerDb {
    /// Changes of `user_id` after `since_cursor` (`0` = full snapshot without tombstones).
    pub fn pull_changes(
        &self,
        user_id: &str,
        since_cursor: u64,
        view: HashSchemeView,
    ) -> Result<SyncPullResponse, DbError> {
        let rx = self.db.begin_read()?;
        let user: UserRow = match rx.open_table(USERS)?.get(user_id)? {
            Some(guard) => from_json(guard.value())?,
            None => return Err(DbError::Unauthorized),
        };
        let server_cursor = rx
            .open_table(USER_CURSORS)?
            .get(user_id)?
            .map_or(0, |g| g.value());
        let notebooks_table = rx.open_table(NOTEBOOKS)?;
        let blobs = rx.open_table(NOTEBOOK_BLOBS)?;
        let (start, end) = (user_prefix(user_id), user_prefix_end(user_id));
        let mut notebooks = Vec::new();
        for item in notebooks_table.range(start.as_str()..end.as_str())? {
            let (k, v) = item?;
            let row: StoredNotebookRow = from_json(v.value())?;
            if row.cursor <= since_cursor || (since_cursor == 0 && row.deleted) {
                continue;
            }
            let blob = if row.deleted {
                None
            } else {
                blobs.get(k.value())?.map(|g| g.value().to_vec())
            };
            let doc = decode_stored(&row, blob.as_deref())?;
            notebooks.push(to_remote(&row, doc, view));
        }
        notebooks.sort_by_key(|r| r.cursor);
        Ok(SyncPullResponse {
            server_cursor,
            user: user.to_profile(),
            notebooks,
            folders: load_pulled_folders(&rx.open_table(FOLDERS)?, user_id, since_cursor)?,
            studio_prefs: load_prefs(&rx.open_table(USER_PREFS)?, user_id)?,
        })
    }

    /// Id and cursor of every notebook of `user_id` that is not deleted.
    pub fn notebook_cursors(&self, user_id: &str) -> Result<Vec<(String, u64)>, DbError> {
        let rx = self.db.begin_read()?;
        let table = rx.open_table(NOTEBOOKS)?;
        let (start, end) = (user_prefix(user_id), user_prefix_end(user_id));
        let mut out = Vec::new();
        for item in table.range(start.as_str()..end.as_str())? {
            let row: StoredNotebookRow = from_json(item?.1.value())?;
            if !row.deleted {
                out.push((row.notebook_id, row.cursor));
            }
        }
        Ok(out)
    }

    /// One stored notebook of `user_id`, or `None` when it does not exist or is deleted.
    pub fn notebook_document(
        &self,
        user_id: &str,
        notebook_id: &str,
    ) -> Result<Option<Document>, DbError> {
        let rx = self.db.begin_read()?;
        let key = user_key(user_id, notebook_id);
        let row: StoredNotebookRow = match rx.open_table(NOTEBOOKS)?.get(key.as_str())? {
            Some(guard) => from_json(guard.value())?,
            None => return Ok(None),
        };
        let blob = rx
            .open_table(NOTEBOOK_BLOBS)?
            .get(key.as_str())?
            .map(|g| g.value().to_vec());
        decode_stored(&row, blob.as_deref())
    }

    /// Applies one push batch atomically.
    pub fn push_changes(
        &self,
        user_id: &str,
        req: SyncPushRequest,
        max_notebook_bytes: usize,
        view: HashSchemeView,
    ) -> Result<SyncPushResponse, DbError> {
        let (changes, rest) = validate_push(req, max_notebook_bytes)?;
        let now = now_unix_ms();
        let tx = self.db.begin_write()?;
        let response = {
            if tx.open_table(USERS)?.get(user_id)?.is_none() {
                return Err(DbError::Unauthorized);
            }
            let mut cursors = tx.open_table(USER_CURSORS)?;
            let mut cursor = cursors.get(user_id)?.map_or(0, |g| g.value());
            let mut notebooks = tx.open_table(NOTEBOOKS)?;
            let mut blobs = tx.open_table(NOTEBOOK_BLOBS)?;
            let mut ctx = PushCtx {
                user_id,
                now,
                max_bytes: max_notebook_bytes,
                force_overwrite: rest.force_overwrite,
                view,
                cursor: &mut cursor,
                notebooks: &mut notebooks,
                blobs: &mut blobs,
                accepted: Vec::new(),
                conflicts: Vec::new(),
            };
            for change in changes {
                ctx.apply(change)?;
            }
            let (accepted, conflicts) = (ctx.accepted, ctx.conflicts);

            let mut folders_table = tx.open_table(FOLDERS)?;
            let mut fctx = FolderPushCtx {
                user_id,
                now,
                force_overwrite: rest.force_overwrite,
                cursor: &mut cursor,
                folders: &mut folders_table,
                accepted: Vec::new(),
                conflicts: Vec::new(),
            };
            for (id, folder) in rest.folders {
                apply_folder_change(&mut fctx, &id, folder)?;
            }
            let (accepted_folders, folder_conflicts) = (fctx.accepted, fctx.conflicts);

            let mut prefs_table = tx.open_table(USER_PREFS)?;
            let (prefs_version, prefs_conflict) = apply_prefs_push(
                &mut prefs_table,
                user_id,
                rest.prefs,
                rest.force_overwrite,
                now,
            )?;
            cursors.insert(user_id, cursor)?;
            SyncPushResponse {
                server_cursor: cursor,
                accepted,
                conflicts,
                accepted_folders,
                folder_conflicts,
                prefs_version,
                prefs_conflict,
            }
        };
        tx.commit()?;
        Ok(response)
    }

    /// Tombstones every server notebook and folder the client did not keep.
    pub fn prune_to_local(
        &self,
        user_id: &str,
        req: PruneToLocalRequest,
    ) -> Result<PruneToLocalResponse, DbError> {
        let keep_notebooks = req
            .keep_notebook_ids
            .iter()
            .map(|id| validate_notebook_id(id))
            .collect::<Result<HashSet<_>, _>>()?;
        let keep_folders = req
            .keep_folder_ids
            .iter()
            .map(|id| validate_folder_id(id))
            .collect::<Result<HashSet<_>, _>>()?;
        let now = now_unix_ms();
        let tx = self.db.begin_write()?;
        let resp = {
            if tx.open_table(USERS)?.get(user_id)?.is_none() {
                return Err(DbError::Unauthorized);
            }
            let mut cursors = tx.open_table(USER_CURSORS)?;
            let mut cursor = cursors.get(user_id)?.map_or(0, |g| g.value());
            let mut notebooks = tx.open_table(NOTEBOOKS)?;
            let mut blobs = tx.open_table(NOTEBOOK_BLOBS)?;
            let pruned_notebooks = prune_notebooks(
                &mut notebooks,
                &mut blobs,
                user_id,
                &keep_notebooks,
                (&mut cursor, now),
            )?;
            let pruned_folders = prune_folders(
                &mut tx.open_table(FOLDERS)?,
                user_id,
                &keep_folders,
                (&mut cursor, now),
            )?;
            cursors.insert(user_id, cursor)?;
            PruneToLocalResponse {
                server_cursor: cursor,
                pruned_notebooks,
                pruned_folders,
            }
        };
        tx.commit()?;
        Ok(resp)
    }
}

fn prune_notebooks(
    notebooks: &mut StrTable<'_>,
    blobs: &mut BlobTable<'_>,
    user_id: &str,
    keep: &HashSet<String>,
    (cursor, now): (&mut u64, i64),
) -> Result<usize, DbError> {
    let (start, end) = (user_prefix(user_id), user_prefix_end(user_id));
    let mut stale = Vec::new();
    for item in notebooks.range(start.as_str()..end.as_str())? {
        let (k, v) = item?;
        let row: StoredNotebookRow = from_json(v.value())?;
        if !row.deleted && !keep.contains(&row.notebook_id) {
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
        row.title.clear();
        row.hashes = RowHashes::deleted();
        notebooks.insert(key.as_str(), to_json(&row)?.as_str())?;
        blobs.remove(key.as_str())?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use drawcraft_doc::{Document, TextItem};
    use drawcraft_sync_protocol::{
        LocalNotebookChange, SyncPushRequest, canonical_document_hash, canonical_document_hash_v2,
    };
    use std::sync::Arc;

    use super::HashSchemeView;
    use crate::db::ServerDb;
    use crate::db::test_support::{TTLS, temp_db};
    use crate::db::users::Registration;

    const MAX: usize = 64 * 1024 * 1024;

    fn user(db: &ServerDb) -> String {
        db.register_user(
            &Registration {
                email: Some("ada@example.org"),
                username: "",
                password: "correct horse battery",
                display_name: None,
                device_name: None,
            },
            true,
            TTLS,
        )
        .unwrap()
        .user
        .user_id
    }

    fn doc(title: &str) -> Document {
        let mut d = Document::new(800, 600);
        d.id = "nb-1".to_string();
        d.title = title.to_string();
        d.updated_at_ms = 1_000;
        d
    }

    fn text(content: &str) -> TextItem {
        TextItem {
            text: content.to_string(),
            x: 40.0,
            y: 40.0,
            ..TextItem::default()
        }
    }

    fn change(doc: &Document, base_version: u64) -> LocalNotebookChange {
        LocalNotebookChange {
            notebook_id: doc.id.clone(),
            base_version,
            deleted: false,
            updated_at_ms: doc.updated_at_ms,
            deleted_at_ms: None,
            content_hash: String::new(),
            body_hash: String::new(),
            meta_hash: String::new(),
            meta_updated_at_ms: doc.meta_updated_at_ms,
            document: Some(doc.clone()),
        }
    }

    fn push(
        db: &ServerDb,
        uid: &str,
        changes: Vec<LocalNotebookChange>,
        view: HashSchemeView,
    ) -> drawcraft_sync_protocol::SyncPushResponse {
        db.push_changes(
            uid,
            SyncPushRequest {
                client_cursor: 0,
                device_name: "t".to_string(),
                changes,
                folders: Vec::new(),
                studio_prefs: None,
                force_overwrite: false,
            },
            MAX,
            view,
        )
        .unwrap()
    }

    #[test]
    fn stale_base_version_conflicts_and_carries_the_server_record() {
        let t = temp_db("nb_conflict");
        let uid = user(&t.db);
        let mut d = doc("One");
        let first = push(&t.db, &uid, vec![change(&d, 0)], HashSchemeView::Current);
        assert_eq!(first.accepted[0].new_version, 1);
        d.texts.push(Arc::new(text("first device")));
        let second = push(&t.db, &uid, vec![change(&d, 1)], HashSchemeView::Current);
        assert_eq!(second.accepted[0].new_version, 2);
        // A device still on version 1 with different content must not overwrite.
        let mut other = doc("One");
        other.texts.push(Arc::new(text("second device")));
        let third = push(
            &t.db,
            &uid,
            vec![change(&other, 1)],
            HashSchemeView::Current,
        );
        assert!(third.accepted.is_empty());
        assert_eq!(third.conflicts[0].server_record.version, 2);
        assert!(third.conflicts[0].server_record.document.is_some());
    }

    #[test]
    fn server_hashes_match_the_documents_clients_receive() {
        let t = temp_db("nb_hashes");
        let uid = user(&t.db);
        let mut d = doc("Hashes");
        d.texts.push(Arc::new(text("hash me")));
        let current = push(&t.db, &uid, vec![change(&d, 0)], HashSchemeView::Current);
        let pulled = t.db.pull_changes(&uid, 0, HashSchemeView::Current).unwrap();
        let record = &pulled.notebooks[0];
        let received = record.document.clone().unwrap();
        assert_eq!(record.content_hash, canonical_document_hash(&received));
        assert_eq!(current.accepted[0].content_hash, record.content_hash);

        let legacy = t.db.pull_changes(&uid, 0, HashSchemeView::Legacy).unwrap();
        assert_eq!(
            legacy.notebooks[0].content_hash,
            canonical_document_hash_v2(&received)
        );
    }

    #[test]
    fn newer_metadata_on_same_body_wins_without_conflict() {
        let t = temp_db("nb_meta");
        let uid = user(&t.db);
        let d = doc("Old title");
        push(&t.db, &uid, vec![change(&d, 0)], HashSchemeView::Current);
        let mut renamed = d.clone();
        renamed.title = "New title".to_string();
        renamed.meta_updated_at_ms = 5_000;
        let resp = push(
            &t.db,
            &uid,
            vec![change(&renamed, 0)],
            HashSchemeView::Current,
        );
        assert!(resp.conflicts.is_empty());
        let pulled = t.db.pull_changes(&uid, 0, HashSchemeView::Current).unwrap();
        assert_eq!(pulled.notebooks[0].title, "New title");
    }

    #[test]
    fn tombstones_are_pulled_incrementally_only() {
        let t = temp_db("nb_tomb");
        let uid = user(&t.db);
        let d = doc("Gone");
        push(&t.db, &uid, vec![change(&d, 0)], HashSchemeView::Current);
        let mut del = change(&d, 1);
        del.deleted = true;
        del.document = None;
        push(&t.db, &uid, vec![del], HashSchemeView::Current);
        assert!(
            t.db.pull_changes(&uid, 0, HashSchemeView::Current)
                .unwrap()
                .notebooks
                .is_empty()
        );
        let incremental = t.db.pull_changes(&uid, 1, HashSchemeView::Current).unwrap();
        assert!(incremental.notebooks[0].deleted);
        assert!(incremental.notebooks[0].document.is_none());
    }

    #[test]
    fn oversized_notebooks_are_rejected() {
        let t = temp_db("nb_big");
        let uid = user(&t.db);
        let res = t.db.push_changes(
            &uid,
            SyncPushRequest {
                client_cursor: 0,
                device_name: "t".to_string(),
                changes: vec![change(&doc("Big"), 0)],
                folders: Vec::new(),
                studio_prefs: None,
                force_overwrite: false,
            },
            16,
            HashSchemeView::Current,
        );
        assert!(matches!(
            res,
            Err(crate::db::DbError::PayloadTooLarge { .. })
        ));
    }

    #[test]
    fn hash_scheme_header_parsing() {
        assert_eq!(HashSchemeView::from_header(None), HashSchemeView::Legacy);
        assert_eq!(
            HashSchemeView::from_header(Some("2")),
            HashSchemeView::Legacy
        );
        assert_eq!(
            HashSchemeView::from_header(Some(" 3 ")),
            HashSchemeView::Current
        );
        assert_eq!(
            HashSchemeView::from_header(Some("junk")),
            HashSchemeView::Legacy
        );
    }
}
