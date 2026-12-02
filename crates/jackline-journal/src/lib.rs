//! SQLite journal store.
//!
//! One row per entry. The entry body is stored as readable JSON; the hash
//! chain covers its canonical encoding (see `jackline_core::entry`).
//! WAL mode with `synchronous=FULL`, so an appended intent survives a crash
//! before the host is allowed to act (spec G6).

use std::path::Path;
use std::sync::Mutex;

use jackline_core::{Entry, JournalStore, StoreError, StoredEntry};
use rusqlite::{params, Connection};

pub struct SqliteStore {
    conn: Mutex<Connection>,
}

fn err(e: impl std::fmt::Display) -> StoreError {
    StoreError(e.to_string())
}

impl SqliteStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let conn = Connection::open(path).map_err(err)?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory().map_err(err)?)
    }

    fn init(conn: Connection) -> Result<Self, StoreError> {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(err)?;
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(err)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS entries (
                run_id    TEXT    NOT NULL,
                seq       INTEGER NOT NULL,
                kind      TEXT    NOT NULL,
                prev_hash BLOB    NOT NULL,
                hash      BLOB    NOT NULL,
                body      TEXT    NOT NULL,
                PRIMARY KEY (run_id, seq)
             );
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT OR IGNORE INTO meta (key, value) VALUES ('format_version', '1');",
        )
        .map_err(err)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
}

fn kind_name(entry: &Entry) -> &'static str {
    match entry {
        Entry::RunStarted { .. } => "run_started",
        Entry::Intent { .. } => "intent",
        Entry::Result { .. } => "result",
        Entry::Refused { .. } => "refused",
        Entry::SubRunStarted { .. } => "sub_run_started",
        Entry::SubRunEnded { .. } => "sub_run_ended",
        Entry::GrantIssued { .. } => "grant_issued",
        Entry::Reveal { .. } => "reveal",
        Entry::Relabel { .. } => "relabel",
        Entry::ApprovalRequested { .. } => "approval_requested",
        Entry::ApprovalDecided { .. } => "approval_decided",
        Entry::InDoubtResolved { .. } => "in_doubt_resolved",
        Entry::Resumed { .. } => "resumed",
        Entry::RunEnded { .. } => "run_ended",
    }
}

fn to_digest(bytes: Vec<u8>) -> Result<[u8; 32], StoreError> {
    bytes
        .try_into()
        .map_err(|_| StoreError("stored hash is not 32 bytes".into()))
}

impl JournalStore for SqliteStore {
    fn append(&self, entries: &[StoredEntry]) -> Result<(), StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction().map_err(err)?;
        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO entries (run_id, seq, kind, prev_hash, hash, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )
                .map_err(err)?;
            for e in entries {
                let body = serde_json::to_string(&e.entry).map_err(err)?;
                stmt.execute(params![
                    e.run_id,
                    e.seq as i64,
                    kind_name(&e.entry),
                    &e.prev_hash[..],
                    &e.hash[..],
                    body
                ])
                .map_err(err)?;
            }
        }
        tx.commit().map_err(err)
    }

    fn read(&self, run_id: &str) -> Result<Vec<StoredEntry>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn
            .prepare_cached(
                "SELECT seq, prev_hash, hash, body FROM entries WHERE run_id = ?1 ORDER BY seq",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![run_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(err)?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, prev, hash, body) = row.map_err(err)?;
            out.push(StoredEntry {
                run_id: run_id.to_string(),
                seq: seq as u64,
                prev_hash: to_digest(prev)?,
                hash: to_digest(hash)?,
                entry: serde_json::from_str(&body).map_err(err)?,
            });
        }
        Ok(out)
    }

    fn list_runs(&self) -> Result<Vec<String>, StoreError> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn
            .prepare_cached("SELECT DISTINCT run_id FROM entries ORDER BY run_id")
            .map_err(err)?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jackline_core::entry::verify_chain;
    use jackline_core::entry::BudgetConfig;
    use jackline_core::pricing::PriceBook;
    use jackline_core::{EffectRequest, Kernel, Outcome, Proposal};
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn a_recorded_run_survives_reopening_the_file() {
        let dir = std::env::temp_dir().join(format!("jackline-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("runs.db");
        let _ = std::fs::remove_file(&path);

        {
            let mut k = Kernel::new(Arc::new(SqliteStore::open(&path).unwrap()));
            k.start_run(
                "r",
                json!({"in": 1}),
                Some("git:abc".into()),
                0,
                BudgetConfig::default(),
                PriceBook::default(),
                Default::default(),
                None,
                false,
            )
            .unwrap();
            let req = EffectRequest::basic("root", "host", "search", json!({"q": "x"}));
            let Proposal::Allowed { effect_id, .. } = k.propose("r", req).unwrap() else {
                panic!()
            };
            k.complete(
                "r",
                effect_id,
                Outcome::Ok {
                    value: json!(["hit"]),
                },
                None,
            )
            .unwrap();
            k.end_run("r", "completed", Some(json!("ok")), None)
                .unwrap();
        }

        let store = SqliteStore::open(&path).unwrap();
        let entries = store.read("r").unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(verify_chain(&entries), Ok(()));
        assert_eq!(store.list_runs().unwrap(), vec!["r".to_string()]);

        // Editing a stored body breaks the chain.
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE entries SET body = replace(body, 'hit', 'miss') WHERE seq = 2",
                [],
            )
            .unwrap();
        assert_eq!(verify_chain(&store.read("r").unwrap()), Err(2));
        std::fs::remove_dir_all(&dir).ok();
    }
}
