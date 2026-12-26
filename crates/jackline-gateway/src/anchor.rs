//! Externally anchored run heads: export a signed manifest of every run's
//! head so deleting a whole run from the local journal is detectable, and
//! verify a journal against a stored anchor later.

use anyhow::{bail, Context, Result};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::evidence;
use crate::journal::Journal;

type HmacSha256 = Hmac<Sha256>;

/// The anchor format identifier.
pub const FORMAT: &str = "jackline-anchor/1";

fn sign(secret: &str, body: &[u8]) -> Result<String> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .context("anchor key can't be used for HMAC-SHA256")?;
    mac.update(body);
    Ok(hex::encode(mac.finalize().into_bytes()))
}

/// Build a signed anchor document for every run head in the journal.
pub fn export(journal: &Journal, secret: &str, generated_ms: u64) -> Result<Value> {
    let problems = journal.verify()?;
    if !problems.is_empty() {
        bail!(
            "refusing to anchor a journal that failed verification: {}",
            problems[0]
        );
    }
    let heads = journal.run_heads()?;
    if heads.iter().any(|h| h.signature_valid == Some(false)) {
        bail!("refusing to anchor a journal with an invalid run-head signature");
    }
    let runs: Vec<Value> = heads
        .into_iter()
        .map(|head| {
            json!({
                "run_id": head.run_id,
                "seq": head.seq,
                "hash": head.hash,
            })
        })
        .collect();
    let mut body = json!({
        "type": FORMAT,
        "version": 1,
        "generated_at_ms": generated_ms,
        "runs": runs,
    });
    let bytes = serde_json::to_vec(&body)?;
    body["signature"] = json!(sign(secret, &bytes)?);
    Ok(body)
}

/// Verify a signed anchor document against a journal and report missing,
/// mismatched and new runs. Returns a report; the caller decides how to exit.
pub fn verify(
    journal: &Journal,
    anchor_text: &str,
    secret: &str,
    generated_ms: u64,
) -> Result<Value> {
    let anchor: Value =
        serde_json::from_str(anchor_text).context("anchor file isn't valid JSON")?;
    if anchor.get("type").and_then(Value::as_str) != Some(FORMAT) {
        bail!("anchor type must be {FORMAT}");
    }
    if anchor.get("version").and_then(Value::as_u64) != Some(1) {
        bail!("anchor version must be 1");
    }
    let Some(signature) = anchor.get("signature").and_then(Value::as_str) else {
        bail!("anchor has no signature");
    };
    let mut unsigned = anchor.clone();
    if let Some(obj) = unsigned.as_object_mut() {
        obj.remove("signature");
    }
    let expected = sign(secret, &serde_json::to_vec(&unsigned)?)?;
    let signature_ok = expected.len() == signature.len()
        && expected
            .bytes()
            .zip(signature.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    let anchored: Vec<(String, u64, String)> = anchor
        .get("runs")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|r| {
                    Some((
                        r.get("run_id")?.as_str()?.to_string(),
                        r.get("seq")?.as_u64()?,
                        r.get("hash")?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let current = journal.run_heads()?;
    let mut missing_runs = Vec::new();
    let mut mismatched_heads = Vec::new();
    for (run_id, seq, hash) in &anchored {
        match current.iter().find(|h| &h.run_id == run_id) {
            None => missing_runs.push(run_id.clone()),
            Some(head) if head.seq != *seq || head.hash != *hash => {
                mismatched_heads.push(run_id.clone())
            }
            Some(_) => {}
        }
    }
    let anchored_ids: std::collections::HashSet<&str> =
        anchored.iter().map(|(r, _, _)| r.as_str()).collect();
    let new_runs: Vec<String> = current
        .iter()
        .filter(|h| !anchored_ids.contains(h.run_id.as_str()))
        .map(|h| h.run_id.clone())
        .collect();
    let journal_problems = journal.verify()?;
    let ok = signature_ok
        && missing_runs.is_empty()
        && mismatched_heads.is_empty()
        && journal_problems.is_empty();
    Ok(json!({
        "type": "jackline-anchor-verification/1",
        "generated_at_ms": generated_ms,
        "anchor_generated_at_ms": anchor.get("generated_at_ms"),
        "ok": ok,
        "signature_valid": signature_ok,
        "anchored_runs": anchored.len(),
        "current_runs": current.len(),
        "missing_runs": missing_runs,
        "mismatched_heads": mismatched_heads,
        "new_runs": new_runs,
        "journal_problems": journal_problems,
    }))
}

/// Short text rendering of an anchor verification report.
pub fn render_verify_text(v: &Value) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "anchor verification: {}\nsignature: {}\nanchor generated: {}\nanchored runs: {} · current runs: {} · new runs: {}\nmissing runs: {}\nmismatched heads: {}\njournal problems: {}\n",
        if v["ok"].as_bool() == Some(true) { "OK" } else { "FAILED" },
        if v["signature_valid"].as_bool() == Some(true) { "valid" } else { "INVALID" },
        v["anchor_generated_at_ms"].as_u64().map(evidence::format_time).unwrap_or_else(|| "?".into()),
        v["anchored_runs"].as_u64().unwrap_or(0),
        v["current_runs"].as_u64().unwrap_or(0),
        v["new_runs"].as_array().map(|a| a.len()).unwrap_or(0),
        v["missing_runs"].as_array().map(|a| a.len()).unwrap_or(0),
        v["mismatched_heads"].as_array().map(|a| a.len()).unwrap_or(0),
        v["journal_problems"].as_array().map(|a| a.len()).unwrap_or(0),
    ));
    for key in [
        "missing_runs",
        "mismatched_heads",
        "new_runs",
        "journal_problems",
    ] {
        for item in v[key].as_array().cloned().unwrap_or_default() {
            out.push_str(&format!(
                "  {key}: {}\n",
                item.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| item.to_string())
            ));
        }
    }
    out
}
