//! Table definitions, schema version and versioned migrations.

use redb::{ReadableDatabase, TableDefinition};

use super::{DbError, ServerDb};

/// `schema_version` (and future server-wide counters).
pub(crate) const META: TableDefinition<&str, u64> = TableDefinition::new("meta");
pub(crate) const USERS: TableDefinition<&str, &str> = TableDefinition::new("users");
pub(crate) const USERS_BY_NAME: TableDefinition<&str, &str> = TableDefinition::new("users_by_name");
pub(crate) const USERS_BY_EMAIL: TableDefinition<&str, &str> =
    TableDefinition::new("users_by_email");
pub(crate) const TRASHED_USERS: TableDefinition<&str, &str> = TableDefinition::new("trashed_users");
pub(crate) const ACCESS_TOKENS: TableDefinition<&str, &str> = TableDefinition::new("access_tokens");
pub(crate) const REFRESH_TOKENS: TableDefinition<&str, &str> =
    TableDefinition::new("refresh_tokens");
pub(crate) const NOTEBOOKS: TableDefinition<&str, &str> = TableDefinition::new("notebooks");
/// `DCFT` binary payloads keyed like [`NOTEBOOKS`] rows.
pub(crate) const NOTEBOOK_BLOBS: TableDefinition<&str, &[u8]> =
    TableDefinition::new("notebook_blobs");
pub(crate) const FOLDERS: TableDefinition<&str, &str> = TableDefinition::new("folders");
pub(crate) const USER_PREFS: TableDefinition<&str, &str> = TableDefinition::new("user_prefs");
pub(crate) const USER_CURSORS: TableDefinition<&str, u64> = TableDefinition::new("user_cursors");

/// Schema written by this server. Raise it together with a new `migrate_N_to_N+1` step.
pub const SCHEMA_VERSION: u64 = 1;
const SCHEMA_VERSION_KEY: &str = "schema_version";

/// Result of [`ServerDb::migrate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationReport {
    /// Version found before migrating (`0` = brand-new database).
    pub from_version: u64,
    pub to_version: u64,
    /// Human-readable list of steps that ran (or would run with `dry_run`).
    pub steps: Vec<String>,
    pub dry_run: bool,
}

impl ServerDb {
    pub(crate) fn ensure_tables(&self) -> Result<(), DbError> {
        let tx = self.db.begin_write()?;
        {
            tx.open_table(META)?;
            tx.open_table(USERS)?;
            tx.open_table(USERS_BY_NAME)?;
            tx.open_table(USERS_BY_EMAIL)?;
            tx.open_table(TRASHED_USERS)?;
            tx.open_table(ACCESS_TOKENS)?;
            tx.open_table(REFRESH_TOKENS)?;
            tx.open_table(NOTEBOOKS)?;
            tx.open_table(NOTEBOOK_BLOBS)?;
            tx.open_table(FOLDERS)?;
            tx.open_table(USER_PREFS)?;
            tx.open_table(USER_CURSORS)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Stored schema version (`0` if never written).
    pub fn schema_version(&self) -> Result<u64, DbError> {
        let rx = self.db.begin_read()?;
        let meta = rx.open_table(META)?;
        Ok(meta.get(SCHEMA_VERSION_KEY)?.map_or(0, |g| g.value()))
    }

    /// Brings the database to [`SCHEMA_VERSION`]. With `dry_run` nothing is written.
    pub fn migrate(&self, dry_run: bool) -> Result<MigrationReport, DbError> {
        let from_version = self.schema_version()?;
        if from_version > SCHEMA_VERSION {
            return Err(DbError::SchemaTooNew {
                found: from_version,
                supported: SCHEMA_VERSION,
            });
        }
        let mut steps = Vec::new();
        if from_version == 0 {
            steps.push(format!("initialize schema {SCHEMA_VERSION}"));
        }
        // Future steps: `if from_version < 2 { steps.push(..); if !dry_run { migrate_1_to_2(..) } }`.
        if !dry_run && from_version != SCHEMA_VERSION {
            let tx = self.db.begin_write()?;
            {
                let mut meta = tx.open_table(META)?;
                meta.insert(SCHEMA_VERSION_KEY, SCHEMA_VERSION)?;
            }
            tx.commit()?;
        }
        Ok(MigrationReport {
            from_version,
            to_version: SCHEMA_VERSION,
            steps,
            dry_run,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_support::temp_db;

    #[test]
    fn new_database_is_at_current_schema_and_migrate_is_idempotent() {
        let t = temp_db("schema");
        assert_eq!(t.db.schema_version().unwrap(), SCHEMA_VERSION);
        let report = t.db.migrate(true).unwrap();
        assert_eq!(report.from_version, SCHEMA_VERSION);
        assert!(report.steps.is_empty());
    }

    #[test]
    fn newer_schema_is_refused() {
        let t = temp_db("schema_new");
        let tx = t.db.db.begin_write().unwrap();
        {
            let mut meta = tx.open_table(META).unwrap();
            meta.insert(SCHEMA_VERSION_KEY, SCHEMA_VERSION + 1).unwrap();
        }
        tx.commit().unwrap();
        assert!(matches!(
            t.db.migrate(false),
            Err(DbError::SchemaTooNew { .. })
        ));
    }
}
