//! Labels: where a value came from and who may see it (spec G4).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

/// How far a value can be trusted to steer the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Integrity {
    /// Influenced by something outside the developer's control (a web page,
    /// an email, a model that read either).
    Untrusted,
    /// Extracted from untrusted text through a quarantined, schema-constrained
    /// model: a boolean, an enum, a bounded number or a pattern-matching ID.
    /// Weaker than `Untrusted` but not `Trusted`; policies must opt in.
    UntrustedTyped,
    /// From the developer, the user, or a source declared trustworthy.
    Trusted,
}

/// Who may receive a value.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "principals")]
pub enum Readers {
    Public,
    /// Only these principals (an empty set means private).
    Only(BTreeSet<String>),
}

impl Readers {
    pub fn private() -> Self {
        Readers::Only(BTreeSet::new())
    }

    pub fn allows(&self, principal: &str) -> bool {
        match self {
            Readers::Public => true,
            Readers::Only(set) => set.contains(principal),
        }
    }

    /// The readers allowed by both.
    pub fn meet(&self, other: &Readers) -> Readers {
        match (self, other) {
            (Readers::Public, r) | (r, Readers::Public) => r.clone(),
            (Readers::Only(a), Readers::Only(b)) => {
                Readers::Only(a.intersection(b).cloned().collect())
            }
        }
    }
}

/// The most sources a label remembers (for explanations). Beyond this, the
/// label still joins correctly; it just names fewer sources.
pub const MAX_SOURCES: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Label {
    pub integrity: Integrity,
    pub readers: Readers,
    #[serde(default)]
    pub tags: BTreeSet<String>,
    /// Which effects the value came from, e.g. `read_email@root#3`.
    #[serde(default)]
    pub sources: BTreeSet<String>,
}

impl Label {
    /// Data the developer wrote or controls.
    pub fn trusted_public() -> Self {
        Label {
            integrity: Integrity::Trusted,
            readers: Readers::Public,
            tags: BTreeSet::new(),
            sources: BTreeSet::new(),
        }
    }

    /// The default for anything from the outside world (spec D5).
    pub fn untrusted_private() -> Self {
        Label {
            integrity: Integrity::Untrusted,
            readers: Readers::private(),
            tags: BTreeSet::new(),
            sources: BTreeSet::new(),
        }
    }

    pub fn is_trusted(&self) -> bool {
        self.integrity == Integrity::Trusted
    }

    /// Trusted, or `untrusted_typed` when a policy explicitly allows it.
    pub fn is_trusted_or_typed(&self) -> bool {
        matches!(
            self.integrity,
            Integrity::Trusted | Integrity::UntrustedTyped
        )
    }

    /// The label of a value derived from both: least trusted, fewest readers,
    /// all tags, all sources.
    pub fn join(&self, other: &Label) -> Label {
        let mut sources: BTreeSet<String> = self.sources.union(&other.sources).cloned().collect();
        while sources.len() > MAX_SOURCES {
            let last = sources.iter().next_back().cloned().unwrap();
            sources.remove(&last);
        }
        Label {
            integrity: self.integrity.min(other.integrity),
            readers: self.readers.meet(&other.readers),
            tags: self.tags.union(&other.tags).cloned().collect(),
            sources,
        }
    }

    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        if self.sources.len() < MAX_SOURCES {
            self.sources.insert(source.into());
        }
        self
    }

    /// True if `self` can flow anywhere `other` can, i.e. it is no less
    /// restricted: at most as trusted, at most the same readers, at least the same tags.
    pub fn at_least_as_restricted_as(&self, other: &Label) -> bool {
        let readers_ok = match (&self.readers, &other.readers) {
            (_, Readers::Public) => true,
            (Readers::Public, Readers::Only(_)) => false,
            (Readers::Only(a), Readers::Only(b)) => a.is_subset(b),
        };
        self.integrity <= other.integrity && readers_ok && other.tags.is_subset(&self.tags)
    }
}

impl fmt::Display for Label {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let integrity = match self.integrity {
            Integrity::Trusted => "trusted",
            Integrity::UntrustedTyped => "untrusted_typed",
            Integrity::Untrusted => "untrusted",
        };
        let readers = match &self.readers {
            Readers::Public => "public".to_string(),
            Readers::Only(s) if s.is_empty() => "private".to_string(),
            Readers::Only(s) => format!(
                "readers: {}",
                s.iter().cloned().collect::<Vec<_>>().join(", ")
            ),
        };
        write!(f, "{integrity}, {readers}")?;
        if !self.tags.is_empty() {
            write!(
                f,
                ", tags: {}",
                self.tags.iter().cloned().collect::<Vec<_>>().join(", ")
            )?;
        }
        if !self.sources.is_empty() {
            write!(
                f,
                ", from {}",
                self.sources.iter().cloned().collect::<Vec<_>>().join(", ")
            )?;
        }
        Ok(())
    }
}

/// What a tool declares about its output (trusted configuration, spec N10).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelSpec {
    pub base: Label,
    /// Labels for top-level fields of a structured result; others get `base`.
    #[serde(default)]
    pub fields: BTreeMap<String, Label>,
    /// The output is trustworthy whatever arguments the tool was called with
    /// (for verifiers like "does this order belong to this customer?").
    #[serde(default)]
    pub independent_of_args: bool,
}

impl Default for LabelSpec {
    fn default() -> Self {
        LabelSpec {
            base: Label::untrusted_private(),
            fields: BTreeMap::new(),
            independent_of_args: false,
        }
    }
}

/// A stored value's labels: one for the whole value, plus per-field overrides.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValueLabels {
    pub base: Label,
    #[serde(default)]
    pub fields: BTreeMap<String, Label>,
}

impl ValueLabels {
    pub fn uniform(label: Label) -> Self {
        ValueLabels {
            base: label,
            fields: BTreeMap::new(),
        }
    }

    /// The label of the whole value, or of one top-level field.
    pub fn of(&self, field: Option<&str>) -> Label {
        match field {
            Some(f) => self
                .fields
                .get(f)
                .cloned()
                .unwrap_or_else(|| self.base.clone()),
            // The whole value carries every field's restrictions.
            None => self
                .fields
                .values()
                .fold(self.base.clone(), |acc, l| acc.join(l)),
        }
    }

    /// Join a label into every part: least trusted, fewest readers, all tags
    /// and sources (used so a tool result inherits taint from its arguments).
    pub fn join_label(mut self, cap: &Label) -> Self {
        self.base = self.base.join(cap);
        self.fields.values_mut().for_each(|l| *l = l.join(cap));
        self
    }

    /// Lower the integrity of every part to at most `cap`, keeping readers and tags.
    pub fn cap_integrity(mut self, cap: &Label) -> Self {
        let lower = |l: &mut Label| {
            l.integrity = l.integrity.min(cap.integrity);
            l.sources = l
                .sources
                .union(&cap.sources)
                .take(MAX_SOURCES)
                .cloned()
                .collect();
        };
        lower(&mut self.base);
        self.fields.values_mut().for_each(lower);
        self
    }

    pub fn with_source(mut self, source: &str) -> Self {
        let add = |l: &mut Label| {
            l.sources.insert(source.to_string());
        };
        add(&mut self.base);
        self.fields.values_mut().for_each(add);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn readers(names: &[&str]) -> Readers {
        Readers::Only(names.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn join_takes_the_more_restrictive_of_everything() {
        let a = Label {
            integrity: Integrity::Trusted,
            readers: readers(&["alice", "bob"]),
            tags: BTreeSet::from(["x".into()]),
            sources: BTreeSet::from(["s1".into()]),
        };
        let b = Label {
            integrity: Integrity::Untrusted,
            readers: readers(&["bob", "carol"]),
            tags: BTreeSet::from(["y".into()]),
            sources: BTreeSet::from(["s2".into()]),
        };
        let j = a.join(&b);
        assert_eq!(j.integrity, Integrity::Untrusted);
        assert_eq!(j.readers, readers(&["bob"]));
        assert_eq!(j.tags.len(), 2);
        assert_eq!(j.sources.len(), 2);
        assert!(j.at_least_as_restricted_as(&a) && j.at_least_as_restricted_as(&b));
    }

    #[test]
    fn public_is_the_identity_for_readers() {
        assert_eq!(Readers::Public.meet(&readers(&["a"])), readers(&["a"]));
        assert_eq!(Readers::Public.meet(&Readers::Public), Readers::Public);
    }

    #[test]
    fn the_whole_value_carries_every_field_restriction() {
        let mut v = ValueLabels::uniform(Label::trusted_public());
        v.fields.insert("body".into(), Label::untrusted_private());
        assert!(v.of(Some("customer_id")).is_trusted());
        assert!(!v.of(Some("body")).is_trusted());
        assert!(!v.of(None).is_trusted());
    }

    #[test]
    fn typed_untrusted_sits_between_untrusted_and_trusted() {
        let typed = Label {
            integrity: Integrity::UntrustedTyped,
            ..Label::untrusted_private()
        };
        assert!(!typed.is_trusted());
        assert!(typed.is_trusted_or_typed());
        assert!(typed.at_least_as_restricted_as(&Label::trusted_public()));
        assert!(Label::untrusted_private().at_least_as_restricted_as(&typed));
        assert!(!typed.at_least_as_restricted_as(&Label::untrusted_private()));
        assert_eq!(
            typed.join(&Label::untrusted_private()).integrity,
            Integrity::Untrusted
        );
        assert_eq!(
            typed.join(&Label::trusted_public()).integrity,
            Integrity::UntrustedTyped
        );
        assert!(typed.to_string().starts_with("untrusted_typed"));
    }

    #[test]
    fn sources_are_bounded() {
        let mut l = Label::trusted_public();
        for i in 0..20 {
            l = l.join(&Label {
                sources: BTreeSet::from([format!("s{i:02}")]),
                ..Label::trusted_public()
            });
        }
        assert_eq!(l.sources.len(), MAX_SOURCES);
    }
}
