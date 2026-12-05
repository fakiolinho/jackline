//! Where journals live. The kernel only sees this trait; the SQLite store is in
//! the `jackline-journal` crate, and Temporal can implement it later (spec D3).

use std::sync::Mutex;

use crate::entry::StoredEntry;

#[derive(Debug, thiserror::Error)]
#[error("journal store error: {0}")]
pub struct StoreError(pub String);

const TAMPERED: &str = "tampered: ";

impl StoreError {
    /// The store found evidence the journal was edited (not an I/O error).
    pub fn tampered(detail: impl Into<String>) -> Self {
        StoreError(format!("{TAMPERED}{}", detail.into()))
    }

    /// What was found, if this error reports tampering.
    pub fn tampered_detail(&self) -> Option<&str> {
        self.0.strip_prefix(TAMPERED)
    }
}

pub trait JournalStore: Send + Sync {
    /// Append entries durably, all or nothing. Must not return until they
    /// would survive a crash (spec G6).
    fn append(&self, entries: &[StoredEntry]) -> Result<(), StoreError>;
    /// All entries of a run, in sequence order. Empty if the run doesn't exist.
    fn read(&self, run_id: &str) -> Result<Vec<StoredEntry>, StoreError>;
    /// IDs of all runs in this store.
    fn list_runs(&self) -> Result<Vec<String>, StoreError>;
}

/// An in-memory store, for tests.
#[derive(Default)]
pub struct MemoryStore {
    entries: Mutex<Vec<StoredEntry>>,
}

impl JournalStore for MemoryStore {
    fn append(&self, entries: &[StoredEntry]) -> Result<(), StoreError> {
        self.entries.lock().unwrap().extend_from_slice(entries);
        Ok(())
    }

    fn read(&self, run_id: &str) -> Result<Vec<StoredEntry>, StoreError> {
        let mut out: Vec<_> = self
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.run_id == run_id)
            .cloned()
            .collect();
        out.sort_by_key(|e| e.seq);
        Ok(out)
    }

    fn list_runs(&self) -> Result<Vec<String>, StoreError> {
        let mut ids: Vec<String> = self
            .entries
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.run_id.clone())
            .collect();
        ids.sort();
        ids.dedup();
        Ok(ids)
    }
}
