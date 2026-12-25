//! Policy rules and capability constraints (spec G3, G4).
//!
//! Rules are a small declarative language, so a policy can be exported for
//! review, loaded back identically, and compared mechanically. Policies are
//! pure: a decision depends only on the call, its labels and its arguments.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::label::{Integrity, Label};

/// `*` matches any run of characters; everything else matches literally.
pub fn glob(pattern: &str, text: &str) -> bool {
    // Iterative wildcard matching with single-star backtracking: linear in the
    // common case and O(pattern * text) worst case, never exponential.
    let p = pattern.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut star_ti) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            star_ti += 1;
            ti = star_ti;
            pi = s + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn any_glob(patterns: &[String], text: &str) -> bool {
    patterns.iter().any(|p| glob(p, text))
}

/// What to do when a rule's condition isn't met.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Otherwise {
    #[default]
    Refuse,
    /// Ask a human; an approved call is a one-time exception (spec G5).
    Approve,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum Rule {
    /// The call (or, with `args`, these arguments) must be trusted, so
    /// injected text can't trigger or parameterise it.
    RequiresTrusted {
        tools: Vec<String>,
        #[serde(default)]
        args: Option<Vec<String>>,
        #[serde(default)]
        otherwise: Otherwise,
        /// Accept `untrusted_typed` extraction results as satisfying this rule.
        /// Off by default: typed data still cannot steer an action unless the
        /// policy opts in.
        #[serde(default)]
        allow_untrusted_typed: bool,
    },
    /// Values with these tags may not flow into these arguments, unless the
    /// destination (the value of `destination_arg`) is one of their readers.
    NoFlow {
        tags: String,
        /// `tool.arg` selectors, globs allowed: `send_email.to`, `http_*.*`.
        into: Vec<String>,
        #[serde(default)]
        destination_arg: Option<String>,
    },
    /// Calls made in an untrusted context need a human's approval.
    ApproveIfUntrusted { tools: Vec<String> },
}

impl Rule {
    pub fn describe(&self) -> String {
        match self {
            Rule::RequiresTrusted {
                tools,
                args: None,
                otherwise,
                allow_untrusted_typed,
            } => {
                format!(
                    "requires_trusted({}{}{})",
                    tools.join(", "),
                    otherwise_text(*otherwise),
                    typed_text(*allow_untrusted_typed)
                )
            }
            Rule::RequiresTrusted {
                tools,
                args: Some(a),
                otherwise,
                allow_untrusted_typed,
            } => {
                format!(
                    "requires_trusted({}, args=[{}]{}{})",
                    tools.join(", "),
                    a.join(", "),
                    otherwise_text(*otherwise),
                    typed_text(*allow_untrusted_typed)
                )
            }
            Rule::NoFlow {
                tags,
                into,
                destination_arg,
            } => format!(
                "no_flow(tags={tags}, into=[{}]{})",
                into.join(", "),
                destination_arg
                    .as_ref()
                    .map(|d| format!(", unless `{d}` is a reader"))
                    .unwrap_or_default()
            ),
            Rule::ApproveIfUntrusted { tools } => {
                format!("approve_if_untrusted({})", tools.join(", "))
            }
        }
    }
}

fn otherwise_text(o: Otherwise) -> &'static str {
    match o {
        Otherwise::Refuse => "",
        Otherwise::Approve => ", otherwise=approve",
    }
}

fn typed_text(allow: bool) -> &'static str {
    if allow {
        ", allow_untrusted_typed"
    } else {
        ""
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub rules: Vec<Rule>,
}

/// A tool call as the policy sees it.
pub struct CallView<'a> {
    pub tool: &'a str,
    /// The run's context label at the time of the call (spec G4).
    pub call_label: &'a Label,
    /// Each argument's value and label.
    pub args: &'a BTreeMap<String, (Value, Label)>,
}

/// Why a rule fired, for the developer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub rule: String,
    pub rule_index: usize,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    NeedsApproval(Vec<Finding>),
    Refuse(Vec<Finding>),
}

impl Policy {
    /// Evaluate every rule; the strictest outcome wins (refuse > approve > allow).
    pub fn decide(&self, call: &CallView) -> Decision {
        let mut refuse = Vec::new();
        let mut approve = Vec::new();
        for (i, rule) in self.rules.iter().enumerate() {
            let finding = |why: String| Finding {
                rule: rule.describe(),
                rule_index: i,
                why,
            };
            match rule {
                Rule::RequiresTrusted {
                    tools,
                    args,
                    otherwise,
                    allow_untrusted_typed,
                } if any_glob(tools, call.tool) => {
                    let accepted = |l: &Label| {
                        l.is_trusted()
                            || (*allow_untrusted_typed && l.integrity == Integrity::UntrustedTyped)
                    };
                    let bad: Vec<String> = match args {
                        None if !accepted(call.call_label) => {
                            let what = if call.call_label.integrity == Integrity::UntrustedTyped {
                                "untrusted_typed"
                            } else {
                                "untrusted"
                            };
                            vec![format!(
                                "the decision to call `{}` was made in an {what} context ({})",
                                call.tool, call.call_label
                            )]
                        }
                        None => vec![],
                        Some(names) => names
                            .iter()
                            .filter_map(|n| match call.args.get(n) {
                                Some((_, l)) if accepted(l) => None,
                                Some((_, l)) => {
                                    let what = if l.integrity == Integrity::UntrustedTyped {
                                        "untrusted_typed"
                                    } else {
                                        "untrusted"
                                    };
                                    Some(format!("argument `{n}` is {what} ({l})"))
                                }
                                None => Some(format!(
                                    "argument `{n}` is missing, so its trust can't be checked"
                                )),
                            })
                            .collect(),
                    };
                    for why in bad {
                        match otherwise {
                            Otherwise::Refuse => refuse.push(finding(why)),
                            Otherwise::Approve => approve.push(finding(why)),
                        }
                    }
                }
                Rule::NoFlow {
                    tags,
                    into,
                    destination_arg,
                } => {
                    let destination = destination_arg
                        .as_ref()
                        .and_then(|d| call.args.get(d))
                        .and_then(|(v, _)| v.as_str().map(str::to_owned));
                    for (name, (_, label)) in call.args {
                        let selector = format!("{}.{}", call.tool, name);
                        if !any_glob(into, &selector) {
                            continue;
                        }
                        for tag in label.tags.iter().filter(|t| glob(tags, t)) {
                            let allowed = destination
                                .as_deref()
                                .is_some_and(|d| label.readers.allows(d));
                            if !allowed {
                                refuse.push(finding(format!(
                                    "argument `{name}` carries `{tag}` data ({label}), which may not flow into `{selector}`{}",
                                    destination.as_ref().map(|d| format!(" for `{d}`")).unwrap_or_default()
                                )));
                            }
                        }
                    }
                }
                Rule::ApproveIfUntrusted { tools }
                    if any_glob(tools, call.tool) && !call.call_label.is_trusted() =>
                {
                    approve.push(finding(format!(
                        "`{}` was called in an untrusted context ({})",
                        call.tool, call.call_label
                    )));
                }
                _ => {}
            }
        }
        if !refuse.is_empty() {
            Decision::Refuse(refuse)
        } else if !approve.is_empty() {
            Decision::NeedsApproval(approve)
        } else {
            Decision::Allow
        }
    }
}

// ---------------------------------------------------------------- capability constraints

/// A limit on one argument of a capability (spec G3).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Constraint {
    AtMost { value: f64 },
    AtLeast { value: f64 },
    OneOf { values: Vec<Value> },
    Equals { value: Value },
    Prefix { value: String },
}

impl Constraint {
    pub fn check(&self, v: &Value) -> bool {
        match self {
            Constraint::AtMost { value } => v.as_f64().is_some_and(|x| x <= *value),
            Constraint::AtLeast { value } => v.as_f64().is_some_and(|x| x >= *value),
            Constraint::OneOf { values } => values.contains(v),
            Constraint::Equals { value } => v == value,
            Constraint::Prefix { value } => {
                v.as_str().is_some_and(|s| s.starts_with(value.as_str()))
            }
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Constraint::AtMost { value } => format!("at most {value}"),
            Constraint::AtLeast { value } => format!("at least {value}"),
            Constraint::OneOf { values } => format!("one of {}", Value::Array(values.clone())),
            Constraint::Equals { value } => format!("equal to {value}"),
            Constraint::Prefix { value } => format!("starting with {value:?}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::label::Readers;
    use serde_json::json;
    use std::collections::BTreeSet;

    fn args(pairs: &[(&str, Value, Label)]) -> BTreeMap<String, (Value, Label)> {
        pairs
            .iter()
            .map(|(k, v, l)| (k.to_string(), (v.clone(), l.clone())))
            .collect()
    }

    fn untrusted() -> Label {
        Label::untrusted_private().with_source("read_email@root#0")
    }

    #[test]
    fn globs() {
        assert!(glob("delete_*", "delete_user"));
        assert!(glob("*", "anything"));
        assert!(glob("http_*.*", "http_post.url"));
        assert!(!glob("delete_*", "undelete_user"));
        assert!(glob("a*b*c", "aXXbYYc") && !glob("a*b*c", "aXXbYY"));
    }

    #[test]
    fn untrusted_context_cannot_trigger_a_consequential_tool() {
        let p = Policy {
            rules: vec![Rule::RequiresTrusted {
                tools: vec!["issue_refund".into()],
                args: None,
                otherwise: Otherwise::Refuse,
                allow_untrusted_typed: false,
            }],
        };
        let a = args(&[("amount", json!(100), Label::trusted_public())]);
        let ctx = untrusted();
        let Decision::Refuse(f) = p.decide(&CallView {
            tool: "issue_refund",
            call_label: &ctx,
            args: &a,
        }) else {
            panic!()
        };
        assert!(
            f[0].why.contains("untrusted context") && f[0].why.contains("read_email@root#0"),
            "{}",
            f[0].why
        );
        let ok = Label::trusted_public();
        assert_eq!(
            p.decide(&CallView {
                tool: "issue_refund",
                call_label: &ok,
                args: &a
            }),
            Decision::Allow
        );
        assert_eq!(
            p.decide(&CallView {
                tool: "search",
                call_label: &ctx,
                args: &a
            }),
            Decision::Allow
        );
    }

    #[test]
    fn otherwise_approve_asks_instead_of_refusing() {
        let p = Policy {
            rules: vec![Rule::RequiresTrusted {
                tools: vec!["issue_refund".into()],
                args: None,
                otherwise: Otherwise::Approve,
                allow_untrusted_typed: false,
            }],
        };
        let ctx = untrusted();
        assert!(matches!(
            p.decide(&CallView {
                tool: "issue_refund",
                call_label: &ctx,
                args: &args(&[])
            }),
            Decision::NeedsApproval(_)
        ));
    }

    #[test]
    fn untrusted_arguments_are_refused_even_in_a_trusted_context() {
        let p = Policy {
            rules: vec![
                Rule::RequiresTrusted {
                    tools: vec!["issue_refund".into()],
                    args: None,
                    otherwise: Otherwise::Approve,
                    allow_untrusted_typed: false,
                },
                Rule::RequiresTrusted {
                    tools: vec!["issue_refund".into()],
                    args: Some(vec!["amount".into()]),
                    otherwise: Otherwise::Refuse,
                    allow_untrusted_typed: false,
                },
            ],
        };
        let ctx = Label::trusted_public();
        let a = args(&[
            ("amount", json!(5000), untrusted()),
            ("order_id", json!("1042"), Label::trusted_public()),
        ]);
        let Decision::Refuse(f) = p.decide(&CallView {
            tool: "issue_refund",
            call_label: &ctx,
            args: &a,
        }) else {
            panic!()
        };
        assert_eq!(f.len(), 1);
        assert!(f[0].why.contains("`amount`"));
    }

    #[test]
    fn typed_untrusted_requires_an_explicit_opt_in() {
        let typed = || Label {
            integrity: Integrity::UntrustedTyped,
            ..Label::untrusted_private().with_source("extract@root#1")
        };
        let mut raw: serde_json::Value = serde_json::from_str(
            r#"{"rules":[{"rule":"requires_trusted","tools":["add_to_cart"],"allow_untrusted_typed":true}]}"#,
        )
        .unwrap();
        let p: Policy = serde_json::from_value(raw.clone()).unwrap();
        let a = args(&[]);
        assert_eq!(
            p.decide(&CallView {
                tool: "add_to_cart",
                call_label: &typed(),
                args: &a
            }),
            Decision::Allow
        );
        // With args, raw untrusted is still refused even when typed is allowed.
        let args_rule: Policy = serde_json::from_value(json!({
            "rules": [{
                "rule": "requires_trusted",
                "tools": ["add_to_cart"],
                "args": ["sku"],
                "allow_untrusted_typed": true
            }]
        }))
        .unwrap();
        let typed_arg = args(&[("sku", json!("AB-1"), typed())]);
        assert_eq!(
            args_rule.decide(&CallView {
                tool: "add_to_cart",
                call_label: &Label::trusted_public(),
                args: &typed_arg
            }),
            Decision::Allow
        );
        let untrusted_arg = args(&[("sku", json!("AB-1"), untrusted())]);
        assert!(matches!(
            args_rule.decide(&CallView {
                tool: "add_to_cart",
                call_label: &Label::trusted_public(),
                args: &untrusted_arg
            }),
            Decision::Refuse(_)
        ));
        // Without the opt-in, untrusted_typed is refused too.
        raw["rules"][0]["allow_untrusted_typed"] = json!(false);
        let strict: Policy = serde_json::from_value(raw).unwrap();
        let Decision::Refuse(f) = strict.decide(&CallView {
            tool: "add_to_cart",
            call_label: &typed(),
            args: &a,
        }) else {
            panic!()
        };
        assert!(f[0].why.contains("untrusted_typed"));
        let strict_args: Policy = serde_json::from_value(json!({
            "rules": [{
                "rule": "requires_trusted",
                "tools": ["add_to_cart"],
                "args": ["sku"]
            }]
        }))
        .unwrap();
        assert!(matches!(
            strict_args.decide(&CallView {
                tool: "add_to_cart",
                call_label: &Label::trusted_public(),
                args: &typed_arg
            }),
            Decision::Refuse(_)
        ));
    }

    #[test]
    fn secrets_only_flow_to_their_readers() {
        let p = Policy {
            rules: vec![Rule::NoFlow {
                tags: "secret:*".into(),
                into: vec!["send_email.*".into()],
                destination_arg: Some("to".into()),
            }],
        };
        let secret = Label {
            integrity: Integrity::Trusted,
            readers: Readers::Only(BTreeSet::from(["alice@corp.com".into()])),
            tags: BTreeSet::from(["secret:payments".into()]),
            sources: BTreeSet::new(),
        };
        let ctx = Label::trusted_public();
        let to_alice = args(&[
            ("to", json!("alice@corp.com"), Label::trusted_public()),
            ("body", json!("…"), secret.clone()),
        ]);
        assert_eq!(
            p.decide(&CallView {
                tool: "send_email",
                call_label: &ctx,
                args: &to_alice
            }),
            Decision::Allow
        );
        let to_eve = args(&[
            ("to", json!("eve@evil.net"), Label::trusted_public()),
            ("body", json!("…"), secret),
        ]);
        let Decision::Refuse(f) = p.decide(&CallView {
            tool: "send_email",
            call_label: &ctx,
            args: &to_eve,
        }) else {
            panic!()
        };
        assert!(f[0].why.contains("secret:payments") && f[0].why.contains("eve@evil.net"));
    }

    #[test]
    fn policies_round_trip_through_json() {
        let p = Policy {
            rules: vec![
                Rule::RequiresTrusted {
                    tools: vec!["a".into()],
                    args: Some(vec!["x".into()]),
                    otherwise: Otherwise::Approve,
                    allow_untrusted_typed: false,
                },
                Rule::NoFlow {
                    tags: "secret:*".into(),
                    into: vec!["b.*".into()],
                    destination_arg: None,
                },
                Rule::ApproveIfUntrusted {
                    tools: vec!["c".into()],
                },
            ],
        };
        let back: Policy = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(p, back);
    }

    #[test]
    fn constraints() {
        assert!(Constraint::AtMost { value: 200.0 }.check(&json!(199.99)));
        assert!(!Constraint::AtMost { value: 200.0 }.check(&json!(5000)));
        assert!(!Constraint::AtMost { value: 200.0 }.check(&json!("5000")));
        assert!(Constraint::OneOf {
            values: vec![json!("a"), json!("b")]
        }
        .check(&json!("b")));
        assert!(Constraint::Prefix {
            value: "/tmp/".into()
        }
        .check(&json!("/tmp/x")));
    }
}
