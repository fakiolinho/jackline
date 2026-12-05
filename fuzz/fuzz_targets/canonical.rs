//! The canonical encoder (what the hash chain covers): any JSON value
//! encodes, deterministically, and survives a JSON round trip unchanged.
#![no_main]
use libfuzzer_sys::fuzz_target;
use serde_json::Value;

fuzz_target!(|data: &[u8]| {
    let Ok(value) = serde_json::from_slice::<Value>(data) else {
        return;
    };
    let a = jackline_core::canonical::encode(&value);
    assert_eq!(
        a,
        jackline_core::canonical::encode(&value),
        "not deterministic"
    );
    let text = serde_json::to_string(&value).unwrap();
    let back: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        a,
        jackline_core::canonical::encode(&back),
        "changed by a JSON round trip"
    );
});
