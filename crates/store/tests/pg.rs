//! The coordination doors of `Store` that collect uses without an engine client (docs/spec/data.md#postgresql). The
//! checks read the rows with SQL written here, never with the row functions behind the doors.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::pin::pin;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::asks::Asks;
use bigbrotr_core::permit::Pool;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{EventId, RelayId, unix_ms};
use bigbrotr_store::coordination::{Coordination, RelayLookup};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{self as gov, ChainTimes, Governor, Limits};
use bigbrotr_store::metrics::{LaneLabel, StoreMetrics};
use bigbrotr_store::pg::Probe;
use bigbrotr_store::pg::rows::relay_status::Tick;
use bigbrotr_store::pg::rows::role_status::{Role, RoleStatus, State as RoleState};
use bigbrotr_store::pg::rows::wanted;
use bigbrotr_store::testkit::TempDb;
use bigbrotr_store::transfer::Received;
use bigbrotr_store::writer::Lane;
use bigbrotr_store::{Error, Store};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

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

/// Waits until a backend of this database other than the test's own waits on a lock, a door call that the open
/// transaction of the test holds, and returns its pid. No sleep: each round is one query. Panics if `call` ends first.
/// A test that ends the backend takes this pid and does not look again: PostgreSQL shows no wait for an instant each
/// time a signal wakes the backend, and the drop of any database of the server sends one.
async fn until_blocked<T: std::fmt::Debug>(
    db: &TempDb,
    call: &mut std::pin::Pin<&mut impl Future<Output = T>>,
) -> i32 {
    loop {
        let waiting = async {
            // The statistics of the open transaction are a snapshot: clear it, so each round reads them again.
            let pg = db.postgres();
            pg.query_one("SELECT pg_stat_clear_snapshot()", &[])
                .await
                .unwrap();
            pg.query(
                "SELECT pid FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid() \
                 AND wait_event_type = 'Lock'",
                &[&db.name()],
            )
            .await
            .unwrap()
            .first()
            .map(|r| r.get(0))
        };
        tokio::select! {
            r = call.as_mut() => panic!("the door call ended before it waited: {r:?}"),
            blocked = waiting => if let Some(pid) = blocked { return pid },
        }
    }
}

/// Ends the backend `pid`, as a killed process ends its connection.
async fn end_backend(db: &TempDb, pid: i32) {
    let ended: bool = db
        .postgres()
        .query_one("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .unwrap()
        .get(0);
    assert!(ended, "backend {pid} was not there");
}

// Property: one row per new (id, relay), with the time of the call and no attempt; an id named twice in a call, in
// two statements of one call, or again in a later call is one row, and a pair that has a row keeps its time and its
// attempts; the same id from another relay is its own row; the result counts the rows added.
// Source of truth: docs/spec/data.md#postgresql (`wanted`, its key (id, relay)) and the rows read here with SQL.
#[tokio::test]
async fn want_inserts_rows() {
    let db = TempDb::postgres_only().await;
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
    wanted::set_attempts(db.postgres(), &[(failed, 1)])
        .await
        .unwrap();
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
    let db = TempDb::postgres_only().await;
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

// Property: the store cuts no announced id: a call that takes a relay above 1,000,000 rows, the largest cap, adds every
// new pair, and the count of the relay, by which the plan starts its NIP-77 sessions, shows them all. The cap is of the
// caller, which marks the session that it cuts. Source of truth: docs/spec/collect.md#wanted-room, #limits ("Ids
// without body"); the rows by SQL.
#[tokio::test]
async fn want_above_the_relay_cap_keeps_every_id() {
    const CAP: u32 = 1_000_000;
    let db = TempDb::postgres_only().await;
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
    assert_eq!(
        db.store().wanted_count(a).await.unwrap(),
        u64::from(CAP + 1_000)
    );
}

// Property: two sessions that name the same ids at once, on two connections, write each pair once: the later call
// waits for the earlier one, adds only the ids that it did not write, and the two results add up to the distinct
// ids. When the earlier one never commits (its process died), the later call writes them all: no id is lost.
// Source of truth: the key (id, relay) of docs/spec/data.md#postgresql, and the sets of ids named here.
#[tokio::test]
async fn want_races_on_the_same_ids() {
    let db = TempDb::postgres_only().await;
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
    let db = TempDb::postgres_only().await;
    let a = relays(&db, 1).await[0];
    let all = ids(0..25_000);

    // A kill during the call: an open transaction of the test holds the last id, so the call waits on its last
    // statement, and its backend is ended there, as a killed process ends its connection. The database takes no new
    // connection meanwhile: the store would run the statement again on one (`Again::Always`), and the call of a
    // killed process ends there.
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
        let pid = until_blocked(&db, &mut call).await;
        db.allow_connections(false).await;
        end_backend(&db, pid).await;
        assert!(call.await.is_err());
        db.allow_connections(true).await;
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
    wanted::set_attempts(db.postgres(), &[(failed, 1)])
        .await
        .unwrap();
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

// Property: the door works in a second store of the database and asks nothing of ClickHouse; PostgreSQL has one role,
// so the engine refuses the door only by a refusal of the table, and then no row of the call is written.
// Source of truth: docs/spec/code.md#isolation (the one PostgreSQL role) and the rows read here with SQL.
#[tokio::test]
async fn want_as_collect_and_refused() {
    let db = TempDb::postgres_only().await;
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

/// The `wanted` rows of `relay` by SQL.
async fn wanted_rows(db: &TempDb, relay: RelayId) -> u64 {
    let n: i64 = db
        .postgres()
        .query_one(
            "SELECT count(*) FROM wanted WHERE relay = $1",
            &[&key(relay)],
        )
        .await
        .unwrap()
        .get(0);
    u64::try_from(n).unwrap()
}

// Property: `Store::wanted_count` is the number of `wanted` rows of the relay, as a second store reads it: 0 for
// a relay with none, for a relay that is not in the registry, and again after its last row left; the rows of another
// relay never count; an id dropped at its third failed fetch leaves the count. A count while another connection
// adds or deletes rows in an open transaction reads the committed rows only, and the change after its commit; a
// relay id outside the key range is refused as no relay. Source of truth: the rows read here with SQL, and the key
// (id, relay) of docs/spec/data.md#postgresql.
#[tokio::test]
async fn wanted_count_counts_the_rows_of_the_relay() {
    let db = TempDb::postgres_only().await;
    let r = relays(&db, 2).await;
    let (a, b) = (r[0], r[1]);
    let collect = db.store_as("collect").await;
    let check = async |relay: RelayId| {
        let n = collect.wanted_count(relay).await.unwrap();
        assert_eq!(n, wanted_rows(&db, relay).await, "relay {relay:?}");
        n
    };
    assert_eq!(check(a).await, 0);
    assert_eq!(collect.wanted_count(RelayId(999_999)).await.unwrap(), 0);
    assert!(matches!(
        collect.wanted_count(RelayId(u32::MAX)).await,
        Err(Error::NoRelay { .. })
    ));

    collect.want(a, t(DAY_START), &ids(0..5)).await.unwrap();
    collect.want(b, t(DAY_START), &ids(3..10)).await.unwrap();
    assert_eq!((check(a).await, check(b).await), (5, 7));

    // An id of a at its third failed fetch leaves; b, whose relay was not asked, keeps its row of the same id.
    for _ in 0..wanted::ATTEMPTS {
        collect.fetch_failed(&[id(3)], &[(id(3), b)]).await.unwrap();
    }
    assert_eq!((check(a).await, check(b).await), (4, 7));

    // Another writer adds and deletes rows in a transaction that is still open: the count is the committed rows.
    let other = connect(&db).await;
    other.batch_execute("BEGIN").await.unwrap();
    other
        .execute(
            "INSERT INTO wanted (id, relay, at) SELECT id, $2, $3 FROM unnest($1::bytea[]) AS u(id)",
            &[&ids(100..110).iter().map(|i| &i.0[..]).collect::<Vec<_>>(), &key(a), &t(DAY_START)],
        )
        .await
        .unwrap();
    other
        .execute("DELETE FROM wanted WHERE relay = $1", &[&key(b)])
        .await
        .unwrap();
    assert_eq!(collect.wanted_count(a).await.unwrap(), 4);
    assert_eq!(collect.wanted_count(b).await.unwrap(), 7);
    other.batch_execute("COMMIT").await.unwrap();
    assert_eq!((check(a).await, check(b).await), (14, 0));
}

// Property: the rows of a refetch take no room of the NIP-77 ids: no count of `wanted` has them, before and after a
// recount, and the reads of the NIP-77 rows (`wanted_after`, `announcers`) skip them, while `refetch_rows` and
// `refetched` read them alone. An id that a relay announced keeps its row beside a refetch, and one that a relay
// announces later takes the place of the row of a refetch, with its count. `drop_refetch` and the end of a job delete
// the rows of refetches only; the third failed fetch deletes a row of either. Source of truth: the rows by SQL.
#[tokio::test]
async fn refetch_rows_stand_apart() {
    let db = TempDb::postgres_only().await;
    let r = relays(&db, 2).await;
    let (a, b) = (r[0], r[1]);
    let collect = db.store_as("collect").await;
    let of = |relay: RelayId, n: std::ops::Range<u32>| -> Vec<wanted::Key> {
        let keys = ids(n).into_iter();
        keys.map(|id| wanted::Key {
            id: id.0,
            relay: key(relay),
        })
        .collect()
    };
    collect.want(a, t(DAY_START), &ids(0..2)).await.unwrap();
    let keys: Vec<wanted::Key> = of(a, 0..5).into_iter().chain(of(b, 0..5)).collect();
    let added = wanted::insert_refetch(db.postgres(), 7, t(DAY_START), &keys)
        .await
        .unwrap();
    assert_eq!(added, 8, "the two announced ids of a keep their rows");
    let counts = async || {
        let counts = (
            collect.wanted_count(a).await.unwrap(),
            collect.wanted_count(b).await.unwrap(),
        );
        let sql = "SELECT count(*) FROM wanted WHERE job IS NULL";
        let rows: i64 = db.postgres().query_one(sql, &[]).await.unwrap().get(0);
        assert_eq!(wanted::count(db.postgres()).await.unwrap(), rows);
        counts
    };
    assert_eq!(counts().await, (2, 0));
    wanted::recount(db.postgres()).await.unwrap();
    assert_eq!(counts().await, (2, 0));
    let read =
        |rows: Vec<wanted::Wanted>| -> Vec<wanted::Key> { rows.iter().map(|w| w.key).collect() };
    assert_eq!(
        read(collect.wanted_after(None, 100).await.unwrap()),
        of(a, 0..2)
    );
    assert_eq!(
        collect.announcers(&ids(0..5)).await.unwrap(),
        [(id(0), a), (id(1), a)]
    );
    assert_eq!(
        collect.refetched(&ids(0..3)).await.unwrap(),
        [(id(0), b), (id(1), b), (id(2), a), (id(2), b)]
    );
    assert_eq!(read(collect.refetch_rows().await.unwrap()).len(), 8);

    assert_eq!(collect.want(b, t(DAY_START), &ids(4..6)).await.unwrap(), 2);
    assert_eq!(counts().await, (2, 2));
    assert_eq!(collect.drop_refetch(&ids(0..3)).await.unwrap(), 4);
    assert_eq!(counts().await, (2, 2));
    for _ in 0..wanted::ATTEMPTS {
        collect.fetch_failed(&[id(3), id(0)], &[]).await.unwrap();
    }
    assert_eq!(counts().await, (1, 2));
    assert_eq!(read(collect.refetch_rows().await.unwrap()), of(a, 4..5));
    assert_eq!(wanted::count_refetch(db.postgres(), 7).await.unwrap(), 1);
    assert_eq!(wanted::delete_refetch(db.postgres(), 7).await.unwrap(), 1);
    assert_eq!(
        (wanted_rows(&db, a).await, wanted_rows(&db, b).await),
        (1, 2)
    );
}

/// The `wanted` rows of 32-byte ids, by SQL: key → (time, attempts).
async fn wanted_by_key(db: &TempDb) -> BTreeMap<wanted::Key, (SystemTime, i16)> {
    db.postgres()
        .query(
            "SELECT id, relay, at, attempts FROM wanted WHERE length(id) = 32",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let id: Vec<u8> = r.get(0);
            let k = wanted::Key {
                id: id.try_into().unwrap(),
                relay: r.get(1),
            };
            (k, (r.get(2), r.get(3)))
        })
        .collect()
}

// Property: `Store::wanted(relay, ids)` gives the rows of `relay` whose id is in `ids`, each once, in id order, with
// their time and attempts, also when the relay has 1,000,000 rows: 10 of its ids give their 10 rows. An id with a row
// of another relay only, an id with no row, an id named twice and an empty list add no row; 25,000 ids named twice,
// over the ends of the statements, give their rows once each, in id order; a relay id outside the key range is refused
// as no relay. Source of truth: the rows that the test wrote by SQL, each value a function of its id, and the key
// (id, relay) of docs/spec/data.md#postgresql.
#[tokio::test]
async fn wanted_gives_the_rows_of_given_ids() {
    let db = TempDb::postgres_only().await;
    let r = relays(&db, 2).await;
    let (a, b) = (r[0], r[1]);
    let collect = db.store_as("collect").await;
    // `id(n)` for n in 0..1,000,000: its 4 bytes of n (big-endian, as `int4send`), then the 28 bytes after them.
    db.postgres()
        .execute(
            "INSERT INTO wanted (id, relay, at, attempts) \
             SELECT int4send(n) || $1::bytea, $2, $3::timestamptz + n * interval '1 second', (n % 3)::smallint \
             FROM generate_series(0, 999999) AS n",
            &[&&id(0).0[4..], &key(a), &t(DAY_START)],
        )
        .await
        .unwrap();
    assert_eq!(wanted_rows(&db, a).await, 1_000_000);
    collect
        .want(b, t(DAY_START), &[id(2_000_000)])
        .await
        .unwrap();
    let row = |n: u32| {
        (
            id(n).0,
            key(a),
            t(DAY_START + u64::from(n)),
            i16::try_from(n % 3).unwrap(),
        )
    };
    let read = async |ids: &[EventId]| -> Vec<([u8; 32], i32, SystemTime, i16)> {
        collect
            .wanted(a, ids)
            .await
            .unwrap()
            .into_iter()
            .map(|w| (w.key.id, w.key.relay, w.at, w.attempts))
            .collect()
    };

    let ten = [
        999_999, 0, 17, 123_456, 500_000, 777_777, 31, 64_000, 250_001, 999_998,
    ];
    let mut asked: Vec<EventId> = ten.iter().map(|&n| id(n)).collect();
    // Of b only, of no relay, and 17 again.
    asked.extend([id(2_000_000), id(3_000_000), id(17)]);
    let mut want: Vec<u32> = ten.to_vec();
    want.sort_unstable();
    assert_eq!(
        read(&asked).await,
        want.iter().map(|&n| row(n)).collect::<Vec<_>>()
    );
    assert_eq!(read(&[]).await, []);
    assert_eq!(read(&[id(2_000_000)]).await, []);

    // Six statements of ids, given from the last, each twice; with id 1 the two names of an id straddle the ends of
    // the statements.
    let mut many: Vec<EventId> = (0..25_000).rev().map(|n| id(n * 40)).collect();
    many.extend(many.clone());
    many.push(id(1));
    let mut want: Vec<u32> = (0..25_000).map(|n| n * 40).collect();
    want.insert(1, 1);
    assert_eq!(
        read(&many).await,
        want.iter().map(|&n| row(n)).collect::<Vec<_>>()
    );
    assert!(matches!(
        collect.wanted(RelayId(u32::MAX), &asked).await,
        Err(Error::NoRelay { .. })
    ));
}

// Property: the pages of `Store::wanted_after` from `None` give each row once, in (id, relay) order, none longer than
// its limit, with the time and attempts of the row. Between two pages a second writer adds and deletes rows before
// and after the last row read: a row present at the first and the last read comes exactly once, a row deleted before
// the pages reach it never comes, and a row added after the last row read comes. A page read while another writer
// holds an open transaction gives the committed rows: a row that it deleted still comes, one that it added does not.
// Ids of 31 and 33 bytes never come and hold no page back: 9 of them in a row, more than a page, between the rows of
// id(4) and id(5), so a statement reads only such rows; the page with them still has 7 rows, up to id(6). A limit of 0
// gives no row. Source of truth: the rows by SQL, and the key order of docs/spec/data.md#postgresql.
#[tokio::test]
async fn wanted_after_pages_each_row_once() {
    let db = TempDb::postgres_only().await;
    let r = relays(&db, 3).await;
    let collect = db.store_as("collect").await;
    collect.want(r[0], t(DAY_START), &ids(0..30)).await.unwrap();
    collect
        .want(r[1], t(DAY_START + 1), &ids(10..40))
        .await
        .unwrap();
    collect
        .want(r[2], t(DAY_START + 2), &ids(20..25))
        .await
        .unwrap();
    let failed = wanted::Key {
        id: id(12).0,
        relay: key(r[1]),
    };
    wanted::set_attempts(db.postgres(), &[(failed, 1)])
        .await
        .unwrap();
    // 9 odd ids in a row, more than a page of 7: 4 of 33 bytes after id(4), then 5 of 31 bytes before id(5).
    for k in 0..9u8 {
        let mut odd = if k < 4 {
            id(4).0.to_vec()
        } else {
            id(5).0[..30].to_vec()
        };
        odd.push(k);
        db.postgres()
            .execute(
                "INSERT INTO wanted (id, relay, at) VALUES ($1, $2, $3)",
                &[&odd, &key(r[0]), &t(DAY_START)],
            )
            .await
            .unwrap();
    }
    assert_eq!(collect.wanted_after(None, 0).await.unwrap(), []);

    let first = wanted_by_key(&db).await;
    let k = |n: u32, relay: usize| wanted::Key {
        id: id(n).0,
        relay: key(r[relay]),
    };
    let other = connect(&db).await;
    let (mut seen, mut after, mut pages) = (Vec::new(), None, 0);
    let (mut added, mut gone_ahead) = (Vec::new(), Vec::new());
    loop {
        let page = collect.wanted_after(after, 7).await.unwrap();
        assert!(page.len() <= 7, "page {pages}: {}", page.len());
        if pages == 0 {
            let keys: Vec<wanted::Key> = page.iter().map(|w| w.key).collect();
            assert_eq!(keys, (0..7).map(|n| k(n, 0)).collect::<Vec<_>>());
        }
        let Some(last) = page.last().map(|w| w.key) else {
            break;
        };
        after = Some(last);
        seen.extend(page);
        pages += 1;
        match pages {
            // Before and after the last row read: one row added and one deleted on each side.
            1 => {
                for (n, relay, at) in [(1, 2, DAY_START + 9), (35, 2, DAY_START + 9)] {
                    collect.want(r[relay], t(at), &[id(n)]).await.unwrap();
                }
                added.push(k(35, 2));
                other
                    .execute(
                        "DELETE FROM wanted WHERE (id, relay) IN (($1, $2), ($3, $4))",
                        &[&&id(0).0[..], &key(r[0]), &&id(30).0[..], &key(r[1])],
                    )
                    .await
                    .unwrap();
                gone_ahead.push(k(30, 1));
            }
            // An open transaction deletes the next row and adds one just after the last row read.
            2 => {
                let next = first.range(last..).nth(1).map(|(k, _)| *k).unwrap();
                let mut between = last;
                between.id[31] = 0x5b;
                other.batch_execute("BEGIN").await.unwrap();
                other
                    .execute(
                        "DELETE FROM wanted WHERE id = $1 AND relay = $2",
                        &[&&next.id[..], &next.relay],
                    )
                    .await
                    .unwrap();
                other
                    .execute(
                        "INSERT INTO wanted (id, relay, at) VALUES ($1, $2, $3)",
                        &[&&between.id[..], &between.relay, &t(DAY_START)],
                    )
                    .await
                    .unwrap();
                let open = collect.wanted_after(after, 7).await.unwrap();
                assert_eq!(open.first().map(|w| w.key), Some(next));
                assert!(open.iter().all(|w| w.key != between), "{open:?}");
                other.batch_execute("ROLLBACK").await.unwrap();
            }
            _ => {}
        }
    }
    let last = wanted_by_key(&db).await;
    let keys: Vec<wanted::Key> = seen.iter().map(|w| w.key).collect();
    assert!(keys.windows(2).all(|p| p[0] < p[1]), "{keys:?}");
    for w in &seen {
        let stored = first.get(&w.key).or_else(|| last.get(&w.key));
        assert_eq!(stored, Some(&(w.at, w.attempts)), "{:?}", w.key);
    }
    for key in first.keys().filter(|key| last.contains_key(key)) {
        assert!(keys.contains(key), "{key:?} present at both reads");
    }
    for key in &gone_ahead {
        assert!(
            !keys.contains(key),
            "{key:?} deleted before the pages reached it"
        );
    }
    for key in &added {
        assert!(keys.contains(key), "{key:?} added after the last row read");
    }
    assert!(keys.contains(&k(12, 1)));
}

/// The plan of PostgreSQL for the last statement of the connection named `name`: its text as `pg_stat_activity` shows
/// it, which the client sent, planned again with `params`, the values that the client bound to it.
async fn plan_of_last(
    db: &TempDb,
    name: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> String {
    let text: String = db
        .postgres()
        .query_one(
            "SELECT query FROM pg_stat_activity WHERE datname = current_database() AND application_name = $1 \
             ORDER BY query_start DESC NULLS LAST LIMIT 1",
            &[&name],
        )
        .await
        .unwrap()
        .get(0);
    let plan = db
        .postgres()
        .query(&format!("EXPLAIN {text}"), params)
        .await
        .unwrap_or_else(|e| panic!("EXPLAIN {text}: {e}"));
    let lines: Vec<String> = plan.iter().map(|r| r.get(0)).collect();
    lines.join("\n")
}

// Property: each statement that `Store::wanted_after` sends reads its page on the primary key of `wanted`: PostgreSQL
// plans it as an index scan of `wanted_pkey` under the LIMIT, with no Seq Scan and no Sort, for the first page and for
// a page after a key. The table holds 100,000 rows in random key order with fresh statistics, so a page of 8,000 (the
// page of the sweep of collect) is 8% of it, and a statement that the planner cannot run on the key order is planned
// as a scan of the whole table and a sort: so it was with the test of the id length in the statement (#1931; 5.27 M
// rows: 423 MB read and up to 887 ms a page). The two pages are the first 16,000 keys.
// Source of truth: the plan of PostgreSQL (`EXPLAIN`) for the text that `pg_stat_activity` shows for the connection
// of the store, with the values of the call; the keys by SQL.
#[tokio::test]
async fn wanted_after_reads_on_the_primary_key() {
    const PAGE: u32 = 8_000;
    let db = TempDb::postgres_only().await;
    let r: Vec<i32> = relays(&db, 20).await.into_iter().map(key).collect();
    db.postgres()
        .execute(
            "INSERT INTO wanted (id, relay, at) \
             SELECT sha256(int4send(n)), ($1::integer[])[n % 20 + 1], now() FROM generate_series(0, 99999) AS n",
            &[&r],
        )
        .await
        .unwrap();
    db.postgres()
        .batch_execute("VACUUM ANALYZE wanted")
        .await
        .unwrap();
    let store = db.store_on("collect", &pg_url_as(&db, "pages")).await;
    let limit = i64::from(PAGE);
    let by_key = |plan: &str| {
        assert!(
            plan.contains("Index Scan using wanted_pkey on wanted"),
            "{plan}"
        );
        assert!(
            !plan.contains("Seq Scan") && !plan.contains("Sort"),
            "{plan}"
        );
    };

    let first = store.wanted_after(None, PAGE).await.unwrap();
    by_key(&plan_of_last(&db, "pages", &[&limit]).await);
    let last = first.last().unwrap().key;
    let second = store.wanted_after(Some(last), PAGE).await.unwrap();
    by_key(&plan_of_last(&db, "pages", &[&&last.id[..], &last.relay, &limit]).await);

    let keys: Vec<wanted::Key> = first.iter().chain(&second).map(|w| w.key).collect();
    let by_sql: Vec<wanted::Key> = db
        .postgres()
        .query(
            "SELECT id, relay FROM wanted ORDER BY id, relay LIMIT $1",
            &[&(2 * limit)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let id: Vec<u8> = r.get(0);
            wanted::Key {
                id: id.try_into().unwrap(),
                relay: r.get(1),
            }
        })
        .collect();
    assert_eq!(keys, by_sql);
}

/// A connection of its own to the PostgreSQL database of `db`: another process.
async fn connect(db: &TempDb) -> tokio_postgres::Client {
    let pg = std::env::var("BB_TEST_POSTGRES")
        .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
    let url = format!("{}/{}", pg.rsplit_once('/').unwrap().0, db.name());
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

// Property: one call gives every relay of the registry, in id order, with its id, its URL as stored, byte for byte,
// its network and its state: a relay in each state, the `import` placeholder with no host, and a URL that the URL
// rules refuse; a row with an id below 0, which no relay id can name, is left out. A read while relays enter gives
// rows as stored. Source of truth: the rows written here with SQL (docs/spec/data.md#postgresql, `relay`).
#[tokio::test]
async fn registry_gives_every_relay() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    pg.execute(
        "INSERT INTO host (name, network) VALUES ('relay.example.com', 'clearnet')",
        &[],
    )
    .await
    .unwrap();
    let odd = format!(
        "wss://Relay.Example.com:443/{} ünï\tcode?x=1#y",
        "a".repeat(4_000)
    );
    let cases: [(&str, String, &str, &str); 6] = [
        (
            "relay.example.com",
            "wss://relay.example.com/a".into(),
            "clearnet",
            "active",
        ),
        (
            "relay.example.com",
            "wss://relay.example.com/d".into(),
            "clearnet",
            "dormant",
        ),
        (
            "relay.example.com",
            "wss://relay.example.com/b".into(),
            "clearnet",
            "blocked",
        ),
        (
            "relay.example.com",
            "wss://relay.example.com/l".into(),
            "clearnet",
            "alias",
        ),
        ("relay.example.com", odd, "tor", "active"),
        ("", "import:folder-7".into(), "import", "active"),
    ];
    let mut want = Vec::new();
    for (host, url, network, state) in &cases {
        let id: i32 = pg
            .query_one(
                "INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, \
                   discovered_source) \
                 VALUES ($1, 1, (SELECT id FROM host WHERE name = $2), $3, $4, now(), now(), 'operator') \
                 RETURNING id",
                &[url, host, network, state],
            )
            .await
            .unwrap()
            .get(0);
        want.push((u32::try_from(id).unwrap(), url.clone(), *network, *state));
    }
    pg.execute(
        "INSERT INTO relay (id, url, norm_version, network, state, state_at, discovered_at, discovered_source) \
         OVERRIDING SYSTEM VALUE VALUES (-7, 'wss://negative.example.com', 1, 'clearnet', 'active', now(), now(), \
         'operator')",
        &[],
    )
    .await
    .unwrap();
    let collect = db.store_as("collect").await;
    let got: Vec<(u32, String, &str, &str)> = collect
        .relays()
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.id.0, r.url, r.network.as_str(), r.state.as_str()))
        .collect();
    assert_eq!(got, want);

    // Relays enter through another store while the registry is read: each read gives the rows as stored, in order.
    let adder = db.store_as("collect").await;
    let add = async {
        for i in 0..30 {
            let url = canonical(&format!("wss://race{i}.example.com")).unwrap();
            adder.relay_id(&url, "operator").await.unwrap();
        }
    };
    let read = async {
        let mut reads = Vec::new();
        for _ in 0..30 {
            reads.push(collect.relays().await.unwrap());
        }
        reads
    };
    let ((), reads) = tokio::join!(add, read);
    let last = collect.relays().await.unwrap();
    assert_eq!(last.len(), want.len() + 30);
    for read in reads {
        assert!(read.windows(2).all(|w| w[0].id < w[1].id));
        assert!(read.iter().all(|r| last.contains(r)));
    }
}

/// `SELECT id, host FROM relay`: each relay id with the host of its row, `None` for NULL.
async fn hosts_by_sql(db: &TempDb) -> BTreeMap<i32, Option<i32>> {
    db.postgres()
        .query("SELECT id, host FROM relay", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// The id of the host row named `name`, by SQL.
async fn host_named(db: &TempDb, name: &str) -> i32 {
    db.postgres()
        .query_one("SELECT id FROM host WHERE name = $1", &[&name])
        .await
        .unwrap()
        .get(0)
}

/// Each relay of one registry read with its host.
async fn read_hosts(store: &Store) -> BTreeMap<i32, u32> {
    store
        .relays()
        .await
        .unwrap()
        .iter()
        .map(|r| (key(r.id), r.host))
        .collect()
}

// Property: the host of a relay as collect reads it, at its start (`relay_host`, `relay_id`) and in each registry read
// (`relays`), is the host of the relay's row: two relays on one host give the id of that host, a relay on another host
// the id of its own, and the `import` pseudo relay, which has no host, gives 0. A second call for a listed URL gives the
// same pair, and `relay_id` its relay.
// Source of truth: `SELECT id, host FROM relay` and `SELECT id FROM host WHERE name = ...`, written here
// (docs/spec/data.md#postgresql: `relay.host` references `host(id)` and is NULL for import pseudo relays).
#[tokio::test]
async fn relay_host_equals_sql() {
    let db = TempDb::postgres_only().await;
    let collect = db.store_as("collect").await;
    let import: i32 = db
        .postgres()
        .query_one(
            "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
             VALUES ('import:folder-7', 1, 'import', 'active', now(), now(), 'import:folder-7') RETURNING id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let mut listed = Vec::new();
    for url in [
        "wss://one.example.com",
        "wss://one.example.com/inbox",
        "wss://two.example.org",
    ] {
        let url = canonical(url).unwrap();
        let first = collect.relay_host(&url, "operator").await.unwrap();
        assert_eq!(collect.relay_host(&url, "operator").await.unwrap(), first);
        assert_eq!(collect.relay_id(&url, "operator").await.unwrap(), first.0);
        listed.push((key(first.0), i32::try_from(first.1).unwrap()));
    }
    let one = host_named(&db, "one.example.com").await;
    let two = host_named(&db, "two.example.org").await;
    assert_ne!(one, two);
    assert_eq!(
        listed.iter().map(|&(_, host)| host).collect::<Vec<_>>(),
        [one, one, two]
    );
    let sql = hosts_by_sql(&db).await;
    assert_eq!(sql.len(), 4);
    assert_eq!(sql[&import], None);
    for &(relay, host) in &listed {
        assert_eq!(sql[&relay], Some(host));
    }
    let read = read_hosts(&collect).await;
    let want: BTreeMap<i32, u32> = listed
        .iter()
        .map(|&(relay, host)| (relay, u32::try_from(host).unwrap()))
        .chain([(import, 0)])
        .collect();
    assert_eq!(read, want);
}

// Property: a relay row that is there keeps its host, and each call reads the host of the row at that call. A listed
// URL whose row has no host (`reconcile` writes such a row from a copy with no host) gives 0 and stays one row with no
// host, and the call inserts no host row; once its host is set, and again after the row moves to another host, the next
// `relay_host` and the next `relays` give the new id. A host id below 0 gives 0: no `hosts` copy can name it, and the
// writer copies the relay with host 0. Source of truth: the rows written and changed here with SQL.
#[tokio::test]
async fn relay_host_reads_the_row_at_each_call() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let collect = db.store_as("collect").await;
    let late = canonical("wss://late.example.com").unwrap();
    let relay: i32 = pg
        .query_one(
            "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
             VALUES ($1, 1, 'clearnet', 'active', now(), now(), 'seed') RETURNING id",
            &[&late.as_str()],
        )
        .await
        .unwrap()
        .get(0);
    let at_call = |host: u32| (RelayId(u32::try_from(relay).unwrap()), host);
    assert_eq!(
        collect.relay_host(&late, "operator").await.unwrap(),
        at_call(0)
    );
    assert_eq!(hosts_by_sql(&db).await, BTreeMap::from([(relay, None)]));
    assert_eq!(read_hosts(&collect).await, BTreeMap::from([(relay, 0)]));

    // A URL that has a relay gets no write: no host row either (docs/spec/census.md#registry-writes, one row per URL
    // and a writer that finds the relay writes nothing).
    let hosts: i64 = pg
        .query_one("SELECT count(*) FROM host", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(hosts, 0);
    pg.execute(
        "INSERT INTO host (name, network) VALUES ('late.example.com', 'clearnet'), ('moved.example.net', 'clearnet')",
        &[],
    )
    .await
    .unwrap();
    let own = host_named(&db, "late.example.com").await;
    let moved = host_named(&db, "moved.example.net").await;
    for host in [own, moved] {
        pg.execute("UPDATE relay SET host = $1 WHERE id = $2", &[&host, &relay])
            .await
            .unwrap();
        let host = u32::try_from(host).unwrap();
        assert_eq!(
            collect.relay_host(&late, "operator").await.unwrap(),
            at_call(host)
        );
        assert_eq!(read_hosts(&collect).await, BTreeMap::from([(relay, host)]));
    }

    let below = canonical("wss://below.example.com").unwrap();
    let low: i32 = pg
        .query_one(
            "WITH h AS (INSERT INTO host (id, name, network) OVERRIDING SYSTEM VALUE \
                        VALUES (-5, 'below.example.com', 'clearnet') RETURNING id) \
             INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, discovered_source) \
             SELECT $1, 1, h.id, 'clearnet', 'active', now(), now(), 'seed' FROM h RETURNING id",
            &[&below.as_str()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(hosts_by_sql(&db).await[&low], Some(-5));
    assert_eq!(
        collect.relay_host(&below, "operator").await.unwrap(),
        (RelayId(u32::try_from(low).unwrap()), 0)
    );
    assert_eq!(read_hosts(&collect).await[&low], 0);
}

// Property: a listed URL that another session inserts at the same time, and commits while the call waits on it, gives
// the id and the host of that session's row, and the registry keeps that one row: the insert of the call does nothing,
// and its read sees a row that was committed after its statement began. When that session rolls back, the call
// inserts the row itself. Source of truth: the row that the open transaction of the test wrote, read with SQL.
#[tokio::test]
async fn relay_host_races_an_insert_of_the_same_url() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let collect = db.store_as("collect").await;
    // The host row is committed first: the call waits on the relay row alone.
    pg.execute(
        "INSERT INTO host (name, network) VALUES ('race.example.com', 'clearnet')",
        &[],
    )
    .await
    .unwrap();
    let host = host_named(&db, "race.example.com").await;
    for commit in [true, false] {
        let url = canonical(&format!("wss://race.example.com/{commit}")).unwrap();
        pg.batch_execute("BEGIN").await.unwrap();
        let other: i32 = pg
            .query_one(
                "INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, \
                   discovered_source) \
                 VALUES ($1, 1, $2, 'clearnet', 'active', now(), now(), 'seed') RETURNING id",
                &[&url.as_str(), &host],
            )
            .await
            .unwrap()
            .get(0);
        let mut call = pin!(collect.relay_host(&url, "operator"));
        until_blocked(&db, &mut call).await;
        let end = if commit { "COMMIT" } else { "ROLLBACK" };
        pg.batch_execute(end).await.unwrap();
        let got = call.await.unwrap();
        let rows = pg
            .query(
                "SELECT id, host, discovered_source FROM relay WHERE url = $1",
                &[&url.as_str()],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        let (id, row_host, source): (i32, Option<i32>, String) =
            (rows[0].get(0), rows[0].get(1), rows[0].get(2));
        assert_eq!(row_host, Some(host));
        assert_eq!(
            got,
            (
                RelayId(u32::try_from(id).unwrap()),
                u32::try_from(host).unwrap()
            )
        );
        if commit {
            assert_eq!((id, source.as_str()), (other, "seed"));
        } else {
            assert_ne!(id, other);
            assert_eq!(source, "operator");
        }
    }
}

/// The `relay_status` row of `relay` as JSON, by SQL: every column.
async fn status_row(db: &TempDb, relay: RelayId) -> serde_json::Map<String, serde_json::Value> {
    let text: String = db
        .postgres()
        .query_one(
            "SELECT to_jsonb(s)::text FROM relay_status s WHERE relay = $1",
            &[&key(relay)],
        )
        .await
        .unwrap()
        .get(0);
    match serde_json::from_str(&text).unwrap() {
        serde_json::Value::Object(m) => m,
        other => panic!("{other}"),
    }
}

/// The probe columns and the depth limit of `relay`, by SQL.
type ProbeColumns = (
    Option<String>,
    Option<SystemTime>,
    Option<i32>,
    Option<bool>,
    Option<bool>,
    Option<i64>,
    Option<String>,
);

async fn probed(db: &TempDb, relay: RelayId) -> ProbeColumns {
    let row = db
        .postgres()
        .query_one(
            "SELECT class, probed_at, page, auth_required, broad_filters_refused, depth_limit, \
               history_filter \
             FROM relay_status WHERE relay = $1",
            &[&key(relay)],
        )
        .await
        .unwrap();
    (
        row.get(0),
        row.get(1),
        row.get(2),
        row.get(3),
        row.get(4),
        row.get(5),
        row.get(6),
    )
}

const PROBE_COLUMNS: [&str; 7] = [
    "class",
    "probed_at",
    "page",
    "auth_required",
    "broad_filters_refused",
    "depth_limit",
    "history_filter",
];

fn without_probe(
    mut row: serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    for c in PROBE_COLUMNS {
        assert!(row.remove(c).is_some(), "{c}");
    }
    row
}

// Property: one call reads the probe fields, the page and the depth limit of given relays as stored, also extreme
// values, with the wait of a socket on the failure ladder, and leaves out a relay with no row; one call writes the
// fields of one relay, clears its page and its depth limit and keeps every other column (the whole row by SQL before
// and after), also while another connection counts on the same row; a relay with no row gets the row of `Tick::new`
// with them. Source of truth: the rows by SQL, and `Tick::new` with the meaning of docs/spec/collect.md#class ("A new
// probe clears the depth limit") and #page.
#[tokio::test]
async fn probe_fields_read_and_write() {
    use bigbrotr_core::Class;
    use bigbrotr_store::pg::rows::relay_status::{self, ReqFilter, Tick};
    use bigbrotr_store::pg::{Backoff, Probe};

    let db = TempDb::postgres_only().await;
    let r = relays(&db, 3).await;
    let (full, none) = (r[0], r[2]);
    // Every column set, the probe fields at the ends of their types.
    db.postgres()
        .execute(
            "INSERT INTO relay_status (relay, at, socket, class, probed_at, page, depth_limit, auth_required, \
               refused_until, refused_wait, refused_daily, refused_since, outcome, outcome_reason, outcome_at, failed_run, \
               conns_full, day, conns_day, requests_day, refusals_day, \
               spot_checks_day, broad_filters_refused, attempts, next_attempt, last_error, live_rate, live_event_at, \
               bucket, read_pause_ms, credit_bytes, served_today, cold_bytes, pinned, wanted, invalid, \
               silence_closes, seen_on_no_other, history_filter) \
             VALUES ($1, '2026-12-01 00:00:00+00', 'connected', 'live', '1900-01-01 00:00:00+00', 300, \
               9223372036854775807, true, '2026-12-02 00:00:00+00', 60, true, '2026-12-01 00:00:00+00', 'refused', \
               'rate-limited: slow down', '2026-12-01 00:00:01+00', 7, '2026-12-01 00:25:00+00', \
               '2026-12-01', 9, 11, '{\"429\": 2}', '{\"absence\": {\"pass\": 3}}', false, 4, \
               '2026-12-03 00:00:00+00', 'boom', 1.5, '2026-12-01 00:00:02+00', 0.25, 12, 13, 14, 15, 16, 17, \
               '{\"sig\": 1}', 18, 0.5, 'public')",
            &[&key(full)],
        )
        .await
        .unwrap();
    let collect = db.store_as("collect").await;
    let read = collect.probes(&[full, r[1], none]).await.unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].relay, full);
    assert_eq!(
        read[0].probe,
        Probe {
            class: Some(Class::Live),
            probed_at: Some(UNIX_EPOCH - Duration::from_secs(2_208_988_800)),
            auth_required: Some(true),
            broad_filters_refused: Some(false),
            history_filter: Some(ReqFilter::Public),
        }
    );
    // A row with counts of a ladder that waits no more.
    assert_eq!(read[0].backoff, None);
    assert_eq!(
        (read[0].page, read[0].depth_limit),
        (Some(300), Some(i64::MAX))
    );

    let probe = Probe {
        class: Some(Class::Nip77),
        probed_at: Some(t(DAY_START + 1)),
        auth_required: Some(false),
        broad_filters_refused: Some(true),
        history_filter: Some(ReqFilter::Known),
    };
    let before = without_probe(status_row(&db, full).await);
    collect
        .write_probe(full, t(DAY_START + 2), &probe)
        .await
        .unwrap();
    assert_eq!(without_probe(status_row(&db, full).await), before);
    let written = (
        Some("nip77".to_owned()),
        probe.probed_at,
        None,
        Some(false),
        Some(true),
        None,
        Some("known".to_owned()),
    );
    assert_eq!(probed(&db, full).await, written);

    // Another connection counts connections on the same row while the probe is written again: no count is lost and
    // the probe fields are the written ones. The counts start again: their day is before the day of the counts.
    let other = connect(&db).await;
    let count = async {
        for _ in 0..50 {
            relay_status::count_connection(&other, key(full), t(DAY_START))
                .await
                .unwrap();
        }
    };
    let write = async {
        for _ in 0..20 {
            collect
                .write_probe(full, t(DAY_START + 2), &probe)
                .await
                .unwrap();
        }
    };
    tokio::join!(count, write);
    assert_eq!(probed(&db, full).await, written);
    let after = status_row(&db, full).await;
    assert_eq!(&after["conns_day"], &serde_json::json!(50));
    let read = collect.probes(&[full]).await.unwrap();
    assert_eq!(
        (read[0].probe.clone(), read[0].page, read[0].depth_limit),
        (probe.clone(), None, None)
    );

    // A relay with no row gets the row of `Tick::new` with the probe fields, at the time of the write.
    collect
        .write_probe(none, t(DAY_START + 3), &probe)
        .await
        .unwrap();
    let row = relay_status::read(db.postgres(), key(none))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.at, t(DAY_START + 3));
    assert_eq!(
        row.tick,
        Tick {
            class: Some(relay_status::Class::Nip77),
            probed_at: probe.probed_at,
            auth_required: Some(false),
            broad_filters_refused: Some(true),
            ..Tick::new(key(none))
        }
    );
    let fresh = status_row(&db, none).await;
    for c in [
        "refused_until",
        "refused_wait",
        "conns_full",
        "day",
        "refusals_day",
    ] {
        assert_eq!(fresh[c], serde_json::Value::Null, "{c}");
    }
    for c in ["conns_day", "requests_day"] {
        assert_eq!(fresh[c], serde_json::json!(0), "{c}");
    }

    // A probe that knows nothing writes NULLs; a relay outside the registry or above the ids of PostgreSQL is refused.
    let unknown = Probe {
        class: None,
        probed_at: None,
        auth_required: None,
        broad_filters_refused: None,
        history_filter: None,
    };
    collect
        .write_probe(none, t(DAY_START + 4), &unknown)
        .await
        .unwrap();
    assert_eq!(collect.probes(&[none]).await.unwrap()[0].probe, unknown);

    // A relay whose socket waits on the ladder: the count, the time and the reason, also with no time.
    for (next, error) in [(Some(t(DAY_START + 60)), Some("timeout")), (None, None)] {
        db.postgres()
            .execute(
                "UPDATE relay_status SET socket = 'backoff', attempts = 9, next_attempt = $2, last_error = $3 \
                 WHERE relay = $1",
                &[&key(none), &next, &error],
            )
            .await
            .unwrap();
        assert_eq!(
            collect.probes(&[none]).await.unwrap()[0].backoff,
            Some(Backoff {
                attempts: 9,
                next,
                error: error.map(str::to_owned),
            })
        );
    }
    let e = collect
        .write_probe(RelayId(none.0 + 100), t(DAY_START), &probe)
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    let e = collect.probes(&[RelayId(u32::MAX)]).await.unwrap_err();
    assert!(matches!(e, Error::NoRelay { relay: u32::MAX }), "{e}");
}

/// The attempts of each `wanted` row of `id`, by relay, by SQL.
async fn attempts(db: &TempDb, id: EventId) -> BTreeMap<i32, i16> {
    db.postgres()
        .query(
            "SELECT relay, attempts FROM wanted WHERE id = $1",
            &[&&id.0[..]],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

// Property: the rows of given ids of a relay as stored; the announcers of given ids, in (id, relay) order; one failed
// fetch counts on every key of the id, and at the third every key of the id leaves, also one that a relay added after
// the first failure, and the id is returned once. A row left with an odd value (attempts at the end of `smallint`, an
// id of 31 or 33 bytes that starts as a wanted id) breaks no call, is read by none, and never leaves with a wanted id.
// Source of truth: the rows by SQL and docs/spec/collect.md#nip77 ("The third failure is a fact of the id ... it
// deletes every wanted row of the id").
#[tokio::test]
async fn wanted_doors() {
    let db = TempDb::postgres_only().await;
    let r = relays(&db, 3).await;
    let (a, b, c) = (r[0], r[1], r[2]);
    let collect = db.store_as("collect").await;
    collect.want(a, t(DAY_START), &ids(1..4)).await.unwrap();
    collect.want(b, t(DAY_START + 1), &ids(2..4)).await.unwrap();
    for len in [31, 33] {
        let mut odd = vec![0u8; len];
        odd[..31].copy_from_slice(&id(2).0[..31]);
        db.postgres()
            .execute(
                "INSERT INTO wanted (id, relay, at, attempts) VALUES ($1, $2, $3, 2)",
                &[&odd, &key(a), &t(DAY_START)],
            )
            .await
            .unwrap();
    }

    let rows_b: Vec<([u8; 32], SystemTime, i16)> = collect
        .wanted(b, &ids(1..4))
        .await
        .unwrap()
        .into_iter()
        .map(|w| (w.key.id, w.at, w.attempts))
        .collect();
    assert_eq!(
        rows_b,
        [
            (id(2).0, t(DAY_START + 1), 0),
            (id(3).0, t(DAY_START + 1), 0)
        ]
    );
    // The relay with the odd rows: the read of the id that they start as gives its one row of 32 bytes.
    let rows_a: Vec<([u8; 32], i16)> = collect
        .wanted(a, &[id(2)])
        .await
        .unwrap()
        .into_iter()
        .map(|w| (w.key.id, w.attempts))
        .collect();
    assert_eq!(rows_a, [(id(2).0, 0)]);
    assert_eq!(
        collect
            .announcers(&[id(3), id(2), id(9), id(2)])
            .await
            .unwrap(),
        [(id(2), a), (id(2), b), (id(3), a), (id(3), b)]
    );

    assert_eq!(collect.fetch_failed(&[id(2)], &[]).await.unwrap(), []);
    assert_eq!(
        attempts(&db, id(2)).await,
        BTreeMap::from([(key(a), 1), (key(b), 1)])
    );
    // A relay announces the id after its first failure.
    collect.want(c, t(DAY_START + 2), &[id(2)]).await.unwrap();
    assert_eq!(
        collect.fetch_failed(&[id(2), id(9)], &[]).await.unwrap(),
        []
    );
    assert_eq!(
        attempts(&db, id(2)).await,
        BTreeMap::from([(key(a), 2), (key(b), 2), (key(c), 1)])
    );
    assert_eq!(
        collect.fetch_failed(&[id(2), id(2)], &[]).await.unwrap(),
        [id(2)]
    );
    assert_eq!(attempts(&db, id(2)).await, BTreeMap::new());
    assert_eq!(collect.announcers(&[id(2)]).await.unwrap(), []);
    // The odd rows stay; id 3 counted nothing.
    let odd: i64 = db
        .postgres()
        .query_one(
            "SELECT count(*) FROM wanted WHERE length(id) <> 32 AND attempts = 2",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(odd, 2);
    assert_eq!(
        attempts(&db, id(3)).await,
        BTreeMap::from([(key(a), 0), (key(b), 0)])
    );

    // Attempts at both ends of `smallint`, written by hand: the row at the top leaves with every key of its id.
    collect.want(a, t(DAY_START), &[id(7)]).await.unwrap();
    collect.want(b, t(DAY_START), &[id(7)]).await.unwrap();
    db.postgres()
        .execute(
            "UPDATE wanted SET attempts = CASE WHEN relay = $2 THEN 32767 ELSE -32768 END WHERE id = $1",
            &[&&id(7).0[..], &key(a)],
        )
        .await
        .unwrap();
    assert_eq!(collect.fetch_failed(&[id(7)], &[]).await.unwrap(), [id(7)]);
    assert_eq!(attempts(&db, id(7)).await, BTreeMap::new());
    assert_eq!(collect.fetch_failed(&[], &[]).await.unwrap(), []);
}

// Property: at the third failure of an id the row of a relay with an open session that was never asked for it stays,
// with one attempt left, whatever its count was; every other row of the id leaves. Its next failure is the third again,
// and with nobody left to keep it goes too. A pair to keep changes nothing before the third failure, for an id that did
// not fail, and when it names no row. Source of truth: docs/spec/collect.md#nip77 ("Unserved ids"), the rows by SQL.
#[tokio::test]
async fn third_failure_keeps_the_rows_of_the_unasked() {
    let db = TempDb::postgres_only().await;
    let r = relays(&db, 3).await;
    let (a, b, c) = (r[0], r[1], r[2]);
    let collect = db.store_as("collect").await;
    for (relay, of) in [(a, 1..3), (b, 1..3), (c, 1..2)] {
        collect.want(relay, t(DAY_START), &ids(of)).await.unwrap();
    }
    let keep = [(id(1), a), (id(2), a), (id(1), RelayId(999_999))];
    for n in 1..3 {
        assert_eq!(collect.fetch_failed(&[id(1)], &keep).await.unwrap(), []);
        let all = [a, b, c].map(|r| (key(r), n));
        assert_eq!(attempts(&db, id(1)).await, BTreeMap::from(all));
    }
    // A session of a relay that announces the id now: its row has no failure yet.
    db.postgres()
        .execute(
            "UPDATE wanted SET attempts = 0 WHERE id = $1 AND relay = $2",
            &[&&id(1).0[..], &key(a)],
        )
        .await
        .unwrap();
    assert_eq!(
        collect.fetch_failed(&[id(1)], &keep).await.unwrap(),
        [id(1)]
    );
    assert_eq!(attempts(&db, id(1)).await, BTreeMap::from([(key(a), 2)]));
    let both = BTreeMap::from([(key(a), 0), (key(b), 0)]);
    assert_eq!(attempts(&db, id(2)).await, both);
    assert_eq!(collect.fetch_failed(&[id(1)], &[]).await.unwrap(), [id(1)]);
    assert_eq!(attempts(&db, id(1)).await, BTreeMap::new());
}

/// Waits until `n` backends of this database other than the test's own wait on a lock, polling both calls so that
/// neither can end first unseen. No sleep: each round is one query.
async fn until_waiting<A: std::fmt::Debug, B: std::fmt::Debug>(
    db: &TempDb,
    n: i64,
    one: &mut std::pin::Pin<&mut impl Future<Output = A>>,
    two: &mut std::pin::Pin<&mut impl Future<Output = B>>,
) {
    loop {
        let waiting = async {
            let pg = db.postgres();
            pg.query_one("SELECT pg_stat_clear_snapshot()", &[])
                .await
                .unwrap();
            pg.query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid() \
                 AND wait_event_type = 'Lock'",
                &[&db.name()],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
        };
        tokio::select! {
            r = one.as_mut() => panic!("a call ended before it waited: {r:?}"),
            r = two.as_mut() => panic!("a call ended before it waited: {r:?}"),
            w = waiting => if w >= n { return },
        }
    }
}

// Property: two processes that count a failed fetch of the same id at once count 2: two calls that wait on the same
// rows, from 0 attempts, leave 2; from 1, the second call counts the third failure, so the id leaves and exactly one
// call returns it. A call dropped while it waits counts nothing, and the next call of the same store counts once.
// Source of truth: the rows by SQL, and the count of calls made here.
#[tokio::test]
async fn fetch_failed_races_and_cancel() {
    let db = TempDb::postgres_only().await;
    let a = relays(&db, 1).await[0];
    let (one, two) = (db.store_as("collect").await, db.store_as("collect").await);
    assert_eq!(one.want(a, t(DAY_START), &ids(1..4)).await.unwrap(), 3);
    db.postgres()
        .execute(
            "UPDATE wanted SET attempts = 1 WHERE id = $1",
            &[&&id(2).0[..]],
        )
        .await
        .unwrap();

    for (n, before) in [(1, 0), (2, 1)] {
        // The test holds the row, so both calls wait on it and then run one after the other on what the first left.
        let pg = db.postgres();
        pg.batch_execute("BEGIN").await.unwrap();
        pg.execute(
            "SELECT 1 FROM wanted WHERE id = $1 FOR UPDATE",
            &[&&id(n).0[..]],
        )
        .await
        .unwrap();
        let first = [id(n)];
        let mut x = pin!(one.fetch_failed(&first, &[]));
        let mut y = pin!(two.fetch_failed(&first, &[]));
        until_waiting(&db, 2, &mut x, &mut y).await;
        pg.batch_execute("COMMIT").await.unwrap();
        let (x, y) = tokio::join!(x, y);
        let mut gone = x.unwrap();
        gone.extend(y.unwrap());
        if before == 0 {
            assert_eq!(gone, []);
            assert_eq!(attempts(&db, id(n)).await, BTreeMap::from([(key(a), 2)]));
        } else {
            assert_eq!(gone, [id(n)]);
            assert_eq!(attempts(&db, id(n)).await, BTreeMap::new());
        }
    }

    // A cancel while the call waits on the row: the transaction ends with its connection.
    let pg = db.postgres();
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "SELECT 1 FROM wanted WHERE id = $1 FOR UPDATE",
        &[&&id(3).0[..]],
    )
    .await
    .unwrap();
    {
        let third = [id(3)];
        let mut call = pin!(one.fetch_failed(&third, &[]));
        until_blocked(&db, &mut call).await;
    }
    pg.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(one.fetch_failed(&[id(3)], &[]).await.unwrap(), []);
    assert_eq!(attempts(&db, id(3)).await, BTreeMap::from([(key(a), 1)]));
}

/// Writes the `wanted` row (id, relay) of each id of `ids` by SQL, at `DAY_START` with no attempt.
async fn put_rows(db: &TempDb, relay: RelayId, ids: &[EventId]) {
    let ids: Vec<&[u8]> = ids.iter().map(|i| &i.0[..]).collect();
    db.postgres()
        .execute(
            "INSERT INTO wanted (id, relay, at) SELECT id, $2, $3 FROM unnest($1::bytea[]) AS u(id)",
            &[&ids, &key(relay), &t(DAY_START)],
        )
        .await
        .unwrap();
}

fn k(id: EventId, relay: RelayId) -> wanted::Key {
    wanted::Key {
        id: id.0,
        relay: key(relay),
    }
}

/// The key of each `wanted` row by SQL, in (id, relay) order.
async fn keys(db: &TempDb) -> Vec<wanted::Key> {
    wanted_by_key(db).await.into_keys().collect()
}

/// Counts the DELETE statements on `wanted` from now on, also one that deletes no row: a statement trigger of the
/// test adds one to the one row of `deletes` at each. Read with `deletes`.
async fn count_deletes(db: &TempDb) {
    db.postgres()
        .batch_execute(
            "CREATE TABLE deletes (n bigint NOT NULL); INSERT INTO deletes VALUES (0); \
             CREATE FUNCTION count_delete() RETURNS trigger LANGUAGE plpgsql AS \
             $$BEGIN UPDATE deletes SET n = n + 1; RETURN NULL; END$$; \
             CREATE TRIGGER count_delete AFTER DELETE ON wanted FOR EACH STATEMENT EXECUTE FUNCTION count_delete()",
        )
        .await
        .unwrap();
}

async fn deletes(db: &TempDb) -> i64 {
    db.postgres()
        .query_one("SELECT n FROM deletes", &[])
        .await
        .unwrap()
        .get(0)
}

// Property: `Store::unwant(relay, ids)` deletes exactly the rows (id, relay) of the named ids and returns how many: a
// row of another relay with a named id stays, an id with no row deletes nothing, and the same call again deletes
// nothing. 1,200 ids that have rows, named in reverse order and twice, delete their 1,200 rows once in three
// statements (each id once, 500 keys a statement), and the same ids of another relay keep their rows. A relay id
// outside the key range is refused as no relay, deletes nothing and sends no statement. Source of truth: the rows
// that the test wrote and read with SQL, the statements counted by a trigger of the test, the key (id, relay) of
// docs/spec/data.md#postgresql, and the 500 keys a statement of docs/spec/flow.md#wanted-delete.
#[tokio::test]
async fn unwant_deletes_only_named_rows() {
    let db = TempDb::postgres_only().await;
    let r = relays(&db, 2).await;
    let (relay, b) = (r[0], r[1]);
    let collect = db.store_as("collect").await;
    let (x, y, z, w) = (id(1), id(2), id(3), id(4));
    put_rows(&db, relay, &[x, y, z]).await;
    put_rows(&db, b, &[x]).await;
    count_deletes(&db).await;

    assert_eq!(collect.unwant(relay, &[x, z, w]).await.unwrap(), 2);
    assert_eq!(keys(&db).await, [k(x, b), k(y, relay)]);
    assert_eq!(collect.unwant(relay, &[x, z, w]).await.unwrap(), 0);
    assert_eq!(keys(&db).await, [k(x, b), k(y, relay)]);
    assert_eq!(deletes(&db).await, 2);

    let many = ids(1_000..2_200);
    put_rows(&db, relay, &many).await;
    put_rows(&db, b, &many).await;
    let mut named: Vec<EventId> = many.iter().rev().copied().collect();
    named.extend_from_slice(&many);
    assert_eq!(collect.unwant(relay, &named).await.unwrap(), 1_200);
    assert_eq!(deletes(&db).await, 2 + 3);
    let mut left: Vec<wanted::Key> = many.iter().map(|&i| k(i, b)).collect();
    left.extend([k(x, b), k(y, relay)]);
    left.sort_unstable();
    assert_eq!(keys(&db).await, left);

    let e = collect
        .unwant(RelayId(u32::MAX), &[x, y])
        .await
        .unwrap_err();
    assert!(matches!(e, Error::NoRelay { relay: u32::MAX }), "{e}");
    assert_eq!(keys(&db).await, left);
    assert_eq!(deletes(&db).await, 2 + 3);
}

// Property: a call sends at most 500 keys in a statement, in id order whatever the order of the call, and commits each
// statement alone: 1,200 ids named in reverse order, with a row trigger that refuses the delete of the 1,101st id in
// id order, fail the call; the rows of the 1,000 lowest ids (the first two statements) are gone and the 200 highest
// (the third) stay; the same call again deletes those 200. An empty list deletes nothing and sends no statement: it
// returns 0 while a statement trigger refuses every DELETE of the table, which a list of one id meets. A list of
// 1,000,000 ids, the cap of a relay, of which 1,000 have a row, deletes those 1,000 and no row of another relay, in
// 2,000 statements, counted by a trigger of the test.
// Source of truth: docs/spec/flow.md#wanted-delete (statements of 500 keys, each in key order), #1923, Design (no
// transaction over two statements; a call again deletes what is left), and the rows by SQL.
#[tokio::test]
async fn unwant_statements_empty_and_huge() {
    let db = TempDb::postgres_only().await;
    let r = relays(&db, 2).await;
    let (relay, b) = (r[0], r[1]);
    let collect = db.store_as("collect").await;
    let pg = db.postgres();

    let all = ids(0..1_200);
    put_rows(&db, relay, &all).await;
    let refused: String = id(1_100)
        .0
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    pg.batch_execute(&format!(
        "CREATE FUNCTION refuse_one() RETURNS trigger LANGUAGE plpgsql AS \
         $$BEGIN IF OLD.id = '\\x{refused}'::bytea THEN RAISE EXCEPTION 'delete refused by the test'; END IF; \
         RETURN OLD; END$$; \
         CREATE TRIGGER refuse_one BEFORE DELETE ON wanted FOR EACH ROW EXECUTE FUNCTION refuse_one()"
    ))
    .await
    .unwrap();
    let named: Vec<EventId> = all.iter().rev().copied().collect();
    let e = collect.unwant(relay, &named).await.unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    let third: Vec<wanted::Key> = ids(1_000..1_200).into_iter().map(|i| k(i, relay)).collect();
    assert_eq!(keys(&db).await, third);
    pg.batch_execute("DROP TRIGGER refuse_one ON wanted")
        .await
        .unwrap();
    assert_eq!(collect.unwant(relay, &named).await.unwrap(), 200);
    assert_eq!(keys(&db).await, []);

    put_rows(&db, relay, &ids(0..3)).await;
    pg.batch_execute(
        "CREATE FUNCTION refuse_all() RETURNS trigger LANGUAGE plpgsql AS \
         $$BEGIN RAISE EXCEPTION 'delete refused by the test'; END$$; \
         CREATE TRIGGER refuse_all BEFORE DELETE ON wanted FOR EACH STATEMENT EXECUTE FUNCTION refuse_all()",
    )
    .await
    .unwrap();
    assert_eq!(collect.unwant(relay, &[]).await.unwrap(), 0);
    let e = collect.unwant(relay, &[id(9)]).await.unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }), "{e}");
    pg.batch_execute("DROP TRIGGER refuse_all ON wanted")
        .await
        .unwrap();
    assert_eq!(keys(&db).await.len(), 3);

    pg.execute("DELETE FROM wanted", &[]).await.unwrap();
    let held: Vec<EventId> = (0..1_000).map(|n| id(n * 1_000)).collect();
    put_rows(&db, relay, &held).await;
    put_rows(&db, b, &held).await;
    count_deletes(&db).await;
    assert_eq!(
        collect.unwant(relay, &ids(0..1_000_000)).await.unwrap(),
        1_000
    );
    assert_eq!(deletes(&db).await, 2_000);
    let kept: Vec<wanted::Key> = held.iter().map(|&i| k(i, b)).collect();
    assert_eq!(keys(&db).await, kept);
}

// Property: a call stopped between two statements keeps the statements that committed, and the same call again
// deletes the rest, each row once. The test holds the first key of the second statement, so the call waits there.
// A drop of the call (its task ends): the statement already sent runs to its end in the backend, before the next
// statement of the same store, so the call again deletes only the 200 rows of the third statement. A kill of the
// process (its connection ends, and the database takes no new one meanwhile, so the store cannot send the statement
// again): the rows of the first statement (the 500 lowest ids) are gone and the other 700 stay; the call again of a new
// store deletes those 700. No row of another relay goes. Source of truth: #1923, Design (no transaction over two
// statements; a call again deletes what is left), docs/spec/flow.md#wanted-delete (500 keys a statement), and the rows
// by SQL.
#[tokio::test]
async fn unwant_stopped_between_statements() {
    let db = TempDb::postgres_only().await;
    let r = relays(&db, 2).await;
    let (relay, b) = (r[0], r[1]);
    let all = ids(0..1_200);
    put_rows(&db, b, &all).await;
    let others: Vec<wanted::Key> = all.iter().map(|&i| k(i, b)).collect();
    let pg = db.postgres();
    let hold = async || {
        pg.batch_execute("BEGIN").await.unwrap();
        pg.execute(
            "SELECT 1 FROM wanted WHERE id = $1 AND relay = $2 FOR UPDATE",
            &[&&id(500).0[..], &key(relay)],
        )
        .await
        .unwrap();
    };

    put_rows(&db, relay, &all).await;
    let stopped = db.store_as("collect").await;
    hold().await;
    {
        let mut call = pin!(stopped.unwant(relay, &all));
        until_blocked(&db, &mut call).await;
    }
    pg.batch_execute("COMMIT").await.unwrap();
    assert_eq!(stopped.unwant(relay, &all).await.unwrap(), 200);
    assert_eq!(keys(&db).await, others);

    put_rows(&db, relay, &all).await;
    hold().await;
    {
        let killed = db.store_as("collect").await;
        let mut call = pin!(killed.unwant(relay, &all));
        let pid = until_blocked(&db, &mut call).await;
        db.allow_connections(false).await;
        end_backend(&db, pid).await;
        assert!(call.await.is_err());
        db.allow_connections(true).await;
    }
    pg.batch_execute("ROLLBACK").await.unwrap();
    let mut left: Vec<wanted::Key> = ids(500..1_200).into_iter().map(|i| k(i, relay)).collect();
    left.extend_from_slice(&others);
    left.sort_unstable();
    assert_eq!(keys(&db).await, left);
    let restarted = db.store_as("collect").await;
    assert_eq!(restarted.unwant(relay, &all).await.unwrap(), 700);
    assert_eq!(keys(&db).await, others);
}

// Property: a statement that PostgreSQL ends with a deadlock (40P01) runs again, 3 runs in all: after 2 such ends the
// third run deletes each row once and the call returns `Ok`; a third such end is the error of the call, and the rows
// stay. Any other error ends the call at its first run. A statement trigger of the test ends the first runs with the
// code that the test chose, and a sequence, which no rollback takes back, counts the runs. Source of truth: the runs
// counted by the sequence, the rows by SQL, and the rule of the door: PostgreSQL rolls a statement ended by 40P01 back
// whole, so a run again deletes each row once.
#[tokio::test]
async fn unwant_deadlock_runs_again() {
    let db = TempDb::postgres_only().await;
    let relay = relays(&db, 1).await[0];
    let collect = db.store_as("collect").await;
    let pg = db.postgres();
    pg.batch_execute(
        "CREATE SEQUENCE runs; CREATE TABLE ends (n bigint NOT NULL, code text NOT NULL); \
         CREATE FUNCTION end_run() RETURNS trigger LANGUAGE plpgsql AS \
         $$DECLARE e ends; BEGIN SELECT * INTO e FROM ends; \
         IF nextval('runs') <= e.n THEN RAISE EXCEPTION 'ended by the test' USING ERRCODE = e.code; END IF; \
         RETURN NULL; END$$; \
         CREATE TRIGGER end_run BEFORE DELETE ON wanted FOR EACH STATEMENT EXECUTE FUNCTION end_run()",
    )
    .await
    .unwrap();
    // (ends, their code) -> (the result of the call, the runs)
    let case = async |ends: i64, code: &str| {
        pg.execute("DELETE FROM ends", &[]).await.unwrap();
        pg.execute("INSERT INTO ends VALUES ($1, $2)", &[&ends, &code])
            .await
            .unwrap();
        pg.batch_execute("ALTER SEQUENCE runs RESTART")
            .await
            .unwrap();
        put_rows(&db, relay, &ids(0..3)).await;
        let result = collect.unwant(relay, &ids(0..3)).await;
        let row = pg
            .query_one("SELECT last_value, is_called FROM runs", &[])
            .await
            .unwrap();
        let runs: i64 = if row.get(1) { row.get(0) } else { 0 };
        (result, runs)
    };

    let (result, runs) = case(0, "40P01").await;
    assert_eq!((result.unwrap(), runs), (3, 1));
    let (result, runs) = case(2, "40P01").await;
    assert_eq!((result.unwrap(), runs), (3, 3));
    assert_eq!(keys(&db).await, []);
    let (result, runs) = case(3, "40P01").await;
    let e = result.unwrap_err();
    assert!(deadlock(&e), "{e}");
    assert_eq!(runs, 3);
    assert_eq!(keys(&db).await.len(), 3);
    pg.execute("DELETE FROM wanted WHERE relay = $1", &[&key(relay)])
        .await
        .unwrap();
    let (result, runs) = case(3, "P0001").await;
    let e = result.unwrap_err();
    assert!(matches!(e, Error::Postgres { .. }) && !deadlock(&e), "{e}");
    assert_eq!(runs, 1);
    assert_eq!(keys(&db).await.len(), 3);
}

/// Whether `e` is the end of a statement by the deadlock check of PostgreSQL.
fn deadlock(e: &Error) -> bool {
    matches!(e, Error::Postgres { source, .. }
        if source.code() == Some(&tokio_postgres::error::SqlState::T_R_DEADLOCK_DETECTED))
}

// Property: the delete of a failed session, raced by the next session of its relay and by an epoch transaction on the
// same keys, loses no row that the next session wrote and leaves no row of the failed session. A `want` of a key while
// the call's statement holds its row waits for it and then writes its own row, with its own time. An epoch
// transaction that deletes a key of the call first: the call waits for it and deletes the key only when the epoch
// rolled back, so each row counts once, in the epoch or in the call. An epoch transaction that holds a key of the call
// and then deletes a lower one while the call's statement holds it: PostgreSQL ends one of the two (40P01), or none
// when the statement takes the keys in another order; the call runs an ended statement again and returns `Ok`
// whichever it is, no row of the failed session is left, and each row counted once. The row of another relay with the
// same id stays.
// Source of truth: the rows by SQL, the key (id, relay) of docs/spec/data.md#postgresql,
// docs/spec/collect.md#spot-checks (a failed session's `wanted` rows are deleted), and #1923, Design (a call again
// deletes what is left).
#[tokio::test]
async fn unwant_races_want_and_the_epoch() {
    let db = TempDb::postgres_only().await;
    let r = relays(&db, 2).await;
    let (relay, b) = (r[0], r[1]);
    let (failed, next) = (db.store_as("collect").await, db.store_as("collect").await);
    let pg = db.postgres();

    // The next session wants id 1 while the call's statement holds its row: the test holds id 3, the last key.
    put_rows(&db, relay, &ids(0..4)).await;
    put_rows(&db, b, &[id(1)]).await;
    pg.batch_execute("BEGIN").await.unwrap();
    pg.execute(
        "SELECT 1 FROM wanted WHERE id = $1 AND relay = $2 FOR UPDATE",
        &[&&id(3).0[..], &key(relay)],
    )
    .await
    .unwrap();
    let named = ids(0..4);
    let mut call = pin!(failed.unwant(relay, &named));
    until_blocked(&db, &mut call).await;
    let again = [id(1)];
    let mut want = pin!(next.want(relay, t(DAY_START + 60), &again));
    until_waiting(&db, 2, &mut call, &mut want).await;
    pg.batch_execute("COMMIT").await.unwrap();
    let (call, want) = tokio::join!(call, want);
    assert_eq!((call.unwrap(), want.unwrap()), (4, 1));
    assert_eq!(
        wanted_by_key(&db).await,
        BTreeMap::from([
            (k(id(1), relay), (t(DAY_START + 60), 0)),
            (k(id(1), b), (t(DAY_START), 0)),
        ])
    );

    // An epoch transaction deletes id 1 of the relay first, and commits or rolls back.
    for commit in [true, false] {
        pg.execute("DELETE FROM wanted WHERE relay = $1", &[&key(relay)])
            .await
            .unwrap();
        put_rows(&db, relay, &ids(0..3)).await;
        pg.batch_execute("BEGIN").await.unwrap();
        assert_eq!(wanted::delete_in(pg, &[k(id(1), relay)]).await.unwrap(), 1);
        let named = ids(0..3);
        let mut call = pin!(failed.unwant(relay, &named));
        until_blocked(&db, &mut call).await;
        pg.batch_execute(if commit { "COMMIT" } else { "ROLLBACK" })
            .await
            .unwrap();
        assert_eq!(call.await.unwrap(), if commit { 2 } else { 3 });
        assert_eq!(keys(&db).await, [k(id(1), b)]);
    }

    // An epoch transaction holds id 2 and then deletes id 1, which the call's statement holds while it waits on id 2.
    put_rows(&db, relay, &ids(1..3)).await;
    pg.batch_execute("BEGIN").await.unwrap();
    assert_eq!(wanted::delete_in(pg, &[k(id(2), relay)]).await.unwrap(), 1);
    let named = ids(1..3);
    let mut call = pin!(failed.unwant(relay, &named));
    until_blocked(&db, &mut call).await;
    // The epoch's delete alone is awaited: PostgreSQL breaks a deadlock in the backends, and the end of the call's
    // statement waits in its future until the test polls it again, after the epoch transaction ended.
    let one = [k(id(1), relay)];
    // (rows of the call, rows of the epoch)
    let counted = match wanted::delete_in(pg, &one).await {
        Ok(n) => {
            pg.batch_execute("COMMIT").await.unwrap();
            (call.await.unwrap(), 1 + n)
        }
        Err(e) => {
            assert!(deadlock(&e), "{e}");
            pg.batch_execute("ROLLBACK").await.unwrap();
            (call.await.unwrap(), 0)
        }
    };
    assert_eq!(counted.0 + counted.1, 2, "{counted:?}");
    assert_eq!(keys(&db).await, [k(id(1), b)]);
}

// Property: the SQL user `reader` has no way to the door: PostgreSQL has one role, `bigbrotr`, and none for a reader of
// SQL, so a store as the reader of the test in ClickHouse and as `reader` in PostgreSQL, with the password of the
// engine URL, gets no PostgreSQL connection (a refused login, SQLSTATE class 28), and no row goes. This checks the
// login, not the door: the door itself has no grant to check. The store of collect deletes the same rows. Source of
// truth: docs/spec/code.md#isolation ("PostgreSQL has one role"), docs/spec/data.md, "Who can know the token"
// ("PostgreSQL has no user for a reader of SQL"), and the rows by SQL.
#[tokio::test]
async fn unwant_refused_to_the_reader() {
    let db = TempDb::new().await;
    let relay = relays(&db, 1).await[0];
    put_rows(&db, relay, &ids(0..3)).await;
    let url = db.postgres_url();
    let sep = if url.contains("://") { '&' } else { ' ' };
    let Err(e) = Store::connect(
        &ch_url(&db, Some(&db.reader().await)),
        &format!("{url}{sep}user=reader"),
    )
    .await
    else {
        panic!("a store as reader got a PostgreSQL connection");
    };
    assert!(
        matches!(&e, Error::Postgres { source, .. }
            if source.code().is_some_and(|c| c.code().starts_with("28"))),
        "{e}"
    );
    assert_eq!(keys(&db).await.len(), 3);
    let collect = db.store_as("collect").await;
    assert_eq!(collect.unwant(relay, &ids(0..3)).await.unwrap(), 3);
    assert_eq!(keys(&db).await, []);
}

// Property: whether a collect holds the collect lock of this database: false with none, also while a collect holds
// the lock of another database and while another key is held; true while another connection holds it; false after
// that connection ends. Source of truth: the holder taken and dropped here, and a blocking `pg_advisory_lock` of the
// test's own connection, which returns only once the lock is free.
#[tokio::test]
async fn collect_locked_follows_the_holder() {
    const KEY: i64 = 0x6262636f6c6c6563;
    let db = TempDb::postgres_only().await;
    let elsewhere = TempDb::postgres_only().await;
    let reader = db.store_as("collect").await;
    assert!(!reader.collect_locked().await.unwrap());

    let _other_db = elsewhere.store().collect_lock().await.unwrap();
    db.postgres()
        .execute("SELECT pg_advisory_lock($1)", &[&(KEY + 1)])
        .await
        .unwrap();
    assert!(!reader.collect_locked().await.unwrap());

    let lock = db.store().collect_lock().await.unwrap();
    assert!(reader.collect_locked().await.unwrap());
    drop(lock);
    db.postgres()
        .execute("SELECT pg_advisory_lock($1)", &[&KEY])
        .await
        .unwrap();
    db.postgres()
        .execute("SELECT pg_advisory_unlock($1)", &[&KEY])
        .await
        .unwrap();
    assert!(!reader.collect_locked().await.unwrap());
}

/// The PostgreSQL URL of this database with `application_name` = `name`: a test counts the backends of one store.
fn pg_url_as(db: &TempDb, name: &str) -> String {
    let pg = std::env::var("BB_TEST_POSTGRES")
        .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned());
    format!(
        "{}/{}?application_name={name}",
        pg.rsplit_once('/').unwrap().0,
        db.name()
    )
}

/// The ClickHouse URL of this database as `TempDb::user(user)` (the password of the engine URL), or as the admin user
/// of the engine URL.
fn ch_url(db: &TempDb, user: Option<&str>) -> String {
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".to_owned());
    let (scheme, rest) = ch.trim_end_matches('/').split_once("://").unwrap();
    let (userinfo, host) = rest.rsplit_once('@').unwrap();
    let (admin, password) = userinfo.split_once(':').unwrap();
    format!(
        "{scheme}://{}:{password}@{host}/{}",
        user.map_or_else(|| admin.to_owned(), |user| db.user(user)),
        db.name()
    )
}

/// Ends every backend of the test database but the test's own, and returns the time of PostgreSQL before the end.
async fn end_backends(db: &TempDb) -> SystemTime {
    let at = db
        .postgres()
        .query_one("SELECT clock_timestamp()", &[])
        .await
        .unwrap()
        .get(0);
    let ended: i64 = db
        .postgres()
        .query_one(
            "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid()",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(ended > 0, "no backend to end");
    at
}

/// The backends of the connections named `name` that started after `at`.
async fn opened_since(db: &TempDb, name: &str, at: SystemTime) -> i64 {
    db.postgres()
        .query_one(
            "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() \
             AND application_name = $1 AND backend_start > $2",
            &[&name, &at],
        )
        .await
        .unwrap()
        .get(0)
}

/// The connections of `relay` taken since `DAY_START`, from the time at which all are back, and its `conns_day`, by SQL.
async fn conns(db: &TempDb, relay: RelayId) -> (i16, i32) {
    let r = db
        .postgres()
        .query_one(
            "SELECT round(extract(epoch FROM conns_full - $2) / 300)::smallint, conns_day \
             FROM relay_status WHERE relay = $1",
            &[&key(relay), &t(DAY_START)],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1))
}

/// The `at` of the governor row, by SQL; `None` with no row.
async fn governor_at(db: &TempDb) -> Option<SystemTime> {
    db.postgres()
        .query_opt("SELECT at FROM governor", &[])
        .await
        .unwrap()
        .map(|r| r.get(0))
}

/// Runs `governor` on `store` for one tick at `at`, then the clock ends.
async fn tick(store: &Store, governor: &mut Governor, at: SystemTime) {
    let (tx, rx) = mpsc::channel(1);
    tx.send(at).await.unwrap();
    drop(tx);
    gov::run(store, governor, rx).await;
}

// Property: after the end of every backend of the store of collect and of a `Coordination` (pg_terminate_backend),
// the next call of each public read and write succeeds, on a new connection that it opened, with the value that the
// connection of the test reads; a count and a failed fetch count once. A governor on its own store writes no row while
// the database takes no new connection, and writes its row at the first tick after it takes them again. Source of
// truth: `pg_stat_activity` (the backends of each `application_name` that started after the end), the rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reopens_after_terminate() {
    let db = TempDb::new().await;
    let store = db.store_on("collect", &pg_url_as(&db, "store")).await;
    let mut c = Coordination::connect(&pg_url_as(&db, "coordination"))
        .await
        .unwrap();
    let url = canonical("wss://reopen.example.com/a").unwrap();
    let a = db.store().relay_id(&url, "operator").await.unwrap();
    let at = t(DAY_START);

    // The store: each call after an end of every backend.
    let since = end_backends(&db).await;
    assert_eq!(store.relay_id(&url, "operator").await.unwrap(), a);
    assert_eq!(opened_since(&db, "store", since).await, 1);
    end_backends(&db).await;
    assert_eq!(store.cursor(a).await.unwrap(), None);
    end_backends(&db).await;
    assert_eq!(store.w_ms().await.unwrap(), None);
    end_backends(&db).await;
    assert_eq!(store.want(a, at, &ids(0..3)).await.unwrap(), 3);
    end_backends(&db).await;
    assert_eq!(
        store.relays().await.unwrap(),
        db.store().relays().await.unwrap()
    );
    let probe = Probe {
        class: None,
        probed_at: Some(at),
        auth_required: Some(false),
        broad_filters_refused: None,
        history_filter: None,
    };
    end_backends(&db).await;
    store.write_probe(a, at, &probe).await.unwrap();
    end_backends(&db).await;
    assert_eq!(store.probes(&[a]).await.unwrap()[0].probe, probe);
    end_backends(&db).await;
    assert_eq!(store.wanted(a, &ids(0..3)).await.unwrap().len(), 3);
    end_backends(&db).await;
    assert_eq!(store.wanted_after(None, 2).await.unwrap().len(), 2);
    end_backends(&db).await;
    assert_eq!(store.announcers(&ids(0..3)).await.unwrap().len(), 3);
    end_backends(&db).await;
    assert_eq!(store.fetch_failed(&[id(0)], &[]).await.unwrap(), []);
    assert_eq!(
        rows(&db, a).await[&id(0).0],
        (at, 1),
        "one failed fetch counts once"
    );
    end_backends(&db).await;
    assert!(!store.collect_locked().await.unwrap());
    end_backends(&db).await;
    assert_eq!(store.chain_inserts_running().await.unwrap(), 0);

    // The coordination: each call after an end of every backend.
    let since = end_backends(&db).await;
    let snapshot = c.snapshot(10).await.unwrap();
    assert_eq!(opened_since(&db, "coordination", since).await, 1);
    assert_eq!(
        (
            snapshot.governor,
            snapshot.epochs.len(),
            snapshot.marked_days.len(),
            snapshot.roles.len()
        ),
        (None, 0, 0, 0)
    );
    end_backends(&db).await;
    assert_eq!(c.relay_statuses().await.unwrap().len(), 1);
    end_backends(&db).await;
    assert!(matches!(c.relay(&url).await.unwrap(), RelayLookup::Row(_)));
    end_backends(&db).await;
    assert_eq!(c.w_ms().await.unwrap(), None);
    end_backends(&db).await;
    let ledger: Option<i32> = db
        .postgres()
        .query_one("SELECT max(version) FROM schema_migrations", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(c.postgres_ledger().await.unwrap().version, ledger);
    end_backends(&db).await;
    assert_eq!(c.pause_host(a, at, t(DAY_START + 60), 60).await.unwrap(), 1);
    end_backends(&db).await;
    let mut tick_a = Tick::new(key(a));
    tick_a.attempts = 7;
    assert_eq!(c.upsert_relay_status(at, &[tick_a]).await.unwrap(), 1);
    end_backends(&db).await;
    c.count_connection(a, at).await.unwrap();
    assert_eq!(conns(&db, a).await, (1, 1), "one count counts once");
    end_backends(&db).await;
    let census = RoleStatus {
        role: Role::Census,
        at,
        state: RoleState::Running,
        since: at,
        fields: serde_json::Map::new(),
    };
    c.upsert_role_status(&census).await.unwrap();
    end_backends(&db).await;
    assert_eq!(c.snapshot(10).await.unwrap().roles, [census]);

    // The governor: a row at the first tick, none while the database takes no new connection, a row at the first
    // tick after it takes them again.
    let pool = Pool::new(1 << 20, 1 << 30, 1 << 20);
    let (_ended, ended_rx) = watch::channel(ChainTimes::default());
    let (_running, running_rx) = watch::channel(None);
    let (_collect, collect_rx) = watch::channel(serde_json::Value::Null);
    let mut governor = Governor::new(
        pool.credit(),
        Limits {
            max: 1 << 30,
            disk_free_min: DiskFreeMin::Bytes(0),
            transfer_per_month: 0,
        },
        Received::default(),
        ended_rx,
        running_rx,
        collect_rx,
        StoreMetrics::default(),
    );
    let gov_store = Store::connect(&ch_url(&db, None), &pg_url_as(&db, "governor"))
        .await
        .unwrap();
    tick(&gov_store, &mut governor, t(DAY_START + 10)).await;
    assert_eq!(governor_at(&db).await, Some(t(DAY_START + 10)));
    db.allow_connections(false).await;
    end_backends(&db).await;
    tick(&gov_store, &mut governor, t(DAY_START + 20)).await;
    assert_eq!(governor_at(&db).await, Some(t(DAY_START + 10)));
    db.allow_connections(true).await;
    tick(&gov_store, &mut governor, t(DAY_START + 30)).await;
    assert_eq!(governor_at(&db).await, Some(t(DAY_START + 30)));
}

// Property: calls in flight on the connection of a store when its backend ends all succeed, and the store opens one
// new connection for all of them, 20 times: 32 reads and idempotent writes at once each time, the end among them.
// Source of truth: `pg_stat_activity` (the backends of the store that started after the end), the `wanted` rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_in_flight_share_one_new_connection() {
    let db = TempDb::postgres_only().await;
    let a = relays(&db, 1).await[0];
    let store = Arc::new(db.store_on("collect", &pg_url_as(&db, "race")).await);
    for round in 0..20_u32 {
        let mut calls = tokio::task::JoinSet::new();
        for i in 0..32_u32 {
            let store = Arc::clone(&store);
            calls.spawn(async move {
                if i % 2 == 0 {
                    store
                        .relays()
                        .await
                        .map(|r| u64::try_from(r.len()).unwrap())
                } else {
                    store.want(a, t(DAY_START), &[id(round * 32 + i)]).await
                }
            });
        }
        let since = end_backends(&db).await;
        while let Some(done) = calls.join_next().await {
            done.unwrap().unwrap();
        }
        // A call after the end: the store has opened its new connection, by a call in flight or by this one.
        assert!(!store.collect_locked().await.unwrap());
        assert_eq!(opened_since(&db, "race", since).await, 1, "round {round}");
    }
    assert_eq!(rows(&db, a).await.len(), 20 * 16);
}

/// What the proxy of a test does with a new connection and with the answers of PostgreSQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    /// Every byte passes both ways.
    Pass,
    /// The first statement whose text holds the marker passes, and its answer never comes back: once PostgreSQL has
    /// answered it whole (`ReadyForQuery`, after the commit), the proxy closes both sockets. Then `Pass` again.
    DropAnswer(&'static [u8]),
    /// Each new connection ends at once: a PostgreSQL that is stopped.
    Stopped,
    /// Each new connection is taken and never answered: a PostgreSQL that hangs.
    Hung,
}

/// A TCP proxy on 127.0.0.1 in front of the PostgreSQL of the tests, with the faults of `Fault`.
struct Proxy {
    port: u16,
    fault: Arc<Mutex<Fault>>,
    /// The connections taken under `Fault::Hung`.
    hung: Arc<AtomicUsize>,
    accept: tokio::task::JoinHandle<()>,
}

impl Proxy {
    async fn start() -> Proxy {
        let pg: tokio_postgres::Config = std::env::var("BB_TEST_POSTGRES")
            .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned())
            .parse()
            .unwrap();
        let tokio_postgres::config::Host::Tcp(host) = &pg.get_hosts()[0] else {
            panic!("BB_TEST_POSTGRES names no TCP host");
        };
        let target = (host.clone(), pg.get_ports()[0]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let fault = Arc::new(Mutex::new(Fault::Pass));
        let shared = Arc::clone(&fault);
        let hung = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&hung);
        let accept = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                let now = *shared.lock().unwrap();
                match now {
                    Fault::Stopped => drop(socket),
                    Fault::Hung => {
                        held.push(socket);
                        counted.fetch_add(1, Ordering::SeqCst);
                    }
                    Fault::Pass | Fault::DropAnswer(_) => {
                        tokio::spawn(pipe(socket, target.clone(), Arc::clone(&shared)));
                    }
                }
            }
        });
        Proxy {
            port,
            fault,
            hung,
            accept,
        }
    }

    fn set(&self, fault: Fault) {
        *self.fault.lock().unwrap() = fault;
    }

    fn fault(&self) -> Fault {
        *self.fault.lock().unwrap()
    }

    /// A libpq URL of this database through the proxy, with `extra` key-value pairs. No TLS: the proxy reads the
    /// messages of PostgreSQL.
    fn url(&self, db: &TempDb, extra: &str) -> String {
        let pg: tokio_postgres::Config = std::env::var("BB_TEST_POSTGRES")
            .unwrap_or_else(|_| "postgres://bigbrotr:bigbrotr@127.0.0.1:15432/postgres".to_owned())
            .parse()
            .unwrap();
        format!(
            "host=127.0.0.1 port={} user={} password={} dbname={} sslmode=disable {extra}",
            self.port,
            pg.get_user().unwrap(),
            String::from_utf8(pg.get_password().unwrap().to_vec()).unwrap(),
            db.name()
        )
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

/// Whether `bytes`, the next bytes of the messages of PostgreSQL (a type byte, then a length of 4 bytes that counts
/// itself), hold the end of a `ReadyForQuery` (type `Z`). `rest` keeps a message cut between two reads.
fn ready_for_query(rest: &mut Vec<u8>, bytes: &[u8]) -> bool {
    rest.extend_from_slice(bytes);
    let (mut at, mut ready) = (0, false);
    while rest.len() >= at + 5 {
        let len =
            usize::try_from(u32::from_be_bytes(rest[at + 1..at + 5].try_into().unwrap())).unwrap();
        if rest.len() < at + 1 + len {
            break;
        }
        ready |= rest[at] == b'Z';
        at += 1 + len;
    }
    rest.drain(..at);
    ready
}

/// One connection through the proxy. `cut`: 0 passes, 1 the statement of the marker was prepared, 2 its execution
/// went to PostgreSQL and its answer is held until it ends, then both sockets close.
async fn pipe(client: TcpStream, target: (String, u16), fault: Arc<Mutex<Fault>>) {
    let Ok(server) = TcpStream::connect(target).await else {
        return;
    };
    let (mut client_rx, mut client_tx) = client.into_split();
    let (mut server_rx, mut server_tx) = server.into_split();
    let cut = AtomicU8::new(0);
    let up = async {
        let mut buf = vec![0; 1 << 16];
        loop {
            let n = match client_rx.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            {
                let mut fault = fault.lock().unwrap();
                match (*fault, cut.load(Ordering::SeqCst)) {
                    (Fault::DropAnswer(marker), 0)
                        if buf[..n].windows(marker.len()).any(|w| w == marker) =>
                    {
                        cut.store(1, Ordering::SeqCst);
                    }
                    // tokio-postgres prepares the statement, waits for the answer, then sends its execution.
                    (Fault::DropAnswer(_), 1) => {
                        cut.store(2, Ordering::SeqCst);
                        *fault = Fault::Pass;
                    }
                    _ => {}
                }
            }
            if server_tx.write_all(&buf[..n]).await.is_err() {
                return;
            }
        }
    };
    let down = async {
        let (mut buf, mut rest) = (vec![0; 1 << 16], Vec::new());
        loop {
            let n = match server_rx.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            let ready = ready_for_query(&mut rest, &buf[..n]);
            if cut.load(Ordering::SeqCst) == 2 {
                if ready {
                    return;
                }
            } else if client_tx.write_all(&buf[..n]).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = up => {}
        () = down => {}
    }
}

/// A part of the text of each statement that counts in `relay_status`, and of no other statement of these tests: a
/// connection, the requests and refusals of a role, and those of the tick of collect.
const COUNT_CONNECTION: &[u8] = b"attempts, conns_full, day";
const COUNT_ASKED: &[u8] = b"attempts, day, requests_day";
const COUNT_TICK: &[u8] = b"revisit_reason, day, requests_day";

/// `requests_day` and the `429` refusals of `refusals_day` of the row of `relay`, by SQL.
async fn requests_refusals(db: &TempDb, relay: RelayId) -> (i32, i32) {
    let r = db
        .postgres()
        .query_one(
            "SELECT requests_day, coalesce((refusals_day ->> '429')::integer, 0) FROM relay_status WHERE relay = $1",
            &[&key(relay)],
        )
        .await
        .unwrap();
    (r.get(0), r.get(1))
}

// Property: a count whose answer is lost after PostgreSQL committed it is not sent again: the call returns its error,
// the row counted it once, and the next call counts on a new connection; so for each door that counts, a connection,
// the requests and refusals of a role, and those of the tick of collect. Source of truth: a TCP proxy between the
// `Coordination` and PostgreSQL that passes the count and closes both sockets once PostgreSQL has answered it whole
// (`ReadyForQuery`: committed), and the counts by SQL.
#[tokio::test]
async fn no_second_count() {
    let db = TempDb::postgres_only().await;
    let a = relays(&db, 1).await[0];
    let proxy = Proxy::start().await;
    let c = Coordination::connect(&proxy.url(&db, "")).await.unwrap();
    let lost = |e: Error| {
        assert!(matches!(e, Error::Postgres { .. }), "{e}");
        assert_eq!(
            proxy.fault(),
            Fault::Pass,
            "the count went through the proxy"
        );
    };
    c.count_connection(a, t(DAY_START)).await.unwrap();
    assert_eq!(conns(&db, a).await, (1, 1));
    proxy.set(Fault::DropAnswer(COUNT_CONNECTION));
    lost(c.count_connection(a, t(DAY_START + 1)).await.unwrap_err());
    assert_eq!(conns(&db, a).await, (2, 2), "the lost answer counted once");
    c.count_connection(a, t(DAY_START + 2)).await.unwrap();
    assert_eq!(conns(&db, a).await, (3, 3));

    // One request and one refusal at a time.
    let asked = |after_s: u64| {
        let (asks, at) = (Asks::default(), unix_ms(t(DAY_START + after_s)));
        asks.request(a, at);
        asks.refusal(a, at, Refusal::Http(429));
        asks.take()
    };
    c.add_asked(t(DAY_START + 3), &asked(3)).await.unwrap();
    proxy.set(Fault::DropAnswer(COUNT_ASKED));
    lost(c.add_asked(t(DAY_START + 4), &asked(4)).await.unwrap_err());
    assert_eq!(requests_refusals(&db, a).await, (2, 2), "counted once");
    c.add_asked(t(DAY_START + 5), &asked(5)).await.unwrap();
    assert_eq!(requests_refusals(&db, a).await, (3, 3));

    let tick = [Tick::new(key(a))];
    c.tick_relay_status(t(DAY_START + 6), &tick, &[], &asked(6))
        .await
        .unwrap();
    proxy.set(Fault::DropAnswer(COUNT_TICK));
    lost(
        c.tick_relay_status(t(DAY_START + 7), &tick, &[], &asked(7))
            .await
            .unwrap_err(),
    );
    assert_eq!(requests_refusals(&db, a).await, (5, 5), "counted once");
    c.tick_relay_status(t(DAY_START + 8), &tick, &[], &asked(8))
        .await
        .unwrap();
    assert_eq!(requests_refusals(&db, a).await, (6, 6));
    assert_eq!(
        conns(&db, a).await,
        (3, 3),
        "a request and a refusal are no connection"
    );
}

// Property: a store that opens its connection again never takes the collect lock again: the lock connection whose
// backend ended stays closed, and `collect_locked` reads false in the store and in another one. With PostgreSQL
// stopped, hung, or refusing new connections to the database, each call returns its error and none hangs: a hung
// server gives `Error::Timeout` of the connect timeout of the URL (1 s); once PostgreSQL takes connections, each
// call succeeds again. Source of truth: `pg_locks` (through `collect_locked` of another store, whose own tests check it
// against `pg_locks`), `pg_stat_activity`, and a TCP proxy that stops and hangs.
#[tokio::test]
async fn lock_never_taken_again_and_postgres_down() {
    let db = TempDb::postgres_only().await;
    let a = relays(&db, 1).await[0];
    let holder = db.store_on("collect", &pg_url_as(&db, "holder")).await;
    let lock = holder.collect_lock().await.unwrap();
    let other = db.store_as("collect").await;
    assert!(other.collect_locked().await.unwrap());
    let since = end_backends(&db).await;
    assert_eq!(holder.relays().await.unwrap().len(), 1);
    assert!(!holder.collect_locked().await.unwrap());
    assert!(!other.collect_locked().await.unwrap());
    assert_eq!(
        opened_since(&db, "holder", since).await,
        1,
        "the store, not the lock"
    );
    drop(lock);

    let proxy = Proxy::start().await;
    let url = proxy.url(&db, "connect_timeout=1");
    let store = db.store_on("collect", &url).await;
    let mut c = Coordination::connect(&url).await.unwrap();
    let at = t(DAY_START);
    proxy.set(Fault::Stopped);
    end_backends(&db).await;
    for hung in [false, true] {
        if hung {
            proxy.set(Fault::Hung);
        }
        let down = |e: Error| match e {
            Error::Timeout { after_s: 1, .. } if hung => {}
            Error::Postgres { .. } if !hung => {}
            e => panic!("hung {hung}: {e}"),
        };
        down(store.relays().await.unwrap_err());
        down(store.want(a, at, &ids(0..1)).await.unwrap_err());
        down(store.collect_locked().await.unwrap_err());
        down(c.snapshot(10).await.unwrap_err());
        down(c.count_connection(a, at).await.unwrap_err());
        down(c.pause_host(a, at, at, 60).await.unwrap_err());
    }

    // The database refuses new connections for a while, through a proxy that passes again.
    proxy.set(Fault::Pass);
    db.allow_connections(false).await;
    assert!(matches!(store.relays().await, Err(Error::Postgres { .. })));
    assert!(matches!(
        c.count_connection(a, at).await,
        Err(Error::Postgres { .. })
    ));
    db.allow_connections(true).await;
    assert_eq!(store.relays().await.unwrap().len(), 1);
    assert_eq!(store.want(a, at, &ids(0..1)).await.unwrap(), 1);
    c.snapshot(10).await.unwrap();
    c.count_connection(a, at).await.unwrap();
    assert_eq!(conns(&db, a).await, (1, 1), "only the count that succeeded");
}

// Property: with PostgreSQL hung, calls that wait at once for a new connection share one connect: each connection of
// the store and of the `Coordination` makes one connect attempt, whatever the number of calls, and each call returns
// the `Error::Timeout` of that connect, so no call waits for a connect timeout of each call before it. Then PostgreSQL
// answers again and each kind of call succeeds: a timeout counted earlier stops no later call. Race: 3 calls on each
// of the 3 connections at once on a multi-thread runtime: the shared, pipelined one of the store (`relays`), the one
// of its transactions (`fetch_failed`, one call at a time) and the one of the `Coordination` (`count_connection`, one
// call at a time). Source of truth: the connections that the proxy takes while it hangs; the elapsed time of each call
// is only in the message (a wall-clock assertion is not allowed in the gate).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hung_server_one_connect_for_the_calls_that_wait() {
    let db = TempDb::postgres_only().await;
    let a = relays(&db, 1).await[0];
    let proxy = Proxy::start().await;
    // Long enough that the 9 calls wait before the first connect ends, also on a loaded host.
    let url = proxy.url(&db, "connect_timeout=2");
    let store = Arc::new(db.store_on("collect", &url).await);
    let c = Arc::new(Coordination::connect(&url).await.unwrap());
    let at = t(DAY_START);
    proxy.set(Fault::Hung);
    end_backends(&db).await;
    let calls: Vec<_> = (0..9)
        .map(|i| {
            let (store, c) = (Arc::clone(&store), Arc::clone(&c));
            tokio::spawn(async move {
                let start = std::time::Instant::now();
                let e = match i % 3 {
                    0 => store.relays().await.map(drop).unwrap_err(),
                    1 => store
                        .fetch_failed(&[id(1)], &[])
                        .await
                        .map(drop)
                        .unwrap_err(),
                    _ => c.count_connection(a, at).await.unwrap_err(),
                };
                (i, e, start.elapsed())
            })
        })
        .collect();
    let mut took = Vec::new();
    for call in calls {
        let (i, e, elapsed) = call.await.unwrap();
        assert!(
            matches!(e, Error::Timeout { after_s: 2, .. }),
            "call {i}: {e}"
        );
        took.push(elapsed);
    }
    assert_eq!(
        proxy.hung.load(Ordering::SeqCst),
        3,
        "one connect of each connection; elapsed {took:?}"
    );

    proxy.set(Fault::Pass);
    assert_eq!(store.relays().await.unwrap().len(), 1);
    assert_eq!(store.fetch_failed(&[id(1)], &[]).await.unwrap(), []);
    c.count_connection(a, at).await.unwrap();
    assert_eq!(conns(&db, a).await, (1, 1), "only the count that succeeded");
}

// Property: an epoch transaction that does not commit within its limit confirms nothing and raises the limit of the
// next attempt from 5 s to 15 s, whichever stops it first: the writer's wait (`Timeout`) or PostgreSQL's
// `statement_timeout` (57014), both at the limit; the next attempt confirms the epoch once, and its commit keeps the
// limit at 15 s or more while the 5 s stays among the last times. A lock on `batch`, the row that the epoch writes
// first, holds the first attempt until the test ends the lock: past the limit, whatever the speed of the engine. Which
// timer reaches the writer first is a race of the two: both must give the same limit (the review of PR #1908 saw the
// server first in 1 of 10 runs; `writer::tests::commit_time_cases` holds that input). Source of truth: the `batch` rows
// read by SQL, the errors of `Writer::commit`, and docs/spec/flow.md#commit-limit (5 s, then 3 x the 5 s waited).
#[tokio::test]
async fn held_commit_raises_the_limit() {
    let db = TempDb::new().await;
    let m = StoreMetrics::default();
    let mut w = db.writer().await.with_metrics(m.clone());
    let mut epoch = bigbrotr_store::testkit::epoch(1);
    bigbrotr_store::testkit::seal(&mut epoch, 1_796_860_799_900, 1_796_860_499_900);
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE batch IN EXCLUSIVE MODE")
        .await
        .unwrap();
    match w.commit(&epoch).await {
        Err(Error::Timeout { at, after_s: 5 }) => assert_eq!(at, "epoch transaction"),
        Err(Error::Postgres { source, .. })
            if source.code() == Some(&tokio_postgres::error::SqlState::QUERY_CANCELED) => {}
        other => panic!("the held attempt: {other:?}"),
    }
    assert_eq!(limit_of(&m), 15.0);
    db.postgres().batch_execute("COMMIT").await.unwrap();
    let ack = w.commit(&epoch).await.unwrap();
    assert_eq!(ack.epoch, 1);
    let batch: i64 = db
        .postgres()
        .query_one("SELECT count(*) FROM batch", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(batch, 1, "the held attempt confirmed nothing");
    assert!(limit_of(&m) >= 15.0, "{}", limit_of(&m));
}

// Property: a limit that follows a committed time is one whole number of ms for both timers, rounded up: after a
// commit of 1.666999667 s the limit is 5.001 s (3 x it is 5.000999001 s), and a transaction held past it raises the
// limit to 3 x 5.001 s = 15.003 s, whichever timer stops it. Before the fix of the review of PR #1908 (round 2) the
// writer waited 5.000999001 s and PostgreSQL got 5,000 ms: when its 57014 reached the writer before the writer's
// limit, the attempt added no time and the limit stayed (the review lost the time in 6 of 20 runs, each with such a
// part of 0.71 ms or more); when the writer's wait ended first, the limit was 15.002997003 s. The committed time is
// given (`Writer::with_commit_times`): no wait makes it. A lock on `batch` holds the attempt until the test ends the
// lock. Source of truth: the arithmetic above, by hand, the error of `Writer::commit`, and
// docs/spec/flow.md#commit-limit.
#[tokio::test]
async fn held_commit_past_a_limit_rounded_up() {
    let db = TempDb::new().await;
    let m = StoreMetrics::default();
    let mut w = db
        .writer()
        .await
        .with_metrics(m.clone())
        .with_commit_times(&[Duration::from_nanos(1_666_999_667)]);
    let mut epoch = bigbrotr_store::testkit::epoch(1);
    bigbrotr_store::testkit::seal(&mut epoch, 1_796_860_799_900, 1_796_860_499_900);
    db.postgres()
        .batch_execute("BEGIN; LOCK TABLE batch IN EXCLUSIVE MODE")
        .await
        .unwrap();
    match w.commit(&epoch).await {
        Err(Error::Timeout { at, after_s: 5 }) => assert_eq!(at, "epoch transaction"),
        Err(Error::Postgres { source, .. })
            if source.code() == Some(&tokio_postgres::error::SqlState::QUERY_CANCELED) => {}
        other => panic!("the held attempt: {other:?}"),
    }
    assert_eq!(limit_of(&m), Duration::from_millis(15_003).as_secs_f64());
    db.postgres().batch_execute("COMMIT").await.unwrap();
    assert_eq!(w.commit(&epoch).await.unwrap().epoch, 1);
}

/// The limit of the epoch transaction of the live lane, as its writer shows it.
fn limit_of(m: &StoreMetrics) -> f64 {
    let live = LaneLabel::of(Lane::Live);
    m.epoch_commit_limit_seconds.get_or_create(&live).get()
}

// Property: the `governor` row carries the longer of the limits of the epoch transactions of the two lanes as
// `stages.store.commit_limit_ms`, the values that the writers set on the metrics that collect gives them too, and no
// such key while no transaction ran (0). Source of truth: the value set on the metric handle, the row read by SQL.
#[tokio::test]
async fn governor_row_carries_the_commit_limit() {
    let db = TempDb::new().await;
    let m = StoreMetrics::default();
    let pool = Pool::new(1_000_000, 1_000_000_000, 1_000_000);
    let (_ended, ended) = watch::channel(ChainTimes::default());
    let (_running, running) = watch::channel(None);
    let (_collect, collect) = watch::channel(serde_json::Value::Null);
    let mut g = Governor::new(
        pool.credit(),
        Limits {
            max: 1_000_000_000,
            disk_free_min: DiskFreeMin::Bytes(0),
            transfer_per_month: 0,
        },
        Received::default(),
        ended,
        running,
        collect,
        m.clone(),
    );
    let store_part = || async {
        let stages: String = db
            .postgres()
            .query_one("SELECT stages::text FROM governor", &[])
            .await
            .unwrap()
            .get(0);
        serde_json::from_str::<serde_json::Value>(&stages).unwrap()["store"].clone()
    };
    g.tick(db.store(), t(DAY_START)).await.unwrap();
    assert_eq!(store_part().await.get("commit_limit_ms"), None);
    let limit = |lane| {
        m.epoch_commit_limit_seconds
            .get_or_create_owned(&LaneLabel::of(lane))
    };
    limit(Lane::Bulk).set(21.042);
    limit(Lane::Live).set(5.0);
    g.tick(db.store(), t(DAY_START + 10)).await.unwrap();
    assert_eq!(store_part().await["commit_limit_ms"], 21_042);
}
