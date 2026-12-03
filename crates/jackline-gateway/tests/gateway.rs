//! End-to-end tests: a client, the gateway, and a fake OpenAI Responses API.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Router;
use futures_util::StreamExt;
use jackline_gateway::config::Config;
use jackline_gateway::journal::{Journal, Row};
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

const GATEWAY_KEY: &str = "gw-test-key";
const PROVIDER_KEY: &str = "sk-provider";

#[derive(Clone, Debug)]
struct Seen {
    headers: HeaderMap,
    body: Value,
}

type Log = Arc<Mutex<Vec<Seen>>>;

fn sse(v: Value) -> Bytes {
    Bytes::from(format!(
        "event: {}\ndata: {}\n\n",
        v["type"].as_str().unwrap(),
        v
    ))
}

/// The fake provider. The request's `input` text picks the behaviour:
/// "cut" ends the stream before the usage, anything else completes.
async fn fake_responses(State(log): State<Log>, req: Request) -> Response {
    let headers = req.headers().clone();
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    log.lock().unwrap().push(Seen {
        headers,
        body: body.clone(),
    });
    let usage = json!({"input_tokens": 1000, "input_tokens_details": {"cached_tokens": 400}, "output_tokens": 50});
    if body["stream"] != json!(true) {
        return axum::Json(json!({"id": "r", "status": "completed", "output": [], "usage": usage}))
            .into_response();
    }
    let cut = body["input"].as_str() == Some("cut");
    let events = futures_util::stream::iter(0..6).then(move |i| {
        let usage = usage.clone();
        async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        match i {
            0 => Ok(sse(json!({"type": "response.created"}))),
            1..=3 => Ok(sse(json!({"type": "response.output_text.delta", "delta": format!("part{i} ")}))),
            4 if cut => Err(std::io::Error::other("connection reset")),
            4 => Ok(sse(json!({"type": "response.completed", "response": {"status": "completed", "usage": usage}}))),
            _ => Ok(Bytes::new()),
        }
        }
    });
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from_stream(events))
        .unwrap()
}

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

struct Env {
    gateway: SocketAddr,
    log: Log,
    app: Arc<App>,
    journal: std::path::PathBuf,
    client: reqwest::Client,
}

fn temp_journal(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("jlgw-it-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("journal.db")
}

async fn setup(name: &str, mode: &str, budgets: &str) -> Env {
    let log: Log = Arc::default();
    let upstream = spawn(
        Router::new()
            .route("/v1/responses", axum::routing::post(fake_responses))
            .with_state(log.clone()),
    )
    .await;
    let journal = temp_journal(name);
    let app = start_app(&journal, upstream, mode, budgets);
    let gateway = spawn(server::router(app.clone())).await;
    Env {
        gateway,
        log,
        app,
        journal,
        client: reqwest::Client::new(),
    }
}

fn start_app(
    journal: &std::path::Path,
    upstream: SocketAddr,
    mode: &str,
    budgets: &str,
) -> Arc<App> {
    let text = format!(
        r#"
        mode = "{mode}"
        journal = "{}"
        default_max_output_tokens = 1000
        [upstream]
        base_url = "http://{upstream}/v1"
        [prices."gpt-test"]
        input = 1.0
        cached_input = 0.1
        output = 10.0
        {budgets}
        "#,
        journal.display()
    );
    App::with_keys(Config::parse(&text).unwrap(), PROVIDER_KEY, &[GATEWAY_KEY]).unwrap()
}

impl Env {
    fn post(&self, body: Value, scope: &str, run: &str) -> reqwest::RequestBuilder {
        self.client
            .post(format!("http://{}/v1/responses", self.gateway))
            .bearer_auth(GATEWAY_KEY)
            .header("x-jackline-scope", scope)
            .header("x-jackline-run", run)
            .header("x-custom", "kept")
            .json(&body)
    }

    fn rows(&self) -> Vec<Row> {
        Journal::open_read_only(&self.journal)
            .unwrap()
            .rows_since(0)
            .unwrap()
    }
}

fn req(input: &str, stream: bool) -> Value {
    json!({"model": "gpt-test", "input": input, "stream": stream, "max_output_tokens": 100})
}

/// Cost of the fake usage at the test prices: 600 input at $1, 400 cached at
/// $0.10, 50 output at $10 per million tokens.
const USAGE_COST_MICROS: u64 = 600 + 40 + 500;

async fn wait_for_finished(env: &Env, n: usize) -> Vec<Row> {
    for _ in 0..100 {
        let rows = env.rows();
        if rows.len() >= n && rows.iter().all(|r| r.finished_ms.is_some()) {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("calls didn't finish: {:?}", env.rows());
}

#[tokio::test]
async fn streams_pass_through_as_they_arrive_and_are_settled_from_usage() {
    let env = setup("stream", "shadow", "").await;
    let t0 = Instant::now();
    let resp = env
        .post(req("hi", true), "platform/org:1/store:2/conv:a", "a:1")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["x-jackline-run"], "a:1");
    assert_eq!(resp.headers()["x-jackline-verdict"], "ok");
    let mut arrivals = Vec::new();
    let mut text = String::new();
    let mut s = resp.bytes_stream();
    while let Some(chunk) = s.next().await {
        let chunk = chunk.unwrap();
        if !chunk.is_empty() {
            arrivals.push(t0.elapsed());
            text.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    assert!(text.contains("part1") && text.contains("response.completed"));
    // Not buffered: the first event arrives long before the last.
    assert!(arrivals.len() >= 4, "{arrivals:?}");
    assert!(
        arrivals[arrivals.len() - 1] - arrivals[0] >= Duration::from_millis(400),
        "{arrivals:?}"
    );

    let rows = wait_for_finished(&env, 1).await;
    let r = &rows[0];
    assert_eq!(
        (r.verdict.as_str(), r.run_id.as_str(), r.scope.as_str()),
        ("ok", "a:1", "platform/org:1/store:2/conv:a")
    );
    assert_eq!(r.cost_micros, Some(USAGE_COST_MICROS));
    assert!(!r.estimated);
    assert_eq!(
        (r.input_tokens, r.cached_tokens, r.output_tokens),
        (Some(1000), Some(400), Some(50))
    );
    assert!(
        r.reserved_micros >= 1000,
        "the reservation covers the 100-token output cap"
    );

    // Headers: the client's own headers pass, Jackline's and the gateway key don't.
    let seen = env.log.lock().unwrap()[0].clone();
    assert_eq!(seen.headers["x-custom"], "kept");
    assert_eq!(
        seen.headers["authorization"],
        format!("Bearer {PROVIDER_KEY}")
    );
    assert!(seen.headers.get("x-jackline-scope").is_none());
    assert!(Journal::open_read_only(&env.journal)
        .unwrap()
        .verify()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn json_responses_are_settled_too() {
    let env = setup("json", "shadow", "").await;
    let resp = env.post(req("hi", false), "p", "j:1").send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["usage"]["output_tokens"], 50);
    let rows = wait_for_finished(&env, 1).await;
    assert_eq!(rows[0].cost_micros, Some(USAGE_COST_MICROS));
}

#[tokio::test]
async fn an_unknown_gateway_key_is_refused() {
    let env = setup("auth", "shadow", "").await;
    let resp = env
        .client
        .post(format!("http://{}/v1/responses", env.gateway))
        .bearer_auth(PROVIDER_KEY)
        .json(&req("hi", false))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
    assert!(env.log.lock().unwrap().is_empty());
}

const STORE_BUDGET: &str = r#"
    [[budget]]
    scope = "platform/store:*"
    usd = 0.002
"#;

#[tokio::test]
async fn enforce_refuses_over_budget_calls_in_the_providers_format() {
    let env = setup("enforce", "enforce", STORE_BUDGET).await;
    // A call reserves about $0.00105 (100 output tokens at $10/M plus the
    // input bound) and costs $0.00114, so a second can't fit in $0.002.
    let ok = env
        .post(req("hi", false), "platform/store:1", "s:1")
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let _ = ok.bytes().await;
    wait_for_finished(&env, 1).await;
    let refused = env
        .post(req("hi", false), "platform/store:1", "s:2")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 402);
    assert!(
        refused.headers().get("retry-after").is_none(),
        "clients would retry a budget refusal"
    );
    let body: Value = refused.json().await.unwrap();
    assert_eq!(body["error"]["type"], "jackline_budget_exceeded");
    assert_eq!(body["error"]["jackline"]["scope"], "platform/store:1");
    assert_eq!(body["error"]["jackline"]["limit"], "usd");
    assert_eq!(
        env.log.lock().unwrap().len(),
        1,
        "the refused call never reached the provider"
    );
    // Another store has its own budget.
    let other = env
        .post(req("hi", false), "platform/store:2", "o:1")
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), 200);
    let rows = wait_for_finished(&env, 3).await;
    assert_eq!(rows[1].verdict, "refused_budget");
    assert_eq!(rows[1].cost_micros, Some(0));
}

#[tokio::test]
async fn shadow_forwards_unchanged_and_records_what_would_be_refused() {
    let env = setup("shadow", "shadow", STORE_BUDGET).await;
    for i in 0..3 {
        let r = env
            .post(req("hi", false), "platform/store:1", &format!("s:{i}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200);
        let _ = r.bytes().await;
    }
    let rows = wait_for_finished(&env, 3).await;
    let verdicts: Vec<_> = rows.iter().map(|r| r.verdict.as_str()).collect();
    assert_eq!(
        verdicts,
        ["ok", "would_refuse_budget", "would_refuse_budget"]
    );
    assert_eq!(env.log.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn rate_limits_answer_429() {
    let env = setup(
        "rate",
        "enforce",
        "[[budget]]\nscope = \"p\"\ncalls_per_minute = 1",
    )
    .await;
    assert_eq!(
        env.post(req("hi", false), "p", "r:1")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let r = env.post(req("hi", false), "p", "r:2").send().await.unwrap();
    assert_eq!(r.status(), 429);
    assert!(r.headers().get("retry-after").is_none());
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["error"]["type"], "jackline_rate_limited");
}

#[tokio::test]
async fn enforce_adds_an_output_cap_and_shadow_doesnt() {
    for (mode, expected) in [("enforce", Some(1000)), ("shadow", None)] {
        let env = setup(&format!("cap-{mode}"), mode, "").await;
        let body = json!({"model": "gpt-test", "input": "hi"});
        let r = env.post(body, "p", "c:1").send().await.unwrap();
        assert_eq!(r.status(), 200);
        let seen = env.log.lock().unwrap()[0].body.clone();
        assert_eq!(seen["max_output_tokens"].as_u64(), expected, "{mode}");
    }
}

#[tokio::test]
async fn a_stream_cut_midway_is_charged_its_reservation() {
    let env = setup("cut", "shadow", "").await;
    let resp = env
        .post(req("cut", true), "p", "cut:1")
        .send()
        .await
        .unwrap();
    let mut s = resp.bytes_stream();
    while let Some(c) = s.next().await {
        if c.is_err() {
            break;
        }
    }
    let rows = wait_for_finished(&env, 1).await;
    assert!(rows[0].estimated);
    assert_eq!(rows[0].cost_micros, Some(rows[0].reserved_micros));
    assert!(rows[0].reserved_micros > 0);
}

#[tokio::test]
async fn a_client_that_disconnects_mid_stream_is_still_settled() {
    let env = setup("disconnect", "shadow", "").await;
    let resp = env.post(req("hi", true), "p", "d:1").send().await.unwrap();
    let mut s = resp.bytes_stream();
    let _ = s.next().await;
    drop(s);
    let rows = wait_for_finished(&env, 1).await;
    assert!(rows[0].estimated);
    assert_eq!(rows[0].cost_micros, Some(rows[0].reserved_micros));
}

#[tokio::test]
async fn unknown_prices_are_refused_in_enforce_and_flagged_in_shadow() {
    let body = json!({"model": "mystery-model", "input": "hi", "max_output_tokens": 10});
    let env = setup("price-enforce", "enforce", "").await;
    let r = env.post(body.clone(), "p", "u:1").send().await.unwrap();
    assert_eq!(r.status(), 400);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["type"],
        "jackline_unknown_price"
    );
    assert!(env.log.lock().unwrap().is_empty());

    let env = setup("price-shadow", "shadow", "").await;
    assert_eq!(
        env.post(body, "p", "u:1").send().await.unwrap().status(),
        200
    );
    let rows = wait_for_finished(&env, 1).await;
    assert_eq!(rows[0].verdict, "would_refuse_unknown_price");
}

#[tokio::test]
async fn spend_survives_a_restart() {
    let env = setup("restart", "enforce", STORE_BUDGET).await;
    let r = env
        .post(req("hi", false), "platform/store:1", "s:1")
        .send()
        .await
        .unwrap();
    let _ = r.bytes().await;
    wait_for_finished(&env, 1).await;
    // A second gateway on the same journal knows the store already spent.
    let app = start_app(
        &env.journal,
        "127.0.0.1:9".parse().unwrap(),
        "enforce",
        STORE_BUDGET,
    );
    let (_, exceeded) = app.budgets.reserve(
        &jackline_gateway::scope::Scope::parse("platform/store:1").unwrap(),
        env.rows()[0].reserved_micros,
        server::now_ms(),
        false,
    );
    assert!(exceeded.is_some());
    let _ = env.app.metrics.render();
}

#[tokio::test]
async fn bad_scopes_and_unknown_paths_are_refused() {
    let env = setup("bad", "shadow", "").await;
    let r = env
        .post(req("hi", false), "platform/a b", "b:1")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let r = env
        .client
        .get(format!("http://{}/admin", env.gateway))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let r = env
        .client
        .get(format!("http://{}/healthz", env.gateway))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
}
