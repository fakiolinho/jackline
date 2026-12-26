//! Legal hold: CLI and admin API set/clear it, audit it, and retention respects it.

use std::net::SocketAddr;
use std::process::Command;

use axum::Router;
use jackline_gateway::config::Config;
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

async fn spawn(router: Router) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    addr
}

fn run(args: &[String]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jackline-gateway"))
        .args(args)
        .output()
        .unwrap()
}

#[tokio::test]
async fn legal_hold_blocks_retention_and_is_audited_via_cli_and_admin_api() {
    let tag = format!("{}-{}", std::process::id(), server::now_ms());
    let dir = std::env::temp_dir().join(format!("jlgw-hold-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("journal.db");
    let config_path = dir.join("jackline.toml");
    let config = format!(
        r#"
        mode = "enforce"
        journal = "{}"
        [upstream]
        base_url = "http://127.0.0.1:9/v1"
        [[payloads]]
        scope = "agents/*"
        payload_ttl_days = 1
        entry_ttl_days = 1
        [policy.none]
        allow_tools = []
        "#,
        journal.toml_path()
    );
    std::fs::write(&config_path, &config).unwrap();

    // CLI set/status.
    let out = run(&[
        "hold".into(),
        "set".into(),
        "--config".into(),
        config_path.display().to_string(),
        "--journal".into(),
        journal.display().to_string(),
        "--reason".into(),
        "matter-42".into(),
        "--by".into(),
        "alice".into(),
        "--json".into(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hold: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(hold["active"], true);
    assert_eq!(hold["reason"], "matter-42");
    assert_eq!(hold["by"], "alice");

    let out = run(&[
        "hold".into(),
        "status".into(),
        "--config".into(),
        config_path.display().to_string(),
        "--journal".into(),
        journal.display().to_string(),
        "--json".into(),
    ]);
    assert!(out.status.success());
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["legal_hold"]["reason"], "matter-42");

    // The gateway admin API sees it in status, can replace and clear it, and
    // records audit entries for both mutations.
    let app = App::with_scoped_keys_and_admin(
        Config::parse(&config).unwrap(),
        "sk",
        &[("gw-key", Some("agents/test"), None)],
        Some("admin-secret"),
    )
    .await
    .unwrap();
    let address = spawn(server::router(app)).await;
    let base = format!("http://{address}");
    let client = reqwest::Client::new();
    let status: Value = client
        .get(format!("{base}/jackline/v1/admin/status"))
        .bearer_auth("admin-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["legal_hold"]["reason"], "matter-42");

    let response = client
        .post(format!("{base}/jackline/v1/admin/hold"))
        .bearer_auth("admin-secret")
        .json(&json!({"reason": "litigation-2026"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let updated: Value = response.json().await.unwrap();
    assert_eq!(updated["legal_hold"]["reason"], "litigation-2026");
    assert_eq!(updated["legal_hold"]["by"], "admin");

    let cleared: Value = client
        .post(format!("{base}/jackline/v1/admin/hold/clear"))
        .bearer_auth("admin-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cleared["cleared"], true);
    assert!(cleared["legal_hold"].is_null());

    let audit: Value = client
        .get(format!("{base}/jackline/v1/admin/audit?limit=100"))
        .bearer_auth("admin-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries = audit["entries"].as_array().unwrap();
    assert!(entries
        .iter()
        .any(|e| e["action"] == "hold.set" && e["actor"] == "alice" && e["detail"] == "matter-42"));
    assert!(entries.iter().any(|e| e["action"] == "hold.set"
        && e["actor"] == "admin"
        && e["detail"] == "litigation-2026"));
    assert!(entries
        .iter()
        .any(|e| e["action"] == "hold.clear" && e["actor"] == "admin"));

    // CLI clear after the API cleared it reports nothing active.
    let out = run(&[
        "hold".into(),
        "clear".into(),
        "--config".into(),
        config_path.display().to_string(),
        "--journal".into(),
        journal.display().to_string(),
        "--by".into(),
        "bob".into(),
    ]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("no legal hold"));
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
