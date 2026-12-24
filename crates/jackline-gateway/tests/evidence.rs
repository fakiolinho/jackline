//! `evidence export` over a journal with mixed rows: post-quantum, classical,
//! would-refuse, refused, unknown, not forwarded, outside the window or scope,
//! and one row edited after it was written.

use std::path::{Path, PathBuf};
use std::process::Command;

use jackline_gateway::evidence::{self, Window};
use jackline_gateway::journal::{Finish, Journal, Start};
use serde_json::Value;

const DAY: u64 = 86_400_000;
/// 2026-11-01T00:00:00Z
const NOV_1: u64 = 1_793_491_200_000;
const KEY: &str = "evidence-test-key";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jlgw-evidence-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn call(
    j: &Journal,
    run: &str,
    scope: &str,
    at: u64,
    verdict: &str,
    tls: Option<(&str, Option<&str>, Option<&str>, &str)>,
) -> i64 {
    let id = j
        .start(&Start {
            key_id: None,
            run_id: run.into(),
            started_ms: at,
            scope: scope.into(),
            endpoint: "responses".into(),
            model: Some("gpt-5.5".into()),
            price_key: Some("gpt-5.5".into()),
            stream: false,
            mode: "enforce".into(),
            verdict: verdict.into(),
            detail: None,
            reserved_micros: 100,
            input_bound: 10,
            output_cap: 20,
            request_hash: "h".into(),
            overhead_us: 100,
            payload_mode: "hashed".into(),
        })
        .unwrap();
    let mut f = Finish {
        finished_ms: at + 1500,
        status: 200,
        ..Finish::default()
    };
    if let Some((host, version, group, egress)) = tls {
        f.upstream_host = Some(host.into());
        f.tls_version = version.map(str::to_string);
        f.tls_group = group.map(str::to_string);
        f.egress = Some(egress.into());
    }
    j.finish(id, &f).unwrap();
    id
}

const PQ: Option<(&str, Option<&str>, Option<&str>, &str)> = Some((
    "api.openai.com",
    Some("TLSv1.3"),
    Some("X25519MLKEM768"),
    "pq",
));

/// A journal with a mix of rows; returns it and the id of the row to tamper.
fn mixed(path: &Path) -> i64 {
    let j = Journal::open_with_key(path, Some(jackline_core::seal::derive_key(KEY))).unwrap();
    let s = "shop/org:1";
    // Before the window: not exported.
    call(&j, "early", s, NOV_1 - 1000, "ok", PQ);
    // r1: three post-quantum calls to OpenAI, one to Anthropic.
    for i in 0..3 {
        call(&j, "r1", s, NOV_1 + i * 1000, "ok", PQ);
    }
    call(
        &j,
        "r1",
        s,
        NOV_1 + 5000,
        "ok",
        Some((
            "api.anthropic.com",
            Some("TLSv1.3"),
            Some("X25519MLKEM768"),
            "pq",
        )),
    );
    // r2: an internal host with classical key exchange, in shadow and observe.
    let internal = "llm.internal.example";
    let classical = call(
        &j,
        "r2",
        s,
        NOV_1 + DAY,
        "ok",
        Some((internal, Some("TLSv1.3"), Some("X25519"), "not_pq")),
    );
    call(
        &j,
        "r2",
        s,
        NOV_1 + DAY + 1,
        "ok",
        Some((
            internal,
            Some("TLSv1.3"),
            Some("X25519"),
            "would_refuse_not_pq",
        )),
    );
    call(
        &j,
        "r2",
        s,
        NOV_1 + DAY + 2,
        "ok",
        Some((internal, None, None, "unknown")),
    );
    // r3: refused at connect, and a call refused over budget (no TLS record).
    call(
        &j,
        "r3",
        &format!("{s}/store:2"),
        NOV_1 + 2 * DAY,
        "ok",
        Some((internal, Some("TLSv1.3"), Some("X25519"), "refused_not_pq")),
    );
    call(
        &j,
        "r3",
        &format!("{s}/store:2"),
        NOV_1 + 2 * DAY + 1,
        "refused_budget",
        None,
    );
    // Another scope, and after the window.
    call(&j, "other", "lab/org:9", NOV_1 + DAY, "ok", PQ);
    call(&j, "late", s, NOV_1 + 30 * DAY, "ok", PQ);
    classical
}

/// Someone rewrites a classical call to look post-quantum.
fn tamper(path: &Path, id: i64) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute(
        "UPDATE entries
         SET body = json_set(body,
             '$.outcome.value.tls_group', 'X25519MLKEM768',
             '$.outcome.value.egress', 'pq')
         WHERE kind = 'result'
           AND CAST(json_extract(body, '$.effect_id') AS INTEGER) = ?1",
        [id],
    )
    .unwrap();
}

fn window(scope: Option<&str>) -> Window {
    Window {
        from_ms: NOV_1,
        to_ms: NOV_1 + 7 * DAY,
        scope: scope.map(str::to_string),
    }
}

#[test]
fn the_export_summarises_and_verifies_a_mixed_window() {
    let dir = temp_dir("mixed");
    let path = dir.join("j.db");
    mixed(&path);
    let j = Journal::open_with_key(&path, Some(jackline_core::seal::derive_key(KEY))).unwrap();
    let e = evidence::build(&j, &window(Some("shop/org:1")), NOV_1 + 8 * DAY).unwrap();

    assert_eq!(e["format"], evidence::FORMAT);
    assert_eq!(e["window"]["from"], "2026-11-01T00:00:00Z");
    assert_eq!(e["window"]["to"], "2026-11-08T00:00:00Z");
    let s = &e["summary"];
    assert_eq!(s["calls_in_window"], 9);
    // Refused at connect and not forwarded don't count as reaching a provider.
    assert_eq!(s["reached_a_provider"], 7);
    assert_eq!(s["post_quantum"], 4);
    assert_eq!(s["post_quantum_percent"], 57.1);
    assert_eq!(s["classical_only"], 2);
    assert_eq!(s["would_refuse_not_pq"], 1);
    assert_eq!(s["refused_not_pq"], 1);
    assert_eq!(s["unknown_tls"], 1);
    assert_eq!(s["without_a_tls_record"], 1);
    assert_eq!(s["ml_kem_1024"], 0);
    let hosts = s["by_host"].as_array().unwrap();
    let openai = hosts
        .iter()
        .find(|h| h["host"] == "api.openai.com")
        .unwrap();
    assert_eq!(openai["post_quantum_percent"], 100.0);
    let internal = hosts
        .iter()
        .find(|h| h["host"] == "llm.internal.example")
        .unwrap();
    assert_eq!(internal["calls"], 3);
    assert_eq!(internal["post_quantum_calls"], 0);

    let frameworks: Vec<&str> = e["frameworks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(frameworks, ["NIST IR 8547", "EU PQC roadmap", "CNSA 2.0"]);
    assert!(e["frameworks"][0]["finding"]
        .as_str()
        .unwrap()
        .contains("4 of 7"));
    assert!(e["limits"][0]
        .as_str()
        .unwrap()
        .starts_with("Key exchange only"));

    // The slice: every call with its row hash, all in verified chains.
    let calls = e["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 9);
    assert!(calls.iter().all(|c| c["chain"] == "ok"));
    assert!(calls
        .iter()
        .all(|c| c["hash"].as_str().is_some_and(|h| h.len() == 64)));
    assert!(calls
        .iter()
        .all(|c| c["run_id"] != "other" && c["run_id"] != "early" && c["run_id"] != "late"));
    assert_eq!(calls[0]["started_at"], "2026-11-01T00:00:00Z");
    assert_eq!(calls[0]["finished_at"], "2026-11-01T00:00:01.500Z");

    let v = &e["verification"];
    assert_eq!(v["intact"], true);
    assert_eq!(v["journal_key"], true);
    let runs = v["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3);
    assert!(runs.iter().all(|r| r["head"]["signature"] == "valid"));
    // r1's head is its last call, whose hash is in the slice.
    let r1 = runs.iter().find(|r| r["run_id"] == "r1").unwrap();
    assert_eq!(r1["head"]["seq"], 8);
    assert_eq!(r1["head"]["hash"], calls[3]["hash"]);

    let md = evidence::render_markdown(&e);
    for want in [
        "# Post-quantum key exchange on agent egress",
        "**Post-quantum share:** 57.1%",
        "| api.openai.com | 3 | 3 | 100% | X25519MLKEM768 ×3 |",
        "NIST IR 8547",
        "deprecated after 2030 and disallowed after 2035",
        "high-risk use cases by the end of 2030",
        "1 January 2027",
        "Key exchange only",
        "intact for every run in this slice",
    ] {
        assert!(md.contains(want), "missing {want:?} in:\n{md}");
    }
}

#[test]
fn a_tampered_row_shows_up_in_the_verification_section() {
    let dir = temp_dir("tampered");
    let path = dir.join("j.db");
    let id = mixed(&path);
    tamper(&path, id);
    let j = Journal::open_with_key(&path, Some(jackline_core::seal::derive_key(KEY))).unwrap();
    let e = evidence::build(&j, &window(None), NOV_1 + 8 * DAY).unwrap();

    // The forged row counts as post-quantum in the numbers, which is why the
    // verification section must flag it.
    assert_eq!(e["summary"]["post_quantum"], 6);
    let v = &e["verification"];
    assert_eq!(v["intact"], false);
    let r2 = v["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"] == "r2")
        .unwrap();
    let problems = r2["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0]
        .as_str()
        .unwrap()
        .contains(&format!("call {id} was changed")));
    let calls = e["calls"].as_array().unwrap();
    let forged = calls.iter().find(|c| c["call_id"] == id).unwrap();
    assert_eq!(forged["chain"], "problem");
    assert_eq!(
        calls.iter().filter(|c| c["chain"] == "problem").count(),
        1,
        "only the edited row is flagged"
    );
    let md = evidence::render_markdown(&e);
    assert!(md.contains("**problems found**, see Verification"), "{md}");
    assert!(md.contains(&format!("call {id} was changed after it was written")));
}

fn cli(path: &Path, args: &[&str], key: Option<&str>) -> (i32, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jackline-gateway"));
    cmd.args(["evidence", "export", "--journal"])
        .arg(path)
        .args(args)
        .env_remove("JACKLINE_JOURNAL_KEY");
    if let Some(k) = key {
        cmd.env("JACKLINE_JOURNAL_KEY", k);
    }
    let out = cmd.output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn the_command_reads_the_journal_without_changing_it() {
    let dir = temp_dir("cli");
    let path = dir.join("j.db");
    mixed(&path);
    let before = std::fs::read(&path).unwrap();
    let range = ["--from", "2026-11-01", "--to", "2026-11-08T00:00:00Z"];

    let (code, md, err) = cli(&path, &range, Some(KEY));
    assert_eq!(code, 0, "{err}");
    assert!(md.contains("**Post-quantum share:**"));
    assert!(md.contains("set, head signatures checked"));

    let mut args = range.to_vec();
    args.extend(["--scope", "shop/org:1/store:2", "--json"]);
    let (code, json, err) = cli(&path, &args, Some(KEY));
    assert_eq!(code, 0, "{err}");
    let e: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(e["summary"]["calls_in_window"], 2);
    assert_eq!(e["summary"]["refused_not_pq"], 1);

    // Without the key the heads are still listed, as signed but not checked.
    let (code, json, _) = cli(&path, &[&range[..], &["--json"]].concat(), None);
    assert_eq!(code, 0);
    let e: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(e["verification"]["journal_key"], false);
    assert_eq!(
        e["verification"]["runs"][0]["head"]["signature"],
        "not_checked"
    );
    assert_eq!(e["verification"]["runs"][0]["head"]["signed"], true);

    assert_eq!(std::fs::read(&path).unwrap(), before, "the journal changed");

    // A wrong key, or an edit, fails the export (exit 1) but still prints it.
    let (code, md, err) = cli(&path, &range, Some("another key"));
    assert_eq!(code, 1);
    assert!(md.contains("head signature doesn't match"));
    assert!(err.contains("failed verification"));

    let (code, _, err) = cli(
        &path,
        &["--from", "2026-11-08", "--to", "2026-11-01"],
        Some(KEY),
    );
    assert_ne!(code, 0);
    assert!(err.contains("--from must be before --to"), "{err}");
    let (code, _, err) = cli(&path, &["--from", "last week", "--to", "2026-11-01"], None);
    assert_ne!(code, 0);
    assert!(err.contains("can't read the time"), "{err}");
}
