//! Prometheus metrics. Labels are fixed (verdicts), never scopes or models,
//! so their number stays bounded.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;
use std::time::Duration;

/// Histogram buckets in milliseconds.
const OVERHEAD_BUCKETS_MS: [f64; 9] = [0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 25.0, 50.0, 100.0];
const TTFB_BUCKETS_MS: [f64; 9] = [
    100.0, 250.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 30000.0, 60000.0,
];

#[derive(Debug, Default)]
struct Histogram {
    counts: Vec<u64>,
    sum_ms: f64,
    n: u64,
}

impl Histogram {
    fn observe(&mut self, buckets: &[f64], ms: f64) {
        if self.counts.is_empty() {
            self.counts = vec![0; buckets.len()];
        }
        for (i, b) in buckets.iter().enumerate() {
            if ms <= *b {
                self.counts[i] += 1;
            }
        }
        self.sum_ms += ms;
        self.n += 1;
    }

    fn render(&self, out: &mut String, name: &str, help: &str, buckets: &[f64]) {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} histogram");
        for (i, b) in buckets.iter().enumerate() {
            let c = self.counts.get(i).copied().unwrap_or(0);
            let _ = writeln!(out, "{name}_bucket{{le=\"{}\"}} {c}", b / 1000.0);
        }
        let _ = writeln!(out, "{name}_bucket{{le=\"+Inf\"}} {}", self.n);
        let _ = writeln!(out, "{name}_sum {}", self.sum_ms / 1000.0);
        let _ = writeln!(out, "{name}_count {}", self.n);
    }
}

#[derive(Debug, Default)]
struct Inner {
    by_verdict: BTreeMap<String, u64>,
    cost_micros: u64,
    estimated_micros: u64,
    refused_spend_micros: u64,
    would_refuse_spend_micros: u64,
    redactions: u64,
    overhead: Histogram,
    ttfb: Histogram,
}

#[derive(Debug, Default)]
pub struct Metrics {
    inner: Mutex<Inner>,
}

impl Metrics {
    pub fn count(&self, verdict: &str) {
        let mut i = self.inner.lock().expect("metrics lock");
        *i.by_verdict.entry(verdict.to_string()).or_default() += 1;
    }

    pub fn add_cost(&self, micros: u64, estimated: bool) {
        let mut i = self.inner.lock().expect("metrics lock");
        i.cost_micros += micros;
        if estimated {
            i.estimated_micros += micros;
        }
    }

    /// A call refused (or, in shadow, that would be) on budget: its worst case.
    pub fn add_refused_spend(&self, micros: u64, shadow: bool) {
        let mut i = self.inner.lock().expect("metrics lock");
        if shadow {
            i.would_refuse_spend_micros += micros;
        } else {
            i.refused_spend_micros += micros;
        }
    }

    pub fn add_redactions(&self, n: u64) {
        self.inner.lock().expect("metrics lock").redactions += n;
    }

    pub fn observe_overhead(&self, d: Duration) {
        let mut i = self.inner.lock().expect("metrics lock");
        i.overhead
            .observe(&OVERHEAD_BUCKETS_MS, d.as_secs_f64() * 1000.0);
    }

    pub fn observe_ttfb(&self, d: Duration) {
        let mut i = self.inner.lock().expect("metrics lock");
        i.ttfb.observe(&TTFB_BUCKETS_MS, d.as_secs_f64() * 1000.0);
    }

    pub fn render(&self) -> String {
        let i = self.inner.lock().expect("metrics lock");
        let mut out = String::new();
        let _ = writeln!(
            out,
            "# HELP jackline_gateway_calls_total Calls by verdict.\n# TYPE jackline_gateway_calls_total counter"
        );
        for (v, n) in &i.by_verdict {
            let _ = writeln!(out, "jackline_gateway_calls_total{{verdict=\"{v}\"}} {n}");
        }
        let _ = writeln!(
            out,
            "# HELP jackline_gateway_cost_usd_total Settled cost in US dollars.\n# TYPE jackline_gateway_cost_usd_total counter\njackline_gateway_cost_usd_total {}",
            i.cost_micros as f64 / 1e6
        );
        let _ = writeln!(
            out,
            "# HELP jackline_gateway_estimated_cost_usd_total Cost charged at the reservation because no usage was reported.\n# TYPE jackline_gateway_estimated_cost_usd_total counter\njackline_gateway_estimated_cost_usd_total {}",
            i.estimated_micros as f64 / 1e6
        );
        let _ = writeln!(
            out,
            "# HELP jackline_gateway_refused_spend_usd_total Worst-case cost of calls refused on budget (an upper bound on spend prevented).\n# TYPE jackline_gateway_refused_spend_usd_total counter\njackline_gateway_refused_spend_usd_total{{mode=\"enforce\"}} {}\njackline_gateway_refused_spend_usd_total{{mode=\"shadow\"}} {}",
            i.refused_spend_micros as f64 / 1e6,
            i.would_refuse_spend_micros as f64 / 1e6
        );
        let _ = writeln!(
            out,
            "# HELP jackline_gateway_redactions_total Pieces of personal data redacted before storage.\n# TYPE jackline_gateway_redactions_total counter\njackline_gateway_redactions_total {}",
            i.redactions
        );
        i.overhead.render(
            &mut out,
            "jackline_gateway_overhead_seconds",
            "Time the gateway adds before forwarding a call.",
            &OVERHEAD_BUCKETS_MS,
        );
        i.ttfb.render(
            &mut out,
            "jackline_gateway_upstream_ttfb_seconds",
            "Time from receiving a call to the provider's response headers.",
            &TTFB_BUCKETS_MS,
        );
        out
    }
}
