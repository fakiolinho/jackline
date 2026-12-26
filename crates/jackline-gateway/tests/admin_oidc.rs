//! OIDC admin bearer authentication: discovery, JWKS signature verification,
//! issuer/audience/expiry checks, group-to-role mapping and actor attribution.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::State;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use base64::Engine;
use jackline_gateway::config::Config;
use jackline_gateway::server::{self, App};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde_json::{json, Value};

struct OidcState {
    issuer: String,
    jwks: Value,
}

async fn oidc_discovery(State(state): State<Arc<OidcState>>) -> Response {
    jackline_gateway::json_response(json!({
        "issuer": state.issuer,
        "jwks_uri": format!("{}/jwks", state.issuer)
    }))
}

async fn oidc_jwks(State(state): State<Arc<OidcState>>) -> Response {
    jackline_gateway::json_response(state.jwks.clone())
}

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn token(key: &EcdsaKeyPair, rng: &SystemRandom, kid: &str, claims: Value) -> String {
    let header = json!({"alg": "ES256", "kid": kid, "typ": "JWT"});
    let h = b64(&serde_json::to_vec(&header).unwrap());
    let p = b64(&serde_json::to_vec(&claims).unwrap());
    let signing_input = format!("{h}.{p}");
    let sig = key.sign(rng, signing_input.as_bytes()).unwrap();
    format!("{signing_input}.{}", b64(sig.as_ref()))
}

#[tokio::test]
async fn oidc_tokens_authenticate_admin_roles_and_record_actors() {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let key =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap();
    let public = key.public_key().as_ref();
    assert_eq!(public.len(), 65);
    assert_eq!(public[0], 4);
    let x = b64(&public[1..33]);
    let y = b64(&public[33..65]);
    let tag = format!("{}-{}", std::process::id(), server::now_ms());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let oidc = listener.local_addr().unwrap();
    let issuer = format!("http://{oidc}");
    let oidc_state = Arc::new(OidcState {
        issuer: issuer.clone(),
        jwks: json!({"keys": [{
            "kty": "EC", "crv": "P-256", "kid": "oidc-test", "use": "sig",
            "alg": "ES256", "x": x, "y": y
        }]}),
    });
    let oidc_router = Router::new()
        .route("/.well-known/openid-configuration", get(oidc_discovery))
        .route("/jwks", get(oidc_jwks))
        .with_state(oidc_state);
    tokio::spawn(async move {
        axum::serve(listener, oidc_router).await.unwrap();
    });

    let provider_env = format!("JLTEST_OIDC_PROVIDER_{tag}");
    let gateway_env = format!("JLTEST_OIDC_GATEWAY_{tag}");
    let legacy_env = format!("JLTEST_OIDC_LEGACY_{tag}");
    std::env::set_var(&provider_env, "sk-test");
    std::env::set_var(&gateway_env, "gw-test");
    std::env::remove_var(&legacy_env);

    let dir = std::env::temp_dir().join(format!("jlgw-admin-oidc-{tag}"));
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
        [admin.oidc]
        issuer = "{issuer}"
        audience = "jackline-admin"
        groups_claim = "groups"
        role_map = {{ "jl-admins" = "admin", "jl-operators" = "operator", "jl-approvers" = "approver", "jl-viewers" = "viewer" }}
        subject_role_map = {{ "svc-approver" = "approver" }}
        [prices."gpt-test"]
        input = 1.0
        output = 10.0
        "#,
        journal.toml_path(),
    );
    let app = App::new(Config::parse(&text).unwrap()).await.unwrap();
    let gateway = spawn(server::router(app)).await;
    let base = format!("http://{gateway}");
    let client = reqwest::Client::new();

    let claims = |groups: Vec<&str>, email: Option<&str>, username: Option<&str>| {
        let mut c = json!({
            "iss": issuer,
            "aud": "jackline-admin",
            "sub": "subject-1",
            "groups": groups,
            "exp": now_secs() + 3600
        });
        if let Some(email) = email {
            c["email"] = json!(email);
            c["email_verified"] = json!(true);
        }
        if let Some(username) = username {
            c["preferred_username"] = json!(username);
        }
        c
    };
    let viewer = token(
        &key,
        &rng,
        "oidc-test",
        claims(vec!["jl-viewers"], Some("alice@corp.example"), None),
    );
    let operator = token(
        &key,
        &rng,
        "oidc-test",
        claims(vec!["jl-operators"], None, Some("carol")),
    );
    let approver = token(
        &key,
        &rng,
        "oidc-test",
        claims(vec!["jl-approvers"], Some("bob@corp.example"), None),
    );
    let admin = token(
        &key,
        &rng,
        "oidc-test",
        claims(
            vec!["jl-viewers", "jl-admins"],
            Some("dana@corp.example"),
            None,
        ),
    );
    let mut service_claims = claims(vec![], Some("svc@corp.example"), None);
    service_claims["sub"] = json!("svc-approver");
    let service = token(&key, &rng, "oidc-test", service_claims);

    let get = |path: &str, token: &str| {
        client
            .get(format!("{base}{path}"))
            .bearer_auth(token)
            .send()
    };
    let post = |path: &str, token: &str, body: Value| {
        client
            .post(format!("{base}{path}"))
            .bearer_auth(token)
            .json(&body)
            .send()
    };

    // Viewer and admin tokens authenticate; viewer cannot operate.
    assert_eq!(
        get("/jackline/v1/admin/status", &viewer)
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        get("/jackline/v1/admin/status", &admin)
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        post("/jackline/v1/admin/freeze", &viewer, json!({}))
            .await
            .unwrap()
            .status(),
        403
    );

    // Operator token freezes the gateway; audit uses preferred_username.
    assert_eq!(
        post(
            "/jackline/v1/admin/freeze",
            &operator,
            json!({"reason": "sso drill"})
        )
        .await
        .unwrap()
        .status(),
        200
    );
    assert_eq!(
        post("/jackline/v1/admin/unfreeze", &operator, json!({}))
            .await
            .unwrap()
            .status(),
        200
    );

    // Approver cannot operate and cannot spoof by; matching by reaches lookup.
    assert_eq!(
        post("/jackline/v1/admin/freeze", &approver, json!({}))
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        post(
            "/jackline/v1/admin/approvals/missing/approve",
            &approver,
            json!({"by": "someone-else"})
        )
        .await
        .unwrap()
        .status(),
        400
    );
    assert_eq!(
        post(
            "/jackline/v1/admin/approvals/missing/approve",
            &approver,
            json!({"by": "bob@corp.example"})
        )
        .await
        .unwrap()
        .status(),
        404
    );

    // Admin group wins over viewer when both are present.
    assert_eq!(
        post("/jackline/v1/admin/freeze", &admin, json!({}))
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        post("/jackline/v1/admin/unfreeze", &admin, json!({}))
            .await
            .unwrap()
            .status(),
        200
    );

    // Audit records the OIDC actor and role.
    let audit: Value = get("/jackline/v1/admin/audit?limit=100", &viewer)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries = audit["entries"].as_array().unwrap();
    let freeze = entries
        .iter()
        .find(|e| e["action"] == "gateway.freeze" && e["detail"] == "sso drill")
        .expect("operator freeze in audit");
    assert_eq!(freeze["actor"], "carol");
    assert_eq!(freeze["role"], "operator");
    let admin_freeze = entries
        .iter()
        .find(|e| e["action"] == "gateway.freeze" && e["actor"] == "dana@corp.example")
        .expect("admin freeze in audit");
    assert_eq!(admin_freeze["role"], "admin");

    // Invalid tokens are rejected.
    let wrong_aud = token(
        &key,
        &rng,
        "oidc-test",
        json!({"iss": issuer, "aud": "other", "sub": "u", "groups": ["jl-viewers"], "exp": now_secs() + 3600}),
    );
    assert_eq!(
        get("/jackline/v1/admin/status", &wrong_aud)
            .await
            .unwrap()
            .status(),
        401
    );
    let wrong_iss = token(
        &key,
        &rng,
        "oidc-test",
        json!({"iss": "https://other.example", "aud": "jackline-admin", "sub": "u", "groups": ["jl-viewers"], "exp": now_secs() + 3600}),
    );
    assert_eq!(
        get("/jackline/v1/admin/status", &wrong_iss)
            .await
            .unwrap()
            .status(),
        401
    );
    let expired = token(
        &key,
        &rng,
        "oidc-test",
        json!({"iss": issuer, "aud": "jackline-admin", "sub": "u", "groups": ["jl-viewers"], "exp": now_secs() - 3600}),
    );
    assert_eq!(
        get("/jackline/v1/admin/status", &expired)
            .await
            .unwrap()
            .status(),
        401
    );
    let no_role = token(
        &key,
        &rng,
        "oidc-test",
        json!({"iss": issuer, "aud": "jackline-admin", "sub": "u", "groups": ["other-group"], "exp": now_secs() + 3600}),
    );
    let no_role_resp = get("/jackline/v1/admin/status", &no_role).await.unwrap();
    assert_eq!(no_role_resp.status(), 403);
    assert_eq!(
        no_role_resp.json::<Value>().await.unwrap()["error"]["code"],
        "admin_forbidden"
    );
    let mut tampered = viewer.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    assert_eq!(
        get("/jackline/v1/admin/status", &tampered)
            .await
            .unwrap()
            .status(),
        401
    );
    // OIDC tokens are accepted as Bearer tokens, not as the static header.
    assert_eq!(
        client
            .get(format!("{base}/jackline/v1/admin/status"))
            .header("x-jackline-admin-key", &viewer)
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    // Unknown kid triggers a JWKS refresh and then fails closed.
    let unknown_kid = token(
        &key,
        &rng,
        "not-in-jwks",
        json!({"iss": issuer, "aud": "jackline-admin", "sub": "u", "groups": ["jl-admins"], "exp": now_secs() + 3600}),
    );
    assert_eq!(
        get("/jackline/v1/admin/status", &unknown_kid)
            .await
            .unwrap()
            .status(),
        401
    );

    for name in [provider_env, gateway_env] {
        std::env::remove_var(name);
    }
    let _ = std::fs::remove_dir_all(&dir);
    // A workload token with no groups maps by its exact subject.
    let service_list = client
        .get(format!("{base}/jackline/v1/admin/approvals"))
        .bearer_auth(&service)
        .send()
        .await
        .unwrap();
    assert_eq!(service_list.status(), 200);
    let service_freeze = client
        .post(format!("{base}/jackline/v1/admin/freeze"))
        .bearer_auth(&service)
        .json(&json!({"reason": "should be forbidden"}))
        .send()
        .await
        .unwrap();
    assert_eq!(service_freeze.status(), 403);
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
