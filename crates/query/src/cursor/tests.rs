use serde_json::json;

use super::*;

fn filter(json: serde_json::Value) -> Filter {
    match Filter::parse(json.to_string().as_bytes(), 0) {
        Ok(f) => f,
        Err(e) => panic!("{json} gave {e:?}"),
    }
}

fn key() -> Key {
    Key {
        at: 1_796_812_937,
        id: EventId([0xab; 32]),
    }
}

/// The field and reason of a cursor text that `parse` refuses.
fn refused(text: &str) -> String {
    match Cursor::parse(text) {
        Err(ReadError::InvalidFilter { errors }) => {
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].field, "cursor");
            errors[0].reason.clone()
        }
        other => panic!("{text:?} gave {other:?}"),
    }
}

// Property: a cursor gives its position only to the filter it was made for: filter B gets `400
// cursor-filter-mismatch` with a cursor of filter A, and A written with its keys and values in another order, or with
// another page size, gets the position. Source of truth: docs/spec/api.md#pagination (the cursor carries the hash of
// the canonical JSON of the filter), docs/spec/api.md#arrival (`limit=2`, then `limit=500` with its cursor) and
// docs/spec/security.md#input-limits.
#[test]
fn bound_to_filter() {
    let a = filter(json!({ "kinds": [1, 7], "#t": ["nostr"], "limit": 20, "since": 10 }));
    let a_reordered =
        filter(json!({ "since": 10, "limit": 20, "#t": ["nostr"], "kinds": [7, 1, 7] }));
    let b = filter(json!({ "kinds": [1, 7], "#t": ["nostr"], "limit": 20, "since": 11 }));

    let text = Cursor::after(&a, key()).to_string();
    let cursor = Cursor::parse(&text).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(cursor.key(&a_reordered).ok(), Some(key()));
    let a_500 = filter(json!({ "kinds": [1, 7], "#t": ["nostr"], "limit": 500, "since": 10 }));
    assert_eq!(cursor.key(&a_500).ok(), Some(key()));
    assert!(matches!(
        cursor.key(&b),
        Err(ReadError::CursorFilterMismatch)
    ));
    assert_eq!(cursor.key(&b).err().map(|e| e.problem().status), Some(400));

    // every field of a filter that selects rows is part of it, the order too
    for other in [
        json!({ "kinds": [1], "#t": ["nostr"], "limit": 20, "since": 10 }),
        json!({ "kinds": [1, 7], "#t": ["nostr", "x"], "limit": 20, "since": 10 }),
        json!({ "kinds": [1, 7], "#r": ["nostr"], "limit": 20, "since": 10 }),
        json!({ "kinds": [1, 7], "#t": ["nostr"], "limit": 20, "since": 10, "sort": "arrived_ms" }),
        json!({ "kinds": [1, 7], "#t": ["nostr"], "limit": 20, "since": 10, "until": 99 }),
    ] {
        assert!(
            matches!(
                cursor.key(&filter(other.clone())),
                Err(ReadError::CursorFilterMismatch)
            ),
            "{other}"
        );
    }
}

// Property: a cursor written by hand moves the position and nothing else: a forged position with the right hash is a
// position, a changed hash is a mismatch, and the same cursor given twice gives the same position (the server keeps no
// state that a replay could change). Source of truth: docs/spec/api.md#pagination ("a cursor is opaque").
#[test]
fn forged_and_replayed() {
    let a = filter(json!({ "authors": [format!("{:064x}", 5)] }));
    let wire = |at: u64, id: &str, f: &str| {
        b64url(json!({ "k": [at, id], "f": f }).to_string().as_bytes())
    };
    let hash = hex::encode(a.hash());

    let forged = wire(7, &"cd".repeat(32), &hash);
    let cursor = Cursor::parse(&forged).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        cursor.key(&a).ok(),
        Some(Key {
            at: 7,
            id: EventId([0xcd; 32])
        })
    );
    // the replay of one cursor: the same position each time
    assert_eq!(Cursor::parse(&forged).ok(), Some(cursor.clone()));
    assert_eq!(cursor.key(&a).ok(), cursor.key(&a).ok());

    let mut other = a.hash();
    other[7] ^= 1;
    let tampered = wire(7, &"cd".repeat(32), &hex::encode(other));
    let tampered = Cursor::parse(&tampered).unwrap_or_else(|e| panic!("{e:?}"));
    assert!(matches!(
        tampered.key(&a),
        Err(ReadError::CursorFilterMismatch)
    ));
}

// Property: a text that no page wrote is `400 invalid-filter` on the field `cursor`, before any read: truncated,
// padded, of another alphabet, over 512 bytes, of another JSON shape or with ids of another spelling. Source of truth:
// docs/spec/security.md#input-limits (a cursor is at most 512 bytes after decoding) and RFC 4648, section 5
// (base64url, no padding).
#[test]
fn malformed() {
    let a = filter(json!({ "kinds": [1] }));
    let good = Cursor::after(&a, key()).to_string();
    assert!(good.len() < MAX_CHARS);
    let wire = |v: serde_json::Value| b64url(v.to_string().as_bytes());
    let hash = hex::encode(a.hash());
    let id = "ab".repeat(32);

    // truncated: at every length, never a cursor of a page
    for n in 0..good.len() {
        assert!(Cursor::parse(&good[..n]).is_err(), "{n}");
    }
    assert_eq!(
        refused(&format!("{good}=")),
        "it is not base64url without padding"
    );
    assert_eq!(
        refused(&format!("{good}+")),
        "it is not base64url without padding"
    );
    assert_eq!(refused("é"), "it is not base64url without padding");
    // 4n + 1 characters, and bits after the last byte that are not zero: another spelling of the same bytes
    assert_eq!(refused("A"), "it is not base64url without padding");
    assert_eq!(refused("AB"), "it is not base64url without padding");

    // the size limit counts the decoded bytes: 512 decode, 513 are refused before they are decoded
    let pad = |n: usize| {
        let base = json!({ "k": [1, id], "f": hash }).to_string();
        let mut text = base.clone();
        text.insert_str(1, &" ".repeat(n - base.len()));
        text
    };
    assert_eq!(pad(512).len(), 512);
    let at_limit = b64url(pad(512).as_bytes());
    assert!(Cursor::parse(&at_limit).is_ok());
    assert_eq!(
        refused(&b64url(pad(513).as_bytes())),
        "longer than 512 bytes"
    );
    assert_eq!(refused(&"A".repeat(1 << 20)), "longer than 512 bytes");

    for v in [
        json!({ "k": [1, id] }),
        json!({ "f": hash }),
        json!({ "k": [1, id], "f": hash, "x": 1 }),
        json!({ "k": [1, id, 3], "f": hash }),
        json!({ "k": [-1, id], "f": hash }),
        json!({ "k": ["1", id], "f": hash }),
        json!({ "k": [1, id.to_uppercase()], "f": hash }),
        json!({ "k": [1, &id[2..]], "f": hash }),
        json!({ "k": [1, id], "f": hash.to_uppercase() }),
        json!({ "k": [1, id], "f": format!("{hash}00") }),
        json!([1, id, hash]),
    ] {
        assert_eq!(
            refused(&wire(v.clone())),
            "it is not a cursor of a page",
            "{v}"
        );
    }
    assert_eq!(
        refused(&b64url(b"\xff\x00")),
        "it is not a cursor of a page"
    );
}

// Property: `b64url` and `from_b64url` are inverse on every length, and match the base64url of RFC 4648. Source of
// truth: the test vectors of RFC 4648, section 10, in the URL alphabet with no padding.
#[test]
fn base64url() {
    for (plain, coded) in [
        ("", ""),
        ("f", "Zg"),
        ("fo", "Zm8"),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg"),
        ("fooba", "Zm9vYmE"),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(b64url(plain.as_bytes()), coded);
        assert_eq!(from_b64url(coded), Some(plain.as_bytes().to_vec()));
    }
    let all: Vec<u8> = (0..=255).collect();
    assert_eq!(b64url(&[0xfb, 0xff]), "-_8");
    assert_eq!(from_b64url(&b64url(&all)), Some(all));
}

// Property: the cursor of a filter with a span holds the window of page 1, and gives it to the same filter an hour
// later; one of `now` holds the end at which its walk began. A cursor without those instants, or with others than the
// filter has, is no cursor of its page, and a filter of instants alone has none. Source of truth:
// docs/spec/api.md#pagination ("All pages of a walk have one window").
#[test]
fn holds_the_window_of_page_one() {
    let at = |json: &serde_json::Value, hours: i64| {
        let now_ms = 1_796_812_937_104 + hours * 3_600_000;
        Filter::parse(json.to_string().as_bytes(), now_ms).unwrap()
    };
    let span = json!({ "kinds": [1], "since": "24h", "until": "2h" });
    let (one, later) = (at(&span, 0), at(&span, 1));
    assert_eq!(
        (one.since, one.until),
        (Some(1_796_726_537), Some(1_796_805_737))
    );
    assert_ne!(one.since, later.since);
    let next = Cursor::after(&one, key());
    let cursor = Cursor::parse(&next.to_string()).unwrap();
    assert_eq!(cursor.key(&later).unwrap(), key());
    assert_eq!(cursor.window(&later), one);
    // the page after it has the same window
    let again = Cursor::after(&cursor.window(&later), key());
    assert_eq!(again.to_string(), next.to_string());

    let now = json!({ "sort": "arrived_ms", "arrived_since": "now" });
    let cursor = Cursor::after(&at(&now, 0), key());
    assert_eq!(cursor.window(&at(&now, 1)).arrived_since, Some(key().at));

    let hash = hex::encode(one.hash());
    let by_hand = |b: serde_json::Value| {
        let wire = json!({ "k": [7, "cd".repeat(32)], "f": hash, "b": b });
        Cursor::parse(&b64url(wire.to_string().as_bytes()))
    };
    for b in [json!([]), json!([1]), json!([1, 2, 3])] {
        let cursor = by_hand(b.clone()).unwrap();
        assert!(
            matches!(cursor.key(&one), Err(ReadError::InvalidFilter { .. })),
            "{b}"
        );
    }
    assert!(by_hand(json!([-1, 2])).is_err());
    let instants = at(&json!({ "kinds": [1], "since": 10 }), 0);
    assert!(Cursor::after(&instants, key()).bounds.is_empty());
}
