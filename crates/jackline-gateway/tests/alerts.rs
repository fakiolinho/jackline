//! Outbound alert webhooks for refused calls and tripwires.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Router;
use jackline_gateway::alerts::{webhook_signature, AlertService};
use jackline_gateway::config::{AlertsConfig, Config};
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

type Log = Arc<Mutex<Vec<(Option<String>, String, Value)>>>;

async fn hook(
    State(log): State<Log>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> impl IntoResponse {
    let raw = String::from_utf8_lossy(&body).into_owned();
    let value: Value = serde_json::from_slice(&body).expect("alert body is JSON");
    let signature = headers
        .get("x-jackline-signature")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    log.lock().unwrap().push((signature, raw, value));
    StatusCode::OK
}

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

fn temp_journal(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("jlgw-alerts-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("journal.db")
}

#[tokio::test]
async fn refused_call_and_tripwire_post_signed_alert_webhooks() {
    let log: Log = Arc::default();
    let hook_addr = spawn(
        Router::new()
            .route("/alert", axum::routing::post(hook))
            .with_state(log.clone()),
    )
    .await;
    let secret_env = format!("JLTEST_ALERT_SECRET_{}", std::process::id());
    std::env::set_var(&secret_env, "alert-secret");
    let journal = temp_journal("call-refused");
    let text = format!(
        r#"
        mode = "enforce"
        journal = "{}"
        default_max_output_tokens = 100
        [alerts]
        webhook_url = "http://{hook_addr}/alert"
        webhook_secret_env = "{secret_env}"
        timeout_seconds = 2
        events = ["call_refused", "tripwire"]
        [tripwires]
        allowed_models = ["gpt-allowed"]
        [upstream]
        base_url = "http://127.0.0.1:9/v1"
        [prices."gpt-test"]
        input = 1.0
        output = 10.0
        "#,
        journal.toml_path(),
    );
    let app = App::with_scoped_keys(
        Config::parse(&text).unwrap(),
        "sk-provider",
        &[("gw-key", Some("platform/org:1"), None)],
    )
    .await
    .unwrap();
    let gateway = spawn(server::router(app.clone())).await;
    let response = reqwest::Client::new()
        .post(format!("http://{gateway}/v1/responses"))
        .bearer_auth("gw-key")
        .header("x-jackline-scope", "platform/org:1")
        .header("x-jackline-run", "run-alert-1")
        .json(&json!({
            "model": "gpt-test",
            "input": "private prompt text",
            "stream": false,
            "max_output_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);

    for _ in 0..100 {
        if log.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let events = log.lock().unwrap().clone();
    assert_eq!(
        events.len(),
        2,
        "expected call_refused + tripwire, got {events:?}"
    );
    let names: HashSet<String> = events
        .iter()
        .map(|(_, _, v)| v["event"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        HashSet::from(["call_refused".to_string(), "tripwire".to_string()])
    );
    for (sig, raw, body) in &events {
        let sig = sig.as_deref().expect("signed alert");
        let expected = format!(
            "sha256={}",
            webhook_signature(b"alert-secret", raw.as_bytes())
        );
        assert_eq!(sig, &expected, "bad HMAC signature over alert body");
        assert_eq!(body["type"], "jackline.alert");
        assert_eq!(body["run_id"], "run-alert-1");
        assert_eq!(body["scope"], "platform/org:1");
        assert_eq!(body["verdict"], "refused_unapproved_model");
        assert_eq!(body["status"], 403);
        assert!(body["key_id"].as_str().is_some());
        assert!(body.get("input").is_none() && body.get("output").is_none());
        assert!(!raw.contains("private prompt text"));
    }
    std::env::remove_var(&secret_env);
}

#[test]
fn alerts_config_validates_url_timeout_and_events() {
    let ok: Config = Config::parse(
        r#"
        mode = "enforce"
        journal = "x.db"
        [alerts]
        webhook_url = "https://hooks.example.test/alert"
        events = ["call_refused", "approval_denied"]
        [upstream]
        base_url = "https://api.openai.com/v1"
        "#,
    )
    .unwrap();
    assert_eq!(ok.alerts.events, vec!["call_refused", "approval_denied"]);
    for bad in [
        "[alerts]\nwebhook_url = \"ftp://x\"",
        "[alerts]\nwebhook_url = \"http://x\"\ntimeout_seconds = 0",
        "[alerts]\nwebhook_url = \"http://x\"\nevents = [\"nope\"]",
    ] {
        let text = format!(
            "mode = \"enforce\"\njournal = \"x.db\"\n{bad}\n[upstream]\nbase_url = \"https://api.openai.com/v1\"\n"
        );
        assert!(Config::parse(&text).is_err(), "should reject {bad}");
    }
    // Empty config has no service; a URL builds one.
    assert!(AlertService::from_config(&AlertsConfig::default())
        .unwrap()
        .is_none());
    let cfg = AlertsConfig {
        webhook_url: Some("http://127.0.0.1:9/hook".into()),
        ..AlertsConfig::default()
    };
    assert!(AlertService::from_config(&cfg).unwrap().is_some());
    let slack = Config::parse(
        "mode = \"enforce\"\njournal = \"x.db\"\n[alerts]\nwebhook_url = \"https://hooks.slack.test/x\"\nformat = \"slack\"\n[upstream]\nbase_url = \"https://api.openai.com/v1\"\n",
    )
    .unwrap();
    assert_eq!(
        slack.alerts.format,
        jackline_gateway::config::AlertFormat::Slack
    );
    let teams = Config::parse(
        "mode = \"enforce\"\njournal = \"x.db\"\n[alerts]\nwebhook_url = \"https://hooks.example.test/x\"\nformat = \"teams\"\n[upstream]\nbase_url = \"https://api.openai.com/v1\"\n",
    )
    .unwrap();
    assert_eq!(
        teams.alerts.format,
        jackline_gateway::config::AlertFormat::Teams
    );
    assert!(Config::parse(
        "mode = \"enforce\"\njournal = \"x.db\"\n[alerts]\nwebhook_url = \"https://hooks.example.test/x\"\nformat = \"pager\"\n[upstream]\nbase_url = \"https://api.openai.com/v1\"\n"
    )
    .is_err());
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
