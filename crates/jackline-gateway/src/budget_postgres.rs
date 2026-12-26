//! Budget counters in PostgreSQL, shared by several gateways.
//!
//! Each reservation is one serialisable transaction guarded by a
//! transaction-scoped advisory lock per `key_prefix`, so checking every limit
//! on a call's path and reserving on every scope happen atomically across all
//! gateways. Counters are rows in `jackline_budget_counters`, run start times
//! in `jackline_budget_runs`, and shared labels/endorsements/sent calls in
//! `jackline_budget_run_sets`. Daily counters expire after three days and
//! per-minute counters after two minutes; run sets after seven days.

use std::collections::HashMap;

use anyhow::{Context, Result};
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use tokio_postgres::Config as PgConfig;
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::budget::{
    Budgets, Exceeded, Remaining, Reservation, RunSets, Window, DAY_MS, MINUTE_MS,
};
use crate::config::BudgetRule;
use crate::scope::Scope;

const DAY_TTL_MS: u64 = 3 * DAY_MS;
const MINUTE_TTL_MS: u64 = 2 * MINUTE_MS;
const RUN_SET_TTL_MS: u64 = 7 * DAY_MS;
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS jackline_budget_counters (
    prefix      TEXT    NOT NULL,
    scope       TEXT    NOT NULL,
    bucket      TEXT    NOT NULL,
    spent       BIGINT  NOT NULL DEFAULT 0,
    reserved    BIGINT  NOT NULL DEFAULT 0,
    calls       BIGINT  NOT NULL DEFAULT 0,
    expires_ms  BIGINT,
    PRIMARY KEY (prefix, scope, bucket)
);
CREATE INDEX IF NOT EXISTS jackline_budget_counters_expires
    ON jackline_budget_counters (expires_ms);
CREATE TABLE IF NOT EXISTS jackline_budget_runs (
    prefix      TEXT    NOT NULL,
    run         TEXT    NOT NULL,
    started_ms  BIGINT  NOT NULL,
    expires_ms  BIGINT  NOT NULL,
    PRIMARY KEY (prefix, run)
);
CREATE INDEX IF NOT EXISTS jackline_budget_runs_expires
    ON jackline_budget_runs (expires_ms);
CREATE TABLE IF NOT EXISTS jackline_budget_run_sets (
    prefix      TEXT    NOT NULL,
    run         TEXT    NOT NULL,
    kind        TEXT    NOT NULL,
    value       TEXT    NOT NULL,
    expires_ms  BIGINT  NOT NULL,
    PRIMARY KEY (prefix, run, kind, value)
);
CREATE INDEX IF NOT EXISTS jackline_budget_run_sets_expires
    ON jackline_budget_run_sets (expires_ms);
CREATE TABLE IF NOT EXISTS jackline_budget_settlements (
    prefix      TEXT    NOT NULL,
    id          TEXT    NOT NULL,
    expires_ms  BIGINT  NOT NULL,
    PRIMARY KEY (prefix, id)
);
CREATE INDEX IF NOT EXISTS jackline_budget_settlements_expires
    ON jackline_budget_settlements (expires_ms);
";

pub struct PostgresBudgets {
    rules: Budgets,
    pool: Pool,
    prefix: String,
}

fn window_name(window: Window) -> String {
    match window {
        Window::Life => "life".to_string(),
        Window::Day(d) => format!("d{d}"),
        Window::Minute(m) => format!("m{m}"),
    }
}

fn expires_for(window: Window, now_ms: u64) -> Option<i64> {
    let expires = match window {
        Window::Life => return None,
        Window::Day(_) => now_ms.saturating_add(DAY_TTL_MS),
        Window::Minute(_) => now_ms.saturating_add(MINUTE_TTL_MS),
    };
    Some(expires.min(i64::MAX as u64) as i64)
}

fn millis(value: u64) -> i64 {
    value.min(i64::MAX as u64) as i64
}

impl PostgresBudgets {
    pub async fn connect(rules: Vec<BudgetRule>, url: &str, prefix: &str) -> Result<Self> {
        let pg_config: PgConfig = url.parse().context("bad Postgres URL")?;
        // Verified TLS for remote Postgres (sslmode=require/verify-full);
        // sslmode=disable keeps local/trusted-network connections plaintext.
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
            .map_err(|e| anyhow::anyhow!("can't build the Postgres budget pool: {e}"))?;
        let client = pool.get().await.context("can't connect to Postgres")?;
        // Serialize first-time schema creation, so two gateways starting at
        // once don't race CREATE TABLE IF NOT EXISTS in PostgreSQL.
        client
            .query_one(
                "SELECT pg_advisory_lock(hashtextextended('jackline_budget_schema', 0))",
                &[],
            )
            .await
            .context("can't lock the Postgres budget schema")?;
        // Only run DDL when the schema is missing or being upgraded. Running
        // `CREATE INDEX IF NOT EXISTS` on every connect takes table locks that
        // can deadlock with concurrent reservation transactions.
        let has_tables: bool = client
            .query_one(
                "SELECT to_regclass('jackline_budget_settlements') IS NOT NULL",
                &[],
            )
            .await
            .context("can't inspect the Postgres budget schema")?
            .get(0);
        let created = if has_tables {
            Ok(())
        } else {
            client.batch_execute(SCHEMA).await
        };
        let _ = client
            .query_one(
                "SELECT pg_advisory_unlock(hashtextextended('jackline_budget_schema', 0))",
                &[],
            )
            .await;
        created.context("can't create the Postgres budget tables")?;
        drop(client);
        Ok(PostgresBudgets {
            rules: Budgets::new(rules),
            pool,
            prefix: prefix.to_string(),
        })
    }

    pub(crate) fn rules(&self) -> &Budgets {
        &self.rules
    }

    async fn lock(&self, tx: &tokio_postgres::Transaction<'_>) -> Result<()> {
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[&self.prefix],
        )
        .await?;
        Ok(())
    }

    pub async fn reserve(
        &self,
        scope: &Scope,
        amount_micros: u64,
        now_ms: u64,
        force: bool,
    ) -> Result<(Reservation, Option<Exceeded>)> {
        let amount_i64 = i64::try_from(amount_micros)
            .map_err(|_| anyhow::anyhow!("reservation amount is too large"))?;
        let checks = self.rules.checks(scope, now_ms);
        let mut index: HashMap<(String, Window), usize> = HashMap::new();
        let mut keys: Vec<((String, Window), bool, bool)> = Vec::new();
        let mut check_args: Vec<(usize, &crate::budget::Check<'_>)> = Vec::new();
        for c in &checks {
            let i = *index.entry(c.key.clone()).or_insert_with(|| {
                keys.push((c.key.clone(), false, false));
                keys.len() - 1
            });
            if c.money {
                keys[i].1 = true;
            } else {
                keys[i].2 = true;
            }
            check_args.push((i, c));
        }
        let mut client = self
            .pool
            .get()
            .await
            .context("Postgres budget pool unavailable")?;
        let tx = client.transaction().await?;
        self.lock(&tx).await?;
        tx.execute(
            "DELETE FROM jackline_budget_counters
             WHERE prefix = $1 AND expires_ms IS NOT NULL AND expires_ms < $2",
            &[&self.prefix, &millis(now_ms)],
        )
        .await?;
        tx.execute(
            "DELETE FROM jackline_budget_runs WHERE prefix = $1 AND expires_ms < $2",
            &[&self.prefix, &millis(now_ms)],
        )
        .await?;
        tx.execute(
            "DELETE FROM jackline_budget_run_sets WHERE prefix = $1 AND expires_ms < $2",
            &[&self.prefix, &millis(now_ms)],
        )
        .await?;
        tx.execute(
            "DELETE FROM jackline_budget_settlements WHERE prefix = $1 AND expires_ms < $2",
            &[&self.prefix, &millis(now_ms)],
        )
        .await?;
        let mut counters: Vec<(u64, u64, u64)> = Vec::with_capacity(keys.len());
        for ((scope_key, window), _, _) in &keys {
            let w = window_name(*window);
            let row = tx
                .query_opt(
                    "SELECT spent, reserved, calls FROM jackline_budget_counters
                     WHERE prefix = $1 AND scope = $2 AND bucket = $3",
                    &[&self.prefix, scope_key, &w],
                )
                .await?;
            let (spent, reserved, calls) = match row {
                Some(r) => (
                    r.get::<_, i64>(0).max(0) as u64,
                    r.get::<_, i64>(1).max(0) as u64,
                    r.get::<_, i64>(2).max(0) as u64,
                ),
                None => (0, 0, 0),
            };
            counters.push((spent, reserved, calls));
        }
        let mut exceeded = None;
        for (ki, c) in &check_args {
            let (spent, reserved, calls) = counters[*ki];
            let would_be = if c.money {
                spent.saturating_add(reserved).saturating_add(amount_micros)
            } else {
                calls.saturating_add(1)
            };
            if would_be > c.limit_value {
                exceeded = Some(c.exceeded(would_be));
                break;
            }
        }
        if exceeded.is_some() && !force {
            tx.rollback().await?;
            return Ok((Reservation::default(), exceeded));
        }
        let mut money = Vec::new();
        for ((scope_key, window), has_money, has_calls) in &keys {
            if *has_money {
                money.push((scope_key.clone(), *window));
            }
            let reserved_inc = if *has_money { amount_i64 } else { 0 };
            let calls_inc = if *has_calls { 1i64 } else { 0 };
            let expires = expires_for(*window, now_ms);
            let w = window_name(*window);
            tx.execute(
                "INSERT INTO jackline_budget_counters
                    (prefix, scope, bucket, spent, reserved, calls, expires_ms)
                 VALUES ($1, $2, $3, 0, $4, $5, $6)
                 ON CONFLICT (prefix, scope, bucket) DO UPDATE SET
                    reserved = jackline_budget_counters.reserved + EXCLUDED.reserved,
                    calls = jackline_budget_counters.calls + EXCLUDED.calls",
                &[
                    &self.prefix,
                    scope_key,
                    &w,
                    &reserved_inc,
                    &calls_inc,
                    &expires,
                ],
            )
            .await?;
        }
        tx.commit().await?;
        Ok((
            Reservation {
                id: crate::budget::new_reservation_id(now_ms),
                money,
                amount_micros,
            },
            exceeded,
        ))
    }

    pub async fn settle(&self, reservation: &Reservation, actual_micros: u64) -> Result<()> {
        settle_with(&self.pool, &self.prefix, reservation, actual_micros).await
    }

    pub fn settle_in_background(&self, reservation: &Reservation, actual_micros: u64) {
        if reservation.money.is_empty() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::error!("no runtime to settle a Postgres reservation on");
            return;
        };
        let pool = self.pool.clone();
        let prefix = self.prefix.clone();
        let reservation = reservation.clone();
        handle.spawn(async move {
            let mut last = None;
            for attempt in 0..3u64 {
                match settle_with(&pool, &prefix, &reservation, actual_micros).await {
                    Ok(()) => {
                        last = None;
                        break;
                    }
                    Err(e) => {
                        last = Some(e);
                        tokio::time::sleep(std::time::Duration::from_millis(100 * (attempt + 1)))
                            .await;
                    }
                }
            }
            if let Some(e) = last {
                tracing::error!(error = %e, "Postgres budget settlement failed");
            }
        });
    }

    pub async fn remaining(&self, scope: &Scope, now_ms: u64) -> Result<Remaining> {
        let checks = self.rules.checks(scope, now_ms);
        let mut keys: Vec<(String, Window)> = Vec::new();
        for c in &checks {
            if !keys.contains(&c.key) {
                keys.push(c.key.clone());
            }
        }
        if keys.is_empty() {
            return Ok(Remaining::default());
        }
        let client = self
            .pool
            .get()
            .await
            .context("Postgres budget pool unavailable")?;
        let mut values: HashMap<(String, Window), (u64, u64)> = HashMap::new();
        for (scope_key, window) in &keys {
            let w = window_name(*window);
            let row = client
                .query_opt(
                    "SELECT spent, reserved, calls FROM jackline_budget_counters
                     WHERE prefix = $1 AND scope = $2 AND bucket = $3",
                    &[&self.prefix, scope_key, &w],
                )
                .await
                .context("Postgres budget read failed")?;
            let (spent, reserved, calls) = match row {
                Some(r) => (
                    r.get::<_, i64>(0).max(0) as u64,
                    r.get::<_, i64>(1).max(0) as u64,
                    r.get::<_, i64>(2).max(0) as u64,
                ),
                None => (0, 0, 0),
            };
            values.insert(
                (scope_key.clone(), *window),
                (spent.saturating_add(reserved), calls),
            );
        }
        Ok(Remaining::from_checks(&checks, |k| {
            values.get(k).copied().unwrap_or_default()
        }))
    }

    pub async fn run_sets(&self, run: &str) -> Result<RunSets> {
        let now = crate::server::now_ms();
        let client = self
            .pool
            .get()
            .await
            .context("Postgres budget pool unavailable")?;
        let rows = client
            .query(
                "SELECT kind, value FROM jackline_budget_run_sets
                 WHERE prefix = $1 AND run = $2 AND expires_ms > $3",
                &[&self.prefix, &run, &millis(now)],
            )
            .await
            .context("Postgres run sets read failed")?;
        let mut sets = RunSets::default();
        for row in rows {
            let kind: String = row.get(0);
            let value: String = row.get(1);
            match kind.as_str() {
                "labels" => {
                    if let Some((source, label)) = value.split_once('\t') {
                        sets.labels.push((source.to_string(), label.to_string()));
                    }
                }
                "endorsed" => {
                    sets.endorsed.insert(value);
                }
                "seen" => {
                    sets.seen.insert(value);
                }
                _ => {}
            }
        }
        Ok(sets)
    }

    pub async fn add_to_run(&self, run: &str, what: &str, members: &[String]) -> Result<()> {
        add_to_run_with(&self.pool, &self.prefix, run, what, members).await
    }

    pub fn add_to_run_in_background(&self, run: &str, what: &str, members: Vec<String>) {
        if members.is_empty() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let pool = self.pool.clone();
        let prefix = self.prefix.clone();
        let run = run.to_string();
        let what = what.to_string();
        handle.spawn(async move {
            if let Err(e) = add_to_run_with(&pool, &prefix, &run, &what, &members).await {
                tracing::error!(error = %e, "Postgres run labels write failed");
            }
        });
    }

    pub async fn run_started(&self, run: &str, now_ms: u64, longest_seconds: u64) -> Result<u64> {
        let expires = now_ms.saturating_add(longest_seconds.saturating_mul(2000).max(3_600_000));
        let mut client = self
            .pool
            .get()
            .await
            .context("Postgres budget pool unavailable")?;
        let tx = client.transaction().await?;
        self.lock(&tx).await?;
        tx.execute(
            "DELETE FROM jackline_budget_runs
             WHERE prefix = $1 AND run = $2 AND expires_ms < $3",
            &[&self.prefix, &run, &millis(now_ms)],
        )
        .await?;
        tx.execute(
            "INSERT INTO jackline_budget_runs (prefix, run, started_ms, expires_ms)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (prefix, run) DO NOTHING",
            &[&self.prefix, &run, &millis(now_ms), &millis(expires)],
        )
        .await?;
        let started: i64 = tx
            .query_one(
                "SELECT started_ms FROM jackline_budget_runs
                 WHERE prefix = $1 AND run = $2",
                &[&self.prefix, &run],
            )
            .await?
            .get(0);
        tx.commit().await?;
        Ok(started.max(0) as u64)
    }

    pub async fn run_start(&self, run: &str) -> Result<Option<u64>> {
        let now = crate::server::now_ms();
        let client = self
            .pool
            .get()
            .await
            .context("Postgres budget pool unavailable")?;
        let row = client
            .query_opt(
                "SELECT started_ms FROM jackline_budget_runs
                 WHERE prefix = $1 AND run = $2 AND expires_ms >= $3",
                &[&self.prefix, &run, &millis(now)],
            )
            .await
            .context("Postgres run start read failed")?;
        Ok(row.map(|r| r.get::<_, i64>(0).max(0) as u64))
    }

    pub fn reservation_for(
        &self,
        scope: &Scope,
        started_ms: u64,
        amount: u64,
        id: String,
    ) -> Reservation {
        self.rules.reservation_for(scope, started_ms, amount, id)
    }

    pub async fn lifetime(&self, scope: &str) -> Result<(u64, u64)> {
        self.counter_totals(scope, "life").await
    }

    pub async fn today(&self, scope: &str, now_ms: u64) -> Result<(u64, u64)> {
        let window = window_name(Window::Day(now_ms / DAY_MS));
        self.counter_totals(scope, &window).await
    }

    async fn counter_totals(&self, scope: &str, window: &str) -> Result<(u64, u64)> {
        let client = self
            .pool
            .get()
            .await
            .context("Postgres budget pool unavailable")?;
        let row = client
            .query_opt(
                "SELECT spent, reserved FROM jackline_budget_counters
                 WHERE prefix = $1 AND scope = $2 AND bucket = $3",
                &[&self.prefix, &scope, &window],
            )
            .await?;
        Ok(match row {
            Some(r) => (
                r.get::<_, i64>(0).max(0) as u64,
                r.get::<_, i64>(1).max(0) as u64,
            ),
            None => (0, 0),
        })
    }
}

async fn settle_with(
    pool: &Pool,
    prefix: &str,
    reservation: &Reservation,
    actual_micros: u64,
) -> Result<()> {
    if reservation.money.is_empty() {
        return Ok(());
    }
    let reserved = i64::try_from(reservation.amount_micros)
        .map_err(|_| anyhow::anyhow!("reservation amount is too large"))?;
    let actual =
        i64::try_from(actual_micros).map_err(|_| anyhow::anyhow!("actual cost is too large"))?;
    let mut client = pool
        .get()
        .await
        .context("Postgres budget pool unavailable")?;
    let tx = client.transaction().await?;
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
        &[&prefix],
    )
    .await?;
    if !reservation.id.is_empty() {
        let expires = millis(crate::server::now_ms().saturating_add(7 * 86_400_000));
        let inserted = tx
            .query_opt(
                "INSERT INTO jackline_budget_settlements (prefix, id, expires_ms)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (prefix, id) DO NOTHING
                 RETURNING id",
                &[&prefix, &reservation.id, &expires],
            )
            .await?;
        if inserted.is_none() {
            tx.commit().await?;
            return Ok(());
        }
    }
    for (scope, window) in &reservation.money {
        let w = window_name(*window);
        tx.execute(
            "UPDATE jackline_budget_counters
             SET reserved = GREATEST(reserved - $4, 0), spent = spent + $5
             WHERE prefix = $1 AND scope = $2 AND bucket = $3",
            &[&prefix, scope, &w, &reserved, &actual],
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn add_to_run_with(
    pool: &Pool,
    prefix: &str,
    run: &str,
    what: &str,
    members: &[String],
) -> Result<()> {
    if members.is_empty() {
        return Ok(());
    }
    let now = crate::server::now_ms();
    let expires = millis(now.saturating_add(RUN_SET_TTL_MS));
    let mut client = pool
        .get()
        .await
        .context("Postgres budget pool unavailable")?;
    let tx = client.transaction().await?;
    // Serialize run-set writes with reservations/settlements for this prefix,
    // and insert in a stable order so concurrent multi-row writes can't deadlock.
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
        &[&prefix],
    )
    .await?;
    let mut unique: Vec<&String> = members.iter().collect();
    unique.sort();
    unique.dedup();
    for member in unique {
        tx.execute(
            "INSERT INTO jackline_budget_run_sets (prefix, run, kind, value, expires_ms)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (prefix, run, kind, value) DO UPDATE SET
                expires_ms = EXCLUDED.expires_ms",
            &[&prefix, &run, &what, member, &expires],
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::Pattern;
    use std::sync::Arc;

    fn postgres_url() -> Option<String> {
        std::env::var("JACKLINE_TEST_POSTGRES_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
    }

    fn rules() -> Vec<BudgetRule> {
        vec![
            BudgetRule {
                pattern: Pattern::parse("p").unwrap(),
                usd_micros: Some(10_000),
                usd_micros_per_day: None,
                steps: None,
                calls_per_minute: None,
                seconds: None,
            },
            BudgetRule {
                pattern: Pattern::parse("p/s:*").unwrap(),
                usd_micros: None,
                usd_micros_per_day: Some(5_000),
                steps: None,
                calls_per_minute: Some(1_000),
                seconds: None,
            },
        ]
    }

    const NOW: u64 = 1_800_000_000_000;

    fn prefix() -> String {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        format!(
            "jltestpg-{}-{}-{n}",
            std::process::id(),
            crate::server::now_ms()
        )
    }

    #[tokio::test]
    async fn two_gateways_never_settle_above_a_shared_limit() {
        let Some(url) = postgres_url() else { return };
        let prefix = prefix();
        let a = Arc::new(
            PostgresBudgets::connect(rules(), &url, &prefix)
                .await
                .unwrap(),
        );
        let b = Arc::new(
            PostgresBudgets::connect(rules(), &url, &prefix)
                .await
                .unwrap(),
        );
        let mut tasks = Vec::new();
        for i in 0..16 {
            let node = if i % 2 == 0 { a.clone() } else { b.clone() };
            tasks.push(tokio::spawn(async move {
                let scope = Scope::parse(&format!("p/s:{}", i % 4)).unwrap();
                let mut ok = 0u64;
                for _ in 0..50 {
                    let (r, e) = node.reserve(&scope, 100, NOW, false).await.unwrap();
                    if e.is_none() {
                        node.settle(&r, 100).await.unwrap();
                        ok += 1;
                    }
                }
                ok
            }));
        }
        let mut ok = 0;
        for t in tasks {
            ok += t.await.unwrap();
        }
        assert_eq!(
            ok, 100,
            "the platform's $0.01 fits exactly 100 calls of $0.0001"
        );
        assert_eq!(a.lifetime("p").await.unwrap(), (10_000, 0));
    }

    #[tokio::test]
    async fn a_refused_call_reserves_nothing_and_shadow_reserves_anyway() {
        let Some(url) = postgres_url() else { return };
        let r = PostgresBudgets::connect(rules(), &url, &prefix())
            .await
            .unwrap();
        let s = Scope::parse("p/s:1").unwrap();
        let (_, e) = r.reserve(&s, 6_000, NOW, false).await.unwrap();
        let e = e.unwrap();
        assert_eq!(
            (e.scope.as_str(), e.limit, e.would_be),
            ("p/s:1", "usd_per_day", 6_000)
        );
        assert_eq!(r.today("p/s:1", NOW).await.unwrap(), (0, 0));
        let (res, e) = r.reserve(&s, 6_000, NOW, true).await.unwrap();
        assert!(e.is_some());
        assert_eq!(r.today("p/s:1", NOW).await.unwrap(), (0, 6_000));
        r.settle(&res, 1_000).await.unwrap();
        assert_eq!(r.today("p/s:1", NOW).await.unwrap(), (1_000, 0));
    }

    #[tokio::test]
    async fn settling_a_crashed_reservation_rebuilds_its_money_keys() {
        let Some(url) = postgres_url() else { return };
        let r = PostgresBudgets::connect(rules(), &url, &prefix())
            .await
            .unwrap();
        let scope = Scope::parse("p/s:1").unwrap();
        let (_, e) = r.reserve(&scope, 500, NOW, true).await.unwrap();
        assert!(e.is_none());
        assert_eq!(r.today("p/s:1", NOW).await.unwrap(), (0, 500));
        let rebuilt = r.reservation_for(&scope, NOW, 500, "r1".into());
        r.settle(&rebuilt, 500).await.unwrap();
        assert_eq!(r.lifetime("p").await.unwrap(), (500, 0));
        assert_eq!(r.today("p/s:1", NOW).await.unwrap(), (500, 0));
    }

    #[tokio::test]
    async fn settling_the_same_reservation_twice_charges_once() {
        let Some(url) = postgres_url() else { return };
        let r = PostgresBudgets::connect(rules(), &url, &prefix())
            .await
            .unwrap();
        let scope = Scope::parse("p/s:1").unwrap();
        let (res, e) = r.reserve(&scope, 500, NOW, true).await.unwrap();
        assert!(e.is_none() && !res.id.is_empty());
        r.settle(&res, 300).await.unwrap();
        r.settle(&res, 300).await.unwrap();
        assert_eq!(r.lifetime("p").await.unwrap(), (300, 0));
        let rebuilt = r.reservation_for(&scope, NOW, 500, res.id.clone());
        r.settle(&rebuilt, 500).await.unwrap();
        assert_eq!(r.lifetime("p").await.unwrap(), (300, 0));
    }

    #[tokio::test]
    async fn run_sets_and_run_clocks_are_shared() {
        let Some(url) = postgres_url() else { return };
        let prefix = prefix();
        let a = PostgresBudgets::connect(rules(), &url, &prefix)
            .await
            .unwrap();
        let b = PostgresBudgets::connect(rules(), &url, &prefix)
            .await
            .unwrap();
        let start = a.run_started("shared-run", NOW, 1).await.unwrap();
        assert_eq!(start, NOW);
        assert_eq!(b.run_started("shared-run", NOW + 50, 1).await.unwrap(), NOW);
        a.add_to_run("shared-run", "labels", &["docs\tuntrusted".to_string()])
            .await
            .unwrap();
        a.add_to_run("shared-run", "endorsed", &["call_1".to_string()])
            .await
            .unwrap();
        a.add_to_run("shared-run", "seen", &["call_2".to_string()])
            .await
            .unwrap();
        // Concurrent overlapping run-set writes complete without deadlocking.
        let a_labels = ["docs\tuntrusted".to_string(), "mail\tsecret".to_string()];
        let b_labels = ["mail\tsecret".to_string(), "web\tuntrusted".to_string()];
        let (r1, r2) = tokio::join!(
            a.add_to_run("shared-run", "labels", &a_labels),
            b.add_to_run("shared-run", "labels", &b_labels)
        );
        r1.unwrap();
        r2.unwrap();
        let sets = b.run_sets("shared-run").await.unwrap();
        assert_eq!(sets.labels.len(), 3);
        assert!(sets.labels.contains(&("docs".into(), "untrusted".into())));
        assert!(sets.labels.contains(&("mail".into(), "secret".into())));
        assert!(sets.labels.contains(&("web".into(), "untrusted".into())));
        assert!(sets.endorsed.contains("call_1"));
        assert!(sets.seen.contains("call_2"));
    }
}
