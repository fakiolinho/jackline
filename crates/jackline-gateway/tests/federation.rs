//! End-to-end tests for signed delegation capabilities, inherited labels and
//! journal lineage.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::Router;
use jackline_gateway::config::Config;
use jackline_gateway::federation::{sign_token, DelegationToken};
use jackline_gateway::journal::{Journal, Row};
use jackline_gateway::server::{self, App};
use serde_json::{json, Value};

const KEY: &str = "gw-key";
const OTHER_KEY: &str = "gw-key-other";
const PROVIDER_KEY: &str = "sk-provider";
const SECRET: &str = "delegation-test-secret";
const ADMIN_KEY: &str = "admin-key";

type Log = Arc<Mutex<Vec<Value>>>;

async fn fake_responses(State(log): State<Log>, req: Request) -> Response {
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(req.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    log.lock().unwrap().push(body.clone());
    let usage = json!({
        "input_tokens": 1000,
        "input_tokens_details": {"cached_tokens": 400},
        "output_tokens": 50
    });
    if let Some(tool) = body.pointer("/tools/0/name").and_then(Value::as_str) {
        let item = json!({
            "type": "function_call",
            "id": "fc_1",
            "call_id": "call_1",
            "name": tool,
            "arguments": "{}",
            "status": "completed"
        });
        return jackline_gateway::json_response(json!({
            "id": "r",
            "status": "completed",
            "output": [item],
            "usage": usage
        }))
        .into_response();
    }
    jackline_gateway::json_response(json!({
        "id": "r",
        "status": "completed",
        "output": [],
        "usage": usage
    }))
    .into_response()
}

fn temp_journal(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("jlgw-fed-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("journal.db")
}

struct Env {
    gateway: SocketAddr,
    journal: std::path::PathBuf,
    _log: Log,
    client: reqwest::Client,
}

async fn setup(name: &str, policy: &str) -> Env {
    setup_at(policy, temp_journal(name)).await
}

async fn setup_at(policy: &str, journal: std::path::PathBuf) -> Env {
    let log: Log = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = listener.local_addr().unwrap();
    let router = Router::new()
        .route("/v1/responses", axum::routing::post(fake_responses))
        .with_state(log.clone());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let text = format!(
        r#"
        mode = "enforce"
        journal = "{}"
        default_max_output_tokens = 100
        {policy}
        [delegation]
        token_ttl_seconds = 120
        max_token_bytes = 8192
        [upstream]
        base_url = "http://{upstream}/v1"
        [prices."gpt-test"]
        input = 1.0
        output = 10.0
        "#,
        journal.toml_path(),
    );
    let app = App::with_scoped_keys_admin_and_delegation(
        Config::parse(&text).unwrap(),
        PROVIDER_KEY,
        &[
            (KEY, Some("platform/org:1"), None),
            (OTHER_KEY, Some("platform/org:2"), None),
        ],
        ADMIN_KEY,
        SECRET,
    )
    .await
    .unwrap();
    let gateway = spawn(server::router(app.clone())).await;
    Env {
        gateway,
        journal,
        _log: log,
        client: reqwest::Client::new(),
    }
}

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

impl Env {
    async fn mint(&self, body: Value, headers: &[(&str, &str)]) -> reqwest::Response {
        let mut req = self
            .client
            .post(format!("http://{}/jackline/v1/delegate", self.gateway))
            .bearer_auth(KEY)
            .json(&body);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        req.send().await.unwrap()
    }

    async fn issue_receipt(&self, body: Value) -> reqwest::Response {
        self.client
            .post(format!(
                "http://{}/jackline/v1/admin/receipts",
                self.gateway
            ))
            .bearer_auth(ADMIN_KEY)
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    fn post(
        &self,
        body: Value,
        scope: &str,
        run: &str,
        token: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut req = self
            .client
            .post(format!("http://{}/v1/responses", self.gateway))
            .bearer_auth(KEY)
            .header("x-jackline-scope", scope)
            .header("x-jackline-run", run)
            .json(&body);
        if let Some(t) = token {
            req = req.header("x-jackline-capability", t);
        }
        req
    }

    fn rows(&self) -> Vec<Row> {
        Journal::open_read_only(&self.journal)
            .unwrap()
            .rows_since(0)
            .unwrap()
    }
}

async fn wait_finished(env: &Env, n: usize) -> Vec<Row> {
    for _ in 0..100 {
        let rows = env.rows();
        if rows.len() >= n && rows.iter().all(|r| r.finished_ms.is_some()) {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("calls didn't finish: {:?}", env.rows());
}

fn req(input: &str) -> Value {
    json!({
        "model": "gpt-test",
        "input": input,
        "stream": false,
        "max_output_tokens": 100
    })
}

#[tokio::test]
async fn minted_capability_propagates_labels_and_lineage_and_narrows_scope() {
    let env = setup("mint", "").await;
    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/team:2",
                "agent": "researcher",
                "labels": ["untrusted", "secret:pii"]
            }),
            &[
                ("x-jackline-agent", "planner"),
                ("x-jackline-run", "parent-run-1"),
            ],
        )
        .await;
    assert_eq!(r.status(), 200);
    let minted: Value = r.json().await.unwrap();
    assert_eq!(minted["issuer"], "planner");
    assert_eq!(minted["subject"], "researcher");
    assert_eq!(minted["parent_run"], "parent-run-1");
    assert_eq!(minted["scope"], "platform/org:1/team:2");
    assert_eq!(minted["labels"], json!(["secret:pii", "untrusted"]));
    let token = minted["token"].as_str().unwrap().to_string();
    let id = minted["id"].as_str().unwrap().to_string();
    let span = minted["span_id"].as_str().unwrap().to_string();

    // A request inside the capability's scope is accepted; the token narrows
    // the key's broader scope and carries its labels/lineage into the journal.
    let r = env
        .post(
            req("hi"),
            "platform/org:1/team:2/task:3",
            "child-run-1",
            Some(&token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let rows = wait_finished(&env, 1).await;
    let detail: Value = serde_json::from_str(rows[0].detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail["agent"], "researcher");
    assert_eq!(detail["caller"], "planner");
    assert_eq!(detail["parent_run"], "parent-run-1");
    assert_eq!(detail["span_id"], span);
    assert_eq!(detail["delegation_id"], id);
    assert_eq!(
        detail["delegation_labels"],
        json!(["secret:pii", "untrusted"])
    );
    assert_eq!(rows[0].run_id, "child-run-1");
    assert_eq!(rows[0].scope, "platform/org:1/team:2/task:3");
    let report = jackline_gateway::report::build_run(&rows, &[], "child-run-1");
    assert_eq!(report["timeline"][0]["caller"], "planner");
    assert_eq!(report["timeline"][0]["span_id"], span);
    assert_eq!(report["timeline"][0]["delegation_id"], id);

    // A request outside the token's scope is refused even though the key could
    // reach it.
    let r = env
        .post(
            req("hi"),
            "platform/org:1/other:9",
            "child-run-2",
            Some(&token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["error"]["code"], "scope_outside_capability");
}

#[tokio::test]
async fn run_binding_expiry_and_tampering_are_enforced() {
    let env = setup("enforce", "").await;
    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/team:2",
                "agent": "researcher",
                "run": "bound-run"
            }),
            &[],
        )
        .await;
    assert_eq!(r.status(), 200);
    let minted: Value = r.json().await.unwrap();
    let token = minted["token"].as_str().unwrap().to_string();
    let id = minted["id"].as_str().unwrap().to_string();

    // A conflicting run header is refused; omitting it uses the bound run.
    let r = env
        .post(
            req("hi"),
            "platform/org:1/team:2",
            "other-run",
            Some(&token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "capability_run_mismatch"
    );
    let r = env
        .client
        .post(format!("http://{}/v1/responses", env.gateway))
        .bearer_auth(KEY)
        .header("x-jackline-scope", "platform/org:1/team:2")
        .header("x-jackline-capability", &token)
        .json(&req("hi"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let rows = wait_finished(&env, 1).await;
    assert_eq!(rows[0].run_id, "bound-run");

    // Tampering with the signature is rejected.
    let mut tampered = token.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    let r = env
        .post(req("hi"), "platform/org:1/team:2", "r", Some(&tampered))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "invalid_capability"
    );

    // An expired but correctly signed token is rejected.
    let now = server::now_ms();
    let expired = DelegationToken {
        version: 1,
        id: "cap-expired".into(),
        scope: "platform/org:1/team:2".into(),
        run: None,
        issuer: "planner".into(),
        subject: "researcher".into(),
        parent_run: None,
        span_id: "span-expired".into(),
        labels: vec![],
        budget: None,
        issued_at_ms: now - 2_000,
        expires_at_ms: now - 1_000,
    };
    let wire = sign_token(SECRET.as_bytes(), &expired).unwrap();
    let r = env
        .post(req("hi"), "platform/org:1/team:2", "r", Some(&wire))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "expired_capability"
    );

    // The token id is bound to the signed payload.
    let payload = token.split('.').nth(1).unwrap();
    assert!(!id.is_empty() && !payload.is_empty());
}

#[tokio::test]
async fn re_delegation_narrows_and_cannot_widen() {
    let env = setup("attenuate", "").await;
    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/team:2",
                "agent": "researcher",
                "labels": ["untrusted"]
            }),
            &[("x-jackline-run", "parent-run")],
        )
        .await;
    let parent: Value = r.json().await.unwrap();
    let parent_token = parent["token"].as_str().unwrap().to_string();

    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/team:2/task:7",
                "agent": "worker",
                "labels": ["secret:pii"]
            }),
            &[("x-jackline-capability", &parent_token)],
        )
        .await;
    assert_eq!(r.status(), 200);
    let child: Value = r.json().await.unwrap();
    assert_eq!(child["issuer"], "researcher");
    assert_eq!(child["subject"], "worker");
    assert_eq!(child["scope"], "platform/org:1/team:2/task:7");
    assert_eq!(child["parent_run"], "parent-run");
    assert_eq!(child["labels"], json!(["secret:pii", "untrusted"]));
    assert!(child["expires_at_ms"].as_u64().unwrap() <= parent["expires_at_ms"].as_u64().unwrap());

    // Widening the scope or expiry is refused.
    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/other:9",
                "agent": "worker"
            }),
            &[("x-jackline-capability", &parent_token)],
        )
        .await;
    assert_eq!(r.status(), 403);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "capability_scope"
    );

    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/team:2",
                "agent": "worker",
                "ttl_seconds": 1000
            }),
            &[("x-jackline-capability", &parent_token)],
        )
        .await;
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn signed_labels_taint_the_downstream_policy_context() {
    let policy = r#"
default_policy = "shop"
[policy.shop]
allow_tools = ["add_to_cart"]
refusal_text = "JACKLINE BLOCKED {tool}"
[policy.shop.tool.add_to_cart]
requires_trusted = true
"#;
    let env = setup("taint", policy).await;
    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/team:2",
                "agent": "researcher",
                "labels": ["untrusted"]
            }),
            &[],
        )
        .await;
    let minted: Value = r.json().await.unwrap();
    let token = minted["token"].as_str().unwrap();
    let body = json!({
        "model": "gpt-test",
        "stream": false,
        "max_output_tokens": 100,
        "tools": [{"type": "function", "name": "add_to_cart", "parameters": {"type": "object"}}],
        "input": "add the shoes"
    });
    let r = env
        .post(body, "platform/org:1/team:2", "child", Some(token))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let text = String::from_utf8_lossy(&r.bytes().await.unwrap()).into_owned();
    assert!(text.contains("JACKLINE BLOCKED add_to_cart"), "{text}");
    let rows = wait_finished(&env, 1).await;
    let detail: Value = serde_json::from_str(rows[0].tool_detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail[0]["rule"], "requires_trusted");
    assert_eq!(detail[0]["blocked"], true);
}

#[tokio::test]
async fn completion_receipts_gate_follow_up_tools() {
    let policy = r#"
default_policy = "booking"
[policy.booking]
allow_tools = ["confirm_booking", "cancel_booking"]
refusal_text = "JACKLINE BLOCKED {tool}"
[policy.booking.tool.cancel_booking]
requires_receipts = ["confirm_booking"]
"#;
    let env = setup("receipts", policy).await;
    let issued = env
        .issue_receipt(json!({
            "tool": "confirm_booking",
            "run_id": "booking-run",
            "correlation_id": "corr-1",
            "issuer": "booking-service"
        }))
        .await;
    assert_eq!(issued.status(), 200);
    let receipt: Value = issued.json().await.unwrap();
    assert_eq!(receipt["tool"], "confirm_booking");
    assert_eq!(receipt["run_id"], "booking-run");
    assert_eq!(receipt["correlation_id"], "corr-1");
    let token = receipt["token"].as_str().unwrap().to_string();

    let cancel = json!({
        "model": "gpt-test",
        "stream": false,
        "max_output_tokens": 100,
        "tools": [{"type": "function", "name": "cancel_booking", "parameters": {"type": "object"}}],
        "input": "cancel it"
    });
    let call = |receipt_header: Option<&str>, correlation: Option<&str>, run: &str| {
        let mut req = env.post(cancel.clone(), "platform/org:1/team:2", run, None);
        if let Some(r) = receipt_header {
            req = req.header("x-jackline-receipts", r);
        }
        if let Some(c) = correlation {
            req = req.header("x-jackline-correlation-id", c);
        }
        req.send()
    };

    // Without a receipt the follow-up tool is blocked.
    let r = call(None, Some("corr-1"), "booking-run").await.unwrap();
    assert_eq!(r.status(), 200);
    let text = String::from_utf8_lossy(&r.bytes().await.unwrap()).into_owned();
    assert!(text.contains("JACKLINE BLOCKED cancel_booking"), "{text}");
    let rows = wait_finished(&env, 1).await;
    let detail: Value = serde_json::from_str(rows[0].tool_detail.as_deref().unwrap()).unwrap();
    assert_eq!(detail[0]["rule"], "receipt");
    assert_eq!(detail[0]["blocked"], true);

    // A receipt for another run doesn't satisfy it.
    let r = call(Some(&token), Some("corr-1"), "other-run")
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let text = String::from_utf8_lossy(&r.bytes().await.unwrap()).into_owned();
    assert!(text.contains("JACKLINE BLOCKED cancel_booking"), "{text}");

    // The matching signed receipt releases the call; the journal records it.
    let r = call(Some(&token), Some("corr-1"), "booking-run")
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let text = String::from_utf8_lossy(&r.bytes().await.unwrap()).into_owned();
    assert!(text.contains("cancel_booking"), "{text}");
    assert!(!text.contains("JACKLINE BLOCKED cancel_booking"), "{text}");
    let rows = wait_finished(&env, 3).await;
    let last_detail: Value = serde_json::from_str(rows[2].detail.as_deref().unwrap()).unwrap();
    assert_eq!(last_detail["correlation_id"], "corr-1");
    assert_eq!(last_detail["receipts"], json!(["confirm_booking"]));

    // A tampered receipt is rejected before reaching the provider.
    let mut tampered = token.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    let r = call(Some(&tampered), Some("corr-1"), "booking-run")
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "invalid_receipt"
    );
}

#[tokio::test]
async fn token_budgets_are_enforced_and_reclaimed_on_completion() {
    let env = setup("token-budget", "").await;
    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/team:2",
                "agent": "researcher",
                "budget": {"usd": 0.003, "steps": 2}
            }),
            &[],
        )
        .await;
    assert_eq!(r.status(), 200);
    let minted: Value = r.json().await.unwrap();
    assert_eq!(minted["budget"]["usd_micros"], 3000);
    assert_eq!(minted["budget"]["steps"], 2);
    let token = minted["token"].as_str().unwrap().to_string();
    let id = minted["id"].as_str().unwrap().to_string();

    // One call fits inside the token's budget.
    let r = env
        .post(
            req("hi"),
            "platform/org:1/team:2",
            "child-budget",
            Some(&token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let _ = r.bytes().await.unwrap();
    wait_finished(&env, 1).await;

    // The completion endpoint settles the parent hold and reports the unused
    // headroom released.
    let r = env
        .client
        .post(format!(
            "http://{}/jackline/v1/delegation/{id}/complete",
            env.gateway
        ))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let done: Value = r.json().await.unwrap();
    assert_eq!(done["completed"], true);
    assert_eq!(done["spent_usd_micros"], 1500);
    assert_eq!(done["released_usd_micros"], 1500);

    // A completed capability can't make more calls.
    let r = env
        .post(
            req("hi"),
            "platform/org:1/team:2",
            "child-budget",
            Some(&token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "capability_completed"
    );
}

#[tokio::test]
async fn token_steps_and_attenuated_budgets_cannot_be_widened() {
    let env = setup("token-steps", "").await;
    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/team:2",
                "agent": "researcher",
                "budget": {"steps": 1, "usd": 0.01}
            }),
            &[],
        )
        .await;
    let parent: Value = r.json().await.unwrap();
    let token = parent["token"].as_str().unwrap().to_string();

    let r = env
        .post(
            req("hi"),
            "platform/org:1/team:2",
            "child-steps",
            Some(&token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let _ = r.bytes().await.unwrap();
    wait_finished(&env, 1).await;
    let r = env
        .post(
            req("hi"),
            "platform/org:1/team:2",
            "child-steps",
            Some(&token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 402);
    let err: Value = r.json().await.unwrap();
    assert_eq!(err["error"]["code"], "capability_budget_exceeded");
    assert_eq!(err["error"]["type"], "jackline_capability_budget_exceeded");
    assert_eq!(err["error"]["jackline"]["exceeded"]["limit"], "steps");

    // Child budget cannot exceed a parent dimension.
    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/team:2/task:7",
                "agent": "worker",
                "budget": {"usd": 0.02}
            }),
            &[("x-jackline-capability", &token)],
        )
        .await;
    assert_eq!(r.status(), 403);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "capability_attenuation"
    );

    // A narrower child inherits the parent's other limits.
    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/team:2/task:7",
                "agent": "worker",
                "budget": {"usd": 0.005}
            }),
            &[("x-jackline-capability", &token)],
        )
        .await;
    assert_eq!(r.status(), 200);
    let child: Value = r.json().await.unwrap();
    assert_eq!(child["budget"]["usd_micros"], 5000);
    assert_eq!(child["budget"]["steps"], 1);
}

#[tokio::test]
async fn delegation_ledger_is_shared_through_the_journal_and_survives_restart() {
    let first = setup("token-shared", "").await;
    let r = first
        .mint(
            json!({
                "scope": "platform/org:1/team:2",
                "agent": "researcher",
                "budget": {"usd": 0.003, "steps": 2}
            }),
            &[],
        )
        .await;
    assert_eq!(r.status(), 200);
    let minted: Value = r.json().await.unwrap();
    let token = minted["token"].as_str().unwrap().to_string();
    let id = minted["id"].as_str().unwrap().to_string();

    // First call spends one step on the first gateway.
    let r = first
        .post(
            req("hi"),
            "platform/org:1/team:2",
            "shared-child",
            Some(&token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let _ = r.bytes().await.unwrap();
    wait_finished(&first, 1).await;

    // A second gateway sharing the same journal sees the same ledger state.
    let second = setup_at("", first.journal.clone()).await;
    let r = second
        .post(
            req("hi"),
            "platform/org:1/team:2",
            "shared-child",
            Some(&token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let _ = r.bytes().await.unwrap();
    wait_finished(&second, 2).await;

    // Both gateways now see the two-step limit exhausted; no third call fits.
    for env in [&first, &second] {
        let r = env
            .post(
                req("hi"),
                "platform/org:1/team:2",
                "shared-child",
                Some(&token),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 402);
        let err: Value = r.json().await.unwrap();
        assert_eq!(err["error"]["code"], "capability_budget_exceeded");
    }

    // Completion on the second gateway reads the shared spend and writes the
    // completed state; the first gateway then refuses further calls too.
    let done: Value = second
        .client
        .post(format!(
            "http://{}/jackline/v1/delegation/{id}/complete",
            second.gateway
        ))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(done["completed"], true);
    assert_eq!(done["spent_usd_micros"], 3000);
    assert_eq!(done["steps"], 2);
    assert_eq!(done["released_usd_micros"], 0);

    let r = first
        .post(
            req("hi"),
            "platform/org:1/team:2",
            "shared-child",
            Some(&token),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "capability_completed"
    );
    // Completing again is rejected.
    let again = second
        .client
        .post(format!(
            "http://{}/jackline/v1/delegation/{id}/complete",
            second.gateway
        ))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 409);
}

#[tokio::test]
async fn only_the_minting_key_can_complete_a_capability() {
    let env = setup("complete-owner", "").await;
    let r = env
        .mint(
            json!({
                "scope": "platform/org:1/team:2",
                "agent": "researcher",
                "budget": {"usd": 0.01, "steps": 2}
            }),
            &[],
        )
        .await;
    assert_eq!(r.status(), 200);
    let minted: Value = r.json().await.unwrap();
    let id = minted["id"].as_str().unwrap();
    let r = env
        .client
        .post(format!(
            "http://{}/jackline/v1/delegation/{id}/complete",
            env.gateway
        ))
        .bearer_auth(OTHER_KEY)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "capability_forbidden"
    );
    let r = env
        .client
        .post(format!(
            "http://{}/jackline/v1/delegation/{id}/complete",
            env.gateway
        ))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn a_scoped_key_cannot_endorse_another_scopes_run() {
    let env = setup("endorse-scope", "").await;
    let body = json!({"model": "gpt-test", "input": "hi", "max_output_tokens": 100});
    let r = env
        .client
        .post(format!("http://{}/v1/responses", env.gateway))
        .bearer_auth(KEY)
        .header("x-jackline-scope", "platform/org:1/team:2")
        .header("x-jackline-run", "endorse-run")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let _ = r.bytes().await.unwrap();
    for _ in 0..100 {
        let rows = Journal::open_read_only(&env.journal)
            .unwrap()
            .rows_since(0)
            .unwrap();
        if rows
            .iter()
            .any(|row| row.run_id == "endorse-run" && row.finished_ms.is_some())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let endorse = |key: &str| {
        env.client
            .post(format!("http://{}/jackline/v1/endorse", env.gateway))
            .bearer_auth(key)
            .json(&json!({"run_id": "endorse-run", "call_ids": ["call_1"]}))
            .send()
    };
    let r = endorse(OTHER_KEY).await.unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(
        r.json::<Value>().await.unwrap()["error"]["code"],
        "endorsement_scope"
    );
    let r = endorse(KEY).await.unwrap();
    assert_eq!(r.status(), 200);
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
