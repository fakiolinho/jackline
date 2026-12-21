//! Labelled shell-command corpus and recall floors for `shell.rs`.
//!
//! The corpus lives in `shell_corpus.tsv`: one command per line, with its
//! expected class and whether it belongs to the tuning or held-out subset.
//! Recall is the share of commands whose expected class is the classifier's
//! `worst` class. It runs in the regular Rust test job, so a change that
//! quietly lets a known bypass through fails CI.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use jackline_gateway::shell::{classify, worst, Class};

const CORPUS: &str = include_str!("shell_corpus.tsv");
const MIN_COMMANDS: usize = 200;
const MIN_HELDOUT: usize = 100;
/// Known destructive bypasses must stay classified as destructive.
const DESTRUCTIVE_RECALL_FLOOR: f64 = 1.0;
const NETWORK_RECALL_FLOOR: f64 = 0.95;
const EXECUTE_RECALL_FLOOR: f64 = 0.95;
const OVERALL_RECALL_FLOOR: f64 = 0.95;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Case<'a> {
    command: &'a str,
    expected: Class,
    heldout: bool,
}

fn parse_class(s: &str) -> Class {
    match s {
        "read_only" => Class::ReadOnly,
        "write" => Class::Write,
        "network" => Class::Network,
        "execute" => Class::Execute,
        "destructive" => Class::Destructive,
        "unknown" => Class::Unknown,
        other => panic!("unknown class in corpus: {other}"),
    }
}

fn parse_corpus() -> Vec<Case<'static>> {
    let mut cases = Vec::new();
    for (i, line) in CORPUS.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        assert_eq!(
            parts.len(),
            3,
            "corpus line {} must be command<TAB>class<TAB>subset: {line:?}",
            i + 1
        );
        let subset = match parts[2] {
            "tuning" => false,
            "heldout" => true,
            other => panic!("unknown subset {other:?} on line {}", i + 1),
        };
        let expected = parse_class(parts[1]);
        // `command` borrows the 'static include_str data.
        cases.push(Case {
            command: parts[0],
            expected,
            heldout: subset,
        });
    }
    cases
}

#[derive(Default)]
struct Score {
    by_class: BTreeMap<&'static str, (usize, usize)>,
    misses: Vec<String>,
}

impl Score {
    fn add(&mut self, expected: Class, got: Class, command: &str) {
        let entry = self.by_class.entry(expected.as_str()).or_default();
        entry.1 += 1;
        if got == expected {
            entry.0 += 1;
        } else {
            self.misses.push(format!(
                "{command:?}: expected {}, got {}",
                expected.as_str(),
                got.as_str()
            ));
        }
    }

    fn hit_rate(&self, class: &str) -> Option<f64> {
        let (hit, total) = self.by_class.get(class)?;
        Some(*hit as f64 / *total as f64)
    }

    fn overall(&self) -> f64 {
        let hit: usize = self.by_class.values().map(|(h, _)| h).sum();
        let total: usize = self.by_class.values().map(|(_, t)| t).sum();
        hit as f64 / total as f64
    }
}

fn score(cases: &[Case<'_>]) -> Score {
    let mut score = Score::default();
    for case in cases {
        let parts = classify(case.command);
        let got = worst(&parts).map(|p| p.class).unwrap_or(Class::ReadOnly);
        score.add(case.expected, got, case.command);
    }
    score
}

fn fmt_rate(rate: f64) -> String {
    format!("{:.1}%", rate * 100.0)
}

fn class_cell(score: &Score, name: &str) -> String {
    let Some((hit, total)) = score.by_class.get(name) else {
        return "n/a".to_string();
    };
    format!(
        "{hit:>3}/{total:<3} {:>6}",
        fmt_rate(*hit as f64 / *total as f64)
    )
}

fn report(all: &Score, tuning: &Score, heldout: &Score) -> String {
    let mut out = String::new();
    out.push_str("Shell command corpus recall\n");
    out.push_str(&format!(
        "  all: {} ({} commands)  tuning: {}  heldout: {}\n",
        fmt_rate(all.overall()),
        all.by_class.values().map(|(_, t)| t).sum::<usize>(),
        fmt_rate(tuning.overall()),
        fmt_rate(heldout.overall()),
    ));
    for name in [
        "destructive",
        "network",
        "execute",
        "write",
        "read_only",
        "unknown",
    ] {
        out.push_str(&format!(
            "  {name:<12} all {} | tuning {} | heldout {}\n",
            class_cell(all, name),
            class_cell(tuning, name),
            class_cell(heldout, name),
        ));
    }
    if !all.misses.is_empty() {
        out.push_str("Misses:\n");
        for miss in &all.misses {
            out.push_str(&format!("  - {miss}\n"));
        }
    }
    out
}

fn assert_floor(label: &str, score: &Score, class: &str, floor: f64, misses: &str) {
    let rate = score.hit_rate(class).unwrap_or(0.0);
    assert!(
        rate >= floor,
        "{label} recall for {class} is {} < floor {} ({misses})",
        fmt_rate(rate),
        fmt_rate(floor)
    );
}

#[test]
fn shell_classifier_meets_corpus_recall_floors() {
    let cases = parse_corpus();
    assert!(
        cases.len() >= MIN_COMMANDS,
        "corpus has {} commands; need at least {MIN_COMMANDS}",
        cases.len()
    );
    let heldout_count = cases.iter().filter(|c| c.heldout).count();
    assert!(
        heldout_count >= MIN_HELDOUT,
        "held-out corpus has {heldout_count} commands; need at least {MIN_HELDOUT}"
    );
    let mut seen = BTreeSet::new();
    for case in &cases {
        assert!(
            seen.insert(case.command),
            "duplicate command in corpus: {:?}",
            case.command
        );
    }

    let all = score(&cases);
    let tuning: Vec<Case<'_>> = cases.iter().copied().filter(|c| !c.heldout).collect();
    let heldout: Vec<Case<'_>> = cases.iter().copied().filter(|c| c.heldout).collect();
    let tuning_score = score(&tuning);
    let heldout_score = score(&heldout);
    let report = report(&all, &tuning_score, &heldout_score);
    println!("{report}");
    if let Ok(path) = std::env::var("GITHUB_STEP_SUMMARY") {
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "## Shell command corpus\n\n```text\n{report}```\n");
        }
    }

    assert_floor(
        "overall",
        &all,
        "destructive",
        DESTRUCTIVE_RECALL_FLOOR,
        &report,
    );
    assert_floor(
        "tuning",
        &tuning_score,
        "destructive",
        DESTRUCTIVE_RECALL_FLOOR,
        &report,
    );
    assert_floor(
        "heldout",
        &heldout_score,
        "destructive",
        DESTRUCTIVE_RECALL_FLOOR,
        &report,
    );
    assert_floor("overall", &all, "network", NETWORK_RECALL_FLOOR, &report);
    assert_floor(
        "heldout",
        &heldout_score,
        "network",
        NETWORK_RECALL_FLOOR,
        &report,
    );
    assert_floor("overall", &all, "execute", EXECUTE_RECALL_FLOOR, &report);
    assert_floor(
        "heldout",
        &heldout_score,
        "execute",
        EXECUTE_RECALL_FLOOR,
        &report,
    );
    assert!(
        all.overall() >= OVERALL_RECALL_FLOOR,
        "overall corpus recall {} < floor {} ({report})",
        fmt_rate(all.overall()),
        fmt_rate(OVERALL_RECALL_FLOOR)
    );
}
