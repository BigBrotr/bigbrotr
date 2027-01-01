//! What collecting sees of its relays is in the record, from the connection to the row, and a start of collect with no way
//! out says nothing of them. The rules are tested as tables (`core/tests/relay_check.rs`, `collect::heard`).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;

use bigbrotr_core::url::canonical;
use bigbrotr_replay::{Config, Hostile, Rate, Refusal, Server};
use bigbrotr_store::testkit::TempDb;

use common::role::{Collect, RELAYS_AT, count, env, recent, urls, wait_until};

/// How a relay stands, from PostgreSQL: the state, since when, and whether a silence waits for a second one.
type Stands = (String, i64, bool);

async fn standings(db: &TempDb) -> BTreeMap<String, Stands> {
    let sql = "SELECT u.url, s.state, (extract(epoch FROM s.since) * 1000)::bigint, s.failing_at IS NOT NULL \
               FROM relay_standing s JOIN relay_url u ON u.id = s.relay_url_id";
    let rows = db.postgres().query(sql, &[]).await.unwrap();
    rows.iter()
        .map(|r| (r.get(0), (r.get(1), r.get(2), r.get(3))))
        .collect()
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
    let env = env(&db, &urls);
    // The relay `urls[1]` is on a machine of the user. `[resources]` is the last part of the file.
    let file = env.iter().find(|(k, _)| *k == "BIGBROTR_CONFIG").unwrap();
    let text = std::fs::read_to_string(&file.1).unwrap();
    std::fs::write(&file.1, text + "own_hosts = [\"r1.replay.test\"]\n").unwrap();
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("each relay has a row and stands", &c, || async {
        count(&db, "SELECT uniqExact(relay_url_id) FROM relay_checks").await == 6
            && standings(&db).await.len() == 6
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
