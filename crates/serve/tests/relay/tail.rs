//! What a subscription gets after its `EOSE` (docs/spec/api.md#archive-relay, the live tail).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_net::neg::Caps;
use bigbrotr_serve::relay::{Limits, Settings};
use bigbrotr_serve::tokens;
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};
use tokio::net::TcpSocket;

use super::{Client, common, start};
use crate::record::fixture::{Ev, bodies, fixture, insert_events, tag};
use crate::record::{
    A1, ALL, INS, T0, acknowledge, acknowledge_of, arrive, database, rebuild, run,
};

/// A number for an epoch of now: a tail starts at the last one.
pub(crate) fn epoch(after_ms: u64) -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    u64::try_from(now.as_millis()).unwrap() + after_ms
}

fn event(n: u8, kind: u16, created_at: u64, level: &'static str) -> Ev {
    Ev {
        id: format!("{n:02x}").repeat(32),
        pubkey: A1,
        kind,
        created_at,
        level,
        tags: vec![tag(&["t", "nostr"])],
    }
}

/// Writes `events` of live under the epoch number `epoch`, which stays open: a writer takes its number first.
async fn write(db: &TempDb, epoch: u64, events: &[Ev]) {
    write_of(db, "live", epoch, events).await;
}

async fn write_of(db: &TempDb, writer: &str, epoch: u64, events: &[Ev]) {
    let open = format!("INSERT INTO open_epoch VALUES ({epoch}, '{writer}')");
    db.postgres().batch_execute(&open).await.unwrap();
    run(db, &insert_events(events)).await;
    let ids: Vec<String> = events
        .iter()
        .map(|e| format!("unhex('{}')", e.id))
        .collect();
    let rows = format!(
        "INSERT INTO by_arrival SELECT {epoch}, substring(id, 1, 8), kind, created_at, substring(pubkey, 1, 4) \
         FROM events WHERE id IN ({})",
        ids.join(", ")
    );
    run(db, &rows).await;
}

/// The ids of the next `n` events of `sub`.
async fn next_of(client: &mut Client, sub: &str, n: usize) -> Vec<String> {
    let mut ids = Vec::new();
    for _ in 0..n {
        let message = client.next().await;
        assert_eq!(
            (&message[0], &message[1]),
            (&json!("EVENT"), &json!(sub)),
            "{message}"
        );
        ids.push(message[2]["id"].as_str().unwrap().to_owned());
    }
    ids
}

// Property (`relay::live_tail_by_arrival`): after its `EOSE` a subscription gets each event of a later epoch that its
// filter holds, once, also one that is a year old and whatever its `limit`; one that history gave does not come again
// when its epoch is acknowledged; an epoch that an import or history holds open delays nothing, and its events, all of
// them old, are not sent; the words of a search count for the kinds of the text index; an event without its content and one of another
// filter are not sent; a closed subscription gets nothing. Source of truth: docs/spec/api.md#archive-relay, and the
// order in which this test acknowledges the epochs.
#[tokio::test(flavor = "multi_thread")]
async fn live_tail_by_arrival() {
    let db = database().await;
    let base = epoch(0);
    let of = |n: u8| event(n, 1, T0 + u64::from(n), "full");
    write(&db, base, &[of(1)]).await;
    acknowledge(&db, &[base]).await;
    // in the store, and not acknowledged
    write(&db, base + 10, &[of(2)]).await;
    rebuild(&db, &ALL).await;

    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;
    client
        .ask("REQ", &[json!({ "kinds": [1], "limit": 5 })])
        .await;
    let (got, end) = client.events("s").await;
    assert_eq!((got, &end[0]), (vec![of(2).id, of(1).id], &json!("EOSE")));
    client.send(&json!(["REQ", "gone", {}])).await;
    let (_, end) = client.events("gone").await;
    assert_eq!(end[1], "gone");
    client.send(&json!(["CLOSE", "gone"])).await;

    let old = event(3, 1, T0 - 365 * 86_400, "full");
    let others = [event(4, 1, T0, "lean"), event(5, 7, T0, "full")];
    write(
        &db,
        base + 20,
        &[std::slice::from_ref(&old), others.as_slice()].concat(),
    )
    .await;
    write_of(&db, "import:7", base + 30, &[of(6)]).await;
    write_of(&db, "bulk", base + 35, &[of(12)]).await;
    write(&db, base + 40, &[of(7)]).await;
    acknowledge(&db, &[base + 10, base + 20, base + 40]).await;
    // the epochs of the import and of history are still open below the last one
    assert_eq!(next_of(&mut client, "s", 2).await, [old.id, of(7).id]);
    acknowledge_of(&db, "import:7", &[base + 30]).await;
    acknowledge_of(&db, "bulk", &[base + 35]).await;
    write(&db, base + 45, &[of(11)]).await;
    acknowledge(&db, &[base + 45]).await;
    assert_eq!(next_of(&mut client, "s", 1).await, [of(11).id]);

    let two = [
        json!({ "kinds": [7], "limit": 0 }),
        json!({ "#t": ["nostr"], "limit": 0 }),
    ];
    client.ask("REQ", &two).await;
    assert_eq!(client.next().await, json!(["EOSE", "s"]));
    write(&db, base + 50, &[event(8, 7, T0, "full")]).await;
    acknowledge(&db, &[base + 50]).await;
    assert_eq!(
        next_of(&mut client, "s", 1).await,
        [event(8, 7, T0, "full").id]
    );
    // of the kinds that the text index holds
    let index = json!({ "state": "ready", "progress": 100, "kinds": [[1, 1]], "stop": null });
    let says = format!(
        "INSERT INTO role_status (role, at, state, since, fields) \
         VALUES ('maintain', now(), 'running', now(), '{}')",
        json!({ "text_index": index })
    );
    db.postgres().batch_execute(&says).await.unwrap();
    client
        .ask("REQ", &[json!({ "search": "text", "limit": 0 })])
        .await;
    assert_eq!(client.next().await, json!(["EOSE", "s"]));
    let both = [event(9, 7, T0, "full"), event(10, 1, T0, "full")];
    write(&db, base + 60, &both).await;
    acknowledge(&db, &[base + 60]).await;
    assert_eq!(next_of(&mut client, "s", 1).await, [both[1].id.clone()]);
    rebuild(&db, &ALL).await;
    client.send(&json!(["COUNT", "c", { "kinds": [7] }])).await;
    assert_eq!(client.next().await, json!(["COUNT", "c", { "count": 3 }]));
}

// Property: an event that history stores first comes to a subscription once, when its epoch is acknowledged; one that was
// created more than 48 h before the subscription began does not come, nor one of an import, nor one that the stored part
// gave while its epoch was open. The open epoch of history holds back no event of live. With a tail of live alone the
// first event never comes; with one place for both lanes it is passed over, as live goes on first. Source of truth:
// docs/spec/api.md#archive-relay ("The live tail"), and the order in which this test acknowledges the epochs.
#[tokio::test(flavor = "multi_thread")]
async fn new_events_of_history() {
    let db = database().await;
    let base = epoch(0);
    acknowledge(&db, &[base]).await;
    acknowledge_of(&db, "bulk", &[base + 1]).await;
    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;
    client.ask("REQ", &[json!({ "limit": 0 })]).await;
    assert_eq!(client.next().await, json!(["EOSE", "s"]));
    // created while the test runs, or 50 hours before the subscription
    let now = base / 1_000;
    let new = |n: u8| event(n, 1, now + 3_600 + u64::from(n), "full");
    let old = event(9, 1, now - 50 * 3_600, "full");

    write_of(&db, "bulk", base + 10, &[new(1), old.clone()]).await;
    write_of(&db, "import:7", base + 11, &[new(2)]).await;
    write(&db, base + 20, &[new(3)]).await;
    acknowledge(&db, &[base + 20]).await;
    assert_eq!(next_of(&mut client, "s", 1).await, [new(3).id]);
    acknowledge_of(&db, "import:7", &[base + 11]).await;
    acknowledge_of(&db, "bulk", &[base + 10]).await;
    assert_eq!(next_of(&mut client, "s", 1).await, [new(1).id]);

    write_of(&db, "bulk", base + 30, &[new(4)]).await;
    rebuild(&db, &ALL).await;
    client.ask("REQ", &[json!({ "limit": 1 })]).await;
    let (got, _) = client.events("s").await;
    assert_eq!(got, [new(4).id]);
    // live is long past the end of the stored part, and history is not
    let later = epoch(3_600_000);
    write(&db, later, &[new(6)]).await;
    acknowledge(&db, &[later]).await;
    assert_eq!(next_of(&mut client, "s", 1).await, [new(6).id]);
    acknowledge_of(&db, "bulk", &[base + 30]).await;
    write_of(&db, "bulk", base + 40, &[new(5)]).await;
    acknowledge_of(&db, "bulk", &[base + 40]).await;
    assert_eq!(next_of(&mut client, "s", 1).await, [new(5).id]);
}

// Property: a subscription gets an event that history stores after it began and that was created before it, up to 48 h
// back, and from the `since` of its filter on; no `since` and 0 say the same; each filter of a subscription has its own.
// Source of truth: docs/spec/api.md#archive-relay ("The live tail"), and the creation times written here. Each
// subscription gets the last event, so none of the others can still come.
#[tokio::test(flavor = "multi_thread")]
async fn late_events_of_history() {
    const HOUR: u64 = 3_600;
    let db = database().await;
    let base = epoch(0);
    acknowledge_of(&db, "bulk", &[base]).await;
    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;
    let now = base / 1_000;
    let subs = [
        ("none", vec![json!({ "limit": 0 })]),
        (
            "since",
            vec![json!({ "limit": 0, "since": now - 2 * HOUR })],
        ),
        ("zero", vec![json!({ "limit": 0, "since": 0 })]),
        (
            "two",
            vec![
                json!({ "limit": 0, "kinds": [1], "since": now - 5 * HOUR }),
                json!({ "limit": 0, "kinds": [7], "since": now - 2 * HOUR }),
            ],
        ),
        (
            "one of two",
            vec![
                json!({ "limit": 0, "kinds": [1] }),
                json!({ "limit": 0, "kinds": [7], "since": now - 2 * HOUR }),
            ],
        ),
    ];
    for (sub, filters) in &subs {
        let req = [&[json!("REQ"), json!(sub)], filters.as_slice()].concat();
        client.send(&Value::from(req)).await;
        assert_eq!(client.next().await, json!(["EOSE", sub]));
    }
    // the id says the kind and the hours before the start
    let ago = |id: u8, kind: u16, hours: u64| event(id, kind, now - hours * HOUR, "full");
    let last = event(99, 1, now + HOUR, "full");
    let events = [
        ago(11, 1, 1),
        ago(13, 1, 3),
        ago(16, 1, 6),
        ago(59, 1, 49),
        ago(71, 7, 1),
        ago(73, 7, 3),
    ];
    write_of(&db, "bulk", base + 10, &events).await;
    acknowledge_of(&db, "bulk", &[base + 10]).await;
    write_of(&db, "bulk", base + 20, std::slice::from_ref(&last)).await;
    acknowledge_of(&db, "bulk", &[base + 20]).await;

    let mut got: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut open = subs.len();
    while open > 0 {
        let message = client.next().await;
        assert_eq!(message[0], "EVENT", "{message}");
        let [sub, id] = [&message[1], &message[2]["id"]].map(|v| v.as_str().unwrap().to_owned());
        open -= usize::from(id == last.id);
        got.entry(sub).or_default().push(id[..2].to_owned());
    }
    let want = |ids: &[u8]| -> Vec<String> { ids.iter().map(|id| format!("{id:02x}")).collect() };
    for (sub, ids) in [
        ("none", [11, 13, 16, 71, 73, 99].as_slice()),
        ("since", &[11, 71, 99]),
        ("zero", &[11, 13, 16, 71, 73, 99]),
        ("two", &[11, 13, 71, 99]),
        ("one of two", &[11, 13, 16, 71, 99]),
    ] {
        assert_eq!(got[sub], want(ids), "{sub}");
    }
}

// Property: the walker reads the events of history from the lowest time that an open subscription asks for: it rises
// when the one with the oldest `since` closes, and when the connection of the next one is cut. Source of truth:
// `system.query_log`, as admin, for the reads of `by_arrival`, and the filters of this test.
#[tokio::test(flavor = "multi_thread")]
async fn history_is_read_for_who_is_there() {
    const HOUR: u64 = 3_600;
    let db = database().await;
    let base = epoch(0);
    acknowledge_of(&db, "bulk", &[base]).await;
    let addr = start(common::app(&db).await).await;
    let now = base / 1_000;
    let mut clients = Vec::new();
    for hours in [1, 20, 40] {
        let mut client = Client::open(addr).await;
        let filter = json!({ "limit": 0, "since": now - hours * HOUR });
        client.ask("REQ", &[filter]).await;
        assert_eq!(client.next().await, json!(["EOSE", "s"]));
        clients.push(client);
    }
    let [mut stays, cut, mut closes] = <[Client; 3]>::try_from(clients).ok().unwrap();

    let mut epochs = 0;
    // The bound of the read of one more epoch, which `stays` gets.
    let mut next = async || -> u64 {
        epochs += 1;
        let number = base + u64::from(epochs) * 10;
        let new = event(epochs, 1, now + HOUR, "full");
        write_of(&db, "bulk", number, std::slice::from_ref(&new)).await;
        acknowledge_of(&db, "bulk", &[number]).await;
        assert_eq!(next_of(&mut stays, "s", 1).await, [new.id]);
        let sql = "SELECT toUInt64(extract(query, 'created_at >= ([0-9]+)')) FROM system.query_log \
                   WHERE current_database = ? AND type = 'QueryFinish' AND log_comment = 'query arrival read' \
                   AND query LIKE '%by_arrival%' ORDER BY event_time_microseconds";
        let bounds: Vec<u64> = db.query_log(sql, usize::from(epochs)).await;
        assert_eq!(bounds.len(), usize::from(epochs));
        bounds[bounds.len() - 1]
    };
    assert_eq!(next().await, now - 40 * HOUR);
    closes.send(&json!(["CLOSE", "s"])).await;
    // the answer to an unknown verb: the one before it is done
    closes.send(&json!(["DONE"])).await;
    while closes.next().await[0] != "NOTICE" {}
    assert_eq!(next().await, now - 20 * HOUR);
    drop(cut);
    // serve sees the end of a connection a moment later
    let mut last = now - 20 * HOUR;
    for _ in 0..20 {
        last = next().await;
        if last != now - 20 * HOUR {
            break;
        }
    }
    assert_eq!(last, now - HOUR);
}

// Property: the ids of what history gave leave the memory soon after, also while nothing arrives and neither lane has an
// epoch, and at once with their subscription. Meanwhile they have room in the memory of the NIP-77 sessions, and history is
// given whole where none is left. Source of truth: docs/spec/api.md#archive-relay ("The memory of the sessions"), with room
// for three records of each event here: two for its id, and half of the third for the set of a session.
#[tokio::test(flavor = "multi_thread")]
async fn the_ids_of_history_leave_an_idle_tail() {
    let db = fixture().await;
    let n = bodies().iter().filter(|e| e.kind == 7).count();
    let limits = Limits {
        sessions: Caps {
            in_memory: 3 * n,
            ..Caps::START
        },
        ..Limits::START
    };
    let app = Arc::into_inner(common::app(&db).await).unwrap();
    let addr = start(Arc::new(app.relaying(Settings::default(), limits))).await;
    let mut client = Client::open(addr).await;
    let seventh = || json!({ "kinds": [7] });
    let history = async |client: &mut Client, sub: &str| {
        client.send(&json!(["REQ", sub, seventh()])).await;
        let (got, end) = client.events(sub).await;
        assert_eq!((got.len(), &end[0]), (n, &json!("EOSE")), "{sub}: {end}");
    };
    let sync = async |client: &mut Client| {
        client
            .send(&json!(["NEG-OPEN", "n", seventh(), "6100000200"]))
            .await;
        client.next().await
    };
    history(&mut client, "a").await;
    let refused = sync(&mut client).await;
    let why = format!(
        "rate-limited: the sessions of this relay leave room for {} records",
        n / 2
    );
    assert!(refused[2].as_str().unwrap().starts_with(&why), "{refused}");
    history(&mut client, "b").await;
    let open = async { while sync(&mut client).await[0] != "NEG-MSG" {} };
    tokio::time::timeout(super::COMES, open).await.unwrap();

    history(&mut client, "c").await;
    client.send(&json!(["NEG-CLOSE", "n"])).await;
    assert_eq!(sync(&mut client).await[0], "NEG-ERR");
    client.send(&json!(["CLOSE", "c"])).await;
    assert_eq!(sync(&mut client).await[0], "NEG-MSG");
}

// Property (`relay::slow_consumer`): the subscriptions of a client that stops reading end with the reason once 16 MiB of
// newer events have come, its connection lives and opens a new one, and another client gets every event of the same tail.
// Source of truth: docs/spec/api.md#archive-relay ("A slow client") and the 240 events of 100 kB of this test.
#[tokio::test(flavor = "multi_thread")]
async fn slow_consumer() {
    const EVENTS: usize = 240;
    let db = database().await;
    let base = epoch(0);
    acknowledge(&db, &[base]).await;
    // the bodies are there before the clients: the tail finds them at their arrival
    let large = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
         SELECT 1, unhex('{A1}'), {T0} + number, SHA256(toString(number)), unhex(repeat('00', 64)), [], \
         repeat('x', 100000), 100000, 'full', {INS} FROM numbers({EVENTS})"
    );
    run(&db, &large).await;
    let addr = start(common::app(&db).await).await;
    // what the system holds for a client that does not read is no part of the limit
    let socket = TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(8 * 1024).unwrap();
    let mut slow = Client::over(socket.connect(addr).await.unwrap(), addr, &[])
        .await
        .unwrap();
    let mut other = Client::open(addr).await;
    for client in [&mut slow, &mut other] {
        client.ask("REQ", &[json!({ "limit": 0 })]).await;
        assert_eq!(client.next().await, json!(["EOSE", "s"]));
    }
    arrive(&db, &(base + 10).to_string(), "1").await;
    for _ in 0..EVENTS {
        next_of(&mut other, "s", 1).await;
        // it reads nothing, and is there: a client that sends nothing either is closed as silent
        slow.send(&json!(["CLOSE", "none"])).await;
    }

    let (got, end) = slow.events("s").await;
    assert!(got.len() < EVENTS, "{}", got.len());
    assert_eq!(end, json!(["CLOSED", "s", "error: slow consumer"]));
    let (_, end) = slow.req(&[json!({ "limit": 1 })]).await;
    assert_eq!(end[0], "EOSE");
}

// Property: a client that reads is not slow, however many of its subscriptions one event is for: each of them gets each
// event, also when these are together more than 1 MiB and several batches of the tail come at once. Source of truth:
// docs/spec/api.md#archive-relay ("A slow client") and the 9 events of 100 kB for 12 subscriptions of this test.
#[tokio::test(flavor = "multi_thread")]
async fn many_subscriptions_are_no_slow_client() {
    const SUBS: usize = 12;
    const EVENTS: usize = 9;
    let db = database().await;
    let base = epoch(0);
    acknowledge(&db, &[base]).await;
    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;
    for n in 0..SUBS {
        let sub = format!("s{n}");
        client.send(&json!(["REQ", sub, { "limit": 0 }])).await;
        assert_eq!(client.next().await, json!(["EOSE", sub]));
    }
    let large = format!(
        "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, insert_day) \
         SELECT 1, unhex('{A1}'), {T0} + number, SHA256(toString(number)), unhex(repeat('00', 64)), [], \
         repeat('x', 100000), 100000, 'full', {INS} FROM numbers({EVENTS})"
    );
    run(&db, &large).await;
    arrive(&db, &(base + 10).to_string(), "1").await;
    for _ in 0..EVENTS * SUBS {
        let message = client.next().await;
        assert_eq!(message[0], "EVENT", "{message}");
    }
}

// Property: a refused `REQ` ends the open subscription whose id it takes, for the client has got the `CLOSED` of that
// id: no event comes under it any more. Source of truth: NIP-01 (a `REQ` with a known id replaces the subscription,
// `CLOSED`: it has ended).
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_req_ends_the_open_one() {
    let db = database().await;
    let base = epoch(0);
    acknowledge(&db, &[base]).await;
    let addr = start(common::app(&db).await).await;
    let mut client = Client::open(addr).await;
    for sub in ["s", "other"] {
        client.send(&json!(["REQ", sub, { "limit": 0 }])).await;
        assert_eq!(client.next().await, json!(["EOSE", sub]));
    }
    client.ask("REQ", &[json!({ "kinds": [] })]).await;
    assert_eq!(client.next().await[0], "CLOSED");
    let one = event(1, 1, T0, "full");
    write(&db, base + 10, std::slice::from_ref(&one)).await;
    acknowledge(&db, &[base + 10]).await;
    assert_eq!(next_of(&mut client, "other", 1).await, [one.id]);
}

// Property: a subscription of a token that is gone from the file ends with the next events. Source of truth:
// docs/spec/api.md#access (what an open connection of a removed token does).
#[tokio::test(flavor = "multi_thread")]
async fn a_token_that_ends() {
    let db = database().await;
    let base = epoch(0);
    acknowledge(&db, &[base]).await;
    let app = super::auth::private(&db, None).await;
    let addr = start(Arc::clone(&app)).await;
    let bearer = [("authorization", "Bearer bbt_b0b")];
    let mut client = Client::with(addr, &bearer).await.unwrap();
    client.ask("REQ", &[json!({ "limit": 0 })]).await;
    assert_eq!(client.next().await[0], "EOSE");
    let left = "alice bbt_a11ce unlimited read\n";
    app.access.replace(tokens::parse(left).unwrap());
    write(&db, base + 10, &[event(1, 1, T0, "full")]).await;
    acknowledge(&db, &[base + 10]).await;
    let end: Value = client.next().await;
    assert_eq!((&end[0], &end[1]), (&json!("CLOSED"), &json!("s")));
    assert!(
        end[2].as_str().unwrap().starts_with("auth-required: "),
        "{end}"
    );
}
