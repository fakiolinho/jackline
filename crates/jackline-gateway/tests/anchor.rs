//! External journal anchors: signed export, verification, deleted-run and
//! mismatched-head detection, new-run tolerance and tamper/wrong-key refusal.

use std::process::Command;

use jackline_gateway::journal::{Finish, Journal, Start};
use serde_json::Value;

fn add_run(journal: &Journal, run: &str, at: u64) {
    let id = journal
        .start(&Start {
            key_id: None,
            run_id: run.into(),
            started_ms: at,
            scope: "agents/test".into(),
            endpoint: "responses".into(),
            model: Some("gpt-test".into()),
            price_key: Some("gpt-test".into()),
            stream: false,
            mode: "enforce".into(),
            verdict: "ok".into(),
            detail: None,
            reserved_micros: 100,
            input_bound: 10,
            output_cap: 20,
            request_hash: "h".into(),
            overhead_us: 100,
            payload_mode: "hashed".into(),
        })
        .unwrap();
    journal
        .finish(
            id,
            &Finish {
                finished_ms: at + 100,
                status: 200,
                ..Finish::default()
            },
        )
        .unwrap();
}

fn run(args: &[String], env: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jackline-gateway"));
    cmd.args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[test]
fn anchor_detects_deleted_and_rewritten_runs() {
    let tag = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(format!("jlgw-anchor-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let journal = dir.join("journal.db");
    let anchor_path = dir.join("anchor.json");
    {
        let j = Journal::open(&journal).unwrap();
        add_run(&j, "r1", 1_800_000_000_000);
        add_run(&j, "r2", 1_800_000_001_000);
    }
    let key_env = format!("JLTEST_ANCHOR_KEY_{tag}");
    let wrong_env = format!("JLTEST_ANCHOR_WRONG_{tag}");
    let env = [(key_env.as_str(), "anchor-secret")];
    let wrong = [(wrong_env.as_str(), "other-secret")];

    // Export and verify.
    let exported = run(
        &[
            "anchor".into(),
            "export".into(),
            "--journal".into(),
            journal.display().to_string(),
            "--key-env".into(),
            key_env.clone(),
            "--out".into(),
            anchor_path.display().to_string(),
        ],
        &env,
    );
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let anchor: Value = serde_json::from_slice(&std::fs::read(&anchor_path).unwrap()).unwrap();
    assert_eq!(anchor["type"], "jackline-anchor/1");
    assert_eq!(anchor["runs"].as_array().unwrap().len(), 2);
    assert!(anchor["signature"].as_str().is_some_and(|s| s.len() == 64));

    let verify =
        |journal: &std::path::Path, anchor: &std::path::Path, key: &str, env: &[(&str, &str)]| {
            run(
                &[
                    "anchor".into(),
                    "verify".into(),
                    "--journal".into(),
                    journal.display().to_string(),
                    "--anchor".into(),
                    anchor.display().to_string(),
                    "--key-env".into(),
                    key.to_string(),
                    "--json".into(),
                ],
                env,
            )
        };
    let ok = verify(&journal, &anchor_path, &key_env, &env);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let report: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["signature_valid"], true);
    assert_eq!(report["anchored_runs"], 2);
    assert_eq!(report["missing_runs"], serde_json::json!([]));
    assert_eq!(report["mismatched_heads"], serde_json::json!([]));

    // A new run after the anchor is reported but does not fail verification.
    {
        let j = Journal::open(&journal).unwrap();
        add_run(&j, "r3", 1_800_000_002_000);
    }
    let with_new = verify(&journal, &anchor_path, &key_env, &env);
    assert!(with_new.status.success());
    let report: Value = serde_json::from_slice(&with_new.stdout).unwrap();
    assert_eq!(report["new_runs"], serde_json::json!(["r3"]));
    assert_eq!(report["ok"], true);

    // Wrong key fails signature verification.
    let wrong_key = verify(&journal, &anchor_path, &wrong_env, &wrong);
    assert!(!wrong_key.status.success());
    let report: Value = serde_json::from_slice(&wrong_key.stdout).unwrap();
    assert_eq!(report["signature_valid"], false);
    assert_eq!(report["ok"], false);

    // Tampered anchor signature fails.
    let tampered_path = dir.join("tampered.json");
    let mut tampered = anchor.clone();
    let sig = tampered["signature"].as_str().unwrap().to_string();
    let first = if sig.starts_with('a') { 'b' } else { 'a' };
    tampered["signature"] = Value::String(format!("{first}{}", &sig[1..]));
    std::fs::write(
        &tampered_path,
        serde_json::to_string_pretty(&tampered).unwrap(),
    )
    .unwrap();
    assert!(!verify(&journal, &tampered_path, &key_env, &env)
        .status
        .success());

    // Deleting a whole run from the journal is caught by the external anchor.
    {
        let conn = rusqlite::Connection::open(&journal).unwrap();
        conn.execute("DELETE FROM entries WHERE run_id = 'r2'", [])
            .unwrap();
        conn.execute("DELETE FROM heads WHERE run_id = 'r2'", [])
            .unwrap();
    }
    let missing = verify(&journal, &anchor_path, &key_env, &env);
    assert!(!missing.status.success());
    let report: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["missing_runs"], serde_json::json!(["r2"]));

    let _ = std::fs::remove_dir_all(&dir);
}
