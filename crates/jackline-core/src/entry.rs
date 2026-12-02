//! Journal entries and the hash chain.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::canonical::{self, Digest};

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

/// One record in a run's journal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    RunStarted {
        input: Value,
        code_version: Option<String>,
        jackline_version: String,
        started_at_ms: u64,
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
    },
    Result {
        effect_id: u64,
        outcome: Outcome,
    },
    RunEnded {
        status: String,
        output: Option<Value>,
        output_digest: Option<String>,
        error: Option<String>,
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
        Self { run_id: run_id.to_string(), seq, prev_hash, hash, entry }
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
            Entry::RunStarted { input: json!({"q": 1}), code_version: None, jackline_version: "t".into(), started_at_ms: 1 },
        );
        let e1 = StoredEntry::new(
            "r",
            1,
            e0.hash,
            Entry::Result { effect_id: 0, outcome: Outcome::Ok { value: json!("hi") } },
        );
        vec![e0, e1]
    }

    #[test]
    fn untouched_chain_verifies() {
        assert_eq!(verify_chain(&sample()), Ok(()));
    }

    #[test]
    fn edited_entry_is_detected() {
        let mut entries = sample();
        entries[1].entry = Entry::Result { effect_id: 0, outcome: Outcome::Ok { value: json!("bye") } };
        assert_eq!(verify_chain(&entries), Err(1));
    }

    #[test]
    fn floats_survive_a_json_round_trip_exactly() {
        // Regression: without serde_json's `float_roundtrip`, values like this
        // parsed back as a neighbouring f64 and broke the hash chain.
        for f in [0.09522146649246999_f64, 0.1 + 0.2, 1e-300, 1.7976931348623157e308, 1764667183.1234567] {
            let entry = Entry::Result { effect_id: 0, outcome: Outcome::Ok { value: json!(f) } };
            let stored = StoredEntry::new("r", 0, [0; 32], entry);
            let text = serde_json::to_string(&stored.entry).unwrap();
            let back: Entry = serde_json::from_str(&text).unwrap();
            assert_eq!(chain_hash(&[0; 32], "r", 0, &back), stored.hash, "{f}");
        }
    }

    #[test]
    fn deleted_entry_is_detected() {
        let mut entries = sample();
        entries.remove(0);
        assert_eq!(verify_chain(&entries), Err(1));
    }
}
