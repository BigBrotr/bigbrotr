//! The coordination doors of `Store` that collect uses without an engine client (docs/spec/data.md#postgresql). The
//! checks read the rows with SQL written here, never with the row functions behind the doors.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::pin::pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_core::{EventId, RelayId};
use bigbrotr_store::pg::rows::wanted;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::{Error, Store};

/// 2026-12-09 00:00:00 UTC.
const DAY_START: u64 = 1_796_774_400;

fn t(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

/// The `n`-th id: distinct for each `n`, and in byte order the same as `n`.
fn id(n: u32) -> EventId {
    let mut id = [0x5a; 32];
    id[..4].copy_from_slice(&n.to_be_bytes());
    EventId(id)
}

fn ids(range: std::ops::Range<u32>) -> Vec<EventId> {
    range.map(id).collect()
}

/// `n` relays in the registry of `db`.
async fn relays(db: &TempDb, n: usize) -> Vec<RelayId> {
    let mut out = Vec::new();
    for i in 0..n {
        let url = canonical(&format!("wss://need{i}.example.com")).unwrap();
        out.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    out
}

fn key(relay: RelayId) -> i32 {
    i32::try_from(relay.0).unwrap()
}

/// The `wanted` rows of `relay`: id → (time, attempts).
async fn rows(db: &TempDb, relay: RelayId) -> BTreeMap<[u8; 32], (SystemTime, i16)> {
    db.postgres()
        .query(
            "SELECT id, at, attempts FROM wanted WHERE relay = $1",
            &[&key(relay)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let id: Vec<u8> = r.get(0);
            (id.try_into().unwrap(), (r.get(1), r.get(2)))
        })
        .collect()
}

/// The rows that `ids` should give: each id once, with time `at` and no attempt.
fn expected(ids: &[EventId], at: SystemTime) -> BTreeMap<[u8; 32], (SystemTime, i16)> {
    ids.iter().map(|id| (id.0, (at, 0))).collect()
}

/// Waits until a backend of this database other than the test's own waits on a lock: a door call that the open
/// transaction of the test holds. No sleep: each round is one query. Panics if `call` ends first.
async fn until_blocked<T: std::fmt::Debug>(
    db: &TempDb,
    call: &mut std::pin::Pin<&mut impl Future<Output = T>>,
) {
    loop {
        let waiting = async {
            // The statistics of the open transaction are a snapshot: clear it, so each round reads them again.
            let pg = db.postgres();
            pg.query_one("SELECT pg_stat_clear_snapshot()", &[])
                .await
                .unwrap();
            let n: i64 = pg
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid() \
                     AND wait_event_type = 'Lock'",
                    &[&db.name()],
                )
                .await
                .unwrap()
                .get(0);
            n > 0
        };
        tokio::select! {
            r = call.as_mut() => panic!("the door call ended before it waited: {r:?}"),
            blocked = waiting => if blocked { return },
        }
    }
}

// Property: one row per new (id, relay), with the time of the call and no attempt; an id named twice in a call, in
// two statements of one call, or again in a later call is one row, and a pair that has a row keeps its time and its
// attempts; the same id from another relay is its own row; the result counts the rows added.
// Source of truth: docs/spec/data.md#postgresql (`wanted`, its key (id, relay)) and the rows read here with SQL.
#[tokio::test]
async fn want_inserts_rows() {
    let db = TempDb::new().await;
    let store = db.store();
    let r = relays(&db, 2).await;
    let (a, b) = (r[0], r[1]);

    assert_eq!(store.want(a, t(DAY_START), &[]).await.unwrap(), 0);
    assert_eq!(rows(&db, a).await, expected(&[], t(DAY_START)));

    // Ids 1 and 2 named twice in one call.
    let first = [id(1), id(2), id(1), id(3), id(2)];
    assert_eq!(store.want(a, t(DAY_START), &first).await.unwrap(), 3);
    assert_eq!(rows(&db, a).await, expected(&ids(1..4), t(DAY_START)));

    // Id 1 failed one fetch: a later announcement keeps its time and its attempt.
    let failed = wanted::Key {
        id: id(1).0,
        relay: key(a),
    };
    assert_eq!(wanted::attempt(db.postgres(), &[failed]).await.unwrap(), []);
    assert_eq!(
        store
            .want(a, t(DAY_START + 60), &[id(1), id(3), id(4)])
            .await
            .unwrap(),
        1
    );
    let mut want = expected(&ids(1..4), t(DAY_START));
    want.insert(id(1).0, (t(DAY_START), 1));
    want.insert(id(4).0, (t(DAY_START + 60), 0));
    assert_eq!(rows(&db, a).await, want);

    // The same ids from relay b are rows of b; the rows of a stay.
    assert_eq!(
        store.want(b, t(DAY_START + 90), &ids(1..5)).await.unwrap(),
        4
    );
    assert_eq!(rows(&db, b).await, expected(&ids(1..5), t(DAY_START + 90)));
    assert_eq!(rows(&db, a).await, want);

    // A call of 25,000 ids, more than one statement, that names every id twice: the second half repeats the first, so
    // each id is again in another statement than its first copy.
    let many: Vec<EventId> = ids(100..12_600).into_iter().cycle().take(25_000).collect();
    assert_eq!(
        store.want(b, t(DAY_START + 120), &many).await.unwrap(),
        12_500
    );
    let mut want_b = expected(&ids(1..5), t(DAY_START + 90));
    want_b.extend(expected(&ids(100..12_600), t(DAY_START + 120)));
    assert_eq!(rows(&db, b).await, want_b);
}

// Property: an id of a relay that is not in the registry, or a relay id that is no PostgreSQL integer, is refused and
// writes no row, also of the other ids of the call.
// Source of truth: the reference `wanted.relay REFERENCES relay(id)` of docs/spec/data.md#postgresql.
#[tokio::test]
async fn want_refuses_a_relay_outside_the_registry() {
    let db = TempDb::new().await;
    let store = db.store();
    let a = relays(&db, 1).await[0];
    let unknown = RelayId(a.0 + 1);

    let e = store
        .want(unknown, t(DAY_START), &ids(0..3))
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    let e = store
        .want(RelayId(u32::MAX), t(DAY_START), &ids(0..3))
        .await
        .unwrap_err();
    assert!(matches!(e, Error::NoRelay { relay: u32::MAX }), "{e}");
    let n: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM wanted", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(n, 0);
}

// Property: the cap of 1,000,000 rows per relay drops no announced id: a call that takes a relay above it adds every
// new pair, and the count of the relay, the signal of its NIP-77 credit, shows it above the cap.
// Source of truth: docs/spec/collect.md#limits, "Ids without body": the cap acts as no NIP-77 credit, not as a cut.
#[tokio::test]
async fn want_above_the_relay_cap_keeps_every_id() {
    const CAP: u32 = 1_000_000;
    let db = TempDb::new().await;
    let a = relays(&db, 1).await[0];
    let all = ids(0..CAP + 1_000);
    assert_eq!(
        db.store().want(a, t(DAY_START), &all).await.unwrap(),
        u64::from(CAP + 1_000)
    );
    let (n, distinct): (i64, i64) = {
        let r = db
            .postgres()
            .query_one(
                "SELECT count(*), count(DISTINCT id) FROM wanted WHERE relay = $1",
                &[&key(a)],
            )
            .await
            .unwrap();
        (r.get(0), r.get(1))
    };
    assert_eq!(
        (n, distinct),
        (i64::from(CAP + 1_000), i64::from(CAP + 1_000))
    );
    assert_eq!(
        wanted::count_relay(db.postgres(), key(a)).await.unwrap(),
        i64::from(CAP + 1_000)
    );
}

// Property: two sessions that name the same ids at once, on two connections, write each pair once: the later call
// waits for the earlier one, adds only the ids that it did not write, and the two results add up to the distinct
// ids. When the earlier one never commits (its process died), the later call writes them all: no id is lost.
// Source of truth: the key (id, relay) of docs/spec/data.md#postgresql, and the sets of ids named here.
#[tokio::test]
async fn want_races_on_the_same_ids() {
    let db = TempDb::new().await;
    let a = relays(&db, 1).await[0];
    let other = db.store_as("collect").await;

    for commit in [true, false] {
        let at = t(DAY_START);
        // Two calls: in one simple query, BEGIN would take the DELETE into the open transaction.
        let pg = db.postgres();
        pg.execute("DELETE FROM wanted", &[]).await.unwrap();
        pg.batch_execute("BEGIN").await.unwrap();
        // The first call is held in an open transaction: the state of a statement still in progress.
        assert_eq!(db.store().want(a, at, &ids(0..6)).await.unwrap(), 6);
        let second = ids(3..9);
        let mut call = pin!(other.want(a, at, &second));
        until_blocked(&db, &mut call).await;
        let end = if commit { "COMMIT" } else { "ROLLBACK" };
        db.postgres().batch_execute(end).await.unwrap();
        let added = call.await.unwrap();
        if commit {
            assert_eq!(added, 3);
            assert_eq!(rows(&db, a).await, expected(&ids(0..9), at));
        } else {
            assert_eq!(added, 6);
            assert_eq!(rows(&db, a).await, expected(&second, at));
        }
    }
}

// Property: collect killed during a call, or after it and before the rows are used, loses no announced id and
// writes none twice: after a restart the same call again adds exactly the ids that are not rows yet, and the rows
// that were written keep their time and attempts.
// Source of truth: the rule of docs/spec/collect.md#nip77 "the pending sighting, on disk, so a crash does not lose
// the announcement", and the ids named here.
#[tokio::test]
async fn want_survives_a_kill() {
    let db = TempDb::new().await;
    let a = relays(&db, 1).await[0];
    let all = ids(0..25_000);

    // A kill during the call: an open transaction of the test holds the last id, so the call waits on its last
    // statement, and its backend is ended there, as a killed process ends its connection.
    let held = id(24_999);
    db.postgres().batch_execute("BEGIN").await.unwrap();
    db.postgres()
        .execute(
            "INSERT INTO wanted (id, relay, at) VALUES ($1, $2, $3)",
            &[&&held.0[..], &key(a), &t(DAY_START)],
        )
        .await
        .unwrap();
    {
        let killed = db.store_as("collect").await;
        let mut call = pin!(killed.want(a, t(DAY_START), &all));
        until_blocked(&db, &mut call).await;
        let ended: i64 = db
            .postgres()
            .query_one(
                "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE datname = $1 \
                 AND pid <> pg_backend_pid() AND wait_event_type = 'Lock'",
                &[&db.name()],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(ended, 1);
        assert!(call.await.is_err());
    }
    db.postgres().batch_execute("ROLLBACK").await.unwrap();
    // The statements before the one of the held id are kept: a call of 25,000 ids has more than one.
    let before = rows(&db, a).await;
    assert!(!before.is_empty() && before.len() < all.len());
    let full = expected(&all, t(DAY_START));
    assert!(before.iter().all(|(id, row)| full.get(id) == Some(row)));

    // The restart: the same announcement adds the rest, and an attempt counted before it stays.
    let failed = wanted::Key {
        id: *before.keys().next().unwrap(),
        relay: key(a),
    };
    assert_eq!(wanted::attempt(db.postgres(), &[failed]).await.unwrap(), []);
    let restarted = db.store_as("collect").await;
    let added = restarted.want(a, t(DAY_START + 60), &all).await.unwrap();
    assert_eq!(added, u64::try_from(all.len() - before.len()).unwrap());
    let mut want = expected(&all, t(DAY_START + 60));
    for (n, id) in before.keys().enumerate() {
        want.insert(*id, (t(DAY_START), i16::from(n == 0)));
    }
    assert_eq!(rows(&db, a).await, want);

    // A kill after the call, before any row is used: the next process finds every row and adds none.
    drop(restarted);
    let next: Store = db.store_as("collect").await;
    assert_eq!(next.want(a, t(DAY_START + 120), &all).await.unwrap(), 0);
    assert_eq!(rows(&db, a).await, want);
}

// Property: the door works for the store of collect, opened as its ClickHouse user `collect`; PostgreSQL has one role,
// so the engine refuses the door only by a refusal of the table, and then no row of the call is written.
// Source of truth: docs/spec/code.md#isolation (the one PostgreSQL role) and the rows read here with SQL.
#[tokio::test]
async fn want_as_collect_and_refused() {
    let db = TempDb::new().await;
    let a = relays(&db, 1).await[0];
    let collect = db.store_as("collect").await;
    assert_eq!(collect.want(a, t(DAY_START), &ids(0..3)).await.unwrap(), 3);
    assert_eq!(rows(&db, a).await, expected(&ids(0..3), t(DAY_START)));

    db.refuse_insert_postgres("wanted").await;
    let e = collect.want(a, t(DAY_START), &ids(3..6)).await.unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    assert_eq!(rows(&db, a).await, expected(&ids(0..3), t(DAY_START)));
    db.allow_insert_postgres("wanted").await;
    assert_eq!(collect.want(a, t(DAY_START), &ids(0..6)).await.unwrap(), 3);
}
