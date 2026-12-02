use super::*;
use crate::entry::Limits;
use crate::store::MemoryStore;

const M: u64 = 1_000_000;

fn req(task: &str, target: &str, args: Value) -> EffectRequest {
    EffectRequest {
        task_path: task.into(),
        effect_kind: "tool".into(),
        target: target.into(),
        args,
        effect_class: EffectClass::ReadOnly,
        mocked: false,
        account: Ledger::ROOT,
        cost: CostRequest::default(),
        inputs: vec![],
        now_ms: 0,
    }
}

fn llm(task: &str, model: &str, input: u64, output: u64) -> EffectRequest {
    EffectRequest {
        effect_kind: "llm".into(),
        cost: CostRequest { model: Some(model.into()), input_tokens: input, output_tokens: output, ..Default::default() },
        ..req(task, model, json!({"in": input, "out": output}))
    }
}

fn usage(input: u64, output: u64) -> Option<(Usage, Option<String>)> {
    Some((Usage { input_tokens: input, output_tokens: output, ..Default::default() }, None))
}

fn kernel() -> Kernel {
    Kernel::new(Arc::new(MemoryStore::default()))
}

fn start(k: &mut Kernel, id: &str, budget: BudgetConfig) {
    k.start_run(id, json!({"q": "hi"}), None, 0, budget, PriceBook::default()).unwrap();
}

fn allowed(p: Proposal) -> u64 {
    match p {
        Proposal::Allowed { effect_id, .. } => effect_id,
        other => panic!("expected Allowed, got {other:?}"),
    }
}

fn refused(p: Proposal) -> Refusal {
    match p {
        Proposal::Refused { refusal, .. } => refusal,
        other => panic!("expected Refused, got {other:?}"),
    }
}

fn usd_budget(usd_micros: u64) -> BudgetConfig {
    BudgetConfig { limits: Limits { usd_micros: Some(usd_micros), ..Default::default() }, ..Default::default() }
}

// ------------------------------------------------------------------ M1: replay

/// Record a small run: two tool calls in the root task, one in a branch.
fn record(k: &mut Kernel) {
    start(k, "r1", BudgetConfig::default());
    for (task, target, out) in [("root", "search", "a"), ("root/0/1", "search", "b"), ("root", "fetch", "c")] {
        let id = allowed(k.propose("r1", req(task, target, json!({"x": out}))).unwrap());
        k.complete("r1", id, Outcome::Ok { value: json!(out) }, None).unwrap();
    }
    k.end_run("r1", "completed", Some(json!("done")), None).unwrap();
    k.close("r1");
}

#[test]
fn replay_returns_recorded_results_in_any_task_order() {
    let mut k = kernel();
    record(&mut k);
    assert_eq!(k.open_replay("r1", "replay").unwrap(), json!({"q": "hi"}));
    for (task, target, out) in [("root/0/1", "search", "b"), ("root", "search", "a"), ("root", "fetch", "c")] {
        let Proposal::Replayed { result: Replayed::Ok { value_id }, .. } =
            k.propose("replay", req(task, target, json!({"x": out}))).unwrap()
        else {
            panic!("expected Replayed")
        };
        assert_eq!(k.reveal("replay", value_id).unwrap(), json!(out));
    }
    k.end_run("replay", "completed", Some(json!("done")), None).unwrap();
}

#[test]
fn changed_arguments_diverge_with_both_versions() {
    let mut k = kernel();
    record(&mut k);
    k.open_replay("r1", "replay").unwrap();
    let err = k.propose("replay", req("root", "search", json!({"x": "CHANGED"}))).unwrap_err();
    let KernelError::Divergence(d @ Divergence::Changed { .. }) = err else { panic!("{err}") };
    let msg = d.to_string();
    assert!(msg.contains("root#0") && msg.contains("\"a\"") && msg.contains("CHANGED"), "{msg}");
}

#[test]
fn calling_a_different_tool_diverges() {
    let mut k = kernel();
    record(&mut k);
    k.open_replay("r1", "replay").unwrap();
    k.propose("replay", req("root", "search", json!({"x": "a"}))).unwrap();
    let err = k.propose("replay", req("root", "delete", json!({"x": "c"}))).unwrap_err();
    assert!(err.to_string().contains("the recording called `fetch`, this run called `delete`"), "{err}");
}

#[test]
fn a_call_the_recording_never_made_diverges() {
    let mut k = kernel();
    record(&mut k);
    k.open_replay("r1", "replay").unwrap();
    let err = k.propose("replay", req("root/7/0", "search", json!({"x": "z"}))).unwrap_err();
    assert!(matches!(err, KernelError::Divergence(Divergence::Missing { .. })), "{err}");
}

#[test]
fn unmade_recorded_calls_are_reported_at_the_end() {
    let mut k = kernel();
    record(&mut k);
    k.open_replay("r1", "replay").unwrap();
    k.propose("replay", req("root", "search", json!({"x": "a"}))).unwrap();
    let err = k.end_run("replay", "completed", Some(json!("done")), None).unwrap_err();
    assert!(matches!(err, KernelError::Divergence(Divergence::Unconsumed { ref identities }) if identities.len() == 2), "{err}");
}

#[test]
fn a_different_output_diverges() {
    let mut k = kernel();
    record(&mut k);
    k.open_replay("r1", "replay").unwrap();
    for (task, target, out) in [("root", "search", "a"), ("root/0/1", "search", "b"), ("root", "fetch", "c")] {
        k.propose("replay", req(task, target, json!({"x": out}))).unwrap();
    }
    let err = k.end_run("replay", "completed", Some(json!("something else")), None).unwrap_err();
    assert!(matches!(err, KernelError::Divergence(Divergence::OutputChanged)));
}

#[test]
fn intent_is_written_before_the_effect_is_allowed() {
    let store = Arc::new(MemoryStore::default());
    let mut k = Kernel::new(store.clone());
    start(&mut k, "r", BudgetConfig::default());
    k.propose("r", req("root", "pay", json!({"amount": 5}))).unwrap();
    assert!(matches!(store.read("r").unwrap().last().unwrap().entry, Entry::Intent { .. }));
}

#[test]
fn crashed_call_replays_as_incomplete() {
    let store = Arc::new(MemoryStore::default());
    let mut k = Kernel::new(store.clone());
    start(&mut k, "r", BudgetConfig::default());
    k.propose("r", req("root", "pay", json!({"amount": 5}))).unwrap();
    let mut k2 = Kernel::new(store);
    k2.open_replay("r", "replay").unwrap();
    let err = k2.propose("replay", req("root", "pay", json!({"amount": 5}))).unwrap_err();
    assert!(matches!(err, KernelError::Divergence(Divergence::Incomplete { .. })));
}

#[test]
fn run_ids_cannot_be_reused() {
    let mut k = kernel();
    record(&mut k);
    let again = k.start_run("r1", json!(null), None, 0, BudgetConfig::default(), PriceBook::default());
    assert!(matches!(again, Err(KernelError::RunExists(_))));
}

// ------------------------------------------------------------------ M2: budgets

#[test]
fn the_worst_case_is_reserved_before_the_call() {
    let mut k = kernel();
    // $1.00. One Opus 5.5 call with 10k input and 4k output: worst case
    // 10k × $5 (cache-write rate) + 4k × $20 = $0.05 + $0.08 = $0.13.
    start(&mut k, "r", usd_budget(M));
    let id = allowed(k.propose("r", llm("root", "claude-opus-5-5", 10_000, 4_000)).unwrap());
    let status = k.account_status("r", Ledger::ROOT).unwrap();
    assert_eq!(status.remaining[0], Some(M - 130_000));
    // Actual: 8k input at $4 + 1k output at $20 = $0.032 + $0.02 = $0.052.
    k.complete("r", id, Outcome::Ok { value: json!({"text": "hi"}) }, usage(8_000, 1_000)).unwrap();
    let status = k.account_status("r", Ledger::ROOT).unwrap();
    assert_eq!(status.spent.usd_micros, 52_000);
    assert_eq!(status.remaining[0], Some(M - 52_000));
}

#[test]
fn a_runaway_loop_stops_before_it_overspends() {
    let mut k = kernel();
    start(&mut k, "r", usd_budget(M)); // $1.00
    let mut calls = 0;
    loop {
        match k.propose("r", llm("root", "claude-opus-5-5", 10_000, 4_000)).unwrap() {
            Proposal::Allowed { effect_id, .. } => {
                calls += 1;
                // Each call really uses most of its worst case.
                k.complete("r", effect_id, Outcome::Ok { value: json!("…") }, usage(10_000, 4_000)).unwrap();
            }
            Proposal::Refused { refusal, .. } => {
                assert_eq!(refusal.code, "budget");
                assert!(refusal.message.contains("money"), "{}", refusal.message);
                break;
            }
            Proposal::Replayed { .. } => unreachable!(),
        }
    }
    let spent = k.end_run("r", "completed", None, None).unwrap();
    assert!(spent.usd_micros <= M, "spent {} > budget", spent.usd_micros);
    // Each call costs $0.12 actual and needs $0.13 reserved: 8 calls fit ($0.96), a 9th can't.
    assert_eq!(calls, 8);
}

#[test]
fn refusals_are_journaled_and_replayed_identically() {
    let store = Arc::new(MemoryStore::default());
    let mut k = Kernel::new(store.clone());
    k.start_run("r", json!(null), None, 0, usd_budget(100_000), PriceBook::default()).unwrap();
    let r = refused(k.propose("r", llm("root", "claude-opus-5-5", 10_000, 4_000)).unwrap());
    k.end_run("r", "completed", None, None).unwrap();
    assert!(store.read("r").unwrap().iter().any(|e| matches!(e.entry, Entry::Refused { .. })));

    k.open_replay("r", "replay").unwrap();
    // Even with no budget check in replay, the same call is refused the same way.
    let again = refused(k.propose("replay", llm("root", "claude-opus-5-5", 10_000, 4_000)).unwrap());
    assert_eq!(r, again);
}

#[test]
fn unknown_models_are_refused_only_when_money_is_limited() {
    let mut k = kernel();
    start(&mut k, "money", usd_budget(M));
    let r = refused(k.propose("money", llm("root", "some-new-model", 10, 10)).unwrap());
    assert_eq!(r.code, "no_price");

    start(&mut k, "steps", BudgetConfig { limits: Limits { steps: Some(5), ..Default::default() }, ..Default::default() });
    allowed(k.propose("steps", llm("root", "some-new-model", 10, 10)).unwrap());
}

#[test]
fn custom_prices_make_unknown_models_usable() {
    let mut k = kernel();
    let mut prices = PriceBook::default();
    prices.overrides.insert(
        "some-new-model".into(),
        crate::pricing::Price { input: M, output: M, cache_write: M, cache_read: M, long_context: None },
    );
    k.start_run("r", json!(null), None, 0, usd_budget(M), prices).unwrap();
    allowed(k.propose("r", llm("root", "some-new-model", 10, 10)).unwrap());
}

#[test]
fn steps_and_token_limits_are_enforced() {
    let mut k = kernel();
    let budget = BudgetConfig {
        limits: Limits { steps: Some(2), output_tokens: Some(5_000), ..Default::default() },
        ..Default::default()
    };
    start(&mut k, "r", budget);
    let a = allowed(k.propose("r", llm("root", "claude-opus-5-5", 100, 2_000)).unwrap());
    k.complete("r", a, Outcome::Ok { value: json!(1) }, usage(100, 2_000)).unwrap();
    // 2k used, 3k left: a 4k-output call can't fit even though steps remain.
    assert_eq!(refused(k.propose("r", llm("root", "claude-opus-5-5", 100, 4_000)).unwrap()).dimension.as_deref(), Some("output_tokens"));
    let b = allowed(k.propose("r", req("root", "search", json!({}))).unwrap());
    k.complete("r", b, Outcome::Ok { value: json!(1) }, None).unwrap();
    assert_eq!(refused(k.propose("r", req("root", "search", json!({"again": 1}))).unwrap()).dimension.as_deref(), Some("steps"));
}

#[test]
fn deadlines_refuse_new_effects() {
    let mut k = kernel();
    start(&mut k, "r", BudgetConfig { deadline_ms: Some(1_000), ..Default::default() });
    let Proposal::Allowed { deadline_ms, .. } = k.propose("r", EffectRequest { now_ms: 999, ..req("root", "a", json!(1)) }).unwrap()
    else {
        panic!()
    };
    assert_eq!(deadline_ms, Some(1_000));
    let r = refused(k.propose("r", EffectRequest { now_ms: 1_000, ..req("root", "b", json!(2)) }).unwrap());
    assert_eq!(r.code, "deadline");
}

#[test]
fn per_call_input_limit() {
    let mut k = kernel();
    start(&mut k, "r", BudgetConfig { max_call_input_tokens: Some(50_000), ..Default::default() });
    let r = refused(k.propose("r", llm("root", "claude-opus-5-5", 60_000, 100)).unwrap());
    assert_eq!(r.code, "context_too_large");
}

#[test]
fn oversized_tool_results_are_kept_out_of_model_context() {
    let mut k = kernel();
    start(&mut k, "r", BudgetConfig { max_tool_result_tokens: Some(100), ..Default::default() });
    let id = allowed(k.propose("r", req("root", "fetch_page", json!({"url": "x"}))).unwrap());
    let big = k.complete("r", id, Outcome::Ok { value: json!("x".repeat(3_000)) }, None).unwrap().unwrap();
    let mut call = llm("root", "claude-opus-5-5", 2_000, 100);
    call.inputs = vec![big];
    assert_eq!(refused(k.propose("r", call).unwrap()).code, "oversized_input");
}

#[test]
fn sub_runs_are_carved_from_the_parent() {
    let mut k = kernel();
    start(&mut k, "r", usd_budget(M));
    let child = k
        .spawn("r", "root", Ledger::ROOT, BudgetConfig { limits: Limits { usd_micros: Some(200_000), ..Default::default() }, ..Default::default() })
        .unwrap();
    assert_eq!(k.account_status("r", Ledger::ROOT).unwrap().remaining[0], Some(800_000));
    // The child can't spend beyond its $0.20 slice: two $0.13 reservations don't fit.
    let mut c1 = llm("root/s0", "claude-opus-5-5", 10_000, 4_000);
    c1.account = child;
    let id = allowed(k.propose("r", c1.clone()).unwrap());
    let r = refused(k.propose("r", EffectRequest { task_path: "root/s0".into(), ..c1 }).unwrap());
    assert!(r.message.contains("sub-run"), "{}", r.message);
    k.complete("r", id, Outcome::Ok { value: json!(1) }, usage(1_000, 100)).unwrap(); // $0.006
    assert_eq!(k.end_sub_run("r", child).unwrap().usd_micros, 6_000);
    assert_eq!(k.account_status("r", Ledger::ROOT).unwrap().remaining[0], Some(M - 6_000));
}

#[test]
fn a_sub_run_too_big_for_the_parent_is_refused_and_replayed() {
    let mut k = kernel();
    start(&mut k, "r", usd_budget(100_000));
    let err = k
        .spawn("r", "root", Ledger::ROOT, BudgetConfig { limits: Limits { usd_micros: Some(200_000), ..Default::default() }, ..Default::default() })
        .unwrap_err();
    assert!(matches!(err, KernelError::Refused(ref r) if r.code == "budget"), "{err}");
    k.end_run("r", "completed", None, None).unwrap();
    k.close("r");

    k.open_replay("r", "replay").unwrap();
    let again = k
        .spawn("replay", "root", Ledger::ROOT, BudgetConfig { limits: Limits { usd_micros: Some(200_000), ..Default::default() }, ..Default::default() })
        .unwrap_err();
    assert!(matches!(again, KernelError::Refused(_)));
}

#[test]
fn replay_reproduces_remaining_budget() {
    let mut k = kernel();
    start(&mut k, "r", usd_budget(M));
    let id = allowed(k.propose("r", llm("root", "claude-opus-5-5", 10_000, 4_000)).unwrap());
    k.complete("r", id, Outcome::Ok { value: json!(1) }, usage(9_000, 3_000)).unwrap();
    let live = k.account_status("r", Ledger::ROOT).unwrap();
    k.end_run("r", "completed", None, None).unwrap();
    k.close("r");

    k.open_replay("r", "replay").unwrap();
    k.propose("replay", llm("root", "claude-opus-5-5", 10_000, 4_000)).unwrap();
    assert_eq!(k.account_status("replay", Ledger::ROOT).unwrap(), live);
}

#[test]
fn an_llm_call_with_no_usage_report_is_charged_its_worst_case() {
    let mut k = kernel();
    start(&mut k, "r", usd_budget(M));
    let id = allowed(k.propose("r", llm("root", "claude-opus-5-5", 10_000, 4_000)).unwrap());
    k.complete("r", id, Outcome::Error { error_type: "Timeout".into(), message: "…".into() }, None).unwrap();
    assert_eq!(k.account_status("r", Ledger::ROOT).unwrap().spent.usd_micros, 130_000);
}

#[test]
fn overshoot_is_charged_and_flagged() {
    let store = Arc::new(MemoryStore::default());
    let mut k = Kernel::new(store.clone());
    k.start_run("r", json!(null), None, 0, usd_budget(M), PriceBook::default()).unwrap();
    let id = allowed(k.propose("r", llm("root", "claude-opus-5-5", 100, 100)).unwrap());
    // The provider reports far more than max_tokens: charged in full, and flagged.
    k.complete("r", id, Outcome::Ok { value: json!(1) }, usage(100, 10_000)).unwrap();
    assert!(store.read("r").unwrap().iter().any(|e| matches!(e.entry, Entry::Result { overshoot: true, .. })));
}
