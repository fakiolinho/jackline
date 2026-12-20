//! AWS event-stream framing, used by Bedrock's ConverseStream and
//! InvokeModelWithResponseStream APIs.
//!
//! A message is: total length (u32 BE), headers length (u32 BE), prelude CRC
//! (u32 BE), headers, payload, message CRC (u32 BE). Each header is a byte
//! length and name, a value type, and (for strings) a u16 length and value.

use serde_json::{json, Value};

/// One complete AWS event-stream message.
#[derive(Debug, Clone)]
pub struct Frame {
    pub headers: Vec<(String, String)>,
    pub payload: Vec<u8>,
    /// The exact bytes of the message, including its CRCs.
    pub raw: Vec<u8>,
}

impl Frame {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub fn event_type(&self) -> Option<&str> {
        self.header(":event-type")
    }

    pub fn message_type(&self) -> &str {
        self.header(":message-type").unwrap_or("event")
    }

    pub fn json(&self) -> Option<Value> {
        serde_json::from_slice(&self.payload).ok()
    }
}

/// Parse one complete frame from the front of `buf`. `None` means more bytes
/// are needed. `Some(Err)` means the framing is invalid.
pub fn parse_one(buf: &[u8]) -> Option<Result<(Frame, usize), String>> {
    if buf.len() < 12 {
        return None;
    }
    let total = u32::from_be_bytes(buf[0..4].try_into().ok()?) as usize;
    let headers_len = u32::from_be_bytes(buf[4..8].try_into().ok()?) as usize;
    if !(16..=64 * 1024 * 1024).contains(&total) {
        return Some(Err(format!(
            "invalid AWS event-stream message length {total}"
        )));
    }
    if buf.len() < total {
        return None;
    }
    let prelude_crc = u32::from_be_bytes(buf[8..12].try_into().ok()?);
    let expected_prelude = crc32(&buf[0..8]);
    if prelude_crc != expected_prelude {
        return Some(Err("AWS event-stream prelude CRC mismatch".into()));
    }
    let message_crc = u32::from_be_bytes(buf[total - 4..total].try_into().ok()?);
    if message_crc != crc32(&buf[0..total - 4]) {
        return Some(Err("AWS event-stream message CRC mismatch".into()));
    }
    let headers_start = 12;
    let headers_end = headers_start + headers_len;
    if headers_end > total - 4 {
        return Some(Err("AWS event-stream headers overflow the message".into()));
    }
    let mut headers = Vec::new();
    let mut i = headers_start;
    while i < headers_end {
        let name_len = buf[i] as usize;
        i += 1;
        if i + name_len + 1 > headers_end {
            return Some(Err("truncated AWS event-stream header name".into()));
        }
        let name = String::from_utf8_lossy(&buf[i..i + name_len]).to_string();
        i += name_len;
        let ty = buf[i];
        i += 1;
        let value = match ty {
            0 => {
                if i + 2 > headers_end {
                    return Some(Err("truncated AWS event-stream bool header".into()));
                }
                i += 2;
                String::new()
            }
            1 => {
                if i + 1 > headers_end {
                    return Some(Err("truncated AWS event-stream byte header".into()));
                }
                let v = buf[i];
                i += 1;
                v.to_string()
            }
            2 => {
                if i + 2 > headers_end {
                    return Some(Err("truncated AWS event-stream short header".into()));
                }
                let v = i16::from_be_bytes(buf[i..i + 2].try_into().ok()?);
                i += 2;
                v.to_string()
            }
            3 => {
                if i + 4 > headers_end {
                    return Some(Err("truncated AWS event-stream int header".into()));
                }
                let v = i32::from_be_bytes(buf[i..i + 4].try_into().ok()?);
                i += 4;
                v.to_string()
            }
            4 => {
                if i + 8 > headers_end {
                    return Some(Err("truncated AWS event-stream long header".into()));
                }
                let v = i64::from_be_bytes(buf[i..i + 8].try_into().ok()?);
                i += 8;
                v.to_string()
            }
            5 => {
                if i + 8 > headers_end {
                    return Some(Err("truncated AWS event-stream double header".into()));
                }
                let v = f64::from_be_bytes(buf[i..i + 8].try_into().ok()?);
                i += 8;
                v.to_string()
            }
            6 | 7 => {
                if i + 2 > headers_end {
                    return Some(Err("truncated AWS event-stream string header".into()));
                }
                let len = u16::from_be_bytes(buf[i..i + 2].try_into().ok()?) as usize;
                i += 2;
                if i + len > headers_end {
                    return Some(Err("truncated AWS event-stream string value".into()));
                }
                let v = String::from_utf8_lossy(&buf[i..i + len]).to_string();
                i += len;
                v
            }
            8 => {
                if i + 16 > headers_end {
                    return Some(Err("truncated AWS event-stream timestamp header".into()));
                }
                i += 16;
                String::new()
            }
            9 => {
                if i + 16 > headers_end {
                    return Some(Err("truncated AWS event-stream UUID header".into()));
                }
                i += 16;
                String::new()
            }
            other => {
                return Some(Err(format!("unknown AWS event-stream header type {other}")));
            }
        };
        headers.push((name, value));
    }
    let payload = buf[headers_end..total - 4].to_vec();
    Some(Ok((
        Frame {
            headers,
            payload,
            raw: buf[..total].to_vec(),
        },
        total,
    )))
}

/// Split every complete frame from `buf`, leaving any partial frame at the end.
pub fn parse_frames(buf: &mut Vec<u8>) -> Result<Vec<Frame>, String> {
    let mut frames = Vec::new();
    loop {
        match parse_one(buf) {
            None => break,
            Some(Err(e)) => return Err(e),
            Some(Ok((frame, used))) => {
                buf.drain(..used);
                frames.push(frame);
            }
        }
    }
    Ok(frames)
}

/// Encode one AWS event-stream message with JSON payload.
pub fn encode(event_type: &str, payload: &Value) -> Vec<u8> {
    encode_bytes(
        event_type,
        "application/json",
        "event",
        payload.to_string().as_bytes(),
    )
}

/// Encode an exception/error frame in the AWS event-stream format.
pub fn encode_error(error_type: &str, message: &str) -> Vec<u8> {
    let payload = json!({"message": message, "__type": error_type}).to_string();
    let headers = vec![
        (":event-type".to_string(), "error".to_string()),
        (":content-type".to_string(), "application/json".to_string()),
        (":message-type".to_string(), "exception".to_string()),
        (":exception-type".to_string(), error_type.to_string()),
    ];
    encode_with_headers(&headers, payload.as_bytes())
}

pub fn encode_bytes(
    event_type: &str,
    content_type: &str,
    message_type: &str,
    payload: &[u8],
) -> Vec<u8> {
    let headers = vec![
        (":event-type".to_string(), event_type.to_string()),
        (":content-type".to_string(), content_type.to_string()),
        (":message-type".to_string(), message_type.to_string()),
    ];
    encode_with_headers(&headers, payload)
}

fn encode_with_headers(headers: &[(String, String)], payload: &[u8]) -> Vec<u8> {
    let mut h = Vec::new();
    for (name, value) in headers {
        let nb = name.as_bytes();
        let vb = value.as_bytes();
        h.push(nb.len() as u8);
        h.extend_from_slice(nb);
        h.push(7); // string
        h.extend_from_slice(&(vb.len() as u16).to_be_bytes());
        h.extend_from_slice(vb);
    }
    let total = 12 + h.len() + payload.len() + 4;
    let mut msg = Vec::with_capacity(total);
    msg.extend_from_slice(&(total as u32).to_be_bytes());
    msg.extend_from_slice(&(h.len() as u32).to_be_bytes());
    let prelude_crc = crc32(&msg[0..8]);
    msg.extend_from_slice(&prelude_crc.to_be_bytes());
    msg.extend_from_slice(&h);
    msg.extend_from_slice(payload);
    let message_crc = crc32(&msg);
    msg.extend_from_slice(&message_crc.to_be_bytes());
    msg
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_stay_raw() {
        let bytes = encode("messageStart", &json!({"role": "assistant"}));
        let mut buf = bytes.clone();
        buf.extend_from_slice(&encode(
            "contentBlockDelta",
            &json!({"delta": {"text": "hi"}}),
        ));
        let frames = parse_frames(&mut buf).unwrap();
        assert_eq!(frames.len(), 2);
        assert!(buf.is_empty());
        assert_eq!(frames[0].event_type(), Some("messageStart"));
        assert_eq!(frames[0].raw, bytes);
        assert_eq!(frames[1].json().unwrap()["delta"]["text"], "hi");
    }

    #[test]
    fn partial_frames_wait_for_more_bytes() {
        let bytes = encode("metadata", &json!({"usage": {"inputTokens": 1}}));
        let mut buf = bytes[..10].to_vec();
        assert!(parse_frames(&mut buf).unwrap().is_empty());
        buf.extend_from_slice(&bytes[10..]);
        assert_eq!(parse_frames(&mut buf).unwrap().len(), 1);
    }

    #[test]
    fn crc_errors_are_reported() {
        let mut bytes = encode("messageStop", &json!({"stopReason": "end_turn"}));
        bytes[12] ^= 0xff;
        assert!(parse_one(&bytes).unwrap().is_err());
    }
}
