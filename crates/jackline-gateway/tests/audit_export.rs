//! `jackline-gateway audit export`: policy versions, admin audit actions,
//! window filtering, journal verification and text output.

use std::net::SocketAddr;
use std::process::Command;

use axum::Router;
use jackline_gateway::config::Config;
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

#[tokio::test]
async fn audit_export_includes_policy_and_admin_actions_in_window() {
    let tag = format!("{}-{}", std::process::id(), server::now_ms());
    let dir = std::env::temp_dir().join(format!("jlgw-audit-export-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("journal.db");
    let config_path = dir.join("jackline.toml");
    let text = format!(
        r#"
        mode = "enforce"
        journal = "{}"
        default_max_output_tokens = 100
        [upstream]
        base_url = "http://127.0.0.1:9/v1"
        api_key_env = "UNUSED_KEY"
        [policy.support]
        allow_tools = ["refund_order"]
        [prices."gpt-test"]
        input = 1.0
        output = 10.0
        "#,
        journal.toml_path(),
    );
    std::fs::write(&config_path, &text).unwrap();
    let config = Config::parse(&text).unwrap();
    let policy_version = config.policy_version.clone();
    let before = server::now_ms().saturating_sub(1000);
    let app = App::with_keys_and_admin(config, "sk", None, &["gw"], "admin")
        .await
        .unwrap();
    let addr = spawn(server::router(app)).await;
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    for path in ["/jackline/v1/admin/freeze", "/jackline/v1/admin/unfreeze"] {
        let response = client
            .post(format!("{base}{path}"))
            .bearer_auth("admin")
            .json(&json!({"reason": "audit drill"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
    }
    let after = server::now_ms().saturating_add(1000);
    let bin = env!("CARGO_BIN_EXE_jackline-gateway");
    let run = |args: &[String]| Command::new(bin).args(args).output().unwrap();

    let json_out = run(&[
        "audit".into(),
        "export".into(),
        "--config".into(),
        config_path.display().to_string(),
        "--journal".into(),
        journal.display().to_string(),
        "--from".into(),
        before.to_string(),
        "--to".into(),
        after.to_string(),
        "--json".into(),
    ]);
    assert!(
        json_out.status.success(),
        "{}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let exported: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(exported["type"], "jackline-audit-evidence/1");
    assert_eq!(exported["version"], 1);
    assert_eq!(exported["journal"]["intact"], true);
    assert_eq!(exported["current_policy_version"], policy_version.as_str());
    let versions = exported["policy_versions"].as_array().unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0]["version"], policy_version.as_str());
    let actions = exported["admin_audit"].as_array().unwrap();
    assert_eq!(exported["counts"]["admin_audit"], actions.len());
    assert_eq!(exported["counts"]["policy_versions"], versions.len());
    let policy_load = actions
        .iter()
        .find(|a| a["action"] == "policy.load")
        .expect("policy.load in audit export");
    assert_eq!(policy_load["actor"], "gateway");
    assert_eq!(policy_load["role"], "system");
    assert_eq!(policy_load["target"], policy_version.as_str());
    let freeze = actions
        .iter()
        .find(|a| a["action"] == "gateway.freeze")
        .expect("gateway.freeze in audit export");
    assert_eq!(freeze["actor"], "admin");
    assert_eq!(freeze["role"], "admin");
    assert_eq!(freeze["target"], "gateway");
    assert_eq!(freeze["detail"], "audit drill");
    assert!(actions.iter().any(|a| a["action"] == "gateway.unfreeze"));

    // A window with no entries exports empty lists but still verifies the journal.
    let empty_out = run(&[
        "audit".into(),
        "export".into(),
        "--config".into(),
        config_path.display().to_string(),
        "--journal".into(),
        journal.display().to_string(),
        "--from".into(),
        "1".into(),
        "--to".into(),
        "2".into(),
        "--json".into(),
    ]);
    assert!(empty_out.status.success());
    let empty: Value = serde_json::from_slice(&empty_out.stdout).unwrap();
    assert_eq!(empty["counts"]["policy_versions"], 0);
    assert_eq!(empty["counts"]["admin_audit"], 0);
    assert_eq!(empty["journal"]["intact"], true);
    assert_eq!(empty["policy_versions"], json!([]));

    // Text output names the window, policy versions and admin actions.
    let text_out = run(&[
        "audit".into(),
        "export".into(),
        "--config".into(),
        config_path.display().to_string(),
        "--journal".into(),
        journal.display().to_string(),
        "--from".into(),
        before.to_string(),
        "--to".into(),
        after.to_string(),
    ]);
    assert!(
        text_out.status.success(),
        "{}",
        String::from_utf8_lossy(&text_out.stderr)
    );
    let report = String::from_utf8_lossy(&text_out.stdout);
    assert!(report.contains("Jackline audit evidence"));
    assert!(report.contains("Policy versions in window: 1"));
    assert!(report.contains("gateway.freeze"));
    assert!(report.contains("audit drill"));

    // JSONL output is one SIEM-ready JSON object per line.
    let jsonl_out = run(&[
        "audit".into(),
        "export".into(),
        "--config".into(),
        config_path.display().to_string(),
        "--journal".into(),
        journal.display().to_string(),
        "--from".into(),
        before.to_string(),
        "--to".into(),
        after.to_string(),
        "--jsonl".into(),
    ]);
    assert!(
        jsonl_out.status.success(),
        "{}",
        String::from_utf8_lossy(&jsonl_out.stderr)
    );
    let lines: Vec<Value> = String::from_utf8_lossy(&jsonl_out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(lines.iter().any(|e| e["type"] == "jackline.audit"
        && e["kind"] == "policy_version"
        && e["policy_version"] == policy_version.as_str()));
    assert!(lines.iter().any(|e| e["type"] == "jackline.audit"
        && e["kind"] == "admin_action"
        && e["action"] == "gateway.freeze"
        && e["actor"] == "admin"));
    assert!(lines.iter().all(|e| e["journal_intact"] == true));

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
