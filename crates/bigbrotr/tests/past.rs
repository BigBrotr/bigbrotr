//! The past of relays, from the relay to the record: what each of them has is in it, however they answer and however often
//! collect is killed, and nothing says more than that. What a reading proves is tested without a process
//! (`collect::course`, `collect::reading`, `net::reading`).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::{BTreeSet, HashMap};
use std::process::Stdio;
use std::time::Duration;

use bigbrotr_core::Event;
use bigbrotr_core::url::canonical;
use bigbrotr_replay::{Class, Config, Handle, Hostile, Nip77, Rate, Server};
use bigbrotr_store::testkit::TempDb;

use common::role::{Collect, RELAYS_AT, count, env, recent, urls, wait_until};

/// Relays with the events `corpus`, one of each way to answer: with lists; by pages; by pages that it cuts at 60 events;
/// with lists, and a socket that it closes after 700 bodies; with lists, and no answer to a question by id.
async fn relays(corpus: &[Event]) -> Handle {
    let lists = Class::Nip77(Nip77::default());
    let config = Config {
        corpus: corpus.to_vec(),
        relays: 2,
        rate: Rate::off(),
        hostile: vec![
            Hostile::PageCap { events: 60 },
            Hostile::CloseAfter { bodies: 700 },
            Hostile::AuthIds { hide: false },
        ],
        classes: vec![lists, Class::Paged, Class::Paged, lists, lists],
        served_log: None,
    };
    let net = Server::spawn_with_paths_on(RELAYS_AT, config, Vec::new());
    net.await.unwrap()
}

/// Each (event, relay) that `net` holds: all of `corpus` on each relay, by its number in the registry.
async fn held(db: &TempDb, net: &Handle, corpus: &[Event]) -> BTreeSet<(String, u32)> {
    let rows = db.postgres().query("SELECT url, id FROM relay", &[]);
    let rows = rows.await.unwrap();
    let ids: HashMap<String, i32> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    let id = |url: &String| u32::try_from(ids[canonical(url).unwrap().as_str()]).unwrap();
    let relays: Vec<u32> = urls(net).iter().map(id).collect();
    let at = |r: &u32| {
        corpus
            .iter()
            .map(|e| (hex::encode(e.id.0), *r))
            .collect::<Vec<_>>()
    };
    relays.iter().flat_map(at).collect()
}

/// The relays with a reading that got down to the first second.
const DONE: &str = "SELECT uniqExact(relay) FROM readings FINAL \
     WHERE method != 'live' AND outcome = 'complete' AND t_from = 0";

/// Each (event, relay) of the record that is there now, the id in hex.
async fn there(db: &TempDb) -> BTreeSet<(String, u32)> {
    let sql = "SELECT lower(hex(id)), relay FROM presence_changes GROUP BY id, relay HAVING max(seq) % 2 = 0";
    let rows = db.clickhouse().query(sql).fetch_all::<(String, u32)>();
    rows.await.unwrap().into_iter().collect()
}

// Property: once each relay was read to its first second, the record has all that each of them holds, each event once, and
// says of nothing that it went; so it is after three kills in the middle of it. Source of truth: the corpus
// of the relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_that_a_relay_has_is_in_the_record() {
    let db = TempDb::new().await;
    let corpus = recent(3_000);
    let net = relays(&corpus).await;
    let env = env(&db, &urls(&net));
    let run = || Collect::spawn(&env, &[], Stdio::null());
    let done = async || count(&db, DONE).await;
    for ms in [0, 100, 400] {
        let c = run();
        let stored = async || count(&db, "SELECT count() FROM presence_changes").await;
        let before = stored().await;
        wait_until("history gives copies", &c, || async {
            stored().await > before || done().await == 5
        })
        .await;
        tokio::time::sleep(Duration::from_millis(ms)).await;
        c.kill();
        let done = done().await;
        assert!(done < 5, "the kill after {ms} ms came when all was read");
    }
    let c = run();
    wait_until("each relay is read", &c, || async { done().await == 5 }).await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");

    assert_eq!(there(&db).await, held(&db, &net, &corpus).await);
    for (what, sql) in [
        ("went", "SELECT count() FROM presence_changes WHERE seq > 0"),
        (
            "no event",
            "SELECT count() FROM presence_changes WHERE id NOT IN (SELECT id FROM events)",
        ),
        (
            "not read",
            "SELECT count() FROM readings FINAL WHERE notEmpty(unread)",
        ),
    ] {
        assert_eq!(count(&db, sql).await, 0, "{what}; log:\n{log}");
    }
    let events = count(&db, "SELECT count() FROM events FINAL").await;
    assert_eq!(events, u64::try_from(corpus.len()).unwrap());
}
