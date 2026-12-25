//! Pre-rollout policy simulation over a gateway journal.
//!
//! Re-evaluates the tool calls a gateway recorded against a candidate config
//! without forwarding anything. When the journal kept full payloads, the
//! recorded tool arguments are recovered from the response so argument and
//! shell rules are checked too; otherwise grant, trust and data-flow rules are
//! checked from recorded metadata and argument rules are reported as partial.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::config::Config;
use crate::evidence;
use crate::journal::Journal;
use crate::policy::Policy;
use crate::scope::Scope;

/// The simulation's format identifier.
pub const FORMAT: &str = "jackline-policy-simulation/1";

/// What to simulate: calls that started in `[from_ms, to_ms)`, in a scope.
pub struct Window {
    pub from_ms: u64,
    pub to_ms: u64,
    pub scope: Option<String>,
}

#[derive(Debug, Clone)]
struct ExtractedCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
struct StreamState {
    chat: BTreeMap<(u64, u64), ExtractedCall>,
    anthropic: BTreeMap<u64, ExtractedCall>,
    interactions: BTreeMap<u64, ExtractedCall>,
}

fn string_field(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn args_field(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => "{}".to_string(),
        Some(other) => other.to_string(),
    }
}

fn push_call(out: &mut Vec<ExtractedCall>, id: String, name: String, arguments: String) {
    if name.is_empty() {
        return;
    }
    out.push(ExtractedCall {
        id,
        name,
        arguments: if arguments.is_empty() {
            "{}".to_string()
        } else {
            arguments
        },
    });
}

fn collect_json_calls(v: &Value, endpoint: &str, out: &mut Vec<ExtractedCall>) {
    match endpoint {
        "responses" => {
            for item in v
                .get("output")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if item.get("type").and_then(Value::as_str) != Some("function_call") {
                    continue;
                }
                let mut id = string_field(item, "call_id");
                if id.is_empty() {
                    id = string_field(item, "id");
                }
                push_call(
                    out,
                    id,
                    string_field(item, "name"),
                    args_field(item, "arguments"),
                );
            }
        }
        "chat_completions" => {
            for choice in v
                .get("choices")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                for call in choice
                    .pointer("/message/tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let id = string_field(call, "id");
                    let name = call
                        .pointer("/function/name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let args = call
                        .pointer("/function/arguments")
                        .map(|a| match a {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_else(|| "{}".into());
                    push_call(out, id, name, args);
                }
            }
        }
        "messages" => {
            for block in v
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                    continue;
                }
                push_call(
                    out,
                    string_field(block, "id"),
                    string_field(block, "name"),
                    args_field(block, "input"),
                );
            }
        }
        "gemini" => {
            if let Some(items) = v.as_array() {
                for item in items {
                    collect_json_calls(item, endpoint, out);
                }
            }
            for cand in v
                .get("candidates")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                for part in cand
                    .pointer("/content/parts")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(call) = part.get("functionCall") else {
                        continue;
                    };
                    let name = string_field(call, "name");
                    let mut id = string_field(call, "id");
                    if id.is_empty() {
                        id = name.clone();
                    }
                    push_call(out, id, name, args_field(call, "args"));
                }
            }
        }
        "gemini_interactions" => {
            if let Some(interaction) = v.get("interaction") {
                collect_json_calls(interaction, endpoint, out);
            }
            for step in v
                .get("steps")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if step.get("type").and_then(Value::as_str) != Some("function_call") {
                    continue;
                }
                push_call(
                    out,
                    string_field(step, "id"),
                    string_field(step, "name"),
                    args_field(step, "arguments"),
                );
            }
            if let Some(step) = v.get("step") {
                if step.get("type").and_then(Value::as_str) == Some("function_call") {
                    push_call(
                        out,
                        string_field(step, "id"),
                        string_field(step, "name"),
                        args_field(step, "arguments"),
                    );
                }
            }
        }
        "bedrock" => {
            for block in v
                .pointer("/output/message/content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(call) = block.get("toolUse") else {
                    continue;
                };
                push_call(
                    out,
                    string_field(call, "toolUseId"),
                    string_field(call, "name"),
                    args_field(call, "input"),
                );
            }
        }
        _ => {}
    }
}

fn stream_event(v: &Value, endpoint: &str, out: &mut Vec<ExtractedCall>, state: &mut StreamState) {
    match endpoint {
        "responses" => {
            let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
            if ty == "response.output_item.done" {
                if let Some(item) = v.get("item") {
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        let mut id = string_field(item, "call_id");
                        if id.is_empty() {
                            id = string_field(item, "id");
                        }
                        push_call(
                            out,
                            id,
                            string_field(item, "name"),
                            args_field(item, "arguments"),
                        );
                    }
                }
            } else if ty == "response.completed" || ty == "response.incomplete" {
                if let Some(response) = v.get("response") {
                    collect_json_calls(response, endpoint, out);
                }
            }
        }
        "chat_completions" => {
            for (ci, choice) in v
                .get("choices")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                for (ti, call) in choice
                    .pointer("/delta/tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let idx = call
                        .get("index")
                        .and_then(Value::as_u64)
                        .unwrap_or(ti as u64);
                    let entry =
                        state
                            .chat
                            .entry((ci as u64, idx))
                            .or_insert_with(|| ExtractedCall {
                                id: String::new(),
                                name: String::new(),
                                arguments: String::new(),
                            });
                    let id = string_field(call, "id");
                    if !id.is_empty() {
                        entry.id = id;
                    }
                    let name = call
                        .pointer("/function/name")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !name.is_empty() {
                        entry.name.push_str(name);
                    }
                    let args = call
                        .pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    entry.arguments.push_str(args);
                }
            }
        }
        "messages" => {
            let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
            let index = v.get("index").and_then(Value::as_u64).unwrap_or(0);
            if ty == "content_block_start" {
                if let Some(block) = v.get("content_block") {
                    if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                        state.anthropic.insert(
                            index,
                            ExtractedCall {
                                id: string_field(block, "id"),
                                name: string_field(block, "name"),
                                arguments: String::new(),
                            },
                        );
                    }
                }
            } else if ty == "content_block_delta" {
                if v.pointer("/delta/type").and_then(Value::as_str) == Some("input_json_delta") {
                    let part = v
                        .pointer("/delta/partial_json")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if let Some(entry) = state.anthropic.get_mut(&index) {
                        entry.arguments.push_str(part);
                    }
                }
            } else if ty == "content_block_stop" {
                if let Some(call) = state.anthropic.remove(&index) {
                    push_call(out, call.id, call.name, call.arguments);
                }
            }
        }
        "gemini" => collect_json_calls(v, endpoint, out),
        "gemini_interactions" => {
            let ty = v.get("event_type").and_then(Value::as_str).unwrap_or("");
            let index = v.get("index").and_then(Value::as_u64).unwrap_or(0);
            if ty == "step.start" {
                if let Some(step) = v.get("step") {
                    if step.get("type").and_then(Value::as_str) == Some("function_call") {
                        let mut args = args_field(step, "arguments");
                        if args == "{}" {
                            args.clear();
                        }
                        state.interactions.insert(
                            index,
                            ExtractedCall {
                                id: string_field(step, "id"),
                                name: string_field(step, "name"),
                                arguments: args,
                            },
                        );
                    }
                }
            } else if ty == "step.delta" {
                if v.pointer("/delta/type").and_then(Value::as_str) == Some("arguments_delta") {
                    let part = v
                        .pointer("/delta/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if let Some(entry) = state.interactions.get_mut(&index) {
                        entry.arguments.push_str(part);
                    }
                }
            } else if ty == "step.stop" {
                if let Some(call) = state.interactions.remove(&index) {
                    push_call(out, call.id, call.name, call.arguments);
                }
            } else if ty == "interaction.completed" {
                if let Some(interaction) = v.get("interaction") {
                    collect_json_calls(interaction, endpoint, out);
                }
            }
        }
        _ => {}
    }
}

fn extract_calls(endpoint: &str, text: &str) -> Vec<ExtractedCall> {
    let mut out = Vec::new();
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        collect_json_calls(&v, endpoint, &mut out);
    } else {
        let mut state = StreamState::default();
        for line in text.lines() {
            let line = line.trim_start();
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(data) {
                stream_event(&v, endpoint, &mut out, &mut state);
            }
        }
        let mut flushed: Vec<(u64, u64, ExtractedCall)> = state
            .chat
            .into_iter()
            .map(|((ci, ti), c)| (ci, ti, c))
            .collect();
        flushed.sort_by_key(|(ci, ti, _)| (*ci, *ti));
        for (_, _, call) in flushed {
            push_call(&mut out, call.id, call.name, call.arguments);
        }
        let mut anthropic: Vec<(u64, ExtractedCall)> = state.anthropic.into_iter().collect();
        anthropic.sort_by_key(|(i, _)| *i);
        for (_, call) in anthropic {
            push_call(&mut out, call.id, call.name, call.arguments);
        }
        let mut interactions: Vec<(u64, ExtractedCall)> = state.interactions.into_iter().collect();
        interactions.sort_by_key(|(i, _)| *i);
        for (_, call) in interactions {
            push_call(&mut out, call.id, call.name, call.arguments);
        }
    }
    // SSE responses can repeat the completed output after output_item.done.
    // Deduplicate only by non-empty call id, so two distinct calls with the
    // same name/arguments are never collapsed into one.
    let mut seen_ids = BTreeSet::new();
    out.retain(|c| c.id.is_empty() || seen_ids.insert(c.id.clone()));
    out
}

fn recorded_decision(finding: &Value) -> &'static str {
    if finding.get("rule").and_then(Value::as_str) == Some("ok") {
        "allow"
    } else if finding
        .get("approval")
        .map(Value::is_object)
        .unwrap_or(false)
    {
        "approval"
    } else {
        "refuse"
    }
}

fn candidate_decision(
    policy: &Policy,
    tool: &str,
    args: Option<&str>,
    labels: &BTreeSet<String>,
) -> (String, Option<String>, String, bool) {
    let (check, args_checked) = policy.check_simulated(tool, args, labels);
    match check {
        Ok(()) => ("allow".to_string(), None, String::new(), args_checked),
        Err(v) => {
            let decision = if v.approval { "approval" } else { "refuse" };
            (
                decision.to_string(),
                Some(v.rule.to_string()),
                v.message,
                args_checked,
            )
        }
    }
}

fn bump(map: &mut BTreeMap<String, u64>, key: &str) {
    *map.entry(key.to_string()).or_default() += 1;
}

/// Build the simulation report for the candidate config.
pub fn simulate(
    journal: &Journal,
    candidate: &Config,
    w: &Window,
    generated_ms: u64,
) -> Result<Value> {
    if w.from_ms >= w.to_ms {
        bail!("--from must be before --to");
    }
    let rows = journal.rows_between(w.from_ms, w.to_ms)?;
    let mut recorded: BTreeMap<String, u64> = BTreeMap::new();
    let mut candidate_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut candidate_rules: BTreeMap<String, u64> = BTreeMap::new();
    let mut changes = Vec::new();
    let mut runs: BTreeMap<String, Value> = BTreeMap::new();
    let mut calls_evaluated = 0u64;
    let mut partial_checks = 0u64;
    let mut newly_blocked = 0u64;
    let mut newly_approval = 0u64;
    let mut newly_allowed = 0u64;
    let mut other_changes = 0u64;
    let mut skipped_unknown_policy = 0u64;
    let mut skipped_no_policy = 0u64;

    for row in &rows {
        if !crate::report::in_scope(&row.scope, w.scope.as_deref()) {
            continue;
        }
        let Some(findings) = row
            .tool_detail
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.as_array().cloned())
        else {
            continue;
        };
        if findings.is_empty() {
            continue;
        }
        let detail: Value = row
            .detail
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let requested = detail.get("policy").and_then(Value::as_str);
        let scope = Scope::parse(&row.scope)?;
        let policy = match candidate.policies.select(requested, &scope) {
            Ok(Some(p)) => p,
            Ok(None) => {
                skipped_no_policy += findings.len() as u64;
                continue;
            }
            Err(_) => {
                skipped_unknown_policy += findings.len() as u64;
                continue;
            }
        };
        let labels: BTreeSet<String> = detail
            .get("labels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        let payload_calls = match journal.payload(row.id, "response") {
            Ok(Some(bytes)) => extract_calls(&row.endpoint, &String::from_utf8_lossy(&bytes)),
            _ => Vec::new(),
        };
        let mut used = vec![false; payload_calls.len()];
        let run_entry = runs.entry(row.run_id.clone()).or_insert_with(|| {
            json!({
                "run_id": row.run_id,
                "scope": row.scope,
                "calls": 0u64,
                "new_refusals": 0u64,
                "new_approvals": 0u64,
                "newly_allowed": 0u64,
            })
        });
        for finding in &findings {
            let tool = finding.get("tool").and_then(Value::as_str).unwrap_or("");
            if tool.is_empty() {
                continue;
            }
            let finding_id = finding.get("call_id").and_then(Value::as_str).unwrap_or("");
            let mut args: Option<String> = None;
            let mut matched_index = None;
            if !finding_id.is_empty() {
                if let Some((i, call)) = payload_calls
                    .iter()
                    .enumerate()
                    .find(|(i, c)| !used[*i] && c.id == finding_id)
                {
                    args = Some(call.arguments.clone());
                    matched_index = Some(i);
                }
            }
            if matched_index.is_none() && finding_id.is_empty() {
                // Only fall back to a same-named call when it is unambiguous;
                // attaching another call's arguments could misclassify a rule.
                let mut candidates = payload_calls
                    .iter()
                    .enumerate()
                    .filter(|(i, c)| !used[*i] && c.name == tool);
                if let Some((i, call)) = candidates.next() {
                    if candidates.next().is_none() {
                        args = Some(call.arguments.clone());
                        matched_index = Some(i);
                    }
                }
            }
            if let Some(i) = matched_index {
                used[i] = true;
            }
            let (decision, rule, message, args_checked) =
                candidate_decision(&policy, tool, args.as_deref(), &labels);
            let was = recorded_decision(finding).to_string();
            bump(&mut recorded, &was);
            bump(&mut candidate_counts, &decision);
            if let Some(rule) = &rule {
                bump(&mut candidate_rules, rule);
            } else {
                bump(&mut candidate_rules, "ok");
            }
            calls_evaluated += 1;
            if !args_checked {
                partial_checks += 1;
            }
            increment(run_entry, "calls");
            if decision != was {
                let kind = match (was.as_str(), decision.as_str()) {
                    ("allow", "refuse") => {
                        newly_blocked += 1;
                        increment(run_entry, "new_refusals");
                        "newly_blocked"
                    }
                    ("allow", "approval") => {
                        newly_approval += 1;
                        increment(run_entry, "new_approvals");
                        "newly_requires_approval"
                    }
                    ("refuse", "allow") | ("approval", "allow") => {
                        newly_allowed += 1;
                        increment(run_entry, "newly_allowed");
                        "newly_allowed"
                    }
                    _ => {
                        other_changes += 1;
                        if decision == "refuse" {
                            increment(run_entry, "new_refusals");
                        } else if decision == "approval" {
                            increment(run_entry, "new_approvals");
                        }
                        if was == "refuse" || was == "approval" {
                            increment(run_entry, "newly_allowed");
                        }
                        "changed"
                    }
                };
                changes.push(json!({
                    "kind": kind,
                    "run_id": row.run_id,
                    "call_id": row.id,
                    "scope": row.scope,
                    "tool": tool,
                    "tool_call_id": finding_id,
                    "recorded": was,
                    "recorded_rule": finding.get("rule").cloned().unwrap_or(Value::Null),
                    "candidate": decision,
                    "candidate_rule": rule,
                    "message": message,
                    "arguments_checked": args_checked,
                }));
            }
        }
    }

    let mut runs_with_new_refusals = Vec::new();
    let mut runs_with_new_approvals = Vec::new();
    for (run_id, run) in &runs {
        if run["new_refusals"].as_u64().unwrap_or(0) > 0 {
            runs_with_new_refusals.push(run_id.clone());
        }
        if run["new_approvals"].as_u64().unwrap_or(0) > 0 {
            runs_with_new_approvals.push(run_id.clone());
        }
    }
    Ok(json!({
        "type": FORMAT,
        "version": 1,
        "generated_at_ms": generated_ms,
        "candidate_version": candidate.policy_version,
        "window": {
            "from_ms": w.from_ms,
            "to_ms": w.to_ms,
            "from": evidence::format_time(w.from_ms),
            "to": evidence::format_time(w.to_ms),
            "scope": w.scope,
        },
        "summary": {
            "calls_evaluated": calls_evaluated,
            "runs_evaluated": runs.len(),
            "recorded": recorded,
            "candidate": candidate_counts,
            "candidate_rules": candidate_rules,
            "changes": changes.len(),
            "newly_blocked": newly_blocked,
            "newly_requiring_approval": newly_approval,
            "newly_allowed": newly_allowed,
            "other_changes": other_changes,
            "partial_checks": partial_checks,
            "skipped_unknown_policy_calls": skipped_unknown_policy,
            "skipped_no_policy_calls": skipped_no_policy,
            "runs_with_new_refusals": runs_with_new_refusals,
            "runs_with_new_approvals": runs_with_new_approvals,
        },
        "changes": changes,
        "runs": runs.into_values().collect::<Vec<_>>(),
    }))
}

fn increment(run: &mut Value, key: &str) {
    let n = run.get(key).and_then(Value::as_u64).unwrap_or(0);
    run[key] = json!(n + 1);
}

/// Render a short text report for a terminal.
pub fn render_text(v: &Value) -> String {
    let mut out = String::new();
    let s = &v["summary"];
    let window = &v["window"];
    let _ = writeln!(
        out,
        "policy simulation ({FORMAT})\ncandidate: {}\nwindow: {} to {}{}\ncalls: {} across {} runs",
        v["candidate_version"].as_str().unwrap_or("?"),
        window["from"].as_str().unwrap_or("?"),
        window["to"].as_str().unwrap_or("?"),
        window["scope"]
            .as_str()
            .map(|s| format!(" scope={s}"))
            .unwrap_or_default(),
        s["calls_evaluated"].as_u64().unwrap_or(0),
        s["runs_evaluated"].as_u64().unwrap_or(0),
    );
    let counts = |map: &Value| {
        format!(
            "allow={} approval={} refuse={}",
            map["allow"].as_u64().unwrap_or(0),
            map["approval"].as_u64().unwrap_or(0),
            map["refuse"].as_u64().unwrap_or(0),
        )
    };
    let _ = writeln!(out, "recorded:  {}", counts(&s["recorded"]));
    let _ = writeln!(out, "candidate: {}", counts(&s["candidate"]));
    let _ = writeln!(
        out,
        "changes: {} (newly_blocked={} newly_requiring_approval={} newly_allowed={} other={})",
        s["changes"].as_u64().unwrap_or(0),
        s["newly_blocked"].as_u64().unwrap_or(0),
        s["newly_requiring_approval"].as_u64().unwrap_or(0),
        s["newly_allowed"].as_u64().unwrap_or(0),
        s["other_changes"].as_u64().unwrap_or(0),
    );
    let partial = s["partial_checks"].as_u64().unwrap_or(0);
    if partial > 0 {
        let _ = writeln!(
            out,
            "partial checks: {partial} (full payloads absent; argument/shell rules were not checked)"
        );
    }
    let skipped = s["skipped_unknown_policy_calls"].as_u64().unwrap_or(0)
        + s["skipped_no_policy_calls"].as_u64().unwrap_or(0);
    if skipped > 0 {
        let _ = writeln!(
            out,
            "skipped calls: {skipped} (no matching candidate policy)"
        );
    }
    if let Some(runs) = s["runs_with_new_refusals"].as_array() {
        if !runs.is_empty() {
            let ids: Vec<&str> = runs.iter().filter_map(Value::as_str).collect();
            let _ = writeln!(out, "runs with new refusals: {}", ids.join(", "));
        }
    }
    if let Some(runs) = s["runs_with_new_approvals"].as_array() {
        if !runs.is_empty() {
            let ids: Vec<&str> = runs.iter().filter_map(Value::as_str).collect();
            let _ = writeln!(out, "runs needing a human: {}", ids.join(", "));
        }
    }
    let changes = v["changes"].as_array().cloned().unwrap_or_default();
    if !changes.is_empty() {
        let _ = writeln!(out, "changes:");
        for c in &changes {
            let message = c["message"].as_str().unwrap_or("");
            let message = if message.is_empty() {
                String::new()
            } else {
                format!(" ({message})")
            };
            let _ = writeln!(
                out,
                "  {} {}: {} -> {}{}{}",
                c["run_id"].as_str().unwrap_or("?"),
                c["tool"].as_str().unwrap_or("?"),
                c["recorded"].as_str().unwrap_or("?"),
                c["candidate"].as_str().unwrap_or("?"),
                c["candidate_rule"]
                    .as_str()
                    .map(|r| format!(" rule={r}"))
                    .unwrap_or_default(),
                message,
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_calls_from_json_and_sse_shapes() {
        let responses_json = json!({
            "output": [
                {"type": "function_call", "call_id": "c1", "name": "refund", "arguments": "{\"amount\":5}"}
            ]
        })
        .to_string();
        let calls = extract_calls("responses", &responses_json);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "refund");
        assert_eq!(calls[0].arguments, "{\"amount\":5}");

        let chat_sse = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"c2\",\"function\":{\"name\":\"send\",\"arguments\":\"{\\\"to\\\":\"}}]}}]}\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"a@b\\\"}\"}}]}}]}\n\ndata: [DONE]\n";
        let calls = extract_calls("chat_completions", chat_sse);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "c2");
        assert_eq!(calls[0].arguments, "{\"to\":\"a@b\"}");

        let anthropic_sse = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu1\",\"name\":\"refund\",\"input\":{}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"amount\\\":10}\"}}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n";
        let calls = extract_calls("messages", anthropic_sse);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "tu1");
        assert_eq!(calls[0].arguments, "{\"amount\":10}");
    }
}
