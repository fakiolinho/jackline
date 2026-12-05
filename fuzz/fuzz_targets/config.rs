//! The gateway's config loader: any text is accepted or refused with an
//! error, never a panic.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let _ = jackline_gateway::config::Config::parse(text);
});
