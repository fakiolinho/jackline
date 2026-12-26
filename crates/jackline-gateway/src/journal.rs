//! The gateway's journal: the shared Jackline run journal (format 1) in
//! SQLite, plus gateway tables for payloads, erasures, labels, approvals and
//! controls.
//!
//! Each gateway call is recorded as a kernel journal entry: a `run_started`
//! entry when a run first appears, an `intent` before forwarding, and a
//! `result` after it finishes. The entries use the kernel's canonical encoding,
//! BLAKE3 hash chain, run heads and signatures, so the `jackline` CLI and the
//! Python/TypeScript journal readers can read gateway runs too. A SQLite view
//! named `calls` exposes those entries in the old row shape for the gateway's
//! reports and replay code.
//!
//! The chain covers BLAKE3 hashes of the prompt and the output, never their
//! text. In `full` payload mode the redacted texts are stored in a separate
//! table, so they can be erased (`erase`) or expire (`prune`) without breaking
//! the chain. Every erasure is itself recorded, in a hash-chained log.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;

use anyhow::{bail, Context, Result};
use jackline_core::entry::{
    BudgetConfig, CallIdentity, CostVector, EffectClass, Entry, Outcome, JOURNAL_FORMAT_VERSION,
};
use jackline_core::pricing::PriceBook;
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Prefix for the gateway's erasure-log hash chain. Run entries use the shared
/// journal format's chain, not this prefix.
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

/// A call the gateway stopped in the middle of, closed at the next start.
#[derive(Debug, Clone)]
pub struct Interrupted {
    pub id: i64,
    pub scope: String,
    pub started_ms: u64,
    pub reserved_micros: u64,
}

/// A delegation-ledger settlement waiting to be applied (durable outbox).
#[derive(Debug, Clone)]
pub struct OutboxSettlement {
    pub id: String,
    pub token_id: String,
    pub reserved_usd: u64,
    pub reserved_tokens: u64,
    pub actual_usd: u64,
    pub actual_tokens: u64,
    pub attempts: u32,
}

pub struct Journal {
    conn: Mutex<Connection>,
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

/// A short-lived gateway key issued through the admin API, persisted as a
/// hash only so a restart keeps honoring unexpired keys without storing the
/// secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IssuedKey {
    pub key_id: String,
    pub key_hash: String,
    pub scope: Option<String>,
    pub run: Option<String>,
    pub created_ms: u64,
    pub expires_ms: u64,
}

/// One authenticated admin action recorded for enterprise audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdminAuditRow {
    pub id: i64,
    pub at_ms: u64,
    pub actor: String,
    pub role: String,
    pub action: String,
    pub target: Option<String>,
    pub detail: Option<String>,
}

/// One escalation tier that fired for an approval request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalEscalationRow {
    pub tier: String,
    pub fired_at_ms: u64,
}

/// One approver's vote on an approval request (quorum approvals).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalVoteRow {
    pub actor: String,
    pub decision: String,
    pub reason: Option<String>,
    pub at_ms: u64,
}

/// Result of an approval decision under quorum rules.
#[derive(Debug, Clone)]
pub enum ApprovalDecision {
    NotFound,
    Pending {
        row: ApprovalRow,
        votes: Vec<ApprovalVoteRow>,
        remaining: u32,
    },
    Decided(ApprovalRow),
}

/// One recorded policy version in the journal's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolicyVersionRow {
    pub id: i64,
    pub version: String,
    pub recorded_ms: u64,
}

/// The result of recording the gateway's policy version at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyVersionChange {
    pub previous: Option<String>,
    pub changed: bool,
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

fn admin_audit_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<AdminAuditRow> {
    Ok(AdminAuditRow {
        id: r.get(0)?,
        at_ms: r.get::<_, i64>(1)? as u64,
        actor: r.get(2)?,
        role: r.get(3)?,
        action: r.get(4)?,
        target: r.get(5)?,
        detail: r.get(6)?,
    })
}

fn policy_version_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PolicyVersionRow> {
    Ok(PolicyVersionRow {
        id: r.get(0)?,
        version: r.get(1)?,
        recorded_ms: r.get::<_, i64>(2)? as u64,
    })
}

fn approval_votes_with(
    conn: &rusqlite::Connection,
    approval_id: &str,
) -> Result<Vec<ApprovalVoteRow>> {
    let mut stmt = conn.prepare(
        "SELECT actor, decision, reason, at_ms FROM approval_votes
         WHERE approval_id = ?1 ORDER BY at_ms, actor",
    )?;
    let rows = stmt.query_map(params![approval_id], |r| {
        Ok(ApprovalVoteRow {
            actor: r.get(0)?,
            decision: r.get(1)?,
            reason: r.get(2)?,
            at_ms: r.get::<_, i64>(3)? as u64,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

impl Journal {
    /// Open the journal; run heads are signed with `JACKLINE_JOURNAL_KEY` if it is set.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_key(path, jackline_core::seal::key_from_env())
    }

    pub fn open_with_key(path: &Path, key: Option<[u8; 32]>) -> Result<Self> {
        let conn =
            Connection::open(path).with_context(|| format!("can't open {}", path.display()))?;
        Self::init(conn, path, key)
    }

    pub fn open_read_only(path: &Path) -> Result<Self> {
        if !path.exists() {
            anyhow::bail!("no journal at {}", path.display());
        }
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        refuse_old_format(&conn, path)?;
        let has_entries: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='entries'",
            [],
            |r| r.get(0),
        )?;
        if has_entries == 0 {
            anyhow::bail!("{} has no Jackline journal entries table", path.display());
        }
        check_format_version(&conn, path)?;
        Ok(Journal {
            conn: Mutex::new(conn),
            key: jackline_core::seal::key_from_env(),
        })
    }

    fn init(conn: Connection, path: &Path, key: Option<[u8; 32]>) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // Same durability as the kernel journal: an entry written before a call
        // is forwarded survives a crash.
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        refuse_old_format(&conn, path)?;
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
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS gateway_entries_kind_call
                ON entries (kind, CAST(json_extract(body, '$.effect_id') AS INTEGER));
             CREATE INDEX IF NOT EXISTS gateway_entries_started_ms
                ON entries (CAST(json_extract(body, '$.args.started_ms') AS INTEGER));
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
             CREATE INDEX IF NOT EXISTS approvals_status ON approvals (status, row_id);
             CREATE TABLE IF NOT EXISTS delegation_ledger (
                id          TEXT    PRIMARY KEY,
                state       TEXT    NOT NULL,
                updated_ms  INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS delegation_outbox (
                id              TEXT    PRIMARY KEY,
                token_id        TEXT    NOT NULL,
                reserved_usd    INTEGER NOT NULL,
                reserved_tokens INTEGER NOT NULL,
                actual_usd      INTEGER NOT NULL,
                actual_tokens   INTEGER NOT NULL,
                attempts        INTEGER NOT NULL DEFAULT 0,
                next_attempt_ms INTEGER NOT NULL,
                created_ms      INTEGER NOT NULL,
                done_ms         INTEGER
             );
             CREATE INDEX IF NOT EXISTS delegation_outbox_pending
                ON delegation_outbox (done_ms, next_attempt_ms);
             CREATE TABLE IF NOT EXISTS delegation_applied (
                id          TEXT    PRIMARY KEY,
                applied_ms  INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS issued_keys (
                key_id      TEXT    PRIMARY KEY,
                key_hash    TEXT    NOT NULL UNIQUE,
                scope       TEXT,
                run         TEXT,
                created_ms  INTEGER NOT NULL,
                expires_ms  INTEGER NOT NULL,
                revoked_ms  INTEGER
             );
             CREATE TABLE IF NOT EXISTS admin_audit (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                at_ms       INTEGER NOT NULL,
                actor       TEXT    NOT NULL,
                role        TEXT    NOT NULL,
                action      TEXT    NOT NULL,
                target      TEXT,
                detail      TEXT
             );
             CREATE TABLE IF NOT EXISTS policy_versions (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                version     TEXT    NOT NULL,
                recorded_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS approval_votes (
                approval_id TEXT    NOT NULL,
                actor       TEXT    NOT NULL,
                decision    TEXT    NOT NULL,
                reason      TEXT,
                at_ms       INTEGER NOT NULL,
                PRIMARY KEY (approval_id, actor)
             );
             CREATE TABLE IF NOT EXISTS approval_escalations (
                approval_id TEXT    NOT NULL,
                tier        TEXT    NOT NULL,
                fired_at_ms INTEGER NOT NULL,
                PRIMARY KEY (approval_id, tier)
             );",
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES ('format_version', ?1)",
            params![JOURNAL_FORMAT_VERSION],
        )?;
        check_format_version(&conn, path)?;
        conn.execute_batch(CALLS_VIEW)?;
        Ok(Journal {
            conn: Mutex::new(conn),
            key,
        })
    }

    /// Run a closure inside an immediate SQLite transaction, used for the
    /// gateway's shared delegation ledger. The outer error is a store error;
    /// the inner result is returned without committing when it is an error.
    pub(crate) fn delegation_transaction<T, E>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T, E>,
    ) -> std::result::Result<Result<T, E>, rusqlite::Error> {
        let mut conn = self.conn.lock().expect("journal lock");
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        match f(&tx) {
            Ok(value) => {
                tx.commit()?;
                Ok(Ok(value))
            }
            Err(err) => {
                drop(tx);
                Ok(Err(err))
            }
        }
    }

    /// Record a call before it is forwarded. Returns the row id.
    pub fn start(&self, s: &Start) -> Result<i64> {
        let mut conn = self.conn.lock().expect("journal lock");
        let tx = conn.transaction()?;
        let id: i64 = match tx
            .query_row(
                "SELECT value FROM meta WHERE key = 'gateway_next_call_id'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            Some(v) => v.parse()?,
            None => 1,
        };
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('gateway_next_call_id', ?1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![(id + 1).to_string()],
        )?;
        let call_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(CAST(json_extract(body, '$.identity.seq') AS INTEGER)), -1) + 1
             FROM entries WHERE run_id = ?1 AND kind = 'intent'
               AND json_extract(body, '$.effect_kind') = 'gateway_call'",
            params![s.run_id],
            |r| r.get(0),
        )?;
        let next_entry_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), -1) + 1 FROM entries WHERE run_id = ?1",
            params![s.run_id],
            |r| r.get(0),
        )?;
        if next_entry_seq == 0 {
            append_entry(
                &tx,
                &s.run_id,
                run_started_entry(s.started_ms, &s.scope, &s.endpoint),
                self.key.as_ref(),
            )?;
        }
        append_entry(
            &tx,
            &s.run_id,
            intent_entry(&s.run_id, id, call_seq, s),
            self.key.as_ref(),
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Complete a call and add it to its run's hash chain.
    pub fn finish(&self, id: i64, f: &Finish) -> Result<()> {
        let mut conn = self.conn.lock().expect("journal lock");
        let tx = conn.transaction()?;
        let run_id: String = tx.query_row(
            "SELECT run_id FROM entries WHERE kind = 'intent'
               AND CAST(json_extract(body, '$.effect_id') AS INTEGER) = ?1
               AND json_extract(body, '$.effect_kind') = 'gateway_call'
             ORDER BY run_id LIMIT 1",
            params![id],
            |r| r.get(0),
        )?;
        let already: Option<i64> = tx
            .query_row(
                "SELECT seq FROM entries WHERE kind = 'result'
                   AND CAST(json_extract(body, '$.effect_id') AS INTEGER) = ?1
                   AND json_extract(body, '$.outcome.value.gateway_call') = 1
                 LIMIT 1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        if already.is_some() {
            bail!("call {id} was already finished");
        }
        append_entry(&tx, &run_id, result_entry(id, f), self.key.as_ref())?;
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
                id,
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
        let mut stmt = conn.prepare(
            "SELECT id, run_id, seq, started_ms, finished_ms, scope, endpoint, model, mode, verdict,
                reserved_micros, cost_micros, estimated, input_tokens, cached_tokens, output_tokens,
                status, overhead_us, ttfb_ms, tool_verdict, detail, tool_detail,
                (SELECT COALESCE(SUM(redactions), 0) FROM payloads p WHERE p.call_id = calls.id),
                upstream_host, tls_version, tls_group, egress, key_id, response_id, response_meta,
                hash, stream, note
             FROM calls WHERE started_ms >= ?1 AND started_ms < ?2 ORDER BY id",
        )?;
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
    /// Persist a newly issued short-lived gateway key (hash only).
    pub fn issue_key(
        &self,
        key_id: &str,
        key_hash: &str,
        scope: Option<&str>,
        run: Option<&str>,
        created_ms: u64,
        expires_ms: u64,
    ) -> Result<()> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "INSERT INTO issued_keys (key_id, key_hash, scope, run, created_ms, expires_ms, revoked_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
            params![
                key_id,
                key_hash,
                scope,
                run,
                created_ms.min(i64::MAX as u64) as i64,
                expires_ms.min(i64::MAX as u64) as i64,
            ],
        )?;
        Ok(())
    }

    /// Active (unrevoked, unexpired) issued keys for startup loading and status.
    pub fn issued_keys(&self, now_ms: u64) -> Result<Vec<IssuedKey>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT key_id, key_hash, scope, run, created_ms, expires_ms
             FROM issued_keys
             WHERE revoked_ms IS NULL AND expires_ms > ?1
             ORDER BY created_ms",
        )?;
        let rows = stmt.query_map(params![now_ms.min(i64::MAX as u64) as i64], |r| {
            Ok(IssuedKey {
                key_id: r.get(0)?,
                key_hash: r.get(1)?,
                scope: r.get(2)?,
                run: r.get(3)?,
                created_ms: r.get::<_, i64>(4)? as u64,
                expires_ms: r.get::<_, i64>(5)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Revoke an issued key; `true` when an active key was revoked.
    pub fn revoke_key(&self, key_id: &str, at_ms: u64) -> Result<bool> {
        let conn = self.conn.lock().expect("journal lock");
        let changed = conn.execute(
            "UPDATE issued_keys SET revoked_ms = ?1 WHERE key_id = ?2 AND revoked_ms IS NULL",
            params![at_ms.min(i64::MAX as u64) as i64, key_id],
        )?;
        Ok(changed > 0)
    }

    /// Append one admin audit entry. Returns its row id.
    pub fn record_admin_audit(
        &self,
        at_ms: u64,
        actor: &str,
        role: &str,
        action: &str,
        target: Option<&str>,
        detail: Option<&str>,
    ) -> Result<i64> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "INSERT INTO admin_audit (at_ms, actor, role, action, target, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                at_ms.min(i64::MAX as u64) as i64,
                actor,
                role,
                action,
                target,
                detail
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Recent admin audit entries, newest first.
    pub fn admin_audit(&self, limit: usize) -> Result<Vec<AdminAuditRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT id, at_ms, actor, role, action, target, detail
             FROM admin_audit ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], admin_audit_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Admin audit entries in `[from_ms, to_ms)`, oldest first.
    pub fn admin_audit_between(&self, from_ms: u64, to_ms: u64) -> Result<Vec<AdminAuditRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT id, at_ms, actor, role, action, target, detail
             FROM admin_audit
             WHERE at_ms >= ?1 AND at_ms < ?2
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(
            params![
                from_ms.min(i64::MAX as u64) as i64,
                to_ms.min(i64::MAX as u64) as i64
            ],
            admin_audit_row,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Record a policy version at startup if it differs from the latest one.
    /// Returns the previous version (if any) and whether a new row was added.
    pub fn record_policy_version(&self, version: &str, at_ms: u64) -> Result<PolicyVersionChange> {
        let mut conn = self.conn.lock().expect("journal lock");
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let previous: Option<String> = tx
            .query_row(
                "SELECT version FROM policy_versions ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if previous.as_deref() == Some(version) {
            tx.commit()?;
            return Ok(PolicyVersionChange {
                previous,
                changed: false,
            });
        }
        tx.execute(
            "INSERT INTO policy_versions (version, recorded_ms) VALUES (?1, ?2)",
            params![version, at_ms.min(i64::MAX as u64) as i64],
        )?;
        tx.commit()?;
        Ok(PolicyVersionChange {
            previous,
            changed: true,
        })
    }

    /// Recorded policy versions, newest first.
    pub fn policy_history(&self, limit: usize) -> Result<Vec<PolicyVersionRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT id, version, recorded_ms
             FROM policy_versions ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], policy_version_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Policy versions recorded in `[from_ms, to_ms)`, oldest first.
    pub fn policy_history_between(
        &self,
        from_ms: u64,
        to_ms: u64,
    ) -> Result<Vec<PolicyVersionRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT id, version, recorded_ms
             FROM policy_versions
             WHERE recorded_ms >= ?1 AND recorded_ms < ?2
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(
            params![
                from_ms.min(i64::MAX as u64) as i64,
                to_ms.min(i64::MAX as u64) as i64
            ],
            policy_version_row,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The latest recorded policy version, if the journal has one.
    pub fn latest_policy_version(&self) -> Result<Option<String>> {
        let conn = self.conn.lock().expect("journal lock");
        Ok(conn
            .query_row(
                "SELECT version FROM policy_versions ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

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
        let held: Option<i64> = tx
            .query_row("SELECT 1 FROM meta WHERE key = 'legal_hold'", [], |r| {
                r.get(0)
            })
            .optional()?;
        if held.is_some() {
            anyhow::bail!("legal hold active: erasure refused");
        }
        // Exact, case-sensitive prefix match on scope segments. `LIKE` would
        // treat `_`/`%` as wildcards and fold ASCII case, so erasing one scope
        // could delete another scope's data.
        let (clause, arg): (&str, String) = match filter {
            Erase::Scope(s) => (
                "(scope = ?1 OR substr(scope, 1, length(?1) + 1) = ?1 || '/')",
                s.clone(),
            ),
            Erase::Run(r) => ("run_id = ?1", r.clone()),
        };
        let mut payloads = tx.execute(
            &format!("DELETE FROM payloads WHERE call_id IN (SELECT id FROM calls WHERE {clause})"),
            params![arg],
        )? as u64;
        // Approval rows carry raw arguments/reasons; remove them with the data.
        tx.execute(
            &format!("DELETE FROM approvals WHERE {clause}"),
            params![arg],
        )?;
        let mut calls = 0;
        if entries {
            let runs: Vec<String> = {
                let mut stmt =
                    tx.prepare(&format!("SELECT DISTINCT run_id FROM calls WHERE {clause}"))?;
                let rows = stmt.query_map(params![arg], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for run in runs {
                payloads += tx.execute(
                    "DELETE FROM payloads WHERE call_id IN (SELECT id FROM calls WHERE run_id = ?1)",
                    params![&run],
                )? as u64;
                calls += tx.query_row(
                    "SELECT COUNT(*) FROM calls WHERE run_id = ?1",
                    params![&run],
                    |r| r.get::<_, i64>(0),
                )? as u64;
                delete_run_dependents(&tx, &run)?;
                tx.execute("DELETE FROM entries WHERE run_id = ?1", params![&run])?;
                tx.execute("DELETE FROM heads WHERE run_id = ?1", params![&run])?;
            }
        }
        let description = match filter {
            Erase::Scope(s) => format!("scope {s}"),
            Erase::Run(r) => format!("run {r}"),
        };
        record_erasure(&tx, now_ms, "request", &description, payloads, calls)?;
        tx.commit()?;
        Ok((payloads, calls))
    }

    /// The active legal hold on the journal, if any. While set, retention
    /// pruning is suspended so evidence survives investigations/audits.
    pub fn legal_hold(&self) -> Result<Option<serde_json::Value>> {
        let conn = self.conn.lock().expect("journal lock");
        let raw: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key = 'legal_hold'", [], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(raw.and_then(|text| serde_json::from_str(&text).ok()))
    }

    /// Set or replace the journal legal hold. Returns the stored record.
    pub fn set_legal_hold(&self, reason: &str, by: &str, at_ms: u64) -> Result<serde_json::Value> {
        let record = serde_json::json!({
            "active": true,
            "reason": reason,
            "by": by,
            "at_ms": at_ms,
        });
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('legal_hold', ?1)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![serde_json::to_string(&record)?],
        )?;
        Ok(record)
    }

    /// Clear the journal legal hold. Returns whether one was active.
    pub fn clear_legal_hold(&self) -> Result<bool> {
        let conn = self.conn.lock().expect("journal lock");
        let n = conn.execute("DELETE FROM meta WHERE key = 'legal_hold'", [])?;
        Ok(n > 0)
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
        let held: Option<i64> = tx
            .query_row("SELECT 1 FROM meta WHERE key = 'legal_hold'", [], |r| {
                r.get(0)
            })
            .optional()?;
        if held.is_some() {
            return Ok((0, 0));
        }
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
        let rows: Vec<(String, i64, i64, String)> = {
            let mut stmt = tx
                .prepare("SELECT run_id, seq, started_ms, scope FROM calls ORDER BY run_id, seq")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut runs: BTreeMap<String, (i64, i64, String)> = BTreeMap::new();
        for (run, seq, started_ms, scope) in rows {
            let e = runs.entry(run).or_insert((started_ms, seq, scope.clone()));
            if started_ms > e.0 {
                e.0 = started_ms;
            }
            if seq >= e.1 {
                e.1 = seq;
                e.2 = scope;
            }
        }
        let mut calls = 0u64;
        for (run, (last_ms, _, scope)) in runs {
            if let Some(ttl) = policy(&scope).entry_ttl_days {
                if (last_ms as u64) + ttl * DAY < now_ms {
                    payloads += tx.execute(
                        "DELETE FROM payloads WHERE call_id IN (SELECT id FROM calls WHERE run_id = ?1)",
                        params![&run],
                    )? as u64;
                    calls += tx.query_row(
                        "SELECT COUNT(*) FROM calls WHERE run_id = ?1",
                        params![&run],
                        |r| r.get::<_, i64>(0),
                    )? as u64;
                    delete_run_dependents(&tx, &run)?;
                    tx.execute("DELETE FROM entries WHERE run_id = ?1", params![&run])?;
                    tx.execute("DELETE FROM heads WHERE run_id = ?1", params![&run])?;
                }
            }
        }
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

    /// Record a pending delegation-ledger settlement in the durable outbox.
    #[allow(clippy::too_many_arguments)]
    pub fn outbox_add(
        &self,
        id: &str,
        token_id: &str,
        reserved_usd: u64,
        reserved_tokens: u64,
        actual_usd: u64,
        actual_tokens: u64,
        now_ms: u64,
    ) -> Result<()> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "DELETE FROM delegation_outbox
             WHERE done_ms IS NOT NULL AND done_ms < ?1",
            params![now_ms.saturating_sub(7 * 86_400_000) as i64],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO delegation_outbox
                (id, token_id, reserved_usd, reserved_tokens, actual_usd, actual_tokens,
                 attempts, next_attempt_ms, created_ms, done_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?7, NULL)",
            params![
                id,
                token_id,
                reserved_usd as i64,
                reserved_tokens as i64,
                actual_usd as i64,
                actual_tokens as i64,
                now_ms.min(i64::MAX as u64) as i64,
            ],
        )?;
        Ok(())
    }

    /// Pending delegation settlements whose retry time has arrived.
    pub fn outbox_pending(&self, now_ms: u64, limit: usize) -> Result<Vec<OutboxSettlement>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT id, token_id, reserved_usd, reserved_tokens, actual_usd, actual_tokens, attempts
             FROM delegation_outbox
             WHERE done_ms IS NULL AND next_attempt_ms <= ?1
             ORDER BY created_ms, id LIMIT ?2",
        )?;
        let rows = stmt.query_map(
            params![now_ms.min(i64::MAX as u64) as i64, limit as i64],
            |r| {
                Ok(OutboxSettlement {
                    id: r.get(0)?,
                    token_id: r.get(1)?,
                    reserved_usd: r.get::<_, i64>(2)?.max(0) as u64,
                    reserved_tokens: r.get::<_, i64>(3)?.max(0) as u64,
                    actual_usd: r.get::<_, i64>(4)?.max(0) as u64,
                    actual_tokens: r.get::<_, i64>(5)?.max(0) as u64,
                    attempts: r.get::<_, i64>(6)?.max(0) as u32,
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn outbox_done(&self, id: &str, now_ms: u64) -> Result<()> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "UPDATE delegation_outbox SET done_ms = ?2 WHERE id = ?1",
            params![id, now_ms.min(i64::MAX as u64) as i64],
        )?;
        Ok(())
    }

    pub fn outbox_retry(&self, id: &str, attempts: u32, next_attempt_ms: u64) -> Result<()> {
        let conn = self.conn.lock().expect("journal lock");
        conn.execute(
            "UPDATE delegation_outbox SET attempts = ?2, next_attempt_ms = ?3 WHERE id = ?1",
            params![
                id,
                attempts as i64,
                next_attempt_ms.min(i64::MAX as u64) as i64
            ],
        )?;
        Ok(())
    }

    /// The scope recorded for a run, if any gateway call has been journaled for it.
    pub fn run_scope(&self, run_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().expect("journal lock");
        let scope: Option<String> = conn
            .query_row(
                "SELECT scope FROM calls WHERE run_id = ?1 LIMIT 1",
                params![run_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(scope)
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

    /// Every vote recorded for an approval request.
    pub fn approval_votes(&self, approval_id: &str) -> Result<Vec<ApprovalVoteRow>> {
        let conn = self.conn.lock().expect("journal lock");
        approval_votes_with(&conn, approval_id)
    }

    /// Escalation tiers already fired for an approval request.
    pub fn approval_escalations(&self, approval_id: &str) -> Result<Vec<ApprovalEscalationRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT tier, fired_at_ms FROM approval_escalations
             WHERE approval_id = ?1 ORDER BY fired_at_ms, tier",
        )?;
        let rows = stmt.query_map(params![approval_id], |r| {
            Ok(ApprovalEscalationRow {
                tier: r.get(0)?,
                fired_at_ms: r.get::<_, i64>(1)? as u64,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Claim an escalation tier so it fires at most once per approval.
    pub fn claim_approval_escalation(
        &self,
        approval_id: &str,
        tier: &str,
        at_ms: u64,
    ) -> Result<bool> {
        let conn = self.conn.lock().expect("journal lock");
        let n = conn.execute(
            "INSERT OR IGNORE INTO approval_escalations (approval_id, tier, fired_at_ms)
             VALUES (?1, ?2, ?3)",
            params![approval_id, tier, at_ms.min(i64::MAX as u64) as i64],
        )?;
        Ok(n > 0)
    }

    /// Active pending approvals (possibly aged past their own timeout).
    pub fn pending_approvals(&self, now_ms: u64) -> Result<Vec<ApprovalRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let mut stmt = conn.prepare(
            "SELECT row_id, id, digest, run_id, scope, tool, arguments, reason, labels,
                    requested_at_ms, expires_at_ms, status, by, decision_reason,
                    decided_at_ms, consumed_ms
             FROM approvals
             WHERE status = 'pending' AND consumed_ms IS NULL AND expires_at_ms > ?1
             ORDER BY requested_at_ms, row_id",
        )?;
        let rows = stmt.query_map(params![now_ms.min(i64::MAX as u64) as i64], approval_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The latest approval row with the public request id (any status).
    pub fn approval_by_request_id(&self, request_id: &str) -> Result<Option<ApprovalRow>> {
        let conn = self.conn.lock().expect("journal lock");
        let row = conn
            .query_row(
                "SELECT row_id, id, digest, run_id, scope, tool, arguments, reason, labels,
                        requested_at_ms, expires_at_ms, status, by, decision_reason,
                        decided_at_ms, consumed_ms
                 FROM approvals WHERE id = ?1 ORDER BY row_id DESC LIMIT 1",
                params![request_id],
                approval_row,
            )
            .optional()?;
        Ok(row)
    }

    /// Decide an approval with optional quorum: distinct authenticated voters
    /// are required for `approve`; any `denied` decision decides immediately.
    #[allow(clippy::too_many_arguments)]
    pub fn decide_approval_quorum(
        &self,
        request_id: &str,
        status: &str,
        voter: &str,
        by: &str,
        reason: Option<&str>,
        at_ms: u64,
        required: u32,
    ) -> Result<ApprovalDecision> {
        let required = required.max(1);
        let mut conn = self.conn.lock().expect("journal lock");
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row_id: Option<i64> = tx
            .query_row(
                "SELECT row_id FROM approvals
                 WHERE id = ?1 AND status = 'pending' AND consumed_ms IS NULL
                   AND expires_at_ms > ?2
                 ORDER BY row_id DESC LIMIT 1",
                params![request_id, at_ms.min(i64::MAX as u64) as i64],
                |r| r.get(0),
            )
            .optional()?;
        let Some(row_id) = row_id else {
            tx.commit()?;
            return Ok(ApprovalDecision::NotFound);
        };
        if status != "approved" {
            tx.execute(
                "INSERT INTO approval_votes (approval_id, actor, decision, reason, at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (approval_id, actor) DO UPDATE SET
                    decision = excluded.decision, reason = excluded.reason,
                    at_ms = excluded.at_ms",
                params![
                    request_id,
                    voter,
                    status,
                    reason,
                    at_ms.min(i64::MAX as u64) as i64
                ],
            )?;
            tx.execute(
                "UPDATE approvals SET status = ?1, by = ?2, decision_reason = ?3, decided_at_ms = ?4
                 WHERE row_id = ?5 AND status = 'pending'",
                params![
                    status,
                    by,
                    reason,
                    at_ms.min(i64::MAX as u64) as i64,
                    row_id
                ],
            )?;
            tx.commit()?;
            drop(conn);
            let row = self
                .approval_by_row_id(row_id)?
                .ok_or_else(|| anyhow::anyhow!("approval row {row_id} disappeared"))?;
            return Ok(ApprovalDecision::Decided(row));
        }
        let existing: Option<String> = tx
            .query_row(
                "SELECT decision FROM approval_votes WHERE approval_id = ?1 AND actor = ?2",
                params![request_id, voter],
                |r| r.get(0),
            )
            .optional()?;
        if existing.is_none() {
            tx.execute(
                "INSERT INTO approval_votes (approval_id, actor, decision, reason, at_ms)
                 VALUES (?1, ?2, 'approved', ?3, ?4)",
                params![request_id, voter, reason, at_ms.min(i64::MAX as u64) as i64],
            )?;
        }
        let mut votes = approval_votes_with(&tx, request_id)?;
        let approvals = votes.iter().filter(|v| v.decision == "approved").count() as u32;
        if approvals >= required {
            let names: Vec<String> = votes
                .iter()
                .filter(|v| v.decision == "approved")
                .map(|v| v.actor.clone())
                .collect();
            let decided_by = if names.len() > 1 {
                names.join(",")
            } else {
                by.to_string()
            };
            tx.execute(
                "UPDATE approvals SET status = 'approved', by = ?1, decision_reason = ?2,
                    decided_at_ms = ?3 WHERE row_id = ?4 AND status = 'pending'",
                params![
                    decided_by,
                    reason,
                    at_ms.min(i64::MAX as u64) as i64,
                    row_id
                ],
            )?;
            tx.commit()?;
            drop(conn);
            let row = self
                .approval_by_row_id(row_id)?
                .ok_or_else(|| anyhow::anyhow!("approval row {row_id} disappeared"))?;
            return Ok(ApprovalDecision::Decided(row));
        }
        votes.sort_by(|a, b| a.at_ms.cmp(&b.at_ms).then_with(|| a.actor.cmp(&b.actor)));
        tx.commit()?;
        drop(conn);
        let row = self
            .approval_by_row_id(row_id)?
            .ok_or_else(|| anyhow::anyhow!("approval row {row_id} disappeared"))?;
        Ok(ApprovalDecision::Pending {
            row,
            votes,
            remaining: required - approvals,
        })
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
        let mut stmt = conn.prepare("SELECT run_id, seq, hash, mac FROM heads ORDER BY run_id")?;
        let heads = stmt
            .query_map([], |r| {
                let (run_id, seq, hash, mac): (String, i64, Vec<u8>, Option<Vec<u8>>) =
                    (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
                let signature_valid = self.key.map(|k| {
                    mac.as_deref().is_some_and(|m| {
                        m == jackline_core::seal::head_mac(&k, &run_id, seq as u64, &hash)
                    })
                });
                Ok(RunHead {
                    signed: mac.is_some(),
                    signature_valid,
                    run_id,
                    seq: seq as u64,
                    hash: hex::encode(&hash),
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
            "SELECT run_id, seq, kind, prev_hash, hash, body FROM entries
             ORDER BY run_id, seq",
        )?;
        let raw: Vec<RawEntryRow> = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut by_run: BTreeMap<String, Vec<RunEntryRow>> = BTreeMap::new();
        for (run, seq, kind, prev_hash, hash, body) in raw {
            by_run
                .entry(run)
                .or_default()
                .push((seq, kind, prev_hash, hash, body));
        }
        let mut last: BTreeMap<String, (u64, Vec<u8>)> = BTreeMap::new();
        for (run, rows) in &by_run {
            let mut expected_seq = 0i64;
            let mut prev_stored = [0u8; 32];
            for (seq, kind, prev_hash, hash, body) in rows {
                let stored_value: Option<Value> = serde_json::from_str(body).ok();
                let call_id = stored_value
                    .as_ref()
                    .and_then(|v| v.get("effect_id"))
                    .and_then(Value::as_u64)
                    .map(|v| v as i64);
                let parsed: std::result::Result<Entry, _> = serde_json::from_str(body);
                let entry = match parsed {
                    Ok(e) => Some(e),
                    Err(e) => {
                        problems.push(Problem::run(
                            run,
                            call_id,
                            format!("run {run}: entry {seq} couldn't be read: {e}"),
                        ));
                        None
                    }
                };
                if *seq != expected_seq {
                    if expected_seq == 0 {
                        problems.push(Problem::run(
                            run,
                            call_id,
                            format!("run {run}: the chain doesn't start at 0"),
                        ));
                    } else {
                        problems.push(Problem::run(
                            run,
                            call_id,
                            format!("run {run}: entry {seq} skips position {expected_seq}"),
                        ));
                    }
                }
                if *prev_hash != prev_stored {
                    problems.push(Problem::run(
                        run,
                        call_id,
                        format!("run {run}: entry {seq} doesn't link to the entry before it"),
                    ));
                }
                if let Some(entry) = entry {
                    if kind != entry_kind(&entry) {
                        problems.push(Problem::run(
                            run,
                            call_id,
                            format!(
                                "run {run}: entry {seq} kind column says `{kind}` but the entry is `{}`",
                                entry_kind(&entry)
                            ),
                        ));
                    }
                    if let Some(stored) = &stored_value {
                        let known = serde_json::to_value(&entry)?;
                        if let Some(field) = unknown_field(stored, &known, "") {
                            problems.push(Problem::run(
                                run,
                                call_id,
                                format!(
                                    "run {run}: entry {seq} has field `{field}` that isn't part of the entry; the journal was edited, or written by a newer Jackline"
                                ),
                            ));
                        }
                    }
                    let expected_hash =
                        jackline_core::entry::chain_hash(&prev_stored, run, *seq as u64, &entry);
                    if hash.as_slice() != expected_hash.as_slice() {
                        let message = match call_id {
                            Some(id) => {
                                format!("run {run}: call {id} was changed after it was written")
                            }
                            None => {
                                format!("run {run}: entry {seq} was changed after it was written")
                            }
                        };
                        problems.push(Problem::run(run, call_id, message));
                    }
                }
                if let Ok(bytes) = <Vec<u8> as TryInto<[u8; 32]>>::try_into(hash.clone()) {
                    prev_stored = bytes;
                    last.insert(run.clone(), (*seq as u64, hash.clone()));
                } else {
                    problems.push(Problem::run(
                        run,
                        call_id,
                        format!("run {run}: entry {seq} has a malformed hash"),
                    ));
                }
                expected_seq = seq + 1;
            }
        }
        let mut heads: BTreeMap<String, HeadRow> = BTreeMap::new();
        let mut head_stmt = conn.prepare("SELECT run_id, seq, hash, mac FROM heads")?;
        let head_rows = head_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, Option<Vec<u8>>>(3)?,
            ))
        })?;
        for row in head_rows {
            let (run, seq, hash, mac) = row?;
            heads.insert(run, (seq as u64, hash, mac));
        }
        let mut runs: BTreeSet<String> = by_run.keys().cloned().collect();
        runs.extend(heads.keys().cloned());
        for run in runs {
            let last_entry = last.get(&run).map(|(s, h)| (*s, h.as_slice()));
            let head = heads
                .get(&run)
                .map(|(s, h, m)| (*s, h.as_slice(), m.as_deref()));
            if let Some(p) =
                jackline_core::seal::check_head(self.key.as_ref(), &run, head, last_entry)
            {
                problems.push(Problem::run(&run, None, p));
            }
        }
        let has_erasures: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'erasures'",
            [],
            |r| r.get(0),
        )?;
        if has_erasures == 0 {
            return Ok(problems);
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

/// Delete rows keyed by run id outside the hash-chained entries: approval
/// arguments, endorsements and sticky labels must not outlive an erased run.
fn delete_run_dependents(tx: &rusqlite::Transaction<'_>, run_id: &str) -> Result<()> {
    tx.execute("DELETE FROM approvals WHERE run_id = ?1", params![run_id])?;
    tx.execute(
        "DELETE FROM endorsements WHERE run_id = ?1",
        params![run_id],
    )?;
    tx.execute("DELETE FROM run_labels WHERE run_id = ?1", params![run_id])?;
    Ok(())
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

type RawEntryRow = (String, i64, String, Vec<u8>, Vec<u8>, String);
type RunEntryRow = (i64, String, Vec<u8>, Vec<u8>, String);
type HeadRow = (u64, Vec<u8>, Option<Vec<u8>>);

const CALLS_VIEW: &str = r#"
CREATE VIEW IF NOT EXISTS calls AS
SELECT
  CAST(json_extract(i.body, '$.effect_id') AS INTEGER) AS id,
  i.run_id AS run_id,
  CAST(json_extract(i.body, '$.identity.seq') AS INTEGER) AS seq,
  CAST(json_extract(i.body, '$.args.started_ms') AS INTEGER) AS started_ms,
  CAST(json_extract(r.body, '$.outcome.value.finished_ms') AS INTEGER) AS finished_ms,
  json_extract(i.body, '$.args.scope') AS scope,
  json_extract(i.body, '$.args.endpoint') AS endpoint,
  json_extract(i.body, '$.args.model') AS model,
  json_extract(i.body, '$.args.price_key') AS price_key,
  json_extract(i.body, '$.args.stream') AS stream,
  json_extract(i.body, '$.args.mode') AS mode,
  json_extract(i.body, '$.args.verdict') AS verdict,
  json_extract(i.body, '$.args.detail') AS detail,
  CAST(json_extract(i.body, '$.args.reserved_micros') AS INTEGER) AS reserved_micros,
  CAST(json_extract(i.body, '$.args.input_bound') AS INTEGER) AS input_bound,
  CAST(json_extract(i.body, '$.args.output_cap') AS INTEGER) AS output_cap,
  json_extract(i.body, '$.args.request_hash') AS request_hash,
  CAST(json_extract(i.body, '$.args.overhead_us') AS INTEGER) AS overhead_us,
  json_extract(i.body, '$.args.payload_mode') AS payload_mode,
  json_extract(i.body, '$.args.key_id') AS key_id,
  CAST(json_extract(r.body, '$.outcome.value.status') AS INTEGER) AS status,
  CAST(json_extract(r.body, '$.outcome.value.cost_micros') AS INTEGER) AS cost_micros,
  CAST(json_extract(r.body, '$.outcome.value.estimated') AS INTEGER) AS estimated,
  CAST(json_extract(r.body, '$.outcome.value.input_tokens') AS INTEGER) AS input_tokens,
  CAST(json_extract(r.body, '$.outcome.value.cached_tokens') AS INTEGER) AS cached_tokens,
  CAST(json_extract(r.body, '$.outcome.value.output_tokens') AS INTEGER) AS output_tokens,
  CAST(json_extract(r.body, '$.outcome.value.ttfb_ms') AS INTEGER) AS ttfb_ms,
  json_extract(r.body, '$.outcome.value.response_hash') AS response_hash,
  json_extract(r.body, '$.outcome.value.note') AS note,
  json_extract(r.body, '$.outcome.value.tool_verdict') AS tool_verdict,
  json_extract(r.body, '$.outcome.value.tool_detail') AS tool_detail,
  json_extract(r.body, '$.outcome.value.upstream_host') AS upstream_host,
  json_extract(r.body, '$.outcome.value.tls_version') AS tls_version,
  json_extract(r.body, '$.outcome.value.tls_group') AS tls_group,
  json_extract(r.body, '$.outcome.value.egress') AS egress,
  json_extract(r.body, '$.outcome.value.response_id') AS response_id,
  json_extract(r.body, '$.outcome.value.response_meta') AS response_meta,
  r.seq AS fseq,
  CASE WHEN r.seq IS NULL THEN NULL ELSE lower(hex(r.prev_hash)) END AS prev_hash,
  CASE WHEN r.seq IS NULL THEN NULL ELSE lower(hex(r.hash)) END AS hash
FROM entries i
LEFT JOIN entries r ON r.run_id = i.run_id
  AND r.kind = 'result'
  AND json_extract(r.body, '$.effect_id') = json_extract(i.body, '$.effect_id')
  AND json_extract(r.body, '$.outcome.value.gateway_call') = 1
WHERE i.kind = 'intent' AND json_extract(i.body, '$.effect_kind') = 'gateway_call'
"#;

fn check_format_version(conn: &Connection, path: &Path) -> Result<()> {
    if !table_exists(conn, "meta")? {
        return Ok(());
    }
    let version: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'format_version'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(version) = version else {
        return Ok(());
    };
    if version != JOURNAL_FORMAT_VERSION {
        bail!(
            "{} uses journal format version {version}; this gateway supports format version {JOURNAL_FORMAT_VERSION}. Upgrade Jackline or migrate the journal.",
            path.display()
        );
    }
    Ok(())
}

fn refuse_old_format(conn: &Connection, path: &Path) -> Result<()> {
    let old_calls: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'calls'",
        [],
        |r| r.get(0),
    )?;
    let has_meta: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'meta'",
        [],
        |r| r.get(0),
    )?;
    let old_meta = if has_meta > 0 {
        conn.query_row("SELECT value FROM meta WHERE key = 'format'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
    } else {
        None
    };
    if old_calls > 0 || old_meta.is_some() {
        bail!(
            "{} uses the old gateway journal format; this gateway writes the shared Jackline run journal format. Move it with `jackline-gateway migrate --journal <old.db> --out <new.db>`, or start a new journal.",
            path.display()
        );
    }
    Ok(())
}

fn entry_kind(entry: &Entry) -> &'static str {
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

/// The path of the first field in `stored` that `known` (the same entry
/// serialized again) doesn't have.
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

fn run_started_entry(started_ms: u64, scope: &str, endpoint: &str) -> Entry {
    Entry::RunStarted {
        input: json!({"gateway": true, "scope": scope, "endpoint": endpoint}),
        code_version: None,
        jackline_version: env!("CARGO_PKG_VERSION").into(),
        started_at_ms: started_ms,
        budget: BudgetConfig::default(),
        price_table: "gateway".into(),
        prices: PriceBook::default(),
        policy: Default::default(),
        allowed_tools: None,
        approvals_enabled: false,
    }
}

fn intent_entry(run_id: &str, id: i64, call_seq: i64, s: &Start) -> Entry {
    let target = match &s.model {
        Some(m) => format!("{}:{m}", s.endpoint),
        None => s.endpoint.clone(),
    };
    let args = json!({
        "gateway_call": true,
        "scope": s.scope,
        "endpoint": s.endpoint,
        "model": s.model,
        "price_key": s.price_key,
        "stream": s.stream,
        "mode": s.mode,
        "key_id": s.key_id,
        "verdict": s.verdict,
        "detail": s.detail,
        "reserved_micros": s.reserved_micros,
        "input_bound": s.input_bound,
        "output_cap": s.output_cap,
        "request_hash": s.request_hash,
        "overhead_us": s.overhead_us,
        "payload_mode": s.payload_mode,
        "started_ms": s.started_ms,
    });
    let digest = jackline_core::canonical::hex(&jackline_core::canonical::digest(&json!({
        "kind": "gateway_call",
        "target": target,
        "args": args,
    })));
    let identity_key = blake3::hash(format!("{run_id}\0gateway#{call_seq}").as_bytes())
        .to_hex()
        .to_string();
    Entry::Intent {
        effect_id: id as u64,
        identity: CallIdentity {
            task_path: "gateway".into(),
            seq: call_seq as u64,
        },
        effect_kind: "gateway_call".into(),
        target,
        args,
        digest,
        effect_class: EffectClass::ReadOnly,
        idempotency_key: identity_key[..32].to_string(),
        mocked: false,
        account: 0,
        cost_bound: CostVector {
            usd_micros: s.reserved_micros,
            input_tokens: s.input_bound,
            output_tokens: s.output_cap,
            steps: 0,
        },
        call_label: None,
        capability: None,
    }
}

fn result_entry(id: i64, f: &Finish) -> Entry {
    let value = json!({
        "gateway_call": true,
        "finished_ms": f.finished_ms,
        "status": f.status,
        "cost_micros": f.cost_micros,
        "estimated": f.estimated,
        "input_tokens": f.input_tokens,
        "cached_tokens": f.cached_tokens,
        "output_tokens": f.output_tokens,
        "ttfb_ms": f.ttfb_ms,
        "response_hash": f.response_hash,
        "note": f.note,
        "tool_verdict": f.tool_verdict,
        "tool_detail": f.tool_detail,
        "upstream_host": f.upstream_host,
        "tls_version": f.tls_version,
        "tls_group": f.tls_group,
        "egress": f.egress,
        "response_id": f.response_id,
        "response_meta": f.response_meta,
    });
    Entry::Result {
        effect_id: id as u64,
        outcome: Outcome::Ok { value },
        cost: CostVector {
            usd_micros: f.cost_micros.unwrap_or(0),
            input_tokens: f.input_tokens.unwrap_or(0),
            output_tokens: f.output_tokens.unwrap_or(0),
            steps: 1,
        },
        overshoot: false,
        oversized: false,
        labels: None,
    }
}

/// Append one gateway entry to its run's kernel-format chain and move the
/// run's head (signed when a journal key is set), in the caller's transaction.
fn append_entry(
    conn: &Connection,
    run_id: &str,
    entry: Entry,
    key: Option<&[u8; 32]>,
) -> Result<jackline_core::StoredEntry> {
    let last: Option<(i64, Vec<u8>)> = conn
        .query_row(
            "SELECT seq, hash FROM entries WHERE run_id = ?1 ORDER BY seq DESC LIMIT 1",
            params![run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (seq, prev) = match last {
        Some((n, h)) => {
            let bytes: [u8; 32] = h
                .try_into()
                .map_err(|_| anyhow::anyhow!("stored entry hash is not 32 bytes"))?;
            ((n + 1) as u64, bytes)
        }
        None => (0u64, [0u8; 32]),
    };
    let stored = jackline_core::StoredEntry::new(run_id, seq, prev, entry);
    let body = serde_json::to_string(&stored.entry)?;
    conn.execute(
        "INSERT INTO entries (run_id, seq, kind, prev_hash, hash, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            run_id,
            stored.seq as i64,
            entry_kind(&stored.entry),
            &stored.prev_hash[..],
            &stored.hash[..],
            body,
        ],
    )?;
    let mac = key.map(|k| jackline_core::seal::head_mac(k, run_id, stored.seq, &stored.hash));
    conn.execute(
        "INSERT INTO heads (run_id, seq, hash, mac) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (run_id) DO UPDATE SET seq = excluded.seq, hash = excluded.hash, mac = excluded.mac",
        params![
            run_id,
            stored.seq as i64,
            &stored.hash[..],
            mac.as_ref().map(|m| &m[..]),
        ],
    )?;
    Ok(stored)
}

/// What a legacy gateway journal migration wrote.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MigrateSummary {
    pub calls: u64,
    pub runs: u64,
    pub payloads: u64,
    pub erasures: u64,
    pub approvals: u64,
}

const LEGACY_LATER_COLUMNS: [&str; 7] = [
    "upstream_host",
    "tls_version",
    "tls_group",
    "egress",
    "key_id",
    "response_id",
    "response_meta",
];

const LEGACY_CALL_COLUMNS: [&str; 37] = [
    "id",
    "run_id",
    "seq",
    "started_ms",
    "finished_ms",
    "scope",
    "endpoint",
    "model",
    "price_key",
    "stream",
    "mode",
    "verdict",
    "detail",
    "reserved_micros",
    "input_bound",
    "output_cap",
    "request_hash",
    "overhead_us",
    "payload_mode",
    "status",
    "cost_micros",
    "estimated",
    "input_tokens",
    "cached_tokens",
    "output_tokens",
    "ttfb_ms",
    "response_hash",
    "note",
    "tool_verdict",
    "tool_detail",
    "upstream_host",
    "tls_version",
    "tls_group",
    "egress",
    "key_id",
    "response_id",
    "response_meta",
];

struct OldCall {
    id: i64,
    run_id: String,
    seq: i64,
    started_ms: i64,
    scope: String,
    endpoint: String,
    model: Option<String>,
    price_key: Option<String>,
    stream: bool,
    mode: String,
    verdict: String,
    detail: Option<String>,
    reserved_micros: i64,
    input_bound: i64,
    output_cap: i64,
    request_hash: String,
    overhead_us: i64,
    payload_mode: String,
    key_id: Option<String>,
    finish: Option<Finish>,
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![name],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

fn legacy_columns(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT name FROM pragma_table_info('calls')")?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(cols)
}

fn legacy_row_hash(conn: &Connection, id: i64) -> Result<String> {
    let mut stmt = conn.prepare("SELECT * FROM calls WHERE id = ?1")?;
    let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let mut hasher = blake3::Hasher::new();
    hasher.update(FORMAT.as_bytes());
    stmt.query_row(params![id], |r| {
        for (i, name) in names.iter().enumerate() {
            if name == "hash" {
                continue;
            }
            let v: SqlValue = r.get(i)?;
            if matches!(v, SqlValue::Null) && LEGACY_LATER_COLUMNS.contains(&name.as_str()) {
                continue;
            }
            let text = match v {
                SqlValue::Null => "\u{0}null".to_string(),
                SqlValue::Integer(n) => format!("i{n}"),
                SqlValue::Real(f) => format!("f{f}"),
                SqlValue::Text(t) => format!("t{t}"),
                SqlValue::Blob(b) => format!("b{}", hex::encode(b)),
            };
            hasher.update(name.as_bytes());
            hasher.update(&(text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
        Ok(())
    })?;
    Ok(hasher.finalize().to_hex().to_string())
}

fn verify_legacy_conn(conn: &Connection, key: Option<&[u8; 32]>) -> Result<Vec<String>> {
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
    let mut last: BTreeMap<String, (u64, String)> = BTreeMap::new();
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
        let actual = legacy_row_hash(conn, id)?;
        if hash.as_deref() != Some(actual.as_str()) {
            problems.push(format!(
                "run {run}: call {id} was changed after it was written"
            ));
        }
        prev = Some((run, fseq, hash.unwrap_or_default()));
    }
    let heads: Vec<(String, i64, String, Option<Vec<u8>>)> = if table_exists(conn, "run_heads")? {
        let mut stmt = conn.prepare("SELECT run_id, fseq, hash, mac FROM run_heads")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    } else {
        Vec::new()
    };
    let mut runs: BTreeSet<String> = last.keys().cloned().collect();
    runs.extend(heads.iter().map(|h| h.0.clone()));
    for run in runs {
        let head = heads
            .iter()
            .find(|h| h.0 == run)
            .map(|(_, s, h, m)| (*s as u64, h.as_bytes(), m.as_deref()));
        let l = last.get(&run).map(|(s, h)| (*s, h.as_bytes()));
        if let Some(p) = jackline_core::seal::check_head(key, &run, head, l) {
            problems.push(p);
        }
    }
    if table_exists(conn, "erasures")? {
        let mut stmt = conn.prepare(
            "SELECT id, at_ms, reason, filter, payloads, calls, prev_hash, hash
             FROM erasures ORDER BY id",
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
                problems.push(format!(
                    "erasure {id} doesn't link to the erasure before it"
                ));
            }
            if erasure_hash(&prev_hash, at, &reason, &filter, payloads, calls) != hash {
                problems.push(format!("erasure {id} was changed after it was written"));
            }
            prev = hash;
        }
    }
    Ok(problems)
}

fn read_legacy_calls(conn: &Connection) -> Result<Vec<OldCall>> {
    let have = legacy_columns(conn)?;
    let exprs: Vec<String> = LEGACY_CALL_COLUMNS
        .iter()
        .map(|c| {
            if have.iter().any(|h| h == c) {
                (*c).to_string()
            } else {
                format!("NULL AS {c}")
            }
        })
        .collect();
    let sql = format!(
        "SELECT {} FROM calls ORDER BY run_id, seq, id",
        exprs.join(", ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| {
        let finished_ms: Option<i64> = r.get(4)?;
        let stream = r.get::<_, Option<bool>>(9)?.unwrap_or(false);
        let finish = match finished_ms {
            Some(finished_ms) => Some(Finish {
                finished_ms: finished_ms as u64,
                status: r.get::<_, Option<u16>>(19)?.unwrap_or(0),
                cost_micros: r.get::<_, Option<i64>>(20)?.map(|v| v as u64),
                estimated: r.get::<_, Option<bool>>(21)?.unwrap_or(false),
                input_tokens: r.get::<_, Option<i64>>(22)?.map(|v| v as u64),
                cached_tokens: r.get::<_, Option<i64>>(23)?.map(|v| v as u64),
                output_tokens: r.get::<_, Option<i64>>(24)?.map(|v| v as u64),
                ttfb_ms: r.get::<_, Option<i64>>(25)?.map(|v| v as u64),
                response_hash: r.get(26)?,
                note: r.get(27)?,
                tool_verdict: r.get(28)?,
                tool_detail: r.get(29)?,
                upstream_host: r.get(30)?,
                tls_version: r.get(31)?,
                tls_group: r.get(32)?,
                egress: r.get(33)?,
                response_id: r.get(35)?,
                response_meta: r.get(36)?,
            }),
            None => None,
        };
        Ok(OldCall {
            id: r.get(0)?,
            run_id: r.get(1)?,
            seq: r.get(2)?,
            started_ms: r.get(3)?,
            scope: r.get(5)?,
            endpoint: r.get(6)?,
            model: r.get(7)?,
            price_key: r.get(8)?,
            stream,
            mode: r.get(10)?,
            verdict: r.get(11)?,
            detail: r.get(12)?,
            reserved_micros: r.get(13)?,
            input_bound: r.get(14)?,
            output_cap: r.get(15)?,
            request_hash: r.get(16)?,
            overhead_us: r.get(17)?,
            payload_mode: r.get(18)?,
            key_id: r.get(34)?,
            finish,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn copy_legacy_extras(tx: &rusqlite::Transaction<'_>, old: &Connection) -> Result<(u64, u64, u64)> {
    let mut payloads = 0u64;
    if table_exists(old, "payloads")? {
        let mut stmt =
            old.prepare("SELECT call_id, kind, body, redactions, stored_ms FROM payloads")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        for row in rows {
            let (call_id, kind, body, redactions, stored_ms) = row?;
            tx.execute(
                "INSERT OR REPLACE INTO payloads (call_id, kind, body, redactions, stored_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![call_id, kind, body, redactions, stored_ms],
            )?;
            payloads += 1;
        }
    }
    let mut erasures = 0u64;
    if table_exists(old, "erasures")? {
        let mut stmt = old.prepare(
            "SELECT id, at_ms, reason, filter, payloads, calls, prev_hash, hash FROM erasures ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        })?;
        for row in rows {
            let (id, at_ms, reason, filter, p, c, prev_hash, hash) = row?;
            tx.execute(
                "INSERT INTO erasures (id, at_ms, reason, filter, payloads, calls, prev_hash, hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, at_ms, reason, filter, p, c, prev_hash, hash],
            )?;
            erasures += 1;
        }
    }
    for table in [
        "endorsements",
        "run_labels",
        "suspensions",
        "gateway_controls",
        "upstream_brakes",
    ] {
        if !table_exists(old, table)? {
            continue;
        }
        let (cols, select): (&str, &str) = match table {
            "endorsements" => (
                "run_id, call_id, at_ms",
                "SELECT run_id, call_id, at_ms FROM endorsements",
            ),
            "run_labels" => (
                "run_id, source, label",
                "SELECT run_id, source, label FROM run_labels",
            ),
            "suspensions" => (
                "key_id, at_ms, reason",
                "SELECT key_id, at_ms, reason FROM suspensions",
            ),
            "gateway_controls" => (
                "name, at_ms, reason",
                "SELECT name, at_ms, reason FROM gateway_controls",
            ),
            _ => (
                "provider, target, previous, sources, applied_ms",
                "SELECT provider, target, previous, sources, applied_ms FROM upstream_brakes",
            ),
        };
        let mut stmt = old.prepare(select)?;
        let ncols = cols.split(',').count();
        let placeholders = (1..=ncols)
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        let insert_sql = format!("INSERT OR REPLACE INTO {table} ({cols}) VALUES ({placeholders})");
        let mut stmt = stmt.query([])?;
        while let Some(row) = stmt.next()? {
            let values: Vec<SqlValue> = (0..ncols)
                .map(|i| row.get(i))
                .collect::<rusqlite::Result<_>>()?;
            let refs: Vec<&dyn rusqlite::ToSql> =
                values.iter().map(|v| v as &dyn rusqlite::ToSql).collect();
            tx.execute(&insert_sql, refs.as_slice())?;
        }
    }
    let mut approvals = 0u64;
    if table_exists(old, "approvals")? {
        let mut stmt = old.prepare(
            "SELECT row_id, id, digest, run_id, scope, tool, arguments, reason, labels,
                requested_at_ms, expires_at_ms, status, by, decision_reason, decided_at_ms, consumed_ms
             FROM approvals",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, Option<String>>(12)?,
                r.get::<_, Option<String>>(13)?,
                r.get::<_, Option<i64>>(14)?,
                r.get::<_, Option<i64>>(15)?,
            ))
        })?;
        for row in rows {
            let v = row?;
            tx.execute(
                "INSERT OR REPLACE INTO approvals
                 (row_id, id, digest, run_id, scope, tool, arguments, reason, labels,
                  requested_at_ms, expires_at_ms, status, by, decision_reason, decided_at_ms, consumed_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    v.0, v.1, v.2, v.3, v.4, v.5, v.6, v.7, v.8, v.9, v.10, v.11, v.12, v.13,
                    v.14, v.15
                ],
            )?;
            approvals += 1;
        }
    }
    Ok((payloads, erasures, approvals))
}

/// Migrate a `jackline-gateway-2` journal to the shared Jackline run journal
/// format in a new file. The old file is never modified; it must verify first.
pub fn migrate_legacy(from: &Path, to: &Path) -> Result<MigrateSummary> {
    migrate_legacy_with_key(from, to, jackline_core::seal::key_from_env())
}

pub fn migrate_legacy_with_key(
    from: &Path,
    to: &Path,
    key: Option<[u8; 32]>,
) -> Result<MigrateSummary> {
    if !from.exists() {
        bail!("no journal at {}", from.display());
    }
    if to.exists() {
        bail!(
            "output journal {} already exists; choose a new file",
            to.display()
        );
    }
    let old = Connection::open_with_flags(from, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("can't open {}", from.display()))?;
    let old_meta = if table_exists(&old, "meta")? {
        old.query_row("SELECT value FROM meta WHERE key = 'format'", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()?
    } else {
        None
    };
    if old_meta.as_deref() != Some(FORMAT) {
        if table_exists(&old, "entries")? {
            bail!(
                "{} is already in the shared Jackline run journal format",
                from.display()
            );
        }
        bail!(
            "{} is not an old gateway journal (expected format {FORMAT})",
            from.display()
        );
    }
    if !table_exists(&old, "calls")? {
        bail!("{} has no calls table", from.display());
    }
    let problems = verify_legacy_conn(&old, key.as_ref())?;
    if !problems.is_empty() {
        bail!(
            "the old journal failed verification:\n - {}",
            problems.join("\n - ")
        );
    }
    let calls = read_legacy_calls(&old)?;
    let out = Journal::open_with_key(to, key)?;
    let result = (|| -> Result<MigrateSummary> {
        let (runs, payloads, erasures, approvals) = {
            let mut conn = out.conn.lock().expect("journal lock");
            let tx = conn.transaction()?;
            let mut runs = BTreeSet::new();
            let mut max_id = 0i64;
            for row in &calls {
                if runs.insert(row.run_id.clone()) {
                    append_entry(
                        &tx,
                        &row.run_id,
                        run_started_entry(row.started_ms as u64, &row.scope, &row.endpoint),
                        key.as_ref(),
                    )?;
                }
                max_id = max_id.max(row.id);
                let s = Start {
                    run_id: row.run_id.clone(),
                    started_ms: row.started_ms as u64,
                    scope: row.scope.clone(),
                    endpoint: row.endpoint.clone(),
                    model: row.model.clone(),
                    price_key: row.price_key.clone(),
                    stream: row.stream,
                    mode: row.mode.clone(),
                    key_id: row.key_id.clone(),
                    verdict: row.verdict.clone(),
                    detail: row.detail.clone(),
                    reserved_micros: row.reserved_micros as u64,
                    input_bound: row.input_bound as u64,
                    output_cap: row.output_cap as u64,
                    request_hash: row.request_hash.clone(),
                    overhead_us: row.overhead_us as u64,
                    payload_mode: row.payload_mode.clone(),
                };
                append_entry(
                    &tx,
                    &row.run_id,
                    intent_entry(&row.run_id, row.id, row.seq, &s),
                    key.as_ref(),
                )?;
                if let Some(f) = &row.finish {
                    append_entry(&tx, &row.run_id, result_entry(row.id, f), key.as_ref())?;
                }
            }
            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('gateway_next_call_id', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![(max_id.saturating_add(1)).to_string()],
            )?;
            let (payloads, erasures, approvals) = copy_legacy_extras(&tx, &old)?;
            tx.commit()?;
            (runs.len() as u64, payloads, erasures, approvals)
        };
        let problems = out.verify()?;
        if !problems.is_empty() {
            bail!(
                "the migrated journal failed verification:\n - {}",
                problems.join("\n - ")
            );
        }
        Ok(MigrateSummary {
            calls: calls.len() as u64,
            runs,
            payloads,
            erasures,
            approvals,
        })
    })();
    if result.is_err() {
        drop(out);
        let _ = std::fs::remove_file(to);
        let _ = std::fs::remove_file(format!("{}-wal", to.display()));
        let _ = std::fs::remove_file(format!("{}-shm", to.display()));
    }
    result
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
    fn sqlite_busy_timeout_is_set() {
        let dir = std::env::temp_dir().join(format!("jlgw-test-busy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("j.db");
        let _ = std::fs::remove_file(&path);
        let j = Journal::open(&path).unwrap();
        let timeout: i64 = j
            .conn
            .lock()
            .unwrap()
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(timeout, 5_000);
        drop(j);
        let read = Journal::open_read_only(&path).unwrap();
        let timeout: i64 = read
            .conn
            .lock()
            .unwrap()
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(timeout, 5_000);
    }

    #[test]
    fn future_journal_format_versions_are_refused() {
        let dir = std::env::temp_dir().join(format!("jlgw-test-format-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("j.db");
        let _ = std::fs::remove_file(&path);
        let j = Journal::open(&path).unwrap();
        {
            let conn = j.conn.lock().unwrap();
            conn.execute(
                "UPDATE meta SET value = '2' WHERE key = 'format_version'",
                [],
            )
            .unwrap();
        }
        drop(j);
        let err = match Journal::open(&path) {
            Ok(_) => panic!("newer journal format must be refused"),
            Err(e) => format!("{e:#}"),
        };
        assert!(err.contains("format version 2"), "{err}");
        let err = match Journal::open_read_only(&path) {
            Ok(_) => panic!("newer journal format must be refused read-only"),
            Err(e) => format!("{e:#}"),
        };
        assert!(err.contains("format version 2"), "{err}");
    }

    #[test]
    fn old_gateway_journals_are_refused_with_a_clear_message() {
        let dir = std::env::temp_dir().join(format!("jlgw-test-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("j.db");
        let _ = std::fs::remove_file(&path);
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE calls (id INTEGER PRIMARY KEY);
                 CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta VALUES ('format', 'jackline-gateway-2');",
            )
            .unwrap();
        }
        let err = match Journal::open(&path) {
            Ok(_) => panic!("old gateway journal must be refused"),
            Err(e) => format!("{e:#}"),
        };
        assert!(
            err.contains("old gateway journal format") && err.contains("jackline-gateway migrate"),
            "{err}"
        );
        let err = match Journal::open_read_only(&path) {
            Ok(_) => panic!("old gateway journal must be refused"),
            Err(e) => format!("{e:#}"),
        };
        assert!(
            err.contains("old gateway journal format") && err.contains("jackline-gateway migrate"),
            "{err}"
        );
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
                "UPDATE entries
                 SET body = json_set(body, '$.outcome.value.cost_micros', 1)
                 WHERE run_id = 'r1' AND kind = 'result'
                   AND CAST(json_extract(body, '$.effect_id') AS INTEGER) = 2",
                [],
            )
            .unwrap();
        }
        let problems = j.verify().unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("changed"));
    }

    #[test]
    fn verify_catches_changed_kinds_added_fields_and_middle_deletions() {
        let dir = std::env::temp_dir().join(format!("jlgw-test-fields-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("j.db");
        let _ = std::fs::remove_file(&path);
        let j = Journal::open(&path).unwrap();
        for _ in 0..2 {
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
            conn.execute(
                "UPDATE entries SET kind = 'result' WHERE run_id = 'r1' AND seq = 1",
                [],
            )
            .unwrap();
        }
        assert!(
            j.verify()
                .unwrap()
                .iter()
                .any(|p| p.contains("kind column says")),
            "{:?}",
            j.verify().unwrap()
        );
        {
            let conn = j.conn.lock().unwrap();
            conn.execute(
                "UPDATE entries SET kind = 'intent' WHERE run_id = 'r1' AND seq = 1",
                [],
            )
            .unwrap();
            conn.execute(
                "UPDATE entries SET body = json_set(body, '$.extra', 1)
                 WHERE run_id = 'r1' AND seq = 2",
                [],
            )
            .unwrap();
        }
        assert!(
            j.verify()
                .unwrap()
                .iter()
                .any(|p| p.contains("isn't part of the entry")),
            "{:?}",
            j.verify().unwrap()
        );
        {
            let conn = j.conn.lock().unwrap();
            conn.execute("DELETE FROM entries WHERE run_id = 'r1' AND seq = 2", [])
                .unwrap();
        }
        assert!(
            j.verify()
                .unwrap()
                .iter()
                .any(|p| p.contains("skips position")),
            "{:?}",
            j.verify().unwrap()
        );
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
            conn.execute(
                "DELETE FROM entries
                 WHERE run_id = 'r1' AND seq = (SELECT MAX(seq) FROM entries WHERE run_id = 'r1')",
                [],
            )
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
                "UPDATE heads SET seq = seq - 1,
                    hash = (SELECT hash FROM entries WHERE run_id = 'r1' AND seq = heads.seq - 1)
                 WHERE run_id = 'r1'",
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
        let hold = j.set_legal_hold("matter-42", "alice", 100).unwrap();
        assert_eq!(hold["reason"], "matter-42");
        assert_eq!(hold["active"], true);
        assert_eq!(j.legal_hold().unwrap().unwrap()["by"], "alice");
        assert_eq!(j.prune(3 * 86_400_000, policy).unwrap(), (0, 0));
        assert_eq!(j.rows_since(0).unwrap().len(), 2);
        assert!(j.clear_legal_hold().unwrap());
        assert!(j.legal_hold().unwrap().is_none());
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

    #[test]
    fn erase_respects_legal_hold_scope_boundaries_and_dependent_tables() {
        let dir = std::env::temp_dir().join(format!(
            "jlgw-test-erase-hardening-{}-{}",
            std::process::id(),
            crate::server::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let j = Journal::open(&dir.join("j.db")).unwrap();
        for (run, scope) in [
            ("r1", "p/s:r_1"),
            ("r2", "p/s:rA1"),
            ("r3", "p/S:r_1"),
            ("r4", "p/s:r_1/child"),
        ] {
            let mut st = start(run);
            st.scope = scope.into();
            let id = j.start(&st).unwrap();
            j.store_payload(id, "request", b"secret", 0, 1).unwrap();
            j.finish(
                id,
                &Finish {
                    finished_ms: 2,
                    status: 200,
                    ..Finish::default()
                },
            )
            .unwrap();
            let request = crate::approvals::ApprovalRequest {
                id: format!("apr-{run}"),
                digest: format!("digest-{run}"),
                run_id: run.into(),
                scope: scope.into(),
                tool: "send_email".into(),
                arguments: serde_json::json!({"body": "secret"}),
                reason: "needs approval".into(),
                labels: vec![],
                requested_at_ms: 1,
                expires_at_ms: 1_000_000,
            };
            j.create_approval(&request).unwrap();
            j.endorse(run, &["call-1".into()], 1).unwrap();
            j.record_labels(run, &[("read".into(), "untrusted".into())])
                .unwrap();
        }
        j.set_legal_hold("matter-1", "alice", 5).unwrap();
        let err = j
            .erase(&Erase::Scope("p/s:r_1".into()), true, 10)
            .unwrap_err();
        assert!(err.to_string().contains("legal hold"), "{err}");
        assert_eq!(j.rows_since(0).unwrap().len(), 4);
        j.clear_legal_hold().unwrap();
        // Erasing the scope removes r1 and its child r4, but not rA1 or p/S:r_1.
        let (payloads, calls) = j.erase(&Erase::Scope("p/s:r_1".into()), true, 20).unwrap();
        assert_eq!(payloads, 2);
        assert_eq!(calls, 2);
        let remaining: Vec<String> = j
            .rows_since(0)
            .unwrap()
            .into_iter()
            .map(|r| r.run_id)
            .collect();
        assert_eq!(remaining, vec!["r2".to_string(), "r3".to_string()]);
        let conn = j.conn.lock().unwrap();
        let approvals: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM approvals WHERE run_id IN ('r1','r4')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let kept_approvals: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM approvals WHERE run_id IN ('r2','r3')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((approvals, kept_approvals), (0, 2));
        let endorsements: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM endorsements WHERE run_id IN ('r1','r4')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let labels: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM run_labels WHERE run_id IN ('r1','r4')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((endorsements, labels), (0, 0));
    }
}
