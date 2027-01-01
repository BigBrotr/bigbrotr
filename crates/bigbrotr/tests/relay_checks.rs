//! What collecting sees of its relays is in the record, from the connection to the row, and a start of collect with no way
//! out says nothing of them. The rules are tested as tables (`core/tests/relay_check.rs`, `collect::heard`).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;

use bigbrotr_core::url::canonical;
use bigbrotr_replay::{Config, Hostile, Rate, Refusal, Server};
use bigbrotr_store::testkit::TempDb;

use serde_json::{Value, json};

use common::role::{Collect, RELAYS_AT, count, env, recent, urls, wait_until};

/// How a relay stands, from PostgreSQL: the state, since when, and whether a silence waits for a second one.
type Stands = (String, i64, bool);

async fn standings(db: &TempDb) -> BTreeMap<String, Stands> {
    let sql = "SELECT u.url, s.state, (extract(epoch FROM s.since) * 1000)::bigint, s.failing_since IS NOT NULL \
               FROM relay_standing s JOIN relay_url u ON u.id = s.relay_url_id";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    rows.iter()
        .map(|r| (r.get(0), (r.get(1), r.get(2), r.get(3))))
        .collect()
}

/// The relays whose document is known, each with the name in it.
async fn documents(db: &TempDb) -> Vec<(String, String)> {
    let sql = "SELECT u.url, f.value::text FROM relay_fact f JOIN relay_url u ON u.id = f.relay_url_id \
               WHERE f.name = 'document'";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    let name = |text: String| {
        let value: Value = serde_json::from_str(&text).unwrap();
        value["doc"]["name"].as_str().unwrap_or_default().to_owned()
    };
    rows.iter().map(|r| (r.get(0), name(r.get(1)))).collect()
}

// Property: each relay stands as it answers, and its rows say what it said; after a start at which none of them can be
// reached, all stand as before, since the same moment. The address of a host of the user is in no row. Source of truth: how
// each made relay answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_connection_says_how_the_relay_stands() {
    let db = TempDb::new().await;
    let upgrade = |status, retry_after_s| {
        Hostile::Refuse(Refusal::Upgrade {
            status,
            retry_after_s,
            headers: Vec::new(),
        })
    };
    let config = Config {
        corpus: recent(20),
        relays: 2,
        rate: Rate::off(),
        hostile: vec![
            Hostile::AuthRead,
            upgrade(403, None),
            upgrade(503, None),
            upgrade(429, Some(60)),
        ],
        classes: Vec::new(),
        served_log: None,
    };
    let net = Server::spawn_with_paths_on(RELAYS_AT, config, Vec::new());
    let net = net.await.unwrap();
    let urls = urls(&net);
    for (relay, name) in [(0, "one"), (3, "refuses")] {
        net.set_nip11(relay, Some(json!({"name": name})));
    }
    let env = env(&db, &urls);
    // The relay `urls[1]` is on a machine of the user. `[resources]` is the last part of the file.
    let file = env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap();
    let text = std::fs::read_to_string(&file.1).unwrap();
    std::fs::write(&file.1, text + "own_hosts = [\"r1.replay.test\"]\n").unwrap();
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("each relay has a row and stands", &c, || async {
        count(&db, "SELECT uniqExact(relay_url_id) FROM relay_checks").await == 6
            && standings(&db).await.len() == 6
            && !documents(&db).await.is_empty()
    })
    .await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");

    let ids = "SELECT url, id FROM relay_url";
    let ids = db.postgres().query(ids, &[]).await.unwrap();
    let ids: BTreeMap<String, i32> = ids.iter().map(|r| (r.get(0), r.get(1))).collect();
    let before = standings(&db).await;
    for (url, answer, detail, state) in [
        (&urls[0], "online", "", "online"),
        (&urls[1], "online", "", "online"),
        (&urls[2], "auth_required", "auth-required", "auth_required"),
        // No relay ever spoke there: nothing to say of it yet.
        (&urls[3], "refuses", "HTTP 403", "not_checked"),
        (&urls[4], "error", "HTTP 503", "not_checked"),
        (&urls[5], "later", "HTTP 429", "not_checked"),
    ] {
        let url = canonical(url).unwrap();
        let sql = format!(
            "SELECT DISTINCT toString(answer), detail, toString(state) FROM relay_checks WHERE relay_url_id = {}",
            ids[url.as_str()]
        );
        let rows = db.clickhouse().query(&sql);
        let rows: Vec<(String, String, String)> = rows.fetch_all().await.unwrap();
        let want = (answer.to_owned(), detail.to_owned(), state.to_owned());
        let got: BTreeSet<_> = rows.into_iter().collect();
        assert_eq!(got, BTreeSet::from([want]), "{url}; log:\n{log}");
        assert_eq!(before[url.as_str()].0, state, "{url}");
        let sql = format!(
            "SELECT count() FROM relay_checks WHERE ip IS NOT NULL AND relay_url_id = {}",
            ids[url.as_str()]
        );
        let is_own = url.host() == "r1.replay.test";
        assert_eq!(count(&db, &sql).await == 0, is_own, "{url}");
    }

    // Once a day, and only of a relay that answers as one.
    let of_one = canonical(&urls[0]).unwrap().as_str().to_owned();
    assert_eq!(
        documents(&db).await,
        [(of_one, "one".to_owned())],
        "log:\n{log}"
    );
    let told = "SELECT count() FROM relay_facts WHERE name = 'document'";
    assert_eq!(count(&db, told).await, 1);

    drop(net);
    let rows = async || count(&db, "SELECT count() FROM relay_checks").await;
    let stored = rows().await;
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("each relay was dialled in vain", &c, || async {
        let sql = "SELECT uniqExact(relay_url_id) FROM checks WHERE type = 'open' AND reason = 'port-closed'";
        count(&db, sql).await == 6
    })
    .await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");
    assert_eq!(standings(&db).await, before, "log:\n{log}");
    assert_eq!(rows().await, stored, "log:\n{log}");
}

// Property: one of five relays dies while collect hears the other four, which have no reason to connect again: collect asks
// them for it, and says "no answer" of the dead one alone, since its first silence. Source of truth: the moment at which the
// made relay stops, and the four that go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_of_five_relays_dies() {
    let db = TempDb::new().await;
    let config = |relays| Config {
        corpus: recent(20),
        relays,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    let four = Server::spawn_with_paths_on(RELAYS_AT, config(4), Vec::new());
    let four = four.await.unwrap();
    let one = Server::spawn_with_paths_on(RELAYS_AT, config(1), Vec::new());
    let one = one.await.unwrap();
    let mut urls = urls(&four);
    let dead = format!("ws://dies.replay.test:{}", one.addr(0).port());
    urls.push(dead.clone());
    let dead = canonical(&dead).unwrap();
    let c = Collect::spawn(&env(&db, &urls), &[], Stdio::null());
    let online = async || {
        let standings = standings(&db).await;
        standings.values().filter(|s| s.0 == "online").count()
    };
    wait_until("all five are online", &c, || async { online().await == 5 }).await;
    let died_ms = bigbrotr_core::unix_ms(std::time::SystemTime::now());
    drop(one);
    wait_until("the dead one is told", &c, || async {
        standings(&db).await[dead.as_str()].0 == "no_answer"
    })
    .await;
    let since_ms = standings(&db).await[dead.as_str()].1;
    assert_eq!(online().await, 4);
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");
    assert!(
        (died_ms..died_ms + 30_000).contains(&since_ms),
        "{since_ms} {died_ms}; log:\n{log}"
    );
    // The others were asked for the sake of it: their hour was not over.
    let asked = "SELECT uniqExact(relay_url_id) FROM relay_checks WHERE opened_for = 'check' AND answer = 'online'";
    assert!(count(&db, asked).await >= 3, "log:\n{log}");
}
