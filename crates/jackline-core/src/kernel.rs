//! The run state machine (M1: live recording and offline replay).
//!
//! The kernel is sans-IO: it never calls a model or a tool. The host proposes
//! an effect, the kernel answers, the host executes it if allowed and reports
//! the outcome. See docs/spec/kernel-architecture.md, section 3.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::canonical::{self, hex};
use crate::entry::{verify_chain, CallIdentity, EffectClass, Entry, Outcome, StoredEntry};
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
    #[error("the journal for run `{run_id}` is damaged or was edited, starting at entry {seq}")]
    ChainBroken { run_id: String, seq: u64 },
    #[error("replay diverged {0}")]
    Divergence(Divergence),
    #[error(transparent)]
    Store(#[from] StoreError),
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
}

/// The kernel's answer to a proposal.
#[derive(Debug, Clone, PartialEq)]
pub enum Proposal {
    /// Execute the effect, then call `complete` with its outcome.
    Allowed { effect_id: u64, identity: CallIdentity, idempotency_key: String },
    /// Replay: don't execute; here is what happened in the recording.
    Replayed { identity: CallIdentity, result: Replayed },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Replayed {
    Ok { value_id: u64 },
    Error { error_type: String, message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Live,
    Replay,
}

struct Recorded {
    effect_kind: String,
    target: String,
    args: Value,
    digest: String,
    outcome: Option<Outcome>,
}

struct RunState {
    mode: Mode,
    next_seq: u64,
    last_hash: [u8; 32],
    task_seq: HashMap<String, u64>,
    next_effect_id: u64,
    pending: HashMap<u64, CallIdentity>,
    values: Vec<Value>,
    ended: bool,
    // Replay only.
    recorded: BTreeMap<CallIdentity, Recorded>,
    consumed: HashSet<CallIdentity>,
    recorded_output_digest: Option<String>,
}

impl RunState {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            next_seq: 0,
            last_hash: [0; 32],
            task_seq: HashMap::new(),
            next_effect_id: 0,
            pending: HashMap::new(),
            values: Vec::new(),
            ended: false,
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

    fn store_value(&mut self, v: Value) -> u64 {
        self.values.push(v);
        (self.values.len() - 1) as u64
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
    ) -> Result<(), KernelError> {
        if self.runs.contains_key(run_id) || !self.store.read(run_id)?.is_empty() {
            return Err(KernelError::RunExists(run_id.into()));
        }
        let mut run = RunState::new(Mode::Live);
        let entry = Entry::RunStarted {
            input,
            code_version,
            jackline_version: JACKLINE_VERSION.into(),
            started_at_ms: now_ms,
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

        let mut run = RunState::new(Mode::Replay);
        let mut input = Value::Null;
        let mut by_effect: HashMap<u64, CallIdentity> = HashMap::new();
        for stored in entries {
            match stored.entry {
                Entry::RunStarted { input: i, .. } => input = i,
                Entry::Intent { effect_id, identity, effect_kind, target, args, digest, .. } => {
                    by_effect.insert(effect_id, identity.clone());
                    run.recorded.insert(identity, Recorded { effect_kind, target, args, digest, outcome: None });
                }
                Entry::Result { effect_id, outcome } => {
                    if let Some(identity) = by_effect.get(&effect_id) {
                        if let Some(rec) = run.recorded.get_mut(identity) {
                            rec.outcome = Some(outcome);
                        }
                    }
                }
                Entry::RunEnded { output_digest, .. } => run.recorded_output_digest = output_digest,
            }
        }
        self.runs.insert(replay_key.into(), run);
        Ok(input)
    }

    /// Ask to perform an effect.
    pub fn propose(&mut self, run_id: &str, req: EffectRequest) -> Result<Proposal, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        let identity = run.next_identity(&req.task_path);
        let digest = effect_digest(&req.effect_kind, &req.target, &req.args);

        match run.mode {
            Mode::Replay => {
                let rec = run.recorded.get(&identity).ok_or_else(|| {
                    KernelError::Divergence(Divergence::Missing {
                        identity: identity.clone(),
                        effect_kind: req.effect_kind.clone(),
                        target: req.target.clone(),
                    })
                })?;
                if rec.digest != digest || rec.effect_kind != req.effect_kind {
                    return Err(KernelError::Divergence(Divergence::Changed {
                        identity,
                        recorded_target: rec.target.clone(),
                        target: req.target,
                        recorded_args: rec.args.clone(),
                        args: req.args,
                    }));
                }
                let outcome = rec.outcome.clone().ok_or_else(|| {
                    KernelError::Divergence(Divergence::Incomplete { identity: identity.clone(), target: req.target.clone() })
                })?;
                run.consumed.insert(identity.clone());
                let result = match outcome {
                    Outcome::Ok { value } => Replayed::Ok { value_id: run.store_value(value) },
                    Outcome::Error { error_type, message } => Replayed::Error { error_type, message },
                };
                Ok(Proposal::Replayed { identity, result })
            }
            Mode::Live => {
                let effect_id = run.next_effect_id;
                run.next_effect_id += 1;
                let key = idempotency_key(run_id, &identity);
                let entry = Entry::Intent {
                    effect_id,
                    identity: identity.clone(),
                    effect_kind: req.effect_kind,
                    target: req.target,
                    args: req.args,
                    digest,
                    effect_class: req.effect_class,
                    idempotency_key: key.clone(),
                    mocked: req.mocked,
                };
                // Write-ahead: the intent is durable before the host may act (spec G6).
                Self::append(store.as_ref(), run_id, run, entry)?;
                run.pending.insert(effect_id, identity.clone());
                Ok(Proposal::Allowed { effect_id, identity, idempotency_key: key })
            }
        }
    }

    /// Report what happened to an allowed effect. Returns the value's ID on success.
    pub fn complete(&mut self, run_id: &str, effect_id: u64, outcome: Outcome) -> Result<Option<u64>, KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        run.pending.remove(&effect_id).ok_or(KernelError::UnknownEffect(effect_id))?;
        Self::append(store.as_ref(), run_id, run, Entry::Result { effect_id, outcome: outcome.clone() })?;
        Ok(match outcome {
            Outcome::Ok { value } => Some(run.store_value(value)),
            Outcome::Error { .. } => None,
        })
    }

    /// Read a stored value.
    pub fn reveal(&self, run_id: &str, value_id: u64) -> Result<Value, KernelError> {
        let run = self.runs.get(run_id).ok_or_else(|| KernelError::UnknownRun(run_id.into()))?;
        run.values.get(value_id as usize).cloned().ok_or(KernelError::UnknownValue(value_id))
    }

    /// Finish a run. In replay, checks every recorded call was made and the
    /// output matches.
    pub fn end_run(
        &mut self,
        run_id: &str,
        status: &str,
        output: Option<Value>,
        error: Option<String>,
    ) -> Result<(), KernelError> {
        let store = self.store.clone();
        let run = self.run_mut(run_id)?;
        run.ended = true;
        let output_digest = output.as_ref().map(|o| hex(&canonical::digest(o)));
        match run.mode {
            Mode::Live => {
                let entry = Entry::RunEnded { status: status.into(), output, output_digest, error };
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
        Ok(())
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
mod tests {
    use super::*;
    use crate::store::MemoryStore;

    fn req(task: &str, target: &str, args: Value) -> EffectRequest {
        EffectRequest {
            task_path: task.into(),
            effect_kind: "tool".into(),
            target: target.into(),
            args,
            effect_class: EffectClass::ReadOnly,
            mocked: false,
        }
    }

    /// Record a small run: two tool calls in the root task, one in a branch.
    fn record(k: &mut Kernel) {
        k.start_run("r1", json!({"q": "hi"}), None, 0).unwrap();
        for (task, target, out) in [("root", "search", "a"), ("root/0/1", "search", "b"), ("root", "fetch", "c")] {
            let Proposal::Allowed { effect_id, .. } = k.propose("r1", req(task, target, json!({"x": out}))).unwrap() else {
                panic!("expected Allowed")
            };
            k.complete("r1", effect_id, Outcome::Ok { value: json!(out) }).unwrap();
        }
        k.end_run("r1", "completed", Some(json!("done")), None).unwrap();
        k.close("r1");
    }

    fn kernel() -> Kernel {
        Kernel::new(Arc::new(MemoryStore::default()))
    }

    #[test]
    fn replay_returns_recorded_results_in_any_task_order() {
        let mut k = kernel();
        record(&mut k);
        assert_eq!(k.open_replay("r1", "replay").unwrap(), json!({"q": "hi"}));
        // The branch's call is proposed first this time; identity still matches.
        for (task, target, out) in [("root/0/1", "search", "b"), ("root", "search", "a"), ("root", "fetch", "c")] {
            let Proposal::Replayed { result: Replayed::Ok { value_id }, .. } =
                k.propose("replay", req(task, target, json!({"x": out}))).unwrap()
            else {
                panic!("expected Replayed")
            };
            assert_eq!(k.reveal("replay", value_id).unwrap(), json!(out));
        }
        k.end_run("replay", "completed", Some(json!("done")), None).unwrap();
    }

    #[test]
    fn changed_arguments_diverge_with_both_versions() {
        let mut k = kernel();
        record(&mut k);
        k.open_replay("r1", "replay").unwrap();
        let err = k.propose("replay", req("root", "search", json!({"x": "CHANGED"}))).unwrap_err();
        let KernelError::Divergence(d @ Divergence::Changed { .. }) = err else { panic!("{err}") };
        let msg = d.to_string();
        assert!(msg.contains("root#0") && msg.contains("\"a\"") && msg.contains("CHANGED"), "{msg}");
    }

    #[test]
    fn calling_a_different_tool_diverges() {
        let mut k = kernel();
        record(&mut k);
        k.open_replay("r1", "replay").unwrap();
        k.propose("replay", req("root", "search", json!({"x": "a"}))).unwrap();
        // The recording's root#1 is `fetch`; this run calls `delete` instead.
        let err = k.propose("replay", req("root", "delete", json!({"x": "c"}))).unwrap_err();
        assert!(err.to_string().contains("the recording called `fetch`, this run called `delete`"), "{err}");
    }

    #[test]
    fn a_call_the_recording_never_made_diverges() {
        let mut k = kernel();
        record(&mut k);
        k.open_replay("r1", "replay").unwrap();
        let err = k.propose("replay", req("root/7/0", "search", json!({"x": "z"}))).unwrap_err();
        assert!(matches!(err, KernelError::Divergence(Divergence::Missing { .. })), "{err}");
    }

    #[test]
    fn unmade_recorded_calls_are_reported_at_the_end() {
        let mut k = kernel();
        record(&mut k);
        k.open_replay("r1", "replay").unwrap();
        k.propose("replay", req("root", "search", json!({"x": "a"}))).unwrap();
        let err = k.end_run("replay", "completed", Some(json!("done")), None).unwrap_err();
        assert!(matches!(err, KernelError::Divergence(Divergence::Unconsumed { ref identities }) if identities.len() == 2), "{err}");
    }

    #[test]
    fn a_different_output_diverges() {
        let mut k = kernel();
        record(&mut k);
        k.open_replay("r1", "replay").unwrap();
        for (task, target, out) in [("root", "search", "a"), ("root/0/1", "search", "b"), ("root", "fetch", "c")] {
            k.propose("replay", req(task, target, json!({"x": out}))).unwrap();
        }
        let err = k.end_run("replay", "completed", Some(json!("something else")), None).unwrap_err();
        assert!(matches!(err, KernelError::Divergence(Divergence::OutputChanged)));
    }

    #[test]
    fn intent_is_written_before_the_effect_is_allowed() {
        let store = Arc::new(MemoryStore::default());
        let mut k = Kernel::new(store.clone());
        k.start_run("r", json!(null), None, 0).unwrap();
        k.propose("r", req("root", "pay", json!({"amount": 5}))).unwrap();
        let entries = store.read("r").unwrap();
        assert!(matches!(entries.last().unwrap().entry, Entry::Intent { .. }));
    }

    #[test]
    fn crashed_call_replays_as_incomplete() {
        let store = Arc::new(MemoryStore::default());
        let mut k = Kernel::new(store.clone());
        k.start_run("r", json!(null), None, 0).unwrap();
        k.propose("r", req("root", "pay", json!({"amount": 5}))).unwrap();
        // Crash: no complete, no end_run.
        let mut k2 = Kernel::new(store);
        k2.open_replay("r", "replay").unwrap();
        let err = k2.propose("replay", req("root", "pay", json!({"amount": 5}))).unwrap_err();
        assert!(matches!(err, KernelError::Divergence(Divergence::Incomplete { .. })));
    }

    #[test]
    fn run_ids_cannot_be_reused() {
        let mut k = kernel();
        record(&mut k);
        assert!(matches!(k.start_run("r1", json!(null), None, 0), Err(KernelError::RunExists(_))));
    }
}
