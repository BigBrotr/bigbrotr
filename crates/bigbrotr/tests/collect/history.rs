//! History of the role in a process: what a SIGKILL leaves of a NIP-77 session that waits on its bodies.

use std::collections::BTreeSet;
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_replay::fixtures::synthetic_at;
use bigbrotr_replay::{Config, Hostile, Rate, Server};
use bigbrotr_store::pg::Probe;
use bigbrotr_store::testkit::TempDb;

use super::common::role::{Collect, RELAYS_AT, count, urls, wait_until};
use super::engines_quiet;

/// collect on `urls` with `since = "3 days"`: history asks the last 3 days.
fn with_history(db: &TempDb, urls: &[String]) -> Collect {
    Collect::spawn(&history_env(db, urls), &[], Stdio::null())
}

/// The environment of `common::role::env` with `since = "3 days"` in its file.
pub(super) fn history_env(db: &TempDb, urls: &[String]) -> Vec<(&'static str, String)> {
    let mut env = super::common::role::env(db, urls);
    for (key, value) in &mut env {
        if *key == "BIGBROTR_CONFIG" {
            let file = std::fs::read_to_string(&*value).unwrap();
            let path = value.replace(".toml", "-history.toml");
            std::fs::write(
                &path,
                file.replacen("[collect]\n", "[collect]\nsince = \"3 days\"\n", 1),
            )
            .unwrap();
            *value = path;
        }
    }
    env
}

async fn wanted(db: &TempDb) -> i64 {
    db.postgres()
        .query_one("SELECT count(*) FROM wanted", &[])
        .await
        .unwrap()
        .get(0)
}

/// The NEG sessions as (status, `t_from`, `t_to`), oldest first.
async fn neg_rows(db: &TempDb) -> Vec<(String, u64, u64)> {
    db.clickhouse()
        .query("SELECT toString(status), t_from, t_to FROM sessions FINAL WHERE method = 'neg' ORDER BY id")
        .fetch_all()
        .await
        .unwrap()
}

// neg::wanted_survives_crash. Property: the announcement of a body that no relay gave yet survives a SIGKILL of the
// role, and is fetched after the restart. One NIP-77 replay relay holds 20 events of 2 days ago, none in the record;
// its class is written before the start, as a probe of now, so the first plan step starts its NEG session at once.
// The relay writes 2,000 bytes a second (`Hostile::Slow`), so the fetch of the 20 bodies is still open when the 20
// `wanted` rows are on disk: then the process gets SIGKILL. The rows stay, all 20. The second process closes the
// open rows of the first (`interrupted`), asks the window again and fetches each body: each id has its `req` sighting
// on the relay, every `wanted` row is deleted, no row stays `open`, and a `neg` row ends `ok` with its window.
// Race: the kill comes while the body request runs. Restricted: a relay slower than every wait of the role but the
// silence limit. Source of truth: the 20 ids of the corpus given to the replay relay; docs/spec/collect.md#nip77
// ("After a crash the open NEG sessions close `interrupted`; their wanted rows stay and are still fetched"); the rows
// read with SQL of this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wanted_survives_crash() {
    let db = TempDb::new().await;
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let corpus = synthetic_at(20, now_s - 2 * 86_400);
    let net = Server::spawn_with_paths_on(
        RELAYS_AT,
        Config {
            corpus: corpus.clone(),
            relays: 0,
            rate: Rate::off(),
            hostile: vec![Hostile::Slow { bytes_per_s: 2_000 }],
            classes: Vec::new(),
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap();
    let urls = urls(&net);
    let relay = db
        .store()
        .relay_id(&canonical(&urls[0]).unwrap(), "operator")
        .await
        .unwrap();
    let probe = Probe {
        class: Some(bigbrotr_core::Class::Nip77),
        probed_at: Some(SystemTime::now()),
        page: Some(500),
        auth_required: Some(false),
        broad_filters_refused: None,
    };
    db.store()
        .write_probe(relay, SystemTime::now(), &probe)
        .await
        .unwrap();

    let first = with_history(&db, &urls);
    wait_until("20 wanted rows", &first, || async {
        wanted(&db).await == 20
    })
    .await;
    first.kill();
    engines_quiet(&db).await;
    assert_eq!(wanted(&db).await, 20);
    let open: Vec<u64> = db
        .clickhouse()
        .query("SELECT id FROM sessions FINAL WHERE method = 'neg' AND status = 'open'")
        .fetch_all()
        .await
        .unwrap();

    let second = with_history(&db, &urls);
    let ids: BTreeSet<String> = corpus.iter().map(|e| hex::encode(e.id.0)).collect();
    let req_sighted = || async {
        db.clickhouse()
            .query("SELECT DISTINCT lower(hex(id)) FROM sightings WHERE method = 'req'")
            .fetch_all::<String>()
            .await
            .unwrap()
            .into_iter()
            .collect::<BTreeSet<String>>()
    };
    wait_until(
        "each body fetched, every wanted row deleted, a NEG session ok",
        &second,
        || async {
            wanted(&db).await == 0
                && req_sighted().await == ids
                && neg_rows(&db)
                    .await
                    .iter()
                    .any(|(s, f, t)| s == "ok" && f < t)
        },
    )
    .await;
    let (status, log) = second.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let rows = neg_rows(&db).await;
    assert!(!rows.iter().any(|(s, ..)| s == "open"), "{rows:?}");
    for id in open {
        let status: String = db
            .clickhouse()
            .query("SELECT toString(status) FROM sessions FINAL WHERE id = ?")
            .bind(id)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(status, "interrupted", "session {id}");
    }
    assert_eq!(
        count(
            &db,
            "SELECT uniqExact(id) FROM sightings WHERE method = 'req'"
        )
        .await,
        20
    );
}
