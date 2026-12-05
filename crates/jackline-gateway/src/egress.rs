//! Post-quantum egress: which TLS key exchange each upstream call used, and a
//! guard that can refuse calls whose connection isn't post-quantum.
//!
//! reqwest doesn't report the negotiated key exchange group, so the gateway
//! finds it out itself:
//!
//! - Every key exchange group in the TLS config is wrapped, and the wrapper
//!   notes the group that completes a handshake in a task-local slot.
//! - A connector layer sets that slot around each new connection, so when the
//!   connection is ready it knows the group. In `enforce` mode it refuses the
//!   connection there, before any request byte is written.
//! - It records the group under the connection's addresses. Every response
//!   carries those addresses (`HttpInfo`), so a call on a pooled or HTTP/2
//!   connection finds the group of the connection it used.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};

use anyhow::{Context as _, Result};
use hyper_util::client::legacy::connect::{Connection, HttpInfo};
use rustls::crypto::{ActiveKeyExchange, SharedSecret, SupportedKxGroup};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::CertificateDer;
use rustls::{NamedGroup, ProtocolVersion, SupportedProtocolVersion};
use serde::Deserialize;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// What to do about upstream calls that don't use post-quantum key exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PqMode {
    /// Record the key exchange of every call (the default).
    #[default]
    Observe,
    /// Record it, and log a warning for each call that isn't post-quantum.
    Warn,
    /// Refuse to send a call over a connection that isn't post-quantum. In
    /// shadow mode the call goes through and is recorded as would-refuse.
    Enforce,
}

/// The `[egress]` section of `jackline.toml`.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct EgressConfig {
    #[serde(default)]
    pub pq: PqMode,
    /// A PEM file of certificates to trust for upstream TLS instead of the
    /// system's roots, for a private or test upstream.
    pub ca_file: Option<std::path::PathBuf>,
}

/// Groups that include a post-quantum key encapsulation (ML-KEM).
pub fn is_pq(group: NamedGroup) -> bool {
    matches!(
        group,
        NamedGroup::X25519MLKEM768
            | NamedGroup::secp256r1MLKEM768
            | NamedGroup::MLKEM512
            | NamedGroup::MLKEM768
            | NamedGroup::MLKEM1024
    )
}

/// The TLS of one upstream connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tls {
    /// `TLSv1.3` or `TLSv1.2`; `None` for plain HTTP.
    pub version: Option<String>,
    /// The negotiated key exchange group, for example `X25519MLKEM768`.
    /// `None` for plain HTTP, or a TLS 1.2 resumption (no key exchange).
    pub group: Option<String>,
    pub pq: bool,
}

impl Tls {
    fn describe(&self) -> String {
        match (&self.version, &self.group) {
            (None, _) => "plain HTTP, no TLS".into(),
            (Some(v), Some(g)) => format!("{v} with {g}"),
            (Some(v), None) => format!("{v} without a key exchange"),
        }
    }
}

/// A connection refused because its key exchange isn't post-quantum.
#[derive(Debug, Clone)]
pub struct NotPq {
    pub tls: Tls,
}

impl std::fmt::Display for NotPq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the upstream connection isn't post-quantum ({})",
            self.tls.describe()
        )
    }
}

impl std::error::Error for NotPq {}

/// The `NotPq` refusal behind a failed upstream call, if that is why it failed.
pub fn refusal<'a>(e: &'a (dyn std::error::Error + 'static)) -> Option<&'a NotPq> {
    let mut cur = Some(e);
    while let Some(err) = cur {
        if let Some(n) = err.downcast_ref::<NotPq>() {
            return Some(n);
        }
        cur = err.source();
    }
    None
}

/// Connections the gateway is or was using, by their addresses.
const MAX_CONNECTIONS: usize = 4096;

pub struct Egress {
    conns: Mutex<HashMap<(SocketAddr, SocketAddr), (Tls, u64)>>,
    next: AtomicU64,
}

impl Egress {
    pub fn new() -> Self {
        Egress {
            conns: Mutex::new(HashMap::new()),
            next: AtomicU64::new(0),
        }
    }

    fn remember(&self, key: (SocketAddr, SocketAddr), tls: Tls) {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let mut conns = self.conns.lock().expect("egress lock");
        // A new connection with a reused address replaces the old entry
        // before any response can arrive on it.
        conns.insert(key, (tls, n));
        if conns.len() > MAX_CONNECTIONS {
            // Forget the oldest half. A live connection that old is reported
            // as unknown rather than guessed.
            let keep_from = n.saturating_sub(MAX_CONNECTIONS as u64 / 2);
            conns.retain(|_, (_, seq)| *seq >= keep_from);
        }
    }

    /// The TLS of the connection a response came over. `None` if it isn't
    /// known (the connection was forgotten, or the response has no addresses).
    pub fn lookup(&self, extensions: &http::Extensions) -> Option<Tls> {
        let info = extensions.get::<HttpInfo>()?;
        let conns = self.conns.lock().expect("egress lock");
        conns
            .get(&(info.local_addr(), info.remote_addr()))
            .map(|(t, _)| t.clone())
    }
}

tokio::task_local! {
    /// Where the wrapped key exchange notes the group, during a connect.
    static NEGOTIATED: Arc<Mutex<Option<NamedGroup>>>;
}

fn note(group: NamedGroup) {
    let _ = NEGOTIATED.try_with(|slot| *slot.lock().expect("slot lock") = Some(group));
}

/// A key exchange group that notes when it completes a handshake.
#[derive(Debug)]
struct Noting(&'static dyn SupportedKxGroup);

impl SupportedKxGroup for Noting {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, rustls::Error> {
        Ok(Box::new(NotingActive(self.0.start()?)))
    }
    fn ffdhe_group(&self) -> Option<rustls::ffdhe_groups::FfdheGroup<'static>> {
        self.0.ffdhe_group()
    }
    fn name(&self) -> NamedGroup {
        self.0.name()
    }
    fn fips(&self) -> bool {
        self.0.fips()
    }
    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        self.0.usable_for_version(version)
    }
}

struct NotingActive(Box<dyn ActiveKeyExchange>);

impl ActiveKeyExchange for NotingActive {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, rustls::Error> {
        let group = self.0.group();
        let secret = self.0.complete(peer_pub_key)?;
        note(group);
        Ok(secret)
    }
    fn complete_for_tls_version(
        self: Box<Self>,
        peer_pub_key: &[u8],
        tls_version: &SupportedProtocolVersion,
    ) -> Result<SharedSecret, rustls::Error> {
        let group = self.0.group();
        let secret = self.0.complete_for_tls_version(peer_pub_key, tls_version)?;
        note(group);
        Ok(secret)
    }
    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        self.0.hybrid_component()
    }
    /// The server chose the classical half of a hybrid share (for example
    /// X25519 out of X25519MLKEM768): that half is what was negotiated.
    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, rustls::Error> {
        let group = self.0.hybrid_component().map(|(g, _)| g);
        let secret = self.0.complete_hybrid_component(peer_pub_key)?;
        if let Some(g) = group {
            note(g);
        }
        Ok(secret)
    }
    fn pub_key(&self) -> &[u8] {
        self.0.pub_key()
    }
    fn ffdhe_group(&self) -> Option<rustls::ffdhe_groups::FfdheGroup<'static>> {
        self.0.ffdhe_group()
    }
    fn group(&self) -> NamedGroup {
        self.0.group()
    }
}

/// aws-lc-rs with its default groups, in its order (post-quantum first, with
/// rustls's `prefer-post-quantum`), each wrapped to note the negotiated one.
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    static GROUPS: OnceLock<Vec<&'static dyn SupportedKxGroup>> = OnceLock::new();
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    let groups = GROUPS.get_or_init(|| {
        provider
            .kx_groups
            .iter()
            .map(|g| &*Box::leak(Box::new(Noting(*g))) as &'static dyn SupportedKxGroup)
            .collect()
    });
    provider.kx_groups = groups.clone();
    Arc::new(provider)
}

/// The TLS config for upstream calls: the system's roots (or only those in
/// `ca_file`), HTTP/2 and HTTP/1.1, TLS 1.2 and 1.3.
pub fn tls_config(ca_file: Option<&Path>) -> Result<rustls::ClientConfig> {
    let provider = provider();
    let builder = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?;
    let mut config = match ca_file {
        None => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(rustls_platform_verifier::Verifier::new(
                provider,
            )?))
            .with_no_client_auth(),
        Some(path) => {
            let mut roots = rustls::RootCertStore::empty();
            for cert in CertificateDer::pem_file_iter(path)
                .with_context(|| format!("can't read {}", path.display()))?
            {
                roots.add(cert.with_context(|| format!("in {}", path.display()))?)?;
            }
            if roots.is_empty() {
                anyhow::bail!("no certificates in {}", path.display());
            }
            builder.with_root_certificates(roots).with_no_client_auth()
        }
    };
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(config)
}

impl Default for Egress {
    fn default() -> Self {
        Self::new()
    }
}

/// Adds `EgressConnector` to reqwest's connector. Clients that share an
/// `Egress` share its record of connections; each decides for itself whether
/// to refuse, so an enforcing gateway can still send a shadow request.
#[derive(Clone)]
pub struct EgressLayer {
    pub egress: Arc<Egress>,
    /// Refuse connections that aren't post-quantum.
    pub refuse: bool,
}

impl<S> tower_layer::Layer<S> for EgressLayer {
    type Service = EgressConnector<S>;
    fn layer(&self, inner: S) -> Self::Service {
        EgressConnector {
            inner,
            egress: self.egress.clone(),
            refuse: self.refuse,
        }
    }
}

/// Learns the key exchange of each new connection, records it, and refuses
/// the connection if it must be post-quantum and isn't.
#[derive(Clone)]
pub struct EgressConnector<S> {
    inner: S,
    egress: Arc<Egress>,
    refuse: bool,
}

impl<S, R> tower_service::Service<R> for EgressConnector<S>
where
    S: tower_service::Service<R>,
    S::Response: Connection + Send + 'static,
    S::Error: Into<BoxError>,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, BoxError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, req: R) -> Self::Future {
        let slot = Arc::new(Mutex::new(None));
        let connecting = NEGOTIATED.scope(slot.clone(), self.inner.call(req));
        let egress = self.egress.clone();
        let refuse = self.refuse;
        Box::pin(async move {
            let conn = connecting.await.map_err(Into::into)?;
            let mut extras = http::Extensions::new();
            conn.connected().get_extras(&mut extras);
            let group = *slot.lock().expect("slot lock");
            let tls = match extras.get::<reqwest::tls::TlsInfo>() {
                None => Tls {
                    version: None,
                    group: None,
                    pq: false,
                },
                Some(info) => Tls {
                    version: Some(
                        match info.version() {
                            Some(reqwest::tls::Version::TLS_1_3) => "TLSv1.3",
                            Some(reqwest::tls::Version::TLS_1_2) => "TLSv1.2",
                            _ => "TLS",
                        }
                        .to_string(),
                    ),
                    group: group.map(|g| format!("{g:?}")),
                    pq: group.is_some_and(is_pq),
                },
            };
            if refuse && !tls.pq {
                // Dropping the connection sends nothing on it.
                return Err(Box::new(NotPq { tls }) as BoxError);
            }
            if let Some(info) = extras.get::<HttpInfo>() {
                egress.remember((info.local_addr(), info.remote_addr()), tls);
            }
            Ok(conn)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_groups_are_pq_and_classical_ones_are_not() {
        assert!(is_pq(NamedGroup::X25519MLKEM768));
        assert!(is_pq(NamedGroup::secp256r1MLKEM768));
        assert!(!is_pq(NamedGroup::X25519));
        assert!(!is_pq(NamedGroup::secp256r1));
    }

    #[test]
    fn the_default_order_offers_post_quantum_first() {
        let p = provider();
        assert_eq!(p.kx_groups[0].name(), NamedGroup::X25519MLKEM768);
    }

    #[test]
    fn a_reused_address_gets_the_new_connections_tls() {
        let e = Egress::new();
        let key: (SocketAddr, SocketAddr) = (
            "127.0.0.1:5000".parse().unwrap(),
            "10.0.0.1:443".parse().unwrap(),
        );
        let tls = |g: &str, pq| Tls {
            version: Some("TLSv1.3".into()),
            group: Some(g.into()),
            pq,
        };
        e.remember(key, tls("X25519", false));
        e.remember(key, tls("X25519MLKEM768", true));
        let conns = e.conns.lock().unwrap();
        assert_eq!(conns[&key].0, tls("X25519MLKEM768", true));
    }

    #[test]
    fn old_connections_are_forgotten_past_the_limit() {
        let e = Egress::new();
        let tls = Tls {
            version: None,
            group: None,
            pq: false,
        };
        for port in 0..(MAX_CONNECTIONS as u16 + 1) {
            let local: SocketAddr = format!("127.0.0.1:{}", 1024 + port).parse().unwrap();
            e.remember((local, "10.0.0.1:443".parse().unwrap()), tls.clone());
        }
        assert!(e.conns.lock().unwrap().len() <= MAX_CONNECTIONS / 2 + 1);
    }
}
