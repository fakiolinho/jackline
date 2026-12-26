//! Inline tripwires and the emergency kill switch.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Router;
use jackline_gateway::config::Config;
use jackline_gateway::journal::{Journal, Row};
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

const AGENT_A: &str = "gw-agent-a";
const AGENT_B: &str = "gw-agent-b";
const ADMIN: &str = "admin-secret";
const PROVIDER: &str = "sk-provider";

#[derive(Default)]
struct Seen {
    headers: Vec<HeaderMap>,
}

async fn fake_responses(State(seen): State<Arc<std::sync::Mutex<Seen>>>) -> Response {
    seen.lock().unwrap().headers.push(HeaderMap::new());
    let usage = json!({
        "input_tokens": 1000,
        "input_tokens_details": {"cached_tokens": 400},
        "output_tokens": 50
    });
    jackline_gateway::json_response(
        json!({"id": "r", "status": "completed", "output": [], "usage": usage}),
    )
    .into_response()
}

fn temp_journal(name: &str) -> std::path::PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("jlgw-tw-{}-{name}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("journal.db")
}

struct Env {
    gateway: SocketAddr,
    seen: Arc<std::sync::Mutex<Seen>>,
    journal: std::path::PathBuf,
    client: reqwest::Client,
}

async fn setup(name: &str, mode: &str, top: &str, admin_key: Option<&str>) -> Env {
    let seen = Arc::new(std::sync::Mutex::new(Seen::default()));
    let upstream = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = Router::new()
            .route("/v1/responses", axum::routing::post(fake_responses))
            .with_state(seen.clone());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        addr
    };
    let journal = temp_journal(name);
    let text = format!(
        r#"
        mode = "{mode}"
        journal = "{}"
        default_max_output_tokens = 1000
        {top}
        [upstream]
        base_url = "http://{upstream}/v1"
        [prices."gpt-test"]
        input = 1.0
        cached_input = 0.1
        output = 10.0
        [prices."gpt-other"]
        input = 1.0
        cached_input = 0.1
        output = 10.0
        "#,
        journal.toml_path()
    );
    let app = App::with_scoped_keys_and_admin(
        Config::parse(&text).unwrap(),
        PROVIDER,
        &[
            (AGENT_A, Some("agents/task:a"), Some("run-a")),
            (AGENT_B, Some("agents/task:b"), Some("run-b")),
        ],
        admin_key,
    )
    .await
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = listener.local_addr().unwrap();
    let router = server::router(app);
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Env {
        gateway,
        seen,
        journal,
        client: reqwest::Client::new(),
    }
}

impl Env {
    fn post(&self, key: &str, model: &str, run: &str) -> reqwest::RequestBuilder {
        self.client
            .post(format!("http://{}/v1/responses", self.gateway))
            .bearer_auth(key)
            .json(&json!({
                "model": model,
                "input": "hi",
                "max_output_tokens": 100,
                "stream": false
            }))
            .header("x-jackline-run", run)
    }

    async fn admin(
        &self,
        method: reqwest::Method,
        path: &str,
        key: &str,
        body: Option<Value>,
    ) -> reqwest::Response {
        let mut req = self
            .client
            .request(method, format!("http://{}{path}", self.gateway))
            .bearer_auth(key);
        if let Some(body) = body {
            req = req.json(&body);
        }
        req.send().await.unwrap()
    }

    async fn status(&self) -> Value {
        let r = self
            .admin(
                reqwest::Method::GET,
                "/jackline/v1/admin/status",
                ADMIN,
                None,
            )
            .await;
        assert_eq!(r.status(), 200);
        r.json().await.unwrap()
    }

    fn key_id(&self, status: &Value, scope: &str) -> String {
        status["keys"]
            .as_array()
            .unwrap()
            .iter()
            .find(|k| k["scope"] == scope)
            .unwrap()["key_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn rows(&self) -> Vec<Row> {
        Journal::open_read_only(&self.journal)
            .unwrap()
            .rows_since(0)
            .unwrap()
    }
}

async fn wait_finished(env: &Env, n: usize) -> Vec<Row> {
    for _ in 0..200 {
        let rows = env.rows();
        if rows.len() >= n && rows.iter().all(|r| r.finished_ms.is_some()) {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("calls didn't finish: {:?}", env.rows());
}

#[tokio::test]
async fn an_unapproved_model_suspends_the_key_and_refuses_the_call() {
    let env = setup(
        "model",
        "enforce",
        r#"[tripwires]
allowed_models = ["gpt-test"]
"#,
        Some(ADMIN),
    )
    .await;
    let ok = env.post(AGENT_A, "gpt-test", "a:1").send().await.unwrap();
    assert_eq!(ok.status(), 200);
    let _ = ok.bytes().await;
    wait_finished(&env, 1).await;

    let refused = env.post(AGENT_A, "gpt-other", "a:2").send().await.unwrap();
    assert_eq!(refused.status(), 403);
    let body: Value = refused.json().await.unwrap();
    assert_eq!(body["error"]["type"], "jackline_model_not_allowed");
    assert_eq!(body["error"]["jackline"]["model"], "gpt-other");
    assert_eq!(
        env.seen.lock().unwrap().headers.len(),
        1,
        "provider was not called"
    );

    let status = env.status().await;
    let id_a = env.key_id(&status, "agents/task:a");
    assert_eq!(status["frozen"], false);
    let a = status["keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["scope"] == "agents/task:a")
        .unwrap();
    assert_eq!(a["suspended"], true);
    assert!(a["reason"]
        .as_str()
        .unwrap()
        .contains("unapproved model: gpt-other"));

    // The next call on the suspended key is refused as suspended, without
    // reaching the provider.
    let after = env.post(AGENT_A, "gpt-test", "a:3").send().await.unwrap();
    assert_eq!(after.status(), 403);
    let body: Value = after.json().await.unwrap();
    assert_eq!(body["error"]["type"], "jackline_key_suspended");
    assert_eq!(env.seen.lock().unwrap().headers.len(), 1);
    let rows = wait_finished(&env, 3).await;
    assert_eq!(rows[1].verdict, "refused_unapproved_model");
    assert_eq!(rows[2].verdict, "refused_key_suspended");
    assert_eq!(rows[0].key_id.as_deref(), Some(id_a.as_str()));
    let report = jackline_gateway::report::build(&rows, None, "1d");
    assert_eq!(report["saves"]["enforced"]["unapproved_model_calls"], 1);
    assert_eq!(report["saves"]["enforced"]["suspended_key_calls"], 1);
    assert!(Journal::open_read_only(&env.journal)
        .unwrap()
        .verify()
        .unwrap()
        .is_empty());

    // Another agent key is unaffected, and the admin can resume the first.
    let other = env.post(AGENT_B, "gpt-test", "b:1").send().await.unwrap();
    assert_eq!(other.status(), 200);
    let _ = other.bytes().await;
    let resumed = env
        .admin(
            reqwest::Method::POST,
            &format!("/jackline/v1/admin/keys/{id_a}/resume"),
            ADMIN,
            None,
        )
        .await;
    assert_eq!(resumed.status(), 200);
    let again = env.post(AGENT_A, "gpt-test", "a:4").send().await.unwrap();
    assert_eq!(again.status(), 200);
}

#[tokio::test]
async fn shadow_records_unapproved_model_and_does_not_suspend() {
    let env = setup(
        "model-shadow",
        "shadow",
        r#"[tripwires]
allowed_models = ["gpt-test"]
"#,
        Some(ADMIN),
    )
    .await;
    let r = env.post(AGENT_A, "gpt-other", "a:1").send().await.unwrap();
    assert_eq!(r.status(), 200);
    let _ = r.bytes().await;
    let rows = wait_finished(&env, 1).await;
    assert_eq!(rows[0].verdict, "would_refuse_unapproved_model");
    assert_eq!(env.seen.lock().unwrap().headers.len(), 1);
    let status = env.status().await;
    assert!(status["suspended"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_burn_rate_spike_suspends_the_key_after_settling() {
    let env = setup(
        "burn",
        "enforce",
        r#"[tripwires]
burn_rate_usd_per_minute = 0.001
window_seconds = 60
"#,
        Some(ADMIN),
    )
    .await;
    // The fake call costs $0.00114 (1140 micros), above the 1000-micros/min limit.
    let r = env.post(AGENT_A, "gpt-test", "a:1").send().await.unwrap();
    assert_eq!(r.status(), 200);
    let _ = r.bytes().await;
    wait_finished(&env, 1).await;
    let mut status = env.status().await;
    for _ in 0..100 {
        if status["suspended"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        status = env.status().await;
    }
    let suspensions = status["suspended"].as_array().unwrap();
    assert_eq!(suspensions.len(), 1);
    assert!(suspensions[0]["reason"]
        .as_str()
        .unwrap()
        .contains("burn rate exceeded"));
    let refused = env.post(AGENT_A, "gpt-test", "a:2").send().await.unwrap();
    assert_eq!(refused.status(), 403);
    assert_eq!(
        refused.json::<Value>().await.unwrap()["error"]["type"],
        "jackline_key_suspended"
    );
    assert_eq!(env.seen.lock().unwrap().headers.len(), 1);
    // Key B's spend window is separate.
    let other = env.post(AGENT_B, "gpt-test", "b:1").send().await.unwrap();
    assert_eq!(other.status(), 200);
}

#[tokio::test]
async fn kill_switch_freezes_and_unfreezes_the_whole_gateway() {
    let env = setup("freeze", "enforce", "", Some(ADMIN)).await;
    // Wrong admin key is refused; the agent key cannot use the controls API.
    let wrong = env
        .admin(
            reqwest::Method::POST,
            "/jackline/v1/admin/freeze",
            "wrong",
            None,
        )
        .await;
    assert_eq!(wrong.status(), 401);
    let agent = env
        .admin(
            reqwest::Method::POST,
            "/jackline/v1/admin/freeze",
            AGENT_A,
            None,
        )
        .await;
    assert_eq!(agent.status(), 401);

    let frozen = env
        .admin(
            reqwest::Method::POST,
            "/jackline/v1/admin/freeze",
            ADMIN,
            Some(json!({"reason": "incident 42"})),
        )
        .await;
    assert_eq!(frozen.status(), 200);
    let status = frozen.json::<Value>().await.unwrap();
    assert_eq!(status["frozen"], true);
    assert_eq!(status["frozen_reason"], "incident 42");

    let refused = env.post(AGENT_A, "gpt-test", "a:1").send().await.unwrap();
    assert_eq!(refused.status(), 403);
    let body: Value = refused.json().await.unwrap();
    assert_eq!(body["error"]["type"], "jackline_gateway_frozen");
    assert_eq!(body["error"]["jackline"]["reason"], "incident 42");
    assert!(env.seen.lock().unwrap().headers.is_empty());
    let rows = wait_finished(&env, 1).await;
    assert_eq!(rows[0].verdict, "refused_gateway_frozen");

    // A restarted gateway on the same journal is still frozen.
    let app = App::with_scoped_keys_and_admin(
        Config::parse(&format!(
            r#"
            mode = "enforce"
            journal = "{}"
            [upstream]
            base_url = "http://127.0.0.1:9/v1"
            [prices."gpt-test"]
            input = 1.0
            cached_input = 0.1
            output = 10.0
            "#,
            env.journal.toml_path()
        ))
        .unwrap(),
        PROVIDER,
        &[
            (AGENT_A, Some("agents/task:a"), Some("run-a")),
            (AGENT_B, Some("agents/task:b"), Some("run-b")),
        ],
        Some(ADMIN),
    )
    .await
    .unwrap();
    assert_eq!(
        app.status_json()["frozen_reason"],
        "incident 42",
        "the freeze survives a restart"
    );

    let unfrozen = env
        .admin(
            reqwest::Method::POST,
            "/jackline/v1/admin/unfreeze",
            ADMIN,
            None,
        )
        .await;
    assert_eq!(unfrozen.status(), 200);
    assert_eq!(unfrozen.json::<Value>().await.unwrap()["frozen"], false);
    let ok = env.post(AGENT_A, "gpt-test", "a:2").send().await.unwrap();
    assert_eq!(ok.status(), 200);
}

#[tokio::test]
async fn admin_can_suspend_and_resume_one_key() {
    let env = setup("suspend", "enforce", "", Some(ADMIN)).await;
    let status = env.status().await;
    let id_a = env.key_id(&status, "agents/task:a");
    let refused_unknown = env
        .admin(
            reqwest::Method::POST,
            "/jackline/v1/admin/keys/not-a-key/suspend",
            ADMIN,
            None,
        )
        .await;
    assert_eq!(refused_unknown.status(), 404);

    let r = env
        .admin(
            reqwest::Method::POST,
            &format!("/jackline/v1/admin/keys/{id_a}/suspend"),
            ADMIN,
            Some(json!({"reason": "stolen laptop"})),
        )
        .await;
    assert_eq!(r.status(), 200);
    let status = r.json::<Value>().await.unwrap();
    assert_eq!(status["suspended"][0]["key_id"], id_a);
    assert_eq!(status["suspended"][0]["reason"], "stolen laptop");

    let a = env.post(AGENT_A, "gpt-test", "a:1").send().await.unwrap();
    assert_eq!(a.status(), 403);
    assert_eq!(
        a.json::<Value>().await.unwrap()["error"]["type"],
        "jackline_key_suspended"
    );
    let b = env.post(AGENT_B, "gpt-test", "b:1").send().await.unwrap();
    assert_eq!(b.status(), 200);

    let r = env
        .admin(
            reqwest::Method::POST,
            &format!("/jackline/v1/admin/keys/{id_a}/resume"),
            ADMIN,
            None,
        )
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        env.post(AGENT_A, "gpt-test", "a:2")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

#[tokio::test]
async fn admin_api_is_disabled_without_an_admin_key() {
    let env = setup("no-admin", "enforce", "", None).await;
    let r = env
        .admin(
            reqwest::Method::GET,
            "/jackline/v1/admin/status",
            ADMIN,
            None,
        )
        .await;
    assert_eq!(r.status(), 503);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "admin_disabled"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kill_cli_freezes_the_gateway_and_shows_status() {
    let env = setup("cli", "enforce", "", Some(ADMIN)).await;
    let bin = env!("CARGO_BIN_EXE_jackline-gateway");
    let url = format!("http://{}", env.gateway);
    let run = |args: &[&str]| {
        std::process::Command::new(bin)
            .args(args)
            .env("JACKLINE_ADMIN_KEY", ADMIN)
            .output()
            .unwrap()
    };
    let out = run(&["kill", "--url", &url, "status"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("agents/task:a"), "{text}");

    let out = run(&["kill", "--url", &url, "freeze", "--reason", "cli incident"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(env.status().await["frozen_reason"], "cli incident");

    let out = run(&["kill", "--url", &url, "unfreeze"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(env.status().await["frozen"], false);
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
