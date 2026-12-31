//! NIP-77 against the client that collect uses on other relays (`net::neg::Client`).

use std::sync::Arc;

use bigbrotr_core::policy::{KindPolicy, Selector};
use bigbrotr_core::{EventId, Kind, Level, Window};
use bigbrotr_net::msg::RelayMsg;
use bigbrotr_net::neg::{self, Caps, Step};
use bigbrotr_serve::http::App;
use bigbrotr_serve::relay::{Limits, Settings};
use serde_json::{Value, json};

use super::{Client, common, start, trust};
use crate::record::fixture::{TWIN1, bodies, fixture, id_of};
use crate::record::{A1, T0, run};

/// An empty set asks for everything: the first message of a client that has nothing.
const ALL: &str = "6100000200";

fn id(text: &str) -> EventId {
    EventId(hex::decode(text).unwrap().try_into().unwrap())
}

fn hashed(n: u64) -> EventId {
    use bigbrotr_core::{Digest, Sha256};
    EventId(Sha256::digest(n.to_be_bytes()).into())
}

/// Runs the reconciliation of `local` over `window`: the ids that the relay has and `local` has not, and the other way
/// round.
async fn synced(
    client: &mut Client,
    window: Window,
    local: Vec<(u64, EventId)>,
) -> (Vec<EventId>, Vec<EventId>) {
    reconciled(client, None, window, local).await
}

/// The ids of the set of `filter`, sorted.
pub(crate) async fn set_of(client: &mut Client, filter: &Value) -> Vec<String> {
    let ever = Window {
        t_from: 0,
        t_to: 4_000_000_000,
    };
    let (need, _) = reconciled(client, Some(filter), ever, Vec::new()).await;
    need.iter().map(|id| hex::encode(id.0)).collect()
}

/// `filter`: in place of the one that the client of collect makes of the window.
async fn reconciled(
    client: &mut Client,
    filter: Option<&Value>,
    window: Window,
    local: Vec<(u64, EventId)>,
) -> (Vec<EventId>, Vec<EventId>) {
    let mut sync = neg::Client::new(window, local, 4_096, 10_000).unwrap();
    let mut message = sync.open(None);
    loop {
        let mut words: Value = serde_json::from_str(&message.encode()).unwrap();
        if let (Some(filter), true) = (filter, words[0] == "NEG-OPEN") {
            words[2] = filter.clone();
        }
        client.send(&words).await;
        let answer = client.next().await.to_string();
        let answer = RelayMsg::parse_neg(answer.as_bytes()).unwrap();
        match sync.on_msg(&answer) {
            Step::Send(next) => message = next,
            Step::Done { need, have, .. } => {
                client.say(&sync.close().encode()).await;
                return (need, have.into_iter().map(|(id, _)| id).collect());
            }
            other => panic!("{other:?}"),
        }
    }
}

// Property: a client that has half of a window and ten events that the relay does not serve learns exactly the other
// half and the ten, and a `REQ` of the ids that it lacks gives those events: what a session names is what `REQ` serves,
// with a deleted event and without a replaced one and one stored without content. Source of truth: the answer of `REQ`
// for the window, and the rows of the fixture for the three single events.
#[tokio::test(flavor = "multi_thread")]
async fn neg_sync() {
    let db = fixture().await;
    let profiles: Vec<_> = bodies()
        .into_iter()
        .filter(|e| e.pubkey == A1 && e.kind == 0)
        .collect();
    let [replaced, .., newest] = profiles.as_slice() else {
        panic!("few profiles")
    };
    let winner = format!(
        "INSERT INTO current SELECT 0, unhex('{A1}'), '', ({}, bitNot(toFixedString(unhex('{}'), 32))), 3",
        newest.created_at, newest.id
    );
    let deleted = format!(
        "INSERT INTO deletion (tk, target, author, scope, del_ca) SELECT 'e', unhex('{0}'), unhex('{1}'), '', 1900000000",
        id_of(5),
        bodies()[5].pubkey
    );
    for sql in [winner, deleted] {
        run(&db, &sql).await;
    }
    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;
    let window = Window {
        t_from: T0,
        t_to: T0 + 200,
    };
    let filter = json!({ "since": window.t_from, "until": window.t_to - 1, "limit": 500 });
    let (served, _) = client.req(&[filter]).await;
    assert!(served.contains(&id_of(5)));
    assert!(!served.contains(&id_of(8)) && !served.contains(&replaced.id));

    let at = |id: &str| {
        bodies()
            .into_iter()
            .find(|e| e.id == id)
            .unwrap()
            .created_at
    };
    let half: Vec<&String> = served.iter().step_by(2).collect();
    let extra: Vec<(u64, EventId)> = (0..10).map(|n| (T0 + n, hashed(n))).collect();
    let mut local: Vec<(u64, EventId)> = half.iter().map(|text| (at(text), id(text))).collect();
    local.extend(&extra);
    let (need, mut have) = synced(&mut client, window, local).await;
    let mut other: Vec<EventId> = served
        .iter()
        .skip(1)
        .step_by(2)
        .map(|text| id(text))
        .collect();
    other.sort();
    assert_eq!(need, other);
    let mut ten: Vec<EventId> = extra.into_iter().map(|(_, id)| id).collect();
    ten.sort();
    have.sort();
    assert_eq!(have, ten);

    let ids: Vec<String> = need.iter().map(|id| hex::encode(id.0)).collect();
    let (mut got, end) = client.req(&[json!({ "ids": ids, "limit": 500 })]).await;
    got.sort();
    assert_eq!((got, &end[2]), (ids, &json!(["finish"])));
}

async fn refusal(client: &mut Client, sub: &str, filter: Value) -> Value {
    client.send(&json!(["NEG-OPEN", sub, filter, ALL])).await;
    client.next().await
}

// Property: a filter with more events than a session takes gets both numbers in words and the cap as a number that the
// client of collect reads; a third session of a connection, a fifth of a site and one over the limit of the relay
// are refused before a read; a closed session, one that a message outside the protocol ended, and a closed
// connection give their places back. Source of truth:
// docs/spec/api.md#archive-relay ("The NIP-77 cap") and the limits of this test.
#[tokio::test(flavor = "multi_thread")]
async fn neg_caps() {
    let db = fixture().await;
    let limits = Limits {
        sessions: Caps {
            records: 10,
            in_memory: 100,
            per_connection: 2,
            per_instance: 5,
        },
        ..Limits::START
    };
    let app = common::limited(&db, common::HOUR, trust()).await;
    let app = Arc::into_inner(app)
        .unwrap()
        .relaying(Settings::default(), limits);
    let addr = start(Arc::new(app)).await;
    let from = async |address: &str| {
        Client::with(addr, &[("x-forwarded-for", address)])
            .await
            .unwrap()
    };
    let mut client = from("203.0.113.1").await;
    let large = refusal(&mut client, "n", json!({ "kinds": [7] })).await;
    let n = bodies().iter().filter(|e| e.kind == 7).count();
    let why = format!("blocked: {n} records, limit 10; narrow the filter");
    assert_eq!(large, json!(["NEG-ERR", "n", why, 10]));
    let RelayMsg::NegErr { max, .. } = RelayMsg::parse_neg(large.to_string().as_bytes()).unwrap()
    else {
        panic!("no NEG-ERR");
    };
    assert_eq!(max, Some(10));

    let one = || json!({ "ids": [TWIN1] });
    let open = async |client: &mut Client, sub: &str| {
        let answer = refusal(client, sub, one()).await;
        assert_eq!(answer[0], "NEG-MSG", "{answer}");
        assert!(answer[2].as_str().unwrap().contains(TWIN1));
    };
    let refused = async |client: &mut Client, sub: &str, why: &str| {
        let answer = refusal(client, sub, one()).await;
        assert_eq!(
            answer,
            json!(["NEG-ERR", sub, format!("rate-limited: {why}")])
        );
    };
    open(&mut client, "a").await;
    open(&mut client, "b").await;
    refused(&mut client, "c", "3 sessions on this connection, limit 2").await;
    // the same id again is the same place
    open(&mut client, "b").await;
    let mut second = from("203.0.113.1").await;
    open(&mut second, "a").await;
    open(&mut second, "b").await;
    let mut third = from("203.0.113.1").await;
    refused(
        &mut third,
        "a",
        "the site of this client (its IPv4 address, or the /48 of its IPv6 address) has 4 sessions, the most of one",
    )
    .await;
    let mut other = from("203.0.113.2").await;
    open(&mut other, "a").await;
    refused(&mut other, "b", "6 sessions on this relay, limit 5").await;

    // a range whose length says more than it holds: the session ends, and its place is free
    client.send(&json!(["NEG-MSG", "a", "61000005"])).await;
    let wrong = client.next().await;
    assert!(
        wrong[2].as_str().unwrap().starts_with("invalid: "),
        "{wrong}"
    );
    open(&mut client, "a").await;
    // so does one that is no hex: after a `NEG-ERR` the client counts the session as closed
    client.send(&json!(["NEG-MSG", "a", "6"])).await;
    assert_eq!(client.next().await[0], "NEG-ERR");
    open(&mut client, "d").await;
    client.send(&json!(["NEG-CLOSE", "d"])).await;
    open(&mut client, "a").await;
    client.send(&json!(["NEG-CLOSE", "a"])).await;
    open(&mut client, "c").await;
    drop(client);
    let again = async { while refusal(&mut third, "a", one()).await[0] != "NEG-MSG" {} };
    tokio::time::timeout(super::COMES, again).await.unwrap();
}

// Property: the sessions of all connections share the memory for records: a set that does not fit beside the open ones is
// refused with the records that would, with no cap, for the client asks later or for less; a smaller set opens beside
// them, and the same set opens when others have ended. Source of truth: docs/spec/api.md#archive-relay ("The memory of
// the sessions") and the number of the events of the fixture.
#[tokio::test(flavor = "multi_thread")]
async fn neg_memory() {
    let db = fixture().await;
    let n = bodies().iter().filter(|e| e.kind == 7).count();
    let limits = Limits {
        sessions: Caps {
            in_memory: 3 * n,
            ..Caps::START
        },
        ..Limits::START
    };
    let app = common::limited(&db, common::HOUR, trust()).await;
    let app = Arc::into_inner(app).unwrap();
    let addr = start(Arc::new(app.relaying(Settings::default(), limits))).await;
    let all = || json!({ "kinds": [7] });
    let mut first = Client::open(addr).await;
    for sub in ["a", "b"] {
        assert_eq!(refusal(&mut first, sub, all()).await[0], "NEG-MSG");
    }
    let mut second = Client::open(addr).await;
    let why = format!(
        "rate-limited: the sessions of this relay leave room for {} records; ask later, or narrow the filter",
        n / 2
    );
    let refused = refusal(&mut second, "a", all()).await;
    assert_eq!(refused, json!(["NEG-ERR", "a", why]));
    let one = refusal(&mut second, "a", json!({ "ids": [TWIN1] })).await;
    assert_eq!(one[0], "NEG-MSG", "{one}");
    first.send(&json!(["NEG-CLOSE", "a"])).await;
    let opens = async { while refusal(&mut second, "a", all()).await[0] != "NEG-MSG" {} };
    tokio::time::timeout(super::COMES, opens).await.unwrap();
}

// Property: of 16 sessions that open at one moment from 16 addresses over a memory for a part of them, each ends its
// reconciliation with the whole set or is refused `rate-limited:`, none waits for ever or ends in another way; at least
// one of each comes. When all have ended, two at a time end whole. Source of truth: docs/spec/api.md#sync-memory and the
// events of the fixture.
#[tokio::test(flavor = "multi_thread")]
async fn neg_sixteen_at_once() {
    let db = fixture().await;
    let whole = bodies().iter().filter(|e| e.kind == 7).count();
    let limits = Limits {
        sessions: Caps {
            records: whole,
            in_memory: 4 * whole,
            ..Caps::START
        },
        ..Limits::START
    };
    let app = common::limited(&db, common::HOUR, trust()).await;
    let app = Arc::into_inner(app).unwrap();
    let addr = start(Arc::new(app.relaying(Settings::default(), limits))).await;
    let filter = json!({ "kinds": [7] });
    let at_once = async |n: usize| {
        let started = Arc::new(tokio::sync::Barrier::new(n));
        let opened = Arc::new(tokio::sync::Barrier::new(n));
        let one = |i: usize| {
            let (started, opened, filter) = (started.clone(), opened.clone(), filter.clone());
            tokio::spawn(async move {
                let address = format!("203.0.113.{}", i + 1);
                let mut client = Client::with(addr, &[("x-forwarded-for", &address)])
                    .await
                    .unwrap();
                started.wait().await;
                let answer = refusal(&mut client, "s", filter).await;
                // Each open session stays until all have an answer.
                opened.wait().await;
                answer
            })
        };
        let sessions: Vec<_> = (0..n).map(one).collect();
        let mut answers = Vec::new();
        for session in sessions {
            let answer = tokio::time::timeout(super::COMES, session).await;
            answers.push(answer.unwrap().unwrap());
        }
        answers
    };
    let is_whole = |answer: &Value| {
        // the version, the open end, the mode and the number of the ids, then the ids, in hex
        answer[0] == "NEG-MSG" && answer[2].as_str().unwrap().len() == 10 + 64 * whole
    };
    let refused = "rate-limited: the sessions of this relay leave room for ";
    let is_refused =
        |answer: &Value| answer[0] == "NEG-ERR" && answer[2].as_str().unwrap().starts_with(refused);
    let answers = at_once(16).await;
    for answer in &answers {
        assert!(is_whole(answer) || is_refused(answer), "{answer}");
    }
    assert!(answers.iter().any(&is_whole), "{answers:?}");
    assert!(answers.iter().any(&is_refused), "{answers:?}");
    let two = async { while !at_once(2).await.iter().all(&is_whole) {} };
    tokio::time::timeout(super::COMES, two).await.unwrap();
}

// Property: a session that cannot be says why: kinds stored without their content, a filter over the budget, a message
// for a session that is not open. Source of truth: docs/spec/api.md#archive-relay (the prefixes), NIP-77.
#[tokio::test(flavor = "multi_thread")]
async fn neg_refusals() {
    let db = fixture().await;
    let kinds = || KindPolicy::new(&[(Selector::Kind(Kind(7)), Level::Lean)], Level::Full).unwrap();
    let store = async || db.store_as(&db.reader().await).await;
    let operator = common::query_storing(&db, store().await, kinds()).await;
    let visitor = common::query_storing(&db, store().await, kinds()).await;
    let installation = Box::pin(common::installation(&db.postgres_url())).await;
    let app = App::public(common::access(), operator, visitor, installation);
    let mut shares = common::HOUR;
    shares.anonymous_budget.max_rows_to_read = 50;
    let addr = start(Arc::new(app.limited(shares))).await;
    let mut client = Client::open(addr).await;
    let lean = json!(["NEG-ERR", "n", "unsupported: not stored in full here"]);
    assert_eq!(
        refusal(&mut client, "n", json!({ "kinds": [7] })).await,
        lean
    );
    let broad = refusal(&mut client, "n", json!({ "kinds": [1] })).await;
    assert!(
        broad[2].as_str().unwrap().starts_with("blocked: "),
        "{broad}"
    );
    client.send(&json!(["NEG-MSG", "n", ALL])).await;
    let closed = client.next().await;
    assert!(
        closed[2].as_str().unwrap().starts_with("closed: "),
        "{closed}"
    );
}
