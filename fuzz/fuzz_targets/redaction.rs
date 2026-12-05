//! Redaction before storage: any text is redacted without panicking, and
//! redacting the result again changes nothing (nothing was left behind, and
//! the markers it writes don't look like personal data).
#![no_main]
use std::sync::OnceLock;

use jackline_gateway::redact::{RedactionConfig, Redactor};
use libfuzzer_sys::fuzz_target;

static REDACTOR: OnceLock<Redactor> = OnceLock::new();

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let r = REDACTOR.get_or_init(|| Redactor::new(&RedactionConfig::default()).unwrap());
    let (once, _) = r.redact(text);
    let (twice, n) = r.redact(&once);
    assert_eq!(n, 0, "a second pass found more: {once:?}");
    assert_eq!(once, twice);
});
