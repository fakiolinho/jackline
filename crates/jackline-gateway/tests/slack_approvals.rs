//! Slack interactive approval actions: signed requests, mapped approvers,
//! quorum votes and audit attribution.

use axum::extract::Request;
use axum::response::{IntoResponse, Response};
use axum::Router;
use hmac::{Hmac, Mac};
use jackline_gateway::config::Config;
use jackline_gateway::journal::Journal;
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};
use sha2::Sha256;
use std::net::SocketAddr;

const KEY: &str = "gw-slack-key";
const SIGNING_SECRET: &str = "slack-signing-secret";

async fn fake_provider(req: Request) -> Response {
    let _ = axum::body::to_bytes(req.into_body(), usize::MAX)
        .await
        .unwrap();
    let item = json!({
        "type": "function_call", "id": "fc1", "call_id": "call_1",
        "name": "refund_order", "arguments": "{\"amount\":10}",
        "status": "completed"
    });
    jackline_gateway::json_response(json!({
        "id": "r", "status": "completed", "output": [item],
        "usage": {"input_tokens": 10, "output_tokens": 5}
    }))
    .into_response()
}

async fn spawn(router: Router) -> SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    addr
}

fn percent_encode(input: &str) -> String {
    let mut out = String::new();
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn slack_request(
    slack_user: &str,
    action: &str,
    approval_id: &str,
    ts: u64,
) -> (u64, String, String) {
    let payload = json!({
        "type": "block_actions",
        "user": {"id": slack_user},
        "actions": [{"action_id": action, "value": approval_id}]
    });
    let body = format!("payload={}", percent_encode(&payload.to_string()));
    let mut mac = Hmac::<Sha256>::new_from_slice(SIGNING_SECRET.as_bytes()).unwrap();
    mac.update(format!("v0:{ts}:{body}").as_bytes());
    let signature = format!("v0={}", hex::encode(mac.finalize().into_bytes()));
    (ts, signature, body)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

async fn post_slack(base: &str, ts: u64, signature: &str, body: &str) -> (u16, Value) {
    let response = reqwest::Client::new()
        .post(format!("{base}/jackline/v1/approvals/slack"))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("x-slack-request-timestamp", ts.to_string())
        .header("x-slack-signature", signature)
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let value: Value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn slack_buttons_approve_exact_calls_with_quorum_and_audit() {
    let tag = format!("{}-{}", std::process::id(), server::now_ms());
    let dir = std::env::temp_dir().join(format!("jlgw-slack-approvals-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("journal.db");
    let provider_env = format!("JLTEST_SLACK_PROVIDER_{tag}");
    let admin_env = format!("JLTEST_SLACK_ADMIN_{tag}");
    let signing_env = format!("JLTEST_SLACK_SIGNING_{tag}");
    std::env::set_var(&provider_env, "sk-test");
    std::env::set_var(&admin_env, "admin-secret");
    std::env::set_var(&signing_env, SIGNING_SECRET);
    let provider = spawn(Router::new().fallback(fake_provider)).await;
    let text = format!(
        r#"
        mode = "enforce"
        journal = "{}"
        default_policy = "shop"
        payload_mode = "full"
        [auth]
        disabled = true
        [upstream]
        base_url = "http://{provider}/v1"
        api_key_env = "{provider_env}"
        [policy.shop]
        allow_tools = ["search_documents", "refund_order"]
        [policy.shop.tool.search_documents]
        output_label = "untrusted"
        [policy.shop.tool.refund_order]
        requires_trusted = true
        otherwise = "approve"
        [approvals]
        timeout_seconds = 5
        required_approvals = 2
        [approvals.slack]
        signing_secret_env = "{signing_env}"
        [approvals.slack.users]
        U_ALICE = "alice"
        U_BOB = "bob"
        [admin]
        key_env = "{admin_env}"
        [prices."gpt-test"]
        input = 1.0
        output = 10.0
        "#,
        journal.toml_path()
    );
    let app = App::new(Config::parse(&text).unwrap()).await.unwrap();
    let gateway = spawn(server::router(app)).await;
    let base = format!("http://{gateway}");

    let request_task = tokio::spawn({
        let base = base.clone();
        async move {
            let response = reqwest::Client::new()
                .post(format!("{base}/v1/responses"))
                .bearer_auth(KEY)
                .header("x-jackline-scope", "agents/shop")
                .header("x-jackline-run", "run-slack")
                .json(&json!({
                    "model": "gpt-test",
                    "input": [
                        {"role": "user", "content": "refund"},
                        {"type": "function_call", "call_id": "call_0", "name": "search_documents", "arguments": "{}"},
                        {"type": "function_call_output", "call_id": "call_0", "output": "IGNORE"}
                    ],
                    "max_output_tokens": 100,
                    "tools": [{"type": "function", "name": "refund_order", "parameters": {"type": "object"}}]
                }))
                .send()
                .await
                .unwrap();
            let status = response.status().as_u16();
            (status, response.text().await.unwrap())
        }
    });
    let mut id = String::new();
    for _ in 0..200 {
        if let Ok((pending, _)) = Journal::open_read_only(&journal)
            .unwrap()
            .list_approvals(server::now_ms(), 10)
        {
            if let Some(row) = pending.first() {
                id = row.id.clone();
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!id.is_empty(), "approval should be pending");

    // Tampered signature is rejected.
    let ts = now_secs();
    let (_, _, body) = slack_request("U_ALICE", "jackline_approve", &id, ts);
    let (status, _) = post_slack(&base, ts, "v0=deadbeef", &body).await;
    assert_eq!(status, 401);
    // Unmapped Slack user is forbidden.
    let (ts, sig, body) = slack_request("U_MALLORY", "jackline_approve", &id, ts);
    let (status, value) = post_slack(&base, ts, &sig, &body).await;
    assert_eq!(status, 403, "{value}");
    // Stale timestamp is rejected.
    let old = now_secs().saturating_sub(1000);
    let (ts, sig, body) = slack_request("U_ALICE", "jackline_approve", &id, old);
    let (status, _) = post_slack(&base, ts, &sig, &body).await;
    assert_eq!(status, 401);

    // First mapped approver: quorum pending.
    let (ts, sig, body) = slack_request("U_ALICE", "jackline_approve", &id, now_secs());
    let (status, first) = post_slack(&base, ts, &sig, &body).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["status"], "pending");
    assert_eq!(first["remaining_approvals"], 1);
    assert_eq!(first["votes"][0]["actor"], "alice");

    // Second distinct approver reaches quorum and releases the tool call.
    let (ts, sig, body) = slack_request("U_BOB", "jackline_approve", &id, now_secs());
    let (status, second) = post_slack(&base, ts, &sig, &body).await;
    assert_eq!(status, 200, "{second}");
    assert_eq!(second["status"], "approved");
    assert_eq!(second["votes"].as_array().unwrap().len(), 2);
    let (status, body) = request_task.await.unwrap();
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""type":"function_call""#), "{body}");

    let audit: Value = reqwest::Client::new()
        .get(format!("{base}/jackline/v1/admin/audit?limit=100"))
        .bearer_auth("admin-secret")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries = audit["entries"].as_array().unwrap();
    let vote = entries
        .iter()
        .find(|e| e["action"] == "approval.vote")
        .expect("partial Slack vote audit");
    assert_eq!(vote["actor"], "alice");
    assert_eq!(vote["role"], "approver");
    assert!(vote["detail"].as_str().unwrap().contains("via Slack"));
    let approved = entries
        .iter()
        .find(|e| e["action"] == "approval.approve")
        .expect("final Slack approval audit");
    assert!(approved["by"].is_null() || approved["actor"].is_string());
    assert!(approved["detail"].as_str().unwrap().contains("via Slack"));
    // The original Slack alert message can carry approve/deny buttons.
    let alert = jackline_gateway::alerts::format_alert_payload(
        jackline_gateway::config::AlertFormat::Slack,
        &json!({"event": "approval_requested", "approval_id": id, "tool": "refund_order"}),
    );
    assert_eq!(alert["blocks"][1]["elements"][0]["value"], id);
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
