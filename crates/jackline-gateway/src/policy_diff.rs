//! Semantic diff of two gateway configs over the safety-relevant policy
//! fields. Used for review before promotion/deployment.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use anyhow::Result;
use serde_json::{json, Value};

use crate::config::{policy_version_from_text, semantic_policy_json};

/// Compare two gateway configs, returning versions and per-path changes.
pub fn diff(from_text: &str, to_text: &str) -> Result<Value> {
    let from = semantic_policy_json(from_text)?;
    let to = semantic_policy_json(to_text)?;
    let from_version = policy_version_from_text(from_text)?;
    let to_version = policy_version_from_text(to_text)?;
    let mut changes = Vec::new();
    diff_values("", &from, &to, &mut changes);
    Ok(json!({
        "from_version": from_version,
        "to_version": to_version,
        "changed": !changes.is_empty(),
        "changes": changes,
    }))
}

fn diff_values(path: &str, from: &Value, to: &Value, out: &mut Vec<Value>) {
    match (from, to) {
        (Value::Object(a), Value::Object(b)) => {
            let keys: BTreeSet<String> = a.keys().chain(b.keys()).cloned().collect();
            for key in keys {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match (a.get(&key), b.get(&key)) {
                    (Some(fa), Some(tb)) => diff_values(&child, fa, tb, out),
                    (Some(fa), None) => out.push(json!({
                        "path": child, "kind": "removed", "from": fa, "to": Value::Null
                    })),
                    (None, Some(tb)) => out.push(json!({
                        "path": child, "kind": "added", "from": Value::Null, "to": tb
                    })),
                    (None, None) => {}
                }
            }
        }
        _ if from != to => out.push(json!({
            "path": path, "kind": "changed", "from": from, "to": to
        })),
        _ => {}
    }
}

/// Render the diff as a short human-readable report.
pub fn render_text(v: &Value) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "policy diff\nfrom: {}\nto:   {}\nchanged: {}",
        v["from_version"].as_str().unwrap_or("?"),
        v["to_version"].as_str().unwrap_or("?"),
        v["changed"].as_bool().unwrap_or(false)
    );
    let changes = v["changes"].as_array().cloned().unwrap_or_default();
    if changes.is_empty() {
        let _ = writeln!(out, "no semantic policy changes");
    }
    for change in changes {
        let _ = writeln!(
            out,
            "  {} {}: {} -> {}",
            change["kind"].as_str().unwrap_or("changed"),
            change["path"].as_str().unwrap_or("?"),
            change["from"],
            change["to"]
        );
    }
    out
}
