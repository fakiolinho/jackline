//! The Jackline gateway: the kernel's budgets and journal as an HTTP server in
//! front of model providers, so any agent can use them by changing a base URL.
//! See `docs/spec/gateway.md`.

#![forbid(unsafe_code)]

use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// Serialize a value as a JSON response without enabling axum's `json` feature.
/// That feature turns on `serde_json`'s `raw_value`, which makes `Value`
/// misread ordinary objects containing its reserved key.
pub fn json_response<T: Serialize>(value: T) -> Response {
    match serde_json::to_vec(&value) {
        Ok(body) => {
            let mut response = Response::new(Body::from(body));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            response
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub mod alerts;
pub mod anchor;
pub mod approvals;
pub mod audit;
pub mod brake;
pub mod budget;
pub mod budget_postgres;
pub mod budget_redis;
pub mod config;
pub mod control;
pub mod delegation_ledger;
pub mod describe;
pub mod egress;
pub mod estimate;
pub mod eventstream;
pub mod evidence;
pub mod extract;
pub mod federation;
pub mod journal;
pub mod metrics;
pub mod oidc;
pub mod otel;
pub mod otlp_proto;
pub mod policy;
pub mod policy_bundle;
pub mod policy_diff;
pub mod policy_simulate;
pub mod policy_store;
pub mod proxy;
pub mod redact;
pub mod refusal;
pub mod replay;
pub mod report;
pub mod scope;
pub mod secrets;
pub mod server;
pub mod shell;
pub mod sigv4;
pub mod toolgate;
pub mod trace;
