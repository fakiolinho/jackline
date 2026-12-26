//! Short-lived scoped gateway keys issued through the admin API.

use std::net::SocketAddr;
use std::time::Duration;

use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use axum::Router;
use jackline_gateway::config::Config;
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

const MASTER: &str = "gw-master";
const ADMIN: &str = "admin-key";
const PROVIDER: &str = "sk-provider";

async fn fake_responses(req: Request) -> Response {
    let _ = axum::body::to_bytes(req.into_body(), usize::MAX)
        .await
        .unwrap();
    jackline_gateway::json_response(json!({
        "id": "r",
        "status": "completed",
        "output": [],
        "usage": {"input_tokens": 10, "output_tokens": 2}
    }))
    .into_response()
}

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

fn temp_journal(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("jlgw-issued-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("journal.db")
}

async fn setup(name: &str, journal: std::path::PathBuf) -> (SocketAddr, Config) {
    let upstream =
        spawn(Router::new().route("/v1/responses", axum::routing::post(fake_responses))).await;
    let text = format!(
        r#"
        mode = "enforce"
        journal = "{}"
        default_max_output_tokens = 100
        [upstream]
        base_url = "http://{upstream}/v1"
        [prices."gpt-test"]
        input = 1.0
        output = 10.0
        "#,
        journal.toml_path(),
    );
    let config = Config::parse(&text).unwrap();
    let app = App::with_keys_and_admin(config.clone(), PROVIDER, None, &[MASTER], ADMIN)
        .await
        .unwrap();
    let gateway = spawn(server::router(app)).await;
    let _ = name;
    (gateway, config)
}

fn call_request(
    client: &reqwest::Client,
    gateway: SocketAddr,
    key: &str,
) -> reqwest::RequestBuilder {
    client
        .post(format!("http://{gateway}/v1/responses"))
        .bearer_auth(key)
        .header("x-jackline-run", "task-42")
        .json(&json!({
            "model": "gpt-test",
            "input": "hi",
            "stream": false,
            "max_output_tokens": 10
        }))
}

fn body_sig(ok: bool) -> &'static str {
    if ok {
        "completed"
    } else {
        "unexpected"
    }
}

#[tokio::test]
async fn issue_use_persist_expire_and_revoke_short_lived_keys() {
    let journal = temp_journal("lifecycle");
    let (gateway, config) = setup("lifecycle", journal.clone()).await;
    let client = reqwest::Client::new();
    let issue = |body: Value| {
        client
            .post(format!("http://{gateway}/jackline/v1/admin/keys/issue"))
            .bearer_auth(ADMIN)
            .json(&body)
            .send()
    };
    // Admin auth and validation.
    let unauthorized = client
        .post(format!("http://{gateway}/jackline/v1/admin/keys/issue"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthorized.status(), 401);
    assert_eq!(
        issue(json!({"ttl_seconds": 0})).await.unwrap().status(),
        400
    );
    assert_eq!(issue(json!({"scope": 5})).await.unwrap().status(), 400);

    let issued = issue(json!({
        "scope": "platform/org:1/team:2",
        "run": "task-42",
        "ttl_seconds": 60
    }))
    .await
    .unwrap();
    assert_eq!(issued.status(), 200);
    let minted: Value = issued.json().await.unwrap();
    let key = minted["key"].as_str().unwrap().to_string();
    let key_id = minted["key_id"].as_str().unwrap().to_string();
    assert!(key.starts_with("gw-"));
    assert_eq!(minted["scope"], "platform/org:1/team:2");
    assert_eq!(minted["run"], "task-42");
    assert!(minted["key"].as_str().unwrap().len() > 40);

    // The issued key authenticates and carries its scope/run.
    let response = call_request(&client, gateway, &key).send().await.unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    // A header trying to widen the key's scope is refused.
    let widen = call_request(&client, gateway, &key)
        .header("x-jackline-scope", "platform/org:2")
        .send()
        .await
        .unwrap();
    assert!(widen.status() != 200);

    // Status lists metadata but never the secret.
    let status: Value = client
        .get(format!("http://{gateway}/jackline/v1/admin/status"))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let issued_keys = status["issued_keys"].as_array().unwrap();
    let listed = issued_keys
        .iter()
        .find(|k| k["key_id"] == key_id.as_str())
        .expect("issued key listed");
    assert_eq!(listed["scope"], "platform/org:1/team:2");
    assert_eq!(listed["run"], "task-42");
    assert!(!status.to_string().contains(&key));

    // Restart against the same journal keeps honoring the unexpired key.
    let (restarted, _config) = setup("lifecycle-restart", journal.clone()).await;
    let response = call_request(&client, restarted, &key).send().await.unwrap();
    assert_eq!(response.status(), 200, "{}", body_sig(false));

    // Expiry is enforced.
    let short: Value = issue(json!({"ttl_seconds": 1}))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let short_key = short["key"].as_str().unwrap().to_string();
    assert_eq!(
        call_request(&client, gateway, &short_key)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let expired = call_request(&client, gateway, &short_key)
        .send()
        .await
        .unwrap();
    assert_eq!(expired.status(), 401);

    // Revocation is immediate and idempotence errors cleanly.
    let revoked = client
        .post(format!(
            "http://{gateway}/jackline/v1/admin/keys/{key_id}/revoke"
        ))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), 200);
    let body: Value = revoked.json().await.unwrap();
    assert_eq!(body["revoked"], true);
    assert_eq!(
        call_request(&client, gateway, &key)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let again = client
        .post(format!(
            "http://{gateway}/jackline/v1/admin/keys/{key_id}/revoke"
        ))
        .bearer_auth(ADMIN)
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 404);
    // Ensure the config variable was used (silences unused warning in older rustc).
    assert_eq!(config.mode.as_str(), "enforce");
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
