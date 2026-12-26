//! Shared JSON <-> kernel conversion helpers for the Python and Node bindings.
//!
//! Both FFI crates convert the same option objects and kernel values. Keeping
//! the conversion and validation rules here avoids drift between the two
//! bindings while leaving the FFI layer itself thin.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;

use jackline_core::entry::{BudgetConfig, CostVector, Limits, Refusal};
use jackline_core::kernel::{AccountStatus, ArgSource, CostRequest, InputRef};
use jackline_core::pricing::{Price, PriceBook, Usage};
use serde_json::{json, Value};

/// Whether a conversion problem is a value error or a wrong JSON type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindErrorKind {
    Value,
    Type,
}

/// A binding-facing validation error. Hosts map this to their native error
/// class (`ValueError`/`TypeError` in Python, `JACKLINE_INVALID` in Node.js).
#[derive(Debug, Clone)]
pub struct BindError {
    pub message: String,
    pub kind: BindErrorKind,
}

impl BindError {
    pub fn value(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: BindErrorKind::Value,
        }
    }

    pub fn type_error(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: BindErrorKind::Type,
        }
    }
}

impl fmt::Display for BindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BindError {}

pub type Result<T> = std::result::Result<T, BindError>;

/// A kernel refusal with its model-facing message attached.
pub fn refusal_json(r: &Refusal) -> Value {
    let mut v = serde_json::to_value(r).expect("refusals serialize");
    v["model_message"] = Value::String(jackline_core::kernel::model_message(&r.code).into());
    v
}

pub fn opt_u64(v: &Value, key: &str) -> Result<Option<u64>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(x) => x
            .as_u64()
            .map(Some)
            .ok_or_else(|| BindError::value(format!("`{key}` must be a non-negative integer"))),
    }
}

pub fn budget_from_json(v: &Value) -> Result<BudgetConfig> {
    Ok(BudgetConfig {
        limits: Limits {
            usd_micros: opt_u64(v, "usd_micros")?,
            input_tokens: opt_u64(v, "input_tokens")?,
            output_tokens: opt_u64(v, "output_tokens")?,
            steps: opt_u64(v, "steps")?,
        },
        deadline_ms: opt_u64(v, "deadline_ms")?,
        max_call_input_tokens: opt_u64(v, "max_call_input_tokens")?,
        max_tool_result_tokens: opt_u64(v, "max_tool_result_tokens")?,
        max_approvals: opt_u64(v, "max_approvals")?,
        approval_ttl_ms: opt_u64(v, "approval_ttl_ms")?,
    })
}

/// `{model: {"input": $/MTok, "output": $/MTok, "cache_write"?: ..., "cache_read"?: ...}}`
pub fn prices_from_json(v: &Value) -> Result<PriceBook> {
    let mut book = PriceBook::default();
    let Value::Object(map) = v else {
        return Err(BindError::type_error("prices must be an object"));
    };
    let micro = |v: &Value, key: &str| -> Result<Option<u64>> {
        match v.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(x) => x
                .as_f64()
                .filter(|f| *f >= 0.0)
                .map(|f| Some((f * 1e6).round() as u64))
                .ok_or_else(|| {
                    BindError::value(format!(
                        "price `{key}` must be a non-negative number of dollars per million tokens"
                    ))
                }),
        }
    };
    for (model, p) in map {
        let input = micro(p, "input")?
            .ok_or_else(|| BindError::value(format!("price for `{model}` needs `input`")))?;
        let output = micro(p, "output")?
            .ok_or_else(|| BindError::value(format!("price for `{model}` needs `output`")))?;
        book.overrides.insert(
            model.clone(),
            Price {
                input,
                output,
                cache_write: micro(p, "cache_write")?.unwrap_or(input / 4 * 5),
                cache_write_1h: Some(
                    micro(p, "cache_write_1h")?.unwrap_or(input.saturating_mul(2)),
                ),
                cache_read: micro(p, "cache_read")?.unwrap_or(input / 10),
                long_context: None,
            },
        );
    }
    Ok(book)
}

pub fn cost_from_json(v: &Value) -> Result<CostRequest> {
    Ok(CostRequest {
        model: v.get("model").and_then(|m| m.as_str()).map(str::to_owned),
        input_tokens: opt_u64(v, "input_tokens")?.unwrap_or(0),
        output_tokens: opt_u64(v, "output_tokens")?.unwrap_or(0),
        usd_micros: opt_u64(v, "usd_micros")?.unwrap_or(0),
        fallback: v.get("fallback").and_then(|f| f.as_bool()).unwrap_or(false),
    })
}

pub fn usage_from_json(v: &Value) -> Result<Option<(Usage, Option<String>)>> {
    if v.is_null() {
        return Ok(None);
    }
    let usage = Usage {
        input_tokens: opt_u64(v, "input_tokens")?.unwrap_or(0),
        output_tokens: opt_u64(v, "output_tokens")?.unwrap_or(0),
        cache_write_tokens: opt_u64(v, "cache_write_tokens")?.unwrap_or(0),
        cache_write_1h_tokens: opt_u64(v, "cache_write_1h_tokens")?.unwrap_or(0),
        cache_read_tokens: opt_u64(v, "cache_read_tokens")?.unwrap_or(0),
    };
    Ok(Some((
        usage,
        v.get("served_model")
            .and_then(|m| m.as_str())
            .map(str::to_owned),
    )))
}

pub fn from_json<T: serde::de::DeserializeOwned>(v: Value, what: &str) -> Result<T> {
    serde_json::from_value(v).map_err(|e| BindError::value(format!("invalid {what}: {e}")))
}

/// `[value_id, field or null]`
pub fn input_ref(v: &Value) -> Result<InputRef> {
    let bad = || BindError::value("a handle reference is [value_id, field or null]");
    let arr = v.as_array().ok_or_else(bad)?;
    let value_id = arr
        .first()
        .and_then(|x| {
            x.as_u64().or_else(|| {
                x.as_f64()
                    .filter(|f| f.fract() == 0.0 && *f >= 0.0)
                    .map(|f| f as u64)
            })
        })
        .ok_or_else(bad)?;
    let field = arr.get(1).and_then(|f| f.as_str()).map(str::to_owned);
    Ok(InputRef { value_id, field })
}

pub fn input_refs(v: &Value) -> Result<Vec<InputRef>> {
    v.as_array()
        .map(|a| a.iter().map(input_ref).collect())
        .unwrap_or_else(|| Ok(vec![]))
}

/// `{arg: {"bare": ref or null, "nested": [ref, ...]}}`
pub fn arg_sources_from_json(v: &Value) -> Result<BTreeMap<String, ArgSource>> {
    let mut out = BTreeMap::new();
    let Some(map) = v.as_object() else {
        return Ok(out);
    };
    for (name, src) in map {
        let bare = match src.get("bare") {
            None | Some(Value::Null) => None,
            Some(r) => Some(input_ref(r)?),
        };
        let nested = src
            .get("nested")
            .map(input_refs)
            .transpose()?
            .unwrap_or_default();
        out.insert(name.clone(), ArgSource { bare, nested });
    }
    Ok(out)
}

pub fn cost_json(c: &CostVector) -> Value {
    json!({"usd_micros": c.usd_micros, "input_tokens": c.input_tokens, "output_tokens": c.output_tokens, "steps": c.steps})
}

pub fn status_json(s: &AccountStatus) -> Value {
    let [usd, input, output, steps] = s.remaining;
    json!({
        "remaining": {"usd_micros": usd, "input_tokens": input, "output_tokens": output, "steps": steps},
        "spent": cost_json(&s.spent),
        "deadline_ms": s.deadline_ms,
        "context": serde_json::to_value(&s.context).expect("labels serialize"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

    #[test]
    fn budget_and_prices_validate_shapes() {
        let budget = budget_from_json(&json!({"usd_micros": 5, "steps": 2})).unwrap();
        assert_eq!(budget.limits.usd_micros, Some(5));
        assert_eq!(budget.limits.steps, Some(2));
        assert!(budget_from_json(&json!({"usd_micros": -1})).is_err());
        let book = prices_from_json(&json!({"m": {"input": 4.0, "output": 10.0}})).unwrap();
        let p = &book.overrides["m"];
        assert_eq!(p.input, 4_000_000);
        assert_eq!(p.output, 10_000_000);
        assert_eq!(p.cache_write, 5_000_000);
        assert_eq!(p.cache_read, 400_000);
        assert_eq!(
            prices_from_json(&json!([])).unwrap_err().kind,
            BindErrorKind::Type
        );
        assert!(prices_from_json(&json!({"m": {"input": 1}})).is_err());
    }

    #[test]
    fn input_refs_accept_both_integer_json_numbers() {
        let refs = input_refs(&json!([[1, null], [2.0, "a"]])).unwrap();
        assert_eq!(refs[0].value_id, 1);
        assert_eq!(refs[1].value_id, 2);
        assert_eq!(refs[1].field.as_deref(), Some("a"));
        assert!(input_ref(&json!([])).is_err());
        let map: Map<String, Value> = serde_json::from_value(json!({
            "x": {"bare": [1, null], "nested": [[2, "f"]]}
        }))
        .unwrap();
        let sources = arg_sources_from_json(&Value::Object(map)).unwrap();
        assert_eq!(sources["x"].bare.as_ref().unwrap().value_id, 1);
        assert_eq!(sources["x"].nested[0].field.as_deref(), Some("f"));
    }
}
