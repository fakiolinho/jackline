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

/// Events delivered to the optional `[alerts]` webhook.
pub const ALERT_EVENTS: &[&str] = &[
    "call_refused",
    "tool_blocked",
    "approval_requested",
    "approval_escalated",
    "approval_denied",
    "tripwire",
    "egress_refused",
];

/// The `[alerts]` section: best-effort outbound incident webhooks.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlertsConfig {
    /// Webhook URL receiving alert JSON events. Unset disables alerts.
    #[serde(default)]
    pub webhook_url: Option<String>,
    /// Environment variable with an optional HMAC-SHA256 signing secret.
    #[serde(default = "default_alerts_secret_env")]
    pub webhook_secret_env: String,
    #[serde(default = "default_alerts_timeout")]
    pub timeout_seconds: u64,
    /// Event names to deliver; empty/unset means all known events.
    #[serde(default)]
    pub events: Vec<String>,
    /// Payload shape: generic Jackline JSON, Slack incoming webhook or Teams card.
    #[serde(default)]
    pub format: AlertFormat,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertFormat {
    #[default]
    Generic,
    Slack,
    Teams,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        AlertsConfig {
            webhook_url: None,
            webhook_secret_env: default_alerts_secret_env(),
            timeout_seconds: default_alerts_timeout(),
            events: Vec::new(),
            format: AlertFormat::Generic,
        }
    }
}

fn default_alerts_secret_env() -> String {
    "JACKLINE_ALERT_SECRET".into()
}
fn default_alerts_timeout() -> u64 {
    5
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
    bedrock: Option<BedrockUpstream>,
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
    #[serde(default)]
    admin: AdminConfig,
    #[serde(default)]
    tripwires: RawTripwires,
    #[serde(default)]
    brakes: crate::brake::BrakesConfig,
    #[serde(default)]
    approvals: ApprovalsConfig,
    #[serde(default)]
    alerts: AlertsConfig,
    #[serde(default)]
    otel: OtelConfig,
    #[serde(default)]
    delegation: Option<DelegationConfig>,
    #[serde(default)]
    extract: Option<ExtractConfig>,
}

/// The `[extract]` section: the tool-less model used by
/// `POST /jackline/v1/extract` (W6). It uses the `[upstream]` base URL and key.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtractConfig {
    pub model: String,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
}

/// The `[approvals]` section: the webhook asked to approve tool calls whose
/// policy says `otherwise = "approve"`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalsConfig {
    #[serde(default)]
    pub webhook_url: Option<String>,
    #[serde(default = "default_approval_secret_env")]
    pub webhook_secret_env: String,
    #[serde(default = "default_approval_timeout")]
    pub timeout_seconds: u64,
    /// Number of distinct authenticated approvers required to approve one
    /// exact call. A denial from any approver still denies immediately.
    #[serde(default = "default_required_approvals")]
    pub required_approvals: u32,
    /// Tiered escalation notifications for still-pending approvals.
    #[serde(default)]
    pub escalations: Vec<ApprovalEscalationConfig>,
    /// Optional Slack interactivity endpoint: maps Slack member ids to
    /// Jackline approver actors and verifies Slack request signatures.
    #[serde(default)]
    pub slack: Option<SlackApprovalsConfig>,
}

/// The `[approvals.slack]` section for deciding approvals from Slack buttons.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlackApprovalsConfig {
    /// Environment variable (or *_FILE) with the Slack app signing secret.
    #[serde(default = "default_slack_signing_secret_env")]
    pub signing_secret_env: String,
    /// Map Slack member ids (for example `U12345`) to Jackline actor names.
    /// Only listed members may approve or deny through Slack.
    #[serde(default)]
    pub users: BTreeMap<String, String>,
    /// Maximum accepted request timestamp skew in seconds (default 300).
    #[serde(default = "default_slack_max_skew_seconds")]
    pub max_skew_seconds: u64,
}

/// One escalation tier from `[[approvals.escalations]]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalEscalationConfig {
    /// Seconds after the approval request was journaled to trigger this tier.
    pub after_seconds: u64,
    /// Tier name recorded in escalation events/audit (default `tier-<n>`).
    #[serde(default)]
    pub name: Option<String>,
    /// Optional webhook override; otherwise the global `[alerts]` webhook is used.
    #[serde(default)]
    pub webhook_url: Option<String>,
    /// Optional signing secret env for the override webhook.
    #[serde(default)]
    pub webhook_secret_env: Option<String>,
}

impl Default for ApprovalsConfig {
    fn default() -> Self {
        ApprovalsConfig {
            webhook_url: None,
            webhook_secret_env: default_approval_secret_env(),
            timeout_seconds: default_approval_timeout(),
            required_approvals: default_required_approvals(),
            escalations: Vec::new(),
            slack: None,
        }
    }
}

fn default_required_approvals() -> u32 {
    1
}
fn default_slack_signing_secret_env() -> String {
    "JACKLINE_SLACK_SIGNING_SECRET".into()
}
fn default_slack_max_skew_seconds() -> u64 {
    300
}

fn default_approval_secret_env() -> String {
    "JACKLINE_APPROVAL_SECRET".into()
}
fn default_approval_timeout() -> u64 {
    60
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

/// The `[delegation]` section: signed capability tokens for delegating
/// narrowed scopes, labels and lineage between agents and services.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegationConfig {
    /// Environment variable holding the shared HMAC signing secret.
    #[serde(default = "default_delegation_secret_env")]
    pub secret_env: String,
    /// Longest token lifetime that can be minted, in seconds.
    #[serde(default = "default_delegation_ttl")]
    pub token_ttl_seconds: u64,
    /// Largest capability header accepted, in bytes.
    #[serde(default = "default_delegation_max_bytes")]
    pub max_token_bytes: usize,
    /// Default lifetime of issued completion receipts, in seconds.
    #[serde(default = "default_receipt_ttl")]
    pub receipt_ttl_seconds: u64,
}

fn default_delegation_secret_env() -> String {
    "JACKLINE_DELEGATION_SECRET".into()
}
fn default_delegation_ttl() -> u64 {
    3600
}
fn default_delegation_max_bytes() -> usize {
    16 * 1024
}
fn default_receipt_ttl() -> u64 {
    86_400
}

/// One named admin key from `[[admin.keys]]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminKeyConfig {
    /// The environment variable (or `*_FILE` secret) holding the key.
    pub env: String,
    /// Role checked by the admin API.
    pub role: AdminRole,
    /// Actor recorded in the audit log and used for approval decisions.
    /// Defaults to `admin-<key id>`.
    #[serde(default)]
    pub name: Option<String>,
}

/// The operations an admin key may perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AdminRole {
    /// Read status, pending/recent approvals and the audit log.
    Viewer,
    /// Viewer plus approve or deny pending approvals.
    Approver,
    /// Viewer plus freeze/unfreeze, suspend/resume, issue/revoke keys and
    /// sign completion receipts. Cannot decide approvals.
    Operator,
    /// Everything, including approval decisions.
    Admin,
}

impl AdminRole {
    pub fn as_str(self) -> &'static str {
        match self {
            AdminRole::Viewer => "viewer",
            AdminRole::Approver => "approver",
            AdminRole::Operator => "operator",
            AdminRole::Admin => "admin",
        }
    }
}

impl std::fmt::Display for AdminRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The `[admin]` section: authentication for the controls API.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdminConfig {
    /// The environment variable holding the legacy super-admin key. Without
    /// any admin key the controls API is disabled; the gateway still runs.
    #[serde(default = "default_admin_key_env")]
    pub key_env: String,
    /// Named admin keys with least-privilege roles.
    #[serde(default)]
    pub keys: Vec<AdminKeyConfig>,
    /// Optional OIDC bearer-token authentication (SSO).
    #[serde(default)]
    pub oidc: Option<OidcConfig>,
}

impl Default for AdminConfig {
    fn default() -> Self {
        AdminConfig {
            key_env: default_admin_key_env(),
            keys: Vec::new(),
            oidc: None,
        }
    }
}

fn default_admin_key_env() -> String {
    "JACKLINE_ADMIN_KEY".into()
}

fn default_oidc_groups_claim() -> String {
    "groups".into()
}

/// OIDC issuer/JWKS URLs must use HTTPS; plain HTTP is allowed only for loopback
/// (local mock providers in tests or a same-host agent).
pub(crate) fn oidc_url_allowed(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    match parsed.scheme() {
        "https" => true,
        "http" => matches!(
            parsed.host_str(),
            Some("localhost") | Some("127.0.0.1") | Some("::1") | Some("[::1]")
        ),
        _ => false,
    }
}

fn default_oidc_cache_seconds() -> u64 {
    300
}

/// The `[admin.oidc]` section: accept OIDC ID/access tokens as admin bearer
/// tokens and map claims to roles. The issuer, audience and signature are
/// verified against the provider's JWKS before a role is assigned.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcConfig {
    /// Expected exact `iss` claim and discovery base URL. If `jwks_url` is
    /// unset, `{issuer}/.well-known/openid-configuration` is fetched.
    pub issuer: String,
    /// Expected `aud` claim (a string or one of an array of strings).
    pub audience: String,
    /// Optional OAuth client id expected in `azp` when a token has several
    /// audiences. Without it, `azp` is only checked when present.
    #[serde(default)]
    pub client_id: Option<String>,
    /// Direct JWKS URL; skips discovery when set.
    #[serde(default)]
    pub jwks_url: Option<String>,
    /// Claim containing group names (string or array of strings).
    #[serde(default = "default_oidc_groups_claim")]
    pub groups_claim: String,
    /// How long fetched signing keys are cached before refresh (default 300).
    #[serde(default = "default_oidc_cache_seconds")]
    pub cache_seconds: u64,
    /// Map IdP group/role values to Jackline admin roles. A token with no
    /// mapped value is authenticated but forbidden.
    #[serde(default)]
    pub role_map: BTreeMap<String, AdminRole>,
    /// Map exact JWT `sub` values to admin roles for workload/service-account
    /// tokens that carry no groups. The highest mapped role wins.
    #[serde(default)]
    pub subject_role_map: BTreeMap<String, AdminRole>,
}

/// The `[tripwires]` section: inline limits that suspend a key.
#[derive(Debug, Clone)]
pub struct TripwiresConfig {
    /// Suspend a key whose settled spend in the window exceeds this rate,
    /// in micro-dollars per minute.
    pub burn_rate_micros_per_minute: Option<u64>,
    /// The rolling window for the burn rate, in seconds.
    pub window_seconds: u64,
    /// Models a key may call: exact names, or prefixes ending in `*`.
    /// Empty means every model is allowed.
    pub allowed_models: Vec<String>,
}

impl Default for TripwiresConfig {
    fn default() -> Self {
        TripwiresConfig {
            burn_rate_micros_per_minute: None,
            window_seconds: 60,
            allowed_models: Vec::new(),
        }
    }
}

impl TripwiresConfig {
    pub fn window_ms(&self) -> u64 {
        self.window_seconds.saturating_mul(1000)
    }

    pub fn enabled(&self) -> bool {
        self.burn_rate_micros_per_minute.is_some() || !self.allowed_models.is_empty()
    }

    /// Whether `model` is allowed. An allowlist rejects a missing model.
    pub fn model_allowed(&self, model: Option<&str>) -> bool {
        if self.allowed_models.is_empty() {
            return true;
        }
        let Some(model) = model else {
            return false;
        };
        self.allowed_models
            .iter()
            .any(|pattern| match pattern.strip_suffix('*') {
                Some(prefix) => model.starts_with(prefix),
                None => model == pattern,
            })
    }

    /// Whether settled spend in the window exceeds the configured rate.
    pub fn burn_exceeded(&self, spend_micros: u64) -> bool {
        let Some(rate) = self.burn_rate_micros_per_minute else {
            return false;
        };
        // The allowance for this window: rate per minute * window / minute.
        let allowed = rate as u128 * self.window_seconds as u128 / 60;
        spend_micros as u128 > allowed
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTripwires {
    burn_rate_usd_per_minute: Option<f64>,
    #[serde(default = "default_tripwire_window")]
    window_seconds: u64,
    #[serde(default)]
    allowed_models: Vec<String>,
}

impl Default for RawTripwires {
    fn default() -> Self {
        RawTripwires {
            burn_rate_usd_per_minute: None,
            window_seconds: default_tripwire_window(),
            allowed_models: Vec::new(),
        }
    }
}

fn default_tripwire_window() -> u64 {
    60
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
    /// In PostgreSQL, shared by every gateway that points at it.
    Postgres,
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

/// Where Bedrock's Converse API (`/model/{modelId}/converse` and
/// `/converse-stream`) goes, and the AWS credentials the gateway signs with.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BedrockUpstream {
    #[serde(default = "default_bedrock_region")]
    pub region: String,
    /// Defaults to `https://bedrock-runtime.{region}.amazonaws.com`.
    pub base_url: Option<String>,
    #[serde(default = "default_aws_access_key_env")]
    pub access_key_env: String,
    #[serde(default = "default_aws_secret_key_env")]
    pub secret_key_env: String,
    #[serde(default = "default_aws_session_token_env")]
    pub session_token_env: String,
}

impl BedrockUpstream {
    pub fn resolved_base_url(&self) -> String {
        self.base_url
            .clone()
            .unwrap_or_else(|| format!("https://bedrock-runtime.{}.amazonaws.com", self.region))
    }
}

fn default_bedrock_region() -> String {
    "us-east-1".into()
}
fn default_aws_access_key_env() -> String {
    "AWS_ACCESS_KEY_ID".into()
}
fn default_aws_secret_key_env() -> String {
    "AWS_SECRET_ACCESS_KEY".into()
}
fn default_aws_session_token_env() -> String {
    "AWS_SESSION_TOKEN".into()
}

/// The `[otel]` section: optional OpenTelemetry OTLP/HTTP export of one span
/// and structured log records per gateway call (and tool-call events).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OtelConfig {
    /// Built-in wiring for a known backend. `generic` (the default) only
    /// uses the endpoint, headers and project settings given here or in the
    /// standard OTEL_* environment variables.
    #[serde(default)]
    pub preset: OtelPreset,
    /// Base OTLP/HTTP endpoint, like `http://127.0.0.1:4318`. `/v1/traces`
    /// and `/v1/logs` are appended. When unset, `endpoint_env` is read.
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default = "default_otel_endpoint_env")]
    pub endpoint_env: String,
    /// Resource `service.name`. When unset, `service_name_env` is read,
    /// then `jackline-gateway`.
    #[serde(default)]
    pub service_name: Option<String>,
    #[serde(default = "default_otel_service_env")]
    pub service_name_env: String,
    /// OTLP payload format: `protobuf` (the standard HTTP default, and what
    /// Phoenix accepts) or `json`.
    #[serde(default)]
    pub format: OtelFormat,
    /// Export structured log records to `/v1/logs` as well as spans. The
    /// default is true for generic/Braintrust and false for trace-only
    /// backends (Phoenix, Langfuse, LangSmith, Opik, Weave, LangWatch).
    #[serde(default)]
    pub logs: Option<bool>,
    /// Export admin audit and policy-load events to `/v1/logs` as structured
    /// log records for a SIEM/collector. Defaults to the `logs` setting.
    #[serde(default)]
    pub audit: Option<bool>,
    /// Phoenix/OpenInference project name (`openinference.project.name`).
    /// Falls back to PHOENIX_PROJECT, PHOENIX_PROJECT_NAME, then `jackline`.
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default = "default_otel_timeout")]
    pub timeout_seconds: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OtelPreset {
    #[default]
    Generic,
    Phoenix,
    Langfuse,
    Langsmith,
    Opik,
    Braintrust,
    Weave,
    Langwatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OtelFormat {
    #[default]
    Protobuf,
    Json,
}

impl Default for OtelConfig {
    fn default() -> Self {
        OtelConfig {
            preset: OtelPreset::Generic,
            endpoint: None,
            endpoint_env: default_otel_endpoint_env(),
            service_name: None,
            service_name_env: default_otel_service_env(),
            format: OtelFormat::default(),
            logs: None,
            audit: None,
            project_name: None,
            timeout_seconds: default_otel_timeout(),
        }
    }
}

impl OtelConfig {
    pub fn resolved_endpoint(&self) -> Option<String> {
        self.endpoint
            .clone()
            .or_else(|| std::env::var(&self.endpoint_env).ok())
            .or_else(|| std::env::var("PHOENIX_COLLECTOR_ENDPOINT").ok())
            .map(|v| v.trim().trim_end_matches('/').to_string())
            .filter(|v| !v.is_empty())
    }

    pub fn resolved_service_name(&self) -> String {
        self.service_name
            .clone()
            .or_else(|| std::env::var(&self.service_name_env).ok())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "jackline-gateway".into())
    }

    pub fn resolved_project_name(&self) -> String {
        self.project_name
            .clone()
            .or_else(|| std::env::var("PHOENIX_PROJECT").ok())
            .or_else(|| std::env::var("PHOENIX_PROJECT_NAME").ok())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "jackline".into())
    }
}

fn default_otel_endpoint_env() -> String {
    "OTEL_EXPORTER_OTLP_ENDPOINT".into()
}
fn default_otel_service_env() -> String {
    "OTEL_SERVICE_NAME".into()
}
fn default_otel_timeout() -> u64 {
    5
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
    /// Defaults to 1.25x input (Anthropic's 5-minute cache write rate).
    pub cache_write: Option<f64>,
    /// Defaults to 2x input (Anthropic's 1-hour cache write rate).
    pub cache_write_1h: Option<f64>,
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
    pub bedrock: Option<BedrockUpstream>,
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
    pub admin: AdminConfig,
    pub tripwires: TripwiresConfig,
    pub brakes: crate::brake::BrakesConfig,
    pub approvals: ApprovalsConfig,
    pub alerts: AlertsConfig,
    pub otel: OtelConfig,
    pub delegation: Option<DelegationConfig>,
    pub extract: Option<ExtractConfig>,
    /// Semantic fingerprint of the safety-relevant configuration. Stable across
    /// comments, TOML ordering and operational settings such as listen/journal.
    pub policy_version: String,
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
        let policy_version = policy_version_from_text(text)?;
        let mut raw: RawConfig = toml::from_str(text)?;
        if raw.budget_store.kind == StoreKind::Postgres
            && raw.budget_store.url_env == default_redis_env()
        {
            raw.budget_store.url_env = "JACKLINE_POSTGRES_URL".into();
        }
        let mut book = PriceBook::default();
        for (model, p) in &raw.prices {
            let input = micros(p.input, "input price")?;
            book.overrides.insert(
                model.clone(),
                Price {
                    input,
                    output: micros(p.output, "output price")?,
                    cache_write: match p.cache_write {
                        Some(c) => micros(c, "cache write price")?,
                        None => input / 4 * 5,
                    },
                    cache_write_1h: Some(match p.cache_write_1h {
                        Some(c) => micros(c, "1-hour cache write price")?,
                        None => input.saturating_mul(2),
                    }),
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
            (
                "bedrock.base_url",
                raw.bedrock.as_ref().and_then(|b| b.base_url.as_ref()),
            ),
        ] {
            if let Some(url) = url {
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    bail!("{name} must start with http:// or https://");
                }
            }
        }
        raw.brakes.validate()?;
        if let Some(url) = raw.approvals.webhook_url.as_deref() {
            if !url.starts_with("http://") && !url.starts_with("https://") {
                bail!("approvals.webhook_url must start with http:// or https://");
            }
        }
        if raw.approvals.timeout_seconds == 0 {
            bail!("approvals.timeout_seconds must be at least 1");
        }
        if let Some(url) = raw.alerts.webhook_url.as_deref() {
            if !url.starts_with("http://") && !url.starts_with("https://") {
                bail!("alerts.webhook_url must start with http:// or https://");
            }
        }
        if raw.alerts.timeout_seconds == 0 {
            bail!("alerts.timeout_seconds must be at least 1");
        }
        for event in &raw.alerts.events {
            if !ALERT_EVENTS.contains(&event.as_str()) {
                bail!(
                    "alerts.events entry {event:?} must be one of: {}",
                    ALERT_EVENTS.join(", ")
                );
            }
        }
        if let Some(url) = raw.otel.endpoint.as_deref() {
            if !url.starts_with("http://") && !url.starts_with("https://") {
                bail!("otel.endpoint must start with http:// or https://");
            }
        }
        if raw.otel.timeout_seconds == 0 {
            bail!("otel.timeout_seconds must be at least 1");
        }
        if raw.tripwires.window_seconds == 0 {
            bail!("tripwires.window_seconds must be at least 1");
        }
        if let Some(ex) = &raw.extract {
            if ex.model.trim().is_empty() {
                bail!("extract.model must not be empty");
            }
            if ex.max_output_tokens == Some(0) {
                bail!("extract.max_output_tokens must be at least 1");
            }
        }
        if raw.approvals.required_approvals == 0 {
            bail!("approvals.required_approvals must be at least 1");
        }
        if raw.approvals.timeout_seconds == 0 {
            bail!("approvals.timeout_seconds must be at least 1");
        }
        let mut escalation_names = std::collections::HashSet::new();
        for (idx, tier) in raw.approvals.escalations.iter().enumerate() {
            if tier.after_seconds == 0 {
                bail!("approvals.escalations[{idx}].after_seconds must be at least 1");
            }
            if tier.after_seconds >= raw.approvals.timeout_seconds {
                bail!("approvals.escalations[{idx}].after_seconds must be less than approvals.timeout_seconds");
            }
            if let Some(name) = &tier.name {
                let name = name.trim();
                if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
                    bail!("approvals.escalations[{idx}].name must be 1-128 printable characters");
                }
                if !escalation_names.insert(name.to_string()) {
                    bail!("approvals.escalations[].name {name:?} is used more than once");
                }
            }
            if let Some(url) = &tier.webhook_url {
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    bail!("approvals.escalations[{idx}].webhook_url must start with http:// or https://");
                }
            }
            if tier
                .webhook_secret_env
                .as_deref()
                .is_some_and(|e| e.trim().is_empty())
            {
                bail!("approvals.escalations[{idx}].webhook_secret_env must not be empty");
            }
        }
        if let Some(slack) = &raw.approvals.slack {
            if slack.signing_secret_env.trim().is_empty() {
                bail!("approvals.slack.signing_secret_env must not be empty");
            }
            if slack.max_skew_seconds == 0 || slack.max_skew_seconds > 3600 {
                bail!("approvals.slack.max_skew_seconds must be between 1 and 3600");
            }
            if slack.users.is_empty() {
                bail!("approvals.slack.users must map at least one Slack member id");
            }
            for (slack_id, actor) in &slack.users {
                if slack_id.trim().is_empty()
                    || slack_id.len() > 128
                    || slack_id.chars().any(char::is_control)
                {
                    bail!("approvals.slack.users has an invalid Slack member id");
                }
                if actor.trim().is_empty()
                    || actor.len() > 256
                    || actor.chars().any(char::is_control)
                {
                    bail!("approvals.slack.users[{slack_id:?}] has an invalid actor name");
                }
            }
        }
        if let Some(d) = &raw.delegation {
            if d.token_ttl_seconds == 0 {
                bail!("delegation.token_ttl_seconds must be at least 1");
            }
            if d.max_token_bytes < 128 {
                bail!("delegation.max_token_bytes must be at least 128");
            }
            if d.receipt_ttl_seconds == 0 {
                bail!("delegation.receipt_ttl_seconds must be at least 1");
            }
        }
        let mut admin_names = std::collections::HashSet::new();
        for key in &raw.admin.keys {
            if key.env.trim().is_empty() {
                bail!("admin.keys[].env must not be empty");
            }
            if let Some(name) = &key.name {
                let name = name.trim();
                if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
                    bail!(
                        "admin.keys[].name must be 1-128 printable characters (for {})",
                        key.env
                    );
                }
                if !admin_names.insert(name.to_string()) {
                    bail!("admin.keys[].name {name:?} is used more than once");
                }
            }
        }
        if let Some(oidc) = &raw.admin.oidc {
            if !oidc_url_allowed(&oidc.issuer) {
                bail!("admin.oidc.issuer must be https:// (plain http is allowed only for loopback in local tests)");
            }
            if oidc.audience.trim().is_empty() {
                bail!("admin.oidc.audience must not be empty");
            }
            if let Some(client_id) = &oidc.client_id {
                if client_id.trim().is_empty() || client_id.len() > 256 {
                    bail!("admin.oidc.client_id must be 1-256 printable characters");
                }
            }
            if let Some(url) = &oidc.jwks_url {
                if !oidc_url_allowed(url) {
                    bail!("admin.oidc.jwks_url must be https:// (plain http is allowed only for loopback in local tests)");
                }
            }
            if oidc.groups_claim.trim().is_empty()
                || oidc.groups_claim.len() > 128
                || oidc.groups_claim.chars().any(char::is_control)
            {
                bail!("admin.oidc.groups_claim must be 1-128 printable characters");
            }
            if oidc.cache_seconds == 0 {
                bail!("admin.oidc.cache_seconds must be at least 1");
            }
            if oidc.role_map.is_empty() && oidc.subject_role_map.is_empty() {
                bail!("admin.oidc.role_map or subject_role_map must map at least one identity to a role");
            }
            if oidc.role_map.keys().any(|k| k.trim().is_empty()) {
                bail!("admin.oidc.role_map keys must not be empty");
            }
            if oidc
                .subject_role_map
                .keys()
                .any(|k| k.trim().is_empty() || k.chars().any(char::is_control))
            {
                bail!("admin.oidc.subject_role_map keys must be non-empty printable subjects");
            }
        }
        let burn_rate_micros_per_minute = raw
            .tripwires
            .burn_rate_usd_per_minute
            .map(|v| micros(v, "burn_rate_usd_per_minute"))
            .transpose()?;
        for pattern in &raw.tripwires.allowed_models {
            if pattern.is_empty() || (pattern.contains('*') && !pattern.ends_with('*')) {
                bail!("tripwires.allowed_models entry {pattern:?} must be a model name or a prefix ending in *");
            }
        }
        Ok(Config {
            policy_version,
            listen: raw.listen,
            mode: raw.mode,
            journal: raw.journal,
            default_max_output_tokens: raw.default_max_output_tokens,
            on_journal_error: raw.on_journal_error,
            max_request_bytes: raw.max_request_bytes,
            upstream: raw.upstream,
            anthropic: raw.anthropic,
            gemini: raw.gemini,
            bedrock: raw.bedrock,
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
            admin: raw.admin,
            tripwires: TripwiresConfig {
                burn_rate_micros_per_minute,
                window_seconds: raw.tripwires.window_seconds,
                allowed_models: raw.tripwires.allowed_models,
            },
            brakes: raw.brakes,
            approvals: raw.approvals,
            alerts: raw.alerts,
            otel: raw.otel,
            delegation: raw.delegation,
            extract: raw.extract,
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

/// Top-level config keys that are operational rather than policy. Everything
/// else (policies, budgets, prices, auth scopes, redaction, egress, approvals,
/// tripwires, delegation, refusals, ...) is covered by `policy_version`.
const POLICY_VERSION_EXCLUDED: &[&str] = &[
    "listen",
    "mode",
    "journal",
    "on_journal_error",
    "max_request_bytes",
    "upstream",
    "anthropic",
    "gemini",
    "bedrock",
    "budget_store",
    "admin",
    "otel",
    "alerts",
    "brakes",
];

fn normalize_toml_value(value: toml::Value) -> serde_json::Value {
    use serde_json::Value as Json;
    match value {
        toml::Value::String(s) => Json::String(s),
        toml::Value::Integer(i) => Json::Number(i.into()),
        toml::Value::Float(f) => serde_json::Number::from_f64(f)
            .map(Json::Number)
            .unwrap_or(Json::Null),
        toml::Value::Boolean(b) => Json::Bool(b),
        toml::Value::Datetime(d) => Json::String(d.to_string()),
        toml::Value::Array(items) => {
            Json::Array(items.into_iter().map(normalize_toml_value).collect())
        }
        toml::Value::Table(table) => {
            let mut keys: Vec<String> = table.keys().cloned().collect();
            keys.sort();
            let mut map = serde_json::Map::new();
            for key in keys {
                if let Some(v) = table.get(&key) {
                    map.insert(key, normalize_toml_value(v.clone()));
                }
            }
            Json::Object(map)
        }
    }
}

/// The canonical JSON of the safety-relevant top-level config that
/// `policy_version` hashes.
pub fn semantic_policy_json(text: &str) -> Result<serde_json::Value> {
    let doc: toml::Value = toml::from_str(text)?;
    let toml::Value::Table(mut table) = doc else {
        bail!("gateway config must be a TOML table");
    };
    for key in POLICY_VERSION_EXCLUDED {
        table.remove(*key);
    }
    Ok(normalize_toml_value(toml::Value::Table(table)))
}

/// Compute the semantic policy version of a TOML gateway config.
pub fn policy_version_from_text(text: &str) -> Result<String> {
    let canonical = semantic_policy_json(text)?;
    let bytes = serde_json::to_vec(&canonical)?;
    Ok(format!("blake3:{}", blake3::hash(&bytes).to_hex()))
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
    fn parses_bedrock_and_approvals() {
        let c = Config::parse(
            r#"
            journal = "j.db"
            [upstream]
            base_url = "https://api.openai.com/v1"
            [bedrock]
            region = "eu-west-1"
            [approvals]
            webhook_url = "http://127.0.0.1:18999/approve"
            timeout_seconds = 30
            [policy.support]
            allow_tools = ["refund_order"]
            [policy.support.tool.refund_order]
            requires_trusted = true
            otherwise = "approve"
            "#,
        )
        .unwrap();
        let b = c.bedrock.unwrap();
        assert_eq!(b.region, "eu-west-1");
        assert_eq!(
            b.resolved_base_url(),
            "https://bedrock-runtime.eu-west-1.amazonaws.com"
        );
        assert_eq!(c.approvals.timeout_seconds, 30);
        assert_eq!(c.approvals.required_approvals, 1);
        assert!(c.approvals.webhook_url.is_some());
        let quorum = Config::parse(
            r#"
            journal = "j.db"
            [upstream]
            base_url = "https://api.openai.com/v1"
            [approvals]
            required_approvals = 2
            "#,
        )
        .unwrap();
        assert_eq!(quorum.approvals.required_approvals, 2);
        assert!(Config::parse(
            "journal = \"j.db\"\n[upstream]\nbase_url = \"https://x/v1\"\n[approvals]\nrequired_approvals = 0\n"
        )
        .is_err());
        let escalated = Config::parse(
            r#"
            journal = "j.db"
            [upstream]
            base_url = "https://api.openai.com/v1"
            [approvals]
            timeout_seconds = 30
            [[approvals.escalations]]
            after_seconds = 10
            name = "oncall"
            [[approvals.escalations]]
            after_seconds = 20
            name = "lead"
            webhook_url = "https://hooks.example.test/lead"
            webhook_secret_env = "LEAD_SECRET"
            "#,
        )
        .unwrap();
        assert_eq!(escalated.approvals.escalations.len(), 2);
        assert_eq!(escalated.approvals.escalations[0].after_seconds, 10);
        assert_eq!(
            escalated.approvals.escalations[1].name.as_deref(),
            Some("lead")
        );
        for bad in [
            "[approvals]\ntimeout_seconds = 30\n[[approvals.escalations]]\nafter_seconds = 0\n",
            "[approvals]\ntimeout_seconds = 30\n[[approvals.escalations]]\nafter_seconds = 30\n",
            "[approvals]\ntimeout_seconds = 30\n[[approvals.escalations]]\nafter_seconds = 10\nname = \"same\"\n[[approvals.escalations]]\nafter_seconds = 20\nname = \"same\"\n",
            "[approvals]\ntimeout_seconds = 30\n[[approvals.escalations]]\nafter_seconds = 10\nwebhook_url = \"ftp://x\"\n",
        ] {
            let text = format!("journal = \"j.db\"\n[upstream]\nbase_url = \"https://x/v1\"\n{bad}");
            assert!(Config::parse(&text).is_err(), "should reject {bad}");
        }
        let slack = Config::parse(
            r#"
            journal = "j.db"
            [upstream]
            base_url = "https://x/v1"
            [approvals.slack]
            signing_secret_env = "SLACK_SECRET"
            users = { U1 = "alice" }
            "#,
        )
        .unwrap();
        let slack = slack.approvals.slack.unwrap();
        assert_eq!(slack.users.get("U1").map(String::as_str), Some("alice"));
        assert_eq!(slack.max_skew_seconds, 300);
        for bad in [
            "[approvals.slack]\nusers = {}\n",
            "[approvals.slack]\nusers = { U1 = \"alice\" }\nmax_skew_seconds = 0\n",
            "[approvals.slack]\nsigning_secret_env = \"\"\nusers = { U1 = \"alice\" }\n",
        ] {
            let text =
                format!("journal = \"j.db\"\n[upstream]\nbase_url = \"https://x/v1\"\n{bad}");
            assert!(Config::parse(&text).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn parses_otel_presets_and_format() {
        for name in [
            "phoenix",
            "langfuse",
            "langsmith",
            "opik",
            "braintrust",
            "weave",
            "langwatch",
            "generic",
        ] {
            let c = Config::parse(&format!(
                r#"
                journal = "j.db"
                [upstream]
                base_url = "https://api.openai.com/v1"
                [otel]
                preset = "{name}"
                project_name = "my-agent"
                logs = false
                format = "json"
                "#
            ))
            .unwrap();
            assert_eq!(c.otel.project_name.as_deref(), Some("my-agent"));
            assert_eq!(c.otel.logs, Some(false));
            assert_eq!(c.otel.audit, None);
            assert_eq!(c.otel.format, OtelFormat::Json);
        }
        let audit = Config::parse(
            "journal = \"j.db\"\n[upstream]\nbase_url = \"https://api.openai.com/v1\"\n[otel]\nendpoint = \"http://127.0.0.1:4318\"\naudit = true\nlogs = false\n",
        )
        .unwrap();
        assert_eq!(audit.otel.audit, Some(true));
        assert_eq!(audit.otel.logs, Some(false));
        let c = Config::parse(
            r#"
            journal = "j.db"
            [upstream]
            base_url = "https://api.openai.com/v1"
            [otel]
            preset = "phoenix"
            "#,
        )
        .unwrap();
        assert_eq!(c.otel.preset, OtelPreset::Phoenix);
        assert_eq!(c.otel.format, OtelFormat::Protobuf);
        assert_eq!(c.otel.logs, None);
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
        // Cache writes default to 1.25x input (5-minute) and 2x input (1-hour).
        assert_eq!(p.cache_write, 1_562_500);
        assert_eq!(p.cache_write_1h(), 2_500_000);
        assert_eq!(c.budgets[0].usd_micros_per_day, Some(2_000_000));
        assert_eq!(c.budgets[0].calls_per_minute, Some(60));
        // No [auth] table: keys come from the default variable, auth stays on.
        assert_eq!(c.auth.keys_env, "JACKLINE_GATEWAY_KEYS");
        assert!(!c.auth.disabled);
        assert_eq!(c.upstream.api_key_env, "OPENAI_API_KEY");
    }

    #[test]
    fn parses_postgres_budget_store_and_its_default_env() {
        let c = Config::parse(
            r#"
            journal = "j.db"
            [upstream]
            base_url = "https://api.openai.com/v1"
            [budget_store]
            kind = "postgres"
            "#,
        )
        .unwrap();
        assert_eq!(c.budget_store.kind, StoreKind::Postgres);
        assert_eq!(c.budget_store.url_env, "JACKLINE_POSTGRES_URL");
        let c = Config::parse(
            r#"
            journal = "j.db"
            [upstream]
            base_url = "https://api.openai.com/v1"
            [budget_store]
            kind = "postgres"
            url_env = "MY_PG_URL"
            key_prefix = "team"
            on_error = "open"
            "#,
        )
        .unwrap();
        assert_eq!(c.budget_store.url_env, "MY_PG_URL");
        assert_eq!(c.budget_store.key_prefix, "team");
        assert_eq!(c.budget_store.on_error, OnJournalError::Open);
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

    #[test]
    fn parses_tripwires_and_admin() {
        let c = Config::parse(&format!(
            "{EXAMPLE}\n[admin]\nkey_env = \"MY_ADMIN\"\n[tripwires]\nburn_rate_usd_per_minute = 0.5\nwindow_seconds = 30\nallowed_models = [\"gpt-test\", \"claude-*\"]\n"
        ))
        .unwrap();
        assert_eq!(c.admin.key_env, "MY_ADMIN");
        assert_eq!(c.tripwires.burn_rate_micros_per_minute, Some(500_000));
        assert_eq!(c.tripwires.window_seconds, 30);
        assert!(c.tripwires.model_allowed(Some("gpt-test")));
        assert!(c.tripwires.model_allowed(Some("claude-opus-5-5")));
        assert!(!c.tripwires.model_allowed(Some("gpt-other")));
        assert!(!c.tripwires.model_allowed(None));
        // $0.50/min over 30s allows $0.25.
        assert!(!c.tripwires.burn_exceeded(250_000));
        assert!(c.tripwires.burn_exceeded(250_001));

        let empty = Config::parse(EXAMPLE).unwrap();
        assert_eq!(empty.admin.key_env, "JACKLINE_ADMIN_KEY");
        assert_eq!(empty.tripwires.window_seconds, 60);
        assert!(empty.tripwires.model_allowed(None));
        assert!(!empty.tripwires.enabled());
        assert!(Config::parse(&format!(
            "{EXAMPLE}\n[tripwires]\nallowed_models = [\"gpt-*x\"]\n"
        ))
        .is_err());
        assert!(Config::parse(&format!("{EXAMPLE}\n[tripwires]\nwindow_seconds = 0\n")).is_err());
        assert!(empty.admin.keys.is_empty());
    }

    #[test]
    fn parses_admin_roles_and_rejects_bad_admin_keys() {
        let c = Config::parse(&format!(
            "{EXAMPLE}\n[admin]\n[[admin.keys]]\nenv = \"ALICE_KEY\"\nrole = \"viewer\"\nname = \"alice\"\n[[admin.keys]]\nenv = \"BOB_KEY\"\nrole = \"approver\"\n"
        ))
        .unwrap();
        assert_eq!(c.admin.keys.len(), 2);
        assert_eq!(c.admin.keys[0].role, AdminRole::Viewer);
        assert_eq!(c.admin.keys[0].name.as_deref(), Some("alice"));
        assert_eq!(c.admin.keys[1].role, AdminRole::Approver);
        assert_eq!(c.admin.keys[1].name, None);
        assert_eq!(AdminRole::Operator.to_string(), "operator");

        assert!(Config::parse(&format!(
            "{EXAMPLE}\n[admin]\n[[admin.keys]]\nenv = \"K\"\nrole = \"root\"\n"
        ))
        .is_err());
        assert!(Config::parse(&format!(
            "{EXAMPLE}\n[admin]\n[[admin.keys]]\nenv = \"\"\nrole = \"viewer\"\n"
        ))
        .is_err());
        assert!(Config::parse(&format!(
            "{EXAMPLE}\n[admin]\n[[admin.keys]]\nenv = \"K1\"\nrole = \"viewer\"\nname = \"same\"\n[[admin.keys]]\nenv = \"K2\"\nrole = \"operator\"\nname = \"same\"\n"
        ))
        .is_err());
    }

    #[test]
    fn parses_oidc_admin_roles_and_rejects_bad_config() {
        let c = Config::parse(&format!(
            "{EXAMPLE}\n[admin.oidc]\nissuer = \"https://idp.example.com\"\naudience = \"jackline\"\njwks_url = \"https://idp.example.com/jwks\"\nrole_map = {{ \"admins\" = \"admin\", \"viewers\" = \"viewer\" }}\n"
        ))
        .unwrap();
        let oidc = c.admin.oidc.unwrap();
        assert_eq!(oidc.issuer, "https://idp.example.com");
        assert_eq!(oidc.audience, "jackline");
        assert_eq!(oidc.groups_claim, "groups");
        assert_eq!(oidc.cache_seconds, 300);
        assert_eq!(oidc.role_map.get("admins"), Some(&AdminRole::Admin));
        assert_eq!(oidc.role_map.get("viewers"), Some(&AdminRole::Viewer));
        let workload = Config::parse(&format!(
            "{EXAMPLE}\n[admin.oidc]\nissuer = \"https://idp\"\naudience = \"a\"\njwks_url = \"https://idp/jwks\"\nsubject_role_map = {{ \"svc-approver\" = \"approver\" }}\n"
        ))
        .unwrap();
        assert_eq!(
            workload
                .admin
                .oidc
                .unwrap()
                .subject_role_map
                .get("svc-approver"),
            Some(&AdminRole::Approver)
        );

        assert!(Config::parse(&format!(
            "{EXAMPLE}\n[admin.oidc]\nissuer = \"ftp://idp\"\naudience = \"a\"\nrole_map = {{ \"g\" = \"viewer\" }}\n"
        ))
        .is_err());
        assert!(Config::parse(&format!(
            "{EXAMPLE}\n[admin.oidc]\nissuer = \"https://idp\"\naudience = \"\"\nrole_map = {{ \"g\" = \"viewer\" }}\n"
        ))
        .is_err());
        assert!(Config::parse(&format!(
            "{EXAMPLE}\n[admin.oidc]\nissuer = \"https://idp\"\naudience = \"a\"\nrole_map = {{}}\n"
        ))
        .is_err());
        assert!(Config::parse(&format!(
            "{EXAMPLE}\n[admin.oidc]\nissuer = \"https://idp\"\naudience = \"a\"\nrole_map = {{ \"g\" = \"root\" }}\n"
        ))
        .is_err());
    }

    #[test]
    fn policy_version_is_semantic_stable_and_ignores_operational_fields() {
        let base = Config::parse(EXAMPLE).unwrap();
        assert!(base.policy_version.starts_with("blake3:"));
        assert_eq!(base.policy_version.len(), "blake3:".len() + 64);

        // Comments, whitespace and table ordering don't change the version.
        let reordered = r#"
            journal = "gateway.db"
            [prices."gpt-5.5"]
            output = 10.0
            cached_input = 0.125
            input = 1.25
            [upstream]
            base_url = "https://api.openai.com/v1"
            [[budget]]
            calls_per_minute = 60
            usd_per_day = 2
            scope = "platform/org:*/store:*"
        "#;
        assert_eq!(
            Config::parse(reordered).unwrap().policy_version,
            base.policy_version
        );

        // Operational settings don't change the policy version.
        let operational = EXAMPLE.replace(
            "journal = \"gateway.db\"",
            "journal = \"gateway.db\"\nlisten = \"127.0.0.1:9999\"\nmode = \"enforce\"",
        ) + "\n[admin]\nkey_env = \"OTHER_ADMIN\"\n[otel]\nendpoint = \"http://127.0.0.1:4318\"\n[alerts]\nwebhook_url = \"http://127.0.0.1:9998/alert\"\n";
        assert_eq!(
            Config::parse(&operational).unwrap().policy_version,
            base.policy_version
        );

        // Safety-relevant changes do change the policy version.
        let budget_changed = EXAMPLE.replace("usd_per_day = 2", "usd_per_day = 3");
        assert_ne!(
            Config::parse(&budget_changed).unwrap().policy_version,
            base.policy_version
        );
        let price_changed = EXAMPLE.replace("input = 1.25", "input = 2.25");
        assert_ne!(
            Config::parse(&price_changed).unwrap().policy_version,
            base.policy_version
        );
        let policy_changed =
            format!("{EXAMPLE}\n[policy.support]\nallow_tools = [\"refund_order\"]\n");
        assert_ne!(
            Config::parse(&policy_changed).unwrap().policy_version,
            base.policy_version
        );
    }
}
