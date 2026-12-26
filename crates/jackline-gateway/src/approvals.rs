//! Human approvals for tool calls the gateway holds back.
//!
//! A policy tool can say `otherwise = "approve"` next to
//! `requires_trusted = true`. Instead of refusing the call, the gateway asks
//! a configured webhook about that exact call (tool, arguments, run, scope
//! and context labels), waits for the decision, and only then releases the
//! held tool call or replaces it with a refusal. Decisions are never cached:
//! approving one call covers that call's digest and nothing else.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::journal::{ApprovalDecision, ApprovalRow, Journal};

/// A tool call waiting for a human. Every field comes from the gateway's
/// view of the call; the model's own description is never trusted.
#[derive(Debug, Clone, Serialize)]
pub struct ApprovalRequest {
    pub id: String,
    /// BLAKE3 of the run, scope, tool, canonical arguments and context labels.
    pub digest: String,
    pub run_id: String,
    pub scope: String,
    pub tool: String,
    pub arguments: Value,
    pub reason: String,
    pub labels: Vec<String>,
    pub requested_at_ms: u64,
    pub expires_at_ms: u64,
}

/// The decision the gateway applies, and the audit record kept in the journal.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ApprovalOutcome {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    pub decided_at_ms: u64,
}

impl ApprovalOutcome {
    pub fn approved(&self) -> bool {
        self.status == "approved"
    }
}

/// The exact-call digest: changes if any part of the call, run, scope or
/// context labels changes.
pub fn call_digest(
    run_id: &str,
    scope: &str,
    tool: &str,
    arguments_text: &str,
    labels: &[String],
) -> String {
    let mut labels = labels.to_vec();
    labels.sort();
    labels.dedup();
    let canonical_args = serde_json::from_str::<Value>(arguments_text)
        .map(|v| canonical_json(&v))
        .unwrap_or_else(|_| arguments_text.to_string());
    let material = format!(
        "jackline-approval-v1\n{run_id}\n{scope}\n{tool}\n{canonical_args}\n{}",
        labels.join(",")
    );
    blake3::hash(material.as_bytes()).to_hex().to_string()
}

fn canonical_json(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonical_json(&map[k])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(canonical_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        other => other.to_string(),
    }
}

impl ApprovalService {
    /// Persist (or reuse) the approval for an exact call, ask the webhook if
    /// one is configured, and wait for a decision. Returns as soon as either
    /// the webhook or an admin decision answers, or when the request expires.
    pub async fn ask(&self, request: ApprovalRequest) -> ApprovalOutcome {
        let now = crate::server::now_ms();
        let row = match self.journal.active_approval(&request.digest, now) {
            Ok(Some(r)) => r,
            Ok(None) => match self.journal.create_approval(&request) {
                Ok(r) => {
                    if let Some(alerts) = &self.alerts {
                        alerts.emit_approval_requested(
                            &r.id,
                            &r.run_id,
                            &r.scope,
                            &r.tool,
                            &r.reason,
                            r.expires_at_ms,
                        );
                    }
                    r
                }
                Err(e) => {
                    return error_outcome(
                        &request,
                        format!("the approval request couldn't be journaled: {e}"),
                    )
                }
            },
            Err(e) => {
                return error_outcome(
                    &request,
                    format!("the approval journal couldn't be read: {e}"),
                )
            }
        };
        match row.status.as_str() {
            "approved" => return self.consume_decided(&row, &request),
            "denied" => return outcome_from_row(&row),
            _ => {}
        }
        let mut webhook: Option<
            std::pin::Pin<Box<dyn std::future::Future<Output = ApprovalOutcome> + Send>>,
        > = self.broker.clone().map(|broker| {
            let req = request.clone();
            Box::pin(async move { broker.ask(&req).await }) as _
        });
        let deadline = row.expires_at_ms;
        loop {
            let mut decided: Option<ApprovalOutcome> = None;
            if let Some(fut) = webhook.as_mut() {
                tokio::select! {
                    outcome = fut.as_mut() => {
                        decided = Some(outcome);
                    }
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            } else {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if let Some(outcome) = decided {
                // A webhook approval is one vote. With a quorum, record it as
                // the `webhook` voter and keep waiting for the remaining
                // distinct approvers (admin/Slack) instead of deciding alone.
                if outcome.status == "approved" && self.required_approvals > 1 {
                    let voter = "webhook";
                    let by = outcome.by.as_deref().unwrap_or("webhook");
                    match self.journal.decide_approval_quorum(
                        &row.id,
                        "approved",
                        voter,
                        by,
                        outcome.reason.as_deref(),
                        outcome.decided_at_ms,
                        self.required_approvals,
                    ) {
                        Ok(ApprovalDecision::Decided(updated)) => {
                            return self.consume_decided(&updated, &request)
                        }
                        Ok(ApprovalDecision::Pending { .. }) => {
                            webhook = None;
                        }
                        Ok(ApprovalDecision::NotFound) => {
                            return error_outcome(
                                &request,
                                "the approval was already decided".into(),
                            )
                        }
                        Err(e) => {
                            return error_outcome(
                                &request,
                                format!("the approval vote couldn't be journaled: {e}"),
                            )
                        }
                    }
                } else {
                    let persisted = self.journal.set_approval_decision(
                        row.row_id,
                        &outcome.status,
                        outcome.by.as_deref(),
                        outcome.reason.as_deref(),
                        outcome.decided_at_ms,
                    );
                    let updated = self
                        .journal
                        .approval_by_row_id(row.row_id)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| row.clone());
                    return match persisted {
                        Ok(true) if updated.status == "approved" => {
                            self.consume_decided(&updated, &request)
                        }
                        Ok(true) => outcome_from_row(&updated),
                        // An admin decision may have raced the webhook.
                        Ok(false) if updated.status != "pending" => {
                            self.consume_decided(&updated, &request)
                        }
                        Ok(false) => {
                            error_outcome(&request, "the approval was already decided".into())
                        }
                        Err(e) => error_outcome(
                            &request,
                            format!("the approval decision couldn't be journaled: {e}"),
                        ),
                    };
                }
            }
            if let Ok(Some(updated)) = self.journal.approval_by_row_id(row.row_id) {
                if updated.status != "pending" {
                    return self.consume_decided(&updated, &request);
                }
            }
            let now = crate::server::now_ms();
            if now >= deadline {
                let _ = self.journal.expire_approval(row.row_id, deadline);
                let updated = self
                    .journal
                    .approval_by_row_id(row.row_id)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| ApprovalRow {
                        status: "timed_out".into(),
                        decided_at_ms: Some(deadline),
                        ..row.clone()
                    });
                return outcome_from_row(&updated);
            }
        }
    }

    fn consume_decided(&self, row: &ApprovalRow, request: &ApprovalRequest) -> ApprovalOutcome {
        if row.status != "approved" {
            return outcome_from_row(row);
        }
        match self
            .journal
            .consume_approval(row.row_id, crate::server::now_ms())
        {
            Ok(true) => outcome_from_row(row),
            Ok(false) => error_outcome(
                request,
                "this approval was already used by another call".into(),
            ),
            Err(e) => error_outcome(
                request,
                format!("the approval use couldn't be journaled: {e}"),
            ),
        }
    }
}

fn outcome_from_row(row: &ApprovalRow) -> ApprovalOutcome {
    ApprovalOutcome {
        status: row.status.clone(),
        by: row.by.clone(),
        reason: row.decision_reason.clone(),
        digest: Some(row.digest.clone()),
        decided_at_ms: row.decided_at_ms.unwrap_or(row.requested_at_ms),
    }
}

fn error_outcome(request: &ApprovalRequest, reason: String) -> ApprovalOutcome {
    ApprovalOutcome {
        status: "error".into(),
        by: None,
        reason: Some(reason),
        digest: Some(request.digest.clone()),
        decided_at_ms: crate::server::now_ms(),
    }
}

#[derive(Debug, Deserialize)]
struct WebhookResponse {
    decision: String,
    #[serde(default)]
    by: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    digest: Option<String>,
}

/// Durable approval handling for the gateway: pending requests and decisions
/// live in the journal, and an optional webhook is asked when configured.
pub struct ApprovalService {
    pub broker: Option<Arc<ApprovalBroker>>,
    pub journal: Arc<Journal>,
    pub timeout: Duration,
    /// Distinct approvers required for an approval (from `[approvals]`).
    pub required_approvals: u32,
    /// Optional outbound alert webhook (approval_requested event).
    pub alerts: Option<Arc<crate::alerts::AlertService>>,
}

/// Sends approval requests to an HTTP webhook and waits, bounded by a timeout.
pub struct ApprovalBroker {
    pub webhook_url: String,
    pub secret: Option<String>,
    pub timeout: Duration,
    client: reqwest::Client,
}

impl ApprovalBroker {
    pub fn new(
        webhook_url: String,
        secret: Option<String>,
        timeout: Duration,
        client: reqwest::Client,
    ) -> Self {
        ApprovalBroker {
            webhook_url,
            secret,
            timeout,
            client,
        }
    }

    /// Ask the webhook about `request`. Any failure, timeout or malformed
    /// response is a denial; a decision for another digest is rejected.
    pub async fn ask(&self, request: &ApprovalRequest) -> ApprovalOutcome {
        let now = crate::server::now_ms();
        let body = serde_json::to_vec(request).unwrap_or_default();
        let mut req = self
            .client
            .post(&self.webhook_url)
            .header("content-type", "application/json")
            .body(body.clone());
        if let Some(secret) = &self.secret {
            let sig = webhook_signature(secret, &body);
            req = req.header("x-jackline-signature", format!("sha256={sig}"));
        }
        let deny = |status: &str, reason: String| ApprovalOutcome {
            status: status.to_string(),
            by: None,
            reason: Some(reason),
            digest: Some(request.digest.clone()),
            decided_at_ms: now,
        };
        if self.secret.is_none() {
            return deny(
                "error",
                "the approval webhook has no signing secret configured".into(),
            );
        }
        let response = match tokio::time::timeout(self.timeout, req.send()).await {
            Err(_) => {
                return deny(
                    "timed_out",
                    "the approval webhook didn't answer before the timeout".into(),
                )
            }
            Ok(Err(e)) => {
                return deny(
                    "error",
                    format!("the approval webhook couldn't be reached: {e}"),
                )
            }
            Ok(Ok(r)) => r,
        };
        let status = response.status();
        let response_sig = response
            .headers()
            .get("x-jackline-signature")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = match tokio::time::timeout(self.timeout, response.bytes()).await {
            Err(_) => {
                return deny(
                    "timed_out",
                    "the approval webhook didn't finish answering".into(),
                )
            }
            Ok(Err(e)) => {
                return deny(
                    "error",
                    format!("reading the approval decision failed: {e}"),
                )
            }
            Ok(Ok(b)) => b,
        };
        if !status.is_success() {
            return deny(
                "error",
                format!("the approval webhook answered HTTP {}", status.as_u16()),
            );
        }
        if let Some(secret) = &self.secret {
            if !verify_response_signature(secret, &bytes, response_sig.as_deref()) {
                return deny(
                    "error",
                    "the approval webhook response signature is missing or invalid".into(),
                );
            }
        }
        let parsed: WebhookResponse = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                return deny(
                    "error",
                    format!("the approval webhook answered invalid JSON: {e}"),
                )
            }
        };
        if parsed.digest.as_deref() != Some(request.digest.as_str()) {
            return deny(
                "error",
                "the approval decision didn't echo this call's digest".into(),
            );
        }
        let decided = crate::server::now_ms();
        if parsed.decision == "approve" {
            ApprovalOutcome {
                status: "approved".into(),
                by: parsed.by.filter(|s| !s.trim().is_empty()),
                reason: parsed.reason.filter(|s| !s.trim().is_empty()),
                digest: parsed.digest,
                decided_at_ms: decided,
            }
        } else {
            ApprovalOutcome {
                status: if parsed.decision == "deny" {
                    "denied".into()
                } else {
                    "error".into()
                },
                by: parsed.by.filter(|s| !s.trim().is_empty()),
                reason: parsed.reason.filter(|s| !s.trim().is_empty()).or_else(|| {
                    (parsed.decision != "deny")
                        .then(|| format!("unknown approval decision {:?}", parsed.decision))
                }),
                digest: parsed.digest,
                decided_at_ms: decided,
            }
        }
    }
}

fn webhook_signature(secret: &str, body: &[u8]) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac accepts any key");
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

/// Build the approval service from `[approvals]` config. A webhook, an admin
/// key (for CLI/API decisions), or both can drive approvals.
pub fn service_from_config(
    config: &crate::config::ApprovalsConfig,
    client: reqwest::Client,
    journal: Arc<Journal>,
    admin_enabled: bool,
    alerts: Option<Arc<crate::alerts::AlertService>>,
) -> anyhow::Result<Option<Arc<ApprovalService>>> {
    let url = config
        .webhook_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty());
    if url.is_none() && !admin_enabled {
        return Ok(None);
    }
    if let Some(url) = url {
        if !url.starts_with("http://") && !url.starts_with("https://") {
            anyhow::bail!("approvals.webhook_url must start with http:// or https://");
        }
    }
    if config.timeout_seconds == 0 {
        anyhow::bail!("approvals.timeout_seconds must be at least 1");
    }
    let secret = crate::secrets::optional(&config.webhook_secret_env, "the approval webhook")?;
    if url.is_some() && secret.as_deref().is_none_or(|s| s.trim().is_empty()) {
        anyhow::bail!(
            "approvals.webhook_url requires a signing secret: set {} or {}_FILE",
            config.webhook_secret_env,
            config.webhook_secret_env
        );
    }
    let timeout = Duration::from_secs(config.timeout_seconds);
    let broker = url.map(|url| {
        Arc::new(ApprovalBroker::new(
            url.to_string(),
            secret,
            timeout,
            client,
        ))
    });
    Ok(Some(Arc::new(ApprovalService {
        broker,
        journal,
        timeout,
        required_approvals: config.required_approvals.max(1),
        alerts,
    })))
}

fn verify_response_signature(secret: &str, body: &[u8], header: Option<&str>) -> bool {
    let Some(header) = header.and_then(|h| h.strip_prefix("sha256=")) else {
        return false;
    };
    let expected = webhook_signature(secret, body);
    expected.len() == header.len()
        && expected
            .bytes()
            .zip(header.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

/// The JSON sent to the webhook, useful in docs and tests.
pub fn request_json(request: &ApprovalRequest) -> Value {
    serde_json::to_value(request).unwrap_or_else(|_| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_binds_arguments_and_context() {
        let a = call_digest(
            "r1",
            "agents/a",
            "refund_order",
            r#"{"amount":50,"order_id":"ORD-1"}"#,
            &["untrusted".into()],
        );
        let b = call_digest(
            "r1",
            "agents/a",
            "refund_order",
            r#"{"order_id":"ORD-1","amount":50}"#,
            &["untrusted".into()],
        );
        let c = call_digest(
            "r1",
            "agents/a",
            "refund_order",
            r#"{"order_id":"ORD-1","amount":51}"#,
            &["untrusted".into()],
        );
        let d = call_digest(
            "r1",
            "agents/a",
            "refund_order",
            r#"{"order_id":"ORD-1","amount":50}"#,
            &[],
        );
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
    }
}
