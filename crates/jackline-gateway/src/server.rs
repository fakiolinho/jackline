//! The HTTP gateway (W1): forwards provider API calls, streaming included,
//! checks budgets before each call and journals every call.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::budget::{Budgets, Exceeded, Reservation};
use crate::config::{Config, Mode, OnJournalError};
use crate::estimate::{self, Endpoint, StreamWatcher};
use crate::journal::{Finish, Journal, Start};
use crate::metrics::Metrics;
use crate::scope::Scope;

pub struct App {
    pub config: Config,
    pub journal: Journal,
    pub budgets: Budgets,
    pub metrics: Metrics,
    client: reqwest::Client,
    upstream_key: String,
    gateway_keys: Vec<blake3::Hash>,
    run_counter: AtomicU64,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl App {
    /// Open the journal, rebuild the budget counters from it, and read keys
    /// from the environment.
    pub fn new(config: Config) -> anyhow::Result<Arc<Self>> {
        let upstream_key = std::env::var(&config.upstream.api_key_env).map_err(|_| {
            anyhow::anyhow!(
                "the provider key isn't set: export {}",
                config.upstream.api_key_env
            )
        })?;
        let gateway_keys: Vec<blake3::Hash> = if config.auth.disabled {
            Vec::new()
        } else {
            let raw = std::env::var(&config.auth.keys_env).map_err(|_| {
                anyhow::anyhow!(
                    "no gateway keys: export {} (comma-separated), or set auth.disabled = true for local testing",
                    config.auth.keys_env
                )
            })?;
            let keys: Vec<_> = raw
                .split(',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(|k| blake3::hash(k.as_bytes()))
                .collect();
            if keys.is_empty() {
                anyhow::bail!("{} is empty", config.auth.keys_env);
            }
            keys
        };
        Self::build(config, upstream_key, gateway_keys)
    }

    /// Like `new`, with the provider key and the gateway keys passed in.
    pub fn with_keys(
        config: Config,
        upstream_key: &str,
        gateway_keys: &[&str],
    ) -> anyhow::Result<Arc<Self>> {
        let keys = gateway_keys
            .iter()
            .map(|k| blake3::hash(k.as_bytes()))
            .collect();
        Self::build(config, upstream_key.to_string(), keys)
    }

    fn build(
        config: Config,
        upstream_key: String,
        gateway_keys: Vec<blake3::Hash>,
    ) -> anyhow::Result<Arc<Self>> {
        let journal = Journal::open(&config.journal)?;
        let now = now_ms();
        let closed = journal.close_interrupted(now)?;
        if closed > 0 {
            tracing::warn!(
                calls = closed,
                "closed calls the last run of the gateway left open"
            );
        }
        let budgets = Budgets::new(config.budgets.clone());
        for row in journal.rows_since(0)? {
            if let Ok(scope) = Scope::parse(&row.scope) {
                let cost = row.cost_micros.unwrap_or(row.reserved_micros);
                budgets.replay(&scope, row.started_ms, cost, now);
            }
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(config.upstream.timeout_seconds))
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        Ok(Arc::new(App {
            metrics: Metrics::default(),
            budgets,
            journal,
            client,
            upstream_key,
            gateway_keys,
            run_counter: AtomicU64::new(0),
            config,
        }))
    }

    fn new_run_id(&self) -> String {
        let n = self.run_counter.fetch_add(1, Ordering::Relaxed);
        let h = blake3::hash(format!("{}:{}:{}", now_ms(), std::process::id(), n).as_bytes());
        format!("gw-{}", &h.to_hex()[..16])
    }

    fn authorized(&self, headers: &HeaderMap) -> bool {
        if self.config.auth.disabled {
            return true;
        }
        let Some(token) = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
        else {
            return false;
        };
        let h = blake3::hash(token.trim().as_bytes());
        self.gateway_keys.contains(&h)
    }
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/metrics", get(metrics))
        .fallback(proxy)
        .with_state(app)
}

async fn healthz() -> &'static str {
    "ok\n"
}

async fn metrics(State(app): State<Arc<App>>) -> Response {
    (
        [("content-type", "text/plain; version=0.0.4")],
        app.metrics.render(),
    )
        .into_response()
}

/// An error in the provider's format, so SDKs raise their usual exception.
/// Never sends `Retry-After`: clients would retry a budget refusal.
fn openai_error(status: StatusCode, ty: &str, code: &str, message: &str, extra: Value) -> Response {
    let body = json!({
        "error": {"message": message, "type": ty, "code": code, "param": null, "jackline": extra}
    });
    (
        status,
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

const HOP_BY_HOP: &[&str] = &[
    "host",
    "authorization",
    "content-length",
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    // The gateway reads streams as they pass, so it asks for them uncompressed.
    "accept-encoding",
];

async fn proxy(State(app): State<Arc<App>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path().to_string();
    if !path.starts_with("/v1/") {
        return openai_error(
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "not_found",
            "Jackline gateway: only /v1/... provider paths are forwarded.",
            Value::Null,
        );
    }
    if !app.authorized(&parts.headers) {
        app.metrics.count("unauthorized");
        return openai_error(
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "invalid_api_key",
            "Jackline gateway: missing or unknown gateway key.",
            Value::Null,
        );
    }
    let body = match axum::body::to_bytes(body, app.config.max_request_bytes).await {
        Ok(b) => b,
        Err(_) => {
            return openai_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "invalid_request_error",
                "request_too_large",
                "Jackline gateway: the request body is larger than max_request_bytes.",
                Value::Null,
            )
        }
    };
    let t0 = Instant::now();
    let started_ms = now_ms();

    let scope = match header(&parts.headers, "x-jackline-scope") {
        Some(s) => match Scope::parse(s) {
            Ok(s) => s,
            Err(e) => {
                return openai_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_scope",
                    &format!("Jackline gateway: bad X-Jackline-Scope: {e}"),
                    Value::Null,
                )
            }
        },
        None => Scope::default_scope(),
    };
    let run_id = match header(&parts.headers, "x-jackline-run") {
        Some(r) if r.len() <= 256 && !r.chars().any(char::is_control) => r.to_string(),
        Some(_) => {
            return openai_error(
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_run",
                "Jackline gateway: X-Jackline-Run must be at most 256 characters.",
                Value::Null,
            )
        }
        None => app.new_run_id(),
    };
    // A request may only narrow the mode: enforce to shadow, never the reverse.
    let mode = match (app.config.mode, header(&parts.headers, "x-jackline-mode")) {
        (Mode::Enforce, Some("shadow")) => Mode::Shadow,
        (m, _) => m,
    };

    let endpoint = Endpoint::from_path(&path);
    let mut json_body: Option<Value> = if endpoint == Endpoint::Other {
        None
    } else {
        serde_json::from_slice(&body).ok()
    };
    let model = json_body
        .as_ref()
        .and_then(|b| b.get("model"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let stream = json_body
        .as_ref()
        .and_then(|b| b.get("stream"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    // The worst case: every input token, and the output cap.
    let mut detail = serde_json::Map::new();
    let mut forward_body = body.clone();
    let (input_bound, output_cap) = match (&mut json_body, endpoint) {
        (Some(b), Endpoint::Responses) => {
            let cap = b.get("max_output_tokens").and_then(Value::as_u64);
            let cap = match cap {
                Some(c) => c,
                None => {
                    let d = app.config.default_max_output_tokens;
                    if mode == Mode::Enforce {
                        // Without a cap the worst case is unbounded.
                        b["max_output_tokens"] = json!(d);
                        forward_body = Bytes::from(b.to_string());
                        detail.insert("output_cap_added".into(), json!(d));
                    } else {
                        detail.insert("no_output_cap".into(), json!(true));
                    }
                    d
                }
            };
            (estimate::input_token_bound(b), cap)
        }
        (Some(b), Endpoint::Embeddings) => (estimate::input_token_bound(b), 0),
        _ => (0, 0),
    };
    let price_key = model.as_deref().and_then(|m| app.config.prices.key_for(m));
    let metered = endpoint != Endpoint::Other && json_body.is_some();
    let bound = match (&price_key, metered) {
        (Some(k), true) => app
            .config
            .prices
            .book
            .bound(k, input_bound, output_cap, false),
        _ => None,
    };

    let (verdict, reservation, refusal): (String, Reservation, Option<Response>) = if !metered {
        let (r, _) = app.budgets.reserve(&scope, 0, started_ms, true);
        ("unmetered".into(), r, None)
    } else if let Some(amount) = bound {
        let shadow = mode == Mode::Shadow;
        let (r, exceeded) = app.budgets.reserve(&scope, amount, started_ms, shadow);
        match exceeded {
            None => ("ok".into(), r, None),
            Some(e) => {
                detail.insert("exceeded".into(), exceeded_json(&e));
                let kind = if e.is_rate() { "rate" } else { "budget" };
                if shadow {
                    (format!("would_refuse_{kind}"), r, None)
                } else {
                    (
                        format!("refused_{kind}"),
                        r,
                        Some(budget_refusal(&e, &run_id)),
                    )
                }
            }
        }
    } else if mode == Mode::Shadow {
        detail.insert("model".into(), json!(model));
        let (r, _) = app.budgets.reserve(&scope, 0, started_ms, true);
        ("would_refuse_unknown_price".into(), r, None)
    } else {
        let (r, _) = app.budgets.reserve(&scope, 0, started_ms, true);
        let msg = format!(
            "Jackline gateway: no price for model {:?}; add it under [prices] so its cost can be bounded.",
            model.as_deref().unwrap_or("")
        );
        let refusal = openai_error(
            StatusCode::BAD_REQUEST,
            "jackline_unknown_price",
            "unknown_price",
            &msg,
            json!({"run_id": run_id, "model": model}),
        );
        ("refused_unknown_price".into(), r, Some(refusal))
    };
    app.metrics.count(&verdict);

    let start = Start {
        run_id: run_id.clone(),
        started_ms,
        scope: scope.as_string(),
        endpoint: endpoint.as_str().into(),
        model: model.clone(),
        price_key: price_key.clone(),
        stream,
        mode: mode.as_str().into(),
        verdict: verdict.clone(),
        detail: (!detail.is_empty()).then(|| Value::Object(detail).to_string()),
        reserved_micros: reservation.amount_micros,
        input_bound,
        output_cap,
        request_hash: blake3::hash(&body).to_hex().to_string(),
        overhead_us: t0.elapsed().as_micros() as u64,
    };
    let row_id = match app.journal.start(&start) {
        Ok(id) => Some(id),
        Err(e) => {
            app.metrics.count("journal_error");
            tracing::error!(error = %e, "journal write failed");
            if app.config.on_journal_error == OnJournalError::Closed {
                app.budgets.settle(&reservation, 0);
                return openai_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "jackline_journal_unavailable",
                    "journal_unavailable",
                    "Jackline gateway: the journal can't be written, so the call wasn't forwarded.",
                    json!({"run_id": run_id}),
                );
            }
            None
        }
    };

    let mut call = Call {
        app: app.clone(),
        row_id,
        reservation,
        endpoint,
        price_key,
        metered,
        started: t0,
        ttfb: None,
        hasher: blake3::Hasher::new(),
        watcher: StreamWatcher::default(),
        json: Vec::new(),
        sse: false,
        status: 0,
        sent: false,
        done: false,
    };

    if let Some(refusal) = refusal {
        call.status = refusal.status().as_u16();
        call.finish(Some(0), "refused before reaching the provider");
        return refusal;
    }
    app.metrics.observe_overhead(t0.elapsed());

    // Forward.
    let url = format!(
        "{}{}{}",
        app.config.upstream.base_url.trim_end_matches('/'),
        &path["/v1".len()..],
        parts
            .uri
            .query()
            .map(|q| format!("?{q}"))
            .unwrap_or_default()
    );
    let mut upstream = app
        .client
        .request(parts.method.clone(), &url)
        .bearer_auth(&app.upstream_key)
        .body(forward_body);
    for (name, value) in &parts.headers {
        let n = name.as_str();
        if HOP_BY_HOP.contains(&n) || n.starts_with("x-jackline-") {
            continue;
        }
        upstream = upstream.header(name, value);
    }
    let response = match upstream.send().await {
        Ok(r) => r,
        Err(e) => {
            // Not connected: nothing reached the provider. Otherwise it may have.
            call.sent = !e.is_connect();
            call.status = 502;
            call.finish(None, &format!("upstream error: {e}"));
            return openai_error(
                StatusCode::BAD_GATEWAY,
                "jackline_upstream_error",
                "upstream_error",
                &format!("Jackline gateway: the provider couldn't be reached: {e}"),
                json!({"run_id": run_id}),
            );
        }
    };
    call.sent = true;
    call.status = response.status().as_u16();
    call.ttfb = Some(t0.elapsed());
    call.sse = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"));

    let mut builder = Response::builder().status(response.status().as_u16());
    for (name, value) in response.headers() {
        let n = name.as_str();
        if matches!(
            n,
            "connection" | "transfer-encoding" | "content-length" | "keep-alive"
        ) {
            continue;
        }
        builder = builder.header(name, value);
    }
    builder = builder
        .header(
            HeaderName::from_static("x-jackline-run"),
            header_value(&run_id),
        )
        .header(
            HeaderName::from_static("x-jackline-verdict"),
            header_value(&verdict),
        );

    let call = Arc::new(Mutex::new(call));
    let on_chunk = call.clone();
    let on_end = call.clone();
    let chunks = response
        .bytes_stream()
        .map(move |chunk| {
            let mut c = on_chunk.lock().expect("call lock");
            match &chunk {
                Ok(bytes) => c.observe(bytes),
                Err(e) => c.note_error(e),
            }
            chunk
        })
        .chain(futures_util::stream::once(async move {
            on_end.lock().expect("call lock").complete();
            Ok(Bytes::new())
        }))
        .filter(|c| futures_util::future::ready(!matches!(c, Ok(b) if b.is_empty())));
    // If the client goes away, the stream is dropped; `Call`'s Drop settles it.
    builder
        .body(Body::from_stream(chunks))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn header_value(s: &str) -> HeaderValue {
    HeaderValue::from_str(s).unwrap_or_else(|_| HeaderValue::from_static("invalid"))
}

fn exceeded_json(e: &Exceeded) -> Value {
    json!({
        "scope": e.scope, "rule": e.rule, "limit": e.limit,
        "limit_value": e.limit_value, "would_be": e.would_be,
    })
}

fn budget_refusal(e: &Exceeded, run_id: &str) -> Response {
    let mut extra = exceeded_json(e);
    extra["run_id"] = json!(run_id);
    if e.is_rate() {
        openai_error(
            StatusCode::TOO_MANY_REQUESTS,
            "jackline_rate_limited",
            "rate_limited",
            &format!(
                "Jackline gateway: {}",
                e.describe()
                    .replace("budget exceeded", "rate limit reached")
            ),
            extra,
        )
    } else {
        openai_error(
            StatusCode::PAYMENT_REQUIRED,
            "jackline_budget_exceeded",
            "budget_exceeded",
            &format!("Jackline gateway: {}", e.describe()),
            extra,
        )
    }
}

/// One forwarded call, settled exactly once: when its response ends, or when
/// it is dropped (the client disconnected, or the stream broke).
struct Call {
    app: Arc<App>,
    row_id: Option<i64>,
    reservation: Reservation,
    endpoint: Endpoint,
    price_key: Option<String>,
    metered: bool,
    started: Instant,
    ttfb: Option<Duration>,
    hasher: blake3::Hasher,
    watcher: StreamWatcher,
    json: Vec<u8>,
    sse: bool,
    status: u16,
    /// The request may have reached the provider.
    sent: bool,
    done: bool,
}

const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;

impl Call {
    fn observe(&mut self, bytes: &Bytes) {
        self.hasher.update(bytes);
        if !self.metered {
            return;
        }
        if self.sse {
            self.watcher.feed(bytes);
        } else if self.json.len() + bytes.len() <= MAX_JSON_BYTES {
            self.json.extend_from_slice(bytes);
        }
    }

    fn note_error(&mut self, e: &reqwest::Error) {
        tracing::warn!(error = %e, "upstream stream broke");
    }

    /// The response ended normally.
    fn complete(&mut self) {
        let usage = if self.sse {
            self.watcher.usage.clone()
        } else {
            serde_json::from_slice::<Value>(&self.json)
                .ok()
                .and_then(|v| v.get("usage").cloned())
        };
        let cost = usage
            .as_ref()
            .and_then(|u| estimate::usage_from(self.endpoint, u))
            .zip(self.price_key.as_ref())
            .and_then(|(u, k)| self.app.config.prices.book.actual(k, &u).map(|c| (c, u)));
        match cost {
            Some((c, u)) => self.finish_with(Some(c), Some(u), false, None),
            None if !self.metered => self.finish_with(None, None, false, None),
            // The provider answered with an error and no usage: not charged.
            None if self.status >= 400 => self.finish_with(Some(0), None, false, None),
            None => self.finish(None, "the provider reported no usage"),
        }
    }

    /// End without usage: charge the reservation if the request may have
    /// reached the provider.
    fn finish(&mut self, cost: Option<u64>, note: &str) {
        match cost {
            Some(c) => self.finish_with(Some(c), None, false, Some(note.into())),
            None if self.sent && self.metered => {
                let r = self.reservation.amount_micros;
                self.finish_with(Some(r), None, true, Some(note.into()))
            }
            None => self.finish_with(
                if self.metered { Some(0) } else { None },
                None,
                false,
                Some(note.into()),
            ),
        }
    }

    fn finish_with(
        &mut self,
        cost: Option<u64>,
        usage: Option<jackline_core::pricing::Usage>,
        estimated: bool,
        note: Option<String>,
    ) {
        if self.done {
            return;
        }
        self.done = true;
        self.app
            .budgets
            .settle(&self.reservation, cost.unwrap_or(0));
        self.app.metrics.add_cost(cost.unwrap_or(0), estimated);
        if let Some(t) = self.ttfb {
            self.app.metrics.observe_ttfb(t);
        }
        let Some(id) = self.row_id else { return };
        let f = Finish {
            finished_ms: now_ms(),
            status: self.status,
            cost_micros: cost,
            estimated,
            input_tokens: usage.map(|u| u.input_tokens + u.cache_read_tokens),
            cached_tokens: usage.map(|u| u.cache_read_tokens),
            output_tokens: usage.map(|u| u.output_tokens),
            ttfb_ms: self.ttfb.map(|t| t.as_millis() as u64),
            response_hash: Some(self.hasher.finalize().to_hex().to_string()),
            note,
        };
        if let Err(e) = self.app.journal.finish(id, &f) {
            self.app.metrics.count("journal_error");
            tracing::error!(error = %e, "journal write failed");
        }
        tracing::debug!(
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            "call finished"
        );
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if self.sse && self.watcher.usage.is_some() {
            // The usage arrived before the stream was cut: that is the real cost.
            self.complete();
        } else {
            self.finish(
                None,
                "the stream ended early (client disconnected or the provider's stream broke)",
            );
        }
    }
}
