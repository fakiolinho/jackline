//! Optional upstream brake hooks: when the gateway freezes or suspends a key,
//! also trip a provider-side limit or deactivate an upstream API key as
//! defense in depth. Local controls never wait for these calls to succeed.

use std::time::Duration;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::journal::BrakeRow;

fn default_openai_base() -> String {
    "https://api.openai.com/v1".into()
}
fn default_openai_admin_env() -> String {
    "OPENAI_ADMIN_KEY".into()
}
fn default_anthropic_base() -> String {
    "https://api.anthropic.com".into()
}
fn default_anthropic_admin_env() -> String {
    "ANTHROPIC_ADMIN_KEY".into()
}
fn default_anthropic_version() -> String {
    "2026-10-21".into()
}
fn default_threshold_cents() -> u64 {
    1
}
fn default_timeout() -> u64 {
    5
}

/// The `[brakes]` section: optional provider-side hooks.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrakesConfig {
    #[serde(default)]
    pub openai: Option<OpenAiBrakeConfig>,
    #[serde(default)]
    pub anthropic: Option<AnthropicBrakeConfig>,
}

/// `[brakes.openai]`: set a hard project or organization spend limit.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenAiBrakeConfig {
    #[serde(default = "default_openai_base")]
    pub base_url: String,
    #[serde(default = "default_openai_admin_env")]
    pub admin_key_env: String,
    /// The project to limit on a gateway freeze.
    pub project_id: Option<String>,
    /// Limit the whole organization on a gateway freeze instead of a project.
    #[serde(default)]
    pub organization: bool,
    /// Hard limit in cents while braked (OpenAI's minimum is 1).
    #[serde(default = "default_threshold_cents")]
    pub threshold_cents: u64,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    /// Per-gateway-key project limits, tripped when that key is suspended.
    #[serde(default)]
    pub keys: Vec<OpenAiKeyMap>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenAiKeyMap {
    pub gateway_key_id: String,
    pub project_id: String,
}

/// `[brakes.anthropic]`: deactivate an Admin API key.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicBrakeConfig {
    #[serde(default = "default_anthropic_base")]
    pub base_url: String,
    #[serde(default = "default_anthropic_admin_env")]
    pub admin_key_env: String,
    #[serde(default = "default_anthropic_version")]
    pub api_version: String,
    /// The upstream key to deactivate on a gateway freeze.
    pub api_key_id: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    /// Per-gateway-key upstream keys, deactivated when that key is suspended.
    #[serde(default)]
    pub keys: Vec<AnthropicKeyMap>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnthropicKeyMap {
    pub gateway_key_id: String,
    pub api_key_id: String,
}

fn valid_id(name: &str, s: &str) -> Result<()> {
    if s.is_empty()
        || s.len() > 128
        || !s
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        bail!("{name} {s:?} must be 1 to 128 letters, digits, '_', '-' or '.'");
    }
    Ok(())
}

impl BrakesConfig {
    pub fn validate(&self) -> Result<()> {
        if let Some(o) = &self.openai {
            if !o.base_url.starts_with("http://") && !o.base_url.starts_with("https://") {
                bail!("brakes.openai.base_url must start with http:// or https://");
            }
            if o.admin_key_env.trim().is_empty() {
                bail!("brakes.openai.admin_key_env must not be empty");
            }
            if o.threshold_cents == 0 {
                bail!("brakes.openai.threshold_cents must be at least 1");
            }
            if o.timeout_seconds == 0 {
                bail!("brakes.openai.timeout_seconds must be at least 1");
            }
            if o.organization && o.project_id.is_some() {
                bail!("brakes.openai sets both project_id and organization = true");
            }
            if let Some(p) = &o.project_id {
                valid_id("brakes.openai.project_id", p)?;
            }
            let mut seen = std::collections::BTreeSet::new();
            for k in &o.keys {
                valid_id("brakes.openai.keys.gateway_key_id", &k.gateway_key_id)?;
                valid_id("brakes.openai.keys.project_id", &k.project_id)?;
                if !seen.insert(k.gateway_key_id.as_str()) {
                    bail!(
                        "brakes.openai.keys has more than one entry for gateway_key_id {}",
                        k.gateway_key_id
                    );
                }
            }
            if o.project_id.is_none() && !o.organization && o.keys.is_empty() {
                bail!("brakes.openai needs a project_id, organization = true, or at least one [[brakes.openai.keys]] entry");
            }
        }
        if let Some(a) = &self.anthropic {
            if !a.base_url.starts_with("http://") && !a.base_url.starts_with("https://") {
                bail!("brakes.anthropic.base_url must start with http:// or https://");
            }
            if a.admin_key_env.trim().is_empty() {
                bail!("brakes.anthropic.admin_key_env must not be empty");
            }
            if a.api_version.trim().is_empty() {
                bail!("brakes.anthropic.api_version must not be empty");
            }
            if a.timeout_seconds == 0 {
                bail!("brakes.anthropic.timeout_seconds must be at least 1");
            }
            if let Some(id) = &a.api_key_id {
                valid_id("brakes.anthropic.api_key_id", id)?;
            }
            let mut seen = std::collections::BTreeSet::new();
            for k in &a.keys {
                valid_id("brakes.anthropic.keys.gateway_key_id", &k.gateway_key_id)?;
                valid_id("brakes.anthropic.keys.api_key_id", &k.api_key_id)?;
                if !seen.insert(k.gateway_key_id.as_str()) {
                    bail!(
                        "brakes.anthropic.keys has more than one entry for gateway_key_id {}",
                        k.gateway_key_id
                    );
                }
            }
            if a.api_key_id.is_none() && a.keys.is_empty() {
                bail!("brakes.anthropic needs an api_key_id or at least one [[brakes.anthropic.keys]] entry");
            }
        }
        Ok(())
    }
}

/// A provider-side resource the gateway can brake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrakeTarget {
    OpenAi { project_id: Option<String> },
    Anthropic { api_key_id: String },
}

impl BrakeTarget {
    pub fn provider(&self) -> &'static str {
        match self {
            BrakeTarget::OpenAi { .. } => "openai",
            BrakeTarget::Anthropic { .. } => "anthropic",
        }
    }

    pub fn id(&self) -> String {
        match self {
            BrakeTarget::OpenAi { project_id } => {
                project_id.clone().unwrap_or_else(|| "organization".into())
            }
            BrakeTarget::Anthropic { api_key_id } => api_key_id.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OpenAiBrake {
    base_url: String,
    admin_key: String,
    project_id: Option<String>,
    organization: bool,
    threshold_cents: u64,
    timeout: Duration,
    keys: Vec<OpenAiKeyMap>,
}

#[derive(Debug, Clone)]
pub struct AnthropicBrake {
    base_url: String,
    admin_key: String,
    api_version: String,
    api_key_id: Option<String>,
    timeout: Duration,
    keys: Vec<AnthropicKeyMap>,
}

/// The configured upstream brake hooks, with their admin keys loaded.
#[derive(Debug, Clone)]
pub struct UpstreamBrakes {
    openai: Option<OpenAiBrake>,
    anthropic: Option<AnthropicBrake>,
}

/// What an upstream trip did.
#[derive(Debug, Clone)]
pub enum TripResult {
    /// A change was made; `previous` is what restore needs (`None`: unknown).
    Applied { previous: Option<Value> },
    /// The upstream resource was already at or beyond the brake.
    AlreadySafe { detail: String },
}

/// One upstream brake call's result, for the admin API and logs.
#[derive(Debug, Clone, Serialize)]
pub struct BrakeOutcome {
    pub provider: String,
    pub target: String,
    /// `trip` or `restore`.
    pub action: String,
    pub source: Option<String>,
    pub ok: bool,
    pub detail: String,
}

impl UpstreamBrakes {
    /// Load the admin keys from the environment; a configured hook needs its key.
    pub fn load(config: &BrakesConfig) -> Result<Option<Self>> {
        if config.openai.is_none() && config.anthropic.is_none() {
            return Ok(None);
        }
        let openai = match &config.openai {
            Some(o) => {
                let admin_key = std::env::var(&o.admin_key_env)
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "the OpenAI brake key isn't set: export {}",
                            o.admin_key_env
                        )
                    })?
                    .trim()
                    .to_string();
                if admin_key.is_empty() {
                    anyhow::bail!("the OpenAI brake key is empty: export {}", o.admin_key_env);
                }
                Some(OpenAiBrake {
                    base_url: o.base_url.trim_end_matches('/').to_string(),
                    admin_key,
                    project_id: o.project_id.clone(),
                    organization: o.organization,
                    threshold_cents: o.threshold_cents,
                    timeout: Duration::from_secs(o.timeout_seconds),
                    keys: o.keys.clone(),
                })
            }
            None => None,
        };
        let anthropic = match &config.anthropic {
            Some(a) => {
                let admin_key = std::env::var(&a.admin_key_env)
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "the Anthropic brake key isn't set: export {}",
                            a.admin_key_env
                        )
                    })?
                    .trim()
                    .to_string();
                if admin_key.is_empty() {
                    anyhow::bail!(
                        "the Anthropic brake key is empty: export {}",
                        a.admin_key_env
                    );
                }
                Some(AnthropicBrake {
                    base_url: a.base_url.trim_end_matches('/').to_string(),
                    admin_key,
                    api_version: a.api_version.clone(),
                    api_key_id: a.api_key_id.clone(),
                    timeout: Duration::from_secs(a.timeout_seconds),
                    keys: a.keys.clone(),
                })
            }
            None => None,
        };
        Ok(Some(UpstreamBrakes { openai, anthropic }))
    }

    /// Every target to brake when the whole gateway is frozen.
    pub fn freeze_targets(&self) -> Vec<BrakeTarget> {
        let mut out = Vec::new();
        if let Some(o) = &self.openai {
            if let Some(project_id) = &o.project_id {
                push_unique(
                    &mut out,
                    BrakeTarget::OpenAi {
                        project_id: Some(project_id.clone()),
                    },
                );
            } else if o.organization {
                push_unique(&mut out, BrakeTarget::OpenAi { project_id: None });
            }
            for k in &o.keys {
                push_unique(
                    &mut out,
                    BrakeTarget::OpenAi {
                        project_id: Some(k.project_id.clone()),
                    },
                );
            }
        }
        if let Some(a) = &self.anthropic {
            if let Some(api_key_id) = &a.api_key_id {
                push_unique(
                    &mut out,
                    BrakeTarget::Anthropic {
                        api_key_id: api_key_id.clone(),
                    },
                );
            }
            for k in &a.keys {
                push_unique(
                    &mut out,
                    BrakeTarget::Anthropic {
                        api_key_id: k.api_key_id.clone(),
                    },
                );
            }
        }
        out
    }

    /// The targets mapped to one gateway key.
    pub fn key_targets(&self, gateway_key_id: &str) -> Vec<BrakeTarget> {
        let mut out = Vec::new();
        if let Some(o) = &self.openai {
            for k in &o.keys {
                if k.gateway_key_id == gateway_key_id {
                    push_unique(
                        &mut out,
                        BrakeTarget::OpenAi {
                            project_id: Some(k.project_id.clone()),
                        },
                    );
                }
            }
        }
        if let Some(a) = &self.anthropic {
            for k in &a.keys {
                if k.gateway_key_id == gateway_key_id {
                    push_unique(
                        &mut out,
                        BrakeTarget::Anthropic {
                            api_key_id: k.api_key_id.clone(),
                        },
                    );
                }
            }
        }
        out
    }

    pub fn has_key_targets(&self, gateway_key_id: &str) -> bool {
        !self.key_targets(gateway_key_id).is_empty()
    }

    /// Trip one upstream target.
    pub async fn trip(
        &self,
        client: &reqwest::Client,
        target: &BrakeTarget,
    ) -> std::result::Result<TripResult, String> {
        match target {
            BrakeTarget::OpenAi { project_id } => {
                let hook = self
                    .openai
                    .as_ref()
                    .ok_or_else(|| "no [brakes.openai] hook is configured".to_string())?;
                hook.trip(client, project_id.as_deref()).await
            }
            BrakeTarget::Anthropic { api_key_id } => {
                let hook = self
                    .anthropic
                    .as_ref()
                    .ok_or_else(|| "no [brakes.anthropic] hook is configured".to_string())?;
                hook.trip(client, api_key_id).await
            }
        }
    }

    /// Restore one upstream target to its saved state.
    pub async fn restore(
        &self,
        client: &reqwest::Client,
        target: &BrakeTarget,
        previous: Option<&Value>,
    ) -> std::result::Result<String, String> {
        match target {
            BrakeTarget::OpenAi { project_id } => {
                let hook = self
                    .openai
                    .as_ref()
                    .ok_or_else(|| "no [brakes.openai] hook is configured".to_string())?;
                hook.restore(client, project_id.as_deref(), previous).await
            }
            BrakeTarget::Anthropic { api_key_id } => {
                let hook = self
                    .anthropic
                    .as_ref()
                    .ok_or_else(|| "no [brakes.anthropic] hook is configured".to_string())?;
                hook.restore(client, api_key_id, previous).await
            }
        }
    }
}

fn push_unique(out: &mut Vec<BrakeTarget>, target: BrakeTarget) {
    if !out.contains(&target) {
        out.push(target);
    }
}

fn spend_limit_path(project_id: Option<&str>) -> String {
    match project_id {
        Some(p) => format!("/organization/projects/{p}/spend_limit"),
        None => "/organization/spend_limit".into(),
    }
}

fn body_snippet(body: &str) -> String {
    body.chars().take(300).collect()
}

async fn response_text(resp: reqwest::Response) -> String {
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    format!("HTTP {status}: {}", body_snippet(&body))
}

impl OpenAiBrake {
    async fn trip(
        &self,
        client: &reqwest::Client,
        project_id: Option<&str>,
    ) -> std::result::Result<TripResult, String> {
        let url = format!("{}{}", self.base_url, spend_limit_path(project_id));
        let get = client
            .get(&url)
            .bearer_auth(&self.admin_key)
            .timeout(self.timeout)
            .send()
            .await;
        // `previous` is what restore needs; absent/unknown are distinct.
        let (previous, previous_threshold) = match get {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().await.map_err(|e| e.to_string())?;
                let v: Value = serde_json::from_str(&text)
                    .map_err(|e| format!("OpenAI spend-limit read returned invalid JSON: {e}"))?;
                match v.get("threshold_amount").and_then(Value::as_u64) {
                    Some(n) => (Some(json!({"threshold_amount": n})), Some(n)),
                    None => (None, None),
                }
            }
            Ok(resp) if resp.status() == reqwest::StatusCode::NOT_FOUND => {
                (Some(json!({"absent": true})), None)
            }
            Ok(resp) => {
                tracing::warn!(
                    status = %resp.status(),
                    "reading the current OpenAI spend limit failed; tripping it anyway"
                );
                (None, None)
            }
            Err(e) => {
                tracing::warn!(error = %e, "reading the current OpenAI spend limit failed; tripping it anyway");
                (None, None)
            }
        };
        if let Some(current) = previous_threshold {
            if current <= self.threshold_cents {
                return Ok(TripResult::AlreadySafe {
                    detail: format!(
                        "OpenAI spend limit is already {} cents (brake threshold {} cents)",
                        current, self.threshold_cents
                    ),
                });
            }
        }
        let threshold = match previous_threshold {
            Some(current) => current.min(self.threshold_cents),
            None => self.threshold_cents,
        };
        let body = json!({
            "threshold_amount": threshold,
            "currency": "USD",
            "interval": "month"
        });
        let resp = client
            .post(&url)
            .bearer_auth(&self.admin_key)
            .header("content-type", "application/json")
            .timeout(self.timeout)
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| format!("OpenAI spend-limit update failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "OpenAI spend-limit update failed: {}",
                response_text(resp).await
            ));
        }
        Ok(TripResult::Applied { previous })
    }

    async fn restore(
        &self,
        client: &reqwest::Client,
        project_id: Option<&str>,
        previous: Option<&Value>,
    ) -> std::result::Result<String, String> {
        let Some(previous) = previous else {
            return Err("the previous OpenAI spend limit is unknown; restore it in the provider dashboard, then unfreeze again".into());
        };
        let url = format!("{}{}", self.base_url, spend_limit_path(project_id));
        if previous.get("absent").and_then(Value::as_bool) == Some(true) {
            let resp = client
                .delete(&url)
                .bearer_auth(&self.admin_key)
                .timeout(self.timeout)
                .send()
                .await
                .map_err(|e| format!("OpenAI spend-limit delete failed: {e}"))?;
            if !resp.status().is_success() && resp.status() != reqwest::StatusCode::NOT_FOUND {
                return Err(format!(
                    "OpenAI spend-limit delete failed: {}",
                    response_text(resp).await
                ));
            }
            return Ok("removed the temporary OpenAI spend limit".into());
        }
        let Some(threshold) = previous.get("threshold_amount").and_then(Value::as_u64) else {
            return Err("the saved OpenAI spend limit is unrecognized; restore it manually".into());
        };
        let body = json!({
            "threshold_amount": threshold,
            "currency": "USD",
            "interval": "month"
        });
        let resp = client
            .post(&url)
            .bearer_auth(&self.admin_key)
            .header("content-type", "application/json")
            .timeout(self.timeout)
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| format!("OpenAI spend-limit restore failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "OpenAI spend-limit restore failed: {}",
                response_text(resp).await
            ));
        }
        Ok(format!(
            "restored the OpenAI spend limit to {threshold} cents"
        ))
    }
}

impl AnthropicBrake {
    fn key_url(&self, api_key_id: &str) -> String {
        format!("{}/v1/organizations/api_keys/{}", self.base_url, api_key_id)
    }

    async fn trip(
        &self,
        client: &reqwest::Client,
        api_key_id: &str,
    ) -> std::result::Result<TripResult, String> {
        let url = self.key_url(api_key_id);
        let get = client
            .get(&url)
            .bearer_auth(&self.admin_key)
            .header("anthropic-version", &self.api_version)
            .timeout(self.timeout)
            .send()
            .await;
        let (previous, current_status) = match get {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().await.map_err(|e| e.to_string())?;
                let v: Value = serde_json::from_str(&text)
                    .map_err(|e| format!("Anthropic API-key read returned invalid JSON: {e}"))?;
                let status = v.get("status").and_then(Value::as_str).map(str::to_string);
                (status.clone().map(|s| json!({"status": s})), status)
            }
            Ok(resp) => {
                tracing::warn!(
                    status = %resp.status(),
                    "reading the current Anthropic API key failed; deactivating it anyway"
                );
                (None, None)
            }
            Err(e) => {
                tracing::warn!(error = %e, "reading the current Anthropic API key failed; deactivating it anyway");
                (None, None)
            }
        };
        if let Some(status) = current_status {
            if status != "active" {
                return Ok(TripResult::AlreadySafe {
                    detail: format!("Anthropic API key {api_key_id} is already {status}"),
                });
            }
        }
        let resp = client
            .post(&url)
            .bearer_auth(&self.admin_key)
            .header("anthropic-version", &self.api_version)
            .header("content-type", "application/json")
            .timeout(self.timeout)
            .body(json!({"status": "inactive"}).to_string())
            .send()
            .await
            .map_err(|e| format!("Anthropic API-key deactivation failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "Anthropic API-key deactivation failed: {}",
                response_text(resp).await
            ));
        }
        Ok(TripResult::Applied { previous })
    }

    async fn restore(
        &self,
        client: &reqwest::Client,
        api_key_id: &str,
        previous: Option<&Value>,
    ) -> std::result::Result<String, String> {
        let Some(previous) = previous else {
            return Err("the previous Anthropic API-key status is unknown; restore it in the provider console, then try again".into());
        };
        let status = previous
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                "the saved Anthropic API-key status is unrecognized; restore it manually"
                    .to_string()
            })?;
        let url = self.key_url(api_key_id);
        let resp = client
            .post(&url)
            .bearer_auth(&self.admin_key)
            .header("anthropic-version", &self.api_version)
            .header("content-type", "application/json")
            .timeout(self.timeout)
            .body(json!({"status": status}).to_string())
            .send()
            .await
            .map_err(|e| format!("Anthropic API-key restore failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "Anthropic API-key restore failed: {}",
                response_text(resp).await
            ));
        }
        Ok(format!(
            "restored Anthropic API key {api_key_id} to {status}"
        ))
    }
}

/// App-facing helper methods, kept here so the server module stays smaller.
impl crate::server::App {
    pub(crate) async fn trip_freeze_brakes(&self, at_ms: u64) -> Vec<BrakeOutcome> {
        let targets = match &self.brakes {
            Some(b) => b.freeze_targets(),
            None => return Vec::new(),
        };
        let _guard = self.brake_lock.lock().await;
        let mut outcomes = Vec::new();
        for target in targets {
            self.trip_target(&target, "freeze", at_ms, &mut outcomes)
                .await;
        }
        self.record_brake_outcomes(&outcomes);
        outcomes
    }

    pub(crate) async fn restore_freeze_brakes(&self) -> Vec<BrakeOutcome> {
        let targets = match &self.brakes {
            Some(b) => b.freeze_targets(),
            None => return Vec::new(),
        };
        let _guard = self.brake_lock.lock().await;
        let mut outcomes = Vec::new();
        for target in targets {
            self.restore_target(&target, "freeze", &mut outcomes).await;
        }
        self.record_brake_outcomes(&outcomes);
        outcomes
    }

    pub(crate) async fn trip_key_brakes(&self, key_id: &str, at_ms: u64) -> Vec<BrakeOutcome> {
        let targets = match &self.brakes {
            Some(b) => b.key_targets(key_id),
            None => return Vec::new(),
        };
        let source = format!("key:{key_id}");
        let _guard = self.brake_lock.lock().await;
        let mut outcomes = Vec::new();
        for target in targets {
            self.trip_target(&target, &source, at_ms, &mut outcomes)
                .await;
        }
        self.record_brake_outcomes(&outcomes);
        outcomes
    }

    pub(crate) async fn restore_key_brakes(&self, key_id: &str) -> Vec<BrakeOutcome> {
        let targets = match &self.brakes {
            Some(b) => b.key_targets(key_id),
            None => return Vec::new(),
        };
        let source = format!("key:{key_id}");
        let _guard = self.brake_lock.lock().await;
        let mut outcomes = Vec::new();
        for target in targets {
            self.restore_target(&target, &source, &mut outcomes).await;
        }
        self.record_brake_outcomes(&outcomes);
        outcomes
    }

    /// Run per-key upstream brakes in the background after an automatic
    /// suspension; the local suspension has already taken effect.
    pub(crate) fn spawn_key_brakes(self: &std::sync::Arc<Self>, key_id: &str, at_ms: u64) {
        let has_targets = self
            .brakes
            .as_ref()
            .is_some_and(|b| b.has_key_targets(key_id));
        if !has_targets {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let app = self.clone();
            let key_id = key_id.to_string();
            handle.spawn(async move {
                let outcomes = app.trip_key_brakes(&key_id, at_ms).await;
                for o in outcomes {
                    if o.ok {
                        tracing::info!(
                            provider = %o.provider,
                            target = %o.target,
                            detail = %o.detail,
                            "upstream brake applied"
                        );
                    } else {
                        tracing::error!(
                            provider = %o.provider,
                            target = %o.target,
                            detail = %o.detail,
                            "upstream brake failed"
                        );
                    }
                }
            });
        }
    }

    pub(crate) fn record_brake_outcomes(&self, outcomes: &[BrakeOutcome]) {
        if outcomes.is_empty() {
            return;
        }
        for o in outcomes {
            self.metrics.count(&format!(
                "brake_{}_{}_{}",
                o.provider,
                o.action,
                if o.ok { "ok" } else { "error" }
            ));
            if !o.ok {
                tracing::warn!(
                    provider = %o.provider,
                    target = %o.target,
                    action = %o.action,
                    detail = %o.detail,
                    "upstream brake call failed"
                );
            }
        }
        let mut log = self.brake_results.lock().expect("brake results lock");
        log.extend(outcomes.iter().cloned());
        let len = log.len();
        if len > 20 {
            log.drain(..len - 20);
        }
    }

    async fn trip_target(
        &self,
        target: &BrakeTarget,
        source: &str,
        at_ms: u64,
        outcomes: &mut Vec<BrakeOutcome>,
    ) {
        let Some(brakes) = &self.brakes else {
            return;
        };
        let provider = target.provider().to_string();
        let target_id = target.id();
        let existing = match self.journal.brake(&provider, &target_id) {
            Ok(v) => v,
            Err(e) => {
                outcomes.push(BrakeOutcome {
                    provider,
                    target: target_id,
                    action: "trip".into(),
                    source: Some(source.into()),
                    ok: false,
                    detail: format!("reading brake state failed: {e}"),
                });
                return;
            }
        };
        if let Some(mut row) = existing {
            let before = row.sources.len();
            if !row.sources.iter().any(|s| s == source) {
                row.sources.push(source.to_string());
            }
            if row.sources.len() != before {
                if let Err(e) = self.journal.save_brake(&row) {
                    outcomes.push(BrakeOutcome {
                        provider: provider.clone(),
                        target: target_id.clone(),
                        action: "trip".into(),
                        source: Some(source.into()),
                        ok: false,
                        detail: format!("saving brake state failed: {e}"),
                    });
                    return;
                }
            }
            outcomes.push(BrakeOutcome {
                provider,
                target: target_id,
                action: "trip".into(),
                source: Some(source.into()),
                ok: true,
                detail: "already applied; added this hold".into(),
            });
            return;
        }
        match brakes.trip(&self.brake_client, target).await {
            Ok(TripResult::Applied { previous }) => {
                let row = BrakeRow {
                    provider: provider.clone(),
                    target: target_id.clone(),
                    previous,
                    sources: vec![source.to_string()],
                    applied_ms: at_ms,
                };
                if let Err(e) = self.journal.save_brake(&row) {
                    outcomes.push(BrakeOutcome {
                        provider,
                        target: target_id,
                        action: "trip".into(),
                        source: Some(source.into()),
                        ok: false,
                        detail: format!(
                            "the upstream brake was applied, but saving its restore state failed: {e}"
                        ),
                    });
                    return;
                }
                outcomes.push(BrakeOutcome {
                    provider,
                    target: target_id,
                    action: "trip".into(),
                    source: Some(source.into()),
                    ok: true,
                    detail: "applied".into(),
                });
            }
            Ok(TripResult::AlreadySafe { detail }) => {
                outcomes.push(BrakeOutcome {
                    provider,
                    target: target_id,
                    action: "trip".into(),
                    source: Some(source.into()),
                    ok: true,
                    detail,
                });
            }
            Err(detail) => outcomes.push(BrakeOutcome {
                provider,
                target: target_id,
                action: "trip".into(),
                source: Some(source.into()),
                ok: false,
                detail,
            }),
        }
    }

    async fn restore_target(
        &self,
        target: &BrakeTarget,
        source: &str,
        outcomes: &mut Vec<BrakeOutcome>,
    ) {
        let Some(brakes) = &self.brakes else {
            return;
        };
        let provider = target.provider().to_string();
        let target_id = target.id();
        let mut row = match self.journal.brake(&provider, &target_id) {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(e) => {
                outcomes.push(BrakeOutcome {
                    provider,
                    target: target_id,
                    action: "restore".into(),
                    source: Some(source.into()),
                    ok: false,
                    detail: format!("reading brake state failed: {e}"),
                });
                return;
            }
        };
        let before = row.sources.len();
        row.sources.retain(|s| s != source);
        if row.sources.len() == before {
            // This source didn't hold the brake; leave it untouched.
            return;
        }
        if !row.sources.is_empty() {
            if let Err(e) = self.journal.save_brake(&row) {
                outcomes.push(BrakeOutcome {
                    provider,
                    target: target_id,
                    action: "restore".into(),
                    source: Some(source.into()),
                    ok: false,
                    detail: format!("saving brake state failed: {e}"),
                });
                return;
            }
            outcomes.push(BrakeOutcome {
                provider,
                target: target_id,
                action: "restore".into(),
                source: Some(source.into()),
                ok: true,
                detail: format!(
                    "upstream brake stays active; still held by {}",
                    row.sources.join(", ")
                ),
            });
            return;
        }
        if row.previous.is_none() {
            let detail = format!(
                "the previous provider setting for {} {} is unknown; restore it manually in the provider dashboard",
                provider, target_id
            );
            if let Err(e) = self.journal.delete_brake(&provider, &target_id) {
                outcomes.push(BrakeOutcome {
                    provider,
                    target: target_id,
                    action: "restore".into(),
                    source: Some(source.into()),
                    ok: false,
                    detail: format!("{detail}; clearing the local brake state failed: {e}"),
                });
                return;
            }
            outcomes.push(BrakeOutcome {
                provider,
                target: target_id,
                action: "restore".into(),
                source: Some(source.into()),
                ok: false,
                detail,
            });
            return;
        }
        match brakes
            .restore(&self.brake_client, target, row.previous.as_ref())
            .await
        {
            Ok(detail) => {
                if let Err(e) = self.journal.delete_brake(&provider, &target_id) {
                    outcomes.push(BrakeOutcome {
                        provider,
                        target: target_id,
                        action: "restore".into(),
                        source: Some(source.into()),
                        ok: false,
                        detail: format!(
                            "the upstream brake was restored, but clearing its state failed: {e}"
                        ),
                    });
                    return;
                }
                outcomes.push(BrakeOutcome {
                    provider,
                    target: target_id,
                    action: "restore".into(),
                    source: Some(source.into()),
                    ok: true,
                    detail,
                });
            }
            Err(detail) => outcomes.push(BrakeOutcome {
                provider,
                target: target_id,
                action: "restore".into(),
                source: Some(source.into()),
                ok: false,
                detail,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brake_config_needs_a_target_and_valid_ids() {
        let ok: BrakesConfig = toml::from_str(
            r#"
            [openai]
            project_id = "proj_abc"
            [anthropic]
            api_key_id = "apikey_abc"
            "#,
        )
        .unwrap();
        assert!(ok.validate().is_ok());

        let none: BrakesConfig = toml::from_str("[openai]\nthreshold_cents = 5\n").unwrap();
        assert!(none.validate().is_err());

        let org: BrakesConfig = toml::from_str("[openai]\norganization = true\n").unwrap();
        assert!(org.validate().is_ok());
        let both: BrakesConfig =
            toml::from_str("[openai]\norganization = true\nproject_id = \"proj_a\"\n").unwrap();
        assert!(both.validate().is_err());

        let bad: BrakesConfig = toml::from_str(
            r#"
            [anthropic]
            api_key_id = "bad/id"
            "#,
        )
        .unwrap();
        assert!(bad.validate().is_err());

        let zero: BrakesConfig = toml::from_str(
            r#"
            [openai]
            project_id = "proj_abc"
            threshold_cents = 0
            "#,
        )
        .unwrap();
        assert!(zero.validate().is_err());
    }
}
