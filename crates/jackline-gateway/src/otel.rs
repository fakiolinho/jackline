//! Optional OpenTelemetry OTLP/HTTP export.
//!
//! Every gateway call becomes one OpenInference LLM span in a per-run trace,
//! with each checked tool call as a child TOOL span, a span event and a
//! structured log record. Export supports OTLP/HTTP protobuf (the default,
//! and what Phoenix accepts) or JSON, runs in the background, and never
//! blocks or changes the model response; a failed exporter is only logged.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::config::{OtelConfig, OtelFormat};
use crate::otlp_proto;

pub struct OtelExporter {
    endpoint: String,
    service_name: String,
    project_name: String,
    format: OtelFormat,
    logs: bool,
    headers: Vec<(String, String)>,
    client: reqwest::Client,
    timeout: Duration,
}

/// Everything a span/log record needs about one finished gateway call.
pub struct CallTelemetry<'a> {
    pub run_id: &'a str,
    pub scope: &'a str,
    pub key_id: Option<&'a str>,
    pub endpoint: &'a str,
    pub model: Option<&'a str>,
    pub stream: bool,
    pub mode: &'a str,
    pub verdict: &'a str,
    pub status: u16,
    pub cost_micros: Option<u64>,
    pub input_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub overhead_us: u64,
    pub ttfb_ms: Option<u64>,
    pub note: Option<&'a str>,
    pub upstream_host: Option<&'a str>,
    pub egress: Option<&'a str>,
    pub tool_verdict: Option<&'a str>,
    pub tool_detail: Option<&'a str>,
}

pub fn exporter_from_config(config: &OtelConfig) -> Result<Option<Arc<OtelExporter>>> {
    let Some(mut endpoint) = config.resolved_endpoint() else {
        return Ok(None);
    };
    for suffix in ["/v1/traces", "/v1/logs"] {
        if let Some(base) = endpoint.strip_suffix(suffix) {
            endpoint = base.to_string();
        }
    }
    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        bail!("otel endpoint must start with http:// or https://");
    }
    if config.timeout_seconds == 0 {
        bail!("otel.timeout_seconds must be at least 1");
    }
    let timeout = Duration::from_secs(config.timeout_seconds);
    let client = reqwest::Client::builder().timeout(timeout).build()?;
    let headers = std::env::var("OTEL_EXPORTER_OTLP_HEADERS")
        .ok()
        .map(|raw| {
            raw.split(',')
                .filter_map(|part| {
                    let (k, v) = part.split_once('=')?;
                    let k = k.trim();
                    let v = v.trim();
                    (!k.is_empty()).then(|| (k.to_string(), v.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Some(Arc::new(OtelExporter {
        endpoint: endpoint.trim_end_matches('/').to_string(),
        service_name: config.resolved_service_name(),
        project_name: config.resolved_project_name(),
        format: config.format,
        logs: config.logs,
        headers,
        client,
        timeout,
    })))
}

fn attr(key: &str, value: Value) -> Value {
    let v = if let Some(s) = value.as_str() {
        json!({"stringValue": s})
    } else if let Some(b) = value.as_bool() {
        json!({"boolValue": b})
    } else if let Some(i) = value.as_i64() {
        json!({"intValue": i.to_string()})
    } else if let Some(f) = value.as_f64() {
        json!({"doubleValue": f})
    } else {
        json!({"stringValue": value.to_string()})
    };
    json!({"key": key, "value": v})
}

fn attrs(pairs: Vec<(&str, Value)>) -> Vec<Value> {
    pairs.into_iter().map(|(k, v)| attr(k, v)).collect()
}

fn parse_findings(tool_detail: Option<&str>) -> Vec<Value> {
    tool_detail
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

fn llm_system(endpoint: &str) -> &'static str {
    match endpoint {
        "messages" => "anthropic",
        "gemini" => "google",
        "bedrock" => "amazon",
        _ => "openai",
    }
}

impl OtelExporter {
    /// Build and send the call's span, tool child spans and log records. Safe
    /// to call from a synchronous context: it uses the current Tokio runtime.
    pub fn emit(&self, call: &CallTelemetry<'_>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let trace_id = blake3::hash(call.run_id.as_bytes()).to_hex()[..32].to_string();
        let span_id = blake3::hash(
            format!("{}:{}:{}", call.run_id, call.started_ms, call.endpoint).as_bytes(),
        )
        .to_hex()[..16]
            .to_string();
        let start_ns = (call.started_ms as u128 * 1_000_000).to_string();
        let end_ns = (call.finished_ms as u128 * 1_000_000).to_string();
        let cost_usd = call.cost_micros.unwrap_or(0) as f64 / 1_000_000.0;
        let findings = parse_findings(call.tool_detail);
        let prompt_tokens = call.input_tokens.unwrap_or(0) + call.cached_tokens.unwrap_or(0);
        let completion_tokens = call.output_tokens.unwrap_or(0);

        let mut span_attrs = vec![
            // OpenInference: Phoenix and other OpenInference UIs need these.
            ("openinference.span.kind", json!("LLM")),
            ("llm.system", json!(llm_system(call.endpoint))),
            ("llm.token_count.prompt", json!(prompt_tokens as i64)),
            (
                "llm.token_count.completion",
                json!(completion_tokens as i64),
            ),
            (
                "llm.token_count.total",
                json!((prompt_tokens + completion_tokens) as i64),
            ),
            ("llm.cost.total", json!(cost_usd)),
            ("session.id", json!(call.run_id)),
            ("user.id", json!(call.scope)),
            (
                "metadata",
                json!(json!({
                    "jackline.run_id": call.run_id,
                    "jackline.scope": call.scope,
                    "jackline.endpoint": call.endpoint,
                    "jackline.verdict": call.verdict,
                    "jackline.tool_verdict": call.tool_verdict,
                })
                .to_string()),
            ),
            // Jackline's own attributes for dashboards and debugging.
            ("jackline.run_id", json!(call.run_id)),
            ("jackline.scope", json!(call.scope)),
            ("jackline.endpoint", json!(call.endpoint)),
            ("jackline.stream", json!(call.stream)),
            ("jackline.mode", json!(call.mode)),
            ("jackline.verdict", json!(call.verdict)),
            ("jackline.http_status", json!(call.status as i64)),
            ("jackline.cost_usd", json!(cost_usd)),
            (
                "jackline.gateway_overhead_ms",
                json!(call.overhead_us as f64 / 1000.0),
            ),
            (
                "jackline.model_call_ms",
                json!((call.finished_ms.saturating_sub(call.started_ms)) as f64),
            ),
            ("jackline.export_version", json!("1")),
        ];
        if let Some(v) = call.key_id {
            span_attrs.push(("jackline.key_id", json!(v)));
        }
        if let Some(v) = call.model {
            span_attrs.push(("llm.model_name", json!(v)));
            span_attrs.push(("jackline.model", json!(v)));
        }
        if let Some(v) = call.cached_tokens.filter(|v| *v > 0) {
            span_attrs.push(("llm.token_count.prompt_details.cache_read", json!(v as i64)));
        }
        if let Some(v) = call.ttfb_ms {
            span_attrs.push(("jackline.ttfb_ms", json!(v as f64)));
        }
        if let Some(v) = call.cost_micros {
            span_attrs.push(("jackline.cost_micros", json!(v as i64)));
        }
        if let Some(v) = call.input_tokens {
            span_attrs.push(("jackline.input_tokens", json!(v as i64)));
        }
        if let Some(v) = call.cached_tokens {
            span_attrs.push(("jackline.cached_tokens", json!(v as i64)));
        }
        if let Some(v) = call.output_tokens {
            span_attrs.push(("jackline.output_tokens", json!(v as i64)));
        }
        if let Some(v) = call.tool_verdict {
            span_attrs.push(("jackline.tool_verdict", json!(v)));
        }
        if let Some(v) = call.note {
            span_attrs.push(("jackline.note", json!(v)));
        }
        if let Some(v) = call.upstream_host {
            span_attrs.push(("jackline.upstream_host", json!(v)));
        }
        if let Some(v) = call.egress {
            span_attrs.push(("jackline.egress", json!(v)));
        }

        let span_attrs_json = attrs(span_attrs);
        let mut events = Vec::new();
        let mut logs = Vec::new();
        let mut tool_spans = Vec::new();
        let call_log_body = format!(
            "model call {} {}: verdict={} status={} cost=${:.6} total={}ms overhead={:.3}ms{}",
            call.endpoint,
            call.model.unwrap_or("?"),
            call.verdict,
            call.status,
            cost_usd,
            call.finished_ms.saturating_sub(call.started_ms),
            call.overhead_us as f64 / 1000.0,
            call.tool_verdict
                .map(|v| format!(" tools={v}"))
                .unwrap_or_default()
        );
        logs.push(log_record(
            call.finished_ms,
            call_log_body,
            &trace_id,
            &span_id,
            if call.status >= 400 || call.verdict.starts_with("refused") {
                15 // WARN
            } else {
                9 // INFO
            },
            span_attrs_json.clone(),
        ));

        for (index, finding) in findings.iter().enumerate() {
            let tool = finding.get("tool").and_then(Value::as_str).unwrap_or("?");
            let rule = finding.get("rule").and_then(Value::as_str).unwrap_or("?");
            let blocked = finding
                .get("blocked")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let message = finding.get("message").and_then(Value::as_str).unwrap_or("");
            let call_id = finding.get("call_id").and_then(Value::as_str).unwrap_or("");
            let approval = finding.get("approval");
            let approval_status = approval
                .and_then(|a| a.get("status"))
                .and_then(Value::as_str);
            let mut f_attrs = vec![
                ("jackline.tool", json!(tool)),
                ("jackline.tool_call_id", json!(call_id)),
                ("jackline.tool_rule", json!(rule)),
                ("jackline.tool_blocked", json!(blocked)),
                ("jackline.tool_message", json!(message)),
            ];
            if let Some(status) = approval_status {
                f_attrs.push(("jackline.approval_status", json!(status)));
                if let Some(by) = approval.and_then(|a| a.get("by")).and_then(Value::as_str) {
                    f_attrs.push(("jackline.approval_by", json!(by)));
                }
                if let Some(reason) = approval
                    .and_then(|a| a.get("reason"))
                    .and_then(Value::as_str)
                {
                    f_attrs.push(("jackline.approval_reason", json!(reason)));
                }
            }
            let f_attrs_json = attrs(f_attrs.clone());
            events.push(json!({
                "timeUnixNano": end_ns,
                "name": if rule == "ok" { "tool.call" } else { "tool.call.checked" },
                "attributes": f_attrs_json,
            }));
            logs.push(log_record(
                call.finished_ms,
                format!(
                    "tool call {}: rule={} blocked={}{}{}",
                    tool,
                    rule,
                    blocked,
                    if call_id.is_empty() {
                        String::new()
                    } else {
                        format!(" call_id={call_id}")
                    },
                    if message.is_empty() {
                        String::new()
                    } else {
                        format!(" ({message})")
                    }
                ),
                &trace_id,
                &span_id,
                if blocked || rule != "ok" { 13 } else { 9 },
                f_attrs_json.clone(),
            ));

            // A first-class OpenInference TOOL child span. The gateway doesn't
            // run the tool, so this records the gate/release decision at the
            // model response boundary.
            let child_span_id =
                blake3::hash(format!("{trace_id}:{span_id}:{index}:{call_id}:{tool}").as_bytes())
                    .to_hex()[..16]
                    .to_string();
            let output = if blocked {
                message.to_string()
            } else {
                "released to the framework client".to_string()
            };
            let mut t_attrs = vec![
                ("openinference.span.kind", json!("TOOL")),
                ("tool.name", json!(tool)),
                ("tool.id", json!(call_id)),
                ("output.value", json!(output)),
                ("output.mime_type", json!("text/plain")),
                ("session.id", json!(call.run_id)),
                (
                    "metadata",
                    json!(json!({
                        "jackline.rule": rule,
                        "jackline.blocked": blocked,
                        "jackline.approval_status": approval_status,
                    })
                    .to_string()),
                ),
            ];
            t_attrs.extend(f_attrs);
            let tool_status =
                if blocked || matches!(approval_status, Some("denied" | "timed_out" | "error")) {
                    2
                } else {
                    0
                };
            tool_spans.push(json!({
                "traceId": trace_id,
                "spanId": child_span_id,
                "parentSpanId": span_id,
                "name": tool,
                "kind": 1,
                "startTimeUnixNano": end_ns,
                "endTimeUnixNano": end_ns,
                "attributes": attrs(t_attrs),
                "status": {
                    "code": tool_status,
                    "message": if tool_status == 2 { output } else { String::new() }
                }
            }));
        }

        let status_code = if call.status >= 400
            || call.verdict.starts_with("refused")
            || call.tool_verdict.is_some_and(|v| v.starts_with("blocked"))
        {
            2 // ERROR
        } else {
            0 // UNSET
        };
        let model_span = json!({
            "traceId": trace_id,
            "spanId": span_id,
            "name": format!("model {}", call.endpoint),
            "kind": 3,
            "startTimeUnixNano": start_ns,
            "endTimeUnixNano": end_ns,
            "attributes": span_attrs_json,
            "events": events,
            "status": {
                "code": status_code,
                "message": call.note.unwrap_or(call.verdict)
            }
        });
        let mut spans = vec![model_span];
        spans.extend(tool_spans);
        let resource_attrs = attrs(vec![
            ("service.name", json!(self.service_name)),
            ("service.version", json!(env!("CARGO_PKG_VERSION"))),
            ("openinference.project.name", json!(self.project_name)),
        ]);
        let traces = json!({
            "resourceSpans": [{
                "resource": {"attributes": resource_attrs},
                "scopeSpans": [{
                    "scope": {"name": "jackline-gateway", "version": env!("CARGO_PKG_VERSION")},
                    "spans": spans
                }]
            }]
        });
        let logs_payload = json!({
            "resourceLogs": [{
                "resource": {"attributes": resource_attrs},
                "scopeLogs": [{
                    "scope": {"name": "jackline-gateway", "version": env!("CARGO_PKG_VERSION")},
                    "logRecords": logs
                }]
            }]
        });
        let exporter = self.clone_for_task();
        handle.spawn(async move {
            exporter.post("/v1/traces", traces).await;
            if exporter.logs {
                exporter.post("/v1/logs", logs_payload).await;
            }
        });
    }

    fn clone_for_task(&self) -> OtelTask {
        OtelTask {
            endpoint: self.endpoint.clone(),
            format: self.format,
            logs: self.logs,
            headers: self.headers.clone(),
            client: self.client.clone(),
            timeout: self.timeout,
        }
    }
}

struct OtelTask {
    endpoint: String,
    format: OtelFormat,
    logs: bool,
    headers: Vec<(String, String)>,
    client: reqwest::Client,
    timeout: Duration,
}

impl OtelTask {
    async fn post(&self, path: &str, body: Value) {
        let url = format!("{}{path}", self.endpoint);
        let (content_type, bytes) = match self.format {
            OtelFormat::Json => ("application/json", body.to_string().into_bytes()),
            OtelFormat::Protobuf => (
                "application/x-protobuf",
                if path.ends_with("traces") {
                    otlp_proto::traces(&body)
                } else {
                    otlp_proto::logs(&body)
                },
            ),
        };
        let mut req = self
            .client
            .post(&url)
            .header("content-type", content_type)
            .body(bytes);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        match tokio::time::timeout(self.timeout, req.send()).await {
            Ok(Ok(resp)) if resp.status().is_success() => {}
            Ok(Ok(resp)) => {
                tracing::warn!(
                    status = resp.status().as_u16(),
                    url,
                    "OTLP export was rejected"
                )
            }
            Ok(Err(e)) => tracing::warn!(error = %e, url, "OTLP export failed"),
            Err(_) => tracing::warn!(url, "OTLP export timed out"),
        }
    }
}

fn log_record(
    at_ms: u64,
    body: String,
    trace_id: &str,
    span_id: &str,
    severity: u8,
    attributes: Vec<Value>,
) -> Value {
    let ns = (at_ms as u128 * 1_000_000).to_string();
    json!({
        "timeUnixNano": ns,
        "observedTimeUnixNano": ns,
        "severityNumber": severity,
        "severityText": match severity { 17 => "ERROR", 15 => "WARN", 13 => "WARN", _ => "INFO" },
        "body": {"stringValue": body},
        "attributes": attributes,
        "traceId": trace_id,
        "spanId": span_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn attributes_keep_their_types() {
        let a = attr("x", json!(42));
        assert_eq!(a["value"]["intValue"], "42");
        let b = attr("y", json!(true));
        assert_eq!(b["value"]["boolValue"], true);
        let c = attr("z", json!("hello"));
        assert_eq!(c["value"]["stringValue"], "hello");
    }
}
