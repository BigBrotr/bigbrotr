//! What a person who chooses a relay reads of it: the facts of its NIP-11 document, what it asks, and what it did with
//! the event of the write probe (docs/spec/api.md#relay-facts), in the relay document, on its checks page and in the
//! relay list, read as `reader`. Each expected value is stated from the rows that the test writes and the text of the
//! specification.

use bigbrotr_core::doc::{
    Asks, Health, MissingWord, Network, RelayDoc, RelayItem, RelayState, RelaysBy, Written,
};
use bigbrotr_store::Store;
use bigbrotr_store::lookup::{self, CheckFilter, LookupError, RelayFilter, Scope};
use bigbrotr_store::pg::rows::relay_status::Socket;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use crate::fixture;
use crate::world::{
    Chk, DAY, HOUR, MIN, NOW, R, Status, ch, checks, discovered, pg, registry, status, url,
};

const EVERY: &str = r#"{"software":"https://example.com/\u0001relay","version":"1.0.4","declared_nips":[1,11,40,77],"limitation":{"max_limit":500,"max_message_length":131072,"auth_required":false,"payment_required":true,"restricted_writes":false},"retention":[{"kinds":[1,[5,7]],"time":7776000},{"time":31536000}]}"#;
const ONE_KEY: &str = r#"{"limitation":{"max_limit":1000}}"#;
const NULL_TIME: &str = r#"{"retention":[{"time":null}]}"#;

/// The document `n` with these `facts` under rule version `rules`.
async fn document(db: &TempDb, n: u8, facts: &str, rules: u8) {
    let sql = format!(
        "INSERT INTO docs (sha256, body, first_at, facts, rule_version) VALUES \
         (unhex('{}'), 'body {n}', now64(3), '{}', {rules})",
        hex::encode([n; 32]),
        facts.replace('\\', "\\\\").replace('\'', "\\'")
    );
    ch(db, &sql).await;
}

/// The `nip11` check of `relay` at `at` with the `status`, the document `n` and one conformance code.
async fn fetch(db: &TempDb, relay: u32, at: i64, status: &str, n: Option<u8>) {
    let doc = n.map_or("NULL".to_owned(), |n| {
        format!("unhex('{}')", hex::encode([n; 32]))
    });
    let (code, reason) = match status {
        "ok" => ("['type limitation.max_limit']", ""),
        "skip" => ("[]", "monitor"),
        _ => ("[]", "http"),
    };
    let sql = format!(
        "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, doc, conformance, \
           rule_version) \
         SELECT 'nip11', host, id, fromUnixTimestamp64Milli({at}), 1, 1, 1, '{status}', '{reason}', {doc}, {code}, 1 \
         FROM relays WHERE id = {relay}"
    );
    ch(db, &sql).await;
}

fn relay(id: u32) -> R {
    R::active(id, &format!("wss://r{id}.example.com"), id, "up")
}

async fn document_of(store: &Store, id: u32) -> Result<RelayDoc, LookupError> {
    let url = url(&relay(id).url);
    lookup::relay(store, &url, &discovered(), NOW).await
}

/// The items of the list of `filter`, by the number in the URL.
async fn items(store: &Store, filter: RelayFilter) -> Vec<(u32, RelayItem)> {
    let doc = lookup::relays(store, &discovered(), &filter, 100, None, NOW).await;
    let of = |i: RelayItem| {
        let id = i.url.trim_start_matches("wss://r");
        let id = id.split('.').next().unwrap().parse().unwrap();
        (id, i)
    };
    let mut items: Vec<(u32, RelayItem)> = doc.unwrap().items.into_iter().map(of).collect();
    items.sort_by_key(|(id, _)| *id);
    items
}

fn known() -> RelayFilter {
    RelayFilter {
        scope: Some(Scope::Known),
        ..RelayFilter::default()
    }
}

/// The fields of a NIP-11 document in `of`, one key for each.
fn facts_of(of: &Value) -> Value {
    json!({
        "software": of["software"],
        "version": of["version"],
        "declared_nips": of["declared_nips"],
        "limitation": of["limitation"],
        "retention": of["retention"],
    })
}

// Property: `latest.nip11` and the `nip11` items of the checks page hold the stored facts key for key, with the codes
// and the rule version of their own row; a failed fetch and a document that no rule was read on give no field, and a body
// that was read again gives the facts of the newer rules. Source of truth: docs/spec/api.md#res-relay and the JSON
// texts above, which no code of the lookup writes.
#[tokio::test]
async fn nip11_facts() {
    let db = fixture::database().await;
    db.make_views().await;
    registry(&db, &[1, 2, 3, 4, 5, 6].map(relay)).await;
    let none = json!({"software": null, "version": null, "declared_nips": null, "limitation": null, "retention": null});
    let of = |facts: &str| {
        let mut all = none.clone();
        let stated: Value = serde_json::from_str(facts).unwrap();
        for (key, value) in stated.as_object().unwrap() {
            all[key] = value.clone();
        }
        all
    };
    for (n, facts, rules) in [
        (1, EVERY, 1),
        (2, ONE_KEY, 1),
        (3, NULL_TIME, 1),
        // the same body by the rules 1, then by the rules 2
        (5, ONE_KEY, 1),
        (5, NULL_TIME, 2),
        (6, "", 0),
    ] {
        document(&db, n, facts, rules).await;
    }
    for n in [1, 2, 3, 5, 6] {
        fetch(&db, u32::from(n), NOW - HOUR, "ok", Some(n)).await;
    }
    fetch(&db, 4, NOW - 2 * HOUR, "ok", Some(1)).await;
    fetch(&db, 4, NOW - HOUR, "fail", None).await;

    let store = db.store_as(&db.reader().await).await;
    for (id, status, want) in [
        (1, "ok", of(EVERY)),
        (2, "ok", of(ONE_KEY)),
        (3, "ok", of(NULL_TIME)),
        (4, "fail", none.clone()),
        (5, "ok", of(NULL_TIME)),
        (6, "ok", none.clone()),
    ] {
        let doc = document_of(&store, id).await.unwrap();
        let latest = serde_json::to_value(doc.latest.nip11.unwrap()).unwrap();
        assert_eq!(facts_of(&latest), want, "{id}");
        let codes = match status {
            "ok" => json!(["type limitation.max_limit"]),
            _ => json!([]),
        };
        let row = json!([
            latest["status"],
            latest["conformance_errors"],
            latest["rule_version"]
        ]);
        assert_eq!(row, json!([status, codes, 1]), "{id}");
        let page = url(&relay(id).url);
        let page = lookup::checks(&store, &page, &CheckFilter::default(), 10, None, NOW).await;
        let items = serde_json::to_value(page.unwrap().items).unwrap();
        assert_eq!(facts_of(&items[0]), want, "{id}");
        if id == 4 {
            assert_eq!(facts_of(&items[1]), of(EVERY));
        }
    }
}

// Property: the list gives the document of the latest check that ran, as the relay document does: none after a failed
// fetch, and the last one before a check that did not run; the filters on what a relay states read it. Source of truth:
// docs/spec/api.md#res-relays, on four relays by hand.
#[tokio::test]
async fn relay_list_nip11() {
    let db = fixture::database().await;
    db.make_views().await;
    registry(&db, &[1, 2, 3, 4].map(relay)).await;
    document(&db, 1, EVERY, 1).await;
    for id in [1, 2, 3] {
        fetch(&db, id, NOW - 3 * HOUR, "ok", Some(1)).await;
    }
    fetch(&db, 2, NOW - 2 * HOUR, "fail", None).await;
    fetch(&db, 3, NOW - 2 * HOUR, "skip", None).await;

    let store = db.store_as(&db.reader().await).await;
    let stated = Some((
        "https://example.com/\u{1}relay".to_owned(),
        "1.0.4".to_owned(),
        vec![1, 11, 40, 77],
    ));
    let all = items(&store, known()).await;
    for ((id, item), has_document) in all.iter().zip([true, false, true, false]) {
        let got = (
            item.software.clone(),
            item.version.clone(),
            item.declared_nips.clone(),
        );
        let got = match got {
            (Some(software), Some(version), Some(nips)) => Some((software, version, nips)),
            (None, None, None) => None,
            got => panic!("{id}: {got:?}"),
        };
        assert_eq!(got, stated.clone().filter(|_| has_document), "{id}");
        let latest = document_of(&store, *id).await.unwrap().latest.nip11;
        let latest = latest.and_then(|l| Some((l.software?, l.version?, l.declared_nips?)));
        assert_eq!(got, latest, "{id}");
        // 11 is tested by a fetch that worked, not by the document
        assert_eq!(
            item.tested_nips,
            if has_document { vec![11] } else { vec![] },
            "{id}"
        );
    }
    let of = |filter: RelayFilter| async {
        let items = items(&store, filter).await;
        items.into_iter().map(|(id, _)| id).collect::<Vec<u32>>()
    };
    for (what, filter) in [
        (
            "a declared NIP",
            RelayFilter {
                nip: Some(40),
                ..known()
            },
        ),
        (
            "a payment",
            RelayFilter {
                requires: Some(Asks::Payment),
                ..known()
            },
        ),
        (
            "the software, in any case",
            RelayFilter {
                software: Some("HTTPS://example.com/\u{1}relay".to_owned()),
                ..known()
            },
        ),
    ] {
        assert_eq!(of(filter).await, [1, 3], "{what}");
    }
    assert_eq!(
        of(RelayFilter {
            requires: Some(Asks::Auth),
            ..known()
        })
        .await,
        [0; 0]
    );
}

// Property: a filter on the software finds the relays that state it as its whole text, and as the name that the pages
// print for it, in any case, and no other. Source of truth: docs/spec/api.md#res-relays, on texts that relays state.
#[tokio::test]
async fn software_by_its_name() {
    let db = fixture::database().await;
    registry(&db, &(1..=6).map(relay).collect::<Vec<_>>()).await;
    for (id, software) in [
        (1, "git+https://github.com/hoytech/strfry.git"),
        (2, "strfry"),
        (3, "https://github.com/fiatjaf/khatru/"),
        (4, "https://strfry.example/other"),
        (5, "https://git.sr.ht/~gheartsfield/nostr-rs-relay"),
        (6, ""),
    ] {
        document(&db, id, &json!({ "software": software }).to_string(), 1).await;
        fetch(&db, u32::from(id), NOW - HOUR, "ok", Some(id)).await;
    }
    let store = db.store_as(&db.reader().await).await;
    for (software, want) in [
        ("strfry", vec![1, 2]),
        ("Khatru", vec![3]),
        ("nostr-rs-relay", vec![5]),
        ("git+https://github.com/hoytech/strfry.git", vec![1]),
        ("github.com", vec![]),
    ] {
        let filter = RelayFilter {
            software: Some(software.to_owned()),
            ..known()
        };
        let found = items(&store, filter).await;
        let found: Vec<u32> = found.into_iter().map(|(id, _)| id).collect();
        assert_eq!(found, want, "{software}");
    }
}

// Property: a stored value of another shape is the problem of the lookup, for the relay and for its checks page, and no
// field of it is given. Source of truth: docs/spec/census.md#check-result (`facts` is a JSON object, a limit a number).
#[tokio::test]
async fn nip11_facts_refused() {
    let db = fixture::database().await;
    db.make_views().await;
    registry(&db, &[1, 2, 3].map(relay)).await;
    document(&db, 1, r#"["strfry"]"#, 1).await;
    document(
        &db,
        2,
        r#"{"software":"strfry","limitation":{"max_limit":"500"}}"#,
        1,
    )
    .await;
    document(&db, 3, ONE_KEY, 1).await;
    for n in [1_u8, 2, 3] {
        fetch(&db, u32::from(n), NOW - HOUR, "ok", Some(n)).await;
    }
    let store = db.store_as(&db.reader().await).await;
    let refused = |e: &LookupError| matches!(e, LookupError::Row { view: "docs", .. });
    for id in [1, 2] {
        let doc = document_of(&store, id).await;
        assert!(doc.as_ref().is_err_and(refused), "{id}: {doc:?}");
        let page = url(&relay(id).url);
        let page = lookup::checks(&store, &page, &CheckFilter::default(), 10, None, NOW).await;
        assert!(page.as_ref().is_err_and(refused), "{id}: {page:?}");
    }
    document_of(&store, 3).await.unwrap();
}

/// A check of the write probe of `relay` for the event `event`.
async fn probe(
    db: &TempDb,
    relay: u32,
    kind: &str,
    at: i64,
    event: u8,
    (status, reason): (&str, &str),
) {
    let sql = format!(
        "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, reason, probe_event) \
         SELECT '{kind}', host, id, fromUnixTimestamp64Milli({at}), 1, 1, 1, '{status}', '{reason}', unhex('{}') \
         FROM relays WHERE id = {relay}",
        hex::encode([event; 32])
    );
    ch(db, &sql).await;
}

// Property: `writes` joins the checks of one probe event alone and says what the table of the specification says, in
// the relay document and in the list, with the time of the check that it rests on; a refusal of the newest event comes
// first; without a write in 30 days the field says `not_tested`, never "no". Source of truth: the table of
// docs/spec/census.md#write-probe, read by hand for each relay.
#[tokio::test]
async fn write_probe_words() {
    const OK: (&str, &str) = ("ok", "");
    const MISSING: (&str, &str) = ("fail", "missing");
    const SKIPPED: (&str, &str) = ("skip", "dependency");
    let db = fixture::database().await;
    db.make_views().await;
    registry(&db, &(1..=14).map(relay).collect::<Vec<_>>()).await;
    let (first, second) = (NOW - DAY - HOUR, NOW - HOUR);
    // The two probes of a relay: the event 1 a day ago, and the event 2, whose write reads the event 1 again.
    let two = |stored: [(&'static str, &'static str); 2],
               retained: (&'static str, &'static str)| {
        [
            ("write", first, 1, OK),
            ("stored", first + MIN, 1, stored[0]),
            ("retained", second - MIN, 1, retained),
            ("write", second, 2, OK),
            ("stored", second + MIN, 2, stored[1]),
        ]
    };
    let cases: [(u32, Vec<_>); 12] = [
        (1, two([OK, OK], OK).to_vec()),
        (2, two([OK, OK], MISSING).to_vec()),
        // not found at once, then found a day later: it does store events
        (3, two([MISSING, MISSING], OK).to_vec()),
        (4, two([MISSING, OK], MISSING).to_vec()),
        // the read a day later did not run: the newest event alone says something
        (5, two([OK, MISSING], SKIPPED).to_vec()),
        (
            6,
            vec![("write", second, 2, OK), ("stored", second + MIN, 2, OK)],
        ),
        (
            7,
            vec![
                ("write", second, 2, ("ok", "after-auth")),
                ("stored", second + MIN, 2, SKIPPED),
            ],
        ),
        // kept the event before, and refuses the newest
        (8, {
            let mut rows = two([OK, OK], OK).to_vec();
            rows.truncate(3);
            rows.push(("write", second, 2, ("fail", "blocked")));
            rows
        }),
        (9, vec![("write", second, 2, ("fail", "timeout"))]),
        // the probe did not run, and one that ran 31 days ago
        (10, vec![("write", second, 2, ("skip", "disabled"))]),
        (11, vec![("write", NOW - 31 * DAY, 2, OK)]),
        // the event before was found at once; the newest was taken, and no read of either ran after it
        (14, {
            let mut rows = two([OK, OK], SKIPPED).to_vec();
            rows[4].3 = SKIPPED;
            rows
        }),
    ];
    for (id, rows) in &cases {
        for (kind, at, event, says) in rows {
            probe(&db, *id, kind, *at, *event, *says).await;
        }
    }
    // the reads of two events are never joined: the stored one of the event 1, and the retained one of the event 9
    probe(&db, 12, "write", second, 2, OK).await;
    probe(&db, 12, "stored", second + MIN, 2, OK).await;
    probe(&db, 12, "retained", second - MIN, 9, MISSING).await;

    let store = db.store_as(&db.reader().await).await;
    let list = items(&store, known()).await;
    let day = Some(u32::try_from((second - first) / 1000 - 120).unwrap());
    let read = second - MIN;
    for (id, want) in [
        (
            1,
            Some((Written::Kept, "stored, kept 24 h", day, None, read)),
        ),
        (
            2,
            Some((Written::Gone, "stored, gone after 24 h", day, None, read)),
        ),
        (
            3,
            Some((
                Written::ReadableLate,
                "stored, readable late",
                day,
                None,
                read,
            )),
        ),
        (
            4,
            Some((
                Written::NotReadable,
                "accepted, not readable after 24 h",
                day,
                None,
                read,
            )),
        ),
        (
            5,
            Some((
                Written::NotReadableYet,
                "not readable yet",
                None,
                None,
                second + MIN,
            )),
        ),
        (
            6,
            Some((Written::Stored, "stored", None, None, second + MIN)),
        ),
        (
            7,
            Some((
                Written::Accepted,
                "accepted",
                None,
                Some("after-auth"),
                second,
            )),
        ),
        (
            8,
            Some((Written::Refused, "refused", None, Some("blocked"), second)),
        ),
        (
            9,
            Some((
                Written::NoAnswer,
                "no answer",
                None,
                Some("timeout"),
                second,
            )),
        ),
        (10, None),
        (11, None),
        (
            12,
            Some((Written::Stored, "stored", None, None, second + MIN)),
        ),
        (13, None),
        (
            14,
            Some((Written::Accepted, "accepted", None, None, second)),
        ),
    ] {
        let doc = document_of(&store, id).await.unwrap();
        let item = &list[usize::try_from(id).unwrap() - 1];
        assert_eq!((item.0, &item.1.writes), (id, &doc.writes), "{id}");
        let got = doc.writes.as_ref().map(|w| {
            let reason = w.reason.map(|r| serde_json::to_value(r).unwrap());
            (w.word, w.label(), w.age_s, reason, w.at_ms)
        });
        let want = want.map(|(word, label, age, reason, at)| {
            (word, label.to_owned(), age, reason.map(Value::from), at)
        });
        assert_eq!(got, want, "{id}");
        let word = [&doc.missing, &item.1.missing].map(|m| {
            let mut of = m.0.iter().filter(|(field, _)| field == "writes");
            of.next().map(|(_, word)| *word)
        });
        let not_tested = doc.writes.is_none().then_some(MissingWord::NotTested);
        assert_eq!(word, [not_tested; 2], "{id}");
        // no surface says that a relay does not store an event
        assert!(!format!("{got:?}").contains("not store"), "{id}");
    }
    let kept = RelayFilter {
        writes: vec![Written::Kept, Written::ReadableLate],
        ..known()
    };
    let kept: Vec<u32> = items(&store, kept)
        .await
        .iter()
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(kept, [1, 3]);
    // a write taken after a login is a NIP-42 that works
    assert_eq!(document_of(&store, 7).await.unwrap().tested_nips, [42]);
}

// Property: `access` keeps what the document states apart from what the relay asked of this installation, `asks` has
// both, and nothing says that a relay is open when neither was measured. Source of truth: docs/spec/api.md#relay-facts,
// for each relay by hand.
#[tokio::test]
async fn access_states_and_asks() {
    const AUTH: &str = r#"{"limitation":{"auth_required":true}}"#;
    const OPEN: &str = r#"{"limitation":{"auth_required":false,"payment_required":false}}"#;
    let db = fixture::database().await;
    db.make_views().await;
    registry(&db, &(1..=12).map(relay).collect::<Vec<_>>()).await;
    document(&db, 1, AUTH, 1).await;
    document(&db, 2, OPEN, 1).await;
    document(&db, 3, ONE_KEY, 1).await;
    document(&db, 4, "", 0).await;
    fetch(&db, 1, NOW - HOUR, "ok", Some(1)).await;
    fetch(&db, 2, NOW - HOUR, "ok", Some(2)).await;
    fetch(&db, 5, NOW - HOUR, "ok", Some(1)).await;
    fetch(&db, 9, NOW - HOUR, "ok", Some(3)).await;
    fetch(&db, 10, NOW - HOUR, "ok", Some(2)).await;
    fetch(&db, 11, NOW - HOUR, "ok", Some(4)).await;
    fetch(&db, 12, NOW - 40 * DAY, "ok", Some(1)).await;
    let census =
        |kind, id, status, reason| Chk::census(kind, id, id, NOW - HOUR, status).reason(reason);
    checks(
        &db,
        &[
            census("read", 2, "ok", ""),
            census("read", 3, "fail", "auth-required"),
            census("open", 4, "fail", "http").http(402),
            census("read", 5, "ok", ""),
            census("read", 6, "ok", ""),
            census("read", 8, "fail", "timeout"),
            census("read", 9, "fail", "restricted"),
            census("read", 10, "fail", "timeout"),
        ],
    )
    .await;
    // collect saw it refuse an anonymous read
    let refused = Status {
        at: NOW - HOUR,
        socket: "refused",
        ..Status::default()
    };
    status(&db, 6, &refused).await;
    pg(
        &db,
        "UPDATE relay_status SET auth_required = true WHERE relay = 6",
    )
    .await;
    let store = db.store_as(&db.reader().await).await;
    let list = items(&store, known()).await;
    let (auth, payment) = (vec![Asks::Auth], vec![Asks::Payment]);
    for (id, label, stated, seen) in [
        (1, "auth", Some(auth.clone()), None),
        (2, "open", Some(vec![]), Some(vec![])),
        (3, "auth", None, Some(auth.clone())),
        (4, "payment", None, Some(payment)),
        // it states a login and gives an anonymous read
        (5, "auth", Some(auth.clone()), Some(vec![])),
        (6, "auth", None, Some(auth)),
    ] {
        let doc = document_of(&store, id).await.unwrap();
        let access = doc.access.clone().unwrap();
        assert_eq!(access.label(), label, "{id}");
        assert_eq!((access.stated, access.seen), (stated, seen), "{id}");
        assert_eq!(
            list[usize::try_from(id).unwrap() - 1].1.access,
            doc.access,
            "{id}"
        );
    }
    // 7 was never checked, 8 gave no answer, 9 refuses a stranger and states nothing of it, 10 states that it is open and
    // gave no answer, 11 has a document that no rule was read on, and the last answer of 12 is 40 days old: none is open
    for id in 7..=12 {
        let doc = document_of(&store, id).await.unwrap();
        assert_eq!(doc.access, None, "{id}");
        let item = &list[usize::try_from(id).unwrap() - 1].1;
        assert_eq!(
            (&item.access, &item.tested_nips),
            (&doc.access, &doc.tested_nips),
            "{id}"
        );
        let word = ("access".to_owned(), MissingWord::NotMeasured);
        assert!(doc.missing.0.contains(&word), "{id}: {:?}", doc.missing);
    }
}

// Property: for each filter the count of the relays, the `matching` of the list and the length of the whole list are one
// number, which is neither 0 nor every relay: the count reads what each filter reads. Source of truth: the registry and
// the checks written here, of which relay 1 has each value and relay 2 has none.
#[tokio::test]
async fn the_count_of_each_filter_is_its_list() {
    const OK: (&str, &str) = ("ok", "");
    let db = fixture::database().await;
    let down = R::active(2, "wss://r2.example.com", 2, "down");
    let tor = "ws://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion";
    let dormant = R::active(3, tor, 3, "up").state("dormant");
    registry(&db, &[relay(1), down, dormant]).await;
    status(
        &db,
        2,
        &Status {
            socket: "backoff",
            at: NOW - MIN,
            ..Status::default()
        },
    )
    .await;
    document(&db, 1, EVERY, 1).await;
    fetch(&db, 1, NOW - HOUR, "ok", Some(1)).await;
    probe(&db, 1, "write", NOW - HOUR, 1, OK).await;
    probe(&db, 1, "stored", NOW - HOUR + MIN, 1, OK).await;
    let mut open = Chk::census("open", 1, 1, NOW - HOUR, "ok");
    open.ip = Some("::ffff:192.0.2.1");
    checks(&db, &[open]).await;
    for sql in [
        format!(
            "INSERT INTO checks (type, host, relay, at, round, monitor, method, status, ip, ip_edition) VALUES \
             ('geo', 1, 0, fromUnixTimestamp64Milli({}), 1, 1, 1, 'ok', toIPv6('::ffff:192.0.2.1'), 'e')",
            NOW - HOUR
        ),
        "INSERT INTO ip_info (ip, edition, country) VALUES (toIPv6('::ffff:192.0.2.1'), 'e', 'FI')"
            .to_owned(),
    ] {
        ch(&db, &sql).await;
    }
    let store = db.store_as(&db.reader().await).await;

    // each field of the filter once: a new one does not compile here before it has its case
    let RelayFilter {
        scope: _,
        state: _,
        health: _,
        socket: _,
        network: _,
        nip: _,
        software: _,
        requires: _,
        writes: _,
        country: _,
        url: _,
        q: _,
        sort: _,
    } = known();
    let cases = [
        RelayFilter {
            scope: Some(Scope::Collected),
            ..known()
        },
        RelayFilter {
            state: vec![RelayState::Dormant],
            ..known()
        },
        RelayFilter {
            health: vec![Health::Down],
            ..known()
        },
        RelayFilter {
            socket: vec![Socket::Backoff],
            ..known()
        },
        RelayFilter {
            network: vec![Network::Tor],
            ..known()
        },
        RelayFilter {
            nip: Some(11),
            ..known()
        },
        RelayFilter {
            nip: Some(40),
            ..known()
        },
        RelayFilter {
            software: Some("https://example.com/\u{1}relay".to_owned()),
            ..known()
        },
        RelayFilter {
            requires: Some(Asks::Payment),
            ..known()
        },
        RelayFilter {
            writes: vec![Written::Stored],
            ..known()
        },
        RelayFilter {
            country: vec!["FI".to_owned()],
            ..known()
        },
        RelayFilter {
            url: Some(url("wss://r1.example.com")),
            ..known()
        },
        RelayFilter {
            q: Some("r2".to_owned()),
            ..known()
        },
    ];
    for filter in cases {
        let list = lookup::relays(&store, &discovered(), &filter, 100, None, NOW).await;
        let list = list.unwrap();
        let shown = u64::try_from(list.items.len()).unwrap();
        assert!(shown == 1 || shown == 2, "{filter:?}: {shown}");
        assert_eq!(list.matching, shown, "{filter:?}");
        for by in [RelaysBy::State, RelaysBy::Country] {
            let count = lookup::relay_counts(&store, &discovered(), &filter, by, NOW).await;
            let count = count.unwrap();
            let of_each: u64 = count.items.iter().map(|i| i.relays).sum();
            assert_eq!(
                (count.total, of_each),
                (shown, shown),
                "{filter:?} by {by:?}"
            );
        }
    }
}
