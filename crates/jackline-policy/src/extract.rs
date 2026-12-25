//! W6: schemas for quarantined extraction.
//!
//! A tool-less model turns untrusted text into fields validated against a
//! JSON schema. Constrained fields (booleans, bounded numbers, enums and
//! pattern-matching IDs) get `untrusted_typed`; free text stays `untrusted`.
//!
//! This module is shared by the gateway's `/jackline/v1/extract` route and the
//! library's `extract` effect so both classify and validate the same way.

use std::collections::{BTreeMap, HashMap};

use regex::Regex;
use serde_json::{json, Map, Value};

use crate::label::Integrity;

const MAX_DEPTH: usize = 16;
const MAX_FIELDS: usize = 100;
const MAX_SCHEMA_NODES: usize = 2000;
const MAX_PATTERN_LEN: usize = 256;
const MAX_VALIDATION_STEPS: usize = 50_000;

/// The string form of an integrity, for JSON and gateway labels.
pub fn integrity_name(integrity: Integrity) -> &'static str {
    match integrity {
        Integrity::Untrusted => "untrusted",
        Integrity::UntrustedTyped => "untrusted_typed",
        Integrity::Trusted => "trusted",
    }
}

/// A validated extraction schema, and the label each top-level field gets.
#[derive(Debug, Clone)]
pub struct ExtractionSchema {
    schema: Value,
    fields: Vec<(String, Integrity)>,
}

impl ExtractionSchema {
    pub fn new(schema: &Value) -> Result<Self, String> {
        let obj = schema.as_object().ok_or("schema must be a JSON object")?;
        if let Some(ty) = obj.get("type") {
            if ty.as_str() != Some("object") {
                return Err("schema type must be \"object\"".into());
            }
        }
        let properties = obj
            .get("properties")
            .and_then(Value::as_object)
            .ok_or("schema must have an object `properties` map")?;
        if properties.len() > MAX_FIELDS {
            return Err(format!("schema has more than {MAX_FIELDS} fields"));
        }
        if properties.is_empty() {
            return Err("schema must declare at least one field".into());
        }
        let mut nodes = 0usize;
        check_schema(schema, schema, 0, &mut nodes)?;
        let mut fields = Vec::new();
        for (name, prop) in properties {
            if name.is_empty() || name.chars().count() > 128 {
                return Err("schema field names must be 1 to 128 characters".into());
            }
            if name.chars().any(char::is_control) {
                return Err("schema field names must not contain control characters".into());
            }
            fields.push((name.clone(), field_integrity(prop, schema, 0)));
        }
        Ok(ExtractionSchema {
            schema: schema.clone(),
            fields,
        })
    }

    pub fn schema(&self) -> &Value {
        &self.schema
    }

    /// The integrity of each declared top-level field.
    pub fn field_integrities(&self) -> &[(String, Integrity)] {
        &self.fields
    }

    pub fn labels(&self) -> BTreeMap<&str, Integrity> {
        self.fields
            .iter()
            .map(|(name, integrity)| (name.as_str(), *integrity))
            .collect()
    }

    pub fn typed_fields(&self) -> Vec<&str> {
        self.fields
            .iter()
            .filter(|(_, integrity)| *integrity == Integrity::UntrustedTyped)
            .map(|(name, _)| name.as_str())
            .collect()
    }

    pub fn untyped_fields(&self) -> Vec<&str> {
        self.fields
            .iter()
            .filter(|(_, integrity)| *integrity == Integrity::Untrusted)
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// `{field: label}` for every declared field.
    pub fn labels_json(&self) -> Value {
        let mut map = Map::new();
        for (name, integrity) in &self.fields {
            map.insert(name.clone(), json!(integrity_name(*integrity)));
        }
        Value::Object(map)
    }

    /// The label for the whole result: `untrusted_typed` only when every
    /// declared field is constrained, otherwise `untrusted`.
    pub fn overall_integrity(&self) -> Integrity {
        if self
            .fields
            .iter()
            .all(|(_, integrity)| *integrity == Integrity::UntrustedTyped)
        {
            Integrity::UntrustedTyped
        } else {
            Integrity::Untrusted
        }
    }

    pub fn overall_label(&self) -> &'static str {
        integrity_name(self.overall_integrity())
    }

    /// Validate a model result against the schema and keep only declared
    /// top-level fields.
    pub fn validate(&self, value: &Value) -> Result<Value, String> {
        let obj = value
            .as_object()
            .ok_or("extraction result must be a JSON object")?;
        let schema = self.schema.as_object().expect("schema validated in new");
        let properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .expect("properties validated in new");
        if let Some(extra) = obj.keys().find(|k| !properties.contains_key(*k)) {
            return Err(format!("unexpected field `{extra}`"));
        }
        let mut steps = 0usize;
        let mut regexes = HashMap::new();
        validate_value(
            &self.schema,
            value,
            &self.schema,
            "$",
            0,
            &mut steps,
            &mut regexes,
        )?;
        let mut fields = Map::new();
        for name in properties.keys() {
            if let Some(v) = obj.get(name) {
                fields.insert(name.clone(), v.clone());
            }
        }
        Ok(Value::Object(fields))
    }
}

fn declared_types(obj: &Map<String, Value>) -> Option<Vec<&str>> {
    match obj.get("type") {
        None => None,
        Some(Value::String(s)) if allowed_type(s) => Some(vec![s.as_str()]),
        Some(Value::Array(a)) => {
            let mut out = Vec::new();
            for t in a {
                let s = t.as_str()?;
                if !allowed_type(s) {
                    return None;
                }
                out.push(s);
            }
            if out.is_empty() {
                None
            } else {
                Some(out)
            }
        }
        _ => None,
    }
}

fn is_primitive(v: &Value) -> bool {
    matches!(
        v,
        Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null
    )
}

fn matches_type(ty: &str, value: &Value) -> bool {
    match ty {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64()
                || value.is_u64()
                || value
                    .as_f64()
                    .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
        }
        _ => false,
    }
}

fn resolve_ref<'a>(node: &'a Value, root: &'a Value, depth: usize) -> Option<&'a Value> {
    if depth > MAX_DEPTH {
        return None;
    }
    let obj = node.as_object()?;
    let Some(r) = obj.get("$ref") else {
        return Some(node);
    };
    let r = r.as_str()?;
    let rest = r
        .strip_prefix("#/$defs/")
        .or_else(|| r.strip_prefix("#/definitions/"))?;
    let target = root
        .get("$defs")
        .or_else(|| root.get("definitions"))
        .and_then(|defs| defs.get(rest))?;
    resolve_ref(target, root, depth + 1)
}

fn field_integrity(prop: &Value, root: &Value, depth: usize) -> Integrity {
    if depth > MAX_DEPTH {
        return Integrity::Untrusted;
    }
    let Some(node) = resolve_ref(prop, root, depth) else {
        return Integrity::Untrusted;
    };
    let Some(obj) = node.as_object() else {
        return Integrity::Untrusted;
    };
    let types = declared_types(obj);
    let type_matches = |value: &Value| match &types {
        Some(types) => types.iter().any(|t| matches_type(t, value)),
        None => true,
    };
    if let Some(values) = obj.get("enum").and_then(Value::as_array) {
        if !values.is_empty() && values.iter().all(|v| is_primitive(v) && type_matches(v)) {
            return Integrity::UntrustedTyped;
        }
    }
    if let Some(constant) = obj.get("const") {
        if is_primitive(constant) && type_matches(constant) {
            return Integrity::UntrustedTyped;
        }
    }
    let Some(types) = types else {
        return Integrity::Untrusted;
    };
    if types.len() == 1 {
        match types[0] {
            "boolean" => return Integrity::UntrustedTyped,
            "integer" | "number" => {
                let low = obj
                    .get("minimum")
                    .or_else(|| obj.get("exclusiveMinimum"))
                    .and_then(Value::as_f64)
                    .is_some();
                let high = obj
                    .get("maximum")
                    .or_else(|| obj.get("exclusiveMaximum"))
                    .and_then(Value::as_f64)
                    .is_some();
                let finite = obj
                    .get("minimum")
                    .or_else(|| obj.get("exclusiveMinimum"))
                    .and_then(Value::as_f64)
                    .is_none_or(f64::is_finite)
                    && obj
                        .get("maximum")
                        .or_else(|| obj.get("exclusiveMaximum"))
                        .and_then(Value::as_f64)
                        .is_none_or(f64::is_finite);
                if low && high && finite {
                    return Integrity::UntrustedTyped;
                }
            }
            "string"
                if obj
                    .get("pattern")
                    .and_then(Value::as_str)
                    .is_some_and(pattern_constrains) =>
            {
                return Integrity::UntrustedTyped;
            }
            _ => {}
        }
    }
    Integrity::Untrusted
}

fn full_match_regex(pattern: &str) -> Result<Regex, regex::Error> {
    Regex::new(&format!(r"\A(?:{pattern})\z"))
}

/// Patterns that match arbitrary free text don't constrain a field enough to
/// be `untrusted_typed`.
fn pattern_constrains(pattern: &str) -> bool {
    let trimmed = pattern.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PATTERN_LEN {
        return false;
    }
    let body = trimmed.trim_start_matches('^').trim_end_matches('$').trim();
    !matches!(
        body,
        "" | ".*" | ".+" | r"[\s\S]*" | r"[\s\S]+" | "[^]*" | "[^]+"
    )
}

fn check_schema(node: &Value, root: &Value, depth: usize, nodes: &mut usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("schema is nested too deeply".into());
    }
    *nodes += 1;
    if *nodes > MAX_SCHEMA_NODES {
        return Err(format!("schema has more than {MAX_SCHEMA_NODES} nodes"));
    }
    let Some(obj) = node.as_object() else {
        return Err("each schema node must be an object".into());
    };
    if depth == 0 {
        for key in ["$defs", "definitions"] {
            if let Some(defs) = obj.get(key) {
                let Some(defs) = defs.as_object() else {
                    return Err(format!("schema `{key}` must be an object"));
                };
                for def in defs.values() {
                    check_schema(def, root, depth + 1, nodes)?;
                }
            }
        }
    }
    if let Some(r) = obj.get("$ref") {
        let Some(r) = r.as_str() else {
            return Err("schema `$ref` must be a string".into());
        };
        if !r.starts_with("#/$defs/") && !r.starts_with("#/definitions/") {
            return Err(format!("schema `$ref` must be local to the schema: `{r}`"));
        }
        if resolve_ref(node, root, 0).is_none() {
            return Err(format!("schema `$ref` doesn't resolve: `{r}`"));
        }
    }
    if let Some(ty) = obj.get("type") {
        match ty {
            Value::String(s) if allowed_type(s) => {}
            Value::Array(a)
                if !a.is_empty() && a.iter().all(|t| t.as_str().is_some_and(allowed_type)) => {}
            _ => return Err("schema `type` must be a JSON schema type or array of types".into()),
        }
    }
    if let Some(pattern) = obj.get("pattern") {
        let Some(p) = pattern.as_str() else {
            return Err("schema `pattern` must be a string".into());
        };
        if p.len() > MAX_PATTERN_LEN {
            return Err(format!(
                "schema pattern is longer than {MAX_PATTERN_LEN} characters"
            ));
        }
        full_match_regex(p).map_err(|e| format!("invalid schema pattern `{p}`: {e}"))?;
    }
    if let Some(enum_values) = obj.get("enum") {
        if !enum_values.is_array() {
            return Err("schema `enum` must be an array".into());
        }
    }
    if let Some(required) = obj.get("required") {
        let Some(a) = required.as_array() else {
            return Err("schema `required` must be an array".into());
        };
        if !a.iter().all(Value::is_string) {
            return Err("schema `required` must list field names".into());
        }
    }
    if let Some(properties) = obj.get("properties") {
        let Some(props) = properties.as_object() else {
            return Err("schema `properties` must be an object".into());
        };
        for prop in props.values() {
            check_schema(prop, root, depth + 1, nodes)?;
        }
    }
    if let Some(items) = obj.get("items") {
        if items.is_array() {
            return Err("tuple `items` schemas aren't supported in extraction".into());
        }
        check_schema(items, root, depth + 1, nodes)?;
    }
    if let Some(ap) = obj.get("additionalProperties") {
        if !ap.is_boolean() && !ap.is_object() {
            return Err("schema `additionalProperties` must be a boolean or schema".into());
        }
        if ap.is_object() {
            check_schema(ap, root, depth + 1, nodes)?;
        }
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(branches) = obj.get(key) {
            let Some(a) = branches.as_array() else {
                return Err(format!("schema `{key}` must be an array"));
            };
            if a.is_empty() {
                return Err(format!("schema `{key}` must not be empty"));
            }
            for branch in a {
                check_schema(branch, root, depth + 1, nodes)?;
            }
        }
    }
    Ok(())
}

fn allowed_type(s: &str) -> bool {
    matches!(
        s,
        "object" | "array" | "string" | "number" | "integer" | "boolean" | "null"
    )
}

#[allow(clippy::too_many_arguments)]
fn validate_object(
    schema: &Map<String, Value>,
    value: &Value,
    root: &Value,
    path: &str,
    depth: usize,
    steps: &mut usize,
    regexes: &mut HashMap<String, Regex>,
) -> Result<(), String> {
    let Some(value_obj) = value.as_object() else {
        return Err(format!("`{path}` must be an object"));
    };
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            if !value_obj.contains_key(name) {
                return Err(format!("`{path}` is missing field `{name}`"));
            }
        }
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (name, prop_schema) in properties {
            if let Some(v) = value_obj.get(name) {
                let child = if path == "$" {
                    name.clone()
                } else {
                    format!("{path}.{name}")
                };
                validate_value(prop_schema, v, root, &child, depth + 1, steps, regexes)?;
            }
        }
        let additional = schema.get("additionalProperties");
        for (name, v) in value_obj {
            if properties.contains_key(name) {
                continue;
            }
            let child = if path == "$" {
                name.clone()
            } else {
                format!("{path}.{name}")
            };
            match additional {
                Some(Value::Bool(false)) | None => {
                    return Err(format!("`{path}` has unexpected field `{name}`"));
                }
                Some(Value::Bool(true)) => {}
                Some(extra_schema @ Value::Object(_)) => {
                    validate_value(extra_schema, v, root, &child, depth + 1, steps, regexes)?;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_value(
    node: &Value,
    value: &Value,
    root: &Value,
    path: &str,
    depth: usize,
    steps: &mut usize,
    regexes: &mut HashMap<String, Regex>,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("value is nested too deeply".into());
    }
    *steps += 1;
    if *steps > MAX_VALIDATION_STEPS {
        return Err("schema validation is too complex for this value".into());
    }
    let resolved = resolve_ref(node, root, 0).ok_or("schema `$ref` doesn't resolve")?;
    let Some(obj) = resolved.as_object() else {
        return Ok(());
    };
    if let Some(constant) = obj.get("const") {
        if value != constant {
            return Err(format!("`{path}` must equal the allowed value"));
        }
    }
    if let Some(values) = obj.get("enum").and_then(Value::as_array) {
        if !values.contains(value) {
            return Err(format!("`{path}` is not one of the allowed values"));
        }
    }
    if let Some(branches) = obj.get("anyOf").and_then(Value::as_array) {
        if !branches
            .iter()
            .any(|b| validate_value(b, value, root, path, depth + 1, steps, regexes).is_ok())
        {
            return Err(format!("`{path}` doesn't match any allowed shape"));
        }
    }
    if let Some(branches) = obj.get("oneOf").and_then(Value::as_array) {
        let count = branches
            .iter()
            .filter(|b| validate_value(b, value, root, path, depth + 1, steps, regexes).is_ok())
            .count();
        if count != 1 {
            return Err(format!("`{path}` must match exactly one allowed shape"));
        }
    }
    if let Some(branches) = obj.get("allOf").and_then(Value::as_array) {
        for branch in branches {
            validate_value(branch, value, root, path, depth + 1, steps, regexes)?;
        }
    }
    if let Some(ty) = obj.get("type") {
        let ok = match ty {
            Value::String(s) => matches_type(s, value),
            Value::Array(types) => types
                .iter()
                .filter_map(Value::as_str)
                .any(|s| matches_type(s, value)),
            _ => true,
        };
        if !ok {
            return Err(format!("`{path}` has the wrong type"));
        }
    }
    if let Some(n) = value.as_f64() {
        if let Some(min) = obj.get("minimum").and_then(Value::as_f64) {
            if n < min {
                return Err(format!("`{path}` is below the minimum"));
            }
        }
        if let Some(max) = obj.get("maximum").and_then(Value::as_f64) {
            if n > max {
                return Err(format!("`{path}` is above the maximum"));
            }
        }
        if let Some(min) = obj.get("exclusiveMinimum").and_then(Value::as_f64) {
            if n <= min {
                return Err(format!("`{path}` must be above the minimum"));
            }
        }
        if let Some(max) = obj.get("exclusiveMaximum").and_then(Value::as_f64) {
            if n >= max {
                return Err(format!("`{path}` must be below the maximum"));
            }
        }
    }
    if let Some(s) = value.as_str() {
        let chars = s.chars().count();
        if let Some(min) = obj.get("minLength").and_then(Value::as_u64) {
            if chars < min as usize {
                return Err(format!("`{path}` is shorter than {min} characters"));
            }
        }
        if let Some(max) = obj.get("maxLength").and_then(Value::as_u64) {
            if chars > max as usize {
                return Err(format!("`{path}` is longer than {max} characters"));
            }
        }
        if let Some(pattern) = obj.get("pattern").and_then(Value::as_str) {
            if pattern.len() > MAX_PATTERN_LEN {
                return Err(format!("`{path}` pattern is too long"));
            }
            if !regexes.contains_key(pattern) {
                let re = full_match_regex(pattern).map_err(|e| format!("invalid pattern: {e}"))?;
                regexes.insert(pattern.to_string(), re);
            }
            if !regexes[pattern].is_match(s) {
                return Err(format!("`{path}` doesn't match the required pattern"));
            }
        }
    }
    if let Some(arr) = value.as_array() {
        if let Some(min) = obj.get("minItems").and_then(Value::as_u64) {
            if arr.len() < min as usize {
                return Err(format!("`{path}` has fewer than {min} items"));
            }
        }
        if let Some(max) = obj.get("maxItems").and_then(Value::as_u64) {
            if arr.len() > max as usize {
                return Err(format!("`{path}` has more than {max} items"));
            }
        }
        if let Some(items) = obj.get("items") {
            for (i, item) in arr.iter().enumerate() {
                validate_value(
                    items,
                    item,
                    root,
                    &format!("{path}[{i}]"),
                    depth + 1,
                    steps,
                    regexes,
                )?;
            }
        }
    }
    if value.is_object() {
        validate_object(obj, value, root, path, depth, steps, regexes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::label::Integrity;

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "price": {"type": "number", "minimum": 0, "maximum": 1000},
                "in_stock": {"type": "boolean"},
                "sku": {"type": "string", "pattern": "[A-Z]{2}-\\d{3}"},
                "currency": {"type": "string", "enum": ["EUR", "USD"]},
                "description": {"type": "string"},
                "quantity": {"type": "integer"}
            },
            "required": ["price", "in_stock", "sku", "currency"],
            "additionalProperties": false
        })
    }

    #[test]
    fn constrained_fields_are_typed_and_free_text_is_not() {
        let s = ExtractionSchema::new(&schema()).unwrap();
        assert_eq!(
            s.typed_fields(),
            vec!["currency", "in_stock", "price", "sku"]
        );
        assert_eq!(s.untyped_fields(), vec!["description", "quantity"]);
        assert_eq!(s.overall_integrity(), Integrity::Untrusted);
        let value = json!({
            "price": 12.9,
            "in_stock": true,
            "sku": "AB-123",
            "currency": "EUR",
            "description": "a paragraph"
        });
        let fields = s.validate(&value).unwrap();
        assert_eq!(fields["sku"], "AB-123");
        assert_eq!(s.labels_json()["sku"], "untrusted_typed");
        assert_eq!(s.labels_json()["description"], "untrusted");
    }

    #[test]
    fn invalid_values_and_extra_fields_are_rejected() {
        let s = ExtractionSchema::new(&schema()).unwrap();
        assert!(s.validate(&json!({"price": 12.9})).is_err());
        assert!(s
            .validate(&json!({
                "price": 2000, "in_stock": true, "sku": "AB-123", "currency": "EUR"
            }))
            .is_err());
        assert!(s
            .validate(&json!({
                "price": 1, "in_stock": true, "sku": "nope", "currency": "EUR"
            }))
            .is_err());
        assert!(s
            .validate(&json!({
                "price": 1, "in_stock": true, "sku": "AB-123", "currency": "GBP"
            }))
            .is_err());
        assert!(s
            .validate(&json!({
                "price": 1, "in_stock": true, "sku": "AB-123", "currency": "EUR",
                "extra": "no"
            }))
            .is_err());
        // Patterns match the whole string, even when the schema doesn't say ^...$.
        assert!(s
            .validate(&json!({
                "price": 1, "in_stock": true, "sku": "ignore AB-123", "currency": "EUR"
            }))
            .is_err());
    }

    #[test]
    fn an_all_typed_schema_gets_the_typed_label() {
        let s = ExtractionSchema::new(&json!({
            "type": "object",
            "properties": {
                "sku": {"type": "string", "pattern": "AB-\\d+"},
                "price": {"type": "number", "minimum": 0, "maximum": 100}
            },
            "required": ["sku", "price"]
        }))
        .unwrap();
        assert_eq!(s.overall_integrity(), Integrity::UntrustedTyped);
    }

    #[test]
    fn refs_and_alternative_shapes_validate() {
        let s = ExtractionSchema::new(&json!({
            "type": "object",
            "properties": {
                "status": {"$ref": "#/$defs/Status"},
                "note": {"anyOf": [{"type": "string"}, {"type": "null"}]}
            },
            "$defs": {
                "Status": {"type": "string", "enum": ["open", "closed"]}
            }
        }))
        .unwrap();
        assert_eq!(s.labels().get("status"), Some(&Integrity::UntrustedTyped));
        assert_eq!(s.labels().get("note"), Some(&Integrity::Untrusted));
        assert!(s.validate(&json!({"status": "open", "note": null})).is_ok());
        assert!(s.validate(&json!({"status": "maybe"})).is_err());
    }

    #[test]
    fn trivial_patterns_are_not_typed_and_validation_is_bounded() {
        let s = ExtractionSchema::new(&json!({
            "type": "object",
            "properties": {
                "anything": {"type": "string", "pattern": ".*"},
                "identifier": {"type": "string", "pattern": "[A-Z]{2}-[0-9]{3}"}
            }
        }))
        .unwrap();
        assert_eq!(s.labels().get("anything"), Some(&Integrity::Untrusted));
        assert_eq!(
            s.labels().get("identifier"),
            Some(&Integrity::UntrustedTyped)
        );

        // Recursive branching refs would expand exponentially without a step budget.
        let bomb = ExtractionSchema::new(&json!({
            "type": "object",
            "properties": {"x": {"$ref": "#/$defs/loop"}},
            "$defs": {
                "loop": {"anyOf": [{"$ref": "#/$defs/loop"}, {"$ref": "#/$defs/loop"}]}
            }
        }))
        .unwrap();
        let started = std::time::Instant::now();
        assert!(bomb.validate(&json!({"x": "anything"})).is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn bad_schemas_are_rejected() {
        assert!(ExtractionSchema::new(&json!("nope")).is_err());
        assert!(ExtractionSchema::new(&json!({"type": "array"})).is_err());
        assert!(ExtractionSchema::new(&json!({"properties": {}})).is_err());
        assert!(ExtractionSchema::new(&json!({
            "properties": {"x": {"type": "string", "pattern": "("}}
        }))
        .is_err());
        assert!(ExtractionSchema::new(&json!({
            "properties": {"x": {"$ref": "https://example.com/x.json"}}
        }))
        .is_err());
    }
}
