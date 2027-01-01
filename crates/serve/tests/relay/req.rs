//! `REQ`, `CLOSE`, `COUNT` and `EVENT` over the fixture of the query core, whose rows say what each filter holds.

use std::cmp::Reverse;
use std::sync::Arc;

use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level};
use bigbrotr_serve::http::App;
use bigbrotr_serve::settings::Surface;
use bigbrotr_store::testkit::TempDb;
use futures_util::future::join_all;
use serde_json::{Value, json};

use super::sync::set_of;
use super::{Client, common, start, trust};
use crate::record::fixture::{A2, A3, A4, Ev, TWIN1, TWIN2, bodies, fixture, id_of, insert_events};
use crate::record::{A1, T0, rebuild, run};

/// The fixture, with a row of `current` for the kind 0 of `A1`: `id_of(44)` replaces the older ones. Its other keys
/// have no row, so each of their versions stands.
async fn world() -> TempDb {
    let db = fixture().await;
    let winner = kept(&|e| e.pubkey == A1 && e.kind == 0).remove(0);
    let at = bodies().iter().find(|e| e.id == winner).unwrap().created_at;
    run(
        &db,
        &format!(
            "INSERT INTO current SELECT 0, unhex('{A1}'), '', ({at}, bitNot(toFixedString(unhex('{winner}'), 32))), 3"
        ),
    )
    .await;
    db
}

/// The ids of the bodies stored full with `of`, newest first. The fixture has raised body 6.
fn kept(of: &dyn Fn(&Ev) -> bool) -> Vec<String> {
    let mut rows = bodies();
    rows.sort_by(|a, b| (Reverse(a.created_at), &a.id).cmp(&(Reverse(b.created_at), &b.id)));
    let is_full = |e: &&Ev| e.level == "full" || e.id == id_of(6);
    let rows = rows.iter().filter(is_full).filter(|e| of(e));
    rows.map(|e| e.id.clone()).collect()
}

// Property: the rules of an answer: several filters give one list, newest first, each event once, each filter with its
// own limit; `limit` 0 gives none; of a kind with versions the current one, also by the id of another; an event that is
// not stored full is not sent, one that a deletion, a vanish or its expiration marks is; a filter with no read path is
// refused with what to add, and one of kinds that the installation keeps without content says so. Source of truth:
// docs/spec/api.md#archive-relay (conformance rules) and the rows of the fixture.
#[tokio::test(flavor = "multi_thread")]
async fn req_rules() {
    let db = world().await;
    // The first body of kind 7 is deleted, its author has vanished; both are marks and no more.
    let marked = kept(&|e| e.kind == 7).pop().unwrap();
    let author = bodies().iter().find(|e| e.id == marked).unwrap().pubkey;
    for (tk, target) in [("e", &marked), ("v", &author.to_owned())] {
        let row = format!("'{tk}', unhex('{target}'), unhex('{author}'), '', 1900000000");
        let asked = "INSERT INTO deletion (tk, target, author, scope, del_ca)";
        run(&db, &format!("{asked} SELECT {row}")).await;
    }
    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;

    let (got, end) = client
        .req(&[
            json!({ "kinds": [7], "limit": 4 }),
            json!({ "#t": ["bitcoin"], "limit": 500 }),
        ])
        .await;
    let few: Vec<String> = kept(&|e| e.kind == 7).into_iter().take(4).collect();
    let bitcoin = |e: &Ev| {
        e.tags
            .iter()
            .any(|t| t[0] == "t" && t.get(1).is_some_and(|v| v == "bitcoin"))
    };
    let both = kept(&|e| few.contains(&e.id) || (bitcoin(e) && !(e.pubkey == A1 && e.kind == 0)));
    assert_eq!(got, both);
    assert_eq!(end, json!(["EOSE", "s", ["more"]]));

    let of_a1 = json!({ "authors": [A1], "kinds": [0] });
    let (got, _) = client.req(&[of_a1]).await;
    let versions = kept(&|e| e.pubkey == A1 && e.kind == 0);
    assert!(versions.len() > 1);
    assert_eq!(got, versions[..1]);
    for (filter, want) in [
        (json!({ "ids": [versions[1]] }), vec![]),
        // body 8 is stored meta
        (
            json!({ "ids": [id_of(8), TWIN2, TWIN1] }),
            vec![TWIN1, TWIN2],
        ),
        (json!({ "ids": [marked] }), vec![marked.as_str()]),
    ] {
        let (got, end) = client.req(&[filter]).await;
        assert_eq!(got, want);
        assert_eq!(end, json!(["EOSE", "s", ["finish"]]));
    }

    // The bytes that the author signed: every field, and no other.
    client.ask("REQ", &[json!({ "ids": [TWIN1] })]).await;
    let sent = client.next().await;
    let event = json!({ "id": TWIN1, "pubkey": A2, "created_at": T0 + 100, "kind": 1,
                        "tags": [["t", "nostr"]], "content": "text", "sig": TWIN1.repeat(2) });
    assert_eq!(sent, json!(["EVENT", "s", event]));
    assert_eq!(client.next().await[0], "EOSE");
    client.send(&json!(["CLOSE", "s"])).await;

    let (none, end) = client.req(&[json!({ "kinds": [1], "limit": 0 })]).await;
    assert_eq!((none.len(), end), (0, json!(["EOSE", "s"])));
}

// Property: a new `REQ` with the id of an open one replaces it: nothing of the old one is sent any more, its end
// neither; `CLOSE` ends a read that runs. Source of truth: NIP-01 ("overwrite the previous subscription") and
// docs/spec/api.md#archive-relay ("the old `EOSE` never reaches the new one"). The reads stand still at a table lock of
// PostgreSQL until the relay has heard every message.
#[tokio::test(flavor = "multi_thread")]
async fn a_req_replaces() {
    let db = world().await;
    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;
    // the first read, so that nothing but the lock holds the next ones
    assert_eq!(client.req(&[json!({ "ids": [TWIN1] })]).await.0, [TWIN1]);

    let lock = "BEGIN; LOCK TABLE open_epoch IN ACCESS EXCLUSIVE MODE";
    db.postgres().batch_execute(lock).await.unwrap();
    client.ask("REQ", &[json!({ "limit": 3 })]).await;
    client.send(&json!(["REQ", "gone", { "limit": 3 }])).await;
    client.ask("REQ", &[json!({ "ids": [TWIN2] })]).await;
    client.send(&json!(["CLOSE", "gone"])).await;
    client.send(&json!(["EVENT", { "id": TWIN1 }])).await;
    let ok = json!(["OK", TWIN1, false, "blocked: read-only archive"]);
    assert_eq!(client.next().await, ok);
    db.postgres().batch_execute("COMMIT").await.unwrap();
    client
        .send(&json!(["COUNT", "last", { "ids": [TWIN1] }]))
        .await;
    let (got, end) = client.events("s").await;
    assert_eq!(got, [TWIN2]);
    assert_eq!(end, json!(["EOSE", "s", ["finish"]]));
    assert_eq!(
        client.next().await,
        json!(["COUNT", "last", { "count": 1 }])
    );
}

// Property: the end of an answer says whether the client has all of it: `finish` with a limit that the answer does not
// reach or just reaches, `more` when one filter of several was cut, no word for a `limit` of 0. Source of truth: NIP-67
// and the 5 bodies of the fixture that the filters hold.
#[tokio::test(flavor = "multi_thread")]
async fn eose_hint() {
    let db = world().await;
    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;
    let ids = kept(&|e| e.pubkey == A3 && e.kind == 7);
    assert_eq!(ids.len(), 3);
    let of = |limit: u16| json!({ "authors": [A3], "kinds": [7], "limit": limit });
    let hint = |end: Value| end.get(2).cloned();
    for (filters, n, want) in [
        (vec![of(5)], 3, Some(json!(["finish"]))),
        (vec![of(3)], 3, Some(json!(["finish"]))),
        (vec![of(2)], 2, Some(json!(["more"]))),
        (
            vec![of(5), json!({ "kinds": [1], "limit": 1 })],
            4,
            Some(json!(["more"])),
        ),
        (vec![of(2), of(5)], 3, Some(json!(["more"]))),
        (vec![of(0), of(5)], 3, Some(json!(["finish"]))),
        (vec![of(0), of(0)], 0, None),
    ] {
        let (got, end) = client.req(&filters).await;
        assert_eq!((got.len(), hint(end)), (n, want), "{filters:?}");
    }
}

// Property: `COUNT` is the number of events of a `REQ` of the same filters read to its end, for one filter and for
// several that share events. Source of truth: the answers of `REQ`, and the bodies of the fixture for the first.
#[tokio::test(flavor = "multi_thread")]
async fn count_equals_req() {
    let db = world().await;
    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;
    let mut counts = Vec::new();
    for filters in [
        vec![json!({})],
        vec![json!({ "kinds": [0] })],
        vec![json!({ "authors": [A1] })],
        vec![json!({ "ids": [TWIN1, id_of(8)] })],
        vec![json!({ "#t": ["nostr"], "since": T0 + 5 })],
        vec![json!({ "kinds": [9] })],
        vec![json!({ "kinds": [1] }), json!({ "authors": [A1, A2] })],
    ] {
        let (ids, end) = client.req(&whole(&filters)).await;
        assert_eq!(end[2], json!(["finish"]));
        let want = json!(["COUNT", "s", { "count": ids.len() }]);
        assert_eq!(client.count(&filters).await, want, "{filters:?}");
        counts.push(ids.len());
    }
    // all of the 64, where of the 12 profiles and the 12 articles only the newest of the 4 authors and the 4 addresses stand
    assert_eq!((counts[0], counts[5]), (64 - 24 + 8, 0));
}

// Property: a filter with no `until` has no end: `REQ`, `COUNT` and a NIP-77 session give also an event that is dated
// years ahead, first, and one with an `until` of now does not. A client that copies the record would never hear of it,
// where a list for a person ends near now. Source of truth: the events written here.
#[tokio::test(flavor = "multi_thread")]
async fn a_date_in_the_future() {
    let db = world().await;
    // the first second of the year 2100
    const LATER: u64 = 4_102_444_800;
    let later = Ev {
        id: "2100".repeat(16),
        pubkey: A4,
        kind: 1,
        created_at: LATER,
        level: "full",
        tags: vec![],
    };
    run(&db, &insert_events(&[later])).await;
    rebuild(&db).await;
    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;
    let now = kept(&|e| e.pubkey == A4 && e.kind == 1);
    assert!(!now.is_empty());
    for (filter, n) in [
        (json!({ "authors": [A4], "kinds": [1] }), now.len() + 1),
        (
            json!({ "authors": [A4], "kinds": [1], "until": LATER - 1 }),
            now.len(),
        ),
        (json!({ "kinds": [1], "since": LATER }), 1),
    ] {
        let (mut ids, end) = client.req(&whole(std::slice::from_ref(&filter))).await;
        assert_eq!((ids.len(), &end[2]), (n, &json!(["finish"])), "{filter}");
        assert_eq!(ids[0].starts_with("2100"), n != now.len(), "{filter}");
        let count = client.count(std::slice::from_ref(&filter)).await;
        assert_eq!(count[2], json!({ "count": n }), "{filter}");
        ids.sort();
        assert_eq!(set_of(&mut client, &filter).await, ids, "{filter}");
    }
}

// Property: a list above the bound of an exact count is counted by its index, and each answer says so: `approximate` in the
// JSON and in `COUNT`, "about" on the page; at the bound none has it. Source of truth: the events of the fixture.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_list_is_counted_about() {
    let db = world().await;
    // a kind with no versions, each event stored full: the relay and the site count the same
    let n = kept(&|e| e.kind == 7).len();
    assert_eq!(bodies().iter().filter(|e| e.kind == 7).count(), n);
    for (exact, is_about) in [(n, false), (n - 1, true)] {
        let core = async || {
            let core = common::query(&db, &common::visitor(&db).await).await;
            core.exact_to(u64::try_from(exact).unwrap())
        };
        let about = common::installation(&db.postgres_url()).await;
        let app = App::public(common::access(), core().await, core().await, about);
        let app = Arc::new(app.limited(common::HOUR));
        let addr = super::serve(app, &[Surface::Web, Surface::Api, Surface::Relay]).await;

        let count = Client::open(addr)
            .await
            .count(&[json!({ "kinds": [7] })])
            .await;
        let want = match is_about {
            true => json!({ "count": n, "approximate": true }),
            false => json!({ "count": n }),
        };
        assert_eq!(count[2], want);
        // a page that has the whole list counts its rows
        let list = common::get(addr, "/v1/events?kind=7&limit=5").await.ok();
        assert_eq!(
            (&list["events"]["total"], &list["events"]["approximate"]),
            (&json!(n), &if is_about { json!(true) } else { Value::Null }),
            "{list}"
        );
        let page = common::get(addr, "/events?kind=7&limit=5").await;
        assert_eq!(page.status, 200);
        let says = |words: &str| page.text().contains(&format!(" of {words}{n}"));
        assert_eq!((says("about "), says("")), (is_about, !is_about));
    }
}

/// 100 of the 180 filters over the kinds, authors, tags and times of the fixture.
fn filters() -> Vec<Value> {
    let kinds = [
        json!({}),
        json!({ "kinds": [0] }),
        json!({ "kinds": [1] }),
        json!({ "kinds": [7, 30023] }),
        json!({ "kinds": [0, 1, 30023] }),
    ];
    let authors = [
        json!({}),
        json!({ "authors": [A1] }),
        json!({ "authors": [A2, A3] }),
        json!({ "authors": [A4] }),
    ];
    let tags = [
        json!({}),
        json!({ "#t": ["nostr", "bitcoin"] }),
        json!({ "#e": [id_of(1), id_of(7), id_of(13), id_of(25)] }),
    ];
    let times = [
        json!({}),
        json!({ "since": T0 + 5 }),
        json!({ "since": T0 + 2, "until": T0 + 12 }),
    ];
    let of = |n: usize| {
        let parts = [
            &kinds[n % 5],
            &authors[n / 5 % 4],
            &tags[n / 20 % 3],
            &times[n / 60],
        ];
        let fields = parts
            .into_iter()
            .flat_map(|part| part.as_object().unwrap().clone());
        Value::Object(fields.collect())
    };
    // 7 and 180 have no factor in common, so no filter comes twice
    (0..100).map(|n| of(n * 7 % 180)).collect()
}

// Property (`relay::count_and_neg_equal_req`): on 100 filters `COUNT` is the number of events of a `REQ` read to its end,
// and the ids of a NIP-77 session are its ids. Source of truth: the answers of `REQ`.
#[tokio::test(flavor = "multi_thread")]
async fn count_and_neg_equal_req() {
    let db = world().await;
    let addr = start(common::limited(&db, common::HOUR, trust()).await).await;
    let filters = filters();
    // each connection is inside the messages that a client may send at once
    let clients = filters.chunks(13).enumerate().map(async |(n, filters)| {
        let address = format!("203.0.113.{n}");
        let from = [("x-forwarded-for", address.as_str())];
        let mut client = Client::with(addr, &from).await.unwrap();
        let mut found = 0;
        for filter in filters {
            let (mut ids, end) = client.req(&whole(std::slice::from_ref(filter))).await;
            assert_eq!(end[2], json!(["finish"]), "{filter}");
            let count = client.count(std::slice::from_ref(filter)).await;
            assert_eq!(count[2], json!({ "count": ids.len() }), "{filter}");
            ids.sort();
            assert_eq!(set_of(&mut client, filter).await, ids, "{filter}");
            found += usize::from(!ids.is_empty());
        }
        found
    });
    let found: usize = join_all(clients).await.into_iter().sum();
    assert!(filters.len() == 100 && found > 50, "{found}");
}

fn whole(filters: &[Value]) -> Vec<Value> {
    let mut filters = filters.to_vec();
    for filter in &mut filters {
        filter["limit"] = json!(500);
    }
    filters
}

// Property: a request that cannot be answered says why before a silent empty answer: kinds that the installation keeps
// without their content, a filter over the budget with what to add, a wrong one. Source of truth:
// docs/spec/api.md#archive-relay (the prefixes and the rules of a refusal).
#[tokio::test(flavor = "multi_thread")]
async fn refused_filters() {
    let db = world().await;
    let rules = [(Selector::Kind(Kind(7)), Level::Lean)];
    let kinds = KindPolicy::new(&rules, Level::Full).unwrap();
    let store = db.store_as(&db.reader().await).await;
    let operator = common::query_storing(&db, store, kinds.clone()).await;
    let few = db.store_as(&common::visitor_of(&db, 1).await).await;
    let visitor = common::query_storing(&db, few, kinds).await;
    let installation = Box::pin(common::installation(&db.postgres_url())).await;
    let app = App::public(common::access(), operator, visitor, installation);
    let addr = start(std::sync::Arc::new(app.limited(common::HOUR))).await;
    let mut client = Client::open(addr).await;
    let lean = json!(["CLOSED", "s", "unsupported: not stored in full here"]);
    for verb in ["REQ", "COUNT"] {
        client.ask(verb, &[json!({ "kinds": [7] })]).await;
        assert_eq!(client.next().await, lean);
        client.ask(verb, &[json!({ "kinds": [1] })]).await;
        let broad = client.next().await;
        assert_eq!(broad[0], "CLOSED");
        let why = broad[2].as_str().unwrap();
        assert!(
            why.starts_with("blocked: ") && why.contains("add authors") && !why.contains("rows"),
            "{why}"
        );
        client.ask(verb, &[json!({ "since": 5, "until": 4 })]).await;
        let wrong = client.next().await;
        assert!(
            wrong[2].as_str().unwrap().starts_with("invalid: since"),
            "{wrong}"
        );
    }
}

// Property: a `COUNT` by a tag that stored events of a kind can have lost is `approximate` where it finds some, as the
// number can be too low, and a `CLOSED` with the kind where it finds none, never 0; so are several filters together. A
// kind that keeps its tags has its number. Source of truth: NIP-45 (`approximate`, and `CLOSED` for a refusal), the
// levels and the bodies of the fixture.
#[tokio::test(flavor = "multi_thread")]
async fn a_count_by_a_lost_tag() {
    let db = world().await;
    let rules = [(Selector::Kind(Kind(7)), Level::Meta)];
    let kinds = KindPolicy::new(&rules, Level::Full).unwrap();
    let store = async || db.store_as(&db.reader().await).await;
    let operator = common::query_storing(&db, store().await, kinds.clone()).await;
    let visitor = common::query_storing(&db, store().await, kinds).await;
    let installation = Box::pin(common::installation(&db.postgres_url())).await;
    let app = App::public(common::access(), operator, visitor, installation);
    let addr = start(std::sync::Arc::new(app.limited(common::HOUR))).await;
    let mut client = Client::open(addr).await;
    let of = |kinds: &[u16], tag: &str| json!({ "kinds": kinds, "#t": [tag] });
    let notes = client.req(&whole(&[of(&[1], "nostr")])).await.0.len();
    // with the reactions that came before the kind went down to `meta`
    let both = client.req(&whole(&[of(&[1, 7], "nostr")])).await.0.len();
    assert!(notes > 0 && both > notes);
    let why = "unsupported: stored events of kind 7 can be without their tags, so a filter by a tag can miss them";
    let closed = json!(["CLOSED", "s", why]);
    let number = |count: Value| json!(["COUNT", "s", count]);
    for (filters, want) in [
        (vec![of(&[1], "nostr")], number(json!({ "count": notes }))),
        (vec![of(&[1], "none")], number(json!({ "count": 0 }))),
        (
            vec![of(&[1, 7], "nostr")],
            number(json!({ "count": both, "approximate": true })),
        ),
        (vec![of(&[1, 7], "none")], closed.clone()),
        (
            vec![of(&[1], "nostr"), of(&[1, 7], "none")],
            number(json!({ "count": notes, "approximate": true })),
        ),
        (vec![of(&[1], "none"), of(&[1, 7], "none")], closed),
    ] {
        assert_eq!(client.count(&filters).await, want, "{filters:?}");
    }
}

// Property: a `COUNT` that names a kind which the installation does not store in full is `approximate` where it finds
// events, and a `CLOSED` with the kinds where it finds none, never 0; a filter of the other kinds has its number.
// Source of truth: NIP-45 (`approximate`, and `CLOSED` for a refusal), docs/spec/api.md#archive-relay (the relay serves
// full events alone), the levels and the bodies of the fixture.
#[tokio::test(flavor = "multi_thread")]
async fn a_count_of_a_kind_that_is_not_stored_whole() {
    let db = world().await;
    let rules = [
        (Selector::Kind(Kind(7)), Level::Skip),
        (Selector::Kind(Kind(6)), Level::Lean),
    ];
    let kinds = KindPolicy::new(&rules, Level::Full).unwrap();
    let store = async || db.store_as(&db.reader().await).await;
    let operator = common::query_storing(&db, store().await, kinds.clone()).await;
    let visitor = common::query_storing(&db, store().await, kinds).await;
    let installation = Box::pin(common::installation(&db.postgres_url())).await;
    let app = App::public(common::access(), operator, visitor, installation);
    let addr = start(std::sync::Arc::new(app.limited(common::HOUR))).await;
    let mut client = Client::open(addr).await;
    let of = |kinds: &[u16], tag: &str| json!({ "kinds": kinds, "#t": [tag] });
    let number = |count: Value| json!(["COUNT", "s", count]);
    let closed = |why: &str| json!(["CLOSED", "s", format!("unsupported: {why}")]);
    let notes = client.req(&whole(&[of(&[1], "nostr")])).await.0.len();
    let both = client.req(&whole(&[of(&[1, 7], "nostr")])).await.0.len();
    assert!(notes > 0 && both >= notes);
    for (filters, want) in [
        (vec![of(&[1], "none")], number(json!({ "count": 0 }))),
        (
            vec![of(&[1, 7], "nostr")],
            number(json!({ "count": both, "approximate": true })),
        ),
        (
            vec![of(&[1, 7], "none")],
            closed("kind 7 is not stored in full here"),
        ),
        (
            vec![of(&[1, 6], "none"), of(&[1, 7], "none")],
            closed("kinds 6-7 are not stored in full here"),
        ),
        (
            vec![of(&[1], "nostr"), of(&[1, 7], "none")],
            number(json!({ "count": notes, "approximate": true })),
        ),
    ] {
        assert_eq!(client.count(&filters).await, want, "{filters:?}");
    }
}

// Property: a `COUNT` that names no kind asks for each one that the client gets, so where one is not stored in full the
// number is `approximate`, and nothing found is a `CLOSED` with the kinds, never 0. The ephemeral ones, which no relay
// keeps, change nothing. Source of truth: docs/spec/api.md#archive-relay,
// the levels and the bodies of the fixture.
#[tokio::test(flavor = "multi_thread")]
async fn a_count_that_names_no_kind() {
    let db = world().await;
    let (seven, gift_wrap) = (Selector::Kind(Kind(7)), Selector::Kind(Kind(1059)));
    let of_a_moment = Selector::Kind(Kind(20_001));
    let of = |tag: &str| json!({ "#t": [tag] });
    let of_notes = json!({ "kinds": [1], "#t": ["nostr"] });
    for (rules, default, lacks) in [
        (
            vec![(Selector::Kind(Kind(1)), Level::Full)],
            Level::Skip,
            Some("unsupported: kinds 0, 2-19999, 30000-65535 are"),
        ),
        (
            vec![(seven, Level::Skip)],
            Level::Full,
            Some("unsupported: kind 7 is not stored in full here"),
        ),
        (
            vec![(gift_wrap, Level::Skip)],
            Level::Full,
            Some("unsupported: kind 1059 is not stored in full here"),
        ),
        (vec![(of_a_moment, Level::Skip)], Level::Full, None),
        // the levels of a new installation: the encrypted kinds have no content here
        (
            vec![(Selector::Encrypted, Level::Lean)],
            Level::Full,
            Some(
                "unsupported: kinds 4, 13, 445, 1059, 1234, 7374-7376, 10013, 17375, 30024, 31234 are",
            ),
        ),
    ] {
        let kinds = KindPolicy::new(&rules, default).unwrap();
        let store = async || db.store_as(&db.reader().await).await;
        let operator = common::query_storing(&db, store().await, kinds.clone()).await;
        let visitor = common::query_storing(&db, store().await, kinds).await;
        let installation = Box::pin(common::installation(&db.postgres_url())).await;
        let app = App::public(common::access(), operator, visitor, installation);
        let addr = start(std::sync::Arc::new(app.limited(common::HOUR))).await;
        let mut client = Client::open(addr).await;
        let found = client.count(&[of("nostr")]).await;
        assert!(found[2]["count"].as_u64().unwrap() > 0, "{found}");
        assert_eq!(found[2]["approximate"] == true, lacks.is_some(), "{found}");
        let none = client.count(&[of("none")]).await;
        match lacks {
            Some(why) => {
                assert_eq!(none[0], "CLOSED");
                let said = none[2].as_str().unwrap();
                assert!(said.starts_with(why), "{said}");
                assert!(said.ends_with("not stored in full here"), "{said}");
            }
            None => assert_eq!(none, json!(["COUNT", "s", { "count": 0 }])),
        }
        // one that names the kind that is whole
        let notes = client.count(std::slice::from_ref(&of_notes)).await;
        assert_eq!(notes[2].get("approximate"), None, "{notes}");
    }
}
