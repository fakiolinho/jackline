//! The gateway's journal: one row per call, in SQLite.
//!
//! A row is written before the call is forwarded and completed when it
//! finishes. Completed rows of a run form a hash chain in the order they
//! finished; `verify` checks it.
//!
//! The chain covers BLAKE3 hashes of the prompt and the output, never their
//! text. In `full` payload mode the redacted texts are stored in a separate
//! table, so they can be erased (`erase`) or expire (`prune`) without breaking
//! the chain. Every erasure is itself recorded, in a hash-chained log.
//!
//! The gateway keeps its own tables. Moving it onto the kernel's run journal,
//! so the `jackline` CLI can read it, is still to do.

use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub const FORMAT: &str = "jackline-gateway-2";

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
    /// The gateway key's stable id (`None` for anonymous/legacy rows).
    pub key_id: Option<String>,
    /// `ok`, `would_refuse_budget`, `would_refuse_rate`, `would_refuse_unknown_price`,
    /// `refused_budget`, `refused_rate`, `refused_unknown_price`, the tripwire
    /// verdicts, or `unmetered`.
    pub verdict: String,
    /// The limit that was hit, or other notes, as JSON.
    pub detail: Option<String>,
    pub reserved_micros: u64,
    pub input_bound: u64,
    pub output_cap: u64,
    pub request_hash: String,
    pub overhead_us: u64,
    /// `full`, `hashed` or `none`.
    pub payload_mode: String,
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
    /// The worst tool-policy verdict: `ok`, `would_block_tool`,
    /// `would_block_flow`, `blocked_tool` or `blocked_flow`.
    pub tool_verdict: Option<String>,
    /// Every checked tool call, as JSON.
    pub tool_detail: Option<String>,
    /// The provider's host (with the port, if not the default).
    pub upstream_host: Option<String>,
    /// `TLSv1.3` or `TLSv1.2`; `None` for plain HTTP or no connection.
    pub tls_version: Option<String>,
    /// The negotiated key exchange group, for example `X25519MLKEM768`.
    pub tls_group: Option<String>,
    /// `pq`, `not_pq`, `would_refuse_not_pq`, `refused_not_pq` or `unknown`;
    /// `None` if the call wasn't forwarded.
    pub egress: Option<String>,
    /// The Responses API response id the provider returned, when there is one.
    pub response_id: Option<String>,
    /// Responses continuation metadata, as JSON (see `StoredResponseMeta`).
    pub response_meta: Option<String>,
}

/// One tool call in a Responses API response's output.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct StoredCall {
    pub call_id: String,
    pub name: String,
}

/// What the gateway records for a Responses API stored response so a later
/// `previous_response_id` can be resolved without keeping the payload text.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StoredResponseMeta {
    /// The previous response this call continued, if any.
    pub previous_response_id: Option<String>,
    /// Byte-based input bound for the full request body of this call.
    pub request_bound: u64,
    /// Byte-based bound for just this request's `input` items.
    pub input_items_bound: u64,
    /// Bound for the stored conversation before this call's input.
    pub stored_before_bound: u64,
    /// Bound for this response's output items.
    pub output_bound: u64,
    /// Bound for the whole stored conversation after this response: previous
    /// context + this input + this output.
    pub context_after_bound: u64,
    /// Tool calls this response returned.
    pub output_calls: Vec<StoredCall>,
    /// `(source, label)` pairs in context when this call was checked.
    pub labels: Vec<(String, String)>,
    /// A previous response in the chain wasn't known to this gateway, so the
    /// context bound and labels are incomplete.
    #[serde(default)]
    pub chain_unresolved: bool,
}

/// A stored response row looked up by its provider response id.
#[derive(Debug, Clone)]
pub struct StoredResponse {
    pub call_id: i64,
    pub run_id: String,
    pub scope: String,
    pub meta: StoredResponseMeta,
}

/// The part of a `previous_response_id` chain the gateway can replay.
#[derive(Debug, Clone, Default)]
pub struct ResponseChain {
    pub output_calls: Vec<StoredCall>,
    pub labels: Vec<(String, String)>,
    /// Bound for the stored conversation before the next call's input.
    pub stored_input_bound: u64,
    /// Why the chain is incomplete, if it is.
    pub unresolved: Option<String>,
}

/// Columns added after `FORMAT` was fixed. They are hashed only when set, so
/// rows written before them keep their hashes, and setting or clearing one
/// later still breaks the chain.
const LATER_COLUMNS: [&str; 7] = [
    "upstream_host",
    "tls_version",
    "tls_group",
    "egress",
    "key_id",
    "response_id",
    "response_meta",
];

/// A call the gateway stopped in the middle of, closed at the next start.
#[derive(Debug, Clone)]
pub struct Interrupted {
    pub scope: String,
    pub started_ms: u64,
    pub reserved_micros: u64,
}

pub struct Journal {
    conn: Mutex<Connection>,
    /// Which of `LATER_COLUMNS` this journal has (a read-only older one may
    /// lack some or all of them).
    later_columns: Vec<&'static str>,
    /// Signs run heads (`JACKLINE_JOURNAL_KEY`), so truncation is detected.
    key: Option<[u8; 32]>,
}

/// The gateway freeze state, persisted in the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Frozen {
    pub at_ms: u64,
    pub reason: String,
}

/// One suspended gateway key, persisted in the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Suspension {
    pub key_id: String,
    pub at_ms: u64,
    pub reason: String,
}

/// An active upstream brake, persisted so a restart can still restore it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BrakeRow {
    pub provider: String,
    pub target: String,
    /// Snapshot needed to restore the provider-side setting; `None` if unknown.
    pub previous: Option<serde_json::Value>,
    /// Why the brake is active: `freeze` or `key:<key_id>`.
    pub sources: Vec<String>,
    pub applied_ms: u64,
}

/// A tool-call approval request and its decision, persisted so it survives a
/// gateway restart. `id` is the public request id (the digest's first 16 hex
/// characters); `row_id` is the journal's own key.
#[derive(Debug, Clone, Serialize)]
pub struct ApprovalRow {
    pub row_id: i64,
    pub id: String,
    pub digest: String,
    pub run_id: String,
    pub scope: String,
    pub tool: String,
    pub arguments: serde_json::Value,
    pub reason: String,
    pub labels: Vec<String>,
    pub requested_at_ms: u64,
    pub expires_at_ms: u64,
    /// `pending`, `approved`, `denied`, `timed_out` or `error`.
    pub status: String,
    pub by: Option<String>,
    pub decision_reason: Option<String>,
    pub decided_at_ms: Option<u64>,
    pub consumed_ms: Option<u64>,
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
    pub stream: bool,
    pub mode: String,
    pub verdict: String,
    /// The stable id of the gateway key that made the call.
    pub key_id: Option<String>,
    pub reserved_micros: u64,
    pub cost_micros: Option<u64>,
    pub estimated: bool,
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub status: Option<u16>,
    pub overhead_us: u64,
    pub ttfb_ms: Option<u64>,
    pub tool_verdict: Option<String>,
    /// The limit hit, labels and policy, as JSON (see `Start::detail`).
    pub detail: Option<String>,
    /// Every checked tool call, as JSON.
    pub tool_detail: Option<String>,
    pub note: Option<String>,
    /// Personal data replaced before this call's payloads were stored.
    pub redactions: u64,
    pub upstream_host: Option<String>,
    pub tls_version: Option<String>,
    pub tls_group: Option<String>,
    /// See `Finish::egress`.
    pub egress: Option<String>,
    /// The row's stored hash in its run's chain; `None` until it finishes.
    pub hash: Option<String>,
}

/// A run's recorded head: its last entry's position and hash.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RunHead {
    pub run_id: String,
    pub seq: u64,
    pub hash: String,
    /// A signature was stored with the head.
    pub signed: bool,
    /// Whether the signature matches this journal's key; `None` without a key.
    pub signature_valid: Option<bool>,
}

/// One problem `verify` found, with the run and call it is about when there is one.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Problem {
    pub run_id: Option<String>,
    pub call_id: Option<i64>,
    pub message: String,
}

impl Problem {
    fn run(run: &str, call_id: Option<i64>, message: String) -> Self {
        Problem {
            run_id: Some(run.to_string()),
            call_id,
            message,
        }
    }
}

fn approval_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ApprovalRow> {
    let arguments: String = r.get(6)?;
    let labels: String = r.get(8)?;
    Ok(ApprovalRow {
        row_id: r.get(0)?,
        id: r.get(1)?,
        digest: r.get(2)?,
        run_id: r.get(3)?,
        scope: r.get(4)?,
        tool: r.get(5)?,
        arguments: serde_json::from_str(&arguments).unwrap_or(serde_json::Value::Null),
        reason: r.get(7)?,
        labels: serde_json::from_str(&labels).unwrap_or_default(),
        requested_at_ms: r.get::<_, i64>(9)? as u64,
        expires_at_ms: r.get::<_, i64>(10)? as u64,
        status: r.get(11)?,
        by: r.get(12)?,
        decision_reason: r.get(13)?,
        decided_at_ms: r.get::<_, Option<i64>>(14)?.map(|v| v as u64),
        consumed_ms: r.get::<_, Option<i64>>(15)?.map(|v| v as u64),
    })
}

impl Journal {
    /// Open the journal; run heads are signed with `JACKLINE_JOURNAL_KEY` if set.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_key(path, jackline_core::seal::key_from_env())
    }

    pub fn open_with_key(path: &Path, key: Option<[u8; 32]>) -> Result<Self> {
        let conn =
            Connection::open(path).with_context(|| format!("can't open {}", path.display()))?;
        Self::init(conn, key)
    }

    pub fn open_read_only(path: &Path) -> Result<Self> {
        if !path.exists() {
            anyhow::bail!("no journal at {}", path.display());
        }
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let later = existing_columns(&conn)?;
        Ok(Journal {
            later_columns: LATER_COLUMNS
                .into_iter()
                .filter(|c| later.iter().any(|h| h == c))
                .collect(),
            conn: Mutex::new(conn),
            key: jackline_core::seal::key_from_env(),
        })
    }

    fn init(conn: Connection, key: Option<[u8; 32]>) -> Result<Self> {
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
                payload_mode    TEXT    NOT NULL,
                status          INTEGER,
                cost_micros     INTEGER,
                estimated       INTEGER,
                input_tokens    INTEGER,
                cached_tokens   INTEGER,
                output_tokens   INTEGER,
                ttfb_ms         INTEGER,
                response_hash   TEXT,
                note            TEXT,
                tool_verdict    TEXT,
                tool_detail     TEXT,
                fseq            INTEGER,
                prev_hash       TEXT,
                hash            TEXT,
                UNIQUE (run_id, seq)
             );
             CREATE INDEX IF NOT EXISTS calls_started ON calls (started_ms);
             CREATE INDEX IF NOT EXISTS calls_scope ON calls (scope);
             CREATE TABLE IF NOT EXISTS payloads (
                call_id     INTEGER NOT NULL,
                kind        TEXT    NOT NULL,
                body        BLOB    NOT NULL,
                redactions  INTEGER NOT NULL,
                stored_ms   INTEGER NOT NULL,
                PRIMARY KEY (call_id, kind)
             );
             CREATE TABLE IF NOT EXISTS erasures (
                id          INTEGER PRIMARY KEY,
                at_ms       INTEGER NOT NULL,
                reason      TEXT    NOT NULL,
                filter      TEXT    NOT NULL,
                payloads    INTEGER NOT NULL,
                calls       INTEGER NOT NULL,
                prev_hash   TEXT    NOT NULL,
                hash        TEXT    NOT NULL
             );
             CREATE TABLE IF NOT EXISTS run_heads (
                run_id      TEXT    PRIMARY KEY,
                fseq        INTEGER NOT NULL,
                hash        TEXT    NOT NULL,
                mac         BLOB
             );
             CREATE TABLE IF NOT EXISTS endorsements (
                run_id      TEXT    NOT NULL,
                call_id     TEXT    NOT NULL,
                at_ms       INTEGER NOT NULL,
                PRIMARY KEY (run_id, call_id)
             );
             CREATE TABLE IF NOT EXISTS run_labels (
                run_id      TEXT    NOT NULL,
                source      TEXT    NOT NULL,
                label       TEXT    NOT NULL,
                PRIMARY KEY (run_id, source, label)
             );
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS suspensions (
                key_id      TEXT    PRIMARY KEY,
                at_ms       INTEGER NOT NULL,
                reason      TEXT    NOT NULL
             );
             CREATE TABLE IF NOT EXISTS gateway_controls (
                name        TEXT    PRIMARY KEY,
                at_ms       INTEGER NOT NULL,
                reason      TEXT    NOT NULL
             );
             CREATE TABLE IF NOT EXISTS upstream_brakes (
                provider    TEXT    NOT NULL,
                target      TEXT    NOT NULL,
                previous    TEXT    NOT NULL,
                sources     TEXT    NOT NULL,
                applied_ms  INTEGER NOT NULL,
                PRIMARY KEY (provider, target)
             );
             CREATE TABLE IF NOT EXISTS approvals (
                row_id          INTEGER PRIMARY KEY,
                id              TEXT    NOT NULL,
                digest          TEXT    NOT NULL,
                run_id          TEXT    NOT NULL,
                scope           TEXT    NOT NULL,
                tool            TEXT    NOT NULL,
                arguments       TEXT    NOT NULL,
                reason          TEXT    NOT NULL,
                labels          TEXT    NOT NULL,
                requested_at_ms INTEGER NOT NULL,
                expires_at_ms   INTEGER NOT NULL,
                status          TEXT    NOT NULL,
                by              TEXT,
                decision_reason TEXT,
                decided_at_ms   INTEGER,
                consumed_ms     INTEGER
             );
             CREATE INDEX IF NOT EXISTS approvals_digest ON approvals (digest, row_id);
             CREATE INDEX IF NOT EXISTS approvals_status ON approvals (status, row_id);",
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
        // Added with ALTER TABLE, in new journals too, so the columns are in
        // the same order everywhere.
        for column in missing_columns(&conn)? {
            conn.execute(&format!("ALTER TABLE calls ADD COLUMN {column} TEXT"), [])?;
        }
        Ok(Journal {
            later_columns: LATER_COLUMNS.to_vec(),
            conn: Mutex::new(conn),
            key,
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
                mode, verdict, detail, reserved_micros, input_bound, output_cap, request_hash, overhead_us,
                payload_mode, key_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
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
                s.payload_mode,
                s.key_id,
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
                response_hash = ?10, note = ?11, fseq = ?12, prev_hash = ?13,
                tool_verdict = ?14, tool_detail = ?15, upstream_host = ?16, tls_version = ?17,
                tls_group = ?18, egress = ?19, response_id = ?20, response_meta = ?21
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
                f.tool_verdict,
                f.tool_detail,
                f.upstream_host,
                f.tls_version,
                f.tls_group,
                f.egress,
                f.response_id,
                f.response_meta,
            ],
        )?;
        let hash = row_hash(&tx, id)?;
        tx.execute(
            "UPDATE calls SET hash = ?2 WHERE id = ?1",
            params![id, hash],
        )?;
        // The run's head moves to this call, signed when a key is set.
        let mac = self
            .key
            .map(|k| jackline_core::seal::head_mac(&k, &run_id, fseq as u64, hash.as_bytes()));
        tx.execute(
            "INSERT INTO run_heads (run_id, fseq, hash, mac) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (run_id) DO UPDATE SET fseq = excluded.fseq, hash = excluded.hash, mac = excluded.mac",
            params![run_id, fseq, hash, mac.as_ref().map(|m| &m[..])],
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
        self.rows_between(since_ms, u64::MAX)
    }

    /// Calls that started at or after `from_ms` and before `to_ms`.
    pub fn rows_between(&self, from_ms: u64, to_ms: u64) -> Result<Vec<Row>> {
        let to_ms = to_ms.min(i64::MAX as u64);
        let conn = self.conn.lock().expect("journal lock");
        let later = LATER_COLUMNS
            .iter()
            .map(|c| {
                if self.later_columns.contains(c) {
                    *c
                } else {
                    "NULL"
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut stmt = conn.prepare(&format!(
            "SELECT id, run_id, seq, started_ms, finished_ms, scope, endpoint, model, mode, verdict,
                reserved_micros, cost_micros, estimated, input_tokens, cached_tokens, output_tokens,
                status, overhead_us, ttfb_ms, tool_verdict, detail, tool_detail,
                (SELECT COALESCE(SUM(redactions), 0) FROM payloads p WHERE p.call_id = calls.id),
                {later}, hash, stream, note
             FROM calls WHERE started_ms >= ?1 AND started_ms < ?2 ORDER BY id"
        ))?;
        let rows = stmt.query_map(params![from_ms as i64, to_ms as i64], |r| {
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
                tool_verdict: r.get(19)?,
                detail: r.get(20)?,
                tool_detail: r.get(21)?,
                redactions: r.get::<_, i64>(22)? as u64,
                upstream_host: r.get(23)?,
                tls_version: r.get(24)?,
                tls_group: r.get(25)?,
                egress: r.get(26)?,
                key_id: r.get(27)?,
                hash: r.get(30)?,
                stream: r.get::<_, Option<bool>>(31)?.unwrap_or(false),
                note: r.get(32)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Freeze the gateway (persisted across restarts).
    pub fn freeze(&self, at_ms: u64, reason: &str) -> Result<()> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "INSERT INTO gateway_controls (name, at_ms, reason) VALUES ('frozen', ?1, ?2)
             ON CONFLICT (name) DO UPDATE SET at_ms = excluded.at_ms, reason = excluded.reason",
            params![at_ms as i64, reason],
        )?;
        Ok(())
    }

    /// Lift the gateway freeze.
    pub fn unfreeze(&self) -> Result<()> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute("DELETE FROM gateway_controls WHERE name = 'frozen'", [])?;
        Ok(())
    }

    /// The current freeze, if the gateway is frozen.
    pub fn frozen(&self) -> Result<Option<Frozen>> {
        let conn = self.conn.lock().expect("journal lock");
        Ok(conn
            .query_row(
                "SELECT at_ms, reason FROM gateway_controls WHERE name = 'frozen'",
                [],
                |r| {
                    Ok(Frozen {
                        at_ms: r.get::<_, i64>(0)? as u64,
                        reason: r.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    /// Suspend one gateway key (persisted across restarts).
    pub fn suspend(&self, key_id: &str, at_ms: u64, reason: &str) -> Result<()> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "INSERT INTO suspensions (key_id, at_ms, reason) VALUES (?1, ?2, ?3)
             ON CONFLICT (key_id) DO UPDATE SET at_ms = excluded.at_ms, reason = excluded.reason",
            params![key_id, at_ms as i64, reason],
        )?;
        Ok(())
    }

    /// Resume a suspended key; returns whether it was suspended.
    pub fn resume(&self, key_id: &str) -> Result<bool> {
        let conn = self.conn.lock().expect("journal lock");
        Ok(conn.execute("DELETE FROM suspensions WHERE key_id = ?1", params![key_id])? > 0)
    }

    /// Every suspended key, ordered by key id.
    pub fn suspensions(&self) -> Result<Vec<Suspension>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt =
            conn.prepare("SELECT key_id, at_ms, reason FROM suspensions ORDER BY key_id")?;
        let rows = stmt.query_map([], |r| {
            Ok(Suspension {
                key_id: r.get(0)?,
                at_ms: r.get::<_, i64>(1)? as u64,
                reason: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One active upstream brake.
    pub fn brake(&self, provider: &str, target: &str) -> Result<Option<BrakeRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let row = conn
            .query_row(
                "SELECT previous, sources, applied_ms FROM upstream_brakes
                 WHERE provider = ?1 AND target = ?2",
                params![provider, target],
                |r| {
                    let previous: String = r.get(0)?;
                    let sources: String = r.get(1)?;
                    Ok(BrakeRow {
                        provider: provider.to_string(),
                        target: target.to_string(),
                        previous: serde_json::from_str(&previous).ok().flatten(),
                        sources: serde_json::from_str(&sources).unwrap_or_default(),
                        applied_ms: r.get::<_, i64>(2)? as u64,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Insert or update an active upstream brake.
    pub fn save_brake(&self, row: &BrakeRow) -> Result<()> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "INSERT INTO upstream_brakes (provider, target, previous, sources, applied_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (provider, target) DO UPDATE SET
                previous = excluded.previous,
                sources = excluded.sources,
                applied_ms = excluded.applied_ms",
            params![
                row.provider,
                row.target,
                serde_json::to_string(&row.previous)?,
                serde_json::to_string(&row.sources)?,
                row.applied_ms as i64,
            ],
        )?;
        Ok(())
    }

    /// Remove an upstream brake's state after it has been restored.
    pub fn delete_brake(&self, provider: &str, target: &str) -> Result<()> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "DELETE FROM upstream_brakes WHERE provider = ?1 AND target = ?2",
            params![provider, target],
        )?;
        Ok(())
    }

    /// Every active upstream brake, ordered by provider and target.
    pub fn brakes(&self) -> Result<Vec<BrakeRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT provider, target, previous, sources, applied_ms
             FROM upstream_brakes ORDER BY provider, target",
        )?;
        let rows = stmt.query_map([], |r| {
            let previous: String = r.get(2)?;
            let sources: String = r.get(3)?;
            Ok(BrakeRow {
                provider: r.get(0)?,
                target: r.get(1)?,
                previous: serde_json::from_str(&previous).ok().flatten(),
                sources: serde_json::from_str(&sources).unwrap_or_default(),
                applied_ms: r.get::<_, i64>(4)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Store a call's request or response (already redacted).
    pub fn store_payload(
        &self,
        call_id: i64,
        kind: &str,
        body: &[u8],
        redactions: u64,
        now_ms: u64,
    ) -> Result<()> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "INSERT OR REPLACE INTO payloads (call_id, kind, body, redactions, stored_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![call_id, kind, body, redactions as i64, now_ms as i64],
        )?;
        Ok(())
    }

    /// A stored request or response, if it was stored and not erased.
    pub fn payload(&self, call_id: i64, kind: &str) -> Result<Option<Vec<u8>>> {
        let conn = self.conn.lock().expect("journal lock");
        Ok(conn
            .query_row(
                "SELECT body FROM payloads WHERE call_id = ?1 AND kind = ?2",
                params![call_id, kind],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Delete the payloads of every call in a scope (and the scopes under
    /// it) or a run. With `entries`, also delete those calls' whole runs, so
    /// the remaining runs' chains stay complete. The erasure is recorded.
    pub fn erase(&self, filter: &Erase, entries: bool, now_ms: u64) -> Result<(u64, u64)> {
        let mut conn = self.conn.lock().expect("journal lock");
        let tx = conn.transaction()?;
        let (clause, arg): (&str, String) = match filter {
            Erase::Scope(s) => ("scope = ?1 OR scope LIKE ?1 || '/%'", s.clone()),
            Erase::Run(r) => ("run_id = ?1", r.clone()),
        };
        let payloads = tx.execute(
            &format!("DELETE FROM payloads WHERE call_id IN (SELECT id FROM calls WHERE {clause})"),
            params![arg],
        )? as u64;
        let mut calls = 0;
        if entries {
            tx.execute(
                &format!(
                    "DELETE FROM payloads WHERE call_id IN (SELECT id FROM calls WHERE run_id IN
                       (SELECT run_id FROM calls WHERE {clause}))"
                ),
                params![arg],
            )?;
            calls = tx.execute(
                &format!(
                    "DELETE FROM calls WHERE run_id IN (SELECT run_id FROM calls WHERE {clause})"
                ),
                params![arg],
            )? as u64;
        }
        tx.execute(
            "DELETE FROM run_heads WHERE run_id NOT IN (SELECT DISTINCT run_id FROM calls)",
            [],
        )?;
        let description = match filter {
            Erase::Scope(s) => format!("scope {s}"),
            Erase::Run(r) => format!("run {r}"),
        };
        record_erasure(&tx, now_ms, "request", &description, payloads, calls)?;
        tx.commit()?;
        Ok((payloads, calls))
    }

    /// Apply retention: delete payloads older than their scope's
    /// `payload_ttl_days`, and whole runs whose last call is older than
    /// `entry_ttl_days`. Recorded as an erasure if anything was deleted.
    pub fn prune(
        &self,
        now_ms: u64,
        policy: impl Fn(&str) -> crate::config::PayloadPolicy,
    ) -> Result<(u64, u64)> {
        const DAY: u64 = 86_400_000;
        let mut conn = self.conn.lock().expect("journal lock");
        let tx = conn.transaction()?;
        let stored: Vec<(i64, String, i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT p.call_id, p.kind, p.stored_ms, c.scope FROM payloads p JOIN calls c ON c.id = p.call_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut payloads = 0u64;
        for (id, kind, stored_ms, scope) in stored {
            if let Some(ttl) = policy(&scope).payload_ttl_days {
                if (stored_ms as u64) + ttl * DAY < now_ms {
                    payloads += tx.execute(
                        "DELETE FROM payloads WHERE call_id = ?1 AND kind = ?2",
                        params![id, kind],
                    )? as u64;
                }
            }
        }
        let runs: Vec<(String, i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT run_id, MAX(started_ms), (SELECT scope FROM calls c2 WHERE c2.run_id = c.run_id ORDER BY seq DESC LIMIT 1)
                 FROM calls c GROUP BY run_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut calls = 0u64;
        for (run, last_ms, scope) in runs {
            if let Some(ttl) = policy(&scope).entry_ttl_days {
                if (last_ms as u64) + ttl * DAY < now_ms {
                    payloads += tx.execute(
                        "DELETE FROM payloads WHERE call_id IN (SELECT id FROM calls WHERE run_id = ?1)",
                        params![run],
                    )? as u64;
                    calls +=
                        tx.execute("DELETE FROM calls WHERE run_id = ?1", params![run])? as u64;
                }
            }
        }
        tx.execute(
            "DELETE FROM run_heads WHERE run_id NOT IN (SELECT DISTINCT run_id FROM calls)",
            [],
        )?;
        if payloads + calls > 0 {
            record_erasure(
                &tx,
                now_ms,
                "retention",
                "expired by payload_ttl_days or entry_ttl_days",
                payloads,
                calls,
            )?;
        }
        tx.commit()?;
        Ok((payloads, calls))
    }

    /// Mark tool results of a run as endorsed: their labels no longer count.
    pub fn endorse(&self, run_id: &str, call_ids: &[String], now_ms: u64) -> Result<usize> {
        let conn = self.conn.lock().expect("journal lock");
        let mut n = 0;
        for id in call_ids {
            n += conn.execute(
                "INSERT OR IGNORE INTO endorsements (run_id, call_id, at_ms) VALUES (?1, ?2, ?3)",
                params![run_id, id, now_ms as i64],
            )?;
        }
        Ok(n)
    }

    /// The endorsed tool results of a run.
    pub fn endorsed(&self, run_id: &str) -> Result<std::collections::HashSet<String>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare("SELECT call_id FROM endorsements WHERE run_id = ?1")?;
        let rows = stmt.query_map(params![run_id], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Remember the labels a run's request carried, with their sources, so a
    /// later request is checked against them even if the history drops them.
    pub fn record_labels(&self, run_id: &str, sources: &[(String, String)]) -> Result<()> {
        if sources.is_empty() {
            return Ok(());
        }
        let conn = self.conn.lock().expect("journal lock");
        for (source, label) in sources {
            conn.execute(
                "INSERT OR IGNORE INTO run_labels (run_id, source, label) VALUES (?1, ?2, ?3)",
                params![run_id, source, label],
            )?;
        }
        Ok(())
    }

    /// Every (source, label) a run's requests have carried.
    pub fn run_labels(&self, run_id: &str) -> Result<Vec<(String, String)>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare("SELECT source, label FROM run_labels WHERE run_id = ?1")?;
        let rows = stmt.query_map(params![run_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Persist a new pending approval request.
    pub fn create_approval(&self, req: &crate::approvals::ApprovalRequest) -> Result<ApprovalRow> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "INSERT INTO approvals
                (id, digest, run_id, scope, tool, arguments, reason, labels,
                 requested_at_ms, expires_at_ms, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending')",
            params![
                req.id,
                req.digest,
                req.run_id,
                req.scope,
                req.tool,
                req.arguments.to_string(),
                req.reason,
                serde_json::to_string(&req.labels).unwrap_or_else(|_| "[]".into()),
                req.requested_at_ms as i64,
                req.expires_at_ms as i64,
            ],
        )?;
        let row_id = conn.last_insert_rowid();
        drop(conn);
        self.approval_by_row_id(row_id)?
            .ok_or_else(|| anyhow::anyhow!("approval row {row_id} disappeared"))
    }

    /// The latest unconsumed approval for an exact call digest that hasn't
    /// expired. Pending, approved and denied rows all count: an approval
    /// waiting for a human survives a restart, and an unconsumed approval can
    /// be picked up by the retry of the same call.
    pub fn active_approval(&self, digest: &str, now_ms: u64) -> Result<Option<ApprovalRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT row_id, id, digest, run_id, scope, tool, arguments, reason, labels,
                    requested_at_ms, expires_at_ms, status, by, decision_reason,
                    decided_at_ms, consumed_ms
             FROM approvals
             WHERE digest = ?1 AND consumed_ms IS NULL AND expires_at_ms > ?2
               AND status IN ('pending', 'approved', 'denied')
             ORDER BY row_id DESC LIMIT 1",
        )?;
        let row = stmt
            .query_row(params![digest, now_ms as i64], approval_row)
            .optional()?;
        Ok(row)
    }

    pub fn approval_by_row_id(&self, row_id: i64) -> Result<Option<ApprovalRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT row_id, id, digest, run_id, scope, tool, arguments, reason, labels,
                    requested_at_ms, expires_at_ms, status, by, decision_reason,
                    decided_at_ms, consumed_ms
             FROM approvals WHERE row_id = ?1",
        )?;
        Ok(stmt.query_row(params![row_id], approval_row).optional()?)
    }

    /// Mark pending requests past their expiry as timed out.
    pub fn expire_pending_approvals(&self, now_ms: u64) -> Result<usize> {
        let conn = self.conn.lock().expect("journal lock");
        let n = conn.execute(
            "UPDATE approvals SET status = 'timed_out', decided_at_ms = expires_at_ms
             WHERE status = 'pending' AND expires_at_ms <= ?1",
            params![now_ms as i64],
        )?;
        Ok(n)
    }

    /// Every approval request a run has made, in order.
    pub fn approvals_for_run(&self, run_id: &str) -> Result<Vec<ApprovalRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT row_id, id, digest, run_id, scope, tool, arguments, reason, labels,
                    requested_at_ms, expires_at_ms, status, by, decision_reason,
                    decided_at_ms, consumed_ms
             FROM approvals WHERE run_id = ?1 ORDER BY row_id",
        )?;
        let rows = stmt
            .query_map(params![run_id], approval_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Pending approvals, newest first, plus recent decided ones.
    pub fn list_approvals(
        &self,
        now_ms: u64,
        limit: usize,
    ) -> Result<(Vec<ApprovalRow>, Vec<ApprovalRow>)> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT row_id, id, digest, run_id, scope, tool, arguments, reason, labels,
                    requested_at_ms, expires_at_ms, status, by, decision_reason,
                    decided_at_ms, consumed_ms
             FROM approvals WHERE status = 'pending' AND consumed_ms IS NULL
             ORDER BY row_id DESC LIMIT ?1",
        )?;
        let pending = stmt
            .query_map(params![limit as i64], approval_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut stmt = conn.prepare(
            "SELECT row_id, id, digest, run_id, scope, tool, arguments, reason, labels,
                    requested_at_ms, expires_at_ms, status, by, decision_reason,
                    decided_at_ms, consumed_ms
             FROM approvals WHERE status != 'pending' OR consumed_ms IS NOT NULL
             ORDER BY row_id DESC LIMIT ?1",
        )?;
        let recent = stmt
            .query_map(params![limit as i64], approval_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let _ = now_ms;
        Ok((pending, recent))
    }

    /// Mark a pending approval approved or denied. Returns false if it was
    /// already decided.
    pub fn set_approval_decision(
        &self,
        row_id: i64,
        status: &str,
        by: Option<&str>,
        reason: Option<&str>,
        at_ms: u64,
    ) -> Result<bool> {
        let conn = self.conn.lock().expect("journal lock");
        let n = conn.execute(
            "UPDATE approvals SET status = ?1, by = ?2, decision_reason = ?3, decided_at_ms = ?4
             WHERE row_id = ?5 AND status = 'pending'",
            params![status, by, reason, at_ms as i64, row_id],
        )?;
        Ok(n > 0)
    }

    /// Admin decision by the public request id. Only a pending row can be
    /// decided; an already decided row returns None.
    pub fn decide_approval(
        &self,
        request_id: &str,
        status: &str,
        by: &str,
        reason: Option<&str>,
        at_ms: u64,
    ) -> Result<Option<ApprovalRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let row_id: Option<i64> = conn
            .query_row(
                "SELECT row_id FROM approvals
                 WHERE id = ?1 AND status = 'pending' AND consumed_ms IS NULL
                   AND expires_at_ms > ?2
                 ORDER BY row_id DESC LIMIT 1",
                params![request_id, at_ms as i64],
                |r| r.get(0),
            )
            .optional()?;
        let Some(row_id) = row_id else {
            return Ok(None);
        };
        conn.execute(
            "UPDATE approvals SET status = ?1, by = ?2, decision_reason = ?3, decided_at_ms = ?4
             WHERE row_id = ?5 AND status = 'pending'",
            params![status, by, reason, at_ms as i64, row_id],
        )?;
        drop(conn);
        self.approval_by_row_id(row_id)
    }

    /// Mark an approved row as used. Atomic, so two retries of the same call
    /// can't both consume one approval.
    pub fn consume_approval(&self, row_id: i64, at_ms: u64) -> Result<bool> {
        let conn = self.conn.lock().expect("journal lock");
        let n = conn.execute(
            "UPDATE approvals SET consumed_ms = ?1
             WHERE row_id = ?2 AND status = 'approved' AND consumed_ms IS NULL",
            params![at_ms as i64, row_id],
        )?;
        Ok(n > 0)
    }

    /// Mark a pending row timed out if no one decided it.
    pub fn expire_approval(&self, row_id: i64, at_ms: u64) -> Result<bool> {
        let conn = self.conn.lock().expect("journal lock");
        let n = conn.execute(
            "UPDATE approvals SET status = 'timed_out', decided_at_ms = ?1
             WHERE row_id = ?2 AND status = 'pending'",
            params![at_ms as i64, row_id],
        )?;
        Ok(n > 0)
    }

    /// A Responses API response this gateway returned, by provider id.
    pub fn response(&self, response_id: &str) -> Result<Option<StoredResponse>> {
        if !self.later_columns.contains(&"response_id")
            || !self.later_columns.contains(&"response_meta")
        {
            return Ok(None);
        }
        let conn = self.conn.lock().expect("journal lock");
        let row = conn
            .query_row(
                "SELECT id, run_id, scope, response_meta FROM calls
                 WHERE response_id = ?1 AND response_meta IS NOT NULL
                 ORDER BY id DESC LIMIT 1",
                params![response_id],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((id, run_id, scope, meta)) = row else {
            return Ok(None);
        };
        let meta: StoredResponseMeta = serde_json::from_str(&meta).unwrap_or_default();
        Ok(Some(StoredResponse {
            call_id: id,
            run_id,
            scope,
            meta,
        }))
    }

    /// Resolve a Responses API `previous_response_id` and its earlier chain.
    /// Only responses recorded by this gateway for the same scope resolve.
    pub fn resolve_response_chain(&self, response_id: &str, scope: &str) -> Result<ResponseChain> {
        let mut chain = ResponseChain::default();
        let mut seen = std::collections::HashSet::new();
        let mut next = Some(response_id.to_string());
        let mut first = true;
        while let Some(id) = next.take() {
            if !seen.insert(id.clone()) {
                break;
            }
            match self.response(&id)? {
                Some(response) => {
                    if response.scope != scope {
                        chain.unresolved = Some(format!(
                            "response {id} was recorded for scope {}",
                            response.scope
                        ));
                        break;
                    }
                    if first {
                        chain.stored_input_bound = response.meta.context_after_bound;
                    }
                    if response.meta.chain_unresolved && chain.unresolved.is_none() {
                        chain.unresolved = Some(
                            "an earlier response in the chain wasn't recorded by this gateway"
                                .into(),
                        );
                    }
                    for call in response.meta.output_calls {
                        if !chain.output_calls.iter().any(|c| c.call_id == call.call_id) {
                            chain.output_calls.push(call);
                        }
                    }
                    for pair in response.meta.labels {
                        if !chain.labels.contains(&pair) {
                            chain.labels.push(pair);
                        }
                    }
                    next = response.meta.previous_response_id;
                }
                None => {
                    if first {
                        chain.unresolved =
                            Some(format!("response {id} isn't in this gateway's journal"));
                    } else if chain.unresolved.is_none() {
                        chain.unresolved = Some(format!(
                            "earlier response {id} isn't in this gateway's journal"
                        ));
                    }
                    break;
                }
            }
            first = false;
        }
        Ok(chain)
    }

    /// The tool call ids this gateway sent to the client in a run's responses.
    pub fn seen_calls(&self, run_id: &str) -> Result<std::collections::HashSet<String>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT tool_detail FROM calls WHERE run_id = ?1 AND tool_detail IS NOT NULL",
        )?;
        let details = stmt.query_map(params![run_id], |r| r.get::<_, String>(0))?;
        let mut out = std::collections::HashSet::new();
        for d in details {
            let v: serde_json::Value = serde_json::from_str(&d?).unwrap_or_default();
            for f in v.as_array().into_iter().flatten() {
                if let Some(id) = f.get("call_id").and_then(serde_json::Value::as_str) {
                    if !id.is_empty() {
                        out.insert(id.to_string());
                    }
                }
            }
        }
        Ok(out)
    }

    /// A run's calls in order, with their stored payloads (for replay and export).
    pub fn recorded_run(&self, run_id: &str) -> Result<Vec<Recorded>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT c.seq, c.endpoint, c.request_hash, c.status, c.stream,
                    (SELECT body FROM payloads WHERE call_id = c.id AND kind = 'request'),
                    (SELECT body FROM payloads WHERE call_id = c.id AND kind = 'response')
             FROM calls c WHERE c.run_id = ?1 AND c.finished_ms IS NOT NULL ORDER BY c.seq",
        )?;
        let rows = stmt.query_map(params![run_id], |r| {
            Ok(Recorded {
                run_id: run_id.to_string(),
                seq: r.get(0)?,
                endpoint: r.get(1)?,
                request_hash: r.get(2)?,
                status: r.get::<_, Option<u16>>(3)?.unwrap_or(0),
                stream: r.get(4)?,
                request: r
                    .get::<_, Option<Vec<u8>>>(5)?
                    .map(|b| String::from_utf8_lossy(&b).into_owned()),
                response: r
                    .get::<_, Option<Vec<u8>>>(6)?
                    .map(|b| String::from_utf8_lossy(&b).into_owned()),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every erasure, oldest first.
    pub fn erasures(&self) -> Result<Vec<ErasureRecord>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn
            .prepare("SELECT at_ms, reason, filter, payloads, calls FROM erasures ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            Ok(ErasureRecord {
                at_ms: r.get::<_, i64>(0)? as u64,
                reason: r.get(1)?,
                what: r.get(2)?,
                payloads: r.get::<_, i64>(3)? as u64,
                calls: r.get::<_, i64>(4)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether run heads are signed and checked with a key (`JACKLINE_JOURNAL_KEY`).
    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    /// Every run's recorded head, with its signature checked against this
    /// journal's key when there is one.
    pub fn run_heads(&self) -> Result<Vec<RunHead>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt =
            conn.prepare("SELECT run_id, fseq, hash, mac FROM run_heads ORDER BY run_id")?;
        let heads = stmt
            .query_map([], |r| {
                let (run_id, seq, hash, mac): (String, i64, String, Option<Vec<u8>>) =
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                let signature_valid = self.key.map(|k| {
                    mac.as_deref().is_some_and(|m| {
                        m == jackline_core::seal::head_mac(&k, &run_id, seq as u64, hash.as_bytes())
                    })
                });
                Ok(RunHead {
                    signed: mac.is_some(),
                    signature_valid,
                    run_id,
                    seq: seq as u64,
                    hash,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(heads)
    }

    /// Check every run's hash chain. Returns the problems found.
    pub fn verify(&self) -> Result<Vec<String>> {
        Ok(self.problems()?.into_iter().map(|p| p.message).collect())
    }

    /// `verify`, with the run and call each problem is about.
    pub fn problems(&self) -> Result<Vec<Problem>> {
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
        let mut last: std::collections::BTreeMap<String, (u64, String)> = Default::default();
        for (_, run, fseq, _, hash) in &rows {
            last.insert(
                run.clone(),
                (*fseq as u64, hash.clone().unwrap_or_default()),
            );
        }
        let mut prev: Option<(String, i64, String)> = None;
        for (id, run, fseq, prev_hash, hash) in rows {
            let expected_prev = match &prev {
                Some((r, n, h)) if *r == run => {
                    if fseq != n + 1 {
                        problems.push(Problem::run(
                            &run,
                            Some(id),
                            format!("run {run}: call {id} skips position {}", n + 1),
                        ));
                    }
                    h.clone()
                }
                _ => {
                    if fseq != 0 {
                        problems.push(Problem::run(
                            &run,
                            Some(id),
                            format!("run {run}: the chain doesn't start at 0"),
                        ));
                    }
                    String::new()
                }
            };
            if prev_hash != expected_prev {
                problems.push(Problem::run(
                    &run,
                    Some(id),
                    format!("run {run}: call {id} doesn't link to the call before it"),
                ));
            }
            let actual = row_hash(&conn, id)?;
            if hash.as_deref() != Some(actual.as_str()) {
                problems.push(Problem::run(
                    &run,
                    Some(id),
                    format!("run {run}: call {id} was changed after it was written"),
                ));
            }
            // Link on the stored hash: an edited row is reported once, and a
            // row whose stored hash was rewritten breaks the next link.
            prev = Some((run, fseq, hash.unwrap_or_default()));
        }
        // Each run's last call must be its recorded head (truncation).
        let mut stmt = conn.prepare("SELECT run_id, fseq, hash, mac FROM run_heads")?;
        let heads: Vec<(String, i64, String, Option<Vec<u8>>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut runs: std::collections::BTreeSet<String> = last.keys().cloned().collect();
        runs.extend(heads.iter().map(|h| h.0.clone()));
        for run in runs {
            let head = heads
                .iter()
                .find(|h| h.0 == run)
                .map(|(_, s, h, m)| (*s as u64, h.as_bytes(), m.as_deref()));
            let l = last.get(&run).map(|(s, h)| (*s, h.as_bytes()));
            if let Some(p) = jackline_core::seal::check_head(self.key.as_ref(), &run, head, l) {
                problems.push(Problem::run(&run, None, p));
            }
        }
        let mut stmt = conn.prepare(
            "SELECT id, at_ms, reason, filter, payloads, calls, prev_hash, hash FROM erasures ORDER BY id",
        )?;
        let erasures: Vec<ErasureRow> = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut prev = String::new();
        for (id, at, reason, filter, payloads, calls, prev_hash, hash) in erasures {
            if prev_hash != prev {
                problems.push(Problem {
                    run_id: None,
                    call_id: None,
                    message: format!("erasure {id} doesn't link to the erasure before it"),
                });
            }
            if erasure_hash(&prev_hash, at, &reason, &filter, payloads, calls) != hash {
                problems.push(Problem {
                    run_id: None,
                    call_id: None,
                    message: format!("erasure {id} was changed after it was written"),
                });
            }
            prev = hash;
        }
        Ok(problems)
    }
}

/// One recorded call, as replay and `export` see it. The payloads are the
/// redacted texts stored in `full` mode; `None` when they weren't stored.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct Recorded {
    pub run_id: String,
    pub seq: i64,
    pub endpoint: String,
    pub request_hash: String,
    pub status: u16,
    pub stream: bool,
    pub request: Option<String>,
    pub response: Option<String>,
}

/// One recorded erasure: a request, or retention.
#[derive(Debug, Clone)]
pub struct ErasureRecord {
    pub at_ms: u64,
    /// `request` (the `erase` command) or `retention`.
    pub reason: String,
    pub what: String,
    pub payloads: u64,
    pub calls: u64,
}

/// A row of the erasure log, as stored.
type ErasureRow = (i64, i64, String, String, i64, i64, String, String);

/// What to erase.
#[derive(Debug, Clone)]
pub enum Erase {
    /// A scope and every scope under it.
    Scope(String),
    Run(String),
}

fn erasure_hash(
    prev: &str,
    at: i64,
    reason: &str,
    filter: &str,
    payloads: i64,
    calls: i64,
) -> String {
    let mut h = blake3::Hasher::new();
    for part in [
        prev,
        &at.to_string(),
        reason,
        filter,
        &payloads.to_string(),
        &calls.to_string(),
    ] {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    h.finalize().to_hex().to_string()
}

fn record_erasure(
    conn: &Connection,
    now_ms: u64,
    reason: &str,
    filter: &str,
    payloads: u64,
    calls: u64,
) -> Result<()> {
    let prev: String = conn
        .query_row(
            "SELECT hash FROM erasures ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let hash = erasure_hash(
        &prev,
        now_ms as i64,
        reason,
        filter,
        payloads as i64,
        calls as i64,
    );
    conn.execute(
        "INSERT INTO erasures (at_ms, reason, filter, payloads, calls, prev_hash, hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            now_ms as i64,
            reason,
            filter,
            payloads as i64,
            calls as i64,
            prev,
            hash
        ],
    )?;
    Ok(())
}

/// The columns of the calls table.
fn existing_columns(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT name FROM pragma_table_info('calls')")?;
    let have = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(have)
}

/// Which of `LATER_COLUMNS` the calls table lacks.
fn missing_columns(conn: &Connection) -> Result<Vec<&'static str>> {
    let have = existing_columns(conn)?;
    Ok(LATER_COLUMNS
        .into_iter()
        .filter(|c| !have.iter().any(|h| h == c))
        .collect())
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
            if v == rusqlite::types::Value::Null && LATER_COLUMNS.contains(&name.as_str()) {
                continue;
            }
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
            key_id: None,
            verdict: "ok".into(),
            detail: None,
            reserved_micros: 500,
            input_bound: 10,
            output_cap: 20,
            request_hash: "abc".into(),
            overhead_us: 300,
            payload_mode: "full".into(),
        }
    }

    #[test]
    fn journals_written_before_the_tls_columns_still_verify() {
        let dir = std::env::temp_dir().join(format!("jlgw-test-tls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("j.db");
        let _ = std::fs::remove_file(&path);
        let done = Finish {
            finished_ms: 2,
            status: 200,
            ..Finish::default()
        };
        // A journal as an older gateway left it: no TLS columns.
        {
            let j = Journal::open(&path).unwrap();
            for _ in 0..2 {
                let id = j.start(&start("r1")).unwrap();
                j.finish(id, &done).unwrap();
            }
            let conn = j.conn.lock().unwrap();
            for c in LATER_COLUMNS {
                conn.execute(&format!("ALTER TABLE calls DROP COLUMN {c}"), [])
                    .unwrap();
            }
        }
        let old = Journal::open_read_only(&path).unwrap();
        assert!(old.verify().unwrap().is_empty());
        assert_eq!(old.rows_since(0).unwrap()[0].egress, None);
        drop(old);

        // This gateway adds the columns; the old rows keep their hashes.
        let j = Journal::open(&path).unwrap();
        assert!(j.verify().unwrap().is_empty());
        let id = j.start(&start("r1")).unwrap();
        j.finish(
            id,
            &Finish {
                upstream_host: Some("api.openai.com".into()),
                tls_version: Some("TLSv1.3".into()),
                tls_group: Some("X25519MLKEM768".into()),
                egress: Some("pq".into()),
                ..done.clone()
            },
        )
        .unwrap();
        assert!(j.verify().unwrap().is_empty());
        let rows = j.rows_since(0).unwrap();
        assert_eq!(rows[2].tls_group.as_deref(), Some("X25519MLKEM768"));
        assert_eq!(rows[2].egress.as_deref(), Some("pq"));

        // Rewriting the group, or adding one to an old row, is found.
        {
            let conn = j.conn.lock().unwrap();
            conn.execute("UPDATE calls SET tls_group = 'X25519' WHERE id = ?1", [id])
                .unwrap();
            conn.execute("UPDATE calls SET egress = 'pq' WHERE seq = 0", [])
                .unwrap();
        }
        let problems = j.verify().unwrap();
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems.iter().all(|p| p.contains("changed")));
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

    #[test]
    fn removing_a_runs_last_calls_is_detected() {
        let dir = std::env::temp_dir().join(format!("jlgw-test-trunc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("j.db");
        let _ = std::fs::remove_file(&path);
        let key = Some(jackline_core::seal::derive_key("k"));
        let j = Journal::open_with_key(&path, key).unwrap();
        for _ in 0..3 {
            let id = j.start(&start("r1")).unwrap();
            j.finish(
                id,
                &Finish {
                    finished_ms: 2,
                    status: 200,
                    ..Finish::default()
                },
            )
            .unwrap();
        }
        assert!(j.verify().unwrap().is_empty());
        {
            let conn = j.conn.lock().unwrap();
            conn.execute("DELETE FROM calls WHERE fseq = 2", [])
                .unwrap();
        }
        let problems = j.verify().unwrap();
        assert!(
            problems.iter().any(|p| p.contains("entries were removed")),
            "{problems:?}"
        );
        // Moving the head to match needs the key.
        {
            let conn = j.conn.lock().unwrap();
            conn.execute(
                "UPDATE run_heads SET fseq = 1, hash = (SELECT hash FROM calls WHERE fseq = 1)",
                [],
            )
            .unwrap();
        }
        let problems = j.verify().unwrap();
        assert!(
            problems.iter().any(|p| p.contains("signature")),
            "{problems:?}"
        );
    }

    #[test]
    fn payloads_can_be_erased_and_expire_without_breaking_chains() {
        let dir = std::env::temp_dir().join(format!("jlgw-test-erase-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("j.db");
        let _ = std::fs::remove_file(&path);
        let j = Journal::open(&path).unwrap();
        let mut ids = Vec::new();
        for run in ["r1", "r2"] {
            let mut st = start(run);
            st.scope = format!("p/s:{run}");
            let id = j.start(&st).unwrap();
            j.store_payload(id, "request", b"hello", 0, 1).unwrap();
            j.finish(
                id,
                &Finish {
                    finished_ms: 2,
                    status: 200,
                    ..Finish::default()
                },
            )
            .unwrap();
            ids.push(id);
        }
        assert_eq!(
            j.erase(&Erase::Scope("p/s:r1".into()), false, 10).unwrap(),
            (1, 0)
        );
        assert!(j.payload(ids[0], "request").unwrap().is_none());
        assert_eq!(
            j.payload(ids[1], "request").unwrap().as_deref(),
            Some(&b"hello"[..])
        );
        assert!(
            j.verify().unwrap().is_empty(),
            "erasing a payload keeps the chain"
        );
        // Retention: payloads after 1 day, whole runs after 2.
        let policy = |_: &str| crate::config::PayloadPolicy {
            mode: crate::config::PayloadMode::Full,
            payload_ttl_days: Some(1),
            entry_ttl_days: Some(2),
        };
        assert_eq!(j.prune(86_400_000 + 10, policy).unwrap(), (1, 0));
        assert_eq!(j.prune(3 * 86_400_000, policy).unwrap(), (0, 2));
        assert!(j.rows_since(0).unwrap().is_empty());
        assert!(j.verify().unwrap().is_empty());
        assert_eq!(j.erasures().unwrap().len(), 3);
        {
            let conn = j.conn.lock().unwrap();
            conn.execute("UPDATE erasures SET payloads = 0 WHERE id = 1", [])
                .unwrap();
        }
        assert_eq!(j.verify().unwrap().len(), 1);
    }
}
