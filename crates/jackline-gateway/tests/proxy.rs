//! The egress proxy: CONNECT and plain HTTP through it, allow-listed by
//! policy, refusing private addresses, journaled in the hash chain.

use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use base64::Engine;
use jackline_gateway::config::Config;
use jackline_gateway::journal::{Journal, Row};
use jackline_gateway::server::App;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const KEY: &str = "gw-proxy-key";

/// A TCP server that echoes what it gets.
async fn echo() -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(n) = s.read(&mut buf).await {
                    if n == 0 || s.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    addr
}

/// An HTTP server that says whether it saw a Proxy-Authorization header.
async fn web() -> SocketAddr {
    let router = Router::new()
        .route(
            "/hello",
            axum::routing::get(|h: axum::http::HeaderMap| async move {
                format!(
                    "hello, proxy-authorization seen: {}",
                    h.contains_key("proxy-authorization")
                )
            }),
        )
        .route(
            "/host",
            axum::routing::get(|h: axum::http::HeaderMap| async move {
                h.get("host")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string()
            }),
        );
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    addr
}

struct Env {
    proxy: SocketAddr,
    journal: std::path::PathBuf,
    app: std::sync::Arc<App>,
}

async fn setup(name: &str, mode: &str, proxy: &str, hosts: &str) -> Env {
    let dir = std::env::temp_dir().join(format!("jlgw-proxy-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("journal.db");
    let text = format!(
        r#"
        mode = "{mode}"
        journal = "{}"
        default_policy = "agent"
        [upstream]
        base_url = "http://127.0.0.1:9/v1"
        [proxy]
        {proxy}
        [policy.agent]
        allow_hosts = [{hosts}]
        "#,
        journal.toml_path()
    );
    let app = App::with_keys(Config::parse(&text).unwrap(), "sk", None, &[KEY])
        .await
        .unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = l.local_addr().unwrap();
    tokio::spawn(jackline_gateway::proxy::run(app.clone(), l));
    Env {
        proxy,
        journal,
        app,
    }
}

fn basic(user: &str, key: &str) -> String {
    let b = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{key}"));
    format!("Basic {b}")
}

/// CONNECT through the proxy; the status line, and the stream if it's open.
async fn connect(env: &Env, target: &str, auth: Option<String>) -> (String, TcpStream) {
    let mut s = TcpStream::connect(env.proxy).await.unwrap();
    let mut req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some(a) = auth {
        req.push_str(&format!("Proxy-Authorization: {a}\r\n"));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if s.read(&mut b).await.unwrap() == 0 {
            break;
        }
        head.push(b[0]);
    }
    let text = String::from_utf8_lossy(&head).to_string();
    (text.lines().next().unwrap_or_default().to_string(), s)
}

async fn rows(env: &Env, n: usize) -> Vec<Row> {
    for _ in 0..100 {
        let rows = Journal::open_read_only(&env.journal)
            .unwrap()
            .rows_since(0)
            .unwrap();
        if rows.len() >= n && rows.iter().all(|r| r.finished_ms.is_some()) {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("connections didn't finish");
}

#[tokio::test]
async fn an_allowed_host_is_tunnelled_and_journaled() {
    let target = echo().await;
    let env = setup(
        "allow",
        "enforce",
        "allow_private = true",
        r#""127.0.0.1:*""#,
    )
    .await;
    let (status, mut s) = connect(
        &env,
        &target.to_string(),
        Some(basic("agents%2Ftask%3A1+run-7", KEY)),
    )
    .await;
    assert!(status.contains("200"), "{status}");
    s.write_all(b"ping").await.unwrap();
    let mut buf = [0u8; 4];
    s.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ping");
    drop(s);
    let r = &rows(&env, 1).await[0];
    assert_eq!(
        (
            r.endpoint.as_str(),
            r.verdict.as_str(),
            r.scope.as_str(),
            r.run_id.as_str()
        ),
        ("connect", "ok", "agents/task:1", "run-7")
    );
    assert_eq!(
        r.upstream_host.as_deref(),
        Some(target.to_string().as_str())
    );
    assert!(Journal::open_read_only(&env.journal)
        .unwrap()
        .verify()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn hosts_not_listed_are_refused_and_shadow_only_records() {
    let target = echo().await;
    let env = setup("deny", "enforce", "allow_private = true", r#""pypi.org""#).await;
    let (status, _) = connect(&env, &target.to_string(), Some(basic("agents", KEY))).await;
    assert!(status.contains("403"), "{status}");
    let all = rows(&env, 1).await;
    assert_eq!(all[0].verdict, "blocked_egress");
    let report = jackline_gateway::report::build(&all, None, "1d");
    assert_eq!(
        report["saves"]["enforced"]["connections_outside_allow_hosts"][target.to_string()],
        1,
        "{report}"
    );
    assert!(jackline_gateway::report::render_saves(&report).contains("refused by the egress proxy"));

    let shadow = setup(
        "deny-shadow",
        "shadow",
        "allow_private = true",
        r#""pypi.org""#,
    )
    .await;
    let (status, _) = connect(&shadow, &target.to_string(), Some(basic("agents", KEY))).await;
    assert!(status.contains("200"), "shadow lets it through: {status}");
    assert_eq!(rows(&shadow, 1).await[0].verdict, "would_block_egress");
}

#[tokio::test]
async fn private_addresses_are_refused_even_when_listed() {
    let target = echo().await;
    let env = setup("private", "enforce", "", r#""localhost:*", "127.0.0.1:*""#).await;
    for host in ["localhost", "127.0.0.1"] {
        let (status, _) = connect(
            &env,
            &format!("{host}:{}", target.port()),
            Some(basic("agents", KEY)),
        )
        .await;
        assert!(status.contains("403"), "{host}: {status}");
    }
    let r = &rows(&env, 2).await[0];
    assert!(
        r.detail.as_deref().unwrap().contains("private_address"),
        "{r:?}"
    );
}

#[tokio::test]
async fn plain_http_rewrites_host_to_the_allowlisted_target() {
    let site = web().await;
    let env = setup(
        "host",
        "enforce",
        "allow_private = true",
        r#""127.0.0.1:*""#,
    )
    .await;
    let mut s = TcpStream::connect(env.proxy).await.unwrap();
    let req = format!(
        "GET http://{site}/host HTTP/1.1\r\nHost: evil.example\r\nProxy-Authorization: {}\r\nProxy-Connection: close\r\n\r\n",
        basic("agents", KEY)
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8_lossy(&buf);
    assert!(
        text.contains(&format!("127.0.0.1:{}", site.port())),
        "{text}"
    );
    assert!(!text.contains("evil.example"), "{text}");
}

#[tokio::test]
async fn the_proxy_needs_a_gateway_key() {
    let target = echo().await;
    let env = setup(
        "auth",
        "enforce",
        "allow_private = true",
        r#""127.0.0.1:*""#,
    )
    .await;
    let (status, _) = connect(&env, &target.to_string(), None).await;
    assert!(status.contains("407"), "{status}");
    let (status, _) = connect(
        &env,
        &target.to_string(),
        Some(basic("agents", "sk-provider")),
    )
    .await;
    assert!(status.contains("407"), "{status}");
}

#[tokio::test]
async fn plain_http_is_forwarded_without_the_proxy_credentials() {
    let site = web().await;
    let env = setup(
        "http",
        "enforce",
        "allow_private = true",
        r#""127.0.0.1:*""#,
    )
    .await;
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(format!("http://agents%2Fci:{KEY}@{}", env.proxy)).unwrap())
        .build()
        .unwrap();
    let body = client
        .get(format!("http://{site}/hello"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "hello, proxy-authorization seen: false");
    let r = &rows(&env, 1).await[0];
    assert_eq!((r.scope.as_str(), r.verdict.as_str()), ("agents/ci", "ok"));
}

#[tokio::test]
async fn byte_caps_and_rate_limits_hold() {
    let target = echo().await;
    // The proxy rate limit uses fixed wall-clock minutes. Do not let the two
    // connections in this test straddle a minute boundary.
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let minute_left = 60_000 - now_ms % 60_000;
    if minute_left < 5_000 {
        tokio::time::sleep(Duration::from_millis(minute_left + 50)).await;
    }
    let env = setup(
        "caps",
        "enforce",
        "allow_private = true\nmax_bytes = 10\nconnections_per_minute = 1",
        r#""127.0.0.1:*""#,
    )
    .await;
    let (status, mut s) = connect(&env, &target.to_string(), Some(basic("agents", KEY))).await;
    assert!(status.contains("200"), "{status}");
    let _ = s.write_all(&[b'x'; 100]).await;
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), s.read_to_end(&mut buf)).await;
    assert!(
        buf.len() < 100,
        "the connection was closed at the cap: {} bytes came back",
        buf.len()
    );
    let first = rows(&env, 1).await;
    assert!(first[0].detail.is_some() && first[0].verdict == "ok");
    let (status, _) = connect(&env, &target.to_string(), Some(basic("agents", KEY))).await;
    assert!(status.contains("429"), "{status}");
}

#[tokio::test]
async fn credentials_work_encoded_or_decoded() {
    // curl decodes the user name before sending it; a scope contains `:`.
    let target = echo().await;
    let env = setup(
        "decoded",
        "enforce",
        "allow_private = true",
        r#""127.0.0.1:*""#,
    )
    .await;
    let (status, _) = connect(
        &env,
        &target.to_string(),
        Some(basic("agents/task:1+run-6", KEY)),
    )
    .await;
    assert!(status.contains("200"), "{status}");
    let r = &rows(&env, 1).await[0];
    assert_eq!(
        (r.scope.as_str(), r.run_id.as_str()),
        ("agents/task:1", "run-6")
    );
}

#[tokio::test]
async fn a_keyed_scope_holds_in_the_proxy_too() {
    let target = echo().await;
    let dir = std::env::temp_dir().join(format!("jlgw-proxy-{}-keyed", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("journal.db");
    let text = format!(
        "mode = \"enforce\"\njournal = \"{}\"\ndefault_policy = \"agent\"\n[upstream]\nbase_url = \"http://127.0.0.1:9/v1\"\n[proxy]\nallow_private = true\n[policy.agent]\nallow_hosts = [\"127.0.0.1:*\"]",
        journal.toml_path()
    );
    let app = App::with_scoped_keys(
        Config::parse(&text).unwrap(),
        "sk",
        &[("task-a-key", Some("agents/task:a"), Some("run-a"))],
    )
    .await
    .unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let env = Env {
        proxy: l.local_addr().unwrap(),
        journal,
        app: app.clone(),
    };
    tokio::spawn(jackline_gateway::proxy::run(app, l));
    // No scope in the user name: the key's scope and run.
    let (status, _) = connect(&env, &target.to_string(), Some(basic("", "task-a-key"))).await;
    assert!(status.contains("200"), "{status}");
    // Another task's scope: refused.
    let (status, _) = connect(
        &env,
        &target.to_string(),
        Some(basic("agents/task:b", "task-a-key")),
    )
    .await;
    assert!(status.contains("407"), "{status}");
    let r = &rows(&env, 1).await[0];
    assert_eq!(
        (r.scope.as_str(), r.run_id.as_str()),
        ("agents/task:a", "run-a")
    );
}

#[tokio::test]
async fn the_kill_switch_and_suspended_keys_stop_egress_too() {
    let target = echo().await;
    let env = setup(
        "kill",
        "enforce",
        "allow_private = true",
        r#""127.0.0.1:*""#,
    )
    .await;
    let auth = Some(basic("agents%2Ftask%3A1", KEY));
    let (status, _) = connect(&env, &target.to_string(), auth.clone()).await;
    assert!(status.contains("200"), "{status}");

    env.app
        .freeze_gateway("incident", jackline_gateway::server::now_ms())
        .unwrap();
    let (status, _) = connect(&env, &target.to_string(), auth.clone()).await;
    assert!(status.contains("403"), "frozen gateway: {status}");
    env.app.unfreeze_gateway().unwrap();

    let status = env.app.status_json();
    let id = status["keys"][0]["key_id"].as_str().unwrap().to_string();
    env.app
        .suspend_key(&id, "stolen laptop", jackline_gateway::server::now_ms())
        .unwrap();
    let (status, _) = connect(&env, &target.to_string(), auth).await;
    assert!(status.contains("403"), "suspended key: {status}");
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
