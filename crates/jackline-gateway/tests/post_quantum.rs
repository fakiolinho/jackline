//! Post-quantum egress: the gateway records the key exchange each upstream
//! call used, and with `[egress] pq = "enforce"` refuses a call before
//! sending it over a connection that isn't post-quantum.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::service::TowerToHyperService;
use jackline_gateway::config::Config;
use jackline_gateway::journal::{Journal, Row};
use jackline_gateway::server::{self, App};
use rustls::crypto::aws_lc_rs::{self, kx_group};
use rustls::crypto::SupportedKxGroup;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{NamedGroup, ServerConfig};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

const KEY: &str = "gw-key";

/// A provider over TLS that accepts only `groups`. It counts the requests it
/// receives and notes the key exchange of each connection.
struct Upstream {
    addr: SocketAddr,
    ca_file: std::path::PathBuf,
    requests: Arc<AtomicUsize>,
    handshakes: Arc<Mutex<Vec<NamedGroup>>>,
}

async fn tls_upstream(name: &str, groups: Vec<&'static dyn SupportedKxGroup>) -> Upstream {
    let dir = temp_dir(name);
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let ca_file = dir.join("upstream.pem");
    std::fs::write(&ca_file, cert.cert.pem()).unwrap();
    let cert_der: CertificateDer<'static> = cert.cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()));

    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = groups;
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key)
        .unwrap();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));

    let requests = Arc::new(AtomicUsize::new(0));
    let handshakes = Arc::new(Mutex::new(Vec::new()));
    let counted = requests.clone();
    let router = Router::new().route(
        "/v1/responses",
        axum::routing::post(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            async {
                jackline_gateway::json_response(json!({
                    "output": [],
                    "usage": {"input_tokens": 10, "output_tokens": 5},
                }))
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let noted = handshakes.clone();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            let router = router.clone();
            let noted = noted.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(tcp).await else {
                    return;
                };
                if let Some(g) = tls.get_ref().1.negotiated_key_exchange_group() {
                    noted.lock().unwrap().push(g.name());
                }
                let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(tls), TowerToHyperService::new(router))
                    .await;
            });
        }
    });
    Upstream {
        addr,
        ca_file,
        requests,
        handshakes,
    }
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("jlgw-pq-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Gateway {
    addr: SocketAddr,
    journal: std::path::PathBuf,
}

async fn gateway(name: &str, mode: &str, pq: &str, base_url: &str, ca_file: &str) -> Gateway {
    let journal = temp_dir(&format!("{name}-gateway")).join("journal.db");
    let text = format!(
        r#"
        mode = "{mode}"
        journal = "{}"
        [upstream]
        base_url = "{base_url}"
        [egress]
        pq = "{pq}"
        {ca_file}
        [prices."gpt-test"]
        input = 1.0
        output = 10.0
        "#,
        journal.toml_path(),
    );
    let app = App::with_keys(Config::parse(&text).unwrap(), "sk-test", None, &[KEY])
        .await
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, server::router(app)).await.unwrap();
    });
    Gateway { addr, journal }
}

async fn tls_gateway(name: &str, mode: &str, pq: &str, up: &Upstream) -> Gateway {
    gateway(
        name,
        mode,
        pq,
        &format!("https://localhost:{}/v1", up.addr.port()),
        &format!("ca_file = \"{}\"", up.ca_file.toml_path()),
    )
    .await
}

impl Gateway {
    async fn call(&self) -> (u16, Value) {
        self.call_in(None).await
    }

    /// A call, with `X-Jackline-Mode` set to `mode` if given.
    async fn call_in(&self, mode: Option<&str>) -> (u16, Value) {
        let mut req = reqwest::Client::new().post(format!("http://{}/v1/responses", self.addr));
        if let Some(m) = mode {
            req = req.header("x-jackline-mode", m);
        }
        let r = req
            .bearer_auth(KEY)
            .header("x-jackline-scope", "p/agent:1")
            .header("x-jackline-run", "run-1")
            .json(&json!({"model": "gpt-test", "input": "hi", "max_output_tokens": 20}))
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }

    fn rows(&self) -> Vec<Row> {
        Journal::open_read_only(&self.journal)
            .unwrap()
            .rows_since(0)
            .unwrap()
    }

    fn report(&self) -> Value {
        jackline_gateway::report::build(&self.rows(), None, "1d")
    }
}

fn pq_and_classical() -> Vec<&'static dyn SupportedKxGroup> {
    vec![kx_group::X25519MLKEM768, kx_group::X25519]
}

fn classical_only() -> Vec<&'static dyn SupportedKxGroup> {
    vec![kx_group::X25519]
}

#[tokio::test]
async fn post_quantum_is_negotiated_and_recorded_for_every_call() {
    let up = tls_upstream("pq", pq_and_classical()).await;
    let gw = tls_gateway("pq", "shadow", "observe", &up).await;
    for _ in 0..3 {
        assert_eq!(gw.call().await.0, 200);
    }
    // One connection, reused: the later calls find the group too.
    assert_eq!(
        *up.handshakes.lock().unwrap(),
        vec![NamedGroup::X25519MLKEM768]
    );
    let rows = gw.rows();
    assert_eq!(rows.len(), 3);
    let host = format!("localhost:{}", up.addr.port());
    for r in &rows {
        assert_eq!(r.egress.as_deref(), Some("pq"));
        assert_eq!(r.tls_group.as_deref(), Some("X25519MLKEM768"));
        assert_eq!(r.tls_version.as_deref(), Some("TLSv1.3"));
        assert_eq!(r.upstream_host.as_deref(), Some(host.as_str()));
    }
    let report = gw.report();
    assert_eq!(report["egress"]["post_quantum_percent"], json!(100.0));
    assert_eq!(report["egress"]["by_host"][0]["host"], json!(host));
    assert!(Journal::open_read_only(&gw.journal)
        .unwrap()
        .verify()
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_classical_upstream_is_recorded_as_not_post_quantum() {
    let up = tls_upstream("classical", classical_only()).await;
    let gw = tls_gateway("classical", "enforce", "warn", &up).await;
    assert_eq!(gw.call().await.0, 200);
    let r = &gw.rows()[0];
    assert_eq!(r.egress.as_deref(), Some("not_pq"));
    assert_eq!(r.tls_group.as_deref(), Some("X25519"));
    let report = gw.report();
    assert_eq!(report["egress"]["post_quantum_percent"], json!(0.0));
    assert_eq!(report["egress"]["by_host"][0]["key_exchange"]["X25519"], 1);
}

#[tokio::test]
async fn enforce_refuses_a_classical_upstream_before_sending_anything() {
    let up = tls_upstream("refuse", classical_only()).await;
    let gw = tls_gateway("refuse", "enforce", "enforce", &up).await;
    let (status, body) = gw.call().await;
    assert_eq!(status, 502);
    assert_eq!(body["error"]["code"], "egress_not_post_quantum");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("X25519"),
        "{body}"
    );
    // The handshake happened; the request never did.
    assert_eq!(up.handshakes.lock().unwrap().len(), 1);
    assert_eq!(up.requests.load(Ordering::SeqCst), 0);
    let r = &gw.rows()[0];
    assert_eq!(r.egress.as_deref(), Some("refused_not_pq"));
    assert_eq!(r.tls_group.as_deref(), Some("X25519"));
    assert_eq!(r.cost_micros, Some(0));
    let report = gw.report();
    assert_eq!(
        report["saves"]["enforced"]["calls_over_non_post_quantum_tls"],
        1
    );
    assert_eq!(report["egress"]["calls"], 0);
}

#[tokio::test]
async fn enforce_lets_a_post_quantum_upstream_through() {
    let up = tls_upstream("allow", pq_and_classical()).await;
    let gw = tls_gateway("allow", "enforce", "enforce", &up).await;
    assert_eq!(gw.call().await.0, 200);
    assert_eq!(up.requests.load(Ordering::SeqCst), 1);
    assert_eq!(gw.rows()[0].egress.as_deref(), Some("pq"));
}

#[tokio::test]
async fn enforce_in_shadow_mode_only_records_would_refuse() {
    let up = tls_upstream("shadow", classical_only()).await;
    let gw = tls_gateway("shadow", "shadow", "enforce", &up).await;
    assert_eq!(gw.call().await.0, 200);
    assert_eq!(up.requests.load(Ordering::SeqCst), 1);
    assert_eq!(gw.rows()[0].egress.as_deref(), Some("would_refuse_not_pq"));
    let saves = &gw.report()["saves"];
    assert_eq!(
        saves["would_have_in_shadow"]["calls_over_non_post_quantum_tls"],
        1
    );
}

#[tokio::test]
async fn a_shadow_request_on_an_enforcing_gateway_is_only_recorded() {
    let up = tls_upstream("shadow-header", classical_only()).await;
    let gw = tls_gateway("shadow-header", "enforce", "enforce", &up).await;
    // `X-Jackline-Mode: shadow` turns this request to shadow: it goes through.
    assert_eq!(gw.call_in(Some("shadow")).await.0, 200);
    assert_eq!(up.requests.load(Ordering::SeqCst), 1);
    assert_eq!(gw.rows()[0].egress.as_deref(), Some("would_refuse_not_pq"));
    // The next request, without the header, is still refused.
    assert_eq!(gw.call().await.0, 502);
    assert_eq!(up.requests.load(Ordering::SeqCst), 1);
    assert_eq!(gw.rows()[1].egress.as_deref(), Some("refused_not_pq"));
}

#[tokio::test]
async fn enforce_refuses_plain_http() {
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new().route(
        "/v1/responses",
        axum::routing::post(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            async { "{}" }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let gw = gateway(
        "plain",
        "enforce",
        "enforce",
        &format!("http://{addr}/v1"),
        "",
    )
    .await;
    let (status, body) = gw.call().await;
    assert_eq!(status, 502, "{body}");
    assert_eq!(requests.load(Ordering::SeqCst), 0);
    let r = &gw.rows()[0];
    assert_eq!(r.egress.as_deref(), Some("refused_not_pq"));
    assert_eq!(r.tls_version, None);
}

trait TomlPath {
    fn toml_path(&self) -> String;
}

impl TomlPath for std::path::Path {
    fn toml_path(&self) -> String {
        self.display().to_string().replace('\\', "\\\\")
    }
}
