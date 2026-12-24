//! Holds tool calls back until they are complete, checks them against the
//! policy, then releases them, or (in enforce mode) puts a refusal the model
//! and the client can read in their place (W4).
//!
//! Text is never held: only the events that make up a tool call are. For
//! JSON responses the whole body is checked at the end.
//!
//! - Responses API: a `function_call` item, from `response.output_item.added`
//!   to `response.output_item.done`, becomes a `message` item at the same
//!   position; `response.completed` is rewritten to match.
//! - Chat Completions: chunks with `delta.tool_calls` are held until the
//!   choice finishes; blocked calls are removed, a content chunk carries the
//!   refusal, and `finish_reason: "tool_calls"` becomes `"stop"` when none is
//!   left.
//! - Anthropic Messages: a `tool_use` block becomes a `text` block at the same
//!   index; `stop_reason: "tool_use"` becomes `"end_turn"` when none is left.
//! - Gemini: a function call arrives whole in one chunk, so nothing is held;
//!   a blocked `functionCall` part becomes a `text` part in place.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use serde::Serialize;
use serde_json::{json, Value};

use crate::approvals::{call_digest, ApprovalOutcome, ApprovalRequest, ApprovalService};
use crate::estimate::Endpoint;
use crate::policy::Policy;

/// One checked tool call.
#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub call_id: String,
    pub tool: String,
    /// `ok`, or the rule that fired: `not_granted`, `argument`,
    /// `requires_trusted`, `no_flow`.
    pub rule: String,
    pub message: String,
    /// Replaced in the response (enforce mode).
    pub blocked: bool,
    /// For `shell`: the class of the command part that was refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// For `otherwise = "approve"`: the decision record for this call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalOutcome>,
}

struct HeldItem {
    events: Vec<Vec<u8>>,
}

#[derive(Default)]
struct ChatCall {
    id: String,
    name: String,
    arguments: String,
}

pub struct ToolGate {
    endpoint: Endpoint,
    policy: Arc<Policy>,
    labels: BTreeSet<String>,
    enforce: bool,
    sse: bool,
    buf: Vec<u8>,
    json: Vec<u8>,
    // Responses API and Anthropic: held items by output index.
    held: BTreeMap<u64, HeldItem>,
    blocked_ids: HashSet<String>,
    allowed: usize,
    // Chat Completions: held chunks and the calls they build, by choice.
    /// Held chunks: their bytes as received, and parsed.
    chat_held: Vec<(Vec<u8>, Value)>,
    chat_calls: BTreeMap<(u64, u64), ChatCall>,
    pub findings: Vec<Finding>,
    approvals: Option<Arc<ApprovalService>>,
    receipts: std::collections::BTreeSet<String>,
    run_id: String,
    scope: String,
    key_id: Option<String>,
}

fn sse_event(ty: Option<&str>, data: &Value) -> Vec<u8> {
    match ty {
        Some(t) => format!("event: {t}\ndata: {data}\n\n").into_bytes(),
        None => format!("data: {data}\n\n").into_bytes(),
    }
}

/// The `data:` JSON of a raw event, and its `event:` name.
fn parse_event(raw: &[u8]) -> (Option<String>, Option<Value>) {
    let text = String::from_utf8_lossy(raw);
    let mut name = None;
    let mut data = Vec::new();
    for line in text.lines() {
        if let Some(e) = line.strip_prefix("event:") {
            name = Some(e.trim().to_string());
        } else if let Some(d) = line.strip_prefix("data:") {
            data.push(d.strip_prefix(' ').unwrap_or(d));
        }
    }
    let joined = data.join("\n");
    (name, serde_json::from_str(&joined).ok())
}

fn event_end(buf: &[u8]) -> Option<usize> {
    (0..buf.len().saturating_sub(1)).find_map(|i| {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            Some(i + 2)
        } else if buf[i..].starts_with(b"\r\n\r\n") {
            Some(i + 4)
        } else {
            None
        }
    })
}

impl ToolGate {
    pub fn new(
        endpoint: Endpoint,
        policy: Arc<Policy>,
        labels: BTreeSet<String>,
        enforce: bool,
        sse: bool,
    ) -> Self {
        ToolGate {
            endpoint,
            policy,
            labels,
            enforce,
            sse,
            buf: Vec::new(),
            json: Vec::new(),
            held: BTreeMap::new(),
            blocked_ids: HashSet::new(),
            allowed: 0,
            chat_held: Vec::new(),
            chat_calls: BTreeMap::new(),
            findings: Vec::new(),
            approvals: None,
            receipts: std::collections::BTreeSet::new(),
            run_id: String::new(),
            scope: String::new(),
            key_id: None,
        }
    }

    /// Give the gate the tools for which this request carries valid signed
    /// completion receipts.
    pub fn with_receipts(mut self, receipts: std::collections::BTreeSet<String>) -> Self {
        self.receipts = receipts;
        self
    }

    /// Give the gate the approval webhook and the run it is checking.
    pub fn with_approvals(
        mut self,
        broker: Option<Arc<ApprovalService>>,
        run_id: &str,
        scope: &str,
        key_id: Option<&str>,
    ) -> Self {
        self.approvals = broker;
        self.run_id = run_id.to_string();
        self.scope = scope.to_string();
        self.key_id = key_id.map(str::to_string);
        self
    }

    /// Check a call; returns the refusal text if it is to be replaced.
    async fn decide(&mut self, call_id: &str, tool: &str, arguments: &str) -> Option<String> {
        let missing: Vec<&str> = self
            .policy
            .required_receipts(tool)
            .iter()
            .filter(|needed| !self.receipts.contains(needed.as_str()))
            .map(String::as_str)
            .collect();
        let check = if missing.is_empty() {
            self.policy.check(tool, arguments, &self.labels)
        } else {
            Err(crate::policy::Violation {
                rule: "receipt",
                message: format!(
                    "`{tool}` requires a signed completion receipt for {}",
                    missing.join(", ")
                ),
                class: None,
                approval: false,
            })
        };
        match check {
            Ok(()) => {
                self.allowed += 1;
                self.findings.push(Finding {
                    call_id: call_id.into(),
                    tool: tool.into(),
                    rule: "ok".into(),
                    message: String::new(),
                    blocked: false,
                    class: None,
                    approval: None,
                });
                None
            }
            Err(v) => {
                let asks_human = v.approval && self.enforce && self.approvals.is_some();
                let finding_index = self.findings.len();
                self.findings.push(Finding {
                    call_id: call_id.into(),
                    tool: tool.into(),
                    rule: v.rule.into(),
                    message: v.message.clone(),
                    blocked: self.enforce && !asks_human,
                    class: v.class.map(str::to_string),
                    approval: None,
                });
                if asks_human {
                    let broker = self.approvals.clone().expect("checked above");
                    let labels: Vec<String> = self.labels.iter().cloned().collect();
                    let digest = call_digest(&self.run_id, &self.scope, tool, arguments, &labels);
                    let requested_at_ms = crate::server::now_ms();
                    let expires_at_ms =
                        requested_at_ms.saturating_add(broker.timeout.as_millis() as u64);
                    let request = ApprovalRequest {
                        id: digest[..16].to_string(),
                        digest: digest.clone(),
                        run_id: self.run_id.clone(),
                        scope: self.scope.clone(),
                        tool: tool.to_string(),
                        arguments: serde_json::from_str(arguments).unwrap_or(Value::Null),
                        reason: v.message.clone(),
                        labels,
                        requested_at_ms,
                        expires_at_ms,
                    };
                    let outcome = broker.ask(request).await;
                    self.findings[finding_index].approval = Some(outcome.clone());
                    if outcome.approved() {
                        self.allowed += 1;
                        None
                    } else {
                        self.findings[finding_index].blocked = true;
                        self.blocked_ids.insert(call_id.to_string());
                        Some(self.policy.refusal(tool, &v))
                    }
                } else if self.enforce {
                    self.blocked_ids.insert(call_id.to_string());
                    Some(self.policy.refusal(tool, &v))
                } else {
                    self.allowed += 1;
                    None
                }
            }
        }
    }

    /// The bytes to send now for a chunk from the provider.
    ///
    /// In shadow mode nothing is held or changed: every chunk goes out as it
    /// arrives, and the tool calls in it are only checked, for the journal.
    pub async fn feed(&mut self, chunk: &[u8]) -> Vec<u8> {
        if !self.sse {
            self.json.extend_from_slice(chunk);
            return if self.enforce {
                Vec::new()
            } else {
                chunk.to_vec()
            };
        }
        if self.endpoint == Endpoint::Bedrock {
            return self.feed_bedrock(chunk).await;
        }
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(end) = event_end(&self.buf) {
            let raw: Vec<u8> = self.buf.drain(..end).collect();
            out.extend(self.event(raw).await);
        }
        if self.enforce {
            out
        } else {
            chunk.to_vec()
        }
    }

    /// The bytes still to send when the provider's response ends.
    pub async fn finish(&mut self) -> Vec<u8> {
        if !self.sse {
            let json = std::mem::take(&mut self.json);
            let rewritten = match serde_json::from_slice::<Value>(&json) {
                Ok(mut v) => {
                    self.rewrite_json(&mut v).await;
                    v.to_string().into_bytes()
                }
                Err(_) => json,
            };
            // Shadow mode already sent the body as it came.
            return if self.enforce { rewritten } else { Vec::new() };
        }
        if !self.enforce {
            // Everything was sent as it came; only checks were made.
            self.buf.clear();
            self.held.clear();
            self.chat_held.clear();
            self.chat_calls.clear();
            return Vec::new();
        }
        // The stream ended while a tool call was still incomplete. It was
        // never checked, so it's dropped, not released.
        let mut out = std::mem::take(&mut self.buf);
        let held = std::mem::take(&mut self.held);
        let chat_held = std::mem::take(&mut self.chat_held);
        let chat_calls = std::mem::take(&mut self.chat_calls);
        let incomplete = |tool: &str| Finding {
            call_id: String::new(),
            tool: tool.to_string(),
            rule: "incomplete".into(),
            message: format!(
                "the stream ended before the call to {tool} was complete, so it wasn't checked"
            ),
            blocked: true,
            class: None,
            approval: None,
        };
        for (_, item) in held {
            let tool = item
                .events
                .iter()
                .find_map(|e| {
                    let (_, v) = parse_event(e);
                    v.and_then(|v| {
                        v.pointer("/item/name")
                            .or_else(|| v.pointer("/content_block/name"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                })
                .unwrap_or_else(|| "?".into());
            self.findings.push(incomplete(&tool));
        }
        let keys: HashSet<(u64, u64)> = chat_calls.keys().copied().collect();
        for call in chat_calls.values() {
            self.findings.push(incomplete(&call.name));
        }
        for (_, mut chunk) in chat_held {
            strip_chat_calls(&mut chunk, &keys);
            if chunk_has_content(&chunk) {
                out.extend(sse_event(None, &chunk));
            }
        }
        out
    }

    /// Bedrock ConverseStream: AWS event-stream frames. Tool-use blocks are
    /// held from `contentBlockStart` to `contentBlockStop`, checked, then
    /// released or replaced with a text delta and block stop.
    async fn feed_bedrock(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.buf.extend_from_slice(chunk);
        let frames = match crate::eventstream::parse_frames(&mut self.buf) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(error = %e, "Bedrock event stream framing failed");
                Vec::new()
            }
        };
        let mut out = Vec::new();
        for frame in frames {
            out.extend(self.bedrock_event(frame).await);
        }
        if self.enforce {
            out
        } else {
            chunk.to_vec()
        }
    }

    async fn bedrock_event(&mut self, frame: crate::eventstream::Frame) -> Vec<u8> {
        let event = frame.event_type().unwrap_or("").to_string();
        let Some(data) = frame.json() else {
            return frame.raw;
        };
        let index = data.get("contentBlockIndex").and_then(Value::as_u64);
        match (event.as_str(), index) {
            ("contentBlockStart", Some(i)) if data.pointer("/start/toolUse").is_some() => {
                self.held.insert(
                    i,
                    HeldItem {
                        events: vec![frame.raw],
                    },
                );
                Vec::new()
            }
            ("contentBlockStop", Some(i)) if self.held.contains_key(&i) => {
                let mut item = self.held.remove(&i).expect("held");
                item.events.push(frame.raw);
                let (mut id, mut tool, mut args) = (String::new(), String::new(), String::new());
                for raw in &item.events {
                    if let Some((fr, _)) = match crate::eventstream::parse_one(raw) {
                        Some(Ok(v)) => Some(v),
                        _ => None,
                    } {
                        if let Some(v) = fr.json() {
                            if let Some(use_block) = v.pointer("/start/toolUse") {
                                id = use_block
                                    .get("toolUseId")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                tool = use_block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                            }
                            if let Some(p) =
                                v.pointer("/delta/toolUse/input").and_then(Value::as_str)
                            {
                                args.push_str(p);
                            }
                        }
                    }
                }
                if args.is_empty() {
                    args = "{}".into();
                }
                match self.decide(&id, &tool, &args).await {
                    None => item.events.concat(),
                    Some(text) => [
                        crate::eventstream::encode(
                            "contentBlockDelta",
                            &json!({"contentBlockIndex": i, "delta": {"text": text}}),
                        ),
                        crate::eventstream::encode(
                            "contentBlockStop",
                            &json!({"contentBlockIndex": i}),
                        ),
                    ]
                    .concat(),
                }
            }
            (_, Some(i)) if self.held.contains_key(&i) => {
                self.held.get_mut(&i).expect("held").events.push(frame.raw);
                Vec::new()
            }
            ("messageStop", _)
                if !self.blocked_ids.is_empty()
                    && self.allowed == 0
                    && data.get("stopReason").and_then(Value::as_str) == Some("tool_use") =>
            {
                crate::eventstream::encode("messageStop", &json!({"stopReason": "end_turn"}))
            }
            _ => frame.raw,
        }
    }

    async fn event(&mut self, raw: Vec<u8>) -> Vec<u8> {
        let (name, data) = parse_event(&raw);
        let Some(data) = data else {
            // An event that isn't JSON stays in order behind a held call.
            if let Some((_, item)) = self.held.iter_mut().next_back() {
                item.events.push(raw);
                return Vec::new();
            }
            if !self.chat_held.is_empty() {
                self.chat_held.push((raw, Value::Null));
                return Vec::new();
            }
            return raw;
        };
        match self.endpoint {
            Endpoint::Responses => self.responses_event(raw, name, data).await,
            Endpoint::Messages => self.messages_event(raw, data).await,
            Endpoint::ChatCompletions => self.chat_event(raw, data).await,
            Endpoint::Gemini => {
                let mut data = data;
                if self.gemini_rewrite(&mut data).await {
                    sse_event(None, &data)
                } else {
                    raw
                }
            }
            Endpoint::GeminiInteractions => self.interactions_event(raw, data).await,
            _ => raw,
        }
    }

    async fn responses_event(
        &mut self,
        raw: Vec<u8>,
        name: Option<String>,
        mut data: Value,
    ) -> Vec<u8> {
        let ty = data
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let index = data.get("output_index").and_then(Value::as_u64);
        match (ty.as_str(), index) {
            ("response.output_item.added", Some(i))
                if data.pointer("/item/type").and_then(Value::as_str) == Some("function_call") =>
            {
                self.held.insert(i, HeldItem { events: vec![raw] });
                Vec::new()
            }
            ("response.output_item.done", Some(i)) if self.held.contains_key(&i) => {
                let mut item = self.held.remove(&i).expect("held");
                item.events.push(raw);
                let call_id = data
                    .pointer("/item/call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let tool = data
                    .pointer("/item/name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let args = data
                    .pointer("/item/arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}")
                    .to_string();
                match self.decide(&call_id, &tool, &args).await {
                    None => item.events.concat(),
                    Some(text) => responses_refusal_events(i, &call_id, &text),
                }
            }
            (_, Some(i)) if self.held.contains_key(&i) => {
                self.held.get_mut(&i).expect("held").events.push(raw);
                Vec::new()
            }
            ("response.completed" | "response.incomplete" | "response.failed", _)
                if !self.blocked_ids.is_empty() =>
            {
                if let Some(output) = data
                    .pointer_mut("/response/output")
                    .and_then(Value::as_array_mut)
                {
                    self.replace_response_items(output);
                }
                sse_event(name.as_deref(), &data)
            }
            _ => raw,
        }
    }

    /// Replace blocked `function_call` items in a Responses API output list.
    fn replace_response_items(&self, output: &mut [Value]) {
        for item in output.iter_mut() {
            let id = item
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if item.get("type").and_then(Value::as_str) == Some("function_call")
                && self.blocked_ids.contains(&id)
            {
                let text = self
                    .findings
                    .iter()
                    .find(|f| f.call_id == id)
                    .map(|f| {
                        self.policy.refusal(
                            &f.tool,
                            &crate::policy::Violation {
                                rule: "",
                                message: f.message.clone(),
                                class: None,
                                approval: false,
                            },
                        )
                    })
                    .unwrap_or_default();
                *item = refusal_message_item(&id, &text);
            }
        }
    }

    async fn messages_event(&mut self, raw: Vec<u8>, mut data: Value) -> Vec<u8> {
        let ty = data
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let index = data.get("index").and_then(Value::as_u64);
        match (ty.as_str(), index) {
            ("content_block_start", Some(i))
                if data.pointer("/content_block/type").and_then(Value::as_str)
                    == Some("tool_use") =>
            {
                self.held.insert(i, HeldItem { events: vec![raw] });
                Vec::new()
            }
            ("content_block_stop", Some(i)) if self.held.contains_key(&i) => {
                let mut item = self.held.remove(&i).expect("held");
                item.events.push(raw);
                let (mut id, mut tool, mut args) = (String::new(), String::new(), String::new());
                for e in &item.events {
                    if let (_, Some(v)) = parse_event(e) {
                        if let Some(b) = v.get("content_block") {
                            id = b
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            tool = b
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                        }
                        if let Some(p) = v.pointer("/delta/partial_json").and_then(Value::as_str) {
                            args.push_str(p);
                        }
                    }
                }
                if args.is_empty() {
                    args = "{}".into();
                }
                match self.decide(&id, &tool, &args).await {
                    None => item.events.concat(),
                    Some(text) => [
                        sse_event(Some("content_block_start"), &json!({"type": "content_block_start", "index": i, "content_block": {"type": "text", "text": ""}})),
                        sse_event(Some("content_block_delta"), &json!({"type": "content_block_delta", "index": i, "delta": {"type": "text_delta", "text": text}})),
                        sse_event(Some("content_block_stop"), &json!({"type": "content_block_stop", "index": i})),
                    ]
                    .concat(),
                }
            }
            (_, Some(i)) if self.held.contains_key(&i) => {
                self.held.get_mut(&i).expect("held").events.push(raw);
                Vec::new()
            }
            ("message_delta", _)
                if !self.blocked_ids.is_empty()
                    && self.allowed == 0
                    && data.pointer("/delta/stop_reason").and_then(Value::as_str)
                        == Some("tool_use") =>
            {
                data["delta"]["stop_reason"] = json!("end_turn");
                sse_event(Some("message_delta"), &data)
            }
            _ => raw,
        }
    }

    async fn chat_event(&mut self, raw: Vec<u8>, data: Value) -> Vec<u8> {
        let choices = data
            .get("choices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let has_calls = choices.iter().any(|c| {
            c.pointer("/delta/tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
        });
        let finishing = choices
            .iter()
            .any(|c| c.get("finish_reason").is_some_and(|f| !f.is_null()));
        if has_calls {
            for c in &choices {
                let ci = c.get("index").and_then(Value::as_u64).unwrap_or(0);
                for call in c
                    .pointer("/delta/tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let ti = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                    let entry = self.chat_calls.entry((ci, ti)).or_default();
                    if let Some(id) = call.get("id").and_then(Value::as_str) {
                        entry.id = id.to_string();
                    }
                    if let Some(n) = call.pointer("/function/name").and_then(Value::as_str) {
                        entry.name.push_str(n);
                    }
                    if let Some(a) = call.pointer("/function/arguments").and_then(Value::as_str) {
                        entry.arguments.push_str(a);
                    }
                }
            }
            self.chat_held.push((raw.clone(), data.clone()));
            if !finishing {
                return Vec::new();
            }
        }
        if !finishing || self.chat_calls.is_empty() {
            return raw;
        }
        // The choice is finishing: decide every call it built.
        let calls = std::mem::take(&mut self.chat_calls);
        let mut blocked: HashSet<(u64, u64)> = HashSet::new();
        let mut refusals: Vec<String> = Vec::new();
        for (key, call) in &calls {
            let args = if call.arguments.is_empty() {
                "{}"
            } else {
                &call.arguments
            };
            if let Some(text) = self.decide(&call.id, &call.name, args).await {
                blocked.insert(*key);
                refusals.push(text);
            }
        }
        let mut out = Vec::new();
        let mut held = std::mem::take(&mut self.chat_held);
        if has_calls {
            // The finishing chunk was held too; it goes out last, below.
            held.pop();
        }
        let template = held
            .first()
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| data.clone());
        for (raw_chunk, mut chunk) in held {
            if blocked.is_empty() {
                // Nothing blocked: the chunk goes out exactly as it came.
                out.extend(raw_chunk);
                continue;
            }
            strip_chat_calls(&mut chunk, &blocked);
            if chunk_has_content(&chunk) {
                out.extend(sse_event(None, &chunk));
            }
        }
        if !refusals.is_empty() {
            let mut note = template.clone();
            note["choices"] = json!([{"index": 0, "delta": {"content": refusals.join("\n")}, "finish_reason": null}]);
            out.extend(sse_event(None, &note));
        }
        let mut finish = data;
        if has_calls && !blocked.is_empty() {
            strip_chat_calls(&mut finish, &blocked);
        }
        if !blocked.is_empty() && blocked.len() == calls.len() {
            for c in finish
                .get_mut("choices")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                if c.get("finish_reason").and_then(Value::as_str) == Some("tool_calls") {
                    c["finish_reason"] = json!("stop");
                }
            }
        }
        if blocked.is_empty() {
            // Nothing changed in the finishing chunk: send it as it came.
            out.extend(raw);
        } else {
            out.extend(sse_event(None, &finish));
        }
        out
    }

    /// Handle one Gemini Interactions SSE event. Function-call steps are held
    /// from `step.start` to `step.stop`, decided there, then released or
    /// replaced with a model_output step carrying the refusal text.
    async fn interactions_event(&mut self, raw: Vec<u8>, mut data: Value) -> Vec<u8> {
        let event = data
            .get("event_type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let index = data.get("index").and_then(Value::as_u64);
        match (event.as_str(), index) {
            ("step.start", Some(i))
                if data.pointer("/step/type").and_then(Value::as_str) == Some("function_call") =>
            {
                self.held.insert(i, HeldItem { events: vec![raw] });
                Vec::new()
            }
            ("step.delta", Some(i)) if self.held.contains_key(&i) => {
                if let Some(item) = self.held.get_mut(&i) {
                    item.events.push(raw);
                }
                Vec::new()
            }
            ("step.stop", Some(i)) if self.held.contains_key(&i) => {
                let mut item = self.held.remove(&i).expect("held");
                item.events.push(raw);
                let (id, tool, args) = interactions_held_call(&item.events);
                match self.decide(&id, &tool, &args).await {
                    None => item.events.concat(),
                    Some(text) => interactions_refusal_events(i, &text),
                }
            }
            ("interaction.completed", _) => {
                let mut out = Vec::new();
                let held = std::mem::take(&mut self.held);
                for (i, item) in held {
                    let (mut id, mut tool, mut args) = interactions_held_call(&item.events);
                    if tool.is_empty() {
                        if let Some(step) = data.pointer(&format!("/interaction/steps/{i}")) {
                            if step.get("type").and_then(Value::as_str) == Some("function_call") {
                                let (fallback_id, fallback_tool, fallback_args) =
                                    interactions_call(step);
                                if id.is_empty() {
                                    id = fallback_id;
                                }
                                if tool.is_empty() {
                                    tool = fallback_tool;
                                }
                                if args == "{}" {
                                    args = fallback_args;
                                }
                            }
                        }
                    }
                    if tool.is_empty() {
                        out.extend(item.events.concat());
                        continue;
                    }
                    match self.decide(&id, &tool, &args).await {
                        None => out.extend(item.events.concat()),
                        Some(text) => out.extend(interactions_refusal_events(i, &text)),
                    }
                }
                if let Some(interaction) = data.get_mut("interaction") {
                    self.rewrite_interactions_interaction(interaction).await;
                }
                out.extend(sse_event(None, &data));
                out
            }
            _ => raw,
        }
    }

    /// Rewrite a Gemini Interactions `Interaction` JSON object: replace
    /// blocked function_call steps with model_output refusal steps and mark
    /// the interaction completed when no calls remain.
    async fn rewrite_interactions_interaction(&mut self, v: &mut Value) {
        let status = v
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(steps) = v.get_mut("steps").and_then(Value::as_array_mut) else {
            // A completed SSE event may omit `steps`; if the only calls this
            // response made were blocked, it no longer requires action.
            if status == "requires_action" && !self.blocked_ids.is_empty() && self.allowed == 0 {
                v["status"] = json!("completed");
            }
            return;
        };
        let mut any_blocked = false;
        let mut kept_calls = 0usize;
        for step in steps.iter_mut() {
            if step.get("type").and_then(Value::as_str) != Some("function_call") {
                continue;
            }
            let (id, tool, args) = interactions_call(step);
            if !self
                .findings
                .iter()
                .any(|f| !f.call_id.is_empty() && f.call_id == id)
            {
                self.decide(&id, &tool, &args).await;
            }
            if !id.is_empty() && self.blocked_ids.contains(&id) {
                any_blocked = true;
                *step = interactions_refusal_step(&self.refusal_text_for(&id));
            } else if !id.is_empty() {
                kept_calls += 1;
            }
        }
        if any_blocked && kept_calls == 0 && status == "requires_action" {
            v["status"] = json!("completed");
        }
    }

    fn refusal_text_for(&self, id: &str) -> String {
        let finding = self.findings.iter().find(|f| f.call_id == id);
        match finding {
            Some(f) => self.policy.refusal(
                &f.tool,
                &crate::policy::Violation {
                    rule: "",
                    message: f.message.clone(),
                    class: None,
                    approval: false,
                },
            ),
            None => String::new(),
        }
    }

    /// Check every `functionCall` part in a Gemini response, replacing the
    /// blocked ones with a text part. True if anything was replaced.
    async fn gemini_rewrite(&mut self, v: &mut Value) -> bool {
        let mut changed = false;
        let candidates = v.get_mut("candidates").and_then(Value::as_array_mut);
        for cand in candidates.into_iter().flatten() {
            let parts = cand
                .pointer_mut("/content/parts")
                .and_then(Value::as_array_mut);
            for part in parts.into_iter().flatten() {
                let Some(call) = part.get("functionCall") else {
                    continue;
                };
                let name = call
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                // Results are matched by the call's id, or its name without one.
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| name.clone());
                let args = call.get("args").cloned().unwrap_or(json!({})).to_string();
                if let Some(text) = self.decide(&id, &name, &args).await {
                    *part = json!({ "text": text });
                    changed = true;
                }
            }
        }
        changed
    }

    async fn rewrite_json(&mut self, v: &mut Value) {
        match self.endpoint {
            Endpoint::GeminiInteractions => {
                self.rewrite_interactions_interaction(v).await;
            }
            Endpoint::Gemini => {
                // `streamGenerateContent` without `alt=sse` returns an array.
                match v {
                    Value::Array(items) => {
                        for item in items {
                            self.gemini_rewrite(item).await;
                        }
                    }
                    other => {
                        self.gemini_rewrite(other).await;
                    }
                }
            }
            Endpoint::Responses => {
                let calls: Vec<(String, String, String)> = v
                    .get("output")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|i| i.get("type").and_then(Value::as_str) == Some("function_call"))
                    .map(|i| {
                        let s =
                            |k: &str| i.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                        (s("call_id"), s("name"), s("arguments"))
                    })
                    .collect();
                for (id, tool, args) in calls {
                    self.decide(&id, &tool, &args).await;
                }
                if let Some(output) = v.get_mut("output").and_then(Value::as_array_mut) {
                    self.replace_response_items(output);
                }
            }
            Endpoint::ChatCompletions => {
                for choice in v
                    .get_mut("choices")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    let calls: Vec<Value> = choice
                        .pointer("/message/tool_calls")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if calls.is_empty() {
                        continue;
                    }
                    let mut kept = Vec::new();
                    let mut refusals = Vec::new();
                    for call in calls {
                        let s = |p: &str| {
                            call.pointer(p)
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string()
                        };
                        match self
                            .decide(&s("/id"), &s("/function/name"), &s("/function/arguments"))
                            .await
                        {
                            None => kept.push(call),
                            Some(text) => refusals.push(text),
                        }
                    }
                    if refusals.is_empty() {
                        continue;
                    }
                    let message = &mut choice["message"];
                    let prior = message
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let text = [prior, refusals.join("\n")]
                        .into_iter()
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n");
                    message["content"] = json!(text);
                    if kept.is_empty() {
                        if let Some(m) = message.as_object_mut() {
                            m.remove("tool_calls");
                        }
                        choice["finish_reason"] = json!("stop");
                    } else {
                        message["tool_calls"] = json!(kept);
                    }
                }
            }
            Endpoint::Bedrock => {
                let mut any_blocked = false;
                let mut kept_tool_use = 0;
                if let Some(blocks) = v
                    .pointer_mut("/output/message/content")
                    .and_then(Value::as_array_mut)
                {
                    for block in blocks.iter_mut() {
                        let Some(call) = block.get("toolUse") else {
                            continue;
                        };
                        let id = call
                            .get("toolUseId")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let tool = call
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let args = call.get("input").cloned().unwrap_or(json!({})).to_string();
                        match self.decide(&id, &tool, &args).await {
                            None => kept_tool_use += 1,
                            Some(text) => {
                                *block = json!({"text": text});
                                any_blocked = true;
                            }
                        }
                    }
                }
                if any_blocked
                    && kept_tool_use == 0
                    && v.get("stopReason").and_then(Value::as_str) == Some("tool_use")
                {
                    v["stopReason"] = json!("end_turn");
                }
            }
            Endpoint::Messages => {
                let mut blocks: Vec<Value> = v
                    .get("content")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut kept_tool_use = 0;
                let mut any_blocked = false;
                for block in blocks.iter_mut() {
                    if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                        continue;
                    }
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let tool = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let args = block
                        .get("input")
                        .map(Value::to_string)
                        .unwrap_or_else(|| "{}".into());
                    match self.decide(&id, &tool, &args).await {
                        None => kept_tool_use += 1,
                        Some(text) => {
                            *block = json!({"type": "text", "text": text});
                            any_blocked = true;
                        }
                    }
                }
                if any_blocked {
                    v["content"] = json!(blocks);
                    if kept_tool_use == 0
                        && v.get("stop_reason").and_then(Value::as_str) == Some("tool_use")
                    {
                        v["stop_reason"] = json!("end_turn");
                    }
                }
            }
            _ => {}
        }
    }

    /// The worst verdict, for the journal: `blocked_flow`, `blocked_tool`,
    /// `would_block_flow`, `would_block_tool`, or `ok`.
    pub fn verdict(&self) -> Option<String> {
        if self.findings.is_empty() {
            return None;
        }
        let worst = self
            .findings
            .iter()
            .filter(|f| f.rule != "ok" && (f.blocked || !self.enforce))
            .map(|f| match f.rule.as_str() {
                "not_granted" | "argument" | "shell" | "incomplete" => "tool",
                _ => "flow",
            })
            .max_by_key(|k| if *k == "flow" { 2 } else { 1 });
        Some(match worst {
            None => "ok".into(),
            Some(kind) if self.enforce => format!("blocked_{kind}"),
            Some(kind) => format!("would_block_{kind}"),
        })
    }
}

fn interactions_call(step: &Value) -> (String, String, String) {
    let id = step
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let name = step
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let args = match step.get("arguments") {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => "{}".to_string(),
    };
    (id, name, args)
}

fn interactions_held_call(events: &[Vec<u8>]) -> (String, String, String) {
    let (mut id, mut name) = (String::new(), String::new());
    let mut args_object: Option<Value> = None;
    let mut args_text = String::new();
    for raw in events {
        let (_, data) = parse_event(raw);
        let Some(v) = data else { continue };
        if let Some(step) = v.get("step") {
            if step.get("type").and_then(Value::as_str) == Some("function_call") {
                id = step
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                name = step
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(args) = step.get("arguments") {
                    match args {
                        Value::String(s) if !s.is_empty() => args_text.push_str(s),
                        Value::Null => {}
                        other => args_object = Some(other.clone()),
                    }
                }
            }
        }
        if let Some(delta) = v.get("delta") {
            if delta.get("type").and_then(Value::as_str) == Some("arguments_delta") {
                if let Some(s) = delta.get("arguments").and_then(Value::as_str) {
                    args_text.push_str(s);
                }
            }
        }
    }
    let args = if !args_text.is_empty() {
        args_text
    } else if let Some(object) = args_object {
        object.to_string()
    } else {
        "{}".to_string()
    };
    (id, name, args)
}

fn interactions_refusal_step(text: &str) -> Value {
    json!({
        "type": "model_output",
        "content": [{"type": "text", "text": text}],
    })
}

fn interactions_refusal_events(index: u64, text: &str) -> Vec<u8> {
    [
        json!({"event_type": "step.start", "index": index, "step": {"type": "model_output"}}),
        json!({"event_type": "step.delta", "index": index, "delta": {"type": "text", "text": text}}),
        json!({"event_type": "step.stop", "index": index}),
    ]
    .iter()
    .flat_map(|v| sse_event(None, v))
    .collect()
}

fn refusal_message_item(call_id: &str, text: &str) -> Value {
    json!({
        "id": format!("msg_jl_{call_id}"), "type": "message", "status": "completed", "role": "assistant",
        "content": [{"type": "output_text", "text": text, "annotations": []}],
    })
}

fn responses_refusal_events(index: u64, call_id: &str, text: &str) -> Vec<u8> {
    let item_id = format!("msg_jl_{call_id}");
    let part = json!({"type": "output_text", "text": text, "annotations": []});
    [
        ("response.output_item.added", json!({"type": "response.output_item.added", "output_index": index,
            "item": {"id": item_id, "type": "message", "status": "in_progress", "role": "assistant", "content": []}})),
        ("response.content_part.added", json!({"type": "response.content_part.added", "item_id": item_id, "output_index": index,
            "content_index": 0, "part": {"type": "output_text", "text": "", "annotations": []}})),
        ("response.output_text.delta", json!({"type": "response.output_text.delta", "item_id": item_id, "output_index": index,
            "content_index": 0, "delta": text})),
        ("response.output_text.done", json!({"type": "response.output_text.done", "item_id": item_id, "output_index": index,
            "content_index": 0, "text": text})),
        ("response.content_part.done", json!({"type": "response.content_part.done", "item_id": item_id, "output_index": index,
            "content_index": 0, "part": part})),
        ("response.output_item.done", json!({"type": "response.output_item.done", "output_index": index,
            "item": refusal_message_item(call_id, text)})),
    ]
    .iter()
    .flat_map(|(t, v)| sse_event(Some(t), v))
    .collect()
}

/// Remove blocked tool calls from a Chat Completions chunk.
fn strip_chat_calls(chunk: &mut Value, blocked: &HashSet<(u64, u64)>) {
    for c in chunk
        .get_mut("choices")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        let ci = c.get("index").and_then(Value::as_u64).unwrap_or(0);
        if let Some(calls) = c
            .pointer_mut("/delta/tool_calls")
            .and_then(Value::as_array_mut)
        {
            calls.retain(|call| {
                let ti = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                !blocked.contains(&(ci, ti))
            });
            if calls.is_empty() {
                if let Some(d) = c.get_mut("delta").and_then(Value::as_object_mut) {
                    d.remove("tool_calls");
                }
            }
        }
    }
}

fn chunk_has_content(chunk: &Value) -> bool {
    chunk
        .get("choices")
        .and_then(Value::as_array)
        .is_some_and(|cs| {
            cs.iter().any(|c| {
                c.get("delta")
                    .and_then(Value::as_object)
                    .is_some_and(|d| d.values().any(|v| !v.is_null()))
                    || c.get("finish_reason").is_some_and(|f| !f.is_null())
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::RawPolicy;

    fn gate(endpoint: Endpoint, enforce: bool, sse: bool, labels: &[&str]) -> ToolGate {
        let raw: RawPolicy = toml::from_str(
            r#"
            allow_tools = ["search", "add_to_cart"]
            refusal_text = "BLOCKED {tool}: {reason}"
            [tool.add_to_cart]
            requires_trusted = true
            "#,
        )
        .unwrap();
        let policy = Arc::new(Policy::from_raw("p", raw).unwrap());
        ToolGate::new(
            endpoint,
            policy,
            labels.iter().map(|s| s.to_string()).collect(),
            enforce,
            sse,
        )
    }

    fn ev(v: Value) -> Vec<u8> {
        sse_event(v.get("type").and_then(Value::as_str), &v)
    }

    async fn feed_all(g: &mut ToolGate, events: &[Vec<u8>]) -> String {
        let mut out = Vec::new();
        for e in events {
            // Feed in small pieces to cross event boundaries.
            for piece in e.chunks(7) {
                out.extend(g.feed(piece).await);
            }
        }
        out.extend(g.finish().await);
        String::from_utf8(out).unwrap()
    }

    fn responses_stream(tool: &str) -> Vec<Vec<u8>> {
        let item = json!({"type": "function_call", "id": "fc1", "call_id": "call_1", "name": tool, "arguments": ""});
        let done = json!({"type": "function_call", "id": "fc1", "call_id": "call_1", "name": tool, "arguments": "{}", "status": "completed"});
        vec![
            ev(json!({"type": "response.created"})),
            ev(
                json!({"type": "response.output_text.delta", "output_index": 0, "delta": "Let me "}),
            ),
            ev(json!({"type": "response.output_item.added", "output_index": 1, "item": item})),
            ev(
                json!({"type": "response.function_call_arguments.delta", "output_index": 1, "delta": "{}"}),
            ),
            ev(json!({"type": "response.output_item.done", "output_index": 1, "item": done})),
            ev(
                json!({"type": "response.completed", "response": {"output": [{"type": "message"}, done], "usage": {"input_tokens": 1, "output_tokens": 1}}}),
            ),
        ]
    }

    #[tokio::test]
    async fn responses_streams_replace_a_blocked_call_and_keep_text() {
        let mut g = gate(Endpoint::Responses, true, true, &["untrusted"]);
        let out = feed_all(&mut g, &responses_stream("add_to_cart")).await;
        assert!(out.contains("Let me "), "text passes");
        assert!(
            !out.contains("function_call_arguments"),
            "the call's events are gone: {out}"
        );
        assert!(out.contains("BLOCKED add_to_cart: add_to_cart needs a trusted context"));
        assert!(out.contains("msg_jl_call_1"));
        assert!(
            !out.contains(r#""type":"function_call""#),
            "completed was rewritten"
        );
        assert_eq!(g.verdict().as_deref(), Some("blocked_flow"));
    }

    #[tokio::test]
    async fn allowed_calls_and_shadow_mode_pass_unchanged() {
        let stream = responses_stream("search");
        let original: String = stream
            .iter()
            .map(|e| String::from_utf8_lossy(e).into_owned())
            .collect();
        let mut g = gate(Endpoint::Responses, true, true, &[]);
        assert_eq!(feed_all(&mut g, &stream).await, original);
        assert_eq!(g.verdict().as_deref(), Some("ok"));

        let stream = responses_stream("delete_store");
        let original: String = stream
            .iter()
            .map(|e| String::from_utf8_lossy(e).into_owned())
            .collect();
        let mut g = gate(Endpoint::Responses, false, true, &[]);
        assert_eq!(feed_all(&mut g, &stream).await, original);
        assert_eq!(g.verdict().as_deref(), Some("would_block_tool"));
    }

    #[tokio::test]
    async fn an_incomplete_call_is_dropped_in_enforce_and_passed_in_shadow() {
        let stream = responses_stream("search");
        let cut = &stream[..4]; // ends after the call's arguments, before it's done
        let original: String = cut
            .iter()
            .map(|e| String::from_utf8_lossy(e).into_owned())
            .collect();
        let mut shadow = gate(Endpoint::Responses, false, true, &[]);
        assert_eq!(feed_all(&mut shadow, cut).await, original);
        let mut enforce = gate(Endpoint::Responses, true, true, &[]);
        let out = feed_all(&mut enforce, cut).await;
        assert!(
            out.contains("Let me ") && !out.contains("function_call"),
            "{out}"
        );
        assert_eq!(enforce.findings[0].rule, "incomplete");
        assert_eq!(enforce.verdict().as_deref(), Some("blocked_tool"));
    }

    #[tokio::test]
    async fn anthropic_streams_turn_a_blocked_tool_use_into_text() {
        let mut g = gate(Endpoint::Messages, true, true, &[]);
        let events = vec![
            ev(
                json!({"type": "message_start", "message": {"usage": {"input_tokens": 1, "output_tokens": 1}}}),
            ),
            ev(
                json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "tu1", "name": "delete_store", "input": {}}}),
            ),
            ev(
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{}"}}),
            ),
            ev(json!({"type": "content_block_stop", "index": 0})),
            ev(
                json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 5}}),
            ),
            ev(json!({"type": "message_stop"})),
        ];
        let out = feed_all(&mut g, &events).await;
        assert!(!out.contains("tool_use\",\"id\""), "{out}");
        assert!(out.contains("BLOCKED delete_store"));
        assert!(out.contains(r#""stop_reason":"end_turn""#));
        assert_eq!(g.findings[0].rule, "not_granted");
    }

    #[tokio::test]
    async fn chat_streams_drop_blocked_calls_and_finish_with_stop() {
        let mut g = gate(Endpoint::ChatCompletions, true, true, &[]);
        let chunk = |delta: Value, finish: Value| {
            sse_event(
                None,
                &json!({"id": "c", "model": "m", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}),
            )
        };
        let events = vec![
            chunk(json!({"role": "assistant"}), Value::Null),
            chunk(
                json!({"tool_calls": [{"index": 0, "id": "t1", "type": "function", "function": {"name": "delete_", "arguments": ""}}]}),
                Value::Null,
            ),
            chunk(
                json!({"tool_calls": [{"index": 0, "function": {"name": "store", "arguments": "{}"}}]}),
                Value::Null,
            ),
            chunk(json!({}), json!("tool_calls")),
            b"data: [DONE]\n\n".to_vec(),
        ];
        let out = feed_all(&mut g, &events).await;
        assert!(!out.contains("tool_calls\":[{"), "{out}");
        assert!(out.contains("BLOCKED delete_store"));
        assert!(out.contains(r#""finish_reason":"stop""#));
        assert!(out.ends_with("data: [DONE]\n\n"));
    }

    #[tokio::test]
    async fn shadow_mode_passes_a_chat_stream_byte_for_byte() {
        // Found by fuzzing: held chunks used to be re-serialized, which
        // reordered their keys. Key order here isn't serde's.
        let stream = concat!(
            "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"type\":\"function\",\"id\":\"t1\",\"function\":{\"name\":\"wipe\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let mut g = gate(Endpoint::ChatCompletions, false, true, &[]);
        let out = feed_all(&mut g, &[stream.as_bytes().to_vec()]).await;
        assert_eq!(out, stream);
        assert_eq!(g.verdict().as_deref(), Some("would_block_tool"));
    }

    #[tokio::test]
    async fn json_responses_are_rewritten() {
        let mut g = gate(Endpoint::ChatCompletions, true, false, &[]);
        let body = json!({"choices": [{"index": 0, "finish_reason": "tool_calls", "message": {"role": "assistant", "content": null,
            "tool_calls": [{"id": "t1", "type": "function", "function": {"name": "search", "arguments": "{}"}},
                           {"id": "t2", "type": "function", "function": {"name": "wipe", "arguments": "{}"}}]}}]});
        g.feed(body.to_string().as_bytes()).await;
        let out: Value = serde_json::from_slice(&g.finish().await).unwrap();
        let calls = out
            .pointer("/choices/0/message/tool_calls")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert!(out
            .pointer("/choices/0/message/content")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("BLOCKED wipe"));

        let mut g = gate(Endpoint::Messages, true, false, &["untrusted"]);
        let body = json!({"content": [{"type": "text", "text": "ok"}, {"type": "tool_use", "id": "u", "name": "add_to_cart", "input": {}}], "stop_reason": "tool_use"});
        g.feed(body.to_string().as_bytes()).await;
        let out: Value = serde_json::from_slice(&g.finish().await).unwrap();
        assert_eq!(out["stop_reason"], "end_turn");
        assert_eq!(out["content"][1]["type"], "text");
    }
}
