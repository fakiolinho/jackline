//! The gateway's configuration file (`jackline.toml`).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use jackline_core::pricing::{Price, PriceBook};
use serde::Deserialize;

use crate::scope::Pattern;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Every check runs and is journaled; nothing is refused.
    Shadow,
    /// A call that breaks a budget is refused before it reaches the provider.
    Enforce,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Shadow => "shadow",
            Mode::Enforce => "enforce",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnJournalError {
    /// Refuse the call (the default).
    Closed,
    /// Forward the call and count an error.
    Open,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default = "default_listen")]
    listen: SocketAddr,
    #[serde(default = "default_mode")]
    mode: Mode,
    journal: PathBuf,
    #[serde(default = "default_max_output")]
    default_max_output_tokens: u64,
    #[serde(default = "default_on_journal_error")]
    on_journal_error: OnJournalError,
    #[serde(default = "default_max_body")]
    max_request_bytes: usize,
    upstream: Upstream,
    anthropic: Option<AnthropicUpstream>,
    gemini: Option<GeminiUpstream>,
    #[serde(default)]
    auth: Auth,
    #[serde(default)]
    budget_store: BudgetStoreConfig,
    #[serde(default)]
    payload_mode: PayloadMode,
    #[serde(default)]
    payloads: Vec<RawPayloadRule>,
    #[serde(default)]
    redaction: crate::redact::RedactionConfig,
    #[serde(default)]
    policy: BTreeMap<String, crate::policy::RawPolicy>,
    default_policy: Option<String>,
    #[serde(default)]
    scope_policy: Vec<RawScopePolicy>,
    #[serde(default)]
    prices: BTreeMap<String, UsdPrice>,
    #[serde(default)]
    budget: Vec<RawBudget>,
    #[serde(default)]
    egress: crate::egress::EgressConfig,
    #[serde(default)]
    meter: MeterConfig,
    #[serde(default)]
    proxy: crate::proxy::ProxyConfig,
    #[serde(default)]
    refusals: RefusalsConfig,
}

/// The `[refusals]` section: how a refused call reaches the client.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefusalsConfig {
    /// `error` (an HTTP 402, the default) or `message` (a normal response
    /// whose text says which limit was reached; enforce mode only).
    #[serde(default)]
    pub budget: BudgetRefusal,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BudgetRefusal {
    #[default]
    Error,
    Message,
}

/// The `[meter]` section: what the gateway tells the client about its budget.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeterConfig {
    /// Add `X-Jackline-Budget-Remaining-*` headers to forwarded responses.
    /// Off by default: shadow mode promises an unchanged response.
    #[serde(default)]
    pub headers: bool,
}

fn default_listen() -> SocketAddr {
    "127.0.0.1:8080".parse().expect("valid address")
}
fn default_mode() -> Mode {
    Mode::Shadow
}
fn default_max_output() -> u64 {
    4096
}
fn default_on_journal_error() -> OnJournalError {
    OnJournalError::Closed
}
fn default_max_body() -> usize {
    32 * 1024 * 1024
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upstream {
    /// For example `https://api.openai.com/v1`.
    pub base_url: String,
    /// The environment variable that holds the provider's API key.
    #[serde(default = "default_key_env")]
    pub api_key_env: String,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
}

fn default_key_env() -> String {
    "OPENAI_API_KEY".into()
}
fn default_timeout() -> u64 {
    600
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScopePolicy {
    scope: String,
    policy: String,
}

/// What the journal keeps of prompts and outputs (W5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PayloadMode {
    /// The payload, after redaction, stored apart from the hash chain.
    Full,
    /// Only its hash (the default).
    #[default]
    Hashed,
    /// Neither: metadata only.
    None,
}

impl PayloadMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PayloadMode::Full => "full",
            PayloadMode::Hashed => "hashed",
            PayloadMode::None => "none",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPayloadRule {
    scope: String,
    mode: Option<PayloadMode>,
    payload_ttl_days: Option<u64>,
    entry_ttl_days: Option<u64>,
}

/// Payload mode and retention for the scopes a pattern matches. The most
/// specific matching rule wins.
#[derive(Debug, Clone)]
pub struct PayloadRule {
    pub pattern: Pattern,
    pub mode: Option<PayloadMode>,
    pub payload_ttl_days: Option<u64>,
    pub entry_ttl_days: Option<u64>,
}

/// What applies to one scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PayloadPolicy {
    pub mode: PayloadMode,
    pub payload_ttl_days: Option<u64>,
    pub entry_ttl_days: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StoreKind {
    /// In the gateway's memory, rebuilt from its journal at startup. One gateway only.
    #[default]
    Memory,
    /// In Redis, shared by every gateway that points at it.
    Redis,
}

/// Where budget counters live (`[budget_store]`).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetStoreConfig {
    #[serde(default)]
    pub kind: StoreKind,
    /// The environment variable with the Redis URL, like `redis://host:6379`.
    #[serde(default = "default_redis_env")]
    pub url_env: String,
    /// Prefix (and Redis Cluster hash tag) for the counter keys.
    #[serde(default = "default_key_prefix")]
    pub key_prefix: String,
    /// What to do when the store can't be reached: refuse the call (closed),
    /// or forward it without a budget check (open).
    #[serde(default = "default_on_journal_error")]
    pub on_error: OnJournalError,
}

impl Default for BudgetStoreConfig {
    fn default() -> Self {
        BudgetStoreConfig {
            kind: StoreKind::Memory,
            url_env: default_redis_env(),
            key_prefix: default_key_prefix(),
            on_error: OnJournalError::Closed,
        }
    }
}

fn default_redis_env() -> String {
    "JACKLINE_REDIS_URL".into()
}
fn default_key_prefix() -> String {
    "jackline".into()
}

/// Where Gemini calls (`/v1beta/models/...:generateContent`) go.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeminiUpstream {
    #[serde(default = "default_gemini_url")]
    pub base_url: String,
    #[serde(default = "default_gemini_key_env")]
    pub api_key_env: String,
}

fn default_gemini_url() -> String {
    "https://generativelanguage.googleapis.com".into()
}
fn default_gemini_key_env() -> String {
    "GEMINI_API_KEY".into()
}

/// Where `/v1/messages` (Anthropic's Messages API) goes.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicUpstream {
    #[serde(default = "default_anthropic_url")]
    pub base_url: String,
    #[serde(default = "default_anthropic_key_env")]
    pub api_key_env: String,
}

fn default_anthropic_url() -> String {
    "https://api.anthropic.com/v1".into()
}
fn default_anthropic_key_env() -> String {
    "ANTHROPIC_API_KEY".into()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    /// The environment variable with the gateway keys clients must send, comma-separated.
    #[serde(default = "default_keys_env")]
    pub keys_env: String,
    /// Accept any client. Only for local testing.
    #[serde(default)]
    pub disabled: bool,
    /// Keys that stand for a scope (and optionally a run), for clients that
    /// can set an API key but not headers.
    #[serde(default)]
    pub keys: Vec<ScopedKey>,
}

/// One `[[auth.keys]]` entry.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopedKey {
    /// The environment variable that holds the key.
    pub env: String,
    /// The scope the key's calls are charged to; headers may only narrow it.
    pub scope: String,
    /// The run the key's calls belong to, when the request doesn't say.
    pub run: Option<String>,
}

// Written out, so a config without an [auth] table gets the same defaults as
// one with an empty table.
impl Default for Auth {
    fn default() -> Self {
        Auth {
            keys_env: default_keys_env(),
            disabled: false,
            keys: Vec::new(),
        }
    }
}

fn default_keys_env() -> String {
    "JACKLINE_GATEWAY_KEYS".into()
}

/// A price in US dollars per million tokens, as providers publish them.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UsdPrice {
    pub input: f64,
    /// Defaults to the input price.
    pub cached_input: Option<f64>,
    #[serde(default)]
    pub output: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBudget {
    scope: String,
    usd: Option<f64>,
    usd_per_day: Option<f64>,
    steps: Option<u64>,
    calls_per_minute: Option<u64>,
    seconds: Option<u64>,
}

/// One `[[budget]]` rule. Money is in micro-dollars.
#[derive(Debug, Clone)]
pub struct BudgetRule {
    pub pattern: Pattern,
    pub usd_micros: Option<u64>,
    pub usd_micros_per_day: Option<u64>,
    pub steps: Option<u64>,
    pub calls_per_minute: Option<u64>,
    /// How long a run may last, from its first call.
    pub seconds: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    pub mode: Mode,
    pub journal: PathBuf,
    pub default_max_output_tokens: u64,
    pub on_journal_error: OnJournalError,
    pub max_request_bytes: usize,
    pub upstream: Upstream,
    pub anthropic: Option<AnthropicUpstream>,
    pub gemini: Option<GeminiUpstream>,
    pub auth: Auth,
    pub budget_store: BudgetStoreConfig,
    pub payload_mode: PayloadMode,
    pub payload_rules: Vec<PayloadRule>,
    pub redaction: crate::redact::RedactionConfig,
    pub policies: crate::policy::Policies,
    pub prices: Prices,
    pub budgets: Vec<BudgetRule>,
    pub egress: crate::egress::EgressConfig,
    pub meter: MeterConfig,
    pub proxy: crate::proxy::ProxyConfig,
    pub refusals: RefusalsConfig,
}

fn micros(usd: f64, what: &str) -> Result<u64> {
    if !usd.is_finite() || usd < 0.0 {
        bail!("{what} must be a non-negative number, got {usd}");
    }
    Ok((usd * 1_000_000.0).round() as u64)
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("can't read {}", path.display()))?;
        let mut config = Self::parse(&text).with_context(|| format!("in {}", path.display()))?;
        if let Some(dir) = path.parent() {
            if config.journal.is_relative() {
                config.journal = dir.join(&config.journal);
            }
            if let Some(ca) = config.egress.ca_file.as_mut().filter(|c| c.is_relative()) {
                *ca = dir.join(&*ca);
            }
        }
        Ok(config)
    }

    pub fn parse(text: &str) -> Result<Self> {
        let raw: RawConfig = toml::from_str(text)?;
        let mut book = PriceBook::default();
        for (model, p) in &raw.prices {
            let input = micros(p.input, "input price")?;
            book.overrides.insert(
                model.clone(),
                Price {
                    input,
                    output: micros(p.output, "output price")?,
                    // OpenAI doesn't charge extra to write its cache.
                    cache_write: input,
                    cache_read: match p.cached_input {
                        Some(c) => micros(c, "cached input price")?,
                        None => input,
                    },
                    long_context: None,
                },
            );
        }
        let mut policies = crate::policy::Policies::default();
        for (name, raw) in raw.policy {
            let p = crate::policy::Policy::from_raw(&name, raw)?;
            policies.by_name.insert(name, std::sync::Arc::new(p));
        }
        for sp in raw.scope_policy {
            if !policies.by_name.contains_key(&sp.policy) {
                bail!(
                    "scope_policy for {}: no policy named {}",
                    sp.scope,
                    sp.policy
                );
            }
            policies
                .by_scope
                .push((Pattern::parse(&sp.scope)?, sp.policy));
        }
        if let Some(d) = &raw.default_policy {
            if !policies.by_name.contains_key(d) {
                bail!("default_policy: no policy named {d}");
            }
        }
        policies.default = raw.default_policy;
        let mut budgets = Vec::new();
        for b in raw.budget {
            let rule = BudgetRule {
                pattern: Pattern::parse(&b.scope)?,
                usd_micros: b.usd.map(|v| micros(v, "usd")).transpose()?,
                usd_micros_per_day: b
                    .usd_per_day
                    .map(|v| micros(v, "usd_per_day"))
                    .transpose()?,
                steps: b.steps,
                calls_per_minute: b.calls_per_minute,
                seconds: b.seconds,
            };
            if rule.usd_micros.is_none()
                && rule.usd_micros_per_day.is_none()
                && rule.steps.is_none()
                && rule.calls_per_minute.is_none()
                && rule.seconds.is_none()
            {
                bail!("budget for {} sets no limit", b.scope);
            }
            budgets.push(rule);
        }
        for (name, url) in [
            ("upstream.base_url", Some(&raw.upstream.base_url)),
            (
                "anthropic.base_url",
                raw.anthropic.as_ref().map(|a| &a.base_url),
            ),
        ] {
            if let Some(url) = url {
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    bail!("{name} must start with http:// or https://");
                }
            }
        }
        Ok(Config {
            listen: raw.listen,
            mode: raw.mode,
            journal: raw.journal,
            default_max_output_tokens: raw.default_max_output_tokens,
            on_journal_error: raw.on_journal_error,
            max_request_bytes: raw.max_request_bytes,
            upstream: raw.upstream,
            anthropic: raw.anthropic,
            gemini: raw.gemini,
            auth: raw.auth,
            budget_store: raw.budget_store,
            payload_mode: raw.payload_mode,
            payload_rules: raw
                .payloads
                .into_iter()
                .map(|r| {
                    Ok(PayloadRule {
                        pattern: Pattern::parse(&r.scope)?,
                        mode: r.mode,
                        payload_ttl_days: r.payload_ttl_days,
                        entry_ttl_days: r.entry_ttl_days,
                    })
                })
                .collect::<Result<_>>()?,
            redaction: raw.redaction,
            policies,
            prices: Prices { book },
            budgets,
            egress: raw.egress,
            meter: raw.meter,
            proxy: raw.proxy,
            refusals: raw.refusals,
        })
    }
}

impl Config {
    /// The payload mode and retention for a scope: the most specific rule
    /// whose pattern matches a prefix of the scope, over the default mode.
    pub fn payload_policy(&self, scope: &crate::scope::Scope) -> PayloadPolicy {
        let mut best: Option<(usize, &PayloadRule)> = None;
        for rule in &self.payload_rules {
            for (n, _) in scope.prefixes() {
                if rule.pattern.matches_prefix(scope, n) && best.is_none_or(|(b, _)| n >= b) {
                    best = Some((n, rule));
                }
            }
        }
        let rule = best.map(|(_, r)| r);
        PayloadPolicy {
            mode: rule.and_then(|r| r.mode).unwrap_or(self.payload_mode),
            payload_ttl_days: rule.and_then(|r| r.payload_ttl_days),
            entry_ttl_days: rule.and_then(|r| r.entry_ttl_days),
        }
    }
}

/// Model prices: the kernel's built-in table plus the config's prices.
#[derive(Debug, Clone, Default)]
pub struct Prices {
    pub book: PriceBook,
}

impl Prices {
    /// The price key for a model: an exact match, or the longest configured
    /// name the model starts with followed by `-` (so a dated snapshot like
    /// `gpt-5.5-2026-11-01` uses the price of `gpt-5.5`).
    pub fn key_for(&self, model: &str) -> Option<String> {
        if self.book.price(model).is_some() {
            return Some(model.to_string());
        }
        self.book
            .overrides
            .keys()
            .filter(|k| model.len() > k.len() && model.starts_with(k.as_str()))
            .filter(|k| model.as_bytes()[k.len()] == b'-')
            .max_by_key(|k| k.len())
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"
        journal = "gateway.db"
        [upstream]
        base_url = "https://api.openai.com/v1"
        [prices."gpt-5.5"]
        input = 1.25
        cached_input = 0.125
        output = 10.0
        [[budget]]
        scope = "platform/org:*/store:*"
        usd_per_day = 2
        calls_per_minute = 60
    "#;

    #[test]
    fn keys_can_stand_for_a_scope() {
        let c = Config::parse(
            r#"
            journal = "j.db"
            [upstream]
            base_url = "https://api.openai.com/v1"
            [auth]
            keys = [
                { env = "GW_KEY_TASK_A", scope = "agents/task:a" },
                { env = "GW_KEY_CI", scope = "ci", run = "nightly" },
            ]
            "#,
        )
        .unwrap();
        assert_eq!(c.auth.keys.len(), 2);
        assert_eq!(c.auth.keys[1].run.as_deref(), Some("nightly"));
        assert!(Config::parse("journal = \"j\"\n[upstream]\nbase_url = \"https://x/v1\"\n[auth]\nkeys = [{ env = \"K\" }]").is_err());
    }

    #[test]
    fn parses_prices_and_budgets() {
        let c = Config::parse(EXAMPLE).unwrap();
        assert_eq!(c.mode, Mode::Shadow);
        let p = c.prices.book.price("gpt-5.5").unwrap();
        assert_eq!(
            (p.input, p.cache_read, p.output),
            (1_250_000, 125_000, 10_000_000)
        );
        assert_eq!(c.budgets[0].usd_micros_per_day, Some(2_000_000));
        assert_eq!(c.budgets[0].calls_per_minute, Some(60));
        // No [auth] table: keys come from the default variable, auth stays on.
        assert_eq!(c.auth.keys_env, "JACKLINE_GATEWAY_KEYS");
        assert!(!c.auth.disabled);
        assert_eq!(c.upstream.api_key_env, "OPENAI_API_KEY");
    }

    #[test]
    fn dated_snapshots_use_the_alias_price() {
        let c = Config::parse(EXAMPLE).unwrap();
        assert_eq!(
            c.prices.key_for("gpt-5.5-2026-11-01").as_deref(),
            Some("gpt-5.5")
        );
        assert_eq!(c.prices.key_for("gpt-5.55"), None);
        assert_eq!(
            c.prices.key_for("claude-opus-5-5").as_deref(),
            Some("claude-opus-5-5")
        );
    }

    #[test]
    fn the_most_specific_payload_rule_wins() {
        let text = format!(
            "payload_mode = \"none\"\n{EXAMPLE}\n[[payloads]]\nscope = \"platform\"\nmode = \"hashed\"\nentry_ttl_days = 365\n[[payloads]]\nscope = \"platform/org:*\"\nmode = \"full\"\npayload_ttl_days = 30\n"
        );
        let c = Config::parse(&text).unwrap();
        let p = |s: &str| c.payload_policy(&crate::scope::Scope::parse(s).unwrap());
        assert_eq!(p("platform/org:1/store:2").mode, PayloadMode::Full);
        assert_eq!(p("platform/org:1/store:2").payload_ttl_days, Some(30));
        assert_eq!(p("platform").mode, PayloadMode::Hashed);
        assert_eq!(p("platform").entry_ttl_days, Some(365));
        assert_eq!(p("other").mode, PayloadMode::None);
    }

    #[test]
    fn a_budget_needs_a_limit() {
        let bad = EXAMPLE.replace("usd_per_day = 2\n        calls_per_minute = 60", "");
        assert!(Config::parse(&bad).is_err());
    }
}
