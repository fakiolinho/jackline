//! Redaction before persistence (W5): personal data is replaced in a payload
//! before it is written to the journal, never after.
//!
//! Built-in redactors find email addresses, phone numbers, IBANs (checked
//! with the mod-97 rule) and card numbers (checked with the Luhn rule).
//! The config can add regular expressions.

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedactionConfig {
    /// Which built-in redactors to run: `email`, `phone`, `iban`, `card`.
    #[serde(default = "all_builtin")]
    pub builtin: Vec<String>,
    #[serde(default)]
    pub patterns: Vec<PatternConfig>,
}

impl Default for RedactionConfig {
    fn default() -> Self {
        RedactionConfig {
            builtin: all_builtin(),
            patterns: Vec::new(),
        }
    }
}

fn all_builtin() -> Vec<String> {
    ["email", "phone", "iban", "card"]
        .map(String::from)
        .to_vec()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatternConfig {
    pub name: String,
    pub regex: String,
}

#[derive(Debug, Clone, Copy)]
enum Check {
    None,
    Luhn,
    Iban,
}

#[derive(Debug, Clone)]
struct Rule {
    name: String,
    regex: Regex,
    check: Check,
}

/// The redactors, compiled once.
#[derive(Debug, Clone)]
pub struct Redactor {
    rules: Vec<Rule>,
}

impl Redactor {
    pub fn new(config: &RedactionConfig) -> Result<Self> {
        let mut rules = Vec::new();
        for name in &config.builtin {
            let (regex, check) = match name.as_str() {
                "email" => (
                    r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}",
                    Check::None,
                ),
                // International (+30 210 1234567) or grouped national (210-123-4567)
                // numbers; plain digit runs are left alone, since JSON is full of them.
                "phone" => (
                    r"\+\d{1,3}[\s.-]?\(?\d{1,4}\)?(?:[\s.-]?\d{2,4}){2,4}|\(?\b\d{3}\)?[\s.-]\d{3}[\s.-]\d{4}\b",
                    Check::None,
                ),
                "iban" => (r"\b[A-Z]{2}\d{2}(?:\s?[A-Z0-9]){11,30}\b", Check::Iban),
                "card" => (r"\b\d(?:[ -]?\d){12,18}\b", Check::Luhn),
                other => {
                    bail!("unknown built-in redactor {other:?}: use email, phone, iban or card")
                }
            };
            rules.push(Rule {
                name: name.clone(),
                regex: Regex::new(regex).expect("built-in regex"),
                check,
            });
        }
        for p in &config.patterns {
            rules.push(Rule {
                name: p.name.clone(),
                regex: Regex::new(&p.regex)
                    .with_context(|| format!("redaction pattern {:?}", p.name))?,
                check: Check::None,
            });
        }
        Ok(Redactor { rules })
    }

    /// Replace every match with `[redacted:<name>]`. Returns the text and
    /// how many matches were replaced.
    ///
    /// Passes repeat until one finds nothing: a replacement can expose a
    /// match next to it that a word boundary hid (`…4567555-123-4567`).
    pub fn redact(&self, text: &str) -> (String, u64) {
        let mut out = text.to_string();
        let mut count = 0;
        for _ in 0..8 {
            let (next, n) = self.pass(&out);
            out = next;
            count += n;
            if n == 0 {
                break;
            }
        }
        (out, count)
    }

    fn pass(&self, text: &str) -> (String, u64) {
        let mut out = text.to_string();
        let mut count = 0;
        for rule in &self.rules {
            let mut changed = String::with_capacity(out.len());
            let mut last = 0;
            for m in rule.regex.find_iter(&out) {
                let ok = match rule.check {
                    Check::None => true,
                    Check::Luhn => luhn(m.as_str()),
                    Check::Iban => iban(m.as_str()),
                };
                if !ok {
                    continue;
                }
                changed.push_str(&out[last..m.start()]);
                changed.push_str(&format!("[redacted:{}]", rule.name));
                last = m.end();
                count += 1;
            }
            changed.push_str(&out[last..]);
            out = changed;
        }
        (out, count)
    }
}

fn luhn(s: &str) -> bool {
    let digits: Vec<u32> = s.chars().filter_map(|c| c.to_digit(10)).collect();
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| {
            if i % 2 == 1 {
                let x = d * 2;
                if x > 9 {
                    x - 9
                } else {
                    x
                }
            } else {
                d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

fn iban(s: &str) -> bool {
    let compact: Vec<char> = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !(15..=34).contains(&compact.len()) {
        return false;
    }
    let rearranged = compact[4..].iter().chain(compact[..4].iter());
    let mut rem: u64 = 0;
    for &c in rearranged {
        let v = match c {
            '0'..='9' => c as u64 - '0' as u64,
            'A'..='Z' => c as u64 - 'A' as u64 + 10,
            _ => return false,
        };
        rem = if v >= 10 {
            (rem * 100 + v) % 97
        } else {
            (rem * 10 + v) % 97
        };
    }
    rem == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r() -> Redactor {
        Redactor::new(&RedactionConfig::default()).unwrap()
    }

    #[test]
    fn personal_data_is_redacted() {
        let (out, n) = r().redact(
            "Mail maria@example.com or call +30 210 123 4567. IBAN GR16 0110 1250 0000 0001 2300 695, card 4111 1111 1111 1111.",
        );
        assert_eq!(n, 4, "{out}");
        assert!(out.contains("[redacted:email]") && out.contains("[redacted:phone]"));
        assert!(out.contains("[redacted:iban]") && out.contains("[redacted:card]"));
        assert!(!out.contains("maria") && !out.contains("4111"));
    }

    #[test]
    fn a_number_glued_to_another_is_still_redacted() {
        // Found by fuzzing: after the first number is replaced, the one glued
        // to it gains a word boundary and matches; one pass used to leave it.
        let input = "or +15 210000 000 0001 2300555-123-4567";
        let (out, _) = r().redact(input);
        assert!(!out.contains("555"), "{out}");
        assert_eq!(
            r().redact(&out),
            (out.clone(), 0),
            "redacting again changes nothing"
        );
    }

    #[test]
    fn iban_check_does_not_slice_inside_unicode() {
        // Found by fuzzing: non-ASCII characters in a candidate IBAN must not
        // panic when checking the four-character country/check prefix.
        let input = "Mail masia@example/com +60 210 123 4567;\u{06f6}BAN GR1\u{06f6}BAN GR16 0110 6 0110 1250 7";
        let (out, _) = r().redact(input);
        assert!(out.contains("[redacted:phone]"), "{out}");
    }

    #[test]
    fn ordinary_numbers_are_left_alone() {
        let text =
            r#"{"input_tokens": 1234567890123, "order": "4111111111111112", "sku": "AB-123"}"#;
        let (out, n) = r().redact(text);
        assert_eq!((out.as_str(), n), (text, 0));
    }

    #[test]
    fn custom_patterns_and_unknown_builtins() {
        let config = RedactionConfig {
            builtin: vec![],
            patterns: vec![PatternConfig {
                name: "customer".into(),
                regex: r"CUST-\d{6}".into(),
            }],
        };
        let (out, n) = Redactor::new(&config)
            .unwrap()
            .redact("for CUST-123456 only");
        assert_eq!((out.as_str(), n), ("for [redacted:customer] only", 1));
        let bad = RedactionConfig {
            builtin: vec!["ssn".into()],
            patterns: vec![],
        };
        assert!(Redactor::new(&bad).is_err());
    }
}
