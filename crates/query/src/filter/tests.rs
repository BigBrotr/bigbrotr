use serde_json::{Value, json};

use super::*;

fn hex64(n: usize) -> String {
    format!("{n:064x}")
}

/// The 32 bytes of `hex64(n)`.
fn last_byte(n: u8) -> [u8; 32] {
    let mut b = [0; 32];
    b[31] = n;
    b
}

/// The fields of a refused filter, with the status.
fn refused(json: &Value) -> (u16, Vec<String>) {
    match Filter::parse(json.to_string().as_bytes()) {
        Err(e @ ReadError::InvalidFilter { .. }) => {
            let problem = e.problem();
            (
                problem.status,
                problem.errors.into_iter().map(|e| e.field).collect(),
            )
        }
        other => panic!("{json} gave {other:?}"),
    }
}

fn parsed(json: &Value) -> Filter {
    match Filter::parse(json.to_string().as_bytes()) {
        Ok(f) => f,
        Err(e) => panic!("{json} gave {e:?}"),
    }
}

// Property: every list over 1,000 values, a tag name that is not one letter and a limit over 500 are refused with
// `400 invalid-filter` naming the field, a list of exactly 1,000 values and a limit of 500 are taken, and an absent
// limit is 100; a page by arrival has at least 1 event. Source of truth: docs/spec/security.md#input-limits ("Filter
// lists": 1,000 values per list, `limit` at most 500), docs/spec/api.md#pagination (default 100) and #arrival.
#[test]
fn limits() {
    let ids = |n: usize| Value::from((0..n).map(hex64).collect::<Vec<_>>());
    for field in ["ids", "authors"] {
        assert_eq!(
            refused(&json!({ field: ids(1_001) })),
            (400, vec![field.to_owned()])
        );
        let f = parsed(&json!({ field: ids(1_000) }));
        assert_eq!(f.ids.len() + f.authors.len(), 1_000);
    }
    let addresses: Vec<String> = (0..1_001)
        .map(|n| format!("30023:{}:{n}", hex64(1)))
        .collect();
    assert_eq!(
        refused(&json!({ "addresses": addresses })),
        (400, vec!["addresses".to_owned()])
    );
    assert_eq!(
        parsed(&json!({ "addresses": addresses[..1_000] }))
            .addresses
            .len(),
        1_000
    );
    assert_eq!(
        refused(&json!({ "kinds": (0..1_001).collect::<Vec<u32>>() })),
        (400, vec!["kinds".to_owned()])
    );
    assert_eq!(
        parsed(&json!({ "kinds": (0..1_000).collect::<Vec<u32>>() }))
            .kinds
            .len(),
        1_000
    );
    assert_eq!(
        refused(&json!({ "#e": ids(1_001) })),
        (400, vec!["#e".to_owned()])
    );
    assert_eq!(parsed(&json!({ "#e": ids(1_000) })).tags[&'e'].len(), 1_000);

    assert_eq!(
        refused(&json!({ "#ab": ["x"] })),
        (400, vec!["#ab".to_owned()])
    );
    for name in ["#", "#1", "#é", "e", "tags"] {
        assert_eq!(
            refused(&json!({ name: ["x"] })),
            (400, vec![name.to_owned()])
        );
    }

    assert_eq!(
        refused(&json!({ "limit": 501 })),
        (400, vec!["limit".to_owned()])
    );
    for bad in [json!(-1), json!(1.5), json!("100"), json!(65_536 + 100)] {
        assert_eq!(
            refused(&json!({ "limit": bad })),
            (400, vec!["limit".to_owned()])
        );
    }
    assert_eq!(parsed(&json!({ "limit": 500 })).limit, 500);
    assert_eq!(parsed(&json!({ "limit": 0 })).limit, 0);
    // the read of a page refuses it, not the parser: a count takes the same filter and has no page
    let page = |limit: u16| parsed(&json!({ "limit": limit, "order": "arrival" }));
    let problem = page(0).check().unwrap_err().problem();
    assert_eq!((problem.status, &*problem.errors[0].field), (400, "limit"));
    assert!(page(1).check().is_ok());
    assert_eq!(parsed(&json!({ "limit": 0 })).limit, 0);
    assert_eq!(parsed(&json!({ "kinds": [1] })).limit, DEFAULT_LIMIT);
    assert_eq!(DEFAULT_LIMIT, 100);

    // the same limits on a filter that an adapter built by hand
    let mut f = Filter {
        limit: 501,
        ..Filter::default()
    };
    f.tags.insert('1', vec!["x".to_owned()]);
    f.kinds = (0..1_001).collect();
    match f.check() {
        Err(ReadError::InvalidFilter { errors }) => {
            let fields: Vec<&str> = errors.iter().map(|e| e.field.as_str()).collect();
            assert_eq!(fields, ["kinds", "#1", "limit"]);
        }
        other => panic!("{other:?}"),
    }
}

// Property: each refused field is named once with its own reason, every bad field of one filter at once, and the
// input is echoed only as a field name cut at 256 characters. Source of truth: docs/spec/api.md#errors.
#[test]
fn every_field_named() {
    let (status, fields) = refused(&json!({
        "ids": ["xyz"],
        "authors": [],
        "since": -5,
        "relay": "http://example.com",
        "order": "random",
        "kinds": [70_000],
    }));
    assert_eq!(status, 400);
    assert_eq!(
        fields,
        ["authors", "ids", "kinds", "order", "relay", "since"]
    );

    let long = format!("#{}", "a".repeat(10_000));
    let (_, fields) = refused(&json!({ long.clone(): ["x"] }));
    assert_eq!(fields, [long.chars().take(256).collect::<String>()]);

    // a repeated key, which a JSON map would hide: one entry, with the first reason, however often it is given
    let limit = "not a number from 0 to 500";
    for (body, named) in [
        (
            r#"{"kinds":[1],"kinds":[2]}"#,
            vec![("kinds", "given twice")],
        ),
        (r#"{"limit":501,"limit":3}"#, vec![("limit", limit)]),
        (r#"{"limit":3,"limit":501}"#, vec![("limit", "given twice")]),
        (
            r#"{"limit":501,"limit":502,"limit":3}"#,
            vec![("limit", limit)],
        ),
        (
            r#"{"limit":3,"since":1,"limit":3,"limit":501,"since":-1}"#,
            vec![("limit", "given twice"), ("since", "given twice")],
        ),
        (
            r#"{"tags":1,"tags":2}"#,
            vec![("tags", "an unknown field; a tag is # and one letter")],
        ),
    ] {
        match Filter::parse(body.as_bytes()) {
            Err(ReadError::InvalidFilter { errors }) => {
                let got: Vec<(&str, &str)> = errors
                    .iter()
                    .map(|e| (e.field.as_str(), e.reason.as_str()))
                    .collect();
                assert_eq!(got, named, "{body}");
            }
            other => panic!("{body} gave {other:?}"),
        }
    }
    // an author key is no event id, and an event reference no author
    let npub = nip19::encode(&Input::Author(PubKey([7; 32])));
    let note = nip19::encode(&Input::Event(EventId([7; 32])));
    assert_eq!(refused(&json!({ "ids": [npub] })).1, ["ids"]);
    assert_eq!(refused(&json!({ "authors": [note] })).1, ["authors"]);
}

// Property: a body that is not a JSON object is one error on the whole filter, never a panic. Source of truth: RFC 8259
// (the grammar of JSON) and NIP-01 (a filter is an object).
#[test]
fn not_an_object() {
    for body in [
        &b""[..],
        b"[]",
        b"null",
        b"1",
        b"\"x\"",
        b"{",
        b"{\"kinds\":[1]",
        b"\xff\xfe",
        b"{} {}",
    ] {
        match Filter::parse(body) {
            Err(ReadError::InvalidFilter { errors }) => {
                assert_eq!(errors.len(), 1, "{body:?}");
                assert_eq!(errors[0].field, "", "{body:?}");
            }
            other => panic!("{body:?} gave {other:?}"),
        }
    }
    assert_eq!(
        parsed(&json!({})),
        Filter {
            limit: 100,
            ..Filter::default()
        }
    );
}

// Property: two filters that ask the same have one canonical JSON whatever the order of their keys and values, the
// spelling of their references, their repeats or their page size, and `parse` of the canonical JSON gives the filter
// again with the default page size. Source of truth: the hand-written canonical text below (keys in byte order, RFC
// 8785 style sorting of the members) and docs/spec/api.md#arrival (one filter hash for `limit=2` and `limit=500`).
#[test]
fn canonical_json() {
    let a = parsed(&json!({
        "limit": 20,
        "#t": ["nostr", "bitcoin", "nostr"],
        "kinds": [7, 1, 7],
        "authors": [hex64(2), hex64(1)],
        "relay": "WSS://Relay.Example.com:443/",
    }));
    let b = parsed(&json!({
        "relay": "wss://relay.example.com",
        "authors": [
            nip19::encode(&Input::Author(PubKey(last_byte(1)))),
            hex64(2),
        ],
        "kinds": [1, 7],
        "#t": ["bitcoin", "nostr"],
        "limit": 20,
    }));
    assert_eq!(a, b);
    assert_eq!(
        a.canonical(),
        format!(
            r##"{{"#t":["bitcoin","nostr"],"authors":["{}","{}"],"kinds":[1,7],"order":"created","relay":"wss://relay.example.com"}}"##,
            hex64(1),
            hex64(2)
        )
    );
    assert_eq!(a.hash(), b.hash());
    assert_eq!(
        parsed(&serde_json::from_str(&a.canonical()).unwrap_or_default()),
        Filter {
            limit: DEFAULT_LIMIT,
            ..a.clone()
        }
    );

    // the page size is no part of the filter, the order is
    let page = |limit: u16, order: &str| {
        parsed(
            &json!({ "kinds": [1, 7], "authors": [hex64(1), hex64(2)], "#t": ["bitcoin", "nostr"],
            "relay": "wss://relay.example.com", "limit": limit, "order": order }),
        )
    };
    assert_eq!(a.hash(), page(500, "created").hash());
    assert_eq!(a.canonical(), page(0, "created").canonical());
    assert_ne!(a.hash(), page(20, "arrival").hash());

    let addr = parsed(
        &json!({ "addresses": [format!("30023:{}:a:b", hex64(3))], "since": 5, "until": 9,
        "search": "x", "order": "arrival" }),
    );
    assert_eq!(
        addr.canonical(),
        format!(
            r#"{{"addresses":["30023:{}:a:b"],"order":"arrival","search":"x","since":5,"until":9}}"#,
            hex64(3)
        )
    );
    assert_eq!(
        parsed(&serde_json::from_str(&addr.canonical()).unwrap_or_default()),
        addr
    );
}
