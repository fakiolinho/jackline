//! What a request might cost before it runs, and what it did cost after.

use jackline_core::pricing::Usage;
use serde_json::Value;

/// The provider APIs the gateway meters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    /// OpenAI Responses API (`/v1/responses`).
    Responses,
    /// OpenAI Chat Completions (`/v1/chat/completions`).
    ChatCompletions,
    /// OpenAI embeddings (`/v1/embeddings`).
    Embeddings,
    /// Anthropic Messages API (`/v1/messages`).
    Messages,
    /// Google's Gemini API (`/v1beta/models/{model}:generateContent` and
    /// `:streamGenerateContent`).
    Gemini,
    /// Google's Gemini Interactions API (`POST /v1beta/interactions`), used
    /// by the Laravel AI SDK's Gemini driver.
    GeminiInteractions,
    /// Amazon Bedrock's Converse API (`/model/{modelId}/converse` and
    /// `/converse-stream`). InvokeModel and InvokeModelWithResponseStream
    /// are recorded as `BedrockInvoke`.
    Bedrock,
    /// Anything else under `/v1`: forwarded and journaled, not priced.
    Other,
}

impl Endpoint {
    pub fn from_path(path: &str) -> Self {
        match path {
            "/v1/responses" => Endpoint::Responses,
            "/v1/chat/completions" => Endpoint::ChatCompletions,
            "/v1/embeddings" => Endpoint::Embeddings,
            "/v1/messages" => Endpoint::Messages,
            p if gemini_call(p).is_some() => Endpoint::Gemini,
            "/v1beta/interactions" | "/v1/interactions" => Endpoint::GeminiInteractions,
            p if bedrock_call(p).is_some() => Endpoint::Bedrock,
            _ => Endpoint::Other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Endpoint::Responses => "responses",
            Endpoint::ChatCompletions => "chat_completions",
            Endpoint::Embeddings => "embeddings",
            Endpoint::Messages => "messages",
            Endpoint::Gemini => "gemini",
            Endpoint::GeminiInteractions => "gemini_interactions",
            Endpoint::Bedrock => "bedrock",
            Endpoint::Other => "other",
        }
    }
}

/// For a Gemini path, the model and whether it streams:
/// `/v1beta/models/gemini-3-pro:streamGenerateContent` gives
/// `("gemini-3-pro", true)`.
pub fn gemini_call(path: &str) -> Option<(String, bool)> {
    let rest = path
        .strip_prefix("/v1beta/models/")
        .or_else(|| path.strip_prefix("/v1/models/"))?;
    let (model, method) = rest.rsplit_once(':')?;
    if model.is_empty() || model.contains('/') {
        return None;
    }
    match method {
        "generateContent" => Some((model.to_string(), false)),
        "streamGenerateContent" => Some((model.to_string(), true)),
        _ => None,
    }
}

/// A Bedrock Converse path: `/model/{modelId}/converse` or
/// `/model/{modelId}/converse-stream` gives the model and whether it streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockCall {
    pub model: String,
    pub stream: bool,
}

pub fn bedrock_call(path: &str) -> Option<BedrockCall> {
    let rest = path.strip_prefix("/model/")?;
    let (encoded, action) = rest.rsplit_once('/')?;
    if encoded.is_empty() || encoded.contains('/') {
        return None;
    }
    let stream = match action {
        "converse" => false,
        "converse-stream" => true,
        _ => return None,
    };
    Some(BedrockCall {
        model: percent_decode(encoded),
        stream,
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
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
    16 + walk(body, &|s: &str| s.len() as u64)
}

/// Tokens allowed for one image: above what the providers charge for the
/// largest image they accept at full detail.
pub const IMAGE_TOKENS: u64 = 2_500;
/// Tokens allowed for one file (a PDF, say). Files can't be bounded without
/// reading them, so this is a generous allowance, not a bound.
pub const FILE_TOKENS: u64 = 100_000;

/// What an image or file part costs on top of its text, from its `type`.
fn media_allowance(o: &serde_json::Map<String, Value>) -> u64 {
    match o.get("type").and_then(Value::as_str) {
        Some("input_image" | "image_url" | "image") => IMAGE_TOKENS,
        Some("input_file" | "file" | "document") => FILE_TOKENS,
        _ => 0,
    }
}

/// Inline data (base64 images and files) is billed as media, not as text.
fn is_inline_data(s: &str) -> bool {
    s.len() > 256 && (s.starts_with("data:") || !s.contains(' ') && s.len() > 4096)
}

fn walk(v: &Value, count: &dyn Fn(&str) -> u64) -> u64 {
    match v {
        Value::String(s) if is_inline_data(s) => 0,
        Value::String(s) => count(s),
        Value::Array(a) => 4 + a.iter().map(|v| walk(v, count)).sum::<u64>(),
        Value::Object(o) => {
            4 + media_allowance(o)
                + o.iter()
                    .filter(|(k, _)| !NOT_SENT_TO_MODEL.contains(&k.as_str()))
                    .map(|(k, v)| count(k) + walk(v, count))
                    .sum::<u64>()
        }
        Value::Number(_) => 4,
        Value::Bool(_) | Value::Null => 1,
    }
}

/// A tighter bound for OpenAI models, counted with the model's own
/// tokenizer: the tokens of every string and key, a few tokens of framing per
/// object and array, and a margin of 10% plus 32 tokens for how the provider
/// renders messages and tool definitions. `None` when the model's tokenizer
/// isn't known (Anthropic's isn't public).
pub fn input_token_count(model: &str, body: &Value) -> Option<u64> {
    let tokenizer = tiktoken_rs::tokenizer::get_tokenizer(model)?;
    let bpe = tiktoken_rs::bpe_for_tokenizer(tokenizer).ok()?;
    let raw = 16 + walk(body, &|s: &str| bpe.count_ordinary(s) as u64);
    Some(raw + raw / 10 + 32)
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
    "previous_interaction_id",
    "prompt_cache_key",
    "safety_identifier",
    "encoding_format",
    "dimensions",
    "stream_options",
    "max_completion_tokens",
    "max_tokens",
    "n",
    "seed",
    "stop_sequences",
    "top_k",
    "logprobs",
    "top_logprobs",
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
                cache_write_1h_tokens: 0,
                cache_read_tokens: cached,
            })
        }
        Endpoint::ChatCompletions => {
            let input = n(usage.get("prompt_tokens")?)?;
            let cached = usage
                .pointer("/prompt_tokens_details/cached_tokens")
                .and_then(n)
                .unwrap_or(0)
                .min(input);
            Some(Usage {
                input_tokens: input - cached,
                output_tokens: n(usage.get("completion_tokens")?)?,
                cache_write_tokens: 0,
                cache_write_1h_tokens: 0,
                cache_read_tokens: cached,
            })
        }
        Endpoint::Embeddings => Some(Usage {
            input_tokens: n(usage.get("prompt_tokens")?)?,
            ..Usage::default()
        }),
        // Anthropic reports cache writes and reads apart from `input_tokens`,
        // with a 5-minute and 1-hour split when `cache_creation` is present.
        Endpoint::Messages => {
            let total_writes = usage
                .get("cache_creation_input_tokens")
                .and_then(n)
                .unwrap_or(0);
            let ephemeral_1h = usage
                .pointer("/cache_creation/ephemeral_1h_input_tokens")
                .and_then(n);
            let ephemeral_5m = usage
                .pointer("/cache_creation/ephemeral_5m_input_tokens")
                .and_then(n);
            let write_1h = ephemeral_1h.unwrap_or(0).min(total_writes);
            let write_5m = match (ephemeral_5m, ephemeral_1h) {
                (Some(five), _) => five.min(total_writes),
                (None, Some(_)) => total_writes.saturating_sub(write_1h),
                (None, None) => total_writes,
            };
            Some(Usage {
                input_tokens: n(usage.get("input_tokens")?)?,
                output_tokens: n(usage.get("output_tokens")?)?,
                cache_write_tokens: write_5m,
                cache_write_1h_tokens: write_1h,
                cache_read_tokens: usage
                    .get("cache_read_input_tokens")
                    .and_then(n)
                    .unwrap_or(0),
            })
        }
        // Gemini counts cached tokens inside the prompt, and thinking tokens
        // apart from the candidates; both are billed as output.
        Endpoint::Gemini => {
            let prompt = n(usage.get("promptTokenCount")?)?;
            let cached = usage
                .get("cachedContentTokenCount")
                .and_then(n)
                .unwrap_or(0)
                .min(prompt);
            Some(Usage {
                input_tokens: prompt - cached,
                output_tokens: usage.get("candidatesTokenCount").and_then(n).unwrap_or(0)
                    + usage.get("thoughtsTokenCount").and_then(n).unwrap_or(0),
                cache_write_tokens: 0,
                cache_write_1h_tokens: 0,
                cache_read_tokens: cached,
            })
        }
        // Gemini Interactions reports total_* token counts; total_thought_tokens
        // are billed as output (as in generateContent's thinking tokens).
        Endpoint::GeminiInteractions => {
            let input = n(usage.get("total_input_tokens")?)?;
            let cached = usage
                .get("total_cached_tokens")
                .and_then(n)
                .unwrap_or(0)
                .min(input);
            let output = usage.get("total_output_tokens").and_then(n).unwrap_or(0)
                + usage.get("total_thought_tokens").and_then(n).unwrap_or(0);
            Some(Usage {
                input_tokens: input - cached,
                output_tokens: output,
                cache_write_tokens: 0,
                cache_write_1h_tokens: 0,
                cache_read_tokens: cached,
            })
        }
        // Bedrock Converse reports cache reads and writes apart from
        // `inputTokens` (like Anthropic's Messages API).
        Endpoint::Bedrock => {
            let input = n(usage.get("inputTokens")?)?;
            let cached = usage.get("cacheReadInputTokens").and_then(n).unwrap_or(0);
            Some(Usage {
                input_tokens: input,
                output_tokens: n(usage.get("outputTokens")?)?,
                cache_write_tokens: usage.get("cacheWriteInputTokens").and_then(n).unwrap_or(0),
                cache_write_1h_tokens: 0,
                cache_read_tokens: cached,
            })
        }
        Endpoint::Other => None,
    }
}

/// The id, function_call items and an input-token bound for the output of a
/// Responses API response object.
pub fn responses_summary(v: &Value) -> (Option<String>, Vec<(String, String)>, Option<u64>) {
    let id = v
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let output = v.get("output").and_then(Value::as_array);
    let mut calls = Vec::new();
    if let Some(items) = output {
        for item in items {
            if item.get("type").and_then(Value::as_str) == Some("function_call") {
                if let (Some(call_id), Some(name)) = (
                    item.get("call_id").and_then(Value::as_str),
                    item.get("name").and_then(Value::as_str),
                ) {
                    if !call_id.is_empty() {
                        calls.push((call_id.to_string(), name.to_string()));
                    }
                }
            }
        }
    }
    let bound = output.map(|items| input_token_bound(&Value::Array(items.clone())));
    (id, calls, bound)
}

/// Watches an event stream as it passes through and keeps the final usage.
/// Server-sent events are split on blank lines; only `data:` lines are read.
/// Chunks are never held back: this only reads them.
///
/// - Responses API: the usage is on `response.completed` (or `incomplete`,
///   `failed`).
/// - Chat Completions: the last chunk has `usage` when the request set
///   `stream_options.include_usage`; the stream ends with `[DONE]`.
/// - Anthropic Messages: `message_start` has the input usage and each
///   `message_delta` the running output count; the stream ends with
///   `message_stop`.
#[derive(Debug)]
pub struct StreamWatcher {
    endpoint: Endpoint,
    /// Bedrock ConverseStream uses AWS event-stream framing, not SSE.
    bedrock_stream: bool,
    buf: Vec<u8>,
    pub usage: Option<Value>,
    /// `completed`, `incomplete` or `failed`, from the final event.
    pub final_status: Option<String>,
    pub events: u64,
    /// Responses API: the provider's response id, output tool calls and a
    /// bound for its output items (used for `previous_response_id`).
    pub response_id: Option<String>,
    pub response_output_calls: Vec<(String, String)>,
    pub response_output_bound: Option<u64>,
}

const MAX_EVENT_BYTES: usize = 8 * 1024 * 1024;

impl StreamWatcher {
    pub fn new(endpoint: Endpoint) -> Self {
        StreamWatcher {
            endpoint,
            bedrock_stream: false,
            buf: Vec::new(),
            usage: None,
            final_status: None,
            events: 0,
            response_id: None,
            response_output_calls: Vec::new(),
            response_output_bound: None,
        }
    }

    /// A watcher for Bedrock ConverseStream's AWS event-stream frames.
    pub fn bedrock_stream() -> Self {
        let mut w = StreamWatcher::new(Endpoint::Bedrock);
        w.bedrock_stream = true;
        w
    }

    pub fn feed(&mut self, chunk: &[u8]) {
        self.buf.extend_from_slice(chunk);
        if self.bedrock_stream {
            self.feed_bedrock();
            return;
        }
        while let Some(end) = find_event_end(&self.buf) {
            let event: Vec<u8> = self.buf.drain(..end.1).collect();
            self.event(&event[..end.0]);
        }
        if self.buf.len() > MAX_EVENT_BYTES {
            // An event this large isn't one we need; stop buffering it.
            self.buf.clear();
        }
    }

    fn feed_bedrock(&mut self) {
        let frames = match crate::eventstream::parse_frames(&mut self.buf) {
            Ok(f) => f,
            Err(e) => {
                self.final_status = Some("failed".into());
                tracing::warn!(error = %e, "Bedrock event stream framing failed");
                return;
            }
        };
        for frame in frames {
            self.events += 1;
            let Some(v) = frame.json() else { continue };
            match frame.event_type().unwrap_or("") {
                "metadata" => {
                    if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                        self.usage = Some(u.clone());
                    }
                }
                "messageStop" => {
                    if let Some(s) = v.get("stopReason").and_then(Value::as_str) {
                        self.final_status = Some(
                            if s == "max_tokens" || s == "guardrail_intervened" {
                                "incomplete"
                            } else {
                                "completed"
                            }
                            .into(),
                        );
                    }
                }
                "messageStart" if self.final_status.is_none() => {
                    self.events = self.events.max(1);
                }
                _ => {}
            }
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
        if data == "[DONE]" {
            self.final_status = Some("completed".into());
            return;
        }
        if data.is_empty() {
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(&data) else {
            return;
        };
        let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
        match self.endpoint {
            Endpoint::Responses => {
                if let Some(id) = v
                    .pointer("/response/id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.response_id = Some(id.to_string());
                }
                if let Some(status) = ty.strip_prefix("response.") {
                    if matches!(status, "completed" | "incomplete" | "failed") {
                        self.final_status = Some(status.to_string());
                        if let Some(resp) = v.get("response") {
                            let (id, calls, bound) = responses_summary(resp);
                            if id.is_some() {
                                self.response_id = id;
                            }
                            if !calls.is_empty() {
                                self.response_output_calls = calls;
                            }
                            if bound.is_some() {
                                self.response_output_bound = bound;
                            }
                        }
                        if let Some(u) = v.pointer("/response/usage").filter(|u| !u.is_null()) {
                            self.usage = Some(u.clone());
                        }
                    }
                }
            }
            Endpoint::ChatCompletions => {
                if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                    self.usage = Some(u.clone());
                }
            }
            Endpoint::Messages => match ty {
                "message_start" => {
                    if let Some(u) = v.pointer("/message/usage").filter(|u| u.is_object()) {
                        self.usage = Some(u.clone());
                    }
                }
                "message_delta" => {
                    if let (Some(Value::Object(delta)), Some(Value::Object(base))) =
                        (v.get("usage"), self.usage.as_mut())
                    {
                        for (k, val) in delta {
                            if !val.is_null() {
                                base.insert(k.clone(), val.clone());
                            }
                        }
                    }
                }
                "message_stop" => self.final_status = Some("completed".into()),
                "error" => self.final_status = Some("failed".into()),
                _ => {}
            },
            // Each chunk is a whole response; the last one's usage is final.
            Endpoint::Gemini => {
                if let Some(u) = v.get("usageMetadata").filter(|u| u.is_object()) {
                    self.usage = Some(u.clone());
                }
                if v.pointer("/candidates/0/finishReason").is_some() {
                    self.final_status = Some("completed".into());
                }
            }
            // Interactions SSE events carry event_type in the JSON body.
            Endpoint::GeminiInteractions => {
                let event = v.get("event_type").and_then(Value::as_str).unwrap_or("");
                match event {
                    "interaction.completed" => {
                        if let Some(status) =
                            v.pointer("/interaction/status").and_then(Value::as_str)
                        {
                            self.final_status = Some(status.to_string());
                        } else {
                            self.final_status = Some("completed".into());
                        }
                        if let Some(u) = v.pointer("/interaction/usage").filter(|u| u.is_object()) {
                            self.usage = Some(u.clone());
                        }
                    }
                    "step.stop" => {
                        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
                            self.usage = Some(u.clone());
                        }
                    }
                    "error" => self.final_status = Some("failed".into()),
                    _ => {}
                }
            }
            Endpoint::Embeddings | Endpoint::Bedrock | Endpoint::Other => {}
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
    fn the_tokenizer_count_is_tighter_and_still_covers_the_text() {
        let text = "The quick brown fox jumps over the lazy dog. ".repeat(200);
        let body = json!({"model": "gpt-5.5", "input": [{"role": "user", "content": text}]});
        let bytes = input_token_bound(&body);
        let counted = input_token_count("gpt-5.5", &body).unwrap();
        let exact = tiktoken_rs::o200k_base_singleton().count_ordinary(&text) as u64;
        assert!(counted >= exact, "{counted} < {exact}");
        assert!(
            counted * 3 < bytes,
            "{counted} isn't much tighter than {bytes}"
        );
        assert_eq!(input_token_count("claude-opus-5-5", &body), None);
    }

    #[test]
    fn images_and_files_get_an_allowance_not_their_base64() {
        let b64 = "A".repeat(100_000);
        let body = json!({"input": [{"role": "user", "content": [
            {"type": "input_text", "text": "what is this"},
            {"type": "input_image", "image_url": format!("data:image/png;base64,{b64}")},
            {"type": "input_file", "file_data": b64},
        ]}]});
        let bound = input_token_bound(&body);
        assert!(bound >= IMAGE_TOKENS + FILE_TOKENS);
        assert!(bound < IMAGE_TOKENS + FILE_TOKENS + 500);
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
            let mut w = StreamWatcher::new(Endpoint::Responses);
            for c in stream.as_bytes().chunks(split) {
                w.feed(c);
            }
            assert_eq!(w.events, 3);
            assert_eq!(w.final_status.as_deref(), Some("completed"));
            assert_eq!(w.usage.as_ref().unwrap()["output_tokens"], 2);
        }
    }

    #[test]
    fn chat_streams_take_the_usage_chunk() {
        let mut w = StreamWatcher::new(Endpoint::ChatCompletions);
        w.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}],\"usage\":null}\n\n");
        w.feed(b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":3,\"prompt_tokens_details\":{\"cached_tokens\":4}}}\n\n");
        w.feed(b"data: [DONE]\n\n");
        assert_eq!(w.final_status.as_deref(), Some("completed"));
        let u = usage_from(Endpoint::ChatCompletions, w.usage.as_ref().unwrap()).unwrap();
        assert_eq!(
            (u.input_tokens, u.cache_read_tokens, u.output_tokens),
            (5, 4, 3)
        );
    }

    #[test]
    fn bedrock_streams_read_usage_and_stop_reason() {
        let mut w = StreamWatcher::bedrock_stream();
        let bytes = [
            crate::eventstream::encode("messageStart", &json!({"role": "assistant"})),
            crate::eventstream::encode(
                "contentBlockDelta",
                &json!({"contentBlockIndex": 0, "delta": {"text": "Hi"}}),
            ),
            crate::eventstream::encode("messageStop", &json!({"stopReason": "end_turn"})),
            crate::eventstream::encode(
                "metadata",
                &json!({"usage": {"inputTokens": 100, "outputTokens": 20, "totalTokens": 120}}),
            ),
        ]
        .concat();
        for c in bytes.chunks(5) {
            w.feed(c);
        }
        assert_eq!(w.final_status.as_deref(), Some("completed"));
        let u = usage_from(Endpoint::Bedrock, w.usage.as_ref().unwrap()).unwrap();
        assert_eq!((u.input_tokens, u.output_tokens), (100, 20));
        assert_eq!(
            bedrock_call("/model/us.anthropic.claude%3A0/converse-stream"),
            Some(BedrockCall {
                model: "us.anthropic.claude:0".into(),
                stream: true
            })
        );
    }

    #[test]
    fn anthropic_usage_splits_5m_and_1h_cache_writes() {
        let u = json!({
            "input_tokens": 100,
            "cache_creation_input_tokens": 60,
            "cache_creation": {
                "ephemeral_5m_input_tokens": 40,
                "ephemeral_1h_input_tokens": 20,
            },
            "cache_read_input_tokens": 10,
            "output_tokens": 5,
        });
        let usage = usage_from(Endpoint::Messages, &u).unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.cache_write_tokens,
                usage.cache_write_1h_tokens,
                usage.cache_read_tokens,
                usage.output_tokens,
            ),
            (100, 40, 20, 10, 5)
        );
        // Without the breakdown, all writes count as 5-minute writes.
        let usage = usage_from(
            Endpoint::Messages,
            &json!({
                "input_tokens": 100,
                "cache_creation_input_tokens": 60,
                "output_tokens": 5,
            }),
        )
        .unwrap();
        assert_eq!(
            (usage.cache_write_tokens, usage.cache_write_1h_tokens),
            (60, 0)
        );
    }

    #[test]
    fn anthropic_streams_merge_start_and_delta_usage() {
        let mut w = StreamWatcher::new(Endpoint::Messages);
        w.feed(b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":20,\"cache_creation_input_tokens\":5,\"cache_read_input_tokens\":100,\"output_tokens\":1}}}\n\n");
        w.feed(b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"Hi\"}}\n\n");
        w.feed(b"event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":42}}\n\n");
        w.feed(b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
        assert_eq!(w.final_status.as_deref(), Some("completed"));
        let u = usage_from(Endpoint::Messages, w.usage.as_ref().unwrap()).unwrap();
        assert_eq!(
            (
                u.input_tokens,
                u.cache_write_tokens,
                u.cache_read_tokens,
                u.output_tokens
            ),
            (20, 5, 100, 42)
        );
    }
}
