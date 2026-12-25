//! SQLite journal store.
//!
//! One row per entry. The entry body is stored as readable JSON; the hash
//! chain covers its canonical encoding (see `jackline_core::entry`).
//! WAL mode with `synchronous=FULL`, so an appended intent survives a crash
//! before the host is allowed to act (spec G6).
//!
//! Reading a run also checks two things the hash chain can't:
//!
//! - **Unknown fields.** A field in a stored body that its entry type doesn't
//!   have would be dropped when parsing, so the chain wouldn't notice it. It
//!   is reported as an edit (or a journal written by a newer Jackline).
//! - **Truncation.** Each run's head (its last entry's position and hash) is
//!   kept in `heads`, written with the entries, and signed when a journal key
//!   is set (see `jackline_core::seal`).

#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::Mutex;

use jackline_core::entry::JOURNAL_FORMAT_VERSION;
use jackline_core::seal;
use jackline_core::{Entry, JournalStore, StoreError, StoredEntry};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

pub struct SqliteStore {
    conn: Mutex<Connection>,
    key: Option<[u8; 32]>,
}

fn err(e: impl std::fmt::Display) -> StoreError {
    StoreError(e.to_string())
}

impl SqliteStore {
    /// Open a journal file. Run heads are signed with the journal key in
    /// `JACKLINE_JOURNAL_KEY`, if it is set.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::open_with_key(path, seal::key_from_env())
    }

    pub fn open_with_key(
        path: impl AsRef<Path>,
        key: Option<[u8; 32]>,
    ) -> Result<Self, StoreError> {
        let conn = Connection::open(path).map_err(err)?;
        Self::init(conn, key)
    }

    pub fn in_memory() -> Result<Self, StoreError> {
        Self::init(
            Connection::open_in_memory().map_err(err)?,
            seal::key_from_env(),
        )
    }

    /// Write a new single-file journal containing `entries`. The output must
    /// not exist. After writing, the WAL is checkpointed and the file is
    /// switched out of WAL mode so the fixture can be copied on its own.
    pub fn write_snapshot(
        path: impl AsRef<Path>,
        entries: &[StoredEntry],
    ) -> Result<(), StoreError> {
        let path = path.as_ref();
        if path.exists() {
            return Err(StoreError(format!(
                "snapshot output `{}` already exists; choose another path",
                path.display()
            )));
        }
        if entries.is_empty() {
            return Err(StoreError("cannot write an empty snapshot".into()));
        }
        let result = (|| {
            let store = Self::open(path)?;
            JournalStore::append(&store, entries)?;
            let conn = store.conn.lock().unwrap();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA journal_mode=DELETE;")
                .map_err(err)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(path);
            for suffix in ["-wal", "-shm"] {
                let mut side = path.as_os_str().to_os_string();
                side.push(suffix);
                let _ = std::fs::remove_file(std::path::PathBuf::from(side));
            }
        }
        result
    }

    fn init(conn: Connection, key: Option<[u8; 32]>) -> Result<Self, StoreError> {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(err)?;
        conn.pragma_update(None, "synchronous", "FULL")
            .map_err(err)?;
        // Wait for another process holding the SQLite write lock (for example
        // a concurrent `prune` or `erase`) instead of failing immediately.
        conn.busy_timeout(std::time::Duration::from_secs(5))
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
             CREATE TABLE IF NOT EXISTS heads (
                run_id    TEXT    PRIMARY KEY,
                seq       INTEGER NOT NULL,
                hash      BLOB    NOT NULL,
                mac       BLOB
             );
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )
        .map_err(err)?;
        conn.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES ('format_version', ?1)",
            params![JOURNAL_FORMAT_VERSION],
        )
        .map_err(err)?;
        let version: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'format_version'",
                [],
                |r| r.get(0),
            )
            .map_err(err)?;
        if version != JOURNAL_FORMAT_VERSION {
            return Err(err(format!(
                "journal format version {version} isn't supported by this Jackline (supported: {JOURNAL_FORMAT_VERSION}); upgrade Jackline or migrate the journal"
            )));
        }
        Ok(Self {
            conn: Mutex::new(conn),
            key,
        })
    }
}

/// The path of the first field in `stored` that `known` (the same entry
/// serialized again) doesn't have. Fields missing from `stored` are fine:
/// older journals don't have newer optional fields.
fn unknown_field(stored: &Value, known: &Value, path: &str) -> Option<String> {
    match (stored, known) {
        (Value::Object(s), Value::Object(k)) => s.iter().find_map(|(key, v)| {
            let p = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            match k.get(key) {
                Some(kv) => unknown_field(v, kv, &p),
                None => Some(p),
            }
        }),
        (Value::Array(s), Value::Array(k)) => s
            .iter()
            .zip(k)
            .enumerate()
            .find_map(|(i, (a, b))| unknown_field(a, b, &format!("{path}[{i}]"))),
        _ => None,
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
            // Each run's head moves to its last entry, in the same transaction.
            let mut heads: std::collections::BTreeMap<&str, &StoredEntry> = Default::default();
            for e in entries {
                let h = heads.entry(e.run_id.as_str()).or_insert(e);
                if e.seq >= h.seq {
                    *h = e;
                }
            }
            let mut head_stmt = tx
                .prepare_cached(
                    "INSERT INTO heads (run_id, seq, hash, mac) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (run_id) DO UPDATE SET seq = excluded.seq, hash = excluded.hash, mac = excluded.mac",
                )
                .map_err(err)?;
            for (run_id, e) in heads {
                let mac = self.key.map(|k| seal::head_mac(&k, run_id, e.seq, &e.hash));
                head_stmt
                    .execute(params![
                        run_id,
                        e.seq as i64,
                        &e.hash[..],
                        mac.as_ref().map(|m| &m[..])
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
                "SELECT seq, prev_hash, hash, body, kind FROM entries WHERE run_id = ?1 ORDER BY seq",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map(params![run_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(err)?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, prev, hash, body, kind) = row.map_err(err)?;
            let entry: Entry = serde_json::from_str(&body).map_err(err)?;
            if kind != kind_name(&entry) {
                return Err(StoreError::tampered(format!(
                    "run {run_id}, entry {seq}: its kind column says `{kind}` but the entry is `{}`; the journal was edited",
                    kind_name(&entry)
                )));
            }
            let stored: Value = serde_json::from_str(&body).map_err(err)?;
            let known = serde_json::to_value(&entry).map_err(err)?;
            if let Some(field) = unknown_field(&stored, &known, "") {
                return Err(StoreError::tampered(format!(
                    "run {run_id}, entry {seq}: field `{field}` isn't part of the entry; the journal was edited, or written by a newer Jackline"
                )));
            }
            out.push(StoredEntry {
                run_id: run_id.to_string(),
                seq: seq as u64,
                prev_hash: to_digest(prev)?,
                hash: to_digest(hash)?,
                entry,
            });
        }
        drop(stmt);
        let head: Option<(i64, Vec<u8>, Option<Vec<u8>>)> = conn
            .query_row(
                "SELECT seq, hash, mac FROM heads WHERE run_id = ?1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(err)?;
        if out.is_empty() && head.is_none() {
            return Ok(out);
        }
        let last = out.last().map(|e| (e.seq, &e.hash[..]));
        let head = head
            .as_ref()
            .map(|(s, h, m)| (*s as u64, &h[..], m.as_deref()));
        if let Some(problem) = seal::check_head(self.key.as_ref(), run_id, head, last) {
            return Err(StoreError::tampered(problem));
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

    /// A journal with one short run, written with `key`.
    fn recorded(name: &str, key: Option<[u8; 32]>) -> (std::path::PathBuf, SqliteStore) {
        let dir = std::env::temp_dir().join(format!("jackline-test-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("runs.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut k = Kernel::new(Arc::new(SqliteStore::open_with_key(&path, key).unwrap()));
            k.start_run(
                "r",
                json!({}),
                None,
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
            k.complete("r", effect_id, Outcome::Ok { value: json!(1) }, None)
                .unwrap();
            k.end_run("r", "completed", None, None).unwrap();
        }
        let store = SqliteStore::open_with_key(&path, key).unwrap();
        (path, store)
    }

    fn exec(store: &SqliteStore, sql: &str) {
        store.conn.lock().unwrap().execute(sql, []).unwrap();
    }

    #[test]
    fn an_added_field_is_detected() {
        let (_, store) = recorded("extra", None);
        assert!(store.read("r").is_ok());
        exec(
            &store,
            "UPDATE entries SET body = json_set(body, '$.approved_by', 'mallory') WHERE seq = 1",
        );
        let body: String = store
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT body FROM entries WHERE seq = 1", [], |r| r.get(0))
            .unwrap();
        assert!(body.contains("mallory"), "{body}");
        let e = store.read("r").unwrap_err().to_string();
        assert!(e.contains("approved_by") && e.contains("edited"), "{e}");
    }

    #[test]
    fn a_changed_kind_column_is_detected() {
        let (_, store) = recorded("kind", None);
        exec(&store, "UPDATE entries SET kind = 'refused' WHERE seq = 1");
        assert!(store
            .read("r")
            .unwrap_err()
            .to_string()
            .contains("kind column"));
    }

    #[test]
    fn removing_the_last_entries_is_detected() {
        let (_, store) = recorded("truncate", None);
        exec(&store, "DELETE FROM entries WHERE seq >= 2");
        let e = store.read("r").unwrap_err().to_string();
        assert!(e.contains("entries were removed"), "{e}");
        // Deleting every entry but leaving the head is caught too.
        exec(&store, "DELETE FROM entries");
        assert!(store.read("r").is_err());
    }

    #[test]
    fn removed_middle_entries_and_relinked_hashes_are_detected() {
        // A middle entry removed: the head still matches the last entry, but
        // the chain's sequence has a gap.
        let (_, store) = recorded("middle", None);
        exec(&store, "DELETE FROM entries WHERE seq = 2");
        let kernel = Kernel::new(Arc::new(store));
        let err = kernel.entries("r").unwrap_err().to_string();
        assert!(err.contains("damaged or was edited"), "{err}");
        assert!(err.contains("entry 3"), "{err}");

        // A rewritten previous-hash link: the stored hash column is intact,
        // but the link to the entry before it is not.
        let (_, store) = recorded("relink", None);
        exec(
            &store,
            "UPDATE entries SET prev_hash = zeroblob(32) WHERE seq = 1",
        );
        let entries = store.read("r").unwrap();
        assert_eq!(verify_chain(&entries), Err(1));
        let kernel = Kernel::new(Arc::new(store));
        assert!(kernel.entries("r").is_err());
    }

    #[test]
    fn journals_from_before_heads_still_load() {
        let (_, store) = recorded("old", None);
        exec(&store, "DELETE FROM heads");
        assert_eq!(store.read("r").unwrap().len(), 4);
    }

    #[test]
    fn with_a_key_a_rewritten_head_is_detected() {
        let key = Some(jackline_core::seal::derive_key("test secret"));
        let (path, store) = recorded("keyed", key);
        assert_eq!(store.read("r").unwrap().len(), 4);
        // Truncate and move the head to match, without the key.
        exec(&store, "DELETE FROM entries WHERE seq = 3");
        exec(
            &store,
            "UPDATE heads SET seq = 2, hash = (SELECT hash FROM entries WHERE seq = 2)",
        );
        let e = store.read("r").unwrap_err().to_string();
        assert!(e.contains("signature"), "{e}");
        // Without the key the same journal reads, since the head now matches.
        let unkeyed = SqliteStore::open_with_key(&path, None).unwrap();
        assert_eq!(unkeyed.read("r").unwrap().len(), 3);
        // With a key, a run without a head can't be vouched for.
        exec(&store, "DELETE FROM heads");
        assert!(store
            .read("r")
            .unwrap_err()
            .to_string()
            .contains("no recorded head"));
    }

    #[test]
    fn a_concurrent_writer_waits_for_the_sqlite_lock() {
        let dir = std::env::temp_dir().join(format!("jackline-busy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("busy.db");
        let _ = std::fs::remove_file(&path);
        let store = Arc::new(SqliteStore::open(&path).unwrap());
        let blocker = Connection::open(&path).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        let writer = {
            let store = store.clone();
            std::thread::spawn(move || {
                let entry = StoredEntry::new(
                    "busy",
                    0,
                    [0; 32],
                    Entry::RunEnded {
                        status: "completed".into(),
                        output: None,
                        output_digest: None,
                        error: None,
                        spent: Default::default(),
                    },
                );
                store.append(&[entry])
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(150));
        blocker.execute_batch("COMMIT").unwrap();
        writer
            .join()
            .unwrap()
            .expect("writer waited instead of failing immediately");
        assert_eq!(store.list_runs().unwrap(), vec!["busy".to_string()]);
        assert_eq!(
            store
                .conn
                .lock()
                .unwrap()
                .query_row("PRAGMA busy_timeout", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            5_000
        );
    }

    #[test]
    fn format_1_schema_is_frozen() {
        let dir = std::env::temp_dir().join(format!("jackline-schema-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("schema.db");
        let _ = std::fs::remove_file(&path);
        let store = SqliteStore::open(&path).unwrap();
        let conn = store.conn.lock().unwrap();
        let columns = |table: &str| -> Vec<String> {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT name FROM pragma_table_info('{table}') ORDER BY cid"
                ))
                .unwrap();
            stmt.query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
        };
        assert_eq!(
            columns("entries"),
            ["run_id", "seq", "kind", "prev_hash", "hash", "body"]
        );
        assert_eq!(columns("heads"), ["run_id", "seq", "hash", "mac"]);
        assert_eq!(columns("meta"), ["key", "value"]);
        let version: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'format_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(version, "1");
        assert_eq!(JOURNAL_FORMAT_VERSION, "1");
    }

    #[test]
    fn future_journal_format_versions_are_refused() {
        let dir = std::env::temp_dir().join(format!("jackline-format-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("future.db");
        let _ = std::fs::remove_file(&path);
        drop(SqliteStore::open(&path).unwrap());
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute(
                "UPDATE meta SET value = '2' WHERE key = 'format_version'",
                [],
            )
            .unwrap();
        }
        let err = match SqliteStore::open(&path) {
            Ok(_) => panic!("newer journal format must be refused"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("journal format version 2"), "{err}");
        assert!(err.contains("supported: 1"), "{err}");
    }
}
