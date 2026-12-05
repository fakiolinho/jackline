//! The tool gate, which rewrites provider responses: any bytes, in any
//! chunks, in stream or JSON form, enforce or shadow, are processed without
//! panicking; the output doesn't depend on how the input was cut; and shadow
//! mode never changes a response, streamed or not.
#![no_main]
use std::sync::Arc;

use jackline_gateway::estimate::Endpoint;
use jackline_gateway::policy::{Policy, RawPolicy};
use jackline_gateway::toolgate::ToolGate;
use libfuzzer_sys::fuzz_target;

static POLICY: std::sync::OnceLock<Arc<Policy>> = std::sync::OnceLock::new();

fn policy() -> Arc<Policy> {
    POLICY.get_or_init(build_policy).clone()
}

fn build_policy() -> Arc<Policy> {
    let raw: RawPolicy = toml::from_str(
        r#"
        allow_tools = ["search", "add_to_cart"]
        no_flow = [["secret:*", "send_email"]]
        [tool.add_to_cart]
        requires_trusted = true
        args.quantity = { at_most = 10 }
        "#,
    )
    .unwrap();
    Arc::new(Policy::from_raw("fuzz", raw).unwrap())
}

fn run(endpoint: Endpoint, enforce: bool, sse: bool, body: &[u8], chunk: usize) -> Vec<u8> {
    let labels = ["untrusted".to_string()].into_iter().collect();
    let mut gate = ToolGate::new(endpoint, policy(), labels, enforce, sse);
    let mut out = Vec::new();
    for c in body.chunks(chunk) {
        out.extend(gate.feed(c));
    }
    out.extend(gate.finish());
    let _ = gate.verdict();
    out
}

fuzz_target!(|data: &[u8]| {
    let Some((&selector, body)) = data.split_first() else {
        return;
    };
    let endpoint = match selector % 3 {
        0 => Endpoint::Responses,
        1 => Endpoint::ChatCompletions,
        _ => Endpoint::Messages,
    };
    let enforce = selector & 0b100 != 0;
    let sse = selector & 0b1000 != 0;
    let chunk = (selector as usize >> 4) % 13 + 1;
    let whole = run(endpoint, enforce, sse, body, body.len().max(1));
    let pieces = run(endpoint, enforce, sse, body, chunk);
    assert_eq!(whole, pieces, "output depends on how the input was cut");
    if !enforce {
        assert_eq!(whole, body, "shadow mode changed a response");
    }
});
