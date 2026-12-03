//! `jackline-gateway report`: what enforcing would have broken, what calls
//! cost, and how much latency the gateway added (W3).

use std::collections::BTreeMap;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::journal::Row;

/// Parse `7d`, `24h`, `30m` into milliseconds.
pub fn parse_since(s: &str) -> Result<u64> {
    let (n, unit) = s.split_at(s.len().saturating_sub(1));
    let n: u64 = n
        .parse()
        .map_err(|_| anyhow::anyhow!("--since takes a number and d, h or m, like 7d"))?;
    Ok(match unit {
        "d" => n * 86_400_000,
        "h" => n * 3_600_000,
        "m" => n * 60_000,
        _ => bail!("--since takes a number and d, h or m, like 7d"),
    })
}

fn in_scope(row_scope: &str, filter: Option<&str>) -> bool {
    match filter {
        None => true,
        Some(f) => row_scope == f || row_scope.starts_with(&format!("{f}/")),
    }
}

/// The scope one level below the filter, to group costs by.
fn group_of(row_scope: &str, filter: Option<&str>) -> String {
    let depth = filter.map(|f| f.split('/').count()).unwrap_or(0) + 1;
    row_scope
        .split('/')
        .take(depth)
        .collect::<Vec<_>>()
        .join("/")
}

fn percentile(sorted: &[u64], p: f64) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    Some(sorted[i])
}

pub fn build(rows: &[Row], scope: Option<&str>, since: &str) -> Value {
    let rows: Vec<&Row> = rows.iter().filter(|r| in_scope(&r.scope, scope)).collect();
    let mut verdicts: BTreeMap<&str, u64> = BTreeMap::new();
    let mut tool_verdicts: BTreeMap<&str, u64> = BTreeMap::new();
    let mut reasons: BTreeMap<String, u64> = BTreeMap::new();
    let mut groups: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
    let (mut cost, mut estimated_cost, mut estimated_calls, mut reserved_settled, mut cost_settled) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    let (mut input, mut cached, mut output) = (0u64, 0u64, 0u64);
    let mut overheads: Vec<u64> = Vec::new();
    let mut ttfbs: Vec<u64> = Vec::new();
    let mut unfinished = 0;
    let mut errors = 0;
    for r in &rows {
        *verdicts.entry(r.verdict.as_str()).or_default() += 1;
        if let Some(t) = &r.tool_verdict {
            *tool_verdicts.entry(t.as_str()).or_default() += 1;
        }
        if let Some(reason) = r
            .verdict
            .strip_prefix("would_refuse_")
            .or_else(|| r.verdict.strip_prefix("refused_"))
        {
            *reasons.entry(reason.to_string()).or_default() += 1;
        }
        let c = r.cost_micros.unwrap_or(0);
        cost += c;
        let g = groups.entry(group_of(&r.scope, scope)).or_default();
        g.0 += 1;
        g.1 += c;
        if r.verdict.starts_with("would_refuse") {
            g.2 += 1;
        }
        if r.estimated {
            estimated_cost += c;
            estimated_calls += 1;
        } else if r.cost_micros.is_some() && r.input_tokens.is_some() {
            reserved_settled += r.reserved_micros;
            cost_settled += c;
        }
        input += r.input_tokens.unwrap_or(0);
        cached += r.cached_tokens.unwrap_or(0);
        output += r.output_tokens.unwrap_or(0);
        if !r.verdict.starts_with("refused") {
            overheads.push(r.overhead_us);
        }
        if let Some(t) = r.ttfb_ms {
            ttfbs.push(t);
        }
        if r.finished_ms.is_none() {
            unfinished += 1;
        }
        if r.status.is_some_and(|s| s >= 400) {
            errors += 1;
        }
    }
    overheads.sort_unstable();
    ttfbs.sort_unstable();
    let mut top: Vec<_> = groups.into_iter().collect();
    top.sort_by_key(|(_, (_, cost, _))| std::cmp::Reverse(*cost));
    let usd = |m: u64| m as f64 / 1e6;
    json!({
        "since": since,
        "scope": scope.unwrap_or("(all)"),
        "calls": rows.len(),
        "verdicts": verdicts,
        "tool_verdicts": tool_verdicts,
        "would_refuse_or_refused_by_reason": reasons,
        "cost_usd": usd(cost),
        "estimated_cost_usd": usd(estimated_cost),
        "estimated_calls": estimated_calls,
        "reservation_to_cost_ratio": if cost_settled > 0 { Some(((reserved_settled as f64 / cost_settled as f64) * 100.0).round() / 100.0) } else { None },
        "tokens": {"input": input, "cached_input": cached, "output": output},
        "provider_errors": errors,
        "unfinished": unfinished,
        "added_latency_ms": {
            "p50": percentile(&overheads, 0.5).map(|v| v as f64 / 1000.0),
            "p95": percentile(&overheads, 0.95).map(|v| v as f64 / 1000.0),
        },
        "provider_response_started_ms": {"p50": percentile(&ttfbs, 0.5), "p95": percentile(&ttfbs, 0.95)},
        "by_scope": top.iter().take(20).map(|(s, (n, c, w))| json!({
            "scope": s, "calls": n, "cost_usd": usd(*c), "would_refuse": w
        })).collect::<Vec<_>>(),
    })
}

pub fn render_text(v: &Value) -> String {
    let mut out = String::new();
    let line = |out: &mut String, s: String| {
        out.push_str(&s);
        out.push('\n');
    };
    line(
        &mut out,
        format!(
            "Jackline gateway report: {} since {}",
            v["scope"].as_str().unwrap_or(""),
            v["since"].as_str().unwrap_or("")
        ),
    );
    line(&mut out, format!("Calls: {}", v["calls"]));
    if let Some(m) = v["verdicts"].as_object() {
        for (k, n) in m {
            line(&mut out, format!("  {k}: {n}"));
        }
    }
    if let Some(m) = v["tool_verdicts"].as_object().filter(|m| !m.is_empty()) {
        line(
            &mut out,
            "Tool calls checked (calls, by worst verdict):".into(),
        );
        for (k, n) in m {
            line(&mut out, format!("  {k}: {n}"));
        }
    }
    let reasons = v["would_refuse_or_refused_by_reason"].as_object();
    if reasons.is_some_and(|r| !r.is_empty()) {
        line(&mut out, "Would refuse or refused, by reason:".into());
        for (k, n) in reasons.into_iter().flatten() {
            line(&mut out, format!("  {k}: {n}"));
        }
    } else {
        line(&mut out, "Would refuse or refused: none".into());
    }
    line(
        &mut out,
        format!(
            "Cost: ${} ({} calls charged at their reservation, ${}, because no usage came back)",
            v["cost_usd"], v["estimated_calls"], v["estimated_cost_usd"]
        ),
    );
    line(&mut out, format!(
        "Tokens: {} input ({} cached), {} output. Compare with the provider's usage for the same period.",
        v["tokens"]["input"], v["tokens"]["cached_input"], v["tokens"]["output"]
    ));
    if !v["reservation_to_cost_ratio"].is_null() {
        line(
            &mut out,
            format!(
            "Reservations were {}x the real cost on average (how conservative the worst case is).",
            v["reservation_to_cost_ratio"]
        ),
        );
    }
    line(
        &mut out,
        format!(
            "Added latency before forwarding: p50 {} ms, p95 {} ms",
            v["added_latency_ms"]["p50"], v["added_latency_ms"]["p95"]
        ),
    );
    line(
        &mut out,
        format!(
            "Provider response started (headers received): p50 {} ms, p95 {} ms",
            v["provider_response_started_ms"]["p50"], v["provider_response_started_ms"]["p95"]
        ),
    );
    line(
        &mut out,
        format!(
            "Provider errors: {}, unfinished calls: {}",
            v["provider_errors"], v["unfinished"]
        ),
    );
    if let Some(rows) = v["by_scope"].as_array().filter(|r| !r.is_empty()) {
        line(&mut out, "By scope (top 20 by cost):".into());
        for r in rows {
            line(
                &mut out,
                format!(
                    "  {}  calls {}  cost ${}  would refuse {}",
                    r["scope"].as_str().unwrap_or(""),
                    r["calls"],
                    r["cost_usd"],
                    r["would_refuse"]
                ),
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn since_parses() {
        assert_eq!(parse_since("7d").unwrap(), 7 * 86_400_000);
        assert_eq!(parse_since("30m").unwrap(), 30 * 60_000);
        assert!(parse_since("7w").is_err());
    }

    #[test]
    fn scopes_filter_and_group() {
        assert!(in_scope("p/org:1/store:2", Some("p/org:1")));
        assert!(!in_scope("p/org:10", Some("p/org:1")));
        assert_eq!(
            group_of("p/org:1/store:2/conv:x", Some("p/org:1")),
            "p/org:1/store:2"
        );
        assert_eq!(group_of("p/org:1", None), "p");
    }
}
