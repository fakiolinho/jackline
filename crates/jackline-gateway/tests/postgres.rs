//! Two gateways sharing a budget through PostgreSQL. Runs when
//! JACKLINE_TEST_POSTGRES_URL is set (as on Linux CI).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::Router;
use jackline_gateway::config::Config;
use jackline_gateway::journal::Journal;
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

const KEY: &str = "gw-pg-key";
const PROVIDER_KEY: &str = "sk-pg-provider";

async fn provider(State(log): State<Arc<Mutex<Vec<Value>>>>, req: Request) -> Response {
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    log.lock().unwrap().push(body);
    jackline_gateway::json_response(json!({
        "id": "r",
        "status": "completed",
        "output": [],
        "usage": {"input_tokens": 10, "output_tokens": 5}
    }))
    .into_response()
}

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

#[tokio::test]
async fn two_gateways_share_a_budget_through_postgres() {
    let Ok(url) = std::env::var("JACKLINE_TEST_POSTGRES_URL") else {
        return;
    };
    // SAFETY: this file has one test, and the variable is unique to it.
    unsafe { std::env::set_var("JLTEST_POSTGRES_URL", &url) };
    let log: Arc<Mutex<Vec<Value>>> = Arc::default();
    let upstream = spawn(Router::new().fallback(provider).with_state(log.clone())).await;
    let prefix = format!("jltest-pg-{}-{}", std::process::id(), server::now_ms());
    let mut gateways = Vec::new();
    let mut journals = Vec::new();
    for node in ["a", "b"] {
        let dir = std::env::temp_dir().join(format!("jlgw-pg-{}-{node}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let journal = dir.join("journal.db");
        let text = format!(
            r#"
            mode = "enforce"
            journal = "{}"
            [upstream]
            base_url = "http://{upstream}/v1"
            [budget_store]
            kind = "postgres"
            url_env = "JLTEST_POSTGRES_URL"
            key_prefix = "{prefix}"
            on_error = "closed"
            [prices."gpt-test"]
            input = 1.0
            output = 10.0
            [[budget]]
            scope = "agents/pg:*"
            calls_per_minute = 3
            "#,
            journal.toml_path()
        );
        let app = App::with_keys(Config::parse(&text).unwrap(), PROVIDER_KEY, None, &[KEY])
            .await
            .unwrap();
        gateways.push(spawn(server::router(app)).await);
        journals.push(journal);
    }
    let client = reqwest::Client::new();
    let call = |gateway: SocketAddr| {
        let client = client.clone();
        async move {
            let r = client
                .post(format!("http://{gateway}/v1/responses"))
                .bearer_auth(KEY)
                .header("x-jackline-scope", "agents/pg:conversation")
                .json(&json!({
                    "model": "gpt-test",
                    "input": "hi",
                    "max_output_tokens": 10
                }))
                .send()
                .await
                .unwrap();
            let status = r.status().as_u16();
            let body: Value = r.json().await.unwrap_or(Value::Null);
            (status, body)
        }
    };
    assert_eq!(call(gateways[0]).await.0, 200);
    assert_eq!(call(gateways[1]).await.0, 200);
    assert_eq!(call(gateways[0]).await.0, 200);
    let (status, body) = call(gateways[1]).await;
    assert_eq!(status, 429, "{body}");
    assert_eq!(body["error"]["type"], "jackline_rate_limited");
    assert_eq!(log.lock().unwrap().len(), 3);

    tokio::time::sleep(Duration::from_millis(150)).await;
    let mut total = 0usize;
    let mut used = 0usize;
    for path in &journals {
        let j = Journal::open_read_only(path).unwrap();
        assert!(j.verify().unwrap().is_empty());
        let rows = j.rows_since(0).unwrap();
        total += rows.len();
        if !rows.is_empty() {
            used += 1;
        }
    }
    assert_eq!(total, 4, "three allowed calls plus one refused");
    assert_eq!(used, 2, "each gateway writes its own journal");
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
