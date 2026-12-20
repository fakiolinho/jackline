//! Minimal protobuf encoding of the OTLP trace and log JSON shapes the
//! gateway builds. Standard OTLP/HTTP defaults to protobuf, and Phoenix's
//! `/v1/traces` endpoint only accepts `application/x-protobuf`; this keeps
//! the exporter dependency-free while remaining standard OTLP.

use serde_json::Value;

fn varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn tag(out: &mut Vec<u8>, field: u32, wire: u8) {
    varint(out, ((field as u64) << 3) | wire as u64);
}

fn uint(out: &mut Vec<u8>, field: u32, v: u64) {
    tag(out, field, 0);
    varint(out, v);
}

fn bool_field(out: &mut Vec<u8>, field: u32, v: bool) {
    uint(out, field, u64::from(v));
}

fn fixed64(out: &mut Vec<u8>, field: u32, v: u64) {
    tag(out, field, 1);
    out.extend_from_slice(&v.to_le_bytes());
}

fn bytes(out: &mut Vec<u8>, field: u32, data: &[u8]) {
    tag(out, field, 2);
    varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn string(out: &mut Vec<u8>, field: u32, s: &str) {
    bytes(out, field, s.as_bytes());
}

fn message(out: &mut Vec<u8>, field: u32, body: &[u8]) {
    bytes(out, field, body);
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(hex.len() / 2);
    let b = hex.as_bytes();
    let mut i = 0;
    while i + 1 < b.len() {
        let hi = (b[i] as char).to_digit(16).unwrap_or(0) as u8;
        let lo = (b[i + 1] as char).to_digit(16).unwrap_or(0) as u8;
        out.push((hi << 4) | lo);
        i += 2;
    }
    out
}

fn parse_u64(v: &Value) -> u64 {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .or_else(|| v.as_i64().map(|n| n as u64))
        .unwrap_or(0)
}

fn any_value(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    let Some(obj) = v.as_object() else {
        if let Some(s) = v.as_str() {
            string(&mut out, 1, s);
        }
        return out;
    };
    if let Some(s) = obj.get("stringValue").and_then(Value::as_str) {
        string(&mut out, 1, s);
    } else if let Some(b) = obj.get("boolValue").and_then(Value::as_bool) {
        bool_field(&mut out, 2, b);
    } else if let Some(i) = obj.get("intValue") {
        let n = parse_u64(i);
        uint(&mut out, 3, n);
    } else if let Some(f) = obj.get("doubleValue").and_then(Value::as_f64) {
        fixed64(&mut out, 4, f.to_bits());
    } else if let Some(arr) = obj
        .get("arrayValue")
        .and_then(|a| a.get("values"))
        .and_then(Value::as_array)
    {
        let mut body = Vec::new();
        for item in arr {
            message(&mut body, 1, &any_value(item));
        }
        message(&mut out, 5, &body);
    } else if let Some(kv) = obj
        .get("kvlistValue")
        .and_then(|a| a.get("values"))
        .and_then(Value::as_array)
    {
        let mut body = Vec::new();
        for item in kv {
            message(&mut body, 1, &key_value(item));
        }
        message(&mut out, 6, &body);
    }
    out
}

fn key_value(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(k) = v.get("key").and_then(Value::as_str) {
        string(&mut out, 1, k);
    }
    if let Some(val) = v.get("value") {
        message(&mut out, 2, &any_value(val));
    }
    out
}

fn attributes(out: &mut Vec<u8>, field: u32, attrs: Option<&Value>) {
    if let Some(items) = attrs.and_then(Value::as_array) {
        for item in items {
            message(out, field, &key_value(item));
        }
    }
}

fn resource(v: Option<&Value>) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(res) = v {
        attributes(&mut out, 1, res.get("attributes"));
    }
    out
}

fn scope(v: Option<&Value>) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(s) = v {
        if let Some(n) = s.get("name").and_then(Value::as_str) {
            string(&mut out, 1, n);
        }
        if let Some(ver) = s.get("version").and_then(Value::as_str) {
            string(&mut out, 2, ver);
        }
        attributes(&mut out, 3, s.get("attributes"));
    }
    out
}

fn status(v: Option<&Value>) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(s) = v {
        if let Some(m) = s.get("message").and_then(Value::as_str) {
            string(&mut out, 2, m);
        }
        if let Some(c) = s.get("code").and_then(Value::as_u64) {
            uint(&mut out, 3, c);
        }
    }
    out
}

fn event(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    fixed64(&mut out, 1, parse_u64(&v["timeUnixNano"]));
    if let Some(n) = v.get("name").and_then(Value::as_str) {
        string(&mut out, 2, n);
    }
    attributes(&mut out, 3, v.get("attributes"));
    out
}

fn span(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(h) = v.get("traceId").and_then(Value::as_str) {
        bytes(&mut out, 1, &hex_bytes(h));
    }
    if let Some(h) = v.get("spanId").and_then(Value::as_str) {
        bytes(&mut out, 2, &hex_bytes(h));
    }
    if let Some(h) = v
        .get("parentSpanId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        bytes(&mut out, 4, &hex_bytes(h));
    }
    if let Some(n) = v.get("name").and_then(Value::as_str) {
        string(&mut out, 5, n);
    }
    if let Some(k) = v.get("kind").and_then(Value::as_u64) {
        uint(&mut out, 6, k);
    }
    fixed64(&mut out, 7, parse_u64(&v["startTimeUnixNano"]));
    fixed64(&mut out, 8, parse_u64(&v["endTimeUnixNano"]));
    attributes(&mut out, 9, v.get("attributes"));
    if let Some(events) = v.get("events").and_then(Value::as_array) {
        for ev in events {
            message(&mut out, 11, &event(ev));
        }
    }
    if let Some(st) = v.get("status") {
        message(&mut out, 15, &status(Some(st)));
    }
    out
}

/// Encode an OTLP JSON `ExportTraceServiceRequest` as protobuf.
pub fn traces(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    for rs in v
        .get("resourceSpans")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let mut body = Vec::new();
        if let Some(res) = rs.get("resource") {
            message(&mut body, 1, &resource(Some(res)));
        }
        for ss in rs
            .get("scopeSpans")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let mut scope_body = Vec::new();
            if let Some(sc) = ss.get("scope") {
                message(&mut scope_body, 1, &scope(Some(sc)));
            }
            for sp in ss
                .get("spans")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                message(&mut scope_body, 2, &span(sp));
            }
            message(&mut body, 2, &scope_body);
        }
        message(&mut out, 1, &body);
    }
    out
}

fn log_record(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    fixed64(&mut out, 1, parse_u64(&v["timeUnixNano"]));
    if let Some(n) = v.get("severityNumber").and_then(Value::as_u64) {
        uint(&mut out, 2, n);
    }
    if let Some(s) = v.get("severityText").and_then(Value::as_str) {
        string(&mut out, 3, s);
    }
    if let Some(body) = v.get("body") {
        message(&mut out, 5, &any_value(body));
    }
    attributes(&mut out, 6, v.get("attributes"));
    if let Some(h) = v.get("traceId").and_then(Value::as_str) {
        bytes(&mut out, 9, &hex_bytes(h));
    }
    if let Some(h) = v.get("spanId").and_then(Value::as_str) {
        bytes(&mut out, 10, &hex_bytes(h));
    }
    fixed64(&mut out, 11, parse_u64(&v["observedTimeUnixNano"]));
    out
}

/// Encode an OTLP JSON `ExportLogsServiceRequest` as protobuf.
pub fn logs(v: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    for rl in v
        .get("resourceLogs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let mut body = Vec::new();
        if let Some(res) = rl.get("resource") {
            message(&mut body, 1, &resource(Some(res)));
        }
        for sl in rl
            .get("scopeLogs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let mut scope_body = Vec::new();
            if let Some(sc) = sl.get("scope") {
                message(&mut scope_body, 1, &scope(Some(sc)));
            }
            for rec in sl
                .get("logRecords")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                message(&mut scope_body, 2, &log_record(rec));
            }
            message(&mut body, 2, &scope_body);
        }
        message(&mut out, 1, &body);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encodes_trace_and_log_requests() {
        let traces_json = json!({
            "resourceSpans": [{
                "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "test"}}]},
                "scopeSpans": [{
                    "scope": {"name": "jackline-gateway", "version": "1"},
                    "spans": [{
                        "traceId": "0102030405060708090a0b0c0d0e0f10",
                        "spanId": "0102030405060708",
                        "name": "model responses",
                        "kind": 3,
                        "startTimeUnixNano": "1700000000000000000",
                        "endTimeUnixNano": "1700000000001000000",
                        "attributes": [{"key": "openinference.span.kind", "value": {"stringValue": "LLM"}}],
                        "events": [{"timeUnixNano": "1700000000000500000", "name": "tool.call",
                                    "attributes": [{"key": "jackline.tool_blocked", "value": {"boolValue": true}}]}],
                        "status": {"code": 2, "message": "blocked"}
                    }]
                }]
            }]
        });
        let out = traces(&traces_json);
        assert!(out
            .windows(b"model responses".len())
            .any(|w| w == b"model responses"));
        assert!(out
            .windows(b"openinference.".len())
            .any(|w| w == b"openinference."));
        let logs_json = json!({
            "resourceLogs": [{
                "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "test"}}]},
                "scopeLogs": [{
                    "scope": {"name": "jackline-gateway"},
                    "logRecords": [{"timeUnixNano": "1700000000000000000", "severityNumber": 9,
                                    "severityText": "INFO", "body": {"stringValue": "hello"},
                                    "traceId": "0102030405060708090a0b0c0d0e0f10",
                                    "spanId": "0102030405060708",
                                    "observedTimeUnixNano": "1700000000000000000"}]
                }]
            }]
        });
        let out = logs(&logs_json);
        assert!(out.windows(5).any(|w| w == b"hello"));
    }
}
