//! Refusals as ordinary model responses (`[refusals] budget = "message"`).
//!
//! A budget refusal is normally an HTTP 402: the harness sees an error, and
//! most agent loops just stop with it. As a message, the refused call gets a
//! normal response in the provider's format, a short assistant text that says
//! which limit was reached, with no tool calls, so the loop ends cleanly and
//! the note stays in the transcript. Only budgets: a rate limit is still a
//! 429, since waiting fixes it. The `X-Jackline-Verdict` header still says
//! `refused_budget`, and the journal records the refusal as before.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};

use crate::budget::Exceeded;
use crate::estimate::Endpoint;

/// The note for a budget that's been reached.
pub fn budget_text(e: &Exceeded) -> String {
    let limit = match e.limit {
        "usd" => format!("the {} spending limit", dollars(e.limit_value)),
        "usd_per_day" => format!("the {} daily spending limit", dollars(e.limit_value)),
        "steps" => format!("the {}-call limit", e.limit_value),
        "seconds" => format!("the {}-second time limit", e.limit_value),
        other => format!("its {other} limit"),
    };
    format!(
        "[Jackline: this task reached {limit} for {}, so the model wasn't called. Raise the limit or start a new task to continue.]",
        e.scope
    )
}

/// Micro-dollars as `$5.00`, or with the digits that matter under a cent.
fn dollars(micros: u64) -> String {
    if micros >= 10_000 {
        format!("${:.2}", micros as f64 / 1e6)
    } else {
        let s = format!("{:.6}", micros as f64 / 1e6);
        format!("${}", s.trim_end_matches('0'))
    }
}

/// A complete, successful response carrying `text`, in `endpoint`'s format.
pub fn as_message(endpoint: Endpoint, model: &str, text: &str, stream: bool, id: &str) -> Response {
    let created = crate::server::now_ms() / 1000;
    if endpoint == Endpoint::Bedrock {
        if !stream {
            let body = json!({
                "output": {"message": {"role": "assistant", "content": [{"text": text}]}},
                "stopReason": "end_turn",
                "usage": {"inputTokens": 0, "outputTokens": 0, "totalTokens": 0},
            });
            return (
                StatusCode::OK,
                [("content-type", "application/json")],
                body.to_string(),
            )
                .into_response();
        }
        let frames = [
            crate::eventstream::encode("messageStart", &json!({"role": "assistant"})),
            crate::eventstream::encode(
                "contentBlockDelta",
                &json!({"contentBlockIndex": 0, "delta": {"text": text}}),
            ),
            crate::eventstream::encode("contentBlockStop", &json!({"contentBlockIndex": 0})),
            crate::eventstream::encode("messageStop", &json!({"stopReason": "end_turn"})),
            crate::eventstream::encode(
                "metadata",
                &json!({"usage": {"inputTokens": 0, "outputTokens": 0, "totalTokens": 0}}),
            ),
        ]
        .concat();
        return (
            StatusCode::OK,
            [("content-type", "application/vnd.amazon.eventstream")],
            frames,
        )
            .into_response();
    }
    if endpoint == Endpoint::GeminiInteractions {
        let body = json!({
            "id": format!("v1_jl_{id}"),
            "status": "completed",
            "model": model,
            "steps": [{"type": "model_output", "content": [{"type": "text", "text": text}]}],
            "usage": {"total_input_tokens": 0, "total_output_tokens": 0, "total_tokens": 0},
        });
        if !stream {
            return (
                StatusCode::OK,
                [("content-type", "application/json")],
                body.to_string(),
            )
                .into_response();
        }
        let interaction_id = body["id"].clone();
        let events = [
            json!({"event_type": "interaction.created", "interaction": {
                "id": interaction_id, "model": model, "status": "in_progress"}}),
            json!({"event_type": "step.start", "index": 0, "step": {"type": "model_output"}}),
            json!({"event_type": "step.delta", "index": 0, "delta": {"type": "text", "text": text}}),
            json!({"event_type": "step.stop", "index": 0}),
            json!({"event_type": "interaction.completed", "interaction": body}),
        ];
        let mut out = String::new();
        for event in events {
            out.push_str(&format!("data: {event}\n\n"));
        }
        return (StatusCode::OK, [("content-type", "text/event-stream")], out).into_response();
    }
    if endpoint == Endpoint::Gemini {
        let body = json!({
            "candidates": [{
                "content": {"role": "model", "parts": [{"text": text}]},
                "finishReason": "STOP", "index": 0,
            }],
            "usageMetadata": {"promptTokenCount": 0, "candidatesTokenCount": 0, "totalTokenCount": 0},
            "modelVersion": model, "responseId": id,
        });
        // A stream (`alt=sse`) is one chunk holding the whole response.
        return if stream {
            (
                StatusCode::OK,
                [("content-type", "text/event-stream")],
                format!("data: {body}\n\n"),
            )
                .into_response()
        } else {
            (
                StatusCode::OK,
                [("content-type", "application/json")],
                body.to_string(),
            )
                .into_response()
        };
    }
    if !stream {
        let body = match endpoint {
            Endpoint::Messages => json!({
                "id": format!("msg_{id}"), "type": "message", "role": "assistant", "model": model,
                "content": [{"type": "text", "text": text}],
                "stop_reason": "end_turn", "stop_sequence": null,
                "usage": {"input_tokens": 0, "output_tokens": 0},
            }),
            Endpoint::ChatCompletions => json!({
                "id": format!("chatcmpl-{id}"), "object": "chat.completion", "created": created, "model": model,
                "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop", "logprobs": null}],
                "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
            }),
            _ => responses_body(model, text, id, created),
        };
        return (
            StatusCode::OK,
            [("content-type", "application/json")],
            body.to_string(),
        )
            .into_response();
    }
    let events: Vec<(Option<&str>, Value)> = match endpoint {
        Endpoint::Messages => vec![
            (
                Some("message_start"),
                json!({"type": "message_start", "message": {
                "id": format!("msg_{id}"), "type": "message", "role": "assistant", "model": model,
                "content": [], "stop_reason": null, "stop_sequence": null,
                "usage": {"input_tokens": 0, "output_tokens": 0}}}),
            ),
            (
                Some("content_block_start"),
                json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            ),
            (
                Some("content_block_delta"),
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}),
            ),
            (
                Some("content_block_stop"),
                json!({"type": "content_block_stop", "index": 0}),
            ),
            (
                Some("message_delta"),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 0}}),
            ),
            (Some("message_stop"), json!({"type": "message_stop"})),
        ],
        Endpoint::ChatCompletions => {
            let chunk = |delta: Value, finish: Value| {
                json!({
                    "id": format!("chatcmpl-{id}"), "object": "chat.completion.chunk", "created": created, "model": model,
                    "choices": [{"index": 0, "delta": delta, "finish_reason": finish, "logprobs": null}],
                })
            };
            vec![
                (
                    None,
                    chunk(json!({"role": "assistant", "content": ""}), Value::Null),
                ),
                (None, chunk(json!({"content": text}), Value::Null)),
                (None, chunk(json!({}), json!("stop"))),
            ]
        }
        _ => {
            let done = responses_body(model, text, id, created);
            let mut started = done.clone();
            started["status"] = json!("in_progress");
            started["output"] = json!([]);
            let item = done["output"][0].clone();
            let mut item_started = item.clone();
            item_started["status"] = json!("in_progress");
            item_started["content"] = json!([]);
            vec![
                (
                    Some("response.created"),
                    json!({"type": "response.created", "sequence_number": 0, "response": started}),
                ),
                (
                    Some("response.output_item.added"),
                    json!({"type": "response.output_item.added", "sequence_number": 1, "output_index": 0, "item": item_started}),
                ),
                (
                    Some("response.content_part.added"),
                    json!({"type": "response.content_part.added", "sequence_number": 2, "item_id": item["id"], "output_index": 0, "content_index": 0, "part": {"type": "output_text", "text": "", "annotations": []}}),
                ),
                (
                    Some("response.output_text.delta"),
                    json!({"type": "response.output_text.delta", "sequence_number": 3, "item_id": item["id"], "output_index": 0, "content_index": 0, "delta": text}),
                ),
                (
                    Some("response.output_text.done"),
                    json!({"type": "response.output_text.done", "sequence_number": 4, "item_id": item["id"], "output_index": 0, "content_index": 0, "text": text}),
                ),
                (
                    Some("response.content_part.done"),
                    json!({"type": "response.content_part.done", "sequence_number": 5, "item_id": item["id"], "output_index": 0, "content_index": 0, "part": item["content"][0]}),
                ),
                (
                    Some("response.output_item.done"),
                    json!({"type": "response.output_item.done", "sequence_number": 6, "output_index": 0, "item": item}),
                ),
                (
                    Some("response.completed"),
                    json!({"type": "response.completed", "sequence_number": 7, "response": done}),
                ),
            ]
        }
    };
    let mut out = String::new();
    for (event, data) in events {
        if let Some(e) = event {
            out.push_str(&format!("event: {e}\n"));
        }
        out.push_str(&format!("data: {data}\n\n"));
    }
    if endpoint == Endpoint::ChatCompletions {
        out.push_str("data: [DONE]\n\n");
    }
    (StatusCode::OK, [("content-type", "text/event-stream")], out).into_response()
}

fn responses_body(model: &str, text: &str, id: &str, created: u64) -> Value {
    json!({
        "id": format!("resp_{id}"), "object": "response", "created_at": created, "status": "completed",
        "model": model, "error": null, "incomplete_details": null,
        "output": [{
            "type": "message", "id": format!("msg_{id}"), "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": text, "annotations": []}],
        }],
        "usage": {"input_tokens": 0, "output_tokens": 0, "total_tokens": 0,
                  "input_tokens_details": {"cached_tokens": 0}, "output_tokens_details": {"reasoning_tokens": 0}},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exceeded(limit: &'static str, value: u64) -> Exceeded {
        Exceeded {
            scope: "agents/task:1".into(),
            rule: "agents/task:*".into(),
            limit,
            limit_value: value,
            would_be: value + 1,
        }
    }

    #[test]
    fn the_note_names_the_limit_in_plain_words() {
        assert!(budget_text(&exceeded("usd", 5_000_000))
            .contains("the $5.00 spending limit for agents/task:1"));
        assert!(budget_text(&exceeded("steps", 200)).contains("the 200-call limit"));
        assert!(budget_text(&exceeded("seconds", 600)).contains("the 600-second time limit"));
        assert!(!budget_text(&exceeded("usd", 1)).contains("retry"));
        assert!(budget_text(&exceeded("usd", 1)).contains("the $0.000001 spending limit"));
    }
}
