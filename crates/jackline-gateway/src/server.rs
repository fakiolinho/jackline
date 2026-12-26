//! The HTTP gateway (W1): forwards provider API calls, streaming included,
//! checks budgets before each call and journals every call.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::budget::{BudgetStore, Budgets, Exceeded, Reservation};
use crate::budget_postgres::PostgresBudgets;
use crate::budget_redis::RedisBudgets;
use crate::config::{AdminRole, Config, Mode, OnJournalError, PayloadMode, StoreKind};
use crate::control::{ControlState, KeyInfo};
use crate::delegation_ledger::{DelegationError, DelegationLedger, DelegationReservation};
use crate::egress::{Egress, EgressLayer, PqMode, Tls};
use crate::estimate::{self, Endpoint, StreamWatcher};
use crate::journal::{ApprovalDecision, ApprovalRow, Finish, Frozen, Journal, Start, Suspension};
use crate::metrics::Metrics;
use crate::oidc::{OidcError, OidcVerifier};
use crate::redact::Redactor;
use crate::scope::Scope;
use crate::secrets;

/// The client builder for upstream (provider) calls. Its TLS offers hybrid
/// post-quantum key exchange (X25519MLKEM768) first: the crate enables
/// rustls's `prefer-post-quantum` feature, which reqwest leaves off. Each
/// connection's key exchange is recorded in `egress`; with `refuse`, a
/// connection that isn't post-quantum is refused before anything is sent.
pub fn upstream_client(
    timeout: Duration,
    egress: Arc<Egress>,
    refuse: bool,
    ca_file: Option<&std::path::Path>,
) -> anyhow::Result<reqwest::ClientBuilder> {
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(crate::egress::tls_config(ca_file)?)
        .tls_info(true)
        .connector_layer(EgressLayer { egress, refuse })
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(10)))
}

/// The gateway's AWS credentials and endpoint for the Bedrock route.
pub struct BedrockAuth {
    pub region: String,
    pub base_url: String,
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
}

pub struct App {
    pub config: Config,
    pub journal: Arc<Journal>,
    pub budgets: BudgetStore,
    pub metrics: Metrics,
    /// The key exchange of each upstream connection.
    pub egress: Arc<Egress>,
    /// Upstream calls in the config's mode. With `[egress] pq = "enforce"` on
    /// an enforcing gateway, it refuses connections that aren't post-quantum.
    client: reqwest::Client,
    /// Upstream calls in shadow mode: it records, and never refuses.
    shadow_client: reqwest::Client,
    upstream_key: String,
    anthropic_key: Option<String>,
    gemini_key: Option<String>,
    bedrock: Option<BedrockAuth>,
    /// Each configured gateway key's hash, and the scope and run it stands for.
    gateway_keys: HashMap<blake3::Hash, KeyScope>,
    /// Short-lived keys issued through the admin API (hash only), by hash.
    issued_keys: Mutex<HashMap<blake3::Hash, KeyScope>>,
    /// The configured keys, without their secrets, for the admin status API.
    known_keys: Vec<KeyInfo>,
    /// Named/legacy admin keys by hash, with their roles and actors.
    admin_keys: HashMap<blake3::Hash, AdminIdentity>,
    /// Optional OIDC token verifier for SSO admin authentication.
    oidc: Option<Arc<OidcVerifier>>,
    /// The freeze, suspensions and recent spend of each gateway key.
    pub(crate) controls: ControlState,
    /// Optional provider-side brake hooks, with their admin keys loaded.
    pub(crate) brakes: Option<crate::brake::UpstreamBrakes>,
    /// The HTTP client for upstream brake calls.
    pub(crate) brake_client: reqwest::Client,
    /// Serializes upstream brake changes and restores.
    pub(crate) brake_lock: tokio::sync::Mutex<()>,
    /// The last upstream brake outcomes, for the admin status API.
    pub(crate) brake_results: Mutex<Vec<crate::brake::BrakeOutcome>>,
    /// Pending approval persistence, with the optional approval webhook.
    pub(crate) approvals: Option<Arc<crate::approvals::ApprovalService>>,
    /// Escalation tiers for pending approvals.
    pub(crate) approval_escalations: Vec<ApprovalEscalation>,
    /// Slack interactivity runtime for approving/denying from Slack buttons.
    pub(crate) slack_approvals: Option<Arc<SlackApprovalRuntime>>,
    /// Optional outbound incident alert webhook.
    pub(crate) alerts: Option<Arc<crate::alerts::AlertService>>,
    /// Optional OpenTelemetry OTLP/HTTP export.
    pub(crate) otel: Option<Arc<crate::otel::OtelExporter>>,
    /// Shared secret and limits for signed delegation capability tokens.
    pub(crate) delegation: Option<DelegationRuntime>,
    /// Per-token budget usage and parent hold for delegated capabilities.
    pub(crate) delegation_ledger: Arc<DelegationLedger>,
    run_counter: AtomicU64,
    redactor: Redactor,
}

#[derive(Clone)]
pub(crate) struct ApprovalEscalation {
    pub name: String,
    pub after_seconds: u64,
    pub index: u32,
    /// Tier-specific webhook; `None` uses the global `[alerts]` service.
    pub alerts: Option<Arc<crate::alerts::AlertService>>,
}

#[derive(Clone)]
pub(crate) struct SlackApprovalRuntime {
    pub secret: Vec<u8>,
    pub users: HashMap<String, String>,
    pub max_skew_seconds: u64,
}

#[derive(Clone)]
pub(crate) struct DelegationRuntime {
    pub secret: Vec<u8>,
    pub ttl_seconds: u64,
    pub max_token_bytes: usize,
    pub receipt_ttl_seconds: u64,
}

#[derive(Debug, Clone)]
struct AdminIdentity {
    actor: String,
    role: AdminRole,
    /// Named `[[admin.keys]]` identities cannot be overridden by a request's
    /// `by` field; the legacy shared key keeps the old override behaviour.
    fixed_actor: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdminCapability {
    View,
    Approve,
    Operate,
}

impl AdminCapability {
    fn label(self) -> &'static str {
        match self {
            AdminCapability::View => "view the admin API",
            AdminCapability::Approve => "decide approvals",
            AdminCapability::Operate => "operate gateway controls and keys",
        }
    }
}

impl AdminRole {
    fn allows(self, capability: AdminCapability) -> bool {
        match self {
            AdminRole::Admin => true,
            AdminRole::Viewer => matches!(capability, AdminCapability::View),
            AdminRole::Approver => {
                matches!(capability, AdminCapability::View | AdminCapability::Approve)
            }
            AdminRole::Operator => {
                matches!(capability, AdminCapability::View | AdminCapability::Operate)
            }
        }
    }
}

fn key_id_for(hash: &blake3::Hash) -> String {
    hash.to_hex()[..16].to_string()
}

fn legacy_admin_map(key: &str) -> HashMap<blake3::Hash, AdminIdentity> {
    let hash = blake3::hash(key.as_bytes());
    let mut map = HashMap::new();
    map.insert(
        hash,
        AdminIdentity {
            actor: "admin".into(),
            role: AdminRole::Admin,
            fixed_actor: false,
        },
    );
    map
}

/// What a gateway key stands for: nothing (any scope), or a scope and run.
#[derive(Debug, Clone, Default)]
pub struct KeyScope {
    /// A stable public fingerprint of the key, for controls and the journal.
    pub key_id: String,
    pub scope: Option<Scope>,
    pub run: Option<String>,
    /// When set (short-lived issued keys), requests after this instant are refused.
    pub expires_ms: Option<u64>,
}

impl KeyScope {
    /// The scope a request gets: the key's, narrowed by the header if it's
    /// inside it. `Err` when the header tries to leave the key's scope.
    pub fn resolve(&self, header: Option<Scope>) -> Result<Scope, String> {
        match (&self.scope, header) {
            (None, h) => Ok(h.unwrap_or_else(Scope::default_scope)),
            (Some(base), None) => Ok(base.clone()),
            (Some(base), Some(h)) => {
                let (b, s) = (base.as_string(), h.as_string());
                if s == b || s.starts_with(&format!("{b}/")) {
                    Ok(h)
                } else {
                    Err(format!("this key is for {b}, and {s} isn't inside it"))
                }
            }
        }
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl App {
    /// Open the journal, rebuild the budget counters from it, and read keys
    /// from the environment.
    pub async fn new(config: Config) -> anyhow::Result<Arc<Self>> {
        let upstream_key = secrets::required(&config.upstream.api_key_env)?;
        let gateway_keys = if config.auth.disabled {
            HashMap::new()
        } else {
            let mut keys = HashMap::new();
            for k in secrets::value(&config.auth.keys_env)?
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
            {
                let hash = blake3::hash(k.as_bytes());
                keys.insert(
                    hash,
                    KeyScope {
                        key_id: key_id_for(&hash),
                        ..KeyScope::default()
                    },
                );
            }
            for sk in &config.auth.keys {
                let key = secrets::required(&sk.env)
                    .with_context(|| format!("the gateway key for {}", sk.scope))?;
                let hash = blake3::hash(key.trim().as_bytes());
                keys.insert(
                    hash,
                    KeyScope {
                        key_id: key_id_for(&hash),
                        scope: Some(Scope::parse(&sk.scope)?),
                        run: sk.run.clone(),
                        expires_ms: None,
                    },
                );
            }
            if keys.is_empty() {
                anyhow::bail!(
                    "no gateway keys: export {} (comma-separated), add [[auth.keys]], or set auth.disabled = true for local testing",
                    config.auth.keys_env
                );
            }
            keys
        };
        let anthropic_key = match &config.anthropic {
            Some(a) => Some(
                secrets::required(&a.api_key_env).with_context(|| "the Anthropic key isn't set")?,
            ),
            None => None,
        };
        let mut admin_keys = HashMap::new();
        if let Some(key) = secrets::value(&config.admin.key_env)? {
            admin_keys.extend(legacy_admin_map(&key));
        }
        for ak in &config.admin.keys {
            let key = secrets::required(&ak.env)
                .with_context(|| format!("the admin key for role {} isn't set", ak.role))?;
            let hash = blake3::hash(key.as_bytes());
            let actor = match &ak.name {
                Some(name) => name.trim().to_string(),
                None => format!("admin-{}", key_id_for(&hash)),
            };
            if admin_keys
                .insert(
                    hash,
                    AdminIdentity {
                        actor,
                        role: ak.role,
                        fixed_actor: true,
                    },
                )
                .is_some()
            {
                anyhow::bail!("the admin key in {} is configured more than once", ak.env);
            }
        }
        Self::build(
            config,
            upstream_key,
            anthropic_key,
            gateway_keys,
            admin_keys,
            None,
        )
        .await
    }

    /// Like `new`, with the provider key and the gateway keys passed in.
    pub async fn with_keys(
        config: Config,
        upstream_key: &str,
        anthropic_key: Option<&str>,
        gateway_keys: &[&str],
    ) -> anyhow::Result<Arc<Self>> {
        let keys = gateway_keys
            .iter()
            .map(|k| {
                let hash = blake3::hash(k.as_bytes());
                (
                    hash,
                    KeyScope {
                        key_id: key_id_for(&hash),
                        ..KeyScope::default()
                    },
                )
            })
            .collect();
        Self::build(
            config,
            upstream_key.to_string(),
            anthropic_key.map(str::to_string),
            keys,
            HashMap::new(),
            None,
        )
        .await
    }

    /// Like `with_keys`, with an admin key for the controls API.
    pub async fn with_keys_and_admin(
        config: Config,
        upstream_key: &str,
        anthropic_key: Option<&str>,
        gateway_keys: &[&str],
        admin_key: &str,
    ) -> anyhow::Result<Arc<Self>> {
        let keys = gateway_keys
            .iter()
            .map(|k| {
                let hash = blake3::hash(k.as_bytes());
                (
                    hash,
                    KeyScope {
                        key_id: key_id_for(&hash),
                        ..KeyScope::default()
                    },
                )
            })
            .collect();
        Self::build(
            config,
            upstream_key.to_string(),
            anthropic_key.map(str::to_string),
            keys,
            legacy_admin_map(admin_key),
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn build(
        config: Config,
        upstream_key: String,
        anthropic_key: Option<String>,
        gateway_keys: HashMap<blake3::Hash, KeyScope>,
        admin_keys: HashMap<blake3::Hash, AdminIdentity>,
        delegation_secret: Option<String>,
    ) -> anyhow::Result<Arc<Self>> {
        // Load the tokenizers in the background, so the first call that
        // needs one doesn't wait half a second for it.
        std::thread::spawn(|| {
            let _ = tiktoken_rs::o200k_base_singleton();
            let _ = tiktoken_rs::cl100k_base_singleton();
        });
        let gemini_key = match &config.gemini {
            Some(g) => Some(
                secrets::required(&g.api_key_env).with_context(|| "the Gemini key isn't set")?,
            ),
            None => None,
        };
        let bedrock = match &config.bedrock {
            Some(b) => Some(BedrockAuth {
                region: b.region.clone(),
                base_url: b.resolved_base_url(),
                access_key: secrets::required(&b.access_key_env)
                    .with_context(|| "the AWS access key isn't set")?,
                secret_key: secrets::required(&b.secret_key_env)
                    .with_context(|| "the AWS secret key isn't set")?,
                session_token: secrets::value(&b.session_token_env)?,
            }),
            None => None,
        };
        let journal = Arc::new(Journal::open(&config.journal)?);
        let now = now_ms();
        let closed = journal.close_interrupted(now)?;
        if !closed.is_empty() {
            tracing::warn!(
                calls = closed.len(),
                "closed calls the last run of the gateway left open"
            );
        }
        let policy_change = journal.record_policy_version(&config.policy_version, now)?;
        if policy_change.changed {
            tracing::info!(
                policy_version = %config.policy_version,
                previous = policy_change.previous.as_deref().unwrap_or("none"),
                "gateway policy loaded"
            );
            let detail = format!(
                "previous={}",
                policy_change.previous.as_deref().unwrap_or("none")
            );
            if let Err(e) = journal.record_admin_audit(
                now,
                "gateway",
                "system",
                "policy.load",
                Some(&config.policy_version),
                Some(&detail),
            ) {
                tracing::warn!(error = %e, "recording the policy load audit entry failed");
            }
        }
        let budgets = match config.budget_store.kind {
            StoreKind::Memory => {
                let budgets = Budgets::new(config.budgets.clone());
                for row in journal.rows_since(0)? {
                    if let Ok(scope) = Scope::parse(&row.scope) {
                        let cost = row.cost_micros.unwrap_or(row.reserved_micros);
                        budgets.replay(&scope, row.started_ms, cost, now);
                        budgets.note_run(&row.run_id, row.started_ms);
                    }
                }
                BudgetStore::Memory(budgets)
            }
            StoreKind::Redis => {
                let env = &config.budget_store.url_env;
                let url = std::env::var(env)
                    .map_err(|_| anyhow::anyhow!("budget_store is redis, but {env} isn't set"))?;
                let redis = RedisBudgets::connect(
                    config.budgets.clone(),
                    &url,
                    &config.budget_store.key_prefix,
                )
                .await?;
                BudgetStore::Redis(redis)
            }
            StoreKind::Postgres => {
                let env = &config.budget_store.url_env;
                let url = std::env::var(env).map_err(|_| {
                    anyhow::anyhow!("budget_store is postgres, but {env} isn't set")
                })?;
                let postgres = PostgresBudgets::connect(
                    config.budgets.clone(),
                    &url,
                    &config.budget_store.key_prefix,
                )
                .await?;
                BudgetStore::Postgres(postgres)
            }
        };
        // A shared store keeps the counters; only what this gateway left
        // reserved when it stopped needs settling, at its reservation.
        for call in &closed {
            if let Ok(scope) = Scope::parse(&call.scope) {
                budgets
                    .settle_crashed(
                        &scope,
                        call.started_ms,
                        call.reserved_micros,
                        &format!("call-{}", call.id),
                    )
                    .await?;
            }
        }
        let controls = ControlState::load(&journal, now, config.tripwires.window_ms())?;
        let known_keys: Vec<KeyInfo> = if config.auth.disabled {
            vec![KeyInfo {
                key_id: "anonymous".into(),
                scope: None,
                run: None,
                suspended: false,
                reason: None,
                suspended_at_ms: None,
            }]
        } else {
            let mut keys: Vec<KeyInfo> = gateway_keys
                .values()
                .map(|k| KeyInfo {
                    key_id: k.key_id.clone(),
                    scope: k.scope.as_ref().map(Scope::as_string),
                    run: k.run.clone(),
                    suspended: false,
                    reason: None,
                    suspended_at_ms: None,
                })
                .collect();
            keys.sort_by(|a, b| a.key_id.cmp(&b.key_id));
            keys.dedup_by(|a, b| a.key_id == b.key_id);
            keys
        };
        // Refusing changes traffic, so shadow mode (the config's, or a
        // request's `X-Jackline-Mode: shadow`) only records would-refuse.
        let egress = Arc::new(Egress::new());
        let build = |refuse: bool| -> anyhow::Result<reqwest::Client> {
            Ok(upstream_client(
                Duration::from_secs(config.upstream.timeout_seconds),
                egress.clone(),
                refuse,
                config.egress.ca_file.as_deref(),
            )?
            .build()?)
        };
        let client = build(config.egress.pq == PqMode::Enforce && config.mode == Mode::Enforce)?;
        let shadow_client = build(false)?;
        let brakes = crate::brake::UpstreamBrakes::load(&config.brakes)?;
        let brake_client = upstream_client(
            Duration::from_secs(30),
            egress.clone(),
            false,
            config.egress.ca_file.as_deref(),
        )?
        .build()?;
        let oidc = match &config.admin.oidc {
            Some(cfg) => Some(Arc::new(
                OidcVerifier::connect(cfg)
                    .await
                    .context("can't configure [admin.oidc]")?,
            )),
            None => None,
        };
        let admin_enabled = !admin_keys.is_empty() || oidc.is_some();
        let alerts = crate::alerts::AlertService::from_config(&config.alerts)?;
        let mut approval_escalations = Vec::new();
        for (idx, tier) in config.approvals.escalations.iter().enumerate() {
            let name = tier
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("tier-{}", idx + 1));
            let tier_alerts = if let Some(url) = &tier.webhook_url {
                let secret_env = tier
                    .webhook_secret_env
                    .clone()
                    .unwrap_or_else(|| config.alerts.webhook_secret_env.clone());
                let cfg = crate::config::AlertsConfig {
                    webhook_url: Some(url.clone()),
                    webhook_secret_env: secret_env,
                    timeout_seconds: config.alerts.timeout_seconds.max(1),
                    events: vec!["approval_escalated".into()],
                    format: config.alerts.format,
                };
                crate::alerts::AlertService::from_config(&cfg)?
            } else {
                None
            };
            approval_escalations.push(ApprovalEscalation {
                name,
                after_seconds: tier.after_seconds,
                index: idx as u32 + 1,
                alerts: tier_alerts,
            });
        }
        approval_escalations.sort_by_key(|tier| (tier.after_seconds, tier.index));
        let approvals = crate::approvals::service_from_config(
            &config.approvals,
            brake_client.clone(),
            journal.clone(),
            admin_enabled,
            alerts.clone(),
        )?;
        let slack_approvals = match &config.approvals.slack {
            Some(cfg) => {
                let secret = secrets::required(&cfg.signing_secret_env).with_context(|| {
                    "approvals.slack is configured, but its signing secret isn't set"
                })?;
                Some(Arc::new(SlackApprovalRuntime {
                    secret: secret.into_bytes(),
                    users: cfg
                        .users
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    max_skew_seconds: cfg.max_skew_seconds,
                }))
            }
            None => None,
        };
        let otel = crate::otel::exporter_from_config(&config.otel)?;
        let delegation = match &config.delegation {
            Some(d) => {
                let secret = match delegation_secret {
                    Some(s) => s,
                    None => secrets::required(&d.secret_env)
                        .with_context(|| "delegation is configured, but its secret isn't set")?,
                };
                if secret.is_empty() {
                    anyhow::bail!("delegation secret is empty");
                }
                Some(DelegationRuntime {
                    secret: secret.into_bytes(),
                    ttl_seconds: d.token_ttl_seconds,
                    max_token_bytes: d.max_token_bytes,
                    receipt_ttl_seconds: d.receipt_ttl_seconds,
                })
            }
            None => None,
        };
        let delegation_ledger =
            Arc::new(DelegationLedger::connect(&config, journal.clone()).await?);
        let drained = delegation_ledger.drain_outbox(&journal).await;
        if drained > 0 {
            tracing::info!(
                drained,
                "retried pending delegation settlements from the outbox"
            );
        }
        delegation_ledger.spawn_outbox_drainer(journal.clone());
        let mut issued_keys: HashMap<blake3::Hash, KeyScope> = HashMap::new();
        if !config.auth.disabled {
            for row in journal.issued_keys(now)? {
                if let Ok(hash) = blake3::Hash::from_hex(&row.key_hash) {
                    let scope = row.scope.as_deref().map(Scope::parse).transpose()?;
                    issued_keys.insert(
                        hash,
                        KeyScope {
                            key_id: row.key_id,
                            scope,
                            run: row.run,
                            expires_ms: Some(row.expires_ms),
                        },
                    );
                }
            }
        }
        let app = Arc::new(App {
            metrics: Metrics::default(),
            egress,
            budgets,
            journal,
            client,
            shadow_client,
            upstream_key,
            anthropic_key,
            gemini_key,
            bedrock,
            gateway_keys,
            issued_keys: Mutex::new(issued_keys),
            known_keys,
            admin_keys,
            oidc,
            controls,
            brakes,
            brake_client,
            brake_lock: tokio::sync::Mutex::new(()),
            brake_results: Mutex::new(Vec::new()),
            approvals,
            approval_escalations,
            slack_approvals,
            alerts,
            otel,
            delegation,
            delegation_ledger,
            run_counter: AtomicU64::new(0),
            redactor: Redactor::new(&config.redaction)?,
            config,
        });
        if policy_change.changed {
            let detail = format!(
                "previous={}",
                policy_change.previous.as_deref().unwrap_or("none")
            );
            if let Some(otel) = &app.otel {
                otel.emit_audit(
                    now,
                    "gateway",
                    "system",
                    "policy.load",
                    Some(&app.config.policy_version),
                    Some(&detail),
                );
            }
        }
        if !app.approval_escalations.is_empty() {
            spawn_approval_escalator(Arc::downgrade(&app));
        }
        Ok(app)
    }

    /// Sweep pending approvals and emit/audit any escalation tiers now due.
    pub(crate) fn check_approval_escalations(&self, now: u64) {
        let _ = self.journal.expire_pending_approvals(now);
        let Ok(rows) = self.journal.pending_approvals(now) else {
            return;
        };
        for row in rows {
            let elapsed_ms = now.saturating_sub(row.requested_at_ms);
            for tier in &self.approval_escalations {
                if elapsed_ms < tier.after_seconds.saturating_mul(1000) {
                    continue;
                }
                let fired = self
                    .journal
                    .claim_approval_escalation(&row.id, &tier.name, now)
                    .unwrap_or(false);
                if !fired {
                    continue;
                }
                let elapsed_seconds = elapsed_ms / 1000;
                if let Some(alerts) = tier.alerts.as_ref().or(self.alerts.as_ref()) {
                    alerts.emit_approval_escalated(
                        &row.id,
                        &row.run_id,
                        &row.scope,
                        &row.tool,
                        &row.reason,
                        row.expires_at_ms,
                        &tier.name,
                        tier.index,
                        elapsed_seconds,
                    );
                }
                self.record_audit(
                    "gateway",
                    "system",
                    "approval.escalate",
                    Some(&row.id),
                    Some(&format!(
                        "tier={} tier_index={} elapsed_seconds={elapsed_seconds}",
                        tier.name, tier.index
                    )),
                    now,
                );
            }
        }
    }

    /// Reserve on the budget store. If the store can't be reached, the call
    /// is refused (`on_error = "closed"`) or let through unchecked (`open`).
    async fn reserve(
        &self,
        endpoint: Endpoint,
        scope: &Scope,
        amount: u64,
        now: u64,
        force: bool,
    ) -> Result<(Reservation, Option<Exceeded>), Response> {
        match self.budgets.reserve(scope, amount, now, force).await {
            Ok(v) => Ok(v),
            Err(e) => {
                self.metrics.count("budget_store_error");
                tracing::error!(error = %e, "budget store unavailable");
                if self.config.budget_store.on_error == OnJournalError::Closed {
                    Err(api_error(
                        endpoint,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "jackline_budget_store_unavailable",
                        "budget_store_unavailable",
                        "Jackline gateway: the budget store can't be reached, so the call wasn't forwarded.",
                        Value::Null,
                    ))
                } else {
                    Ok((Reservation::default(), None))
                }
            }
        }
    }

    /// Redact and store a payload; a failure is logged, not fatal.
    fn store_payload(&self, call_id: i64, kind: &str, body: &[u8]) {
        let (text, redactions) = self.redactor.redact(&String::from_utf8_lossy(body));
        self.metrics.add_redactions(redactions);
        if let Err(e) =
            self.journal
                .store_payload(call_id, kind, text.as_bytes(), redactions, now_ms())
        {
            self.metrics.count("journal_error");
            tracing::error!(error = %e, "storing a payload failed");
        }
    }

    pub(crate) fn new_run_id(&self) -> String {
        let n = self.run_counter.fetch_add(1, Ordering::Relaxed);
        let h = blake3::hash(format!("{}:{}:{}", now_ms(), std::process::id(), n).as_bytes());
        format!("gw-{}", &h.to_hex()[..16])
    }

    /// What `token` stands for, if it's a configured or issued gateway key.
    pub(crate) fn key_for(&self, token: &str) -> Option<KeyScope> {
        if self.config.auth.disabled {
            return Some(KeyScope {
                key_id: "anonymous".into(),
                ..KeyScope::default()
            });
        }
        let hash = blake3::hash(token.trim().as_bytes());
        if let Some(scope) = self.gateway_keys.get(&hash) {
            return Some(scope.clone());
        }
        let mut issued = self.issued_keys.lock().expect("issued keys lock");
        let scope = issued.get(&hash).cloned()?;
        if scope.expires_ms.is_some_and(|expires| now_ms() >= expires) {
            issued.remove(&hash);
            return None;
        }
        Some(scope)
    }

    fn issued_key_known(&self, key_id: &str) -> bool {
        self.issued_keys
            .lock()
            .expect("issued keys lock")
            .values()
            .any(|k| k.key_id == key_id)
    }

    /// Like `with_keys`, with keys that stand for a scope: (key, scope, run).
    pub async fn with_scoped_keys(
        config: Config,
        upstream_key: &str,
        keys: &[(&str, Option<&str>, Option<&str>)],
    ) -> anyhow::Result<Arc<Self>> {
        Self::with_scoped_keys_and_admin(config, upstream_key, keys, None).await
    }

    /// Like `with_scoped_keys`, with an optional admin key for the controls API.
    pub async fn with_scoped_keys_and_admin(
        config: Config,
        upstream_key: &str,
        keys: &[(&str, Option<&str>, Option<&str>)],
        admin_key: Option<&str>,
    ) -> anyhow::Result<Arc<Self>> {
        let mut map = HashMap::new();
        for (k, scope, run) in keys {
            let hash = blake3::hash(k.as_bytes());
            map.insert(
                hash,
                KeyScope {
                    key_id: key_id_for(&hash),
                    scope: scope.map(Scope::parse).transpose()?,
                    run: run.map(str::to_string),
                    expires_ms: None,
                },
            );
        }
        let admin = match admin_key.map(str::trim).filter(|k| !k.is_empty()) {
            Some(key) => legacy_admin_map(key),
            None => HashMap::new(),
        };
        Self::build(config, upstream_key.to_string(), None, map, admin, None).await
    }

    /// Like `with_scoped_keys`, with a delegation signing secret for tests and
    /// embedders that don't load it from the environment.
    pub async fn with_scoped_keys_and_delegation(
        config: Config,
        upstream_key: &str,
        keys: &[(&str, Option<&str>, Option<&str>)],
        delegation_secret: &str,
    ) -> anyhow::Result<Arc<Self>> {
        let mut map = HashMap::new();
        for (k, scope, run) in keys {
            let hash = blake3::hash(k.as_bytes());
            map.insert(
                hash,
                KeyScope {
                    key_id: key_id_for(&hash),
                    scope: scope.map(Scope::parse).transpose()?,
                    run: run.map(str::to_string),
                    expires_ms: None,
                },
            );
        }
        Self::build(
            config,
            upstream_key.to_string(),
            None,
            map,
            HashMap::new(),
            Some(delegation_secret.to_string()),
        )
        .await
    }

    /// Like `with_scoped_keys_and_delegation`, with an admin key too.
    pub async fn with_scoped_keys_admin_and_delegation(
        config: Config,
        upstream_key: &str,
        keys: &[(&str, Option<&str>, Option<&str>)],
        admin_key: &str,
        delegation_secret: &str,
    ) -> anyhow::Result<Arc<Self>> {
        let mut map = HashMap::new();
        for (k, scope, run) in keys {
            let hash = blake3::hash(k.as_bytes());
            map.insert(
                hash,
                KeyScope {
                    key_id: key_id_for(&hash),
                    scope: scope.map(Scope::parse).transpose()?,
                    run: run.map(str::to_string),
                    expires_ms: None,
                },
            );
        }
        Self::build(
            config,
            upstream_key.to_string(),
            None,
            map,
            legacy_admin_map(admin_key),
            Some(delegation_secret.to_string()),
        )
        .await
    }

    /// Freeze the gateway and persist it in the journal.
    pub fn freeze_gateway(&self, reason: &str, at_ms: u64) -> anyhow::Result<Frozen> {
        let frozen = Frozen {
            at_ms,
            reason: reason.to_string(),
        };
        self.controls.set_frozen(Some(frozen.clone()));
        if let Err(e) = self.journal.freeze(at_ms, reason) {
            tracing::error!(error = %e, "persisting the gateway freeze failed");
            return Err(e);
        }
        Ok(frozen)
    }

    /// Lift the gateway freeze.
    pub fn unfreeze_gateway(&self) -> anyhow::Result<()> {
        self.controls.set_frozen(None);
        if let Err(e) = self.journal.unfreeze() {
            tracing::error!(error = %e, "persisting the unfreeze failed");
            return Err(e);
        }
        Ok(())
    }

    /// Suspend one key and persist it in the journal.
    pub fn suspend_key(
        &self,
        key_id: &str,
        reason: &str,
        at_ms: u64,
    ) -> anyhow::Result<Suspension> {
        let suspension = Suspension {
            key_id: key_id.to_string(),
            at_ms,
            reason: reason.to_string(),
        };
        self.controls
            .set_suspension(key_id, Some(suspension.clone()));
        if let Err(e) = self.journal.suspend(key_id, at_ms, reason) {
            tracing::error!(error = %e, key_id, "persisting the key suspension failed");
            return Err(e);
        }
        Ok(suspension)
    }

    /// Resume one suspended key.
    pub fn resume_key(&self, key_id: &str) -> anyhow::Result<bool> {
        let removed = self.controls.set_suspension(key_id, None).is_some();
        let persisted = self.journal.resume(key_id)?;
        Ok(removed || persisted)
    }

    /// Record settled spend and trip the burn-rate wire when enforce is on.
    pub(crate) fn note_key_spend(
        self: &Arc<Self>,
        key_id: &str,
        at_ms: u64,
        micros: u64,
        enforce: bool,
    ) {
        let tw = &self.config.tripwires;
        if !tw.enabled() {
            return;
        }
        self.controls
            .record_spend(key_id, at_ms, micros, tw.window_ms());
        if !enforce {
            return;
        }
        if let Some(rate) = tw.burn_rate_micros_per_minute {
            let total = self.controls.burn_total(key_id, at_ms, tw.window_ms());
            if tw.burn_exceeded(total) && self.controls.suspension(key_id).is_none() {
                let reason = burn_reason(total, rate, tw.window_seconds);
                match self.suspend_key(key_id, &reason, at_ms) {
                    Ok(_) => {
                        self.metrics.count("tripwire_burn_rate");
                    }
                    Err(_) => {
                        // The in-memory suspension still applies.
                        self.metrics.count("tripwire_burn_rate");
                    }
                }
                self.spawn_key_brakes(key_id, at_ms);
            }
        }
    }

    /// The admin status: freeze, suspensions, and the configured keys.
    pub fn status_json(&self) -> Value {
        let frozen = self.controls.frozen();
        let suspended = self.controls.suspensions();
        let keys: Vec<Value> = self
            .known_keys
            .iter()
            .map(|k| {
                let s = self.controls.suspension(&k.key_id);
                json!({
                    "key_id": k.key_id,
                    "scope": k.scope,
                    "run": k.run,
                    "suspended": s.is_some(),
                    "reason": s.as_ref().map(|x| x.reason.clone()),
                    "suspended_at_ms": s.as_ref().map(|x| x.at_ms),
                })
            })
            .collect();
        let brake_state = match self.brakes {
            Some(_) => {
                let active = self.journal.brakes().unwrap_or_else(|e| {
                    tracing::error!(error = %e, "reading the upstream brake state failed");
                    Vec::new()
                });
                let recent = self
                    .brake_results
                    .lock()
                    .expect("brake results lock")
                    .clone();
                json!({
                    "configured": true,
                    "active": active,
                    "last_results": recent,
                })
            }
            None => json!({
                "configured": false,
                "active": [],
                "last_results": [],
            }),
        };
        let mut issued: Vec<Value> = self
            .issued_keys
            .lock()
            .expect("issued keys lock")
            .values()
            .map(|k| {
                let s = self.controls.suspension(&k.key_id);
                json!({
                    "key_id": k.key_id,
                    "scope": k.scope.as_ref().map(Scope::as_string),
                    "run": k.run,
                    "expires_at_ms": k.expires_ms,
                    "suspended": s.is_some(),
                    "reason": s.as_ref().map(|x| x.reason.clone()),
                    "suspended_at_ms": s.as_ref().map(|x| x.at_ms),
                })
            })
            .collect();
        issued.sort_by(|a, b| {
            a["key_id"]
                .as_str()
                .unwrap_or("")
                .cmp(b["key_id"].as_str().unwrap_or(""))
        });
        let legal_hold = self.journal.legal_hold().unwrap_or_else(|e| {
            tracing::error!(error = %e, "reading the legal hold state failed");
            None
        });
        json!({
            "policy_version": self.config.policy_version,
            "frozen": frozen.is_some(),
            "frozen_at_ms": frozen.as_ref().map(|f| f.at_ms),
            "frozen_reason": frozen.as_ref().map(|f| f.reason.clone()),
            "suspended": suspended,
            "keys": keys,
            "issued_keys": issued,
            "brakes": brake_state,
            "legal_hold": legal_hold,
        })
    }

    async fn admin_actor(&self, headers: &HeaderMap) -> Result<AdminIdentity, Response> {
        if self.admin_keys.is_empty() && self.oidc.is_none() {
            return Err(api_error(
                Endpoint::Other,
                StatusCode::SERVICE_UNAVAILABLE,
                "jackline_admin_disabled",
                "admin_disabled",
                "Jackline gateway: the admin API is disabled; set the admin key environment variable or configure [[admin.keys]] or [admin.oidc].",
                Value::Null,
            ));
        }
        let direct = headers
            .get("x-jackline-admin-key")
            .and_then(|v| v.to_str().ok());
        let bearer = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        for token in [direct, bearer].into_iter().flatten() {
            if let Some(identity) = self.admin_keys.get(&blake3::hash(token.trim().as_bytes())) {
                return Ok(identity.clone());
            }
        }
        if let (Some(verifier), Some(token)) = (&self.oidc, bearer.map(str::trim)) {
            if !token.is_empty() {
                return match verifier.verify(token).await {
                    Ok(identity) => Ok(AdminIdentity {
                        actor: identity.actor,
                        role: identity.role,
                        fixed_actor: true,
                    }),
                    Err(OidcError::Invalid(msg)) => Err(api_error(
                        Endpoint::Other,
                        StatusCode::UNAUTHORIZED,
                        "invalid_request_error",
                        "admin_unauthorized",
                        &format!("Jackline gateway: OIDC token rejected: {msg}."),
                        Value::Null,
                    )),
                    Err(OidcError::Forbidden(msg)) => Err(api_error(
                        Endpoint::Other,
                        StatusCode::FORBIDDEN,
                        "permission_error",
                        "admin_forbidden",
                        &format!("Jackline gateway: {msg}."),
                        Value::Null,
                    )),
                    Err(OidcError::Unavailable(msg)) => Err(api_error(
                        Endpoint::Other,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "jackline_admin_auth_unavailable",
                        "admin_auth_unavailable",
                        &format!("Jackline gateway: {msg}."),
                        Value::Null,
                    )),
                };
            }
        }
        Err(api_error(
            Endpoint::Other,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "admin_unauthorized",
            "Jackline gateway: missing or wrong admin key.",
            Value::Null,
        ))
    }

    async fn admin_authorized(
        &self,
        headers: &HeaderMap,
        capability: AdminCapability,
    ) -> Result<AdminIdentity, Response> {
        let identity = self.admin_actor(headers).await?;
        if identity.role.allows(capability) {
            Ok(identity)
        } else {
            Err(api_error(
                Endpoint::Other,
                StatusCode::FORBIDDEN,
                "permission_error",
                "admin_forbidden",
                &format!(
                    "Jackline gateway: admin role `{}` cannot {}.",
                    identity.role,
                    capability.label()
                ),
                Value::Null,
            ))
        }
    }

    fn record_admin_audit(
        &self,
        identity: &AdminIdentity,
        action: &str,
        target: Option<&str>,
        detail: Option<&str>,
        at_ms: u64,
    ) {
        self.record_audit(
            &identity.actor,
            identity.role.as_str(),
            action,
            target,
            detail,
            at_ms,
        );
    }

    fn record_audit(
        &self,
        actor: &str,
        role: &str,
        action: &str,
        target: Option<&str>,
        detail: Option<&str>,
        at_ms: u64,
    ) {
        match self
            .journal
            .record_admin_audit(at_ms, actor, role, action, target, detail)
        {
            Ok(_) => {
                if let Some(otel) = &self.otel {
                    otel.emit_audit(at_ms, actor, role, action, target, detail);
                }
            }
            Err(e) => tracing::error!(
                actor = %actor,
                action,
                error = %e,
                "recording an admin audit entry failed"
            ),
        }
    }

    /// The scope and run the request's gateway key stands for; `None` if the
    /// key isn't a gateway key.
    fn key_scope(&self, headers: &HeaderMap) -> Option<KeyScope> {
        if self.config.auth.disabled {
            return Some(KeyScope {
                key_id: "anonymous".into(),
                ..KeyScope::default()
            });
        }
        // OpenAI SDKs send `Authorization: Bearer`, Anthropic's send `x-api-key`.
        let bearer = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        let api_key = headers
            .get("x-api-key")
            .or_else(|| headers.get("x-goog-api-key"))
            .and_then(|v| v.to_str().ok());
        // AWS SDKs sign with SigV4: the access key id is the gateway key.
        let sigv4_key = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .filter(|v| v.starts_with("AWS4-HMAC-SHA256 "))
            .and_then(|v| {
                v.split([' ', ','])
                    .find_map(|part| part.strip_prefix("Credential="))
                    .and_then(|cred| cred.split('/').next())
            });
        let token = bearer.or(api_key).or(sigv4_key)?;
        self.key_for(token)
    }
}

/// Apply the retention rules every hour, in the background.
pub fn spawn_retention(app: Arc<App>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let app = app.clone();
            let result = tokio::task::spawn_blocking(move || {
                app.journal.prune(now_ms(), |scope| {
                    let s = Scope::parse(scope).unwrap_or_else(|_| Scope::default_scope());
                    app.config.payload_policy(&s)
                })
            })
            .await;
            match result {
                Ok(Ok((0, 0))) => {}
                Ok(Ok((payloads, calls))) => {
                    tracing::info!(payloads, calls, "retention pruned the journal")
                }
                Ok(Err(e)) => tracing::error!(error = %e, "retention failed"),
                Err(e) => tracing::error!(error = %e, "retention task failed"),
            }
        }
    });
}

fn spawn_approval_escalator(weak: std::sync::Weak<App>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let Some(app) = weak.upgrade() else {
                break;
            };
            app.check_approval_escalations(now_ms());
        }
    });
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/metrics", get(metrics))
        .route("/jackline/v1/endorse", axum::routing::post(endorse))
        .route("/jackline/v1/delegate", axum::routing::post(delegate))
        .route(
            "/jackline/v1/delegation/{id}/complete",
            axum::routing::post(complete_delegation),
        )
        .route(
            "/jackline/v1/admin/receipts",
            axum::routing::post(admin_issue_receipt),
        )
        .route("/jackline/v1/extract", axum::routing::post(extract))
        .route("/jackline/v1/budget", get(budget_left))
        .route("/jackline/v1/admin/status", get(admin_status))
        .route("/jackline/v1/admin/audit", get(admin_audit))
        .route("/jackline/v1/admin/policy", get(admin_policy))
        .route(
            "/jackline/v1/admin/hold",
            get(admin_hold_status).post(admin_hold_set),
        )
        .route(
            "/jackline/v1/admin/hold/clear",
            axum::routing::post(admin_hold_clear),
        )
        .route(
            "/jackline/v1/admin/freeze",
            axum::routing::post(admin_freeze),
        )
        .route(
            "/jackline/v1/admin/unfreeze",
            axum::routing::post(admin_unfreeze),
        )
        .route(
            "/jackline/v1/admin/keys/issue",
            axum::routing::post(admin_issue_key),
        )
        .route(
            "/jackline/v1/admin/keys/{id}/revoke",
            axum::routing::post(admin_revoke_key),
        )
        .route(
            "/jackline/v1/admin/keys/{id}/suspend",
            axum::routing::post(admin_suspend),
        )
        .route(
            "/jackline/v1/admin/keys/{id}/resume",
            axum::routing::post(admin_resume),
        )
        .route("/jackline/v1/admin/approvals", get(admin_approvals))
        .route(
            "/jackline/v1/admin/approvals/{id}",
            get(admin_approval_detail),
        )
        .route(
            "/jackline/v1/admin/approvals/{id}/approve",
            axum::routing::post(admin_approve),
        )
        .route(
            "/jackline/v1/admin/approvals/{id}/deny",
            axum::routing::post(admin_deny),
        )
        .route(
            "/jackline/v1/approvals/slack",
            axum::routing::post(slack_approval_action),
        )
        .fallback(proxy)
        .with_state(app)
}

fn burn_reason(total_micros: u64, rate_micros_per_minute: u64, window_seconds: u64) -> String {
    format!(
        "burn rate exceeded: ${:.4} in the last {window_seconds}s (limit ${:.4}/min)",
        total_micros as f64 / 1e6,
        rate_micros_per_minute as f64 / 1e6
    )
}

async fn admin_reason(req: Request, default: &str) -> Result<String, Response> {
    let body = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return Err(api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_reason",
                "Jackline gateway: the admin request body is too large.",
                Value::Null,
            ))
        }
    };
    if body.is_empty() {
        return Ok(default.to_string());
    }
    let v: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return Err(api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_reason",
                "Jackline gateway: send JSON like {\"reason\": \"...\"}.",
                Value::Null,
            ))
        }
    };
    let reason = match v.get("reason") {
        None | Some(Value::Null) => default.to_string(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(_) => {
            return Err(api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_reason",
                "Jackline gateway: reason must be a string.",
                Value::Null,
            ))
        }
    };
    if reason.is_empty() || reason.len() > 512 {
        return Err(api_error(
            Endpoint::Other,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_reason",
            "Jackline gateway: reason must be 1 to 512 characters.",
            Value::Null,
        ));
    }
    Ok(reason)
}

/// `POST /jackline/v1/admin/keys/issue`: mint a short-lived scoped gateway key.
/// The secret is returned once; the journal stores only its hash.
async fn admin_issue_key(State(app): State<Arc<App>>, req: Request) -> Response {
    let endpoint = Endpoint::Other;
    let headers = req.headers().clone();
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    if app.config.auth.disabled {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "auth_disabled",
            "Jackline gateway: auth is disabled; issued keys are not needed.",
            Value::Null,
        );
    }
    let body = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_key_request",
                "Jackline gateway: key request body is too large.",
                Value::Null,
            )
        }
    };
    let v: Value = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice(&body) {
            Ok(Value::Object(map)) => Value::Object(map),
            _ => return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_key_request",
                "Jackline gateway: send a JSON object with optional scope, run and ttl_seconds.",
                Value::Null,
            ),
        }
    };
    let scope = match v.get("scope") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(Value::String(text)) => match Scope::parse(text.trim()) {
            Ok(parsed) => Some(parsed),
            Err(e) => {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_scope",
                    &format!("Jackline gateway: bad scope: {e}"),
                    Value::Null,
                )
            }
        },
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_scope",
                "Jackline gateway: scope must be a string.",
                Value::Null,
            )
        }
    };
    let run = match v.get("run") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.trim().is_empty() => None,
        Some(Value::String(text)) => {
            let text = text.trim().to_string();
            if text.len() > 256 || text.chars().any(char::is_control) {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_run",
                    "Jackline gateway: run must be at most 256 printable characters.",
                    Value::Null,
                );
            }
            Some(text)
        }
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_run",
                "Jackline gateway: run must be a string.",
                Value::Null,
            )
        }
    };
    const MAX_TTL_SECONDS: u64 = 7 * 24 * 3600;
    let ttl = match v.get("ttl_seconds") {
        None | Some(Value::Null) => 3600,
        Some(n) => match n.as_u64() {
            Some(t) if (1..=MAX_TTL_SECONDS).contains(&t) => t,
            _ => {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_ttl",
                    &format!(
                        "Jackline gateway: ttl_seconds must be between 1 and {MAX_TTL_SECONDS}."
                    ),
                    Value::Null,
                )
            }
        },
    };
    let mut random = [0u8; 32];
    if let Err(e) = getrandom::getrandom(&mut random) {
        return api_error(
            endpoint,
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "random_unavailable",
            &format!("Jackline gateway: can't generate a key: {e}"),
            Value::Null,
        );
    }
    let key = format!("gw-{}", hex::encode(random));
    let hash = blake3::hash(key.as_bytes());
    let key_id = key_id_for(&hash);
    let now = now_ms();
    let expires = now.saturating_add(ttl.saturating_mul(1000));
    let scope_text = scope.as_ref().map(Scope::as_string);
    if let Err(e) = app.journal.issue_key(
        &key_id,
        hash.to_hex().as_ref(),
        scope_text.as_deref(),
        run.as_deref(),
        now,
        expires,
    ) {
        return api_error(
            endpoint,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: can't persist the issued key: {e}"),
            Value::Null,
        );
    }
    app.issued_keys.lock().expect("issued keys lock").insert(
        hash,
        KeyScope {
            key_id: key_id.clone(),
            scope,
            run: run.clone(),
            expires_ms: Some(expires),
        },
    );
    app.metrics.count("admin_issue_key");
    app.record_admin_audit(
        &identity,
        "key.issue",
        Some(&key_id),
        Some(&format!(
            "scope={} run={} expires_at_ms={expires}",
            scope_text.as_deref().unwrap_or("*"),
            run.as_deref().unwrap_or("*")
        )),
        now,
    );
    crate::json_response(json!({
        "key": key,
        "key_id": key_id,
        "scope": scope_text,
        "run": run,
        "created_at_ms": now,
        "expires_at_ms": expires,
    }))
    .into_response()
}

/// `POST /jackline/v1/admin/keys/{id}/revoke`: immediately revoke an issued key.
async fn admin_revoke_key(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let endpoint = Endpoint::Other;
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    let now = now_ms();
    match app.journal.revoke_key(&id, now) {
        Ok(true) => {
            let mut issued = app.issued_keys.lock().expect("issued keys lock");
            issued.retain(|_, v| v.key_id != id);
            drop(issued);
            app.metrics.count("admin_revoke_key");
            app.record_admin_audit(&identity, "key.revoke", Some(&id), None, now);
            crate::json_response(json!({"key_id": id, "revoked": true})).into_response()
        }
        Ok(false) => api_error(
            endpoint,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "unknown_key",
            &format!("Jackline gateway: no active issued key has id {id}."),
            Value::Null,
        ),
        Err(e) => api_error(
            endpoint,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: can't revoke the key: {e}"),
            Value::Null,
        ),
    }
}

async fn admin_status(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    crate::json_response(app.status_json()).into_response()
}

fn audit_limit(query: &std::collections::HashMap<String, String>) -> usize {
    query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 500)
}

async fn admin_audit(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    match app.journal.admin_audit(audit_limit(&query)) {
        Ok(entries) => crate::json_response(json!({"entries": entries})).into_response(),
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

async fn admin_policy(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    match app.journal.policy_history(audit_limit(&query)) {
        Ok(history) => crate::json_response(json!({
            "version": app.config.policy_version,
            "history": history,
        }))
        .into_response(),
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

async fn admin_hold_status(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    match app.journal.legal_hold() {
        Ok(hold) => crate::json_response(json!({"legal_hold": hold})).into_response(),
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

async fn admin_hold_set(State(app): State<Arc<App>>, req: Request) -> Response {
    let headers = req.headers().clone();
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    let reason = match admin_reason(req, "").await {
        Ok(r) if !r.is_empty() => r,
        Ok(_) => {
            return api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_reason",
                "Jackline gateway: send a non-empty legal hold reason.",
                Value::Null,
            )
        }
        Err(resp) => return resp,
    };
    let now = now_ms();
    match app.journal.set_legal_hold(&reason, &identity.actor, now) {
        Ok(hold) => {
            app.record_admin_audit(&identity, "hold.set", Some("journal"), Some(&reason), now);
            crate::json_response(json!({"legal_hold": hold})).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

async fn admin_hold_clear(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    let now = now_ms();
    match app.journal.clear_legal_hold() {
        Ok(cleared) => {
            app.record_admin_audit(&identity, "hold.clear", Some("journal"), None, now);
            crate::json_response(json!({"cleared": cleared, "legal_hold": null})).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

async fn admin_freeze(State(app): State<Arc<App>>, req: Request) -> Response {
    let headers = req.headers().clone();
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    let reason = match admin_reason(req, "emergency kill switch").await {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let now = now_ms();
    match app.freeze_gateway(&reason, now) {
        Ok(_) => {
            app.metrics.count("admin_freeze");
            app.record_admin_audit(
                &identity,
                "gateway.freeze",
                Some("gateway"),
                Some(&reason),
                now,
            );
            let outcomes = app.trip_freeze_brakes(now).await;
            let mut status = app.status_json();
            status["brake_results"] = json!(outcomes);
            crate::json_response(status).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: the gateway is frozen, but persisting it failed: {e}"),
            Value::Null,
        ),
    }
}

async fn admin_unfreeze(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    match app.unfreeze_gateway() {
        Ok(_) => {
            app.metrics.count("admin_unfreeze");
            app.record_admin_audit(
                &identity,
                "gateway.unfreeze",
                Some("gateway"),
                None,
                now_ms(),
            );
            let outcomes = app.restore_freeze_brakes().await;
            let mut status = app.status_json();
            status["brake_results"] = json!(outcomes);
            crate::json_response(status).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

async fn admin_suspend(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let headers = req.headers().clone();
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    if !app.known_keys.iter().any(|k| k.key_id == id) && !app.issued_key_known(&id) {
        return api_error(
            Endpoint::Other,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "unknown_key",
            &format!("Jackline gateway: no gateway key has id {id}."),
            Value::Null,
        );
    }
    let reason = match admin_reason(req, "suspended by admin").await {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let now = now_ms();
    match app.suspend_key(&id, &reason, now) {
        Ok(_) => {
            app.metrics.count("admin_suspend");
            app.record_admin_audit(&identity, "key.suspend", Some(&id), Some(&reason), now);
            let outcomes = app.trip_key_brakes(&id, now).await;
            let mut status = app.status_json();
            status["brake_results"] = json!(outcomes);
            crate::json_response(status).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

async fn admin_resume(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    match app.resume_key(&id) {
        Ok(_) => {
            app.metrics.count("admin_resume");
            app.record_admin_audit(&identity, "key.resume", Some(&id), None, now_ms());
            let outcomes = app.restore_key_brakes(&id).await;
            let mut status = app.status_json();
            status["brake_results"] = json!(outcomes);
            crate::json_response(status).into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

fn approval_view(app: &App, row: ApprovalRow, required: u32) -> Value {
    let votes = app.journal.approval_votes(&row.id).unwrap_or_default();
    let approved = votes.iter().filter(|v| v.decision == "approved").count() as u32;
    let pending = row.status == "pending";
    let mut value = serde_json::to_value(&row).unwrap_or(Value::Null);
    if let Some(obj) = value.as_object_mut() {
        obj.insert("votes".into(), serde_json::json!(votes));
        obj.insert("required_approvals".into(), json!(required));
        if pending {
            obj.insert(
                "remaining_approvals".into(),
                json!(required.saturating_sub(approved)),
            );
        }
    }
    value
}

async fn admin_approvals(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    let limit = query
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 500);
    let status_filter = query.get("status").map(String::as_str).unwrap_or("all");
    if !matches!(status_filter, "all" | "pending" | "recent") {
        return api_error(
            Endpoint::Other,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_status",
            "Jackline gateway: status must be pending, recent or all.",
            Value::Null,
        );
    }
    let required = app.config.approvals.required_approvals;
    let now = now_ms();
    let _ = app.journal.expire_pending_approvals(now);
    match app.journal.list_approvals(now, 500) {
        Ok((pending, recent)) => {
            let matches = |row: &ApprovalRow| -> bool {
                if let Some(tool) = query.get("tool") {
                    if &row.tool != tool {
                        return false;
                    }
                }
                if let Some(scope) = query.get("scope") {
                    if &row.scope != scope {
                        return false;
                    }
                }
                if let Some(run) = query.get("run") {
                    if &row.run_id != run {
                        return false;
                    }
                }
                true
            };
            let view = |rows: Vec<ApprovalRow>| -> Vec<Value> {
                rows.into_iter()
                    .filter(matches)
                    .take(limit)
                    .map(|row| approval_view(&app, row, required))
                    .collect()
            };
            let pending = if status_filter == "recent" {
                Vec::new()
            } else {
                view(pending)
            };
            let recent = if status_filter == "pending" {
                Vec::new()
            } else {
                view(recent)
            };
            crate::json_response(json!({
                "pending": pending,
                "recent": recent,
                "required_approvals": required,
                "status": status_filter,
            }))
            .into_response()
        }
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

async fn admin_approval_detail(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = app.admin_authorized(&headers, AdminCapability::View).await {
        return resp;
    }
    match app.journal.approval_by_request_id(&id) {
        Ok(Some(row)) => {
            let required = app.config.approvals.required_approvals;
            let approval = approval_view(&app, row, required);
            let votes = app.journal.approval_votes(&id).unwrap_or_default();
            let escalations = app.journal.approval_escalations(&id).unwrap_or_default();
            let audit: Vec<_> = app
                .journal
                .admin_audit(1000)
                .unwrap_or_default()
                .into_iter()
                .filter(|e| e.target.as_deref() == Some(id.as_str()))
                .collect();
            crate::json_response(json!({
                "approval": approval,
                "votes": votes,
                "escalations": escalations,
                "audit": audit,
                "required_approvals": required,
            }))
            .into_response()
        }
        Ok(None) => api_error(
            Endpoint::Other,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "approval_not_found",
            &format!("Jackline gateway: no approval has id {id}."),
            Value::Null,
        ),
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

/// Optional JSON body for an approval decision: `{"by": "...", "reason": "..."}`.
async fn admin_decision_body(
    req: Request,
    default_reason: &str,
    identity: &AdminIdentity,
) -> Result<(String, String), Response> {
    let body = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return Err(api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_decision",
                "Jackline gateway: the decision body is too large.",
                Value::Null,
            ))
        }
    };
    let v: Value =
        if body.is_empty() {
            Value::Null
        } else {
            match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(_) => return Err(api_error(
                    Endpoint::Other,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_decision",
                    "Jackline gateway: send JSON like {\"by\": \"alice\", \"reason\": \"...\"}.",
                    Value::Null,
                )),
            }
        };
    let provided_by = v
        .get("by")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let by = if identity.fixed_actor {
        if provided_by.is_some_and(|by| by != identity.actor) {
            return Err(api_error(
                Endpoint::Other,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_decision",
                "Jackline gateway: by must match the authenticated admin identity.",
                Value::Null,
            ));
        }
        identity.actor.clone()
    } else {
        provided_by.unwrap_or("admin").to_string()
    };
    let reason = v
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_reason)
        .to_string();
    if by.len() > 256 || reason.len() > 512 {
        return Err(api_error(
            Endpoint::Other,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_decision",
            "Jackline gateway: by must be at most 256 characters and reason at most 512.",
            Value::Null,
        ));
    }
    Ok((by, reason))
}

async fn admin_approval_decision(
    app: Arc<App>,
    id: String,
    status: &str,
    req: Request,
) -> Response {
    let headers = req.headers().clone();
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Approve)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    let default_reason = if status == "approved" {
        "approved by admin"
    } else {
        "denied by admin"
    };
    let (by, reason) = match admin_decision_body(req, default_reason, &identity).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let now = now_ms();
    let _ = app.journal.expire_pending_approvals(now);
    let required = app.config.approvals.required_approvals;
    let outcome = app.journal.decide_approval_quorum(
        &id,
        status,
        &identity.actor,
        &by,
        Some(&reason),
        now,
        required,
    );
    finish_approval_decision(&app, &id, status, &identity, &by, &reason, now, outcome)
}

#[allow(clippy::too_many_arguments)]
fn finish_approval_decision(
    app: &Arc<App>,
    id: &str,
    status: &str,
    identity: &AdminIdentity,
    by: &str,
    reason: &str,
    now: u64,
    outcome: anyhow::Result<ApprovalDecision>,
) -> Response {
    match outcome {
        Ok(ApprovalDecision::Decided(row)) => {
            app.metrics.count(if status == "approved" {
                "admin_approve"
            } else {
                "admin_deny"
            });
            app.record_admin_audit(
                identity,
                if status == "approved" {
                    "approval.approve"
                } else {
                    "approval.deny"
                },
                Some(id),
                Some(&format!("by={by} reason={reason}")),
                now,
            );
            let votes = app.journal.approval_votes(id).unwrap_or_default();
            let mut value = serde_json::to_value(&row).unwrap_or(Value::Null);
            if let Some(obj) = value.as_object_mut() {
                obj.insert("votes".into(), serde_json::json!(votes));
            }
            crate::json_response(value).into_response()
        }
        Ok(ApprovalDecision::Pending {
            row,
            votes,
            remaining,
        }) => {
            app.metrics.count("admin_approval_vote");
            app.record_admin_audit(
                identity,
                "approval.vote",
                Some(id),
                Some(&format!(
                    "by={by} reason={reason} remaining_approvals={remaining}"
                )),
                now,
            );
            let mut value = serde_json::to_value(&row).unwrap_or(Value::Null);
            if let Some(obj) = value.as_object_mut() {
                obj.insert("votes".into(), serde_json::json!(votes));
                obj.insert("remaining_approvals".into(), serde_json::json!(remaining));
            }
            crate::json_response(value).into_response()
        }
        Ok(ApprovalDecision::NotFound) => api_error(
            Endpoint::Other,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "approval_not_pending",
            &format!(
                "Jackline gateway: no pending approval has id {id} (it may be decided or expired)."
            ),
            Value::Null,
        ),
        Err(e) => api_error(
            Endpoint::Other,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

fn slack_form_payload(body: &str) -> Option<String> {
    let raw = body
        .split('&')
        .find_map(|pair| pair.strip_prefix("payload="))?;
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = raw.get(i + 1..i + 3)?;
                let byte = u8::from_str_radix(hex, 16).ok()?;
                out.push(byte);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// `POST /jackline/v1/approvals/slack`: Slack interactive button actions.
/// The request is authenticated by Slack's request signature, and the Slack
/// member must be mapped in `[approvals.slack] users`.
async fn slack_approval_action(State(app): State<Arc<App>>, req: Request) -> Response {
    let endpoint = Endpoint::Other;
    let Some(runtime) = app.slack_approvals.clone() else {
        return api_error(
            endpoint,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "slack_approvals_disabled",
            "Jackline gateway: Slack approval actions are not configured.",
            Value::Null,
        );
    };
    let headers = req.headers().clone();
    let bytes = match axum::body::to_bytes(req.into_body(), 256 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "slack_payload_too_large",
                "Jackline gateway: Slack payload is too large.",
                Value::Null,
            )
        }
    };
    let body = match String::from_utf8(bytes.to_vec()) {
        Ok(s) => s,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "slack_payload_invalid",
                "Jackline gateway: Slack payload isn't valid UTF-8.",
                Value::Null,
            )
        }
    };
    let timestamp = header(&headers, "x-slack-request-timestamp").unwrap_or("");
    let Ok(ts) = timestamp.parse::<u64>() else {
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "slack_signature_invalid",
            "Jackline gateway: missing or invalid Slack request timestamp.",
            Value::Null,
        );
    };
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if ts.abs_diff(now_secs) > runtime.max_skew_seconds {
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "slack_signature_invalid",
            "Jackline gateway: Slack request timestamp is outside the allowed skew.",
            Value::Null,
        );
    }
    let Some(signature) = header(&headers, "x-slack-signature")
        .and_then(|s| s.strip_prefix("v0="))
        .and_then(|s| hex::decode(s).ok())
    else {
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "slack_signature_invalid",
            "Jackline gateway: missing or invalid Slack request signature.",
            Value::Null,
        );
    };
    {
        use hmac::{Hmac, Mac};
        use sha2::Sha256;
        let mut mac = Hmac::<Sha256>::new_from_slice(&runtime.secret)
            .expect("HMAC accepts any signing secret length");
        mac.update(format!("v0:{timestamp}:{body}").as_bytes());
        if mac.verify_slice(&signature).is_err() {
            return api_error(
                endpoint,
                StatusCode::UNAUTHORIZED,
                "invalid_request_error",
                "slack_signature_invalid",
                "Jackline gateway: Slack request signature doesn't match.",
                Value::Null,
            );
        }
    }
    let Some(decoded) = slack_form_payload(&body) else {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "slack_payload_invalid",
            "Jackline gateway: Slack request has no payload field.",
            Value::Null,
        );
    };
    let payload: Value = match serde_json::from_str(&decoded) {
        Ok(v) => v,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "slack_payload_invalid",
                "Jackline gateway: Slack payload isn't valid JSON.",
                Value::Null,
            )
        }
    };
    if payload.get("type").and_then(Value::as_str) != Some("block_actions") {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "slack_payload_invalid",
            "Jackline gateway: expected a Slack block_actions payload.",
            Value::Null,
        );
    }
    let slack_user = payload
        .pointer("/user/id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some(actor) = runtime.users.get(slack_user) else {
        return api_error(
            endpoint,
            StatusCode::FORBIDDEN,
            "permission_error",
            "slack_user_forbidden",
            "Jackline gateway: this Slack member isn't mapped to an approver.",
            Value::Null,
        );
    };
    let mut action_pair: Option<(&str, &str)> = None;
    for action in payload
        .get("actions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let action_id = action
            .get("action_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let value = action.get("value").and_then(Value::as_str).unwrap_or("");
        if !value.is_empty() && matches!(action_id, "jackline_approve" | "jackline_deny") {
            action_pair = Some((action_id, value));
            break;
        }
    }
    let Some((action_id, approval_id)) = action_pair else {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "slack_action_invalid",
            "Jackline gateway: expected a Jackline approve or deny button action.",
            Value::Null,
        );
    };
    let (status, reason) = if action_id == "jackline_approve" {
        ("approved", "approved via Slack")
    } else {
        ("denied", "denied via Slack")
    };
    let identity = AdminIdentity {
        actor: actor.clone(),
        role: AdminRole::Approver,
        fixed_actor: true,
    };
    let now = now_ms();
    let _ = app.journal.expire_pending_approvals(now);
    let required = app.config.approvals.required_approvals;
    let outcome = app.journal.decide_approval_quorum(
        approval_id,
        status,
        &identity.actor,
        &identity.actor,
        Some(reason),
        now,
        required,
    );
    finish_approval_decision(
        &app,
        approval_id,
        status,
        &identity,
        &identity.actor,
        reason,
        now,
        outcome,
    )
}

async fn admin_approve(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    admin_approval_decision(app, id, "approved", req).await
}

async fn admin_deny(State(app): State<Arc<App>>, Path(id): Path<String>, req: Request) -> Response {
    admin_approval_decision(app, id, "denied", req).await
}

/// `POST /jackline/v1/extract` (W6): a tool-less quarantined model extracts
/// typed fields from untrusted text. Constrained schema fields are labelled
/// `untrusted_typed`; free text stays `untrusted`.
async fn extract(State(app): State<Arc<App>>, req: Request) -> Response {
    let endpoint = Endpoint::Other;
    let (parts, body) = req.into_parts();
    let Some(key) = app.key_scope(&parts.headers) else {
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "invalid_api_key",
            "Jackline gateway: missing or unknown gateway key.",
            Value::Null,
        );
    };
    let asked = match header(&parts.headers, "x-jackline-scope").map(Scope::parse) {
        None => None,
        Some(Ok(s)) => Some(s),
        Some(Err(e)) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_scope",
                &format!("Jackline gateway: bad X-Jackline-Scope: {e}"),
                Value::Null,
            )
        }
    };
    let scope = match key.resolve(asked) {
        Ok(s) => s,
        Err(msg) => {
            return api_error(
                endpoint,
                StatusCode::FORBIDDEN,
                "permission_error",
                "scope_outside_key",
                &format!("Jackline gateway: {msg}"),
                Value::Null,
            )
        }
    };
    let run_id = match header(&parts.headers, "x-jackline-run") {
        Some(r) if r.len() <= 256 && !r.chars().any(char::is_control) => r.to_string(),
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_run",
                "Jackline gateway: X-Jackline-Run must be at most 256 characters.",
                Value::Null,
            )
        }
        None => key.run.clone().unwrap_or_else(|| app.new_run_id()),
    };
    // A request may only narrow the mode: enforce to shadow, never the reverse.
    let mode = match (app.config.mode, header(&parts.headers, "x-jackline-mode")) {
        (Mode::Enforce, Some("shadow")) => Mode::Shadow,
        (m, _) => m,
    };
    let agent = match header(&parts.headers, "x-jackline-agent") {
        Some(a) if a.len() <= 256 && !a.chars().any(char::is_control) => Some(a.to_string()),
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_agent",
                "Jackline gateway: X-Jackline-Agent must be at most 256 characters.",
                Value::Null,
            )
        }
        None => None,
    };
    let parent_run = match header(&parts.headers, "x-jackline-parent-run") {
        Some(p) if p.len() <= 256 && !p.chars().any(char::is_control) => Some(p.to_string()),
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_parent_run",
                "Jackline gateway: X-Jackline-Parent-Run must be at most 256 characters.",
                Value::Null,
            )
        }
        None => None,
    };
    let Some(extract_cfg) = app.config.extract.clone() else {
        return api_error(
            endpoint,
            StatusCode::NOT_FOUND,
            "not_found_error",
            "extraction_disabled",
            "Jackline gateway: no [extract] model is configured.",
            Value::Null,
        );
    };
    let raw_body = match axum::body::to_bytes(body, app.config.max_request_bytes).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::PAYLOAD_TOO_LARGE,
                "invalid_request_error",
                "request_too_large",
                "Jackline gateway: the extraction request is larger than max_request_bytes.",
                Value::Null,
            )
        }
    };
    let request_json: Value = match serde_json::from_slice(&raw_body) {
        Ok(v) => v,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_extraction",
                "Jackline gateway: send JSON like {\"text\": \"...\", \"schema\": {...}}.",
                Value::Null,
            )
        }
    };
    let Some(text) = request_json.get("text").and_then(Value::as_str) else {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_extraction",
            "Jackline gateway: `text` must be a string.",
            Value::Null,
        );
    };
    let Some(schema_value) = request_json.get("schema") else {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_extraction",
            "Jackline gateway: `schema` must be a JSON schema object.",
            Value::Null,
        );
    };
    let schema = match crate::extract::ExtractionSchema::new(schema_value) {
        Ok(s) => s,
        Err(e) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_schema",
                &format!("Jackline gateway: {e}"),
                Value::Null,
            )
        }
    };
    // The same kill switch, key suspension and tripwires as proxied calls.
    let key_id = key.key_id.clone();
    if let Some(frozen) = app.controls.frozen() {
        app.metrics.count("refused_gateway_frozen");
        return api_error(
            endpoint,
            StatusCode::FORBIDDEN,
            "jackline_gateway_frozen",
            "gateway_frozen",
            &format!(
                "Jackline gateway: the gateway is frozen ({}), so the extraction wasn't sent.",
                frozen.reason
            ),
            json!({"run_id": run_id, "key_id": key_id, "reason": frozen.reason, "frozen_at_ms": frozen.at_ms}),
        );
    }
    if let Some(suspended) = app.controls.suspension(&key_id) {
        app.metrics.count("refused_key_suspended");
        return api_error(
            endpoint,
            StatusCode::FORBIDDEN,
            "jackline_key_suspended",
            "key_suspended",
            &format!(
                "Jackline gateway: this gateway key is suspended ({}), so the extraction wasn't sent.",
                suspended.reason
            ),
            json!({"run_id": run_id, "key_id": key_id, "reason": suspended.reason, "suspended_at_ms": suspended.at_ms}),
        );
    }
    if !app.config.tripwires.model_allowed(Some(&extract_cfg.model)) {
        let model_name = extract_cfg.model.clone();
        let reason = format!("unapproved model: {model_name}");
        if mode == Mode::Enforce {
            let _ = app.suspend_key(&key_id, &reason, now_ms());
            app.spawn_key_brakes(&key_id, now_ms());
            app.metrics.count("tripwire_unapproved_model");
            return api_error(
                endpoint,
                StatusCode::FORBIDDEN,
                "jackline_model_not_allowed",
                "model_not_allowed",
                &format!("Jackline gateway: {model_name} is not an approved model for this key; the key is suspended."),
                json!({"run_id": run_id, "key_id": key_id, "model": model_name, "reason": reason}),
            );
        }
        app.metrics.count("would_refuse_unapproved_model");
    }
    if app.config.tripwires.burn_rate_micros_per_minute.is_some() {
        let now = now_ms();
        let window_ms = app.config.tripwires.window_ms();
        let total = app.controls.burn_total(&key_id, now, window_ms);
        if app.config.tripwires.burn_exceeded(total) {
            let rate = app
                .config
                .tripwires
                .burn_rate_micros_per_minute
                .unwrap_or_default();
            let reason = burn_reason(total, rate, app.config.tripwires.window_seconds);
            if mode == Mode::Enforce {
                let _ = app.suspend_key(&key_id, &reason, now);
                app.spawn_key_brakes(&key_id, now);
                app.metrics.count("tripwire_burn_rate");
                return api_error(
                    endpoint,
                    StatusCode::TOO_MANY_REQUESTS,
                    "jackline_burn_rate_exceeded",
                    "burn_rate_exceeded",
                    &format!("Jackline gateway: {reason}; the key is suspended."),
                    json!({
                        "run_id": run_id, "key_id": key_id, "spend_micros": total,
                        "limit_micros_per_minute": rate, "window_seconds": app.config.tripwires.window_seconds,
                    }),
                );
            }
            app.metrics.count("would_refuse_burn_rate");
        }
    }
    let cap = extract_cfg
        .max_output_tokens
        .unwrap_or(app.config.default_max_output_tokens);
    let provider_body =
        crate::extract::provider_request(&extract_cfg.model, cap, text, schema.schema());
    let started_ms = now_ms();
    let started = Instant::now();
    let upstream_bytes = Bytes::from(provider_body.to_string());
    let input_bound = estimate::input_token_bound(&provider_body);
    let Some(price_key) = app.config.prices.key_for(&extract_cfg.model) else {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "unknown_price",
            &format!(
                "Jackline gateway: no price for extraction model {:?}; add it under [prices].",
                extract_cfg.model
            ),
            json!({"run_id": run_id}),
        );
    };
    let Some(amount) = app
        .config
        .prices
        .book
        .bound(&price_key, input_bound, cap, false)
    else {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "unknown_price",
            &format!(
                "Jackline gateway: no price for extraction model {:?}; add it under [prices].",
                extract_cfg.model
            ),
            json!({"run_id": run_id}),
        );
    };
    // `seconds` limits use the run's first call, like proxied calls.
    let late = if !app.budgets.rules().time_limits(&scope).is_empty() {
        match app.budgets.run_started(&run_id, started_ms).await {
            Ok(start) => app.budgets.deadline(&scope, start, started_ms),
            Err(e) => {
                app.metrics.count("budget_store_error");
                tracing::error!(error = %e, "budget store unavailable");
                if app.config.budget_store.on_error == OnJournalError::Closed {
                    return api_error(
                        endpoint,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "jackline_budget_store_unavailable",
                        "budget_store_unavailable",
                        "Jackline gateway: the budget store can't be reached, so the extraction wasn't sent.",
                        Value::Null,
                    );
                }
                None
            }
        }
    } else {
        None
    };
    let (mut reservation, exceeded) = match app
        .reserve(endpoint, &scope, amount, started_ms, false)
        .await
    {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if exceeded.is_some() && mode == Mode::Shadow {
        let wanted = amount.max(reservation.amount_micros);
        (reservation, _) = match app
            .reserve(endpoint, &scope, wanted, started_ms, true)
            .await
        {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    }
    if let Some(e) = exceeded.as_ref().or(late.as_ref()) {
        if mode == Mode::Enforce {
            app.budgets.settle(&reservation, 0);
            app.metrics.count("refused_budget");
            app.metrics.add_refused_spend(amount, false);
            return budget_refusal(endpoint, e, &run_id);
        }
        app.metrics.count("would_refuse_budget");
    }
    let mut detail = serde_json::Map::new();
    if let Some(agent) = &agent {
        detail.insert("agent".into(), json!(agent));
    }
    if let Some(parent) = &parent_run {
        detail.insert("parent_run".into(), json!(parent));
    }
    detail.insert(
        "extract".into(),
        json!({
            "typed_fields": schema.typed_fields(),
            "untyped_fields": schema.untyped_fields(),
        }),
    );
    let start = Start {
        run_id: run_id.clone(),
        started_ms,
        scope: scope.as_string(),
        endpoint: "extract".into(),
        key_id: Some(key_id.clone()),
        model: Some(extract_cfg.model.clone()),
        price_key: Some(price_key.clone()),
        stream: false,
        mode: mode.as_str().into(),
        verdict: "ok".into(),
        detail: Some(Value::Object(detail).to_string()),
        reserved_micros: reservation.amount_micros,
        input_bound,
        output_cap: cap,
        request_hash: blake3::hash(&upstream_bytes).to_hex().to_string(),
        overhead_us: started.elapsed().as_micros() as u64,
        payload_mode: "none".into(),
    };
    let row_id = match app.journal.start(&start) {
        Ok(id) => Some(id),
        Err(e) => {
            app.metrics.count("journal_error");
            tracing::error!(error = %e, "journal write failed");
            if app.config.on_journal_error == OnJournalError::Closed {
                app.budgets.settle(&reservation, 0);
                return api_error(
                    endpoint,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "jackline_journal_unavailable",
                    "journal_unavailable",
                    "Jackline gateway: the journal can't be written, so the extraction was not sent.",
                    json!({"run_id": run_id}),
                );
            }
            None
        }
    };
    let finish_row = |status: u16,
                      cost: Option<u64>,
                      estimated: bool,
                      usage: Option<jackline_core::pricing::Usage>,
                      note: String| {
        if let Some(id) = row_id {
            let f = Finish {
                finished_ms: now_ms(),
                status,
                cost_micros: cost,
                estimated,
                input_tokens: usage.map(|u| u.input_tokens + u.cache_read_tokens),
                cached_tokens: usage.map(|u| u.cache_read_tokens),
                output_tokens: usage.map(|u| u.output_tokens),
                note: Some(note),
                ..Finish::default()
            };
            if let Err(e) = app.journal.finish(id, &f) {
                app.metrics.count("journal_error");
                tracing::error!(error = %e, "journal write failed");
            }
        }
    };
    let url = format!(
        "{}/responses",
        app.config.upstream.base_url.trim_end_matches('/')
    );
    let client = if mode == Mode::Shadow {
        &app.shadow_client
    } else {
        &app.client
    };
    let response = match client
        .post(&url)
        .bearer_auth(&app.upstream_key)
        .header("content-type", "application/json")
        .body(upstream_bytes)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            app.budgets.settle(&reservation, 0);
            app.metrics.count("extract_upstream_error");
            finish_row(502, Some(0), false, None, format!("upstream error: {e}"));
            return api_error(
                endpoint,
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                "extraction_failed",
                &format!("Jackline gateway: the extraction model couldn't be reached: {e}"),
                json!({"run_id": run_id}),
            );
        }
    };
    let status = response.status();
    if !status.is_success() {
        app.budgets.settle(&reservation, 0);
        app.metrics.count("extract_upstream_error");
        finish_row(
            status.as_u16(),
            Some(0),
            false,
            None,
            format!("upstream error status {}", status.as_u16()),
        );
        return api_error(
            endpoint,
            StatusCode::BAD_GATEWAY,
            "upstream_error",
            "extraction_failed",
            &format!(
                "Jackline gateway: the extraction model returned HTTP {}.",
                status.as_u16()
            ),
            json!({"run_id": run_id}),
        );
    }
    let raw = match response.bytes().await {
        Ok(b) => b,
        Err(e) => {
            app.budgets.settle(&reservation, 0);
            app.metrics.count("extract_upstream_error");
            finish_row(
                502,
                Some(0),
                false,
                None,
                format!("reading upstream body failed: {e}"),
            );
            return api_error(
                endpoint,
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                "extraction_failed",
                &format!("Jackline gateway: the extraction response broke: {e}"),
                json!({"run_id": run_id}),
            );
        }
    };
    let body_json: Value = match serde_json::from_slice(&raw) {
        Ok(v) => v,
        Err(_) => {
            let cost = reservation.amount_micros;
            app.budgets.settle(&reservation, cost);
            app.metrics.add_cost(cost, true);
            finish_row(
                502,
                Some(cost),
                true,
                None,
                "the extraction model returned a non-JSON response".into(),
            );
            return api_error(
                endpoint,
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                "extraction_failed",
                "Jackline gateway: the extraction model returned a non-JSON response.",
                json!({"run_id": run_id}),
            );
        }
    };
    let usage = body_json
        .get("usage")
        .and_then(|u| estimate::usage_from(Endpoint::Responses, u));
    let cost = usage.and_then(|u| app.config.prices.book.actual(&price_key, &u));
    let settled = cost.unwrap_or(reservation.amount_micros);
    let estimated = cost.is_none();
    app.budgets.settle(&reservation, settled);
    app.metrics.add_cost(settled, estimated);
    app.note_key_spend(&key_id, now_ms(), settled, mode == Mode::Enforce);

    let extracted = (|| -> Result<Value, String> {
        let text = crate::extract::response_text(&body_json)
            .ok_or_else(|| "the extraction model returned no text".to_string())?;
        let value = crate::extract::parse_json_reply(&text)
            .ok_or_else(|| "the extraction model returned invalid JSON".to_string())?;
        schema.validate(&value)
    })();
    match extracted {
        Ok(fields) => {
            app.metrics.count("extract");
            // The result is now part of this run's context: remember its labels
            // with the run so later policy checks see them even if the client
            // doesn't echo X-Jackline-Labels.
            let labels: BTreeSet<&str> = schema
                .field_integrities()
                .iter()
                .map(|(_, integrity)| jackline_core::extract_integrity_name(*integrity))
                .collect();
            let sources: Vec<(String, String)> = labels
                .into_iter()
                .map(|l| ("extract".to_string(), l.to_string()))
                .collect();
            if let BudgetStore::Redis(r) = &app.budgets {
                let members: Vec<String> =
                    sources.iter().map(|(s, l)| format!("{s}\t{l}")).collect();
                if let Err(e) = r.add_to_run(&run_id, "labels", &members).await {
                    tracing::error!(error = %e, "recording extraction labels in Redis failed");
                }
            }
            if let Err(e) = app.journal.record_labels(&run_id, &sources) {
                app.metrics.count("journal_error");
                tracing::error!(error = %e, "recording extraction labels failed");
            }
            finish_row(
                200,
                Some(settled),
                estimated,
                usage,
                "quarantined extraction".into(),
            );
            crate::json_response(json!({
                "run_id": run_id,
                "fields": fields,
                "labels": schema.labels_json(),
                "label": schema.overall_label(),
            }))
            .into_response()
        }
        Err(reason) => {
            app.metrics.count("extract_invalid");
            finish_row(
                422,
                Some(settled),
                estimated,
                usage,
                format!("extraction invalid: {reason}"),
            );
            api_error(
                endpoint,
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_request_error",
                "extraction_invalid",
                &format!("Jackline gateway: {reason}"),
                json!({"run_id": run_id}),
            )
        }
    }
}

/// `POST /jackline/v1/endorse` with `{"run_id": "...", "call_ids": [...]}`:
/// those tool results no longer taint the run's context.
async fn endorse(State(app): State<Arc<App>>, req: Request) -> Response {
    let endpoint = Endpoint::Other;
    let Some(key) = app.key_scope(req.headers()) else {
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "invalid_api_key",
            "Jackline gateway: missing or unknown gateway key.",
            Value::Null,
        );
    };
    let body = axum::body::to_bytes(req.into_body(), 1024 * 1024)
        .await
        .unwrap_or_default();
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let run = v.get("run_id").and_then(Value::as_str);
    let ids: Option<Vec<String>> = v.get("call_ids").and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    });
    let (Some(run), Some(ids)) = (run, ids) else {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_endorsement",
            "Jackline gateway: send {\"run_id\": \"...\", \"call_ids\": [\"...\"]}.",
            Value::Null,
        );
    };
    if key.run.as_deref().is_some_and(|bound| bound != run) {
        return api_error(
            endpoint,
            StatusCode::FORBIDDEN,
            "permission_error",
            "endorsement_scope",
            "Jackline gateway: this key is bound to another run.",
            Value::Null,
        );
    }
    match app.journal.run_scope(run) {
        Ok(Some(run_scope)) => {
            if let Some(base) = &key.scope {
                let inside = Scope::parse(&run_scope).is_ok_and(|s| base.is_prefix_of(&s));
                if !inside {
                    return api_error(
                        endpoint,
                        StatusCode::FORBIDDEN,
                        "permission_error",
                        "endorsement_scope",
                        "Jackline gateway: this key can only endorse runs inside its own scope.",
                        Value::Null,
                    );
                }
            }
        }
        Ok(None) => {
            return api_error(
                endpoint,
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                "run_not_found",
                "Jackline gateway: no run with that id is known here.",
                Value::Null,
            );
        }
        Err(e) => {
            return api_error(
                endpoint,
                StatusCode::SERVICE_UNAVAILABLE,
                "jackline_journal_unavailable",
                "journal_unavailable",
                &format!("Jackline gateway: {e}"),
                Value::Null,
            );
        }
    }
    if let Err(e) = app.budgets.add_to_run(run, "endorsed", &ids).await {
        return api_error(
            endpoint,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_budget_store_unavailable",
            "budget_store_unavailable",
            &format!(
                "Jackline gateway: the endorsement couldn't be shared with other gateways: {e}"
            ),
            Value::Null,
        );
    }
    match app.journal.endorse(run, &ids, now_ms()) {
        Ok(n) => crate::json_response(json!({"run_id": run, "endorsed": n})).into_response(),
        Err(e) => api_error(
            endpoint,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_journal_unavailable",
            "journal_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

/// `POST /jackline/v1/delegate`: mint a signed, attenuated capability token
/// for another agent or service. A caller may present its own capability in
/// `X-Jackline-Capability` to further narrow it; a gateway key can mint from
/// its own scope.
async fn delegate(State(app): State<Arc<App>>, req: Request) -> Response {
    let endpoint = Endpoint::Other;
    let headers = req.headers().clone();
    let Some(key) = app.key_scope(&headers) else {
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "invalid_api_key",
            "Jackline gateway: missing or unknown gateway key.",
            Value::Null,
        );
    };
    let Some(runtime) = app.delegation.clone() else {
        return api_error(
            endpoint,
            StatusCode::FORBIDDEN,
            "permission_error",
            "delegation_disabled",
            "Jackline gateway: delegation is not configured.",
            Value::Null,
        );
    };
    let now = now_ms();
    let parent = match parse_capability(&app, &headers, endpoint, now) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let body = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_delegation",
                "Jackline gateway: delegation request body is too large.",
                Value::Null,
            )
        }
    };
    let v: Value =
        match serde_json::from_slice::<Value>(&body) {
            Ok(v) if v.is_object() => v,
            _ => return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_delegation",
                "Jackline gateway: send a JSON object describing the delegated scope and agent.",
                Value::Null,
            ),
        };

    let requested_scope = match v.get("scope") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match Scope::parse(s.as_str()) {
            Ok(s) => Some(s),
            Err(e) => {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_scope",
                    &format!("Jackline gateway: bad delegated scope: {e}"),
                    Value::Null,
                )
            }
        },
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_delegation",
                "Jackline gateway: delegated scope must be a string.",
                Value::Null,
            )
        }
    };
    let parent_scope = match &parent {
        Some(p) => match p.scope() {
            Ok(s) => Some(s),
            Err(e) => return capability_error(endpoint, "invalid_capability", e.to_string()),
        },
        None => None,
    };
    let scope = match (requested_scope, parent_scope.as_ref(), key.scope.as_ref()) {
        (Some(s), Some(parent_scope), _) if !crate::federation::scope_within(&s, parent_scope) => {
            return capability_error(
                endpoint,
                "capability_scope",
                "the delegated scope isn't inside the parent capability's scope.".into(),
            )
        }
        (Some(s), _, Some(key_scope)) if !crate::federation::scope_within(&s, key_scope) => {
            return capability_error(
                endpoint,
                "scope_outside_key",
                "the delegated scope isn't inside this key's scope.".into(),
            )
        }
        (Some(s), _, _) => s,
        (None, Some(s), _) => s.clone(),
        (None, None, Some(s)) => s.clone(),
        (None, None, None) => Scope::default_scope(),
    };
    let subject = match v.get("agent").or_else(|| v.get("subject")) {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_delegation",
                "Jackline gateway: delegation needs an agent name in `agent`.",
                Value::Null,
            )
        }
    };
    let header_agent = match header(&headers, "x-jackline-agent") {
        Some(s)
            if s.len() <= crate::federation::MAX_IDENTITY_LEN
                && !s.chars().any(char::is_control) =>
        {
            Some(s.to_string())
        }
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_agent",
                "Jackline gateway: X-Jackline-Agent must be at most 256 characters.",
                Value::Null,
            )
        }
        None => None,
    };
    let issuer = match &parent {
        Some(p) => p.subject.clone(),
        None => match json_optional_str(&v, "caller", crate::federation::MAX_IDENTITY_LEN) {
            Ok(Some(s)) => s,
            Ok(None) => {
                match json_optional_str(&v, "issuer", crate::federation::MAX_IDENTITY_LEN) {
                    Ok(Some(s)) => s,
                    Ok(None) => header_agent.unwrap_or_else(|| key.key_id.clone()),
                    Err(e) => {
                        return api_error(
                            endpoint,
                            StatusCode::BAD_REQUEST,
                            "invalid_request_error",
                            "invalid_delegation",
                            &format!("Jackline gateway: {e}."),
                            Value::Null,
                        )
                    }
                }
            }
            Err(e) => {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_delegation",
                    &format!("Jackline gateway: {e}."),
                    Value::Null,
                )
            }
        },
    };
    let run = match json_optional_str(&v, "run", crate::federation::MAX_IDENTITY_LEN) {
        Ok(s) => s,
        Err(e) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_run",
                &format!("Jackline gateway: {e}."),
                Value::Null,
            )
        }
    };
    let header_run = match header(&headers, "x-jackline-run") {
        Some(s) if s.len() <= 256 && !s.chars().any(char::is_control) => Some(s.to_string()),
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_run",
                "Jackline gateway: X-Jackline-Run must be at most 256 characters.",
                Value::Null,
            )
        }
        None => None,
    };
    let parent_run = match json_optional_str(&v, "parent_run", crate::federation::MAX_IDENTITY_LEN)
    {
        Ok(Some(s)) => Some(s),
        Ok(None) => header_run.or_else(|| key.run.clone()).or_else(|| {
            parent
                .as_ref()
                .and_then(|p| p.run.clone().or_else(|| p.parent_run.clone()))
        }),
        Err(e) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_parent_run",
                &format!("Jackline gateway: {e}."),
                Value::Null,
            )
        }
    };
    let labels = match v.get("labels") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            for item in items {
                let Some(label) = item.as_str() else {
                    return api_error(
                        endpoint,
                        StatusCode::BAD_REQUEST,
                        "invalid_request_error",
                        "invalid_delegation",
                        "Jackline gateway: capability labels must be strings.",
                        Value::Null,
                    );
                };
                if label.is_empty()
                    || label.len() > crate::federation::MAX_LABEL_LEN
                    || label.chars().any(char::is_control)
                {
                    return api_error(
                        endpoint,
                        StatusCode::BAD_REQUEST,
                        "invalid_request_error",
                        "invalid_delegation",
                        "Jackline gateway: capability labels must be non-empty and at most 128 characters.",
                        Value::Null,
                    );
                }
                out.push(label.to_string());
            }
            out.sort();
            out.dedup();
            out
        }
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_delegation",
                "Jackline gateway: capability labels must be an array.",
                Value::Null,
            )
        }
    };
    let budget = match v.get("budget") {
        None | Some(Value::Null) => None,
        Some(Value::Object(b)) => {
            let usd_micros =
                match b.get("usd") {
                    None | Some(Value::Null) => None,
                    Some(n) => match n.as_f64() {
                        Some(usd) if usd.is_finite() && usd > 0.0 => {
                            Some((usd * 1_000_000.0).round() as u64)
                        }
                        _ => return api_error(
                            endpoint,
                            StatusCode::BAD_REQUEST,
                            "invalid_request_error",
                            "invalid_delegation",
                            "Jackline gateway: capability budget usd must be a positive number.",
                            Value::Null,
                        ),
                    },
                };
            let int = |key: &str| -> Result<Option<u64>, Response> {
                match b.get(key) {
                    None | Some(Value::Null) => Ok(None),
                    Some(n) => match n.as_u64() {
                        Some(v) if v > 0 => Ok(Some(v)),
                        _ => Err(api_error(
                            endpoint,
                            StatusCode::BAD_REQUEST,
                            "invalid_request_error",
                            "invalid_delegation",
                            &format!("Jackline gateway: capability budget {key} must be a positive integer."),
                            Value::Null,
                        )),
                    },
                }
            };
            let tokens = match int("tokens") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let steps = match int("steps") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let seconds = match int("seconds") {
                Ok(v) => v,
                Err(r) => return r,
            };
            let budget = crate::federation::DelegationBudget {
                usd_micros,
                tokens,
                steps,
                seconds,
            };
            if let Err(e) = budget.validate() {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_delegation",
                    &format!("Jackline gateway: {e}."),
                    Value::Null,
                );
            }
            Some(budget)
        }
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_delegation",
                "Jackline gateway: capability budget must be an object.",
                Value::Null,
            )
        }
    };
    let ttl_seconds = match v.get("ttl_seconds") {
        None | Some(Value::Null) => runtime.ttl_seconds,
        Some(n) => match n.as_u64() {
            Some(n) if n > 0 && n <= runtime.ttl_seconds => n,
            _ => {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_delegation",
                    &format!(
                        "Jackline gateway: ttl_seconds must be between 1 and {}.",
                        runtime.ttl_seconds
                    ),
                    Value::Null,
                )
            }
        },
    };
    let nonce = app.run_counter.fetch_add(1, Ordering::Relaxed);
    let id = format!(
        "cap-{}",
        &blake3::hash(format!("{}:{}:{}", now, std::process::id(), nonce).as_bytes()).to_hex()
            [..20]
    );
    let span_id = match json_optional_str(&v, "span_id", crate::federation::MAX_IDENTITY_LEN) {
        Ok(Some(s)) => s,
        Ok(None) => format!("span-{}", &id[3..]),
        Err(e) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_delegation",
                &format!("Jackline gateway: {e}."),
                Value::Null,
            )
        }
    };
    let mut token = crate::federation::DelegationToken {
        version: 1,
        id,
        scope: scope.as_string(),
        run,
        issuer,
        subject,
        parent_run,
        span_id,
        labels,
        budget,
        issued_at_ms: now,
        expires_at_ms: now.saturating_add(ttl_seconds.saturating_mul(1000)),
    };
    if let Some(parent) = &parent {
        token.expires_at_ms = token.expires_at_ms.min(parent.expires_at_ms);
        match crate::federation::attenuate(parent, token) {
            Ok(t) => token = t,
            Err(e) => {
                return capability_error(
                    endpoint,
                    "capability_attenuation",
                    format!("can't delegate this capability: {e}"),
                )
            }
        }
    } else if let Err(e) = token.validate() {
        return api_error(
            endpoint,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_delegation",
            &format!("Jackline gateway: {e}."),
            Value::Null,
        );
    }
    let mut parent_hold = None;
    if let Some(budget) = &token.budget {
        if let Some(usd_micros) = budget.usd_micros {
            let parent_scope = key.scope.clone().unwrap_or_else(|| scope.clone());
            match app
                .budgets
                .reserve(&parent_scope, usd_micros, now, false)
                .await
            {
                Ok((reservation, None)) => {
                    if !reservation.money.is_empty() {
                        parent_hold = Some(reservation);
                    }
                }
                Ok((_, Some(e))) => {
                    return api_error(
                        endpoint,
                        StatusCode::PAYMENT_REQUIRED,
                        "jackline_budget_exceeded",
                        "budget_exceeded",
                        &format!("Jackline gateway: {}", e.describe()),
                        json!({"exceeded": exceeded_json(&e)}),
                    )
                }
                Err(e) => {
                    return api_error(
                        endpoint,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "jackline_budget_store_unavailable",
                        "budget_store_unavailable",
                        &format!("Jackline gateway: the budget store can't be reached: {e}"),
                        Value::Null,
                    )
                }
            }
        }
        if let Err(e) = app
            .delegation_ledger
            .initialize(
                &token.id,
                budget,
                parent_hold.clone(),
                &key.key_id,
                token.expires_at_ms,
                now,
            )
            .await
        {
            if let Some(hold) = parent_hold {
                app.budgets.settle(&hold, 0);
            }
            return api_error(
                endpoint,
                StatusCode::SERVICE_UNAVAILABLE,
                "jackline_delegation_ledger_unavailable",
                "delegation_ledger_unavailable",
                &format!("Jackline gateway: the delegation ledger can't be updated: {e:?}."),
                Value::Null,
            );
        }
    }
    let wire = match crate::federation::sign_token(&runtime.secret, &token) {
        Ok(w) => w,
        Err(e) => {
            return api_error(
                endpoint,
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "signing_failed",
                &format!("Jackline gateway: can't sign capability: {e}"),
                Value::Null,
            )
        }
    };
    crate::json_response(json!({
        "token": wire,
        "id": token.id,
        "scope": token.scope,
        "run": token.run,
        "issuer": token.issuer,
        "subject": token.subject,
        "parent_run": token.parent_run,
        "span_id": token.span_id,
        "labels": token.labels,
        "budget": token.budget,
        "issued_at_ms": token.issued_at_ms,
        "expires_at_ms": token.expires_at_ms,
    }))
    .into_response()
}

/// `POST /jackline/v1/delegation/{id}/complete`: mark a delegated capability
/// finished and settle its parent budget hold at the child's actual spend,
/// releasing unused headroom.
async fn complete_delegation(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    req: Request,
) -> Response {
    let endpoint = Endpoint::Other;
    let Some(key) = app.key_scope(req.headers()) else {
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "invalid_api_key",
            "Jackline gateway: missing or unknown gateway key.",
            Value::Null,
        );
    };
    let (hold, spent_usd, spent_tokens, steps, released_usd) = match app
        .delegation_ledger
        .complete(&id, &key.key_id, now_ms())
        .await
    {
        Ok(result) => result,
        Err(DelegationError::NotFound) => {
            return api_error(
                endpoint,
                StatusCode::NOT_FOUND,
                "invalid_request_error",
                "capability_not_found",
                "Jackline gateway: no delegated capability with that id is active here.",
                Value::Null,
            )
        }
        Err(DelegationError::Completed) => {
            return api_error(
                endpoint,
                StatusCode::CONFLICT,
                "invalid_request_error",
                "capability_completed",
                "Jackline gateway: this capability was already completed.",
                Value::Null,
            )
        }
        Err(DelegationError::Forbidden) => {
            return api_error(
                endpoint,
                StatusCode::FORBIDDEN,
                "permission_error",
                "capability_forbidden",
                "Jackline gateway: only the key that minted this capability may complete it.",
                Value::Null,
            )
        }
        Err(DelegationError::InUse) => {
            return api_error(
                endpoint,
                StatusCode::CONFLICT,
                "invalid_request_error",
                "capability_in_use",
                "Jackline gateway: this capability still has a call in flight; wait for it to finish before completing.",
                Value::Null,
            )
        }
        Err(DelegationError::Store(e)) => {
            return api_error(
                endpoint,
                StatusCode::SERVICE_UNAVAILABLE,
                "jackline_delegation_ledger_unavailable",
                "delegation_ledger_unavailable",
                &format!("Jackline gateway: the delegation ledger can't be updated: {e}."),
                Value::Null,
            )
        }
        Err(DelegationError::Budget(e)) => {
            return api_error(
                endpoint,
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "delegation_error",
                &format!(
                    "Jackline gateway: unexpected delegation ledger error: {}",
                    e.describe()
                ),
                Value::Null,
            )
        }
    };
    if let Some(hold) = hold {
        app.budgets.settle(&hold, spent_usd);
    }
    crate::json_response(json!({
        "id": id,
        "completed": true,
        "spent_usd_micros": spent_usd,
        "spent_tokens": spent_tokens,
        "steps": steps,
        "released_usd_micros": released_usd,
    }))
    .into_response()
}

/// `POST /jackline/v1/admin/receipts`: a trusted tool service (or an operator
/// with the admin key) signs a completion receipt that downstream gateways can
/// require before a follow-up tool call.
async fn admin_issue_receipt(State(app): State<Arc<App>>, req: Request) -> Response {
    let endpoint = Endpoint::Other;
    let headers = req.headers().clone();
    let identity = match app
        .admin_authorized(&headers, AdminCapability::Operate)
        .await
    {
        Ok(identity) => identity,
        Err(resp) => return resp,
    };
    let Some(runtime) = app.delegation.clone() else {
        return api_error(
            endpoint,
            StatusCode::FORBIDDEN,
            "permission_error",
            "delegation_disabled",
            "Jackline gateway: delegation is not configured.",
            Value::Null,
        );
    };
    let body = match axum::body::to_bytes(req.into_body(), 64 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_receipt",
                "Jackline gateway: receipt request body is too large.",
                Value::Null,
            )
        }
    };
    let v: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(v) if v.is_object() => v,
        _ => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_receipt",
                "Jackline gateway: send a JSON object with tool and run_id.",
                Value::Null,
            )
        }
    };
    let tool = match v.get("tool").and_then(Value::as_str) {
        Some(t)
            if !t.is_empty()
                && t.len() <= 128
                && !t.chars().any(|c| c.is_control() || c.is_whitespace()) =>
        {
            t.to_string()
        }
        _ => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_receipt",
                "Jackline gateway: receipt needs a valid tool name.",
                Value::Null,
            )
        }
    };
    let run_id = match json_optional_str(&v, "run_id", crate::federation::MAX_IDENTITY_LEN) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_receipt",
                "Jackline gateway: receipt needs a run_id.",
                Value::Null,
            )
        }
        Err(e) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_receipt",
                &format!("Jackline gateway: {e}."),
                Value::Null,
            )
        }
    };
    let correlation_id =
        match json_optional_str(&v, "correlation_id", crate::federation::MAX_IDENTITY_LEN) {
            Ok(Some(c)) => c,
            Ok(None) => run_id.clone(),
            Err(e) => {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_receipt",
                    &format!("Jackline gateway: {e}."),
                    Value::Null,
                )
            }
        };
    let issuer = match json_optional_str(&v, "issuer", crate::federation::MAX_IDENTITY_LEN) {
        Ok(Some(i)) => i,
        Ok(None) => header(&headers, "x-jackline-agent")
            .filter(|s| s.len() <= crate::federation::MAX_IDENTITY_LEN)
            .unwrap_or("admin")
            .to_string(),
        Err(e) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_receipt",
                &format!("Jackline gateway: {e}."),
                Value::Null,
            )
        }
    };
    let ttl_seconds = match v.get("ttl_seconds") {
        None | Some(Value::Null) => runtime.receipt_ttl_seconds,
        Some(n) => match n.as_u64() {
            Some(n) if n > 0 && n <= runtime.receipt_ttl_seconds => n,
            _ => {
                return api_error(
                    endpoint,
                    StatusCode::BAD_REQUEST,
                    "invalid_request_error",
                    "invalid_receipt",
                    &format!(
                        "Jackline gateway: ttl_seconds must be between 1 and {}.",
                        runtime.receipt_ttl_seconds
                    ),
                    Value::Null,
                )
            }
        },
    };
    let now = now_ms();
    let nonce = app.run_counter.fetch_add(1, Ordering::Relaxed);
    let id = format!(
        "rcpt-{}",
        &blake3::hash(format!("{}:{}:{}", now, std::process::id(), nonce).as_bytes()).to_hex()
            [..20]
    );
    let receipt = crate::federation::Receipt {
        version: 1,
        id,
        tool,
        run_id,
        correlation_id,
        issuer,
        completed_at_ms: now,
        expires_at_ms: now.saturating_add(ttl_seconds.saturating_mul(1000)),
    };
    let audit_id = receipt.id.clone();
    let audit_tool = receipt.tool.clone();
    let audit_run = receipt.run_id.clone();
    let wire = match crate::federation::sign_receipt(&runtime.secret, &receipt) {
        Ok(w) => w,
        Err(e) => {
            return api_error(
                endpoint,
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "signing_failed",
                &format!("Jackline gateway: can't sign receipt: {e}"),
                Value::Null,
            )
        }
    };
    app.record_admin_audit(
        &identity,
        "receipt.issue",
        Some(&audit_id),
        Some(&format!("tool={audit_tool} run_id={audit_run}")),
        now,
    );
    crate::json_response(json!({
        "token": wire,
        "id": receipt.id,
        "tool": receipt.tool,
        "run_id": receipt.run_id,
        "correlation_id": receipt.correlation_id,
        "issuer": receipt.issuer,
        "completed_at_ms": receipt.completed_at_ms,
        "expires_at_ms": receipt.expires_at_ms,
    }))
    .into_response()
}

/// `GET /jackline/v1/budget?scope=...&run=...`: what the scope path (and the
/// run, for `seconds` limits) has left, for harnesses that can't read
/// response headers. Asking doesn't start a run's clock.
async fn budget_left(
    State(app): State<Arc<App>>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let endpoint = Endpoint::Other;
    let Some(key) = app.key_scope(&headers) else {
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "invalid_api_key",
            "Jackline gateway: missing or unknown gateway key.",
            Value::Null,
        );
    };
    let scope = match q.get("scope").map(|s| Scope::parse(s)) {
        Some(Ok(s)) => match key.resolve(Some(s)) {
            Ok(s) => s,
            Err(msg) => {
                return api_error(
                    endpoint,
                    StatusCode::FORBIDDEN,
                    "permission_error",
                    "scope_outside_key",
                    &format!("Jackline gateway: {msg}"),
                    Value::Null,
                )
            }
        },
        None => key.resolve(None).unwrap_or_else(|_| Scope::default_scope()),
        Some(Err(e)) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_scope",
                &format!("Jackline gateway: bad scope: {e}"),
                Value::Null,
            )
        }
    };
    let now = now_ms();
    let run = q.get("run");
    let read = async {
        let start = match run {
            Some(r) if !app.budgets.rules().time_limits(&scope).is_empty() => {
                Some(app.budgets.run_start(r).await?.unwrap_or(now))
            }
            _ => None,
        };
        app.budgets.remaining(&scope, now, start).await
    };
    match read.await {
        Ok(r) => {
            let field = |v: &Option<(u64, String)>, usd: bool| match v {
                None => Value::Null,
                Some((left, s)) if usd => json!({"remaining": *left as f64 / 1e6, "scope": s}),
                Some((left, s)) => json!({"remaining": left, "scope": s}),
            };
            crate::json_response(json!({
                "scope": scope.as_string(),
                "run": run,
                "usd": field(&r.usd_micros, true),
                "steps": field(&r.steps, false),
                "seconds": field(&r.seconds, false),
            }))
            .into_response()
        }
        Err(e) => api_error(
            endpoint,
            StatusCode::SERVICE_UNAVAILABLE,
            "jackline_budget_store_unavailable",
            "budget_store_unavailable",
            &format!("Jackline gateway: {e}"),
            Value::Null,
        ),
    }
}

async fn healthz() -> &'static str {
    "ok\n"
}

async fn metrics(State(app): State<Arc<App>>) -> Response {
    (
        [("content-type", "text/plain; version=0.0.4")],
        app.metrics.render(),
    )
        .into_response()
}

/// An error in the provider's format, so SDKs raise their usual exception.
/// Never sends `Retry-After`: clients would retry a budget refusal.
fn api_error(
    endpoint: Endpoint,
    status: StatusCode,
    ty: &str,
    code: &str,
    message: &str,
    extra: Value,
) -> Response {
    let body = if endpoint == Endpoint::Messages {
        json!({"type": "error", "error": {"type": ty, "message": message, "jackline": extra}})
    } else if endpoint == Endpoint::Bedrock {
        json!({"message": message, "__type": ty, "jackline": extra})
    } else if endpoint == Endpoint::Gemini || endpoint == Endpoint::GeminiInteractions {
        // Google's shape: a numeric code, a message and a status name.
        let status_name = match status.as_u16() {
            400 => "INVALID_ARGUMENT",
            401 => "UNAUTHENTICATED",
            402 | 429 => "RESOURCE_EXHAUSTED",
            403 => "PERMISSION_DENIED",
            404 => "NOT_FOUND",
            _ => "UNAVAILABLE",
        };
        let error = json!({"error": {"code": status.as_u16(), "message": message, "status": status_name, "jackline": extra}});
        if endpoint == Endpoint::GeminiInteractions {
            // The Interactions API wraps its error object in a one-element list.
            json!([error])
        } else {
            error
        }
    } else {
        json!({
            "error": {"message": message, "type": ty, "code": code, "param": null, "jackline": extra}
        })
    };
    (
        status,
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

fn capability_error(endpoint: Endpoint, code: &str, message: String) -> Response {
    api_error(
        endpoint,
        StatusCode::FORBIDDEN,
        "permission_error",
        code,
        &format!("Jackline gateway: {message}"),
        Value::Null,
    )
}

/// Parse and verify a signed delegation capability header, if one was sent.
fn parse_capability(
    app: &App,
    headers: &HeaderMap,
    endpoint: Endpoint,
    now_ms: u64,
) -> Result<Option<crate::federation::DelegationToken>, Response> {
    let Some(raw) = header(headers, crate::federation::CAPABILITY_HEADER) else {
        return Ok(None);
    };
    let Some(runtime) = &app.delegation else {
        return Err(capability_error(
            endpoint,
            "delegation_disabled",
            "this gateway has no [delegation] secret configured, so capabilities are disabled."
                .into(),
        ));
    };
    if raw.len() > runtime.max_token_bytes {
        return Err(capability_error(
            endpoint,
            "invalid_capability",
            "the capability header is too large.".into(),
        ));
    }
    let token = crate::federation::verify_token(&runtime.secret, raw).map_err(|e| {
        capability_error(
            endpoint,
            "invalid_capability",
            format!("invalid capability: {e}"),
        )
    })?;
    crate::federation::verify_time(&token, now_ms).map_err(|e| {
        capability_error(
            endpoint,
            "expired_capability",
            format!("capability rejected: {e}"),
        )
    })?;
    Ok(Some(token))
}

/// Read a bounded optional string from a JSON object.
fn json_optional_str(v: &Value, field: &str, max: usize) -> Result<Option<String>, String> {
    match v.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.len() > max || s.chars().any(char::is_control) {
                Err(format!(
                    "capability {field} is too long or contains control characters"
                ))
            } else if s.is_empty() {
                Ok(None)
            } else {
                Ok(Some(s.clone()))
            }
        }
        Some(_) => Err(format!("capability {field} must be a string")),
    }
}

const HOP_BY_HOP: &[&str] = &[
    "host",
    "authorization",
    "content-length",
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "x-api-key",
    "x-goog-api-key",
    // The gateway reads streams as they pass, so it asks for them uncompressed.
    "accept-encoding",
];

async fn proxy(State(app): State<Arc<App>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path().to_string();
    let endpoint = Endpoint::from_path(&path);
    if !path.starts_with("/v1/")
        && endpoint != Endpoint::Gemini
        && endpoint != Endpoint::GeminiInteractions
        && endpoint != Endpoint::Bedrock
    {
        return api_error(
            endpoint,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "not_found",
            "Jackline gateway: only /v1/..., Gemini and Bedrock paths are forwarded.",
            Value::Null,
        );
    }
    // Fail closed: an unrecognised path under /v1 (for example /v1/completions
    // or an endpoint added by a provider later) has no metering, model allowlist
    // or tool policy, so it must never reach the provider.
    if endpoint == Endpoint::Other {
        return api_error(
            endpoint,
            StatusCode::NOT_FOUND,
            "invalid_request_error",
            "unsupported_endpoint",
            "Jackline gateway: this endpoint isn't supported; only metered model endpoints are forwarded.",
            Value::Null,
        );
    }
    // Gemini clients may send the key as `?key=`.
    let query_key = parts.uri.query().and_then(|q| {
        q.split('&')
            .find_map(|kv| kv.strip_prefix("key="))
            .map(str::to_string)
    });
    let mut auth_headers = parts.headers.clone();
    if let Some(k) = &query_key {
        if let Ok(v) = HeaderValue::from_str(k) {
            auth_headers.insert("x-goog-api-key", v);
        }
    }
    let Some(key) = app.key_scope(&auth_headers) else {
        app.metrics.count("unauthorized");
        return api_error(
            endpoint,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "invalid_api_key",
            "Jackline gateway: missing or unknown gateway key.",
            Value::Null,
        );
    };
    if (endpoint == Endpoint::Gemini || endpoint == Endpoint::GeminiInteractions)
        && app.gemini_key.is_none()
    {
        return api_error(
            endpoint,
            StatusCode::NOT_FOUND,
            "not_found_error",
            "not_found",
            "Jackline gateway: no [gemini] upstream is configured.",
            Value::Null,
        );
    }
    if endpoint == Endpoint::Messages && app.anthropic_key.is_none() {
        return api_error(
            endpoint,
            StatusCode::NOT_FOUND,
            "not_found_error",
            "not_found",
            "Jackline gateway: no [anthropic] upstream is configured.",
            Value::Null,
        );
    }
    if endpoint == Endpoint::Bedrock && app.bedrock.is_none() {
        return api_error(
            endpoint,
            StatusCode::NOT_FOUND,
            "not_found_error",
            "not_found",
            "Jackline gateway: no [bedrock] upstream is configured.",
            Value::Null,
        );
    }
    let body = match axum::body::to_bytes(body, app.config.max_request_bytes).await {
        Ok(b) => b,
        Err(_) => {
            return api_error(
                endpoint,
                StatusCode::PAYLOAD_TOO_LARGE,
                "invalid_request_error",
                "request_too_large",
                "Jackline gateway: the request body is larger than max_request_bytes.",
                Value::Null,
            )
        }
    };
    let t0 = Instant::now();
    let started_ms = now_ms();
    let capability = match parse_capability(&app, &parts.headers, endpoint, started_ms) {
        Ok(c) => c,
        Err(resp) => return resp,
    };

    let asked = match header(&parts.headers, "x-jackline-scope").map(Scope::parse) {
        None => None,
        Some(Ok(s)) => Some(s),
        Some(Err(e)) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_scope",
                &format!("Jackline gateway: bad X-Jackline-Scope: {e}"),
                Value::Null,
            )
        }
    };
    // A key that stands for a scope sets it; the header may only narrow it.
    let scope = match key.resolve(asked) {
        Ok(s) => s,
        Err(msg) => {
            return api_error(
                endpoint,
                StatusCode::FORBIDDEN,
                "permission_error",
                "scope_outside_key",
                &format!("Jackline gateway: {msg}"),
                Value::Null,
            )
        }
    };
    if let Some(cap) = &capability {
        let cap_scope = match cap.scope() {
            Ok(s) => s,
            Err(e) => return capability_error(endpoint, "invalid_capability", e.to_string()),
        };
        if !crate::federation::scope_within(&scope, &cap_scope) {
            return capability_error(
                endpoint,
                "scope_outside_capability",
                format!(
                    "this capability is limited to {}, and {} isn't inside it.",
                    cap_scope.as_string(),
                    scope.as_string()
                ),
            );
        }
    }
    let header_run = match header(&parts.headers, "x-jackline-run") {
        Some(r) if r.len() <= 256 && !r.chars().any(char::is_control) => Some(r.to_string()),
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_run",
                "Jackline gateway: X-Jackline-Run must be at most 256 characters.",
                Value::Null,
            )
        }
        None => None,
    };
    // A capability with a bound run forces that run; a header/key that
    // contradicts it is refused rather than silently changing the target.
    let run_id = match (&capability, &header_run, &key.run) {
        (Some(cap), _, _) if cap.run.is_some() => {
            let bound = cap.run.clone().unwrap_or_default();
            if header_run.as_ref().is_some_and(|r| r != &bound)
                || key.run.as_ref().is_some_and(|r| r != &bound)
            {
                return capability_error(
                    endpoint,
                    "capability_run_mismatch",
                    "this capability is bound to a different run id.".into(),
                );
            }
            bound
        }
        (_, Some(r), _) => r.clone(),
        (_, None, Some(r)) => r.clone(),
        _ => app.new_run_id(),
    };
    let correlation_header = match header(&parts.headers, "x-jackline-correlation-id") {
        Some(c) if c.len() <= 256 && !c.chars().any(char::is_control) => Some(c.to_string()),
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_correlation",
                "Jackline gateway: X-Jackline-Correlation-Id must be at most 256 characters.",
                Value::Null,
            )
        }
        None => None,
    };
    let correlation_id = correlation_header.clone().unwrap_or_else(|| run_id.clone());
    let mut receipt_tools = std::collections::BTreeSet::new();
    if let Some(raw) = header(&parts.headers, crate::federation::RECEIPTS_HEADER) {
        let Some(runtime) = &app.delegation else {
            return capability_error(
                endpoint,
                "delegation_disabled",
                "this gateway has no [delegation] secret configured, so receipts are disabled."
                    .into(),
            );
        };
        if raw.len() > runtime.max_token_bytes.saturating_mul(8) {
            return capability_error(
                endpoint,
                "invalid_receipt",
                "the receipts header is too large.".into(),
            );
        }
        for wire in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let receipt = match crate::federation::verify_receipt(&runtime.secret, wire) {
                Ok(r) => r,
                Err(e) => {
                    return capability_error(
                        endpoint,
                        "invalid_receipt",
                        format!("invalid completion receipt: {e}"),
                    )
                }
            };
            if let Err(e) = crate::federation::verify_receipt_time(&receipt, started_ms) {
                return capability_error(
                    endpoint,
                    "expired_receipt",
                    format!("receipt rejected: {e}"),
                );
            }
            if receipt.run_id == run_id && receipt.correlation_id == correlation_id {
                receipt_tools.insert(receipt.tool);
            }
        }
    }
    // Optional multi-agent metadata; both are recorded in the call detail and
    // verified by the hash chain with the rest of the journal entry. A signed
    // capability's claims take precedence over unsigned headers.
    let mut agent = match header(&parts.headers, "x-jackline-agent") {
        Some(a) if a.len() <= 256 && !a.chars().any(char::is_control) => Some(a.to_string()),
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_agent",
                "Jackline gateway: X-Jackline-Agent must be at most 256 characters.",
                Value::Null,
            )
        }
        None => None,
    };
    let mut parent_run = match header(&parts.headers, "x-jackline-parent-run") {
        Some(p) if p.len() <= 256 && !p.chars().any(char::is_control) => Some(p.to_string()),
        Some(_) => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_parent_run",
                "Jackline gateway: X-Jackline-Parent-Run must be at most 256 characters.",
                Value::Null,
            )
        }
        None => None,
    };
    let capability_labels = capability
        .as_ref()
        .map(|c| c.labels.clone())
        .unwrap_or_default();
    let mut caller: Option<String> = None;
    let mut span_id: Option<String> = None;
    let mut delegation_id: Option<String> = None;
    if let Some(cap) = &capability {
        agent = Some(cap.subject.clone());
        if cap.parent_run.is_some() {
            parent_run = cap.parent_run.clone();
        }
        caller = Some(cap.issuer.clone());
        span_id = Some(cap.span_id.clone());
        delegation_id = Some(cap.id.clone());
    }
    // A request may only narrow the mode: enforce to shadow, never the reverse.
    let mode = match (app.config.mode, header(&parts.headers, "x-jackline-mode")) {
        (Mode::Enforce, Some("shadow")) => Mode::Shadow,
        (m, _) => m,
    };

    let mut json_body: Option<Value> = Some(match serde_json::from_slice::<Value>(&body) {
        Ok(v) if v.is_object() => v,
        _ => {
            return api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "invalid_request_error",
                "invalid_json",
                "Jackline gateway: the request body must be a JSON object so it can be metered and checked.",
                Value::Null,
            )
        }
    });
    // Gemini and Bedrock put the model, and whether it streams, in the path.
    let gemini = estimate::gemini_call(&path);
    let bedrock_call = estimate::bedrock_call(&path);
    let model = match (&gemini, &bedrock_call) {
        (Some((m, _)), _) => Some(m.clone()),
        (_, Some(b)) => Some(b.model.clone()),
        _ => json_body
            .as_ref()
            .and_then(|b| b.get("model"))
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    let stream = match (&gemini, &bedrock_call) {
        (Some((_, s)), _) => *s,
        (_, Some(b)) => b.stream,
        _ => {
            json_body
                .as_ref()
                .and_then(|b| b.get("stream"))
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || (endpoint == Endpoint::GeminiInteractions
                    && parts
                        .uri
                        .query()
                        .is_some_and(|q| q.split('&').any(|kv| kv == "alt=sse")))
        }
    };

    // The worst case: every input token, and the output cap.
    let mut detail = serde_json::Map::new();
    if let Some(agent) = &agent {
        detail.insert("agent".into(), json!(agent));
    }
    if let Some(parent) = &parent_run {
        detail.insert("parent_run".into(), json!(parent));
    }
    if let Some(caller) = &caller {
        detail.insert("caller".into(), json!(caller));
    }
    if let Some(span) = &span_id {
        detail.insert("span_id".into(), json!(span));
    }
    if let Some(id) = &delegation_id {
        detail.insert("delegation_id".into(), json!(id));
    }
    if !capability_labels.is_empty() {
        detail.insert("delegation_labels".into(), json!(capability_labels));
    }
    if let Some(cap) = &capability {
        detail.insert("capability_expires_ms".into(), json!(cap.expires_at_ms));
    }
    if let Some(correlation) = &correlation_header {
        detail.insert("correlation_id".into(), json!(correlation));
    }
    if !receipt_tools.is_empty() {
        detail.insert("receipts".into(), json!(receipt_tools));
    }
    // Responses API stored continuations: the provider keeps the earlier
    // input and output items, so resolve the previous response from the
    // journal for tool-call attribution and the worst-case input bound.
    let previous_response_id = if endpoint == Endpoint::Responses {
        json_body
            .as_ref()
            .and_then(|b| b.get("previous_response_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    } else {
        None
    };
    let mut previous_chain: Option<crate::journal::ResponseChain> = None;
    if let Some(id) = &previous_response_id {
        detail.insert("previous_response_id".into(), json!(id));
        match app.journal.resolve_response_chain(id, &scope.as_string()) {
            Ok(chain) => {
                if chain.stored_input_bound > 0 {
                    detail.insert("stored_input_bound".into(), json!(chain.stored_input_bound));
                }
                if let Some(reason) = &chain.unresolved {
                    detail.insert("previous_response_unresolved".into(), json!(reason));
                }
                previous_chain = Some(chain);
            }
            Err(e) => {
                app.metrics.count("journal_error");
                tracing::error!(error = %e, "resolving previous_response_id failed");
                let reason = "couldn't read the gateway journal".to_string();
                detail.insert("previous_response_unresolved".into(), json!(reason));
                previous_chain = Some(crate::journal::ResponseChain {
                    unresolved: Some(reason),
                    ..Default::default()
                });
            }
        }
    }
    let stored_input_bound = previous_chain
        .as_ref()
        .map(|c| c.stored_input_bound)
        .unwrap_or(0);
    let previous_calls: HashMap<String, String> = previous_chain
        .as_ref()
        .map(|c| {
            c.output_calls
                .iter()
                .map(|x| (x.call_id.clone(), x.name.clone()))
                .collect()
        })
        .unwrap_or_default();
    let chain_unresolved = previous_response_id.is_some()
        && previous_chain
            .as_ref()
            .is_none_or(|c| c.unresolved.is_some());
    let mut forward_body = body.clone();
    let (mut input_bound, output_cap) = match (&mut json_body, endpoint) {
        (Some(b), Endpoint::Embeddings) => (estimate::input_token_bound(b), 0),
        (Some(b), Endpoint::Responses | Endpoint::ChatCompletions | Endpoint::Messages) => {
            // The fields each API caps output with, and the one the gateway
            // adds in enforce mode. The Messages API requires `max_tokens`.
            let (fields, add): (&[&str], Option<&str>) = match endpoint {
                Endpoint::Responses => (&["max_output_tokens"], Some("max_output_tokens")),
                Endpoint::ChatCompletions => (
                    &["max_completion_tokens", "max_tokens"],
                    Some("max_completion_tokens"),
                ),
                _ => (&["max_tokens"], None),
            };
            let mut changed = false;
            let cap = fields
                .iter()
                .find_map(|f| b.get(*f).and_then(Value::as_u64));
            let cap = match cap {
                Some(c) => c,
                None => {
                    let d = app.config.default_max_output_tokens;
                    match add {
                        // Without a cap the worst case is unbounded.
                        Some(field) if mode == Mode::Enforce => {
                            b[field] = json!(d);
                            changed = true;
                            detail.insert("output_cap_added".into(), json!(d));
                        }
                        _ => {
                            detail.insert("no_output_cap".into(), json!(true));
                        }
                    }
                    d
                }
            };
            // Chat Completions can ask for several choices, each up to the cap.
            let choices = match endpoint {
                Endpoint::ChatCompletions => b.get("n").and_then(Value::as_u64).unwrap_or(1).max(1),
                _ => 1,
            };
            // A Chat Completions stream reports usage only when asked to.
            if endpoint == Endpoint::ChatCompletions && stream {
                let asked = b
                    .pointer("/stream_options/include_usage")
                    .and_then(Value::as_bool)
                    == Some(true);
                if !asked && mode == Mode::Enforce {
                    match b.get_mut("stream_options").and_then(Value::as_object_mut) {
                        Some(o) => {
                            o.insert("include_usage".into(), json!(true));
                        }
                        None => b["stream_options"] = json!({"include_usage": true}),
                    }
                    changed = true;
                    detail.insert("stream_usage_added".into(), json!(true));
                } else if !asked {
                    detail.insert("no_stream_usage".into(), json!(true));
                }
            }
            if changed {
                forward_body = Bytes::from(b.to_string());
            }
            (estimate::input_token_bound(b), cap.saturating_mul(choices))
        }
        // Gemini Interactions caps output in `generation_config.max_output_tokens`.
        (Some(b), Endpoint::GeminiInteractions) => {
            let cap = b
                .pointer("/generation_config/max_output_tokens")
                .and_then(Value::as_u64);
            let cap = match cap {
                Some(c) => c,
                None => {
                    let d = app.config.default_max_output_tokens;
                    if mode == Mode::Enforce {
                        if !b.get("generation_config").is_some_and(Value::is_object) {
                            b["generation_config"] = json!({});
                        }
                        b["generation_config"]["max_output_tokens"] = json!(d);
                        forward_body = Bytes::from(b.to_string());
                        detail.insert("output_cap_added".into(), json!(d));
                    } else {
                        detail.insert("no_output_cap".into(), json!(true));
                    }
                    d
                }
            };
            (estimate::input_token_bound(b), cap)
        }
        // Gemini caps output in `generationConfig.maxOutputTokens`, for each
        // of `candidateCount` candidates.
        (Some(b), Endpoint::Gemini) => {
            let config = b.get("generationConfig");
            let cap = config
                .and_then(|c| c.get("maxOutputTokens"))
                .and_then(Value::as_u64);
            let candidates = config
                .and_then(|c| c.get("candidateCount"))
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .max(1);
            let cap = match cap {
                Some(c) => c,
                None => {
                    let d = app.config.default_max_output_tokens;
                    if mode == Mode::Enforce {
                        if !b.get("generationConfig").is_some_and(Value::is_object) {
                            b["generationConfig"] = json!({});
                        }
                        b["generationConfig"]["maxOutputTokens"] = json!(d);
                        forward_body = Bytes::from(b.to_string());
                        detail.insert("output_cap_added".into(), json!(d));
                    } else {
                        detail.insert("no_output_cap".into(), json!(true));
                    }
                    d
                }
            };
            (
                estimate::input_token_bound(b),
                cap.saturating_mul(candidates),
            )
        }
        // Bedrock Converse caps output in `inferenceConfig.maxTokens`.
        (Some(b), Endpoint::Bedrock) => {
            let cap = b
                .pointer("/inferenceConfig/maxTokens")
                .and_then(Value::as_u64);
            let cap = match cap {
                Some(c) => c,
                None => {
                    let d = app.config.default_max_output_tokens;
                    if mode == Mode::Enforce {
                        if !b.get("inferenceConfig").is_some_and(Value::is_object) {
                            b["inferenceConfig"] = json!({});
                        }
                        b["inferenceConfig"]["maxTokens"] = json!(d);
                        forward_body = Bytes::from(b.to_string());
                        detail.insert("output_cap_added".into(), json!(d));
                    } else {
                        detail.insert("no_output_cap".into(), json!(true));
                    }
                    d
                }
            };
            (estimate::input_token_bound(b), cap)
        }
        _ => (0, 0),
    };
    let request_bound = input_bound;
    let input_items_bound = if endpoint == Endpoint::Responses {
        json_body
            .as_ref()
            .and_then(|b| b.get("input"))
            .map(estimate::input_token_bound)
            .unwrap_or(0)
    } else {
        0
    };
    input_bound = input_bound.saturating_add(stored_input_bound);
    let price_key = model.as_deref().and_then(|m| app.config.prices.key_for(m));
    let metered = endpoint != Endpoint::Other && json_body.is_some();
    let key_id = key.key_id.clone();

    // The kill switch and tripwires run inline, before the budget store or
    // the provider is contacted.
    let mut hard_refusal: Option<(String, Response)> = None;
    let mut shadow_tripwire: Option<String> = None;
    if let Some(frozen) = app.controls.frozen() {
        detail.insert(
            "gateway_frozen".into(),
            json!({"at_ms": frozen.at_ms, "reason": frozen.reason}),
        );
        let refusal = api_error(
            endpoint,
            StatusCode::FORBIDDEN,
            "jackline_gateway_frozen",
            "gateway_frozen",
            &format!(
                "Jackline gateway: the gateway is frozen ({}), so the call wasn't forwarded.",
                frozen.reason
            ),
            json!({
                "run_id": run_id,
                "key_id": key_id,
                "reason": frozen.reason,
                "frozen_at_ms": frozen.at_ms,
            }),
        );
        hard_refusal = Some(("refused_gateway_frozen".into(), refusal));
    } else if let Some(suspended) = app.controls.suspension(&key_id) {
        detail.insert(
            "key_suspended".into(),
            json!({
                "key_id": suspended.key_id,
                "at_ms": suspended.at_ms,
                "reason": suspended.reason,
            }),
        );
        let refusal = api_error(
            endpoint,
            StatusCode::FORBIDDEN,
            "jackline_key_suspended",
            "key_suspended",
            &format!(
                "Jackline gateway: this gateway key is suspended ({}), so the call wasn't forwarded.",
                suspended.reason
            ),
            json!({
                "run_id": run_id,
                "key_id": suspended.key_id,
                "reason": suspended.reason,
                "suspended_at_ms": suspended.at_ms,
            }),
        );
        hard_refusal = Some(("refused_key_suspended".into(), refusal));
    } else if metered && !app.config.tripwires.model_allowed(model.as_deref()) {
        let model_name = model.clone().unwrap_or_else(|| "(none)".into());
        let reason = format!("unapproved model: {model_name}");
        detail.insert(
            "tripwire".into(),
            json!({
                "rule": "unapproved_model",
                "reason": reason,
                "model": model.clone(),
                "key_id": key_id,
                "suspended": mode == Mode::Enforce,
            }),
        );
        if mode == Mode::Enforce {
            if let Err(e) = app.suspend_key(&key_id, &reason, started_ms) {
                tracing::error!(error = %e, key_id, "auto-suspending the key failed to persist");
            }
            app.spawn_key_brakes(&key_id, started_ms);
            app.metrics.count("tripwire_unapproved_model");
            let refusal = api_error(
                endpoint,
                StatusCode::FORBIDDEN,
                "jackline_model_not_allowed",
                "model_not_allowed",
                &format!(
                    "Jackline gateway: {} is not an approved model for this key; the key is suspended.",
                    model_name
                ),
                json!({
                    "run_id": run_id,
                    "key_id": key_id,
                    "model": model.clone(),
                    "reason": reason,
                }),
            );
            hard_refusal = Some(("refused_unapproved_model".into(), refusal));
        } else {
            shadow_tripwire = Some("would_refuse_unapproved_model".into());
        }
    } else if metered && app.config.tripwires.burn_rate_micros_per_minute.is_some() {
        let window_ms = app.config.tripwires.window_ms();
        let total = app.controls.burn_total(&key_id, started_ms, window_ms);
        if app.config.tripwires.burn_exceeded(total) {
            let rate = app
                .config
                .tripwires
                .burn_rate_micros_per_minute
                .unwrap_or_default();
            let reason = burn_reason(total, rate, app.config.tripwires.window_seconds);
            detail.insert(
                "tripwire".into(),
                json!({
                    "rule": "burn_rate",
                    "reason": reason,
                    "window_seconds": app.config.tripwires.window_seconds,
                    "spend_micros": total,
                    "limit_micros_per_minute": rate,
                    "key_id": key_id,
                    "suspended": mode == Mode::Enforce,
                }),
            );
            if mode == Mode::Enforce {
                if let Err(e) = app.suspend_key(&key_id, &reason, started_ms) {
                    tracing::error!(error = %e, key_id, "auto-suspending the key failed to persist");
                }
                app.spawn_key_brakes(&key_id, started_ms);
                app.metrics.count("tripwire_burn_rate");
                let refusal = api_error(
                    endpoint,
                    StatusCode::TOO_MANY_REQUESTS,
                    "jackline_burn_rate_exceeded",
                    "burn_rate_exceeded",
                    &format!("Jackline gateway: {reason}; the key is suspended."),
                    json!({
                        "run_id": run_id,
                        "key_id": key_id,
                        "spend_micros": total,
                        "limit_micros_per_minute": rate,
                        "window_seconds": app.config.tripwires.window_seconds,
                    }),
                );
                hard_refusal = Some(("refused_burn_rate".into(), refusal));
            } else {
                shadow_tripwire = Some("would_refuse_burn_rate".into());
            }
        }
    }
    // `seconds` limits: when this run started, and whether it's past one.
    let run_start = if hard_refusal.is_none()
        && metered
        && !app.budgets.rules().time_limits(&scope).is_empty()
    {
        match app.budgets.run_started(&run_id, started_ms).await {
            Ok(s) => Some(s),
            Err(e) => {
                app.metrics.count("budget_store_error");
                tracing::error!(error = %e, "budget store unavailable");
                if app.config.budget_store.on_error == OnJournalError::Closed {
                    return api_error(
                        endpoint,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "jackline_budget_store_unavailable",
                        "budget_store_unavailable",
                        "Jackline gateway: the budget store can't be reached, so the call wasn't forwarded.",
                        Value::Null,
                    );
                }
                None
            }
        }
    } else {
        None
    };
    let late = run_start.and_then(|s| app.budgets.deadline(&scope, s, started_ms));
    let bound = if hard_refusal.is_some() {
        None
    } else {
        match (&price_key, metered) {
            (Some(k), true) => app
                .config
                .prices
                .book
                .bound(k, input_bound, output_cap, false),
            _ => None,
        }
    };

    let mut delegation_reservation: Option<DelegationReservation> = None;
    if hard_refusal.is_none() {
        if let Some(cap) = &capability {
            if cap.budget.is_some() {
                let usd = bound.unwrap_or(0);
                let tokens = input_bound.saturating_add(output_cap);
                match app
                    .delegation_ledger
                    .reserve(cap, usd, tokens, started_ms)
                    .await
                {
                    Ok(r) => delegation_reservation = r,
                    Err(DelegationError::Completed) => {
                        return api_error(
                            endpoint,
                            StatusCode::FORBIDDEN,
                            "permission_error",
                            "capability_completed",
                            "Jackline gateway: this delegated capability was already completed.",
                            Value::Null,
                        )
                    }
                    Err(DelegationError::Budget(e)) => {
                        return api_error(
                            endpoint,
                            StatusCode::PAYMENT_REQUIRED,
                            "jackline_capability_budget_exceeded",
                            "capability_budget_exceeded",
                            &format!("Jackline gateway: {}", e.describe()),
                            json!({"exceeded": exceeded_json(&e), "capability_id": cap.id}),
                        )
                    }
                    Err(DelegationError::Forbidden) => {
                        return api_error(
                            endpoint,
                            StatusCode::FORBIDDEN,
                            "permission_error",
                            "capability_forbidden",
                            "Jackline gateway: this capability doesn't belong to this key.",
                            Value::Null,
                        )
                    }
                    Err(DelegationError::InUse) => return api_error(
                        endpoint,
                        StatusCode::CONFLICT,
                        "invalid_request_error",
                        "capability_in_use",
                        "Jackline gateway: this delegated capability still has a call in flight.",
                        Value::Null,
                    ),
                    Err(DelegationError::Store(e)) => {
                        return api_error(
                            endpoint,
                            StatusCode::SERVICE_UNAVAILABLE,
                            "jackline_delegation_ledger_unavailable",
                            "delegation_ledger_unavailable",
                            &format!(
                                "Jackline gateway: the delegation ledger can't be reached: {e}."
                            ),
                            Value::Null,
                        )
                    }
                    Err(DelegationError::NotFound) => return api_error(
                        endpoint,
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "server_error",
                        "delegation_error",
                        "Jackline gateway: delegated capability state is missing from the ledger.",
                        Value::Null,
                    ),
                }
            }
        }
    }
    let (mut verdict, mut reservation, refusal): (String, Reservation, Option<Response>) =
        if let Some((v, refusal)) = hard_refusal {
            (v, Reservation::default(), Some(refusal))
        } else if !metered {
            let (r, _) = match app.reserve(endpoint, &scope, 0, started_ms, true).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            ("unmetered".into(), r, None)
        } else if let Some(amount) = bound {
            let shadow = mode == Mode::Shadow;
            let (mut r, mut exceeded) = match app
                .reserve(endpoint, &scope, amount, started_ms, false)
                .await
            {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            // The byte bound is fast but loose. Before refusing on money, count
            // the input with the model's tokenizer, where it's known.
            if exceeded
                .as_ref()
                .is_some_and(|e| e.limit.starts_with("usd"))
            {
                let counted = match (&json_body, &model) {
                    (Some(b), Some(m)) => estimate::input_token_count(m, b),
                    _ => None,
                };
                if let Some(request_tokens) =
                    counted.filter(|t| t.saturating_add(stored_input_bound) < input_bound)
                {
                    let tokens = request_tokens.saturating_add(stored_input_bound);
                    let key = price_key.as_deref().unwrap_or_default();
                    if let Some(tight) =
                        app.config.prices.book.bound(key, tokens, output_cap, false)
                    {
                        input_bound = tokens;
                        detail.insert("input_tokens_counted".into(), json!(request_tokens));
                        if stored_input_bound > 0 {
                            detail.insert("reserved_input_bound".into(), json!(tokens));
                        }
                        (r, exceeded) = match app
                            .reserve(endpoint, &scope, tight, started_ms, false)
                            .await
                        {
                            Ok(v) => v,
                            Err(resp) => return resp,
                        };
                    }
                }
            }
            if exceeded.is_some() && shadow {
                // Shadow forwards the call anyway, so its cost is reserved anyway.
                let amount = r.amount_micros.max(amount_for(
                    &app,
                    price_key.as_deref(),
                    input_bound,
                    output_cap,
                ));
                (r, _) = match app
                    .reserve(endpoint, &scope, amount, started_ms, true)
                    .await
                {
                    Ok(v) => v,
                    Err(resp) => return resp,
                };
            }
            match exceeded.or(late) {
                None => ("ok".into(), r, None),
                Some(e) => {
                    detail.insert("exceeded".into(), exceeded_json(&e));
                    // What this call could have cost: how much a refusal kept from
                    // being spent, at most (for `report`'s saves).
                    let bound = amount_for(&app, price_key.as_deref(), input_bound, output_cap);
                    detail.insert("call_bound_micros".into(), json!(bound));
                    if !e.is_rate() {
                        app.metrics.add_refused_spend(bound, shadow);
                    }
                    let kind = if e.is_rate() { "rate" } else { "budget" };
                    if shadow {
                        (format!("would_refuse_{kind}"), r, None)
                    } else {
                        (
                            format!("refused_{kind}"),
                            r,
                            Some(
                                if !e.is_rate()
                                    && app.config.refusals.budget
                                        == crate::config::BudgetRefusal::Message
                                {
                                    let mut resp = crate::refusal::as_message(
                                        endpoint,
                                        model.as_deref().unwrap_or(""),
                                        &crate::refusal::budget_text(&e),
                                        stream,
                                        &format!(
                                            "jackline_{}",
                                            &blake3::hash(run_id.as_bytes()).to_hex()[..16]
                                        ),
                                    );
                                    let h = resp.headers_mut();
                                    h.insert(
                                        HeaderName::from_static("x-jackline-run"),
                                        header_value(&run_id),
                                    );
                                    h.insert(
                                        HeaderName::from_static("x-jackline-verdict"),
                                        header_value("refused_budget"),
                                    );
                                    resp
                                } else {
                                    budget_refusal(endpoint, &e, &run_id)
                                },
                            ),
                        )
                    }
                }
            }
        } else if mode == Mode::Shadow {
            detail.insert("model".into(), json!(model));
            let (r, _) = match app.reserve(endpoint, &scope, 0, started_ms, true).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            ("would_refuse_unknown_price".into(), r, None)
        } else {
            let (r, _) = match app.reserve(endpoint, &scope, 0, started_ms, true).await {
                Ok(v) => v,
                Err(resp) => return resp,
            };
            let msg = format!(
            "Jackline gateway: no price for model {:?}; add it under [prices] so its cost can be bounded.",
            model.as_deref().unwrap_or("")
        );
            let refusal = api_error(
                endpoint,
                StatusCode::BAD_REQUEST,
                "jackline_unknown_price",
                "unknown_price",
                &msg,
                json!({"run_id": run_id, "model": model}),
            );
            ("refused_unknown_price".into(), r, Some(refusal))
        };
    if let Some(v) = shadow_tripwire {
        if verdict == "ok" {
            verdict = v;
        }
    }
    app.metrics.count(&verdict);

    // Tool and data-flow policy (W4).
    let policy = match (endpoint, &json_body) {
        (
            Endpoint::Responses
            | Endpoint::ChatCompletions
            | Endpoint::Messages
            | Endpoint::Gemini
            | Endpoint::GeminiInteractions
            | Endpoint::Bedrock,
            Some(_),
        ) => {
            match app
                .config
                .policies
                .select(header(&parts.headers, "x-jackline-policy"), &scope)
            {
                Ok(p) => p,
                Err(msg) => {
                    app.budgets.settle(&reservation, 0);
                    return api_error(
                        endpoint,
                        StatusCode::BAD_REQUEST,
                        "invalid_request_error",
                        "unknown_policy",
                        &format!("Jackline gateway: {msg}"),
                        Value::Null,
                    );
                }
            }
        }
        _ => None,
    };
    let mut context_sources: Vec<(String, String)> = Vec::new();
    let labels = match (&policy, &json_body) {
        (Some(p), Some(b)) => {
            // With a shared store, every gateway's view of the run; else this one's.
            let shared = match app.budgets.run_sets(&run_id).await {
                Ok(sets) => sets,
                Err(e) => {
                    app.metrics.count("budget_store_error");
                    tracing::error!(error = %e, "budget store unavailable");
                    if app.config.budget_store.on_error == OnJournalError::Closed {
                        app.budgets.settle(&reservation, 0);
                        return api_error(
                            endpoint,
                            StatusCode::SERVICE_UNAVAILABLE,
                            "jackline_budget_store_unavailable",
                            "budget_store_unavailable",
                            "Jackline gateway: the budget store can't be reached, so the call wasn't forwarded.",
                            Value::Null,
                        );
                    }
                    None
                }
            };
            let mut endorsed = app.journal.endorsed(&run_id).unwrap_or_default();
            if let Some(sets) = &shared {
                endorsed.extend(sets.endorsed.iter().cloned());
            }
            let client: Vec<String> = header(&parts.headers, "x-jackline-labels")
                .map(|h| {
                    h.split(',')
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let seen = if p.strict_history {
                let mut seen = app.journal.seen_calls(&run_id).unwrap_or_default();
                if let Some(sets) = &shared {
                    seen.extend(sets.seen.iter().cloned());
                }
                if let Some(prev) = &previous_chain {
                    seen.extend(prev.output_calls.iter().map(|c| c.call_id.clone()));
                }
                Some(seen)
            } else {
                None
            };
            let stored_names = (!previous_calls.is_empty()).then_some(&previous_calls);
            let found = crate::policy::labelled_with_stored(
                p,
                endpoint,
                b,
                &endorsed,
                &client,
                seen.as_ref(),
                stored_names,
            );
            // Labels stay with the run: a history that drops a result, or is
            // edited, doesn't drop its label. Endorsement removes it. A stored
            // Responses continuation also carries the labels its chain had.
            let mut labels = found.labels;
            let mut new_sources = found.sources;
            for label in &capability_labels {
                labels.insert(label.clone());
                let pair = (
                    format!(
                        "delegation:{}",
                        delegation_id.as_deref().unwrap_or("unknown")
                    ),
                    label.clone(),
                );
                if !new_sources.contains(&pair) {
                    new_sources.push(pair);
                }
            }
            if let Some(prev) = &previous_chain {
                for (source, label) in &prev.labels {
                    if endorsed.contains(source) {
                        continue;
                    }
                    labels.insert(label.clone());
                    let pair = (source.clone(), label.clone());
                    if !new_sources.contains(&pair) {
                        new_sources.push(pair);
                    }
                }
            }
            if p.strict_history && chain_unresolved {
                labels.insert(crate::policy::UNTRUSTED.to_string());
                let pair = (
                    "previous_response".to_string(),
                    crate::policy::UNTRUSTED.to_string(),
                );
                if !new_sources.contains(&pair) {
                    new_sources.push(pair);
                }
            }
            let mut stored = app.journal.run_labels(&run_id).unwrap_or_default();
            if let Some(sets) = &shared {
                stored.extend(sets.labels.iter().cloned());
            }
            let mut all_sources = new_sources.clone();
            for (source, label) in stored {
                if !endorsed.contains(&source) {
                    labels.insert(label.clone());
                    let pair = (source, label);
                    if !all_sources.contains(&pair) {
                        all_sources.push(pair);
                    }
                }
            }
            let members: Vec<String> = new_sources
                .iter()
                .map(|(s, l)| format!("{s}\t{l}"))
                .collect();
            if let Err(e) = app.budgets.add_to_run(&run_id, "labels", &members).await {
                tracing::error!(error = %e, "recording a run's labels in the budget store failed");
            }
            if let Err(e) = app.journal.record_labels(&run_id, &new_sources) {
                app.metrics.count("journal_error");
                tracing::error!(error = %e, "recording a run's labels failed");
            }
            if !found.unmatched.is_empty() {
                detail.insert("unmatched_results".into(), json!(found.unmatched));
            }
            detail.insert("policy".into(), json!(p.name));
            if !labels.is_empty() {
                detail.insert("labels".into(), json!(labels));
            }
            context_sources = all_sources;
            labels
        }
        _ => Default::default(),
    };
    let payloads = app.config.payload_policy(&scope);
    let overhead_us = t0.elapsed().as_micros() as u64;
    let start = Start {
        run_id: run_id.clone(),
        started_ms,
        scope: scope.as_string(),
        endpoint: endpoint.as_str().into(),
        key_id: Some(key_id.clone()),
        model: model.clone(),
        price_key: price_key.clone(),
        stream,
        mode: mode.as_str().into(),
        verdict: verdict.clone(),
        detail: (!detail.is_empty()).then(|| Value::Object(detail).to_string()),
        reserved_micros: reservation.amount_micros,
        input_bound,
        output_cap,
        request_hash: match payloads.mode {
            PayloadMode::None => String::new(),
            _ => blake3::hash(&body).to_hex().to_string(),
        },
        overhead_us,
        payload_mode: payloads.mode.as_str().into(),
    };
    let row_id = match app.journal.start(&start) {
        Ok(id) => Some(id),
        Err(e) => {
            app.metrics.count("journal_error");
            tracing::error!(error = %e, "journal write failed");
            if app.config.on_journal_error == OnJournalError::Closed {
                app.budgets.settle(&reservation, 0);
                return api_error(
                    endpoint,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "jackline_journal_unavailable",
                    "journal_unavailable",
                    "Jackline gateway: the journal can't be written, so the call wasn't forwarded.",
                    json!({"run_id": run_id}),
                );
            }
            None
        }
    };
    if let Some(id) = row_id {
        // Crash recovery rebuilds the same id from the journal row, so a
        // retried settlement is recognized as the same reservation.
        reservation.id = format!("call-{id}");
    }

    // In full mode the request is stored as the provider sees it, redacted
    // before it reaches disk.
    if let (PayloadMode::Full, Some(id)) = (payloads.mode, row_id) {
        app.store_payload(id, "request", &forward_body);
    }

    let mut call = Call {
        app: app.clone(),
        run_id: run_id.clone(),
        row_id,
        payload_mode: payloads.mode,
        capture: Vec::new(),
        policy: policy.map(|p| (p, labels)),
        gate: None,
        reservation,
        delegation_reservation,
        key_id: key_id.clone(),
        scope: scope.as_string(),
        model: model.clone(),
        verdict: verdict.clone(),
        started_ms,
        overhead_us,
        enforce: mode == Mode::Enforce,
        endpoint,
        price_key,
        metered,
        started: t0,
        ttfb: None,
        hasher: blake3::Hasher::new(),
        watcher: if endpoint == Endpoint::Bedrock {
            StreamWatcher::bedrock_stream()
        } else {
            StreamWatcher::new(endpoint)
        },
        json: Vec::new(),
        sse: false,
        status: 0,
        sent: false,
        done: false,
        upstream_host: None,
        tls: None,
        egress: None,
        previous_response_id,
        request_bound,
        input_items_bound,
        output_cap,
        stored_before_bound: stored_input_bound,
        chain_unresolved,
        context_sources,
        response_id: None,
        response_output_calls: Vec::new(),
        response_output_bound: None,
    };

    if let Some(refusal) = refusal {
        call.status = refusal.status().as_u16();
        call.finish(Some(0), "refused before reaching the provider");
        return refusal;
    }
    app.metrics.observe_overhead(t0.elapsed());

    // Forward.
    // Anthropic's API and Bedrock are separate upstreams with their own auth.
    let (base_url, anthropic_key) = match (&app.config.anthropic, &app.anthropic_key) {
        (Some(a), Some(k)) if endpoint == Endpoint::Messages => (a.base_url.as_str(), Some(k)),
        _ if endpoint == Endpoint::Bedrock => (
            app.bedrock
                .as_ref()
                .map(|b| b.base_url.as_str())
                .unwrap_or(""),
            None,
        ),
        _ => (app.config.upstream.base_url.as_str(), None),
    };
    // The client's `key=` is a gateway key; it never goes upstream.
    let query: Vec<&str> = parts
        .uri
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|kv| !kv.is_empty() && !kv.starts_with("key="))
        .collect();
    let query = if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.join("&"))
    };
    let url = match (endpoint, &app.config.gemini) {
        // Gemini's base URL has no version: the path keeps its own.
        (Endpoint::Gemini | Endpoint::GeminiInteractions, Some(g)) => {
            format!("{}{path}{query}", g.base_url.trim_end_matches('/'))
        }
        (Endpoint::Bedrock, _) => format!("{}{path}{query}", base_url.trim_end_matches('/')),
        _ => format!(
            "{}{}{query}",
            base_url.trim_end_matches('/'),
            &path["/v1".len()..]
        ),
    };
    call.upstream_host = reqwest::Url::parse(&url).ok().and_then(|u| {
        let host = u.host_str()?.to_string();
        Some(match u.port() {
            Some(p) => format!("{host}:{p}"),
            None => host,
        })
    });
    let client = if mode == Mode::Shadow {
        &app.shadow_client
    } else {
        &app.client
    };
    let mut upstream = client
        .request(parts.method.clone(), &url)
        .body(forward_body.clone());
    upstream = match (anthropic_key, endpoint) {
        (Some(k), _) => upstream.header("x-api-key", k),
        (None, Endpoint::Gemini | Endpoint::GeminiInteractions) => {
            upstream.header("x-goog-api-key", app.gemini_key.as_deref().unwrap_or(""))
        }
        (None, Endpoint::Bedrock) => {
            let b = app.bedrock.as_ref().expect("checked above");
            let signed = crate::sigv4::sign_post(
                &url,
                &forward_body,
                &b.region,
                "bedrock",
                &crate::sigv4::Credentials {
                    access_key: &b.access_key,
                    secret_key: &b.secret_key,
                    session_token: b.session_token.as_deref(),
                },
                now_ms() / 1000,
            )
            .map_err(|e| e.to_string())
            .unwrap_or_else(|_| crate::sigv4::SignedHeaders {
                x_amz_date: String::new(),
                authorization: String::new(),
                x_amz_security_token: None,
            });
            upstream = upstream
                .header("content-type", "application/json")
                .header("x-amz-date", signed.x_amz_date)
                .header("authorization", signed.authorization);
            if let Some(t) = signed.x_amz_security_token {
                upstream = upstream.header("x-amz-security-token", t);
            }
            upstream
        }
        (None, _) => upstream.bearer_auth(&app.upstream_key),
    };
    for (name, value) in &parts.headers {
        let n = name.as_str();
        if HOP_BY_HOP.contains(&n)
            || n.starts_with("x-jackline-")
            || (endpoint == Endpoint::Bedrock
                && (n.starts_with("x-amz-") || n.starts_with("amz-sdk-") || n == "content-type"))
        {
            continue;
        }
        upstream = upstream.header(name, value);
    }
    let response = match upstream.send().await {
        Ok(r) => r,
        Err(e) => {
            if let Some(refused) = crate::egress::refusal(&e) {
                app.metrics.count("egress_refused_not_pq");
                tracing::warn!(host = ?call.upstream_host, "{refused}; call refused");
                call.tls = Some(refused.tls.clone());
                call.egress = Some("refused_not_pq");
                call.status = 502;
                call.finish(None, &format!("refused: {refused}"));
                return api_error(
                    endpoint,
                    StatusCode::BAD_GATEWAY,
                    "jackline_egress_refused",
                    "egress_not_post_quantum",
                    &format!(
                        "Jackline gateway: {refused}, and [egress] pq = \"enforce\" requires it. Nothing was sent to the provider."
                    ),
                    json!({"run_id": run_id}),
                );
            }
            // Not connected: nothing reached the provider. Otherwise it may have.
            call.sent = !e.is_connect();
            call.status = 502;
            call.finish(None, &format!("upstream error: {e}"));
            return api_error(
                endpoint,
                StatusCode::BAD_GATEWAY,
                "jackline_upstream_error",
                "upstream_error",
                &format!("Jackline gateway: the provider couldn't be reached: {e}"),
                json!({"run_id": run_id}),
            );
        }
    };
    call.sent = true;
    call.tls = app.egress.lookup(response.extensions());
    let egress_verdict = match &call.tls {
        Some(t) if t.pq => "pq",
        Some(_) if app.config.egress.pq == PqMode::Enforce => "would_refuse_not_pq",
        Some(_) => "not_pq",
        None => "unknown",
    };
    call.egress = Some(egress_verdict);
    app.metrics.count(&format!("egress_{egress_verdict}"));
    if egress_verdict != "pq" && app.config.egress.pq != PqMode::Observe {
        tracing::warn!(
            host = ?call.upstream_host,
            tls = ?call.tls,
            "upstream call without post-quantum key exchange"
        );
    }
    call.status = response.status().as_u16();
    call.ttfb = Some(t0.elapsed());
    call.sse = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.starts_with("text/event-stream")
                || v.starts_with("application/vnd.amazon.eventstream")
        });
    if response.status().is_success() {
        if let Some((policy, labels)) = call.policy.take() {
            call.gate = Some(
                crate::toolgate::ToolGate::new(
                    endpoint,
                    policy,
                    labels,
                    mode == Mode::Enforce,
                    call.sse,
                )
                .with_approvals(
                    app.approvals.clone(),
                    &run_id,
                    &scope.as_string(),
                    Some(&key_id),
                )
                .with_receipts(receipt_tools.clone()),
            );
        }
    }

    // What the scope path has left, counting this call at its worst case
    // (`[meter] headers`). A failed read leaves the headers out.
    let remaining = if app.config.meter.headers {
        match app.budgets.remaining(&scope, now_ms(), run_start).await {
            Ok(r) => Some(r),
            Err(e) => {
                tracing::warn!(error = %e, "can't read the remaining budget for the meter headers");
                None
            }
        }
    } else {
        None
    };

    let mut builder = Response::builder().status(response.status().as_u16());
    for (name, value) in response.headers() {
        let n = name.as_str();
        if matches!(
            n,
            "connection" | "transfer-encoding" | "content-length" | "keep-alive"
        ) {
            continue;
        }
        builder = builder.header(name, value);
    }
    builder = builder
        .header(
            HeaderName::from_static("x-jackline-run"),
            header_value(&run_id),
        )
        .header(
            HeaderName::from_static("x-jackline-verdict"),
            header_value(&verdict),
        );
    if let Some(r) = remaining {
        // The scope whose limit is tightest: money first, else steps.
        let tightest = r
            .usd_micros
            .as_ref()
            .or(r.steps.as_ref())
            .map(|(_, s)| s.clone());
        if let Some((left, _)) = &r.usd_micros {
            builder = builder.header(
                HeaderName::from_static("x-jackline-budget-remaining-usd"),
                header_value(&format!("{:.6}", *left as f64 / 1e6)),
            );
        }
        if let Some((left, _)) = &r.steps {
            builder = builder.header(
                HeaderName::from_static("x-jackline-budget-remaining-steps"),
                header_value(&left.to_string()),
            );
        }
        if let Some((left, _)) = &r.seconds {
            builder = builder.header(
                HeaderName::from_static("x-jackline-budget-remaining-seconds"),
                header_value(&left.to_string()),
            );
        }
        if let Some(s) = tightest {
            builder = builder.header(
                HeaderName::from_static("x-jackline-budget-scope"),
                header_value(&s),
            );
        }
    }

    let call = Arc::new(Mutex::new(call));
    let body_stream = Box::pin(response.bytes_stream())
        as std::pin::Pin<Box<dyn futures_util::Stream<Item = reqwest::Result<Bytes>> + Send>>;
    let chunks = futures_util::stream::unfold(
        (Some(body_stream), call.clone(), false),
        |(mut body, call, finished)| async move {
            if finished {
                return None;
            }
            if let Some(stream) = body.as_mut() {
                if let Some(chunk) = stream.next().await {
                    match chunk {
                        Ok(bytes) => {
                            let gate = {
                                let mut c = call.lock().expect("call lock");
                                c.observe(&bytes);
                                c.gate.take()
                            };
                            let out = match gate {
                                Some(mut g) => {
                                    let out = g.feed(&bytes).await;
                                    let mut c = call.lock().expect("call lock");
                                    c.gate = Some(g);
                                    c.sent(&out);
                                    Bytes::from(out)
                                }
                                None => {
                                    call.lock().expect("call lock").sent(&bytes);
                                    bytes
                                }
                            };
                            return Some((Ok(out), (body, call, false)));
                        }
                        Err(e) => {
                            call.lock().expect("call lock").note_error(&e);
                            return Some((Err(e), (body, call, false)));
                        }
                    }
                }
            }
            // The provider's stream ended: flush held tool calls and settle.
            let mut gate = {
                let mut c = call.lock().expect("call lock");
                c.gate.take()
            };
            let tail = match gate.as_mut() {
                Some(g) => Bytes::from(g.finish().await),
                None => Bytes::new(),
            };
            {
                let mut c = call.lock().expect("call lock");
                if let Some(g) = gate {
                    c.gate = Some(g);
                }
                c.sent(&tail);
                c.complete();
            }
            Some((Ok(tail), (None, call, true)))
        },
    )
    .filter(|c| futures_util::future::ready(!matches!(c, Ok(b) if b.is_empty())));
    // If the client goes away, the stream is dropped; `Call`'s Drop settles it.
    builder
        .body(Body::from_stream(chunks))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

/// The worst-case cost for a priced model.
fn amount_for(app: &App, price_key: Option<&str>, input: u64, output: u64) -> u64 {
    price_key
        .and_then(|k| app.config.prices.book.bound(k, input, output, false))
        .unwrap_or(0)
}

fn header_value(s: &str) -> HeaderValue {
    HeaderValue::from_str(s).unwrap_or_else(|_| HeaderValue::from_static("invalid"))
}

fn exceeded_json(e: &Exceeded) -> Value {
    json!({
        "scope": e.scope, "rule": e.rule, "limit": e.limit,
        "limit_value": e.limit_value, "would_be": e.would_be,
    })
}

fn budget_refusal(endpoint: Endpoint, e: &Exceeded, run_id: &str) -> Response {
    let mut extra = exceeded_json(e);
    extra["run_id"] = json!(run_id);
    if e.is_rate() {
        api_error(
            endpoint,
            StatusCode::TOO_MANY_REQUESTS,
            "jackline_rate_limited",
            "rate_limited",
            &format!(
                "Jackline gateway: {}",
                e.describe()
                    .replace("budget exceeded", "rate limit reached")
            ),
            extra,
        )
    } else {
        api_error(
            endpoint,
            StatusCode::PAYMENT_REQUIRED,
            "jackline_budget_exceeded",
            "budget_exceeded",
            &format!("Jackline gateway: {}", e.describe()),
            extra,
        )
    }
}

/// One forwarded call, settled exactly once: when its response ends, or when
/// it is dropped (the client disconnected, or the stream broke).
struct Call {
    app: Arc<App>,
    run_id: String,
    row_id: Option<i64>,
    reservation: Reservation,
    delegation_reservation: Option<DelegationReservation>,
    key_id: String,
    scope: String,
    model: Option<String>,
    verdict: String,
    started_ms: u64,
    overhead_us: u64,
    /// The effective mode of this call: only enforce may auto-suspend.
    enforce: bool,
    endpoint: Endpoint,
    price_key: Option<String>,
    metered: bool,
    started: Instant,
    ttfb: Option<Duration>,
    hasher: blake3::Hasher,
    watcher: StreamWatcher,
    json: Vec<u8>,
    /// The policy and the context labels, if a policy applies.
    policy: Option<(
        Arc<crate::policy::Policy>,
        std::collections::BTreeSet<String>,
    )>,
    gate: Option<crate::toolgate::ToolGate>,
    payload_mode: PayloadMode,
    /// The response as it passed, kept in full mode only.
    capture: Vec<u8>,
    sse: bool,
    status: u16,
    /// The request may have reached the provider.
    sent: bool,
    done: bool,
    /// Where the call went, and over what TLS.
    upstream_host: Option<String>,
    tls: Option<Tls>,
    /// `pq`, `not_pq`, `would_refuse_not_pq`, `refused_not_pq` or `unknown`.
    egress: Option<&'static str>,
    /// Responses API continuation state (see `StoredResponseMeta`).
    previous_response_id: Option<String>,
    request_bound: u64,
    input_items_bound: u64,
    output_cap: u64,
    stored_before_bound: u64,
    chain_unresolved: bool,
    context_sources: Vec<(String, String)>,
    response_id: Option<String>,
    response_output_calls: Vec<(String, String)>,
    response_output_bound: Option<u64>,
}

const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;

impl Call {
    /// What the client receives: hashed, and kept in full payload mode.
    fn sent(&mut self, bytes: &[u8]) {
        self.hasher.update(bytes);
        if self.payload_mode == PayloadMode::Full
            && self.capture.len() + bytes.len() <= MAX_JSON_BYTES
        {
            self.capture.extend_from_slice(bytes);
        }
    }

    /// What the provider sent: read for usage.
    fn observe(&mut self, bytes: &Bytes) {
        if !self.metered {
            return;
        }
        if self.sse {
            self.watcher.feed(bytes);
        } else if self.json.len() + bytes.len() <= MAX_JSON_BYTES {
            self.json.extend_from_slice(bytes);
        }
    }

    fn note_error(&mut self, e: &reqwest::Error) {
        tracing::warn!(error = %e, "upstream stream broke");
    }

    /// The response ended normally.
    fn complete(&mut self) {
        let body = if self.sse {
            None
        } else {
            serde_json::from_slice::<Value>(&self.json).ok()
        };
        if self.endpoint == Endpoint::Responses {
            if self.sse {
                self.response_id = self.watcher.response_id.clone();
                self.response_output_calls = self.watcher.response_output_calls.clone();
                self.response_output_bound = self.watcher.response_output_bound;
            } else if let Some(v) = &body {
                let (id, calls, bound) = estimate::responses_summary(v);
                self.response_id = id;
                self.response_output_calls = calls;
                self.response_output_bound = bound;
            }
        }
        let usage = if self.sse {
            self.watcher.usage.clone()
        } else {
            body.and_then(|v| {
                // Gemini: `usageMetadata`, on the last element when a stream
                // comes back as a JSON array.
                let v = match v {
                    Value::Array(mut a) => a.pop().unwrap_or(Value::Null),
                    v => v,
                };
                v.get("usage").or_else(|| v.get("usageMetadata")).cloned()
            })
        };
        let cost = usage
            .as_ref()
            .and_then(|u| estimate::usage_from(self.endpoint, u))
            .zip(self.price_key.as_ref())
            .and_then(|(u, k)| self.app.config.prices.book.actual(k, &u).map(|c| (c, u)));
        match cost {
            Some((c, u)) => self.finish_with(Some(c), Some(u), false, None),
            None if !self.metered => self.finish_with(None, None, false, None),
            // The provider answered with an error and no usage: not charged.
            None if self.status >= 400 => self.finish_with(Some(0), None, false, None),
            None => self.finish(None, "the provider reported no usage"),
        }
    }

    /// End without usage: charge the reservation if the request may have
    /// reached the provider.
    fn finish(&mut self, cost: Option<u64>, note: &str) {
        match cost {
            Some(c) => self.finish_with(Some(c), None, false, Some(note.into())),
            None if self.sent && self.metered => {
                let r = self.reservation.amount_micros;
                self.finish_with(Some(r), None, true, Some(note.into()))
            }
            None => self.finish_with(
                if self.metered { Some(0) } else { None },
                None,
                false,
                Some(note.into()),
            ),
        }
    }

    fn finish_with(
        &mut self,
        cost: Option<u64>,
        usage: Option<jackline_core::pricing::Usage>,
        estimated: bool,
        note: Option<String>,
    ) {
        if self.done {
            return;
        }
        self.done = true;
        let finished_ms = now_ms();
        self.app
            .budgets
            .settle(&self.reservation, cost.unwrap_or(0));
        if let Some(r) = self.delegation_reservation.take() {
            let actual_tokens = usage.map(|u| {
                u.input_tokens
                    .saturating_add(u.cache_read_tokens)
                    .saturating_add(u.output_tokens)
            });
            let actual_tokens = actual_tokens.or(Some(r.reserved_tokens()));
            r.settle(cost.unwrap_or(0), actual_tokens);
        }
        self.app.metrics.add_cost(cost.unwrap_or(0), estimated);
        self.app
            .note_key_spend(&self.key_id, finished_ms, cost.unwrap_or(0), self.enforce);
        if let Some(t) = self.ttfb {
            self.app.metrics.observe_ttfb(t);
        }
        let Some(id) = self.row_id else { return };
        if self.payload_mode == PayloadMode::Full && !self.capture.is_empty() {
            self.app.store_payload(id, "response", &self.capture);
        }
        let response_id = if self.endpoint == Endpoint::Responses {
            self.response_id.clone()
        } else {
            None
        };
        let response_meta = response_id.as_ref().and_then(|_| {
            let output_bound = self.response_output_bound.unwrap_or(self.output_cap);
            let meta = crate::journal::StoredResponseMeta {
                previous_response_id: self.previous_response_id.clone(),
                request_bound: self.request_bound,
                input_items_bound: self.input_items_bound,
                stored_before_bound: self.stored_before_bound,
                output_bound,
                context_after_bound: self
                    .stored_before_bound
                    .saturating_add(self.input_items_bound)
                    .saturating_add(output_bound),
                output_calls: self
                    .response_output_calls
                    .iter()
                    .map(|(call_id, name)| crate::journal::StoredCall {
                        call_id: call_id.clone(),
                        name: name.clone(),
                    })
                    .collect(),
                labels: self.context_sources.clone(),
                chain_unresolved: self.chain_unresolved,
            };
            serde_json::to_string(&meta).ok()
        });
        let f = Finish {
            finished_ms,
            status: self.status,
            cost_micros: cost,
            estimated,
            input_tokens: usage.map(|u| u.input_tokens + u.cache_read_tokens),
            cached_tokens: usage.map(|u| u.cache_read_tokens),
            output_tokens: usage.map(|u| u.output_tokens),
            ttfb_ms: self.ttfb.map(|t| t.as_millis() as u64),
            response_hash: match self.payload_mode {
                PayloadMode::None => None,
                _ => Some(self.hasher.finalize().to_hex().to_string()),
            },
            note,
            tool_verdict: self.gate.as_ref().and_then(|g| g.verdict()),
            tool_detail: self
                .gate
                .as_ref()
                .filter(|g| !g.findings.is_empty())
                .and_then(|g| serde_json::to_string(&g.findings).ok()),
            upstream_host: self.upstream_host.clone(),
            tls_version: self.tls.as_ref().and_then(|t| t.version.clone()),
            tls_group: self.tls.as_ref().and_then(|t| t.group.clone()),
            egress: self.egress.map(str::to_string),
            response_id,
            response_meta,
        };
        if let Some(v) = &f.tool_verdict {
            self.app.metrics.count(&format!("tool_{v}"));
        }
        // Gateways sharing a budget store learn which tool calls this one
        // sent, for `strict_history`.
        if let Some(g) = &self.gate {
            let ids: Vec<String> = g
                .findings
                .iter()
                .filter(|f| !f.call_id.is_empty())
                .map(|f| f.call_id.clone())
                .collect();
            self.app
                .budgets
                .add_to_run_in_background(&self.run_id, "seen", ids);
        }
        if let Some(otel) = &self.app.otel {
            otel.emit(&crate::otel::CallTelemetry {
                run_id: &self.run_id,
                scope: &self.scope,
                key_id: Some(&self.key_id),
                endpoint: self.endpoint.as_str(),
                model: self.model.as_deref(),
                stream: self.sse,
                mode: if self.enforce { "enforce" } else { "shadow" },
                verdict: &self.verdict,
                status: self.status,
                cost_micros: f.cost_micros,
                input_tokens: f.input_tokens,
                cached_tokens: f.cached_tokens,
                output_tokens: f.output_tokens,
                started_ms: self.started_ms,
                finished_ms: f.finished_ms,
                overhead_us: self.overhead_us,
                ttfb_ms: f.ttfb_ms,
                note: f.note.as_deref(),
                upstream_host: f.upstream_host.as_deref(),
                egress: f.egress.as_deref(),
                tool_verdict: f.tool_verdict.as_deref(),
                tool_detail: f.tool_detail.as_deref(),
            });
        }
        if let Some(alerts) = &self.app.alerts {
            let findings: Vec<Value> = f
                .tool_detail
                .as_deref()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .and_then(|value| value.as_array().cloned())
                .unwrap_or_default();
            let approval_denied = findings.iter().any(|finding| {
                matches!(
                    finding.pointer("/approval/status").and_then(Value::as_str),
                    Some("denied" | "timed_out" | "error")
                )
            });
            let tripwire = matches!(
                self.verdict.as_str(),
                "refused_unapproved_model"
                    | "refused_burn_rate"
                    | "would_refuse_unapproved_model"
                    | "would_refuse_burn_rate"
            );
            let mut events: Vec<&str> = Vec::new();
            if self.verdict.starts_with("refused") {
                events.push("call_refused");
            }
            if matches!(
                f.tool_verdict.as_deref(),
                Some("blocked_tool" | "blocked_flow")
            ) {
                events.push("tool_blocked");
            }
            if approval_denied {
                events.push("approval_denied");
            }
            if tripwire {
                events.push("tripwire");
            }
            if f.egress.as_deref() == Some("refused_not_pq") {
                events.push("egress_refused");
            }
            for event in events {
                alerts.emit(crate::alerts::AlertFacts {
                    event,
                    run_id: &self.run_id,
                    scope: &self.scope,
                    key_id: Some(&self.key_id),
                    endpoint: self.endpoint.as_str(),
                    model: self.model.as_deref(),
                    verdict: &self.verdict,
                    status: f.status,
                    cost_micros: f.cost_micros,
                    input_tokens: f.input_tokens,
                    cached_tokens: f.cached_tokens,
                    output_tokens: f.output_tokens,
                    tool_verdict: f.tool_verdict.as_deref(),
                    tool_detail: f.tool_detail.as_deref(),
                    note: f.note.as_deref(),
                    upstream_host: f.upstream_host.as_deref(),
                    egress: f.egress.as_deref(),
                });
            }
        }
        if let Err(e) = self.app.journal.finish(id, &f) {
            self.app.metrics.count("journal_error");
            tracing::error!(error = %e, "journal write failed");
        }
        tracing::debug!(
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            "call finished"
        );
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if self.sse && self.watcher.usage.is_some() {
            // The usage arrived before the stream was cut: that is the real cost.
            self.complete();
        } else {
            self.finish(
                None,
                "the stream ended early (client disconnected or the provider's stream broke)",
            );
        }
    }
}
