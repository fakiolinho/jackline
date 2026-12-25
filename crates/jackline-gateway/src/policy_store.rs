//! A local filesystem policy bundle store: promote signed configs to
//! versioned bundles, keep a current pointer + copies for `serve`, record a
//! promotion/rollback history, and roll back to a previous verified bundle.
//!
//! Layout:
//!   <store>/bundles/<policy-hex>/{jackline.toml,jackline.toml.sig,meta.json}
//!   <store>/current.toml, current.toml.sig, current (version text)
//!   <store>/history.jsonl

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::policy_bundle::verify_policy;

fn version_hex(version: &str) -> Result<String> {
    let hex = version.strip_prefix("blake3:").unwrap_or(version);
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid policy version {version:?}");
    }
    Ok(hex.to_string())
}

fn bundle_dir(store: &Path, version: &str) -> Result<PathBuf> {
    Ok(store.join("bundles").join(version_hex(version)?))
}

fn current_version(store: &Path) -> Result<Option<String>> {
    match fs::read_to_string(store.join("current")) {
        Ok(text) => {
            let version = text.trim();
            if version.is_empty() {
                Ok(None)
            } else {
                Ok(Some(version.to_string()))
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("can't read {}/current", store.display())),
    }
}

fn read_history(store: &Path) -> Result<Vec<Value>> {
    let path = store.join("history.jsonl");
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("can't read {}", path.display())),
    };
    Ok(text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect())
}

fn append_history(store: &Path, record: &Value) -> Result<()> {
    fs::create_dir_all(store).with_context(|| format!("can't create {}", store.display()))?;
    let path = store.join("history.jsonl");
    let mut fh = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("can't open {}", path.display()))?;
    writeln!(fh, "{}", serde_json::to_string(record)?)?;
    Ok(())
}

fn set_current(store: &Path, config_text: &str, signature_text: &str, version: &str) -> Result<()> {
    fs::create_dir_all(store).with_context(|| format!("can't create {}", store.display()))?;
    fs::write(store.join("current.toml"), config_text)
        .with_context(|| format!("can't write {}/current.toml", store.display()))?;
    fs::write(store.join("current.toml.sig"), signature_text)
        .with_context(|| format!("can't write {}/current.toml.sig", store.display()))?;
    fs::write(store.join("current"), format!("{version}\n"))
        .with_context(|| format!("can't write {}/current", store.display()))?;
    Ok(())
}

/// Verify a signed config and promote it as the store's current bundle.
pub fn promote(
    store: &Path,
    config_text: &str,
    signature_text: &str,
    public_key: &str,
    actor: &str,
    now_ms: u64,
) -> Result<Value> {
    let version = verify_policy(config_text, signature_text, public_key)?;
    let dir = bundle_dir(store, &version)?;
    fs::create_dir_all(&dir).with_context(|| format!("can't create {}", dir.display()))?;
    fs::write(dir.join("jackline.toml"), config_text)?;
    fs::write(dir.join("jackline.toml.sig"), signature_text)?;
    let previous = current_version(store)?;
    let meta = json!({
        "type": "jackline-policy-bundle/1",
        "policy_version": version,
        "promoted_by": actor,
        "promoted_at_ms": now_ms,
        "previous_version": previous,
    });
    fs::write(dir.join("meta.json"), serde_json::to_string_pretty(&meta)?)?;
    set_current(store, config_text, signature_text, &version)?;
    let record = json!({
        "action": "promote",
        "policy_version": version,
        "previous_version": previous,
        "by": actor,
        "at_ms": now_ms,
    });
    append_history(store, &record)?;
    Ok(json!({
        "action": "promote",
        "store": store.display().to_string(),
        "policy_version": version,
        "previous_version": previous,
        "bundle_dir": dir.display().to_string(),
    }))
}

/// Switch the store to a previous or explicitly named verified bundle.
pub fn rollback(
    store: &Path,
    to: Option<&str>,
    public_key: &str,
    actor: &str,
    now_ms: u64,
) -> Result<Value> {
    let previous = current_version(store)?
        .ok_or_else(|| anyhow::anyhow!("policy store has no current bundle"))?;
    let target = match to {
        Some(v) => v.to_string(),
        None => {
            let history = read_history(store)?;
            history
                .iter()
                .rev()
                .filter_map(|r| r.get("policy_version").and_then(Value::as_str))
                .find(|v| *v != previous)
                .map(str::to_string)
                .ok_or_else(|| anyhow::anyhow!("no previous policy bundle to roll back to"))?
        }
    };
    if target == previous {
        bail!("policy bundle {target} is already current");
    }
    let dir = bundle_dir(store, &target)?;
    let config_text = fs::read_to_string(dir.join("jackline.toml"))
        .with_context(|| format!("bundle {target} has no jackline.toml"))?;
    let signature_text = fs::read_to_string(dir.join("jackline.toml.sig"))
        .with_context(|| format!("bundle {target} has no signature"))?;
    let verified = verify_policy(&config_text, &signature_text, public_key)
        .with_context(|| format!("bundle {target} failed signature verification"))?;
    if verified != target {
        bail!("bundle {target} verified as {verified}");
    }
    set_current(store, &config_text, &signature_text, &target)?;
    let record = json!({
        "action": "rollback",
        "policy_version": target,
        "previous_version": previous,
        "by": actor,
        "at_ms": now_ms,
    });
    append_history(store, &record)?;
    Ok(json!({
        "action": "rollback",
        "store": store.display().to_string(),
        "policy_version": target,
        "previous_version": previous,
    }))
}

/// List bundles and history in a store.
pub fn list(store: &Path) -> Result<Value> {
    let current = current_version(store)?;
    let mut bundles = Vec::new();
    let root = store.join("bundles");
    if root.is_dir() {
        let mut dirs: Vec<PathBuf> = fs::read_dir(&root)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            let meta: Value = fs::read_to_string(dir.join("meta.json"))
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or(Value::Null);
            let version = meta
                .get("policy_version")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    dir.file_name()
                        .and_then(|n| n.to_str())
                        .map(|h| format!("blake3:{h}"))
                        .unwrap_or_default()
                });
            bundles.push(json!({
                "policy_version": version,
                "current": current.as_deref() == Some(version.as_str()),
                "promoted_by": meta.get("promoted_by"),
                "promoted_at_ms": meta.get("promoted_at_ms"),
                "previous_version": meta.get("previous_version"),
                "bundle_dir": dir.display().to_string(),
            }));
        }
    }
    Ok(json!({
        "store": store.display().to_string(),
        "current": current,
        "bundles": bundles,
        "history": read_history(store)?,
    }))
}

/// Render a store listing as text.
pub fn render_list_text(v: &Value) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "store: {} (index)\ncurrent: {}\nbundles:\n",
        v.get("store").and_then(Value::as_str).unwrap_or("?"),
        v.get("current").and_then(Value::as_str).unwrap_or("none")
    ));
    for b in v["bundles"].as_array().cloned().unwrap_or_default() {
        out.push_str(&format!(
            "  {} {}{}",
            b["policy_version"].as_str().unwrap_or("?"),
            if b["current"].as_bool() == Some(true) {
                "(current)"
            } else {
                ""
            },
            if let Some(by) = b["promoted_by"].as_str() {
                format!(" by {by}")
            } else {
                String::new()
            }
        ));
        out.push('\n');
    }
    let history = v["history"].as_array().cloned().unwrap_or_default();
    out.push_str(&format!("history: {} entries\n", history.len()));
    for h in history {
        out.push_str(&format!(
            "  {} {} {} -> {}\n",
            h["at_ms"].as_u64().unwrap_or(0),
            h["action"].as_str().unwrap_or("?"),
            h["previous_version"].as_str().unwrap_or("none"),
            h["policy_version"].as_str().unwrap_or("?")
        ));
    }
    out
}
