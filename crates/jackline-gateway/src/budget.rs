//! Budgets on nested scopes (W2).
//!
//! A call is charged to every scope on its path. Before it runs, its
//! worst-case cost is reserved on every scope whose rules limit money, all or
//! nothing; when it finishes, the real cost replaces the reservation.
//!
//! Windows: `usd` and `steps` count over the scope's lifetime, `usd_per_day`
//! over the current UTC day, `calls_per_minute` over the current minute.
//! Counters live in memory and are rebuilt from the journal at startup, or in
//! Redis, shared by every gateway that uses it (`budget_redis`).

use std::collections::HashMap;
use std::sync::Mutex;

use crate::config::BudgetRule;
use crate::scope::Scope;

pub(crate) const DAY_MS: u64 = 86_400_000;
pub(crate) const MINUTE_MS: u64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Window {
    Life,
    Day(u64),
    Minute(u64),
}

#[derive(Debug, Default, Clone, Copy)]
struct Counter {
    spent_micros: u64,
    reserved_micros: u64,
    calls: u64,
}

/// Why a call doesn't fit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exceeded {
    /// The concrete scope whose limit was hit, like `platform/org:12/store:345`.
    pub scope: String,
    /// The rule's pattern, like `platform/org:*/store:*`.
    pub rule: String,
    /// `usd`, `usd_per_day`, `steps` or `calls_per_minute`.
    pub limit: &'static str,
    pub limit_value: u64,
    /// What the scope would reach with this call.
    pub would_be: u64,
}

impl Exceeded {
    /// Rate limits get HTTP 429; money and step limits get 402.
    pub fn is_rate(&self) -> bool {
        self.limit == "calls_per_minute"
    }

    pub fn describe(&self) -> String {
        let fmt = |v: u64| match self.limit {
            "usd" | "usd_per_day" => format!("${:.6}", v as f64 / 1e6),
            _ => v.to_string(),
        };
        format!(
            "budget exceeded for scope {}: {} limit is {} (rule {}), and this call would bring it to {}",
            self.scope,
            self.limit,
            fmt(self.limit_value),
            self.rule,
            fmt(self.would_be)
        )
    }
}

/// What a scope path has left: the tightest money and step limits on it, with
/// the scope each belongs to. `None` where no limit of that kind applies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Remaining {
    /// Micro-dollars left, over every `usd` and `usd_per_day` limit.
    pub usd_micros: Option<(u64, String)>,
    /// Calls left, over every `steps` limit.
    pub steps: Option<(u64, String)>,
}

impl Remaining {
    /// Fold the current counters of `checks` into the tightest limits.
    /// `read` gives a counter's (spent + reserved micro-dollars, calls).
    pub(crate) fn from_checks(
        checks: &[Check<'_>],
        mut read: impl FnMut(&(String, Window)) -> (u64, u64),
    ) -> Self {
        let mut out = Remaining::default();
        for c in checks {
            let (money, calls) = read(&c.key);
            let (slot, left) = match c.limit {
                "usd" | "usd_per_day" => (&mut out.usd_micros, c.limit_value.saturating_sub(money)),
                "steps" => (&mut out.steps, c.limit_value.saturating_sub(calls)),
                _ => continue,
            };
            if slot.as_ref().is_none_or(|(cur, _)| left < *cur) {
                *slot = Some((left, c.key.0.clone()));
            }
        }
        out
    }
}

/// A reservation to settle later: the counters it touched.
#[derive(Debug, Clone, Default)]
pub struct Reservation {
    pub(crate) money: Vec<(String, Window)>,
    pub amount_micros: u64,
}

#[derive(Debug)]
pub struct Budgets {
    rules: Vec<BudgetRule>,
    counters: Mutex<HashMap<(String, Window), Counter>>,
}

pub(crate) struct Check<'a> {
    pub key: (String, Window),
    pub rule: &'a BudgetRule,
    pub limit: &'static str,
    pub limit_value: u64,
    pub money: bool,
}

impl Check<'_> {
    pub fn exceeded(&self, would_be: u64) -> Exceeded {
        Exceeded {
            scope: self.key.0.clone(),
            rule: self.rule.pattern.as_str().to_string(),
            limit: self.limit,
            limit_value: self.limit_value,
            would_be,
        }
    }
}

impl Budgets {
    pub fn new(rules: Vec<BudgetRule>) -> Self {
        Budgets {
            rules,
            counters: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn checks(&self, scope: &Scope, now_ms: u64) -> Vec<Check<'_>> {
        let day = Window::Day(now_ms / DAY_MS);
        let minute = Window::Minute(now_ms / MINUTE_MS);
        let mut out = Vec::new();
        for (n, prefix) in scope.prefixes() {
            for rule in self
                .rules
                .iter()
                .filter(|r| r.pattern.matches_prefix(scope, n))
            {
                let mut add = |window, limit, value: Option<u64>, money| {
                    if let Some(v) = value {
                        out.push(Check {
                            key: (prefix.clone(), window),
                            rule,
                            limit,
                            limit_value: v,
                            money,
                        });
                    }
                };
                add(Window::Life, "usd", rule.usd_micros, true);
                add(day, "usd_per_day", rule.usd_micros_per_day, true);
                add(Window::Life, "steps", rule.steps, false);
                add(minute, "calls_per_minute", rule.calls_per_minute, false);
            }
        }
        out
    }

    /// Reserve `amount_micros` for one call on `scope`. All or nothing: if any
    /// limit would be exceeded, nothing is reserved and the first limit hit is
    /// returned. With `force`, the reservation is made anyway (shadow mode)
    /// and the limit that would have refused it is still returned.
    pub fn reserve(
        &self,
        scope: &Scope,
        amount_micros: u64,
        now_ms: u64,
        force: bool,
    ) -> (Reservation, Option<Exceeded>) {
        let checks = self.checks(scope, now_ms);
        let mut counters = self.counters.lock().expect("budget lock");
        prune(&mut counters, now_ms);
        let mut exceeded = None;
        for c in &checks {
            let cur = counters.get(&c.key).copied().unwrap_or_default();
            let would_be = if c.money {
                cur.spent_micros + cur.reserved_micros + amount_micros
            } else {
                cur.calls + 1
            };
            if would_be > c.limit_value {
                exceeded = Some(c.exceeded(would_be));
                break;
            }
        }
        if exceeded.is_some() && !force {
            return (Reservation::default(), exceeded);
        }
        let mut money = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for c in &checks {
            if !seen.insert((c.key.clone(), c.money)) {
                continue;
            }
            let counter = counters.entry(c.key.clone()).or_default();
            if c.money {
                counter.reserved_micros += amount_micros;
                money.push(c.key.clone());
            } else {
                counter.calls += 1;
            }
        }
        (
            Reservation {
                money,
                amount_micros,
            },
            exceeded,
        )
    }

    /// Replace a reservation with the real cost.
    pub fn settle(&self, reservation: &Reservation, actual_micros: u64) {
        let mut counters = self.counters.lock().expect("budget lock");
        for key in &reservation.money {
            if let Some(c) = counters.get_mut(key) {
                c.reserved_micros = c.reserved_micros.saturating_sub(reservation.amount_micros);
                c.spent_micros += actual_micros;
            }
        }
    }

    /// Count a call recorded in the journal (at startup).
    pub fn replay(&self, scope: &Scope, started_ms: u64, cost_micros: u64, now_ms: u64) {
        let checks = self.checks(scope, started_ms);
        let mut counters = self.counters.lock().expect("budget lock");
        let mut seen = std::collections::HashSet::new();
        for c in &checks {
            let current = match c.key.1 {
                Window::Life => true,
                Window::Day(d) => d == now_ms / DAY_MS,
                Window::Minute(m) => m == now_ms / MINUTE_MS,
            };
            if !current || !seen.insert((c.key.clone(), c.money)) {
                continue;
            }
            let counter = counters.entry(c.key.clone()).or_default();
            if c.money {
                counter.spent_micros += cost_micros;
            } else {
                counter.calls += 1;
            }
        }
    }

    /// What `scope`'s path has left now, reservations counted as spent.
    pub fn remaining(&self, scope: &Scope, now_ms: u64) -> Remaining {
        let checks = self.checks(scope, now_ms);
        let counters = self.counters.lock().expect("budget lock");
        Remaining::from_checks(&checks, |key| {
            let c = counters.get(key).copied().unwrap_or_default();
            (c.spent_micros + c.reserved_micros, c.calls)
        })
    }

    /// Money spent and reserved on a concrete scope today (for tests and metrics).
    pub fn today(&self, scope: &str, now_ms: u64) -> (u64, u64) {
        let counters = self.counters.lock().expect("budget lock");
        counters
            .get(&(scope.to_string(), Window::Day(now_ms / DAY_MS)))
            .map(|c| (c.spent_micros, c.reserved_micros))
            .unwrap_or_default()
    }
}

/// Where budget counters live.
pub enum BudgetStore {
    /// In this process; rebuilt from the journal at startup.
    Memory(Budgets),
    /// In Redis, shared by every gateway that uses it.
    Redis(crate::budget_redis::RedisBudgets),
}

impl BudgetStore {
    /// Reserve on every scope of the path, all or nothing (see `Budgets::reserve`).
    pub async fn reserve(
        &self,
        scope: &Scope,
        amount_micros: u64,
        now_ms: u64,
        force: bool,
    ) -> anyhow::Result<(Reservation, Option<Exceeded>)> {
        match self {
            BudgetStore::Memory(b) => Ok(b.reserve(scope, amount_micros, now_ms, force)),
            BudgetStore::Redis(r) => r.reserve(scope, amount_micros, now_ms, force).await,
        }
    }

    /// Replace a reservation with the real cost. With Redis this runs in the
    /// background, so it can be called while a response is being dropped.
    pub fn settle(&self, reservation: &Reservation, actual_micros: u64) {
        match self {
            BudgetStore::Memory(b) => b.settle(reservation, actual_micros),
            BudgetStore::Redis(r) => r.settle_in_background(reservation, actual_micros),
        }
    }

    /// What `scope`'s path has left now (see `Budgets::remaining`).
    pub async fn remaining(&self, scope: &Scope, now_ms: u64) -> anyhow::Result<Remaining> {
        match self {
            BudgetStore::Memory(b) => Ok(b.remaining(scope, now_ms)),
            BudgetStore::Redis(r) => r.remaining(scope, now_ms).await,
        }
    }

    pub fn memory(&self) -> Option<&Budgets> {
        match self {
            BudgetStore::Memory(b) => Some(b),
            BudgetStore::Redis(_) => None,
        }
    }
}

/// Drop counters for past days and minutes.
fn prune(counters: &mut HashMap<(String, Window), Counter>, now_ms: u64) {
    let (day, minute) = (now_ms / DAY_MS, now_ms / MINUTE_MS);
    counters.retain(|(_, w), c| match *w {
        Window::Life => true,
        Window::Day(d) => d >= day || c.reserved_micros > 0,
        Window::Minute(m) => m >= minute,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::Pattern;

    fn rule(p: &str) -> BudgetRule {
        BudgetRule {
            pattern: Pattern::parse(p).unwrap(),
            usd_micros: None,
            usd_micros_per_day: None,
            steps: None,
            calls_per_minute: None,
        }
    }

    fn budgets() -> Budgets {
        Budgets::new(vec![
            BudgetRule {
                usd_micros_per_day: Some(1_000),
                ..rule("platform")
            },
            BudgetRule {
                usd_micros_per_day: Some(300),
                calls_per_minute: Some(3),
                ..rule("platform/store:*")
            },
            BudgetRule {
                steps: Some(2),
                ..rule("platform/store:*/conv:*")
            },
        ])
    }

    const NOW: u64 = 1_800_000_000_000;

    #[test]
    fn a_call_is_charged_to_every_scope_on_its_path() {
        let b = budgets();
        let s = Scope::parse("platform/store:1/conv:a").unwrap();
        let (r, e) = b.reserve(&s, 100, NOW, false);
        assert!(e.is_none());
        assert_eq!(b.today("platform", NOW), (0, 100));
        assert_eq!(b.today("platform/store:1", NOW), (0, 100));
        b.settle(&r, 40);
        assert_eq!(b.today("platform", NOW), (40, 0));
        assert_eq!(b.today("platform/store:1", NOW), (40, 0));
    }

    #[test]
    fn nothing_is_reserved_when_any_scope_would_go_over() {
        let b = budgets();
        let s = Scope::parse("platform/store:1/conv:a").unwrap();
        let (_, e) = b.reserve(&s, 301, NOW, false);
        let e = e.unwrap();
        assert_eq!(
            (e.scope.as_str(), e.limit),
            ("platform/store:1", "usd_per_day")
        );
        assert_eq!(b.today("platform", NOW), (0, 0));
    }

    #[test]
    fn steps_and_rates_count_calls() {
        let b = budgets();
        let a = Scope::parse("platform/store:1/conv:a").unwrap();
        let c = Scope::parse("platform/store:1/conv:b").unwrap();
        assert!(b.reserve(&a, 1, NOW, false).1.is_none());
        assert!(b.reserve(&a, 1, NOW, false).1.is_none());
        assert_eq!(b.reserve(&a, 1, NOW, false).1.unwrap().limit, "steps");
        assert!(b.reserve(&c, 1, NOW, false).1.is_none());
        let rate = b.reserve(&c, 1, NOW, false).1.unwrap();
        assert!(rate.is_rate());
        // A minute later the rate window is fresh.
        assert!(b.reserve(&c, 1, NOW + MINUTE_MS, false).1.is_none());
    }

    #[test]
    fn shadow_reserves_anyway_and_reports_the_limit() {
        let b = budgets();
        let s = Scope::parse("platform/store:1").unwrap();
        let (r, e) = b.reserve(&s, 500, NOW, true);
        assert_eq!(e.unwrap().limit, "usd_per_day");
        assert_eq!(b.today("platform/store:1", NOW), (0, 500));
        b.settle(&r, 500);
        assert_eq!(b.today("platform/store:1", NOW), (500, 0));
    }

    #[test]
    fn remaining_is_the_tightest_limit_on_the_path() {
        let b = budgets();
        let s = Scope::parse("platform/store:1/conv:a").unwrap();
        // Nothing spent: the store's 300 is tighter than the platform's 1000.
        let r = b.remaining(&s, NOW);
        assert_eq!(r.usd_micros, Some((300, "platform/store:1".into())));
        assert_eq!(r.steps, Some((2, "platform/store:1/conv:a".into())));
        // A reservation counts as spent until it settles.
        let (res, _) = b.reserve(&s, 100, NOW, false);
        let r = b.remaining(&s, NOW);
        assert_eq!(r.usd_micros, Some((200, "platform/store:1".into())));
        assert_eq!(r.steps.unwrap().0, 1);
        b.settle(&res, 40);
        assert_eq!(b.remaining(&s, NOW).usd_micros.unwrap().0, 260);
        // Another store's spend doesn't count, the platform's would.
        let other = Scope::parse("platform/store:2").unwrap();
        let r = b.remaining(&other, NOW);
        assert_eq!(r.usd_micros, Some((300, "platform/store:2".into())));
        assert_eq!(r.steps, None);
        // No rule at all: nothing to report.
        assert_eq!(
            b.remaining(&Scope::parse("elsewhere").unwrap(), NOW),
            Remaining::default()
        );
    }

    #[test]
    fn days_roll_over() {
        let b = budgets();
        let s = Scope::parse("platform/store:1").unwrap();
        let (r, _) = b.reserve(&s, 300, NOW, false);
        b.settle(&r, 300);
        assert!(b.reserve(&s, 1, NOW, false).1.is_some());
        assert!(b.reserve(&s, 1, NOW + DAY_MS, false).1.is_none());
    }

    #[test]
    fn concurrent_reservations_never_settle_above_a_limit() {
        use std::sync::Arc;
        let b = Arc::new(Budgets::new(vec![BudgetRule {
            usd_micros: Some(10_000),
            ..rule("p")
        }]));
        let s = Scope::parse("p").unwrap();
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let (b, s) = (b.clone(), s.clone());
                std::thread::spawn(move || {
                    let mut ok = 0;
                    for _ in 0..100 {
                        let (r, e) = b.reserve(&s, 100, NOW, false);
                        if e.is_none() {
                            b.settle(&r, 100);
                            ok += 1;
                        }
                    }
                    ok
                })
            })
            .collect();
        let ok: u64 = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(ok, 100);
        let counters = b.counters.lock().unwrap();
        let c = counters[&("p".to_string(), Window::Life)];
        assert_eq!((c.spent_micros, c.reserved_micros), (10_000, 0));
    }
}
