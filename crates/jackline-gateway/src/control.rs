//! Inline key controls: velocity windows, key suspensions and the gateway
//! freeze. State is kept in memory for the request path and persisted in the
//! journal so a restart doesn't lift a kill switch.

use std::collections::HashMap;
use std::sync::Mutex;

use serde::Serialize;

use crate::journal::{Frozen, Journal, Suspension};

/// A configured gateway key, as the admin API shows it.
#[derive(Debug, Clone, Serialize)]
pub struct KeyInfo {
    pub key_id: String,
    pub scope: Option<String>,
    pub run: Option<String>,
    pub suspended: bool,
    pub reason: Option<String>,
    pub suspended_at_ms: Option<u64>,
}

/// The in-memory control state. Journal writes happen in `App` before these
/// are updated.
#[derive(Debug, Default)]
pub struct ControlState {
    frozen: Mutex<Option<Frozen>>,
    suspended: Mutex<HashMap<String, Suspension>>,
    /// Settled spend events per key: `(finished_ms, cost_micros)`.
    spend: Mutex<HashMap<String, Vec<(u64, u64)>>>,
}

impl ControlState {
    /// Rebuild the control state and recent spend from the journal.
    pub fn load(journal: &Journal, now_ms: u64, window_ms: u64) -> anyhow::Result<Self> {
        let frozen = journal.frozen()?;
        let suspended = journal
            .suspensions()?
            .into_iter()
            .map(|s| (s.key_id.clone(), s))
            .collect();
        let mut spend: HashMap<String, Vec<(u64, u64)>> = HashMap::new();
        if window_ms > 0 {
            let since = now_ms.saturating_sub(window_ms);
            for row in journal.rows_since(since)? {
                let Some(key_id) = row.key_id else {
                    continue;
                };
                let cost = row.cost_micros.unwrap_or(row.reserved_micros);
                if cost == 0 {
                    continue;
                }
                let at = row.finished_ms.unwrap_or(row.started_ms);
                if at < since {
                    continue;
                }
                spend.entry(key_id).or_default().push((at, cost));
            }
        }
        Ok(ControlState {
            frozen: Mutex::new(frozen),
            suspended: Mutex::new(suspended),
            spend: Mutex::new(spend),
        })
    }

    pub fn frozen(&self) -> Option<Frozen> {
        self.frozen.lock().expect("controls lock").clone()
    }

    pub fn set_frozen(&self, frozen: Option<Frozen>) {
        *self.frozen.lock().expect("controls lock") = frozen;
    }

    pub fn suspension(&self, key_id: &str) -> Option<Suspension> {
        self.suspended
            .lock()
            .expect("controls lock")
            .get(key_id)
            .cloned()
    }

    pub fn set_suspension(
        &self,
        key_id: &str,
        suspension: Option<Suspension>,
    ) -> Option<Suspension> {
        let mut suspended = self.suspended.lock().expect("controls lock");
        match suspension {
            Some(s) => suspended.insert(key_id.to_string(), s),
            None => suspended.remove(key_id),
        }
    }

    pub fn suspensions(&self) -> Vec<Suspension> {
        let mut out: Vec<_> = self
            .suspended
            .lock()
            .expect("controls lock")
            .values()
            .cloned()
            .collect();
        out.sort_by(|a, b| a.key_id.cmp(&b.key_id));
        out
    }

    /// Add settled spend and keep only the configured rolling window.
    pub fn record_spend(&self, key_id: &str, at_ms: u64, micros: u64, window_ms: u64) {
        if micros == 0 {
            return;
        }
        let cutoff = at_ms.saturating_sub(window_ms);
        let mut spend = self.spend.lock().expect("controls lock");
        let events = spend.entry(key_id.to_string()).or_default();
        events.retain(|(t, _)| *t >= cutoff);
        events.push((at_ms, micros));
    }

    /// Settled spend in the window ending at `now_ms`.
    pub fn burn_total(&self, key_id: &str, now_ms: u64, window_ms: u64) -> u64 {
        let cutoff = now_ms.saturating_sub(window_ms);
        let mut spend = self.spend.lock().expect("controls lock");
        let Some(events) = spend.get_mut(key_id) else {
            return 0;
        };
        events.retain(|(t, _)| *t >= cutoff);
        events.iter().map(|(_, micros)| *micros).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spend_is_kept_only_for_the_window() {
        let c = ControlState::default();
        c.record_spend("k", 1_000, 100, 5_000);
        c.record_spend("k", 3_000, 250, 5_000);
        c.record_spend("k", 8_000, 75, 5_000);
        assert_eq!(c.burn_total("k", 8_000, 5_000), 325);
        assert_eq!(c.burn_total("k", 10_000, 5_000), 75);
        assert_eq!(c.burn_total("other", 10_000, 5_000), 0);
    }
}
