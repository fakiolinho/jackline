//! Outbound alert webhooks for production gateway incidents.
//!
//! Alerts are best-effort and asynchronous: a refused call, blocked tool call,
//! denied approval, tripwire or PQ egress refusal posts a compact JSON event to
//! the configured webhook without delaying or changing the gateway response.
//! When a secret is available the body is signed with HMAC-SHA256 in the
//! `x-jackline-signature: sha256=<hex>` header. Prompts and outputs are never
//! included.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{bail, Result};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::config::{AlertsConfig, ALERT_EVENTS};

type HmacSha256 = Hmac<Sha256>;

pub struct AlertService {
    url: String,
    secret: Option<Vec<u8>>,
    events: BTreeSet<String>,
    client: reqwest::Client,
}

pub struct AlertFacts<'a> {
    pub event: &'a str,
    pub run_id: &'a str,
    pub scope: &'a str,
    pub key_id: Option<&'a str>,
    pub endpoint: &'a str,
    pub model: Option<&'a str>,
    pub verdict: &'a str,
    pub status: u16,
    pub cost_micros: Option<u64>,
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub tool_verdict: Option<&'a str>,
    pub tool_detail: Option<&'a str>,
    pub note: Option<&'a str>,
    pub upstream_host: Option<&'a str>,
    pub egress: Option<&'a str>,
}

impl AlertService {
    pub fn from_config(config: &AlertsConfig) -> Result<Option<std::sync::Arc<Self>>> {
        let Some(url) = config
            .webhook_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        if !url.starts_with("http://") && !url.starts_with("https://") {
            bail!("alerts.webhook_url must start with http:// or https://");
        }
        if config.timeout_seconds == 0 {
            bail!("alerts.timeout_seconds must be at least 1");
        }
        let mut events = BTreeSet::new();
        for event in &config.events {
            if !ALERT_EVENTS.contains(&event.as_str()) {
                bail!(
                    "alerts.events entry {event:?} must be one of: {}",
                    ALERT_EVENTS.join(", ")
                );
            }
            events.insert(event.clone());
        }
        if events.is_empty() {
            events.extend(ALERT_EVENTS.iter().map(|e| (*e).to_string()));
        }
        let secret = crate::secrets::value(&config.webhook_secret_env)?.map(String::into_bytes);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(config.timeout_seconds))
            .build()?;
        Ok(Some(std::sync::Arc::new(Self {
            url: url.to_string(),
            secret,
            events,
            client,
        })))
    }

    pub fn enabled(&self, event: &str) -> bool {
        self.events.contains(event)
    }

    pub fn emit(&self, facts: AlertFacts<'_>) {
        if !self.enabled(facts.event) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let tool_findings: Value = facts
            .tool_detail
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or(Value::Null);
        let payload = json!({
            "type": "jackline.alert",
            "event": facts.event,
            "at_ms": crate::server::now_ms(),
            "run_id": facts.run_id,
            "scope": facts.scope,
            "key_id": facts.key_id,
            "endpoint": facts.endpoint,
            "model": facts.model,
            "verdict": facts.verdict,
            "status": facts.status,
            "cost_micros": facts.cost_micros,
            "input_tokens": facts.input_tokens,
            "cached_tokens": facts.cached_tokens,
            "output_tokens": facts.output_tokens,
            "tool_verdict": facts.tool_verdict,
            "tool_findings": tool_findings,
            "note": facts.note,
            "upstream_host": facts.upstream_host,
            "egress": facts.egress,
        });
        self.spawn_delivery(handle, payload);
    }

    /// Notify approvers that a new exact call is waiting for a decision.
    /// Metadata only: tool, run/scope and reason, never arguments or payloads.
    pub fn emit_approval_requested(
        &self,
        approval_id: &str,
        run_id: &str,
        scope: &str,
        tool: &str,
        reason: &str,
        expires_at_ms: u64,
    ) {
        if !self.enabled("approval_requested") {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let payload = json!({
            "type": "jackline.alert",
            "event": "approval_requested",
            "at_ms": crate::server::now_ms(),
            "approval_id": approval_id,
            "run_id": run_id,
            "scope": scope,
            "tool": tool,
            "reason": reason,
            "expires_at_ms": expires_at_ms,
        });
        self.spawn_delivery(handle, payload);
    }

    /// Notify approvers that a pending request crossed an escalation tier.
    #[allow(clippy::too_many_arguments)]
    pub fn emit_approval_escalated(
        &self,
        approval_id: &str,
        run_id: &str,
        scope: &str,
        tool: &str,
        reason: &str,
        expires_at_ms: u64,
        tier: &str,
        tier_index: u32,
        elapsed_seconds: u64,
    ) {
        if !self.enabled("approval_escalated") {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let payload = json!({
            "type": "jackline.alert",
            "event": "approval_escalated",
            "at_ms": crate::server::now_ms(),
            "approval_id": approval_id,
            "run_id": run_id,
            "scope": scope,
            "tool": tool,
            "reason": reason,
            "expires_at_ms": expires_at_ms,
            "tier": tier,
            "tier_index": tier_index,
            "elapsed_seconds": elapsed_seconds,
        });
        self.spawn_delivery(handle, payload);
    }

    fn spawn_delivery(&self, handle: tokio::runtime::Handle, payload: Value) {
        let body = payload.to_string();
        let signature = self
            .secret
            .as_ref()
            .map(|secret| webhook_signature(secret, body.as_bytes()));
        let url = self.url.clone();
        let client = self.client.clone();
        handle.spawn(async move {
            let mut req = client
                .post(&url)
                .header("content-type", "application/json")
                .body(body);
            if let Some(sig) = signature {
                req = req.header("x-jackline-signature", format!("sha256={sig}"));
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {}
                Ok(resp) => tracing::warn!(
                    status = resp.status().as_u16(),
                    "alert webhook answered a non-2xx status"
                ),
                Err(e) => tracing::warn!(error = %e, "alert webhook couldn't be reached"),
            }
        });
    }
}

pub fn webhook_signature(secret: &[u8], body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(body);
    let bytes = mac.finalize().into_bytes();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
