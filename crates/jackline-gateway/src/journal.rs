//! The gateway's journal: one row per call, in SQLite.
//!
//! A row is written before the call is forwarded and completed when it
//! finishes. Prompts and outputs are never stored, only their BLAKE3 hashes,
//! so the journal holds no personal data from the conversation (spec W5's
//! `hashed` mode). Completed rows of a run form a hash chain in the order they
//! finished; `verify` checks it.
//!
//! This slice keeps its own table. Moving the gateway onto the kernel's run
//! journal, so the `jackline` CLI can read it, comes with W5.

use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

pub const FORMAT: &str = "jackline-gateway-1";

/// What is known when a call starts.
#[derive(Debug, Clone, Serialize)]
pub struct Start {
    pub run_id: String,
    pub started_ms: u64,
    pub scope: String,
    pub endpoint: String,
    pub model: Option<String>,
    pub price_key: Option<String>,
    pub stream: bool,
    pub mode: String,
    /// `ok`, `would_refuse_budget`, `would_refuse_rate`, `would_refuse_unknown_price`,
    /// `refused_budget`, `refused_rate`, `refused_unknown_price` or `unmetered`.
    pub verdict: String,
    /// The limit that was hit, or other notes, as JSON.
    pub detail: Option<String>,
    pub reserved_micros: u64,
    pub input_bound: u64,
    pub output_cap: u64,
    pub request_hash: String,
    pub overhead_us: u64,
}

/// What is known when it ends.
#[derive(Debug, Clone, Serialize, Default)]
pub struct Finish {
    pub finished_ms: u64,
    pub status: u16,
    pub cost_micros: Option<u64>,
    /// The cost is the reservation, because the provider reported no usage.
    pub estimated: bool,
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub ttfb_ms: Option<u64>,
    pub response_hash: Option<String>,
    pub note: Option<String>,
}

/// A call the gateway stopped in the middle of, closed at the next start.
#[derive(Debug, Clone)]
pub struct Interrupted {
    pub scope: String,
    pub started_ms: u64,
    pub reserved_micros: u64,
}

pub struct Journal {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone)]
pub struct Row {
    pub id: i64,
    pub run_id: String,
    pub seq: i64,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub scope: String,
    pub endpoint: String,
    pub model: Option<String>,
    pub mode: String,
    pub verdict: String,
    pub reserved_micros: u64,
    pub cost_micros: Option<u64>,
    pub estimated: bool,
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub status: Option<u16>,
    pub overhead_us: u64,
    pub ttfb_ms: Option<u64>,
}

impl Journal {
    pub fn open(path: &Path) -> Result<Self> {
        let conn =
            Connection::open(path).with_context(|| format!("can't open {}", path.display()))?;
        Self::init(conn)
    }

    pub fn open_read_only(path: &Path) -> Result<Self> {
        if !path.exists() {
            anyhow::bail!("no journal at {}", path.display());
        }
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(Journal {
            conn: Mutex::new(conn),
        })
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // A row survives the gateway crashing; NORMAL may lose the last rows on
        // power loss, which only makes the next start count less spend.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS calls (
                id              INTEGER PRIMARY KEY,
                run_id          TEXT    NOT NULL,
                seq             INTEGER NOT NULL,
                started_ms      INTEGER NOT NULL,
                finished_ms     INTEGER,
                scope           TEXT    NOT NULL,
                endpoint        TEXT    NOT NULL,
                model           TEXT,
                price_key       TEXT,
                stream          INTEGER NOT NULL,
                mode            TEXT    NOT NULL,
                verdict         TEXT    NOT NULL,
                detail          TEXT,
                reserved_micros INTEGER NOT NULL,
                input_bound     INTEGER NOT NULL,
                output_cap      INTEGER NOT NULL,
                request_hash    TEXT    NOT NULL,
                overhead_us     INTEGER NOT NULL,
                status          INTEGER,
                cost_micros     INTEGER,
                estimated       INTEGER,
                input_tokens    INTEGER,
                cached_tokens   INTEGER,
                output_tokens   INTEGER,
                ttfb_ms         INTEGER,
                response_hash   TEXT,
                note            TEXT,
                fseq            INTEGER,
                prev_hash       TEXT,
                hash            TEXT,
                UNIQUE (run_id, seq)
             );
             CREATE INDEX IF NOT EXISTS calls_started ON calls (started_ms);
             CREATE INDEX IF NOT EXISTS calls_scope ON calls (scope);
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES ('format', ?1)",
            params![FORMAT],
        )?;
        let format: String =
            conn.query_row("SELECT value FROM meta WHERE key = 'format'", [], |r| {
                r.get(0)
            })?;
        if format != FORMAT {
            anyhow::bail!("journal format is {format}, this gateway writes {FORMAT}");
        }
        Ok(Journal {
            conn: Mutex::new(conn),
        })
    }

    /// Record a call before it is forwarded. Returns the row id.
    pub fn start(&self, s: &Start) -> Result<i64> {
        let conn = self.conn.lock().expect("journal lock");
        let seq: i64 = conn.query_row(
            "SELECT COALESCE(MAX(seq), -1) + 1 FROM calls WHERE run_id = ?1",
            params![s.run_id],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT INTO calls (run_id, seq, started_ms, scope, endpoint, model, price_key, stream,
                mode, verdict, detail, reserved_micros, input_bound, output_cap, request_hash, overhead_us)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                s.run_id,
                seq,
                s.started_ms as i64,
                s.scope,
                s.endpoint,
                s.model,
                s.price_key,
                s.stream,
                s.mode,
                s.verdict,
                s.detail,
                s.reserved_micros as i64,
                s.input_bound as i64,
                s.output_cap as i64,
                s.request_hash,
                s.overhead_us as i64,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Complete a call and add it to its run's hash chain.
    pub fn finish(&self, id: i64, f: &Finish) -> Result<()> {
        let mut conn = self.conn.lock().expect("journal lock");
        let tx = conn.transaction()?;
        let run_id: String =
            tx.query_row("SELECT run_id FROM calls WHERE id = ?1", params![id], |r| {
                r.get(0)
            })?;
        let last: Option<(i64, String)> = tx
            .query_row(
                "SELECT fseq, hash FROM calls WHERE run_id = ?1 AND fseq IS NOT NULL
                 ORDER BY fseq DESC LIMIT 1",
                params![run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (fseq, prev_hash) = match last {
            Some((n, h)) => (n + 1, h),
            None => (0, String::new()),
        };
        tx.execute(
            "UPDATE calls SET finished_ms = ?2, status = ?3, cost_micros = ?4, estimated = ?5,
                input_tokens = ?6, cached_tokens = ?7, output_tokens = ?8, ttfb_ms = ?9,
                response_hash = ?10, note = ?11, fseq = ?12, prev_hash = ?13
             WHERE id = ?1",
            params![
                id,
                f.finished_ms as i64,
                f.status,
                f.cost_micros.map(|v| v as i64),
                f.estimated,
                f.input_tokens.map(|v| v as i64),
                f.cached_tokens.map(|v| v as i64),
                f.output_tokens.map(|v| v as i64),
                f.ttfb_ms.map(|v| v as i64),
                f.response_hash,
                f.note,
                fseq,
                prev_hash,
            ],
        )?;
        let hash = row_hash(&tx, id)?;
        tx.execute(
            "UPDATE calls SET hash = ?2 WHERE id = ?1",
            params![id, hash],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Calls that started but never finished (the gateway stopped mid-call).
    /// They are completed with their reservation as an estimated cost.
    pub fn close_interrupted(&self, now_ms: u64) -> Result<Vec<Interrupted>> {
        let open: Vec<(i64, i64, String, i64)> = {
            let conn = self.conn.lock().expect("journal lock");
            let mut stmt = conn.prepare(
                "SELECT id, reserved_micros, scope, started_ms FROM calls WHERE finished_ms IS NULL",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut closed = Vec::new();
        for (id, reserved, scope, started) in open {
            self.finish(
                id,
                &Finish {
                    finished_ms: now_ms,
                    cost_micros: Some(reserved as u64),
                    estimated: true,
                    note: Some("interrupted: the gateway stopped before the call finished".into()),
                    ..Finish::default()
                },
            )?;
            closed.push(Interrupted {
                scope,
                started_ms: started as u64,
                reserved_micros: reserved as u64,
            });
        }
        Ok(closed)
    }

    pub fn rows_since(&self, since_ms: u64) -> Result<Vec<Row>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT id, run_id, seq, started_ms, finished_ms, scope, endpoint, model, mode, verdict,
                reserved_micros, cost_micros, estimated, input_tokens, cached_tokens, output_tokens,
                status, overhead_us, ttfb_ms
             FROM calls WHERE started_ms >= ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![since_ms as i64], |r| {
            Ok(Row {
                id: r.get(0)?,
                run_id: r.get(1)?,
                seq: r.get(2)?,
                started_ms: r.get::<_, i64>(3)? as u64,
                finished_ms: r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
                scope: r.get(5)?,
                endpoint: r.get(6)?,
                model: r.get(7)?,
                mode: r.get(8)?,
                verdict: r.get(9)?,
                reserved_micros: r.get::<_, i64>(10)? as u64,
                cost_micros: r.get::<_, Option<i64>>(11)?.map(|v| v as u64),
                estimated: r.get::<_, Option<bool>>(12)?.unwrap_or(false),
                input_tokens: r.get::<_, Option<i64>>(13)?.map(|v| v as u64),
                cached_tokens: r.get::<_, Option<i64>>(14)?.map(|v| v as u64),
                output_tokens: r.get::<_, Option<i64>>(15)?.map(|v| v as u64),
                status: r.get::<_, Option<u16>>(16)?,
                overhead_us: r.get::<_, i64>(17)? as u64,
                ttfb_ms: r.get::<_, Option<i64>>(18)?.map(|v| v as u64),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Check every run's hash chain. Returns the problems found.
    pub fn verify(&self) -> Result<Vec<String>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut problems = Vec::new();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, fseq, prev_hash, hash FROM calls
             WHERE fseq IS NOT NULL ORDER BY run_id, fseq",
        )?;
        let rows: Vec<(i64, String, i64, String, Option<String>)> = stmt
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut prev: Option<(String, i64, String)> = None;
        for (id, run, fseq, prev_hash, hash) in rows {
            let expected_prev = match &prev {
                Some((r, n, h)) if *r == run => {
                    if fseq != n + 1 {
                        problems.push(format!("run {run}: call {id} skips position {}", n + 1));
                    }
                    h.clone()
                }
                _ => {
                    if fseq != 0 {
                        problems.push(format!("run {run}: the chain doesn't start at 0"));
                    }
                    String::new()
                }
            };
            if prev_hash != expected_prev {
                problems.push(format!(
                    "run {run}: call {id} doesn't link to the call before it"
                ));
            }
            let actual = row_hash(&conn, id)?;
            if hash.as_deref() != Some(actual.as_str()) {
                problems.push(format!(
                    "run {run}: call {id} was changed after it was written"
                ));
            }
            // Link on the stored hash: an edited row is reported once, and a
            // row whose stored hash was rewritten breaks the next link.
            prev = Some((run, fseq, hash.unwrap_or_default()));
        }
        Ok(problems)
    }
}

/// The hash of a completed row: every column except `hash`, in a fixed order.
fn row_hash(conn: &Connection, id: i64) -> Result<String> {
    let mut stmt = conn.prepare("SELECT * FROM calls WHERE id = ?1")?;
    let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let mut hasher = blake3::Hasher::new();
    hasher.update(FORMAT.as_bytes());
    stmt.query_row(params![id], |r| {
        for (i, name) in names.iter().enumerate() {
            if name == "hash" {
                continue;
            }
            let v: rusqlite::types::Value = r.get(i)?;
            let text = match v {
                rusqlite::types::Value::Null => "\u{0}null".to_string(),
                rusqlite::types::Value::Integer(n) => format!("i{n}"),
                rusqlite::types::Value::Real(f) => format!("f{f}"),
                rusqlite::types::Value::Text(t) => format!("t{t}"),
                rusqlite::types::Value::Blob(b) => format!("b{}", hex::encode(b)),
            };
            hasher.update(name.as_bytes());
            hasher.update(&(text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
        Ok(())
    })?;
    Ok(hasher.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(run: &str) -> Start {
        Start {
            run_id: run.into(),
            started_ms: 1,
            scope: "p/s:1".into(),
            endpoint: "responses".into(),
            model: Some("gpt-5.5".into()),
            price_key: Some("gpt-5.5".into()),
            stream: true,
            mode: "shadow".into(),
            verdict: "ok".into(),
            detail: None,
            reserved_micros: 500,
            input_bound: 10,
            output_cap: 20,
            request_hash: "abc".into(),
            overhead_us: 300,
        }
    }

    #[test]
    fn rows_chain_and_tampering_is_found() {
        let dir = std::env::temp_dir().join(format!("jlgw-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("j.db");
        let _ = std::fs::remove_file(&path);
        let j = Journal::open(&path).unwrap();
        for _ in 0..3 {
            let id = j.start(&start("r1")).unwrap();
            j.finish(
                id,
                &Finish {
                    finished_ms: 2,
                    status: 200,
                    cost_micros: Some(100),
                    ..Finish::default()
                },
            )
            .unwrap();
        }
        let open = j.start(&start("r2")).unwrap();
        assert!(j.verify().unwrap().is_empty());
        assert_eq!(j.close_interrupted(5).unwrap().len(), 1);
        let rows = j.rows_since(0).unwrap();
        assert_eq!(rows.len(), 4);
        let interrupted = rows.iter().find(|r| r.id == open).unwrap();
        assert!(interrupted.estimated);
        assert_eq!(interrupted.cost_micros, Some(500));
        {
            let conn = j.conn.lock().unwrap();
            conn.execute(
                "UPDATE calls SET cost_micros = 1 WHERE seq = 1 AND run_id = 'r1'",
                [],
            )
            .unwrap();
        }
        let problems = j.verify().unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("changed"));
    }
}
