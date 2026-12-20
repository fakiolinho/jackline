//! AWS Signature Version 4 for Bedrock upstream calls.
//!
//! Clients authenticate to the gateway with a gateway key (Bearer or the
//! access-key position of a SigV4 header). The gateway drops that signature,
//! optionally rewrites the body to add an output cap or a refusal, and signs
//! the upstream request with its own AWS credentials.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

pub struct Credentials<'a> {
    pub access_key: &'a str,
    pub secret_key: &'a str,
    pub session_token: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    pub x_amz_date: String,
    pub authorization: String,
    pub x_amz_security_token: Option<String>,
}

/// The SigV4 headers for a POST of `body` to `url`. `now_secs` is Unix time.
pub fn sign_post(
    url: &str,
    body: &[u8],
    region: &str,
    service: &str,
    creds: &Credentials<'_>,
    now_secs: u64,
) -> Result<SignedHeaders, String> {
    let parsed = reqwest::Url::parse(url).map_err(|e| format!("bad upstream URL: {e}"))?;
    let host = match parsed.port() {
        Some(p) => format!("{}:{p}", parsed.host_str().unwrap_or("")),
        None => parsed.host_str().unwrap_or("").to_string(),
    };
    let mut path = parsed.path().to_string();
    if path.is_empty() {
        path.push('/');
    }
    let query = canonical_query(parsed.query().unwrap_or(""));
    let (amz_date, date) = amz_dates(now_secs);
    let mut headers: Vec<(String, String)> = vec![
        ("content-type".into(), "application/json".into()),
        ("host".into(), host),
        ("x-amz-date".into(), amz_date.clone()),
    ];
    if let Some(token) = creds.session_token.filter(|t| !t.is_empty()) {
        headers.push(("x-amz-security-token".into(), token.to_string()));
    }
    headers.sort_by(|a, b| a.0.cmp(&b.0));
    let signed_names = headers
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_headers = headers
        .iter()
        .map(|(k, v)| format!("{k}:{}\n", v.trim()))
        .collect::<String>();
    let payload_hash = sha256_hex(body);
    let canonical_request =
        format!("POST\n{path}\n{query}\n{canonical_headers}\n{signed_names}\n{payload_hash}");
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let k_date = hmac(
        format!("AWS4{}", creds.secret_key).as_bytes(),
        date.as_bytes(),
    )?;
    let k_region = hmac(&k_date, region.as_bytes())?;
    let k_service = hmac(&k_region, service.as_bytes())?;
    let k_signing = hmac(&k_service, b"aws4_request")?;
    let signature = hex::encode(hmac(&k_signing, string_to_sign.as_bytes())?);
    Ok(SignedHeaders {
        x_amz_date: amz_date,
        authorization: format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_names}, Signature={signature}",
            creds.access_key
        ),
        x_amz_security_token: creds
            .session_token
            .filter(|t| !t.is_empty())
            .map(str::to_string),
    })
}

fn canonical_query(query: &str) -> String {
    if query.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<&str> = query.split('&').filter(|s| !s.is_empty()).collect();
    pairs.sort_unstable();
    pairs.join("&")
}

fn hmac(key: &[u8], data: &[u8]) -> Result<Vec<u8>, String> {
    let mut mac = HmacSha256::new_from_slice(key).map_err(|e| e.to_string())?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// `(YYYYMMDDTHHMMSSZ, YYYYMMDD)` for Unix seconds.
fn amz_dates(secs: u64) -> (String, String) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    let date = format!("{y:04}{m:02}{d:02}");
    let stamp = format!(
        "{date}T{:02}{:02}{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    );
    (stamp, date)
}

/// Howard Hinnant's days-from-civil inverse.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_utc() {
        assert_eq!(amz_dates(0), ("19700101T000000Z".into(), "19700101".into()));
        assert_eq!(
            amz_dates(1_700_000_000),
            ("20231114T221320Z".into(), "20231114".into())
        );
    }

    #[test]
    fn known_aws_sigv4_example() {
        // AWS's published GET example uses GET; this checks the signing
        // pipeline's deterministic pieces through a POST shape.
        let h = sign_post(
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/a%3Ab/converse",
            b"{}",
            "us-east-1",
            "bedrock",
            &Credentials {
                access_key: "AKIDEXAMPLE",
                secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
                session_token: None,
            },
            1_369_353_259,
        )
        .unwrap();
        assert_eq!(h.x_amz_date, "20130523T235419Z");
        assert_eq!(
            h.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20130523/us-east-1/bedrock/aws4_request, SignedHeaders=content-type;host;x-amz-date, Signature=830daf8e4b149eb5f85208d56c9154180b434b8ef288fbe4c6694bb9f6c3d6c0"
        );
    }
}
