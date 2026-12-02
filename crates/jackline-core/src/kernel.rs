//! The run state machine.
//!
//! M1: live recording and offline replay. M2: budgets (spec G2) — every
//! effect reserves its worst-case cost before it runs, sub-runs are carved
//! from their parent, deadlines are enforced, oversized tool results are kept
//! out of model context. Refusals are journaled and repeated in replay.
//!
//! The kernel is sans-IO: it never calls a model or a tool. The host proposes
//! an effect, the kernel answers, the host executes it if allowed and reports
//! the outcome. See docs/spec/kernel-architecture.md, section 3.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use jackline_budget::{AccountId, CostVector, Ledger, LedgerError, ReservationId};
use serde_json::{json, Value};

use crate::canonical::{self, hex};
use crate::entry::{verify_chain, BudgetConfig, CallIdentity, EffectClass, Entry, Outcome, Refusal, StoredEntry};
use crate::pricing::{PriceBook, Usage, PRICE_TABLE_VERSION};
use crate::store::{JournalStore, StoreError};

pub const JACKLINE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Why a replay doesn't match its recording (spec G7).
#[derive(Debug, Clone, PartialEq)]
pub enum Divergence {
    /// This run made a call the recording doesn't have.
    Missing { identity: CallIdentity, effect_kind: String, target: String },
    /// The call at this position differs from the recorded one.
    Changed {
        identity: CallIdentity,
        recorded_target: String,
        target: String,
        recorded_args: Value,
        args: Value,
    },
    /// The recording has the intent but no result: the original run crashed mid-call.
    Incomplete { identity: CallIdentity, target: String },
    /// The recording has calls this run never made.
    Unconsumed { identities: Vec<CallIdentity> },
    /// Every call matched, but the agent returned something different.
    OutputChanged,
}

impl std::fmt::Display for Divergence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Divergence::Missing { identity, effect_kind, target } => write!(
                f,
                "at {identity}: this run made a {effect_kind} call to `{target}`, but the recording has no call at that position"
            ),
            Divergence::Changed { identity, recorded_target, target, recorded_args, args } => {
                if recorded_target != target {
                    write!(f, "at {identity}: the recording called `{recorded_target}`, this run called `{target}`")
                } else {
                    write!(
                        f,
                        "at {identity}: `{target}` was called with different arguments\n  recorded: {}\n  this run: {}",
                        truncate(recorded_args),
                        truncate(args)
                    )
                }
            }
            Divergence::Incomplete { identity, target } => write!(
                f,
                "at {identity}: the recorded run started `{target}` but never recorded its result (it may have crashed mid-call)"
            ),
            Divergence::Unconsumed { identities } => {
                let list: Vec<String> = identities.iter().map(|i| i.to_string()).collect();
                write!(f, "this run finished without making recorded calls: {}", list.join(", "))
            }
            Divergence::OutputChanged => {
                write!(f, "every call matched, but the agent returned a different result than the recording")
            }
        }
    }
}

fn truncate(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 300 {
        format!("{}…", s.chars().take(300).collect::<String>())
    } else {
        s
    }
}

#[derive(Debug, thiserror::Error)]
pub enum KernelError {
    #[error("run `{0}` already exists in this journal (resuming runs comes in a later version)")]
    RunExists(String),
    #[error("run `{0}` is not in this journal")]
    RunNotFound(String),
    #[error("run `{0}` is not open")]
    UnknownRun(String),
    #[error("run `{0}` has already ended")]
    RunEnded(String),
    #[error("effect {0} is not pending in this run")]
    UnknownEffect(u64),
    #[error("value {0} does not exist in this run")]
    UnknownValue(u64),
    #[error("account {0} does not exist or has ended")]
    UnknownAccount(u32),
    #[error("the journal for run `{run_id}` is damaged or was edited, starting at entry {seq}")]
    ChainBroken { run_id: String, seq: u64 },
    #[error("replay diverged {0}")]
    Divergence(Divergence),
    /// Starting a sub-run was refused (its budget doesn't fit).
    #[error("{}", .0.message)]
    Refused(Refusal),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What an effect may cost, as estimated by the host's adapter. The kernel
/// turns token counts into money with its own price table.
#[derive(Debug, Clone, Default)]
pub struct CostRequest {
    /// Price-table key for LLM calls, e.g. `claude-opus-5-5`. `None` for tools and mocks.
    pub model: Option<String>,
    /// Upper bound on input tokens.
    pub input_tokens: u64,
    /// Upper bound on output tokens (`max_tokens`).
    pub output_tokens: u64,
    /// Fixed money cost declared by a tool.
    pub usd_micros: u64,
    /// Server-side fallbacks may route the call to another model.
    pub fallback: bool,
}

/// What the host asks to do.
#[derive(Debug, Clone)]
pub struct EffectRequest {
    pub task_path: String,
    pub effect_kind: String,
    pub target: String,
    pub args: Value,
    pub effect_class: EffectClass,
    pub mocked: bool,
    pub account: AccountId,
    pub cost: CostRequest,
    /// Values (by ID) whose content flows into this effect, e.g. handles in a prompt.
    pub inputs: Vec<u64>,
    pub now_ms: u64,
}

/// The kernel's answer to a proposal.
#[derive(Debug, Clone, PartialEq)]
pub enum Proposal {
    /// Execute the effect, then call `complete` with its outcome.
    Allowed { effect_id: u64, identity: CallIdentity, idempotency_key: String, deadline_ms: Option<u64> },
    /// Replay: don't execute; here is what happened in the recording.
    Replayed { identity: CallIdentity, result: Replayed },
    /// Not allowed. Journaled; replay refuses the same way.
    Refused { identity: CallIdentity, refusal: Refusal },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Replayed {
    Ok { value_id: u64 },
    Error { error_type: String, message: String },
}

/// The status of one account, for `run.remaining`.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountStatus {
    pub remaining: [Option<u64>; 4],
    pub spent: CostVector,
    pub deadline_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Live,
    Replay,
}

enum Recorded {
    Effect {
        effect_kind: String,
        target: String,
        args: Value,
        digest: String,
        cost_bound: CostVector,
        result: Option<(Outcome, CostVector, bool)>,
    },
    Refused { effect_kind: String, target: String, args: Value, digest: String, refusal: Refusal },
    SubRun { digest: String, budget: BudgetConfig },
}

impl Recorded {
    fn target(&self) -> (&str, &str, &Value, &str) {
        match self {
            Recorded::Effect { effect_kind, target, args, digest, .. }
            | Recorded::Refused { effect_kind, target, args, digest, .. } => (effect_kind, target, args, digest),
            Recorded::SubRun { digest, .. } => ("spawn", "sub-run", &Value::Null, digest),
        }
    }
}

/// Per-account settings beyond the ledger's limits.
#[derive(Debug, Clone, Default)]
struct Settings {
    deadline_ms: Option<u64>,
    max_call_input_tokens: Option<u64>,
    max_tool_result_tokens: Option<u64>,
}

struct Pending {
    reservation: ReservationId,
    bound: CostVector,
    model: Option<String>,
    effect_kind: String,
    account: AccountId,
}

struct StoredValue {
    value: Value,
    oversized: bool,
}

struct RunState {
    mode: Mode,
    next_seq: u64,
    last_hash: [u8; 32],
    task_seq: HashMap<String, u64>,
    next_effect_id: u64,
    pending: HashMap<u64, Pending>,
    values: Vec<StoredValue>,
    ended: bool,
    ledger: Ledger,
    settings: HashMap<AccountId, Settings>,
    prices: PriceBook,
    // Replay only.
    recorded: BTreeMap<CallIdentity, Recorded>,
    consumed: HashSet<CallIdentity>,
    recorded_output_digest: Option<String>,
}

impl RunState {
    fn new(mode: Mode, budget: &BudgetConfig, prices: PriceBook) -> Self {
        let mut settings = HashMap::new();
        settings.insert(
            Ledger::ROOT,
            Settings {
                deadline_ms: budget.deadline_ms,
                max_call_input_tokens: budget.max_call_input_tokens,
                max_tool_result_tokens: budget.max_tool_result_tokens,
            },
        );
        Self {
            mode,
            next_seq: 0,
            last_hash: [0; 32],
            task_seq: HashMap::new(),
            next_effect_id: 0,
            pending: HashMap::new(),
            values: Vec::new(),
            ended: false,
            ledger: Ledger::new(budget.limits),
            settings,
            prices,
            recorded: BTreeMap::new(),
            consumed: HashSet::new(),
            recorded_output_digest: None,
        }
    }

    fn next_identity(&mut self, task_path: &str) -> CallIdentity {
        let seq = self.task_seq.entry(task_path.to_string()).or_insert(0);
        let id = CallIdentity { task_path: task_path.to_string(), seq: *seq };
        *seq += 1;
        id
    }

    fn store_value(&mut self, value: Value, oversized: bool) -> u64 {
        self.values.push(StoredValue { value, oversized });
        (self.values.len() - 1) as u64
    }

    fn settings(&self, account: AccountId) -> Result<&Settings, KernelError> {
        match self.ledger.account(account) {
            Some(a) if !a.closed => self.settings.get(&account).ok_or(KernelError::UnknownAccount(account)),
            _ => Err(KernelError::UnknownAccount(account)),
        }
    }

    /// Does any account on the way to the root limit money?
    fn money_limited(&self, account: AccountId) -> bool {
        let mut cur = Some(account);
        while let Some(id) = cur {
            match self.ledger.account(id) {
                Some(a) => {
                    if a.limits.usd_micros.is_some() {
                        return true;
                    }
                    cur = a.parent;
                }
                None => return false,
            }
        }
        false
    }
}

/// The digest of what an effect does: kind, target and arguments.
pub fn effect_digest(effect_kind: &str, target: &str, args: &Value) -> String {
    hex(&canonical::digest(&json!({ "kind": effect_kind, "target": target, "args": args })))
}

fn idempotency_key(run_id: &str, identity: &CallIdentity) -> String {
    let d = blake3::hash(format!("{run_id}\u{0}{identity}").as_bytes());
    hex(d.as_bytes())[..32].to_string()
}

/// A rough token estimate for a value: one token per three bytes of JSON.
/// Used only for the oversized-result cap, never for money.
fn estimate_tokens(v: &Value) -> u64 {
    (v.to_string().len() as u64).div_ceil(3)
}

fn counts_as_step(effect_kind: &str) -> bool {
    matches!(effect_kind, "llm" | "tool")
}

fn refusal(code: &str, message: String) -> Refusal {
    Refusal { code: code.into(), message, dimension: None, needed: None, available: None }
}

fn ledger_refusal(e: LedgerError, what: &str) -> Refusal {
    match e {
        LedgerError::Exceeded(x) => {
            let (needed, available, unit) = if x.dimension == "usd_micros" {
                (format!("${:.6}", x.needed as f64 / 1e6), format!("${:.6}", x.available as f64 / 1e6), "money")
            } else {
                (x.needed.to_string(), x.available.to_string(), x.dimension)
            };
            Refusal {
                code: "budget".into(),
                message: format!(
                    "budget exceeded ({unit}): {what} needs up to {needed} in the worst case, only {available} left{}",
                    if x.account == Ledger::ROOT { String::new() } else { format!(" in sub-run account {}", x.account) }
                ),
                dimension: Some(x.dimension.into()),
                needed: Some(x.needed),
                available: Some(x.available),
            }
        }
        other => refusal("budget", other.to_string()),
    }
}

pub struct Kernel {
    store: Arc<dyn JournalStore>,
    runs: HashMap<String, RunState>,
}

impl Kernel {
    pub fn new(store: Arc<dyn JournalStore>) -> Self {
        Self { store, runs: HashMap::new() }
    }

    fn run_mut(&mut self, run_id: &str) -> Result<&mut RunState, KernelError> {
        let run = self.runs.get_mut(run_id).ok_or_else(|| KernelError::UnknownRun(run_id.into()))?;
        if run.ended {
            return Err(KernelError::RunEnded(run_id.into()));
        }
        Ok(run)
    }

    fn append(store: &dyn JournalStore, run_id: &str, run: &mut RunState, entry: Entry) -> Result<(), KernelError> {
        let stored = StoredEntry::new(run_id, run.next_seq, run.last_hash, entry);
        store.append(std::slice::from_ref(&stored))?;
        run.next_seq += 1;
        run.last_hash = stored.hash;
        Ok(())
    }

    /// Start recording a new run.
    pub fn start_run(
        &mut self,
        run_id: &str,
        input: Value,
        code_version: Option<String>,
        now_ms: u64,
        budget: BudgetConfig,
        prices: PriceBook,
    ) -> Result<(), KernelError> {
        if self.runs.contains_key(run_id) || !self.store.read(run_id)?.is_empty() {
            return Err(KernelError::RunExists(run_id.into()));
        }
        let mut run = RunState::new(Mode::Live, &budget, prices.clone());
        let entry = Entry::RunStarted {
            input,
            code_version,
            jackline_version: JACKLINE_VERSION.into(),
            started_at_ms: now_ms,
            budget,
            price_table: PRICE_TABLE_VERSION.into(),
            prices,
        };
        Self::append(self.store.as_ref(), run_id, &mut run, entry)?;
        self.runs.insert(run_id.into(), run);
        Ok(())
    }

    /// Open a recorded run for offline replay. Returns the run's recorded input.
    /// Replay never writes to the journal.
    pub fn open_replay(&mut self, run_id: &str, replay_key: &str) -> Result<Value, KernelError> {
        let entries = self.store.read(run_id)?;
        if entries.is_empty() {
            return Err(KernelError::RunNotFound(run_id.into()));
        }
        verify_chain(&entries).map_err(|seq| KernelError::ChainBroken { run_id: run_id.into(), seq })?;

        let mut run: Option<RunState> = None;
        let mut input = Value::Null;
        let mut recorded = BTreeMap::new();
        let mut by_effect: HashMap<u64, CallIdentity> = HashMap::new();
        let mut output_digest = None;
        for stored in entries {
            match stored.entry {
                Entry::RunStarted { input: i, budget, prices, .. } => {
                    input = i;
                    run = Some(RunState::new(Mode::Replay, &budget, prices));
                }
                Entry::Intent { effect_id, identity, effect_kind, target, args, digest, cost_bound, .. } => {
                    by_effect.insert(effect_id, identity.clone());
                    recorded.insert(identity, Recorded::Effect { effect_kind, target, args, digest, cost_bound, result: None });
                }
                Entry::Result { effect_id, outcome, cost, oversized, .. } => {
                    if let Some(Recorded::Effect { result, .. }) = by_effect.get(&effect_id).and_then(|id| recorded.get_mut(id)) {
                        *result = Some((outcome, cost, oversized));
                    }
                }
                Entry::Refused { identity, effect_kind, target, args, digest, refusal } => {
                    recorded.insert(identity, Recorded::Refused { effect_kind, target, args, digest, refusal });
                }
                Entry::SubRunStarted { identity, budget, digest, .. } => {
                    recorded.insert(identity, Recorded::SubRun { digest, budget });
                }
                Entry::SubRunEnded { .. } => {}
                Entry::RunEnded { output_digest: d, .. } => output_digest = d,
            }
        }
        let mut run = run.ok_or_else(|| KernelError::RunNotFound(run_id.into()))?;
        run.recorded = recorded;
        run.recorded_output_digest = output_digest;
        self.runs.insert(replay_key.into(), run);
        Ok(input)
    }

    /// Look up the recording at `identity` and check it matches this call.
    fn match_recorded<'a>(
        run: &'a RunState,
        identity: &CallIdentity,
        effect_kind: &str,
        target: &str,
        args: &Value,
        digest: &str,
    ) -> Result<&'a Recorded, KernelError> {
        let rec = run.recorded.get(identity).ok_or_else(|| {
            KernelError::Divergence(Divergence::Missing {
                identity: identity.clone(),
                effect_kind: effect_kind.into(),
                target: target.into(),
            })
        })?;
        let (rec_kind, rec_target, rec_args, rec_digest) = rec.target();
        if rec_digest != digest || rec_kind != effect_kind {
            return Err(KernelError::Divergence(Divergence::Changed {
                identity: identity.clone(),
                recorded_target: rec_target.into(),
                target: target.into(),
                recorded_args: rec_args.clone(),
                args: args.clone(),
            }));
        }
        Ok(rec)
    }

    /// The worst-case cost of an effect, or why it can't be priced.
    fn bound(run: &RunState, req: &EffectRequest) -> Result<CostVector, Refusal> {
        let mut usd = req.cost.usd_micros;
        if let Some(model) = &req.cost.model {
            match run.prices.bound(model, req.cost.input_tokens, req.cost.output_tokens, req.cost.fallback) {
                Some(u) => usd = usd.saturating_add(u),
                None if run.money_limited(req.account) => {
                    return Err(refusal(
                        "no_price",
                        format!("no price is known for model `{model}`, so a money budget can't be enforced; add it with prices={{...}}"),
                    ))
                }
                None => {}
            }
        }
        Ok(CostVector {
            usd_micros: usd,
            input_tokens: req.cost.input_tokens,
            output_tokens: req.cost.output_tokens,
            steps: u64::from(counts_as_step(&req.effect_kind)),
        })
    }

    /// Every check that can refuse a live effect, in order (spec G1).
    fn check_live(run: &mut RunState, req: &EffectRequest) -> Result<(CostVector, ReservationId, Option<u64>), Refusal> {
        let settings = run.settings(req.account).map_err(|e| refusal("budget", e.to_string()))?.clone();
        if let Some(deadline) = settings.deadline_ms {
            if req.now_ms >= deadline {
                return Err(refusal("deadline", format!("the run's deadline passed {} ms ago", req.now_ms - deadline)));
            }
        }
        if req.effect_kind == "llm" {
            if let Some(&id) = req.inputs.iter().find(|&&id| run.values.get(id as usize).is_some_and(|v| v.oversized)) {
                return Err(refusal(
                    "oversized_input",
                    format!(
                        "a tool result (value {id}) is larger than max_tool_result_tokens ({}) and can't go into model context; trim it first",
                        settings.max_tool_result_tokens.unwrap_or(0)
                    ),
                ));
            }
            if let Some(max) = settings.max_call_input_tokens {
                if req.cost.input_tokens > max {
                    return Err(Refusal {
                        code: "context_too_large".into(),
                        message: format!("this call's input may reach {} tokens, above the per-call limit of {max}", req.cost.input_tokens),
                        dimension: Some("input_tokens".into()),
                        needed: Some(req.cost.input_tokens),
                        available: Some(max),
                    });
                }
            }
        }
        let bound = Self::bound(run, req)?;
        let what = format!("`{}`", req.target);
        let reservation = run.ledger.reserve(req.account, bound, false).map_err(|e| ledger_refusal(e, &what))?;
        Ok((bound, reservation, settings.deadline_ms))
    }

    /// Ask to perform an effect.
    pub fn propose(&mut self, run_id: &str, req: EffectRequest) -> Result<Proposal, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        run.settings(req.account)?;
        let identity = run.next_identity(&req.task_path);
        let digest = effect_digest(&req.effect_kind, &req.target, &req.args);

        match run.mode {
            Mode::Replay => {
                let rec = Self::match_recorded(run, &identity, &req.effect_kind, &req.target, &req.args, &digest)?;
                let answer = match rec {
                    Recorded::Refused { refusal, .. } => Ok(Proposal::Refused { identity: identity.clone(), refusal: refusal.clone() }),
                    Recorded::Effect { cost_bound, result: Some((outcome, cost, oversized)), .. } => {
                        let (bound, outcome, cost, oversized) = (*cost_bound, outcome.clone(), *cost, *oversized);
                        // Replay the ledger exactly, so `remaining` matches the recording.
                        let rid = run.ledger.reserve(req.account, bound, true).map_err(|_| KernelError::UnknownAccount(req.account))?;
                        run.ledger.settle(rid, cost).map_err(|_| KernelError::UnknownAccount(req.account))?;
                        let result = match outcome {
                            Outcome::Ok { value } => Replayed::Ok { value_id: run.store_value(value, oversized) },
                            Outcome::Error { error_type, message } => Replayed::Error { error_type, message },
                        };
                        Ok(Proposal::Replayed { identity: identity.clone(), result })
                    }
                    Recorded::Effect { result: None, target, .. } => {
                        Err(KernelError::Divergence(Divergence::Incomplete { identity: identity.clone(), target: target.clone() }))
                    }
                    Recorded::SubRun { .. } => unreachable!("digest kinds differ"),
                };
                run.consumed.insert(identity);
                answer
            }
            Mode::Live => match Self::check_live(run, &req) {
                Err(refusal) => {
                    let entry = Entry::Refused {
                        identity: identity.clone(),
                        effect_kind: req.effect_kind,
                        target: req.target,
                        args: req.args,
                        digest,
                        refusal: refusal.clone(),
                    };
                    Self::append(store.as_ref(), run_id, run, entry)?;
                    Ok(Proposal::Refused { identity, refusal })
                }
                Ok((bound, reservation, deadline_ms)) => {
                    let effect_id = run.next_effect_id;
                    run.next_effect_id += 1;
                    let key = idempotency_key(run_id, &identity);
                    let entry = Entry::Intent {
                        effect_id,
                        identity: identity.clone(),
                        effect_kind: req.effect_kind.clone(),
                        target: req.target,
                        args: req.args,
                        digest,
                        effect_class: req.effect_class,
                        idempotency_key: key.clone(),
                        mocked: req.mocked,
                        account: req.account,
                        cost_bound: bound,
                    };
                    // Write-ahead: the intent is durable before the host may act (spec G6).
                    if let Err(e) = Self::append(store.as_ref(), run_id, run, entry) {
                        let _ = run.ledger.settle(reservation, CostVector::default());
                        return Err(e);
                    }
                    run.pending.insert(
                        effect_id,
                        Pending {
                            reservation,
                            bound,
                            model: req.cost.model,
                            effect_kind: req.effect_kind,
                            account: req.account,
                        },
                    );
                    Ok(Proposal::Allowed { effect_id, identity, idempotency_key: key, deadline_ms })
                }
            },
        }
    }

    /// Report what happened to an allowed effect. `usage` is the provider's
    /// token report for LLM calls (and `served_model`, if a fallback answered).
    /// Without usage, the worst-case bound is charged. Returns the value's ID on success.
    pub fn complete(
        &mut self,
        run_id: &str,
        effect_id: u64,
        outcome: Outcome,
        usage: Option<(Usage, Option<String>)>,
    ) -> Result<Option<u64>, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        let p = run.pending.remove(&effect_id).ok_or(KernelError::UnknownEffect(effect_id))?;

        let cost = match &usage {
            Some((u, served)) => {
                let priced = p.model.as_deref().and_then(|model| {
                    served.as_deref().and_then(|s| run.prices.actual(s, u)).or_else(|| run.prices.actual(model, u))
                });
                CostVector {
                    // Unknown price (or a tool's declared cost): charge the bound's money rather than guess low.
                    usd_micros: priced.unwrap_or(p.bound.usd_micros),
                    input_tokens: u.total_input(),
                    output_tokens: u.output_tokens,
                    steps: p.bound.steps,
                }
            }
            // A tool's declared cost is its actual cost; an LLM call with no
            // usage report is charged its worst case.
            None => p.bound,
        };
        let settlement = run.ledger.settle(p.reservation, cost).map_err(|_| KernelError::UnknownAccount(p.account))?;

        let oversized = match (&outcome, run.settings.get(&p.account).and_then(|s| s.max_tool_result_tokens)) {
            (Outcome::Ok { value }, Some(max)) if p.effect_kind == "tool" => estimate_tokens(value) > max,
            _ => false,
        };
        let entry = Entry::Result { effect_id, outcome: outcome.clone(), cost, overshoot: settlement.overshoot, oversized };
        Self::append(store.as_ref(), run_id, run, entry)?;
        Ok(match outcome {
            Outcome::Ok { value } => Some(run.store_value(value, oversized)),
            Outcome::Error { .. } => None,
        })
    }

    /// Start a sub-run with its own budget, carved from `parent`'s (spec G2).
    pub fn spawn(
        &mut self,
        run_id: &str,
        task_path: &str,
        parent: AccountId,
        mut budget: BudgetConfig,
    ) -> Result<AccountId, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        let parent_settings = run.settings(parent)?.clone();
        // A sub-run can't outlive its parent, and inherits caps it doesn't set.
        budget.deadline_ms = match (budget.deadline_ms, parent_settings.deadline_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        budget.max_call_input_tokens = budget.max_call_input_tokens.or(parent_settings.max_call_input_tokens);
        budget.max_tool_result_tokens = budget.max_tool_result_tokens.or(parent_settings.max_tool_result_tokens);
        let identity = run.next_identity(task_path);
        let args = serde_json::to_value(&budget.limits).expect("limits serialize");
        let digest = effect_digest("spawn", "sub-run", &args);

        let account = match run.mode {
            Mode::Replay => {
                let rec = Self::match_recorded(run, &identity, "spawn", "sub-run", &args, &digest)?;
                if let Recorded::Refused { refusal, .. } = rec {
                    let refusal = refusal.clone();
                    run.consumed.insert(identity);
                    return Err(KernelError::Refused(refusal));
                }
                if let Recorded::SubRun { budget: recorded, .. } = rec {
                    // Use the recorded deadline, so time-based checks replay identically.
                    budget.deadline_ms = recorded.deadline_ms;
                }
                run.consumed.insert(identity);
                run.ledger.open_child(parent, budget.limits, true).map_err(|_| KernelError::UnknownAccount(parent))?
            }
            Mode::Live => match run.ledger.open_child(parent, budget.limits, false) {
                Ok(account) => {
                    let entry = Entry::SubRunStarted {
                        identity,
                        parent_account: parent,
                        account,
                        budget: budget.clone(),
                        digest,
                    };
                    Self::append(store.as_ref(), run_id, run, entry)?;
                    account
                }
                Err(e) => {
                    let refusal = ledger_refusal(e, "this sub-run's budget");
                    let entry = Entry::Refused {
                        identity,
                        effect_kind: "spawn".into(),
                        target: "sub-run".into(),
                        args,
                        digest,
                        refusal: refusal.clone(),
                    };
                    Self::append(store.as_ref(), run_id, run, entry)?;
                    return Err(KernelError::Refused(refusal));
                }
            },
        };
        run.settings.insert(
            account,
            Settings {
                deadline_ms: budget.deadline_ms,
                max_call_input_tokens: budget.max_call_input_tokens,
                max_tool_result_tokens: budget.max_tool_result_tokens,
            },
        );
        Ok(account)
    }

    /// End a sub-run: unused budget returns to its parent. Ending one that
    /// already ended (for example, because its parent ended) does nothing.
    pub fn end_sub_run(&mut self, run_id: &str, account: AccountId) -> Result<CostVector, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        match run.ledger.account(account) {
            Some(a) if a.closed => return Ok(a.spent),
            None => return Err(KernelError::UnknownAccount(account)),
            _ => {}
        }
        let spent = run.ledger.close_child(account).map_err(|_| KernelError::UnknownAccount(account))?;
        if run.mode == Mode::Live {
            Self::append(store.as_ref(), run_id, run, Entry::SubRunEnded { account, spent })?;
        }
        Ok(spent)
    }

    /// Remaining budget, spend and deadline for an account.
    pub fn account_status(&self, run_id: &str, account: AccountId) -> Result<AccountStatus, KernelError> {
        let run = self.runs.get(run_id).ok_or_else(|| KernelError::UnknownRun(run_id.into()))?;
        let a = run.ledger.account(account).ok_or(KernelError::UnknownAccount(account))?;
        Ok(AccountStatus {
            remaining: run.ledger.remaining(account),
            spent: a.spent,
            deadline_ms: run.settings.get(&account).and_then(|s| s.deadline_ms),
        })
    }

    /// Read a stored value.
    pub fn reveal(&self, run_id: &str, value_id: u64) -> Result<Value, KernelError> {
        let run = self.runs.get(run_id).ok_or_else(|| KernelError::UnknownRun(run_id.into()))?;
        run.values.get(value_id as usize).map(|v| v.value.clone()).ok_or(KernelError::UnknownValue(value_id))
    }

    /// Finish a run. Open sub-runs are ended first. In replay, checks every
    /// recorded call was made and the output matches.
    pub fn end_run(
        &mut self,
        run_id: &str,
        status: &str,
        output: Option<Value>,
        error: Option<String>,
    ) -> Result<CostVector, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        let mut child = 1;
        while let Some(a) = run.ledger.account(child) {
            if a.parent == Some(Ledger::ROOT) && !a.closed {
                let spent = run.ledger.close_child(child).map_err(|_| KernelError::UnknownAccount(child))?;
                if run.mode == Mode::Live {
                    Self::append(store.as_ref(), run_id, run, Entry::SubRunEnded { account: child, spent })?;
                }
            }
            child += 1;
        }
        run.ended = true;
        let spent = run.ledger.account(Ledger::ROOT).map(|a| a.spent).unwrap_or_default();
        let output_digest = output.as_ref().map(|o| hex(&canonical::digest(o)));
        match run.mode {
            Mode::Live => {
                let entry = Entry::RunEnded { status: status.into(), output, output_digest, error, spent };
                Self::append(store.as_ref(), run_id, run, entry)?;
            }
            Mode::Replay => {
                let unconsumed: Vec<CallIdentity> =
                    run.recorded.keys().filter(|id| !run.consumed.contains(*id)).cloned().collect();
                if !unconsumed.is_empty() {
                    return Err(KernelError::Divergence(Divergence::Unconsumed { identities: unconsumed }));
                }
                if status == "completed" && run.recorded_output_digest.is_some() && run.recorded_output_digest != output_digest
                {
                    return Err(KernelError::Divergence(Divergence::OutputChanged));
                }
            }
        }
        Ok(spent)
    }

    /// Release a finished run's in-memory state.
    pub fn close(&mut self, run_id: &str) {
        self.runs.remove(run_id);
    }

    /// All journal entries of a run, after checking the hash chain.
    pub fn entries(&self, run_id: &str) -> Result<Vec<StoredEntry>, KernelError> {
        let entries = self.store.read(run_id)?;
        if entries.is_empty() {
            return Err(KernelError::RunNotFound(run_id.into()));
        }
        verify_chain(&entries).map_err(|seq| KernelError::ChainBroken { run_id: run_id.into(), seq })?;
        Ok(entries)
    }

    pub fn list_runs(&self) -> Result<Vec<String>, KernelError> {
        Ok(self.store.list_runs()?)
    }
}

#[cfg(test)]
mod tests;
