//! Per-token delegation budget state, stored in the local journal or in the
//! shared budget store (Redis/PostgreSQL) so delegated capabilities and parent
//! holds are consistent across gateways on different hosts.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use redis::aio::ConnectionManager;
use redis::Script;
use serde::{Deserialize, Serialize};
use tokio_postgres::Config as PgConfig;
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::budget::{Exceeded, Reservation};
use crate::config::{Config, StoreKind};
use crate::federation::{DelegationBudget, DelegationToken};
use crate::journal::Journal;

const LEDGER_TTL_SECONDS: u64 = 7 * 86_400;
const LEDGER_TTL_MS: u64 = LEDGER_TTL_SECONDS * 1000;

pub(crate) enum DelegationLedger {
    Journal(Arc<Journal>),
    Redis(Arc<RedisDelegations>),
    Postgres(Arc<PostgresDelegations>),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct TokenBudgetState {
    pub budget: DelegationBudget,
    pub spent_usd: u64,
    pub reserved_usd: u64,
    pub spent_tokens: u64,
    pub reserved_tokens: u64,
    pub steps: u64,
    pub completed: bool,
    pub parent_hold: Option<Reservation>,
    /// Gateway key that minted the capability; only it may complete it.
    #[serde(default)]
    pub owner_key_id: Option<String>,
    /// Absolute expiry of the signed capability (ms since the Unix epoch).
    #[serde(default)]
    pub expires_at_ms: u64,
}

#[derive(Debug)]
pub(crate) enum DelegationError {
    Completed,
    NotFound,
    Forbidden,
    InUse,
    Budget(Exceeded),
    Store(String),
}

pub(crate) struct DelegationReservation {
    ledger: Arc<DelegationLedger>,
    id: String,
    token_id: String,
    usd: u64,
    tokens: u64,
    settled: bool,
}

impl DelegationReservation {
    pub fn reserved_tokens(&self) -> u64 {
        self.tokens
    }

    pub fn settle(mut self, actual_usd: u64, actual_tokens: Option<u64>) {
        self.settled = true;
        self.ledger.settle(
            &self.id,
            &self.token_id,
            self.usd,
            self.tokens,
            actual_usd,
            actual_tokens.unwrap_or(self.tokens),
        );
    }
}

impl Drop for DelegationReservation {
    fn drop(&mut self) {
        if !self.settled {
            self.ledger
                .settle(&self.id, &self.token_id, self.usd, self.tokens, 0, 0);
        }
    }
}

type CompleteResult = (Option<Reservation>, u64, u64, u64, u64);

impl DelegationLedger {
    pub fn new(journal: Arc<Journal>) -> Self {
        DelegationLedger::Journal(journal)
    }

    pub async fn connect(config: &Config, journal: Arc<Journal>) -> Result<Self> {
        match config.budget_store.kind {
            StoreKind::Memory => Ok(DelegationLedger::new(journal)),
            StoreKind::Redis => {
                let url = crate::secrets::required(&config.budget_store.url_env)?;
                let store = RedisDelegations::connect(
                    &url,
                    &config.budget_store.key_prefix,
                    journal.clone(),
                )
                .await?;
                Ok(DelegationLedger::Redis(Arc::new(store)))
            }
            StoreKind::Postgres => {
                let url = crate::secrets::required(&config.budget_store.url_env)?;
                let store = PostgresDelegations::connect(
                    &url,
                    &config.budget_store.key_prefix,
                    journal.clone(),
                )
                .await?;
                Ok(DelegationLedger::Postgres(Arc::new(store)))
            }
        }
    }

    pub async fn initialize(
        &self,
        token_id: &str,
        budget: &DelegationBudget,
        parent_hold: Option<Reservation>,
        owner_key_id: &str,
        expires_at_ms: u64,
        now_ms: u64,
    ) -> Result<(), DelegationError> {
        let state = new_state(budget, parent_hold, owner_key_id, expires_at_ms);
        match self {
            DelegationLedger::Journal(journal) => {
                journal_initialize(journal, token_id, &state, now_ms)
            }
            DelegationLedger::Redis(store) => store.initialize(token_id, &state, now_ms).await,
            DelegationLedger::Postgres(store) => store.initialize(token_id, &state, now_ms).await,
        }
    }

    pub async fn reserve(
        self: &Arc<Self>,
        token: &DelegationToken,
        usd: u64,
        tokens: u64,
        now_ms: u64,
    ) -> Result<Option<DelegationReservation>, DelegationError> {
        let Some(budget) = &token.budget else {
            return Ok(None);
        };
        if let Some(seconds) = budget.seconds {
            let deadline = token
                .issued_at_ms
                .saturating_add(seconds.saturating_mul(1000));
            if now_ms > deadline {
                return Err(DelegationError::Budget(Exceeded {
                    scope: format!("capability:{}", token.id),
                    rule: "delegation".into(),
                    limit: "seconds",
                    limit_value: seconds,
                    would_be: now_ms.saturating_sub(token.issued_at_ms) / 1000,
                }));
            }
        }
        match self.as_ref() {
            DelegationLedger::Journal(journal) => {
                journal_reserve(journal, &token.id, budget, usd, tokens, now_ms)?
            }
            DelegationLedger::Redis(store) => {
                store
                    .reserve(&token.id, budget, usd, tokens, now_ms)
                    .await?
            }
            DelegationLedger::Postgres(store) => {
                store
                    .reserve(&token.id, budget, usd, tokens, now_ms)
                    .await?
            }
        }
        Ok(Some(DelegationReservation {
            ledger: self.clone(),
            id: crate::budget::new_reservation_id(now_ms),
            token_id: token.id.clone(),
            usd,
            tokens,
            settled: false,
        }))
    }

    pub fn settle(
        &self,
        settlement_id: &str,
        token_id: &str,
        reserved_usd: u64,
        reserved_tokens: u64,
        actual_usd: u64,
        actual_tokens: u64,
    ) {
        let now_ms = crate::server::now_ms();
        let journal = match self {
            DelegationLedger::Journal(j) => j.clone(),
            DelegationLedger::Redis(store) => store.journal.clone(),
            DelegationLedger::Postgres(store) => store.journal.clone(),
        };
        if !settlement_id.is_empty() {
            if let Err(e) = journal.outbox_add(
                settlement_id,
                token_id,
                reserved_usd,
                reserved_tokens,
                actual_usd,
                actual_tokens,
                now_ms,
            ) {
                tracing::error!(settlement_id, error = %e, "recording delegation settlement outbox failed");
            }
        }
        match self {
            DelegationLedger::Journal(journal) => {
                match settle_journal(
                    journal,
                    settlement_id,
                    token_id,
                    reserved_usd,
                    reserved_tokens,
                    actual_usd,
                    actual_tokens,
                ) {
                    Ok(()) => {
                        let _ = journal.outbox_done(settlement_id, now_ms);
                    }
                    Err(e) => {
                        tracing::error!(token_id, error = ?e, "settling a delegation reservation failed; queued in outbox");
                        let _ = journal.outbox_retry(settlement_id, 1, now_ms + 30_000);
                    }
                }
            }
            DelegationLedger::Redis(store) => {
                let store = store.clone();
                let token_id = token_id.to_string();
                let settlement_id = settlement_id.to_string();
                let Ok(handle) = tokio::runtime::Handle::try_current() else {
                    tracing::error!(
                        "no runtime to settle a Redis delegation reservation on; queued in outbox"
                    );
                    return;
                };
                handle.spawn(async move {
                    let mut attempt = 0u32;
                    loop {
                        attempt += 1;
                        match store
                            .settle(
                                &token_id,
                                reserved_usd,
                                reserved_tokens,
                                actual_usd,
                                actual_tokens,
                                &settlement_id,
                            )
                            .await
                        {
                            Ok(()) => {
                                let _ = store.journal.outbox_done(&settlement_id, crate::server::now_ms());
                                return;
                            }
                            Err(e) => {
                                tracing::warn!(token_id, attempt, error = %e, "settling a Redis delegation reservation failed");
                                if attempt >= 3 {
                                    let _ = store.journal.outbox_retry(
                                        &settlement_id,
                                        attempt,
                                        crate::server::now_ms() + 30_000,
                                    );
                                    tracing::error!(token_id, error = %e, "settling a Redis delegation reservation failed; queued in outbox");
                                    return;
                                }
                                tokio::time::sleep(Duration::from_millis(100 * attempt as u64)).await;
                            }
                        }
                    }
                });
            }
            DelegationLedger::Postgres(store) => {
                let store = store.clone();
                let token_id = token_id.to_string();
                let settlement_id = settlement_id.to_string();
                let Ok(handle) = tokio::runtime::Handle::try_current() else {
                    tracing::error!("no runtime to settle a Postgres delegation reservation on; queued in outbox");
                    return;
                };
                handle.spawn(async move {
                    let mut attempt = 0u32;
                    loop {
                        attempt += 1;
                        match store
                            .settle(
                                &token_id,
                                reserved_usd,
                                reserved_tokens,
                                actual_usd,
                                actual_tokens,
                                &settlement_id,
                            )
                            .await
                        {
                            Ok(()) => {
                                let _ = store.journal.outbox_done(&settlement_id, crate::server::now_ms());
                                return;
                            }
                            Err(e) => {
                                tracing::warn!(token_id, attempt, error = %e, "settling a Postgres delegation reservation failed");
                                if attempt >= 3 {
                                    let _ = store.journal.outbox_retry(
                                        &settlement_id,
                                        attempt,
                                        crate::server::now_ms() + 30_000,
                                    );
                                    tracing::error!(token_id, error = %e, "settling a Postgres delegation reservation failed; queued in outbox");
                                    return;
                                }
                                tokio::time::sleep(Duration::from_millis(100 * attempt as u64)).await;
                            }
                        }
                    }
                });
            }
        }
    }

    /// Retry pending delegation settlements from the durable outbox.
    pub async fn drain_outbox(&self, journal: &Arc<Journal>) -> usize {
        let now = crate::server::now_ms();
        let pending = match journal.outbox_pending(now, 100) {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!(error = %e, "reading delegation settlement outbox failed");
                return 0;
            }
        };
        let mut drained = 0;
        for row in pending {
            let result: Result<(), DelegationError> = match self {
                DelegationLedger::Journal(j) => settle_journal(
                    j,
                    &row.id,
                    &row.token_id,
                    row.reserved_usd,
                    row.reserved_tokens,
                    row.actual_usd,
                    row.actual_tokens,
                ),
                DelegationLedger::Redis(store) => store
                    .settle(
                        &row.token_id,
                        row.reserved_usd,
                        row.reserved_tokens,
                        row.actual_usd,
                        row.actual_tokens,
                        &row.id,
                    )
                    .await
                    .map_err(|e| DelegationError::Store(e.to_string())),
                DelegationLedger::Postgres(store) => store
                    .settle(
                        &row.token_id,
                        row.reserved_usd,
                        row.reserved_tokens,
                        row.actual_usd,
                        row.actual_tokens,
                        &row.id,
                    )
                    .await
                    .map_err(|e| DelegationError::Store(e.to_string())),
            };
            match result {
                Ok(()) => {
                    if let Err(e) = journal.outbox_done(&row.id, crate::server::now_ms()) {
                        tracing::error!(error = %e, "marking delegation settlement done failed");
                    }
                    drained += 1;
                }
                Err(e) => {
                    let attempts = row.attempts.saturating_add(1);
                    let delay = 30_000u64.saturating_mul(u64::from(attempts.min(20)));
                    let _ =
                        journal.outbox_retry(&row.id, attempts, crate::server::now_ms() + delay);
                    tracing::warn!(settlement_id = %row.id, token_id = %row.token_id, attempts, error = ?e, "delegation settlement retry failed");
                }
            }
        }
        drained
    }

    /// Start a background loop that retries pending delegation settlements.
    pub fn spawn_outbox_drainer(self: &Arc<Self>, journal: Arc<Journal>) {
        let ledger = self.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(30));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                let _ = ledger.drain_outbox(&journal).await;
            }
        });
    }

    pub async fn complete(
        &self,
        token_id: &str,
        caller_key_id: &str,
        now_ms: u64,
    ) -> Result<CompleteResult, DelegationError> {
        // Shared-store settlement runs in the background; let an in-flight
        // settlement for this token land before reading its spend, otherwise
        // completion could release the parent hold using stale spend.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let result = match self {
                DelegationLedger::Journal(journal) => {
                    journal_complete(journal, token_id, caller_key_id, now_ms)
                }
                DelegationLedger::Redis(store) => {
                    store.complete(token_id, caller_key_id, now_ms).await
                }
                DelegationLedger::Postgres(store) => {
                    store.complete(token_id, caller_key_id, now_ms).await
                }
            };
            match result {
                Err(DelegationError::InUse) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                other => return other,
            }
        }
    }
}

fn new_state(
    budget: &DelegationBudget,
    parent_hold: Option<Reservation>,
    owner_key_id: &str,
    expires_at_ms: u64,
) -> TokenBudgetState {
    TokenBudgetState {
        budget: budget.clone(),
        spent_usd: 0,
        reserved_usd: 0,
        spent_tokens: 0,
        reserved_tokens: 0,
        steps: 0,
        completed: false,
        parent_hold,
        owner_key_id: Some(owner_key_id.to_string()),
        expires_at_ms,
    }
}

/// Remaining ledger TTL (seconds) for a capability, with a small grace window.
fn ledger_ttl_seconds(expires_at_ms: u64, now_ms: u64) -> u64 {
    if expires_at_ms > now_ms {
        ((expires_at_ms - now_ms) / 1000).saturating_add(60).max(1)
    } else {
        LEDGER_TTL_SECONDS
    }
}

fn apply_reserve(
    state: &mut TokenBudgetState,
    token_id: &str,
    budget: &DelegationBudget,
    usd: u64,
    tokens: u64,
) -> Result<(), DelegationError> {
    if state.budget != *budget {
        return Err(DelegationError::Store(
            "delegation ledger budget does not match the signed capability".into(),
        ));
    }
    if state.completed {
        return Err(DelegationError::Completed);
    }
    let over = |limit: &'static str, value: u64, would_be: u64| {
        DelegationError::Budget(Exceeded {
            scope: format!("capability:{token_id}"),
            rule: "delegation".into(),
            limit,
            limit_value: value,
            would_be,
        })
    };
    if let Some(limit) = state.budget.usd_micros {
        let would_be = state
            .spent_usd
            .saturating_add(state.reserved_usd)
            .saturating_add(usd);
        if would_be > limit {
            return Err(over("usd", limit, would_be));
        }
    }
    if let Some(limit) = state.budget.tokens {
        let would_be = state
            .spent_tokens
            .saturating_add(state.reserved_tokens)
            .saturating_add(tokens);
        if would_be > limit {
            return Err(over("tokens", limit, would_be));
        }
    }
    if let Some(limit) = state.budget.steps {
        let would_be = state.steps.saturating_add(1);
        if would_be > limit {
            return Err(over("steps", limit, would_be));
        }
    }
    state.reserved_usd = state.reserved_usd.saturating_add(usd);
    state.reserved_tokens = state.reserved_tokens.saturating_add(tokens);
    state.steps = state.steps.saturating_add(1);
    Ok(())
}

fn apply_settle(
    state: &mut TokenBudgetState,
    reserved_usd: u64,
    reserved_tokens: u64,
    actual_usd: u64,
    actual_tokens: u64,
) {
    state.reserved_usd = state.reserved_usd.saturating_sub(reserved_usd);
    state.reserved_tokens = state.reserved_tokens.saturating_sub(reserved_tokens);
    state.spent_usd = state.spent_usd.saturating_add(actual_usd);
    state.spent_tokens = state.spent_tokens.saturating_add(actual_tokens);
}

fn journal_load_state(
    tx: &rusqlite::Transaction<'_>,
    token_id: &str,
) -> Result<Option<TokenBudgetState>, DelegationError> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT state FROM delegation_ledger WHERE id = ?1",
            [token_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| DelegationError::Store(e.to_string()))?;
    match raw {
        Some(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| DelegationError::Store(format!("delegation ledger row is corrupt: {e}"))),
        None => Ok(None),
    }
}

fn journal_save_state(
    tx: &rusqlite::Transaction<'_>,
    token_id: &str,
    state: &TokenBudgetState,
    now_ms: u64,
) -> Result<(), DelegationError> {
    let raw = serde_json::to_string(state)
        .map_err(|e| DelegationError::Store(format!("can't encode delegation ledger: {e}")))?;
    let updated = now_ms.min(i64::MAX as u64) as i64;
    tx.execute(
        "INSERT INTO delegation_ledger (id, state, updated_ms) VALUES (?1, ?2, ?3)
         ON CONFLICT (id) DO UPDATE SET state = excluded.state, updated_ms = excluded.updated_ms",
        rusqlite::params![token_id, raw, updated],
    )
    .map_err(|e| DelegationError::Store(e.to_string()))?;
    Ok(())
}

fn journal_initialize(
    journal: &Journal,
    token_id: &str,
    state: &TokenBudgetState,
    now_ms: u64,
) -> Result<(), DelegationError> {
    journal
        .delegation_transaction(|tx| {
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM delegation_ledger WHERE id = ?1",
                    [token_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| DelegationError::Store(e.to_string()))?;
            if exists.is_some() {
                return Err(DelegationError::Store(format!(
                    "delegation ledger already has capability {token_id}"
                )));
            }
            journal_save_state(tx, token_id, state, now_ms)
        })
        .map_err(|e| DelegationError::Store(e.to_string()))?
}

fn journal_reserve(
    journal: &Journal,
    token_id: &str,
    budget: &DelegationBudget,
    usd: u64,
    tokens: u64,
    now_ms: u64,
) -> Result<(), DelegationError> {
    journal
        .delegation_transaction(|tx| {
            let mut state = match journal_load_state(tx, token_id)? {
                Some(state) => state,
                None => return Err(DelegationError::NotFound),
            };
            apply_reserve(&mut state, token_id, budget, usd, tokens)?;
            journal_save_state(tx, token_id, &state, now_ms)
        })
        .map_err(|e| DelegationError::Store(e.to_string()))?
}

#[allow(clippy::too_many_arguments)]
fn settle_journal(
    journal: &Journal,
    settlement_id: &str,
    token_id: &str,
    reserved_usd: u64,
    reserved_tokens: u64,
    actual_usd: u64,
    actual_tokens: u64,
) -> Result<(), DelegationError> {
    journal
        .delegation_transaction(|tx| {
            if !settlement_id.is_empty() {
                let applied: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM delegation_applied WHERE id = ?1",
                        [settlement_id],
                        |row| row.get(0),
                    )
                    .map_err(|e| DelegationError::Store(e.to_string()))?;
                if applied > 0 {
                    return Ok(());
                }
                tx.execute(
                    "INSERT INTO delegation_applied (id, applied_ms) VALUES (?1, ?2)",
                    rusqlite::params![settlement_id, crate::server::now_ms() as i64],
                )
                .map_err(|e| DelegationError::Store(e.to_string()))?;
            }
            let Some(mut state) = journal_load_state(tx, token_id)? else {
                return Ok(());
            };
            apply_settle(
                &mut state,
                reserved_usd,
                reserved_tokens,
                actual_usd,
                actual_tokens,
            );
            journal_save_state(tx, token_id, &state, crate::server::now_ms())
        })
        .map_err(|e| DelegationError::Store(e.to_string()))?
}

fn journal_complete(
    journal: &Journal,
    token_id: &str,
    caller_key_id: &str,
    now_ms: u64,
) -> Result<CompleteResult, DelegationError> {
    journal
        .delegation_transaction(|tx| {
            let mut state = journal_load_state(tx, token_id)?.ok_or(DelegationError::NotFound)?;
            if state.owner_key_id.as_deref() != Some(caller_key_id) {
                return Err(DelegationError::Forbidden);
            }
            if state.completed {
                return Err(DelegationError::Completed);
            }
            if state.reserved_usd > 0 || state.reserved_tokens > 0 {
                return Err(DelegationError::InUse);
            }
            state.completed = true;
            let hold = state.parent_hold.take();
            let cap = state.budget.usd_micros.unwrap_or(0);
            let out = (
                hold,
                state.spent_usd,
                state.spent_tokens,
                state.steps,
                cap.saturating_sub(state.spent_usd),
            );
            journal_save_state(tx, token_id, &state, now_ms)?;
            Ok(out)
        })
        .map_err(|e| DelegationError::Store(e.to_string()))?
}

// ---------------------------------------------------------------------------
// Redis

const REDIS_RESERVE: &str = r#"
local raw = redis.call("GET", KEYS[1])
if not raw then return {"notfound"} end
local state = cjson.decode(raw)
local function num(v) if v == nil then return -1 end return tonumber(v) end
if num(state.budget.usd_micros) ~= tonumber(ARGV[2])
  or num(state.budget.tokens) ~= tonumber(ARGV[3])
  or num(state.budget.steps) ~= tonumber(ARGV[4])
  or num(state.budget.seconds) ~= tonumber(ARGV[5]) then
  return {"mismatch"}
end
if state.completed then return {"completed"} end
local usd = tonumber(ARGV[6])
local tokens = tonumber(ARGV[7])
local now = tonumber(ARGV[8])
local ttl = tonumber(ARGV[9])
local exp = tonumber(state.expires_at_ms or 0)
if exp > 0 and exp > now then ttl = math.max(60, math.floor((exp - now) / 1000) + 60) end
local limit = state.budget.usd_micros
if limit ~= nil then
  local would = state.spent_usd + state.reserved_usd + usd
  if would > limit then return {"budget", "usd", tostring(limit), tostring(would)} end
end
limit = state.budget.tokens
if limit ~= nil then
  local would = state.spent_tokens + state.reserved_tokens + tokens
  if would > limit then return {"budget", "tokens", tostring(limit), tostring(would)} end
end
limit = state.budget.steps
if limit ~= nil then
  local would = state.steps + 1
  if would > limit then return {"budget", "steps", tostring(limit), tostring(would)} end
end
state.reserved_usd = state.reserved_usd + usd
state.reserved_tokens = state.reserved_tokens + tokens
state.steps = state.steps + 1
redis.call("SET", KEYS[1], cjson.encode(state), "EX", ttl)
return {"ok"}
"#;

const REDIS_SETTLE: &str = r#"
local raw = redis.call("GET", KEYS[1])
if not raw then return 0 end
if ARGV[7] == "1" then
  if not redis.call("SET", KEYS[2], "1", "NX", "EX", 604800) then return 0 end
end
local state = cjson.decode(raw)
state.reserved_usd = math.max(0, state.reserved_usd - tonumber(ARGV[1]))
state.reserved_tokens = math.max(0, state.reserved_tokens - tonumber(ARGV[2]))
state.spent_usd = state.spent_usd + tonumber(ARGV[3])
state.spent_tokens = state.spent_tokens + tonumber(ARGV[4])
local ttl = tonumber(ARGV[5])
local now = tonumber(ARGV[6])
local exp = tonumber(state.expires_at_ms or 0)
if exp > 0 and exp > now then ttl = math.max(60, math.floor((exp - now) / 1000) + 60) end
redis.call("SET", KEYS[1], cjson.encode(state), "EX", ttl)
return 1
"#;

const REDIS_COMPLETE: &str = r#"
local raw = redis.call("GET", KEYS[1])
if not raw then return {"notfound"} end
local state = cjson.decode(raw)
if state.owner_key_id ~= ARGV[2] then return {"forbidden"} end
if state.completed then return {"completed"} end
if (tonumber(state.reserved_usd) or 0) > 0 or (tonumber(state.reserved_tokens) or 0) > 0 then
  return {"inuse"}
end
state.completed = true
local hold = state.parent_hold
state.parent_hold = cjson.null
local cap = state.budget.usd_micros or 0
local spent = state.spent_usd or 0
local released = cap - spent
if released < 0 then released = 0 end
local ttl = tonumber(ARGV[1])
local now = tonumber(ARGV[3])
local exp = tonumber(state.expires_at_ms or 0)
if exp > 0 and exp > now then ttl = math.max(60, math.floor((exp - now) / 1000) + 60) end
redis.call("SET", KEYS[1], cjson.encode(state), "EX", ttl)
local hold_json
if hold == nil or hold == cjson.null then hold_json = "null" else hold_json = cjson.encode(hold) end
return {"ok", hold_json, tostring(spent), tostring(state.spent_tokens or 0), tostring(state.steps or 0), tostring(released)}
"#;

pub(crate) struct RedisDelegations {
    conn: ConnectionManager,
    prefix: String,
    journal: Arc<Journal>,
    reserve: Script,
    settle: Script,
    complete: Script,
}

impl RedisDelegations {
    async fn connect(url: &str, prefix: &str, journal: Arc<Journal>) -> Result<Self> {
        let client = redis::Client::open(url).context("bad Redis URL")?;
        let config = redis::aio::ConnectionManagerConfig::new()
            .set_number_of_retries(1)
            .set_connection_timeout(Some(std::time::Duration::from_secs(1)))
            .set_response_timeout(Some(std::time::Duration::from_secs(1)));
        let conn = ConnectionManager::new_with_config(client, config)
            .await
            .context("can't connect to Redis for the delegation ledger")?;
        Ok(RedisDelegations {
            conn,
            prefix: prefix.to_string(),
            journal,
            reserve: Script::new(REDIS_RESERVE),
            settle: Script::new(REDIS_SETTLE),
            complete: Script::new(REDIS_COMPLETE),
        })
    }

    fn key(&self, token_id: &str) -> String {
        format!("{{{}}}delegation|{token_id}", self.prefix)
    }

    async fn initialize(
        &self,
        token_id: &str,
        state: &TokenBudgetState,
        _now_ms: u64,
    ) -> Result<(), DelegationError> {
        let raw = serde_json::to_string(state)
            .map_err(|e| DelegationError::Store(format!("can't encode delegation ledger: {e}")))?;
        let mut conn = self.conn.clone();
        let set: Option<String> = redis::cmd("SET")
            .arg(self.key(token_id))
            .arg(raw)
            .arg("NX")
            .arg("EX")
            .arg(ledger_ttl_seconds(state.expires_at_ms, _now_ms))
            .query_async(&mut conn)
            .await
            .map_err(|e| {
                DelegationError::Store(format!("Redis delegation ledger write failed: {e}"))
            })?;
        if set.is_none() {
            return Err(DelegationError::Store(format!(
                "delegation ledger already has capability {token_id}"
            )));
        }
        Ok(())
    }

    async fn reserve(
        &self,
        token_id: &str,
        budget: &DelegationBudget,
        usd: u64,
        tokens: u64,
        now_ms: u64,
    ) -> Result<(), DelegationError> {
        let budget_json = serde_json::to_string(budget)
            .map_err(|e| DelegationError::Store(format!("can't encode delegation budget: {e}")))?;
        let mut invocation = self.reserve.prepare_invoke();
        invocation
            .key(self.key(token_id))
            .arg(&budget_json)
            .arg(
                budget
                    .usd_micros
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-1".into()),
            )
            .arg(
                budget
                    .tokens
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-1".into()),
            )
            .arg(
                budget
                    .steps
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-1".into()),
            )
            .arg(
                budget
                    .seconds
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-1".into()),
            )
            .arg(usd)
            .arg(tokens)
            .arg(now_ms)
            .arg(LEDGER_TTL_SECONDS);
        let mut conn = self.conn.clone();
        let reply: Vec<String> = invocation
            .invoke_async(&mut conn)
            .await
            .map_err(|e| DelegationError::Store(format!("Redis delegation reserve failed: {e}")))?;
        match reply.first().map(String::as_str) {
            Some("ok") => Ok(()),
            Some("mismatch") => Err(DelegationError::Store(
                "delegation ledger budget does not match the signed capability".into(),
            )),
            Some("completed") => Err(DelegationError::Completed),
            Some("notfound") => Err(DelegationError::NotFound),
            Some("budget") if reply.len() >= 4 => {
                let limit = reply[1].as_str();
                let limit_value = reply[2].parse().unwrap_or(0);
                let would_be = reply[3].parse().unwrap_or(0);
                let limit = match limit {
                    "usd" => "usd",
                    "tokens" => "tokens",
                    "steps" => "steps",
                    _ => "usd",
                };
                Err(DelegationError::Budget(Exceeded {
                    scope: format!("capability:{token_id}"),
                    rule: "delegation".into(),
                    limit,
                    limit_value,
                    would_be,
                }))
            }
            _ => Err(DelegationError::Store(
                "unexpected Redis delegation reply".into(),
            )),
        }
    }

    async fn settle(
        &self,
        token_id: &str,
        reserved_usd: u64,
        reserved_tokens: u64,
        actual_usd: u64,
        actual_tokens: u64,
        settlement_id: &str,
    ) -> Result<()> {
        let mut invocation = self.settle.prepare_invoke();
        invocation
            .key(self.key(token_id))
            .key(format!(
                "{{{}}}settled_delegation|{settlement_id}",
                self.prefix
            ))
            .arg(reserved_usd)
            .arg(reserved_tokens)
            .arg(actual_usd)
            .arg(actual_tokens)
            .arg(LEDGER_TTL_SECONDS)
            .arg(crate::server::now_ms())
            .arg(if settlement_id.is_empty() { "0" } else { "1" });
        let mut conn = self.conn.clone();
        let _: i64 = invocation
            .invoke_async(&mut conn)
            .await
            .context("Redis delegation settle failed")?;
        Ok(())
    }

    async fn complete(
        &self,
        token_id: &str,
        caller_key_id: &str,
        now_ms: u64,
    ) -> Result<CompleteResult, DelegationError> {
        let mut invocation = self.complete.prepare_invoke();
        invocation
            .key(self.key(token_id))
            .arg(LEDGER_TTL_SECONDS)
            .arg(caller_key_id)
            .arg(now_ms);
        let mut conn = self.conn.clone();
        let reply: Vec<String> = invocation.invoke_async(&mut conn).await.map_err(|e| {
            DelegationError::Store(format!("Redis delegation complete failed: {e}"))
        })?;
        match reply.first().map(String::as_str) {
            Some("notfound") => Err(DelegationError::NotFound),
            Some("forbidden") => Err(DelegationError::Forbidden),
            Some("inuse") => Err(DelegationError::InUse),
            Some("completed") => Err(DelegationError::Completed),
            Some("ok") if reply.len() >= 6 => {
                let hold: Option<Reservation> = serde_json::from_str(&reply[1]).map_err(|e| {
                    DelegationError::Store(format!("delegation parent hold is corrupt: {e}"))
                })?;
                Ok((
                    hold,
                    reply[2].parse().unwrap_or(0),
                    reply[3].parse().unwrap_or(0),
                    reply[4].parse().unwrap_or(0),
                    reply[5].parse().unwrap_or(0),
                ))
            }
            _ => Err(DelegationError::Store(
                "unexpected Redis delegation complete reply".into(),
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// PostgreSQL

const PG_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS jackline_delegation_ledger (
    prefix      TEXT    NOT NULL,
    id          TEXT    NOT NULL,
    state       TEXT    NOT NULL,
    updated_ms  BIGINT  NOT NULL,
    expires_ms  BIGINT  NOT NULL,
    PRIMARY KEY (prefix, id)
);
CREATE INDEX IF NOT EXISTS jackline_delegation_ledger_expires
    ON jackline_delegation_ledger (expires_ms);
CREATE TABLE IF NOT EXISTS jackline_delegation_settlements (
    prefix      TEXT    NOT NULL,
    id          TEXT    NOT NULL,
    expires_ms  BIGINT  NOT NULL,
    PRIMARY KEY (prefix, id)
);
CREATE INDEX IF NOT EXISTS jackline_delegation_settlements_expires
    ON jackline_delegation_settlements (expires_ms);
";

pub(crate) struct PostgresDelegations {
    pool: Pool,
    prefix: String,
    journal: Arc<Journal>,
}

fn millis(value: u64) -> i64 {
    value.min(i64::MAX as u64) as i64
}

impl PostgresDelegations {
    async fn connect(url: &str, prefix: &str, journal: Arc<Journal>) -> Result<Self> {
        let pg_config: PgConfig = url.parse().context("bad Postgres URL")?;
        let tls = MakeRustlsConnect::with_webpki_roots();
        let manager = Manager::from_config(
            pg_config,
            tls,
            ManagerConfig {
                recycling_method: RecyclingMethod::Fast,
            },
        );
        let pool = Pool::builder(manager)
            .max_size(8)
            .build()
            .map_err(|e| anyhow::anyhow!("can't build the Postgres delegation pool: {e}"))?;
        let client = pool
            .get()
            .await
            .context("can't connect to Postgres for the delegation ledger")?;
        client
            .query_one(
                "SELECT pg_advisory_lock(hashtextextended('jackline_delegation_schema', 0))",
                &[],
            )
            .await
            .context("can't lock the Postgres delegation schema")?;
        let created = client.batch_execute(PG_SCHEMA).await;
        let _ = client
            .query_one(
                "SELECT pg_advisory_unlock(hashtextextended('jackline_delegation_schema', 0))",
                &[],
            )
            .await;
        created.context("can't create the Postgres delegation table")?;
        drop(client);
        Ok(PostgresDelegations {
            pool,
            prefix: prefix.to_string(),
            journal,
        })
    }

    async fn lock(&self, tx: &tokio_postgres::Transaction<'_>) -> Result<()> {
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&self.prefix],
        )
        .await?;
        Ok(())
    }

    async fn cleanup(&self, tx: &tokio_postgres::Transaction<'_>, now_ms: u64) -> Result<()> {
        tx.execute(
            "DELETE FROM jackline_delegation_ledger WHERE prefix = $1 AND expires_ms < $2",
            &[&self.prefix, &millis(now_ms)],
        )
        .await?;
        tx.execute(
            "DELETE FROM jackline_delegation_settlements WHERE prefix = $1 AND expires_ms < $2",
            &[&self.prefix, &millis(now_ms)],
        )
        .await?;
        Ok(())
    }

    async fn load(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        token_id: &str,
    ) -> Result<Option<TokenBudgetState>, DelegationError> {
        let row = tx
            .query_opt(
                "SELECT state FROM jackline_delegation_ledger WHERE prefix = $1 AND id = $2",
                &[&self.prefix, &token_id],
            )
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        match row {
            Some(row) => {
                let text: String = row.get(0);
                serde_json::from_str(&text).map(Some).map_err(|e| {
                    DelegationError::Store(format!("delegation ledger row is corrupt: {e}"))
                })
            }
            None => Ok(None),
        }
    }

    async fn save(
        &self,
        tx: &tokio_postgres::Transaction<'_>,
        token_id: &str,
        state: &TokenBudgetState,
        now_ms: u64,
    ) -> Result<(), DelegationError> {
        let raw = serde_json::to_string(state)
            .map_err(|e| DelegationError::Store(format!("can't encode delegation ledger: {e}")))?;
        let expires_ms = if state.expires_at_ms > now_ms {
            state.expires_at_ms.saturating_add(60_000)
        } else {
            now_ms.saturating_add(LEDGER_TTL_MS)
        };
        tx.execute(
            "INSERT INTO jackline_delegation_ledger (prefix, id, state, updated_ms, expires_ms)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (prefix, id) DO UPDATE SET
                state = EXCLUDED.state, updated_ms = EXCLUDED.updated_ms,
                expires_ms = EXCLUDED.expires_ms",
            &[
                &self.prefix,
                &token_id,
                &raw,
                &millis(now_ms),
                &millis(expires_ms),
            ],
        )
        .await
        .map_err(|e| DelegationError::Store(e.to_string()))?;
        Ok(())
    }

    async fn initialize(
        &self,
        token_id: &str,
        state: &TokenBudgetState,
        now_ms: u64,
    ) -> Result<(), DelegationError> {
        let mut client = self.pool.get().await.map_err(|e| {
            DelegationError::Store(format!("Postgres delegation pool unavailable: {e}"))
        })?;
        let tx = client
            .transaction()
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        self.lock(&tx)
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        self.cleanup(&tx, now_ms)
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        if self.load(&tx, token_id).await?.is_some() {
            return Err(DelegationError::Store(format!(
                "delegation ledger already has capability {token_id}"
            )));
        }
        self.save(&tx, token_id, state, now_ms).await?;
        tx.commit()
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        Ok(())
    }

    async fn reserve(
        &self,
        token_id: &str,
        budget: &DelegationBudget,
        usd: u64,
        tokens: u64,
        now_ms: u64,
    ) -> Result<(), DelegationError> {
        let mut client = self.pool.get().await.map_err(|e| {
            DelegationError::Store(format!("Postgres delegation pool unavailable: {e}"))
        })?;
        let tx = client
            .transaction()
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        self.lock(&tx)
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        self.cleanup(&tx, now_ms)
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        let mut state = match self.load(&tx, token_id).await? {
            Some(state) => state,
            None => return Err(DelegationError::NotFound),
        };
        apply_reserve(&mut state, token_id, budget, usd, tokens)?;
        self.save(&tx, token_id, &state, now_ms).await?;
        tx.commit()
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn settle(
        &self,
        token_id: &str,
        reserved_usd: u64,
        reserved_tokens: u64,
        actual_usd: u64,
        actual_tokens: u64,
        settlement_id: &str,
    ) -> Result<()> {
        let mut client = self
            .pool
            .get()
            .await
            .context("Postgres delegation pool unavailable")?;
        let tx = client.transaction().await?;
        self.lock(&tx).await?;
        if !settlement_id.is_empty() {
            let expires = millis(crate::server::now_ms().saturating_add(7 * 86_400_000));
            let inserted = tx
                .query_opt(
                    "INSERT INTO jackline_delegation_settlements (prefix, id, expires_ms)
                     VALUES ($1, $2, $3)
                     ON CONFLICT (prefix, id) DO NOTHING
                     RETURNING id",
                    &[&self.prefix, &settlement_id, &expires],
                )
                .await?;
            if inserted.is_none() {
                tx.commit().await?;
                return Ok(());
            }
        }
        if let Some(mut state) = self
            .load(&tx, token_id)
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?
        {
            apply_settle(
                &mut state,
                reserved_usd,
                reserved_tokens,
                actual_usd,
                actual_tokens,
            );
            self.save(&tx, token_id, &state, crate::server::now_ms())
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn complete(
        &self,
        token_id: &str,
        caller_key_id: &str,
        now_ms: u64,
    ) -> Result<CompleteResult, DelegationError> {
        let mut client = self.pool.get().await.map_err(|e| {
            DelegationError::Store(format!("Postgres delegation pool unavailable: {e}"))
        })?;
        let tx = client
            .transaction()
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        self.lock(&tx)
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        let mut state = self
            .load(&tx, token_id)
            .await?
            .ok_or(DelegationError::NotFound)?;
        if state.owner_key_id.as_deref() != Some(caller_key_id) {
            return Err(DelegationError::Forbidden);
        }
        if state.completed {
            return Err(DelegationError::Completed);
        }
        if state.reserved_usd > 0 || state.reserved_tokens > 0 {
            return Err(DelegationError::InUse);
        }
        state.completed = true;
        let hold = state.parent_hold.take();
        let cap = state.budget.usd_micros.unwrap_or(0);
        let out = (
            hold,
            state.spent_usd,
            state.spent_tokens,
            state.steps,
            cap.saturating_sub(state.spent_usd),
        );
        self.save(&tx, token_id, &state, now_ms).await?;
        tx.commit()
            .await
            .map_err(|e| DelegationError::Store(e.to_string()))?;
        Ok(out)
    }
}

use rusqlite::OptionalExtension;

#[cfg(test)]
mod tests {
    use super::*;

    fn token(id: &str, budget: DelegationBudget) -> DelegationToken {
        DelegationToken {
            version: 1,
            id: id.into(),
            scope: "agents/test".into(),
            run: None,
            issuer: "a".into(),
            subject: "b".into(),
            parent_run: None,
            span_id: "s".into(),
            labels: Vec::new(),
            budget: Some(budget),
            issued_at_ms: 0,
            expires_at_ms: u64::MAX / 2,
        }
    }

    #[tokio::test]
    async fn ledger_round_trip_for_configured_store() {
        let budget = DelegationBudget {
            usd_micros: Some(1000),
            tokens: Some(100),
            steps: Some(2),
            seconds: None,
        };
        let id = format!("cap-{}-{}", std::process::id(), crate::server::now_ms());
        let journal = Arc::new(
            Journal::open(&std::env::temp_dir().join(format!("jlgw-del-{id}.db"))).unwrap(),
        );
        let ledger = Arc::new(DelegationLedger::new(journal));
        let now = crate::server::now_ms();
        ledger
            .initialize(&id, &budget, None, "key-test", now + 60_000, now)
            .await
            .unwrap();
        let tok = token(&id, budget.clone());
        let res = ledger.reserve(&tok, 400, 40, now).await.unwrap().unwrap();
        res.settle(300, Some(30));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let res2 = ledger.reserve(&tok, 900, 10, now).await;
        assert!(matches!(res2, Err(DelegationError::Budget(_))));
        let (_, spent_usd, spent_tokens, steps, released) =
            ledger.complete(&id, "key-test", now).await.unwrap();
        assert_eq!(
            (spent_usd, spent_tokens, steps, released),
            (300, 30, 1, 700)
        );
        assert!(matches!(
            ledger.complete(&id, "key-test", now).await,
            Err(DelegationError::Completed)
        ));
    }

    #[tokio::test]
    async fn delegation_settlement_outbox_is_idempotent_and_drains() {
        let dir = std::env::temp_dir().join(format!(
            "jlgw-del-outbox-{}-{}",
            std::process::id(),
            crate::server::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let journal = Arc::new(Journal::open(&dir.join("j.db")).unwrap());
        let ledger = Arc::new(DelegationLedger::new(journal.clone()));
        let now = crate::server::now_ms();
        let budget = DelegationBudget {
            usd_micros: Some(1000),
            tokens: Some(100),
            steps: Some(2),
            seconds: None,
        };
        ledger
            .initialize("cap-out", &budget, None, "key-test", now + 60_000, now)
            .await
            .unwrap();
        let tok = token("cap-out", budget.clone());
        let res = ledger.reserve(&tok, 400, 40, now).await.unwrap().unwrap();
        let settlement_id = res.id.clone();
        assert!(!settlement_id.is_empty());
        // Same settlement id applied twice charges once.
        ledger.settle(&settlement_id, "cap-out", 400, 40, 300, 30);
        ledger.settle(&settlement_id, "cap-out", 400, 40, 300, 30);
        let second = ledger.reserve(&tok, 650, 60, now).await.unwrap().unwrap();
        assert!(!second.settled);
        ledger.settle(&second.id, "cap-out", 650, 60, 650, 60);
        // Pending outbox rows are drained and marked done.
        ledger
            .initialize("cap-retry", &budget, None, "key-test", now + 60_000, now)
            .await
            .unwrap();
        let tok2 = token("cap-retry", budget.clone());
        ledger.reserve(&tok2, 200, 20, now).await.unwrap().unwrap();
        journal
            .outbox_add("retry-1", "cap-retry", 200, 20, 150, 15, now)
            .unwrap();
        assert_eq!(journal.outbox_pending(now, 10).unwrap().len(), 1);
        assert_eq!(ledger.drain_outbox(&journal).await, 1);
        assert!(journal.outbox_pending(now, 10).unwrap().is_empty());
        // Applying the same settlement id directly again is idempotent.
        let _ = settle_journal(&journal, "retry-1", "cap-retry", 200, 20, 150, 15);
        let state = journal
            .delegation_transaction(|tx| {
                let st = journal_load_state(tx, "cap-retry")?.ok_or(DelegationError::NotFound)?;
                Ok::<_, DelegationError>((st.spent_usd, st.reserved_usd))
            })
            .unwrap()
            .unwrap();
        assert_eq!(state, (150, 0));
    }

    #[tokio::test]
    async fn redis_ledger_shares_state_when_configured() {
        let Ok(url) = std::env::var("JACKLINE_TEST_REDIS_URL") else {
            return;
        };
        let prefix = format!(
            "jltest-redis-del-{}-{}",
            std::process::id(),
            crate::server::now_ms()
        );
        let dir = std::env::temp_dir().join(format!("jlgw-del-ledger-redis-{prefix}"));
        std::fs::create_dir_all(&dir).unwrap();
        let journal = Arc::new(Journal::open(&dir.join("j.db")).unwrap());
        let a = Arc::new(DelegationLedger::Redis(Arc::new(
            RedisDelegations::connect(&url, &prefix, journal.clone())
                .await
                .unwrap(),
        )));
        let b = Arc::new(DelegationLedger::Redis(Arc::new(
            RedisDelegations::connect(&url, &prefix, journal)
                .await
                .unwrap(),
        )));
        let budget = DelegationBudget {
            usd_micros: Some(1000),
            tokens: None,
            steps: Some(2),
            seconds: None,
        };
        let id = format!("r-{}", crate::server::now_ms());
        let now = crate::server::now_ms();
        a.initialize(&id, &budget, None, "key-test", now + 60_000, now)
            .await
            .unwrap();
        let tok = token(&id, budget);
        assert!(b.reserve(&tok, 400, 0, now).await.unwrap().is_some());
        assert!(matches!(
            b.reserve(&tok, 700, 0, now).await,
            Err(DelegationError::Budget(_))
        ));
        let (_, spent, _, steps, _) = b.complete(&id, "key-test", now).await.unwrap();
        assert_eq!((spent, steps), (0, 1));
        assert!(matches!(
            a.reserve(&tok, 1, 0, now).await,
            Err(DelegationError::Completed)
        ));
    }

    #[tokio::test]
    async fn postgres_ledger_shares_state_when_configured() {
        let Ok(url) = std::env::var("JACKLINE_TEST_POSTGRES_URL") else {
            return;
        };
        let prefix = format!(
            "jltest-pg-del-{}-{}",
            std::process::id(),
            crate::server::now_ms()
        );
        let dir = std::env::temp_dir().join(format!("jlgw-del-ledger-pg-{prefix}"));
        std::fs::create_dir_all(&dir).unwrap();
        let journal = Arc::new(Journal::open(&dir.join("j.db")).unwrap());
        let a = Arc::new(DelegationLedger::Postgres(Arc::new(
            PostgresDelegations::connect(&url, &prefix, journal.clone())
                .await
                .unwrap(),
        )));
        let b = Arc::new(DelegationLedger::Postgres(Arc::new(
            PostgresDelegations::connect(&url, &prefix, journal)
                .await
                .unwrap(),
        )));
        let budget = DelegationBudget {
            usd_micros: Some(1000),
            tokens: None,
            steps: Some(2),
            seconds: None,
        };
        let id = format!("p-{}", crate::server::now_ms());
        let now = crate::server::now_ms();
        a.initialize(&id, &budget, None, "key-test", now + 60_000, now)
            .await
            .unwrap();
        let tok = token(&id, budget);
        assert!(b.reserve(&tok, 400, 0, now).await.unwrap().is_some());
        assert!(matches!(
            b.reserve(&tok, 700, 0, now).await,
            Err(DelegationError::Budget(_))
        ));
        let (_, spent, _, steps, _) = b.complete(&id, "key-test", now).await.unwrap();
        assert_eq!((spent, steps), (0, 1));
        assert!(matches!(
            a.reserve(&tok, 1, 0, now).await,
            Err(DelegationError::Completed)
        ));
    }
}
