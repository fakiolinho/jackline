//! The run state machine.
//!
//! - M1: live recording and offline replay.
//! - M2: budgets (spec G2). Every effect reserves its worst-case cost before
//!   it runs; sub-runs are carved from their parent; deadlines and oversized
//!   tool results are enforced.
//! - M3: capabilities and data flow (spec G3, G4). Tools are called through
//!   capabilities that can only narrow; every value carries labels; host code
//!   reads values through `reveal`, which raises the account's context label;
//!   every tool call is checked against the policy using the context label
//!   and each argument's label.
//!
//! Refusals are journaled and repeated in replay. The kernel is sans-IO: it
//! never calls a model or a tool. See docs/spec/kernel-architecture.md.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use jackline_budget::{AccountId, CostVector, Ledger, LedgerError, ReservationId};
use jackline_policy::{
    glob, CallView, Constraint, Decision, ExtractionSchema, Finding, Integrity, Label, LabelSpec,
    Policy, Readers, ValueLabels,
};
use serde_json::{json, Value};

use crate::canonical::{self, hex};
use crate::entry::{
    verify_chain, BudgetConfig, CallIdentity, EffectClass, Entry, Outcome, Refusal, StoredEntry,
};
use crate::pricing::{PriceBook, Usage, PRICE_TABLE_VERSION};
use crate::store::{JournalStore, StoreError};

pub const JACKLINE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Why a replay doesn't match its recording (spec G7).
#[derive(Debug, Clone, PartialEq)]
pub enum Divergence {
    /// This run made a call the recording doesn't have.
    Missing {
        identity: CallIdentity,
        effect_kind: String,
        target: String,
    },
    /// The call at this position differs from the recorded one.
    Changed {
        identity: CallIdentity,
        recorded_target: String,
        target: String,
        recorded_args: Value,
        args: Value,
    },
    /// The recording has the intent but no result: the original run crashed mid-call.
    Incomplete {
        identity: CallIdentity,
        target: String,
    },
    /// The recording has calls this run never made.
    Unconsumed { identities: Vec<CallIdentity> },
    /// Every call matched, but the agent returned something different.
    OutputChanged,
    /// Resume with `allow_code_change`: the recorded call at this position
    /// was irreversible and went through, and this run's call there differs.
    /// It is never run in its place (spec G8, G9).
    IrreversibleChanged {
        identity: CallIdentity,
        recorded_target: String,
        target: String,
        recorded_args: Value,
        args: Value,
    },
}

impl Divergence {
    /// The `Changed` divergence at the same position, for an irreversible recorded call.
    fn irreversible(self) -> Self {
        match self {
            Divergence::Changed {
                identity,
                recorded_target,
                target,
                recorded_args,
                args,
            } => Divergence::IrreversibleChanged {
                identity,
                recorded_target,
                target,
                recorded_args,
                args,
            },
            other => other,
        }
    }

    /// Does the message start with the call's position (`at root#1: ...`)?
    fn has_position(&self) -> bool {
        !matches!(
            self,
            Divergence::Unconsumed { .. } | Divergence::OutputChanged
        )
    }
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
            Divergence::IrreversibleChanged { identity, recorded_target, target, recorded_args, args } => {
                write!(
                    f,
                    "at {identity}: the recorded irreversible call to `{recorded_target}` went through, and this run's call there is different (`{target}`)\n  recorded: {}\n  this run: {}\nallow_code_change never runs a changed call in place of an irreversible one that happened. Resume with the code that recorded the run, or start a new run.",
                    truncate(recorded_args),
                    truncate(args)
                )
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
    #[error("run `{0}` already exists in this journal; continue it with jl.resume, or start a new run with another run_id")]
    RunExists(String),
    #[error("run `{0}` is not in this journal")]
    RunNotFound(String),
    #[error("no call `{call}` in run `{run_id}`; calls look like root#3 or root/0/1#0")]
    UnknownCall { run_id: String, call: String },
    #[error("run `{0}` is not open")]
    UnknownRun(String),
    #[error("run `{0}` has already ended")]
    RunEnded(String),
    #[error("effect {0} is not pending in this run")]
    UnknownEffect(u64),
    #[error("value {0} does not exist in this run")]
    UnknownValue(u64),
    #[error("value {value_id} has no field `{field}`")]
    UnknownField { value_id: u64, field: String },
    #[error("account {0} does not exist or has ended")]
    UnknownAccount(u32),
    #[error("capability {0} does not exist")]
    UnknownCapability(u32),
    #[error("the journal for run `{run_id}` is damaged or was edited, starting at entry {seq}")]
    ChainBroken { run_id: String, seq: u64 },
    #[error("replay diverged{sep} {div}", sep = if .0.has_position() { "" } else { ":" }, div = .0)]
    Divergence(Divergence),
    /// A grant, sub-run or relabel was refused.
    #[error("{}", .0.message)]
    Refused(Refusal),
    #[error("run `{run_id}` was recorded with code {recorded}, but this is {current}; resume with allow_code_change=True to continue anyway")]
    CodeChanged {
        run_id: String,
        recorded: String,
        current: String,
    },
    #[error("run `{0}` already finished with status `{1}`; only paused, in-doubt or crashed runs can be resumed")]
    RunFinished(String, String),
    #[error("no pending approval `{0}` in this run")]
    UnknownApproval(String),
    #[error("no in-doubt call `{0}` in this run")]
    UnknownInDoubt(String),
    /// The journal store found an edit the hash chain can't show: an
    /// unknown field, a changed kind, or removed last entries.
    #[error("the journal was edited: {0}")]
    Tampered(String),
    #[error("invalid extraction schema: {0}")]
    InvalidExtraction(String),
    #[error(transparent)]
    Store(StoreError),
}

impl From<StoreError> for KernelError {
    fn from(e: StoreError) -> Self {
        match e.tampered_detail() {
            Some(detail) => KernelError::Tampered(detail.to_string()),
            None => KernelError::Store(e),
        }
    }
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

/// A reference to a stored value (or one of its top-level fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputRef {
    pub value_id: u64,
    pub field: Option<String>,
}

/// Where an argument's content came from.
#[derive(Debug, Clone, Default)]
pub struct ArgSource {
    /// The argument is exactly this handle, unmodified: it keeps the handle's label.
    pub bare: Option<InputRef>,
    /// Handles nested inside a composite argument: their labels are joined in.
    pub nested: Vec<InputRef>,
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
    /// Values whose content flows into this effect, e.g. handles in a prompt.
    pub inputs: Vec<InputRef>,
    /// For tool calls: where each top-level argument came from.
    pub arg_sources: BTreeMap<String, ArgSource>,
    /// For tool calls: the capability used.
    pub capability: Option<u32>,
    /// For tool calls: what the tool declares about its output.
    pub output_label: Option<LabelSpec>,
    /// For quarantined extraction (`effect_kind == "extract"`): the JSON schema
    /// the tool-less model's reply must match. The kernel labels each top-level
    /// field `untrusted_typed` or `untrusted` from this schema after validating
    /// the result.
    pub extract_schema: Option<Value>,
    /// For tools with a manifest (MCP): the digest of its current manifest.
    pub manifest_digest: Option<String>,
    /// The host asked for a human's approval regardless of policy (spec G5).
    pub host_approval: bool,
    /// For tool calls a model proposed: the model's output. The call, and every
    /// argument that isn't an unmodified handle, carries its label (spec G4).
    pub proposed_by: Option<InputRef>,
    pub now_ms: u64,
}

impl EffectRequest {
    /// A request with no budget, label or capability information.
    pub fn basic(task_path: &str, effect_kind: &str, target: &str, args: Value) -> Self {
        EffectRequest {
            task_path: task_path.into(),
            effect_kind: effect_kind.into(),
            target: target.into(),
            args,
            effect_class: EffectClass::ReadOnly,
            mocked: false,
            account: Ledger::ROOT,
            cost: CostRequest::default(),
            inputs: vec![],
            arg_sources: BTreeMap::new(),
            capability: None,
            output_label: None,
            extract_schema: None,
            manifest_digest: None,
            host_approval: false,
            proposed_by: None,
            now_ms: 0,
        }
    }
}

/// The kernel's answer to a proposal.
#[derive(Debug, Clone, PartialEq)]
pub enum Proposal {
    /// Execute the effect, then call `complete` with its outcome.
    Allowed {
        effect_id: u64,
        identity: CallIdentity,
        idempotency_key: String,
        deadline_ms: Option<u64>,
    },
    /// Replay: don't execute; here is what happened in the recording.
    Replayed {
        identity: CallIdentity,
        result: Replayed,
    },
    /// Not allowed. Journaled; replay refuses the same way.
    Refused {
        identity: CallIdentity,
        refusal: Refusal,
    },
    /// A human must decide. Call `decide` with the approval's ID (spec G5).
    NeedsApproval(ApprovalRequest),
    /// Resume found an irreversible call that may or may not have happened
    /// before the crash. It is never re-run automatically: call `resolve_in_doubt` (spec G8).
    InDoubt(InDoubtInfo),
}

/// What a human is asked to approve. The summary is written by the kernel
/// from the real call, never by the model (spec G5).
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    /// Stable across processes: the call's identity.
    pub approval_id: String,
    pub identity: CallIdentity,
    pub target: String,
    pub args: Value,
    pub arg_labels: BTreeMap<String, Label>,
    pub call_label: Label,
    pub summary: String,
    pub findings: Vec<Finding>,
    /// Binds the decision to these exact arguments and their labels.
    pub digest: String,
    pub requested_at_ms: u64,
    pub expires_ms: u64,
}

/// An irreversible call with a recorded intent and no recorded result.
#[derive(Debug, Clone, PartialEq)]
pub struct InDoubtInfo {
    pub identity: CallIdentity,
    pub target: String,
    pub args: Value,
    pub idempotency_key: String,
}

/// A human's answer to an approval request.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalDecision {
    pub approve: bool,
    pub by: String,
    pub reason: String,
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
    pub context: Label,
}

/// Limits on a new capability, all optional.
#[derive(Debug, Clone, Default)]
pub struct Narrowing {
    pub max_calls: Option<u32>,
    pub expires_ms: Option<u64>,
    pub constraints: BTreeMap<String, Vec<Constraint>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Live,
    /// Read-only re-run of a recording: nothing executes, nothing is written.
    Replay,
    /// Continue a crashed, paused or in-doubt run: recorded results are
    /// reused, new effects run live and are appended to the same journal.
    Resume,
}

#[derive(Clone)]
enum Recorded {
    Effect {
        effect_kind: String,
        target: String,
        args: Value,
        digest: String,
        cost_bound: CostVector,
        effect_id: u64,
        effect_class: EffectClass,
        idempotency_key: String,
        result: Option<(Outcome, CostVector, bool, Option<ValueLabels>)>,
    },
    Refused {
        effect_kind: String,
        target: String,
        args: Value,
        digest: String,
        refusal: Refusal,
    },
    SubRun {
        digest: String,
        budget: BudgetConfig,
    },
}

impl Recorded {
    fn target(&self) -> (&str, &str, &Value, &str) {
        match self {
            Recorded::Effect {
                effect_kind,
                target,
                args,
                digest,
                ..
            }
            | Recorded::Refused {
                effect_kind,
                target,
                args,
                digest,
                ..
            } => (effect_kind, target, args, digest),
            Recorded::SubRun { digest, .. } => ("spawn", "sub-run", &Value::Null, digest),
        }
    }
}

/// What the live checks found.
struct LiveCheck {
    bound: CostVector,
    reservation: ReservationId,
    deadline_ms: Option<u64>,
    chain: Vec<u32>,
    call_label: Label,
    flow_label: Label,
    arg_labels: BTreeMap<String, (Value, Label)>,
    /// `Some`: a human must approve, for these reasons.
    approval: Option<Vec<Finding>>,
}

/// The approval summary a human sees, written by the kernel from the real
/// call and its labels, never by the model (spec G5).
fn render_summary(
    target: &str,
    args: &BTreeMap<String, (Value, Label)>,
    call_label: &Label,
    findings: &[Finding],
) -> String {
    let mut out = format!("Call `{target}`");
    if args.is_empty() {
        out.push_str(
            " with no arguments
",
        );
    } else {
        out.push_str(
            " with:
",
        );
        for (name, (value, label)) in args {
            out.push_str(&format!(
                "  {name} = {}    [{label}]
",
                truncate(value)
            ));
        }
    }
    out.push_str(&format!(
        "Decided in context: [{call_label}]
"
    ));
    out.push_str(
        "Why a human is asked:
",
    );
    for f in findings {
        out.push_str(&format!(
            "  - {}: {}
",
            f.rule, f.why
        ));
    }
    out
}

/// Per-account settings beyond the ledger's limits.
#[derive(Debug, Clone)]
struct Settings {
    deadline_ms: Option<u64>,
    max_call_input_tokens: Option<u64>,
    max_tool_result_tokens: Option<u64>,
    /// Everything host code in this account has revealed (spec G4). Never goes down.
    context: Label,
    approvals_used: u64,
    max_approvals: Option<u64>,
    approval_ttl_ms: u64,
}

const DEFAULT_APPROVAL_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// Everything needed to finish a proposal once a human decides.
#[derive(Clone)]
struct PendingApproval {
    req: EffectRequest,
    identity: CallIdentity,
    digest: String,
    request: ApprovalRequest,
    bound: CostVector,
    reservation: ReservationId,
    deadline_ms: Option<u64>,
    chain: Vec<u32>,
    call_label: Label,
    flow_label: Label,
}

/// An approval request a paused run is waiting on.
#[derive(Debug, Clone)]
struct RecordedRequest {
    digest: String,
    requested_at_ms: u64,
    expires_ms: u64,
}

/// An in-doubt call waiting for `resolve_in_doubt`.
struct InDoubtState {
    req: EffectRequest,
    identity: CallIdentity,
    digest: String,
    old_effect_id: u64,
    bound: CostVector,
    /// Resume with `allow_code_change`: this run's call differs from the
    /// in-doubt recorded one. If the recorded one went through, the run stops.
    changed: Option<Divergence>,
}

struct Capability {
    tool: String,
    holders: HashSet<AccountId>,
    parent: Option<u32>,
    max_calls: Option<u32>,
    calls: u32,
    expires_ms: Option<u64>,
    constraints: BTreeMap<String, Vec<Constraint>>,
    manifest_digest: Option<String>,
}

#[derive(Clone)]
struct Pending {
    reservation: ReservationId,
    bound: CostVector,
    model: Option<String>,
    effect_kind: String,
    account: AccountId,
    source: String,
    /// The label every result of this call starts from (context joined with inputs).
    flow_label: Label,
    output_label: Option<LabelSpec>,
    extract_schema: Option<Value>,
}

struct StoredValue {
    value: Value,
    oversized: bool,
    labels: ValueLabels,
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
    policy: Policy,
    allowed_tools: Option<Vec<String>>,
    capabilities: Vec<Capability>,
    approvals_enabled: bool,
    pending_approvals: HashMap<String, PendingApproval>,
    in_doubt: HashMap<String, InDoubtState>,
    // Replay and resume.
    recorded: BTreeMap<CallIdentity, Recorded>,
    consumed: HashSet<CallIdentity>,
    recorded_output_digest: Option<String>,
    /// Approval requests in the recording with no decision yet (a paused run).
    recorded_requests: HashMap<CallIdentity, RecordedRequest>,
    /// Decisions supplied when resuming, by approval ID.
    supplied: HashMap<String, ApprovalDecision>,
    /// In-doubt calls settled as "didn't happen", by identity.
    not_committed: HashSet<CallIdentity>,
    /// Resume only: still re-running recorded work, so bookkeeping entries
    /// (grants, reveals) already in the journal aren't written twice.
    catching_up: bool,
    /// Resume with allow_code_change: mismatches are reported, not fatal (spec G9).
    lenient: bool,
    mismatches: Vec<String>,
}

impl RunState {
    fn new(
        mode: Mode,
        budget: &BudgetConfig,
        prices: PriceBook,
        policy: Policy,
        allowed_tools: Option<Vec<String>>,
        approvals_enabled: bool,
    ) -> Self {
        let mut settings = HashMap::new();
        settings.insert(
            Ledger::ROOT,
            Settings {
                deadline_ms: budget.deadline_ms,
                max_call_input_tokens: budget.max_call_input_tokens,
                max_tool_result_tokens: budget.max_tool_result_tokens,
                // The agent's inputs come from the host, which is trusted (spec section 3).
                context: Label::trusted_public(),
                approvals_used: 0,
                max_approvals: budget.max_approvals,
                approval_ttl_ms: budget.approval_ttl_ms.unwrap_or(DEFAULT_APPROVAL_TTL_MS),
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
            policy,
            allowed_tools,
            capabilities: Vec::new(),
            approvals_enabled,
            pending_approvals: HashMap::new(),
            in_doubt: HashMap::new(),
            recorded: BTreeMap::new(),
            consumed: HashSet::new(),
            recorded_output_digest: None,
            recorded_requests: HashMap::new(),
            supplied: HashMap::new(),
            not_committed: HashSet::new(),
            catching_up: false,
            lenient: false,
            mismatches: Vec::new(),
        }
    }

    fn next_identity(&mut self, task_path: &str) -> CallIdentity {
        let seq = self.task_seq.entry(task_path.to_string()).or_insert(0);
        let id = CallIdentity {
            task_path: task_path.to_string(),
            seq: *seq,
        };
        *seq += 1;
        id
    }

    fn store_value(&mut self, value: Value, oversized: bool, labels: ValueLabels) -> u64 {
        self.values.push(StoredValue {
            value,
            oversized,
            labels,
        });
        (self.values.len() - 1) as u64
    }

    fn settings(&self, account: AccountId) -> Result<&Settings, KernelError> {
        match self.ledger.account(account) {
            Some(a) if !a.closed => self
                .settings
                .get(&account)
                .ok_or(KernelError::UnknownAccount(account)),
            _ => Err(KernelError::UnknownAccount(account)),
        }
    }

    fn label_of(&self, r: &InputRef) -> Result<Label, KernelError> {
        let v = self
            .values
            .get(r.value_id as usize)
            .ok_or(KernelError::UnknownValue(r.value_id))?;
        Ok(v.labels.of(r.field.as_deref()))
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

    /// The capability and its ancestors, nearest first.
    fn cap_chain(&self, cap: u32) -> Vec<u32> {
        let mut out = vec![cap];
        let mut cur = cap;
        while let Some(p) = self.capabilities.get(cur as usize).and_then(|c| c.parent) {
            out.push(p);
            cur = p;
        }
        out
    }
}

/// The digest of what an effect does: kind, target and arguments.
pub fn effect_digest(effect_kind: &str, target: &str, args: &Value) -> String {
    hex(&canonical::digest(
        &json!({ "kind": effect_kind, "target": target, "args": args }),
    ))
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

/// What a model is told when one of its tool calls is refused. Fixed text per
/// refusal code: it never repeats argument values, which may be attacker
/// content (spec G4).
pub fn model_message(code: &str) -> &'static str {
    match code {
        "budget" => "Refused: this run's budget doesn't allow that call. Don't retry it; finish with what you have.",
        "deadline" => "Refused: this run is out of time. Stop and give your final answer now.",
        "policy" => "Refused by policy: that action isn't allowed in this context. Don't retry it in another form.",
        "approval_required" | "approval_denied" | "approval_expired" => {
            "Refused: a human did not approve that action. Don't retry it."
        }
        "capability" | "manifest_changed" => "Refused: that tool isn't available for this call.",
        "context_too_large" | "oversized_input" => "Refused: too much input. Work with less context.",
        _ => "Refused: that action isn't allowed.",
    }
}

fn refusal(code: &str, message: String) -> Refusal {
    Refusal {
        code: code.into(),
        message,
        dimension: None,
        needed: None,
        available: None,
        findings: vec![],
    }
}

fn ledger_refusal(e: LedgerError, what: &str) -> Refusal {
    match e {
        LedgerError::Exceeded(x) => {
            let (needed, available, unit) = if x.dimension == "usd_micros" {
                (
                    format!("${:.6}", x.needed as f64 / 1e6),
                    format!("${:.6}", x.available as f64 / 1e6),
                    "money",
                )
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
                findings: vec![],
            }
        }
        other => refusal("budget", other.to_string()),
    }
}

fn policy_refusal(code: &str, tool: &str, findings: Vec<Finding>) -> Refusal {
    let head = if code == "policy" {
        format!("refused by policy: `{tool}`")
    } else {
        format!(
            "`{tool}` needs a human's approval, and this run has no approver; pass approver= to jl.start or jl.resume"
        )
    };
    let lines: Vec<String> = findings
        .iter()
        .map(|f| format!("  - {}: {}", f.rule, f.why))
        .collect();
    Refusal {
        code: code.into(),
        message: format!("{head}\n{}", lines.join("\n")),
        dimension: None,
        needed: None,
        available: None,
        findings,
    }
}

pub struct Kernel {
    store: Arc<dyn JournalStore>,
    runs: HashMap<String, RunState>,
}

impl Kernel {
    pub fn new(store: Arc<dyn JournalStore>) -> Self {
        Self {
            store,
            runs: HashMap::new(),
        }
    }

    fn run_mut(&mut self, run_id: &str) -> Result<&mut RunState, KernelError> {
        let run = self
            .runs
            .get_mut(run_id)
            .ok_or_else(|| KernelError::UnknownRun(run_id.into()))?;
        if run.ended {
            return Err(KernelError::RunEnded(run_id.into()));
        }
        Ok(run)
    }

    fn run_ref(&self, run_id: &str) -> Result<&RunState, KernelError> {
        self.runs
            .get(run_id)
            .ok_or_else(|| KernelError::UnknownRun(run_id.into()))
    }

    fn append(
        store: &dyn JournalStore,
        run_id: &str,
        run: &mut RunState,
        entry: Entry,
    ) -> Result<(), KernelError> {
        if run.mode == Mode::Replay {
            return Ok(());
        }
        // While a resumed run re-runs recorded work, its bookkeeping is already in the journal.
        if run.mode == Mode::Resume
            && run.catching_up
            && matches!(
                entry,
                Entry::GrantIssued { .. }
                    | Entry::Reveal { .. }
                    | Entry::Relabel { .. }
                    | Entry::SubRunEnded { .. }
            )
        {
            return Ok(());
        }
        let stored = StoredEntry::new(run_id, run.next_seq, run.last_hash, entry);
        store.append(std::slice::from_ref(&stored))?;
        run.next_seq += 1;
        run.last_hash = stored.hash;
        Ok(())
    }

    /// Start recording a new run.
    #[allow(clippy::too_many_arguments)]
    pub fn start_run(
        &mut self,
        run_id: &str,
        input: Value,
        code_version: Option<String>,
        now_ms: u64,
        budget: BudgetConfig,
        prices: PriceBook,
        policy: Policy,
        allowed_tools: Option<Vec<String>>,
        approvals_enabled: bool,
    ) -> Result<(), KernelError> {
        if self.runs.contains_key(run_id) || !self.store.read(run_id)?.is_empty() {
            return Err(KernelError::RunExists(run_id.into()));
        }
        let mut run = RunState::new(
            Mode::Live,
            &budget,
            prices.clone(),
            policy.clone(),
            allowed_tools.clone(),
            approvals_enabled,
        );
        let entry = Entry::RunStarted {
            input,
            code_version,
            jackline_version: JACKLINE_VERSION.into(),
            started_at_ms: now_ms,
            budget,
            price_table: PRICE_TABLE_VERSION.into(),
            prices,
            policy,
            allowed_tools,
            approvals_enabled,
        };
        Self::append(self.store.as_ref(), run_id, &mut run, entry)?;
        self.runs.insert(run_id.into(), run);
        Ok(())
    }

    /// Read and verify a recording. Returns the run's state in `mode`, its
    /// input, recorded code version and final status (if it ended).
    fn load(
        &self,
        run_id: &str,
        mode: Mode,
    ) -> Result<(RunState, Value, Option<String>, Option<String>), KernelError> {
        let entries = self.store.read(run_id)?;
        if entries.is_empty() {
            return Err(KernelError::RunNotFound(run_id.into()));
        }
        verify_chain(&entries).map_err(|seq| KernelError::ChainBroken {
            run_id: run_id.into(),
            seq,
        })?;
        let (last_seq, last_hash) = (entries.last().unwrap().seq, entries.last().unwrap().hash);

        let mut run: Option<RunState> = None;
        let mut input = Value::Null;
        let mut code = None;
        let mut status = None;
        let mut recorded = BTreeMap::new();
        let mut by_effect: HashMap<u64, CallIdentity> = HashMap::new();
        let mut requests: HashMap<CallIdentity, RecordedRequest> = HashMap::new();
        let mut not_committed = HashSet::new();
        let mut output_digest = None;
        let mut next_effect_id = 0;
        for stored in entries {
            match stored.entry {
                Entry::RunStarted {
                    input: i,
                    code_version,
                    budget,
                    prices,
                    policy,
                    allowed_tools,
                    approvals_enabled,
                    ..
                } => {
                    input = i;
                    code = code_version;
                    run = Some(RunState::new(
                        mode,
                        &budget,
                        prices,
                        policy,
                        allowed_tools,
                        approvals_enabled,
                    ));
                }
                Entry::Intent {
                    effect_id,
                    identity,
                    effect_kind,
                    target,
                    args,
                    digest,
                    cost_bound,
                    effect_class,
                    idempotency_key,
                    ..
                } => {
                    next_effect_id = next_effect_id.max(effect_id + 1);
                    by_effect.insert(effect_id, identity.clone());
                    requests.remove(&identity);
                    recorded.insert(
                        identity,
                        Recorded::Effect {
                            effect_kind,
                            target,
                            args,
                            digest,
                            cost_bound,
                            effect_id,
                            effect_class,
                            idempotency_key,
                            result: None,
                        },
                    );
                }
                Entry::Result {
                    effect_id,
                    outcome,
                    cost,
                    oversized,
                    labels,
                    ..
                } => {
                    if let Some(Recorded::Effect { result, .. }) = by_effect
                        .get(&effect_id)
                        .and_then(|id| recorded.get_mut(id))
                    {
                        *result = Some((outcome, cost, oversized, labels));
                    }
                }
                Entry::Refused {
                    identity,
                    effect_kind,
                    target,
                    args,
                    digest,
                    refusal,
                } => {
                    requests.remove(&identity);
                    recorded.insert(
                        identity,
                        Recorded::Refused {
                            effect_kind,
                            target,
                            args,
                            digest,
                            refusal,
                        },
                    );
                }
                Entry::SubRunStarted {
                    identity,
                    budget,
                    digest,
                    ..
                } => {
                    recorded.insert(identity, Recorded::SubRun { digest, budget });
                }
                Entry::ApprovalRequested {
                    identity,
                    account,
                    digest,
                    requested_at_ms,
                    expires_ms,
                    ..
                } => {
                    if let Some(run) = run.as_mut() {
                        if let Some(settings) = run.settings.get_mut(&account) {
                            settings.approvals_used = settings.approvals_used.saturating_add(1);
                        }
                    }
                    requests.insert(
                        identity,
                        RecordedRequest {
                            digest,
                            requested_at_ms,
                            expires_ms,
                        },
                    );
                }
                Entry::InDoubtResolved {
                    identity,
                    committed,
                    ..
                } => {
                    if !committed {
                        not_committed.insert(identity);
                    }
                }
                Entry::RunEnded {
                    output_digest: d,
                    status: st,
                    ..
                } => {
                    output_digest = d;
                    status = Some(st);
                }
                Entry::Resumed { .. } => status = None,
                Entry::SubRunEnded { .. }
                | Entry::GrantIssued { .. }
                | Entry::Reveal { .. }
                | Entry::Relabel { .. }
                | Entry::ApprovalDecided { .. } => {}
            }
        }
        let mut run = run.ok_or_else(|| KernelError::RunNotFound(run_id.into()))?;
        run.recorded = recorded;
        run.recorded_output_digest = output_digest;
        run.recorded_requests = requests;
        run.not_committed = not_committed;
        // New effects get new IDs: results are matched to intents by ID.
        run.next_effect_id = next_effect_id;
        run.next_seq = last_seq + 1;
        run.last_hash = last_hash;
        Ok((run, input, code, status))
    }

    /// Open a recorded run for offline replay. Returns the run's recorded input.
    /// Replay never writes to the journal.
    pub fn open_replay(&mut self, run_id: &str, replay_key: &str) -> Result<Value, KernelError> {
        let (run, input, _, _) = self.load(run_id, Mode::Replay)?;
        self.runs.insert(replay_key.into(), run);
        Ok(input)
    }

    /// Reopen a crashed, paused or in-doubt run to continue it (spec G8, G9).
    /// Recorded results are reused; new effects run live and are appended to
    /// the same journal. If `code_version` differs from the recorded one, this
    /// refuses unless `allow_code_change`, in which case calls that no longer
    /// match are reported (see `end_run`) instead of failing. Returns the
    /// run's recorded input.
    pub fn open_resume(
        &mut self,
        run_id: &str,
        code_version: Option<String>,
        allow_code_change: bool,
        now_ms: u64,
    ) -> Result<Value, KernelError> {
        if self.runs.contains_key(run_id) {
            return Err(KernelError::RunExists(run_id.into()));
        }
        let (mut run, input, recorded_code, status) = self.load(run_id, Mode::Resume)?;
        if let Some(st) = status {
            if st != "paused" && st != "in_doubt" {
                return Err(KernelError::RunFinished(run_id.into(), st));
            }
        }
        let code_changed = matches!((&recorded_code, &code_version), (Some(a), Some(b)) if a != b);
        if code_changed && !allow_code_change {
            return Err(KernelError::CodeChanged {
                run_id: run_id.into(),
                recorded: recorded_code.unwrap_or_default(),
                current: code_version.unwrap_or_default(),
            });
        }
        run.lenient = allow_code_change;
        let entry = Entry::Resumed {
            code_version,
            code_changed,
            jackline_version: JACKLINE_VERSION.into(),
            resumed_at_ms: now_ms,
        };
        Self::append(self.store.as_ref(), run_id, &mut run, entry)?;
        run.catching_up = true;
        self.runs.insert(run_id.into(), run);
        Ok(input)
    }

    /// Supply a human's decision for a paused run's approval request, before
    /// or during a resume. It's applied when the agent reaches that call again,
    /// and only if the call is unchanged.
    pub fn supply_decision(
        &mut self,
        run_id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), KernelError> {
        let run = self.run_mut(run_id)?;
        run.supplied.insert(approval_id.into(), decision);
        Ok(())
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

    /// The label of each argument (spec G4): an unmodified handle keeps its
    /// own label; anything else gets the context label joined with every
    /// handle nested inside it.
    fn arg_labels(
        run: &RunState,
        req: &EffectRequest,
        context: &Label,
    ) -> Result<BTreeMap<String, (Value, Label)>, Refusal> {
        let mut out = BTreeMap::new();
        if let Value::Object(map) = &req.args {
            for (name, value) in map {
                let src = req.arg_sources.get(name);
                let label = match src.and_then(|s| s.bare.as_ref()) {
                    Some(r) => run
                        .label_of(r)
                        .map_err(|e| refusal("capability", e.to_string()))?,
                    None => {
                        let mut l = context.clone();
                        for r in src.map(|s| s.nested.as_slice()).unwrap_or_default() {
                            l = l.join(
                                &run.label_of(r)
                                    .map_err(|e| refusal("capability", e.to_string()))?,
                            );
                        }
                        l
                    }
                };
                out.insert(name.clone(), (value.clone(), label));
            }
        }
        Ok(out)
    }

    /// Capability checks for a tool call (spec G3). Returns the chain to charge.
    fn check_capability(run: &RunState, req: &EffectRequest) -> Result<Vec<u32>, Refusal> {
        let deny = |why: String| {
            refusal(
                "capability",
                format!("`{}` can't be called: {why}", req.target),
            )
        };
        let cap_id = req
            .capability
            .ok_or_else(|| deny("no capability was granted for it (use run.grant)".into()))?;
        let cap = run
            .capabilities
            .get(cap_id as usize)
            .ok_or_else(|| deny(format!("capability {cap_id} doesn't exist")))?;
        if cap.tool != req.target {
            return Err(deny(format!("capability {cap_id} is for `{}`", cap.tool)));
        }
        if !cap.holders.contains(&req.account) {
            return Err(deny(
                "this run or sub-run wasn't given that capability".into(),
            ));
        }
        let chain = run.cap_chain(cap_id);
        for &id in &chain {
            let c = &run.capabilities[id as usize];
            if let Some(exp) = c.expires_ms {
                if req.now_ms >= exp {
                    return Err(deny("its capability has expired".into()));
                }
            }
            if let Some(max) = c.max_calls {
                if c.calls >= max {
                    return Err(deny(format!(
                        "its capability allows {max} call{} and they've been used",
                        if max == 1 { "" } else { "s" }
                    )));
                }
            }
            for (arg, constraints) in &c.constraints {
                let v = req.args.get(arg).unwrap_or(&Value::Null);
                for con in constraints {
                    if !con.check(v) {
                        return Err(deny(format!(
                            "argument `{arg}` = {v} must be {}",
                            con.describe()
                        )));
                    }
                }
            }
        }
        let root = &run.capabilities[*chain.last().unwrap() as usize];
        if let Some(pinned) = &root.manifest_digest {
            if req.manifest_digest.as_ref() != Some(pinned) {
                return Err(refusal(
                    "manifest_changed",
                    format!(
                        "`{}` changed since it was granted (its name, description or schema differs from the pinned version); grant it again to accept the change",
                        req.target
                    ),
                ));
            }
        }
        Ok(chain)
    }

    /// Every check that can refuse a live effect, in order (spec G1).
    fn check_live(run: &mut RunState, req: &EffectRequest) -> Result<LiveCheck, Refusal> {
        let settings = run
            .settings(req.account)
            .map_err(|e| refusal("budget", e.to_string()))?
            .clone();
        if let Some(deadline) = settings.deadline_ms {
            if req.now_ms >= deadline {
                return Err(refusal(
                    "deadline",
                    format!("the run's deadline passed {} ms ago", req.now_ms - deadline),
                ));
            }
        }
        // A call a model proposed is decided by the model: it carries the
        // label of everything the model read (spec G4).
        let context = match &req.proposed_by {
            Some(r) => settings.context.join(
                &run.label_of(r)
                    .map_err(|e| refusal("capability", e.to_string()))?,
            ),
            None => settings.context.clone(),
        };
        let mut chain = vec![];
        let mut flow = context.clone();
        let mut approval: Option<Vec<Finding>> = None;
        let mut arg_labels = BTreeMap::new();
        if req.effect_kind == "tool" {
            chain = Self::check_capability(run, req)?;
            let args = Self::arg_labels(run, req, &context)?;
            let mut asks = match run.policy.decide(&CallView {
                tool: &req.target,
                call_label: &context,
                args: &args,
            }) {
                Decision::Allow => vec![],
                Decision::Refuse(f) => return Err(policy_refusal("policy", &req.target, f)),
                Decision::NeedsApproval(f) => f,
            };
            if req.host_approval {
                asks.push(Finding {
                    rule: "approval=required".into(),
                    rule_index: usize::MAX,
                    why: "the agent's code asked for a human's approval".into(),
                });
            }
            if !asks.is_empty() {
                if !run.approvals_enabled {
                    return Err(policy_refusal("approval_required", &req.target, asks));
                }
                if let Some(max) = settings.max_approvals {
                    if settings.approvals_used >= max {
                        return Err(Refusal {
                            code: "budget".into(),
                            message: format!("`{}` needs a human's approval, but this run has used all {max} of its approvals", req.target),
                            dimension: Some("approvals".into()),
                            needed: Some(1),
                            available: Some(0),
                            findings: asks,
                        });
                    }
                }
                approval = Some(asks);
            }
            for (_, l) in args.values() {
                flow = flow.join(l);
            }
            arg_labels = args;
        }
        if matches!(req.effect_kind.as_str(), "llm" | "extract") {
            for r in &req.inputs {
                let v = run.values.get(r.value_id as usize).ok_or_else(|| {
                    refusal("budget", format!("value {} doesn't exist", r.value_id))
                })?;
                if v.oversized {
                    return Err(refusal(
                        "oversized_input",
                        format!(
                            "a tool result (value {}) is larger than max_tool_result_tokens ({}) and can't go into model context; trim it first",
                            r.value_id,
                            settings.max_tool_result_tokens.unwrap_or(0)
                        ),
                    ));
                }
                flow = flow.join(&v.labels.of(r.field.as_deref()));
            }
            if req.effect_kind == "extract" {
                // Quarantined extraction always starts from outside text and
                // never widens who may read the result.
                flow = flow.join(&Label::untrusted_private());
            }
            if let Some(max) = settings.max_call_input_tokens {
                if req.cost.input_tokens > max {
                    return Err(Refusal {
                        code: "context_too_large".into(),
                        message: format!("this call's input may reach {} tokens, above the per-call limit of {max}", req.cost.input_tokens),
                        dimension: Some("input_tokens".into()),
                        needed: Some(req.cost.input_tokens),
                        available: Some(max),
                        findings: vec![],
                    });
                }
            }
        }
        let bound = Self::bound(run, req)?;
        let what = format!("`{}`", req.target);
        // Reserved before asking a human, so an approved call can't then fail for lack of budget (spec G1).
        let reservation = run
            .ledger
            .reserve(req.account, bound, false)
            .map_err(|e| ledger_refusal(e, &what))?;
        Ok(LiveCheck {
            bound,
            reservation,
            deadline_ms: settings.deadline_ms,
            chain,
            call_label: context,
            flow_label: flow,
            arg_labels,
            approval,
        })
    }

    /// Write the intent and let the host execute (spec G6).
    #[allow(clippy::too_many_arguments)]
    fn allow(
        store: &dyn JournalStore,
        run_id: &str,
        run: &mut RunState,
        identity: CallIdentity,
        digest: String,
        req: EffectRequest,
        bound: CostVector,
        reservation: ReservationId,
        deadline_ms: Option<u64>,
        chain: Vec<u32>,
        call_label: Label,
        flow_label: Label,
    ) -> Result<Proposal, KernelError> {
        let effect_id = run.next_effect_id;
        run.next_effect_id += 1;
        let key = idempotency_key(run_id, &identity);
        let extract_schema = if req.effect_kind == "extract" {
            req.extract_schema.clone()
        } else {
            None
        };
        let entry = Entry::Intent {
            effect_id,
            identity: identity.clone(),
            effect_kind: req.effect_kind.clone(),
            target: req.target.clone(),
            args: req.args,
            digest,
            effect_class: req.effect_class,
            idempotency_key: key.clone(),
            mocked: req.mocked,
            account: req.account,
            cost_bound: bound,
            call_label: Some(call_label),
            capability: req.capability,
        };
        // Write-ahead: the intent is durable before the host may act (spec G6).
        if let Err(e) = Self::append(store, run_id, run, entry) {
            let _ = run.ledger.settle(reservation, CostVector::default());
            return Err(e);
        }
        for id in chain {
            run.capabilities[id as usize].calls += 1;
        }
        run.pending.insert(
            effect_id,
            Pending {
                reservation,
                bound,
                model: req.cost.model,
                effect_kind: req.effect_kind,
                account: req.account,
                source: format!("{}@{identity}", req.target),
                flow_label,
                output_label: req.output_label,
                extract_schema,
            },
        );
        Ok(Proposal::Allowed {
            effect_id,
            identity,
            idempotency_key: key,
            deadline_ms,
        })
    }

    /// The live path: check, then allow, ask a human, or refuse.
    fn live_propose(
        store: &dyn JournalStore,
        run_id: &str,
        run: &mut RunState,
        identity: CallIdentity,
        digest: String,
        req: EffectRequest,
    ) -> Result<Proposal, KernelError> {
        let c = match Self::check_live(run, &req) {
            Ok(c) => c,
            Err(refusal) => {
                let entry = Entry::Refused {
                    identity: identity.clone(),
                    effect_kind: req.effect_kind,
                    target: req.target,
                    args: req.args,
                    digest,
                    refusal: refusal.clone(),
                };
                Self::append(store, run_id, run, entry)?;
                return Ok(Proposal::Refused { identity, refusal });
            }
        };
        let Some(findings) = c.approval else {
            return Self::allow(
                store,
                run_id,
                run,
                identity,
                digest,
                req,
                c.bound,
                c.reservation,
                c.deadline_ms,
                c.chain,
                c.call_label,
                c.flow_label,
            );
        };

        // A human must decide (spec G5).
        let settings = run
            .settings
            .get_mut(&req.account)
            .ok_or(KernelError::UnknownAccount(req.account))?;
        settings.approvals_used = settings.approvals_used.saturating_add(1);
        let ttl = settings.approval_ttl_ms;
        let labels: BTreeMap<String, Label> = c
            .arg_labels
            .iter()
            .map(|(k, (_, l))| (k.clone(), l.clone()))
            .collect();
        let approval_digest = hex(&canonical::digest(&json!({
            "effect": digest,
            "args": serde_json::to_value(&labels).expect("labels serialize"),
            "call": serde_json::to_value(&c.call_label).expect("labels serialize"),
            "run": run_id,
            "capability": req.capability,
        })));
        let mut request = ApprovalRequest {
            approval_id: identity.to_string(),
            identity: identity.clone(),
            target: req.target.clone(),
            args: req.args.clone(),
            arg_labels: labels,
            call_label: c.call_label.clone(),
            summary: render_summary(&req.target, &c.arg_labels, &c.call_label, &findings),
            findings: findings.clone(),
            digest: approval_digest.clone(),
            requested_at_ms: req.now_ms,
            expires_ms: req.now_ms.saturating_add(ttl),
        };
        // A paused run asked already: don't ask twice, and only accept a
        // decision for exactly the call the human saw. The request keeps the
        // expiry the human was shown (spec G5). If it expired with no decision
        // supplied, it is asked again as a new request.
        let supplied = run.supplied.remove(&identity.to_string());
        let already_asked = match run.recorded_requests.get(&identity) {
            Some(r)
                if r.digest == approval_digest
                    && (supplied.is_some() || req.now_ms <= r.expires_ms) =>
            {
                request.requested_at_ms = r.requested_at_ms;
                request.expires_ms = r.expires_ms;
                true
            }
            _ => false,
        };
        if !already_asked {
            let entry = Entry::ApprovalRequested {
                identity: identity.clone(),
                account: req.account,
                target: req.target.clone(),
                digest: approval_digest,
                summary: request.summary.clone(),
                findings,
                requested_at_ms: request.requested_at_ms,
                expires_ms: request.expires_ms,
            };
            if let Err(e) = Self::append(store, run_id, run, entry) {
                if let Some(settings) = run.settings.get_mut(&req.account) {
                    settings.approvals_used = settings.approvals_used.saturating_sub(1);
                }
                let _ = run.ledger.settle(c.reservation, CostVector::default());
                return Err(e);
            }
        }
        let approval_id = request.approval_id.clone();
        run.pending_approvals.insert(
            approval_id.clone(),
            PendingApproval {
                req,
                identity,
                digest,
                request: request.clone(),
                bound: c.bound,
                reservation: c.reservation,
                deadline_ms: c.deadline_ms,
                chain: c.chain,
                call_label: c.call_label,
                flow_label: c.flow_label,
            },
        );
        // A decision supplied for a paused run applies only to the exact call
        // the human saw. If the call changed, it is asked about again.
        if let (true, Some(decision)) = (already_asked, supplied) {
            let now = run.pending_approvals[&approval_id].req.now_ms;
            return Self::apply_decision(store, run_id, run, &approval_id, decision, now);
        }
        Ok(Proposal::NeedsApproval(request))
    }

    fn apply_decision(
        store: &dyn JournalStore,
        run_id: &str,
        run: &mut RunState,
        approval_id: &str,
        decision: ApprovalDecision,
        now_ms: u64,
    ) -> Result<Proposal, KernelError> {
        let p = run
            .pending_approvals
            .get(approval_id)
            .cloned()
            .ok_or_else(|| KernelError::UnknownApproval(approval_id.into()))?;
        let expired = now_ms > p.request.expires_ms;
        let human_approved = decision.approve && !expired;
        let mut time_block: Option<(&'static str, String)> = None;
        if human_approved {
            if let Some(deadline) = p.deadline_ms.filter(|d| now_ms >= *d) {
                time_block = Some((
                    "deadline",
                    format!(
                        "the approval for `{}` arrived after the run's deadline ({} ms ago)",
                        p.req.target,
                        now_ms - deadline
                    ),
                ));
            } else {
                for id in &p.chain {
                    let cap = &run.capabilities[*id as usize];
                    if let Some(exp) = cap.expires_ms {
                        if now_ms >= exp {
                            time_block = Some((
                                "capability",
                                format!(
                                    "the approval for `{}` arrived after its capability expired",
                                    p.req.target
                                ),
                            ));
                            break;
                        }
                    }
                    if let Some(max) = cap.max_calls {
                        if cap.calls >= max {
                            time_block = Some((
                                "capability",
                                format!(
                                    "the approval for `{}` arrived after its capability's call limit was used",
                                    p.req.target
                                ),
                            ));
                            break;
                        }
                    }
                }
            }
        }
        let entry = Entry::ApprovalDecided {
            identity: p.identity.clone(),
            approved: human_approved,
            by: decision.by.clone(),
            reason: if expired {
                "the approval request expired".into()
            } else {
                decision.reason.clone()
            },
            decided_at_ms: now_ms,
        };
        Self::append(store, run_id, run, entry)?;
        run.pending_approvals.remove(approval_id);
        if human_approved && time_block.is_none() {
            // Approving a call is a one-time exception for that call only; labels are unchanged (spec G4, G5).
            return Self::allow(
                store,
                run_id,
                run,
                p.identity,
                p.digest,
                p.req,
                p.bound,
                p.reservation,
                p.deadline_ms,
                p.chain,
                p.call_label,
                p.flow_label,
            );
        }
        let _ = run.ledger.settle(p.reservation, CostVector::default());
        let refusal = if let Some((code, message)) = time_block {
            refusal(code, message)
        } else if expired {
            refusal(
                "approval_expired",
                format!(
                    "the approval request for `{}` expired before anyone decided",
                    p.req.target
                ),
            )
        } else {
            let by = if decision.by.is_empty() {
                String::new()
            } else {
                format!(" by {}", decision.by)
            };
            let why = if decision.reason.is_empty() {
                String::new()
            } else {
                format!(": {}", decision.reason)
            };
            refusal(
                "approval_denied",
                format!("`{}` was denied{by}{why}", p.req.target),
            )
        };
        let entry = Entry::Refused {
            identity: p.identity.clone(),
            effect_kind: p.req.effect_kind,
            target: p.req.target,
            args: p.req.args,
            digest: p.digest,
            refusal: refusal.clone(),
        };
        Self::append(store, run_id, run, entry)?;
        Ok(Proposal::Refused {
            identity: p.identity,
            refusal,
        })
    }

    /// A human's decision on a pending approval. Approve: the call is allowed
    /// (write-ahead, then execute). Deny or expired: refused and journaled.
    pub fn decide(
        &mut self,
        run_id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
        now_ms: u64,
    ) -> Result<Proposal, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        Self::apply_decision(store.as_ref(), run_id, run, approval_id, decision, now_ms)
    }

    /// Ask to perform an effect.
    pub fn propose(&mut self, run_id: &str, req: EffectRequest) -> Result<Proposal, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        run.settings(req.account)?;
        if req.effect_kind == "extract" {
            let schema = req.extract_schema.as_ref().ok_or_else(|| {
                KernelError::InvalidExtraction("`extract` needs a JSON schema".into())
            })?;
            ExtractionSchema::new(schema).map_err(KernelError::InvalidExtraction)?;
        }
        let identity = run.next_identity(&req.task_path);
        let digest = effect_digest(&req.effect_kind, &req.target, &req.args);
        if run.mode == Mode::Live {
            return Self::live_propose(store.as_ref(), run_id, run, identity, digest, req);
        }

        // Replay and resume: consult the recording.
        if run.mode == Mode::Replay
            && run.recorded_requests.contains_key(&identity)
            && !run.recorded.contains_key(&identity)
        {
            // The recorded run paused here, waiting for a human.
            run.consumed.insert(identity.clone());
            return Ok(Proposal::NeedsApproval(ApprovalRequest {
                approval_id: identity.to_string(),
                identity: identity.clone(),
                target: req.target.clone(),
                args: req.args.clone(),
                arg_labels: BTreeMap::new(),
                call_label: Label::trusted_public(),
                summary: "(the recorded run paused here for approval)".into(),
                findings: vec![],
                digest: run.recorded_requests[&identity].digest.clone(),
                requested_at_ms: 0,
                expires_ms: u64::MAX,
            }));
        }
        let rec = match Self::match_recorded(
            run,
            &identity,
            &req.effect_kind,
            &req.target,
            &req.args,
            &digest,
        ) {
            Ok(rec) => rec.clone(),
            Err(KernelError::Divergence(Divergence::Missing { .. }))
                if run.mode == Mode::Resume =>
            {
                // Past the end of the recording: from here on, the run is live.
                run.catching_up = false;
                return Self::live_propose(store.as_ref(), run_id, run, identity, digest, req);
            }
            Err(KernelError::Divergence(d @ Divergence::Changed { .. }))
                if run.mode == Mode::Resume && run.lenient =>
            {
                // allow_code_change: never pair a changed call with a stale result (spec G9),
                // and never run it in place of an irreversible call that may have happened (G8).
                run.consumed.insert(identity.clone());
                let irreversible = match run.recorded.get(&identity) {
                    Some(Recorded::Effect {
                        effect_class: EffectClass::Irreversible,
                        result,
                        effect_id,
                        idempotency_key,
                        cost_bound,
                        target,
                        args,
                        ..
                    }) if !run.not_committed.contains(&identity) => Some((
                        result.is_some(),
                        *effect_id,
                        idempotency_key.clone(),
                        *cost_bound,
                        target.clone(),
                        args.clone(),
                    )),
                    _ => None,
                };
                match irreversible {
                    // It completed: running the changed call could do it twice.
                    Some((true, ..)) => return Err(KernelError::Divergence(d.irreversible())),
                    // In doubt: ask whether the recorded call went through. If it
                    // didn't, the changed call may run (see `resolve_in_doubt`).
                    Some((false, effect_id, idempotency_key, cost_bound, target, args)) => {
                        run.mismatches.push(d.to_string());
                        run.in_doubt.insert(
                            identity.to_string(),
                            InDoubtState {
                                req,
                                identity: identity.clone(),
                                digest,
                                old_effect_id: effect_id,
                                bound: cost_bound,
                                changed: Some(d),
                            },
                        );
                        return Ok(Proposal::InDoubt(InDoubtInfo {
                            identity,
                            target,
                            args,
                            idempotency_key,
                        }));
                    }
                    None => {
                        run.mismatches.push(d.to_string());
                        run.catching_up = false;
                        return Self::live_propose(
                            store.as_ref(),
                            run_id,
                            run,
                            identity,
                            digest,
                            req,
                        );
                    }
                }
            }
            Err(e) => return Err(e),
        };
        run.consumed.insert(identity.clone());
        match rec {
            Recorded::Refused { refusal, .. } => Ok(Proposal::Refused { identity, refusal }),
            Recorded::Effect {
                cost_bound,
                result: Some((outcome, cost, oversized, labels)),
                ..
            } => {
                // Reuse the recorded result. Replay the ledger and capability
                // counts exactly, so budgets and limits match the recording.
                let rid = run
                    .ledger
                    .reserve(req.account, cost_bound, true)
                    .map_err(|_| KernelError::UnknownAccount(req.account))?;
                run.ledger
                    .settle(rid, cost)
                    .map_err(|_| KernelError::UnknownAccount(req.account))?;
                if let Some(cap) = req.capability {
                    for id in run.cap_chain(cap) {
                        if let Some(c) = run.capabilities.get_mut(id as usize) {
                            c.calls += 1;
                        }
                    }
                }
                let labels = labels.unwrap_or_else(|| {
                    ValueLabels::uniform(if req.effect_kind == "host" {
                        Label::trusted_public()
                    } else {
                        Label::untrusted_private()
                    })
                });
                let result = match outcome {
                    Outcome::Ok { value } => Replayed::Ok {
                        value_id: run.store_value(value, oversized, labels),
                    },
                    Outcome::Error {
                        error_type,
                        message,
                    } => Replayed::Error {
                        error_type,
                        message,
                    },
                };
                Ok(Proposal::Replayed { identity, result })
            }
            Recorded::Effect {
                result: None,
                target,
                ..
            } if run.mode == Mode::Replay => Err(KernelError::Divergence(Divergence::Incomplete {
                identity,
                target,
            })),
            Recorded::Effect {
                result: None,
                effect_class,
                effect_id,
                idempotency_key,
                cost_bound,
                target,
                args,
                ..
            } => {
                // Resume: the recorded run crashed between intent and result (spec G8).
                match effect_class {
                    // Safe to repeat; idempotent calls get the same idempotency key.
                    EffectClass::ReadOnly | EffectClass::Idempotent => {
                        run.catching_up = false;
                        Self::live_propose(store.as_ref(), run_id, run, identity, digest, req)
                    }
                    EffectClass::Irreversible if run.not_committed.contains(&identity) => {
                        run.catching_up = false;
                        Self::live_propose(store.as_ref(), run_id, run, identity, digest, req)
                    }
                    EffectClass::Irreversible => {
                        run.in_doubt.insert(
                            identity.to_string(),
                            InDoubtState {
                                req,
                                identity: identity.clone(),
                                digest,
                                old_effect_id: effect_id,
                                bound: cost_bound,
                                changed: None,
                            },
                        );
                        Ok(Proposal::InDoubt(InDoubtInfo {
                            identity,
                            target,
                            args,
                            idempotency_key,
                        }))
                    }
                }
            }
            Recorded::SubRun { .. } => unreachable!("digest kinds differ"),
        }
    }

    /// Settle an in-doubt call during a resume (spec G8). `Some(value)`: it
    /// did happen, and this was its result; nothing is executed. `None`: it
    /// didn't happen; it goes through the normal checks and may run, with the
    /// same idempotency key.
    pub fn resolve_in_doubt(
        &mut self,
        run_id: &str,
        identity: &str,
        committed: Option<Value>,
        by: &str,
    ) -> Result<Proposal, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        let st = run
            .in_doubt
            .remove(identity)
            .ok_or_else(|| KernelError::UnknownInDoubt(identity.into()))?;
        let entry = Entry::InDoubtResolved {
            identity: st.identity.clone(),
            effect_id: st.old_effect_id,
            committed: committed.is_some(),
            by: by.into(),
        };
        Self::append(store.as_ref(), run_id, run, entry)?;
        run.catching_up = false;
        match committed {
            None => Self::live_propose(store.as_ref(), run_id, run, st.identity, st.digest, st.req),
            Some(value) if st.changed.is_some() => {
                // The recorded call happened. Record its result, labelled like
                // `resolve_offline` does, then stop: the changed call can't run.
                let labels = ValueLabels::uniform(
                    Label::untrusted_private()
                        .with_source(format!("{}@{}", st.req.target, st.identity)),
                );
                let rid = run
                    .ledger
                    .reserve(st.req.account, st.bound, true)
                    .map_err(|_| KernelError::UnknownAccount(st.req.account))?;
                run.ledger
                    .settle(rid, st.bound)
                    .map_err(|_| KernelError::UnknownAccount(st.req.account))?;
                let entry = Entry::Result {
                    effect_id: st.old_effect_id,
                    outcome: Outcome::Ok { value },
                    cost: st.bound,
                    overshoot: false,
                    oversized: false,
                    labels: Some(labels),
                };
                Self::append(store.as_ref(), run_id, run, entry)?;
                let d = st.changed.expect("checked above");
                Err(KernelError::Divergence(d.irreversible()))
            }
            Some(value) => {
                // It happened: charge its worst case (the real cost is unknown) and record the result.
                let rid = run
                    .ledger
                    .reserve(st.req.account, st.bound, true)
                    .map_err(|_| KernelError::UnknownAccount(st.req.account))?;
                run.ledger
                    .settle(rid, st.bound)
                    .map_err(|_| KernelError::UnknownAccount(st.req.account))?;
                let context = run.settings(st.req.account)?.context.clone();
                let mut flow = context;
                for (_, l) in Self::arg_labels(run, &st.req, &flow.clone())
                    .map_err(KernelError::Refused)?
                    .values()
                {
                    flow = flow.join(l);
                }
                let spec = st.req.output_label.clone().unwrap_or_default();
                let declared = ValueLabels {
                    base: spec.base,
                    fields: spec.fields,
                };
                let labels = if spec.independent_of_args {
                    declared
                } else {
                    declared.join_label(&flow)
                }
                .with_source(&format!("{}@{}", st.req.target, st.identity));
                let entry = Entry::Result {
                    effect_id: st.old_effect_id,
                    outcome: Outcome::Ok {
                        value: value.clone(),
                    },
                    cost: st.bound,
                    overshoot: false,
                    oversized: false,
                    labels: Some(labels.clone()),
                };
                Self::append(store.as_ref(), run_id, run, entry)?;
                Ok(Proposal::Replayed {
                    identity: st.identity,
                    result: Replayed::Ok {
                        value_id: run.store_value(value, false, labels),
                    },
                })
            }
        }
    }

    /// Settle an in-doubt call outside any running session, for example by a
    /// person after checking the payment provider (spec G8). The next resume
    /// uses the answer. `committed` is the call's result if it happened.
    pub fn resolve_offline(
        &mut self,
        run_id: &str,
        identity: &CallIdentity,
        committed: Option<Value>,
        by: &str,
    ) -> Result<(), KernelError> {
        if self.runs.contains_key(run_id) {
            return Err(KernelError::RunExists(run_id.into()));
        }
        let (mut run, _, _, _) = self.load(run_id, Mode::Resume)?;
        let Some(Recorded::Effect {
            result: None,
            effect_id,
            cost_bound,
            target,
            ..
        }) = run.recorded.get(identity).cloned()
        else {
            return Err(KernelError::UnknownInDoubt(identity.to_string()));
        };
        let store = self.store.clone();
        let entry = Entry::InDoubtResolved {
            identity: identity.clone(),
            effect_id,
            committed: committed.is_some(),
            by: by.into(),
        };
        Self::append(store.as_ref(), run_id, &mut run, entry)?;
        if let Some(value) = committed {
            let labels = ValueLabels::uniform(
                Label::untrusted_private().with_source(format!("{target}@{identity}")),
            );
            let entry = Entry::Result {
                effect_id,
                outcome: Outcome::Ok { value },
                cost: cost_bound,
                overshoot: false,
                oversized: false,
                labels: Some(labels),
            };
            Self::append(store.as_ref(), run_id, &mut run, entry)?;
        }
        Ok(())
    }

    /// Calls that no longer matched the recording during a resume with
    /// `allow_code_change` (spec G9).
    pub fn mismatches(&self, run_id: &str) -> Result<Vec<String>, KernelError> {
        Ok(self.run_ref(run_id)?.mismatches.clone())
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
        let p = run
            .pending
            .get(&effect_id)
            .cloned()
            .ok_or(KernelError::UnknownEffect(effect_id))?;

        let cost = match &usage {
            Some((u, served)) => {
                let priced = p.model.as_deref().and_then(|model| {
                    served
                        .as_deref()
                        .and_then(|s| run.prices.actual(s, u))
                        .or_else(|| run.prices.actual(model, u))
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
        let overshoot = cost.exceeds(&p.bound);

        let oversized = match (
            &outcome,
            run.settings
                .get(&p.account)
                .and_then(|s| s.max_tool_result_tokens),
        ) {
            (Outcome::Ok { value }, Some(max)) if p.effect_kind == "tool" => {
                estimate_tokens(value) > max
            }
            _ => false,
        };
        // Label the result (spec G4).
        let labels = match p.effect_kind.as_str() {
            "host" => ValueLabels::uniform(Label::trusted_public()),
            "tool" => {
                let spec = p.output_label.unwrap_or_default();
                let declared = ValueLabels {
                    base: spec.base,
                    fields: spec.fields,
                };
                // A result is no more trusted than the call that produced it.
                if spec.independent_of_args {
                    declared
                } else {
                    declared.join_label(&p.flow_label)
                }
            }
            "extract" => {
                let out = p.flow_label.join(&Label::untrusted_private());
                let schema = p
                    .extract_schema
                    .as_ref()
                    .and_then(|s| ExtractionSchema::new(s).ok());
                let valid = matches!(
                    &outcome,
                    Outcome::Ok { value } if schema.as_ref().is_some_and(|s| s.validate(value).is_ok())
                );
                match (schema, valid) {
                    (Some(schema), true) => {
                        let mut fields = BTreeMap::new();
                        let mut all_typed = true;
                        for (name, integrity) in schema.field_integrities() {
                            if *integrity != Integrity::UntrustedTyped {
                                all_typed = false;
                            }
                            fields.insert(
                                name.clone(),
                                Label {
                                    integrity: *integrity,
                                    ..out.clone()
                                },
                            );
                        }
                        let base_integrity = if all_typed {
                            Integrity::UntrustedTyped
                        } else {
                            Integrity::Untrusted
                        };
                        ValueLabels {
                            base: Label {
                                integrity: base_integrity,
                                ..out
                            },
                            fields,
                        }
                    }
                    // An invalid extraction gets no typed fields.
                    _ => ValueLabels::uniform(out),
                }
            }
            _ => ValueLabels::uniform(p.flow_label),
        }
        .with_source(&p.source);

        let entry = Entry::Result {
            effect_id,
            outcome: outcome.clone(),
            cost,
            overshoot,
            oversized,
            labels: Some(labels.clone()),
        };
        // Durable result first: a failed append leaves the pending effect and
        // its budget reservation intact so the host can retry completion.
        Self::append(store.as_ref(), run_id, run, entry)?;
        run.pending.remove(&effect_id);
        run.ledger
            .settle(p.reservation, cost)
            .map_err(|_| KernelError::UnknownAccount(p.account))?;
        Ok(match outcome {
            Outcome::Ok { value } => Some(run.store_value(value, oversized, labels)),
            Outcome::Error { .. } => None,
        })
    }

    // ------------------------------------------------------------ capabilities

    /// Grant a tool to the root run (spec G3). The tool must be among the
    /// run's allowed tools. `manifest_digest` pins a tool's manifest (MCP).
    pub fn grant(
        &mut self,
        run_id: &str,
        account: AccountId,
        tool: &str,
        manifest_digest: Option<String>,
    ) -> Result<u32, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        run.settings(account)?;
        if account != Ledger::ROOT {
            return Err(KernelError::Refused(refusal(
                "capability",
                format!("a sub-run can't grant `{tool}` itself; pass it a capability with spawn(grants=[...])"),
            )));
        }
        if let Some(allowed) = &run.allowed_tools {
            if !allowed.iter().any(|p| glob(p, tool)) {
                return Err(KernelError::Refused(refusal(
                    "capability",
                    format!(
                        "`{tool}` isn't among this run's grants; add it to jl.start(grants=[...])"
                    ),
                )));
            }
        }
        let id = run.capabilities.len() as u32;
        run.capabilities.push(Capability {
            tool: tool.into(),
            holders: HashSet::from([account]),
            parent: None,
            max_calls: None,
            calls: 0,
            expires_ms: None,
            constraints: BTreeMap::new(),
            manifest_digest: manifest_digest.clone(),
        });
        let entry = Entry::GrantIssued {
            capability: id,
            tool: tool.into(),
            account,
            parent: None,
            max_calls: None,
            expires_ms: None,
            constraints: BTreeMap::new(),
            manifest_digest,
        };
        Self::append(store.as_ref(), run_id, run, entry)?;
        Ok(id)
    }

    /// A narrower copy of a capability. The new one is checked together with
    /// all its ancestors, so it can only remove permissions (spec G3).
    pub fn narrow(
        &mut self,
        run_id: &str,
        account: AccountId,
        cap: u32,
        n: Narrowing,
    ) -> Result<u32, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        let parent = run
            .capabilities
            .get(cap as usize)
            .ok_or(KernelError::UnknownCapability(cap))?;
        if !parent.holders.contains(&account) {
            return Err(KernelError::Refused(refusal(
                "capability",
                format!("this run or sub-run doesn't hold capability {cap}"),
            )));
        }
        let (tool, manifest) = (parent.tool.clone(), parent.manifest_digest.clone());
        let id = run.capabilities.len() as u32;
        run.capabilities.push(Capability {
            tool: tool.clone(),
            holders: HashSet::from([account]),
            parent: Some(cap),
            max_calls: n.max_calls,
            calls: 0,
            expires_ms: n.expires_ms,
            constraints: n.constraints.clone(),
            manifest_digest: manifest,
        });
        let entry = Entry::GrantIssued {
            capability: id,
            tool,
            account,
            parent: Some(cap),
            max_calls: n.max_calls,
            expires_ms: n.expires_ms,
            constraints: n.constraints,
            manifest_digest: None,
        };
        Self::append(store.as_ref(), run_id, run, entry)?;
        Ok(id)
    }

    // ------------------------------------------------------------ labels

    /// Read a value as host code. Raises the account's context label to
    /// include the value's label (spec G4), and journals it.
    pub fn reveal(
        &mut self,
        run_id: &str,
        account: AccountId,
        r: &InputRef,
    ) -> Result<Value, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        let value = Self::read(run, r)?;
        let label = run.label_of(r)?;
        if !run.settings.contains_key(&account) {
            return Err(KernelError::UnknownAccount(account));
        }
        // A sub-run's code runs in its parent's scope, so whatever it reads
        // can steer the parent too: raise every account up to the root.
        let mut changed = false;
        let mut cur = Some(account);
        while let Some(id) = cur {
            if let Some(settings) = run.settings.get_mut(&id) {
                let joined = settings.context.join(&label);
                if joined != settings.context {
                    settings.context = joined;
                    changed = true;
                }
            }
            cur = run.ledger.account(id).and_then(|a| a.parent);
        }
        if changed {
            Self::append(
                store.as_ref(),
                run_id,
                run,
                Entry::Reveal { account, label },
            )?;
        }
        Ok(value)
    }

    /// Read a value, then follow `rest` (object keys or array indexes) into it.
    fn read_path(run: &RunState, r: &InputRef, rest: &[Value]) -> Result<Value, KernelError> {
        let mut v = Self::read(run, r)?;
        for key in rest {
            let next = match key {
                Value::String(k) => v.get(k.as_str()).cloned(),
                Value::Number(n) => n.as_u64().and_then(|i| v.get(i as usize).cloned()),
                _ => None,
            };
            v = next.ok_or_else(|| KernelError::UnknownField {
                value_id: r.value_id,
                field: key.to_string(),
            })?;
        }
        Ok(v)
    }

    fn read(run: &RunState, r: &InputRef) -> Result<Value, KernelError> {
        let v = run
            .values
            .get(r.value_id as usize)
            .ok_or(KernelError::UnknownValue(r.value_id))?;
        match &r.field {
            None => Ok(v.value.clone()),
            Some(f) => v
                .value
                .get(f)
                .cloned()
                .ok_or_else(|| KernelError::UnknownField {
                    value_id: r.value_id,
                    field: f.clone(),
                }),
        }
    }

    /// Read a value without changing any label. For the host library itself
    /// (building a prompt or tool arguments), never for agent code.
    pub fn value(&self, run_id: &str, r: &InputRef) -> Result<Value, KernelError> {
        Self::read(self.run_ref(run_id)?, r)
    }

    pub fn label(&self, run_id: &str, r: &InputRef) -> Result<Label, KernelError> {
        self.run_ref(run_id)?.label_of(r)
    }

    /// Mark a value trusted (spec G4). With `evidence`, the value of a
    /// completed check effect that must be trusted and `true`. Without it,
    /// host code vouches for the value, and `reason` is journaled. Only the
    /// value at `rest` inside `r` is endorsed, never its siblings.
    pub fn endorse(
        &mut self,
        run_id: &str,
        account: AccountId,
        r: &InputRef,
        rest: &[Value],
        evidence: Option<u64>,
        reason: &str,
    ) -> Result<u64, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        run.settings(account)?;
        let before = run.label_of(r)?;
        let mut evidence_source = None;
        if let Some(e) = evidence {
            let ev = run
                .values
                .get(e as usize)
                .ok_or(KernelError::UnknownValue(e))?;
            if !ev.labels.base.is_trusted() {
                return Err(KernelError::Refused(refusal(
                    "endorsement_failed",
                    format!("the check's result isn't trusted ({}); declare the check tool `trusted(independent_of_args=True)`", ev.labels.base),
                )));
            }
            if ev.value != Value::Bool(true) {
                let check = ev
                    .labels
                    .base
                    .sources
                    .iter()
                    .next()
                    .cloned()
                    .unwrap_or_else(|| "the check".into());
                return Err(KernelError::Refused(refusal(
                    "endorsement_failed",
                    format!("can't endorse the value: `{check}` returned {} for \"{reason}\", so it stays untrusted", ev.value),
                )));
            }
            evidence_source = ev.labels.base.sources.iter().next().cloned();
        }
        let value = Self::read_path(run, r, rest)?;
        let mut after = before.clone();
        after.integrity = jackline_policy::Integrity::Trusted;
        let entry = Entry::Relabel {
            account,
            action: "endorse".into(),
            reason: reason.into(),
            evidence: evidence_source,
            before,
            after: after.clone(),
        };
        Self::append(store.as_ref(), run_id, run, entry)?;
        Ok(run.store_value(value, false, ValueLabels::uniform(after)))
    }

    /// Lower a value's sensitivity: set who may read it and drop its tags (spec G4).
    pub fn declassify(
        &mut self,
        run_id: &str,
        account: AccountId,
        r: &InputRef,
        rest: &[Value],
        readers: Readers,
        reason: &str,
    ) -> Result<u64, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        run.settings(account)?;
        let before = run.label_of(r)?;
        let value = Self::read_path(run, r, rest)?;
        let after = Label {
            readers,
            tags: Default::default(),
            ..before.clone()
        };
        let entry = Entry::Relabel {
            account,
            action: "declassify".into(),
            reason: reason.into(),
            evidence: None,
            before,
            after: after.clone(),
        };
        Self::append(store.as_ref(), run_id, run, entry)?;
        Ok(run.store_value(value, false, ValueLabels::uniform(after)))
    }

    // ------------------------------------------------------------ sub-runs

    /// Start a sub-run with its own budget, carved from `parent`'s (spec G2),
    /// holding only the capabilities passed to it (spec G3).
    pub fn spawn(
        &mut self,
        run_id: &str,
        task_path: &str,
        parent: AccountId,
        mut budget: BudgetConfig,
        capabilities: &[u32],
    ) -> Result<AccountId, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        let parent_settings = run.settings(parent)?.clone();
        for &c in capabilities {
            let cap = run
                .capabilities
                .get(c as usize)
                .ok_or(KernelError::UnknownCapability(c))?;
            if !cap.holders.contains(&parent) {
                return Err(KernelError::Refused(refusal(
                    "capability",
                    format!("can't pass capability {c}: this run doesn't hold it"),
                )));
            }
        }
        // A sub-run can't outlive its parent, and inherits caps it doesn't set.
        budget.deadline_ms = match (budget.deadline_ms, parent_settings.deadline_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        budget.max_call_input_tokens = budget
            .max_call_input_tokens
            .or(parent_settings.max_call_input_tokens);
        budget.max_tool_result_tokens = budget
            .max_tool_result_tokens
            .or(parent_settings.max_tool_result_tokens);
        let identity = run.next_identity(task_path);
        let args = serde_json::to_value(budget.limits).expect("limits serialize");
        let digest = effect_digest("spawn", "sub-run", &args);

        let reuse = run.mode == Mode::Replay
            || (run.mode == Mode::Resume && run.recorded.contains_key(&identity));
        let account = match reuse {
            true => {
                let rec = Self::match_recorded(run, &identity, "spawn", "sub-run", &args, &digest)?;
                if let Recorded::Refused { refusal, .. } = rec {
                    let refusal = refusal.clone();
                    run.consumed.insert(identity);
                    return Err(KernelError::Refused(refusal));
                }
                if let Recorded::SubRun {
                    budget: recorded, ..
                } = rec
                {
                    // Use the recorded deadline, so time-based checks replay identically.
                    budget.deadline_ms = recorded.deadline_ms;
                }
                run.consumed.insert(identity);
                run.ledger
                    .open_child(parent, budget.limits, true)
                    .map_err(|_| KernelError::UnknownAccount(parent))?
            }
            false => match run.ledger.open_child(parent, budget.limits, false) {
                Ok(account) => {
                    let entry = Entry::SubRunStarted {
                        identity,
                        parent_account: parent,
                        account,
                        budget: budget.clone(),
                        digest,
                    };
                    if let Err(e) = Self::append(store.as_ref(), run_id, run, entry) {
                        let _ = run.ledger.discard_child(account);
                        return Err(e);
                    }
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
        for &c in capabilities {
            run.capabilities[c as usize].holders.insert(account);
        }
        run.settings.insert(
            account,
            Settings {
                deadline_ms: budget.deadline_ms,
                max_call_input_tokens: budget.max_call_input_tokens,
                max_tool_result_tokens: budget.max_tool_result_tokens,
                // A sub-run starts no lower than its parent's context (spec G4).
                context: parent_settings.context,
                approvals_used: 0,
                max_approvals: budget.max_approvals.or(parent_settings.max_approvals),
                approval_ttl_ms: budget
                    .approval_ttl_ms
                    .unwrap_or(parent_settings.approval_ttl_ms),
            },
        );
        Ok(account)
    }

    /// End a sub-run: unused budget returns to its parent. Ending one that
    /// already ended (for example, because its parent ended) does nothing.
    pub fn end_sub_run(
        &mut self,
        run_id: &str,
        account: AccountId,
    ) -> Result<CostVector, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        match run.ledger.account(account) {
            Some(a) if a.closed => return Ok(a.spent),
            None => return Err(KernelError::UnknownAccount(account)),
            _ => {}
        }
        let spent = run
            .ledger
            .close_child(account)
            .map_err(|_| KernelError::UnknownAccount(account))?;
        Self::append(
            store.as_ref(),
            run_id,
            run,
            Entry::SubRunEnded { account, spent },
        )?;
        Ok(spent)
    }

    /// Remaining budget, spend, deadline and context label for an account.
    pub fn account_status(
        &self,
        run_id: &str,
        account: AccountId,
    ) -> Result<AccountStatus, KernelError> {
        let run = self.run_ref(run_id)?;
        let a = run
            .ledger
            .account(account)
            .ok_or(KernelError::UnknownAccount(account))?;
        let s = run
            .settings
            .get(&account)
            .ok_or(KernelError::UnknownAccount(account))?;
        Ok(AccountStatus {
            remaining: run.ledger.remaining(account),
            spent: a.spent,
            deadline_ms: s.deadline_ms,
            context: s.context.clone(),
        })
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
                let spent = run
                    .ledger
                    .close_child(child)
                    .map_err(|_| KernelError::UnknownAccount(child))?;
                Self::append(
                    store.as_ref(),
                    run_id,
                    run,
                    Entry::SubRunEnded {
                        account: child,
                        spent,
                    },
                )?;
            }
            child += 1;
        }
        let spent = run
            .ledger
            .account(Ledger::ROOT)
            .map(|a| a.spent)
            .unwrap_or_default();
        let output_digest = output.as_ref().map(|o| hex(&canonical::digest(o)));
        if run.mode == Mode::Resume && status == "completed" {
            let unconsumed: Vec<CallIdentity> = run
                .recorded
                .keys()
                .filter(|id| !run.consumed.contains(*id))
                .cloned()
                .collect();
            if !unconsumed.is_empty() {
                let d = Divergence::Unconsumed {
                    identities: unconsumed,
                };
                if !run.lenient {
                    return Err(KernelError::Divergence(d));
                }
                run.mismatches.push(d.to_string());
            }
        }
        match run.mode {
            Mode::Live | Mode::Resume => {
                let entry = Entry::RunEnded {
                    status: status.into(),
                    output,
                    output_digest,
                    error,
                    spent,
                };
                Self::append(store.as_ref(), run_id, run, entry)?;
                run.ended = true;
            }
            Mode::Replay => {
                let unconsumed: Vec<CallIdentity> = run
                    .recorded
                    .keys()
                    .filter(|id| !run.consumed.contains(*id))
                    .cloned()
                    .collect();
                if !unconsumed.is_empty() {
                    return Err(KernelError::Divergence(Divergence::Unconsumed {
                        identities: unconsumed,
                    }));
                }
                if status == "completed"
                    && run.recorded_output_digest.is_some()
                    && run.recorded_output_digest != output_digest
                {
                    return Err(KernelError::Divergence(Divergence::OutputChanged));
                }
                run.ended = true;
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
        verify_chain(&entries).map_err(|seq| KernelError::ChainBroken {
            run_id: run_id.into(),
            seq,
        })?;
        Ok(entries)
    }

    pub fn list_runs(&self) -> Result<Vec<String>, KernelError> {
        Ok(self.store.list_runs()?)
    }

    /// A verified prefix of a run for a snapshot fixture. With `until`, the
    /// prefix ends just after that call's result (or refusal, sub-run end,
    /// pause or in-doubt resolution); without it, the whole run is returned.
    /// The entries keep their original sequence numbers and hash chain.
    pub fn snapshot_entries(
        &self,
        run_id: &str,
        until: Option<&str>,
    ) -> Result<Vec<StoredEntry>, KernelError> {
        let entries = self.entries(run_id)?;
        let Some(call) = until else {
            return Ok(entries);
        };
        let matching: Vec<(usize, &Entry)> = entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                entry_identity(&e.entry)
                    .filter(|id| id.to_string() == call)
                    .map(|_| (i, &e.entry))
            })
            .collect();
        if matching.is_empty() {
            return Err(KernelError::UnknownCall {
                run_id: run_id.into(),
                call: call.into(),
            });
        }
        // Entries for one identity are in lifecycle order, so the last one is
        // the furthest the call got (for example its result or resolution).
        let mut cut = matching.last().expect("non-empty").0;
        if let Some((i, Entry::Intent { effect_id, .. })) = matching
            .iter()
            .find(|(_, e)| matches!(e, Entry::Intent { .. }))
        {
            if let Some((j, _)) = entries.iter().enumerate().rev().find(
                |(_, e)| matches!(&e.entry, Entry::Result { effect_id: id, .. } if id == effect_id),
            ) {
                if j > *i {
                    cut = cut.max(j);
                }
            }
        }
        if let Some((i, Entry::SubRunStarted { account, .. })) = matching
            .iter()
            .find(|(_, e)| matches!(e, Entry::SubRunStarted { .. }))
        {
            if let Some((j, _)) = entries.iter().enumerate().rev().find(
                |(_, e)| matches!(&e.entry, Entry::SubRunEnded { account: a, .. } if a == account),
            ) {
                if j > *i {
                    cut = cut.max(j);
                }
            }
        }
        Ok(entries[..=cut].to_vec())
    }
}

/// The call identity an entry belongs to, if it records a call.
fn entry_identity(entry: &Entry) -> Option<&CallIdentity> {
    match entry {
        Entry::Intent { identity, .. }
        | Entry::Refused { identity, .. }
        | Entry::SubRunStarted { identity, .. }
        | Entry::ApprovalRequested { identity, .. }
        | Entry::ApprovalDecided { identity, .. }
        | Entry::InDoubtResolved { identity, .. } => Some(identity),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
