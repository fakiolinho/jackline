//! Detached Ed25519 signatures for policy bundles.
//!
//! A signature file binds the exact config bytes and records the semantic
//! `policy_version` they parse to. `serve --policy-signature FILE` refuses to
//! start unless the file verifies with the configured public key.

use anyhow::{bail, Context, Result};
use base64::Engine;
use ring::signature::{self, KeyPair, UnparsedPublicKey};
use serde_json::{json, Value};

use crate::config::policy_version_from_text;

/// The signature format identifier.
pub const FORMAT: &str = "jackline-policy-signature/1";

fn decode_key(text: &str) -> Result<Vec<u8>> {
    let text = text.trim();
    if text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return hex::decode(text).context("key isn't valid hex");
    }
    for engine in [
        &base64::engine::general_purpose::STANDARD,
        &base64::engine::general_purpose::URL_SAFE,
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ] {
        if let Ok(bytes) = engine.decode(text) {
            if bytes.len() == 32 {
                return Ok(bytes);
            }
        }
    }
    bail!("key must be 32 bytes encoded as 64 hex characters or base64")
}

/// Generate an Ed25519 key pair as hex strings (private seed, public key).
pub fn generate_keypair() -> Result<(String, String)> {
    let rng = ring::rand::SystemRandom::new();
    let mut seed = [0u8; 32];
    ring::rand::SecureRandom::fill(&rng, &mut seed)
        .map_err(|_| anyhow::anyhow!("can't generate an Ed25519 key"))?;
    let pair = signature::Ed25519KeyPair::from_seed_unchecked(&seed)
        .map_err(|_| anyhow::anyhow!("can't derive the Ed25519 key"))?;
    Ok((hex::encode(seed), hex::encode(pair.public_key().as_ref())))
}

/// Sign `config_text` and return the signature JSON document.
pub fn sign_policy(config_text: &str, private_key: &str) -> Result<Value> {
    let key = decode_key(private_key).context("bad policy signing key")?;
    let pair = signature::Ed25519KeyPair::from_seed_unchecked(&key)
        .map_err(|_| anyhow::anyhow!("bad Ed25519 policy signing key"))?;
    let version = policy_version_from_text(config_text)?;
    let sig = pair.sign(config_text.as_bytes());
    Ok(json!({
        "type": FORMAT,
        "algorithm": "ed25519",
        "policy_version": version,
        "signature": base64::engine::general_purpose::STANDARD.encode(sig.as_ref()),
    }))
}

/// Verify a detached signature document over `config_text` and return the
/// verified semantic policy version.
pub fn verify_policy(config_text: &str, signature_json: &str, public_key: &str) -> Result<String> {
    let doc: Value =
        serde_json::from_str(signature_json).context("policy signature isn't valid JSON")?;
    if doc.get("type").and_then(Value::as_str) != Some(FORMAT) {
        bail!("policy signature type must be {FORMAT}");
    }
    if doc.get("algorithm").and_then(Value::as_str) != Some("ed25519") {
        bail!("policy signature algorithm must be ed25519");
    }
    let version = policy_version_from_text(config_text)?;
    let signed_version = doc
        .get("policy_version")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("policy signature has no policy_version"))?;
    if signed_version != version {
        bail!("signed policy version {signed_version} doesn't match the config's {version}");
    }
    let sig = base64::engine::general_purpose::STANDARD
        .decode(
            doc.get("signature")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("policy signature has no signature value"))?,
        )
        .context("policy signature value isn't valid base64")?;
    if sig.len() != 64 {
        bail!("policy signature must be 64 bytes");
    }
    let public = decode_key(public_key).context("bad policy public key")?;
    UnparsedPublicKey::new(&signature::ED25519, public)
        .verify(config_text.as_bytes(), &sig)
        .map_err(|_| anyhow::anyhow!("policy signature is invalid for this config"))?;
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "mode = \"enforce\"\njournal = \"j.db\"\n[upstream]\nbase_url = \"https://api.openai.com/v1\"\n[policy.support]\nallow_tools = [\"refund_order\"]\n";

    #[test]
    fn sign_verify_and_reject_changes() {
        let (private, public) = generate_keypair().unwrap();
        let sig = sign_policy(CONFIG, &private).unwrap().to_string();
        let version = verify_policy(CONFIG, &sig, &public).unwrap();
        assert!(version.starts_with("blake3:"));
        assert!(
            verify_policy(&CONFIG.replace("refund_order", "send_money"), &sig, &public).is_err()
        );
        let (_, other_public) = generate_keypair().unwrap();
        assert!(verify_policy(CONFIG, &sig, &other_public).is_err());
        let bad = sig.replace("blake3:", "blake3:0");
        assert!(verify_policy(CONFIG, &bad, &public).is_err());
    }
}
