//! The past of relays, from the relay to the record: what each of them has is in it, however they answer and however often
//! collect is killed, and nothing says more than that. What a reading proves is tested without a process
//! (`collect::plan`, `collect::reading`, `net::reading`).

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::collections::{BTreeSet, HashMap};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use bigbrotr_core::keep::{Events, Keep, Since};
use bigbrotr_core::time::{Date, Partition};
use bigbrotr_core::url::canonical;
use bigbrotr_core::{Event, Kind};
use bigbrotr_replay::fixtures::{keys, signed};
use bigbrotr_replay::{Class, Config, Handle, Hostile, Nip77, Rate, Server};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::door;
use bigbrotr_store::save::{self, Mended, Month};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::upkeep::keep::{self, Taken};
use bigbrotr_store::upkeep::{Turn, Waits, fit};

use common::role::{Collect, RELAYS_AT, count, env, recent, urls, wait_until};
use common::strfry::Strfry;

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

const DAY: u64 = 86_400;

fn note(at: u64, text: &str) -> Event {
    signed(&keys()[0], at, Kind(1), Vec::new(), text.to_owned())
}

/// The number of each of `urls` in the registry, in their order.
async fn numbers(db: &TempDb, urls: &[String]) -> Vec<u32> {
    let rows = db.postgres().query("SELECT url, id FROM relay_url", &[]);
    let rows = rows.await.unwrap();
    let ids: HashMap<String, i32> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    let id = |url: &String| u32::try_from(ids[canonical(url).unwrap().as_str()]).unwrap();
    urls.iter().map(id).collect()
}

/// The relays with a reading that got down to the first second.
const DONE: &str = "SELECT uniqExact(relay_url_id) FROM readings FINAL \
     WHERE looks_at = 'past' AND outcome = 'complete' AND created_from = 0";

/// Each (event, relay) of the record that is there now, the id in hex.
async fn there(db: &TempDb) -> BTreeSet<(String, u32)> {
    let sql = "SELECT lower(hex(id)), relay_url_id FROM copy_changes GROUP BY id, relay_url_id \
               HAVING max(change_number) % 2 = 0";
    let rows = db.clickhouse().query(sql).fetch_all::<(String, u32)>();
    rows.await.unwrap().into_iter().collect()
}

// Property: once each relay was read to its first second, the record has all that each of them holds, each event once, and
// says of nothing that it went; so it is after three kills in the middle of it. Source of truth: the corpus
// of the relays. Of 16 old months each epoch writes four, so a start that is killed at its first epoch has rows left that
// it never wrote, on any machine.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_that_a_relay_has_is_in_the_record() {
    let db = TempDb::new().await;
    let new = recent(3_000);
    let old = |n: u64| {
        note(
            new[0].created_at - (n / 3 + 1) * 31 * DAY - n,
            &n.to_string(),
        )
    };
    let corpus = [(0..48).rev().map(old).collect(), new.clone()].concat();
    let net = relays(&corpus).await;
    let env = env(&db, &urls(&net));
    let run = || Collect::spawn(&env, &[], Stdio::null());
    let done = async || count(&db, DONE).await;
    for ms in [0, 100, 400] {
        let c = run();
        let stored = async || count(&db, "SELECT count() FROM copy_changes").await;
        let before = stored().await;
        wait_until("history gives copies", &c, || async {
            stored().await > before || done().await == 5
        })
        .await;
        tokio::time::sleep(Duration::from_millis(ms)).await;
        c.kill();
        let done = done().await;
        assert!(done < 5, "the kill after {ms} ms came when all was read");
        // It starts again an hour later: the relays have their budget of new connections back.
        let rested = "UPDATE relay_status SET conns_full = NULL; UPDATE host SET conns_full = NULL";
        db.postgres().batch_execute(rested).await.unwrap();
    }
    let c = run();
    wait_until("each relay is read", &c, || async { done().await == 5 }).await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");

    let relays = numbers(&db, &urls(&net)).await;
    let at = |r: &u32| {
        corpus
            .iter()
            .map(|e| (hex::encode(e.id.0), *r))
            .collect::<Vec<_>>()
    };
    assert_eq!(there(&db).await, relays.iter().flat_map(at).collect());
    for (what, sql) in [
        (
            "went",
            "SELECT count() FROM copy_changes WHERE change_number > 0",
        ),
        (
            "no event",
            "SELECT count() FROM copy_changes WHERE id NOT IN (SELECT id FROM events)",
        ),
        (
            "not read",
            "SELECT count() FROM readings FINAL WHERE notEmpty(incomplete_created_at)",
        ),
    ] {
        assert_eq!(count(&db, sql).await, 0, "{what}; log:\n{log}");
    }
    let events = count(&db, "SELECT count() FROM events FINAL").await;
    assert_eq!(events, u64::try_from(corpus.len()).unwrap());
}

// Property: what a narrower rule took is asked again at the next start of collect under a wider one, and is in the record as it
// was, the events with their copies. Source of truth: the corpus of the relays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_rule_took_comes_back_with_a_wider_one() {
    let db = TempDb::new().await;
    let new = recent(100);
    let old = |n: u64| note(new[0].created_at - 200 * DAY - n, &n.to_string());
    let corpus = [(0..20).rev().map(old).collect(), new.clone()].concat();
    let net = relays(&corpus).await;
    let env = env(&db, &urls(&net));
    let of = async |sql: &str| (count(&db, sql).await, there(&db).await.len());
    let events = "SELECT uniqExact(id) FROM events";

    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("each relay is read", &c, || async {
        count(&db, DONE).await == 5
    })
    .await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");
    assert_eq!(of(events).await, (120, 600));

    let (store, now) = (db.store(), SystemTime::now());
    let narrow = Keep {
        events: Events::Since(Since::Months(3)),
        ..keep::read(store).await.unwrap().unwrap().keep
    };
    let Taken::Waits(wish, ..) = keep::take(store, &narrow, now).await.unwrap() else {
        panic!("a rule that takes events waits for the yes");
    };
    assert!(keep::yes(store, &wish.code, now).await.unwrap());
    let (rule, version) = door::rule(store).await.unwrap();
    let min = DiskFreeMin::Bytes(1);
    while fit::step(store, (&rule, version), u16::MAX, min, now)
        .await
        .unwrap()
        == Turn::More
    {}
    assert_eq!(of(events).await, (100, 500));

    // The file still asks for all, and the relays have their budget of new connections back.
    let rested = "UPDATE relay_status SET conns_full = NULL; UPDATE host SET conns_full = NULL";
    db.postgres().batch_execute(rested).await.unwrap();
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("the old events are back", &c, || async {
        of(events).await == (120, 600)
    })
    .await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");
}

// Property: an event that the engine lost, and that no copy of ours has, is in the record again once collect has begun anew and a
// relay still gives it, each relay that has it beside it: also when the collect that ran at the loss knew it still, and read a
// relay that gave it in between. Source of truth: the corpus of the relays. Two starts of collect, and a relay that it still
// reads when the loss comes: some 40 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_engine_lost_comes_back_from_the_relays() {
    let db = TempDb::new().await;
    let new = recent(100);
    let old = (new[0].created_at / DAY - 200) * DAY + DAY / 2;
    let lost: Vec<Event> = (0..20).map(|n| note(old + n, &n.to_string())).collect();
    let config = Config {
        corpus: [lost, new].concat(),
        relays: 1,
        rate: Rate::off(),
        // Some seconds for all that it has, the old ones last.
        hostile: vec![Hostile::Slow {
            bytes_per_s: 60_000,
        }],
        classes: vec![Class::Nip77(Nip77::default()), Class::Paged],
        served_log: None,
    };
    let net = Server::spawn_with_paths_on(RELAYS_AT, config, Vec::new());
    let net = net.await.unwrap();
    let env = env(&db, &urls(&net));
    let of = async |sql: &str| (count(&db, sql).await, there(&db).await.len());
    let events = "SELECT uniqExact(id) FROM events";

    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("one relay is read", &c, || async {
        count(&db, DONE).await == 1
    })
    .await;
    // A part of the month is gone, of the events and then of the copies, and nothing else has its events: they came on a day
    // that left the tray, with no backup.
    let earlier = "UPDATE batch SET insert_day = insert_day - 9";
    db.postgres().batch_execute(earlier).await.unwrap();
    let partition = Partition::of(old).value();
    let tray = "TRUNCATE TABLE tray_events";
    db.clickhouse().query(tray).execute().await.unwrap();
    for table in ["events", "copy_changes"] {
        let gone = format!("ALTER TABLE {table} DROP PARTITION ID '{partition}'");
        db.clickhouse().query(&gone).execute().await.unwrap();
    }
    for table in ["events", "copy_changes"] {
        let mended = save::mend(db.store(), None, Month { table, partition });
        assert_eq!(mended.await.unwrap(), Mended::InPart, "{table}");
    }
    let waits = Turn::Waits(Waits::CollectStart);
    assert_eq!(door::go_on(db.store()).await.unwrap(), waits);
    wait_until("the slow relay is read", &c, || async {
        count(&db, DONE).await == 2
    })
    .await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");
    assert_eq!(of(events).await, (100, 240), "it knew the lost events");
    net.set_hostile(1, None).unwrap();

    let rested = "UPDATE relay_status SET conns_full = NULL; UPDATE host SET conns_full = NULL";
    db.postgres().batch_execute(rested).await.unwrap();
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("the copies of the lost events are out", &c, || async {
        door::go_on(db.store()).await.unwrap() == Turn::Done
    })
    .await;
    wait_until("the lost events are back", &c, || async {
        of(events).await == (120, 240)
    })
    .await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");
}

// Property: of a relay that we did not write the record says what the relay itself says that it keeps: what it had before we
// came, by lists and by pages, what it gets while we listen, and what an author deleted there, which is found no more once we
// ask that day again. Source of truth: `strfry scan`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_real_relay_is_in_the_record_as_it_is() {
    let db = TempDb::new().await;
    // An answer of strfry has 500 events at most.
    let corpus = recent(800);
    let day = (corpus[0].created_at / DAY - 3) * DAY;
    let old: Vec<Event> = (0..20)
        .map(|n| note(day + n * 60, &n.to_string()))
        .collect();
    let (lists, pages) = tokio::join!(
        Strfry::start(&[]),
        Strfry::start(&[("STRFRY_NEGENTROPY", "false")])
    );
    let both = [&lists, &pages];
    both.iter()
        .for_each(|relay| relay.publish(&[&old[..], &corpus].concat()));
    let urls = [lists.url("lists"), pages.url("pages")];
    let env = env(&db, &urls);
    let c = Collect::spawn(&env, &[], Stdio::null());
    wait_until("both are read", &c, || async {
        count(&db, DONE).await == 2
    })
    .await;
    let relays = numbers(&db, &urls).await;
    let listed = "SELECT relay_url_id, max(listed) FROM readings FINAL WHERE looks_at = 'past' GROUP BY relay_url_id";
    let listed: Vec<(u32, Option<u32>)> = db.clickhouse().query(listed).fetch_all().await.unwrap();
    let listed: HashMap<u32, Option<u32>> = listed.into_iter().collect();
    assert!(listed[&relays[0]].is_some(), "{listed:?}");
    assert_eq!(listed[&relays[1]], None);

    // Both hear it as it comes: the author takes one of the old notes back.
    let gone = hex::encode(old[7].id.0);
    let tags = vec![vec!["e".to_owned(), gone.clone()]];
    let deletion = signed(
        &keys()[0],
        corpus[799].created_at + 1,
        Kind(5),
        tags,
        String::new(),
    );
    wait_until("both are heard", &c, || async {
        let sql = "SELECT count(*) FROM relay_status WHERE socket = 'connected'";
        db.postgres()
            .query_one(sql, &[])
            .await
            .unwrap()
            .get::<_, i64>(0)
            == 2
    })
    .await;
    both.iter()
        .for_each(|relay| relay.publish(std::slice::from_ref(&deletion)));
    let heard = "SELECT count() FROM copy_changes WHERE kind = 5 AND method = 'live'";
    wait_until("the deletion came", &c, || async {
        count(&db, heard).await == 2
    })
    .await;

    let day = Date::from_days(i64::try_from(day / DAY).unwrap()).to_string();
    for url in &urls {
        let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
            .args(["relay", "sync", url, "--since", &day, "--until", &day])
            .envs(env.iter().map(|(k, v)| (*k, v)))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let went = "SELECT count() FROM copy_changes WHERE change_number = 1";
    wait_until("the day was asked again", &c, || async {
        count(&db, went).await == 2
    })
    .await;
    let (status, log) = c.term().await;
    assert!(status.success(), "{status}; log:\n{log}");

    let kept = |(relay, number): (&Strfry, u32)| {
        let ids = relay.keeps("{}").into_iter();
        ids.map(move |id| (id, number)).collect::<Vec<_>>()
    };
    let kept: BTreeSet<(String, u32)> = both.into_iter().zip(relays).flat_map(kept).collect();
    assert!(!kept.iter().any(|(id, _)| *id == gone));
    assert_eq!(there(&db).await, kept);
}
