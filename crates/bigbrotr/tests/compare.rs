//! Two addresses, one relay or two: the whole program against a server that answers on every path, where one path is a relay
//! of its own. The rules are tables (`core/tests/same_relay.rs`).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::process::Stdio;

use bigbrotr_core::Kind;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_replay::{At, Config, Rate, Server};
use bigbrotr_store::testkit::TempDb;

use common::role::{Collect, RELAYS_AT, count, env, recent, wait_until};

/// What each address counts as, its state, and the address that it is counted beside.
async fn counted(db: &TempDb) -> BTreeMap<String, (Option<String>, String, Option<String>)> {
    let sql = "SELECT r.url, r.counts_as, r.state, b.url FROM relay_url r LEFT JOIN relay_url b ON b.id = r.counts_as_id \
               WHERE r.id >= 0";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    rows.iter()
        .map(|r| (r.get(0), (r.get(1), r.get(2), r.get(3))))
        .collect()
}

// Property: a made-up path of a server that answers everywhere is a copy of its root, and a path with events of its own gets a
// second look before it is another relay. The copy is never read. Source of truth: which relay of the server takes each path.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_path_that_shows_the_events_of_the_root_is_a_copy() {
    let db = TempDb::new().await;
    let config = Config {
        corpus: recent(20),
        relays: 2,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    let paths = vec![vec![(At::Default, 0), (At::Exact("/own".to_owned()), 1)]];
    let net = Server::spawn_with_paths_on(RELAYS_AT, config, paths);
    let net = net.await.unwrap();
    // Each has 30 events that the other has not, all older than the time that a question is about.
    let before = recent(1)[0].created_at - 1_000;
    for (relay, n) in (0..2).flat_map(|r| (0..30).map(move |n| (r, n))) {
        let text = format!("{n} of {relay}");
        net.publish(
            relay,
            signed(&keys()[0], before + n, Kind(1), Vec::new(), text),
        );
    }
    let origin = format!("ws://r0.replay.test:{}", net.addr(0).port());
    let urls = ["", "/onyx", "/own"]
        .map(|path| format!("{origin}{path}"))
        .to_vec();
    let env = env(&db, &urls);
    let file = env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap();
    let text = "[collect]\nrelays = \"discovered\"\n\n[machine]\nmemory = \"8GB\"\n";
    std::fs::write(&file.1, text).unwrap();
    // All three are known when collect starts.
    for url in &urls {
        let sql = "WITH h AS (INSERT INTO host (name, network) VALUES ('r0.replay.test', 'clearnet') \
                     ON CONFLICT (name) DO UPDATE SET network = EXCLUDED.network RETURNING id) \
                   INSERT INTO relay_url (url, norm_version, host, network, state, state_at, discovered_at, discovered_source) \
                   SELECT $1, 1, id, 'clearnet', 'active', now(), now(), 'event' FROM h";
        let url = canonical(url).unwrap();
        db.postgres().execute(sql, &[&url.as_str()]).await.unwrap();
    }
    let c = Collect::spawn(&env, &[], Stdio::null());
    let of = |path: &str| {
        canonical(&format!("{origin}{path}"))
            .unwrap()
            .as_str()
            .to_owned()
    };
    let (root, onyx, own) = (of(""), of("/onyx"), of("/own"));
    wait_until("the addresses are compared", &c, || async {
        let all = counted(&db).await;
        let is_copy =
            |(as_, ..): &(Option<String>, String, Option<String>)| as_.as_deref() == Some("copy");
        all.len() == 3
            && all.values().all(|(as_, ..)| as_.is_some())
            && all.get(&onyx).is_some_and(is_copy)
    })
    .await;
    let first = counted(&db).await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");
    let line = |counts_as: &str, state: &str, beside: Option<&String>| {
        (
            Some(counts_as.to_owned()),
            state.to_owned(),
            beside.cloned(),
        )
    };
    assert_eq!(first[&root], line("relay", "active", None), "log:\n{log}");
    assert_eq!(
        first[&onyx],
        line("copy", "alias", Some(&root)),
        "log:\n{log}"
    );
    assert_eq!(
        first[&own],
        line("not_known", "active", Some(&root)),
        "log:\n{log}"
    );

    // The copy was never read: its comparison came first.
    for (url, is_read) in [(&root, true), (&onyx, false)] {
        let id = "SELECT id FROM relay_url WHERE url = $1";
        let id: i32 = db.postgres().query_one(id, &[url]).await.unwrap().get(0);
        let read = format!("SELECT count() FROM readings WHERE relay_url_id = {id}");
        assert_eq!(count(&db, &read).await > 0, is_read, "{url}; log:\n{log}");
    }

    // An hour later: here the time of the second look is moved.
    let now = "UPDATE relay_compared SET next_at = now() WHERE in_doubt";
    assert_eq!(db.postgres().execute(now, &[]).await.unwrap(), 1);
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("the second look proves it", &c, || async {
        counted(&db).await[&own].0.as_deref() == Some("relay")
    })
    .await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");
    assert_eq!(counted(&db).await[&own], line("relay", "active", None));
}
