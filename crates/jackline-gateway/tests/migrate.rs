//! `jackline-gateway migrate` moves old `jackline-gateway-2` journals to the
//! shared kernel run journal format without changing the source.

use std::path::Path;

use jackline_core::JournalStore;
use jackline_gateway::journal::{migrate_legacy_with_key, Erase, Journal};
use jackline_journal::SqliteStore;
use rusqlite::Connection;

const OLD_FORMAT: &str = "jackline-gateway-2";

fn legacy_row_hash(conn: &Connection, id: i64) -> String {
    let mut stmt = conn.prepare("SELECT * FROM calls WHERE id = ?1").unwrap();
    let names: Vec<String> = stmt.column_names().map(str::to_string).collect();
    let mut hasher = blake3::Hasher::new();
    hasher.update(OLD_FORMAT.as_bytes());
    stmt.query_row([id], |r| {
        for (i, name) in names.iter().enumerate() {
            if name == "hash" {
                continue;
            }
            let v: rusqlite::types::Value = r.get(i)?;
            let later = [
                "upstream_host",
                "tls_version",
                "tls_group",
                "egress",
                "key_id",
                "response_id",
                "response_meta",
            ];
            if matches!(v, rusqlite::types::Value::Null) && later.contains(&name.as_str()) {
                continue;
            }
            let text = match v {
                rusqlite::types::Value::Null => "\u{0}null".to_string(),
                rusqlite::types::Value::Integer(n) => format!("i{n}"),
                rusqlite::types::Value::Real(f) => format!("f{f}"),
                rusqlite::types::Value::Text(t) => format!("t{t}"),
                rusqlite::types::Value::Blob(b) => format!("b{}", hex::encode(b)),
            };
            hasher.update(name.as_bytes());
            hasher.update(&(text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
        Ok(())
    })
    .unwrap();
    hasher.finalize().to_hex().to_string()
}

fn erasure_hash(
    prev: &str,
    at: i64,
    reason: &str,
    filter: &str,
    payloads: i64,
    calls: i64,
) -> String {
    let mut h = blake3::Hasher::new();
    for part in [
        prev,
        &at.to_string(),
        reason,
        filter,
        &payloads.to_string(),
        &calls.to_string(),
    ] {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    h.finalize().to_hex().to_string()
}

fn create_old_schema(conn: &Connection, with_later: bool) {
    conn.execute_batch(
        "CREATE TABLE calls (
            id INTEGER PRIMARY KEY, run_id TEXT NOT NULL, seq INTEGER NOT NULL,
            started_ms INTEGER NOT NULL, finished_ms INTEGER, scope TEXT NOT NULL,
            endpoint TEXT NOT NULL, model TEXT, price_key TEXT, stream INTEGER NOT NULL,
            mode TEXT NOT NULL, verdict TEXT NOT NULL, detail TEXT,
            reserved_micros INTEGER NOT NULL, input_bound INTEGER NOT NULL,
            output_cap INTEGER NOT NULL, request_hash TEXT NOT NULL,
            overhead_us INTEGER NOT NULL, payload_mode TEXT NOT NULL, status INTEGER,
            cost_micros INTEGER, estimated INTEGER, input_tokens INTEGER,
            cached_tokens INTEGER, output_tokens INTEGER, ttfb_ms INTEGER,
            response_hash TEXT, note TEXT, tool_verdict TEXT, tool_detail TEXT,
            fseq INTEGER, prev_hash TEXT, hash TEXT, UNIQUE (run_id, seq)
         );
         CREATE TABLE run_heads (run_id TEXT PRIMARY KEY, fseq INTEGER NOT NULL, hash TEXT NOT NULL, mac BLOB);
         CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE payloads (call_id INTEGER NOT NULL, kind TEXT NOT NULL, body BLOB NOT NULL, redactions INTEGER NOT NULL, stored_ms INTEGER NOT NULL, PRIMARY KEY (call_id, kind));
         CREATE TABLE erasures (id INTEGER PRIMARY KEY, at_ms INTEGER NOT NULL, reason TEXT NOT NULL, filter TEXT NOT NULL, payloads INTEGER NOT NULL, calls INTEGER NOT NULL, prev_hash TEXT NOT NULL, hash TEXT NOT NULL);
         CREATE TABLE endorsements (run_id TEXT NOT NULL, call_id TEXT NOT NULL, at_ms INTEGER NOT NULL, PRIMARY KEY (run_id, call_id));
         CREATE TABLE run_labels (run_id TEXT NOT NULL, source TEXT NOT NULL, label TEXT NOT NULL, PRIMARY KEY (run_id, source, label));
         CREATE TABLE suspensions (key_id TEXT PRIMARY KEY, at_ms INTEGER NOT NULL, reason TEXT NOT NULL);
         CREATE TABLE gateway_controls (name TEXT PRIMARY KEY, at_ms INTEGER NOT NULL, reason TEXT NOT NULL);
         CREATE TABLE upstream_brakes (provider TEXT NOT NULL, target TEXT NOT NULL, previous TEXT NOT NULL, sources TEXT NOT NULL, applied_ms INTEGER NOT NULL, PRIMARY KEY (provider, target));
         CREATE TABLE approvals (row_id INTEGER PRIMARY KEY, id TEXT NOT NULL, digest TEXT NOT NULL, run_id TEXT NOT NULL, scope TEXT NOT NULL, tool TEXT NOT NULL, arguments TEXT NOT NULL, reason TEXT NOT NULL, labels TEXT NOT NULL, requested_at_ms INTEGER NOT NULL, expires_at_ms INTEGER NOT NULL, status TEXT NOT NULL, by TEXT, decision_reason TEXT, decided_at_ms INTEGER, consumed_ms INTEGER);
         INSERT INTO meta VALUES ('format', 'jackline-gateway-2');",
    )
    .unwrap();
    if with_later {
        conn.execute_batch(
            "ALTER TABLE calls ADD COLUMN upstream_host TEXT;
             ALTER TABLE calls ADD COLUMN tls_version TEXT;
             ALTER TABLE calls ADD COLUMN tls_group TEXT;
             ALTER TABLE calls ADD COLUMN egress TEXT;
             ALTER TABLE calls ADD COLUMN key_id TEXT;
             ALTER TABLE calls ADD COLUMN response_id TEXT;
             ALTER TABLE calls ADD COLUMN response_meta TEXT;",
        )
        .unwrap();
    }
}

fn fixture(path: &Path, with_later: bool) -> Option<[u8; 32]> {
    let _ = std::fs::remove_file(path);
    let conn = Connection::open(path).unwrap();
    create_old_schema(&conn, with_later);
    let key = Some(jackline_core::seal::derive_key("migrate-test-key"));
    conn.execute(
        "INSERT INTO calls (id, run_id, seq, started_ms, finished_ms, scope, endpoint, model,
            price_key, stream, mode, verdict, detail, reserved_micros, input_bound, output_cap,
            request_hash, overhead_us, payload_mode, status, cost_micros, estimated,
            input_tokens, cached_tokens, output_tokens, ttfb_ms, response_hash, note,
            tool_verdict, tool_detail, fseq, prev_hash, hash)
         VALUES (1, 'r1', 0, 1000, 1500, 'p/s:1', 'responses', 'gpt-test', 'gpt-test', 1,
            'enforce', 'ok', '{\"policy\":\"shop\"}', 500, 100, 50, 'reqhash', 200,
            'full', 200, 60, 0, 10, 0, 5, 100, 'resphash', NULL, 'ok',
            '[{\"call_id\":\"call_1\",\"name\":\"tool\",\"verdict\":\"ok\"}]', 0, '', '')",
        [],
    )
    .unwrap();
    if with_later {
        conn.execute(
            "UPDATE calls SET upstream_host = 'api.openai.com', tls_version = 'TLSv1.3',
                tls_group = 'X25519MLKEM768', egress = 'pq', key_id = 'k1',
                response_id = 'resp_1', response_meta = ?1
             WHERE id = 1",
            [r#"{"previous_response_id":null,"request_bound":10,"input_items_bound":4,"stored_before_bound":0,"output_bound":5,"context_after_bound":9,"output_calls":[],"labels":[],"chain_unresolved":false}"#],
        )
        .unwrap();
    }
    let h1 = legacy_row_hash(&conn, 1);
    conn.execute("UPDATE calls SET hash = ?1 WHERE id = 1", [&h1])
        .unwrap();
    conn.execute(
        "INSERT INTO calls (id, run_id, seq, started_ms, finished_ms, scope, endpoint, model,
            price_key, stream, mode, verdict, detail, reserved_micros, input_bound, output_cap,
            request_hash, overhead_us, payload_mode, status, cost_micros, estimated,
            input_tokens, cached_tokens, output_tokens, ttfb_ms, response_hash, note,
            tool_verdict, tool_detail, fseq, prev_hash, hash)
         VALUES (2, 'r1', 1, 1600, 1700, 'p/s:1', 'responses', 'gpt-test', 'gpt-test', 0,
            'enforce', 'refused_budget', '{\"limit\":\"usd\"}', 500, 100, 50, 'reqhash2', 10,
            'hashed', 402, 0, 0, NULL, NULL, NULL, NULL, NULL,
            'refused before reaching the provider', NULL, NULL, 1, ?1, '')",
        [&h1],
    )
    .unwrap();
    if with_later {
        conn.execute("UPDATE calls SET key_id = 'k1' WHERE id = 2", [])
            .unwrap();
    }
    let h2 = legacy_row_hash(&conn, 2);
    conn.execute("UPDATE calls SET hash = ?1 WHERE id = 2", [&h2])
        .unwrap();
    conn.execute(
        "INSERT INTO calls (id, run_id, seq, started_ms, scope, endpoint, model, price_key,
            stream, mode, verdict, detail, reserved_micros, input_bound, output_cap,
            request_hash, overhead_us, payload_mode)
         VALUES (3, 'r2', 0, 2000, 'p/s:2', 'responses', 'gpt-test', 'gpt-test', 0,
            'enforce', 'ok', NULL, 500, 100, 50, 'reqhash3', 5, 'hashed')",
        [],
    )
    .unwrap();
    let mac = jackline_core::seal::head_mac(key.as_ref().unwrap(), "r1", 1, h2.as_bytes());
    conn.execute(
        "INSERT INTO run_heads (run_id, fseq, hash, mac) VALUES ('r1', 1, ?1, ?2)",
        rusqlite::params![&h2, &mac[..]],
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO payloads VALUES (1, 'request', X'68656C6C6F', 0, 1100);
         INSERT INTO payloads VALUES (1, 'response', X'776F726C64', 1, 1500);",
    )
    .unwrap();
    let eh = erasure_hash("", 1200, "request", "run gone", 1, 0);
    conn.execute(
        "INSERT INTO erasures (id, at_ms, reason, filter, payloads, calls, prev_hash, hash)
         VALUES (1, 1200, 'request', 'run gone', 1, 0, '', ?1)",
        [&eh],
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO endorsements VALUES ('r1', 'call_1', 1300);
         INSERT INTO run_labels VALUES ('r1', 'docs', 'untrusted');
         INSERT INTO suspensions VALUES ('key-1', 1400, 'drill');
         INSERT INTO gateway_controls VALUES ('frozen', 1500, 'freeze drill');
         INSERT INTO upstream_brakes VALUES ('openai', 'proj', '{\"threshold_amount\":5000}', '[\"freeze\"]', 1600);
         INSERT INTO approvals VALUES (1, 'abcdef0123456789', 'digest', 'r1', 'p/s:1', 'refund', '{\"amount\":1}', 'needs trust', '[]', 100, 1000, 'approved', 'ops', 'ok', 200, 300);",
    )
    .unwrap();
    key
}

#[test]
fn an_old_gateway_journal_migrates_without_changing_the_source() {
    let dir = std::env::temp_dir().join(format!("jlgw-migrate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let old = dir.join("old.db");
    let new = dir.join("new.db");
    let key = fixture(&old, true);
    let before = std::fs::read(&old).unwrap();

    let summary = migrate_legacy_with_key(&old, &new, key).unwrap();
    assert_eq!(summary.calls, 3);
    assert_eq!(summary.runs, 2);
    assert_eq!(summary.payloads, 2);
    assert_eq!(summary.erasures, 1);
    assert_eq!(summary.approvals, 1);
    assert_eq!(
        std::fs::read(&old).unwrap(),
        before,
        "source must be untouched"
    );

    let j = Journal::open_with_key(&new, key).unwrap();
    assert!(j.verify().unwrap().is_empty(), "{:?}", j.verify().unwrap());
    let rows = j.rows_since(0).unwrap();
    assert_eq!(rows.len(), 3);
    let first = rows.iter().find(|r| r.id == 1).unwrap();
    assert_eq!(first.run_id, "r1");
    assert_eq!(first.status, Some(200));
    assert_eq!(first.cost_micros, Some(60));
    assert_eq!(first.detail.as_deref(), Some(r#"{"policy":"shop"}"#));
    assert_eq!(first.egress.as_deref(), Some("pq"));
    assert_eq!(first.key_id.as_deref(), Some("k1"));
    assert_eq!(first.tool_verdict.as_deref(), Some("ok"));
    let second = rows.iter().find(|r| r.id == 2).unwrap();
    assert_eq!(second.verdict, "refused_budget");
    assert_eq!(second.status, Some(402));
    let open = rows.iter().find(|r| r.id == 3).unwrap();
    assert_eq!(open.finished_ms, None, "unfinished call stays open");

    assert_eq!(
        j.payload(1, "request").unwrap().as_deref(),
        Some(&b"hello"[..])
    );
    assert_eq!(
        j.payload(1, "response").unwrap().as_deref(),
        Some(&b"world"[..])
    );
    let resp = j.response("resp_1").unwrap().unwrap();
    assert_eq!(resp.call_id, 1);
    assert_eq!(resp.run_id, "r1");
    assert_eq!(resp.meta.context_after_bound, 9);
    assert!(j.endorsed("r1").unwrap().contains("call_1"));
    assert!(j
        .run_labels("r1")
        .unwrap()
        .contains(&("docs".to_string(), "untrusted".to_string())));
    assert_eq!(j.suspensions().unwrap()[0].key_id, "key-1");
    assert_eq!(j.frozen().unwrap().unwrap().reason, "freeze drill");
    assert_eq!(j.brakes().unwrap()[0].target, "proj");
    assert_eq!(j.approvals_for_run("r1").unwrap()[0].id, "abcdef0123456789");
    assert_eq!(j.erasures().unwrap().len(), 1);

    let heads = j.run_heads().unwrap();
    assert_eq!(heads.len(), 2);
    assert!(heads
        .iter()
        .all(|h| h.signed && h.signature_valid == Some(true)));

    // The kernel store reads the migrated journal too.
    let store = SqliteStore::open_with_key(&new, key).unwrap();
    let runs = store.list_runs().unwrap();
    assert_eq!(runs, vec!["r1".to_string(), "r2".to_string()]);
    assert_eq!(store.read("r1").unwrap().len(), 5);

    // New calls get fresh ids and erase/payload operations still work.
    let id = j
        .start(&jackline_gateway::journal::Start {
            run_id: "r1".into(),
            started_ms: 5000,
            scope: "p/s:1".into(),
            endpoint: "responses".into(),
            model: Some("gpt-test".into()),
            price_key: Some("gpt-test".into()),
            stream: false,
            mode: "enforce".into(),
            key_id: None,
            verdict: "ok".into(),
            detail: None,
            reserved_micros: 1,
            input_bound: 1,
            output_cap: 1,
            request_hash: String::new(),
            overhead_us: 0,
            payload_mode: "hashed".into(),
        })
        .unwrap();
    assert_eq!(id, 4);
    j.finish(
        id,
        &jackline_gateway::journal::Finish {
            finished_ms: 5100,
            status: 200,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(j.verify().unwrap().is_empty());
    assert_eq!(
        j.erase(&Erase::Run("r2".into()), true, 6000).unwrap(),
        (0, 1)
    );
    assert!(j.verify().unwrap().is_empty());
}

#[test]
fn an_old_journal_without_the_later_columns_migrates() {
    let dir = std::env::temp_dir().join(format!("jlgw-migrate-oldcols-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let old = dir.join("old.db");
    let new = dir.join("new.db");
    let key = fixture(&old, false);
    migrate_legacy_with_key(&old, &new, key).unwrap();
    let j = Journal::open_with_key(&new, key).unwrap();
    assert!(j.verify().unwrap().is_empty());
    let rows = j.rows_since(0).unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].egress, None);
    assert_eq!(rows[0].key_id, None);
}

#[test]
fn migration_refuses_tampered_or_already_new_journals_and_existing_output() {
    let dir = std::env::temp_dir().join(format!("jlgw-migrate-refuse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let old = dir.join("old.db");
    let new = dir.join("new.db");
    let key = fixture(&old, true);

    let taken = dir.join("taken.db");
    std::fs::write(&taken, b"existing").unwrap();
    let err = migrate_legacy_with_key(&old, &taken, key).unwrap_err();
    assert!(format!("{err}").contains("already exists"), "{err:#}");
    assert_eq!(std::fs::read(&taken).unwrap(), b"existing");

    migrate_legacy_with_key(&old, &new, key).unwrap();
    let err = migrate_legacy_with_key(&new, &dir.join("new2.db"), key).unwrap_err();
    assert!(
        format!("{err:#}").contains("already in the shared"),
        "{err:#}"
    );

    // Editing an old row breaks its old chain and is refused before output.
    {
        let conn = Connection::open(&old).unwrap();
        conn.execute("UPDATE calls SET cost_micros = 1 WHERE id = 1", [])
            .unwrap();
    }
    let out = dir.join("bad.db");
    let err = migrate_legacy_with_key(&old, &out, key).unwrap_err();
    assert!(
        format!("{err:#}").contains("failed verification"),
        "{err:#}"
    );
    assert!(!out.exists());
}

#[test]
fn migration_rejects_a_bad_old_head_signature() {
    let dir = std::env::temp_dir().join(format!("jlgw-migrate-sig-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let old = dir.join("old.db");
    let new = dir.join("new.db");
    let key = fixture(&old, true);
    {
        let conn = Connection::open(&old).unwrap();
        conn.execute("UPDATE run_heads SET mac = X'00' WHERE run_id = 'r1'", [])
            .unwrap();
    }
    let err = migrate_legacy_with_key(&old, &new, key).unwrap_err();
    assert!(format!("{err:#}").contains("signature"), "{err:#}");
    assert!(!new.exists());
}

#[test]
fn the_migrate_command_runs_from_the_cli() {
    let dir = std::env::temp_dir().join(format!("jlgw-migrate-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let old = dir.join("old.db");
    let new = dir.join("new.db");
    let key = fixture(&old, true);
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_jackline-gateway"))
        .args(["migrate", "--journal"])
        .arg(&old)
        .arg("--out")
        .arg(&new)
        .env("JACKLINE_JOURNAL_KEY", "migrate-test-key")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("migrated 3 calls in 2 runs"), "{stdout}");
    let j = Journal::open_with_key(&new, key).unwrap();
    assert!(j.verify().unwrap().is_empty());
}
