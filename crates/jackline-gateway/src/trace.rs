//! Reconstruct a run's conversation from stored full payloads, alongside the
//! gateway decisions (tool checks, approvals, verdicts, cost).
//!
//! The trace is read-only and only includes payloads that were stored in
//! `payload_mode = "full"` (redacted before storage). It never stores or
//! fabricates hidden chain-of-thought; it shows the messages the provider
//! actually received and returned.

use anyhow::Result;
use serde_json::{json, Value};

use crate::journal::{Journal, Row};

/// Build the conversation trace for one run.
pub fn build(journal: &Journal, run_id: &str) -> Result<Value> {
    let mut rows: Vec<Row> = journal
        .rows_since(0)?
        .into_iter()
        .filter(|r| r.run_id == run_id)
        .collect();
    rows.sort_by_key(|r| (r.started_ms, r.id));

    let mut calls = Vec::new();
    let mut message_count = 0usize;
    let mut stored_calls = 0usize;
    let mut previous: Vec<Value> = Vec::new();
    for row in &rows {
        let request = journal.payload(row.id, "request")?;
        let response = journal.payload(row.id, "response")?;
        let (messages, response_messages, changed_context) = match request.as_deref() {
            Some(bytes) => {
                stored_calls += 1;
                let body: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
                let mut messages = parse_request(&row.endpoint, &body);
                let changed = !messages.starts_with(&previous) && !previous.is_empty();
                let new_count = if messages.starts_with(&previous) {
                    messages.len().saturating_sub(previous.len())
                } else {
                    messages.len()
                };
                let response_messages = response
                    .as_deref()
                    .map(|r| parse_response(&row.endpoint, row.stream, r))
                    .unwrap_or_default();
                foreach_new(&mut messages, new_count);
                previous = messages.clone();
                (messages, response_messages, changed)
            }
            None => (Vec::new(), Vec::new(), false),
        };
        message_count += messages.len() + response_messages.len();
        calls.push(json!({
            "call_id": row.id,
            "started_ms": row.started_ms,
            "finished_ms": row.finished_ms,
            "seq": row.seq,
            "endpoint": row.endpoint,
            "model": row.model,
            "stream": row.stream,
            "mode": row.mode,
            "verdict": row.verdict,
            "status": row.status,
            "scope": row.scope,
            "cost_micros": row.cost_micros,
            "input_tokens": row.input_tokens,
            "cached_tokens": row.cached_tokens,
            "output_tokens": row.output_tokens,
            "tool_verdict": row.tool_verdict,
            "findings": row.tool_detail.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or(json!([])),
            "approval": approval_from_findings(row.tool_detail.as_deref()),
            "note": row.note,
            "redactions": row.redactions,
            "request_stored": request.is_some(),
            "response_stored": response.is_some(),
            "context_changed": changed_context,
            "messages": messages,
            "response_messages": response_messages,
        }));
    }
    Ok(json!({
        "run_id": run_id,
        "calls": calls.len(),
        "stored_calls": stored_calls,
        "messages": message_count,
        "payload_note": if stored_calls == calls.len() && !calls.is_empty() {
            Value::Null
        } else {
            json!("Some calls have no stored request/response payload. Use payload_mode = \"full\" to see the conversation; hashed and none modes keep only metadata.")
        },
        "timeline": calls,
    }))
}

fn approval_from_findings(detail: Option<&str>) -> Value {
    let findings = detail
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    for f in findings {
        if let Some(a) = f.get("approval") {
            return a.clone();
        }
    }
    Value::Null
}

fn foreach_new(messages: &mut [Value], new_count: usize) {
    let start = messages.len().saturating_sub(new_count);
    for (i, m) in messages.iter_mut().enumerate() {
        if let Some(o) = m.as_object_mut() {
            o.insert("new".into(), json!(i >= start));
        }
    }
}

fn parse_request(endpoint: &str, body: &Value) -> Vec<Value> {
    match endpoint {
        "responses" => parse_responses_request(body),
        "chat_completions" => parse_chat_request(body),
        "messages" => parse_messages_request(body),
        "gemini" => parse_gemini_request(body),
        "gemini_interactions" => parse_interactions_request(body),
        "bedrock" => parse_bedrock_request(body),
        _ => Vec::new(),
    }
}

fn parse_response(endpoint: &str, stream: bool, raw: &[u8]) -> Vec<Value> {
    if stream {
        return parse_stream(endpoint, raw);
    }
    let Ok(body) = serde_json::from_slice::<Value>(raw) else {
        return Vec::new();
    };
    match endpoint {
        "responses" => body
            .get("output")
            .map(|v| parse_responses_items(v, "assistant"))
            .unwrap_or_default(),
        "chat_completions" => body
            .pointer("/choices/0/message")
            .map(parse_chat_message)
            .unwrap_or_default(),
        "messages" => {
            parse_anthropic_content(body.get("content").unwrap_or(&Value::Null), "assistant")
        }
        "gemini" => body
            .pointer("/candidates/0/content/parts")
            .map(|p| parse_gemini_parts(p, "assistant"))
            .unwrap_or_default(),
        "gemini_interactions" => body
            .get("steps")
            .and_then(Value::as_array)
            .map(|s| parse_interactions_steps(s))
            .unwrap_or_default(),
        "bedrock" => body
            .pointer("/output/message/content")
            .map(|c| parse_bedrock_content(c, "assistant"))
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn text_content(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => {
            let parts: Vec<_> = a
                .iter()
                .filter_map(|x| x.get("text").and_then(Value::as_str).map(str::to_string))
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(""))
            }
        }
        Value::Object(o) => o
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| o.get("content").and_then(Value::as_str).map(str::to_string)),
        _ => None,
    }
}

fn msg(role: &str, text: impl Into<String>, extra: Value) -> Value {
    let mut o = serde_json::Map::new();
    o.insert("role".into(), json!(role));
    o.insert("kind".into(), json!("text"));
    o.insert("text".into(), json!(text.into()));
    if let Value::Object(more) = extra {
        o.extend(more);
    }
    Value::Object(o)
}

fn tool_call(role: &str, call_id: &str, name: &str, input: Value) -> Value {
    json!({"role": role, "kind": "tool_call", "call_id": call_id, "name": name, "input": input})
}

fn tool_result(call_id: &str, output: Value) -> Value {
    json!({"role": "tool", "kind": "tool_result", "call_id": call_id, "text": text_of(&output)})
}

fn text_of(v: &Value) -> String {
    text_content(v).unwrap_or_else(|| match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    })
}

fn arguments(v: &Value) -> Value {
    match v {
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| json!(s)),
        other => other.clone(),
    }
}

fn parse_responses_request(body: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    match body.get("input") {
        Some(Value::String(s)) => out.push(msg("user", s.clone(), json!({}))),
        Some(v) => out.extend(parse_responses_items(v, "user")),
        None => {}
    }
    out
}

fn parse_responses_items(items: &Value, default_role: &str) -> Vec<Value> {
    let Some(items) = items.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let ty = item.get("type").and_then(Value::as_str);
        match ty {
            Some("function_call") => {
                out.push(tool_call(
                    &role_of(item, default_role),
                    item.get("call_id").and_then(Value::as_str).unwrap_or(""),
                    item.get("name").and_then(Value::as_str).unwrap_or(""),
                    arguments(item.get("arguments").unwrap_or(&json!({}))),
                ));
            }
            Some("function_call_output") => {
                out.push(tool_result(
                    item.get("call_id").and_then(Value::as_str).unwrap_or(""),
                    item.get("output").unwrap_or(&Value::Null).clone(),
                ));
            }
            _ => {
                let role = role_of(item, default_role);
                let content = item.get("content").unwrap_or(item);
                if let Some(text) = text_content(content) {
                    out.push(msg(&role, text, json!({})));
                } else if let Some(a) = content.as_array() {
                    for block in a {
                        let bty = block.get("type").and_then(Value::as_str).unwrap_or("");
                        if bty.contains("image") {
                            out.push(msg(&role, "[image]", json!({"kind": "image"})));
                        } else if let Some(t) = block.get("text").and_then(Value::as_str) {
                            out.push(msg(&role, t, json!({})));
                        } else if block.get("type").and_then(Value::as_str) == Some("function_call")
                        {
                            out.push(tool_call(
                                &role,
                                block.get("call_id").and_then(Value::as_str).unwrap_or(""),
                                block.get("name").and_then(Value::as_str).unwrap_or(""),
                                arguments(block.get("arguments").unwrap_or(&json!({}))),
                            ));
                        }
                    }
                }
            }
        }
    }
    out
}

fn role_of(v: &Value, default: &str) -> String {
    match v.get("role").and_then(Value::as_str) {
        Some("model" | "assistant") => "assistant".into(),
        Some("developer" | "system") => "system".into(),
        Some("tool") => "tool".into(),
        Some("user") => "user".into(),
        Some(other) => other.into(),
        None => default.into(),
    }
}

fn parse_chat_request(body: &Value) -> Vec<Value> {
    body.get("messages")
        .and_then(Value::as_array)
        .map(|a| a.iter().flat_map(parse_chat_message).collect())
        .unwrap_or_default()
}

fn parse_chat_message(m: &Value) -> Vec<Value> {
    let role = role_of(m, "user");
    let mut out = Vec::new();
    match m.get("content") {
        Some(Value::String(s)) => {
            if !s.is_empty() {
                out.push(msg(&role, s.clone(), json!({})));
            }
        }
        Some(Value::Array(a)) => {
            for block in a {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    out.push(msg(&role, t, json!({})));
                } else if block
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.contains("image"))
                {
                    out.push(msg(&role, "[image]", json!({"kind": "image"})));
                }
            }
        }
        _ => {}
    }
    if let Some(calls) = m.get("tool_calls").and_then(Value::as_array) {
        for c in calls {
            let f = c.get("function").unwrap_or(c);
            out.push(tool_call(
                "assistant",
                c.get("id").and_then(Value::as_str).unwrap_or(""),
                f.get("name").and_then(Value::as_str).unwrap_or(""),
                arguments(f.get("arguments").unwrap_or(&json!({}))),
            ));
        }
    }
    if let Some(call_id) = m.get("tool_call_id").and_then(Value::as_str) {
        let last = out.pop();
        out.push(tool_result(
            call_id,
            last.map(|v| v["text"].clone()).unwrap_or(Value::Null),
        ));
    }
    out
}

fn parse_messages_request(body: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(system) = body.get("system") {
        if let Some(t) = text_content(system) {
            out.push(msg("system", t, json!({})));
        }
    }
    if let Some(msgs) = body.get("messages").and_then(Value::as_array) {
        for m in msgs {
            let role = role_of(m, "user");
            match m.get("content") {
                Some(Value::String(s)) => out.push(msg(&role, s.clone(), json!({}))),
                Some(Value::Array(blocks)) => out.extend(parse_anthropic_blocks(blocks, &role)),
                _ => {}
            }
        }
    }
    out
}

fn parse_anthropic_content(content: &Value, role: &str) -> Vec<Value> {
    match content {
        Value::String(s) => vec![msg(role, s.clone(), json!({}))],
        Value::Array(a) => parse_anthropic_blocks(a, role),
        _ => Vec::new(),
    }
}

fn parse_anthropic_blocks(blocks: &[Value], role: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for b in blocks {
        match b.get("type").and_then(Value::as_str).unwrap_or("") {
            "text" => {
                if let Some(t) = b.get("text").and_then(Value::as_str) {
                    out.push(msg(role, t, json!({})));
                }
            }
            "tool_use" => out.push(tool_call(
                role,
                b.get("id").and_then(Value::as_str).unwrap_or(""),
                b.get("name").and_then(Value::as_str).unwrap_or(""),
                b.get("input").cloned().unwrap_or(json!({})),
            )),
            "tool_result" => out.push(tool_result(
                b.get("tool_use_id").and_then(Value::as_str).unwrap_or(""),
                b.get("content").unwrap_or(&Value::Null).clone(),
            )),
            "image" => out.push(msg(role, "[image]", json!({"kind": "image"}))),
            _ => {}
        }
    }
    out
}

fn parse_gemini_request(body: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(parts) = body.pointer("/systemInstruction/parts") {
        out.extend(parse_gemini_parts(parts, "system"));
    }
    if let Some(contents) = body.get("contents").and_then(Value::as_array) {
        for c in contents {
            let role = role_of(c, "user");
            if let Some(parts) = c.get("parts") {
                out.extend(parse_gemini_parts(parts, &role));
            }
        }
    }
    out
}

fn parse_gemini_parts(parts: &Value, role: &str) -> Vec<Value> {
    let Some(parts) = parts.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for p in parts {
        if let Some(t) = p.get("text").and_then(Value::as_str) {
            out.push(msg(role, t, json!({})));
        } else if let Some(fc) = p.get("functionCall") {
            out.push(tool_call(
                "assistant",
                fc.get("id").and_then(Value::as_str).unwrap_or(""),
                fc.get("name").and_then(Value::as_str).unwrap_or(""),
                fc.get("args").cloned().unwrap_or(json!({})),
            ));
        } else if let Some(fr) = p.get("functionResponse") {
            out.push(tool_result(
                fr.get("id").and_then(Value::as_str).unwrap_or(""),
                fr.get("response").unwrap_or(&Value::Null).clone(),
            ));
        }
    }
    out
}

fn parse_interactions_request(body: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(system) = body.get("system_instruction") {
        if let Some(text) = text_content(system) {
            out.push(msg("system", text, json!({})));
        }
    }
    match body.get("input") {
        Some(Value::String(s)) => out.push(msg("user", s.clone(), json!({}))),
        Some(Value::Array(steps)) => out.extend(parse_interactions_steps(steps)),
        Some(v @ Value::Object(_)) => out.extend(parse_interactions_steps(std::slice::from_ref(v))),
        _ => {}
    }
    out
}

fn parse_interactions_content(content: &Value, role: &str, out: &mut Vec<Value>) {
    if let Some(blocks) = content.as_array() {
        for block in blocks {
            let ty = block.get("type").and_then(Value::as_str).unwrap_or("");
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                out.push(msg(role, text, json!({})));
            } else if ty.contains("image") {
                out.push(msg(role, "[image]", json!({"kind": "image"})));
            }
        }
    } else if let Some(text) = content.as_str() {
        out.push(msg(role, text, json!({})));
    }
}

/// Parse Gemini Interactions `step` objects. Thought steps are deliberately
/// omitted so hidden reasoning isn't replayed into the trace.
fn parse_interactions_steps(steps: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for step in steps {
        match step.get("type").and_then(Value::as_str) {
            Some("user_input") => {
                if let Some(content) = step.get("content") {
                    parse_interactions_content(content, "user", &mut out);
                }
            }
            Some("system_input") => {
                if let Some(content) = step.get("content") {
                    parse_interactions_content(content, "system", &mut out);
                }
            }
            Some("model_output") => {
                if let Some(content) = step.get("content") {
                    parse_interactions_content(content, "assistant", &mut out);
                }
            }
            Some("function_call") => {
                out.push(tool_call(
                    "assistant",
                    step.get("id").and_then(Value::as_str).unwrap_or(""),
                    step.get("name").and_then(Value::as_str).unwrap_or(""),
                    arguments(step.get("arguments").unwrap_or(&json!({}))),
                ));
            }
            Some("function_result") => {
                out.push(tool_result(
                    step.get("call_id").and_then(Value::as_str).unwrap_or(""),
                    step.get("result").unwrap_or(&Value::Null).clone(),
                ));
            }
            Some("thought") => {}
            _ => {}
        }
    }
    out
}

fn parse_bedrock_request(body: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(system) = body.get("system") {
        if let Some(t) = text_content(system) {
            out.push(msg("system", t, json!({})));
        }
    }
    if let Some(msgs) = body.get("messages").and_then(Value::as_array) {
        for m in msgs {
            let role = role_of(m, "user");
            if let Some(c) = m.get("content") {
                out.extend(parse_bedrock_content(c, &role));
            }
        }
    }
    out
}

fn parse_bedrock_content(content: &Value, role: &str) -> Vec<Value> {
    let Some(blocks) = content.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for b in blocks {
        if let Some(t) = b.get("text").and_then(Value::as_str) {
            out.push(msg(role, t, json!({})));
        } else if let Some(tu) = b.get("toolUse") {
            out.push(tool_call(
                "assistant",
                tu.get("toolUseId").and_then(Value::as_str).unwrap_or(""),
                tu.get("name").and_then(Value::as_str).unwrap_or(""),
                tu.get("input").cloned().unwrap_or(json!({})),
            ));
        } else if let Some(tr) = b.get("toolResult") {
            out.push(tool_result(
                tr.get("toolUseId").and_then(Value::as_str).unwrap_or(""),
                tr.get("content").unwrap_or(&Value::Null).clone(),
            ));
        }
    }
    out
}

fn parse_stream(endpoint: &str, raw: &[u8]) -> Vec<Value> {
    let text = String::from_utf8_lossy(raw);
    let mut out = Vec::new();
    match endpoint {
        "responses" => {
            let mut final_output = None;
            let mut deltas = String::new();
            for line in text.lines() {
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim_start();
                let Ok(v) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                match v.get("type").and_then(Value::as_str) {
                    Some("response.output_text.delta") => {
                        if let Some(d) = v.get("delta").and_then(Value::as_str) {
                            deltas.push_str(d);
                        }
                    }
                    Some("response.completed" | "response.incomplete") => {
                        final_output = v.pointer("/response/output").cloned();
                    }
                    _ => {}
                }
            }
            if let Some(output) = final_output {
                out.extend(parse_responses_items(&output, "assistant"));
            } else if !deltas.is_empty() {
                out.push(msg("assistant", deltas, json!({})));
            }
        }
        "chat_completions" => {
            let mut text_out = String::new();
            let mut calls: Vec<(usize, Value)> = Vec::new();
            for line in text.lines() {
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                if data.trim() == "[DONE]" {
                    break;
                }
                let Ok(v) = serde_json::from_str::<Value>(data.trim_start()) else {
                    continue;
                };
                if let Some(delta) = v.pointer("/choices/0/delta") {
                    if let Some(t) = delta.get("content").and_then(Value::as_str) {
                        text_out.push_str(t);
                    }
                    if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                        for tc in tcs {
                            let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                            let f = tc.get("function").unwrap_or(tc);
                            let existing = calls.iter_mut().find(|(i, _)| *i == idx);
                            if let Some((_, entry)) = existing {
                                if let Some(t) = f.get("arguments").and_then(Value::as_str) {
                                    entry["args_text"] = json!(format!(
                                        "{}{}",
                                        entry["args_text"].as_str().unwrap_or(""),
                                        t
                                    ));
                                }
                                if let Some(n) = f.get("name").and_then(Value::as_str) {
                                    entry["name"] = json!(n);
                                }
                            } else {
                                calls.push((idx, json!({"id": tc.get("id").and_then(Value::as_str).unwrap_or(""), "name": f.get("name").and_then(Value::as_str).unwrap_or(""), "args_text": f.get("arguments").and_then(Value::as_str).unwrap_or("")})));
                            }
                        }
                    }
                }
            }
            if !text_out.is_empty() {
                out.push(msg("assistant", text_out, json!({})));
            }
            calls.sort_by_key(|(i, _)| *i);
            for (_, c) in calls {
                out.push(tool_call(
                    "assistant",
                    c["id"].as_str().unwrap_or(""),
                    c["name"].as_str().unwrap_or(""),
                    arguments(&json!(c["args_text"].as_str().unwrap_or(""))),
                ));
            }
        }
        "messages" => {
            let mut text_out = String::new();
            let mut blocks: Vec<Value> = Vec::new();
            for line in text.lines() {
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let Ok(v) = serde_json::from_str::<Value>(data.trim_start()) else {
                    continue;
                };
                match v.get("type").and_then(Value::as_str) {
                    Some("content_block_start") => {
                        if let Some(c) = v.get("content_block") {
                            if c.get("type").and_then(Value::as_str) == Some("tool_use") {
                                blocks.push(tool_call(
                                    "assistant",
                                    c.get("id").and_then(Value::as_str).unwrap_or(""),
                                    c.get("name").and_then(Value::as_str).unwrap_or(""),
                                    json!({}),
                                ));
                                if let Some(last) = blocks.last_mut() {
                                    last["_args"] = json!("");
                                }
                            }
                        }
                    }
                    Some("content_block_delta") => {
                        if let Some(d) = v.get("delta") {
                            if let Some(t) = d.get("text").and_then(Value::as_str) {
                                text_out.push_str(t);
                            }
                            if let Some(t) = d.get("partial_json").and_then(Value::as_str) {
                                if let Some(last) = blocks.last_mut() {
                                    let prev = last["_args"].as_str().unwrap_or("");
                                    last["_args"] = json!(format!("{prev}{t}"));
                                }
                            }
                        }
                    }
                    Some("content_block_stop") => {}
                    _ => {}
                }
            }
            if !text_out.is_empty() {
                out.push(msg("assistant", text_out, json!({})));
            }
            for mut b in blocks {
                let args = b
                    .get("_args")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                b.as_object_mut().map(|o| o.remove("_args"));
                b["input"] = arguments(&json!(args));
                out.push(b);
            }
        }
        "gemini_interactions" => {
            let mut steps: std::collections::BTreeMap<usize, Value> =
                std::collections::BTreeMap::new();
            let mut final_steps: Option<Vec<Value>> = None;
            for line in text.lines() {
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let Ok(v) = serde_json::from_str::<Value>(data.trim_start()) else {
                    continue;
                };
                let event = v.get("event_type").and_then(Value::as_str).unwrap_or("");
                match event {
                    "step.start" => {
                        if let (Some(index), Some(step)) = (
                            v.get("index").and_then(Value::as_u64),
                            v.get("step").and_then(Value::as_object),
                        ) {
                            let entry = steps.entry(index as usize).or_insert_with(|| json!({}));
                            if let Some(obj) = entry.as_object_mut() {
                                for (k, val) in step {
                                    obj.insert(k.clone(), val.clone());
                                }
                            }
                        }
                    }
                    "step.delta" => {
                        if let (Some(index), Some(delta)) =
                            (v.get("index").and_then(Value::as_u64), v.get("delta"))
                        {
                            let entry = steps.entry(index as usize).or_insert_with(|| json!({}));
                            match delta.get("type").and_then(Value::as_str) {
                                Some("text") => {
                                    let piece =
                                        delta.get("text").and_then(Value::as_str).unwrap_or("");
                                    let obj = entry.as_object_mut().expect("step object");
                                    obj.entry("type").or_insert_with(|| json!("model_output"));
                                    let content = obj.entry("content").or_insert_with(|| json!([]));
                                    let blocks = content.as_array_mut().expect("content array");
                                    if let Some(first) = blocks.first_mut() {
                                        let prior = first
                                            .get("text")
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_string();
                                        first["text"] = json!(format!("{prior}{piece}"));
                                    } else {
                                        blocks.push(json!({"type": "text", "text": piece}));
                                    }
                                }
                                Some("arguments_delta") => {
                                    let piece = delta
                                        .get("arguments")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    let obj = entry.as_object_mut().expect("step object");
                                    obj.entry("type").or_insert_with(|| json!("function_call"));
                                    let prior = obj
                                        .get("_args")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_string();
                                    obj.insert("_args".into(), json!(format!("{prior}{piece}")));
                                }
                                _ => {}
                            }
                        }
                    }
                    "interaction.completed" => {
                        if let Some(list) =
                            v.pointer("/interaction/steps").and_then(Value::as_array)
                        {
                            final_steps = Some(list.clone());
                        }
                    }
                    _ => {}
                }
            }
            let parsed: Vec<Value> = if let Some(final_steps) = final_steps {
                parse_interactions_steps(&final_steps)
            } else {
                let mut accumulated = Vec::new();
                for (_, mut step) in steps {
                    if let Some(obj) = step.as_object_mut() {
                        if let Some(args) = obj.remove("_args") {
                            let parsed_args = arguments(&args);
                            obj.insert("arguments".into(), parsed_args);
                        }
                    }
                    accumulated.push(step);
                }
                parse_interactions_steps(&accumulated)
            };
            for m in parsed {
                if m.get("role").and_then(Value::as_str) == Some("assistant") {
                    out.push(m);
                }
            }
        }
        _ => {
            if !text.trim().is_empty() {
                out.push(msg(
                    "assistant",
                    format!("[streamed {} response stored]", endpoint),
                    json!({}),
                ));
            }
        }
    }
    out
}

fn render_messages(out: &mut String, prefix: &str, messages: &[Value]) {
    for m in messages {
        let role = m.get("role").and_then(Value::as_str).unwrap_or("?");
        let new = m.get("new").and_then(Value::as_bool).unwrap_or(true);
        let marker = if new { "*" } else { " " };
        match m.get("kind").and_then(Value::as_str).unwrap_or("text") {
            "tool_call" => {
                let name = m.get("name").and_then(Value::as_str).unwrap_or("?");
                let input = m.get("input").cloned().unwrap_or(Value::Null);
                out.push_str(&format!("{prefix}{marker} [tool call] {name} {}\n", input));
            }
            "tool_result" => {
                let id = m.get("call_id").and_then(Value::as_str).unwrap_or("");
                let text = m.get("text").and_then(Value::as_str).unwrap_or("");
                out.push_str(&format!(
                    "{prefix}{marker} [tool result {id}] {}\n",
                    truncate(text, 500)
                ));
            }
            _ => {
                let text = m.get("text").and_then(Value::as_str).unwrap_or("");
                out.push_str(&format!(
                    "{prefix}{marker} [{role}] {}\n",
                    truncate(text, 800)
                ));
            }
        }
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}...", s.chars().take(n).collect::<String>())
    }
}

/// Plain-text rendering of a conversation trace.
pub fn render(v: &Value) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Conversation trace for run {}\n{} model calls, {} messages, {} calls with stored payloads\n",
        v["run_id"].as_str().unwrap_or("?"),
        v["calls"].as_u64().unwrap_or(0),
        v["messages"].as_u64().unwrap_or(0),
        v["stored_calls"].as_u64().unwrap_or(0),
    ));
    if let Some(note) = v["payload_note"].as_str() {
        out.push_str(&format!("\n{note}\n"));
    }
    let calls = v["timeline"].as_array().cloned().unwrap_or_default();
    for (i, call) in calls.iter().enumerate() {
        out.push_str(&format!(
            "\n--- Turn {} · {} · {} · {}\n",
            i + 1,
            call["endpoint"].as_str().unwrap_or("?"),
            call["model"].as_str().unwrap_or("(no model)"),
            call["verdict"].as_str().unwrap_or("?"),
        ));
        if let Some(note) = call["note"].as_str() {
            out.push_str(&format!("  gateway: {note}\n"));
        }
        let messages = call["messages"].as_array().cloned().unwrap_or_default();
        if messages.is_empty() {
            out.push_str("  (no stored request payload)\n");
        } else {
            let new_count = messages
                .iter()
                .filter(|m| m["new"].as_bool() == Some(true))
                .count();
            out.push_str(&format!(
                "  Context ({} messages, {} new):\n",
                messages.len(),
                new_count
            ));
            render_messages(&mut out, "  ", &messages);
        }
        if let Some(findings) = call["findings"].as_array() {
            for f in findings {
                out.push_str(&format!(
                    "  gateway check: {} {} — {}\n",
                    f["tool"].as_str().unwrap_or("?"),
                    if f["blocked"].as_bool().unwrap_or(false) {
                        "BLOCKED"
                    } else {
                        "allowed"
                    },
                    f["message"].as_str().unwrap_or("")
                ));
            }
        }
        if !call["approval"].is_null() {
            out.push_str(&format!("  approval: {}\n", call["approval"]));
        }
        let responses = call["response_messages"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if !responses.is_empty() {
            out.push_str("  Response:\n");
            render_messages(&mut out, "  ", &responses);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_responses_and_anthropic_conversations() {
        let body = json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
                {"type": "function_call", "call_id": "c1", "name": "search", "arguments": "{\"q\":\"x\"}"},
                {"type": "function_call_output", "call_id": "c1", "output": "result"}
            ]
        });
        let msgs = parse_request("responses", &body);
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["kind"], "tool_call");
        assert_eq!(msgs[1]["name"], "search");
        assert_eq!(msgs[2]["kind"], "tool_result");

        let body = json!({"system": "be careful", "messages": [
            {"role": "user", "content": "hello"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "pay", "input": {"amount": 5}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}
        ]});
        let msgs = parse_request("messages", &body);
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[2]["kind"], "tool_call");
        assert_eq!(msgs[3]["kind"], "tool_result");
    }

    #[test]
    fn parses_gemini_interactions_requests_and_responses() {
        let body = json!({
            "system_instruction": "be careful",
            "input": [
                {"type": "user_input", "content": [{"type": "text", "text": "hi"}]},
                {"type": "function_call", "id": "c1", "name": "search_documents", "arguments": {"q": "x"}},
                {"type": "function_result", "call_id": "c1", "name": "search_documents", "result": [{"type": "text", "text": "docs"}]},
                {"type": "thought", "signature": "sig", "summary": [{"type": "text", "text": "hidden reasoning"}]},
                {"type": "model_output", "content": [{"type": "text", "text": "done"}]}
            ]
        });
        let msgs = parse_request("gemini_interactions", &body);
        assert_eq!(msgs.len(), 5, "{msgs:?}");
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[1]["text"], "hi");
        assert_eq!(msgs[2]["kind"], "tool_call");
        assert_eq!(msgs[2]["name"], "search_documents");
        assert_eq!(msgs[3]["kind"], "tool_result");
        assert_eq!(msgs[3]["text"], "docs");
        assert_eq!(msgs[4]["text"], "done");
        assert!(!msgs
            .iter()
            .any(|m| m.to_string().contains("hidden reasoning")));

        let raw = b"data: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"function_call\",\"id\":\"c1\",\"name\":\"search_documents\"}}\n\ndata: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"arguments_delta\",\"arguments\":\"{\\\"q\\\":\\\"x\\\"}\"}}\n\ndata: {\"event_type\":\"step.stop\",\"index\":0}\n\n";
        let msgs = parse_response("gemini_interactions", true, raw);
        assert_eq!(msgs.len(), 1, "{msgs:?}");
        assert_eq!(msgs[0]["kind"], "tool_call");
        assert_eq!(msgs[0]["input"]["q"], "x");
    }

    #[test]
    fn parses_sse_responses_and_messages() {
        let raw = b"event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello\"}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello\"}]}]}}\n\n";
        let msgs = parse_response("responses", true, raw);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["text"], "Hello");

        let raw = b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n";
        let msgs = parse_response("messages", true, raw);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["text"], "Hi");
    }
}
