//! `jackline-gateway evidence export`: evidence of post-quantum key exchange
//! on agent egress, for an auditor. A slice of the journal (the calls in a
//! window, with their row hashes and their runs' heads), the result of
//! verifying those runs' chains, and a summary mapped to published PQC
//! timelines. Read-only: it opens the journal with `Journal::open_read_only`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::journal::{Journal, Row};
use crate::report;

/// The export's format, so a reader can tell what it's looking at.
pub const FORMAT: &str = "jackline-pq-evidence/1";

/// Parse a time for `--from` / `--to`: `2026-11-01` (midnight UTC),
/// `2026-11-01T09:30:00Z` or with an offset (`+02:00`), or milliseconds since
/// the Unix epoch.
pub fn parse_time(s: &str) -> Result<u64> {
    let bad = || {
        anyhow::anyhow!(
            "can't read the time {s:?}: give a date (2026-11-01), a UTC or offset time \
             (2026-11-01T09:30:00Z, 2026-11-01T09:30:00+02:00) or milliseconds since 1970"
        )
    };
    let s = s.trim();
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse().map_err(|_| bad());
    }
    let num = |t: &str| -> Result<i64> {
        if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        t.parse().map_err(|_| bad())
    };
    let (date, time) = match s.find(['T', 't', ' ']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let d: Vec<&str> = date.split('-').collect();
    if d.len() != 3 || d[0].len() != 4 || d[1].len() != 2 || d[2].len() != 2 {
        return Err(bad());
    }
    let (y, m, day) = (num(d[0])?, num(d[1])?, num(d[2])?);
    if !(1..=12).contains(&m) || day < 1 || day > days_in_month(y, m) {
        return Err(bad());
    }
    let mut ms = days_from_civil(y, m, day) * 86_400_000;
    if let Some(t) = time {
        let (clock, offset_min) = if let Some(c) = t.strip_suffix(['Z', 'z']) {
            (c, 0)
        } else if let Some(i) = t.rfind(['+', '-']) {
            let (c, off) = t.split_at(i);
            let sign = if off.starts_with('-') { -1 } else { 1 };
            let hm: Vec<&str> = off[1..].split(':').collect();
            if hm.len() != 2 || hm[0].len() != 2 || hm[1].len() != 2 {
                return Err(bad());
            }
            let (oh, om) = (num(hm[0])?, num(hm[1])?);
            if oh > 23 || om > 59 {
                return Err(bad());
            }
            (c, sign * (oh * 60 + om))
        } else {
            bail!(
                "the time {s:?} has no time zone: end it with Z for UTC, or an offset like +02:00"
            );
        };
        let (hms, frac) = match clock.split_once('.') {
            Some((a, f)) => (a, Some(f)),
            None => (clock, None),
        };
        let p: Vec<&str> = hms.split(':').collect();
        if !(2..=3).contains(&p.len()) || p.iter().any(|x| x.len() != 2) {
            return Err(bad());
        }
        let (h, mi) = (num(p[0])?, num(p[1])?);
        let sec = if p.len() == 3 { num(p[2])? } else { 0 };
        if h > 23 || mi > 59 || sec > 60 {
            return Err(bad());
        }
        let frac_ms = match frac {
            None => 0,
            Some(f) => {
                if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(bad());
                }
                let digits: String = f.chars().chain("000".chars()).take(3).collect();
                num(&digits)?
            }
        };
        ms += ((h * 60 + mi - offset_min) * 60 + sec) * 1000 + frac_ms;
    }
    if ms < 0 {
        bail!("the time {s:?} is before 1970");
    }
    Ok(ms as u64)
}

/// Milliseconds since the epoch as an RFC 3339 UTC time.
pub fn format_time(ms: u64) -> String {
    let days = (ms / 86_400_000) as i64;
    let rem = ms % 86_400_000;
    let (y, m, d) = civil_from_days(days);
    let (h, mi, s, frac) = (
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1000 % 60,
        rem % 1000,
    );
    if frac == 0 {
        format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
    } else {
        format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{frac:03}Z")
    }
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if m <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        m,
        d,
    )
}

/// What to export: calls that started in `[from_ms, to_ms)`, in a scope.
pub struct Window {
    pub from_ms: u64,
    pub to_ms: u64,
    pub scope: Option<String>,
}

/// What the export can and can't show. Printed in every export.
const LIMITS: [&str; 5] = [
    "Key exchange only. It shows which key exchange protected each call's traffic from later decryption. Certificates and handshake signatures, which authenticate the provider, are still classical (RSA or ECDSA) and aren't covered.",
    "Only calls that went through the gateway. Calls an agent made without it aren't in the journal.",
    "Only the connection from the gateway to the provider. The connection from the agent to the gateway, and anything after the provider's TLS endpoint, aren't covered.",
    "A call is post-quantum when its negotiated group includes ML-KEM (FIPS 203), for example the hybrid X25519MLKEM768. Calls with an unknown key exchange count as neither.",
    "The hash chains show that no recorded call was changed or removed since it was written. Without JACKLINE_JOURNAL_KEY, run heads aren't signed, so someone who can write the journal file could rewrite a whole run consistently; with the key, that needs the key.",
];

fn share(n: u64, of: u64) -> Option<f64> {
    (of > 0).then(|| (n as f64 / of as f64 * 1000.0).round() / 10.0)
}

fn pct(v: &Value) -> String {
    match v.as_f64() {
        Some(p) => format!("{p}%"),
        None => "n/a".into(),
    }
}

/// The export, as JSON. `generated_ms` is the time it was made.
pub fn build(journal: &Journal, w: &Window, generated_ms: u64) -> Result<Value> {
    if w.from_ms >= w.to_ms {
        bail!("--from must be before --to");
    }
    let rows: Vec<Row> = journal
        .rows_between(w.from_ms, w.to_ms)?
        .into_iter()
        .filter(|r| report::in_scope(&r.scope, w.scope.as_deref()))
        .collect();
    let refs: Vec<&Row> = rows.iter().collect();

    // The summary. `report::egress` counts calls that reached a provider.
    let e = report::egress(&refs);
    let count = |v: &str| {
        rows.iter()
            .filter(|r| r.egress.as_deref() == Some(v))
            .count() as u64
    };
    let (reached, pq, unknown) = (
        e["calls"].as_u64().unwrap_or(0),
        e["post_quantum_calls"].as_u64().unwrap_or(0),
        e["unknown_calls"].as_u64().unwrap_or(0),
    );
    let refused = count("refused_not_pq");
    let would_refuse = count("would_refuse_not_pq");
    let classical = reached - pq - unknown;
    let no_tls_record = rows.iter().filter(|r| r.egress.is_none()).count() as u64;
    let mlkem1024 = rows
        .iter()
        .filter(|r| r.egress.as_deref() == Some("pq"))
        .filter(|r| {
            r.tls_group
                .as_deref()
                .is_some_and(|g| g.contains("MLKEM1024"))
        })
        .count() as u64;
    let summary = json!({
        "calls_in_window": rows.len(),
        "reached_a_provider": reached,
        "post_quantum": pq,
        "post_quantum_percent": share(pq, reached),
        "classical_only": classical,
        "would_refuse_not_pq": would_refuse,
        "refused_not_pq": refused,
        "unknown_tls": unknown,
        "without_a_tls_record": no_tls_record,
        "ml_kem_1024": mlkem1024,
        "by_host": e["by_host"],
    });

    // Verification of every run with a call in the slice, over its whole chain.
    let problems = journal.problems()?;
    let heads = journal.run_heads()?;
    let runs: BTreeSet<&str> = rows.iter().map(|r| r.run_id.as_str()).collect();
    let mut calls_per_run: BTreeMap<&str, u64> = BTreeMap::new();
    for r in &rows {
        *calls_per_run.entry(&r.run_id).or_default() += 1;
    }
    let bad_calls: BTreeSet<i64> = problems.iter().filter_map(|p| p.call_id).collect();
    let journal_wide: Vec<&str> = problems
        .iter()
        .filter(|p| p.run_id.is_none())
        .map(|p| p.message.as_str())
        .collect();
    let elsewhere = problems
        .iter()
        .filter(|p| p.run_id.as_deref().is_some_and(|r| !runs.contains(r)))
        .count();
    let mut intact = journal_wide.is_empty();
    let run_entries: Vec<Value> = runs
        .iter()
        .map(|run| {
            let found: Vec<&str> = problems
                .iter()
                .filter(|p| p.run_id.as_deref() == Some(run))
                .map(|p| p.message.as_str())
                .collect();
            intact &= found.is_empty();
            let head = heads.iter().find(|h| h.run_id == *run).map(|h| {
                json!({
                    "seq": h.seq,
                    "hash": h.hash,
                    "signed": h.signed,
                    "signature": match (h.signed, h.signature_valid) {
                        (_, Some(true)) => "valid",
                        (true, Some(false)) => "invalid",
                        (false, _) => "unsigned",
                        (true, None) => "not_checked",
                    },
                })
            });
            json!({
                "run_id": run,
                "calls_in_window": calls_per_run.get(run).copied().unwrap_or(0),
                "head": head,
                "problems": found,
            })
        })
        .collect();
    let verification = json!({
        "intact": intact,
        "journal_key": journal.has_key(),
        "runs": run_entries,
        "journal_wide_problems": journal_wide,
        "problems_in_runs_outside_the_slice": elsewhere,
        "erasures_recorded": journal.erasures()?.len(),
    });

    let calls: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "call_id": r.id,
                "run_id": r.run_id,
                "seq": r.seq,
                "started_at": format_time(r.started_ms),
                "finished_at": r.finished_ms.map(format_time),
                "started_ms": r.started_ms,
                "finished_ms": r.finished_ms,
                "scope": r.scope,
                "upstream_host": r.upstream_host,
                "tls_version": r.tls_version,
                "tls_group": r.tls_group,
                "egress": r.egress,
                "hash": r.hash,
                "chain": match &r.hash {
                    None => "not_in_chain",
                    Some(_) if bad_calls.contains(&r.id) => "problem",
                    Some(_) => "ok",
                },
            })
        })
        .collect();

    let p = pct(&summary["post_quantum_percent"]);
    let frameworks = json!([
        {
            "name": "NIST IR 8547",
            "title": "Transition to Post-Quantum Cryptography Standards",
            "timeline": "Quantum-vulnerable public-key algorithms, including the elliptic-curve and finite-field Diffie-Hellman and RSA used for key establishment, are deprecated after 2030 and disallowed after 2035.",
            "finding": format!(
                "{pq} of {reached} calls that reached a provider ({p}) used a key exchange with ML-KEM; a hybrid group such as X25519MLKEM768 stays quantum-resistant through its ML-KEM part. {classical} used classical key exchange only, the kind deprecated after 2030 and disallowed after 2035."
            ),
        },
        {
            "name": "EU PQC roadmap",
            "title": "Coordinated Implementation Roadmap for the transition to Post-Quantum Cryptography (NIS Cooperation Group)",
            "timeline": "Member states start the transition by the end of 2026, complete it for high-risk use cases by the end of 2030, and for as many systems as feasible by 2035.",
            "finding": format!(
                "If these agents serve a high-risk use case, {pq} of {reached} provider calls ({p}) already use quantum-resistant key exchange, and {classical} would have to move by the end of 2030."
            ),
        },
        {
            "name": "CNSA 2.0",
            "title": "NSA Commercial National Security Algorithm Suite 2.0 (US National Security Systems)",
            "timeline": "New National Security System acquisitions must be CNSA 2.0 compliant from 1 January 2027, and web servers and cloud services should prefer CNSA 2.0 algorithms now. CNSA 2.0 specifies ML-KEM-1024 for key establishment.",
            "finding": format!(
                "{mlkem1024} calls used ML-KEM-1024. X25519MLKEM768 uses ML-KEM-768: quantum-resistant, but not the CNSA 2.0 parameter set. This matters only for systems in CNSA 2.0's scope."
            ),
        },
    ]);

    Ok(json!({
        "format": FORMAT,
        "generated_at": format_time(generated_ms),
        "jackline_version": env!("CARGO_PKG_VERSION"),
        "window": {
            "from": format_time(w.from_ms),
            "to": format_time(w.to_ms),
            "from_ms": w.from_ms,
            "to_ms": w.to_ms,
            "scope": w.scope,
        },
        "limits": LIMITS,
        "summary": summary,
        "unknown_and_refused_note": "Unknown: the call reached the provider but the gateway couldn't tell which key exchange its connection used. Refused: nothing was sent. Without a TLS record: the call wasn't forwarded (for example refused over budget) or was journaled before the gateway recorded TLS.",
        "frameworks": frameworks,
        "frameworks_note": "Summaries of each document's timeline, to place the numbers; not a compliance determination. Check the current text of each.",
        "verification": verification,
        "calls": calls,
    }))
}

/// Escape a value for a Markdown table cell.
fn cell(v: &Value) -> String {
    let s = match v {
        Value::Null => "—".to_string(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    s.replace('|', "\\|").replace('\n', " ")
}

/// The export as Markdown.
pub fn render_markdown(v: &Value) -> String {
    let mut o = String::new();
    let w = &v["window"];
    let s = &v["summary"];
    let ver = &v["verification"];
    let _ = writeln!(o, "# Post-quantum key exchange on agent egress\n");
    let _ = writeln!(
        o,
        "Evidence from the Jackline gateway journal ({}), Jackline {}, generated {}.\n",
        v["format"].as_str().unwrap_or(""),
        v["jackline_version"].as_str().unwrap_or(""),
        v["generated_at"].as_str().unwrap_or("")
    );
    let _ = writeln!(
        o,
        "- **Window:** calls that started from {} up to (not including) {}",
        w["from"].as_str().unwrap_or(""),
        w["to"].as_str().unwrap_or("")
    );
    let _ = writeln!(
        o,
        "- **Scope:** {}",
        w["scope"]
            .as_str()
            .map(|s| format!("`{s}` and the scopes under it"))
            .unwrap_or_else(|| "all".into())
    );
    let _ = writeln!(
        o,
        "- **Journal verification:** {}\n",
        if ver["intact"].as_bool() == Some(true) {
            "intact for every run in this slice"
        } else {
            "**problems found**, see Verification"
        }
    );

    let _ = writeln!(o, "## What this covers\n");
    for l in v["limits"].as_array().into_iter().flatten() {
        let _ = writeln!(o, "- {}", l.as_str().unwrap_or(""));
    }

    let _ = writeln!(o, "\n## Summary\n");
    let _ = writeln!(o, "| Calls | Count |\n|---|---:|");
    for (label, key) in [
        ("In the window", "calls_in_window"),
        ("Reached a provider", "reached_a_provider"),
        ("Post-quantum key exchange", "post_quantum"),
        ("Classical key exchange only", "classical_only"),
        (
            "… of which would have been refused (shadow mode)",
            "would_refuse_not_pq",
        ),
        (
            "Refused because not post-quantum (nothing sent)",
            "refused_not_pq",
        ),
        ("Unknown key exchange", "unknown_tls"),
        ("Without a TLS record", "without_a_tls_record"),
    ] {
        let _ = writeln!(o, "| {label} | {} |", cell(&s[key]));
    }
    let _ = writeln!(
        o,
        "\n**Post-quantum share:** {} of calls that reached a provider.\n",
        pct(&s["post_quantum_percent"])
    );
    let _ = writeln!(
        o,
        "{}\n",
        v["unknown_and_refused_note"].as_str().unwrap_or("")
    );
    let hosts = s["by_host"].as_array().cloned().unwrap_or_default();
    if !hosts.is_empty() {
        let _ = writeln!(o, "### By host\n");
        let _ = writeln!(
            o,
            "| Host | Calls | Post-quantum | Share | Key exchange |\n|---|---:|---:|---:|---|"
        );
        for h in &hosts {
            let groups: Vec<String> = h["key_exchange"]
                .as_object()
                .map(|m| m.iter().map(|(k, n)| format!("{k} ×{n}")).collect())
                .unwrap_or_default();
            let _ = writeln!(
                o,
                "| {} | {} | {} | {} | {} |",
                cell(&h["host"]),
                cell(&h["calls"]),
                cell(&h["post_quantum_calls"]),
                pct(&h["post_quantum_percent"]),
                cell(&Value::String(groups.join(", ")))
            );
        }
        o.push('\n');
    }

    let _ = writeln!(o, "## Against published timelines\n");
    for f in v["frameworks"].as_array().into_iter().flatten() {
        let _ = writeln!(
            o,
            "**{}**: {}. {}\n\n{}\n",
            f["name"].as_str().unwrap_or(""),
            f["title"].as_str().unwrap_or(""),
            f["timeline"].as_str().unwrap_or(""),
            f["finding"].as_str().unwrap_or("")
        );
    }
    let _ = writeln!(o, "_{}_\n", v["frameworks_note"].as_str().unwrap_or(""));

    let _ = writeln!(o, "## Verification\n");
    let _ = writeln!(
        o,
        "Each run with a call in this slice was checked over its whole hash chain, and against its recorded head. Journal key (`JACKLINE_JOURNAL_KEY`): {}. Erasures recorded in the journal: {}.\n",
        if ver["journal_key"].as_bool() == Some(true) {
            "set, head signatures checked"
        } else {
            "not set, head signatures not checked"
        },
        cell(&ver["erasures_recorded"])
    );
    let _ = writeln!(
        o,
        "| Run | Calls in window | Head entry | Head hash | Signature | Problems |\n|---|---:|---:|---|---|---|"
    );
    for r in ver["runs"].as_array().into_iter().flatten() {
        let h = &r["head"];
        let probs: Vec<String> = r["problems"]
            .as_array()
            .into_iter()
            .flatten()
            .map(cell)
            .collect();
        let _ = writeln!(
            o,
            "| {} | {} | {} | {} | {} | {} |",
            cell(&r["run_id"]),
            cell(&r["calls_in_window"]),
            cell(&h["seq"]),
            cell(&h["hash"]),
            if h.is_null() {
                "no head".to_string()
            } else {
                cell(&h["signature"])
            },
            if probs.is_empty() {
                "none".to_string()
            } else {
                probs.join("; ")
            }
        );
    }
    for p in ver["journal_wide_problems"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let _ = writeln!(o, "\n- Journal-wide: {}", p.as_str().unwrap_or(""));
    }
    if let Some(n) = ver["problems_in_runs_outside_the_slice"]
        .as_u64()
        .filter(|n| *n > 0)
    {
        let _ = writeln!(
            o,
            "\n{n} problems were found in runs outside this slice; run `jackline-gateway verify` to see them."
        );
    }

    let _ = writeln!(o, "\n## Calls\n");
    let _ = writeln!(
        o,
        "`chain` is `ok` when the call's row is in its run's verified chain, `problem` when verification found something wrong with it, and `not_in_chain` when it hadn't finished.\n"
    );
    let _ = writeln!(
        o,
        "| Run | Seq | Started | Finished | Scope | Host | TLS | Group | Egress | Chain | Row hash |\n|---|---:|---|---|---|---|---|---|---|---|---|"
    );
    for c in v["calls"].as_array().into_iter().flatten() {
        let _ = writeln!(
            o,
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            cell(&c["run_id"]),
            cell(&c["seq"]),
            cell(&c["started_at"]),
            cell(&c["finished_at"]),
            cell(&c["scope"]),
            cell(&c["upstream_host"]),
            cell(&c["tls_version"]),
            cell(&c["tls_group"]),
            cell(&c["egress"]),
            cell(&c["chain"]),
            cell(&c["hash"]),
        );
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_parse_and_format() {
        assert_eq!(parse_time("1970-01-01").unwrap(), 0);
        assert_eq!(parse_time("1700000000000").unwrap(), 1_700_000_000_000);
        let t = parse_time("2026-11-01T09:30:00Z").unwrap();
        assert_eq!(format_time(t), "2026-11-01T09:30:00Z");
        assert_eq!(parse_time("2026-11-01T11:30:00+02:00").unwrap(), t);
        assert_eq!(parse_time("2026-11-01T04:30-05:00").unwrap(), t);
        assert_eq!(parse_time("2026-11-01T09:30:00.25Z").unwrap(), t + 250);
        assert_eq!(format_time(t + 250), "2026-11-01T09:30:00.250Z");
        assert_eq!(
            parse_time("2028-02-29").unwrap() + 86_400_000,
            parse_time("2028-03-01").unwrap()
        );
        for bad in [
            "",
            "2026-13-01",
            "2026-02-30",
            "2026-11-01T09:30:00",
            "2026-11-01T25:00Z",
            "yesterday",
            "1969-12-31",
            "2026-11-01T09:30:00.xZ",
        ] {
            assert!(parse_time(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn dates_round_trip() {
        for days in [-1, 0, 59, 365, 10_957, 20_000, 24_837] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
    }
}
