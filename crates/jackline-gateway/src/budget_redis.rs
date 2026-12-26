//! Budget counters in Redis, shared by several gateways.
//!
//! Each reservation is one Lua script, so checking every limit on the path
//! and reserving on every scope happen atomically across all gateways.
//! Settling is a second script. Counters are hashes with the fields `spent`,
//! `reserved` (micro-dollars) and `calls`, one per scope and window:
//! `{prefix}<scope>|life`, `|d<day>` (kept for three days) and `|m<minute>`
//! (kept for two minutes).
//!
//! Every key carries the same Redis Cluster hash tag (`{prefix}`), so a
//! script's keys are always in one slot.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result};
use redis::aio::ConnectionManager;
use redis::Script;

use crate::budget::{Budgets, Exceeded, Reservation, RunSets, Window};
use crate::config::BudgetRule;
use crate::scope::Scope;

const RESERVE: &str = r#"
local amount = tonumber(ARGV[1])
local force = ARGV[2] == "1"
local nchecks = tonumber(ARGV[3])
local exceeded, would = 0, 0
for i = 0, nchecks - 1 do
  local k = tonumber(ARGV[4 + i * 3])
  local kind = ARGV[5 + i * 3]
  local limit = tonumber(ARGV[6 + i * 3])
  local v
  if kind == "m" then
    local h = redis.call("HMGET", KEYS[k], "spent", "reserved")
    v = (tonumber(h[1]) or 0) + (tonumber(h[2]) or 0) + amount
  else
    v = (tonumber(redis.call("HGET", KEYS[k], "calls")) or 0) + 1
  end
  if v > limit then
    exceeded, would = i + 1, v
    break
  end
end
if exceeded > 0 and not force then
  return {exceeded, would}
end
local base = 3 + nchecks * 3
for k = 1, #KEYS do
  local money = ARGV[base + 1 + (k - 1) * 3]
  local calls = ARGV[base + 2 + (k - 1) * 3]
  local ttl = tonumber(ARGV[base + 3 + (k - 1) * 3])
  if money == "1" then redis.call("HINCRBY", KEYS[k], "reserved", amount) end
  if calls == "1" then redis.call("HINCRBY", KEYS[k], "calls", 1) end
  if ttl > 0 then redis.call("EXPIRE", KEYS[k], ttl) end
end
return {exceeded, would}
"#;

const SETTLE: &str = r#"
local reserved = tonumber(ARGV[1])
local actual = tonumber(ARGV[2])
if ARGV[3] == "1" then
  if not redis.call("SET", KEYS[1], "1", "NX", "EX", 604800) then
    return 0
  end
end
for k = 2, #KEYS do
  local current = tonumber(redis.call("HGET", KEYS[k], "reserved")) or 0
  local take = math.min(current, reserved)
  if take > 0 then redis.call("HINCRBY", KEYS[k], "reserved", -take) end
  if actual > 0 then redis.call("HINCRBY", KEYS[k], "spent", actual) end
end
return 1
"#;

const DAY_TTL_SECONDS: u64 = 3 * 86_400;
/// How long a run's labels, endorsements and sent calls are kept in Redis.
const RUN_SET_TTL_SECONDS: u64 = 7 * 86_400;

const MINUTE_TTL_SECONDS: u64 = 120;

pub struct RedisBudgets {
    /// The rules and the check list; its own counters are unused.
    rules: Budgets,
    conn: ConnectionManager,
    prefix: String,
    reserve: Arc<Script>,
    settle: Arc<Script>,
}

impl RedisBudgets {
    pub async fn connect(rules: Vec<BudgetRule>, url: &str, prefix: &str) -> Result<Self> {
        let client = redis::Client::open(url).context("bad Redis URL")?;
        // Fail fast when Redis is down, so `on_error` decides within a
        // second or two instead of the request hanging.
        let config = redis::aio::ConnectionManagerConfig::new()
            .set_number_of_retries(1)
            .set_connection_timeout(Some(std::time::Duration::from_secs(1)))
            .set_response_timeout(Some(std::time::Duration::from_secs(1)));
        let conn = ConnectionManager::new_with_config(client, config)
            .await
            .context("can't connect to Redis")?;
        Ok(RedisBudgets {
            rules: Budgets::new(rules),
            conn,
            prefix: prefix.to_string(),
            reserve: Arc::new(Script::new(RESERVE)),
            settle: Arc::new(Script::new(SETTLE)),
        })
    }

    fn key(&self, scope: &str, window: Window) -> String {
        let w = match window {
            Window::Life => "life".to_string(),
            Window::Day(d) => format!("d{d}"),
            Window::Minute(m) => format!("m{m}"),
        };
        format!("{{{}}}{scope}|{w}", self.prefix)
    }

    pub async fn reserve(
        &self,
        scope: &Scope,
        amount_micros: u64,
        now_ms: u64,
        force: bool,
    ) -> Result<(Reservation, Option<Exceeded>)> {
        let checks = self.rules.checks(scope, now_ms);
        // One entry per counter: (money, calls, ttl).
        let mut index: HashMap<(String, Window), usize> = HashMap::new();
        let mut keys: Vec<((String, Window), bool, bool)> = Vec::new();
        let mut check_args: Vec<(usize, &str, u64)> = Vec::new();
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
            check_args.push((i + 1, if c.money { "m" } else { "c" }, c.limit_value));
        }
        let mut invocation = self.reserve.prepare_invoke();
        for ((scope, window), _, _) in &keys {
            invocation.key(self.key(scope, *window));
        }
        invocation
            .arg(amount_micros)
            .arg(if force { "1" } else { "0" })
            .arg(check_args.len());
        for (k, kind, limit) in &check_args {
            invocation.arg(*k).arg(*kind).arg(*limit);
        }
        for ((_, window), money, calls) in &keys {
            let ttl = match window {
                Window::Life => 0,
                Window::Day(_) => DAY_TTL_SECONDS,
                Window::Minute(_) => MINUTE_TTL_SECONDS,
            };
            invocation
                .arg(if *money { "1" } else { "0" })
                .arg(if *calls { "1" } else { "0" })
                .arg(ttl);
        }
        let mut conn = self.conn.clone();
        let (hit, would_be): (usize, u64) = invocation
            .invoke_async(&mut conn)
            .await
            .context("Redis budget reservation failed")?;
        let exceeded = (hit > 0).then(|| checks[hit - 1].exceeded(would_be));
        if exceeded.is_some() && !force {
            return Ok((Reservation::default(), exceeded));
        }
        let money = keys
            .iter()
            .filter(|(_, money, _)| *money)
            .map(|(k, _, _)| k.clone())
            .collect();
        Ok((
            Reservation {
                id: crate::budget::new_reservation_id(now_ms),
                money,
                amount_micros,
            },
            exceeded,
        ))
    }

    async fn settle_once(&self, reservation: &Reservation, actual_micros: u64) -> Result<i64> {
        let mut invocation = self.settle.prepare_invoke();
        invocation.key(self.settled_key(&reservation.id));
        for (scope, window) in &reservation.money {
            invocation.key(self.key(scope, *window));
        }
        invocation
            .arg(reservation.amount_micros)
            .arg(actual_micros)
            .arg(if reservation.id.is_empty() { "0" } else { "1" });
        let mut conn = self.conn.clone();
        let applied: i64 = invocation
            .invoke_async(&mut conn)
            .await
            .context("Redis budget settlement failed")?;
        Ok(applied)
    }

    pub async fn settle(&self, reservation: &Reservation, actual_micros: u64) -> Result<()> {
        if reservation.money.is_empty() {
            return Ok(());
        }
        let _ = self.settle_once(reservation, actual_micros).await?;
        Ok(())
    }

    fn settled_key(&self, id: &str) -> String {
        format!("{{{}}}settled|{id}", self.prefix)
    }

    /// Settle without waiting (from a `Drop`). Needs a Tokio runtime; the
    /// gateway always has one.
    pub fn settle_in_background(&self, reservation: &Reservation, actual_micros: u64) {
        if reservation.money.is_empty() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::error!("no runtime to settle a Redis reservation on");
            return;
        };
        let job = SettleJob {
            marker: self.settled_key(&reservation.id),
            idempotent: !reservation.id.is_empty(),
            keys: reservation
                .money
                .iter()
                .map(|(s, w)| self.key(s, *w))
                .collect(),
            reserved: reservation.amount_micros,
            actual: actual_micros,
            conn: self.conn.clone(),
            script: self.settle.clone(),
        };
        handle.spawn(async move {
            let mut last = None;
            for attempt in 0..3u64 {
                match job.run().await {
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
                tracing::error!(error = %e, "Redis budget settlement failed");
            }
        });
    }

    /// The rules these counters enforce.
    pub fn rules(&self) -> &Budgets {
        &self.rules
    }

    fn run_key(&self, run: &str, what: &str) -> String {
        format!("{{{}}}run|{run}|{what}", self.prefix)
    }

    /// A run's labels (`source\tlabel`), endorsed results and the tool calls
    /// gateways sent, as every gateway sharing this Redis recorded them.
    pub async fn run_sets(&self, run: &str) -> Result<RunSets> {
        let mut conn = self.conn.clone();
        let (labels, endorsed, seen): (Vec<String>, Vec<String>, Vec<String>) = redis::pipe()
            .cmd("SMEMBERS")
            .arg(self.run_key(run, "labels"))
            .cmd("SMEMBERS")
            .arg(self.run_key(run, "endorsed"))
            .cmd("SMEMBERS")
            .arg(self.run_key(run, "seen"))
            .query_async(&mut conn)
            .await
            .context("Redis run labels read failed")?;
        Ok(RunSets {
            labels: labels
                .into_iter()
                .filter_map(|l| {
                    l.split_once('\t')
                        .map(|(s, l)| (s.to_string(), l.to_string()))
                })
                .collect(),
            endorsed: endorsed.into_iter().collect(),
            seen: seen.into_iter().collect(),
        })
    }

    /// Add members to one of a run's sets, keeping it for a week.
    pub async fn add_to_run(&self, run: &str, what: &str, members: &[String]) -> Result<()> {
        if members.is_empty() {
            return Ok(());
        }
        let key = self.run_key(run, what);
        let mut conn = self.conn.clone();
        let _: () = redis::pipe()
            .cmd("SADD")
            .arg(&key)
            .arg(members)
            .ignore()
            .cmd("EXPIRE")
            .arg(&key)
            .arg(RUN_SET_TTL_SECONDS)
            .ignore()
            .query_async(&mut conn)
            .await
            .context("Redis run labels write failed")?;
        Ok(())
    }

    /// `add_to_run` in the background, for a call that's finishing.
    pub fn add_to_run_in_background(&self, run: &str, what: &str, members: Vec<String>) {
        if members.is_empty() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (key, mut conn) = (self.run_key(run, what), self.conn.clone());
        handle.spawn(async move {
            let r: redis::RedisResult<()> = redis::pipe()
                .cmd("SADD")
                .arg(&key)
                .arg(&members)
                .ignore()
                .cmd("EXPIRE")
                .arg(&key)
                .arg(RUN_SET_TTL_SECONDS)
                .ignore()
                .query_async(&mut conn)
                .await;
            if let Err(e) = r {
                tracing::error!(error = %e, "Redis run labels write failed");
            }
        });
    }

    /// When `run` made its first call, shared by every gateway: the first to
    /// ask sets it. Kept a little longer than the longest `seconds` limit.
    pub async fn run_started(&self, run: &str, now_ms: u64, longest_seconds: u64) -> Result<u64> {
        let key = format!("{{{}}}run|{run}", self.prefix);
        let mut conn = self.conn.clone();
        let (_, start): (Option<String>, u64) = redis::pipe()
            .cmd("SET")
            .arg(&key)
            .arg(now_ms)
            .arg("NX")
            .arg("EX")
            .arg(longest_seconds.saturating_mul(2).max(3600))
            .cmd("GET")
            .arg(&key)
            .query_async(&mut conn)
            .await
            .context("Redis run start failed")?;
        Ok(start)
    }

    /// When `run` made its first call, if any gateway has seen one.
    pub async fn run_start(&self, run: &str) -> Result<Option<u64>> {
        let mut conn = self.conn.clone();
        let start: Option<u64> = redis::cmd("GET")
            .arg(format!("{{{}}}run|{run}", self.prefix))
            .query_async(&mut conn)
            .await
            .context("Redis run start failed")?;
        Ok(start)
    }

    /// What `scope`'s path has left now, reservations counted as spent (see
    /// `Budgets::remaining`). One pipelined read; not atomic with other
    /// gateways' reservations, which is fine for a meter.
    pub async fn remaining(&self, scope: &Scope, now_ms: u64) -> Result<crate::budget::Remaining> {
        let checks = self.rules.checks(scope, now_ms);
        let mut keys: Vec<(String, Window)> = Vec::new();
        for c in &checks {
            if !keys.contains(&c.key) {
                keys.push(c.key.clone());
            }
        }
        if keys.is_empty() {
            return Ok(crate::budget::Remaining::default());
        }
        let mut pipe = redis::pipe();
        for (s, w) in &keys {
            pipe.cmd("HMGET")
                .arg(self.key(s, *w))
                .arg("spent")
                .arg("reserved")
                .arg("calls");
        }
        let mut conn = self.conn.clone();
        let rows: Vec<(Option<i64>, Option<i64>, Option<i64>)> = pipe
            .query_async(&mut conn)
            .await
            .context("Redis budget read failed")?;
        let values: HashMap<&(String, Window), (u64, u64)> = keys
            .iter()
            .zip(rows)
            .map(|(k, (spent, reserved, calls))| {
                let n = |v: Option<i64>| v.unwrap_or(0).max(0) as u64;
                (k, (n(spent) + n(reserved), n(calls)))
            })
            .collect();
        Ok(crate::budget::Remaining::from_checks(&checks, |k| {
            values.get(k).copied().unwrap_or_default()
        }))
    }

    /// The reservation a call made, rebuilt from its scope and start time (to
    /// settle calls a crashed gateway left open).
    pub fn reservation_for(
        &self,
        scope: &Scope,
        started_ms: u64,
        amount: u64,
        id: String,
    ) -> Reservation {
        let mut money: Vec<(String, Window)> = Vec::new();
        for c in self.rules.checks(scope, started_ms) {
            if c.money && !money.contains(&c.key) {
                money.push(c.key.clone());
            }
        }
        Reservation {
            id,
            money,
            amount_micros: amount,
        }
    }

    /// Spent and reserved money on a scope over its lifetime (for tests).
    pub async fn lifetime(&self, scope: &str) -> Result<(u64, u64)> {
        let mut conn = self.conn.clone();
        let key = self.key(scope, Window::Life);
        let (spent, reserved): (Option<i64>, Option<i64>) = redis::cmd("HMGET")
            .arg(&key)
            .arg("spent")
            .arg("reserved")
            .query_async(&mut conn)
            .await?;
        Ok((spent.unwrap_or(0) as u64, reserved.unwrap_or(0) as u64))
    }

    /// Spent and reserved money on a scope today (for tests).
    pub async fn today(&self, scope: &str, now_ms: u64) -> Result<(u64, u64)> {
        let mut conn = self.conn.clone();
        let key = self.key(scope, Window::Day(now_ms / crate::budget::DAY_MS));
        let (spent, reserved): (Option<i64>, Option<i64>) = redis::cmd("HMGET")
            .arg(&key)
            .arg("spent")
            .arg("reserved")
            .query_async(&mut conn)
            .await?;
        Ok((spent.unwrap_or(0) as u64, reserved.unwrap_or(0) as u64))
    }
}

struct SettleJob {
    marker: String,
    idempotent: bool,
    keys: Vec<String>,
    reserved: u64,
    actual: u64,
    conn: ConnectionManager,
    script: Arc<Script>,
}

impl SettleJob {
    async fn run(&self) -> Result<()> {
        let mut invocation = self.script.prepare_invoke();
        invocation.key(&self.marker);
        for k in &self.keys {
            invocation.key(k);
        }
        invocation
            .arg(self.reserved)
            .arg(self.actual)
            .arg(if self.idempotent { "1" } else { "0" });
        let mut conn = self.conn.clone();
        let _: i64 = invocation.invoke_async(&mut conn).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::Pattern;

    /// Set JACKLINE_TEST_REDIS_URL (like redis://127.0.0.1:6379) to run these.
    fn redis_url() -> Option<String> {
        std::env::var("JACKLINE_TEST_REDIS_URL").ok()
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
            "jltest-{}-{}-{n}",
            std::process::id(),
            crate::server::now_ms()
        )
    }

    #[tokio::test]
    async fn settling_the_same_reservation_twice_charges_once() {
        let Some(url) = redis_url() else { return };
        let r = RedisBudgets::connect(rules(), &url, &prefix())
            .await
            .unwrap();
        let scope = Scope::parse("p/s:1").unwrap();
        let (res, e) = r.reserve(&scope, 500, NOW, true).await.unwrap();
        assert!(e.is_none() && !res.id.is_empty());
        r.settle(&res, 300).await.unwrap();
        r.settle(&res, 300).await.unwrap();
        assert_eq!(r.lifetime("p").await.unwrap(), (300, 0));
        // A rebuilt reservation keeps the same id, as crash recovery does.
        let rebuilt = r.reservation_for(&scope, NOW, 500, res.id.clone());
        r.settle(&rebuilt, 500).await.unwrap();
        assert_eq!(r.lifetime("p").await.unwrap(), (300, 0));
    }

    #[tokio::test]
    async fn two_gateways_never_settle_above_a_shared_limit() {
        let Some(url) = redis_url() else { return };
        let prefix = prefix();
        let a = Arc::new(RedisBudgets::connect(rules(), &url, &prefix).await.unwrap());
        let b = Arc::new(RedisBudgets::connect(rules(), &url, &prefix).await.unwrap());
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
        let mut conn = a.conn.clone();
        let (spent, reserved): (i64, i64) = redis::cmd("HMGET")
            .arg(a.key("p", Window::Life))
            .arg("spent")
            .arg("reserved")
            .query_async(&mut conn)
            .await
            .unwrap();
        assert_eq!((spent, reserved), (10_000, 0));
    }

    #[tokio::test]
    async fn a_refused_call_reserves_nothing_and_shadow_reserves_anyway() {
        let Some(url) = redis_url() else { return };
        let r = RedisBudgets::connect(rules(), &url, &prefix())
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
}
