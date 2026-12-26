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

use crate::config::{OtelConfig, OtelFormat, OtelPreset};
use crate::otlp_proto;

pub struct OtelExporter {
    endpoint: String,
    service_name: String,
    project_name: String,
    format: OtelFormat,
    logs: bool,
    audit: bool,
    headers: Vec<(String, String)>,
    resource_attrs: Vec<(String, String)>,
    langfuse_attrs: bool,
    opik_attrs: bool,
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

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn set_header(headers: &mut Vec<(String, String)>, key: &str, value: String) {
    if let Some(existing) = headers
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
    {
        existing.1 = value;
    } else {
        headers.push((key.to_string(), value));
    }
}

fn normalize_endpoint(mut endpoint: String) -> String {
    for suffix in ["/v1/traces", "/v1/logs"] {
        if let Some(base) = endpoint.strip_suffix(suffix) {
            endpoint = base.to_string();
        }
    }
    endpoint.trim_end_matches('/').to_string()
}

pub fn exporter_from_config(config: &OtelConfig) -> Result<Option<Arc<OtelExporter>>> {
    let preset = config.preset;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut resource_attrs: Vec<(String, String)> = Vec::new();
    let mut langfuse_attrs = false;
    let mut opik_attrs = false;
    let mut logs_default = true;
    let mut project = config.project_name.clone();
    let mut endpoint = config
        .endpoint
        .clone()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| env_nonempty(&config.endpoint_env))
        .or_else(|| env_nonempty("OTEL_EXPORTER_OTLP_ENDPOINT"));

    match preset {
        OtelPreset::Generic => {
            if endpoint.is_none() {
                endpoint = env_nonempty("PHOENIX_COLLECTOR_ENDPOINT");
            }
            if project.is_none() {
                project = env_nonempty("PHOENIX_PROJECT")
                    .or_else(|| env_nonempty("PHOENIX_PROJECT_NAME"));
            }
        }
        OtelPreset::Phoenix => {
            if endpoint.is_none() {
                endpoint = env_nonempty("PHOENIX_COLLECTOR_ENDPOINT")
                    .or_else(|| Some("http://127.0.0.1:6006".to_string()));
            }
            if project.is_none() {
                project = env_nonempty("PHOENIX_PROJECT")
                    .or_else(|| env_nonempty("PHOENIX_PROJECT_NAME"));
            }
            logs_default = false;
        }
        OtelPreset::Langfuse => {
            if endpoint.is_none() {
                let host = env_nonempty("LANGFUSE_HOST")
                    .or_else(|| env_nonempty("LANGFUSE_BASEURL"))
                    .unwrap_or_else(|| "https://cloud.langfuse.com".into());
                endpoint = Some(format!("{}/api/public/otel", host.trim_end_matches('/')));
            }
            if let Some(key) =
                env_nonempty("LANGFUSE_SECRET_KEY").or_else(|| env_nonempty("LANGFUSE_API_KEY"))
            {
                set_header(&mut headers, "authorization", format!("Bearer {key}"));
            }
            if let Some(project_id) = env_nonempty("LANGFUSE_PROJECT_ID") {
                set_header(&mut headers, "langfuse-project-id", project_id);
            }
            set_header(&mut headers, "x-langfuse-ingestion-version", "4".into());
            logs_default = false;
            langfuse_attrs = true;
        }
        OtelPreset::Langsmith => {
            if endpoint.is_none() {
                let base = env_nonempty("LANGSMITH_ENDPOINT")
                    .or_else(|| env_nonempty("LANGCHAIN_ENDPOINT"))
                    .unwrap_or_else(|| "https://api.smith.langchain.com".into());
                endpoint = Some(format!("{}/otel", base.trim_end_matches('/')));
            }
            if let Some(key) =
                env_nonempty("LANGSMITH_API_KEY").or_else(|| env_nonempty("LANGCHAIN_API_KEY"))
            {
                set_header(&mut headers, "x-api-key", key);
            }
            match (env_nonempty("LANGSMITH_AGENT_ID"), env_nonempty("LANGSMITH_AGENT_ENVIRONMENT")) {
                (Some(id), Some(environment)) => {
                    set_header(&mut headers, "Langsmith-Agent-Id", id);
                    set_header(&mut headers, "Langsmith-Agent-Environment", environment);
                }
                (None, None) => {
                    if project.is_none() {
                        project = env_nonempty("LANGSMITH_PROJECT").or_else(|| env_nonempty("LANGCHAIN_PROJECT"));
                    }
                    set_header(
                        &mut headers,
                        "Langsmith-Project",
                        project.clone().unwrap_or_else(|| "jackline".into()),
                    );
                }
                _ => bail!(
                    "otel preset langsmith needs both LANGSMITH_AGENT_ID and LANGSMITH_AGENT_ENVIRONMENT, or neither"
                ),
            }
            logs_default = false;
        }
        OtelPreset::Opik => {
            if endpoint.is_none() {
                let base = env_nonempty("OPIK_URL_OVERRIDE")
                    .unwrap_or_else(|| "https://www.comet.com/opik/api/v1/private/otel".into());
                let base = if base.contains("/api/v1/private/otel") {
                    base
                } else {
                    format!("{}/api/v1/private/otel", base.trim_end_matches('/'))
                };
                endpoint = Some(base);
            }
            if project.is_none() {
                project = env_nonempty("OPIK_PROJECT_NAME");
            }
            let project_name = project.clone().unwrap_or_else(|| "jackline".into());
            set_header(&mut headers, "projectName", project_name.clone());
            if let Some(workspace) =
                env_nonempty("OPIK_WORKSPACE").or_else(|| env_nonempty("COMET_WORKSPACE"))
            {
                set_header(&mut headers, "Comet-Workspace", workspace);
            }
            if let Some(key) =
                env_nonempty("OPIK_API_KEY").or_else(|| env_nonempty("COMET_API_KEY"))
            {
                // Opik expects the API key directly, without a Bearer prefix.
                set_header(&mut headers, "authorization", key);
            }
            resource_attrs.push(("opik.project_name".into(), project_name));
            logs_default = false;
            opik_attrs = true;
        }
        OtelPreset::Braintrust => {
            if endpoint.is_none() {
                let base = env_nonempty("BRAINTRUST_API_URL")
                    .unwrap_or_else(|| "https://api.braintrust.dev".into());
                endpoint = Some(format!("{}/otel", base.trim_end_matches('/')));
            }
            if let Some(key) = env_nonempty("BRAINTRUST_API_KEY") {
                set_header(&mut headers, "authorization", format!("Bearer {key}"));
            }
            let parent = env_nonempty("BRAINTRUST_PARENT").unwrap_or_else(|| {
                format!(
                    "project_name:{}",
                    project.clone().unwrap_or_else(|| "jackline".into())
                )
            });
            set_header(&mut headers, "x-bt-parent", parent);
            logs_default = true;
        }
        OtelPreset::Weave => {
            if endpoint.is_none() {
                let base = env_nonempty("WANDB_BASE_URL")
                    .unwrap_or_else(|| "https://trace.wandb.ai".into());
                endpoint = Some(format!("{}/otel", base.trim_end_matches('/')));
            }
            if let Some(key) = env_nonempty("WANDB_API_KEY") {
                set_header(&mut headers, "wandb-api-key", key);
            }
            let (entity, project_name) = match project.clone() {
                Some(p) if p.contains('/') => {
                    let (e, pj) = p.split_once('/').unwrap();
                    (Some(e.to_string()), pj.to_string())
                }
                Some(p) => (env_nonempty("WANDB_ENTITY"), p),
                None => (
                    env_nonempty("WANDB_ENTITY"),
                    env_nonempty("WANDB_PROJECT").unwrap_or_else(|| "jackline".into()),
                ),
            };
            let Some(entity) = entity.filter(|e| !e.is_empty()) else {
                bail!("otel preset weave needs WANDB_ENTITY, or project_name = \"entity/project\"");
            };
            resource_attrs.push(("wandb.entity".into(), entity));
            resource_attrs.push(("wandb.project".into(), project_name));
            logs_default = false;
        }
        OtelPreset::Langwatch => {
            if endpoint.is_none() {
                endpoint = Some("https://app.langwatch.ai/api/otel".into());
            }
            if let Some(key) = env_nonempty("LANGWATCH_API_KEY") {
                set_header(&mut headers, "authorization", format!("Bearer {key}"));
            }
            logs_default = false;
        }
    }

    let Some(endpoint) = endpoint.map(normalize_endpoint) else {
        return Ok(None);
    };
    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        bail!("otel endpoint must start with http:// or https://");
    }
    if config.timeout_seconds == 0 {
        bail!("otel.timeout_seconds must be at least 1");
    }
    if let Ok(raw) = std::env::var("OTEL_EXPORTER_OTLP_HEADERS") {
        for part in raw.split(',') {
            if let Some((k, v)) = part.split_once('=') {
                let k = k.trim();
                if !k.is_empty() {
                    set_header(&mut headers, k, v.trim().to_string());
                }
            }
        }
    }
    let timeout = Duration::from_secs(config.timeout_seconds);
    let client = reqwest::Client::builder().timeout(timeout).build()?;
    let project_name = project.unwrap_or_else(|| "jackline".into());
    let logs = config.logs.unwrap_or(logs_default);
    let audit = config.audit.unwrap_or(logs);
    Ok(Some(Arc::new(OtelExporter {
        endpoint,
        service_name: config.resolved_service_name(),
        project_name,
        format: config.format,
        logs,
        audit,
        headers,
        resource_attrs,
        langfuse_attrs,
        opik_attrs,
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
        "gemini" | "gemini_interactions" => "google",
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
        span_attrs.push(("gen_ai.operation.name", json!("chat")));
        span_attrs.push(("gen_ai.system", json!(llm_system(call.endpoint))));
        span_attrs.push(("gen_ai.conversation.id", json!(call.run_id)));
        span_attrs.push(("gen_ai.usage.input_tokens", json!(prompt_tokens as i64)));
        span_attrs.push((
            "gen_ai.usage.output_tokens",
            json!(completion_tokens as i64),
        ));
        if let Some(v) = call.model {
            span_attrs.push(("gen_ai.request.model", json!(v)));
        }
        if self.langfuse_attrs {
            span_attrs.push(("langfuse.observation.type", json!("generation")));
            span_attrs.push(("langfuse.session.id", json!(call.run_id)));
            span_attrs.push(("langfuse.user.id", json!(call.scope)));
            span_attrs.push(("langfuse.trace.name", json!("jackline run")));
        }
        if self.opik_attrs {
            span_attrs.push(("opik.span_type", json!("llm")));
        }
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
            // Never export raw finding messages: they include command/argument
            // values and other tool data. Export the rule and verdict instead.
            let message = if blocked {
                format!("blocked by policy rule {rule}")
            } else {
                format!("checked by policy rule {rule}")
            };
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
                // Approval reasons are free text from a human/webhook and are
                // not exported to external telemetry.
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
            t_attrs.push(("gen_ai.operation.name", json!("execute_tool")));
            t_attrs.push(("gen_ai.tool.name", json!(tool)));
            t_attrs.push(("gen_ai.tool.call.id", json!(call_id)));
            t_attrs.push(("gen_ai.conversation.id", json!(call.run_id)));
            if self.langfuse_attrs {
                t_attrs.push(("langfuse.observation.type", json!("tool")));
                t_attrs.push(("langfuse.session.id", json!(call.run_id)));
                t_attrs.push(("langfuse.user.id", json!(call.scope)));
            }
            if self.opik_attrs {
                t_attrs.push(("opik.span_type", json!("tool")));
            }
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
        let mut resource_pairs = vec![
            ("service.name", json!(self.service_name)),
            ("service.version", json!(env!("CARGO_PKG_VERSION"))),
            ("openinference.project.name", json!(self.project_name)),
        ];
        for (k, v) in &self.resource_attrs {
            resource_pairs.push((k.as_str(), json!(v)));
        }
        let resource_attrs = attrs(resource_pairs);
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

    /// Export one admin audit / policy-load event as an OTLP log record for a
    /// SIEM, collector or compliance sink. Metadata only; best effort.
    pub fn emit_audit(
        &self,
        at_ms: u64,
        actor: &str,
        role: &str,
        action: &str,
        target: Option<&str>,
        detail: Option<&str>,
    ) {
        if !self.audit {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let seed = format!(
            "audit:{at_ms}:{actor}:{action}:{}",
            target.unwrap_or_default()
        );
        let trace_id = blake3::hash(seed.as_bytes()).to_hex()[..32].to_string();
        let span_id = blake3::hash(format!("{seed}:span").as_bytes()).to_hex()[..16].to_string();
        let mut pairs = vec![
            ("jackline.audit.kind", json!("admin_action")),
            ("jackline.audit.actor", json!(actor)),
            ("jackline.audit.role", json!(role)),
            ("jackline.audit.action", json!(action)),
            ("jackline.audit.at_ms", json!(at_ms as i64)),
        ];
        if let Some(target) = target {
            pairs.push(("jackline.audit.target", json!(target)));
        }
        if let Some(detail) = detail {
            pairs.push(("jackline.audit.detail", json!(detail)));
        }
        let audit_attrs = attrs(pairs);
        let body = match (target, detail) {
            (Some(t), Some(d)) => {
                format!("admin audit {action} by {actor} ({role}) target={t} {d}")
            }
            (Some(t), None) => format!("admin audit {action} by {actor} ({role}) target={t}"),
            (None, Some(d)) => format!("admin audit {action} by {actor} ({role}) {d}"),
            (None, None) => format!("admin audit {action} by {actor} ({role})"),
        };
        let records = vec![log_record(at_ms, body, &trace_id, &span_id, 9, audit_attrs)];
        let resource_attrs = attrs(self.resource_pairs());
        let payload = json!({
            "resourceLogs": [{
                "resource": {"attributes": resource_attrs},
                "scopeLogs": [{
                    "scope": {"name": "jackline-gateway", "version": env!("CARGO_PKG_VERSION")},
                    "logRecords": records
                }]
            }]
        });
        let exporter = self.clone_for_task();
        handle.spawn(async move {
            exporter.post("/v1/logs", payload).await;
        });
    }

    fn resource_pairs(&self) -> Vec<(&str, Value)> {
        let mut pairs = vec![
            ("service.name", json!(self.service_name)),
            ("service.version", json!(env!("CARGO_PKG_VERSION"))),
            ("openinference.project.name", json!(self.project_name)),
        ];
        for (k, v) in &self.resource_attrs {
            pairs.push((k.as_str(), json!(v)));
        }
        pairs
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
