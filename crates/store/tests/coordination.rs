//! `Coordination`: the status rows read from PostgreSQL alone (docs/spec/flow.md#status, DECISIONS.md "The status
//! rows").
#![allow(clippy::unwrap_used, clippy::panic)]

use std::future::Future;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::asks::Asks;
use bigbrotr_core::refusal::{RateWord, Refusal};
use bigbrotr_core::session::Status;
use bigbrotr_core::url::canonical;
use bigbrotr_core::{RelayId, Window, unix_ms};
use bigbrotr_store::Error;
use bigbrotr_store::coordination::{Coordination, RelayLookup, Snapshot};
use bigbrotr_store::migrations::SchemaLock;
use bigbrotr_store::ops::prune::{Waiting, statistics};
use bigbrotr_store::pg::rows::batch::Batch;
use bigbrotr_store::pg::rows::governor::{self as row, Bulk, Governor, Guard, Live};
use bigbrotr_store::pg::rows::job::{self, SyncRow};
use bigbrotr_store::pg::rows::marked_day::{self, Locator};
use bigbrotr_store::pg::rows::open_epoch::BodyWriter;
use bigbrotr_store::pg::rows::relay_status::{self, Socket, Tick};
use bigbrotr_store::pg::rows::role_status::{
    self, PRUNE_PAUSE, REMOVAL, Role, RoleStatus, Sessions, State,
};
use bigbrotr_store::pg::rows::seen;
use bigbrotr_store::testkit::{self, TempDb};
use bigbrotr_store::writer::{Lane, Lanes};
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
        stages: json!({"transfer": {"day": 20800}, "store": {"tables_bytes": 7}, "collect": {"at_ms": v}}),
    }
}

/// The row of `role` at its tick `v`: its heartbeat and its `round` field are `v`, so a read names the write.
fn role(role: Role, v: u64) -> RoleStatus {
    let mut fields = serde_json::Map::new();
    fields.insert("round".to_owned(), json!(v));
    RoleStatus {
        role,
        at: t(v),
        state: State::Running,
        since: t(1),
        fields,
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
            "SELECT epoch, w, ins, rows, chain_ms FROM batch WHERE writer = 'live' ORDER BY epoch DESC",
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
            "SELECT (extract(epoch FROM max(w)) * 1000)::bigint FROM batch WHERE writer = 'live'",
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
            roles: role_status::list(pg).await.unwrap(),
            sessions: Sessions::new(),
            open_epoch: Lanes::default(),
            seen: seen::read(pg).await.unwrap(),
            stored: seen::stored(pg).await.unwrap(),
            path: None,
        }
    );
    assert_eq!(
        c.role_statuses().await.unwrap(),
        role_status::list(pg).await.unwrap()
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
// store's connection: the snapshot (governor row, newest epochs of collect, marked days, role rows), every relay status
// row with its URL and the row of one URL, and W; W stays the highest `w` by SQL. The ClickHouse database is dropped
// first, so no read can need it, and the session is read-only, so no read writes. A read cancelled in flight leaves no
// transaction open: each read is dropped while a statement of it waits on a table lock, the snapshot once at each of
// its four statements; then no backend of the database is idle in a transaction (`pg_stat_activity`), and the next
// snapshot sees a governor row written after the cancel. A read while the governor row is written again and again
// gives one whole row each time, never older than the last read. A URL that is not one is a usage error; a database
// that does not exist an engine error. Source of truth: the rows written here, read by SQL and by the row functions on
// the store's connection.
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
    for r in [Role::Maintain, Role::Census] {
        role_status::upsert(pg, &role(r, 1)).await.unwrap();
    }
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
    assert_eq!(s.roles, [role(Role::Census, 1), role(Role::Maintain, 1)]);
    assert_eq!(c.w_ms().await.unwrap(), Some(9_000));
    let status2 = canonical("wss://status2.example.com").unwrap();
    assert_eq!(c.relay(&status2).await.unwrap(), RelayLookup::NoRow);

    // Cancelled reads, each at a statement held by a lock, then a governor row that only a new snapshot can see.
    let lock = connect(&db.postgres_url()).await;
    let watch = connect(&db.postgres_url()).await;
    for (v, table) in (101..).zip(["governor", "batch", "marked_day", "role_status"]) {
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
// the canonical form; another path or port is another URL, so `NoRelay`. The number of the relay gives its URL, and a
// number of no relay, of the pseudo relay of an import, or past the range of the column gives none. A `relay_status`
// row of no relay cannot be written (the foreign key). Restricted: a read-only session. Source of truth: the rows
// written here and read by SQL.
#[tokio::test]
async fn relay_lookup_three_answers() {
    let db = TempDb::postgres_only().await;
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

    let import: i32 = pg
        .query_one(
            "INSERT INTO relay (url, norm_version, network, state, state_at, discovered_at, discovered_source) \
             VALUES ('import:7', 1, 'import', 'active', now(), now(), 'import:7') RETURNING id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let number = |id: i32| RelayId(u32::try_from(id).unwrap());
    let of = c.relay_url(number(id)).await.unwrap().unwrap();
    assert_eq!(of.as_str(), stored);
    for none in [
        number(import),
        number(import + 1),
        RelayId(0),
        RelayId(u32::MAX),
    ] {
        assert_eq!(c.relay_url(none).await.unwrap(), None, "{none:?}");
    }

    let e = relay_status::upsert_changed(pg, t(6_000), &[Tick::new(import + 1)])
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

/// Commits state `v` in one transaction on `pg`, as one tick of collect and one of the census would: the governor row
/// `gov(v)`, the `batch` row of epoch `v`, the marked day `20_000 + v` and the census row `role(Census, v)`. With
/// `hold`, the transaction first takes that table, and the caller commits it.
async fn write_state(pg: &tokio_postgres::Client, v: u64, hold: Option<&str>) {
    pg.batch_execute("BEGIN").await.unwrap();
    if let Some(table) = hold {
        pg.batch_execute(&format!("LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE"))
            .await
            .unwrap();
    }
    row::upsert(pg, &gov(v)).await.unwrap();
    role_status::upsert(pg, &role(Role::Census, v))
        .await
        .unwrap();
    let epoch = i64::try_from(v).unwrap();
    pg.execute(
        "INSERT INTO batch (epoch, writer, w, ins, rows, chain_ms) \
         VALUES ($1, 'live', to_timestamp($1::bigint), 20000, 1, 1)",
        &[&epoch],
    )
    .await
    .unwrap();
    let day = 20_000 + i32::try_from(v).unwrap();
    marked_day::mark(pg, Locator::Tags, day, t(v))
        .await
        .unwrap();
    if hold.is_none() {
        pg.batch_execute("COMMIT").await.unwrap();
    }
}

/// The state number of a snapshot: the governor version, the newest epoch, the count of marked days and the tick of
/// the census row, which are one number when the four come from one committed state.
fn state(s: &Snapshot) -> (u64, u64, usize, u64) {
    let g = s
        .governor
        .as_ref()
        .map_or(0, |g| g.stages["collect"]["at_ms"].as_u64().unwrap());
    let e = s
        .epochs
        .first()
        .map_or(0, |b| u64::try_from(b.epoch).unwrap());
    let r = match s.roles.as_slice() {
        [] => 0,
        [census] => census.fields["round"].as_u64().unwrap(),
        more => panic!("one census row: {more:?}"),
    };
    (g, e, s.marked_days.len(), r)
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

// Property: `snapshot` gives the governor row, the newest epochs, the marked days and the role rows of one committed
// state. A writer commits the next state, a tick of collect and a tick of the census in one transaction, between the
// statements of a read: it holds a table until the read waits on it, so the statements before it ran on the state
// before. Held at `marked_day`, the marked-day and role statements run after the commit; held at `role_status`, only
// the role statement does. Each time the snapshot gives the state before whole, the governor row and the census row
// of the new tick in neither; the same four row reads as separate statements give a mix, so the arrangement catches a
// read that is not one snapshot. Then 60 states committed while snapshots run: each snapshot is one state, never older
// than the one before. Race: the commit inside a running read. Restricted: a read-only session. Source of truth: the
// state numbers written here, each in one transaction.
#[tokio::test]
async fn snapshot_is_one_state() {
    let db = TempDb::postgres_only().await;
    let url = read_only_url(&db);
    let writer = connect(&db.postgres_url()).await;
    let watch = connect(&db.postgres_url()).await;
    let mut c = Coordination::connect(&url).await.unwrap();
    assert_eq!(state(&c.snapshot(5).await.unwrap()), (0, 0, 0, 0));
    write_state(&writer, 1, None).await;
    assert_eq!(state(&c.snapshot(5).await.unwrap()), (1, 1, 1, 1));

    for (v, table) in [(2, "marked_day"), (3, "role_status")] {
        write_state(&writer, v, Some(table)).await;
        let commit = async {
            until_blocked(&watch, table).await;
            writer.batch_execute("COMMIT").await.unwrap();
        };
        let (s, ()) = tokio::join!(c.snapshot(5), commit);
        let s = s.unwrap();
        let before = v - 1;
        let n = usize::try_from(before).unwrap();
        assert_eq!(state(&s), (before, before, n, before), "held at {table}");
        assert_eq!(s.governor, Some(gov(before)));
        assert_eq!(s.roles, [role(Role::Census, before)]);
        let n = usize::try_from(v).unwrap();
        assert_eq!(state(&c.snapshot(5).await.unwrap()), (v, v, n, v));
    }

    // The control: four statements outside one transaction.
    let plain = connect(&url).await;
    for (v, table, mixed) in [
        (4, "marked_day", (3, 3, 4, 4)),
        (5, "role_status", (4, 4, 4, 5)),
    ] {
        write_state(&writer, v, Some(table)).await;
        let separate = async {
            Snapshot {
                governor: row::read(&plain).await.unwrap(),
                epochs: bigbrotr_store::pg::rows::batch::newest(
                    &plain,
                    BodyWriter::Collect(Lane::Live),
                    5,
                )
                .await
                .unwrap(),
                marked_days: marked_day::list(&plain).await.unwrap(),
                roles: role_status::list(&plain).await.unwrap(),
                sessions: Sessions::new(),
                open_epoch: Lanes::default(),
                seen: seen::read(&plain).await.unwrap(),
                stored: seen::stored(&plain).await.unwrap(),
                path: None,
            }
        };
        let commit = async {
            until_blocked(&watch, table).await;
            writer.batch_execute("COMMIT").await.unwrap();
        };
        let (s, ()) = tokio::join!(separate, commit);
        assert_eq!(state(&s), mixed, "held at {table}");
    }

    let last = 65;
    let done = std::cell::Cell::new(false);
    let write = async {
        for v in 6..=last {
            write_state(&writer, v, None).await;
            tokio::task::yield_now().await;
        }
        done.set(true);
    };
    let read = async {
        let mut seen = Vec::new();
        while !done.get() {
            let (g, e, m, r) = state(&c.snapshot(1).await.unwrap());
            assert_eq!((e, u64::try_from(m).unwrap(), r), (g, g, g), "one state");
            seen.push(g);
            tokio::task::yield_now().await;
        }
        seen
    };
    let ((), seen) = tokio::join!(write, read);
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    assert_eq!(
        state(&c.snapshot(1).await.unwrap()),
        (last, last, usize::try_from(last).unwrap(), last)
    );
}

// Property: the version of the PostgreSQL ledger is its highest `version`. After `migrate` it is the number of
// the last file of `migrations/postgres/`, read from that folder; rows written out of order give their highest
// number; with no ledger row it is `None`. Restricted: a read-only session. Source of truth: the file names of the
// folder and the ledger rows written here.
#[tokio::test]
async fn postgres_ledger_is_the_last_file() {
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
    // The folder holds the schema file: `0001_record.sql`, the only file until the tag `0.1.0`.
    assert!(last >= 1, "{last}");

    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let c = Coordination::connect(&read_only_url(&db)).await.unwrap();
    assert_eq!(c.postgres_ledger().await.unwrap().version, Some(last));

    pg.batch_execute("DELETE FROM schema_migrations")
        .await
        .unwrap();
    assert_eq!(c.postgres_ledger().await.unwrap().version, None);
    pg.batch_execute(
        "INSERT INTO schema_migrations (version, name, sha256, applied) VALUES \
           (9, 'nine', repeat('0', 64), now()), (2, 'two', repeat('0', 64), now()), \
           (2147483647, 'max', repeat('0', 64), now())",
    )
    .await
    .unwrap();
    assert_eq!(c.postgres_ledger().await.unwrap().version, Some(i32::MAX));
    pg.batch_execute("DELETE FROM schema_migrations WHERE version = 2147483647")
        .await
        .unwrap();
    assert_eq!(c.postgres_ledger().await.unwrap().version, Some(9));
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
               (4, 'live', '9999-12-31 23:59:59.999+00', -2147483648, 9223372036854775807, 2147483647), \
               (5, 'live', '1900-01-01 00:00:00+00', 2147483647, 0, 0)",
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

/// The columns of the three writers of `relay_status` in the rows of `relays`, in relay order, by SQL: the pause
/// (`refused_until`, `refused_wait`), the tick (`socket`, `attempts`) and the counts (`conns_day`).
type Columns = (Option<SystemTime>, Option<i32>, String, i32, i32);

async fn columns(db: &TempDb, relays: &[RelayId]) -> Vec<Option<Columns>> {
    let mut out = Vec::new();
    for r in relays {
        let key = i32::try_from(r.0).unwrap();
        out.push(
            db.postgres()
                .query_opt(
                    "SELECT refused_until, refused_wait, socket, attempts, conns_day FROM relay_status \
                     WHERE relay = $1",
                    &[&key],
                )
                .await
                .unwrap()
                .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4))),
        );
    }
    out
}

/// The tick of `relay` with `attempts` and `socket`.
fn tick(relay: RelayId, attempts: i32, socket: Socket) -> Tick {
    Tick {
        socket,
        attempts,
        ..Tick::new(i32::try_from(relay.0).unwrap())
    }
}

/// Three relays of one host, and one of another host.
async fn host_relays(db: &TempDb) -> (Vec<RelayId>, RelayId) {
    let mut host = Vec::new();
    for path in ["a", "b", "c"] {
        let url = canonical(&format!("wss://pause.example.com/{path}")).unwrap();
        host.push(db.store().relay_id(&url, "operator").await.unwrap());
    }
    let url = canonical("wss://other.example.com").unwrap();
    (host, db.store().relay_id(&url, "operator").await.unwrap())
}

// Property: a pause of one relay writes its end and its wait into the row of every relay of its host, also one with no
// row yet, and no other row; a later tick and an older pause leave both as they were; of two pauses with one end the
// larger wait stays, and a later end wins with its own wait, also a shorter one. The tick columns and the counts of
// another writer keep their values through each pause. A relay that the registry does not hold is `Error::NoRelay`.
// Source of truth: the rows by SQL, and rule 1 of docs/spec/collect.md#backoff ("a write keeps the later end of two
// pauses of a host").
#[tokio::test]
async fn pause_host_writes_every_row() {
    let db = TempDb::postgres_only().await;
    let (r, other) = host_relays(&db).await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let base = 1_800_000_000_000;
    c.upsert_relay_status(
        t(base),
        &[
            tick(r[0], 1, Socket::Connected),
            tick(r[1], 2, Socket::Backoff),
        ],
    )
    .await
    .unwrap();
    c.count_connection(r[1], t(base)).await.unwrap();
    c.count_connection(other, t(base)).await.unwrap();
    let paused = |end: u64, wait: i32| (Some(t(base + end)), Some(wait));
    let row = |(until, wait): (Option<SystemTime>, Option<i32>), socket: &str, attempts, conns| {
        Some((until, wait, socket.to_owned(), attempts, conns))
    };

    assert_eq!(
        c.pause_host(r[0], t(base + 1), t(base + 600_000), 600)
            .await
            .unwrap(),
        3
    );
    let first = vec![
        row(paused(600_000, 600), "connected", 1, 0),
        row(paused(600_000, 600), "backoff", 2, 1),
        row(paused(600_000, 600), "probe", 0, 0),
    ];
    assert_eq!(columns(&db, &r).await, first);
    assert_eq!(
        columns(&db, &[other]).await,
        vec![row((None, None), "probe", 0, 1)]
    );

    // A later tick of every relay: the pause stays.
    let ticks: Vec<Tick> = r.iter().map(|x| tick(*x, 9, Socket::Refused)).collect();
    assert_eq!(c.upsert_relay_status(t(base + 2), &ticks).await.unwrap(), 3);
    let ticked: Vec<_> = [0, 1, 0]
        .iter()
        .map(|conns| row(paused(600_000, 600), "refused", 9, *conns))
        .collect();
    assert_eq!(columns(&db, &r).await, ticked);

    // An older pause written after them, through another relay of the host: both stay.
    assert_eq!(
        c.pause_host(r[1], t(base + 3), t(base + 300_000), 300)
            .await
            .unwrap(),
        3
    );
    assert_eq!(columns(&db, &r).await, ticked);

    // The same end with a larger wait, then a smaller one: the larger stays.
    c.pause_host(r[2], t(base + 4), t(base + 600_000), 900)
        .await
        .unwrap();
    c.pause_host(r[2], t(base + 5), t(base + 600_000), 60)
        .await
        .unwrap();
    let same: Vec<_> = [0, 1, 0]
        .iter()
        .map(|conns| row(paused(600_000, 900), "refused", 9, *conns))
        .collect();
    assert_eq!(columns(&db, &r).await, same);

    // A later end with a shorter wait: the later end and its wait.
    c.pause_host(r[0], t(base + 6), t(base + 700_000), 60)
        .await
        .unwrap();
    let later: Vec<_> = [0, 1, 0]
        .iter()
        .map(|conns| row(paused(700_000, 60), "refused", 9, *conns))
        .collect();
    assert_eq!(columns(&db, &r).await, later);
    assert_eq!(
        columns(&db, &[other]).await,
        vec![row((None, None), "probe", 0, 1)]
    );

    let none = RelayId(u32::try_from(i32::MAX).unwrap());
    assert!(matches!(
        c.pause_host(none, t(base), t(base + 1), 60).await,
        Err(Error::NoRelay { .. })
    ));
    assert!(matches!(
        c.pause_host(RelayId(u32::MAX), t(base), t(base + 1), 60)
            .await,
        Err(Error::NoRelay { .. })
    ));
}

// Property: a pause and a tick of one host at once, from two processes, 100 times: each time every row of the host
// ends with the pause and with the tick, whichever commits first, also a row that one of them creates. Race: the two
// statements on two connections at once; the rows are new in the first round. Source of truth: the rows by SQL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_and_tick_at_once() {
    let db = TempDb::postgres_only().await;
    let (r, _) = host_relays(&db).await;
    let one = Coordination::connect(&db.postgres_url()).await.unwrap();
    let two = Coordination::connect(&db.postgres_url()).await.unwrap();
    let base = 1_800_000_000_000;
    for i in 1..=100_u64 {
        let attempts = i32::try_from(i).unwrap();
        let ticks: Vec<Tick> = r
            .iter()
            .map(|x| tick(*x, attempts, Socket::Refused))
            .collect();
        let relay = r[usize::try_from(i % 3).unwrap()];
        let (paused, ticked) = tokio::join!(
            one.pause_host(relay, t(base + i), t(base + i * 1_000), attempts),
            two.upsert_relay_status(t(base + i), &ticks),
        );
        assert_eq!(paused.unwrap(), 3);
        assert_eq!(ticked.unwrap(), 3);
        let want = Some((
            Some(t(base + i * 1_000)),
            Some(attempts),
            "refused".to_owned(),
            attempts,
            0,
        ));
        assert_eq!(columns(&db, &r).await, vec![want; 3], "round {i}");
    }
}

// Property: two pauses of one host at once, from two processes, 100 times, never deadlock: both statements take the
// rows of the host in relay order. Each time both succeed, and every row of the host ends with the later end and the
// wait of that end, whichever commits first. Race: the two statements on two connections at once, through a different
// relay of the host each, the later end on either side by turns; the rows are new in the first round. Source of truth:
// PostgreSQL, which ends one of two statements that wait on each other with 40P01 (`deadlock_timeout`, 1 s), and the
// rows by SQL against rule 1 of docs/spec/collect.md#backoff.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_pauses_of_one_host_at_once() {
    let db = TempDb::postgres_only().await;
    let (r, _) = host_relays(&db).await;
    let one = Coordination::connect(&db.postgres_url()).await.unwrap();
    let two = Coordination::connect(&db.postgres_url()).await.unwrap();
    let base = 1_800_000_000_000;
    for i in 1..=100_u64 {
        let wait = i32::try_from(i).unwrap();
        let (early, late) = (t(base + i * 1_000), t(base + i * 1_000 + 500));
        let (first, second) = if i % 2 == 0 {
            (early, late)
        } else {
            (late, early)
        };
        let (a, b) = tokio::join!(
            one.pause_host(r[usize::try_from(i % 3).unwrap()], t(base + i), first, wait),
            two.pause_host(
                r[usize::try_from((i + 1) % 3).unwrap()],
                t(base + i),
                second,
                wait + 1
            ),
        );
        assert_eq!(a.unwrap(), 3, "round {i}");
        assert_eq!(b.unwrap(), 3, "round {i}");
        let later_wait = if i % 2 == 0 { wait + 1 } else { wait };
        let got: Vec<_> = columns(&db, &r)
            .await
            .into_iter()
            .map(|row| row.map(|(until, wait, ..)| (until, wait)))
            .collect();
        assert_eq!(
            got,
            vec![Some((Some(late), Some(later_wait))); 3],
            "round {i}"
        );
    }
}

/// A role row as SQL reads it: the role, the heartbeat, the state, the start of the run and the fields.
type RoleRow = (String, SystemTime, String, SystemTime, serde_json::Value);

/// Every `role_status` row by SQL, in role order.
async fn role_rows(db: &TempDb) -> Vec<RoleRow> {
    db.postgres()
        .query(
            "SELECT role, at, state, since, fields::text FROM role_status ORDER BY role",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let fields: &str = r.get(4);
            (
                r.get(0),
                r.get(1),
                r.get(2),
                r.get(3),
                serde_json::from_str(fields).unwrap(),
            )
        })
        .collect()
}

/// `r` as `role_rows` reads it, from the written values.
fn sql_row(r: &RoleStatus) -> RoleRow {
    (
        r.role.as_str().to_owned(),
        r.at,
        r.state.as_str().to_owned(),
        r.since,
        serde_json::Value::Object(r.fields.clone()),
    )
}

/// The backend of this database that waits on a lock, by its pid.
async fn waiting_pid(watch: &tokio_postgres::Client) -> i32 {
    loop {
        let row = watch
            .query_opt(
                "SELECT pid FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock' AND pid <> pg_backend_pid()",
                &[],
            )
            .await
            .unwrap();
        if let Some(r) = row {
            return r.get(0);
        }
        tokio::task::yield_now().await;
    }
}

// Property: `upsert_role_status` writes the row of one role at its tick: the first tick inserts it, a later tick of
// the role replaces every column, a tick of another role leaves it as it was, and each row read back by SQL equals the
// written one. Hostile: fields with nested values, quotes, text outside ASCII and the end values of JSON integers,
// then a later tick with none. A write cut by a terminated backend while it waits on a lock of the table runs again
// on a new connection and leaves the one row of that tick. Race: two ticks of one role from two processes at once, 20
// times: the row is one of the two whole, never a mix. Restricted: through a read-only session the write fails with
// 25006 and changes no row. Source of truth: the rows by SQL, and `pg_stat_activity` (the backend that was ended).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn role_tick_written() {
    let db = TempDb::postgres_only().await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let mut maintain = role(Role::Maintain, 10);
    maintain.fields.insert(
        "next".to_owned(),
        json!({"job": "compact \"day\"", "note": "naïve ✓ 日", "at_ms": i64::MAX, "low": i64::MIN, "parts": [1, [], {}]}),
    );
    c.upsert_role_status(&maintain).await.unwrap();
    assert_eq!(role_rows(&db).await, [sql_row(&maintain)]);
    let census = role(Role::Census, 11);
    c.upsert_role_status(&census).await.unwrap();
    assert_eq!(role_rows(&db).await, [sql_row(&census), sql_row(&maintain)]);
    let stopped = RoleStatus {
        role: Role::Maintain,
        at: t(20),
        state: State::Stopped,
        since: t(15),
        fields: serde_json::Map::new(),
    };
    c.upsert_role_status(&stopped).await.unwrap();
    assert_eq!(role_rows(&db).await, [sql_row(&census), sql_row(&stopped)]);

    // The backend of the write ended while the write waits on a lock of the table.
    let lock = connect(&db.postgres_url()).await;
    let watch = connect(&db.postgres_url()).await;
    lock.batch_execute("BEGIN; LOCK TABLE role_status IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let tick = role(Role::Census, 30);
    let end = async {
        let pid = waiting_pid(&watch).await;
        let ended: bool = watch
            .query_one("SELECT pg_terminate_backend($1)", &[&pid])
            .await
            .unwrap()
            .get(0);
        assert!(ended);
        lock.batch_execute("COMMIT").await.unwrap();
        pid
    };
    let (written, pid) = tokio::join!(c.upsert_role_status(&tick), end);
    written.unwrap();
    assert_eq!(role_rows(&db).await, [sql_row(&tick), sql_row(&stopped)]);
    let alive: i64 = watch
        .query_one(
            "SELECT count(*) FROM pg_stat_activity WHERE pid = $1",
            &[&pid],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(alive, 0, "the write ran again on a new connection");

    // Two ticks of one role at once.
    let other = Coordination::connect(&db.postgres_url()).await.unwrap();
    for v in 100..120_u64 {
        let (one, two) = (role(Role::Serve, v), role(Role::Serve, v + 1_000));
        let (a, b) = tokio::join!(c.upsert_role_status(&one), other.upsert_role_status(&two));
        a.unwrap();
        b.unwrap();
        let rows = role_rows(&db).await;
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(
            rows[2] == sql_row(&one) || rows[2] == sql_row(&two),
            "{:?}",
            rows[2]
        );
    }

    let before = role_rows(&db).await;
    let read_only = Coordination::connect(&read_only_url(&db)).await.unwrap();
    let e = read_only
        .upsert_role_status(&role(Role::Census, 200))
        .await
        .unwrap_err();
    let Error::Postgres { source, .. } = &e else {
        panic!("{e}")
    };
    assert_eq!(
        source.code(),
        Some(&tokio_postgres::error::SqlState::READ_ONLY_SQL_TRANSACTION)
    );
    assert_eq!(role_rows(&db).await, before);
}

/// `day` (days since 1970-01-01), `requests_day` and `refusals_day` of the row of `relay`, by SQL.
async fn day_counts(db: &TempDb, relay: RelayId) -> (i32, i32, serde_json::Value) {
    let r = db
        .postgres()
        .query_one(
            "SELECT day - DATE '1970-01-01', requests_day, coalesce(refusals_day, '{}'::jsonb)::text \
             FROM relay_status WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap();
    let refusals: String = r.get(2);
    (r.get(0), r.get(1), serde_json::from_str(&refusals).unwrap())
}

// Property: `add_asked` adds what a process asked of its relays to the row of each one: on two relays of one host, 3
// requests and one refusal of each of the 8 answers each give each row these counts, and `host` gives their sums over
// the host. Counts of a relay with no registry row write nothing, nor do those beside them; two processes that count on
// one row at once lose nothing; a user that may not write gets the error of PostgreSQL. Source of truth: the counts
// that the test made, and the rows by SQL.
#[tokio::test]
async fn request_and_refusal_counts() {
    let db = TempDb::postgres_only().await;
    let (r, _) = host_relays(&db).await;
    let (a, b) = (r[0], r[1]);
    let url = canonical("wss://pause.example.com/a").unwrap();
    let (_, host) = db.store().relay_host(&url, "operator").await.unwrap();
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let at = t(1_800_000_000_000);
    let answers = [
        (Refusal::Http(429), "429"),
        (Refusal::Http(403), "403"),
        (Refusal::Http(402), "402"),
        (Refusal::Http(503), "503"),
        (Refusal::ClosedRateLimited, "rate-limited"),
        (Refusal::Notice(RateWord::Rate), "notice_rate"),
        (Refusal::Notice(RateWord::Limit), "notice_limit"),
        (Refusal::Notice(RateWord::Slow), "notice_slow"),
    ];
    let asks = Asks::default();
    for relay in [a, b] {
        for _ in 0..3 {
            asks.request(relay, unix_ms(at));
        }
        for (answer, _) in &answers {
            asks.refusal(relay, unix_ms(at), *answer);
        }
    }
    assert_eq!(c.add_asked(at, &asks.take()).await.unwrap(), 2);
    assert_eq!(c.add_asked(at, &asks.take()).await.unwrap(), 0);
    let each: serde_json::Value = answers
        .iter()
        .map(|(_, w)| (w.to_string(), json!(1)))
        .collect();
    let day: i32 = 1_800_000_000 / 86_400;
    assert_eq!(day_counts(&db, a).await, (day, 3, each.clone()));
    assert_eq!(day_counts(&db, b).await, (day, 3, each.clone()));
    let sums = c.host(host, at).await.unwrap();
    assert_eq!((sums.requests_day, sums.refusals_day), (6, 16));

    // A relay id above the key range, and one with no registry row.
    for gone in [RelayId(u32::MAX), RelayId(1_000_000)] {
        asks.request(a, unix_ms(at));
        asks.request(gone, unix_ms(at));
        c.add_asked(at, &asks.take()).await.unwrap_err();
    }
    // Two processes count on one row at once: each count once.
    let other = Coordination::connect(&db.postgres_url()).await.unwrap();
    let (sent, refused) = (Asks::default(), Asks::default());
    sent.request(a, unix_ms(at));
    refused.refusal(a, unix_ms(at), Refusal::ClosedRateLimited);
    let (sent, refused) = (sent.take(), refused.take());
    for _ in 0..20 {
        let (x, y) = tokio::join!(c.add_asked(at, &sent), other.add_asked(at, &refused));
        x.unwrap();
        y.unwrap();
    }
    // A user that may not write counts nothing, and says so.
    let read_only = Coordination::connect(&read_only_url(&db)).await.unwrap();
    let e = read_only.add_asked(at, &sent).await.unwrap_err();
    let Error::Postgres { source, .. } = &e else {
        panic!("{e}")
    };
    assert_eq!(
        source.code(),
        Some(&tokio_postgres::error::SqlState::READ_ONLY_SQL_TRANSACTION)
    );
    let mut after = each;
    after["rate-limited"] = json!(21);
    assert_eq!(day_counts(&db, a).await, (day, 23, after));
    assert_eq!(c.host(host, at).await.unwrap().refusals_day, 36);
}

// Property: a count goes to the day of its own time, and a count of a day before the row's day adds to the row's day:
// a request at 23:59:59.999 UTC, one at 00:00:00.000 of the next day, then one more of the first day leave the row on
// the new day with 2 requests. Source of truth: docs/spec/data.md#postgresql (the day counters) and the rule of
// #v03-collect-request-counts box 4 (a day-D count sent after the first D+1 count goes to D+1); the row by SQL.
#[tokio::test]
async fn count_takes_its_time() {
    let db = TempDb::postgres_only().await;
    let (r, _) = host_relays(&db).await;
    let c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let next_day: i32 = 20_834;
    let midnight = u64::try_from(next_day).unwrap() * 86_400_000;
    let request = async |ms: u64| {
        let asks = Asks::default();
        asks.request(r[0], unix_ms(t(ms)));
        c.add_asked(t(ms), &asks.take()).await.unwrap();
    };
    request(midnight - 1).await;
    assert_eq!(day_counts(&db, r[0]).await.0, next_day - 1);
    request(midnight).await;
    request(midnight - 1).await;
    let (day, requests, _) = day_counts(&db, r[0]).await;
    assert_eq!((day, requests), (next_day, 2));
}

// coordination::role_statuses_with_the_chain_held. Property: `role_statuses` gives every role row in role order: none
// before a role ran, two roles, and a row of a day ago as it stands, because the reader judges its age. It answers
// while another session holds `batch`, the lock under which the chain and `snapshot` wait. Source of truth: the rows
// written here, and the waiters of `batch` in `pg_locks`.
#[tokio::test]
async fn role_statuses_with_the_chain_held() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let lock = connect(&db.postgres_url()).await;
    assert_eq!(c.role_statuses().await.unwrap(), []);

    let now = 2 * 86_400_000;
    let old = role(Role::Maintain, now - 86_400_000);
    let census = role(Role::Census, now);
    for r in [&old, &census] {
        role_status::upsert(pg, r).await.unwrap();
    }
    lock.batch_execute("BEGIN; LOCK TABLE batch IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    let read = tokio::select! {
        read = async { (c.role_statuses().await.unwrap(), db.store().roles_alive().await.unwrap()) } => read,
        () = until_blocked(pg, "batch") => panic!("the read of the role rows waits on batch"),
    };
    let rows = [census, old];
    assert_eq!(read, (rows.to_vec(), (rows.to_vec(), Sessions::new())));
    tokio::select! {
        biased;
        () = until_blocked(pg, "batch") => {}
        _ = c.snapshot(1) => panic!("a snapshot ended under the lock"),
    }
    lock.batch_execute("COMMIT").await.unwrap();
}

// coordination::sessions_of_the_roles. Property: a role is alive from the take of its schema lock to the end of its
// connection, by its name and with the start of its session, beside a row of any age: none before, two roles, one after
// the other let go; so is a role that waits for a prune, by its own lock, beside the prune that holds the pause. A
// session that holds another lock, or that waits with no lock, is no role. The open epoch of
// each lane of collect is its own, never one of an import. Source of truth: the locks taken here, `pg_stat_activity`, and the rows
// of `open_epoch` written here with SQL.
#[tokio::test]
async fn sessions_of_the_roles() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    let mut c = Coordination::connect(&db.postgres_url()).await.unwrap();
    let other = connect(&db.postgres_url()).await;
    other
        .batch_execute("SET application_name = 'bigbrotr serve'; SELECT pg_advisory_lock_shared(1)")
        .await
        .unwrap();
    let s = c.snapshot(1).await.unwrap();
    assert_eq!(
        (s.sessions, s.open_epoch),
        (Sessions::new(), Lanes::default())
    );

    let collect = SchemaLock::shared(db.store(), "collect").await.unwrap();
    let census = SchemaLock::shared(db.store(), "census").await.unwrap();
    let started: Vec<(String, Option<SystemTime>)> = pg
        .query(
            "SELECT substr(application_name, 10), backend_start FROM pg_stat_activity \
             WHERE datname = current_database() AND application_name IN ('bigbrotr census', 'bigbrotr collect') \
             ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(started.len(), 2);
    pg.batch_execute(
        "INSERT INTO open_epoch (epoch, writer) VALUES (7, 'import:3'), (9, 'bulk'), (12, 'live')",
    )
    .await
    .unwrap();
    let s = c.snapshot(1).await.unwrap();
    assert_eq!(s.sessions.live, started.iter().cloned().collect());
    let open = Lanes {
        live: Some(12),
        bulk: Some(9),
    };
    assert_eq!(s.open_epoch, open);
    assert_eq!(
        db.store().roles_alive().await.unwrap(),
        (vec![], s.sessions)
    );

    census.unwrap().release().await.unwrap();
    let (_, alive) = db.store().roles_alive().await.unwrap();
    assert_eq!(alive.live.keys().collect::<Vec<_>>(), ["collect"]);

    // A collect that waits for a prune holds no schema lock, and its session is the sign of its life.
    collect.unwrap().release().await.unwrap();
    pg.execute("SELECT pg_advisory_lock(hashtext('prune_pause'))", &[])
        .await
        .unwrap();
    let (_, alive) = db.store().roles_alive().await.unwrap();
    assert_eq!(alive.live.keys().collect::<Vec<_>>(), [PRUNE_PAUSE]);
    let waits = Waiting::open(db.store(), "collect").await.unwrap();
    let (_, alive) = db.store().roles_alive().await.unwrap();
    assert_eq!(
        alive.live.keys().collect::<Vec<_>>(),
        ["collect", PRUNE_PAUSE]
    );
    drop(waits);
}

// coordination::a_removal_is_seen_by_its_lock. Property: a removal of whole months is seen from the take of the lock of
// the day job to its release; a day of the statistics and a rebuild, which hold the same lock, are none, and then a
// removal does not get it. Source of truth: docs/spec/data.md#prune-stats, the locks taken here.
#[tokio::test]
async fn a_removal_is_seen_by_its_lock() {
    let db = TempDb::new().await;
    let store = db.store();
    let seen = async || {
        let (_, sessions) = store.roles_alive().await.unwrap();
        sessions.live.contains_key(REMOVAL)
    };
    let day = connect(&db.postgres_url()).await;
    let locks =
        "SELECT pg_advisory_lock(hashtext('day_job')), pg_advisory_lock(hashtext('day_pass'))";
    day.batch_execute(locks).await.unwrap();
    assert!(statistics::try_alone(store).await.unwrap().is_none());
    assert!(!seen().await);
    let free = "SELECT pg_advisory_unlock_all()";
    day.batch_execute(free).await.unwrap();
    let removal = statistics::try_alone(store).await.unwrap().unwrap();
    assert!(seen().await);
    removal.release().await.unwrap();
    assert!(!seen().await);
}

// Property: a window of a relay is one row of `job` while it waits, also when many commands queue it at once: one of them
// makes the row and each gets its id; another window and another relay are rows of their own. Collect, with its own
// grants, reads those that wait or run, the oldest first; a row that ended is read no more, and the same window can be
// queued again. Source of truth: the table `job` read with SQL, docs/spec/collect.md#relay-sync.
#[tokio::test]
async fn windows_of_the_operator() {
    let db = TempDb::new().await;
    let month = |from| Window {
        t_from: from,
        t_to: from + 100,
    };
    let url = db.postgres_url();
    let same = (0..8).map(|_| {
        let url = url.clone();
        tokio::spawn(async move {
            let c = Coordination::connect(&url).await.unwrap();
            c.queue_sync(RelayId(u32::MAX), month(1_000)).await.unwrap()
        })
    });
    let same = futures_util::future::try_join_all(same).await.unwrap();
    let id = same[0].0;
    assert!(same.iter().all(|(i, _)| *i == id), "{same:?}");
    assert_eq!(same.iter().filter(|(_, new)| *new).count(), 1, "{same:?}");
    let c = Coordination::connect(&url).await.unwrap();
    let other = c.queue_sync(RelayId(u32::MAX), month(0)).await.unwrap();
    let of_another = c.queue_sync(RelayId(3), month(1_000)).await.unwrap();
    assert!(other.1 && of_another.1);

    let row = |id, relay, from, running| SyncRow {
        id,
        relay: RelayId(relay),
        window: month(from),
        running,
    };
    let collect = db.store_as("collect").await;
    let waits = job::syncs(&collect).await.unwrap();
    let mut want = vec![
        row(id, u32::MAX, 1_000, false),
        row(other.0, u32::MAX, 0, false),
        row(of_another.0, 3, 1_000, false),
    ];
    assert_eq!(waits, want);
    let at = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    job::sync_runs(&collect, id, at).await.unwrap();
    job::sync_runs(&collect, other.0, at).await.unwrap();
    let (done, failed) = ((true, Some(Status::Ok)), (false, Some(Status::Refused)));
    job::sync_ends(&collect, other.0, done, at + Duration::from_secs(5))
        .await
        .unwrap();
    job::sync_ends(&collect, of_another.0, failed, at)
        .await
        .unwrap();
    want.truncate(1);
    want[0].running = true;
    assert_eq!(job::syncs(&collect).await.unwrap(), want);
    let rows = db
        .postgres()
        .query(
            "SELECT name, state || coalesce(' ' || checkpoint::text, ''), extract(epoch FROM started)::bigint, \
               extract(epoch FROM ended)::bigint FROM job ORDER BY id",
            &[],
        )
        .await
        .unwrap();
    let rows = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)));
    let rows: Vec<(String, String, Option<i64>, Option<i64>)> = rows.collect();
    let max = u32::MAX;
    let said = |name: &str, state: &str, started, ended| {
        (name.to_owned(), state.to_owned(), started, ended)
    };
    let (start, end) = (Some(1_800_000_000), Some(1_800_000_005));
    let want = [
        said(&format!("sync:{max}:1000-1100"), "running", start, None),
        said(&format!("sync:{max}:0-100"), "done", start, end),
        said(
            "sync:3:1000-1100",
            r#"failed {"status": "refused"}"#,
            start,
            start,
        ),
    ];
    assert_eq!(rows, want);
    let again = c.queue_sync(RelayId(3), month(1_000)).await.unwrap();
    assert!(again.1 && again.0 > of_another.0, "{again:?}");
}

/// The rows of `relay`, then of `relay_status`, that the statements on this database read so far: by a scan of the whole
/// table, and through an index.
async fn rows_read(pg: &tokio_postgres::Client) -> [i64; 4] {
    pg.execute("SELECT pg_stat_force_next_flush()", &[])
        .await
        .unwrap();
    let row = pg
        .query_one(
            "SELECT r.seq_tup_read, r.idx_tup_fetch, s.seq_tup_read, s.idx_tup_fetch \
             FROM pg_stat_user_tables r, pg_stat_user_tables s \
             WHERE r.relname = 'relay' AND s.relname = 'relay_status'",
            &[],
        )
        .await
        .unwrap();
    std::array::from_fn(|i| row.get(i))
}

/// The connections of clients to this database.
async fn backends(pg: &tokio_postgres::Client) -> i64 {
    let sql = "SELECT count(*) FROM pg_stat_activity \
               WHERE datname = current_database() AND backend_type = 'client backend'";
    pg.query_one(sql, &[]).await.unwrap().get(0)
}

// Property: what a session, a pause and a new connection ask of one host, by its id or by a URL, reads the rows of the
// three relays of that host alone, beside 20,000 other relays: each at most twice, and the few at the ends of an index
// at which the planner looks. Just after the tables were filled, when PostgreSQL has no statistics of them, that holds
// for `relay`; with statistics for `relay_status` too. Source of truth: the counters of PostgreSQL
// (`pg_stat_user_tables`), which a backend writes before it ends.
#[tokio::test]
async fn one_host_reads_its_own_rows() {
    let db = TempDb::postgres_only().await;
    let pg = db.postgres();
    let (r, _) = host_relays(&db).await;
    let url = canonical("wss://pause.example.com/a").unwrap();
    let candidate = canonical("wss://pause.example.com/no-relay-yet").unwrap();
    let (_, id) = db.store().relay_host(&url, "operator").await.unwrap();
    let host = i32::try_from(id).unwrap();
    // The statistics come when the test asks for them.
    pg.batch_execute(
        "ALTER TABLE host SET (autovacuum_enabled = false); \
         ALTER TABLE relay SET (autovacuum_enabled = false); \
         ALTER TABLE relay_status SET (autovacuum_enabled = false); \
         INSERT INTO host (name, network) SELECT 'h' || n || '.example.net', 'clearnet' FROM generate_series(1, 10000) n; \
         INSERT INTO relay (url, norm_version, host, network, state, state_at, discovered_at, discovered_source) \
           SELECT 'wss://' || h.name || '/' || n, 1, h.id, 'clearnet', 'active', now(), now(), 'seed' \
           FROM host h, generate_series(1, 2) n WHERE h.name LIKE 'h%.example.net'; \
         INSERT INTO relay_status (relay, at, socket, attempts) SELECT id, now(), 'connected', 0 FROM relay",
    )
    .await
    .unwrap();
    let at = t(1_800_000_000_000);
    let until = at + Duration::from_secs(60);
    for statistics in [false, true] {
        if statistics {
            pg.batch_execute("ANALYZE host, relay, relay_status")
                .await
                .unwrap();
        }
        for call in [
            "host",
            "url_host",
            "count_connection",
            "count_url",
            "give_back",
            "pause_host",
            "pause_url",
            "pause_403",
            "end_403",
        ] {
            let (before, others) = (rows_read(pg).await, backends(pg).await);
            let c = Coordination::connect(&db.postgres_url()).await.unwrap();
            match call {
                "host" => assert_eq!(c.host(id, at).await.unwrap().sockets, 3),
                "url_host" => assert!(c.url_host(&candidate, at).await.unwrap().is_some()),
                "count_connection" => c.count_connection(r[0], at).await.unwrap(),
                "count_url" => assert!(c.count_url(&candidate, at).await.unwrap()),
                "give_back" => c.give_back(&candidate).await.unwrap(),
                "pause_host" => assert_eq!(c.pause_host(r[0], at, until, 60).await.unwrap(), 3),
                "pause_url" => assert_eq!(c.pause_url(&candidate, at, until, 60).await.unwrap(), 3),
                "pause_403" => assert_eq!(relay_status::pause_403(pg, host, at).await.unwrap(), 3),
                _ => assert_eq!(relay_status::end_403(pg, host, at).await.unwrap(), 3),
            }
            drop(c);
            while backends(pg).await > others {
                tokio::task::yield_now().await;
            }
            let after = rows_read(pg).await;
            let [relay_scan, relay, status_scan, status] =
                std::array::from_fn(|i| after[i] - before[i]);
            let what = format!("{call}, statistics {statistics}");
            assert_eq!(relay_scan, 0, "{what}: a read of the whole registry");
            assert!((1..=20).contains(&relay), "{what}: {relay} rows of relay");
            if statistics {
                assert_eq!(status_scan, 0, "{what}: a read of every status row");
                assert!(status <= 20, "{what}: {status} rows of relay_status");
            }
        }
    }
}
