//! `Coordination`: the status rows read from PostgreSQL alone (docs/spec/flow.md#status, DECISIONS.md "The status
//! rows").
#![allow(clippy::unwrap_used, clippy::panic)]

use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::url::canonical;
use bigbrotr_store::Error;
use bigbrotr_store::coordination::{Coordination, RelayLookup, Snapshot};
use bigbrotr_store::pg::rows::batch::Batch;
use bigbrotr_store::pg::rows::governor::{self as row, Bulk, Governor, Guard, Live};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::pg::rows::relay_status::{self, Socket, Tick};
use bigbrotr_store::testkit::{self, TempDb};
use serde_json::json;

fn t(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(ms)
}

/// The governor row of version `v`: its time and the `at_ms` of its `collect` part are `v`, so a read names the write.
fn gov(v: u64) -> Governor {
    Governor {
        at: t(v),
        credit: 1 << 30,
        cap: 1 << 31,
        epoch_ms: 2000,
        live: Live::Reading,
        bulk: Bulk::MayStart,
        guard: Guard::None,
        p: Some(12.0),
        m: Some(0.25),
        l: Some(0.1),
        delayed: 0,
        rejected: 0,
        disk_free: 1 << 40,
        wanted: 3,
        reason: "start".to_owned(),
        stages: json!({"transfer": {"day": 20800}, "store": {"record_bytes": 7}, "collect": {"at_ms": v}}),
    }
}

/// Holds `table` on `lock` until `read` waits on it, drops `read` there, then frees the table: a read cancelled
/// between its statements, after the ones before the statement on `table` ran.
async fn cancel_blocked<F: Future>(
    read: F,
    table: &str,
    lock: &tokio_postgres::Client,
    watch: &tokio_postgres::Client,
) {
    lock.batch_execute(&format!(
        "BEGIN; LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"
    ))
    .await
    .unwrap();
    tokio::select! {
        biased;
        () = until_blocked(watch, table) => {}
        _ = read => panic!("a read of {table} ended under the lock"),
    }
    lock.batch_execute("COMMIT").await.unwrap();
}

/// After one round trip on `c`, which ends after any message that a cancelled read left queued, no backend of this
/// database is inside a transaction while idle: a cancelled read left none open.
async fn no_open_transaction(c: &Coordination, watch: &tokio_postgres::Client) {
    c.w_ms().await.unwrap();
    let open: Vec<String> = watch
        .query(
            "SELECT state FROM pg_stat_activity WHERE datname = current_database() \
             AND state LIKE 'idle in transaction%'",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(open, Vec::<String>::new(), "a transaction left open");
}

/// The `batch` rows of collect by SQL, the highest epoch first.
async fn batches(db: &TempDb) -> Vec<Batch> {
    db.postgres()
        .query(
            "SELECT epoch, w, ins, rows, chain_ms FROM batch WHERE writer = 'collect' ORDER BY epoch DESC",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| Batch {
            epoch: r.get(0),
            w: r.get(1),
            ins: r.get(2),
            rows: r.get(3),
            chain_ms: r.get(4),
        })
        .collect()
}

/// The highest `w` of collect by SQL, in Unix milliseconds.
async fn max_w(db: &TempDb) -> Option<i64> {
    db.postgres()
        .query_one(
            "SELECT (extract(epoch FROM max(w)) * 1000)::bigint FROM batch WHERE writer = 'collect'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

/// The URL of this database with every transaction read-only: a read through it that writes fails.
fn read_only_url(db: &TempDb) -> String {
    let url = db.postgres_url();
    if url.contains("://") {
        format!("{url}&options=-c%20default_transaction_read_only%3Don")
    } else {
        format!("{url} options='-c default_transaction_read_only=on'")
    }
}

/// A connection of its own to the database of `db`, outside the store.
async fn connect(url: &str) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

/// Every read of `c` equals the read through the store's connection, and the relay of `keys[i]` is
/// `wss://status{i}.example.com`.
async fn check(c: &mut Coordination, db: &TempDb, keys: &[i32]) {
    let pg = db.postgres();
    assert_eq!(
        c.snapshot(10).await.unwrap(),
        Snapshot {
            governor: row::read(pg).await.unwrap(),
            epochs: batches(db).await,
            marked_days: marked_day::list(pg).await.unwrap(),
        }
    );
    let listed = c.relay_statuses().await.unwrap();
    assert_eq!(listed, relay_status::list(pg).await.unwrap());
    assert_eq!(listed.len(), 2);
    for (i, l) in listed.iter().enumerate() {
        let read = relay_status::read(pg, keys[i]).await.unwrap().unwrap();
        assert_eq!(l.row, read);
        assert_eq!(l.url, format!("wss://status{i}.example.com"));
        let url = canonical(&l.url).unwrap();
        assert_eq!(
            c.relay(&url).await.unwrap(),
            RelayLookup::Row(Box::new(read))
        );
    }
    assert_eq!(c.w_ms().await.unwrap(), db.store().w_ms().await.unwrap());
    assert_eq!(c.w_ms().await.unwrap(), max_w(db).await);
}

// Property: `Coordination::connect` takes a PostgreSQL URL alone and gives each read equal to the read through the
// store's connection: the snapshot (governor row, newest epochs of collect, marked days), every relay status row with
// its URL and the row of one URL, and W; W stays the highest `w` by SQL. The ClickHouse database is dropped first, so
// no read can need it, and the session is read-only, so no read writes. A read cancelled in flight leaves no
// transaction open: each read is dropped while a statement of it waits on a table lock, the snapshot once at each of
// its three statements; then no backend of the database is idle in a transaction (`pg_stat_activity`), and the next
// snapshot sees a governor row written after the cancel. A read while
// the governor row is written again and again gives one whole row each time, never older than the last read. A URL
// that is not one is a usage error; a database that does not exist an engine error. Source of truth: the rows
// written here, read by SQL and by the row functions on the store's connection.
#[tokio::test]
async fn reads_equal_store() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let mut relays = Vec::new();
    for i in 0..3 {
        let url = canonical(&format!("wss://status{i}.example.com")).unwrap();
        relays.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    let keys: Vec<i32> = relays.iter().map(|r| i32::try_from(r.0).unwrap()).collect();
    let ticks = [
        Tick {
            socket: Socket::Connected,
            attempts: 2,
            invalid: Some(json!({"bad_sig": 1})),
            ..Tick::new(keys[0])
        },
        Tick::new(keys[1]),
    ];
    relay_status::upsert_changed(pg, t(1_000), &ticks)
        .await
        .unwrap();
    row::upsert(pg, &gov(1)).await.unwrap();
    marked_day::mark(pg, Locator::Tags, 20_796, t(2_000))
        .await
        .unwrap();
    let mut w = db.writer().await;
    for (n, w_ms) in [(1, 5_000), (2, 9_000)] {
        let mut e = testkit::epoch(n);
        testkit::seal(&mut e, 10_000, w_ms);
        w.commit(&e).await.unwrap();
    }
    drop(w);
    db.clickhouse()
        .query(&format!("DROP DATABASE {} SYNC", db.name()))
        .execute()
        .await
        .unwrap();

    let url = read_only_url(&db);
    let e = connect(&url)
        .await
        .batch_execute("CREATE TABLE written (x int)")
        .await
        .unwrap_err();
    assert_eq!(
        e.code(),
        Some(&tokio_postgres::error::SqlState::READ_ONLY_SQL_TRANSACTION)
    );
    let mut c = Coordination::connect(&url).await.unwrap();
    check(&mut c, &db, &keys).await;
    let s = c.snapshot(10).await.unwrap();
    assert_eq!(s.governor, Some(gov(1)));
    assert_eq!(s.epochs.len(), 2);
    assert_eq!(s.marked_days.len(), 1);
    assert_eq!(c.w_ms().await.unwrap(), Some(9_000));
    let status2 = canonical("wss://status2.example.com").unwrap();
    assert_eq!(c.relay(&status2).await.unwrap(), RelayLookup::NoRow);

    // Cancelled reads, each at a statement held by a lock, then a governor row that only a new snapshot can see.
    let lock = connect(&db.postgres_url()).await;
    let watch = connect(&db.postgres_url()).await;
    for (v, table) in (101..).zip(["governor", "batch", "marked_day"]) {
        cancel_blocked(c.snapshot(10), table, &lock, &watch).await;
        no_open_transaction(&c, &watch).await;
        row::upsert(pg, &gov(v)).await.unwrap();
        assert_eq!(c.snapshot(10).await.unwrap().governor, Some(gov(v)));
    }
    cancel_blocked(c.relay(&status2), "relay_status", &lock, &watch).await;
    no_open_transaction(&c, &watch).await;
    cancel_blocked(c.relay_statuses(), "relay_status", &lock, &watch).await;
    no_open_transaction(&c, &watch).await;
    check(&mut c, &db, &keys).await;

    // The governor row written again and again on the store's connection while `Coordination` reads it.
    let versions = 250;
    let done = std::cell::Cell::new(false);
    let write = async {
        for v in 200..=versions {
            row::upsert(pg, &gov(v)).await.unwrap();
        }
        done.set(true);
    };
    let read = async {
        let mut seen = Vec::new();
        while !done.get() {
            let r = c.snapshot(1).await.unwrap().governor.unwrap();
            let v = r.stages["collect"]["at_ms"].as_u64().unwrap();
            assert_eq!(r, gov(v), "one whole row");
            seen.push(v);
            tokio::task::yield_now().await;
        }
        seen
    };
    let ((), seen) = tokio::join!(write, read);
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    assert_eq!(c.snapshot(1).await.unwrap().governor, Some(gov(versions)));

    let e = Coordination::connect("http://user:password@clickhouse.invalid:8123/db")
        .await
        .err()
        .unwrap();
    assert!(matches!(e, Error::Url { .. }) && e.exit_code() == 2, "{e}");
    let gone = db.postgres_url().replace(db.name(), "t_0_no_such_database");
    let e = Coordination::connect(&gone).await.err().unwrap();
    assert!(
        matches!(e, Error::Postgres { .. }) && e.exit_code() == 1,
        "{e}"
    );
}

// Property: a read of one relay URL gives three answers: `NoRelay` when no `relay` row has the URL, `NoRow` for a
// relay that `Store::relay_id` registered and no tick has written a row for, and `Row` with the row once a tick wrote
// it. Hostile URLs: spellings that differ by case, a trailing slash or the default port find the same relay through
// the canonical form; another path or port is another URL, so `NoRelay`. A `relay_status` row of no relay cannot be
// written (the foreign key). Restricted: a read-only session. Source of truth: the rows written here and read by SQL.
#[tokio::test]
async fn relay_lookup_three_answers() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let c = Coordination::connect(&read_only_url(&db)).await.unwrap();
    let id = db
        .store()
        .relay_id(&canonical("wss://Lookup.Example.com/").unwrap(), "operator")
        .await
        .unwrap();
    let id = i32::try_from(id.0).unwrap();
    let stored: String = pg
        .query_one("SELECT url FROM relay WHERE id = $1", &[&id])
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, "wss://lookup.example.com");
    let found = [
        "wss://lookup.example.com",
        "WSS://LOOKUP.EXAMPLE.COM",
        "wss://lookup.example.com/",
        "wss://lookup.example.com:443",
        " wss://Lookup.example.com/? ",
    ];
    let missing = [
        "wss://nowhere.example.com",
        "wss://lookup.example.com/x",
        "wss://lookup.example.com:444",
        "ws://lookup.example.com",
    ];
    for u in found {
        let u = canonical(u).unwrap();
        assert_eq!(u.as_str(), stored);
        assert_eq!(c.relay(&u).await.unwrap(), RelayLookup::NoRow, "{u}");
    }
    for u in missing {
        let u = canonical(u).unwrap();
        assert_eq!(c.relay(&u).await.unwrap(), RelayLookup::NoRelay, "{u}");
    }

    let tick = Tick {
        socket: Socket::Backoff,
        attempts: 7,
        last_error: Some("refused".to_owned()),
        ..Tick::new(id)
    };
    relay_status::upsert_changed(pg, t(5_000), std::slice::from_ref(&tick))
        .await
        .unwrap();
    let read = relay_status::read(pg, id).await.unwrap().unwrap();
    assert_eq!(read.tick, tick);
    for u in found {
        let got = c.relay(&canonical(u).unwrap()).await.unwrap();
        assert_eq!(got, RelayLookup::Row(Box::new(read.clone())), "{u}");
    }
    for u in missing {
        let got = c.relay(&canonical(u).unwrap()).await.unwrap();
        assert_eq!(got, RelayLookup::NoRelay, "{u}");
    }

    let max: i32 = pg
        .query_one("SELECT max(id) FROM relay", &[])
        .await
        .unwrap()
        .get(0);
    let e = relay_status::upsert_changed(pg, t(6_000), &[Tick::new(max + 1)])
        .await
        .unwrap_err();
    let Error::Postgres { source, .. } = &e else {
        panic!("{e}")
    };
    assert_eq!(
        source.code(),
        Some(&tokio_postgres::error::SqlState::FOREIGN_KEY_VIOLATION)
    );
}

/// Commits state `v` in one transaction on `pg`, as one tick of collect would: the governor row `gov(v)`, the `batch`
/// row of epoch `v` and the marked day `20_000 + v`. Under `hold`, the transaction first takes the `marked_day` table,
/// and the caller commits it.
async fn write_state(pg: &tokio_postgres::Client, v: u64, hold: bool) {
    pg.batch_execute("BEGIN").await.unwrap();
    if hold {
        pg.batch_execute("LOCK TABLE marked_day IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
    }
    row::upsert(pg, &gov(v)).await.unwrap();
    let epoch = i64::try_from(v).unwrap();
    pg.execute(
        "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
         VALUES ($1, 'collect', to_timestamp($1::bigint), 20000, 1, 1)",
        &[&epoch],
    )
    .await
    .unwrap();
    let day = 20_000 + i32::try_from(v).unwrap();
    marked_day::mark(pg, Locator::Tags, day, t(v))
        .await
        .unwrap();
    if !hold {
        pg.batch_execute("COMMIT").await.unwrap();
    }
}

/// The state number of a snapshot: the governor version, the newest epoch and the count of marked days, which are
/// one number when the three come from one committed state.
fn state(s: &Snapshot) -> (u64, u64, usize) {
    let g = s
        .governor
        .as_ref()
        .map_or(0, |g| g.stages["collect"]["at_ms"].as_u64().unwrap());
    let e = s
        .epochs
        .first()
        .map_or(0, |b| u64::try_from(b.epoch).unwrap());
    (g, e, s.marked_days.len())
}

/// Waits, without a clock, until a statement of this database waits on a lock of `table`.
async fn until_blocked(watch: &tokio_postgres::Client, table: &str) {
    loop {
        let n: i64 = watch
            .query_one(
                "SELECT count(*) FROM pg_locks WHERE NOT granted AND database = \
                   (SELECT oid FROM pg_database WHERE datname = current_database()) \
                 AND relation = $1::text::regclass",
                &[&table],
            )
            .await
            .unwrap()
            .get(0);
        if n > 0 {
            return;
        }
        tokio::task::yield_now().await;
    }
}

// Property: `snapshot` gives the governor row, the newest epochs and the marked days of one committed state. A
// writer commits state 2 between the statements of a read: it holds `marked_day` until the read waits on it, so the
// governor and epoch statements ran on state 1 and the marked-day statement runs after the commit. The snapshot
// gives state 1 whole; the same three row reads as separate statements give a mix, the governor of state 1 and the
// marked days of state 2, so the arrangement catches a read that is not one snapshot. Then 60 states committed while
// snapshots run: each snapshot is one state, never older than the one before. Source of truth: the state numbers
// written here, each in one transaction.
#[tokio::test]
async fn snapshot_is_one_state() {
    let db = TempDb::new().await;
    let url = read_only_url(&db);
    let writer = connect(&db.postgres_url()).await;
    let watch = connect(&db.postgres_url()).await;
    let mut c = Coordination::connect(&url).await.unwrap();
    assert_eq!(state(&c.snapshot(5).await.unwrap()), (0, 0, 0));
    write_state(&writer, 1, false).await;
    assert_eq!(state(&c.snapshot(5).await.unwrap()), (1, 1, 1));

    write_state(&writer, 2, true).await;
    let commit = async {
        until_blocked(&watch, "marked_day").await;
        writer.batch_execute("COMMIT").await.unwrap();
    };
    let (s, ()) = tokio::join!(c.snapshot(5), commit);
    let s = s.unwrap();
    assert_eq!(state(&s), (1, 1, 1));
    assert_eq!(s.governor, Some(gov(1)));
    assert_eq!(s.epochs.iter().map(|b| b.epoch).collect::<Vec<_>>(), [1]);
    assert_eq!(state(&c.snapshot(5).await.unwrap()), (2, 2, 2));

    // The control: three statements outside one transaction.
    let plain = connect(&url).await;
    write_state(&writer, 3, true).await;
    let separate = async {
        Snapshot {
            governor: row::read(&plain).await.unwrap(),
            epochs: bigbrotr_store::pg::rows::batch::newest(&plain, "collect", 5)
                .await
                .unwrap(),
            marked_days: marked_day::list(&plain).await.unwrap(),
        }
    };
    let commit = async {
        until_blocked(&watch, "marked_day").await;
        writer.batch_execute("COMMIT").await.unwrap();
    };
    let (mixed, ()) = tokio::join!(separate, commit);
    assert_eq!(state(&mixed), (2, 2, 3));

    let last = 63;
    let done = std::cell::Cell::new(false);
    let write = async {
        for v in 4..=last {
            write_state(&writer, v, false).await;
            tokio::task::yield_now().await;
        }
        done.set(true);
    };
    let read = async {
        let mut seen = Vec::new();
        while !done.get() {
            let (g, e, m) = state(&c.snapshot(1).await.unwrap());
            assert_eq!((e, u64::try_from(m).unwrap()), (g, g), "one state");
            seen.push(g);
            tokio::task::yield_now().await;
        }
        seen
    };
    let ((), seen) = tokio::join!(write, read);
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    assert_eq!(
        state(&c.snapshot(1).await.unwrap()),
        (last, last, usize::try_from(last).unwrap())
    );
}

// Property: `postgres_schema` is the highest `version` of the PostgreSQL ledger. After `migrate` it is the number of
// the last file of `migrations/postgres/`, read from that folder; rows written out of order give their highest
// number; with no ledger row it is `None`. Restricted: a read-only session. Source of truth: the file names of the
// folder and the ledger rows written here.
#[tokio::test]
async fn postgres_schema_is_the_last_file() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations/postgres");
    let last = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| {
            let name = e.unwrap().file_name().into_string().unwrap();
            let (number, rest) = name.split_once('_')?;
            rest.ends_with(".sql")
                .then(|| number.parse::<i32>().unwrap())
        })
        .max()
        .unwrap();
    assert!(last >= 5, "{last}");

    let db = TempDb::new().await;
    let pg = db.postgres();
    let c = Coordination::connect(&read_only_url(&db)).await.unwrap();
    assert_eq!(c.postgres_schema().await.unwrap(), Some(last));

    pg.batch_execute("DELETE FROM schema_migrations")
        .await
        .unwrap();
    assert_eq!(c.postgres_schema().await.unwrap(), None);
    pg.batch_execute(
        "INSERT INTO schema_migrations (version, name, sha256, applied) VALUES \
           (9, 'nine', repeat('0', 64), now()), (2, 'two', repeat('0', 64), now()), \
           (2147483647, 'max', repeat('0', 64), now())",
    )
    .await
    .unwrap();
    assert_eq!(c.postgres_schema().await.unwrap(), Some(i32::MAX));
    pg.batch_execute("DELETE FROM schema_migrations WHERE version = 2147483647")
        .await
        .unwrap();
    assert_eq!(c.postgres_schema().await.unwrap(), Some(9));
}

// Property: the newest epochs of collect come by epoch, the highest first, not by `w`: after a restart whose first
// epoch has W 0, `epochs(2)` gives that epoch, then the one before it, and W stays the highest `w`. `epochs(0)` gives
// none, a count above the rows gives them all, and a `batch` row of another writer is never one. Hostile rows: an
// epoch with every number at an end of its type and `w` in year 9999, then a higher epoch with `w` before 1970, read
// as stored. Source of truth: the rows by SQL and the rule of `pg::w_ms` ("the first epoch after a restart is sealed
// with W 0", docs/spec/collect.md, W).
#[tokio::test]
async fn epochs_newest_first() {
    let db = TempDb::new().await;
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    assert_eq!(c.snapshot(2).await.unwrap().epochs, []);
    assert_eq!(c.w_ms().await.unwrap(), None);
    let commit = |n: u64, w_ms: i64| {
        let db = &db;
        async move {
            let mut e = testkit::epoch(n);
            testkit::seal(&mut e, 1_796_860_799_900, w_ms);
            // A writer of its own: a restart between epochs.
            db.writer().await.commit(&e).await.unwrap();
        }
    };
    commit(1, 1_796_000_000_000).await;
    commit(2, 1_796_000_001_000).await;
    commit(3, 0).await;
    let rows = batches(&db).await;
    assert_eq!(rows.iter().map(|b| b.epoch).collect::<Vec<_>>(), [3, 2, 1]);
    let got = c.snapshot(2).await.unwrap().epochs;
    assert_eq!(got, rows[..2]);
    assert_eq!((got[0].epoch, got[0].w), (3, UNIX_EPOCH));
    assert_eq!(c.w_ms().await.unwrap(), Some(1_796_000_001_000));
    assert_eq!(c.snapshot(0).await.unwrap().epochs, []);
    assert_eq!(c.snapshot(u32::MAX).await.unwrap().epochs, rows);

    db.postgres()
        .batch_execute(
            "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) VALUES \
               (100, 'import:1', '2030-01-01 00:00:00+00', 1, 1, 1), \
               (4, 'collect', '9999-12-31 23:59:59.999+00', -2147483648, 9223372036854775807, 2147483647), \
               (5, 'collect', '1900-01-01 00:00:00+00', 2147483647, 0, 0)",
        )
        .await
        .unwrap();
    let rows = batches(&db).await;
    let got = c.snapshot(3).await.unwrap().epochs;
    assert_eq!(got, rows[..3]);
    assert_eq!(got.iter().map(|b| b.epoch).collect::<Vec<_>>(), [5, 4, 3]);
    assert_eq!(
        (got[1].ins, got[1].rows, got[1].chain_ms),
        (i32::MIN, i64::MAX, i32::MAX)
    );
    assert_eq!(got[0].w, UNIX_EPOCH - Duration::from_secs(2_208_988_800));
    assert_eq!(c.w_ms().await.unwrap(), Some(253_402_300_799_999));
    assert_eq!(c.w_ms().await.unwrap(), max_w(&db).await);
}
