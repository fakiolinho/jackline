//! The gateway's event-stream reader: any bytes, cut into any chunks, are
//! read without panicking, and how they are cut doesn't change the usage it
//! finds (a provider can split events anywhere).
#![no_main]
use jackline_gateway::estimate::{Endpoint, StreamWatcher};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&selector, body)) = data.split_first() else {
        return;
    };
    let endpoint = match selector % 3 {
        0 => Endpoint::Responses,
        1 => Endpoint::ChatCompletions,
        _ => Endpoint::Messages,
    };
    let chunk = (selector as usize / 3) % 17 + 1;
    let mut whole = StreamWatcher::new(endpoint);
    whole.feed(body);
    let mut pieces = StreamWatcher::new(endpoint);
    for c in body.chunks(chunk) {
        pieces.feed(c);
    }
    assert_eq!(whole.usage, pieces.usage);
    assert_eq!(whole.final_status, pieces.final_status);
    assert_eq!(whole.events, pieces.events);
    if let Some(u) = &whole.usage {
        let _ = jackline_gateway::estimate::usage_from(endpoint, u);
    }
});
