//! What is read in a document of a relay, and when a value is another one: tables worked by hand.

#![allow(clippy::unwrap_used)]

use bigbrotr_core::relay_fact::{FactName, LEVELS, differs, document, field, in_history, storable};
use serde_json::{Value, json};

fn of(doc: &Value) -> Value {
    document(doc.to_string().as_bytes())
}

/// A field in a form that NIP-11 does not give it is named with what was wrong, and is not read; those beside it are.
#[test]
fn a_field_in_another_form_is_named_and_not_read() {
    let key = "0f".repeat(32);
    let good = json!({
        "name": "a", "software": "strfry", "pubkey": key, "supported_nips": [0, 11, 65535], "tags": ["b"],
        "retention": [{"time": 1}], "fees": {}, "x-own": [null],
        "limitation": {"max_limit": 500, "auth_required": false},
    });
    let read = of(&good);
    assert_eq!(read["unread"], json!({}));
    assert_eq!(read["doc"], good);
    assert_eq!(read["bytes"], good.to_string().len());
    assert_eq!(field(&read, "limitation/max_limit"), Some(&json!(500)));
    assert_eq!(field(&read, "version"), None);

    for (name, wrong, why) in [
        ("name", json!(1), "not a text"),
        ("name", json!(null), "not a text"),
        (
            "pubkey",
            json!(key.to_uppercase()),
            "not a key of 64 hex characters",
        ),
        ("self", json!(key[1..]), "not a key of 64 hex characters"),
        ("supported_nips", json!(["11"]), "not a list of NIP numbers"),
        (
            "supported_nips",
            json!([65536]),
            "not a list of NIP numbers",
        ),
        ("tags", json!("b"), "not a list of texts"),
        ("retention", json!([1]), "not a list of objects"),
        ("fees", json!([]), "not an object"),
        ("limitation", json!(null), "not an object"),
    ] {
        let read = of(&json!({name: wrong, "version": "2"}));
        assert_eq!(read["unread"], json!({name: why}), "{name} {wrong}");
        assert_eq!(field(&read, name), None, "{name} {wrong}");
        assert_eq!(field(&read, "version"), Some(&json!("2")));
    }
    for (name, wrong, why) in [
        ("max_limit", json!(-1), "not a whole number"),
        ("max_limit", json!("500"), "not a whole number"),
        ("auth_required", json!(0), "not true or false"),
    ] {
        let read = of(&json!({"limitation": {name: wrong, "max_subscriptions": 7}}));
        assert_eq!(read["unread"], json!({format!("limitation.{name}"): why}));
        assert_eq!(field(&read, &format!("limitation/{name}")), None);
        assert_eq!(
            field(&read, "limitation/max_subscriptions"),
            Some(&json!(7))
        );
    }
}

/// Whatever a host answers in place of a document, it has none.
#[test]
fn what_is_no_object_is_no_document() {
    let nested = |lists| format!(r#"{{"x":{}{}}}"#, "[".repeat(lists), "]".repeat(lists));
    // The object is a level too.
    assert!(document(nested(LEVELS - 1).as_bytes())["doc"].is_object());
    let (deep, deeper) = (nested(LEVELS), nested(500));
    for body in [
        "",
        "<html></html>",
        r#"{"name":"a"#,
        "[]",
        "null",
        r#"{} {}"#,
        deep.as_str(),
        deeper.as_str(),
    ] {
        let read = document(body.as_bytes());
        assert_eq!(
            read,
            json!({"doc": null, "unread": {}, "bytes": body.len()})
        );
    }
}

/// Two documents are one value while they differ only in the order of their keys, in white space, or in the two limits that
/// move with the clock.
#[test]
fn a_document_is_another_one_when_it_says_something_else() {
    let old = r#"{"name":"a","limitation":{"max_limit":5,"created_at_lower_limit":1},"supported_nips":[1,2]}"#;
    let differs = |new: &str| {
        differs(
            FactName::Document,
            &document(old.as_bytes()),
            &document(new.as_bytes()),
        )
    };
    for same in [
        r#"{"name":"a","limitation":{"max_limit":5,"created_at_lower_limit":2},"supported_nips":[1,2]}"#,
        r#"{"supported_nips":[1,2], "limitation":{"created_at_upper_limit":9,"max_limit":5},"name":"a"}"#,
    ] {
        assert!(!differs(same), "{same}");
    }
    for other in [
        r#"{"name":"b","limitation":{"max_limit":5},"supported_nips":[1,2]}"#,
        r#"{"name":"a","limitation":{"max_limit":6},"supported_nips":[1,2]}"#,
        r#"{"name":"a","limitation":{"max_limit":5},"supported_nips":[2,1]}"#,
        r#"{"name":"a","limitation":{"max_limit":5},"supported_nips":[1,2],"created_at_lower_limit":1}"#,
        "no document",
    ] {
        assert!(differs(other), "{other}");
    }
}

/// PostgreSQL refuses a NUL in any text of `jsonb`, and a relay can write one anywhere.
#[test]
fn no_text_keeps_a_nul() {
    let value = json!({"a\0b": ["c\0", {"d": "\0\0"}], "n": 1});
    assert_eq!(storable(value), json!({"ab": ["c", {"d": ""}], "n": 1}));
}

#[test]
fn the_history_keeps_no_long_value() {
    let value = |letters: usize| of(&json!({"name": "a".repeat(letters)}));
    let (true_one, long) = (value(10_000).to_string(), value(20_000).to_string());
    assert_eq!(in_history(&true_one), true_one);
    let size = long.len();
    assert_eq!(in_history(&long), json!({"too_long": size}).to_string());
}
