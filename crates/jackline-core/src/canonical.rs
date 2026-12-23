//! Canonical encoding and digests.
//!
//! Every value Jackline hashes (effect payloads, journal entries) is first
//! encoded as deterministic CBOR (RFC 8949, section 4.2.1), so the same data
//! always produces the same bytes, in any language.
//!
//! Jackline's canonical form differs from RFC 8949's "preferred serialization"
//! in one documented way: every non-integer number is encoded as a 64-bit float,
//! never shortened. This keeps encoders in other languages trivial.

use serde_json::Value;

/// A 32-byte BLAKE3 digest.
pub type Digest = [u8; 32];

/// Encode a JSON-like value as canonical CBOR.
pub fn encode(value: &Value) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    write_value(&mut out, value);
    out
}

/// BLAKE3 digest of a value's canonical encoding.
pub fn digest(value: &Value) -> Digest {
    *blake3::hash(&encode(value)).as_bytes()
}

/// Lowercase hex encoding of a digest.
pub fn hex(d: &Digest) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn write_head(out: &mut Vec<u8>, major: u8, arg: u64) {
    let m = major << 5;
    if arg < 24 {
        out.push(m | arg as u8);
    } else if arg <= u8::MAX as u64 {
        out.push(m | 24);
        out.push(arg as u8);
    } else if arg <= u16::MAX as u64 {
        out.push(m | 25);
        out.extend_from_slice(&(arg as u16).to_be_bytes());
    } else if arg <= u32::MAX as u64 {
        out.push(m | 26);
        out.extend_from_slice(&(arg as u32).to_be_bytes());
    } else {
        out.push(m | 27);
        out.extend_from_slice(&arg.to_be_bytes());
    }
}

fn write_value(out: &mut Vec<u8>, value: &Value) {
    match value {
        Value::Null => out.push(0xf6),
        Value::Bool(false) => out.push(0xf4),
        Value::Bool(true) => out.push(0xf5),
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                write_head(out, 0, u);
            } else if let Some(i) = n.as_i64() {
                // Negative integer: major type 1 encodes -1 - n.
                write_head(out, 1, (-1 - i) as u64);
            } else {
                let f = n.as_f64().unwrap_or(f64::NAN);
                out.push(0xfb);
                out.extend_from_slice(&f.to_be_bytes());
            }
        }
        Value::String(s) => {
            write_head(out, 3, s.len() as u64);
            out.extend_from_slice(s.as_bytes());
        }
        Value::Array(items) => {
            write_head(out, 4, items.len() as u64);
            for item in items {
                write_value(out, item);
            }
        }
        Value::Object(map) => {
            // RFC 8949 4.2.1: sort entries by the bytewise order of their encoded keys.
            let mut entries: Vec<(Vec<u8>, &Value)> = map
                .iter()
                .map(|(k, v)| {
                    let mut key = Vec::with_capacity(k.len() + 2);
                    write_value(&mut key, &Value::String(k.clone()));
                    (key, v)
                })
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            write_head(out, 5, entries.len() as u64);
            for (key, v) in entries {
                out.extend_from_slice(&key);
                write_value(out, v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn h(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn integers_use_shortest_heads() {
        assert_eq!(h(&encode(&json!(0))), "00");
        assert_eq!(h(&encode(&json!(23))), "17");
        assert_eq!(h(&encode(&json!(24))), "1818");
        assert_eq!(h(&encode(&json!(1000))), "1903e8");
        assert_eq!(h(&encode(&json!(-1))), "20");
        assert_eq!(h(&encode(&json!(-1000))), "3903e7");
    }

    #[test]
    fn rfc_8949_example() {
        // {"a": 1, "b": [2, 3]} from RFC 8949 appendix A.
        assert_eq!(
            h(&encode(&json!({"b": [2, 3], "a": 1}))),
            "a26161016162820203"
        );
    }

    #[test]
    fn map_keys_sorted_by_encoded_bytes_shorter_first() {
        // "b" (61 62) sorts before "aa" (62 61 61) because its length prefix is smaller.
        assert_eq!(h(&encode(&json!({"aa": 1, "b": 2}))), "a261620262616101");
    }

    #[test]
    fn floats_are_always_64_bit() {
        assert_eq!(h(&encode(&json!(1.5))), "fb3ff8000000000000");
    }

    #[test]
    fn reserved_serde_json_key_round_trips() {
        let value: Value =
            serde_json::from_str(r#"{"z":[],"$serde_json::private::RawValue":[]}"#).unwrap();
        let text = serde_json::to_string(&value).unwrap();
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(digest(&value), digest(&back));
    }

    #[test]
    fn key_order_does_not_change_digest() {
        let a: Value = serde_json::from_str(r#"{"x": 1, "y": {"b": true, "a": null}}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"y": {"a": null, "b": true}, "x": 1}"#).unwrap();
        assert_eq!(digest(&a), digest(&b));
    }
}
