//! The limits of a connection and of an address, and what a program reads of them.

use std::sync::Arc;

use bigbrotr_net::msg::RelayMsg;
use bigbrotr_net::neg::Caps;
use bigbrotr_serve::http::{App, Limits as Shares, Trust};
use bigbrotr_serve::relay::{Limits, Settings};
use bigbrotr_store::testkit::TempDb;
use serde_json::{Value, json};

use super::{Client, common, start, trust};

async fn app(db: &TempDb, limits: Limits) -> Arc<App> {
    app_behind(db, limits, trust()).await
}

async fn app_behind(db: &TempDb, limits: Limits, trust: Trust) -> Arc<App> {
    let app = common::limited(db, common::HOUR, trust).await;
    let app = Arc::into_inner(app).unwrap();
    Arc::new(app.relaying(Settings::default(), limits))
}

// Property: one more connection of an address than its limit gets `429` with the wait, another address none of it, and a
// closed connection gives its place back; over the limit of all it is `503`. Source of truth:
// docs/spec/api.md#archive-relay (8 connections per client address, HTTP 429 with `Retry-After: 60` at the upgrade).
#[tokio::test(flavor = "multi_thread")]
async fn places_of_an_address() {
    let db = TempDb::with_views().await;
    let limits = Limits {
        connections: 10,
        ..Limits::START
    };
    let addr = start(app(&db, limits).await).await;
    let one = [("x-forwarded-for", "203.0.113.7")];
    let mut held = Vec::new();
    for _ in 0..8 {
        held.push(Client::with(addr, &one).await.unwrap());
    }
    let refused = Client::with(addr, &one).await.err().unwrap();
    assert_eq!(refused.status(), 429);
    assert_eq!(refused.headers()["retry-after"], "60");

    let other = [("x-forwarded-for", "203.0.113.8")];
    for _ in 0..2 {
        held.push(Client::with(addr, &other).await.unwrap());
    }
    let full = Client::with(addr, &other).await.err().unwrap();
    assert_eq!(full.status(), 503);

    let mut last = held.remove(0);
    last.socket.close(None).await.unwrap();
    while last.heard().await.is_some() {}
    // the session ends behind its last byte
    let again = async {
        loop {
            match Client::with(addr, &one).await {
                Ok(client) => return client,
                Err(_) => tokio::task::yield_now().await,
            }
        }
    };
    tokio::time::timeout(super::COMES, again).await.unwrap();
}

// Property: only a peer of the network of the proxy names the address of a client: a client that connects by itself, or
// through the gateway of that network, has the places of its own address, whatever its header says. Source of truth:
// docs/spec/security.md#public-mode.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_does_not_name_itself() {
    let db = TempDb::with_views().await;
    let limits = Limits {
        per_address: 1,
        ..Limits::START
    };
    // The client comes from 127.0.0.1: outside the first network, the gateway of the second, a peer in the third.
    for (edge, is_named) in [
        ("127.9.0.0/28", false),
        ("127.0.0.0/28", false),
        ("126.0.0.0/7", true),
    ] {
        let trust = Trust {
            edge: Some(edge.parse().unwrap()),
            proxies: Vec::new(),
        };
        let addr = start(app_behind(&db, limits, trust).await).await;
        let from =
            |address| async move { Client::with(addr, &[("x-forwarded-for", address)]).await };
        let _first = from("203.0.113.7").await.unwrap();
        let second = from("203.0.113.8").await;
        assert_eq!(second.is_ok(), is_named, "{edge}");
        if let Err(refused) = second {
            assert_eq!(refused.status(), 429, "{edge}");
        }
    }
}

// Property: the subscriptions of a connection have a limit, which the refusal names, a closed one gives its place back,
// and one that replaces an open one takes none; the largest message is answered and one byte more ends the connection
// with the code of a message that is too big. Source of truth: docs/spec/api.md#archive-relay (20 subscriptions) and
// docs/spec/security.md#input-limits (128 KiB per client message), RFC 6455 (1009).
#[tokio::test(flavor = "multi_thread")]
async fn archive_relay_limits() {
    let db = TempDb::with_views().await;
    let addr = start(app(&db, Limits::START).await).await;
    let mut client = Client::open(addr).await;
    let asks = |i: usize| json!(["REQ", format!("s{i}"), { "limit": 0 }]);
    for i in 0..20 {
        client.send(&asks(i)).await;
        assert_eq!(client.next().await, json!(["EOSE", format!("s{i}")]));
    }
    client.send(&asks(20)).await;
    let refused = json!(["CLOSED", "s20", "blocked: 21 subscriptions, limit 20"]);
    assert_eq!(client.next().await, refused);
    client.send(&asks(3)).await;
    assert_eq!(client.next().await, json!(["EOSE", "s3"]));
    client.send(&json!(["CLOSE", "s3"])).await;
    client.send(&asks(20)).await;
    assert_eq!(client.next().await, json!(["EOSE", "s20"]));

    let filler = |n: usize| {
        let message = format!(r#"["{}"]"#, "x".repeat(n - 4));
        assert_eq!(message.len(), n);
        message
    };
    client.say(&filler(128 * 1024)).await;
    assert_eq!(client.next().await[0], "NOTICE");
    client.say(&filler(128 * 1024 + 1)).await;
    assert_eq!(client.heard().await, None);
}

// Property: a request that has used the rows of its address gets the wait in milliseconds beside its reason, and a
// client that sends no array or an unknown word gets a notice and stays connected. Source of truth: NIP-01 (the 4th
// element of a `CLOSED`, a decimal text) and docs/spec/api.md#archive-relay ("The relay sends the signals that collect obeys").
#[tokio::test(flavor = "multi_thread")]
async fn signals_a_program_reads() {
    let db = crate::record::fixture::fixture().await;
    let shares = Shares {
        address_rows: 1,
        ..common::HOUR
    };
    let addr = start(common::limited(&db, shares, trust()).await).await;
    let mut client = Client::open(addr).await;
    for words in ["no JSON", "{}", r#"["WHAT"]"#] {
        client.say(words).await;
        let notice = client.next().await;
        assert!(
            notice[1].as_str().unwrap().starts_with("invalid: "),
            "{notice}"
        );
    }
    assert_eq!(client.req(&[json!({ "limit": 1 })]).await.1[0], "EOSE");
    let (_, used) = client.req(&[json!({ "limit": 1 })]).await;
    assert_eq!(used[0], "CLOSED");
    assert!(
        used[2].as_str().unwrap().starts_with("rate-limited: "),
        "{used}"
    );
    // as the client of collect reads it, which takes a text alone
    let text = used.to_string();
    let RelayMsg::Closed { params, .. } = RelayMsg::parse(text.as_bytes()).unwrap() else {
        panic!("no CLOSED: {used}");
    };
    let wait: u64 = params.unwrap().parse().unwrap();
    assert!((1_000..=3_600_000).contains(&wait), "{used}");
}

// Property: the document names the limits in force and the protocols that are served, each field from its place in the
// configuration, and no field without a value; any page may read it, a browser that opens the path learns what it is.
// Source of truth: NIP-11 (its fields and its three headers) and the document of docs/spec/api.md#archive-relay.
#[tokio::test(flavor = "multi_thread")]
async fn nip11_document() {
    let db = TempDb::with_views().await;
    let limits = Limits {
        subscriptions: 7,
        sessions: Caps::START,
        ..Limits::START
    };
    let addr = start(app(&db, limits).await).await;
    let ask = async |method: &str, accept: &str| {
        let accept = format!("accept: {accept}");
        common::send(addr, method, "/relay", &[&accept], "").await
    };
    let answer = ask("GET", "application/nostr+json").await;
    assert_eq!(answer.status, 200);
    assert_eq!(
        answer.header("content-type"),
        Some("application/nostr+json")
    );
    let got: Value = serde_json::from_slice(&answer.body).unwrap();
    let want = json!({
        "name": "Example Observatory",
        "description": "Read-only archive of a BigBrotr installation. Events are served unchanged and verifiable.",
        "software": "https://github.com/BigBrotr/bigbrotr",
        "version": "0.6.0",
        "contact": "mailto:ops@example.org",
        "supported_nips": [1, 11, 42, 45, 67, 77],
        "limitation": { "max_message_length": 131_072, "max_subscriptions": 7, "max_subid_length": 64,
                        "max_limit": 500, "default_limit": 100, "auth_required": false, "restricted_writes": true },
    });
    assert_eq!(got, want);
    let preflight = ask("OPTIONS", "*/*").await;
    assert_eq!(preflight.status, 204);
    for answer in [&answer, &preflight] {
        for name in ["origin", "headers", "methods"] {
            assert!(
                answer
                    .header(&format!("access-control-allow-{name}"))
                    .is_some()
            );
        }
    }
    let page = ask("GET", "text/html").await;
    assert_eq!(
        (page.status, page.header("upgrade")),
        (426, Some("websocket"))
    );
    assert!(String::from_utf8_lossy(&page.body).contains("Nostr relay"));
}
