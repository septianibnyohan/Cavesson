//! Minimal, dependency-free JSON Schema validator covering the subset of
//! keywords used by tool parameter schemas.
//!
//! Supported keywords: `type`, `properties`, `required`, `additionalProperties`,
//! `enum`, `const`, `items`, `minItems`, `maxItems`, `uniqueItems`, `minimum`,
//! `maximum`, `minLength`, `maxLength`, `pattern`, `patternProperties`,
//! `anyOf`, `oneOf`, `allOf`, `not`.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaError {
    pub path: String,
    pub message: String,
}

impl std::fmt::Display for SchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.path.is_empty() {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

/// Validate `instance` against `schema`. Returns all violations (empty = valid).
pub fn validate(schema: &Value, instance: &Value) -> Vec<SchemaError> {
    let mut out = Vec::new();
    validate_at(schema, instance, "", &mut out);
    out
}

fn push(out: &mut Vec<SchemaError>, path: &str, message: impl Into<String>) {
    out.push(SchemaError {
        path: path.to_string(),
        message: message.into(),
    });
}

fn json_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                "integer"
            } else {
                "number"
            }
        }
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn type_matches(expected: &str, v: &Value) -> bool {
    match expected {
        "null" => v.is_null(),
        "boolean" => v.is_boolean(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "number" => v.is_number(),
        "integer" => {
            v.is_i64() || v.is_u64() || v.as_f64().map(|f| f.fract() == 0.0).unwrap_or(false)
        }
        "any" => true,
        _ => true,
    }
}

fn validate_at(schema: &Value, instance: &Value, path: &str, out: &mut Vec<SchemaError>) {
    let obj = match schema {
        Value::Object(o) => o,
        Value::Bool(true) => return,
        Value::Bool(false) => {
            push(out, path, "no value is allowed here");
            return;
        }
        _ => return,
    };

    // type
    if let Some(ty) = obj.get("type") {
        let ok = match ty {
            Value::String(s) => type_matches(s, instance),
            Value::Array(arr) => arr
                .iter()
                .filter_map(|x| x.as_str())
                .any(|s| type_matches(s, instance)),
            _ => true,
        };
        if !ok {
            let expected_desc = match ty {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            push(
                out,
                path,
                format!(
                    "expected type {}, got {}",
                    expected_desc,
                    json_type_name(instance)
                ),
            );
            // Type mismatch makes deeper checks meaningless.
            return;
        }
    }

    // enum
    if let Some(Value::Array(vals)) = obj.get("enum") {
        if !vals.iter().any(|v| v == instance) {
            push(
                out,
                path,
                format!("value must be one of {}", Value::Array(vals.clone())),
            );
        }
    }

    // const
    if let Some(c) = obj.get("const") {
        if c != instance {
            push(out, path, format!("value must equal {}", c));
        }
    }

    // combinators
    if let Some(Value::Array(schemas)) = obj.get("allOf") {
        for s in schemas {
            validate_at(s, instance, path, out);
        }
    }
    if let Some(Value::Array(schemas)) = obj.get("anyOf") {
        if !schemas.iter().any(|s| validate(s, instance).is_empty()) {
            push(
                out,
                path,
                "value does not match any of the allowed schemas (anyOf)",
            );
        }
    }
    if let Some(Value::Array(schemas)) = obj.get("oneOf") {
        let n = schemas
            .iter()
            .filter(|s| validate(s, instance).is_empty())
            .count();
        if n != 1 {
            push(
                out,
                path,
                format!("value must match exactly one schema (oneOf), matched {}", n),
            );
        }
    }
    if let Some(s) = obj.get("not") {
        if validate(s, instance).is_empty() {
            push(out, path, "value must not match the forbidden schema");
        }
    }

    match instance {
        Value::String(s) => {
            if let Some(n) = obj.get("minLength").and_then(|v| v.as_u64()) {
                if (s.chars().count() as u64) < n {
                    push(out, path, format!("string is shorter than minLength {}", n));
                }
            }
            if let Some(n) = obj.get("maxLength").and_then(|v| v.as_u64()) {
                if (s.chars().count() as u64) > n {
                    push(out, path, format!("string is longer than maxLength {}", n));
                }
            }
            if let Some(p) = obj.get("pattern").and_then(|v| v.as_str()) {
                match regex::Regex::new(p) {
                    Ok(re) => {
                        if !re.is_match(s) {
                            push(out, path, format!("string does not match pattern {}", p));
                        }
                    }
                    Err(e) => push(out, path, format!("invalid schema pattern: {}", e)),
                }
            }
        }
        Value::Number(n) => {
            if let Some(min) = obj.get("minimum").and_then(|v| v.as_f64()) {
                if n.as_f64().map(|x| x < min).unwrap_or(false) {
                    push(out, path, format!("number is less than minimum {}", min));
                }
            }
            if let Some(max) = obj.get("maximum").and_then(|v| v.as_f64()) {
                if n.as_f64().map(|x| x > max).unwrap_or(false) {
                    push(out, path, format!("number is greater than maximum {}", max));
                }
            }
        }
        Value::Array(items) => {
            if let Some(n) = obj.get("minItems").and_then(|v| v.as_u64()) {
                if (items.len() as u64) < n {
                    push(out, path, format!("array has fewer than minItems {}", n));
                }
            }
            if let Some(n) = obj.get("maxItems").and_then(|v| v.as_u64()) {
                if (items.len() as u64) > n {
                    push(out, path, format!("array has more than maxItems {}", n));
                }
            }
            if obj
                .get("uniqueItems")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                let mut seen = Vec::new();
                for it in items {
                    if seen.contains(it) {
                        push(out, path, "array items must be unique");
                        break;
                    }
                    seen.push(it.clone());
                }
            }
            if let Some(item_schema) = obj.get("items") {
                for (i, it) in items.iter().enumerate() {
                    validate_at(item_schema, it, &format!("{}[{}]", path, i), out);
                }
            }
        }
        Value::Object(map) => {
            let required = obj.get("required").and_then(|v| v.as_array());
            if let Some(req) = required {
                for r in req.iter().filter_map(|v| v.as_str()) {
                    if !map.contains_key(r) {
                        let p = if path.is_empty() {
                            r.to_string()
                        } else {
                            format!("{}.{}", path, r)
                        };
                        push(out, &p, "missing required property");
                    }
                }
            }

            let props = obj.get("properties").and_then(|v| v.as_object());
            let pattern_props = obj.get("patternProperties").and_then(|v| v.as_object());
            let additional = obj.get("additionalProperties");

            for (key, value) in map {
                let child_path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{}.{}", path, key)
                };
                let mut matched = false;
                if let Some(p) = props {
                    if let Some(sub) = p.get(key) {
                        matched = true;
                        validate_at(sub, value, &child_path, out);
                    }
                }
                if let Some(pp) = pattern_props {
                    for (pat, sub) in pp {
                        if let Ok(re) = regex::Regex::new(pat) {
                            if re.is_match(key) {
                                matched = true;
                                validate_at(sub, value, &child_path, out);
                            }
                        }
                    }
                }
                if !matched {
                    match additional {
                        Some(Value::Bool(false)) => {
                            push(out, &child_path, "additional property is not allowed");
                        }
                        Some(s @ Value::Object(_)) => {
                            validate_at(s, value, &child_path, out);
                        }
                        _ => {}
                    }
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn accepts_valid_object() {
        let schema = json!({
            "type": "object",
            "properties": { "path": {"type": "string"} },
            "required": ["path"],
            "additionalProperties": false
        });
        assert!(validate(&schema, &json!({"path": "a.rs"})).is_empty());
    }

    #[test]
    fn rejects_missing_and_extra() {
        let schema = json!({
            "type": "object",
            "properties": { "path": {"type": "string"} },
            "required": ["path"],
            "additionalProperties": false
        });
        let errs = validate(&schema, &json!({"extra": 1}));
        assert_eq!(errs.len(), 2);
    }

    #[test]
    fn rejects_wrong_type() {
        let schema = json!({"type": "object", "properties": {"n": {"type": "integer"}}});
        let errs = validate(&schema, &json!({"n": "abc"}));
        assert_eq!(errs.len(), 1);
        assert!(errs[0].to_string().contains("expected type integer"));
    }

    #[test]
    fn nested_and_array() {
        let schema = json!({
            "type": "object",
            "properties": {
                "files": {
                    "type": "array",
                    "minItems": 1,
                    "items": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}
                }
            }
        });
        let errs = validate(&schema, &json!({"files": [{}]}));
        assert_eq!(errs.len(), 1);
        assert!(errs[0].path.contains("files[0].path"));
    }

    #[test]
    fn enum_and_pattern() {
        let schema = json!({"type": "object", "properties": {"m": {"enum": ["a", "b"]}, "p": {"type": "string", "pattern": "^[a-z]+$"}}});
        let errs = validate(&schema, &json!({"m": "c", "p": "ABC"}));
        assert_eq!(errs.len(), 2);
    }

    #[test]
    fn any_of_and_one_of() {
        let schema = json!({"oneOf": [{"type": "string"}, {"type": "integer"}]});
        assert!(validate(&schema, &json!("x")).is_empty());
        assert_eq!(validate(&schema, &json!(true)).len(), 1);
    }
}
