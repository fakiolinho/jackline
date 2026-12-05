//! Policy checks on untrusted input: labels are taken from any request body
//! in any API's shape, and any argument text is checked, without panicking.
//! A tool outside `allow_tools` is never allowed, whatever its arguments.
#![no_main]
use std::collections::{BTreeSet, HashSet};

use jackline_gateway::estimate::{input_token_bound, Endpoint};
use jackline_gateway::policy::{context_labels, Policy, RawPolicy};
use libfuzzer_sys::fuzz_target;
use serde_json::Value;

static POLICY: std::sync::OnceLock<Policy> = std::sync::OnceLock::new();

fn build() -> Policy {
    let raw: RawPolicy = toml::from_str(
        r#"
        allow_tools = ["search", "add_to_cart"]
        no_flow = [["secret:*", "*"]]
        [tool.search]
        output_label = "untrusted"
        [tool.add_to_cart]
        requires_trusted = true
        args.quantity = { at_most = 10, required = true }
        args.sku = { pattern = "[A-Z]{2}-\\d+", max_length = 12 }
        args.size = { one_of = ["S", "M", "L"] }
        "#,
    )
    .unwrap();
    Policy::from_raw("fuzz", raw).unwrap()
}

fuzz_target!(|data: &[u8]| {
    let policy = POLICY.get_or_init(build);
    let text = String::from_utf8_lossy(data);
    if let Ok(body) = serde_json::from_slice::<Value>(data) {
        for endpoint in [
            Endpoint::Responses,
            Endpoint::ChatCompletions,
            Endpoint::Messages,
        ] {
            let _ = context_labels(policy, endpoint, &body, &HashSet::new(), &[]);
        }
        let _ = input_token_bound(&body);
    }
    let none = BTreeSet::new();
    let _ = policy.check("add_to_cart", &text, &none);
    assert!(policy.check("delete_store", &text, &none).is_err());
});
