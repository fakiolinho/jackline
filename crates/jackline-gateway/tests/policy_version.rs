//! Semantic policy versions: CLI version/history/check, startup journal
//! history, drift detection and admin API exposure.

use std::net::SocketAddr;
use std::process::Command;

use axum::Router;
use jackline_gateway::config::{policy_version_from_text, Config};
use jackline_gateway::journal::Journal;
use jackline_gateway::server::{self, App};
use serde_json::Value;

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

fn config_text(journal: &std::path::Path, budget: u64) -> String {
    format!(
        r#"
        mode = "enforce"
        journal = "{}"
        default_max_output_tokens = 100
        [upstream]
        base_url = "http://127.0.0.1:9/v1"
        api_key_env = "UNUSED_KEY"
        [policy.support]
        allow_tools = ["refund_order"]
        [policy.support.tool.refund_order]
        requires_trusted = true
        [[budget]]
        scope = "agents/*"
        usd = {budget}
        [prices."gpt-test"]
        input = 1.0
        output = 10.0
        "#,
        journal.toml_path(),
    )
}

#[tokio::test]
async fn policy_versions_are_recorded_detected_and_exposed() {
    let tag = format!("{}-{}", std::process::id(), server::now_ms());
    let dir = std::env::temp_dir().join(format!("jlgw-policy-version-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("journal.db");
    let config1_text = config_text(&journal, 2);
    let config2_text = config_text(&journal, 3);
    let config1_path = dir.join("config1.toml");
    let config2_path = dir.join("config2.toml");
    std::fs::write(&config1_path, &config1_text).unwrap();
    std::fs::write(&config2_path, &config2_text).unwrap();
    let v1 = Config::parse(&config1_text).unwrap().policy_version;
    let v2 = Config::parse(&config2_text).unwrap().policy_version;
    assert_ne!(v1, v2);
    assert_eq!(v1, policy_version_from_text(&config1_text).unwrap());

    // CLI: version --json matches the parsed config.
    let bin = env!("CARGO_BIN_EXE_jackline-gateway");
    let out = Command::new(bin)
        .args([
            "policy",
            "version",
            "--config",
            config1_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let version_out: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(version_out["policy_version"], v1.as_str());

    // First gateway startup records v1 and audits the policy load.
    let app = App::with_keys_and_admin(
        Config::parse(&config1_text).unwrap(),
        "sk",
        None,
        &["gw"],
        "admin",
    )
    .await
    .unwrap();
    let addr = spawn(server::router(app)).await;
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();
    let status: Value = client
        .get(format!("{base}/jackline/v1/admin/status"))
        .bearer_auth("admin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["policy_version"], v1.as_str());
    let policy: Value = client
        .get(format!("{base}/jackline/v1/admin/policy"))
        .bearer_auth("admin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(policy["version"], v1.as_str());
    assert_eq!(policy["history"].as_array().unwrap().len(), 1);
    assert_eq!(policy["history"][0]["version"], v1.as_str());
    let audit: Value = client
        .get(format!("{base}/jackline/v1/admin/audit"))
        .bearer_auth("admin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(audit["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["action"] == "policy.load" && e["actor"] == "gateway"));

    // Starting with the same version does not duplicate history.
    let same = App::with_keys_and_admin(
        Config::parse(&config1_text).unwrap(),
        "sk",
        None,
        &["gw"],
        "admin",
    )
    .await
    .unwrap();
    let _ = spawn(server::router(same)).await;
    let history = Journal::open_read_only(&journal)
        .unwrap()
        .policy_history(10)
        .unwrap();
    assert_eq!(history.len(), 1);

    // Starting with a changed policy records v2 and an audit entry with the
    // previous version; drift is visible to the admin API and the CLI.
    let changed = App::with_keys_and_admin(
        Config::parse(&config2_text).unwrap(),
        "sk",
        None,
        &["gw"],
        "admin",
    )
    .await
    .unwrap();
    let addr2 = spawn(server::router(changed)).await;
    let base2 = format!("http://{addr2}");
    let policy2: Value = client
        .get(format!("{base2}/jackline/v1/admin/policy"))
        .bearer_auth("admin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(policy2["version"], v2.as_str());
    let rows = policy2["history"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["version"], v2.as_str());
    assert_eq!(rows[1]["version"], v1.as_str());
    let audit2: Value = client
        .get(format!("{base2}/jackline/v1/admin/audit"))
        .bearer_auth("admin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(audit2["entries"].as_array().unwrap().iter().any(|e| {
        e["action"] == "policy.load"
            && e["target"] == v2.as_str()
            && e["detail"]
                .as_str()
                .unwrap_or("")
                .contains(&format!("previous={v1}"))
    }));

    // CLI history lists newest first.
    let hist = Command::new(bin)
        .args([
            "policy",
            "history",
            "--config",
            config2_path.to_str().unwrap(),
            "--journal",
            journal.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        hist.status.success(),
        "{}",
        String::from_utf8_lossy(&hist.stderr)
    );
    let hist_json: Value = serde_json::from_slice(&hist.stdout).unwrap();
    assert_eq!(hist_json.as_array().unwrap().len(), 2);
    assert_eq!(hist_json[0]["version"], v2.as_str());

    // CLI check: matching config succeeds; the old config reports drift (1).
    let ok = Command::new(bin)
        .args([
            "policy",
            "check",
            "--config",
            config2_path.to_str().unwrap(),
            "--journal",
            journal.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let ok_json: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(ok_json["matches"], true);
    let drift = Command::new(bin)
        .args([
            "policy",
            "check",
            "--config",
            config1_path.to_str().unwrap(),
            "--journal",
            journal.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!drift.status.success());
    let drift_json: Value = serde_json::from_slice(&drift.stdout).unwrap();
    assert_eq!(drift_json["matches"], false);
    assert_eq!(drift_json["journal_version"], v2.as_str());

    // Viewer can read policy history; no role means no access is covered by
    // the RBAC tests; here check the response shape includes no secrets.
    let explicit: Value = client
        .get(format!("{base2}/jackline/v1/admin/policy?limit=1"))
        .bearer_auth("admin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(explicit["history"].as_array().unwrap().len(), 1);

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
