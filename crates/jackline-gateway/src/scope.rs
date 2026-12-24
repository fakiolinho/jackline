//! Budget scopes: paths like `platform/org:12/store:345/conv:abc`, most
//! general first, and the patterns budgets are written with
//! (`platform/org:*/store:*`).

use anyhow::{bail, Result};

pub const MAX_SCOPE_LEN: usize = 512;
const MAX_SEGMENTS: usize = 16;

fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.' | b'@' | b'=')
        })
}

/// A concrete scope from a request's `X-Jackline-Scope` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    segments: Vec<String>,
}

impl Scope {
    pub fn parse(s: &str) -> Result<Self> {
        if s.len() > MAX_SCOPE_LEN {
            bail!("scope is longer than {MAX_SCOPE_LEN} characters");
        }
        let segments: Vec<String> = s.split('/').map(str::to_string).collect();
        if segments.len() > MAX_SEGMENTS {
            bail!("scope has more than {MAX_SEGMENTS} segments");
        }
        if let Some(bad) = segments.iter().find(|seg| !valid_segment(seg)) {
            bail!(
                "scope segment {bad:?} is empty or has characters other than letters, digits and :-_.@="
            );
        }
        Ok(Scope { segments })
    }

    pub fn default_scope() -> Self {
        Scope {
            segments: vec!["default".into()],
        }
    }

    /// Every prefix of the path, most general first: `a`, `a/b`, `a/b/c`.
    pub fn prefixes(&self) -> impl Iterator<Item = (usize, String)> + '_ {
        (1..=self.segments.len()).map(move |n| (n, self.segments[..n].join("/")))
    }

    pub fn segments(&self) -> &[String] {
        &self.segments
    }

    /// Whether `other` is equal to or inside this scope.
    pub fn is_prefix_of(&self, other: &Scope) -> bool {
        other.segments.starts_with(&self.segments)
    }

    pub fn as_string(&self) -> String {
        self.segments.join("/")
    }
}

/// A scope pattern from the config. A segment `name:*` matches any
/// `name:<id>`, and `*` matches any segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern {
    segments: Vec<String>,
    source: String,
}

impl Pattern {
    pub fn parse(s: &str) -> Result<Self> {
        let segments: Vec<String> = s.split('/').map(str::to_string).collect();
        for seg in &segments {
            let literal = seg.strip_suffix('*').unwrap_or(seg);
            if seg != "*"
                && !(literal.ends_with(':') && valid_segment(literal) || valid_segment(seg))
            {
                bail!("budget scope {s:?}: segment {seg:?} isn't a name, name:id, name:* or *");
            }
        }
        Ok(Pattern {
            segments,
            source: s.to_string(),
        })
    }

    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// Whether the first `n` segments of `scope` match this pattern exactly.
    pub fn matches_prefix(&self, scope: &Scope, n: usize) -> bool {
        n == self.segments.len()
            && self
                .segments
                .iter()
                .zip(scope.segments())
                .all(|(p, s)| segment_matches(p, s))
    }
}

fn segment_matches(pattern: &str, segment: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    match pattern.strip_suffix('*') {
        Some(prefix) if prefix.ends_with(':') => {
            segment.len() > prefix.len() && segment.starts_with(prefix)
        }
        _ => pattern == segment,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_go_from_general_to_specific() {
        let s = Scope::parse("platform/org:12/store:345").unwrap();
        let p: Vec<_> = s.prefixes().map(|(_, p)| p).collect();
        assert_eq!(
            p,
            ["platform", "platform/org:12", "platform/org:12/store:345"]
        );
    }

    #[test]
    fn patterns_match_ids_and_whole_segments() {
        let s = Scope::parse("platform/org:12/store:345/conv:abc").unwrap();
        let store = Pattern::parse("platform/org:*/store:*").unwrap();
        assert!(store.matches_prefix(&s, 3));
        assert!(!store.matches_prefix(&s, 4));
        assert!(Pattern::parse("platform/*/store:345")
            .unwrap()
            .matches_prefix(&s, 3));
        assert!(!Pattern::parse("platform/org:13")
            .unwrap()
            .matches_prefix(&s, 2));
        assert!(!Pattern::parse("platform/team:*")
            .unwrap()
            .matches_prefix(&s, 2));
    }

    #[test]
    fn bad_scopes_are_refused() {
        assert!(Scope::parse("platform//x").is_err());
        assert!(Scope::parse("platform/a b").is_err());
        assert!(Scope::parse(&"a/".repeat(20)).is_err());
        assert!(Pattern::parse("platform/org:**").is_err());
    }
}
