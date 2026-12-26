//! An egress proxy for sandboxed agents (`[proxy]`).
//!
//! A shell tool can open any connection, going around the gateway. In a
//! sandbox whose only route out is the gateway, this forward proxy closes that
//! gap: `HTTPS_PROXY` and `HTTP_PROXY` point at it, and every connection is
//! checked against the policy's `allow_hosts`, deny by default, and journaled
//! in the same hash chain as model calls (endpoint `connect`).
//!
//! - **Identity:** the proxy URL's credentials. The user name is the scope,
//!   percent-encoded (`agents%2Ftask%3A1`), optionally followed by `+` and a
//!   run id; the password is a gateway key. Tools that only take a proxy URL
//!   (pip, git, curl, npm) work: `http://agents%2Ftask%3A1:KEY@gateway:3128`.
//! - **Addresses:** the host is resolved once, every address is checked, and
//!   the proxy connects to the address it checked, so a name that later
//!   resolves elsewhere can't slip past. Private, loopback, link-local and
//!   other special addresses are refused unless `allow_private = true`.
//! - **Shadow mode** journals what would be blocked and lets it through.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::config::Mode;
use crate::journal::{Finish, Start};
use crate::scope::Scope;
use crate::server::{now_ms, App};

/// The `[proxy]` section.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ProxyConfig {
    /// Where to listen, like `0.0.0.0:3128`. No proxy without it.
    pub listen: Option<SocketAddr>,
    /// Allow connections to private, loopback and link-local addresses.
    #[serde(default)]
    pub allow_private: bool,
    /// New connections a minute, per scope.
    pub connections_per_minute: Option<u64>,
    /// Bytes a connection may carry, both ways together.
    pub max_bytes: Option<u64>,
}

/// The longest request head the proxy reads.
const MAX_HEAD: usize = 16 * 1024;

/// One `allow_hosts` entry: `example.com` (ports 80 and 443),
/// `example.com:8443`, `*.example.com` (any subdomain, not the domain
/// itself), and `:*` for any port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRule {
    host: String,
    wildcard: bool,
    port: Option<u16>,
    any_port: bool,
}

impl HostRule {
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        let s = s.trim().to_ascii_lowercase();
        let (host, port) = match s.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') || h.starts_with('[') => {
                (h.to_string(), Some(p.to_string()))
            }
            _ => (s.clone(), None),
        };
        let (any_port, port) = match port.as_deref() {
            None => (false, None),
            Some("*") => (true, None),
            Some(p) => (
                false,
                Some(
                    p.parse::<u16>()
                        .map_err(|_| anyhow::anyhow!("bad port in allow_hosts entry {s:?}"))?,
                ),
            ),
        };
        let (wildcard, host) = match host.strip_prefix("*.") {
            Some(h) => (true, h.to_string()),
            None => (false, host),
        };
        if host.is_empty() || host.contains('*') || host.contains('/') {
            anyhow::bail!("bad allow_hosts entry {s:?}");
        }
        Ok(HostRule {
            host: host.trim_matches(['[', ']']).to_string(),
            wildcard,
            port,
            any_port,
        })
    }

    pub fn allows(&self, host: &str, port: u16) -> bool {
        let host = host.to_ascii_lowercase();
        let host = host.trim_end_matches('.');
        let name_ok = if self.wildcard {
            host.len() > self.host.len() + 1
                && host.ends_with(&self.host)
                && host.as_bytes()[host.len() - self.host.len() - 1] == b'.'
        } else {
            host == self.host
        };
        let port_ok = self.any_port
            || match self.port {
                Some(p) => p == port,
                None => port == 443 || port == 80,
            };
        name_ok && port_ok
    }
}

impl std::fmt::Display for HostRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.wildcard {
            write!(f, "*.")?;
        }
        write!(f, "{}", self.host)?;
        match (self.any_port, self.port) {
            (true, _) => write!(f, ":*"),
            (false, Some(p)) => write!(f, ":{p}"),
            _ => Ok(()),
        }
    }
}

/// An address the proxy refuses unless `allow_private`.
pub fn is_special(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64 // 100.64/10, shared
                || v4.octets()[0] == 0
                || v4.octets()[0] == 198 && (v4.octets()[1] & 0xfe) == 18 // 198.18/15 benchmarking
                || v4.octets()[0] >= 240 // reserved/future use
        }
        IpAddr::V6(v6) => {
            // IPv4-mapped (::ffff:a.b.c.d) and IPv4-compatible (::a.b.c.d) must
            // be judged by their embedded IPv4 address.
            let seg = v6.segments();
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_special(IpAddr::V4(v4));
            }
            if seg[..6] == [0, 0, 0, 0, 0, 0] {
                let embedded = Ipv4Addr::new(
                    (seg[6] >> 8) as u8,
                    seg[6] as u8,
                    (seg[7] >> 8) as u8,
                    seg[7] as u8,
                );
                return is_special(IpAddr::V4(embedded));
            }
            // Only global unicast (2000::/3) is routable; everything else is
            // special, including loopback, unique-local, link/site-local,
            // multicast, NAT64 (64:ff9b::/96), discard (100::/64) and
            // documentation (2001:db8::/32, 3fff::/20).
            if (seg[0] & 0xe000) != 0x2000 {
                return true;
            }
            let teredo = seg[0] == 0x2001 && seg[1] == 0x0000; // 2001::/32
            let benchmarking = seg[0] == 0x2001 && seg[1] == 0x0002; // 2001:2::/48
            let orchid = seg[0] == 0x2001 && (seg[1] & 0xfff0) == 0x0010; // 2001:10::/28
            let orchid2 = seg[0] == 0x2001 && (seg[1] & 0xfff0) == 0x0020; // 2001:20::/28
            let documentation = (seg[0] == 0x2001 && seg[1] == 0x0db8) // 2001:db8::/32
                || (seg[0] == 0x3fff && (seg[1] & 0xf000) == 0); // 3fff::/20
            let six_to_four = seg[0] == 0x2002; // 2002::/16 embeds IPv4
            teredo || benchmarking || orchid || orchid2 || documentation || six_to_four
        }
    }
}

/// Start the proxy, if `[proxy] listen` is set.
pub async fn serve(app: Arc<App>) -> anyhow::Result<()> {
    let Some(listen) = app.config.proxy.listen else {
        return Ok(());
    };
    let listener = TcpListener::bind(listen).await?;
    tracing::info!(%listen, "jackline egress proxy listening");
    run(app, listener).await;
    Ok(())
}

/// Accept connections on `listener` until the task is dropped.
pub async fn run(app: Arc<App>, listener: TcpListener) {
    let rates = Arc::new(Mutex::new(HashMap::<(String, u64), u64>::new()));
    // Bound concurrent connections so slow or idle clients can't exhaust
    // tasks/sockets (slowloris).
    let slots = Arc::new(tokio::sync::Semaphore::new(256));
    loop {
        let Ok((client, _)) = listener.accept().await else {
            continue;
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            drop(client);
            continue;
        };
        let (app, rates) = (app.clone(), rates.clone());
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(e) = handle(app, client, rates).await {
                tracing::debug!(error = %e, "proxy connection ended");
            }
        });
    }
}

struct Request {
    method: String,
    host: String,
    port: u16,
    /// For plain HTTP: the request head rewritten to origin form.
    forward_head: Option<Vec<u8>>,
    /// Bytes after the head that were already read.
    rest: Vec<u8>,
    auth: Option<String>,
}

async fn read_request(client: &mut TcpStream) -> anyhow::Result<Request> {
    let mut buf = Vec::with_capacity(1024);
    let end = loop {
        let mut chunk = [0u8; 2048];
        let n = client.read(&mut chunk).await?;
        if n == 0 {
            anyhow::bail!("closed before the request head");
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        if buf.len() > MAX_HEAD {
            anyhow::bail!("request head too long");
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).to_string();
    let rest = buf[end..].to_vec();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let mut parts = first.split(' ');
    let (method, target, version) = (
        parts.next().unwrap_or_default().to_string(),
        parts.next().unwrap_or_default().to_string(),
        parts.next().unwrap_or("HTTP/1.1").to_string(),
    );
    let mut auth = None;
    let mut kept: Vec<&str> = Vec::new();
    for l in lines.clone() {
        if l.is_empty() {
            continue;
        }
        let (name, value) = l.split_once(':').unwrap_or((l, ""));
        match name.trim().to_ascii_lowercase().as_str() {
            "proxy-authorization" => auth = Some(value.trim().to_string()),
            // One request per forwarded connection: the origin closes it after
            // the response, so the connection ends and is journaled.
            "proxy-connection" | "connection" | "keep-alive" => {}
            // Never forward the client's Host: it may name a different virtual
            // host than the allowlisted target. We set it below.
            "host" => {}
            _ => kept.push(l),
        }
    }
    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(&target, 443)?;
        return Ok(Request {
            method,
            host,
            port,
            forward_head: None,
            rest,
            auth,
        });
    }
    // Plain HTTP with an absolute URI: forward it in origin form.
    let url = reqwest::Url::parse(&target)
        .map_err(|_| anyhow::anyhow!("not a proxy request: {target}"))?;
    if url.scheme() != "http" {
        anyhow::bail!("only http:// can be forwarded without CONNECT");
    }
    let host = url.host_str().unwrap_or_default().to_string();
    let port = url.port().unwrap_or(80);
    let path = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_string(),
    };
    let mut fwd = format!("{method} {path} {version}\r\n");
    let host_header = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    fwd.push_str(&format!("host: {host_header}\r\n"));
    for l in kept {
        fwd.push_str(l);
        fwd.push_str("\r\n");
    }
    fwd.push_str("connection: close\r\n\r\n");
    Ok(Request {
        method,
        host,
        port,
        forward_head: Some(fwd.into_bytes()),
        rest,
        auth,
    })
}

fn split_host_port(target: &str, default: u16) -> anyhow::Result<(String, u16)> {
    if let Some(v6) = target.strip_prefix('[') {
        let (h, rest) = v6
            .split_once(']')
            .ok_or_else(|| anyhow::anyhow!("bad target"))?;
        let port = rest
            .strip_prefix(':')
            .map(str::parse)
            .transpose()?
            .unwrap_or(default);
        return Ok((h.to_string(), port));
    }
    match target.rsplit_once(':') {
        Some((h, p)) => Ok((h.to_string(), p.parse()?)),
        None => Ok((target.to_string(), default)),
    }
}

/// The scope and run from `Basic` credentials, if the key is a gateway key.
fn identify(app: &App, auth: Option<&str>) -> Option<(Scope, Option<String>, String)> {
    use base64::Engine;
    let encoded = auth?
        .strip_prefix("Basic ")
        .or_else(|| auth?.strip_prefix("basic "))?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    // Clients may decode the user name first (curl does), and a scope can
    // contain `:`; a gateway key can't, so the key follows the last one.
    let (user, key) = text.rsplit_once(':')?;
    let key = app.key_for(key)?;
    let user = percent_decode(user);
    let (scope, run) = match user.split_once('+') {
        Some((s, r)) if !r.is_empty() => (s.to_string(), Some(r.to_string())),
        _ => (user, None),
    };
    let asked = if scope.is_empty() {
        None
    } else {
        Some(Scope::parse(&scope).ok()?)
    };
    // A key that stands for a scope sets it; the user name may only narrow it.
    let scope = key.resolve(asked).ok()?;
    Some((scope, run.or(key.run), key.key_id))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hi = (b[i + 1] as char).to_digit(16);
            let lo = (b[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn reply(client: &mut TcpStream, status: &str, extra: &str, body: &str) {
    let msg = format!(
        "HTTP/1.1 {status}\r\n{extra}content-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = client.write_all(msg.as_bytes()).await;
}

async fn handle(
    app: Arc<App>,
    mut client: TcpStream,
    rates: Arc<Mutex<HashMap<(String, u64), u64>>>,
) -> anyhow::Result<()> {
    let t0 = Instant::now();
    let read = match tokio::time::timeout(Duration::from_secs(30), read_request(&mut client)).await
    {
        Ok(r) => r,
        Err(_) => Err(anyhow::anyhow!("timed out reading the request head")),
    };
    let req = match read {
        Ok(r) => r,
        Err(e) => {
            reply(
                &mut client,
                "400 Bad Request",
                "",
                &format!("Jackline proxy: {e}\n"),
            )
            .await;
            return Ok(());
        }
    };
    let Some((scope, run, key_id)) = identify(&app, req.auth.as_deref()) else {
        app.metrics.count("proxy_unauthorized");
        reply(
            &mut client,
            "407 Proxy Authentication Required",
            "proxy-authenticate: Basic realm=\"jackline\"\r\n",
            "Jackline proxy: put the scope and a gateway key in the proxy URL, like http://agents%2Ftask%3A1:KEY@gateway:3128\n",
        )
        .await;
        return Ok(());
    };
    // The kill switch and suspended keys stop egress too.
    if let Some(frozen) = app.controls.frozen() {
        app.metrics.count("proxy_gateway_frozen");
        reply(
            &mut client,
            "403 Forbidden",
            "",
            &format!(
                "Jackline proxy: the gateway is frozen ({})\n",
                frozen.reason
            ),
        )
        .await;
        return Ok(());
    }
    if let Some(suspended) = app.controls.suspension(&key_id) {
        app.metrics.count("proxy_key_suspended");
        reply(
            &mut client,
            "403 Forbidden",
            "",
            &format!(
                "Jackline proxy: this gateway key is suspended ({})\n",
                suspended.reason
            ),
        )
        .await;
        return Ok(());
    }
    let shadow = app.config.mode == Mode::Shadow;
    let started = now_ms();
    let run_id = run.unwrap_or_else(|| app.new_run_id());
    let target = format!("{}:{}", req.host, req.port);

    // What the policy says about the host.
    let policy = app.config.policies.select(None, &scope).ok().flatten();
    let host_rule = policy
        .as_ref()
        .and_then(|p| p.host_allowed(&req.host, req.port));
    let mut refusal: Option<(&str, String)> = match host_rule {
        Some(true) => None,
        Some(false) => Some((
            "not_allowed",
            format!("{target} isn't in this agent's allow_hosts"),
        )),
        None => Some((
            "not_allowed",
            "no allow_hosts applies to this scope, so every host is refused".to_string(),
        )),
    };

    // Rate limit, per scope and minute.
    if refusal.is_none() {
        if let Some(limit) = app.config.proxy.connections_per_minute {
            let minute = started / 60_000;
            let mut r = rates.lock().expect("rates lock");
            r.retain(|(_, m), _| *m == minute);
            let n = r.entry((scope.as_string(), minute)).or_default();
            *n += 1;
            if *n > limit {
                refusal = Some((
                    "rate",
                    format!(
                        "more than {limit} connections a minute for {}",
                        scope.as_string()
                    ),
                ));
            }
        }
    }

    // Resolve once, check every address, connect to one that was checked.
    let mut resolved: Vec<SocketAddr> = Vec::new();
    if refusal.is_none() || shadow {
        match tokio::time::timeout(
            Duration::from_secs(10),
            tokio::net::lookup_host((req.host.as_str(), req.port)),
        )
        .await
        {
            Ok(Ok(addrs)) => resolved = addrs.collect(),
            _ => {
                if refusal.is_none() {
                    refusal = Some(("unresolved", format!("{} doesn't resolve", req.host)));
                }
            }
        }
        if refusal.is_none() && !app.config.proxy.allow_private {
            if let Some(a) = resolved.iter().find(|a| is_special(a.ip())) {
                refusal = Some((
                    "private_address",
                    format!(
                        "{} resolves to {}, a private or special address",
                        req.host,
                        a.ip()
                    ),
                ));
            }
        }
    }

    let verdict = match (&refusal, shadow) {
        (None, _) => "ok".to_string(),
        (Some(_), true) => "would_block_egress".to_string(),
        (Some(_), false) => "blocked_egress".to_string(),
    };
    app.metrics.count(&format!("proxy_{verdict}"));
    let mut detail = json!({"method": req.method, "target": target});
    if let Some((rule, msg)) = &refusal {
        detail["rule"] = json!(rule);
        detail["reason"] = json!(msg);
    }
    let row = app.journal.start(&Start {
        run_id: run_id.clone(),
        started_ms: started,
        scope: scope.as_string(),
        endpoint: "connect".into(),
        key_id: Some(key_id.clone()),
        model: None,
        price_key: None,
        stream: false,
        mode: app.config.mode.as_str().into(),
        verdict: verdict.clone(),
        detail: Some(detail.to_string()),
        reserved_micros: 0,
        input_bound: 0,
        output_cap: 0,
        request_hash: String::new(),
        overhead_us: t0.elapsed().as_micros() as u64,
        payload_mode: "none".into(),
    });
    let row = match row {
        Ok(id) => Some(id),
        Err(e) => {
            tracing::error!(error = %e, "journal write failed for a proxy connection");
            if app.config.on_journal_error == crate::config::OnJournalError::Closed {
                reply(
                    &mut client,
                    "503 Service Unavailable",
                    "",
                    "Jackline proxy: the journal can't be written\n",
                )
                .await;
                return Ok(());
            }
            None
        }
    };
    let finish = |status: u16, note: String, up: u64, down: u64| {
        if let Some(id) = row {
            let f = Finish {
                finished_ms: now_ms(),
                status,
                cost_micros: Some(0),
                note: Some(format!("{note}; {up} bytes out, {down} bytes in")),
                upstream_host: Some(target.clone()),
                ..Finish::default()
            };
            if let Err(e) = app.journal.finish(id, &f) {
                tracing::error!(error = %e, "journal write failed for a proxy connection");
            }
        }
    };

    if let (Some((_, msg)), false) = (&refusal, shadow) {
        let status = if refusal.as_ref().is_some_and(|(r, _)| *r == "rate") {
            "429 Too Many Requests"
        } else {
            "403 Forbidden"
        };
        reply(&mut client, status, "", &format!("Jackline proxy: {msg}\n")).await;
        finish(
            if status.starts_with("429") { 429 } else { 403 },
            format!("refused: {msg}"),
            0,
            0,
        );
        return Ok(());
    }

    // Connect to a checked address.
    let mut upstream = None;
    for a in &resolved {
        if let Ok(Ok(s)) =
            tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(a)).await
        {
            upstream = Some(s);
            break;
        }
    }
    let Some(mut upstream) = upstream else {
        reply(
            &mut client,
            "502 Bad Gateway",
            "",
            &format!("Jackline proxy: can't connect to {target}\n"),
        )
        .await;
        finish(502, "couldn't connect".into(), 0, 0);
        return Ok(());
    };
    match &req.forward_head {
        None => {
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await?
        }
        Some(head) => upstream.write_all(head).await?,
    }
    if !req.rest.is_empty() {
        upstream.write_all(&req.rest).await?;
    }
    let cap = app.config.proxy.max_bytes.unwrap_or(u64::MAX);
    let (up, down, capped) = pump(&mut client, &mut upstream, cap, req.rest.len() as u64).await;
    let note = if capped {
        "closed at max_bytes"
    } else {
        "closed"
    };
    finish(200, note.into(), up, down);
    Ok(())
}

/// Copy both ways until either side closes or `cap` bytes have passed.
async fn pump(
    client: &mut TcpStream,
    upstream: &mut TcpStream,
    cap: u64,
    already: u64,
) -> (u64, u64, bool) {
    let (mut cr, mut cw) = client.split();
    let (mut ur, mut uw) = upstream.split();
    let total = std::sync::atomic::AtomicU64::new(already);
    let (mut up, mut down) = (already, 0u64);
    let mut capped = false;
    let mut a = [0u8; 16 * 1024];
    let mut b = [0u8; 16 * 1024];
    loop {
        tokio::select! {
            r = cr.read(&mut a) => match r {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if total.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed) + n as u64 > cap { capped = true; break; }
                    up += n as u64;
                    if uw.write_all(&a[..n]).await.is_err() { break; }
                }
            },
            r = ur.read(&mut b) => match r {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if total.fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed) + n as u64 > cap { capped = true; break; }
                    down += n as u64;
                    if cw.write_all(&b[..n]).await.is_err() { break; }
                }
            },
        }
    }
    let _ = cw.shutdown().await;
    let _ = uw.shutdown().await;
    (up, down, capped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_rules_match_names_and_ports() {
        let r = HostRule::parse("pypi.org").unwrap();
        assert!(r.allows("pypi.org", 443) && r.allows("PyPI.org", 80));
        assert!(
            !r.allows("pypi.org", 8443)
                && !r.allows("evil-pypi.org", 443)
                && !r.allows("x.pypi.org", 443)
        );
        let w = HostRule::parse("*.github.com").unwrap();
        assert!(w.allows("api.github.com", 443) && w.allows("a.b.github.com", 443));
        assert!(
            !w.allows("github.com", 443)
                && !w.allows("notgithub.com", 443)
                && !w.allows("api.github.com.evil.io", 443)
        );
        let p = HostRule::parse("registry.example:8443").unwrap();
        assert!(p.allows("registry.example", 8443) && !p.allows("registry.example", 443));
        assert!(HostRule::parse("example.com:*")
            .unwrap()
            .allows("example.com", 22));
        for s in [
            "pypi.org",
            "*.github.com",
            "registry.example:8443",
            "example.com:*",
        ] {
            assert_eq!(HostRule::parse(s).unwrap().to_string(), s);
        }
        assert!(
            HostRule::parse("*").is_err()
                && HostRule::parse("a.*.com").is_err()
                && HostRule::parse("x:port").is_err()
        );
    }

    #[test]
    fn special_addresses_are_recognised() {
        for a in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.1",
            "172.16.5.5",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::127.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
            "2001::1",
            "2001:db8::1",
            "fec0::1",
            "3fff::1",
        ] {
            assert!(is_special(a.parse().unwrap()), "{a}");
        }
        for a in ["8.8.8.8", "140.82.112.3", "2606:4700::1111"] {
            assert!(!is_special(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn credentials_carry_the_scope_and_run() {
        assert_eq!(percent_decode("agents%2Ftask%3A1"), "agents/task:1");
        assert_eq!(percent_decode("a%zz%2"), "a%zz%2");
        assert_eq!(percent_decode("é%4"), "é%4");
        assert_eq!(
            split_host_port("[::1]:8443", 443).unwrap(),
            ("::1".to_string(), 8443)
        );
        assert_eq!(
            split_host_port("example.com", 443).unwrap(),
            ("example.com".to_string(), 443)
        );
    }
}
