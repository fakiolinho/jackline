//! Secret lookup with file-backed fallback for external secret managers.
//!
//! Every secret env var `NAME` can also be supplied as a mounted file path in
//! `NAME_FILE` (the standard Docker/Kubernetes/Vault Agent pattern), so keys
//! never need to live in the process environment or config file. An explicit
//! non-empty `NAME` takes precedence over `NAME_FILE`.

use std::env;

use anyhow::{bail, Context, Result};

/// Read a secret from `NAME`, or from the file named by `NAME_FILE`.
pub fn value(name: &str) -> Result<Option<String>> {
    if let Ok(text) = env::var(name) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_string()));
        }
    }
    let file_var = format!("{name}_FILE");
    let path = match env::var(&file_var) {
        Ok(path) => path,
        Err(env::VarError::NotPresent) => return Ok(None),
        Err(e) => return Err(anyhow::anyhow!("can't read {file_var}: {e}")),
    };
    let path = path.trim();
    if path.is_empty() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("can't read secret file named by {file_var} ({path})"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        bail!("secret file named by {file_var} ({path}) is empty");
    }
    Ok(Some(trimmed.to_string()))
}

/// Read a required secret, with an error that mentions both env and file forms.
pub fn required(name: &str) -> Result<String> {
    value(name)?.ok_or_else(|| {
        anyhow::anyhow!(
            "{name} isn't set: export {name} or set {name}_FILE to the path of a mounted secret file"
        )
    })
}

/// Read an optional secret, treating an unreadable file as an error.
pub fn optional(name: &str, what: &str) -> Result<Option<String>> {
    match value(name) {
        Ok(v) => Ok(v),
        Err(e) => Err(e).with_context(|| format!("secret for {what} isn't usable")),
    }
}
