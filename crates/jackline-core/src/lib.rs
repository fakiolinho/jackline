//! Jackline kernel core.
//!
//! See `docs/spec/kernel-architecture.md` for the design and
//! `docs/spec/guarantees.md` for what the kernel promises.
//!
//! M1 covers: canonical encoding and digests, the hash-chained journal,
//! call identity, and the live/replay run state machine.

#![forbid(unsafe_code)]

pub mod canonical;
pub mod entry;
pub mod kernel;
pub mod pricing;
pub mod seal;
pub mod store;

pub use entry::{CallIdentity, EffectClass, Entry, Outcome, StoredEntry};
pub use jackline_policy::extract::integrity_name as extract_integrity_name;
pub use jackline_policy::ExtractionSchema;
pub use kernel::{Divergence, EffectRequest, Kernel, KernelError, Proposal, Replayed};
pub use store::{JournalStore, MemoryStore, StoreError};
