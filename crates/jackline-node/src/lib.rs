//! Node.js binding for the Jackline kernel (the `jackline` npm package).
//!
//! Thin by design, like `jackline-py`: it converts values and errors. Every
//! decision is made in `jackline-core`. Method names mirror the Python binding
//! one to one (in camelCase); Python's keyword arguments become an options
//! object. Values cross the boundary as JSON through napi's `serde-json`
//! feature, with one fix-up for numbers (see [`normalize_in`]).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jackline_core::entry::{
    BudgetConfig, Constraint, CostVector, LabelSpec, Limits, Policy, Readers, Refusal,
};
use jackline_core::kernel::{
    AccountStatus, ApprovalDecision, ArgSource, CostRequest, InputRef, Narrowing,
};
use jackline_core::pricing::{Price, PriceBook, Usage};
use jackline_core::CallIdentity;
use jackline_core::{
    canonical::hex, EffectClass, EffectRequest, Kernel as CoreKernel, KernelError, Outcome,
    Proposal, Replayed,
};
use jackline_journal::SqliteStore;
use napi::Error;
use napi_derive::napi;
use serde_json::{json, Number, Value};

/// Errors carry a stable `code` the TypeScript host maps to its error classes.
type Result<T> = napi::Result<T, String>;

/// The largest integer a JS number holds exactly (2^53 - 1).
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn err(code: &str, reason: impl ToString) -> Error<String> {
    Error::new(code.to_string(), reason)
}

fn invalid(reason: impl ToString) -> Error<String> {
    err("JACKLINE_INVALID", reason)
}

fn refusal_json(r: &Refusal) -> Value {
    let mut v = serde_json::to_value(r).expect("refusals serialize");
    v["model_message"] = Value::String(jackline_core::kernel::model_message(&r.code).into());
    v
}

fn to_js_err(e: KernelError) -> Error<String> {
    let msg = e.to_string();
    let code = match e {
        KernelError::Divergence(_) => "JACKLINE_DIVERGENCE",
        KernelError::RunExists(_) => "JACKLINE_RUN_EXISTS",
        KernelError::RunNotFound(_) => "JACKLINE_RUN_NOT_FOUND",
        KernelError::ChainBroken { .. } | KernelError::Tampered(_) => "JACKLINE_JOURNAL_TAMPERED",
        KernelError::CodeChanged { .. } => "JACKLINE_CODE_CHANGED",
        KernelError::RunFinished(..) => "JACKLINE_RUN_FINISHED",
        KernelError::InvalidExtraction(_) => "JACKLINE_INVALID",
        // The reason is the refusal as JSON, so the host can rebuild it exactly.
        KernelError::Refused(r) => return err("JACKLINE_REFUSED", refusal_json(&r)),
        _ => "JACKLINE_ERROR",
    };
    err(code, msg)
}

// ---------------------------------------------------------------- numbers

/// JS has one number type; canonical CBOR distinguishes integers from floats.
/// The rule: a number with no fractional part whose magnitude is at most
/// 2^53 - 1 is an integer; every other number is a 64-bit float. napi's own
/// conversion makes integers outside the 32-bit range floats, so this fixes
/// those up. NaN and infinities never reach here (napi refuses them).
fn normalize_in(v: Value) -> Value {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(f)
                if !n.is_i64()
                    && !n.is_u64()
                    && f.fract() == 0.0
                    && f.abs() <= MAX_SAFE_INTEGER =>
            {
                Value::Number(Number::from(f as i64))
            }
            _ => Value::Number(n),
        },
        Value::Array(items) => Value::Array(items.into_iter().map(normalize_in).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, normalize_in(v))).collect())
        }
        other => other,
    }
}

/// Integers a JS number can't hold exactly become floats, rather than BigInts.
fn normalize_out(v: Value) -> Value {
    match v {
        Value::Number(n) if n.is_i64() || n.is_u64() => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.abs() > MAX_SAFE_INTEGER {
                Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            } else {
                Value::Number(n)
            }
        }
        Value::Array(items) => Value::Array(items.into_iter().map(normalize_out).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, normalize_out(v)))
                .collect(),
        ),
        other => other,
    }
}

fn ms(x: Option<f64>) -> u64 {
    x.filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v as u64)
        .unwrap_or(0)
}

fn id(x: i64, what: &str) -> Result<u64> {
    u64::try_from(x).map_err(|_| invalid(format!("{what} must be a non-negative integer")))
}

// ---------------------------------------------------------------- JSON helpers (as in jackline-py)

fn opt_u64(v: &Value, key: &str) -> Result<Option<u64>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(x) => x
            .as_u64()
            .map(Some)
            .ok_or_else(|| invalid(format!("`{key}` must be a non-negative integer"))),
    }
}

fn budget_from(v: Option<Value>) -> Result<BudgetConfig> {
    let Some(v) = v.map(normalize_in) else {
        return Ok(BudgetConfig::default());
    };
    Ok(BudgetConfig {
        limits: Limits {
            usd_micros: opt_u64(&v, "usd_micros")?,
            input_tokens: opt_u64(&v, "input_tokens")?,
            output_tokens: opt_u64(&v, "output_tokens")?,
            steps: opt_u64(&v, "steps")?,
        },
        deadline_ms: opt_u64(&v, "deadline_ms")?,
        max_call_input_tokens: opt_u64(&v, "max_call_input_tokens")?,
        max_tool_result_tokens: opt_u64(&v, "max_tool_result_tokens")?,
        max_approvals: opt_u64(&v, "max_approvals")?,
        approval_ttl_ms: opt_u64(&v, "approval_ttl_ms")?,
    })
}

/// `{model: {"input": $/MTok, "output": $/MTok, "cache_write"?: ..., "cache_read"?: ...}}`
fn prices_from(v: Option<Value>) -> Result<PriceBook> {
    let mut book = PriceBook::default();
    let Some(v) = v else { return Ok(book) };
    let Value::Object(map) = v else {
        return Err(invalid("prices must be an object"));
    };
    let micro = |v: &Value, key: &str| -> Result<Option<u64>> {
        match v.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(x) => x
                .as_f64()
                .filter(|f| *f >= 0.0)
                .map(|f| Some((f * 1e6).round() as u64))
                .ok_or_else(|| {
                    invalid(format!(
                        "price `{key}` must be a non-negative number of dollars per million tokens"
                    ))
                }),
        }
    };
    for (model, p) in map {
        let input = micro(&p, "input")?
            .ok_or_else(|| invalid(format!("price for `{model}` needs `input`")))?;
        let output = micro(&p, "output")?
            .ok_or_else(|| invalid(format!("price for `{model}` needs `output`")))?;
        book.overrides.insert(
            model,
            Price {
                input,
                output,
                cache_write: micro(&p, "cache_write")?.unwrap_or(input / 4 * 5),
                cache_write_1h: Some(
                    micro(&p, "cache_write_1h")?.unwrap_or(input.saturating_mul(2)),
                ),
                cache_read: micro(&p, "cache_read")?.unwrap_or(input / 10),
                long_context: None,
            },
        );
    }
    Ok(book)
}

fn cost_from(v: Option<Value>) -> Result<CostRequest> {
    let Some(v) = v.map(normalize_in) else {
        return Ok(CostRequest::default());
    };
    Ok(CostRequest {
        model: v.get("model").and_then(|m| m.as_str()).map(str::to_owned),
        input_tokens: opt_u64(&v, "input_tokens")?.unwrap_or(0),
        output_tokens: opt_u64(&v, "output_tokens")?.unwrap_or(0),
        usd_micros: opt_u64(&v, "usd_micros")?.unwrap_or(0),
        fallback: v.get("fallback").and_then(|f| f.as_bool()).unwrap_or(false),
    })
}

fn usage_from(v: Option<Value>) -> Result<Option<(Usage, Option<String>)>> {
    let Some(v) = v.map(normalize_in) else {
        return Ok(None);
    };
    if v.is_null() {
        return Ok(None);
    }
    let usage = Usage {
        input_tokens: opt_u64(&v, "input_tokens")?.unwrap_or(0),
        output_tokens: opt_u64(&v, "output_tokens")?.unwrap_or(0),
        cache_write_tokens: opt_u64(&v, "cache_write_tokens")?.unwrap_or(0),
        cache_write_1h_tokens: opt_u64(&v, "cache_write_1h_tokens")?.unwrap_or(0),
        cache_read_tokens: opt_u64(&v, "cache_read_tokens")?.unwrap_or(0),
    };
    Ok(Some((
        usage,
        v.get("served_model")
            .and_then(|m| m.as_str())
            .map(str::to_owned),
    )))
}

fn from_json<T: serde::de::DeserializeOwned>(v: Value, what: &str) -> Result<T> {
    serde_json::from_value(normalize_in(v)).map_err(|e| invalid(format!("invalid {what}: {e}")))
}

/// `[value_id, field or null]`
fn input_ref(v: &Value) -> Result<InputRef> {
    let bad = || invalid("a handle reference is [value_id, field or null]");
    let arr = v.as_array().ok_or_else(bad)?;
    let value_id = arr
        .first()
        .and_then(|x| {
            x.as_u64().or_else(|| {
                x.as_f64()
                    .filter(|f| f.fract() == 0.0 && *f >= 0.0)
                    .map(|f| f as u64)
            })
        })
        .ok_or_else(bad)?;
    let field = arr.get(1).and_then(|f| f.as_str()).map(str::to_owned);
    Ok(InputRef { value_id, field })
}

fn input_refs(v: &Value) -> Result<Vec<InputRef>> {
    v.as_array()
        .map(|a| a.iter().map(input_ref).collect())
        .unwrap_or_else(|| Ok(vec![]))
}

/// `{arg: {"bare": ref or null, "nested": [ref, ...]}}`
fn arg_sources_from(v: Option<Value>) -> Result<BTreeMap<String, ArgSource>> {
    let mut out = BTreeMap::new();
    let Some(Value::Object(map)) = v else {
        return Ok(out);
    };
    for (name, src) in map {
        let bare = match src.get("bare") {
            None | Some(Value::Null) => None,
            Some(r) => Some(input_ref(r)?),
        };
        let nested = src
            .get("nested")
            .map(input_refs)
            .transpose()?
            .unwrap_or_default();
        out.insert(name, ArgSource { bare, nested });
    }
    Ok(out)
}

fn cost_json(c: &CostVector) -> Value {
    json!({"usd_micros": c.usd_micros, "input_tokens": c.input_tokens, "output_tokens": c.output_tokens, "steps": c.steps})
}

fn status_json(s: &AccountStatus) -> Value {
    let [usd, input, output, steps] = s.remaining;
    json!({
        "remaining": {"usd_micros": usd, "input_tokens": input, "output_tokens": output, "steps": steps},
        "spent": cost_json(&s.spent),
        "deadline_ms": s.deadline_ms,
        "context": serde_json::to_value(&s.context).expect("labels serialize"),
    })
}

/// A kernel proposal as an object with a `status` key.
fn proposal_json(proposal: Proposal) -> Value {
    let v = match proposal {
        Proposal::Allowed {
            effect_id,
            identity,
            idempotency_key,
            deadline_ms,
        } => json!({
            "status": "allowed",
            "effect_id": effect_id,
            "identity": identity.to_string(),
            "idempotency_key": idempotency_key,
            "deadline_ms": deadline_ms,
        }),
        Proposal::Replayed { identity, result } => match result {
            Replayed::Ok { value_id } => json!({
                "status": "replayed",
                "identity": identity.to_string(),
                "value_id": value_id,
            }),
            Replayed::Error {
                error_type,
                message,
            } => json!({
                "status": "replayed_error",
                "identity": identity.to_string(),
                "error_type": error_type,
                "message": message,
            }),
        },
        Proposal::Refused { identity, refusal } => json!({
            "status": "refused",
            "identity": identity.to_string(),
            "refusal": refusal_json(&refusal),
        }),
        Proposal::NeedsApproval(r) => json!({
            "status": "needs_approval",
            "identity": r.identity.to_string(),
            "request": {
                "approval_id": r.approval_id,
                "target": r.target,
                "args": r.args,
                "arg_labels": serde_json::to_value(&r.arg_labels).expect("labels serialize"),
                "call_label": serde_json::to_value(&r.call_label).expect("labels serialize"),
                "summary": r.summary,
                "findings": serde_json::to_value(&r.findings).expect("findings serialize"),
                "digest": r.digest,
                "requested_at_ms": r.requested_at_ms,
                "expires_ms": r.expires_ms,
            },
        }),
        Proposal::InDoubt(i) => json!({
            "status": "in_doubt",
            "identity": i.identity.to_string(),
            "target": i.target,
            "args": i.args,
            "idempotency_key": i.idempotency_key,
        }),
    };
    normalize_out(v)
}

// ---------------------------------------------------------------- option objects (Python's keyword arguments)

#[napi(object)]
pub struct StartRunOptions {
    pub code_version: Option<String>,
    pub now_ms: Option<f64>,
    /// Kernel budget: `usd_micros`, `input_tokens`, `output_tokens`, `steps`,
    /// `deadline_ms`, `max_call_input_tokens`, `max_tool_result_tokens`,
    /// `max_approvals`, `approval_ttl_ms`.
    pub budget: Option<Value>,
    /// `{model: {input, output, cache_write?, cache_read?}}` in dollars per million tokens.
    pub prices: Option<Value>,
    pub policy: Option<Value>,
    pub allowed_tools: Option<Vec<String>>,
    pub approvals_enabled: Option<bool>,
}

#[napi(object)]
pub struct ProposeOptions {
    /// `read_only`, `idempotent` or `irreversible` (the default).
    pub effect_class: Option<String>,
    pub mocked: Option<bool>,
    pub account: Option<u32>,
    pub cost: Option<Value>,
    /// `[[value_id, field or null], ...]`
    pub inputs: Option<Value>,
    pub now_ms: Option<f64>,
    pub capability: Option<u32>,
    pub arg_sources: Option<Value>,
    pub output_label: Option<Value>,
    pub extraction_schema: Option<Value>,
    pub manifest_digest: Option<String>,
    pub host_approval: Option<bool>,
    /// `[value_id, field or null]`
    pub proposed_by: Option<Value>,
}

#[napi(object)]
pub struct DecideOptions {
    pub by: Option<String>,
    pub reason: Option<String>,
    pub now_ms: Option<f64>,
}

#[napi(object)]
pub struct ResumeOptions {
    pub code_version: Option<String>,
    pub allow_code_change: Option<bool>,
    pub now_ms: Option<f64>,
}

#[napi(object)]
pub struct ResolveOptions {
    pub value: Option<Value>,
    pub by: Option<String>,
}

#[napi(object)]
pub struct NarrowOptions {
    pub max_calls: Option<u32>,
    pub expires_ms: Option<f64>,
    /// `{arg: [constraint, ...]}`
    pub constraints: Option<Value>,
}

fn decision(approve: bool, by: Option<String>, reason: Option<String>) -> ApprovalDecision {
    ApprovalDecision {
        approve,
        by: by.unwrap_or_default(),
        reason: reason.unwrap_or_default(),
    }
}

fn committed_value(committed: bool, value: Option<Value>) -> Option<Value> {
    committed.then(|| value.map(normalize_in).unwrap_or(Value::Null))
}

// ---------------------------------------------------------------- the kernel

#[napi]
pub struct Kernel {
    inner: Mutex<CoreKernel>,
}

impl Kernel {
    fn with<R>(
        &self,
        f: impl FnOnce(&mut CoreKernel) -> std::result::Result<R, KernelError>,
    ) -> Result<R> {
        let mut k = self
            .inner
            .lock()
            .map_err(|_| err("JACKLINE_ERROR", "the kernel lock is poisoned"))?;
        f(&mut k).map_err(to_js_err)
    }

    fn from_store(store: SqliteStore) -> Self {
        Self {
            inner: Mutex::new(CoreKernel::new(Arc::new(store))),
        }
    }
}

#[napi]
impl Kernel {
    /// Open (or create) a SQLite journal file.
    #[napi(factory)]
    pub fn open(path: String) -> Result<Self> {
        SqliteStore::open(&path)
            .map(Self::from_store)
            .map_err(|e| err("JACKLINE_ERROR", e))
    }

    /// An in-memory journal, for tests.
    #[napi(factory)]
    pub fn memory() -> Result<Self> {
        SqliteStore::in_memory()
            .map(Self::from_store)
            .map_err(|e| err("JACKLINE_ERROR", e))
    }

    #[napi]
    pub fn start_run(
        &self,
        run_id: String,
        input: Value,
        options: Option<StartRunOptions>,
    ) -> Result<()> {
        let o = options.unwrap_or(StartRunOptions {
            code_version: None,
            now_ms: None,
            budget: None,
            prices: None,
            policy: None,
            allowed_tools: None,
            approvals_enabled: None,
        });
        let input = normalize_in(input);
        let budget = budget_from(o.budget)?;
        let prices = prices_from(o.prices)?;
        let policy: Policy = match o.policy {
            Some(p) if !p.is_null() => from_json(p, "policy")?,
            _ => Policy::default(),
        };
        self.with(|k| {
            k.start_run(
                &run_id,
                input,
                o.code_version,
                ms(o.now_ms),
                budget,
                prices,
                policy,
                o.allowed_tools,
                o.approvals_enabled.unwrap_or(false),
            )
        })
    }

    /// Open a recorded run for replay under `replayKey`. Returns its recorded input.
    #[napi]
    pub fn open_replay(&self, run_id: String, replay_key: String) -> Result<Value> {
        self.with(|k| k.open_replay(&run_id, &replay_key))
            .map(normalize_out)
    }

    #[napi]
    pub fn propose(
        &self,
        run_id: String,
        task_path: String,
        effect_kind: String,
        target: String,
        args: Value,
        options: Option<ProposeOptions>,
    ) -> Result<Value> {
        let o = options.unwrap_or(ProposeOptions {
            effect_class: None,
            mocked: None,
            account: None,
            cost: None,
            inputs: None,
            now_ms: None,
            capability: None,
            arg_sources: None,
            output_label: None,
            extraction_schema: None,
            manifest_digest: None,
            host_approval: None,
            proposed_by: None,
        });
        let effect_class = EffectClass::parse(o.effect_class.as_deref().unwrap_or("irreversible"))
            .ok_or_else(|| invalid("effectClass must be read_only, idempotent or irreversible"))?;
        let req = EffectRequest {
            task_path,
            effect_kind,
            target,
            args: normalize_in(args),
            effect_class,
            mocked: o.mocked.unwrap_or(false),
            account: o.account.unwrap_or(0),
            cost: cost_from(o.cost)?,
            inputs: match o.inputs {
                Some(i) => input_refs(&i)?,
                None => vec![],
            },
            arg_sources: arg_sources_from(o.arg_sources)?,
            capability: o.capability,
            output_label: match o.output_label {
                Some(l) if !l.is_null() => Some(from_json::<LabelSpec>(l, "output label")?),
                _ => None,
            },
            extract_schema: o.extraction_schema,
            manifest_digest: o.manifest_digest,
            host_approval: o.host_approval.unwrap_or(false),
            proposed_by: match o.proposed_by {
                Some(p) if !p.is_null() => Some(input_ref(&p)?),
                _ => None,
            },
            now_ms: ms(o.now_ms),
        };
        self.with(|k| k.propose(&run_id, req)).map(proposal_json)
    }

    /// A human's decision on a pending approval. Returns the resulting proposal.
    #[napi]
    pub fn decide(
        &self,
        run_id: String,
        approval_id: String,
        approve: bool,
        options: Option<DecideOptions>,
    ) -> Result<Value> {
        let (by, reason, now) = options
            .map(|o| (o.by, o.reason, o.now_ms))
            .unwrap_or_default();
        let d = decision(approve, by, reason);
        self.with(|k| k.decide(&run_id, &approval_id, d, ms(now)))
            .map(proposal_json)
    }

    /// Supply a decision for a paused run's approval, applied when the call is reached again.
    #[napi]
    pub fn supply_decision(
        &self,
        run_id: String,
        approval_id: String,
        approve: bool,
        options: Option<DecideOptions>,
    ) -> Result<()> {
        let (by, reason) = options.map(|o| (o.by, o.reason)).unwrap_or_default();
        let d = decision(approve, by, reason);
        self.with(|k| k.supply_decision(&run_id, &approval_id, d))
    }

    /// Reopen a crashed, paused or in-doubt run. Returns its recorded input.
    #[napi]
    pub fn open_resume(&self, run_id: String, options: Option<ResumeOptions>) -> Result<Value> {
        let (code_version, allow, now) = options
            .map(|o| (o.code_version, o.allow_code_change, o.now_ms))
            .unwrap_or_default();
        self.with(|k| k.open_resume(&run_id, code_version, allow.unwrap_or(false), ms(now)))
            .map(normalize_out)
    }

    /// Settle an in-doubt call during a resume. `committed`: whether it
    /// happened; `options.value`: its result if it did.
    #[napi]
    pub fn resolve_in_doubt(
        &self,
        run_id: String,
        identity: String,
        committed: bool,
        options: Option<ResolveOptions>,
    ) -> Result<Value> {
        let (value, by) = options.map(|o| (o.value, o.by)).unwrap_or_default();
        let value = committed_value(committed, value);
        let by = by.unwrap_or_default();
        self.with(|k| k.resolve_in_doubt(&run_id, &identity, value, &by))
            .map(proposal_json)
    }

    /// Settle an in-doubt call outside a running session (a person, after checking).
    #[napi]
    pub fn resolve_offline(
        &self,
        run_id: String,
        identity: String,
        committed: bool,
        options: Option<ResolveOptions>,
    ) -> Result<()> {
        let (path, seq) = identity
            .rsplit_once('#')
            .and_then(|(p, n)| n.parse::<u64>().ok().map(|n| (p.to_string(), n)))
            .ok_or_else(|| invalid("identity looks like `root/0/1#3`"))?;
        let call = CallIdentity {
            task_path: path,
            seq,
        };
        let (value, by) = options.map(|o| (o.value, o.by)).unwrap_or_default();
        let value = committed_value(committed, value);
        let by = by.unwrap_or_default();
        self.with(|k| k.resolve_offline(&run_id, &call, value, &by))
    }

    /// Calls that no longer matched during a resume with `allowCodeChange`.
    #[napi]
    pub fn mismatches(&self, run_id: String) -> Result<Vec<String>> {
        self.with(|k| k.mismatches(&run_id))
    }

    /// Record a successful outcome. Returns the value's ID.
    #[napi]
    pub fn complete_ok(
        &self,
        run_id: String,
        effect_id: i64,
        value: Value,
        usage: Option<Value>,
    ) -> Result<i64> {
        let effect_id = id(effect_id, "effectId")?;
        let value = normalize_in(value);
        let usage = usage_from(usage)?;
        let vid = self.with(|k| k.complete(&run_id, effect_id, Outcome::Ok { value }, usage))?;
        Ok(vid.expect("ok outcomes always store a value") as i64)
    }

    /// Record a failed outcome.
    #[napi]
    pub fn complete_error(
        &self,
        run_id: String,
        effect_id: i64,
        error_type: String,
        message: String,
        usage: Option<Value>,
    ) -> Result<()> {
        let effect_id = id(effect_id, "effectId")?;
        let outcome = Outcome::Error {
            error_type,
            message,
        };
        let usage = usage_from(usage)?;
        self.with(|k| k.complete(&run_id, effect_id, outcome, usage))
            .map(|_| ())
    }

    /// Start a sub-run carved from `parent`'s budget. Returns its account ID.
    #[napi]
    pub fn spawn(
        &self,
        run_id: String,
        task_path: String,
        parent: u32,
        budget: Value,
        capabilities: Option<Vec<u32>>,
    ) -> Result<u32> {
        let budget = budget_from(Some(budget))?;
        let caps = capabilities.unwrap_or_default();
        self.with(|k| k.spawn(&run_id, &task_path, parent, budget, &caps))
    }

    /// Grant a tool. Returns the capability ID.
    #[napi]
    pub fn grant(
        &self,
        run_id: String,
        account: u32,
        tool: String,
        manifest_digest: Option<String>,
    ) -> Result<u32> {
        self.with(|k| k.grant(&run_id, account, &tool, manifest_digest))
    }

    /// A narrower copy of a capability.
    #[napi]
    pub fn narrow(
        &self,
        run_id: String,
        account: u32,
        capability: u32,
        options: Option<NarrowOptions>,
    ) -> Result<u32> {
        let (max_calls, expires_ms, constraints) = options
            .map(|o| (o.max_calls, o.expires_ms, o.constraints))
            .unwrap_or_default();
        let constraints: BTreeMap<String, Vec<Constraint>> = match constraints {
            Some(c) if !c.is_null() => from_json(c, "constraints")?,
            _ => BTreeMap::new(),
        };
        let n = Narrowing {
            max_calls,
            expires_ms: expires_ms.map(|e| ms(Some(e))),
            constraints,
        };
        self.with(|k| k.narrow(&run_id, account, capability, n))
    }

    /// Read a value as agent code: raises the account's context label (journaled).
    #[napi]
    pub fn reveal(
        &self,
        run_id: String,
        account: u32,
        value_id: i64,
        field: Option<String>,
    ) -> Result<Value> {
        let r = InputRef {
            value_id: id(value_id, "valueId")?,
            field,
        };
        self.with(|k| k.reveal(&run_id, account, &r))
            .map(normalize_out)
    }

    /// Read a value for the host library itself, without changing labels.
    #[napi]
    pub fn value(&self, run_id: String, value_id: i64, field: Option<String>) -> Result<Value> {
        let r = InputRef {
            value_id: id(value_id, "valueId")?,
            field,
        };
        self.with(|k| k.value(&run_id, &r)).map(normalize_out)
    }

    #[napi]
    pub fn label(&self, run_id: String, value_id: i64, field: Option<String>) -> Result<Value> {
        let r = InputRef {
            value_id: id(value_id, "valueId")?,
            field,
        };
        let label = self.with(|k| k.label(&run_id, &r))?;
        Ok(normalize_out(
            serde_json::to_value(&label).expect("labels serialize"),
        ))
    }

    /// Endorse the value at `rest` (keys or indexes) inside `valueId[field]`.
    #[napi]
    #[allow(clippy::too_many_arguments)]
    pub fn endorse(
        &self,
        run_id: String,
        account: u32,
        value_id: i64,
        field: Option<String>,
        rest: Value,
        evidence: Option<i64>,
        reason: String,
    ) -> Result<i64> {
        let r = InputRef {
            value_id: id(value_id, "valueId")?,
            field,
        };
        let rest = normalize_in(rest).as_array().cloned().unwrap_or_default();
        let evidence = evidence.map(|e| id(e, "evidence")).transpose()?;
        self.with(|k| k.endorse(&run_id, account, &r, &rest, evidence, &reason))
            .map(|v| v as i64)
    }

    #[napi]
    #[allow(clippy::too_many_arguments)]
    pub fn declassify(
        &self,
        run_id: String,
        account: u32,
        value_id: i64,
        field: Option<String>,
        rest: Value,
        readers: Value,
        reason: String,
    ) -> Result<i64> {
        let readers: Readers = from_json(readers, "readers")?;
        let r = InputRef {
            value_id: id(value_id, "valueId")?,
            field,
        };
        let rest = normalize_in(rest).as_array().cloned().unwrap_or_default();
        self.with(|k| k.declassify(&run_id, account, &r, &rest, readers, &reason))
            .map(|v| v as i64)
    }

    /// End a sub-run. Returns what it spent.
    #[napi]
    pub fn end_sub_run(&self, run_id: String, account: u32) -> Result<Value> {
        let spent = self.with(|k| k.end_sub_run(&run_id, account))?;
        Ok(normalize_out(cost_json(&spent)))
    }

    /// Remaining budget, spend and deadline for an account.
    #[napi]
    pub fn account_status(&self, run_id: String, account: u32) -> Result<Value> {
        let status = self.with(|k| k.account_status(&run_id, account))?;
        Ok(normalize_out(status_json(&status)))
    }

    /// Finish a run. Returns what it spent in total.
    #[napi]
    pub fn end_run(
        &self,
        run_id: String,
        status: String,
        output: Option<Value>,
        error: Option<String>,
    ) -> Result<Value> {
        let output = output.map(normalize_in);
        let spent = self.with(|k| k.end_run(&run_id, &status, output, error))?;
        Ok(normalize_out(cost_json(&spent)))
    }

    #[napi]
    pub fn close(&self, run_id: String) {
        if let Ok(mut k) = self.inner.lock() {
            k.close(&run_id);
        }
    }

    /// A run's journal entries, after checking the hash chain.
    #[napi]
    pub fn entries(&self, run_id: String) -> Result<Vec<Value>> {
        let entries = self.with(|k| k.entries(&run_id))?;
        entries
            .into_iter()
            .map(|e| {
                let mut body =
                    serde_json::to_value(&e.entry).map_err(|err| invalid(err.to_string()))?;
                if let Value::Object(map) = &mut body {
                    map.insert("seq".into(), json!(e.seq));
                    map.insert("hash".into(), Value::String(hex(&e.hash)));
                }
                Ok(normalize_out(body))
            })
            .collect()
    }

    #[napi]
    pub fn list_runs(&self) -> Result<Vec<String>> {
        self.with(|k| k.list_runs())
    }
}

/// What a model is told when a call with this refusal code is refused.
#[napi]
pub fn model_message(code: String) -> String {
    jackline_core::kernel::model_message(&code).to_string()
}

/// The canonical digest of a tool manifest (name, description, schema), for pinning.
#[napi]
pub fn manifest_digest(manifest: Value) -> String {
    hex(&jackline_core::canonical::digest(&normalize_in(manifest)))
}

/// Validate a quarantined extraction result against its JSON schema.
#[napi]
pub fn validate_extraction(schema: Value, value: Value) -> Result<Value> {
    let parsed = jackline_core::ExtractionSchema::new(&schema).map_err(invalid)?;
    let out = parsed.validate(&value).map_err(invalid)?;
    Ok(normalize_out(out))
}

/// The hex canonical CBOR encoding of a value, after the number rule. For
/// tests of the encoding.
#[napi]
pub fn canonical_hex(value: Value) -> String {
    jackline_core::canonical::encode(&normalize_in(value))
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The kernel's version (the workspace version in Cargo.toml).
#[napi]
pub const VERSION: &str = jackline_core::kernel::JACKLINE_VERSION;

/// The version of the built-in price table.
#[napi]
pub const PRICE_TABLE_VERSION: &str = jackline_core::pricing::PRICE_TABLE_VERSION;

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(v: Value) -> String {
        jackline_core::canonical::encode(&normalize_in(v))
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn integral_numbers_are_integers() {
        // As napi hands them over: small integers already are, larger ones arrive as floats.
        assert_eq!(enc(json!(30)), "181e");
        assert_eq!(enc(json!(30.0)), "181e");
        assert_eq!(enc(json!(1_700_000_000_000.0)), "1b0000018bcfe56800");
        assert_eq!(enc(json!(-5_000_000_000.0)), "3b000000012a05f1ff");
        assert_eq!(enc(json!(9_007_199_254_740_991.0)), "1b001fffffffffffff");
    }

    #[test]
    fn other_numbers_are_floats() {
        assert_eq!(enc(json!(42.5)), "fb4045400000000000");
        // Beyond 2^53 - 1 a JS number may not be the integer it looks like.
        assert_eq!(enc(json!(9_007_199_254_740_992.0)), "fb4340000000000000");
        assert_eq!(enc(json!(1e300)), "fb7e37e43c8800759c");
    }

    #[test]
    fn nested_values_are_normalized() {
        assert_eq!(
            normalize_in(json!({"a": [1e10, 0.5]})),
            json!({"a": [10_000_000_000_i64, 0.5]})
        );
    }

    #[test]
    fn integers_a_js_number_cant_hold_become_floats() {
        assert_eq!(normalize_out(json!(u64::MAX)), json!(u64::MAX as f64));
        assert_eq!(normalize_out(json!([1, 2])), json!([1, 2]));
    }
}
