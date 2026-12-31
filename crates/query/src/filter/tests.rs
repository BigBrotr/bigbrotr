use bigbrotr_core::doc::ProblemDoc;
use serde_json::{Value, json};

use super::*;

/// 2026-12-01T10:00:00Z.
const NOW_MS: i64 = 1_796_119_200_000;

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
    match Filter::parse(json.to_string().as_bytes(), NOW_MS) {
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
    match Filter::parse(json.to_string().as_bytes(), NOW_MS) {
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
    let coordinates: Vec<String> = (0..1_001)
        .map(|n| format!("30023:{}:{n}", hex64(1)))
        .collect();
    assert_eq!(
        refused(&json!({ "coordinates": coordinates })),
        (400, vec!["coordinates".to_owned()])
    );
    assert_eq!(
        parsed(&json!({ "coordinates": coordinates[..1_000] }))
            .coordinates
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
    let page = |limit: u16| parsed(&json!({ "limit": limit, "sort": "arrived_ms" }));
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
        "sort": "random",
        "kinds": [70_000],
    }));
    assert_eq!(status, 400);
    assert_eq!(
        fields,
        ["authors", "ids", "kinds", "relay", "since", "sort"]
    );

    let long = format!("#{}", "a".repeat(10_000));
    let (_, fields) = refused(&json!({ long.clone(): ["x"] }));
    assert_eq!(fields, [long.chars().take(256).collect::<String>()]);

    // a repeated key, which a JSON map would hide: one entry, with the first reason, however often it is given
    let limit = "501 is not a number from 0 to 500";
    for (body, named) in [
        (
            r#"{"kinds":[1],"kinds":[2]}"#,
            vec![("kinds", "it is given twice")],
        ),
        (r#"{"limit":501,"limit":3}"#, vec![("limit", limit)]),
        (
            r#"{"limit":3,"limit":501}"#,
            vec![("limit", "it is given twice")],
        ),
        (
            r#"{"limit":501,"limit":502,"limit":3}"#,
            vec![("limit", limit)],
        ),
        (
            r#"{"limit":3,"since":1,"limit":3,"limit":501,"since":-1}"#,
            vec![
                ("limit", "it is given twice"),
                ("since", "it is given twice"),
            ],
        ),
        (r#"{"tags":1,"tags":2}"#, vec![("tags", &unknown("tags"))]),
    ] {
        match Filter::parse(body.as_bytes(), NOW_MS) {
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

// Property: the answer to a filter with refused fields names the first 20 and how many more there are, and does not grow with
// what was sent: for 8,000 fields it is the one for 21 but for that number, and for a name of 60,000 characters the one for
// its first 256. Source of truth: docs/spec/api.md#errors, the counts of the fields written here.
#[test]
fn twenty_refused_fields_are_named() {
    let answer = |fields: &[String]| {
        let fields: Vec<String> = fields.iter().map(|name| format!("\"{name}\":0")).collect();
        let body = format!("{{{}}}", fields.join(","));
        let refused = Filter::parse(body.as_bytes(), NOW_MS).unwrap_err();
        refused.problem()
    };
    let text = |problem: &ProblemDoc| serde_json::to_string(problem).unwrap();
    let names: Vec<String> = (0..8_000).map(|i| format!("{i:x}")).collect();
    for (n, more) in [
        (20, None),
        (21, Some("and 1 more")),
        (8_000, Some("and 7980 more")),
    ] {
        let problem = answer(&names[..n]);
        let named = problem.errors.iter().map(|e| e.field.as_str());
        let mut want: Vec<&str> = names[..20].iter().map(String::as_str).collect();
        want.extend(more.map(|_| ""));
        assert_eq!(named.collect::<Vec<_>>(), want, "{n}");
        assert_eq!(more, problem.errors.get(20).map(|e| e.reason.as_str()));
    }
    let of_all = text(&answer(&names)).replace("and 7980 more", "and 1 more");
    assert_eq!(of_all, text(&answer(&names[..21])));

    let long = |n: usize| text(&answer(&["x".repeat(n)]));
    assert_eq!(long(60_000), long(256));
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
        match Filter::parse(body, NOW_MS) {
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
            r##"{{"#t":["bitcoin","nostr"],"authors":["{}","{}"],"kinds":[1,7],"relay":"wss://relay.example.com","sort":"created_at"}}"##,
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

    // the page size is no part of the filter, the sort is
    let page = |limit: u16, sort: &str| {
        parsed(
            &json!({ "kinds": [1, 7], "authors": [hex64(1), hex64(2)], "#t": ["bitcoin", "nostr"],
            "relay": "wss://relay.example.com", "limit": limit, "sort": sort }),
        )
    };
    assert_eq!(a.hash(), page(500, "created_at").hash());
    assert_eq!(a.canonical(), page(0, "created_at").canonical());
    assert_ne!(a.hash(), page(20, "arrived_ms").hash());

    let addr = parsed(
        &json!({ "coordinates": [format!("30023:{}:a:b", hex64(3))], "since": 5, "until": 9,
        "search": "x", "sort": "arrived_ms" }),
    );
    assert_eq!(
        addr.canonical(),
        format!(
            r#"{{"coordinates":["30023:{}:a:b"],"search":"x","since":5,"sort":"arrived_ms","until":9}}"#,
            hex64(3)
        )
    );
    assert_eq!(
        parsed(&serde_json::from_str(&addr.canonical()).unwrap_or_default()),
        addr
    );
}

// Property: the filter has the keys of the vocabulary, and an earlier key is refused as every unknown one; `month` is
// short for the first and the last second of the month; each time value of docs/spec/api.md#time-values, as a string,
// is the instant that the table says, and a number is that number of seconds. Source of truth: docs/spec/api.md
// #query-encoding and #names, and `date -u -d <time> +%s` of GNU coreutils (2026-11-01T00:00:00Z is 1793491200,
// 2026-11-30T23:59:59Z 1796083199, 2026-02-28T23:59:59Z 1772323199).
#[test]
fn keys_of_the_vocabulary() {
    let coordinate = format!("30023:{}:a", hex64(3));
    let f = parsed(&json!({ "coordinates": [coordinate], "sort": "arrived_ms" }));
    assert_eq!(
        f.canonical(),
        format!(r#"{{"coordinates":["{coordinate}"],"sort":"arrived_ms"}}"#)
    );
    for (key, value) in [
        ("addresses", json!([coordinate])),
        ("order", json!("created")),
        ("order", json!("created_at")),
    ] {
        let (status, fields) = refused(&json!({ key: value }));
        assert_eq!((status, fields), (400, vec![key.to_owned()]));
    }

    let november = r#"{"since":1793491200,"sort":"created_at","until":1796083199}"#;
    let month = parsed(&json!({ "month": "2026-11" }));
    let days = parsed(&json!({ "since": "2026-11-01", "until": "2026-11-30" }));
    let seconds = parsed(&json!({ "since": 1_793_491_200, "until": 1_796_083_199 }));
    assert_eq!(month.canonical(), november);
    assert_eq!((&month, month.hash()), (&days, seconds.hash()));
    let short = parsed(&json!({ "month": "2026-02" }));
    assert_eq!(short.until, Some(1_772_323_199));

    // a list of names keeps the order of the request, each once
    let named = parsed(&json!({ "ids": [hex64(2), hex64(1), hex64(2)],
        "coordinates": [format!("10002:{}:", hex64(2)), format!("0:{}:", hex64(2)), format!("10002:{}:", hex64(2))] }));
    let ids = [EventId(last_byte(2)), EventId(last_byte(1))];
    let kinds: Vec<u16> = named.coordinates.iter().map(|c| c.kind.0).collect();
    assert_eq!((&named.ids[..], &kinds[..]), (&ids[..], &[10_002, 0][..]));
    let sorted = parsed(&json!({ "ids": [hex64(1), hex64(2)],
        "coordinates": [format!("0:{}:", hex64(2)), format!("10002:{}:", hex64(2))] }));
    assert_eq!(named.hash(), sorted.hash());

    // a span goes back from the request
    let span = parsed(&json!({ "since": "24h", "until": "1h" }));
    assert_eq!(
        (span.since, span.until),
        (Some(1_796_032_800), Some(1_796_115_600))
    );
    let instant = parsed(&json!({ "since": "2026-11-30T23:59:59Z", "until": "1796083199" }));
    assert_eq!(
        (instant.since, instant.until),
        (Some(1_796_083_199), Some(1_796_083_199))
    );

    for (json, fields) in [
        // beside since or until, in any order of the keys, the short form asks twice
        (json!({ "month": "2026-11", "since": 5 }), &["month"][..]),
        (
            json!({ "month": "2026-11", "until": "2026-12" }),
            &["month"],
        ),
        (
            json!({ "month": "2026-11", "since": "x" }),
            &["month", "since"],
        ),
        (json!({ "month": "2026-13" }), &["month"]),
        (json!({ "month": 202_611 }), &["month"]),
        // an empty range is no page of no events
        (json!({ "since": 10, "until": 9 }), &["since"]),
        (json!({ "since": "1h", "until": "2h" }), &["since"]),
        (json!({ "since": "2026-11-28T14:03:11.250Z" }), &["since"]),
        (json!({ "until": "all" }), &["until"]),
        (json!({ "since": 1.5, "until": [1] }), &["since", "until"]),
    ] {
        let (status, mut got) = refused(&json);
        got.sort();
        assert_eq!(
            (status, &got[..]),
            (
                400,
                &fields.iter().map(|f| (*f).to_owned()).collect::<Vec<_>>()[..]
            ),
            "{json}"
        );
    }
    assert!(parsed(&json!({ "since": 9, "until": 9 })).since.is_some());
}

// Property: a bound of the arrival is an instant of the clock in milliseconds, a second, a day and a month as the end
// with their last one, and goes with `sort=arrived_ms` only; `now` starts a walk at the end of the data. The hash takes a span and
// `now` as written, so it is the same at each request, and every other form as its instant. A range that no request can
// read is refused by `parse`; one that a span moves against a date is judged with the window of its page. Source of
// truth: docs/spec/api.md#time-values and #pagination ("one window"), with the epoch seconds computed by hand.
#[test]
fn bounds_of_the_arrival() {
    let arrival = |fields: Value| {
        let mut json = json!({ "sort": "arrived_ms" });
        for (k, v) in fields.as_object().unwrap() {
            json[k] = v.clone();
        }
        json
    };
    for (value, first, last) in [
        (json!(1_795_874_591), 1_795_874_591_000, 1_795_874_591_999),
        (
            json!("2026-11-28T14:03:11.250Z"),
            1_795_874_591_250,
            1_795_874_591_250,
        ),
        (json!("2026-11-30"), 1_795_996_800_000, 1_796_083_199_999),
        (json!("2026-11"), 1_793_491_200_000, 1_796_083_199_999),
    ] {
        let f = parsed(&arrival(
            json!({ "arrived_since": value, "arrived_until": value }),
        ));
        assert_eq!(
            (f.arrived_since, f.arrived_until),
            (Some(first), Some(last)),
            "{value}"
        );
        assert!(f.written.is_empty() && f.check().is_ok(), "{value}");
    }

    let at =
        |now_ms: i64, json: &Value| Filter::parse(json.to_string().as_bytes(), now_ms).unwrap();
    for written in [
        json!({ "since": "24h", "kinds": [1] }),
        arrival(json!({ "arrived_since": "now", "arrived_until": "2026-12-31" })),
        arrival(json!({ "arrived_since": "30d", "arrived_until": "1h" })),
        arrival(json!({ "arrived_since": "30d", "arrived_until": "now" })),
    ] {
        let (one, later) = (at(NOW_MS, &written), at(NOW_MS + 3_600_000, &written));
        assert_ne!(one.written, BTreeMap::new());
        assert_eq!(
            (one.canonical(), one.hash()),
            (later.canonical(), later.hash())
        );
    }
    let hour = at(NOW_MS, &json!({ "since": "1h" }));
    let canonical = serde_json::from_str(&hour.canonical()).unwrap();
    assert_eq!(at(NOW_MS, &canonical), hour);
    assert_eq!(
        hour.since,
        Some(u64::try_from(NOW_MS / 1000).unwrap() - 3_600)
    );
    let instant = at(NOW_MS, &json!({ "since": hour.since }));
    assert_ne!(instant.hash(), hour.hash());

    let field = |name: &str| (400, vec![name.to_owned()]);
    for (bad, name) in [
        (
            json!({ "arrived_since": "1h", "arrived_until": "24h" }),
            "arrived_since",
        ),
        (
            json!({ "arrived_since": "2026-12", "arrived_until": "2026-11" }),
            "arrived_since",
        ),
        (json!({ "arrived_until": "all" }), "arrived_until"),
        (
            json!({ "arrived_since": 1_795_874_591_250_u64 }),
            "arrived_since",
        ),
        (json!({ "arrived_since": -1 }), "arrived_since"),
        (json!({ "since": "all" }), "since"),
    ] {
        assert_eq!(refused(&arrival(bad.clone())), field(name), "{bad}");
    }
    let judged = |f: &Filter| -> Vec<String> {
        match f.check() {
            Err(ReadError::InvalidFilter { errors }) => {
                errors.into_iter().map(|e| e.field).collect()
            }
            other => panic!("{f:?} gave {other:?}"),
        }
    };
    let moved = parsed(&json!({ "since": "1h", "until": "2026-11" }));
    assert_eq!(judged(&moved), ["since"]);
    let by_created_at = parsed(&json!({ "arrived_since": "now", "arrived_until": "2026-11" }));
    assert_eq!(judged(&by_created_at), ["arrived_since", "arrived_until"]);
}

// Property: an event meets a filter when each field of it holds one of its values, in whatever order the client wrote
// them, and by the first value of a tag alone. Source of truth: NIP-01 ("&&" between the fields, one item in common for a
// list) and the event of this test.
#[test]
fn an_event_that_arrives() {
    let key = |n: u8| PubKey([n; 32]);
    let event = Event {
        id: EventId([9; 32]),
        pubkey: key(5),
        created_at: 100,
        kind: bigbrotr_core::Kind(3),
        tags: ["m", "b", "z"]
            .map(|v| vec!["p".to_owned(), v.to_owned(), "second".to_owned()])
            .into(),
        content: String::new(),
        sig: [0; 64],
    };
    let hex = |n: u8| hex::encode([n; 32]);
    for (filter, is_met) in [
        (json!({}), true),
        (json!({ "kinds": [7, 3, 1] }), true),
        (json!({ "kinds": [7, 1] }), false),
        (json!({ "authors": [hex(8), hex(5), hex(1)] }), true),
        (json!({ "authors": [hex(8), hex(1)] }), false),
        (json!({ "ids": [hex(10), hex(9), hex(1)] }), true),
        (json!({ "ids": [hex(10)] }), false),
        (json!({ "since": 100, "until": 100 }), true),
        (json!({ "since": 101 }), false),
        (json!({ "until": 99 }), false),
        (json!({ "#p": ["y", "c", "b", "a"] }), true),
        (json!({ "#p": ["y", "second", "a"] }), false),
        (json!({ "#e": ["b"] }), false),
        (json!({ "#p": ["z"], "#e": ["b"] }), false),
        (
            json!({ "#p": ["z"], "kinds": [3], "authors": [hex(5)] }),
            true,
        ),
    ] {
        let got = parsed(&filter).matches(&event);
        assert_eq!(got, is_met, "{filter}");
    }
}

// Property: a filter of a Nostr client takes the fields of NIP-01 and NIP-50 and no extension of the core, and a limit
// over the largest page is the largest page; what is no number is refused as by `parse`. Source of truth: NIP-01 (the
// fields of a filter), NIP-50 (`search`), NIP-11 (`max_limit`: "the relay server will clamp each filter's `limit` value
// to this number").
#[test]
fn nostr_filters() {
    let limit = |json: &str| Filter::parse_nostr(json.as_bytes(), 0).map(|f| f.limit);
    for (json, want) in [
        ("{}", 100),
        (r#"{"limit": 0}"#, 0),
        (r#"{"limit": 500}"#, 500),
        (r#"{"limit": 501}"#, 500),
        (r#"{"limit": 18446744073709551615}"#, 500),
        (
            r##"{"kinds": [1], "#e": ["x"], "since": 1, "until": 2, "search": "word"}"##,
            100,
        ),
    ] {
        assert_eq!(limit(json).unwrap(), want, "{json}");
    }
    for json in [
        r#"{"limit": -1}"#,
        r#"{"limit": "5"}"#,
        r#"{"kinds": []}"#,
        r#"{"relay": "wss://relay.example.org"}"#,
        r#"{"sort": "arrived_ms"}"#,
        r#"{"month": "2026-03"}"#,
        r#"{"arrived_since": 1}"#,
        r##"{"#ee": ["x"]}"##,
        "[]",
    ] {
        assert!(limit(json).is_err(), "{json}");
    }
}

// Property: `with` takes the one expansion `relays`, in the JSON, as a parameter and as the flag; any other name, an
// empty list and a text that is no list are refused with the field `with`. With it a page has at most 100 events. It
// selects no event: the canonical JSON, and so the cursor, is that of the filter without it. Source of truth:
// docs/spec/api.md#res-events (`with=relays`), written by hand.
#[test]
fn with_relays() {
    let pairs =
        |with: &str| [("kinds", "1"), ("with", with)].map(|(n, v)| (n.to_owned(), v.to_owned()));
    let plain = Filter::parse(br#"{"kinds":[1]}"#, 0).unwrap();
    let asked = Filter {
        with_relays: true,
        ..plain.clone()
    };
    let json = Filter::parse(br#"{"kinds":[1],"with":["relays"]}"#, 0).unwrap();
    assert_eq!(json, asked);
    assert_eq!(Filter::of_parameters(&pairs("relays"), 0).unwrap(), asked);
    assert_eq!(plain.clone().with("relays").unwrap(), asked);
    assert_eq!(asked.canonical(), plain.canonical());

    let field = |refused: Result<Filter, ReadError>| match refused {
        Err(ReadError::InvalidFilter { errors }) => errors[0].field.clone(),
        other => panic!("{other:?}"),
    };
    for refused in [
        &br#"{"with":["fields"]}"#[..],
        br#"{"with":[]}"#,
        br#"{"with":"relays"}"#,
        br#"{"with":[["relays"]]}"#,
    ] {
        assert_eq!(field(Filter::parse(refused, 0)), "with");
    }
    assert_eq!(field(plain.clone().with("fields")), "with");
    assert_eq!(field(plain.clone().with("relays,fields")), "with");
    assert_eq!(field(Filter::of_parameters(&pairs("fields"), 0)), "with");

    let limit = |limit: u16, with_relays: bool| {
        Filter {
            limit,
            with_relays,
            ..plain.clone()
        }
        .check()
    };
    assert!(limit(100, true).is_ok() && limit(500, false).is_ok());
    assert!(
        matches!(limit(101, true), Err(ReadError::InvalidFilter { errors }) if errors[0].field == "limit")
    );
}

// Property: the citation of a count writes a time as a person reads it: a whole month as the month, an end at the edge of
// a day as the day, any other one with its time of day, and a number of seconds past the year 9999 as it is. Source of
// truth: docs/spec/api.md#cut, the dates by hand.
#[test]
fn words_of_a_time() {
    // 2025-12-01 00:00:00 UTC
    let day = 1_764_547_200_u64;
    for (since, until, words) in [
        (Some(day), Some(day + 31 * 86_400 - 1), "2025-12"),
        (Some(day), Some(day + 86_399), "2025-12-01..2025-12-01"),
        (
            Some(day),
            Some(day + 86_400),
            "2025-12-01..2025-12-02 00:00:00 UTC",
        ),
        (Some(day + 3_661), None, "2025-12-01 01:01:01 UTC.."),
        (None, Some(1 << 60), "..1152921504606846976"),
        (None, None, ""),
    ] {
        let mut json = json!({});
        for (key, at) in [("since", since), ("until", until)] {
            if let Some(at) = at {
                json[key] = at.into();
            }
        }
        assert_eq!(parsed(&json).words(), words, "{json}");
    }
}
