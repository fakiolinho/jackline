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

pub(crate) fn in_scope(row_scope: &str, filter: Option<&str>) -> bool {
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

/// What the guardrails stopped, counted from the journal. Refused calls
/// (enforce mode) and would-refuse verdicts (shadow mode) are kept apart.
/// Money is an upper bound: a refused call's worst case, not a proven saving.
#[derive(Default)]
struct Tally {
    overspend_calls: u64,
    overspend_up_to_micros: u64,
    overspend_unpriced_calls: u64,
    by_limit: BTreeMap<String, u64>,
    rate_limited: u64,
    unknown_price: u64,
    tool: BTreeMap<String, u64>,
    shell_by_class: BTreeMap<String, u64>,
    flow: BTreeMap<String, u64>,
    flow_by_tool: BTreeMap<String, u64>,
    flow_labels: BTreeMap<String, u64>,
    not_pq_egress: u64,
    /// Agent connections the egress proxy refused, by host.
    proxy_blocked: BTreeMap<String, u64>,
    unapproved_model_calls: u64,
    burn_rate_refusals: u64,
    suspended_key_calls: u64,
    gateway_frozen_calls: u64,
}

impl Tally {
    fn json(&self) -> Value {
        json!({
            "overspend": {
                "calls": self.overspend_calls,
                "up_to_usd": self.overspend_up_to_micros as f64 / 1e6,
                "calls_without_a_cost_bound": self.overspend_unpriced_calls,
                "by_limit": self.by_limit,
            },
            "rate_limited_calls": self.rate_limited,
            "unpriced_model_calls": self.unknown_price,
            "tool_calls_outside_permissions": self.tool,
            "shell_commands_by_class": self.shell_by_class,
            "tool_calls_in_untrusted_context": {
                "by_rule": self.flow,
                "by_tool": self.flow_by_tool,
                "labels_in_context": self.flow_labels,
            },
            "calls_over_non_post_quantum_tls": self.not_pq_egress,
            "connections_outside_allow_hosts": self.proxy_blocked,
            "unapproved_model_calls": self.unapproved_model_calls,
            "burn_rate_refusals": self.burn_rate_refusals,
            "suspended_key_calls": self.suspended_key_calls,
            "gateway_frozen_calls": self.gateway_frozen_calls,
        })
    }

    fn is_empty(&self) -> bool {
        self.overspend_calls + self.rate_limited + self.unknown_price + self.not_pq_egress == 0
            && self.tool.is_empty()
            && self.proxy_blocked.is_empty()
            && self.flow.is_empty()
            && self.unapproved_model_calls == 0
            && self.burn_rate_refusals == 0
            && self.suspended_key_calls == 0
            && self.gateway_frozen_calls == 0
    }
}

fn saves(rows: &[&Row]) -> Value {
    let (mut enforced, mut would) = (Tally::default(), Tally::default());
    let mut incidents: Vec<Value> = Vec::new();
    let mut redactions = 0u64;
    for r in rows {
        redactions += r.redactions;
        let detail: Value = r
            .detail
            .as_deref()
            .and_then(|d| serde_json::from_str(d).ok())
            .unwrap_or(Value::Null);
        let (tally, verdict) = match (
            r.verdict.strip_prefix("refused_"),
            r.verdict.strip_prefix("would_refuse_"),
        ) {
            (Some(v), _) => (&mut enforced, Some(v)),
            (_, Some(v)) => (&mut would, Some(v)),
            _ => (&mut enforced, None),
        };
        let shadow = r.verdict.starts_with("would_");
        match verdict {
            Some("budget") => {
                tally.overspend_calls += 1;
                match detail.get("call_bound_micros").and_then(Value::as_u64) {
                    Some(b) => tally.overspend_up_to_micros += b,
                    None => tally.overspend_unpriced_calls += 1,
                }
                if let Some(l) = detail.pointer("/exceeded/limit").and_then(Value::as_str) {
                    *tally.by_limit.entry(l.to_string()).or_default() += 1;
                }
                incidents.push(json!({
                    "at_ms": r.started_ms, "run_id": r.run_id, "scope": r.scope, "shadow": shadow,
                    "kind": "overspend",
                    "what": format!("{} limit of {} ({})",
                        detail.pointer("/exceeded/limit").and_then(Value::as_str).unwrap_or("budget"),
                        detail.pointer("/exceeded/scope").and_then(Value::as_str).unwrap_or(&r.scope),
                        detail.pointer("/exceeded/rule").and_then(Value::as_str).unwrap_or("")),
                }));
            }
            Some("rate") => tally.rate_limited += 1,
            Some("unknown_price") => tally.unknown_price += 1,
            Some("unapproved_model") => {
                tally.unapproved_model_calls += 1;
                incidents.push(json!({
                    "at_ms": r.started_ms, "run_id": r.run_id, "scope": r.scope, "shadow": shadow,
                    "kind": "unapproved_model",
                    "what": detail.pointer("/tripwire/reason").and_then(Value::as_str)
                        .unwrap_or("an unapproved model"),
                }));
            }
            Some("burn_rate") => {
                tally.burn_rate_refusals += 1;
                incidents.push(json!({
                    "at_ms": r.started_ms, "run_id": r.run_id, "scope": r.scope, "shadow": shadow,
                    "kind": "burn_rate",
                    "what": detail.pointer("/tripwire/reason").and_then(Value::as_str)
                        .unwrap_or("burn rate above the configured limit"),
                }));
            }
            Some("key_suspended") => {
                tally.suspended_key_calls += 1;
                incidents.push(json!({
                    "at_ms": r.started_ms, "run_id": r.run_id, "scope": r.scope, "shadow": shadow,
                    "kind": "suspended_key",
                    "what": detail.pointer("/key_suspended/reason").and_then(Value::as_str)
                        .unwrap_or("key is suspended"),
                }));
            }
            Some("gateway_frozen") => {
                tally.gateway_frozen_calls += 1;
                incidents.push(json!({
                    "at_ms": r.started_ms, "run_id": r.run_id, "scope": r.scope, "shadow": shadow,
                    "kind": "gateway_frozen",
                    "what": detail.pointer("/gateway_frozen/reason").and_then(Value::as_str)
                        .unwrap_or("gateway is frozen"),
                }));
            }
            _ => {}
        }
        // The egress proxy: connections refused (or that would be, in shadow).
        let proxy_shadow = match r.verdict.as_str() {
            "blocked_egress" => Some(false),
            "would_block_egress" => Some(true),
            _ => None,
        };
        if let Some(shadow) = proxy_shadow {
            let t = if shadow { &mut would } else { &mut enforced };
            let host = r.upstream_host.clone().unwrap_or_else(|| "?".into());
            *t.proxy_blocked.entry(host.clone()).or_default() += 1;
            incidents.push(json!({
                "at_ms": r.started_ms, "run_id": r.run_id, "scope": r.scope, "shadow": shadow,
                "kind": "egress_outside_allow_hosts",
                "what": detail.get("reason").and_then(Value::as_str).unwrap_or(&host),
            }));
        }
        // Upstream connections that weren't post-quantum, under `pq = "enforce"`.
        let egress_shadow = match r.egress.as_deref() {
            Some("refused_not_pq") => Some(false),
            Some("would_refuse_not_pq") => Some(true),
            _ => None,
        };
        if let Some(shadow) = egress_shadow {
            let t = if shadow { &mut would } else { &mut enforced };
            t.not_pq_egress += 1;
            incidents.push(json!({
                "at_ms": r.started_ms, "run_id": r.run_id, "scope": r.scope, "shadow": shadow,
                "kind": "non_post_quantum_egress",
                "what": format!("{} over {}",
                    r.upstream_host.as_deref().unwrap_or("the provider"),
                    r.tls_group.as_deref().or(r.tls_version.as_deref()).unwrap_or("plain HTTP")),
            }));
        }
        // Tool findings: blocked in enforce mode, would-block in shadow.
        let findings: Vec<Value> = r
            .tool_detail
            .as_deref()
            .and_then(|d| serde_json::from_str(d).ok())
            .unwrap_or_default();
        let labels: Vec<String> = detail
            .get("labels")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        for f in findings {
            let rule = f.get("rule").and_then(Value::as_str).unwrap_or("ok");
            if rule == "ok" {
                continue;
            }
            let blocked = f.get("blocked").and_then(Value::as_bool).unwrap_or(false);
            let t = if blocked { &mut enforced } else { &mut would };
            let tool = f
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            let flow = matches!(rule, "requires_trusted" | "no_flow");
            if flow {
                *t.flow.entry(rule.to_string()).or_default() += 1;
                *t.flow_by_tool.entry(tool.clone()).or_default() += 1;
                for l in &labels {
                    *t.flow_labels.entry(l.clone()).or_default() += 1;
                }
            } else {
                *t.tool.entry(rule.to_string()).or_default() += 1;
                if let Some(class) = f.get("class").and_then(Value::as_str) {
                    *t.shell_by_class.entry(class.to_string()).or_default() += 1;
                }
            }
            incidents.push(json!({
                "at_ms": r.started_ms, "run_id": r.run_id, "scope": r.scope, "shadow": !blocked,
                "kind": if flow { "tool_call_in_untrusted_context" } else { "tool_call_outside_permissions" },
                "what": f.get("message").and_then(Value::as_str).unwrap_or(""),
            }));
        }
    }
    incidents.sort_by_key(|i| std::cmp::Reverse(i["at_ms"].as_u64().unwrap_or(0)));
    incidents.truncate(10);
    json!({
        "enforced": enforced.json(),
        "would_have_in_shadow": if would.is_empty() { Value::Null } else { would.json() },
        "personal_data_redacted": redactions,
        "recent": incidents,
    })
}

/// Post-quantum key exchange on calls that reached a provider, by host.
pub(crate) fn egress(rows: &[&Row]) -> Value {
    #[derive(Default)]
    struct Host {
        calls: u64,
        pq: u64,
        groups: BTreeMap<String, u64>,
    }
    let mut hosts: BTreeMap<String, Host> = BTreeMap::new();
    let (mut calls, mut pq, mut unknown) = (0u64, 0u64, 0u64);
    for r in rows {
        // Refused at connect: nothing was sent, so it isn't counted here.
        let Some(e) = r.egress.as_deref().filter(|e| *e != "refused_not_pq") else {
            continue;
        };
        calls += 1;
        let h = hosts
            .entry(r.upstream_host.clone().unwrap_or_else(|| "?".into()))
            .or_default();
        h.calls += 1;
        if e == "pq" {
            pq += 1;
            h.pq += 1;
        }
        if e == "unknown" {
            unknown += 1;
        }
        let group = match (&r.tls_version, &r.tls_group) {
            _ if e == "unknown" => "unknown".to_string(),
            (None, _) => "plain HTTP".to_string(),
            (Some(_), Some(g)) => g.clone(),
            (Some(v), None) => format!("{v}, no key exchange"),
        };
        *h.groups.entry(group).or_default() += 1;
    }
    let share = |pq: u64, n: u64| (n > 0).then(|| (pq as f64 / n as f64 * 1000.0).round() / 10.0);
    json!({
        "calls": calls,
        "post_quantum_calls": pq,
        "post_quantum_percent": share(pq, calls),
        "unknown_calls": unknown,
        "by_host": hosts.iter().map(|(host, h)| json!({
            "host": host, "calls": h.calls, "post_quantum_calls": h.pq,
            "post_quantum_percent": share(h.pq, h.calls), "key_exchange": h.groups,
        })).collect::<Vec<_>>(),
    })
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
        "saves": saves(&rows),
        "egress": egress(&rows),
        "by_scope": top.iter().take(20).map(|(s, (n, c, w))| json!({
            "scope": s, "calls": n, "cost_usd": usd(*c), "would_refuse": w
        })).collect::<Vec<_>>(),
    })
}

fn render_tally(out: &mut String, t: &Value, would: bool) {
    let verb = |done: &str, maybe: &str| {
        if would {
            maybe.to_string()
        } else {
            done.to_string()
        }
    };
    let o = &t["overspend"];
    let n = o["calls"].as_u64().unwrap_or(0);
    if n > 0 {
        out.push_str(&format!(
            "  {n} model calls {} over budget: up to ${:.2} {}{}\n",
            verb("refused", "would have been refused"),
            o["up_to_usd"].as_f64().unwrap_or(0.0),
            verb("not spent", "would not have been spent"),
            match o["calls_without_a_cost_bound"].as_u64().unwrap_or(0) {
                0 => String::new(),
                k => format!(" ({k} more with no recorded cost)"),
            }
        ));
    }
    if let Some(n) = t["calls_over_non_post_quantum_tls"]
        .as_u64()
        .filter(|n| *n > 0)
    {
        out.push_str(&format!(
            "  {n} calls {} because the provider connection wasn't post-quantum\n",
            verb("refused", "would have been refused")
        ));
    }
    let hosts: Vec<String> = t["connections_outside_allow_hosts"]
        .as_object()
        .map(|m| m.iter().map(|(h, n)| format!("{h} ×{n}")).collect())
        .unwrap_or_default();
    if !hosts.is_empty() {
        out.push_str(&format!(
            "  agent connections {} by the egress proxy: {}\n",
            verb("refused", "that would have been refused"),
            hosts.join(", ")
        ));
    }
    if let Some(r) = t["rate_limited_calls"].as_u64().filter(|r| *r > 0) {
        out.push_str(&format!(
            "  {r} calls {} by rate limits\n",
            verb("stopped", "would have been stopped")
        ));
    }
    if let Some(n) = t["unapproved_model_calls"].as_u64().filter(|n| *n > 0) {
        out.push_str(&format!(
            "  {n} model calls {} because the model isn't approved\n",
            verb("refused", "would have been refused")
        ));
    }
    if let Some(n) = t["burn_rate_refusals"].as_u64().filter(|n| *n > 0) {
        out.push_str(&format!(
            "  {n} calls {} by the burn-rate tripwire\n",
            verb("stopped", "would have been stopped")
        ));
    }
    if let Some(n) = t["suspended_key_calls"].as_u64().filter(|n| *n > 0) {
        out.push_str(&format!(
            "  {n} calls {} because the key was suspended\n",
            verb("refused", "would have been refused")
        ));
    }
    if let Some(n) = t["gateway_frozen_calls"].as_u64().filter(|n| *n > 0) {
        out.push_str(&format!(
            "  {n} calls {} while the gateway was frozen\n",
            verb("refused", "would have been refused")
        ));
    }
    let flow = &t["tool_calls_in_untrusted_context"]["by_rule"];
    let flow_n: u64 = flow
        .as_object()
        .map(|m| m.values().filter_map(Value::as_u64).sum())
        .unwrap_or(0);
    if flow_n > 0 {
        let tools: Vec<String> = t["tool_calls_in_untrusted_context"]["by_tool"]
            .as_object()
            .map(|m| m.iter().map(|(k, v)| format!("{k} ×{v}")).collect())
            .unwrap_or_default();
        out.push_str(&format!(
            "  {flow_n} tool calls {} while untrusted or restricted data was in context: {}\n",
            verb("blocked", "would have been blocked"),
            tools.join(", ")
        ));
    }
    let tool_n: u64 = t["tool_calls_outside_permissions"]
        .as_object()
        .map(|m| m.values().filter_map(Value::as_u64).sum())
        .unwrap_or(0);
    if tool_n > 0 {
        out.push_str(&format!(
            "  {tool_n} tool calls {} outside the agent's permissions (ungranted tools, arguments over a limit, or shell commands of a kind it may not run)\n",
            verb("blocked", "would have been blocked")
        ));
    }
    let shell: Vec<String> = t["shell_commands_by_class"]
        .as_object()
        .map(|m| m.iter().map(|(k, n)| format!("{k} ×{n}")).collect())
        .unwrap_or_default();
    if !shell.is_empty() {
        out.push_str(&format!(
            "    shell commands by kind: {}\n",
            shell.join(", ")
        ));
    }
}

/// The saves section on its own, for `report --saves`.
pub fn render_saves(v: &Value) -> String {
    let s = &v["saves"];
    let mut out = String::new();
    out.push_str("What the guardrails stopped\n");
    let before = out.len();
    render_tally(&mut out, &s["enforced"], false);
    if out.len() == before {
        out.push_str("  nothing refused or blocked\n");
    }
    if !s["would_have_in_shadow"].is_null() {
        out.push_str("In shadow mode, enforcing would have:\n");
        render_tally(&mut out, &s["would_have_in_shadow"], true);
    }
    if let Some(n) = s["personal_data_redacted"].as_u64().filter(|n| *n > 0) {
        out.push_str(&format!(
            "  {n} pieces of personal data redacted before storage\n"
        ));
    }
    if let Some(recent) = s["recent"].as_array().filter(|r| !r.is_empty()) {
        out.push_str("Most recent (see each run with `jackline-gateway export --run`):\n");
        for i in recent {
            out.push_str(&format!(
                "  {}{}  run {}  {}: {}\n",
                if i["shadow"].as_bool() == Some(true) {
                    "[shadow] "
                } else {
                    ""
                },
                i["scope"].as_str().unwrap_or(""),
                i["run_id"].as_str().unwrap_or(""),
                i["kind"].as_str().unwrap_or("").replace('_', " "),
                i["what"].as_str().unwrap_or(""),
            ));
        }
    }
    out.push_str("Money is an upper bound: each refused call's worst case, not a proven saving. A block means the call broke a rule, not that it was an attack.\n");
    out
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
    let e = &v["egress"];
    if e["calls"].as_u64().unwrap_or(0) > 0 {
        line(
            &mut out,
            format!(
                "Post-quantum key exchange: {} of {} calls that reached a provider ({}%)",
                e["post_quantum_calls"], e["calls"], e["post_quantum_percent"]
            ),
        );
        for h in e["by_host"].as_array().into_iter().flatten() {
            let groups: Vec<String> = h["key_exchange"]
                .as_object()
                .map(|m| m.iter().map(|(k, n)| format!("{k} ×{n}")).collect())
                .unwrap_or_default();
            line(
                &mut out,
                format!(
                    "  {}: {} of {} ({}%), {}",
                    h["host"].as_str().unwrap_or(""),
                    h["post_quantum_calls"],
                    h["calls"],
                    h["post_quantum_percent"],
                    groups.join(", ")
                ),
            );
        }
    }
    out.push('\n');
    out.push_str(&render_saves(v));
    out
}

// ---------------------------------------------------------------- run timeline / log reader

/// One tool's aggregated results in a run report.
#[derive(Default)]
struct ToolStat {
    calls: u64,
    blocked: u64,
    approved: u64,
    observed_roundtrip_ms: Vec<f64>,
}

fn pct4(v: &mut [f64]) -> Value {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let at = |p: f64| -> Option<f64> {
        (!v.is_empty()).then(|| {
            let i = ((v.len() as f64 - 1.0) * p).round() as usize;
            (v[i] * 1000.0).round() / 1000.0
        })
    };
    json!({"count": v.len(), "p50": at(0.5), "p95": at(0.95)})
}

/// A rich, per-run timeline assembled from the journal for a log reader:
/// model calls, gateway latency, checked tool calls with observed roundtrip
/// time, approvals, refusals and other things that deserve attention.
pub fn build_run(rows: &[Row], approvals: &[crate::journal::ApprovalRow], run_id: &str) -> Value {
    let mut run_rows: Vec<&Row> = rows.iter().filter(|r| r.run_id == run_id).collect();
    run_rows.sort_by_key(|r| (r.started_ms, r.id));
    let started_ms = run_rows
        .iter()
        .map(|r| r.started_ms)
        .chain(approvals.iter().map(|a| a.requested_at_ms))
        .min()
        .unwrap_or(0);
    let finished_ms = run_rows
        .iter()
        .filter_map(|r| r.finished_ms)
        .max()
        .or_else(|| approvals.iter().filter_map(|a| a.decided_at_ms).max())
        .unwrap_or(started_ms);

    let mut timeline: Vec<Value> = Vec::new();
    let mut attention: Vec<Value> = Vec::new();
    let mut tools: BTreeMap<String, ToolStat> = BTreeMap::new();
    let mut verdicts: BTreeMap<String, u64> = BTreeMap::new();
    let mut tool_verdicts: BTreeMap<String, u64> = BTreeMap::new();
    let mut model_ms = Vec::new();
    let mut overhead_ms = Vec::new();
    let mut ttfb_ms = Vec::new();
    let mut scopes = std::collections::BTreeSet::new();
    let mut agents = std::collections::BTreeSet::new();
    let mut root_parent: Option<String> = None;
    let mut cost_micros = 0u64;
    let (mut input_tokens, mut cached_tokens, mut output_tokens) = (0u64, 0u64, 0u64);
    let mut unfinished = 0u64;

    let note_attention =
        |attention: &mut Vec<Value>, at_ms: u64, severity: &str, kind: &str, message: String| {
            attention.push(json!({
                "at_ms": at_ms,
                "offset_ms": at_ms.saturating_sub(started_ms),
                "severity": severity,
                "kind": kind,
                "message": message,
            }));
        };

    for (idx, row) in run_rows.iter().enumerate() {
        scopes.insert(row.scope.clone());
        *verdicts.entry(row.verdict.clone()).or_default() += 1;
        if let Some(tv) = &row.tool_verdict {
            *tool_verdicts.entry(tv.clone()).or_default() += 1;
        }
        let cost = row.cost_micros.unwrap_or(0);
        cost_micros += cost;
        input_tokens += row.input_tokens.unwrap_or(0);
        cached_tokens += row.cached_tokens.unwrap_or(0);
        output_tokens += row.output_tokens.unwrap_or(0);
        overhead_ms.push(row.overhead_us as f64 / 1000.0);
        if let Some(t) = row.ttfb_ms {
            ttfb_ms.push(t as f64);
        }
        let duration_ms = row.finished_ms.map(|f| f.saturating_sub(row.started_ms));
        if let Some(d) = duration_ms {
            model_ms.push(d as f64);
        } else {
            unfinished += 1;
        }

        let next_start = run_rows
            .get(idx + 1)
            .map(|r| r.started_ms)
            .filter(|n| row.finished_ms.is_some_and(|f| *n >= f));
        let row_detail: Option<Value> = row
            .detail
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let row_agent = row_detail
            .as_ref()
            .and_then(|d| d.get("agent"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let row_parent = row_detail
            .as_ref()
            .and_then(|d| d.get("parent_run"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let row_caller = row_detail
            .as_ref()
            .and_then(|d| d.get("caller"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let row_span = row_detail
            .as_ref()
            .and_then(|d| d.get("span_id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let row_delegation = row_detail
            .as_ref()
            .and_then(|d| d.get("delegation_id"))
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(a) = &row_agent {
            agents.insert(a.clone());
        }
        if let Some(p) = &row_parent {
            let _ = root_parent.get_or_insert_with(|| p.clone());
        }
        let findings: Vec<Value> = row
            .tool_detail
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let mut tool_events = Vec::new();
        for f in &findings {
            let tool = f
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            let rule = f
                .get("rule")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            let blocked = f.get("blocked").and_then(Value::as_bool).unwrap_or(false);
            let message = f
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let call_id = f
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let class = f.get("class").and_then(Value::as_str).map(str::to_string);
            let approval = f.get("approval").cloned();
            let approval_status = approval
                .as_ref()
                .and_then(|a| a.get("status"))
                .and_then(Value::as_str);
            let observed = if !blocked && approval_status != Some("denied") {
                next_start.and_then(|n| {
                    row.finished_ms
                        .map(|f| n.saturating_sub(f) as f64)
                        .filter(|gap| *gap > 0.0)
                })
            } else {
                None
            };
            let stat = tools.entry(tool.clone()).or_default();
            stat.calls += 1;
            if blocked {
                stat.blocked += 1;
            }
            if approval_status == Some("approved") {
                stat.approved += 1;
            }
            if let Some(gap) = observed {
                stat.observed_roundtrip_ms.push(gap);
            }
            let at_ms = row.finished_ms.unwrap_or(row.started_ms);
            let mut ev = json!({
                "at_ms": at_ms,
                "offset_ms": at_ms.saturating_sub(started_ms),
                "type": "tool_call",
                "tool": tool,
                "call_id": call_id,
                "rule": rule,
                "blocked": blocked,
                "message": message,
                "observed_tool_roundtrip_ms": observed,
            });
            if let Some(c) = class {
                ev["class"] = json!(c);
            }
            if let Some(a) = &row_agent {
                ev["agent"] = json!(a);
            }
            if let Some(p) = &row_parent {
                ev["parent_run"] = json!(p);
            }
            if let Some(c) = &row_caller {
                ev["caller"] = json!(c);
            }
            if let Some(s) = &row_span {
                ev["span_id"] = json!(s);
            }
            if let Some(d) = &row_delegation {
                ev["delegation_id"] = json!(d);
            }
            if let Some(a) = approval.clone() {
                ev["approval"] = a;
            }
            tool_events.push(ev.clone());
            timeline.push(ev);

            if rule != "ok" && rule != "incomplete" {
                if blocked {
                    note_attention(
                        &mut attention,
                        at_ms,
                        "danger",
                        "tool_blocked",
                        format!("tool {tool} blocked ({rule}): {message}"),
                    );
                } else if let Some(status) = approval_status {
                    if status != "approved" {
                        let by = approval
                            .as_ref()
                            .and_then(|a| a.get("by"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let reason = approval
                            .as_ref()
                            .and_then(|a| a.get("reason"))
                            .and_then(Value::as_str)
                            .unwrap_or(&message);
                        note_attention(
                            &mut attention,
                            at_ms,
                            "danger",
                            "approval_not_granted",
                            format!("tool {tool} approval {status} by {by}: {reason}"),
                        );
                    }
                }
            } else if blocked {
                note_attention(
                    &mut attention,
                    at_ms,
                    "danger",
                    "tool_blocked",
                    format!("tool {tool} blocked: {message}"),
                );
            }
            if rule == "incomplete" {
                note_attention(
                    &mut attention,
                    at_ms,
                    "warning",
                    "incomplete_tool_call",
                    format!("tool {tool} call wasn't complete: {message}"),
                );
            }
        }

        let mut event = json!({
            "at_ms": row.started_ms,
            "offset_ms": row.started_ms.saturating_sub(started_ms),
            "type": "model_call",
            "call_id": row.id,
            "endpoint": row.endpoint,
            "model": row.model,
            "stream": row.stream,
            "mode": row.mode,
            "verdict": row.verdict,
            "status": row.status,
            "cost_usd": cost as f64 / 1_000_000.0,
            "input_tokens": row.input_tokens,
            "cached_tokens": row.cached_tokens,
            "output_tokens": row.output_tokens,
            "duration_ms": duration_ms,
            "ttfb_ms": row.ttfb_ms,
            "gateway_overhead_ms": (row.overhead_us as f64 / 1000.0 * 1000.0).round() / 1000.0,
            "tool_calls": tool_events.len(),
            "net_note": row.note,
            "agent": row_agent,
            "parent_run": row_parent,
            "caller": row_caller,
            "span_id": row_span,
            "delegation_id": row_delegation,
        });
        if let Some(host) = &row.upstream_host {
            event["upstream_host"] = json!(host);
        }
        if let Some(egress) = &row.egress {
            event["egress"] = json!(egress);
        }
        timeline.push(event);

        if row.verdict != "ok" && row.verdict != "unmetered" {
            let severity = if row.verdict.starts_with("would_") {
                "warning"
            } else {
                "danger"
            };
            note_attention(
                &mut attention,
                row.started_ms,
                severity,
                "model_verdict",
                format!(
                    "model call {} ({}) status {}: {}",
                    row.verdict,
                    row.model.as_deref().unwrap_or("?"),
                    row.status.unwrap_or(0),
                    row.note.as_deref().unwrap_or("")
                ),
            );
        } else if row.status.is_some_and(|s| s >= 400) {
            note_attention(
                &mut attention,
                row.started_ms,
                "danger",
                "provider_error",
                format!("model call returned HTTP {}", row.status.unwrap_or(0)),
            );
        }
        if row.finished_ms.is_none() {
            note_attention(
                &mut attention,
                row.started_ms,
                "warning",
                "unfinished_call",
                format!("model call {} never finished in the journal", row.id),
            );
        }
        if row.egress.as_deref() == Some("not_pq") {
            note_attention(
                &mut attention,
                row.started_ms,
                "warning",
                "egress_not_pq",
                "provider connection did not use post-quantum key exchange".into(),
            );
        }
        if let Some(detail) = row
            .detail
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        {
            if let Some(unmatched) = detail.get("unmatched_results").and_then(Value::as_array) {
                if !unmatched.is_empty() {
                    note_attention(
                        &mut attention,
                        row.started_ms,
                        "warning",
                        "unmatched_tool_results",
                        format!(
                            "tool results for calls this gateway never sent counted as untrusted: {}",
                            unmatched
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    );
                }
            }
            if let Some(reason) = detail
                .get("previous_response_unresolved")
                .and_then(Value::as_str)
            {
                note_attention(
                    &mut attention,
                    row.started_ms,
                    "warning",
                    "previous_response_unresolved",
                    format!(
                        "Responses continuation couldn't be resolved ({reason}); its stored context and labels aren't visible to the gateway"
                    ),
                );
            }
        }
    }

    let mut approval_list = Vec::new();
    for a in approvals {
        let wait_ms = a.decided_at_ms.map(|d| d.saturating_sub(a.requested_at_ms));
        approval_list.push(json!({
            "id": a.id,
            "digest": a.digest,
            "tool": a.tool,
            "arguments": a.arguments,
            "reason": a.reason,
            "labels": a.labels,
            "status": a.status,
            "by": a.by,
            "decision_reason": a.decision_reason,
            "requested_at_ms": a.requested_at_ms,
            "expires_at_ms": a.expires_at_ms,
            "decided_at_ms": a.decided_at_ms,
            "wait_ms": wait_ms,
            "consumed_ms": a.consumed_ms,
        }));
        timeline.push(json!({
            "at_ms": a.requested_at_ms,
            "offset_ms": a.requested_at_ms.saturating_sub(started_ms),
            "type": "approval_requested",
            "id": a.id,
            "tool": a.tool,
            "arguments": a.arguments,
            "reason": a.reason,
            "expires_at_ms": a.expires_at_ms,
        }));
        if let Some(decided) = a.decided_at_ms {
            timeline.push(json!({
                "at_ms": decided,
                "offset_ms": decided.saturating_sub(started_ms),
                "type": "approval_decided",
                "id": a.id,
                "tool": a.tool,
                "status": a.status,
                "by": a.by,
                "reason": a.decision_reason,
                "wait_ms": wait_ms,
            }));
        }
        if a.status != "approved" && a.status != "pending" {
            note_attention(
                &mut attention,
                a.decided_at_ms.unwrap_or(a.requested_at_ms),
                "danger",
                "approval_not_granted",
                format!(
                    "approval {} for {} was {}: {}",
                    a.id,
                    a.tool,
                    a.status,
                    a.decision_reason.as_deref().unwrap_or("no reason recorded")
                ),
            );
        } else if a.status == "pending" && a.expires_at_ms > crate::server::now_ms() {
            note_attention(
                &mut attention,
                a.requested_at_ms,
                "warning",
                "approval_pending",
                format!("approval {} for {} is still pending", a.id, a.tool),
            );
        }
    }
    timeline.sort_by_key(|e| e["at_ms"].as_u64().unwrap_or(0));
    attention.sort_by_key(|e| e["at_ms"].as_u64().unwrap_or(0));

    let mut children: std::collections::BTreeMap<
        String,
        (u64, u64, std::collections::BTreeSet<String>, u64, u64),
    > = std::collections::BTreeMap::new();
    for r in rows {
        let Some(d) = r
            .detail
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        else {
            continue;
        };
        if d.get("parent_run").and_then(Value::as_str) != Some(run_id) {
            continue;
        }
        let entry = children.entry(r.run_id.clone()).or_insert((
            0,
            0,
            std::collections::BTreeSet::new(),
            r.started_ms,
            r.started_ms,
        ));
        entry.0 += 1;
        entry.1 += r.cost_micros.unwrap_or(0);
        if let Some(a) = d.get("agent").and_then(Value::as_str) {
            entry.2.insert(a.to_string());
        }
        entry.3 = entry.3.min(r.started_ms);
        entry.4 = entry.4.max(r.finished_ms.unwrap_or(r.started_ms));
    }
    let child_runs: Vec<Value> = children
        .into_iter()
        .map(
            |(child_id, (calls, cost, child_agents, started, finished))| {
                json!({
                    "run_id": child_id,
                    "agents": child_agents.into_iter().collect::<Vec<_>>(),
                    "calls": calls,
                    "cost_usd": cost as f64 / 1_000_000.0,
                    "started_ms": started,
                    "finished_ms": finished,
                })
            },
        )
        .collect();

    let tool_rows: Vec<Value> = tools
        .into_iter()
        .map(|(tool, mut s)| {
            json!({
                "tool": tool,
                "calls": s.calls,
                "blocked": s.blocked,
                "allowed": s.calls.saturating_sub(s.blocked),
                "approved": s.approved,
                "observed_roundtrip_ms": pct4(&mut s.observed_roundtrip_ms),
            })
        })
        .collect();

    json!({
        "run_id": run_id,
        "parent_run": root_parent,
        "agents": agents.into_iter().collect::<Vec<_>>(),
        "children": child_runs,
        "scopes": scopes.into_iter().collect::<Vec<_>>(),
        "started_ms": started_ms,
        "finished_ms": finished_ms,
        "duration_ms": finished_ms.saturating_sub(started_ms),
        "status": if unfinished > 0 { "unfinished" } else { "completed" },
        "calls": run_rows.len(),
        "cost_usd": cost_micros as f64 / 1_000_000.0,
        "tokens": {"input": input_tokens, "cached_input": cached_tokens, "output": output_tokens},
        "model_verdicts": verdicts,
        "tool_verdicts": tool_verdicts,
        "latency_ms": {
            "model_call": pct4(&mut model_ms),
            "gateway_overhead": pct4(&mut overhead_ms),
            "provider_ttfb": pct4(&mut ttfb_ms),
        },
        "tools": tool_rows,
        "approvals": approval_list,
        "attention": attention,
        "timeline": timeline,
    })
}

/// Plain-text rendering of `build_run` for the CLI log reader.
pub fn render_run(v: &Value) -> String {
    let mut out = String::new();
    let sv = |v: &Value| v.as_str().unwrap_or("").to_string();
    out.push_str(&format!("Run {}\n", v["run_id"].as_str().unwrap_or("?")));
    let scopes = v["scopes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!(
        "Scope: {scopes} | {} model call(s) | ${:.6} | {} ms | {}\n",
        v["calls"],
        v["cost_usd"].as_f64().unwrap_or(0.0),
        v["duration_ms"],
        v["status"].as_str().unwrap_or("?")
    ));
    if let Some(parent) = v["parent_run"].as_str() {
        out.push_str(&format!("Parent run: {parent}\n"));
    }
    let agents = v["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    if !agents.is_empty() {
        out.push_str(&format!("Agents: {}\n", agents.join(", ")));
    }
    if let Some(children) = v["children"].as_array().filter(|c| !c.is_empty()) {
        out.push_str(&format!("Children ({})\n", children.len()));
        for child in children {
            let names = child["agents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!(
                "  {}: {} call(s), ${:.6}{}\n",
                child["run_id"].as_str().unwrap_or("?"),
                child["calls"],
                child["cost_usd"].as_f64().unwrap_or(0.0),
                if names.is_empty() {
                    String::new()
                } else {
                    format!(" [{names}]")
                }
            ));
        }
    }
    let map = |key: &str| {
        v[key]
            .as_object()
            .map(|m| {
                m.iter()
                    .map(|(k, n)| format!("{k}: {n}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    };
    let mv = map("model_verdicts");
    let tv = map("tool_verdicts");
    if !mv.is_empty() {
        out.push_str(&format!("Model verdicts: {mv}\n"));
    }
    if !tv.is_empty() {
        out.push_str(&format!("Tool verdicts: {tv}\n"));
    }
    let pct = |name: &str| {
        let l = &v["latency_ms"][name];
        format!(
            "{name}: count={} p50={}ms p95={}ms",
            l["count"], l["p50"], l["p95"]
        )
    };
    out.push_str(&format!(
        "Latency: {}; {}; {}\n",
        pct("model_call"),
        pct("gateway_overhead"),
        pct("provider_ttfb")
    ));
    out.push_str(&format!(
        "Tokens: in {} (cached {}), out {}\n",
        v["tokens"]["input"], v["tokens"]["cached_input"], v["tokens"]["output"]
    ));

    let attention = v["attention"].as_array().cloned().unwrap_or_default();
    out.push_str(&format!("\nAttention ({})\n", attention.len()));
    if attention.is_empty() {
        out.push_str("  none\n");
    }
    for a in attention {
        out.push_str(&format!(
            "  +{:.3}s [{}] {}: {}\n",
            a["offset_ms"].as_u64().unwrap_or(0) as f64 / 1000.0,
            a["severity"].as_str().unwrap_or("?"),
            a["kind"].as_str().unwrap_or("?"),
            a["message"].as_str().unwrap_or("")
        ));
    }

    let tools = v["tools"].as_array().cloned().unwrap_or_default();
    out.push_str(&format!("\nTool calls ({})\n", tools.len()));
    if tools.is_empty() {
        out.push_str("  none\n");
    }
    for t in tools {
        let r = &t["observed_roundtrip_ms"];
        let observed = if r["count"].as_u64().unwrap_or(0) == 0 {
            "n/a".to_string()
        } else {
            format!("p50={}ms p95={}ms", r["p50"], r["p95"])
        };
        out.push_str(&format!(
            "  {}: calls={} blocked={} allowed={} approved={} | observed roundtrip {} (n={})\n",
            sv(&t["tool"]),
            t["calls"],
            t["blocked"],
            t["allowed"],
            t["approved"],
            observed,
            r["count"]
        ));
    }

    let approvals = v["approvals"].as_array().cloned().unwrap_or_default();
    out.push_str(&format!("\nApprovals ({})\n", approvals.len()));
    if approvals.is_empty() {
        out.push_str("  none\n");
    }
    for a in approvals {
        out.push_str(&format!(
            "  {} {} {} -> {} by {} wait={}ms reason={}\n",
            sv(&a["id"]),
            sv(&a["tool"]),
            a["arguments"],
            sv(&a["status"]),
            sv(&a["by"]),
            a["wait_ms"],
            sv(&a["decision_reason"])
        ));
    }

    let timeline = v["timeline"].as_array().cloned().unwrap_or_default();
    out.push_str(&format!("\nTimeline ({})\n", timeline.len()));
    for e in timeline {
        let offset = e["offset_ms"].as_u64().unwrap_or(0) as f64 / 1000.0;
        match e["type"].as_str().unwrap_or("") {
            "model_call" => {
                out.push_str(&format!(
                    "  +{offset:.3}s model_call {} {} status={} verdict={} duration={}ms overhead={}ms cost=${:.6} tools={}\n",
                    sv(&e["endpoint"]), sv(&e["model"]), e["status"], sv(&e["verdict"]),
                    e["duration_ms"], e["gateway_overhead_ms"], e["cost_usd"].as_f64().unwrap_or(0.0), e["tool_calls"]
                ));
                if let Some(note) = e["net_note"].as_str().filter(|s| !s.is_empty()) {
                    out.push_str(&format!("    note: {note}\n"));
                }
            }
            "tool_call" => {
                let approval = e["approval"]["status"]
                    .as_str()
                    .map(|s| format!(" approval={s}"))
                    .unwrap_or_default();
                let observed = e["observed_tool_roundtrip_ms"]
                    .as_f64()
                    .map(|ms| format!(" observed_roundtrip={ms}ms"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "  +{offset:.3}s tool_call {} rule={} blocked={}{}{} {}\n",
                    sv(&e["tool"]),
                    sv(&e["rule"]),
                    e["blocked"],
                    approval,
                    observed,
                    e["message"].as_str().unwrap_or("")
                ));
            }
            "approval_requested" => {
                out.push_str(&format!(
                    "  +{offset:.3}s approval_requested {} for {} {}\n",
                    sv(&e["id"]),
                    sv(&e["tool"]),
                    e["arguments"]
                ));
            }
            "approval_decided" => {
                out.push_str(&format!(
                    "  +{offset:.3}s approval_decided {} for {} -> {} by {} wait={}ms\n",
                    sv(&e["id"]),
                    sv(&e["tool"]),
                    sv(&e["status"]),
                    sv(&e["by"]),
                    e["wait_ms"]
                ));
            }
            other => out.push_str(&format!("  +{offset:.3}s {other} {e}\n")),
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
