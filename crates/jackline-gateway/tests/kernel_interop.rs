//! The gateway writes the kernel's run journal format: the kernel's own
//! SQLite store (which backs the `jackline` CLI and the Python/TypeScript
//! journal readers) can list, read and verify gateway runs, and detect
//! tampering with them.

use std::sync::Arc;

use jackline_core::entry::Entry;
use jackline_core::{JournalStore, Kernel};
use jackline_gateway::journal::{Finish, Journal, Start};
use jackline_journal::SqliteStore;

fn start(run: &str) -> Start {
    Start {
        run_id: run.into(),
        started_ms: 1000,
        scope: "platform/org:1/store:1".into(),
        endpoint: "responses".into(),
        model: Some("gpt-test".into()),
        price_key: Some("gpt-test".into()),
        stream: false,
        mode: "enforce".into(),
        key_id: Some("key-id".into()),
        verdict: "ok".into(),
        detail: Some(r#"{"policy":"shop"}"#.into()),
        reserved_micros: 500,
        input_bound: 100,
        output_cap: 50,
        request_hash: "abc123".into(),
        overhead_us: 200,
        payload_mode: "hashed".into(),
    }
}

#[test]
fn the_kernel_store_reads_and_verifies_gateway_runs() {
    let dir = std::env::temp_dir().join(format!("jlgw-interop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("gateway.db");
    let key = Some(jackline_core::seal::derive_key("gateway-interop-key"));
    let j = Journal::open_with_key(&path, key).unwrap();
    let id = j.start(&start("conv-1")).unwrap();
    assert_eq!(id, 1);
    j.finish(
        id,
        &Finish {
            finished_ms: 2000,
            status: 200,
            cost_micros: Some(60),
            input_tokens: Some(10),
            output_tokens: Some(5),
            response_id: Some("resp_1".into()),
            tool_verdict: Some("ok".into()),
            ..Finish::default()
        },
    )
    .unwrap();
    let second = j.start(&start("conv-1")).unwrap();
    j.finish(
        second,
        &Finish {
            finished_ms: 3000,
            status: 402,
            cost_micros: Some(0),
            note: Some("refused before reaching the provider".into()),
            ..Finish::default()
        },
    )
    .unwrap();

    let store = SqliteStore::open_with_key(&path, key).unwrap();
    assert_eq!(store.list_runs().unwrap(), vec!["conv-1".to_string()]);
    let entries = store.read("conv-1").unwrap();
    assert_eq!(entries.len(), 5, "run_started + two intent/result pairs");
    assert!(matches!(entries[0].entry, Entry::RunStarted { .. }));
    match &entries[1].entry {
        Entry::Intent {
            effect_id,
            effect_kind,
            target,
            args,
            ..
        } => {
            assert_eq!(*effect_id, 1);
            assert_eq!(effect_kind, "gateway_call");
            assert_eq!(target, "responses:gpt-test");
            assert_eq!(args["scope"], "platform/org:1/store:1");
            assert_eq!(args["endpoint"], "responses");
            assert_eq!(args["model"], "gpt-test");
            assert_eq!(args["reserved_micros"], 500);
            assert_eq!(args["request_hash"], "abc123");
        }
        other => panic!("expected gateway intent, got {other:?}"),
    }
    match &entries[2].entry {
        Entry::Result {
            effect_id, outcome, ..
        } => {
            assert_eq!(*effect_id, 1);
            let value = match outcome {
                jackline_core::Outcome::Ok { value } => value,
                other => panic!("unexpected outcome {other:?}"),
            };
            assert_eq!(value["status"], 200);
            assert_eq!(value["cost_micros"], 60);
            assert_eq!(value["response_id"], "resp_1");
            assert_eq!(value["tool_verdict"], "ok");
        }
        other => panic!("expected gateway result, got {other:?}"),
    }
    assert_eq!(entries[3].seq, 3);
    assert_eq!(entries[4].seq, 4);
    jackline_core::entry::verify_chain(&entries).unwrap();

    // The kernel store's head check catches a gateway entry edited afterwards.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE entries
             SET body = json_set(body, '$.outcome.value.cost_micros', 1)
             WHERE run_id = 'conv-1' AND kind = 'result' AND seq = 2",
            [],
        )
        .unwrap();
    }
    let kernel = Kernel::new(Arc::new(SqliteStore::open_with_key(&path, key).unwrap()));
    let err = kernel.entries("conv-1").unwrap_err();
    assert!(
        format!("{err}").contains("damaged or was edited"),
        "kernel must flag the edited gateway entry: {err}"
    );
}
