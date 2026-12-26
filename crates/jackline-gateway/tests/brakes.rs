//! Optional upstream brake hooks: OpenAI spend limits and Anthropic API key
//! deactivation, triggered by the gateway kill switch and tripwires.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use jackline_gateway::config::Config;
use jackline_gateway::journal::Journal;
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

const AGENT_A: &str = "gw-agent-a";
const AGENT_B: &str = "gw-agent-b";
const ADMIN: &str = "admin-secret";
const PROVIDER: &str = "sk-provider";

#[derive(Debug, Clone)]
struct Record {
    method: String,
    path: String,
    authorization: Option<String>,
    anthropic_version: Option<String>,
    body: Value,
}

#[derive(Default)]
struct AdminState {
    openai: Mutex<HashMap<String, u64>>,
    anthropic: Mutex<HashMap<String, String>>,
    requests: Mutex<Vec<Record>>,
    fail: AtomicBool,
}

impl AdminState {
    fn openai_limit(&self, key: &str) -> Option<u64> {
        self.openai.lock().unwrap().get(key).copied()
    }
    fn anthropic_status(&self, key: &str) -> Option<String> {
        self.anthropic.lock().unwrap().get(key).cloned()
    }
    fn requests(&self) -> Vec<Record> {
        self.requests.lock().unwrap().clone()
    }
}

fn spend_limit_body(id: &str, amount: u64) -> Value {
    json!({
        "object": format!("{id}.spend_limit"),
        "threshold_amount": amount,
        "currency": "USD",
        "interval": "month",
        "enforcement": {"status": "enforcing"}
    })
}

async fn fake_admin(State(state): State<Arc<AdminState>>, req: axum::extract::Request) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let headers = req.headers().clone();
    let body_bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
    state.requests.lock().unwrap().push(Record {
        method: method.to_string(),
        path: path.clone(),
        authorization: headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
        anthropic_version: headers
            .get("anthropic-version")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
        body: body.clone(),
    });
    if state.fail.load(Ordering::Relaxed) {
        return (StatusCode::INTERNAL_SERVER_ERROR, "upstream down").into_response();
    }
    if let Some(rest) = path.strip_prefix("/v1/organization/projects/") {
        if let Some(project) = rest.strip_suffix("/spend_limit") {
            return spend_limit(&state, method, project, body);
        }
    }
    if path == "/v1/organization/spend_limit" {
        return spend_limit(&state, method, "organization", body);
    }
    if let Some(id) = path.strip_prefix("/v1/organizations/api_keys/") {
        return match method {
            Method::GET => match state.anthropic_status(id) {
                Some(status) => jackline_gateway::json_response(json!({
                    "id": id, "type": "api_key", "status": status
                }))
                .into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            },
            Method::POST => {
                let status = body["status"].as_str().unwrap_or("").to_string();
                state
                    .anthropic
                    .lock()
                    .unwrap()
                    .insert(id.to_string(), status.clone());
                jackline_gateway::json_response(
                    json!({"id": id, "type": "api_key", "status": status}),
                )
                .into_response()
            }
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        };
    }
    StatusCode::NOT_FOUND.into_response()
}

fn spend_limit(state: &AdminState, method: Method, key: &str, body: Value) -> Response {
    match method {
        Method::GET => match state.openai_limit(key) {
            Some(amount) => {
                jackline_gateway::json_response(spend_limit_body(key, amount)).into_response()
            }
            None => StatusCode::NOT_FOUND.into_response(),
        },
        Method::POST => {
            let amount = body["threshold_amount"]
                .as_u64()
                .unwrap_or_else(|| panic!("threshold_amount missing: {body}"));
            state.openai.lock().unwrap().insert(key.to_string(), amount);
            jackline_gateway::json_response(spend_limit_body(key, amount)).into_response()
        }
        Method::DELETE => {
            state.openai.lock().unwrap().remove(key);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

fn temp_journal(name: &str) -> std::path::PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("jlgw-brake-{}-{name}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("journal.db")
}

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

async fn fake_responses() -> Response {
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

struct Env {
    gateway: SocketAddr,
    journal: std::path::PathBuf,
    admin_state: Arc<AdminState>,
    client: reqwest::Client,
}

struct Fixture {
    config: String,
    journal: std::path::PathBuf,
    admin_state: Arc<AdminState>,
    admin_url: String,
    oa_env: String,
    an_env: String,
}

async fn fixture(name: &str, config_extra: &str) -> Fixture {
    static ENV_N: AtomicUsize = AtomicUsize::new(0);
    let n = ENV_N.fetch_add(1, Ordering::Relaxed);
    let oa_env = format!("JLTEST_BRAKE_OPENAI_KEY_{n}");
    let an_env = format!("JLTEST_BRAKE_ANTHROPIC_KEY_{n}");
    std::env::set_var(&oa_env, "oa-admin-secret");
    std::env::set_var(&an_env, "an-admin-secret");

    let admin_state = Arc::new(AdminState::default());
    admin_state
        .openai
        .lock()
        .unwrap()
        .insert("proj_default".into(), 5000);
    admin_state
        .openai
        .lock()
        .unwrap()
        .insert("proj_a".into(), 5000);
    admin_state
        .anthropic
        .lock()
        .unwrap()
        .insert("apikey_default".into(), "active".into());
    admin_state
        .anthropic
        .lock()
        .unwrap()
        .insert("apikey_agent_a".into(), "active".into());

    let admin_url = format!(
        "http://{}",
        spawn(
            Router::new()
                .fallback(fake_admin)
                .with_state(admin_state.clone())
        )
        .await
    );
    let upstream =
        spawn(Router::new().route("/v1/responses", axum::routing::post(fake_responses))).await;
    let journal = temp_journal(name);
    let config = format!(
        r#"
        mode = "enforce"
        journal = "{}"
        default_max_output_tokens = 1000
        {config_extra}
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
    Fixture {
        config,
        journal,
        admin_state,
        admin_url,
        oa_env,
        an_env,
    }
}

async fn start(f: &Fixture) -> SocketAddr {
    let app = App::with_scoped_keys_and_admin(
        Config::parse(&f.config).unwrap(),
        PROVIDER,
        &[
            (AGENT_A, Some("agents/task:a"), Some("run-a")),
            (AGENT_B, Some("agents/task:b"), Some("run-b")),
        ],
        Some(ADMIN),
    )
    .await
    .unwrap();
    spawn(server::router(app)).await
}

fn key_id(key: &str) -> String {
    blake3::hash(key.as_bytes()).to_hex()[..16].to_string()
}

impl Env {
    async fn admin(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> reqwest::Response {
        let mut req = self
            .client
            .request(method, format!("http://{}{path}", self.gateway))
            .bearer_auth(ADMIN);
        if let Some(body) = body {
            req = req.json(&body);
        }
        req.send().await.unwrap()
    }
    async fn status(&self) -> Value {
        let r = self
            .admin(reqwest::Method::GET, "/jackline/v1/admin/status", None)
            .await;
        assert_eq!(r.status(), 200);
        r.json().await.unwrap()
    }
    async fn post(&self, key: &str, model: &str, run: &str) -> reqwest::Response {
        self.client
            .post(format!("http://{}/v1/responses", self.gateway))
            .bearer_auth(key)
            .header("x-jackline-run", run)
            .json(&json!({
                "model": model,
                "input": "hi",
                "max_output_tokens": 100,
                "stream": false
            }))
            .send()
            .await
            .unwrap()
    }
}

async fn wait_for<F: Fn() -> bool>(what: &str, f: F) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

fn brake_configs(f: &Fixture, project: &str, api_key: &str, extra: &str) -> String {
    format!(
        r#"
        [brakes.openai]
        base_url = "{admin}/v1"
        admin_key_env = "{oa}"
        project_id = "{project}"
        threshold_cents = 1
        timeout_seconds = 2

        [brakes.anthropic]
        base_url = "{admin}"
        admin_key_env = "{an}"
        api_version = "2026-10-21"
        api_key_id = "{api_key}"
        timeout_seconds = 2
        {extra}
        "#,
        admin = f.admin_url,
        oa = f.oa_env,
        an = f.an_env,
    )
}

#[tokio::test]
async fn freeze_trips_both_upstreams_and_unfreeze_restores_them_across_restart() {
    let f = fixture("freeze", "").await;
    let config_extra = brake_configs(&f, "proj_default", "apikey_default", "");
    let config = format!("{}\n{config_extra}", f.config);
    let f = Fixture { config, ..f };
    let gateway = start(&f).await;
    let env = Env {
        gateway,
        journal: f.journal.clone(),
        admin_state: f.admin_state.clone(),
        client: reqwest::Client::new(),
    };

    let r = env
        .admin(
            reqwest::Method::POST,
            "/jackline/v1/admin/freeze",
            Some(json!({"reason": "incident"})),
        )
        .await;
    assert_eq!(r.status(), 200);
    let status: Value = r.json().await.unwrap();
    assert_eq!(status["frozen"], true);
    let results = status["brake_results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert!(results.iter().all(|r| r["ok"] == true), "{results:?}");
    assert_eq!(env.admin_state.openai_limit("proj_default"), Some(1));
    assert_eq!(
        env.admin_state
            .anthropic_status("apikey_default")
            .as_deref(),
        Some("inactive")
    );

    let requests = env.admin_state.requests();
    let oa_get = requests
        .iter()
        .find(|r| {
            r.method == "GET" && r.path == "/v1/organization/projects/proj_default/spend_limit"
        })
        .unwrap();
    assert_eq!(
        oa_get.authorization.as_deref(),
        Some("Bearer oa-admin-secret")
    );
    let oa_post = requests
        .iter()
        .find(|r| {
            r.method == "POST" && r.path == "/v1/organization/projects/proj_default/spend_limit"
        })
        .unwrap();
    assert_eq!(
        oa_post.body,
        json!({"threshold_amount": 1, "currency": "USD", "interval": "month"})
    );
    let an_post = requests
        .iter()
        .find(|r| r.method == "POST" && r.path == "/v1/organizations/api_keys/apikey_default")
        .unwrap();
    assert_eq!(
        an_post.authorization.as_deref(),
        Some("Bearer an-admin-secret")
    );
    assert_eq!(an_post.anthropic_version.as_deref(), Some("2026-10-21"));
    assert_eq!(an_post.body, json!({"status": "inactive"}));

    let status = env.status().await;
    let active = status["brakes"]["active"].as_array().unwrap();
    assert_eq!(active.len(), 2);
    let active_anthropic = active
        .iter()
        .find(|r| r["provider"] == "anthropic")
        .unwrap();
    assert_eq!(active_anthropic["sources"], json!(["freeze"]));
    assert_eq!(active_anthropic["previous"], json!({"status": "active"}));
    let active_openai = active.iter().find(|r| r["provider"] == "openai").unwrap();
    assert_eq!(active_openai["previous"], json!({"threshold_amount": 5000}));

    // A restarted gateway on the same journal still knows what to restore.
    let gateway2 = start(&f).await;
    let env2 = Env {
        gateway: gateway2,
        journal: f.journal.clone(),
        admin_state: f.admin_state.clone(),
        client: reqwest::Client::new(),
    };
    assert_eq!(
        env2.status().await["brakes"]["active"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let r = env2
        .admin(reqwest::Method::POST, "/jackline/v1/admin/unfreeze", None)
        .await;
    assert_eq!(r.status(), 200);
    let status: Value = r.json().await.unwrap();
    assert_eq!(status["frozen"], false);
    let results = status["brake_results"].as_array().unwrap();
    assert!(results.iter().all(|r| r["ok"] == true), "{results:?}");
    assert_eq!(env.admin_state.openai_limit("proj_default"), Some(5000));
    assert_eq!(
        env.admin_state
            .anthropic_status("apikey_default")
            .as_deref(),
        Some("active")
    );
    assert!(env2.status().await["brakes"]["active"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(Journal::open_read_only(&env.journal)
        .unwrap()
        .verify()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn suspending_one_key_brakes_only_its_mapped_targets_and_resume_restores() {
    let f = fixture("mapped", "").await;
    let extra = format!(
        r#"
        [brakes.openai]
        base_url = "{admin}/v1"
        admin_key_env = "{oa}"
        project_id = "proj_default"
        threshold_cents = 1
        timeout_seconds = 2

        [[brakes.openai.keys]]
        gateway_key_id = "{kid}"
        project_id = "proj_a"

        [brakes.anthropic]
        base_url = "{admin}"
        admin_key_env = "{an}"
        api_key_id = "apikey_default"
        timeout_seconds = 2

        [[brakes.anthropic.keys]]
        gateway_key_id = "{kid}"
        api_key_id = "apikey_agent_a"
        "#,
        admin = f.admin_url,
        oa = f.oa_env,
        an = f.an_env,
        kid = key_id(AGENT_A),
    );
    let config = format!("{}\n{extra}", f.config);
    let f = Fixture { config, ..f };
    let gateway = start(&f).await;
    let env = Env {
        gateway,
        journal: f.journal.clone(),
        admin_state: f.admin_state.clone(),
        client: reqwest::Client::new(),
    };
    let kid = key_id(AGENT_A);

    let r = env
        .admin(
            reqwest::Method::POST,
            &format!("/jackline/v1/admin/keys/{kid}/suspend"),
            Some(json!({"reason": "stolen laptop"})),
        )
        .await;
    assert_eq!(r.status(), 200);
    let status: Value = r.json().await.unwrap();
    let results = status["brake_results"].as_array().unwrap();
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(results.iter().all(|r| r["ok"] == true), "{results:?}");
    assert_eq!(env.admin_state.openai_limit("proj_a"), Some(1));
    assert_eq!(env.admin_state.openai_limit("proj_default"), Some(5000));
    assert_eq!(
        env.admin_state
            .anthropic_status("apikey_agent_a")
            .as_deref(),
        Some("inactive")
    );
    assert_eq!(
        env.admin_state
            .anthropic_status("apikey_default")
            .as_deref(),
        Some("active")
    );
    let active = env.status().await;
    for row in active["brakes"]["active"].as_array().unwrap() {
        assert_eq!(row["sources"], json!([format!("key:{kid}")]));
    }

    let r = env
        .admin(
            reqwest::Method::POST,
            &format!("/jackline/v1/admin/keys/{kid}/resume"),
            None,
        )
        .await;
    assert_eq!(r.status(), 200);
    let results: Value = r.json().await.unwrap();
    assert!(results["brake_results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["ok"] == true));
    assert_eq!(env.admin_state.openai_limit("proj_a"), Some(5000));
    assert_eq!(
        env.admin_state
            .anthropic_status("apikey_agent_a")
            .as_deref(),
        Some("active")
    );
    assert!(env.status().await["brakes"]["active"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn an_unapproved_model_trips_the_mapped_upstream_key_in_the_background() {
    let f = fixture("auto-model", "").await;
    let kid = key_id(AGENT_A);
    let extra = format!(
        r#"
        [tripwires]
        allowed_models = ["gpt-test"]

        [brakes.anthropic]
        base_url = "{admin}"
        admin_key_env = "{an}"
        timeout_seconds = 2

        [[brakes.anthropic.keys]]
        gateway_key_id = "{kid}"
        api_key_id = "apikey_agent_a"
        "#,
        admin = f.admin_url,
        an = f.an_env,
    );
    let config = format!("{}\n{extra}", f.config);
    let f = Fixture { config, ..f };
    let gateway = start(&f).await;
    let env = Env {
        gateway,
        journal: f.journal.clone(),
        admin_state: f.admin_state.clone(),
        client: reqwest::Client::new(),
    };

    let r = env.post(AGENT_A, "gpt-other", "a:1").await;
    assert_eq!(r.status(), 403);
    let state = env.admin_state.clone();
    wait_for("anthropic key deactivation", || {
        state.anthropic_status("apikey_agent_a").as_deref() == Some("inactive")
    })
    .await;
    let status = env.status().await;
    let active = status["brakes"]["active"].as_array().unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0]["provider"], "anthropic");
    assert_eq!(active[0]["sources"], json!([format!("key:{kid}")]));
    // The provider key wasn't touched until the brake, and the local key is suspended.
    assert_eq!(
        env.admin_state
            .anthropic_status("apikey_default")
            .as_deref(),
        Some("active")
    );
    let refused = env.post(AGENT_A, "gpt-test", "a:2").await;
    assert_eq!(refused.status(), 403);

    // Resuming restores the upstream key.
    let r = env
        .admin(
            reqwest::Method::POST,
            &format!("/jackline/v1/admin/keys/{kid}/resume"),
            None,
        )
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(
        env.admin_state
            .anthropic_status("apikey_agent_a")
            .as_deref(),
        Some("active")
    );
}

#[tokio::test]
async fn a_burn_rate_suspension_also_trips_the_mapped_brake() {
    let f = fixture("auto-burn", "").await;
    let kid = key_id(AGENT_A);
    let extra = format!(
        r#"
        [tripwires]
        burn_rate_usd_per_minute = 0.001
        window_seconds = 60

        [brakes.anthropic]
        base_url = "{admin}"
        admin_key_env = "{an}"
        timeout_seconds = 2

        [[brakes.anthropic.keys]]
        gateway_key_id = "{kid}"
        api_key_id = "apikey_agent_a"
        "#,
        admin = f.admin_url,
        an = f.an_env,
    );
    let config = format!("{}\n{extra}", f.config);
    let f = Fixture { config, ..f };
    let gateway = start(&f).await;
    let env = Env {
        gateway,
        journal: f.journal.clone(),
        admin_state: f.admin_state.clone(),
        client: reqwest::Client::new(),
    };
    let r = env.post(AGENT_A, "gpt-test", "a:1").await;
    assert_eq!(r.status(), 200);
    let _ = r.bytes().await;
    let state = env.admin_state.clone();
    wait_for("anthropic key deactivation after burn rate", || {
        state.anthropic_status("apikey_agent_a").as_deref() == Some("inactive")
    })
    .await;
}

#[tokio::test]
async fn upstream_failures_never_block_local_freeze_or_unfreeze() {
    let f = fixture("fail", "").await;
    f.admin_state.fail.store(true, Ordering::Relaxed);
    let config_extra = brake_configs(&f, "proj_default", "apikey_default", "");
    let config = format!("{}\n{config_extra}", f.config);
    let f = Fixture { config, ..f };
    let gateway = start(&f).await;
    let env = Env {
        gateway,
        journal: f.journal.clone(),
        admin_state: f.admin_state.clone(),
        client: reqwest::Client::new(),
    };
    let r = env
        .admin(
            reqwest::Method::POST,
            "/jackline/v1/admin/freeze",
            Some(json!({"reason": "incident"})),
        )
        .await;
    assert_eq!(r.status(), 200);
    let status: Value = r.json().await.unwrap();
    assert_eq!(status["frozen"], true);
    assert!(status["brake_results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["ok"] == false));
    assert!(status["brakes"]["active"].as_array().unwrap().is_empty());
    let refused = env.post(AGENT_A, "gpt-test", "a:1").await;
    assert_eq!(refused.status(), 403);

    let r = env
        .admin(reqwest::Method::POST, "/jackline/v1/admin/unfreeze", None)
        .await;
    assert_eq!(r.status(), 200);
    assert_eq!(r.json::<Value>().await.unwrap()["frozen"], false);
}

#[tokio::test]
async fn a_limit_that_did_not_exist_is_deleted_on_restore() {
    let f = fixture("absent", "").await;
    f.admin_state.openai.lock().unwrap().remove("proj_default");
    let config_extra = brake_configs(&f, "proj_default", "apikey_default", "");
    let config = format!("{}\n{config_extra}", f.config);
    let f = Fixture { config, ..f };
    let gateway = start(&f).await;
    let client = reqwest::Client::new();
    let r = client
        .post(format!("http://{gateway}/jackline/v1/admin/freeze"))
        .bearer_auth(ADMIN)
        .json(&json!({"reason": "incident"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let status: Value = r.json().await.unwrap();
    assert!(
        status["brake_results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["ok"] == true),
        "{status}"
    );
    assert_eq!(f.admin_state.openai_limit("proj_default"), Some(1));
    let row = status["brakes"]["active"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["provider"] == "openai")
        .unwrap()
        .clone();
    assert_eq!(row["previous"], json!({"absent": true}));
    let r = client
        .post(format!("http://{gateway}/jackline/v1/admin/unfreeze"))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(f.admin_state.openai_limit("proj_default"), None);
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
