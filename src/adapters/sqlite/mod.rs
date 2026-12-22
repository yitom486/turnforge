//! SQLite owns transaction boundaries, ticket rotation and schema upgrades.
use crate::{Error, Result};
use rusqlite::{Connection, TransactionBehavior};
use std::{path::Path, time::Duration};
mod ledger;
mod notes;
mod workflow;

pub struct SqliteStore(Connection);
const APPLICATION_ID: i32 = 0x41474831;
const SCHEMA_VERSION: i32 = 11;

fn transaction(db: &mut Connection) -> Result<rusqlite::Transaction<'_>> {
    Ok(db.transaction_with_behavior(TransactionBehavior::Immediate)?)
}

fn changed(count: usize) -> Result<()> {
    if count == 1 {
        Ok(())
    } else {
        Err(Error::Stale)
    }
}

impl SqliteStore {
    /// Open a dedicated SQLite database. Refuse unrelated schemas and future versions.
    pub(crate) fn open(path: impl AsRef<Path>) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", true)?;
        let tx = transaction(&mut db)?;
        let id: i32 = tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
        let version: i32 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match (id, version) {
            (0, 0)
                if !tx
                    .prepare("SELECT 1 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'")?
                    .exists([])? =>
            {
                tx.execute_batch(include_str!("../../migrations/001.sql"))?
            }
            (APPLICATION_ID, 1..=SCHEMA_VERSION) => (),
            _ => return Err(Error::DatabaseFormat),
        }
        if version < 2 {
            tx.execute_batch(include_str!("../../migrations/002.sql"))?;
        }
        if version < 3 {
            tx.execute_batch(include_str!("../../migrations/003.sql"))?;
        }
        if version < 4 {
            tx.execute_batch(include_str!("../../migrations/004.sql"))?;
        }
        if version < 5 {
            tx.execute_batch(include_str!("../../migrations/005.sql"))?;
        }
        if version < 6 {
            tx.execute_batch(include_str!("../../migrations/006.sql"))?;
        }
        if version < 7 {
            tx.execute_batch(include_str!("../../migrations/007.sql"))?;
        }
        if version < 8 {
            tx.execute_batch(include_str!("../../migrations/008.sql"))?;
        }
        if version < 9 {
            tx.execute_batch(include_str!("../../migrations/009.sql"))?;
        }
        if version < 10 {
            tx.execute_batch(include_str!("../../migrations/010.sql"))?;
        }
        if version < 11 {
            tx.execute_batch(include_str!("../../migrations/011.sql"))?;
        }
        // An optional derived cache, independent of receipt/schema versions.
        // A v11 database is still usable by clients without title support.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS agent_titles(
            session INTEGER PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
            title TEXT NOT NULL
        ) STRICT;",
        )?;
        tx.commit()?;
        Ok(Self(db))
    }

    #[cfg(feature = "mcp")]
    pub(crate) fn open_existing(path: impl AsRef<Path>, writable: bool) -> Result<Self> {
        use rusqlite::OpenFlags;
        let flags = if writable {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let db = Connection::open_with_flags(path, flags)?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.busy_timeout(Duration::from_secs(5))?;
        let id: i32 = db.pragma_query_value(None, "application_id", |r| r.get(0))?;
        let version: i32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if (id, version) != (APPLICATION_ID, SCHEMA_VERSION) {
            return Err(Error::DatabaseFormat);
        }
        Ok(Self(db))
    }
}
