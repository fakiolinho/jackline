//! Secret env vars and mounted `*_FILE` fallbacks (Docker/K8s/Vault Agent style).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::Router;
use jackline_gateway::config::Config;
use jackline_gateway::secrets;
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

type Log = Arc<Mutex<Vec<Option<String>>>>;

async fn fake(State(log): State<Log>, req: Request) -> Response {
    let auth = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    log.lock().unwrap().push(auth);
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
    let dir = std::env::temp_dir().join(format!("jlgw-secrets-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("journal.db")
}

#[test]
fn secret_env_precedence_and_file_errors() {
    let name = format!("JLTEST_SECRET_{}", std::process::id());
    let file_var = format!("{name}_FILE");
    let path = std::env::temp_dir().join(format!("jltest-secret-{}", std::process::id()));
    std::fs::write(&path, "  file-secret\n").unwrap();
    std::env::set_var(&file_var, &path);
    assert_eq!(
        secrets::value(&name).unwrap().as_deref(),
        Some("file-secret")
    );
    std::env::set_var(&name, "env-secret");
    assert_eq!(
        secrets::value(&name).unwrap().as_deref(),
        Some("env-secret")
    );
    std::env::remove_var(&name);
    std::fs::write(&path, "   \n").unwrap();
    assert!(secrets::value(&name).is_err());
    std::fs::remove_file(&path).unwrap();
    assert!(secrets::value(&name).is_err());
    std::env::remove_var(&file_var);
    assert_eq!(secrets::value(&name).unwrap(), None);
    let err = secrets::required(&name).unwrap_err().to_string();
    assert!(err.contains(&name) && err.contains("_FILE"), "{err}");
}

#[tokio::test]
async fn gateway_starts_from_file_backed_provider_gateway_and_admin_secrets() {
    let log: Log = Arc::default();
    let upstream = spawn(
        Router::new()
            .route("/v1/responses", axum::routing::post(fake))
            .with_state(log.clone()),
    )
    .await;
    let tag = format!("{}x{}", std::process::id(), server::now_ms());
    let provider_env = format!("JLTEST_PROVIDER_{tag}");
    let keys_env = format!("JLTEST_KEYS_{tag}");
    let admin_env = format!("JLTEST_ADMIN_{tag}");
    let dir = std::env::temp_dir().join(format!("jlgw-secretfiles-{tag}"));
    std::fs::create_dir_all(&dir).unwrap();
    let provider_file = dir.join("provider");
    let keys_file = dir.join("keys");
    let admin_file = dir.join("admin");
    std::fs::write(&provider_file, "sk-file-provider\n").unwrap();
    std::fs::write(&keys_file, "gw-file-key-a, gw-file-key-b\n").unwrap();
    std::fs::write(&admin_file, "admin-file-secret\n").unwrap();
    std::env::set_var(format!("{provider_env}_FILE"), &provider_file);
    std::env::set_var(format!("{keys_env}_FILE"), &keys_file);
    std::env::set_var(format!("{admin_env}_FILE"), &admin_file);
    let journal = temp_journal("startup");
    let text = format!(
        r#"
        mode = "enforce"
        journal = "{}"
        default_max_output_tokens = 100
        [upstream]
        base_url = "http://{upstream}/v1"
        api_key_env = "{provider_env}"
        [auth]
        keys_env = "{keys_env}"
        [admin]
        key_env = "{admin_env}"
        [prices."gpt-test"]
        input = 1.0
        output = 10.0
        "#,
        journal.toml_path(),
    );
    let app = App::new(Config::parse(&text).unwrap()).await.unwrap();
    let gateway = spawn(server::router(app)).await;
    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://{gateway}/v1/responses"))
        .bearer_auth("gw-file-key-b")
        .json(&json!({
            "model": "gpt-test",
            "input": "hi",
            "stream": false,
            "max_output_tokens": 10
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    assert_eq!(
        log.lock().unwrap().as_slice(),
        &[Some("Bearer sk-file-provider".to_string())]
    );
    let status = client
        .get(format!("http://{gateway}/jackline/v1/admin/status"))
        .bearer_auth("admin-file-secret")
        .send()
        .await
        .unwrap();
    assert_eq!(status.status(), 200);
    let status_json: Value = status.json().await.unwrap();
    assert!(status_json["keys"].as_array().unwrap().len() >= 2);
    for name in [provider_env, keys_env, admin_env] {
        std::env::remove_var(format!("{name}_FILE"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
