//! A JSON Schema check, independent of schemars, for the document tests of `core` and the process tests of `bigbrotr`.
#![allow(clippy::unwrap_used, clippy::panic)]

use serde_json::Value;

/// The errors of `value` under `schema` (JSON Schema 2020-12, the keywords that a generated schema uses). A keyword
/// outside that set is an error too, so no schema passes by a keyword this check does not read.
pub(crate) fn validate(
    root: &Value,
    schema: &Value,
    value: &Value,
    at: &str,
    errors: &mut Vec<String>,
) {
    let Some(schema) = schema.as_object() else {
        if schema == &Value::Bool(false) {
            errors.push(format!("{at}: the schema is false"));
        }
        return;
    };
    for (word, arg) in schema {
        match word.as_str() {
            "$schema" | "$id" | "$defs" | "title" | "description" | "default" => {}
            "$ref" => {
                let pointer = arg.as_str().unwrap().strip_prefix('#').unwrap();
                validate(root, root.pointer(pointer).unwrap(), value, at, errors);
            }
            "type" => {
                let allowed: Vec<&str> = match arg {
                    Value::String(t) => vec![t.as_str()],
                    list => list
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| t.as_str().unwrap())
                        .collect(),
                };
                if !allowed.iter().any(|t| is_type(value, t)) {
                    errors.push(format!("{at}: {value} is not {allowed:?}"));
                }
            }
            "enum" => {
                if !arg.as_array().unwrap().contains(value) {
                    errors.push(format!("{at}: {value} is not in {arg}"));
                }
            }
            "const" => {
                if arg != value {
                    errors.push(format!("{at}: {value} is not {arg}"));
                }
            }
            "properties" => {
                if let Some(object) = value.as_object() {
                    for (key, sub) in arg.as_object().unwrap() {
                        if let Some(v) = object.get(key) {
                            validate(root, sub, v, &format!("{at}.{key}"), errors);
                        }
                    }
                }
            }
            "additionalProperties" => {
                if let Some(object) = value.as_object() {
                    let known = schema.get("properties").and_then(Value::as_object);
                    for (key, v) in object {
                        if known.is_none_or(|k| !k.contains_key(key)) {
                            validate(root, arg, v, &format!("{at}.{key}"), errors);
                        }
                    }
                }
            }
            "required" => {
                if let Some(object) = value.as_object() {
                    for key in arg.as_array().unwrap() {
                        if !object.contains_key(key.as_str().unwrap()) {
                            errors.push(format!("{at}: no key {key}"));
                        }
                    }
                }
            }
            "items" => {
                if let Some(items) = value.as_array() {
                    for (i, v) in items.iter().enumerate() {
                        validate(root, arg, v, &format!("{at}[{i}]"), errors);
                    }
                }
            }
            "prefixItems" | "minItems" | "maxItems" => {
                let Some(items) = value.as_array() else {
                    continue;
                };
                match word.as_str() {
                    "prefixItems" => {
                        for (i, (sub, v)) in arg.as_array().unwrap().iter().zip(items).enumerate() {
                            validate(root, sub, v, &format!("{at}[{i}]"), errors);
                        }
                    }
                    "minItems" if items.len() < usize::try_from(arg.as_u64().unwrap()).unwrap() => {
                        errors.push(format!("{at}: fewer than {arg} items"));
                    }
                    "maxItems" if items.len() > usize::try_from(arg.as_u64().unwrap()).unwrap() => {
                        errors.push(format!("{at}: more than {arg} items"));
                    }
                    _ => {}
                }
            }
            "anyOf" | "oneOf" => {
                let passing = arg
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|sub| {
                        let mut e = Vec::new();
                        validate(root, sub, value, at, &mut e);
                        e.is_empty()
                    })
                    .count();
                let fits = if word == "anyOf" {
                    passing >= 1
                } else {
                    passing == 1
                };
                if !fits {
                    errors.push(format!("{at}: {passing} branches of {word} fit {value}"));
                }
            }
            "allOf" => {
                for sub in arg.as_array().unwrap() {
                    validate(root, sub, value, at, errors);
                }
            }
            "not" => {
                let mut e = Vec::new();
                validate(root, arg, value, at, &mut e);
                if e.is_empty() {
                    errors.push(format!("{at}: {value} fits the schema under not"));
                }
            }
            "minimum" | "maximum" => {
                if let (Some(v), Some(bound)) = (value.as_f64(), arg.as_f64()) {
                    let fits = if word == "minimum" {
                        v >= bound
                    } else {
                        v <= bound
                    };
                    if !fits {
                        errors.push(format!("{at}: {value} is past the {word} {arg}"));
                    }
                }
            }
            // The patterns of the ids: lower-case hex of one length.
            "pattern" => {
                let digits: usize = arg
                    .as_str()
                    .and_then(|p| p.strip_prefix("^[0-9a-f]{"))
                    .and_then(|p| p.strip_suffix("}$"))
                    .unwrap_or_else(|| panic!("{at}: the pattern {arg} is not read by this check"))
                    .parse()
                    .unwrap();
                if let Some(text) = value.as_str() {
                    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
                    if text.len() != digits || !text.bytes().all(hex) {
                        errors.push(format!("{at}: {value} is not {digits} hex digits"));
                    }
                }
            }
            "format" => {
                if let Some(n) = value.as_number() {
                    let fits = match arg.as_str().unwrap() {
                        "uint8" => n.as_u64().is_some_and(|v| u8::try_from(v).is_ok()),
                        "uint16" => n.as_u64().is_some_and(|v| u16::try_from(v).is_ok()),
                        "uint32" => n.as_u64().is_some_and(|v| u32::try_from(v).is_ok()),
                        "uint64" | "uint" => n.as_u64().is_some(),
                        "int32" => n.as_i64().is_some_and(|v| i32::try_from(v).is_ok()),
                        "int64" | "int" => n.as_i64().is_some(),
                        "double" | "float" => true,
                        other => panic!("{at}: the format {other} is not read by this check"),
                    };
                    if !fits {
                        errors.push(format!("{at}: {value} is not {arg}"));
                    }
                }
            }
            other => errors.push(format!(
                "{at}: the keyword {other} is not read by this check"
            )),
        }
    }
}

fn is_type(value: &Value, t: &str) -> bool {
    match t {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        other => panic!("not a JSON type: {other}"),
    }
}
