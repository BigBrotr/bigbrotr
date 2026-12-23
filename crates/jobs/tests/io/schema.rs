//! A check of a JSON value against a JSON Schema, for the keywords that `export-manifest-1.json` uses: any other
//! keyword stops the test, so a rule that this check does not know never passes unseen.

use serde_json::Value;

/// The committed schema of `MANIFEST.json`.
pub(crate) fn manifest() -> Value {
    serde_json::from_str(include_str!("../../src/io/schemas/export-manifest-1.json")).unwrap()
}

/// Each way in which `value` breaks `schema`; `root` holds the `$defs`.
pub(crate) fn errors(root: &Value, schema: &Value, value: &Value, at: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (keyword, rule) in schema.as_object().unwrap() {
        match keyword.as_str() {
            "$schema" | "$defs" | "title" | "description" => {}
            "$ref" => {
                let target = root
                    .pointer(rule.as_str().unwrap().trim_start_matches('#'))
                    .unwrap();
                out.extend(errors(root, target, value, at));
            }
            "anyOf" => {
                if !rule
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| errors(root, s, value, at).is_empty())
                {
                    out.push(format!("{at}: none of anyOf"));
                }
            }
            "const" if value != rule => out.push(format!("{at}: not {rule}")),
            "enum" if !rule.as_array().unwrap().contains(value) => {
                out.push(format!("{at}: not in {rule}"))
            }
            "type" => {
                let kinds: Vec<&str> = match rule {
                    Value::Array(kinds) => kinds.iter().map(|k| k.as_str().unwrap()).collect(),
                    kind => vec![kind.as_str().unwrap()],
                };
                if !kinds.iter().any(|k| is(k, value)) {
                    out.push(format!("{at}: not {rule}"));
                }
            }
            "minimum"
                if value
                    .as_number()
                    .is_some_and(|n| n.as_i128() < rule.as_number().unwrap().as_i128()) =>
            {
                out.push(format!("{at}: below {rule}"));
            }
            "maximum"
                if value
                    .as_number()
                    .is_some_and(|n| n.as_i128() > rule.as_number().unwrap().as_i128()) =>
            {
                out.push(format!("{at}: above {rule}"));
            }
            "pattern"
                if value
                    .as_str()
                    .is_some_and(|text| !matches(rule.as_str().unwrap(), text)) =>
            {
                out.push(format!("{at}: not {rule}"));
            }
            "minItems" if value.as_array().is_some_and(|a| a.len() < size(rule)) => {
                out.push(format!("{at}: fewer than {rule}"));
            }
            "maxItems" if value.as_array().is_some_and(|a| a.len() > size(rule)) => {
                out.push(format!("{at}: more than {rule}"));
            }
            "const" | "enum" | "minimum" | "maximum" | "pattern" | "minItems" | "maxItems" => {}
            "required" => {
                for key in rule.as_array().unwrap() {
                    if value
                        .as_object()
                        .is_some_and(|o| !o.contains_key(key.as_str().unwrap()))
                    {
                        out.push(format!("{at}: no key {key}"));
                    }
                }
            }
            "properties" | "additionalProperties" => {
                let named = &schema["properties"];
                for (key, item) in value.as_object().into_iter().flatten() {
                    let at = format!("{at}/{key}");
                    match (keyword.as_str(), named.get(key), rule) {
                        ("properties", Some(schema), _) => {
                            out.extend(errors(root, schema, item, &at))
                        }
                        ("additionalProperties", None, Value::Bool(false)) => {
                            out.push(format!("{at}: unknown key"))
                        }
                        ("additionalProperties", None, schema) => {
                            out.extend(errors(root, schema, item, &at))
                        }
                        _ => {}
                    }
                }
            }
            "items" => {
                for (n, item) in value.as_array().into_iter().flatten().enumerate() {
                    out.extend(errors(root, rule, item, &format!("{at}/{n}")));
                }
            }
            other => panic!("the check does not know the keyword {other}"),
        }
    }
    out
}

fn is(kind: &str, value: &Value) -> bool {
    match kind {
        "null" => value.is_null(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        other => panic!("the check does not know the type {other}"),
    }
}

fn size(rule: &Value) -> usize {
    usize::try_from(rule.as_u64().unwrap()).unwrap()
}

/// `text` against a pattern of the form `^` (literal, or `[set]` with `{n}`)… `$`.
fn matches(pattern: &str, text: &str) -> bool {
    let mut pattern = pattern
        .strip_prefix('^')
        .unwrap()
        .strip_suffix('$')
        .unwrap();
    let mut text = text;
    while !pattern.is_empty() {
        let Some(set) = pattern.strip_prefix('[') else {
            let literal = &pattern[..pattern.find('[').unwrap_or(pattern.len())];
            let Some(rest) = text.strip_prefix(literal) else {
                return false;
            };
            (text, pattern) = (rest, &pattern[literal.len()..]);
            continue;
        };
        let (set, rest) = set.split_once("]{").unwrap();
        let (n, rest) = rest.split_once('}').unwrap();
        let n: usize = n.parse().unwrap();
        let Some((taken, left)) = text.split_at_checked(n) else {
            return false;
        };
        let set = set.as_bytes();
        if !taken
            .bytes()
            .all(|b| set.chunks(3).any(|r| r[0] <= b && b <= r[2]))
        {
            return false;
        }
        (text, pattern) = (left, rest);
    }
    text.is_empty()
}

// Property: the check finds each kind of break that the tests of the manifest rely on. Source of truth: the rules of
// JSON Schema 2020-12, one value per keyword by hand.
#[test]
fn the_check_finds_a_break() {
    let schema: Value = serde_json::from_str(
        r##"{"type": "object", "additionalProperties": false, "required": ["a"], "properties": {
            "a": {"$ref": "#/$defs/hex"}, "b": {"type": ["array", "null"], "minItems": 2, "maxItems": 2,
            "items": {"type": "integer", "minimum": 0, "maximum": 9}}, "c": {"enum": ["x"]}, "d": {"const": 1},
            "e": {"anyOf": [{"$ref": "#/$defs/hex"}, {"type": "null"}]}},
            "$defs": {"hex": {"type": "string", "pattern": "^x-[0-9a-f]{2}$"}}}"##,
    )
    .unwrap();
    let broken =
        |text: &str| !errors(&schema, &schema, &serde_json::from_str(text).unwrap(), "").is_empty();
    for good in [
        r#"{"a":"x-0f"}"#,
        r#"{"a":"x-0f","b":[0,9],"c":"x","d":1,"e":null}"#,
        r#"{"a":"x-0f","b":null}"#,
    ] {
        assert!(!broken(good), "{good}");
    }
    for bad in [
        "{}",
        "[]",
        r#"{"a":"x-0g"}"#,
        r#"{"a":"x-0f0"}"#,
        r#"{"a":"x-0"}"#,
        r#"{"a":null}"#,
        r#"{"a":"x-0f","z":1}"#,
        r#"{"a":"x-0f","b":[1]}"#,
        r#"{"a":"x-0f","b":[1,2,3]}"#,
        r#"{"a":"x-0f","b":[1,10]}"#,
        r#"{"a":"x-0f","b":[-1,1]}"#,
        r#"{"a":"x-0f","b":[1,"1"]}"#,
        r#"{"a":"x-0f","c":"y"}"#,
        r#"{"a":"x-0f","d":2}"#,
        r#"{"a":"x-0f","e":"y"}"#,
    ] {
        assert!(broken(bad), "{bad}");
    }
}
