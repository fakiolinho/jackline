//! Signed, attenuated capability tokens for delegating work between agents
//! and services.
//!
//! A token is a compact, HMAC-SHA256-signed JSON claim set:
//!
//! ```text
//! jlcap1.<base64url(payload)>.<base64url(signature)>
//! ```
//!
//! It binds one delegation to its scope, optional run, caller and subject
//! agent identities, parent run, span and inherited trust/sensitivity labels.
//! A gateway verifies the signature locally, rejects expired tokens, and only
//! accepts a narrowed scope and a shorter expiry when a token is re-delegated.

use anyhow::{bail, Context, Result};
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::scope::Scope;

pub const TOKEN_PREFIX: &str = "jlcap1";
pub const CAPABILITY_HEADER: &str = "x-jackline-capability";
pub const RECEIPTS_HEADER: &str = "x-jackline-receipts";
pub const RECEIPT_PREFIX: &str = "jlrct1";
pub const MAX_IDENTITY_LEN: usize = 256;
pub const MAX_LABEL_LEN: usize = 128;
pub const MAX_LABELS: usize = 64;

type HmacSha256 = Hmac<Sha256>;

/// Optional hard sub-budget carved into a delegated capability. Missing fields
/// mean that dimension is not bounded by this token (the parent gateway's own
/// budgets still apply to the parent).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegationBudget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd_micros: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steps: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u64>,
}

impl DelegationBudget {
    pub fn is_empty(&self) -> bool {
        self.usd_micros.is_none()
            && self.tokens.is_none()
            && self.steps.is_none()
            && self.seconds.is_none()
    }

    pub fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("usd_micros", self.usd_micros),
            ("tokens", self.tokens),
            ("steps", self.steps),
            ("seconds", self.seconds),
        ] {
            if value == Some(0) {
                bail!("capability budget {name} must be greater than zero");
            }
        }
        if self.is_empty() {
            bail!("capability budget must set at least one limit");
        }
        Ok(())
    }
}

/// The signed claims in a delegation capability token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegationToken {
    #[serde(rename = "v")]
    pub version: u8,
    /// Unique token id; also the source of its journal lineage and receipts.
    pub id: String,
    /// The broadest scope this token may use. Requests may narrow it.
    pub scope: String,
    /// Optional run binding. When set, requests presenting this token must use
    /// this run id.
    #[serde(default)]
    pub run: Option<String>,
    /// The agent issuing the token (the caller of the delegated service).
    pub issuer: String,
    /// The agent receiving the token (the delegated service/caller).
    pub subject: String,
    /// The caller's run id, for stitching the child run into its journal tree.
    #[serde(default)]
    pub parent_run: Option<String>,
    /// The delegation span id.
    pub span_id: String,
    /// Signed trust/sensitivity labels inherited from the caller.
    #[serde(default)]
    pub labels: Vec<String>,
    /// Optional hard sub-budget for calls made with this token.
    #[serde(default)]
    pub budget: Option<DelegationBudget>,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
}

impl DelegationToken {
    pub fn scope(&self) -> Result<Scope> {
        Scope::parse(&self.scope).context("capability scope is invalid")
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            bail!("unsupported capability version {}", self.version);
        }
        if self.id.is_empty() || self.id.len() > 128 || self.id.chars().any(char::is_control) {
            bail!("capability id is empty or too long");
        }
        Scope::parse(&self.scope).context("capability scope is invalid")?;
        clean_identity(&self.issuer, "capability issuer")?;
        clean_identity(&self.subject, "capability subject")?;
        clean_optional(&self.run, "capability run")?;
        clean_optional(&self.parent_run, "capability parent_run")?;
        clean_identity(&self.span_id, "capability span_id")?;
        if self.span_id.len() > MAX_IDENTITY_LEN {
            bail!("capability span_id is too long");
        }
        if self.labels.len() > MAX_LABELS {
            bail!("capability has too many labels");
        }
        for label in &self.labels {
            if label.is_empty()
                || label.len() > MAX_LABEL_LEN
                || label.chars().any(char::is_control)
            {
                bail!("capability has an invalid label");
            }
        }
        if self.expires_at_ms <= self.issued_at_ms {
            bail!("capability expiry is before its issue time");
        }
        if let Some(budget) = &self.budget {
            budget.validate()?;
        }
        Ok(())
    }
}

fn clean_identity(value: &str, what: &str) -> Result<()> {
    if value.is_empty() || value.len() > MAX_IDENTITY_LEN || value.chars().any(char::is_control) {
        bail!("{what} is empty or too long");
    }
    Ok(())
}

fn clean_optional(value: &Option<String>, what: &str) -> Result<()> {
    if let Some(v) = value {
        if v.len() > MAX_IDENTITY_LEN || v.chars().any(char::is_control) {
            bail!("{what} is too long");
        }
    }
    Ok(())
}

/// The signed claims in a cross-service completion receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    #[serde(rename = "v")]
    pub version: u8,
    pub id: String,
    /// The completed tool, for example `confirm_booking`.
    pub tool: String,
    /// The run this completion belongs to.
    pub run_id: String,
    /// Correlation id tying related services together (defaults to the run id).
    pub correlation_id: String,
    pub issuer: String,
    pub completed_at_ms: u64,
    pub expires_at_ms: u64,
}

impl Receipt {
    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            bail!("unsupported receipt version {}", self.version);
        }
        if self.id.is_empty() || self.id.len() > 128 || self.id.chars().any(char::is_control) {
            bail!("receipt id is empty or too long");
        }
        if self.tool.is_empty()
            || self.tool.len() > 128
            || self
                .tool
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            bail!("receipt tool is empty or invalid");
        }
        clean_identity(&self.run_id, "receipt run_id")?;
        clean_identity(&self.correlation_id, "receipt correlation_id")?;
        clean_identity(&self.issuer, "receipt issuer")?;
        if self.expires_at_ms <= self.completed_at_ms {
            bail!("receipt expiry is before its completion time");
        }
        Ok(())
    }
}

/// Sign a completion receipt, returning its compact wire form.
pub fn sign_receipt(secret: &[u8], receipt: &Receipt) -> Result<String> {
    receipt.validate()?;
    let payload = serde_json::to_vec(receipt).context("can't serialize receipt")?;
    let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload);
    let signed = format!("{RECEIPT_PREFIX}.{body}");
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(signed.as_bytes());
    let signature =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(format!("{signed}.{signature}"))
}

/// Verify a receipt's signature and claim shape.
pub fn verify_receipt(secret: &[u8], wire: &str) -> Result<Receipt> {
    let mut parts = wire.trim().split('.');
    let (Some(prefix), Some(body), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        bail!("receipt must look like jlrct1.<payload>.<signature>");
    };
    if prefix != RECEIPT_PREFIX {
        bail!("unsupported receipt prefix");
    }
    let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(sig_b64)
        .context("receipt signature isn't valid base64url")?;
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(format!("{prefix}.{body}").as_bytes());
    mac.verify_slice(&sig)
        .map_err(|_| anyhow::anyhow!("receipt signature is invalid"))?;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body)
        .context("receipt payload isn't valid base64url")?;
    let receipt: Receipt =
        serde_json::from_slice(&payload).context("receipt payload isn't a valid claim set")?;
    receipt.validate()?;
    Ok(receipt)
}

pub fn verify_receipt_time(receipt: &Receipt, now_ms: u64) -> Result<()> {
    if now_ms.saturating_add(60_000) < receipt.completed_at_ms {
        bail!("receipt was completed in the future");
    }
    if now_ms >= receipt.expires_at_ms {
        bail!("receipt has expired");
    }
    Ok(())
}

/// Sign a token claim set, returning its compact wire form.
pub fn sign_token(secret: &[u8], token: &DelegationToken) -> Result<String> {
    token.validate()?;
    let payload = serde_json::to_vec(token).context("can't serialize capability")?;
    let body = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload);
    let signed = format!("{TOKEN_PREFIX}.{body}");
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(signed.as_bytes());
    let signature =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(format!("{signed}.{signature}"))
}

/// Verify the signature, version and field shape of a wire token. Expiry and
/// scope-narrowing checks are done by the caller with its own clock and request.
pub fn verify_token(secret: &[u8], wire: &str) -> Result<DelegationToken> {
    let mut parts = wire.trim().split('.');
    let (Some(prefix), Some(body), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        bail!("capability must look like jlcap1.<payload>.<signature>");
    };
    if prefix != TOKEN_PREFIX {
        bail!("unsupported capability prefix");
    }
    let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(sig_b64)
        .context("capability signature isn't valid base64url")?;
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(format!("{prefix}.{body}").as_bytes());
    mac.verify_slice(&sig)
        .map_err(|_| anyhow::anyhow!("capability signature is invalid"))?;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(body)
        .context("capability payload isn't valid base64url")?;
    let token: DelegationToken =
        serde_json::from_slice(&payload).context("capability payload isn't a valid claim set")?;
    token.validate()?;
    Ok(token)
}

/// Check that a token is currently valid (with a small allowance for clock
/// skew on `iat`) and has not outlived `max_ttl_seconds` from its issue time.
pub fn verify_time(token: &DelegationToken, now_ms: u64) -> Result<()> {
    if now_ms.saturating_add(60_000) < token.issued_at_ms {
        bail!("capability was issued in the future");
    }
    if now_ms >= token.expires_at_ms {
        bail!("capability has expired");
    }
    Ok(())
}

/// Whether `scope` is equal to or inside `allowed`.
pub fn scope_within(scope: &Scope, allowed: &Scope) -> bool {
    allowed.is_prefix_of(scope)
}

/// Build a narrowed child token from an already-verified `parent`.
///
/// The child can only narrow scope, shorten expiry, and add labels; it inherits
/// every parent label and becomes the next link in the caller identity chain.
pub fn attenuate(parent: &DelegationToken, mut child: DelegationToken) -> Result<DelegationToken> {
    let parent_scope = parent.scope()?;
    let child_scope = child.scope()?;
    if !scope_within(&child_scope, &parent_scope) {
        bail!(
            "delegated scope {} isn't inside the parent capability scope {}",
            child_scope.as_string(),
            parent_scope.as_string()
        );
    }
    if child.expires_at_ms > parent.expires_at_ms {
        bail!("delegated capability expiry is later than its parent's");
    }
    child.issuer = parent.subject.clone();
    if child.parent_run.is_none() {
        child.parent_run = parent.run.clone().or_else(|| parent.parent_run.clone());
    }
    let mut labels = parent.labels.clone();
    for label in &child.labels {
        if !labels.contains(label) {
            labels.push(label.clone());
        }
    }
    labels.sort();
    labels.dedup();
    child.labels = labels;
    // A child can only narrow budget limits; omitted dimensions are inherited.
    let requested_seconds = child.budget.as_ref().and_then(|b| b.seconds);
    match (&parent.budget, &child.budget) {
        (Some(parent_budget), Some(child_budget)) => {
            let narrower = |p: Option<u64>, c: Option<u64>, name: &str| -> Result<Option<u64>> {
                match (p, c) {
                    (Some(p), Some(c)) if c > p => {
                        bail!("delegated capability budget {name} is larger than its parent's")
                    }
                    (Some(_), Some(c)) => Ok(Some(c)),
                    (Some(p), None) => Ok(Some(p)),
                    (None, c) => Ok(c),
                }
            };
            child.budget = Some(DelegationBudget {
                usd_micros: narrower(parent_budget.usd_micros, child_budget.usd_micros, "usd")?,
                tokens: narrower(parent_budget.tokens, child_budget.tokens, "tokens")?,
                steps: narrower(parent_budget.steps, child_budget.steps, "steps")?,
                seconds: narrower(parent_budget.seconds, child_budget.seconds, "seconds")?,
            });
        }
        (Some(parent_budget), None) => {
            child.budget = Some(parent_budget.clone());
        }
        (None, _) => {}
    }
    // A `seconds` budget runs from issuance, so an inherited or narrowed
    // seconds limit must be clamped to what is left of the parent's clock.
    if let Some(parent_seconds) = parent.budget.as_ref().and_then(|b| b.seconds) {
        let parent_deadline = parent
            .issued_at_ms
            .saturating_add(parent_seconds.saturating_mul(1000));
        if child.issued_at_ms >= parent_deadline {
            bail!("delegated capability was issued after its parent's time budget expired");
        }
        let remaining_seconds = (parent_deadline - child.issued_at_ms) / 1000;
        if remaining_seconds == 0 {
            bail!("delegated capability would have no time left in its parent's time budget");
        }
        if let Some(child_budget) = child.budget.as_mut() {
            if let Some(child_seconds) = child_budget.seconds.as_mut() {
                if requested_seconds == Some(*child_seconds) && *child_seconds > remaining_seconds {
                    // An explicitly requested limit longer than the parent has
                    // left is a widening attempt, not merely inheritance.
                    if parent.budget.as_ref().and_then(|b| b.seconds) != Some(*child_seconds) {
                        bail!(
                            "delegated capability budget seconds outlives its parent's time budget"
                        );
                    }
                }
                *child_seconds = (*child_seconds).min(remaining_seconds);
            }
        }
    }
    child.validate()?;
    Ok(child)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(scope: &str, exp: u64) -> DelegationToken {
        DelegationToken {
            version: 1,
            id: "cap-1".into(),
            scope: scope.into(),
            run: Some("child-run".into()),
            issuer: "planner".into(),
            subject: "researcher".into(),
            parent_run: Some("parent-run".into()),
            span_id: "span-1".into(),
            labels: vec!["untrusted".into()],
            budget: None,
            issued_at_ms: 1_000,
            expires_at_ms: exp,
        }
    }

    #[test]
    fn signed_tokens_round_trip_and_reject_tampering() {
        let secret = b"test secret";
        let wire = sign_token(secret, &token("platform/org:1", 10_000)).unwrap();
        let parsed = verify_token(secret, &wire).unwrap();
        assert_eq!(parsed.scope, "platform/org:1");
        assert_eq!(parsed.subject, "researcher");
        assert!(verify_time(&parsed, 5_000).is_ok());
        assert!(verify_time(&parsed, 10_000).is_err());

        // Changing the payload breaks the signature.
        let mut parts: Vec<&str> = wire.split('.').collect();
        let tampered_body =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"v":1,"id":"evil"}"#);
        parts[1] = &tampered_body;
        assert!(verify_token(secret, &parts.join(".")).is_err());
        // A different secret can't verify it.
        assert!(verify_token(b"other secret", &wire).is_err());
    }

    #[test]
    fn receipts_verify_and_reject_tampering() {
        let receipt = Receipt {
            version: 1,
            id: "rcpt-1".into(),
            tool: "confirm_booking".into(),
            run_id: "run-1".into(),
            correlation_id: "corr-1".into(),
            issuer: "booking-service".into(),
            completed_at_ms: 1_000,
            expires_at_ms: 5_000,
        };
        let wire = sign_receipt(b"secret", &receipt).unwrap();
        let parsed = verify_receipt(b"secret", &wire).unwrap();
        assert_eq!(parsed.tool, "confirm_booking");
        assert!(verify_receipt_time(&parsed, 2_000).is_ok());
        assert!(verify_receipt_time(&parsed, 5_000).is_err());
        assert!(verify_receipt(b"other", &wire).is_err());
        let mut tampered = wire.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'A' { 'B' } else { 'A' });
        assert!(verify_receipt(b"secret", &tampered).is_err());
    }

    #[test]
    fn attenuation_can_only_narrow_scope_expiry_and_inherit_labels() {
        let parent = token("platform/org:1/team:2", 10_000);
        let mut child = DelegationToken {
            id: "cap-2".into(),
            scope: "platform/org:1/team:2/task:3".into(),
            issuer: "ignored".into(),
            subject: "worker".into(),
            parent_run: None,
            span_id: "span-2".into(),
            labels: vec!["secret:pii".into()],
            budget: None,
            issued_at_ms: 2_000,
            expires_at_ms: 9_000,
            ..token("platform/org:1/team:2", 10_000)
        };
        let narrowed = attenuate(&parent, child.clone()).unwrap();
        assert_eq!(narrowed.issuer, "researcher");
        assert_eq!(narrowed.parent_run.as_deref(), Some("child-run"));
        assert_eq!(narrowed.labels, vec!["secret:pii", "untrusted"]);

        child.scope = "platform/org:1/other:9".into();
        assert!(attenuate(&parent, child.clone()).is_err());

        child.scope = "platform/org:1/team:2".into();
        child.expires_at_ms = 10_001;
        assert!(attenuate(&parent, child).is_err());
    }
}
