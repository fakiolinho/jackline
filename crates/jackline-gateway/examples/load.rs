//! Load test: what the gateway adds to a call.
//!
//! Starts a fake provider that answers at once, and a gateway in front of it
//! with a journal on local disk and budgets in memory (or Redis with
//! `JACKLINE_TEST_REDIS_URL`, or PostgreSQL with
//! `JACKLINE_TEST_POSTGRES_URL`). Sends Responses calls at a fixed rate, JSON
//! and streamed, and prints:
//!
//! - the gateway's own time before forwarding (`overhead_us` in the journal):
//!   auth, the budget reservation, the policy, the journal write;
//! - end-to-end latency through the gateway, and straight to the provider,
//!   and the difference.
//!
//!   cargo run --release -p jackline-gateway --example load -- 200 20
//!
//! Arguments: requests per second (default 200), seconds (default 20).

use std::time::{Duration, Instant};

use axum::body::Body;
use axum::response::{IntoResponse, Response};
use axum::Router;
use jackline_gateway::config::Config;
use jackline_gateway::journal::Journal;
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

async fn provider(body: axum::body::Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap_or_default();
    let usage = json!({"input_tokens": 200, "output_tokens": 20});
    if v["stream"] == json!(true) {
        let events = [
            json!({"type": "response.created"}),
            json!({"type": "response.output_text.delta", "delta": "hello"}),
            json!({"type": "response.completed", "response": {"status": "completed", "usage": usage}}),
        ];
        let text: String = events
            .iter()
            .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
            .collect();
        return Response::builder()
            .header("content-type", "text/event-stream")
            .body(Body::from(text))
            .unwrap();
    }
    jackline_gateway::json_response(json!({"status": "completed", "output": [{"type": "message", "content": [{"type": "output_text", "text": "hello"}]}], "usage": usage})).into_response()
}

async fn spawn(router: Router) -> std::net::SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    addr
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() as f64 - 1.0) * p).round() as usize]
}

fn line(name: &str, mut v: Vec<f64>) -> String {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    format!(
        "| {name} | {} | {:.2} | {:.2} | {:.2} |",
        v.len(),
        pct(&v, 0.5),
        pct(&v, 0.95),
        pct(&v, 0.99)
    )
}

/// Send `rate` calls a second for `secs` seconds to `url`; latencies in ms.
async fn drive(
    client: &reqwest::Client,
    url: &str,
    key: Option<&str>,
    rate: u64,
    secs: u64,
    stream: bool,
) -> Vec<f64> {
    let total = rate * secs;
    let gap = Duration::from_secs_f64(1.0 / rate as f64);
    let mut handles = Vec::with_capacity(total as usize);
    let start = Instant::now();
    for i in 0..total {
        let at = start + gap * i as u32;
        tokio::time::sleep_until(at.into()).await;
        let (client, url, key) = (client.clone(), url.to_string(), key.map(str::to_string));
        handles.push(tokio::spawn(async move {
            let t = Instant::now();
            let mut r = client
                .post(&url)
                .header("x-jackline-scope", format!("load/task:{}", i % 50))
                .json(&json!({"model": "gpt-test", "input": "Say hello.", "max_output_tokens": 50, "stream": stream}));
            if let Some(k) = key {
                r = r.bearer_auth(k);
            }
            let resp = r.send().await.ok()?;
            let ok = resp.status().is_success();
            let _ = resp.bytes().await.ok()?;
            ok.then(|| t.elapsed().as_secs_f64() * 1000.0)
        }));
    }
    let mut out = Vec::new();
    for h in handles {
        if let Ok(Some(ms)) = h.await {
            out.push(ms);
        }
    }
    out
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let rate: u64 = args.get(1).and_then(|a| a.parse().ok()).unwrap_or(200);
    let secs: u64 = args.get(2).and_then(|a| a.parse().ok()).unwrap_or(20);
    let redis = std::env::var("JACKLINE_TEST_REDIS_URL").ok();
    let postgres = std::env::var("JACKLINE_TEST_POSTGRES_URL").ok();

    let upstream = spawn(Router::new().fallback(provider)).await;
    let dir = std::env::temp_dir().join(format!("jlgw-load-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("journal.db");
    let (store, store_label) = if let Some(url) = &redis {
        std::env::set_var("JACKLINE_REDIS_URL", url);
        (
            format!(
                "[budget_store]\nkind = \"redis\"\nkey_prefix = \"jlload-{}\"",
                std::process::id()
            ),
            "Redis",
        )
    } else if let Some(url) = &postgres {
        std::env::set_var("JACKLINE_POSTGRES_URL", url);
        (
            format!(
                "[budget_store]\nkind = \"postgres\"\nkey_prefix = \"jlload-{}\"",
                std::process::id()
            ),
            "PostgreSQL",
        )
    } else {
        (String::new(), "memory")
    };
    let config = format!(
        r#"
        mode = "enforce"
        journal = "{}"
        [upstream]
        base_url = "http://{upstream}/v1"
        {store}
        [prices."gpt-test"]
        input = 1.0
        output = 10.0
        [[budget]]
        scope = "load"
        usd_per_day = 100000.0
        [[budget]]
        scope = "load/task:*"
        usd = 10000.0
        steps = 1000000
        "#,
        journal.display()
    );
    let app = App::with_keys(Config::parse(&config).unwrap(), "sk", None, &["k"])
        .await
        .unwrap();
    let gateway = spawn(server::router(app)).await;
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(256)
        .build()
        .unwrap();

    let through = format!("http://{gateway}/v1/responses");
    let direct = format!("http://{upstream}/v1/responses");
    // Warm up both paths.
    let _ = drive(&client, &through, Some("k"), 50, 1, false).await;
    let _ = drive(&client, &direct, None, 50, 1, false).await;

    let mut rows = Vec::new();
    for stream in [false, true] {
        let kind = if stream { "streamed" } else { "JSON" };
        let d = drive(&client, &direct, None, rate, secs, stream).await;
        let g = drive(&client, &through, Some("k"), rate, secs, stream).await;
        let (mut ds, mut gs) = (d.clone(), g.clone());
        ds.sort_by(|a, b| a.partial_cmp(b).unwrap());
        gs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        rows.push(line(&format!("{kind}, straight to the provider"), d));
        rows.push(line(&format!("{kind}, through the gateway"), g));
        rows.push(format!(
            "| {kind}, difference | | {:.2} | {:.2} | {:.2} |",
            pct(&gs, 0.5) - pct(&ds, 0.5),
            pct(&gs, 0.95) - pct(&ds, 0.95),
            pct(&gs, 0.99) - pct(&ds, 0.99)
        ));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let overhead: Vec<f64> = Journal::open_read_only(&journal)
        .unwrap()
        .rows_since(0)
        .unwrap()
        .iter()
        .map(|r| r.overhead_us as f64 / 1000.0)
        .collect();

    println!(
        "Gateway latency: {rate} calls/s for {secs} s, journal on local disk, budgets in {store_label}\n"
    );
    println!("| | Calls | p50 ms | p95 ms | p99 ms |\n|---|---:|---:|---:|---:|");
    println!("{}", line("Gateway time before forwarding", overhead));
    for r in rows {
        println!("{r}");
    }
}
