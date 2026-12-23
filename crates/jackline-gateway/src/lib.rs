//! The Jackline gateway: the kernel's budgets and journal as an HTTP server in
//! front of model providers, so any agent can use them by changing a base URL.
//! See `docs/spec/gateway.md`.

pub mod approvals;
pub mod brake;
pub mod budget;
pub mod budget_postgres;
pub mod budget_redis;
pub mod config;
pub mod control;
pub mod describe;
pub mod egress;
pub mod estimate;
pub mod eventstream;
pub mod evidence;
pub mod federation;
pub mod journal;
pub mod metrics;
pub mod otel;
pub mod otlp_proto;
pub mod policy;
pub mod proxy;
pub mod redact;
pub mod refusal;
pub mod replay;
pub mod report;
pub mod scope;
pub mod server;
pub mod shell;
pub mod sigv4;
pub mod toolgate;
pub mod trace;
