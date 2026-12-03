//! Replay as a service (W7): serve recorded responses, streaming included,
//! so an agent's tests run offline, in any language, with no model key.
//!
//! The source is a journal written in `full` payload mode, or fixture files
//! from `jackline-gateway export`. A request is matched by its run
//! (`X-Jackline-Run`) and its position in the run, then compared with the
//! recording: the same bytes, or the same JSON once redacted the way the
//! recording was. A request that differs gets 409 and the first difference,
//! the `Divergence` error over HTTP.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};

use crate::journal::{Journal, Recorded};
use crate::redact::Redactor;

pub enum Source {
    Journal(Journal),
    Fixtures(HashMap<String, Vec<Recorded>>),
}

impl Source {
    /// Read every `*.jsonl` file in a directory (lines from `export`).
    pub fn fixtures(dir: &Path) -> Result<Self> {
        let mut runs: HashMap<String, Vec<Recorded>> = HashMap::new();
        for entry in
            std::fs::read_dir(dir).with_context(|| format!("can't read {}", dir.display()))?
        {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            let text = std::fs::read_to_string(&path)?;
            for (i, line) in text
                .lines()
                .enumerate()
                .filter(|(_, l)| !l.trim().is_empty())
            {
                let r: Recorded = serde_json::from_str(line)
                    .with_context(|| format!("{} line {}", path.display(), i + 1))?;
                runs.entry(r.run_id.clone()).or_default().push(r);
            }
        }
        for calls in runs.values_mut() {
            calls.sort_by_key(|c| c.seq);
        }
        Ok(Source::Fixtures(runs))
    }

    fn run(&self, run_id: &str) -> Result<Vec<Recorded>> {
        match self {
            Source::Journal(j) => j.recorded_run(run_id),
            Source::Fixtures(f) => Ok(f.get(run_id).cloned().unwrap_or_default()),
        }
    }
}

pub struct Replay {
    source: Source,
    redactor: Redactor,
    /// The next position to serve in each run.
    next: Mutex<HashMap<String, usize>>,
}

impl Replay {
    pub fn new(source: Source, redactor: Redactor) -> Arc<Self> {
        Arc::new(Replay {
            source,
            redactor,
            next: Mutex::new(HashMap::new()),
        })
    }
}

pub fn router(replay: Arc<Replay>) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok\n" }))
        .fallback(serve)
        .with_state(replay)
}

fn error(status: StatusCode, ty: &str, message: &str, extra: Value) -> Response {
    let body = json!({"error": {"message": message, "type": ty, "code": ty, "param": null, "jackline": extra}});
    (
        status,
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

async fn serve(State(replay): State<Arc<Replay>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let Some(run_id) = parts
        .headers
        .get("x-jackline-run")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
    else {
        return error(
            StatusCode::BAD_REQUEST,
            "jackline_replay_needs_run",
            "Jackline replay: send X-Jackline-Run with the run to replay.",
            Value::Null,
        );
    };
    let Ok(body) = axum::body::to_bytes(body, 64 * 1024 * 1024).await else {
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request_too_large",
            "Request too large.",
            Value::Null,
        );
    };
    let calls = match replay.source.run(&run_id) {
        Ok(c) => c,
        Err(e) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "jackline_replay_error",
                &e.to_string(),
                Value::Null,
            )
        }
    };
    let position = {
        let mut next = replay.next.lock().expect("replay lock");
        let n = next.entry(run_id.clone()).or_default();
        let p = *n;
        *n += 1;
        p
    };
    let Some(call) = calls.get(position) else {
        return error(
            StatusCode::CONFLICT,
            "jackline_divergence",
            &format!(
                "Jackline replay: run {run_id} has {} recorded calls; this is call {}.",
                calls.len(),
                position + 1
            ),
            json!({"run_id": run_id, "position": position, "recorded_calls": calls.len()}),
        );
    };
    let (Some(recorded_request), Some(recorded_response)) = (&call.request, &call.response) else {
        return error(
            StatusCode::FAILED_DEPENDENCY,
            "jackline_not_recorded",
            "Jackline replay: this call wasn't recorded in full payload mode, so there's nothing to replay.",
            json!({"run_id": run_id, "position": position}),
        );
    };
    if let Some(difference) = replay.divergence(&body, &call.request_hash, recorded_request) {
        return error(
            StatusCode::CONFLICT,
            "jackline_divergence",
            &format!(
                "Jackline replay diverged at call {} of run {run_id}: {}",
                position + 1,
                difference["summary"].as_str().unwrap_or("")
            ),
            json!({"run_id": run_id, "position": position, "difference": difference}),
        );
    }
    let content_type = if call.stream {
        "text/event-stream"
    } else {
        "application/json"
    };
    Response::builder()
        .status(if call.status == 0 { 200 } else { call.status })
        .header("content-type", content_type)
        .header("x-jackline-run", &run_id)
        .header("x-jackline-replayed", "true")
        .body(Body::from(recorded_response.clone()))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

impl Replay {
    /// `None` when the request matches the recording; otherwise the first
    /// difference.
    fn divergence(&self, body: &[u8], recorded_hash: &str, recorded: &str) -> Option<Value> {
        if !recorded_hash.is_empty() && blake3::hash(body).to_hex().as_str() == recorded_hash {
            return None;
        }
        let (redacted, _) = self.redactor.redact(&String::from_utf8_lossy(body));
        let now: Value = serde_json::from_str(&redacted).unwrap_or(Value::String(redacted));
        let then: Value =
            serde_json::from_str(recorded).unwrap_or(Value::String(recorded.to_string()));
        first_difference(&then, &now, String::new())
    }
}

fn short(v: &Value) -> String {
    let s = match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if s.chars().count() > 300 {
        format!("{}…", s.chars().take(300).collect::<String>())
    } else {
        s
    }
}

/// The first place two JSON values differ, as a path like `input[2].content`.
/// The gateway may have added `max_output_tokens`, `max_completion_tokens` or
/// `stream_options` in enforce mode, so those are ignored when missing from
/// the new request.
fn first_difference(then: &Value, now: &Value, path: String) -> Option<Value> {
    const ADDED_BY_GATEWAY: &[&str] = &[
        "max_output_tokens",
        "max_completion_tokens",
        "stream_options",
    ];
    let at = |p: &str| {
        if p.is_empty() {
            "the request".to_string()
        } else {
            p.to_string()
        }
    };
    match (then, now) {
        (Value::Object(a), Value::Object(b)) => {
            let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                match (a.get(k), b.get(k)) {
                    (Some(x), Some(y)) => {
                        if let Some(d) = first_difference(x, y, p) {
                            return Some(d);
                        }
                    }
                    (Some(_), None)
                        if path.is_empty() && ADDED_BY_GATEWAY.contains(&k.as_str()) => {}
                    (x, y) => {
                        return Some(json!({
                            "path": p, "recorded": x.map(short), "request": y.map(short),
                            "summary": format!("{p} is {} in the recording and {} now",
                                if x.is_some() { "present" } else { "absent" },
                                if y.is_some() { "present" } else { "absent" }),
                        }))
                    }
                }
            }
            None
        }
        (Value::Array(a), Value::Array(b)) => {
            for i in 0..a.len().max(b.len()) {
                let p = format!("{path}[{i}]");
                match (a.get(i), b.get(i)) {
                    (Some(x), Some(y)) => {
                        if let Some(d) = first_difference(x, y, p) {
                            return Some(d);
                        }
                    }
                    (x, y) => {
                        return Some(json!({
                            "path": p, "recorded": x.map(short), "request": y.map(short),
                            "summary": format!("{} has {} items in the recording and {} now", at(&path), a.len(), b.len()),
                        }))
                    }
                }
            }
            None
        }
        (a, b) if a == b => None,
        (a, b) => Some(json!({
            "path": at(&path), "recorded": short(a), "request": short(b),
            "summary": format!("{} differs", at(&path)),
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_difference_names_the_path() {
        let then = json!({"model": "m", "input": [{"role": "user", "content": "hi"}, {"role": "user", "content": "a"}]});
        let now = json!({"model": "m", "input": [{"role": "user", "content": "hi"}, {"role": "user", "content": "b"}]});
        let d = first_difference(&then, &now, String::new()).unwrap();
        assert_eq!(d["path"], "input[1].content");
        assert_eq!(
            (d["recorded"].as_str(), d["request"].as_str()),
            (Some("a"), Some("b"))
        );
        let longer = json!({"model": "m", "input": [{"role": "user", "content": "hi"}]});
        assert_eq!(
            first_difference(&longer, &then, String::new()).unwrap()["path"],
            "input[1]"
        );
    }

    #[test]
    fn caps_the_gateway_added_dont_count() {
        let then = json!({"model": "m", "input": "hi", "max_output_tokens": 4096});
        let now = json!({"model": "m", "input": "hi"});
        assert!(first_difference(&then, &now, String::new()).is_none());
    }
}
