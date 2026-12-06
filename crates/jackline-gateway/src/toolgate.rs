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
        }
    }

    /// Check a call; returns the refusal text if it is to be replaced.
    fn decide(&mut self, call_id: &str, tool: &str, arguments: &str) -> Option<String> {
        match self.policy.check(tool, arguments, &self.labels) {
            Ok(()) => {
                self.allowed += 1;
                self.findings.push(Finding {
                    call_id: call_id.into(),
                    tool: tool.into(),
                    rule: "ok".into(),
                    message: String::new(),
                    blocked: false,
                    class: None,
                });
                None
            }
            Err(v) => {
                self.findings.push(Finding {
                    call_id: call_id.into(),
                    tool: tool.into(),
                    rule: v.rule.into(),
                    message: v.message.clone(),
                    blocked: self.enforce,
                    class: v.class.map(str::to_string),
                });
                if self.enforce {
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
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<u8> {
        if !self.sse {
            self.json.extend_from_slice(chunk);
            return if self.enforce {
                Vec::new()
            } else {
                chunk.to_vec()
            };
        }
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(end) = event_end(&self.buf) {
            let raw: Vec<u8> = self.buf.drain(..end).collect();
            out.extend(self.event(raw));
        }
        if self.enforce {
            out
        } else {
            chunk.to_vec()
        }
    }

    /// The bytes still to send when the provider's response ends.
    pub fn finish(&mut self) -> Vec<u8> {
        if !self.sse {
            let json = std::mem::take(&mut self.json);
            let rewritten = match serde_json::from_slice::<Value>(&json) {
                Ok(mut v) => {
                    self.rewrite_json(&mut v);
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

    fn event(&mut self, raw: Vec<u8>) -> Vec<u8> {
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
            Endpoint::Responses => self.responses_event(raw, name, data),
            Endpoint::Messages => self.messages_event(raw, data),
            Endpoint::ChatCompletions => self.chat_event(raw, data),
            Endpoint::Gemini => {
                let mut data = data;
                if self.gemini_rewrite(&mut data) {
                    sse_event(None, &data)
                } else {
                    raw
                }
            }
            _ => raw,
        }
    }

    fn responses_event(&mut self, raw: Vec<u8>, name: Option<String>, mut data: Value) -> Vec<u8> {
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
                match self.decide(&call_id, &tool, &args) {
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
                            },
                        )
                    })
                    .unwrap_or_default();
                *item = refusal_message_item(&id, &text);
            }
        }
    }

    fn messages_event(&mut self, raw: Vec<u8>, mut data: Value) -> Vec<u8> {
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
                match self.decide(&id, &tool, &args) {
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

    fn chat_event(&mut self, raw: Vec<u8>, data: Value) -> Vec<u8> {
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
            if let Some(text) = self.decide(&call.id, &call.name, args) {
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

    /// Check every `functionCall` part in a Gemini response, replacing the
    /// blocked ones with a text part. True if anything was replaced.
    fn gemini_rewrite(&mut self, v: &mut Value) -> bool {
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
                if let Some(text) = self.decide(&id, &name, &args) {
                    *part = json!({ "text": text });
                    changed = true;
                }
            }
        }
        changed
    }

    fn rewrite_json(&mut self, v: &mut Value) {
        match self.endpoint {
            Endpoint::Gemini => {
                // `streamGenerateContent` without `alt=sse` returns an array.
                match v {
                    Value::Array(items) => {
                        for item in items {
                            self.gemini_rewrite(item);
                        }
                    }
                    other => {
                        self.gemini_rewrite(other);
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
                    self.decide(&id, &tool, &args);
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
                        match self.decide(
                            &s("/id"),
                            &s("/function/name"),
                            &s("/function/arguments"),
                        ) {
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
                    match self.decide(&id, &tool, &args) {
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
            .filter(|f| f.rule != "ok")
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

    fn feed_all(g: &mut ToolGate, events: &[Vec<u8>]) -> String {
        let mut out = Vec::new();
        for e in events {
            // Feed in small pieces to cross event boundaries.
            for piece in e.chunks(7) {
                out.extend(g.feed(piece));
            }
        }
        out.extend(g.finish());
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

    #[test]
    fn responses_streams_replace_a_blocked_call_and_keep_text() {
        let mut g = gate(Endpoint::Responses, true, true, &["untrusted"]);
        let out = feed_all(&mut g, &responses_stream("add_to_cart"));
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

    #[test]
    fn allowed_calls_and_shadow_mode_pass_unchanged() {
        let stream = responses_stream("search");
        let original: String = stream
            .iter()
            .map(|e| String::from_utf8_lossy(e).into_owned())
            .collect();
        let mut g = gate(Endpoint::Responses, true, true, &[]);
        assert_eq!(feed_all(&mut g, &stream), original);
        assert_eq!(g.verdict().as_deref(), Some("ok"));

        let stream = responses_stream("delete_store");
        let original: String = stream
            .iter()
            .map(|e| String::from_utf8_lossy(e).into_owned())
            .collect();
        let mut g = gate(Endpoint::Responses, false, true, &[]);
        assert_eq!(feed_all(&mut g, &stream), original);
        assert_eq!(g.verdict().as_deref(), Some("would_block_tool"));
    }

    #[test]
    fn an_incomplete_call_is_dropped_in_enforce_and_passed_in_shadow() {
        let stream = responses_stream("search");
        let cut = &stream[..4]; // ends after the call's arguments, before it's done
        let original: String = cut
            .iter()
            .map(|e| String::from_utf8_lossy(e).into_owned())
            .collect();
        let mut shadow = gate(Endpoint::Responses, false, true, &[]);
        assert_eq!(feed_all(&mut shadow, cut), original);
        let mut enforce = gate(Endpoint::Responses, true, true, &[]);
        let out = feed_all(&mut enforce, cut);
        assert!(
            out.contains("Let me ") && !out.contains("function_call"),
            "{out}"
        );
        assert_eq!(enforce.findings[0].rule, "incomplete");
        assert_eq!(enforce.verdict().as_deref(), Some("blocked_tool"));
    }

    #[test]
    fn anthropic_streams_turn_a_blocked_tool_use_into_text() {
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
        let out = feed_all(&mut g, &events);
        assert!(!out.contains("tool_use\",\"id\""), "{out}");
        assert!(out.contains("BLOCKED delete_store"));
        assert!(out.contains(r#""stop_reason":"end_turn""#));
        assert_eq!(g.findings[0].rule, "not_granted");
    }

    #[test]
    fn chat_streams_drop_blocked_calls_and_finish_with_stop() {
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
        let out = feed_all(&mut g, &events);
        assert!(!out.contains("tool_calls\":[{"), "{out}");
        assert!(out.contains("BLOCKED delete_store"));
        assert!(out.contains(r#""finish_reason":"stop""#));
        assert!(out.ends_with("data: [DONE]\n\n"));
    }

    #[test]
    fn shadow_mode_passes_a_chat_stream_byte_for_byte() {
        // Found by fuzzing: held chunks used to be re-serialized, which
        // reordered their keys. Key order here isn't serde's.
        let stream = concat!(
            "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"type\":\"function\",\"id\":\"t1\",\"function\":{\"name\":\"wipe\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"c\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let mut g = gate(Endpoint::ChatCompletions, false, true, &[]);
        let out = feed_all(&mut g, &[stream.as_bytes().to_vec()]);
        assert_eq!(out, stream);
        assert_eq!(g.verdict().as_deref(), Some("would_block_tool"));
    }

    #[test]
    fn json_responses_are_rewritten() {
        let mut g = gate(Endpoint::ChatCompletions, true, false, &[]);
        let body = json!({"choices": [{"index": 0, "finish_reason": "tool_calls", "message": {"role": "assistant", "content": null,
            "tool_calls": [{"id": "t1", "type": "function", "function": {"name": "search", "arguments": "{}"}},
                           {"id": "t2", "type": "function", "function": {"name": "wipe", "arguments": "{}"}}]}}]});
        g.feed(body.to_string().as_bytes());
        let out: Value = serde_json::from_slice(&g.finish()).unwrap();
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
        g.feed(body.to_string().as_bytes());
        let out: Value = serde_json::from_slice(&g.finish()).unwrap();
        assert_eq!(out["stop_reason"], "end_turn");
        assert_eq!(out["content"][1]["type"], "text");
    }
}
