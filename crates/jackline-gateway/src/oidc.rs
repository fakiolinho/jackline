//! OIDC bearer-token authentication for the admin API.
//!
//! Tokens are verified locally against the provider's JWKS (RS256/384/512 and
//! ES256/384) with exact issuer and audience checks, expiry/not-before checks
//! and group-to-role mapping. Keys are cached and refreshed on expiry or an
//! unknown `kid`; nothing depends on a provider SDK.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use base64::Engine;
use ring::signature::{self, RsaPublicKeyComponents, UnparsedPublicKey};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::config::{AdminRole, OidcConfig};

/// The admin identity proven by a verified OIDC token.
#[derive(Debug, Clone)]
pub struct OidcIdentity {
    pub actor: String,
    pub role: AdminRole,
}

#[derive(Debug)]
pub enum OidcError {
    /// The token is malformed, has an invalid signature, or failed a claim check.
    Invalid(String),
    /// The token is valid but maps to no Jackline admin role.
    Forbidden(String),
    /// The JWKS provider could not be reached.
    Unavailable(String),
}

impl std::fmt::Display for OidcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OidcError::Invalid(m) | OidcError::Forbidden(m) | OidcError::Unavailable(m) => {
                f.write_str(m)
            }
        }
    }
}

struct KeyCache {
    keys: Vec<JwkKey>,
    fetched: Instant,
}

#[derive(Clone)]
enum JwkKey {
    Rsa {
        kid: String,
        alg: String,
        n: Vec<u8>,
        e: Vec<u8>,
    },
    Ec {
        kid: String,
        alg: String,
        point: Vec<u8>,
    },
}

impl JwkKey {
    fn kid(&self) -> &str {
        match self {
            JwkKey::Rsa { kid, .. } | JwkKey::Ec { kid, .. } => kid,
        }
    }

    fn alg(&self) -> &str {
        match self {
            JwkKey::Rsa { alg, .. } | JwkKey::Ec { alg, .. } => alg,
        }
    }

    fn matches(&self, kid: &str, alg: &str) -> bool {
        self.alg() == alg && (kid.is_empty() || self.kid() == kid)
    }

    fn verify(&self, message: &[u8], sig: &[u8]) -> bool {
        match self {
            JwkKey::Rsa { alg, n, e, .. } => {
                let key = RsaPublicKeyComponents {
                    n: n.as_slice(),
                    e: e.as_slice(),
                };
                let params = match alg.as_str() {
                    "RS256" => &signature::RSA_PKCS1_2048_8192_SHA256,
                    "RS384" => &signature::RSA_PKCS1_2048_8192_SHA384,
                    "RS512" => &signature::RSA_PKCS1_2048_8192_SHA512,
                    _ => return false,
                };
                key.verify(params, message, sig).is_ok()
            }
            JwkKey::Ec { alg, point, .. } => {
                let params = match alg.as_str() {
                    "ES256" => &signature::ECDSA_P256_SHA256_FIXED,
                    "ES384" => &signature::ECDSA_P384_SHA384_FIXED,
                    _ => return false,
                };
                UnparsedPublicKey::new(params, point.as_slice())
                    .verify(message, sig)
                    .is_ok()
            }
        }
    }
}

pub struct OidcVerifier {
    issuer: String,
    audience: String,
    jwks_url: String,
    groups_claim: String,
    cache_seconds: u64,
    role_map: HashMap<String, AdminRole>,
    subject_role_map: HashMap<String, AdminRole>,
    client: reqwest::Client,
    keys: RwLock<KeyCache>,
}

impl OidcVerifier {
    /// Build the verifier and fetch the provider's JWKS (or discovery document
    /// and then JWKS) at startup, so misconfiguration fails closed.
    pub async fn connect(config: &OidcConfig) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .connect_timeout(Duration::from_secs(5))
            .build()
            .context("can't build the OIDC HTTP client")?;
        let jwks_url = match &config.jwks_url {
            Some(url) => url.clone(),
            None => discover_jwks_url(&client, &config.issuer).await?,
        };
        let keys = fetch_jwks(&client, &jwks_url).await?;
        Ok(OidcVerifier {
            issuer: config.issuer.clone(),
            audience: config.audience.clone(),
            jwks_url,
            groups_claim: config.groups_claim.clone(),
            cache_seconds: config.cache_seconds,
            role_map: config
                .role_map
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect(),
            subject_role_map: config
                .subject_role_map
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect(),
            client,
            keys: RwLock::new(KeyCache {
                keys,
                fetched: Instant::now(),
            }),
        })
    }

    /// Verify an OIDC JWT and map its groups to an admin role.
    pub async fn verify(&self, token: &str) -> std::result::Result<OidcIdentity, OidcError> {
        if token.is_empty() || token.len() > 16 * 1024 {
            return Err(OidcError::Invalid("token is empty or too large".into()));
        }
        let mut parts = token.split('.');
        let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(OidcError::Invalid("token isn't a three-part JWT".into()));
        };
        let header: Value =
            serde_json::from_slice(&decode_b64(header_b64).map_err(OidcError::Invalid)?)
                .map_err(|_| OidcError::Invalid("JWT header isn't valid JSON".into()))?;
        let alg = header
            .get("alg")
            .and_then(Value::as_str)
            .ok_or_else(|| OidcError::Invalid("JWT header has no alg".into()))?;
        if !matches!(alg, "RS256" | "RS384" | "RS512" | "ES256" | "ES384") {
            return Err(OidcError::Invalid(format!(
                "JWT alg `{alg}` isn't supported"
            )));
        }
        let kid = header.get("kid").and_then(Value::as_str).unwrap_or("");
        let sig = decode_b64(sig_b64).map_err(OidcError::Invalid)?;
        let key = self.find_key(kid, alg).await?;
        let signed = format!("{header_b64}.{payload_b64}");
        if !key.verify(signed.as_bytes(), &sig) {
            return Err(OidcError::Invalid("JWT signature is invalid".into()));
        }
        let claims: Value =
            serde_json::from_slice(&decode_b64(payload_b64).map_err(OidcError::Invalid)?)
                .map_err(|_| OidcError::Invalid("JWT payload isn't valid JSON".into()))?;
        self.claims_to_identity(&claims)
    }

    async fn find_key(&self, kid: &str, alg: &str) -> std::result::Result<JwkKey, OidcError> {
        let mut stale = None;
        {
            let cache = self.keys.read().await;
            let fresh = cache.fetched.elapsed() < Duration::from_secs(self.cache_seconds);
            if let Some(key) = cache.keys.iter().find(|k| k.matches(kid, alg)) {
                if fresh {
                    return Ok(key.clone());
                }
                stale = Some(key.clone());
            }
        }
        match self.refresh().await {
            Ok(()) => {
                let cache = self.keys.read().await;
                cache
                    .keys
                    .iter()
                    .find(|k| k.matches(kid, alg))
                    .cloned()
                    .ok_or_else(|| OidcError::Invalid("no JWKS key matches the JWT kid/alg".into()))
            }
            Err(e) => {
                if let Some(key) = stale {
                    tracing::warn!(
                        error = %e,
                        "OIDC JWKS refresh failed; using the cached signing key"
                    );
                    Ok(key)
                } else {
                    Err(e)
                }
            }
        }
    }

    async fn refresh(&self) -> std::result::Result<(), OidcError> {
        let mut cache = self.keys.write().await;
        let keys = fetch_jwks(&self.client, &self.jwks_url)
            .await
            .map_err(|e| OidcError::Unavailable(format!("can't refresh OIDC JWKS: {e:#}")))?;
        *cache = KeyCache {
            keys,
            fetched: Instant::now(),
        };
        Ok(())
    }

    fn claims_to_identity(&self, claims: &Value) -> std::result::Result<OidcIdentity, OidcError> {
        let obj = claims
            .as_object()
            .ok_or_else(|| OidcError::Invalid("JWT payload isn't an object".into()))?;
        if obj.get("iss").and_then(Value::as_str) != Some(self.issuer.as_str()) {
            return Err(OidcError::Invalid("JWT issuer doesn't match".into()));
        }
        let aud_ok = match obj.get("aud") {
            Some(Value::String(s)) => s == &self.audience,
            Some(Value::Array(a)) => a.iter().any(|v| v.as_str() == Some(&self.audience)),
            _ => false,
        };
        if !aud_ok {
            return Err(OidcError::Invalid("JWT audience doesn't match".into()));
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let exp = obj
            .get("exp")
            .and_then(Value::as_u64)
            .ok_or_else(|| OidcError::Invalid("JWT has no exp claim".into()))?;
        if now > exp.saturating_add(60) {
            return Err(OidcError::Invalid("JWT is expired".into()));
        }
        if let Some(nbf) = obj.get("nbf") {
            let nbf = nbf
                .as_u64()
                .ok_or_else(|| OidcError::Invalid("JWT nbf isn't a number".into()))?;
            if now.saturating_add(60) < nbf {
                return Err(OidcError::Invalid("JWT isn't valid yet".into()));
            }
        }
        let actor = ["email", "preferred_username", "sub"]
            .iter()
            .find_map(|k| {
                obj.get(*k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .ok_or_else(|| {
                OidcError::Invalid("JWT needs an email, preferred_username or sub".into())
            })?;
        if actor.len() > 256 || actor.chars().any(char::is_control) {
            return Err(OidcError::Invalid("JWT actor claim is invalid".into()));
        }
        let mut role: Option<AdminRole> = obj
            .get("sub")
            .and_then(Value::as_str)
            .and_then(|sub| self.subject_role_map.get(sub))
            .copied();
        let groups: Vec<&str> = match obj.get(&self.groups_claim) {
            Some(Value::String(s)) => vec![s.as_str()],
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        for group in groups {
            if let Some(mapped) = self.role_map.get(group) {
                role = Some(match role {
                    Some(current) if role_rank(current) >= role_rank(*mapped) => current,
                    _ => *mapped,
                });
            }
        }
        let role = role.ok_or_else(|| {
            OidcError::Forbidden("OIDC token has no mapped Jackline admin role".into())
        })?;
        Ok(OidcIdentity {
            actor: actor.to_string(),
            role,
        })
    }
}

fn role_rank(role: AdminRole) -> u8 {
    match role {
        AdminRole::Admin => 4,
        AdminRole::Operator => 3,
        AdminRole::Approver => 2,
        AdminRole::Viewer => 1,
    }
}

fn decode_b64(text: &str) -> std::result::Result<Vec<u8>, String> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| "invalid base64url".to_string())
}

async fn discovery(client: &reqwest::Client, issuer: &str) -> Result<Value> {
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let bytes = client
        .get(&url)
        .send()
        .await
        .with_context(|| format!("can't fetch OIDC discovery from {url}"))?
        .error_for_status()
        .with_context(|| format!("OIDC discovery at {url} failed"))?
        .bytes()
        .await
        .with_context(|| format!("can't read OIDC discovery from {url}"))?;
    serde_json::from_slice(&bytes).with_context(|| format!("OIDC discovery at {url} isn't JSON"))
}

async fn discover_jwks_url(client: &reqwest::Client, issuer: &str) -> Result<String> {
    let doc = discovery(client, issuer).await?;
    let url = doc
        .get("jwks_uri")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("OIDC discovery document has no jwks_uri"))?;
    if !url.starts_with("http://") && !url.starts_with("https://") {
        bail!("OIDC jwks_uri must start with http:// or https://");
    }
    Ok(url.to_string())
}

async fn fetch_jwks(client: &reqwest::Client, url: &str) -> Result<Vec<JwkKey>> {
    let bytes = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("can't fetch JWKS from {url}"))?
        .error_for_status()
        .with_context(|| format!("JWKS request to {url} failed"))?
        .bytes()
        .await
        .with_context(|| format!("can't read JWKS from {url}"))?;
    let doc: Value =
        serde_json::from_slice(&bytes).with_context(|| format!("JWKS at {url} isn't JSON"))?;
    let keys = parse_jwks(&doc)?;
    if keys.is_empty() {
        bail!("JWKS at {url} has no usable signing keys");
    }
    Ok(keys)
}

fn parse_jwks(doc: &Value) -> Result<Vec<JwkKey>> {
    let Some(entries) = doc.get("keys").and_then(Value::as_array) else {
        bail!("JWKS has no keys array");
    };
    let mut keys = Vec::new();
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if obj
            .get("use")
            .and_then(Value::as_str)
            .is_some_and(|u| u != "sig")
        {
            continue;
        }
        let kid = obj
            .get("kid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(kty) = obj.get("kty").and_then(Value::as_str) else {
            continue;
        };
        match kty {
            "RSA" => {
                let alg = obj
                    .get("alg")
                    .and_then(Value::as_str)
                    .unwrap_or("RS256")
                    .to_string();
                if !matches!(alg.as_str(), "RS256" | "RS384" | "RS512") {
                    continue;
                }
                let (Some(n), Some(e)) = (
                    obj.get("n").and_then(Value::as_str),
                    obj.get("e").and_then(Value::as_str),
                ) else {
                    continue;
                };
                let (Ok(n), Ok(e)) = (decode_b64(n), decode_b64(e)) else {
                    continue;
                };
                if n.is_empty() || e.is_empty() {
                    continue;
                }
                keys.push(JwkKey::Rsa { kid, alg, n, e });
            }
            "EC" => {
                let crv = obj.get("crv").and_then(Value::as_str).unwrap_or("");
                let expected = match crv {
                    "P-256" => ("ES256", 32usize),
                    "P-384" => ("ES384", 48usize),
                    _ => continue,
                };
                let alg = obj
                    .get("alg")
                    .and_then(Value::as_str)
                    .unwrap_or(expected.0)
                    .to_string();
                if alg != expected.0 {
                    continue;
                }
                let (Some(x), Some(y)) = (
                    obj.get("x").and_then(Value::as_str),
                    obj.get("y").and_then(Value::as_str),
                ) else {
                    continue;
                };
                let (Ok(x), Ok(y)) = (decode_b64(x), decode_b64(y)) else {
                    continue;
                };
                if x.len() != expected.1 || y.len() != expected.1 {
                    continue;
                }
                let mut point = Vec::with_capacity(1 + x.len() + y.len());
                point.push(0x04);
                point.extend_from_slice(&x);
                point.extend_from_slice(&y);
                keys.push(JwkKey::Ec { kid, alg, point });
            }
            _ => {}
        }
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(bytes: &[u8]) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }

    #[test]
    fn jwks_parser_keeps_supported_signing_keys_and_skips_others() {
        let x = b64(&[1u8; 32]);
        let y = b64(&[2u8; 32]);
        let doc = serde_json::json!({
            "keys": [
                {"kty":"EC","crv":"P-256","kid":"ec","alg":"ES256","x":x,"y":y},
                {"kty":"EC","crv":"P-384","kid":"bad","alg":"ES384","x":"AQ","y":"Ag"},
                {"kty":"RSA","kid":"enc","use":"enc","n":"AQ","e":"Aw"},
                {"kty":"RSA","kid":"rsa","alg":"RS256","n":"AQID","e":"AQAB"},
                {"kty":"oct","kid":"sym","k":"AQ"}
            ]
        });
        let keys = parse_jwks(&doc).unwrap();
        let ids: Vec<&str> = keys.iter().map(|k| k.kid()).collect();
        assert_eq!(ids, vec!["ec", "rsa"]);
        assert_eq!(keys[0].alg(), "ES256");
        assert_eq!(keys[1].alg(), "RS256");
    }
}
