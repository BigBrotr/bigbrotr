//! The pause of `bigbrotr collect` for a prune that removes bodies (docs/spec/collect.md#prune-pause,
//! #collect-fence): at the governor tick that reads `prune_pause` held, collect writes every cold row and its last
//! epoch and closes its writer, which frees the collect lock; a start waits while the lock is held; the resume loads a
//! new dedupe map. So a copy of a removed event that comes after the prune brings its body. The prune is the store's
//! `prune --before`, confirmed, on an admin store of its own, with `since = "none"`. The state before a start is
//! written and the record is read with the SQL of this file, from the DDL of docs/spec/data.md.

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_core::{Class, Event, EventId, Kind, RelayId, Window};
use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, keys, signed};
use bigbrotr_replay::{Config, Hostile, Nip77, Rate};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::prune::{self, History, Month, PruneDoc};
use bigbrotr_store::pg::Probe;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State};
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error, Store};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::common::role::{
    Collect, DEADLINE, RELAYS_AT, clickhouse_admin_url, count, epochs, live_open, postgres_url,
    replay, urls, wait_until,
};
use super::start::ago;
use super::{
    COLLECT, LANES, assert_doctor_zero, assert_invariants_zero, end_sessions, env, holders,
    invariants, live_only, live_only_ticking, lock_free, lock_sessions,
};

/// The first second of 2024-11 and of 2025-01, UTC.
const NOV_2024: u64 = 1_730_419_200;
const JAN_2025: u64 = 1_735_689_600;
/// The first second of 2023-12, UTC: the month after `SYNTHETIC_BASE`.
const DEC_2023: u64 = 1_701_388_800;
/// The condition that a session of this database holds `prune_pause`: `pg_advisory_lock(hashtext('prune_pause'))`
/// (docs/spec/data.md#postgresql, "Prune pause"), whose bigint `pg_locks` shows as two halves (the PostgreSQL manual,
/// "Advisory locks").
const PAUSE_HELD: &str = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND granted \
     AND objsubid = 1 AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
     AND ((classid::bigint << 32) | objid::bigint) = hashtext('prune_pause')::bigint)";

/// A kind 1 event of the first test key at `created_at`, its content `content`.
fn event_at(created_at: u64, content: &str) -> Event {
    signed(
        &keys()[0],
        created_at,
        Kind(1),
        Vec::new(),
        content.to_owned(),
    )
}

/// The registry id of the relay of `url`, which the test writes before the start as collect would.
async fn relay_of(db: &TempDb, url: &str) -> u32 {
    db.store()
        .relay_id(&canonical(url).unwrap(), "operator")
        .await
        .unwrap()
        .0
}

/// The body of `e` and its `req` sighting from `relay`, as an earlier run left them: level `full`, the insert day of
/// now, `src` 0.
async fn plant(db: &TempDb, e: &Event, relay: u32) {
    let ins = u16::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            / 86_400,
    )
    .unwrap();
    db.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             VALUES (?, unhex(?), ?, unhex(?), unhex(?), [], ?, ?, 'full', ?)",
        )
        .bind(e.kind.0)
        .bind(hex::encode(e.pubkey.0))
        .bind(e.created_at)
        .bind(hex::encode(e.id.0))
        .bind(hex::encode(e.sig))
        .bind(&e.content)
        .bind(u32::try_from(e.content.len()).unwrap())
        .bind(ins)
        .execute()
        .await
        .unwrap();
    db.clickhouse()
        .query(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             VALUES (?, unhex(?), ?, 'req', 0, now64(3), ?, ?)",
        )
        .bind(e.created_at)
        .bind(hex::encode(e.id.0))
        .bind(relay)
        .bind(ins)
        .bind(e.kind.0)
        .execute()
        .await
        .unwrap();
}

/// The body rows of `e` after the merge.
async fn bodies(db: &TempDb, e: &Event) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM events FINAL WHERE id = unhex(?)")
        .bind(hex::encode(e.id.0))
        .fetch_one()
        .await
        .unwrap()
}

/// The sighting rows of `e` from `relay` by `method`, after the merge.
async fn sightings(db: &TempDb, e: &Event, relay: u32, method: &str) -> u64 {
    db.clickhouse()
        .query(
            "SELECT count() FROM sightings FINAL WHERE id = unhex(?) AND relay = ? AND method = ?",
        )
        .bind(hex::encode(e.id.0))
        .bind(relay)
        .bind(method)
        .fetch_one()
        .await
        .unwrap()
}

/// The rows of `events` and `sightings` with a `created_at` before `before`, before any merge: what a drop of those
/// months removes.
async fn rows_before(db: &TempDb, before: u64) -> u64 {
    db.clickhouse()
        .query(
            "SELECT assumeNotNull((SELECT count() FROM events WHERE created_at < ?) \
             + (SELECT count() FROM sightings WHERE created_at < ?))",
        )
        .bind(before)
        .bind(before)
        .fetch_one()
        .await
        .unwrap()
}

/// The `pinned` of `relay`: set while it has cold rows that no epoch acknowledged
/// (docs/spec/flow.md#cold-wait).
async fn pinned(db: &TempDb, relay: u32) -> Option<i64> {
    db.postgres()
        .query_opt(
            "SELECT pinned FROM cursor WHERE relay = $1",
            &[&i32::try_from(relay).unwrap()],
        )
        .await
        .unwrap()
        .and_then(|r| r.get(0))
}

async fn pause_held(db: &TempDb) -> bool {
    db.postgres()
        .query_one(PAUSE_HELD, &[])
        .await
        .unwrap()
        .get(0)
}

/// `prune --before before` (`YYYY-MM`), confirmed, with `since = "none"`, as a task on an admin store of its own. It
/// takes `prune_pause`, writes a new token of the collect fence and waits until the writer of collect has stopped.
fn prune_before(db: &TempDb, before: &str) -> JoinHandle<Result<PruneDoc, Error>> {
    let (ch, pg, before) = (
        clickhouse_admin_url(db),
        postgres_url(db),
        before.to_owned(),
    );
    tokio::spawn(async move {
        let store = Store::connect(&ch, &pg).await?;
        let month = Month::parse(&before).unwrap();
        prune::before(&store, month, History::LiveOnly, Some(&before), false).await
    })
}

/// The document of the prune of `run`, which ends `done`: it has its `prune_log` id, and `prune_pause` is free.
async fn done(db: &TempDb, run: JoinHandle<Result<PruneDoc, Error>>) -> PruneDoc {
    let doc = tokio::time::timeout(DEADLINE, run)
        .await
        .expect("the prune did not end: the writer of collect did not stop")
        .unwrap()
        .unwrap();
    assert!(doc.id.is_some(), "{doc:?}");
    assert!(!pause_held(db).await);
    doc
}

/// Waits until the log of `c` holds `text` `n` times.
async fn logged(c: &Collect, text: &str, n: usize) {
    wait_until(&format!("{n} lines with {text:?}"), c, || async {
        c.count(text) >= n
    })
    .await;
}

/// SIGTERM, then the record holds no sighting without its body and `doctor` exits 0 with every invariant 0. The whole
/// log of the process.
async fn stop_clean(db: &TempDb, c: Collect) -> String {
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_invariants_zero(&invariants(db).await, &log);
    assert_doctor_zero(db);
    log
}

// collect::copy_after_prune_stores_its_body. Property: after `prune --before 2025-01` ends `done` beside a running
// collect, a copy of a removed event brings its body. Relay A sends E of 2024-11, whose body and live sighting are
// acknowledged; the prune pauses collect at a governor tick and drops 2024-11; collect resumes with a new dedupe map,
// and relay B sends E. 2024-11 is a cold month, whose buffer goes out at 8,192 rows or after 300 s
// (docs/spec/flow.md#epoch, "Hot and cold months"): A sends 8,191 other events of that month before E, so E is
// acknowledged before the prune asks. Hostile: A sends E every 100 ms across the whole pause, so copies of E reach
// collect before the pause, while it stops and after the resume: no row of 2024-11 is in the record at `done`, and one
// body row of E after the stop. Restricted: collect writes as the ClickHouse user `collect`, with no grant beyond its
// own: the pause and the resume need none. Without the pause the prune waits for the writer that holds its lock until
// the deadline; with the map kept across it, each copy of E after `done` is `Known` and no body is written. Sources of
// truth: docs/spec/collect.md#prune-pause (steps 2 and 4), docs/spec/data.md#prune ("Re-added rows of a removed
// month"); `events` and `sightings` by SQL; `pg_locks`; `doctor --json`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn copy_after_prune_stores_its_body() {
    let db = TempDb::new().await;
    let e = event_at(NOV_2024 + 10 * 86_400, "removed, then copied again");
    let fill: Vec<Event> = (0..8_191)
        .map(|i| event_at(NOV_2024 + 86_400 + i, &format!("fill {i}")))
        .collect();
    let net = Arc::new(replay(2, Vec::new(), Rate::off()).await);
    let c = live_only_ticking(&db, &urls(&net));
    live_open(&db, &c, 2).await;
    let ids = super::relay_ids(&db, &net).await;
    let (a, b) = (ids[0], ids[1]);
    for f in fill {
        net.publish(0, f);
    }
    net.publish(0, e.clone());
    wait_until(
        "E and its live sighting from A acknowledged",
        &c,
        || async { bodies(&db, &e).await == 1 && sightings(&db, &e, a, "live").await == 1 },
    )
    .await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let resend = {
        let (net, e) = (Arc::clone(&net), e.clone());
        tokio::spawn(async move {
            let mut stop = stopped;
            loop {
                net.publish(0, e.clone());
                tokio::select! {
                    _ = &mut stop => return,
                    () = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
        })
    };

    let doc = done(&db, prune_before(&db, "2025-01")).await;
    assert!(
        doc.months.contains(&202_411) && doc.rows >= 2 * 8_192,
        "{doc:?}"
    );
    // collect writes the line after the relay status rows and the release of the schema lock, which can come after
    // `done`: the prune goes on once the writer has closed.
    logged(&c, "collect paused for a prune", 1).await;
    // The copies that came while collect stopped went with the month; those after the resume wait in a cold buffer.
    assert_eq!(rows_before(&db, JAN_2025).await, 0);
    // The resume is a start: its writer takes the lock again, and it loads its map after the prune.
    logged(&c, "collect starts", 2).await;
    live_open(&db, &c, 2).await;
    assert!(!holders(&db, COLLECT).await.is_empty());
    net.publish(1, e.clone());
    // E's month is cold: B's copy waits in its buffer, which the clean stop writes.
    wait_until("B's copy of E waits as a cold row", &c, || async {
        pinned(&db, b).await.is_some()
    })
    .await;
    let _ = stop.send(());
    resend.await.unwrap();
    let log = stop_clean(&db, c).await;
    assert_eq!(
        log.lines()
            .filter(|l| l.contains("collect paused for a prune"))
            .count(),
        1,
        "one prune, one pause; log:\n{log}"
    );
    assert_eq!(bodies(&db, &e).await, 1);
    assert_eq!(sightings(&db, &e, b, "live").await, 1);
}

// collect::a_removed_author_stays_away. Property: what `prune --author` removed beside a running collect does not come back
// by a copy of a relay, whoever sends it and when: before the pause, while collect stops, and after the resume from
// another relay. Nor does the event of an author who had none stored at the removal come in, nor one that the author
// dated between two removals and that no relay had sent before the second. What the author dates after the last removal
// is stored as before, and so is the event of another author. Relay A sends E and F every 100 ms from before the prune to
// the end. B's copy of each removed event comes on the same socket before G, so when G is in the record the copy was
// judged. Sources of truth: docs/spec/data.md#stays-removed; `events` and `sightings` by
// SQL; `doctor --json`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_removed_author_stays_away() {
    let db = TempDb::new().await;
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    };
    let of = |author: usize, created_at: u64, content: &str| {
        let text = content.to_owned();
        signed(&keys()[author], created_at, Kind(1), Vec::new(), text)
    };
    let e = of(0, now() - 60, "of the removed author");
    let f = of(1, now() - 60, "of another author");
    let net = Arc::new(replay(2, Vec::new(), Rate::off()).await);
    let c = live_only_ticking(&db, &urls(&net));
    live_open(&db, &c, 2).await;
    let ids = super::relay_ids(&db, &net).await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let resend = {
        let (net, both) = (Arc::clone(&net), [e.clone(), f.clone()]);
        tokio::spawn(async move {
            let mut stop = stopped;
            loop {
                both.iter().for_each(|e| {
                    net.publish(0, e.clone());
                });
                tokio::select! {
                    _ = &mut stop => return,
                    () = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
        })
    };
    wait_until("E and F acknowledged", &c, || async {
        bodies(&db, &e).await == 1 && bodies(&db, &f).await == 1
    })
    .await;

    let never_seen = of(2, now() - 60, "of an author with no stored event");
    let mut between = None;
    for (at, (author, stored)) in [(e.pubkey, 1), (never_seen.pubkey, 0), (e.pubkey, 0)]
        .into_iter()
        .enumerate()
    {
        wait_until("a clock past the event between", &c, || async {
            between
                .as_ref()
                .is_none_or(|b: &Event| b.created_at < now())
        })
        .await;
        let action = prune::Action::Author(author);
        let (ch, pg) = (clickhouse_admin_url(&db), postgres_url(&db));
        let run = tokio::spawn(async move {
            let store = Store::connect(&ch, &pg).await?;
            let name = action.name();
            prune::apply(&store, action, Some(&name), false).await
        });
        assert_eq!(done(&db, run).await.events, Some(stored));
        logged(&c, "collect starts", at + 2).await;
        live_open(&db, &c, 2).await;
        between.get_or_insert_with(|| of(0, now() + 1, "of the author, between the removals"));
    }
    let between = between.unwrap();
    let g = of(0, now() + 1, "of the author, after the last removal");
    for gone in [&never_seen, &e, &between] {
        net.publish(1, gone.clone());
    }
    net.publish(1, g.clone());
    wait_until("G acknowledged", &c, || async {
        sightings(&db, &g, ids[1], "live").await == 1
    })
    .await;
    let _ = stop.send(());
    resend.await.unwrap();
    stop_clean(&db, c).await;
    for gone in [&e, &never_seen, &between] {
        assert_eq!(bodies(&db, gone).await, 0);
        for &relay in &ids {
            assert_eq!(sightings(&db, gone, relay, "live").await, 0);
        }
    }
    assert_eq!((bodies(&db, &f).await, bodies(&db, &g).await), (1, 1));
}

// collect::cold_rows_go_before_the_drop. Property: a `Known` copy of E that waits in the cold buffer of 2024-11 when the
// prune asks is written before the drop, so the drop removes it with its month and no sighting without its body is
// left. E's body and a `req` sighting are in the record before the start; relay A's live copy of E is known by the
// chain's read and waits as a cold row (A's cursor holds `pinned`). The rows that the drop removed are the rows
// counted before the prune plus that one row, and `pinned` is cleared: the pause acknowledged it. Without the pause
// the cold row waits up to 300 s and lands after the drop. Sources of truth: docs/spec/collect.md#prune-pause (step 2:
// "writes every cold row"), docs/spec/flow.md#epoch ("Hot and cold months") and #cold-wait; the rows by SQL before
// the prune; `prune_log` through the document of the prune; the `cursor` row by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cold_rows_go_before_the_drop() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let list = urls(&net);
    let a = relay_of(&db, &list[0]).await;
    let e = event_at(NOV_2024 + 10 * 86_400, "a known copy in a cold buffer");
    plant(&db, &e, a).await;
    let c = live_only_ticking(&db, &list);
    live_open(&db, &c, 1).await;
    net.publish(0, e.clone());
    wait_until("A's copy of E waits as a cold row", &c, || async {
        pinned(&db, a).await.is_some()
    })
    .await;
    assert_eq!(sightings(&db, &e, a, "live").await, 0);
    let before = rows_before(&db, JAN_2025).await;
    assert_eq!(before, 2);

    let doc = done(&db, prune_before(&db, "2025-01")).await;
    assert_eq!(
        doc.rows,
        before + 1,
        "the cold row was not written before the drop: {doc:?}"
    );
    assert_eq!(pinned(&db, a).await, None);
    assert_eq!(rows_before(&db, JAN_2025).await, 0);
    logged(&c, "collect starts", 2).await;
    live_open(&db, &c, 1).await;
    stop_clean(&db, c).await;
    assert_eq!(rows_before(&db, JAN_2025).await, 0);
}

// collect::neg_session_open_across_the_pause (race). Property: a NIP-77 session that announced E and is open when the
// prune asks ends `interrupted` and covers nothing, no `neg` sighting of E by its relay is left by the drop or lands
// after it, and after the resume E is fetched as new. Relay B (NIP-77, no `COUNT`, so that its month is one piece)
// announces E and 7,500 ids that it never serves (`Hostile::Advertise`): 45 requests, minutes at the pace of a host.
// Its window of 2023-11 is the first that history asks, as a `neg` row of the test covers B from 2023-12 on. E's body
// and a sighting from another relay are in the record, so the read of its need list finds E known: the session holds it
// as a `neg` sighting of B until its samples pass, which it asks after its bodies (docs/spec/collect.md#spot-checks).
// The session asks the bodies of the others when the prune asks: a body request with another id than E went out, and
// none with E. After the resume the window is asked again, E's body is gone, and the first body request asks it, as E
// is newer than the others. collect asks history with `since = "all"`; the prune reads `since = "none"`, its own file,
// as a prune of v0.4 that removes ids beside such a history does (its refusal of a `since` before the month is not
// under test here). Sources of truth: docs/spec/collect.md#prune-pause (step 2: "A NIP-77 session ends `interrupted`,
// so its held `neg` sightings are never written and its window is asked again"), #nip77 ("When a body arrives: the
// relay that served it gets a `req` sighting"); the request log of B; `sessions FINAL` and `sightings` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn neg_session_open_across_the_pause() {
    let db = TempDb::new().await;
    let e = event_at(SYNTHETIC_BASE + 100, "announced");
    let b = bigbrotr_replay::Server::spawn_with_paths_on(
        RELAYS_AT,
        Config {
            corpus: vec![e.clone()],
            relays: 0,
            rate: Rate::off(),
            hostile: vec![Hostile::Advertise {
                ids: 7_500,
                serve: false,
            }],
            classes: vec![bigbrotr_replay::Class::Nip77(Nip77 {
                count: false,
                ..Nip77::default()
            })],
            served_log: None,
        },
        Vec::new(),
    )
    .await
    .unwrap();
    let list = [format!("ws://r0.replay.test:{}", b.addr(0).port())];
    let relay = relay_of(&db, &list[0]).await;
    let probe = Probe {
        history_filter: None,
        class: Some(Class::Nip77),
        probed_at: Some(SystemTime::now()),
        auth_required: Some(false),
        broad_filters_refused: Some(false),
    };
    db.store()
        .write_probe(RelayId(relay), SystemTime::now(), &probe)
        .await
        .unwrap();
    // B is covered from 2023-12 to an hour ago: a history row ends at or before its `started` (docs/spec/data.md,
    // `sessions`). History asks the hour above it first, then 2023-11.
    let top = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 3_600;
    db.clickhouse()
        .query(
            "INSERT INTO sessions (id, relay, method, t_from, t_to, started, ended, status) \
             VALUES (900001, ?, 'neg', ?, ?, fromUnixTimestamp64Milli(?), fromUnixTimestamp64Milli(?), 'ok')",
        )
        .bind(relay)
        .bind(DEC_2023)
        .bind(top)
        .bind(top * 1000)
        .bind(top * 1000 + 60_000)
        .execute()
        .await
        .unwrap();
    let other = relay_of(&db, "wss://other.seed.test").await;
    plant(&db, &e, other).await;
    // The known read of a need list starts from the locator.
    db.clickhouse()
        .query("INSERT INTO id_index SELECT substring(id, 1, 8), created_at, kind, substring(pubkey, 1, 4) FROM events")
        .execute()
        .await
        .unwrap();
    let c = Collect::spawn(&super::common::role::env(&db, &list), &[], Stdio::null());
    // The requests of B that ask an id for which `which` holds, each filter counted.
    let asked = |which: &dyn Fn(&EventId) -> bool| {
        let reqs = b.counters(0).reqs;
        let ids = reqs
            .iter()
            .flat_map(|q| &q.filters)
            .filter_map(|f| f.ids.as_ref());
        ids.filter(|ids| ids.iter().any(which)).count()
    };
    wait_until("B's session asks bodies", &c, || async {
        asked(&|id| *id != e.id) > 0
    })
    .await;
    assert_eq!(asked(&|id| *id == e.id), 0, "E is here");
    assert_eq!(
        neg_sessions(&db, relay).await,
        Vec::new(),
        "a session of 2023-11 ended before the prune"
    );

    let doc = done(&db, prune_before(&db, "2025-01")).await;
    assert!(doc.rows >= 2, "{doc:?}");
    // The session that held E ended `interrupted` at the pause and covers nothing.
    let ended = neg_sessions(&db, relay).await;
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0].0, "interrupted", "{ended:?}");
    assert_eq!(ended[0].1, ended[0].2, "{ended:?}");
    assert_eq!(sightings(&db, &e, relay, "neg").await, 0);
    logged(&c, "collect starts", 2).await;
    wait_until("E fetched from B after the resume", &c, || async {
        bodies(&db, &e).await == 1 && sightings(&db, &e, relay, "req").await == 1
    })
    .await;
    assert_eq!(asked(&|id| *id == e.id), 1, "asked after the resume");
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    assert_eq!(sightings(&db, &e, relay, "neg").await, 0);
    assert_eq!(sightings(&db, &e, other, "req").await, 0);
}

// relay_sync::stop_runs_again, the pause. Property: the session of a window that `relay sync` queued is open when a prune
// asks for its pause: it ends `interrupted`, and after the resume, with no restart of collect, the window is asked again
// and its row ends `done`, though `since = "none"`. The relay has E and 7,500 events more, in one piece with no `COUNT`:
// at least 15 requests of bodies, more than half a minute at the pace of a host, where the pause comes in 10 s. They share
// 8 seconds; the oldest event has one of its own, so the answer that shows the set whole is short. Source of truth:
// docs/spec/collect.md#relay-sync, #set-proof; the rows of `job` and `sessions` by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_window_of_the_operator_goes_on_after_the_pause() {
    let db = TempDb::new().await;
    let e = event_at(SYNTHETIC_BASE + 100, "announced");
    let config = Config {
        corpus: vec![e.clone(), event_at(SYNTHETIC_BASE - 100, "the oldest")],
        relays: 0,
        rate: Rate::off(),
        hostile: vec![Hostile::Advertise {
            ids: 7_500,
            serve: true,
        }],
        classes: vec![bigbrotr_replay::Class::Nip77(Nip77 {
            count: false,
            ..Nip77::default()
        })],
        served_log: None,
    };
    let net = bigbrotr_replay::Server::spawn_on(RELAYS_AT, config)
        .await
        .unwrap();
    let list = urls(&net);
    let relay = relay_of(&db, &list[0]).await;
    let now = SystemTime::now();
    let probe = Probe {
        history_filter: None,
        class: Some(Class::Nip77),
        probed_at: Some(now),
        auth_required: Some(false),
        broad_filters_refused: Some(false),
    };
    let store = db.store();
    store
        .write_probe(RelayId(relay), now, &probe)
        .await
        .unwrap();
    let other = relay_of(&db, "wss://other.seed.test").await;
    plant(&db, &e, other).await;
    let november = Window {
        t_from: DEC_2023 - 30 * 86_400,
        t_to: DEC_2023,
    };
    let of_operator = Coordination::connect(&db.postgres_url()).await.unwrap();
    let (job, _) = of_operator
        .queue_sync(RelayId(relay), november)
        .await
        .unwrap();
    let state = async || -> String {
        let sql = "SELECT state FROM job WHERE id = $1";
        db.postgres().query_one(sql, &[&job]).await.unwrap().get(0)
    };
    let c = live_only(&db, &list);
    wait_until("the session of the window asks bodies", &c, || async {
        let reqs = net.counters(0).reqs;
        let mut filters = reqs.iter().flat_map(|q| &q.filters);
        filters.any(|f| f.ids.as_ref().is_some_and(|ids| ids.len() > 1))
    })
    .await;
    assert_eq!(state().await, "running");

    done(&db, prune_before(&db, "2025-01")).await;
    let ended = neg_sessions(&db, relay).await;
    assert_eq!(ended[0].0, "interrupted", "{ended:?}");
    assert_eq!(ended[0].1, ended[0].2, "{ended:?}");
    wait_until("the row ends", &c, || async { state().await == "done" }).await;
    let (status, log) = c.term().await;
    assert_eq!(status.code(), Some(0), "log:\n{log}");
    let ended = neg_sessions(&db, relay).await;
    let whole = ("ok".to_owned(), november.t_from, november.t_to);
    assert_eq!(ended[1..], [whole]);
    assert_eq!(bodies(&db, &e).await, 1);
}

/// The final rows of the `neg` sessions of `relay` on 2023-11: status, `t_from`, `t_to`, oldest first. A session
/// that covers nothing has `t_from` = `t_to` = the top of its window.
async fn neg_sessions(db: &TempDb, relay: u32) -> Vec<(String, u64, u64)> {
    db.clickhouse()
        .query(
            "SELECT toString(status), t_from, t_to FROM sessions FINAL \
             WHERE relay = ? AND method = 'neg' AND status != 'open' AND t_to <= ? ORDER BY started, id",
        )
        .bind(relay)
        .bind(DEC_2023)
        .fetch_all()
        .await
        .unwrap()
}

// collect::a_full_disk_is_freed_beside_collect. Property: on a disk so full that the engine refuses the epoch that collect
// holds, `prune --before` frees the month beside it: that epoch is written once the prune took the refusal off, the pause
// ends, and collect goes on with the event stored. Source of truth: docs/spec/flow.md#disk ("The guards must not block the
// way out"), the record by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_disk_is_freed_beside_collect() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let list = urls(&net);
    let a = relay_of(&db, &list[0]).await;
    let old = event_at(NOV_2024, "of the month that goes");
    plant(&db, &old, a).await;
    let c = live_only_ticking(&db, &list);
    live_open(&db, &c, 1).await;
    db.refuse_inserts_under(u64::MAX / 2).await;
    let new = ago(1, 5).remove(0);
    net.publish(0, new.clone());
    logged(&c, "epoch not acknowledged", 1).await;
    assert_eq!(bodies(&db, &new).await, 0);

    done(&db, prune_before(&db, "2025-01")).await;
    assert_eq!((bodies(&db, &old).await, bodies(&db, &new).await), (0, 1));
    live_open(&db, &c, 1).await;
    stop_clean(&db, c).await;
}

// collect::start_waits_for_the_pause. Property: a start while a session holds `prune_pause` frees the collect lock and
// writes nothing until the pause is free, also after a collect that the pause stopped was killed; after `done` its
// first copy of E stores the body. The test holds `prune_pause` on its own session, as a prune between its steps. The
// first collect runs, pauses at a governor tick (its lock free) and is killed with SIGKILL; the second starts while
// the lock is held and waits. Then a prune waits for `prune_pause`, the test frees it, the prune ends `done`, and the
// second collect starts; relay A sends E, whose body and sighting the record held before the prune. Race: the prune
// takes `prune_pause` as the test frees it, so the waiting start never runs between them. Sources of truth:
// docs/spec/collect.md#start-stop-crash (step 2) and #prune-pause (step 4); `pg_locks`; the `batch` rows and the record
// by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_waits_for_the_pause() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let list = urls(&net);
    let a = relay_of(&db, &list[0]).await;
    let e = event_at(NOV_2024 + 10 * 86_400, "stored before the prune");
    plant(&db, &e, a).await;
    let first = live_only_ticking(&db, &list);
    live_open(&db, &first, 1).await;
    db.postgres()
        .execute("SELECT pg_advisory_lock(hashtext('prune_pause'))", &[])
        .await
        .unwrap();
    logged(&first, "collect paused for a prune", 1).await;
    lock_free(&db, &first).await;
    first.kill();

    let written = (epochs(&db).await, record(&db).await);
    let second = live_only_ticking(&db, &list);
    logged(&second, "collect waits for a prune", 1).await;
    // The start has taken the lock and let it go: it holds nothing and writes nothing while it waits, here and once
    // the prune waits for the pause too.
    lock_free(&db, &second).await;
    let waits = || async {
        assert!(holders(&db, COLLECT).await.is_empty());
        assert_eq!((epochs(&db).await, record(&db).await), written);
        assert_eq!(second.count("collect starts"), 0);
    };
    waits().await;
    let run = prune_before(&db, "2025-01");
    wait_until("the prune waits for prune_pause", &second, || async {
        pause_waiter(&db).await
    })
    .await;
    waits().await;
    db.postgres()
        .execute("SELECT pg_advisory_unlock(hashtext('prune_pause'))", &[])
        .await
        .unwrap();
    done(&db, run).await;
    assert_eq!(bodies(&db, &e).await, 0);
    logged(&second, "collect starts", 1).await;
    live_open(&db, &second, 1).await;
    net.publish(0, e.clone());
    // E's month is cold: its rows wait in a buffer, which the clean stop writes.
    wait_until("A's copy of E waits as a cold row", &second, || async {
        pinned(&db, a).await.is_some()
    })
    .await;
    stop_clean(&db, second).await;
    assert_eq!(bodies(&db, &e).await, 1);
    assert_eq!(sightings(&db, &e, a, "live").await, 1);
}

// collect::lost_lock_session_during_a_prune (fault injection). Property: when both backends of the collect lock end
// while a prune holds `prune_pause`, collect either pauses at its governor tick, or its writer takes the lock again,
// finds the new token of the collect fence and collect exits 1 with `collect-fenced`; started again, it waits for the
// pause; either way the copy of E that relay B sends after `done` stores its body, and `doctor` exits 0. E is `Known`:
// its body was in the record and relay A's copy of it was judged by the record; then the relays are quiet. The
// test ends the backends (`pg_terminate_backend`) as soon as `pg_locks` shows `prune_pause` held. Sources of truth:
// docs/spec/collect.md#collect-fence and #prune-pause (step 4); `pg_locks`; the exit code and stderr of the process;
// the record by SQL; `doctor --json`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lost_lock_session_during_a_prune() {
    lost_during_a_prune(&LANES).await;
}

// collect::one_lock_session_lost_during_a_prune (fault injection). Property: the same when only one of the two backends
// ends, that of either lane.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_lock_session_lost_during_a_prune() {
    for lane in LANES {
        lost_during_a_prune(&[lane]).await;
    }
}

/// `lost_lock_session_during_a_prune`, where the sessions of `lanes` end.
async fn lost_during_a_prune(lanes: &[(&str, i64)]) {
    let db = TempDb::new().await;
    let net = replay(2, Vec::new(), Rate::off()).await;
    let list = urls(&net);
    let (a, b) = (relay_of(&db, &list[0]).await, relay_of(&db, &list[1]).await);
    let e = event_at(NOV_2024 + 10 * 86_400, "known when the lock session ends");
    plant(&db, &e, a).await;
    let c = live_only(&db, &list);
    live_open(&db, &c, 2).await;
    net.publish(0, e.clone());
    wait_until(
        "A's copy of E judged and waiting as a cold row",
        &c,
        || async { pinned(&db, a).await.is_some() },
    )
    .await;

    lock_sessions(&db, &c).await;
    let run = prune_before(&db, "2025-01");
    wait_until("the prune holds prune_pause", &c, || async {
        pause_held(&db).await
    })
    .await;
    for &(_, key) in lanes {
        end_sessions(&db, &holders(&db, key).await).await;
    }
    wait_until("collect paused, or ended fenced", &c, || async {
        c.ended() || c.count("collect paused for a prune") > 0
    })
    .await;
    // An ended process is reaped by `term`: the signal to it changes nothing.
    let (c, starts) = if c.ended() {
        let (status, log) = c.term().await;
        assert_eq!(status.code(), Some(1), "log:\n{log}");
        // The error `collect-fenced` (docs/spec/collect.md#collect-fence), by the title of its problem.
        assert!(
            log.contains("collect lost its lock session while a prune"),
            "log:\n{log}"
        );
        (live_only(&db, &list), 1)
    } else {
        (c, 2)
    };
    done(&db, run).await;
    assert_eq!(bodies(&db, &e).await, 0);
    // After the start's repair, which closes the live sessions that an exit 1 left `open`.
    logged(&c, "collect starts", starts).await;
    live_open(&db, &c, 2).await;
    net.publish(1, e.clone());
    wait_until("B's copy of E waits as a cold row", &c, || async {
        pinned(&db, b).await.is_some()
    })
    .await;
    stop_clean(&db, c).await;
    assert_eq!(bodies(&db, &e).await, 1);
    assert_eq!(sightings(&db, &e, b, "live").await, 1);
}

/// What the record holds: `events`, `sightings` and `sessions`, before any merge.
async fn record(db: &TempDb) -> (u64, u64, u64) {
    (
        count(db, "SELECT count() FROM events").await,
        count(db, "SELECT count() FROM sightings").await,
        count(db, "SELECT count() FROM sessions").await,
    )
}

/// The last tick of collect was 10 min ago, as after a prune of that length.
async fn age(db: &TempDb) {
    db.postgres()
        .execute(
            "UPDATE governor SET at = at - interval '10 min', stages = jsonb_set(stages, '{collect,at_ms}', \
             to_jsonb((stages #>> '{collect,at_ms}')::bigint - 600000))",
            &[],
        )
        .await
        .unwrap();
}

/// The document of `bigbrotr status --json` now, beside a census that its operator stopped and a maintain that has just
/// evaluated the rules.
async fn status_now(db: &TempDb, urls: &[String]) -> Value {
    let c = Coordination::connect(&postgres_url(db)).await.unwrap();
    let now = SystemTime::now();
    let ms = u64::try_from(now.duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap();
    let evaluated = json!({ "evaluated_ms": ms, "setup": [] });
    for (role, state, fields) in [
        (Role::Census, State::Stopped, json!({})),
        (Role::Serve, State::Stopped, json!({})),
        (Role::Maintain, State::Idle, evaluated),
    ] {
        let fields = fields.as_object().unwrap().clone();
        let row = RoleStatus {
            role,
            at: now,
            state,
            since: UNIX_EPOCH,
            fields,
        };
        c.upsert_role_status(&row).await.unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_bigbrotr"))
        .args(["status", "--json"])
        .envs(env(db, urls))
        .output()
        .unwrap();
    serde_json::from_slice(&out.stdout).unwrap()
}

// collect::a_prune_is_not_down. Property: `status` calls a collect that waits for a prune `paused` and gives a warning
// that says so, however old its last tick is, also after the reads of the pause renewed its session; from the end of the
// prune to its next tick no reading is `fail`; one that is killed in the pause is `RoleDown` with its start as the fix,
// while the prune goes on. The test holds `prune_pause` on its own session, as a prune between its steps, and the ages are
// written by SQL. Sources of truth: docs/spec/flow.md#late-role, docs/spec/collect.md#prune-pause; `pg_stat_activity`;
// the signal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prune_is_not_down() {
    let db = TempDb::new().await;
    let net = replay(1, Vec::new(), Rate::off()).await;
    let list = urls(&net);
    let c = live_only_ticking(&db, &list);
    live_open(&db, &c, 1).await;
    let pause = async |sql: &str| db.postgres().batch_execute(sql).await.unwrap();
    let take = "SELECT pg_advisory_lock(hashtext('prune_pause'))";
    // The start of the newest session of the process, or of none.
    let sign = async || -> Option<SystemTime> {
        db.postgres()
            .query_one(
                "SELECT max(backend_start) FROM pg_stat_activity WHERE datname = current_database() \
                 AND application_name = 'bigbrotr collect'",
                &[],
            )
            .await
            .unwrap()
            .get(0)
    };
    let waits = async || {
        let doc = status_now(&db, &list).await;
        let (verdict, collect) = (&doc["verdict"], &doc["roles"]["collect"]);
        assert_eq!(verdict["state"], "warn", "{doc}");
        let says = "collect waits for a prune: no relay is read until it ends";
        assert_eq!(verdict["value"], says);
        assert_eq!(
            (&collect["state"], &collect["held_by"]),
            (&json!("paused"), &json!("prune"))
        );
        assert!(collect["heartbeat_age_s"].as_u64().unwrap() >= 600, "{doc}");
    };

    pause(take).await;
    logged(&c, "collect paused for a prune", 1).await;
    lock_free(&db, &c).await;
    age(&db).await;
    waits().await;
    let first = sign().await;
    assert!(first.is_some());
    wait_until("a read of the pause renews the session", &c, || async {
        sign().await > first
    })
    .await;
    waits().await;

    pause("SELECT pg_advisory_unlock(hashtext('prune_pause'))").await;
    wait_until("collect ticks again", &c, || async {
        let doc = status_now(&db, &list).await;
        assert_ne!(doc["verdict"]["state"], "fail", "{doc}");
        doc["roles"]["collect"]["heartbeat_age_s"].as_u64().unwrap() < 600
    })
    .await;

    pause(take).await;
    logged(&c, "collect paused for a prune", 2).await;
    lock_free(&db, &c).await;
    age(&db).await;
    waits().await;
    c.kill();
    while sign().await.is_some() {
        tokio::task::yield_now().await;
    }
    let doc = status_now(&db, &list).await;
    let verdict = &doc["verdict"];
    assert_eq!(
        (&verdict["state"], &verdict["reason"]),
        (&json!("fail"), &json!("RoleDown"))
    );
    assert_eq!(
        verdict["fix"],
        json!([
            "docker compose up -d --no-recreate collect",
            "docker compose logs collect --tail 50"
        ])
    );
    assert_eq!(doc["roles"]["collect"]["state"], "stale");
}

/// Whether a session waits for `prune_pause`: its lock is asked and not granted.
async fn pause_waiter(db: &TempDb) -> bool {
    db.postgres()
        .query_one(&PAUSE_HELD.replace("AND granted", "AND NOT granted"), &[])
        .await
        .unwrap()
        .get(0)
}
