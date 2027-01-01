//! From a name to a relay that is read, with the whole program against made relays: a person gives one address, and an event
//! of that relay names the others. Who is asked first is a test of the store (`store/tests/names.rs`).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::process::Stdio;

use bigbrotr_core::Kind;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_replay::{Config, Hostile, Rate, Refusal, Server};
use bigbrotr_store::testkit::TempDb;

use common::role::{Collect, RELAYS_AT, count, env, recent, urls, wait_until};

/// Each address that waits, with its reason and that of its door.
async fn waiting(db: &TempDb) -> BTreeMap<String, (Option<String>, Option<String>)> {
    let sql =
        "SELECT n.url, n.reason, d.reason FROM named_url n LEFT JOIN door d USING (host, port)";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    rows.iter()
        .map(|r| (r.get(0), (r.get(1), r.get(2))))
        .collect()
}

// Property: what speaks the protocol becomes a relay and is read, what does not waits with its reason, and the addresses of a
// host that does not open wait together. Source of truth: how each made relay answers, and the events that they hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relay_that_an_event_names_is_found_asked_and_read() {
    let db = TempDb::new().await;
    let refuse = Hostile::Refuse(Refusal::Upgrade {
        status: 404,
        retry_after_s: None,
        headers: Vec::new(),
    });
    let config = Config {
        corpus: recent(20),
        relays: 2,
        rate: Rate::off(),
        hostile: vec![refuse],
        classes: Vec::new(),
        served_log: None,
    };
    let net = Server::spawn_with_paths_on(RELAYS_AT, config, Vec::new());
    let net = net.await.unwrap();
    let urls = urls(&net);
    let [known, new, web] = urls.as_slice() else {
        panic!("{urls:?}")
    };
    // No port listens there.
    let gone = ["ws://r1.replay.test:9/a", "ws://r1.replay.test:9/b"];
    let env = env(&db, &urls);
    let file = env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap();
    std::fs::write(
        &file.1,
        "[collect]\nrelays = \"discovered\"\n\n[resources]\nmemory = \"8GB\"\n",
    )
    .unwrap();
    let person = format!(
        "INSERT INTO named_url (url, host, port, domain, network, named_at, named_in, next_at) \
         SELECT '{known}', 'r0.replay.test', {}, 'replay.test', 'clearnet', now(), 'person', now()",
        net.addr(0).port()
    );
    db.postgres().batch_execute(&person).await.unwrap();

    let names = [new, web, gone[0], gone[1]];
    let tags = names.map(|u| vec!["r".to_owned(), (*u).to_owned()]);
    let now = recent(1)[0].created_at;
    let list = signed(&keys()[0], now, Kind(10_002), tags.to_vec(), String::new());
    net.publish(0, list);
    let c = Collect::spawn(&env, &[], Stdio::null());
    let reads = format!(
        "SELECT uniqExact(relay_url_id) FROM relay_checks WHERE answer = 'online' AND relay_url_id IN \
           (SELECT id FROM relay_urls WHERE url IN ('{known}', '{new}'))"
    );
    wait_until(
        "both relays are read, and the others have a reason",
        &c,
        || async {
            let waiting = waiting(&db).await;
            count(&db, &reads).await == 2
                && waiting.len() == 4
                && waiting.values().all(|w| w.0.is_some() || w.1.is_some())
        },
    )
    .await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");

    let text = |s: &str| Some(s.to_owned());
    let root = |u: &str| {
        canonical(u)
            .unwrap()
            .as_str()
            .trim_end_matches(['a', 'b'])
            .trim_end_matches('/')
            .to_owned()
    };
    let want = BTreeMap::from([
        (
            canonical(web).unwrap().as_str().to_owned(),
            (text("HTTP 404"), None),
        ),
        (gone[0].to_owned(), (None, text("port-closed"))),
        (gone[1].to_owned(), (None, text("port-closed"))),
        (root(gone[0]), (None, text("port-closed"))),
    ]);
    assert_eq!(waiting(&db).await, want, "log:\n{log}");
}
