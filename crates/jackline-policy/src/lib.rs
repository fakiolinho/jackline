//! Labels, policy rules and capability constraints for the Jackline kernel
//! (spec G3, G4). Pure functions: no I/O, no clocks.

#![forbid(unsafe_code)]

pub mod extract;
pub mod label;
pub mod rules;

pub use extract::ExtractionSchema;
pub use label::{Integrity, Label, LabelSpec, Readers, ValueLabels};
pub use rules::{glob, CallView, Constraint, Decision, Finding, Otherwise, Policy, Rule};
