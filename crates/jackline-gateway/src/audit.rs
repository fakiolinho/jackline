//! `jackline-gateway audit export`: policy-version history and admin audit
//! actions in a time window, with journal verification, for compliance and
//! SIEM/WORM workflows. Read-only: opens the journal with `open_read_only`.

use std::fmt::Write as _;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::evidence;
use crate::journal::Journal;

/// The export's format, so a reader can tell what it's looking at.
pub const FORMAT: &str = "jackline-audit-evidence/1";

/// A half-open time window `[from_ms, to_ms)`.
pub struct Window {
    pub from_ms: u64,
    pub to_ms: u64,
}

/// Build the audit evidence JSON for a journal window.
pub fn build(journal: &Journal, w: &Window, generated_ms: u64) -> Result<Value> {
    if w.from_ms >= w.to_ms {
        bail!("--from must be before --to");
    }
    let problems = journal.verify()?;
    let intact = problems.is_empty();
    let policy_versions = journal.policy_history_between(w.from_ms, w.to_ms)?;
    let admin_audit = journal.admin_audit_between(w.from_ms, w.to_ms)?;
    let current_policy_version = journal.latest_policy_version()?;
    Ok(json!({
        "type": FORMAT,
        "version": 1,
        "generated_at_ms": generated_ms,
        "window": {
            "from_ms": w.from_ms,
            "to_ms": w.to_ms,
            "from": evidence::format_time(w.from_ms),
            "to": evidence::format_time(w.to_ms),
        },
        "current_policy_version": current_policy_version,
        "journal": {
            "intact": intact,
            "problems": problems,
        },
        "policy_versions": policy_versions,
        "admin_audit": admin_audit,
        "counts": {
            "policy_versions": policy_versions.len(),
            "admin_audit": admin_audit.len(),
        },
    }))
}

/// Render one JSON object per line for SIEM/log ingestion.
pub fn render_jsonl(v: &Value) -> String {
    let mut out = String::new();
    let generated = v["generated_at_ms"].as_u64().unwrap_or(0);
    let window = &v["window"];
    for row in v["policy_versions"].as_array().cloned().unwrap_or_default() {
        let event = json!({
            "type": "jackline.audit",
            "version": 1,
            "kind": "policy_version",
            "generated_at_ms": generated,
            "window_from_ms": window["from_ms"],
            "window_to_ms": window["to_ms"],
            "at_ms": row["recorded_ms"],
            "policy_version": row["version"],
            "journal_intact": v["journal"]["intact"],
        });
        out.push_str(&serde_json::to_string(&event).unwrap_or_default());
        out.push('\n');
    }
    for row in v["admin_audit"].as_array().cloned().unwrap_or_default() {
        let event = json!({
            "type": "jackline.audit",
            "version": 1,
            "kind": "admin_action",
            "generated_at_ms": generated,
            "window_from_ms": window["from_ms"],
            "window_to_ms": window["to_ms"],
            "at_ms": row["at_ms"],
            "actor": row["actor"],
            "role": row["role"],
            "action": row["action"],
            "target": row["target"],
            "detail": row["detail"],
            "journal_intact": v["journal"]["intact"],
        });
        out.push_str(&serde_json::to_string(&event).unwrap_or_default());
        out.push('\n');
    }
    out
}

/// Render the export as a short human-readable report.
pub fn render_text(v: &Value) -> String {
    let mut out = String::new();
    let window = &v["window"];
    let _ = writeln!(
        out,
        "Jackline audit evidence ({FORMAT})\nWindow: {} to {}\nJournal chains: {}\nCurrent policy version: {}",
        window["from"].as_str().unwrap_or("?"),
        window["to"].as_str().unwrap_or("?"),
        if v["journal"]["intact"].as_bool() == Some(true) {
            "intact"
        } else {
            "PROBLEMS"
        },
        v["current_policy_version"].as_str().unwrap_or("none"),
    );
    let versions = v["policy_versions"].as_array().cloned().unwrap_or_default();
    let _ = writeln!(out, "Policy versions in window: {}", versions.len());
    for row in &versions {
        let _ = writeln!(
            out,
            "  {} {}",
            evidence::format_time(row["recorded_ms"].as_u64().unwrap_or(0)),
            row["version"].as_str().unwrap_or("?")
        );
    }
    let actions = v["admin_audit"].as_array().cloned().unwrap_or_default();
    let _ = writeln!(out, "Admin actions in window: {}", actions.len());
    for row in &actions {
        let target = row["target"].as_str().unwrap_or("-");
        let detail = row["detail"].as_str().unwrap_or("");
        let detail = if detail.is_empty() {
            String::new()
        } else {
            format!(" — {detail}")
        };
        let _ = writeln!(
            out,
            "  {} {} ({}) {} {}{detail}",
            evidence::format_time(row["at_ms"].as_u64().unwrap_or(0)),
            row["actor"].as_str().unwrap_or("?"),
            row["role"].as_str().unwrap_or("?"),
            row["action"].as_str().unwrap_or("?"),
            target,
        );
    }
    out
}
