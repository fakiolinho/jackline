//! Named admin keys, RBAC checks, actor attribution and the admin audit log.

use std::net::SocketAddr;

use axum::Router;
use jackline_gateway::config::Config;
use jackline_gateway::journal::Journal;
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

#[tokio::test]
async fn named_admin_roles_actor_attribution_and_audit_log() {
    let tag = format!("{}-{}", std::process::id(), server::now_ms());
    let provider_env = format!("JLTEST_RBAC_PROVIDER_{tag}");
    let gateway_env = format!("JLTEST_RBAC_GATEWAY_{tag}");
    let legacy_env = format!("JLTEST_RBAC_LEGACY_{tag}");
    let viewer_env = format!("JLTEST_RBAC_VIEWER_{tag}");
    let approver_env = format!("JLTEST_RBAC_APPROVER_{tag}");
    let operator_env = format!("JLTEST_RBAC_OPERATOR_{tag}");
    let admin_env = format!("JLTEST_RBAC_ADMIN_{tag}");
    let unnamed_env = format!("JLTEST_RBAC_UNNAMED_{tag}");
    std::env::set_var(&provider_env, "sk-test");
    std::env::set_var(&gateway_env, "gw-test");
    std::env::remove_var(&legacy_env);
    std::env::set_var(&viewer_env, "viewer-secret");
    std::env::set_var(&approver_env, "approver-secret");
    std::env::set_var(&operator_env, "operator-secret");
    std::env::set_var(&admin_env, "admin-secret");
    std::env::set_var(&unnamed_env, "unnamed-secret");

    let dir = std::env::temp_dir().join(format!("jlgw-admin-rbac-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("journal.db");
    let text = format!(
        r#"
        mode = "enforce"
        journal = "{}"
        default_max_output_tokens = 100
        [upstream]
        base_url = "http://127.0.0.1:9/v1"
        api_key_env = "{provider_env}"
        [auth]
        keys = [{{ env = "{gateway_env}", scope = "agents/test" }}]
        [admin]
        key_env = "{legacy_env}"
        [[admin.keys]]
        env = "{viewer_env}"
        role = "viewer"
        name = "alice"
        [[admin.keys]]
        env = "{approver_env}"
        role = "approver"
        name = "bob"
        [[admin.keys]]
        env = "{operator_env}"
        role = "operator"
        name = "carol"
        [[admin.keys]]
        env = "{admin_env}"
        role = "admin"
        name = "dana"
        [[admin.keys]]
        env = "{unnamed_env}"
        role = "operator"
        [prices."gpt-test"]
        input = 1.0
        output = 10.0
        "#,
        journal.toml_path(),
    );
    let app = App::new(Config::parse(&text).unwrap()).await.unwrap();
    let addr = spawn(server::router(app)).await;
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let get = |path: &str, key: &str| client.get(format!("{base}{path}")).bearer_auth(key).send();
    let post = |path: &str, key: &str, body: Value| {
        client
            .post(format!("{base}{path}"))
            .bearer_auth(key)
            .json(&body)
            .send()
    };

    // Authentication is required and wrong keys are refused.
    assert_eq!(
        client
            .get(format!("{base}/jackline/v1/admin/status"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        get("/jackline/v1/admin/status", "wrong")
            .await
            .unwrap()
            .status(),
        401
    );

    // Viewer can read status and audit, but cannot operate.
    assert_eq!(
        get("/jackline/v1/admin/status", "viewer-secret")
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        get("/jackline/v1/admin/audit", "viewer-secret")
            .await
            .unwrap()
            .status(),
        200
    );
    let denied = post("/jackline/v1/admin/freeze", "viewer-secret", json!({}))
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let denied: Value = denied.json().await.unwrap();
    assert_eq!(denied["error"]["code"], "admin_forbidden");

    // Operator can freeze/unfreeze and issue/revoke keys, but cannot approve.
    let frozen = post(
        "/jackline/v1/admin/freeze",
        "operator-secret",
        json!({"reason": "rbac drill"}),
    )
    .await
    .unwrap();
    assert_eq!(frozen.status(), 200);
    assert_eq!(
        post("/jackline/v1/admin/unfreeze", "operator-secret", json!({}))
            .await
            .unwrap()
            .status(),
        200
    );
    let issued: Value = post(
        "/jackline/v1/admin/keys/issue",
        "operator-secret",
        json!({"scope": "agents/test/team:1", "ttl_seconds": 60}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    let key_id = issued["key_id"].as_str().unwrap().to_string();
    assert_eq!(
        post(
            &format!("/jackline/v1/admin/keys/{key_id}/revoke"),
            "operator-secret",
            json!({})
        )
        .await
        .unwrap()
        .status(),
        200
    );
    assert_eq!(
        post(
            "/jackline/v1/admin/approvals/missing/approve",
            "operator-secret",
            json!({})
        )
        .await
        .unwrap()
        .status(),
        403
    );
    // The unnamed operator key gets a deterministic derived actor name.
    assert_eq!(
        post(
            "/jackline/v1/admin/freeze",
            "unnamed-secret",
            json!({"reason": "unnamed drill"})
        )
        .await
        .unwrap()
        .status(),
        200
    );
    assert_eq!(
        post("/jackline/v1/admin/unfreeze", "unnamed-secret", json!({}))
            .await
            .unwrap()
            .status(),
        200
    );

    // Approver can read and decide approvals, but cannot operate controls.
    assert_eq!(
        get("/jackline/v1/admin/approvals", "approver-secret")
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        post("/jackline/v1/admin/freeze", "approver-secret", json!({}))
            .await
            .unwrap()
            .status(),
        403
    );
    // Named keys cannot claim another actor in the decision body.
    let spoof = post(
        "/jackline/v1/admin/approvals/missing/approve",
        "approver-secret",
        json!({"by": "someone-else"}),
    )
    .await
    .unwrap();
    assert_eq!(spoof.status(), 400);
    let spoof: Value = spoof.json().await.unwrap();
    assert_eq!(spoof["error"]["code"], "invalid_decision");
    // Matching or omitted by reaches the journal lookup (no pending approval).
    assert_eq!(
        post(
            "/jackline/v1/admin/approvals/missing/approve",
            "approver-secret",
            json!({"by": "bob", "reason": "ok"})
        )
        .await
        .unwrap()
        .status(),
        404
    );
    assert_eq!(
        post(
            "/jackline/v1/admin/approvals/missing/approve",
            "approver-secret",
            json!({})
        )
        .await
        .unwrap()
        .status(),
        404
    );

    // Admin has every capability.
    assert_eq!(
        post("/jackline/v1/admin/freeze", "admin-secret", json!({}))
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        post("/jackline/v1/admin/unfreeze", "admin-secret", json!({}))
            .await
            .unwrap()
            .status(),
        200
    );

    // Audit entries carry the authenticated actor, role, action and target.
    let audit: Value = get("/jackline/v1/admin/audit?limit=100", "viewer-secret")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries = audit["entries"].as_array().unwrap();
    let find = |action: &str, actor: &str| {
        entries
            .iter()
            .find(|e| e["action"] == action && e["actor"] == actor)
            .unwrap_or_else(|| panic!("missing audit action={action} actor={actor}: {entries:?}"))
    };
    let freeze = find("gateway.freeze", "carol");
    assert_eq!(freeze["role"], "operator");
    assert_eq!(freeze["target"], "gateway");
    assert_eq!(freeze["detail"], "rbac drill");
    assert_eq!(find("gateway.unfreeze", "carol")["role"], "operator");
    let issued_entry = find("key.issue", "carol");
    assert_eq!(issued_entry["target"], key_id.as_str());
    assert!(issued_entry["detail"]
        .as_str()
        .unwrap()
        .contains("scope=agents/test/team:1"));
    let revoked = find("key.revoke", "carol");
    assert_eq!(revoked["target"], key_id.as_str());
    let unnamed = entries
        .iter()
        .find(|e| e["action"] == "gateway.freeze" && e["detail"] == "unnamed drill")
        .unwrap();
    assert!(unnamed["actor"].as_str().unwrap().starts_with("admin-"));
    assert_eq!(unnamed["role"], "operator");
    assert_eq!(find("gateway.freeze", "dana")["role"], "admin");

    // Audit log is persisted in the journal and survives another read.
    let rows = Journal::open_read_only(&journal)
        .unwrap()
        .admin_audit(100)
        .unwrap();
    assert!(rows
        .iter()
        .any(|r| r.action == "gateway.freeze" && r.actor == "carol"));

    for name in [
        provider_env,
        gateway_env,
        viewer_env,
        approver_env,
        operator_env,
        admin_env,
        unnamed_env,
    ] {
        std::env::remove_var(name);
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
