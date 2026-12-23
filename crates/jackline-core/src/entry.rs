//! Journal entries and the hash chain.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::canonical::{self, Digest};
use crate::pricing::PriceBook;
pub use jackline_budget::{CostVector, Limits};
pub use jackline_policy::{Constraint, Finding, Label, LabelSpec, Policy, Readers, ValueLabels};

/// Where an effect sits in the program: the task that issued it and its
/// position within that task. Stable across runs, whatever order parallel
/// branches finish in (spec G7).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CallIdentity {
    pub task_path: String,
    pub seq: u64,
}

impl std::fmt::Display for CallIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}#{}", self.task_path, self.seq)
    }
}

/// How an effect behaves if it has to be run again (spec G8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectClass {
    ReadOnly,
    Idempotent,
    Irreversible,
}

impl EffectClass {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "read_only" => Some(Self::ReadOnly),
            "idempotent" => Some(Self::Idempotent),
            "irreversible" => Some(Self::Irreversible),
            _ => None,
        }
    }
}

/// What happened when an effect ran.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Ok { value: Value },
    Error { error_type: String, message: String },
}

/// A run's or sub-run's budget (spec G2).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetConfig {
    #[serde(default)]
    pub limits: Limits,
    /// Absolute wall-clock deadline, milliseconds since the Unix epoch.
    #[serde(default)]
    pub deadline_ms: Option<u64>,
    /// Largest input any single LLM call may have.
    #[serde(default)]
    pub max_call_input_tokens: Option<u64>,
    /// Tool results larger than this are kept out of model context.
    #[serde(default)]
    pub max_tool_result_tokens: Option<u64>,
    /// How many approvals this run may ask a human for (spec G5).
    #[serde(default)]
    pub max_approvals: Option<u64>,
    /// How long an approval request stays valid. Default: 24 hours.
    #[serde(default)]
    pub approval_ttl_ms: Option<u64>,
}

/// The journal format version written to `meta.format_version` and checked on
/// open. Breaking journal changes increment it and ship with a migration.
pub const JOURNAL_FORMAT_VERSION: &str = "1";

/// Why the kernel refused an effect. Journaled, and repeated identically in replay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// `budget`, `deadline`, `no_price`, `context_too_large` or `oversized_input`.
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub dimension: Option<String>,
    #[serde(default)]
    pub needed: Option<u64>,
    #[serde(default)]
    pub available: Option<u64>,
    /// For policy refusals: each rule that fired and why.
    #[serde(default)]
    pub findings: Vec<Finding>,
}

/// One record in a run's journal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    RunStarted {
        input: Value,
        code_version: Option<String>,
        jackline_version: String,
        started_at_ms: u64,
        #[serde(default)]
        budget: BudgetConfig,
        #[serde(default)]
        price_table: String,
        #[serde(default)]
        prices: PriceBook,
        #[serde(default)]
        policy: Policy,
        /// Tools that may be granted (globs). `None`: any declared tool.
        #[serde(default)]
        allowed_tools: Option<Vec<String>>,
        /// The host can ask a human; otherwise approval rules refuse.
        #[serde(default)]
        approvals_enabled: bool,
    },
    /// Written durably before the effect executes (spec G6).
    Intent {
        effect_id: u64,
        identity: CallIdentity,
        effect_kind: String,
        target: String,
        args: Value,
        digest: String,
        effect_class: EffectClass,
        idempotency_key: String,
        mocked: bool,
        #[serde(default)]
        account: u32,
        /// The worst-case cost reserved before execution.
        #[serde(default)]
        cost_bound: CostVector,
        /// The run's context label when the call was made (spec G4).
        #[serde(default)]
        call_label: Option<Label>,
        #[serde(default)]
        capability: Option<u32>,
    },
    Result {
        effect_id: u64,
        outcome: Outcome,
        /// The actual cost charged.
        #[serde(default)]
        cost: CostVector,
        /// The actual cost exceeded the reserved bound (should never happen; reported if it does).
        #[serde(default)]
        overshoot: bool,
        /// A tool result too large to put into model context.
        #[serde(default)]
        oversized: bool,
        /// The result's labels (spec G4).
        #[serde(default)]
        labels: Option<ValueLabels>,
    },
    GrantIssued {
        capability: u32,
        tool: String,
        account: u32,
        parent: Option<u32>,
        max_calls: Option<u32>,
        expires_ms: Option<u64>,
        #[serde(default)]
        constraints: std::collections::BTreeMap<String, Vec<Constraint>>,
        manifest_digest: Option<String>,
    },
    /// Host code read a value; the account's context label rose to include it.
    Reveal {
        account: u32,
        label: Label,
    },
    /// A call needs a human's approval (spec G5). The approval is bound to `digest`.
    ApprovalRequested {
        identity: CallIdentity,
        account: u32,
        target: String,
        digest: String,
        summary: String,
        #[serde(default)]
        findings: Vec<Finding>,
        requested_at_ms: u64,
        expires_ms: u64,
    },
    ApprovalDecided {
        identity: CallIdentity,
        approved: bool,
        by: String,
        reason: String,
        decided_at_ms: u64,
    },
    /// An irreversible call whose outcome was unknown after a crash was settled (spec G8).
    InDoubtResolved {
        identity: CallIdentity,
        effect_id: u64,
        committed: bool,
        by: String,
    },
    /// A resumed run continued from here (spec G9).
    Resumed {
        code_version: Option<String>,
        code_changed: bool,
        jackline_version: String,
        resumed_at_ms: u64,
    },
    /// An explicit endorsement or declassification (spec G4).
    Relabel {
        account: u32,
        /// `endorse` or `declassify`.
        action: String,
        reason: String,
        evidence: Option<String>,
        before: Label,
        after: Label,
    },
    Refused {
        identity: CallIdentity,
        effect_kind: String,
        target: String,
        args: Value,
        digest: String,
        refusal: Refusal,
    },
    SubRunStarted {
        identity: CallIdentity,
        parent_account: u32,
        account: u32,
        budget: BudgetConfig,
        digest: String,
    },
    SubRunEnded {
        account: u32,
        spent: CostVector,
    },
    RunEnded {
        status: String,
        output: Option<Value>,
        output_digest: Option<String>,
        error: Option<String>,
        #[serde(default)]
        spent: CostVector,
    },
}

/// An entry as stored: position in the run, and its place in the hash chain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredEntry {
    pub run_id: String,
    pub seq: u64,
    pub prev_hash: Digest,
    pub hash: Digest,
    pub entry: Entry,
}

/// The hash of an entry: BLAKE3 over the previous hash followed by the
/// canonical encoding of the run ID, sequence number and entry.
pub fn chain_hash(prev: &Digest, run_id: &str, seq: u64, entry: &Entry) -> Digest {
    let body = json!({
        "run_id": run_id,
        "seq": seq,
        "entry": serde_json::to_value(entry).expect("entries always serialize"),
    });
    let mut hasher = blake3::Hasher::new();
    hasher.update(prev);
    hasher.update(&canonical::encode(&body));
    *hasher.finalize().as_bytes()
}

impl StoredEntry {
    pub fn new(run_id: &str, seq: u64, prev_hash: Digest, entry: Entry) -> Self {
        let hash = chain_hash(&prev_hash, run_id, seq, &entry);
        Self {
            run_id: run_id.to_string(),
            seq,
            prev_hash,
            hash,
            entry,
        }
    }
}

/// Check a run's entries form an unbroken, untampered chain starting at seq 0.
/// Returns the sequence number of the first bad entry, if any.
pub fn verify_chain(entries: &[StoredEntry]) -> Result<(), u64> {
    let mut prev = [0u8; 32];
    for (i, e) in entries.iter().enumerate() {
        if e.seq != i as u64 || e.prev_hash != prev {
            return Err(e.seq);
        }
        if chain_hash(&prev, &e.run_id, e.seq, &e.entry) != e.hash {
            return Err(e.seq);
        }
        prev = e.hash;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<StoredEntry> {
        let e0 = StoredEntry::new(
            "r",
            0,
            [0; 32],
            Entry::RunStarted {
                input: json!({"q": 1}),
                code_version: None,
                jackline_version: "t".into(),
                started_at_ms: 1,
                budget: BudgetConfig::default(),
                price_table: String::new(),
                prices: PriceBook::default(),
                policy: Policy::default(),
                allowed_tools: None,
                approvals_enabled: false,
            },
        );
        let e1 = StoredEntry::new(
            "r",
            1,
            e0.hash,
            Entry::Result {
                effect_id: 0,
                outcome: Outcome::Ok { value: json!("hi") },
                cost: CostVector::default(),
                overshoot: false,
                oversized: false,
                labels: None,
            },
        );
        vec![e0, e1]
    }

    #[test]
    fn m1_journal_entries_still_load() {
        let old = r#"{"kind":"result","effect_id":0,"outcome":{"status":"ok","value":1}}"#;
        let entry: Entry = serde_json::from_str(old).unwrap();
        assert!(matches!(
            entry,
            Entry::Result {
                overshoot: false,
                ..
            }
        ));
    }

    #[test]
    fn untouched_chain_verifies() {
        assert_eq!(verify_chain(&sample()), Ok(()));
    }

    #[test]
    fn edited_entry_is_detected() {
        let mut entries = sample();
        entries[1].entry = Entry::Result {
            effect_id: 0,
            outcome: Outcome::Ok {
                value: json!("bye"),
            },
            cost: CostVector::default(),
            overshoot: false,
            oversized: false,
            labels: None,
        };
        assert_eq!(verify_chain(&entries), Err(1));
    }

    #[test]
    fn floats_survive_a_json_round_trip_exactly() {
        // Regression: without serde_json's `float_roundtrip`, values like this
        // parsed back as a neighbouring f64 and broke the hash chain.
        for f in [
            0.09522146649246999_f64,
            0.1 + 0.2,
            1e-300,
            1.7976931348623157e308,
            1764667183.1234567,
        ] {
            let entry = Entry::Result {
                effect_id: 0,
                outcome: Outcome::Ok { value: json!(f) },
                cost: CostVector::default(),
                overshoot: false,
                oversized: false,
                labels: None,
            };
            let stored = StoredEntry::new("r", 0, [0; 32], entry);
            let text = serde_json::to_string(&stored.entry).unwrap();
            let back: Entry = serde_json::from_str(&text).unwrap();
            assert_eq!(chain_hash(&[0; 32], "r", 0, &back), stored.hash, "{f}");
        }
    }

    #[test]
    fn frozen_format_1_chain_hashes_do_not_change() {
        let e0 = StoredEntry::new(
            "frozen-run",
            0,
            [0; 32],
            Entry::RunStarted {
                input: json!({"args": ["x"]}),
                code_version: Some("v1".into()),
                jackline_version: "0.8.1".into(),
                started_at_ms: 1_000,
                budget: BudgetConfig::default(),
                price_table: "test".into(),
                prices: PriceBook::default(),
                policy: Policy::default(),
                allowed_tools: Some(vec!["search".into()]),
                approvals_enabled: false,
            },
        );
        let e1 = StoredEntry::new(
            "frozen-run",
            1,
            e0.hash,
            Entry::Intent {
                effect_id: 1,
                identity: CallIdentity {
                    task_path: "root".into(),
                    seq: 0,
                },
                effect_kind: "llm".into(),
                target: "mock:mock".into(),
                args: json!({"messages": [{"role": "user", "content": "hi"}]}),
                digest: "digest".into(),
                effect_class: EffectClass::ReadOnly,
                idempotency_key: "key".into(),
                mocked: true,
                account: 0,
                cost_bound: CostVector::default(),
                call_label: None,
                capability: None,
            },
        );
        let e2 = StoredEntry::new(
            "frozen-run",
            2,
            e1.hash,
            Entry::Result {
                effect_id: 1,
                outcome: Outcome::Ok {
                    value: json!({"answer": "hi"}),
                },
                cost: CostVector::default(),
                overshoot: false,
                oversized: false,
                labels: None,
            },
        );
        let e3 = StoredEntry::new(
            "frozen-run",
            3,
            e2.hash,
            Entry::Refused {
                identity: CallIdentity {
                    task_path: "root".into(),
                    seq: 1,
                },
                effect_kind: "tool".into(),
                target: "pay".into(),
                args: json!({"amount": 1}),
                digest: "digest2".into(),
                refusal: Refusal {
                    code: "policy".into(),
                    message: "no".into(),
                    dimension: None,
                    needed: None,
                    available: None,
                    findings: Vec::new(),
                },
            },
        );
        let e4 = StoredEntry::new(
            "frozen-run",
            4,
            e3.hash,
            Entry::RunEnded {
                status: "completed".into(),
                output: Some(json!("done")),
                output_digest: Some("out".into()),
                error: None,
                spent: CostVector::default(),
            },
        );
        let e5 = StoredEntry::new(
            "frozen-run",
            5,
            e4.hash,
            Entry::GrantIssued {
                capability: 1,
                tool: "search".into(),
                account: 0,
                parent: None,
                max_calls: Some(3),
                expires_ms: Some(5_000),
                constraints: Default::default(),
                manifest_digest: Some("manifest".into()),
            },
        );
        let e6 = StoredEntry::new(
            "frozen-run",
            6,
            e5.hash,
            Entry::Reveal {
                account: 0,
                label: Label::untrusted_private(),
            },
        );
        let e7 = StoredEntry::new(
            "frozen-run",
            7,
            e6.hash,
            Entry::Relabel {
                account: 0,
                action: "endorse".into(),
                reason: "ok".into(),
                evidence: Some("check@root#1".into()),
                before: Label::untrusted_private(),
                after: Label::trusted_public(),
            },
        );
        let e8 = StoredEntry::new(
            "frozen-run",
            8,
            e7.hash,
            Entry::ApprovalRequested {
                identity: CallIdentity {
                    task_path: "root".into(),
                    seq: 2,
                },
                account: 0,
                target: "pay".into(),
                digest: "ad".into(),
                summary: "Approve pay(1)".into(),
                findings: vec![Finding {
                    rule: "requires_trusted".into(),
                    rule_index: 0,
                    why: "untrusted".into(),
                }],
                requested_at_ms: 2_000,
                expires_ms: 3_000,
            },
        );
        let e9 = StoredEntry::new(
            "frozen-run",
            9,
            e8.hash,
            Entry::ApprovalDecided {
                identity: CallIdentity {
                    task_path: "root".into(),
                    seq: 2,
                },
                approved: true,
                by: "alice".into(),
                reason: "ok".into(),
                decided_at_ms: 2_500,
            },
        );
        let e10 = StoredEntry::new(
            "frozen-run",
            10,
            e9.hash,
            Entry::InDoubtResolved {
                identity: CallIdentity {
                    task_path: "root".into(),
                    seq: 3,
                },
                effect_id: 9,
                committed: false,
                by: "reconciler".into(),
            },
        );
        let e11 = StoredEntry::new(
            "frozen-run",
            11,
            e10.hash,
            Entry::Resumed {
                code_version: Some("v2".into()),
                code_changed: true,
                jackline_version: "0.8.1".into(),
                resumed_at_ms: 4_000,
            },
        );
        let e12 = StoredEntry::new(
            "frozen-run",
            12,
            e11.hash,
            Entry::SubRunStarted {
                identity: CallIdentity {
                    task_path: "root".into(),
                    seq: 4,
                },
                parent_account: 0,
                account: 1,
                budget: BudgetConfig::default(),
                digest: "sub".into(),
            },
        );
        let e13 = StoredEntry::new(
            "frozen-run",
            13,
            e12.hash,
            Entry::SubRunEnded {
                account: 1,
                spent: CostVector::default(),
            },
        );
        // Changing any serialized field of these entries (or the canonical
        // encoding / chain hash) changes these hashes: a format version bump
        // and migration are required instead.
        assert_eq!(
            canonical::hex(&e0.hash),
            "cfff6d99ce66f724a820c9eb8f174ad28a18d55295b3f3a768ed3f0d430ea409"
        );
        assert_eq!(
            canonical::hex(&e1.hash),
            "06d2a635e5aa459cddb4f41da8fbfa57a1702648a09790e09d9b2d23448f4e0b"
        );
        assert_eq!(
            canonical::hex(&e2.hash),
            "04270d909f34e4598f237b0f9264f23a439d69039710de9ae36caccb1610ae58"
        );
        assert_eq!(
            canonical::hex(&e3.hash),
            "91e6b5d741d02e3a9f14d0e335b4399f6b15f5a4b82701d5bc882a5e79e0ab6f"
        );
        assert_eq!(
            canonical::hex(&e4.hash),
            "a10ed75c46d3b77fd9adc3b6cde1df85dd268873837ebda80122de8a38c915b9"
        );
        assert_eq!(
            canonical::hex(&e5.hash),
            "a11ce33ce9fbe9a752d2791ff5abfaf3bf946c9d7ac4504457d3b069363ad4c8"
        );
        assert_eq!(
            canonical::hex(&e6.hash),
            "36933cafbdd837b483c989e7a535c2051db56b9dc9ee5efd42fdb949899576a9"
        );
        assert_eq!(
            canonical::hex(&e7.hash),
            "3c19ce1337c133140273c891ab68c13011105efeff9de4c271ac21f127ca6d39"
        );
        assert_eq!(
            canonical::hex(&e8.hash),
            "aa0a17a505ed7e48d21a926304eea0bfb8b4bb11633d8ad46faaed182cbb9b97"
        );
        assert_eq!(
            canonical::hex(&e9.hash),
            "dea20253f8908e07b6f113f7a8376fd465db1a0d3e28f53d6b067d9dc29f1c18"
        );
        assert_eq!(
            canonical::hex(&e10.hash),
            "c4adcaa4096137f4b3f109e0d2bb8b2bf8a2805fa890f2384f286dd3fecedf14"
        );
        assert_eq!(
            canonical::hex(&e11.hash),
            "ca3514f6f0972cef52853046ca2697f3d64b28c83451a2a7693c2698c4f9f171"
        );
        assert_eq!(
            canonical::hex(&e12.hash),
            "d6dd762458bf1bafefc696d458ad94ab0c5d713b2dae578298e3121c8cbf1902"
        );
        assert_eq!(
            canonical::hex(&e13.hash),
            "11b8cc29d8c6398aaba502284d776041d730176be115ec13ac4310e2941d0728"
        );
        assert_eq!(
            verify_chain(&[e0, e1, e2, e3, e4, e5, e6, e7, e8, e9, e10, e11, e12, e13]),
            Ok(())
        );
    }

    #[test]
    fn deleted_entry_is_detected() {
        let mut entries = sample();
        entries.remove(0);
        assert_eq!(verify_chain(&entries), Err(1));
    }
}
