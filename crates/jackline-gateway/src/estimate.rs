//! What a request might cost before it runs, and what it did cost after.

use jackline_core::pricing::Usage;
use serde_json::Value;

/// The provider APIs the gateway meters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    /// OpenAI Responses API (`/v1/responses`).
    Responses,
    /// OpenAI embeddings (`/v1/embeddings`).
    Embeddings,
    /// Anything else under `/v1`: forwarded and journaled, not priced.
    Other,
}

impl Endpoint {
    pub fn from_path(path: &str) -> Self {
        match path {
            "/v1/responses" => Endpoint::Responses,
            "/v1/embeddings" => Endpoint::Embeddings,
            _ => Endpoint::Other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Endpoint::Responses => "responses",
            Endpoint::Embeddings => "embeddings",
            Endpoint::Other => "other",
        }
    }
}

/// A bound on the input tokens of a request, without a tokenizer.
///
/// The providers' tokenizers are byte-level: every token covers at least one
/// byte of text. So the bytes of every string and key in the request, plus a
/// few tokens per object and array for the message framing, bound the input
/// tokens. It overestimates (most tokens cover about four bytes), which makes
/// the reservation safe but conservative. Images sent as base64 are
/// overestimated the most. A real tokenizer can replace this later.
pub fn input_token_bound(body: &Value) -> u64 {
    fn walk(v: &Value) -> u64 {
        match v {
            Value::String(s) => s.len() as u64,
            Value::Array(a) => 4 + a.iter().map(walk).sum::<u64>(),
            Value::Object(o) => {
                4 + o
                    .iter()
                    .filter(|(k, _)| !NOT_SENT_TO_MODEL.contains(&k.as_str()))
                    .map(|(k, v)| k.len() as u64 + walk(v))
                    .sum::<u64>()
            }
            Value::Number(_) => 4,
            Value::Bool(_) | Value::Null => 1,
        }
    }
    16 + walk(body)
}

/// Request fields that steer the API and aren't tokenized as input.
const NOT_SENT_TO_MODEL: &[&str] = &[
    "model",
    "stream",
    "store",
    "metadata",
    "user",
    "max_output_tokens",
    "temperature",
    "top_p",
    "parallel_tool_calls",
    "service_tier",
    "truncation",
    "include",
    "previous_response_id",
    "prompt_cache_key",
    "safety_identifier",
    "encoding_format",
    "dimensions",
];

/// Token usage from a Responses API `usage` object or an embeddings `usage`.
/// OpenAI counts cached tokens inside `input_tokens`; the kernel's `Usage`
/// keeps them apart, so they're moved to `cache_read_tokens`.
pub fn usage_from(endpoint: Endpoint, usage: &Value) -> Option<Usage> {
    let n = |v: &Value| v.as_u64();
    match endpoint {
        Endpoint::Responses => {
            let input = n(usage.get("input_tokens")?)?;
            let cached = usage
                .pointer("/input_tokens_details/cached_tokens")
                .and_then(n)
                .unwrap_or(0)
                .min(input);
            Some(Usage {
                input_tokens: input - cached,
                output_tokens: n(usage.get("output_tokens")?)?,
                cache_write_tokens: 0,
                cache_read_tokens: cached,
            })
        }
        Endpoint::Embeddings => Some(Usage {
            input_tokens: n(usage.get("prompt_tokens")?)?,
            ..Usage::default()
        }),
        Endpoint::Other => None,
    }
}

/// Watches a Responses API event stream as it passes through and keeps the
/// final usage. Server-sent events are split on blank lines; only `data:`
/// lines are read. Chunks are never held back: this only reads them.
#[derive(Debug, Default)]
pub struct StreamWatcher {
    buf: Vec<u8>,
    pub usage: Option<Value>,
    /// `completed`, `incomplete` or `failed`, from the final event.
    pub final_status: Option<String>,
    pub events: u64,
}

const MAX_EVENT_BYTES: usize = 8 * 1024 * 1024;

impl StreamWatcher {
    pub fn feed(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
        while let Some(end) = find_event_end(&self.buf) {
            let event: Vec<u8> = self.buf.drain(..end.1).collect();
            self.event(&event[..end.0]);
        }
        if self.buf.len() > MAX_EVENT_BYTES {
            // An event this large isn't one we need; stop buffering it.
            self.buf.clear();
        }
    }

    fn event(&mut self, raw: &[u8]) {
        self.events += 1;
        let text = String::from_utf8_lossy(raw);
        let data: String = text
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .map(|d| d.strip_prefix(' ').unwrap_or(d))
            .collect::<Vec<_>>()
            .join("\n");
        if data.is_empty() || data == "[DONE]" {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(&data) else {
            return;
        };
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        if let Some(status) = ty.strip_prefix("response.") {
            if matches!(status, "completed" | "incomplete" | "failed") {
                self.final_status = Some(status.to_string());
                if let Some(u) = v.pointer("/response/usage").filter(|u| !u.is_null()) {
                    self.usage = Some(u.clone());
                }
            }
        }
    }
}

/// The end of the first complete event in `buf`: (end of its text, end
/// including the blank line).
fn find_event_end(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, i + 2));
        }
        if i + 3 < buf.len() && &buf[i..i + 4] == b"\r\n\r\n" {
            return Some((i, i + 4));
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_bound_covers_the_text() {
        let body =
            json!({"model": "gpt-5.5", "input": [{"role": "user", "content": "hello there"}]});
        let bound = input_token_bound(&body);
        assert!(bound >= "hello there".len() as u64);
        assert!(bound < 100);
    }

    #[test]
    fn usage_moves_cached_tokens() {
        let u = json!({"input_tokens": 100, "input_tokens_details": {"cached_tokens": 60}, "output_tokens": 7});
        let usage = usage_from(Endpoint::Responses, &u).unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.cache_read_tokens,
                usage.output_tokens
            ),
            (40, 60, 7)
        );
    }

    #[test]
    fn the_watcher_finds_usage_across_chunk_boundaries() {
        let stream = concat!(
            "event: response.created\ndata: {\"type\":\"response.created\"}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":5,\"output_tokens\":2}}}\n\n"
        );
        for split in [1, 7, 50, stream.len()] {
            let mut w = StreamWatcher::default();
            for c in stream.as_bytes().chunks(split) {
                w.feed(c);
            }
            assert_eq!(w.events, 3);
            assert_eq!(w.final_status.as_deref(), Some("completed"));
            assert_eq!(w.usage.as_ref().unwrap()["output_tokens"], 2);
        }
    }
}
