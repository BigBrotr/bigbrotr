//! `REQ`, `CLOSE`, `COUNT` and `EVENT` over the fixture of the query core, whose rows say what each filter holds.

use std::cmp::Reverse;

use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{Kind, Level};
use bigbrotr_serve::http::App;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::{Client, common, start};
use crate::record::fixture::{A2, A3, Ev, TWIN1, TWIN2, bodies, fixture, id_of};
use crate::record::{A1, T0, run};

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
        run(&db, &format!("INSERT INTO deletion SELECT '{tk}', unhex('{target}'), unhex('{author}'), '', 1900000000, (0, '')"))
            .await;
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

    let lock = "BEGIN; LOCK TABLE marked_day IN ACCESS EXCLUSIVE MODE";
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
    // all of the 64 but body 8 (meta) and the two replaced profiles of A1
    assert_eq!((counts[0], counts[5]), (61, 0));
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
    let store = async || db.store_as(&db.reader().await).await;
    let operator = common::query_storing(&db, store().await, kinds.clone()).await;
    let visitor = common::query_storing(&db, store().await, kinds).await;
    let installation = Box::pin(common::installation(&db.postgres_url())).await;
    let app = App::public(common::access(), operator, visitor, installation);
    let mut limits = common::HOUR;
    limits.anonymous_budget.max_rows_to_read = 50;
    let addr = start(std::sync::Arc::new(app.limited(limits))).await;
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
            why.starts_with("blocked: ") && why.contains("add authors"),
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
