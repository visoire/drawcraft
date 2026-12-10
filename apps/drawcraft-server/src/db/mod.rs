//! redb-backed account, token and notebook storage.
//!
//! Every public method runs one short transaction and is called from `spawn_blocking`.

mod folders;
mod notebooks;
mod prefs;
mod schema;
mod tokens;
mod trash;
pub mod users;

use std::path::Path;
use std::sync::Arc;

use drawcraft_sync_protocol::{ProtocolError, UserProfile};
use redb::{Database, ReadableDatabase};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use notebooks::HashSchemeView;
pub use schema::{MigrationReport, SCHEMA_VERSION};
pub use tokens::AuthenticatedSession;
pub use trash::{
    ACCOUNT_TRASH_RETENTION_DAYS, DbStats, DeletedUserSummary, PasswordResetOutcome,
    RestoredUserSummary, TrashedUserActionSummary, TrashedUserSummary, UserSummary,
};

#[derive(Debug, Error)]
pub enum DbError {
    #[error("{0}")]
    Validation(String),
    #[error("registration is disabled on this server")]
    RegistrationClosed,
    #[error("username `{0}` is already registered")]
    UsernameTaken(String),
    #[error("email `{0}` is already registered")]
    EmailTaken(String),
    #[error("account is in server trash and scheduled for permanent deletion")]
    AccountInTrash,
    #[error("email `{0}` belongs to an account in server trash")]
    EmailInTrash(String),
    #[error("username `{0}` belongs to an account in server trash")]
    UsernameInTrash(String),
    #[error("trashed account `{0}` has expired and was permanently deleted")]
    TrashedUserExpired(String),
    #[error("invalid sign-in details")]
    InvalidCredentials,
    #[error("current password is incorrect")]
    IncorrectCurrentPassword,
    #[error("password reset required on next login")]
    PasswordResetRequired,
    #[error("temporary password verified; choose a new password")]
    PasswordChangeRequired,
    #[error("session token is missing, expired, or revoked")]
    Unauthorized,
    #[error("user `{0}` was not found")]
    UserNotFound(String),
    #[error(
        "notebook `{title}` payload ({actual_bytes} bytes) exceeds server limit ({limit_bytes} bytes)"
    )]
    PayloadTooLarge {
        title: String,
        actual_bytes: usize,
        limit_bytes: usize,
    },
    #[error("database schema {found} is newer than this server supports ({supported})")]
    SchemaTooNew { found: u64, supported: u64 },
    #[error("database failure: {0}")]
    Storage(String),
}

impl From<ProtocolError> for DbError {
    fn from(err: ProtocolError) -> Self {
        Self::Validation(err.to_string())
    }
}

macro_rules! storage_error_from {
    ($($ty:ty),* $(,)?) => {
        $(impl From<$ty> for DbError {
            fn from(err: $ty) -> Self {
                Self::Storage(err.to_string())
            }
        })*
    };
}

storage_error_from!(
    redb::DatabaseError,
    redb::TransactionError,
    redb::TableError,
    redb::StorageError,
    redb::CommitError,
);

#[derive(Clone, Copy, Debug)]
pub struct TokenTtls {
    pub access_ttl_ms: i64,
    pub refresh_ttl_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct UserRow {
    pub user_id: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub email_lower: Option<String>,
    pub username: String,
    pub username_lower: String,
    pub display_name: String,
    pub password_hash: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub must_change_password: bool,
}

impl UserRow {
    pub fn to_profile(&self) -> UserProfile {
        UserProfile {
            user_id: self.user_id.clone(),
            email: self.email.clone(),
            username: self.username.clone(),
            display_name: self.display_name.clone(),
            created_at_ms: self.created_at_ms,
            must_change_password: self.must_change_password,
        }
    }
}

/// Shared handle to the server database (cheap to clone).
#[derive(Clone)]
pub struct ServerDb {
    db: Arc<Database>,
}

impl ServerDb {
    /// Opens (or creates) the database, creates every table and applies pending migrations.
    pub fn open(db_path: &Path) -> Result<Self, DbError> {
        let server_db = Self::open_unmigrated(db_path)?;
        server_db.migrate(false)?;
        let _ = server_db.cleanup_expired_trashed_users();
        Ok(server_db)
    }

    /// Opens the database without running migrations (used by `migrate --dry-run`).
    pub fn open_unmigrated(db_path: &Path) -> Result<Self, DbError> {
        let db = Database::create(db_path).map_err(|e| {
            DbError::Storage(format!("failed to open `{}`: {e}", db_path.display()))
        })?;
        let server_db = Self { db: Arc::new(db) };
        server_db.ensure_tables()?;
        Ok(server_db)
    }

    /// Current `(server_cursor, prefs_version)` of `user_id` for long-poll waits.
    pub fn sync_watermark(&self, user_id: &str) -> Result<(u64, u64), DbError> {
        let rx = self.db.begin_read()?;
        let users = rx.open_table(schema::USERS)?;
        if users.get(user_id)?.is_none() {
            return Err(DbError::Unauthorized);
        }
        let cursors = rx.open_table(schema::USER_CURSORS)?;
        let cursor = cursors.get(user_id)?.map_or(0, |g| g.value());
        let prefs_version = prefs::stored_prefs_version(&rx, user_id)?;
        Ok((cursor, prefs_version))
    }
}

/// Key prefix grouping all rows of one user (`notebooks`, `notebook_blobs`, `folders`).
pub(crate) fn user_prefix(user_id: &str) -> String {
    format!("{user_id}\0")
}

/// Exclusive upper bound of [`user_prefix`] for range scans.
pub(crate) fn user_prefix_end(user_id: &str) -> String {
    format!("{user_id}\u{1}")
}

pub(crate) fn user_key(user_id: &str, item_id: &str) -> String {
    format!("{user_id}\0{item_id}")
}

pub(crate) fn to_json<T: Serialize>(value: &T) -> Result<String, DbError> {
    serde_json::to_string(value).map_err(|e| DbError::Storage(format!("serialization error: {e}")))
}

pub(crate) fn from_json<T: for<'de> Deserialize<'de>>(raw: &str) -> Result<T, DbError> {
    serde_json::from_str(raw).map_err(|e| DbError::Storage(format!("corrupt database row: {e}")))
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;

    use super::{ServerDb, TokenTtls};

    pub struct TempDb {
        pub db: ServerDb,
        dir: PathBuf,
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    pub fn temp_db(label: &str) -> TempDb {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("drawcraft_server_db_{label}_{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let db = ServerDb::open(&dir.join("test.redb")).unwrap();
        TempDb { db, dir }
    }

    pub const TTLS: TokenTtls = TokenTtls {
        access_ttl_ms: 3_600_000,
        refresh_ttl_ms: 86_400_000,
    };
}
