//! The runner of the job statements (docs/spec/statistics.md#slices, #in-place, #limits) on real engines, on tables
//! that each test makes: the go-ahead before each block, the named parameters, the slices and the counts they are cut
//! from, and the statement that puts a step in place.

// clippy.toml allows unwrap in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::time::{Duration, SystemTime};

use bigbrotr_jobs::Error;
use bigbrotr_jobs::stats::run::{self, Counts, InTurns, Job, Session, Slice, place};
use bigbrotr_store::disk::DiskFreeMin;
use bigbrotr_store::governor::{Bulk, Disk, Live, Turns};
use bigbrotr_store::pg::rows::governor as row;
use bigbrotr_store::testkit::TempDb;
use tokio_postgres::Client;

/// The end of each wait of a test for an event: a runner that never comes to it turns the test red instead of hanging
/// the gate. Far above the worst stall of the dev disk seen (120 s).
const WAIT_MAX: Duration = Duration::from_secs(1_800);

async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT_MAX, wait)
        .await
        .unwrap_or_else(|_| panic!("{what}: not in {WAIT_MAX:?}"))
}

/// Runs a statement of the test itself, outside the door.
async fn exec(db: &TempDb, sql: &str) {
    if let Err(e) = db.clickhouse().query(sql).execute().await {
        panic!("{sql}: {e}");
    }
}

/// The store of the test as a job has it. No disk is that full: the go-ahead of each test is the row it writes.
fn job(db: &TempDb) -> Job<'_> {
    Job {
        store: db.store(),
        // One test opens a session, with the URL of its database.
        postgres_url: "",
        disk_free_min: DiskFreeMin::Bytes(1),
        turns: None,
    }
}

/// The session of collect in a test: it holds the collect lock (docs/spec/data.md#postgresql, "One collect per
/// database"), so the go-ahead of a job is the `governor` row, which this session writes
/// (docs/spec/flow.md#governor).
async fn collect(db: &TempDb) -> Client {
    let (pg, connection) = tokio_postgres::connect(&db.postgres_url(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let took: bool = pg
        .query_one(
            "SELECT pg_try_advisory_lock(x'6262636f6c6c6563'::bigint)",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(took, "the collect lock");
    pg
}

/// Writes a fresh `governor` row with the go-ahead `bulk`.
async fn governor(pg: &Client, bulk: Bulk) {
    let row = row::Governor {
        at: SystemTime::now(),
        credit: 0,
        cap: 1,
        live: Live::Reading,
        bulk,
        guard: Disk::None,
        p: None,
        m: None,
        l: None,
        delayed: 0,
        rejected: 0,
        disk_free: 1,
        wanted: 0,
        reason: "test".to_owned(),
        stages: serde_json::json!({}),
    };
    row::upsert(pg, &row).await.unwrap();
}

/// `work` while the row gives the go-ahead, written again each second as collect writes it at each tick: a row older
/// than 30 s is no go-ahead, and a slow host can take longer than that for one statement.
async fn with_go_ahead<T>(pg: &Client, work: impl Future<Output = T>) -> T {
    let renew = async {
        loop {
            governor(pg, Bulk::MayStart).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    tokio::select! {
        out = work => out,
        () = renew => unreachable!("the renewal has no end"),
    }
}

/// `block`, held by the row `bulk` until the runner has read it, then started. The test takes the table `governor` twice,
/// so each read of the runner waits on a lock that `pg_locks` shows: the first one gets `bulk`, and the second one
/// proves that the runner asked again and did not start. Then the statement `marker` runs, and the row gives the
/// go-ahead.
async fn held_then_started<T>(
    db: &TempDb,
    pg: &Client,
    bulk: Bulk,
    marker: &str,
    block: impl Future<Output = T>,
) -> T {
    const LOCK: &str = "BEGIN; LOCK TABLE governor IN ACCESS EXCLUSIVE MODE";
    governor(pg, bulk).await;
    let released = Cell::new(false);
    let hold = async {
        pg.batch_execute(LOCK).await.unwrap();
        within("the runner asks", waiting_read(pg)).await;
        pg.batch_execute("COMMIT").await.unwrap();
        pg.batch_execute(LOCK).await.unwrap();
        within("the runner asks again", waiting_read(pg)).await;
        exec(db, marker).await;
        governor(pg, Bulk::MayStart).await;
        released.set(true);
        pg.batch_execute("COMMIT").await.unwrap();
        with_go_ahead(pg, std::future::pending::<()>()).await;
    };
    tokio::select! {
        out = block => {
            assert!(released.get(), "a block ran with the go-ahead {bulk:?}");
            out
        }
        () = hold => unreachable!("the renewal has no end"),
    }
}

/// Returns once a session waits for the table `governor`, which `pg` holds.
async fn waiting_read(pg: &Client) {
    loop {
        let waits: bool = pg
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE relation = 'governor'::regclass AND NOT granted \
                 AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        if waits {
            return;
        }
    }
}

// Property: a block of `stats::run::statement` runs with a bulk id that names its SQL file, in the workload `jobs` and
// under the memory limit of the profile `bb_jobs` (docs/spec/flow.md#jobs-limits). Source of truth: `system.query_log`
// against `system.settings_profile_elements`, both as the admin user.
#[tokio::test]
async fn statement_in_jobs_workload() {
    let db = TempDb::new().await;
    let pg = collect(&db).await;
    let url = db.postgres_url();
    let job = Job {
        postgres_url: &url,
        ..job(&db)
    };
    let session = Session::open(job).await.unwrap();
    let sql = "INSERT INTO relays SELECT * FROM relays WHERE id = {relay:UInt32}";
    let relay = [("relay", 1.into())];
    let block = run::statement(job, &session, sql, &relay, "relay_day");
    with_go_ahead(&pg, block).await.unwrap();
    let logged: Vec<(String, String, String)> = db
        .query_log(
            "SELECT query_id, Settings['workload'], Settings['max_memory_usage'] FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? AND startsWith(query, 'INSERT INTO relays SELECT')",
            1,
        )
        .await;
    let limit: String = db
        .clickhouse()
        .query(
            "SELECT assumeNotNull(value) FROM system.settings_profile_elements \
             WHERE profile_name = 'bb_jobs' AND setting_name = 'max_memory_usage'",
        )
        .fetch_one()
        .await
        .unwrap();
    let [(id, workload, memory)] = &logged[..] else {
        panic!("{logged:?}")
    };
    assert!(
        id.starts_with(&format!("bulk:{}:relay_day.", db.name())),
        "{id}"
    );
    assert_eq!((workload.as_str(), memory), ("jobs", &limit));
}

// Property (hostile): a block whose `IN` set needs more memory than a job may take gives its caller the error of the
// engine, code 241, and writes no row; the same block with a set that fits ends. Source of truth: the count of the rows
// that the test reads itself.
#[tokio::test]
async fn statement_over_limit() {
    let db = TempDb::new().await;
    exec(
        &db,
        "CREATE TABLE blocks (n UInt64) ENGINE = MergeTree ORDER BY n",
    )
    .await;
    let pg = collect(&db).await;
    let url = db.postgres_url();
    let store = db
        .store_limited("workload = 'jobs', max_memory_usage = 50000000")
        .await;
    let job = Job {
        store: &store,
        postgres_url: &url,
        ..job(&db)
    };
    let session = &Session::open(job).await.unwrap();
    let block = |of: u64| async move {
        let sql = "INSERT INTO blocks SELECT number FROM numbers(1000) \
                   WHERE number IN (SELECT number FROM numbers({of:UInt64}))";
        run::statement(job, session, sql, &[("of", of.into())], "blocks").await
    };
    let stored = async || -> u64 {
        let rows = db.clickhouse().query("SELECT count() FROM blocks");
        rows.fetch_one().await.unwrap()
    };
    let refused = with_go_ahead(&pg, block(5_000_000)).await.unwrap_err();
    assert!(refused.to_string().contains("Code: 241."), "{refused}");
    assert_eq!(stored().await, 0);
    with_go_ahead(&pg, block(100)).await.unwrap();
    assert_eq!(stored().await, 100);
}

// Property: past the history guard (`bulk = days`) a block of the daily statistics runs, a block of another job of
// maintain ends with `Error::HistoryGuard` and writes nothing, and one that a person started waits for free space. On a
// busy engine (`pause`) the daily statistics wait too. Source of truth: docs/spec/flow.md#governor, the `governor` rows
// that the test writes, and the rows of the blocks.
#[tokio::test]
async fn only_the_days_go_on_past_the_history_guard() {
    let db = TempDb::new().await;
    exec(
        &db,
        "CREATE TABLE blocks (n UInt64) ENGINE = MergeTree ORDER BY n",
    )
    .await;
    let pg = collect(&db).await;
    let url = db.postgres_url();
    let turns = Turns::default();
    let alone = Job {
        postgres_url: &url,
        ..job(&db)
    };
    let in_turns = |days| Job {
        turns: Some(InTurns { of: &turns, days }),
        ..alone
    };
    let session = &Session::open(alone).await.unwrap();
    let block = async |job: Job<'_>, n: u64| {
        let sql = "INSERT INTO blocks SELECT {n:UInt64}";
        run::statement(job, session, sql, &[("n", n.into())], "block").await
    };
    governor(&pg, Bulk::Days).await;
    block(in_turns(true), 1).await.unwrap();
    let ended = block(in_turns(false), 2).await;
    assert!(matches!(ended, Err(Error::HistoryGuard)), "{ended:?}");
    // The turn is free again.
    drop(within("the turn", turns.take()).await);
    let marker = "SELECT 'held'";
    let waited = held_then_started(&db, &pg, Bulk::Days, marker, block(alone, 3)).await;
    waited.unwrap();
    let busy = block(in_turns(true), 4);
    held_then_started(&db, &pg, Bulk::Pause, marker, busy)
        .await
        .unwrap();
    let read = "SELECT n FROM blocks ORDER BY n";
    let rows: Vec<u64> = db.clickhouse().query(read).fetch_all().await.unwrap();
    assert_eq!(rows, [1, 3, 4]);
}

// Property: `{sent_ms}` of a block is the time of its send, not that of its caller before the wait for the go-ahead, and a
// value of that name that the caller gives stands. Source of truth: the clock of the engine in a row that the test writes
// while the block waits.
#[tokio::test]
async fn a_block_has_the_time_of_its_send() {
    let db = TempDb::new().await;
    exec(
        &db,
        "CREATE TABLE blocks (who String, at Int64) ENGINE = MergeTree ORDER BY at",
    )
    .await;
    let pg = collect(&db).await;
    let url = db.postgres_url();
    let job = Job {
        postgres_url: &url,
        ..job(&db)
    };
    let session = &Session::open(job).await.unwrap();
    let block = "INSERT INTO blocks SELECT 'block', {sent_ms:Int64}";
    let block = run::statement(job, session, block, &[], "block");
    let marker = "INSERT INTO blocks SELECT 'while it waits', toUnixTimestamp64Milli(now64(3))";
    let sent = held_then_started(&db, &pg, Bulk::Pause, marker, block).await;
    sent.unwrap();
    let read = "SELECT argMax(who, (at, who = 'block')) FROM blocks HAVING count() = 2";
    let last: String = db.clickhouse().query(read).fetch_one().await.unwrap();
    assert_eq!(last, "block");

    let own = "INSERT INTO blocks SELECT 'its own', {sent_ms:Int64}";
    let of_caller = [("sent_ms", 7.into())];
    run::statement(job, session, own, &of_caller, "block")
        .await
        .unwrap();
    let read = "SELECT at FROM blocks WHERE who = 'its own'";
    let at: i64 = db.clickhouse().query(read).fetch_one().await.unwrap();
    assert_eq!(at, 7);
}

// Property: with `bulk = pause` no block starts; the go-ahead starts the first one; a `pause` row written between two
// blocks holds the second until the next go-ahead. A read (`rows`) and work that a caller begins after `may_start` wait
// as a block does. Source of truth: the `governor` rows that the test writes, and `system.query_log` as the admin user:
// the order in which the server began the blocks and the marker that the test sent while the runner was held, each
// block with a bulk id of its kind.
#[tokio::test]
async fn asks_go_ahead_before_each_block() {
    let db = TempDb::new().await;
    exec(
        &db,
        "CREATE TABLE blocks (n UInt64) ENGINE = MergeTree ORDER BY n",
    )
    .await;
    let pg = collect(&db).await;
    let url = db.postgres_url();
    let job = Job {
        postgres_url: &url,
        ..job(&db)
    };
    let session = &Session::open(job).await.unwrap();
    let block = |n: u64| async move {
        run::statement(
            job,
            session,
            "INSERT INTO blocks SELECT {n:UInt64}",
            &[("n", n.into())],
            "block",
        )
        .await
        .unwrap();
    };
    held_then_started(&db, &pg, Bulk::Pause, "SELECT 'held 1'", block(1)).await;
    with_go_ahead(&pg, block(2)).await;
    held_then_started(&db, &pg, Bulk::Pause, "SELECT 'held 3'", block(3)).await;
    let read = run::rows::<u64>(job, "SELECT n FROM blocks ORDER BY n", &[], "read");
    let read = held_then_started(&db, &pg, Bulk::Stop, "SELECT 'held 4'", read).await;
    assert_eq!(read.unwrap(), [1, 2, 3]);
    // Work of a caller that is no `statement` and no `rows`: the bytes of a file, as `export` streams them.
    let file = async {
        run::may_start(job).await.unwrap();
        let sql = "SELECT n FROM blocks ORDER BY n DESC";
        let file = job.store.job_query(sql, "file").unwrap();
        file.fetch_bytes("CSV")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap()
    };
    let file = held_then_started(&db, &pg, Bulk::Pause, "SELECT 'held 5'", file).await;
    assert_eq!(file, b"3\n2\n1\n");

    let logged: Vec<(String, String)> = db
        .query_log(
            "SELECT query, query_id FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
             AND (query LIKE 'INSERT INTO blocks%' OR query LIKE 'SELECT \\'held%' OR query LIKE 'SELECT n FROM blocks%') \
             ORDER BY query_start_time_microseconds",
            9,
        )
        .await;
    let order: Vec<&str> = logged
        .iter()
        .map(|(q, _)| q.trim_end().trim_end_matches('\''))
        .collect();
    let begin = [
        "SELECT 'held 1",
        "INSERT INTO blocks SELECT ",
        "INSERT INTO blocks SELECT ",
        "SELECT 'held 3",
        "INSERT INTO blocks SELECT ",
        "SELECT 'held 4",
        "SELECT n FROM blocks",
        "SELECT 'held 5",
        "SELECT n FROM blocks ORDER BY n DESC",
    ];
    assert_eq!(order.len(), begin.len(), "{order:?}");
    for (got, begin) in order.iter().zip(begin) {
        assert!(got.starts_with(begin), "{order:?}");
    }
    for (query, id) in &logged {
        let kind = match query {
            q if q.starts_with("INSERT") => "block",
            q if q.contains("DESC") => "file",
            q if q.starts_with("SELECT n") => "read",
            _ => continue,
        };
        assert!(
            id.starts_with(&format!("bulk:{}:{kind}.", db.name())),
            "{id}"
        );
    }
}

// Property (hostile input): a named parameter is a value, never text of the statement: a string with a quote, a `;`, a
// backslash, a tab, a line break and a `?` comes back as it was, alone and in an `Array`; so do 2^64 − 1, a list of
// numbers, an empty list and a `Bool`; a `?` of the SQL text stays a `?`. A value that is not of the type the SQL
// names, and a parameter of the SQL with no value, are refused with the engine's error, which names the statement.
// Source of truth: the values sent.
#[tokio::test]
async fn params_are_values() {
    let db = TempDb::new().await;
    let pg = collect(&db).await;
    let job = job(&db);
    with_go_ahead(&pg, async {
        let hostile = "'); DROP TABLE x; -- \\ \t \n ? {n:UInt64}";
        let text = [("s", hostile.into())];
        let text = run::rows::<String>(job, "SELECT {s:String}", &text, "text");
        assert_eq!(text.await.unwrap(), [hostile]);
        let list = [("list", vec![hostile, ""].into())];
        let texts = "SELECT arrayJoin({list:Array(String)})";
        let texts = run::rows::<String>(job, texts, &list, "texts");
        assert_eq!(texts.await.unwrap(), [hostile, ""]);
        let numbers = "SELECT arrayJoin({list:Array(UInt32)})";
        for months in [vec![202_601_u32, 202_602], vec![]] {
            let list = [("list", months.clone().into())];
            let got = run::rows::<u32>(job, numbers, &list, "numbers");
            assert_eq!(got.await.unwrap(), months);
        }
        let last = [("n", u64::MAX.into())];
        let last = run::rows::<u64>(job, "SELECT {n:UInt64}", &last, "last");
        assert_eq!(last.await.unwrap(), [u64::MAX]);
        let (flag, mark) = ([("b", true.into())], "SELECT {b:Bool}, '?'");
        let mark = run::rows::<(bool, String)>(job, mark, &flag, "mark");
        assert_eq!(mark.await.unwrap(), [(true, "?".to_owned())]);
        let refused = run::rows::<u8>(
            job,
            "SELECT {n:UInt8}",
            &[("n", "1; SELECT 2".into())],
            "typed",
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(refused.contains("the job statement typed"), "{refused}");
        assert!(refused.contains("BAD_QUERY_PARAMETER"), "{refused}");
        let missing = run::rows::<u8>(job, "SELECT {n:UInt8}", &[], "missing");
        let missing = missing.await.unwrap_err().to_string();
        assert!(missing.contains("the job statement missing"), "{missing}");
        assert!(missing.contains("UNKNOWN_QUERY_PARAMETER"), "{missing}");
    })
    .await;
}

/// The counts of `rows`, one `created_at` per row, as `count` gives them for `k`: a cell above `k` has its parts.
fn counted(rows: &[u64], k: u64) -> Counts {
    let of = |width: u64, keep: &dyn Fn(u64) -> bool| {
        let mut cells = BTreeMap::new();
        for t in rows.iter().filter(|t| keep(**t)) {
            *cells.entry(t - t % width).or_insert(0) += 1;
        }
        cells
    };
    let hours = of(3600, &|_| true);
    let minutes = of(60, &|t| hours[&(t - t % 3600)] > k);
    let seconds = of(1, &|t| minutes.get(&(t - t % 60)).is_some_and(|n| *n > k));
    Counts {
        hours,
        minutes,
        seconds,
    }
}

/// A name, the groups of rows (`at`), and the slices of at most 10 rows that hold them.
type Case = (&'static str, Vec<Vec<u64>>, Vec<Slice>);

/// `n` rows at the second `t`.
fn at(t: u64, n: usize) -> Vec<u64> {
    vec![t; n]
}

// Property: whole hours pack into slices of at most K rows, the oldest first; an hour above K is split by minute, then
// by second; a second above K is one slice; every row is in exactly one slice, also at 0 and at 2^64 − 1, and an hour
// at K is not split. Source of truth: the slices written by hand from docs/spec/statistics.md#slices for rows whose
// seconds are given here, and the rows themselves, counted again in each slice.
#[test]
fn slices_pack_hours() {
    const H: u64 = 3600;
    let slice = Slice::new;
    let cases: [Case; 7] = [
        ("no row", vec![], vec![]),
        (
            "hours pack up to K, and an hour at K fits alone",
            vec![at(5, 4), at(H, 6), at(3 * H + 7, 1), at(9 * H, 10)],
            vec![
                slice(0, 2 * H - 1),
                slice(3 * H, 4 * H - 1),
                slice(9 * H, 10 * H - 1),
            ],
        ),
        (
            "an hour above K by minute",
            vec![at(H, 5), at(H + 60, 6), at(H + 3599, 4), at(2 * H, 1)],
            vec![
                slice(H, H + 59),
                slice(H + 60, 2 * H - 1),
                slice(2 * H, 3 * H - 1),
            ],
        ),
        (
            "a minute above K by second, and a second above K alone",
            vec![
                at(H, 1),
                at(H + 1, 25),
                at(H + 2, 9),
                at(H + 59, 1),
                at(H + 60, 1),
            ],
            vec![
                slice(H, H),
                slice(H + 1, H + 1),
                slice(H + 2, H + 59),
                slice(H + 60, H + 119),
            ],
        ),
        (
            "months apart",
            vec![at(1_600_000_000, 1), at(1_790_000_000, 1)],
            vec![slice(1_599_998_400, 1_790_002_799)],
        ),
        (
            "the first and the last second",
            vec![at(0, 1), at(u64::MAX, 1)],
            vec![slice(0, u64::MAX)],
        ),
        (
            "the last second above K",
            vec![at(u64::MAX, 11), at(u64::MAX - 1, 1)],
            vec![slice(u64::MAX - 1, u64::MAX - 1), slice(u64::MAX, u64::MAX)],
        ),
    ];
    for (name, rows, expected) in cases {
        let rows = rows.concat();
        let got = run::slices(&counted(&rows, 10).cells(10), 10);
        assert_eq!(got, expected, "{name}");
        let inside = |s: &Slice| rows.iter().filter(|t| (s.a..=s.b).contains(t)).count();
        assert_eq!(got.iter().map(inside).sum::<usize>(), rows.len(), "{name}");
        assert!(
            got.iter().all(|s| inside(s) <= 10 || s.a == s.b),
            "{name}: a slice above K is one second"
        );
    }
    // Smaller slices than the count knew of: an hour goes as if its rows lay evenly in its time, down to one second, and
    // the seconds that are left go with the next cells.
    let counts = counted(&[at(H, 8), at(2 * H, 3), at(3 * H, 1)].concat(), 10);
    let cells = counts.cells(10);
    let half = H + H / 2;
    let halves = [
        slice(H, half - 1),
        slice(half, 2 * H - 1),
        slice(2 * H, 4 * H - 1),
    ];
    assert_eq!(run::slices(&cells, 4), halves);
    let rest = [slice(H, H + 3_149), slice(H + 3_150, 4 * H - 1)];
    assert_eq!(run::slices(&cells, 7), rest);
    let second = [
        run::Cell { a: 5, b: 5, n: 9 },
        run::Cell { a: 6, b: 7, n: 9 },
    ];
    assert_eq!(
        run::slices(&second, 1),
        [slice(5, 5), slice(6, 6), slice(7, 7)]
    );
}

// Property: `count` gives the cells that `slices` needs: the rows of both record tables together, of the insert days
// asked for and of the range asked for, by hour, with the minutes of an hour above K and the seconds of a minute above
// K; the slices cut from them hold each row once, at most K of them. Source of truth: the rows that the test writes,
// counted again by the test's own SQL inside each slice.
#[tokio::test]
async fn counts_split_wide_hours() {
    const HOUR: u64 = 1_790_002_800;
    let db = TempDb::new().await;
    let pg = collect(&db).await;
    // On insert day 20001: 3 events and 30 sightings in one hour, 20 of them in one minute and 12 in one second; an
    // event at the last second that a relay can send. Outside the count: an insert day before and one after.
    let sightings = |ins: u16, first: u64, step: u64, n: u64| {
        format!(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, kind, ins) \
             SELECT {first} + number * {step}, reinterpretAsFixedString(toUInt256(number + {first} * 1000)), 1, 'live', \
             0, 0, 1, {ins} FROM numbers({n})"
        )
    };
    let events = |ins: u16, first: u64, n: u64| {
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, ins, content_len, level) \
             SELECT 1, toFixedString('a', 32), {first} + number, \
             reinterpretAsFixedString(toUInt256(number + {ins})), {ins}, 0, 'meta' FROM numbers({n})"
        )
    };
    for sql in [
        sightings(20_001, HOUR + 60, 1, 8),
        sightings(20_001, HOUR + 90, 0, 12),
        sightings(20_001, HOUR + 600, 60, 10),
        sightings(20_000, HOUR, 1, 50),
        sightings(20_002, HOUR, 1, 50),
        events(20_001, HOUR, 3),
        events(20_001, u64::MAX, 1),
        events(20_002, HOUR, 5),
    ] {
        exec(&db, &sql).await;
    }
    let job = job(&db);
    let both = [("sightings", 1), ("events", 1)];
    let counts = run::count(job, &both, (20_001, 20_001), 0..=u64::MAX, 10);
    let counts = with_go_ahead(&pg, counts).await.unwrap();
    let last_hour = u64::MAX - u64::MAX % 3600;
    assert_eq!(counts.hours, BTreeMap::from([(HOUR, 33), (last_hour, 1)]));
    assert_eq!(counts.minutes.len(), 12);
    assert_eq!(counts.minutes[&(HOUR + 60)], 20);
    assert_eq!(counts.seconds.len(), 9);
    assert_eq!(counts.seconds[&(HOUR + 90)], 12);
    let mut inside = Vec::new();
    for s in run::slices(&counts.cells(10), 10) {
        let n: u64 = db
            .clickhouse()
            .query(
                "SELECT count() FROM (SELECT created_at FROM sightings WHERE ins = 20001 \
                 UNION ALL SELECT created_at FROM events WHERE ins = 20001) WHERE created_at BETWEEN ? AND ?",
            )
            .bind(s.a)
            .bind(s.b)
            .fetch_one()
            .await
            .unwrap();
        assert!(
            n <= 10 || (s.a, s.b) == (HOUR + 90, HOUR + 90),
            "{s:?}: {n}"
        );
        inside.push(n);
    }
    assert_eq!(inside.iter().sum::<u64>(), 34, "{inside:?}");

    // A row of a table can be more than one of K.
    let weighed = [("sightings", 1), ("events", 3)];
    let counts = run::count(job, &weighed, (20_001, 20_001), 0..=u64::MAX, 100);
    let counts = with_go_ahead(&pg, counts).await.unwrap();
    assert_eq!(counts.hours, BTreeMap::from([(HOUR, 39), (last_hour, 3)]));

    // One table, several insert days, one range: what a rebuild of a table that reads `events` alone counts.
    let counts = run::count(job, &[("events", 1)], (0, 20_002), HOUR..=HOUR + 3599, 10);
    let counts = with_go_ahead(&pg, counts).await.unwrap();
    assert_eq!(counts.hours, BTreeMap::from([(HOUR, 8)]));
    assert_eq!((counts.minutes.len(), counts.seconds.len()), (0, 0));
}

/// The rows of `table` in this order: month, key, value.
async fn months(db: &TempDb, table: &str) -> Vec<(u32, String, u64)> {
    db.clickhouse()
        .query(&format!(
            "SELECT month, k, n FROM {table} ORDER BY month, k, n"
        ))
        .fetch_all()
        .await
        .unwrap()
}

fn cells(rows: &[(u32, &str, u64)]) -> Vec<(u32, String, u64)> {
    rows.iter().map(|&(m, k, n)| (m, k.to_owned(), n)).collect()
}

async fn parts(db: &TempDb, table: &str) -> u64 {
    db.clickhouse()
        .query("SELECT count() FROM system.parts WHERE database = currentDatabase() AND table = ? AND active")
        .bind(table)
        .fetch_one()
        .await
        .unwrap()
}

/// The statements that changed `table` so far, as the door sent them: the words after its name.
async fn changes(db: &TempDb, start: &str, n: usize) -> Vec<String> {
    let ids: Vec<(String, String)> = db
        .query_log(
            &format!(
                "SELECT query, query_id FROM system.query_log WHERE type = 'QueryFinish' AND current_database = ? \
                 AND startsWith(query, '{start}') ORDER BY query_start_time_microseconds"
            ),
            n,
        )
        .await;
    ids.into_iter()
        .map(|(query, id)| {
            assert!(id.starts_with(&format!("bulk:{}:", db.name())), "{id}");
            query
                .strip_prefix(start)
                .unwrap()
                .split(" SETTINGS")
                .next()
                .unwrap()
                .trim()
                .to_owned()
        })
        .collect()
}

// Property: each step goes in place with one statement. `attach` adds the rows of a `<table>_next` that two inserts
// filled and that `settle` made one part, and an attach from an empty one changes nothing; `replace_partition`
// leaves no row of the old month, drops the month with no new row and leaves the other months; `exchange` puts the
// new table in place and drops the old one; a `<table>_next` left with other columns than the table, or with rows,
// is dropped and made again, and the attach succeeds. Source of truth: the rows that the test writes, read by its
// own client, `system.parts`, and `system.query_log`: the statements that changed each table.
#[tokio::test]
async fn place_is_one_statement() {
    let db = TempDb::new().await;
    let store = db.store();
    // An insert day. A `<table>_next` of an earlier definition is in the way.
    for sql in [
        "CREATE TABLE day (month UInt32, k String, n UInt64, ins UInt16) \
         ENGINE = ReplacingMergeTree ORDER BY (month, k, ins) SETTINGS storage_policy = 'derived'",
        "INSERT INTO day VALUES (202601, 'a', 1, 1)",
        "CREATE TABLE day_next (old String) ENGINE = MergeTree ORDER BY old",
        "INSERT INTO day_next VALUES ('left')",
    ] {
        exec(&db, sql).await;
    }
    let next = place::next(store, "day").await.unwrap();
    exec(&db, "SYSTEM STOP MERGES day_next").await;
    exec(&db, "INSERT INTO day_next VALUES (202601, 'a', 2, 2)").await;
    exec(&db, "INSERT INTO day_next VALUES (202602, 'b', 3, 2)").await;
    assert_eq!(parts(&db, "day_next").await, 2);
    exec(&db, "SYSTEM START MERGES day_next").await;
    let next = place::settle(store, next).await.unwrap();
    assert_eq!(parts(&db, "day_next").await, 1);
    place::attach(store, next, 0).await.unwrap();
    let day = cells(&[(202_601, "a", 1), (202_601, "a", 2), (202_602, "b", 3)]);
    assert_eq!(months(&db, "day").await, day);
    // The next step begins with no row of the last one, and has none to attach.
    let next = place::next(store, "day").await.unwrap();
    assert_eq!(months(&db, "day_next").await, []);
    let next = place::settle(store, next).await.unwrap();
    place::attach(store, next, 0).await.unwrap();
    assert_eq!(months(&db, "day").await, day);
    let attach = "ATTACH PARTITION ALL FROM day_next";
    assert_eq!(changes(&db, "ALTER TABLE day ", 2).await, [attach, attach]);

    // A month of a monthly table.
    for sql in [
        "CREATE TABLE monthly (month UInt32, k String, n UInt64) ENGINE = MergeTree PARTITION BY month \
         ORDER BY (month, k) SETTINGS storage_policy = 'derived'",
        "INSERT INTO monthly VALUES (202601, 'x', 1)",
        "INSERT INTO monthly VALUES (202602, 'a', 1), (202602, 'gone', 1)",
        "INSERT INTO monthly VALUES (202602, 'gone too', 1)",
    ] {
        exec(&db, sql).await;
    }
    let next = place::next(store, "monthly").await.unwrap();
    exec(&db, "INSERT INTO monthly_next VALUES (202602, 'a', 5)").await;
    exec(&db, "INSERT INTO monthly_next VALUES (202602, 'b', 6)").await;
    let next = place::settle(store, next).await.unwrap();
    place::replace_partition(store, next, 202_602, 0)
        .await
        .unwrap();
    let kept = (202_601, "x", 1);
    assert_eq!(
        months(&db, "monthly").await,
        cells(&[kept, (202_602, "a", 5), (202_602, "b", 6)])
    );
    // A run with no row for the month: the month goes, and once more with nothing left to drop.
    for _ in 0..2 {
        let next = place::next(store, "monthly").await.unwrap();
        let next = place::settle(store, next).await.unwrap();
        place::replace_partition(store, next, 202_602, 0)
            .await
            .unwrap();
        assert_eq!(months(&db, "monthly").await, cells(&[kept]));
    }
    assert_eq!(
        changes(&db, "ALTER TABLE monthly ", 3).await,
        [
            "REPLACE PARTITION ID '202602' FROM monthly_next",
            "DROP PARTITION ID '202602'",
            "DROP PARTITION ID '202602'",
        ]
    );

    // A whole table.
    let next = place::next(store, "day").await.unwrap();
    exec(&db, "INSERT INTO day_next VALUES (202603, 'c', 9, 3)").await;
    let next = place::settle(store, next).await.unwrap();
    place::exchange(store, next, 0).await.unwrap();
    assert_eq!(months(&db, "day").await, cells(&[(202_603, "c", 9)]));
    let left = "SELECT count() FROM system.tables WHERE database = currentDatabase() AND name IN ('day_next', 'day_whole')";
    let left: u64 = db.clickhouse().query(left).fetch_one().await.unwrap();
    assert_eq!(left, 0);
    assert_eq!(
        changes(&db, "EXCHANGE TABLES day_whole ", 1).await,
        ["AND day"]
    );
}

/// The settings of `table`, in no order: a change of one can write them in another one.
async fn settings(db: &TempDb, table: &str) -> BTreeSet<String> {
    let sql =
        "SELECT engine_full FROM system.tables WHERE database = currentDatabase() AND name = ?";
    let query = db.clickhouse().query(sql).bind(table);
    let engine: String = query.fetch_one().await.unwrap();
    let (_, settings) = engine.split_once(" SETTINGS ").unwrap();
    settings.split(", ").map(str::to_owned).collect()
}

// Property: no insert into a `<table>_next`, nor into the `<table>_slice` that is made as it, syncs a file; `settle` then
// syncs every file of the one part that it leaves, also when an earlier merge left one part. In place the table has that
// part alone, none that the merge replaced, and the settings that it had, so the next insert into it is synced. The
// `<table>_whole` of a run that stopped goes when the next step begins. Source of truth: the counters `FileSync` and `DirectorySync` of each statement in `system.query_log`, `system.parts`, and the
// settings of the table before the step.
#[tokio::test]
async fn the_rows_of_a_step_are_synced_once() {
    let db = TempDb::new().await;
    let store = db.store();
    exec(
        &db,
        "CREATE TABLE day (k UInt32, n UInt64) ENGINE = SummingMergeTree ORDER BY k \
         SETTINGS index_granularity = 1024, fsync_after_insert = 1, fsync_part_directory = 1, \
         min_rows_to_fsync_after_merge = 1, storage_policy = 'derived'",
    )
    .await;
    let before = settings(&db, "day").await;
    // Not by `VALUES`, whose rows another query of the engine writes.
    let insert = async |table: &str, k: u32| {
        exec(
            &db,
            &format!("INSERT INTO {table} SELECT {k}, 1 FROM numbers(2)"),
        )
        .await;
    };
    // A run that stopped after its exchange left the old table.
    exec(&db, "CREATE TABLE day_whole AS day").await;
    let next = place::next(store, "day").await.unwrap();
    let left = "SELECT count() FROM system.tables WHERE database = currentDatabase() AND name = 'day_whole'";
    let left: u64 = db.clickhouse().query(left).fetch_one().await.unwrap();
    assert_eq!(left, 0);
    exec(&db, "CREATE TABLE day_slice AS day_next").await;
    for table in ["day_next", "day_slice"] {
        for k in 0..3 {
            insert(table, k).await;
        }
    }
    exec(&db, "OPTIMIZE TABLE day_next FINAL").await;
    let next = place::settle(store, next).await.unwrap();
    place::exchange(store, next, 0).await.unwrap();
    let parts = "SELECT sum(files), count(), countIf(active) FROM system.parts \
                 WHERE database = currentDatabase() AND table = 'day'";
    let (files, parts, active): (u64, u64, u64) =
        db.clickhouse().query(parts).fetch_one().await.unwrap();
    assert_eq!((parts, active), (1, 1));
    assert_eq!(settings(&db, "day").await, before);
    insert("day", 9).await;

    let syncs: Vec<(String, u64, u64)> = db
        .query_log(
            "SELECT query, ProfileEvents['FileSync'], ProfileEvents['DirectorySync'] FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? AND query_kind IN ('Insert', 'Optimize') \
               AND match(query, '^(INSERT INTO|OPTIMIZE TABLE) day') ORDER BY event_time_microseconds",
            9,
        )
        .await;
    let [fill @ .., _, settle, after] = &syncs[..] else {
        panic!("{syncs:?}");
    };
    assert_eq!(fill.len(), 6, "{syncs:?}");
    for (query, files, directories) in fill {
        assert_eq!((*files, *directories), (0, 0), "{query}");
    }
    assert!(settle.1 >= files, "{settle:?} of {files}");
    assert!(after.1 > 0 && after.2 > 0, "{after:?}");
}

// Property (race): a removal of an author that began while a step had the rows of that author writes the counts of others
// into `author_counts_next` after `settle`. They are synced too before they go in place, so a power loss takes no row of a
// table that is `ok`. Source of truth: the counter `FileSync` of the statements in `system.query_log`, from the insert of
// the removal to the attach, and the row written here.
#[tokio::test]
async fn the_counts_of_others_are_synced_too() {
    let db = TempDb::new().await;
    let store = db.store();
    let key = "07".repeat(32);
    let next = place::next(store, "author_counts").await.unwrap();
    // Three notes and one reply of the author, and five reactions of others to it.
    let row = format!(
        "INSERT INTO author_counts_next SELECT unhex('{key}'), 20000, 1700000000, 3, 1, 5, 0, 0"
    );
    exec(&db, &row).await;
    let next = place::settle(store, next).await.unwrap();
    let removal = format!(
        "INSERT INTO prune_log SELECT 1, now64(3), 'author', '\"{key}\"', [], 'running', 1, 0, now64(3)"
    );
    exec(&db, &removal).await;
    place::attach(store, next, 20_000).await.unwrap();

    let sql = "SELECT posts, replies, reactions_recd FROM author_counts FINAL";
    let rows: Vec<(u64, u64, u64)> = db.clickhouse().query(sql).fetch_all().await.unwrap();
    assert_eq!(rows, [(0, 0, 5)]);
    let files = "SELECT max(files) FROM system.parts \
                 WHERE database = currentDatabase() AND table = 'author_counts' AND active AND rows > 0";
    let files: u64 = db.clickhouse().query(files).fetch_one().await.unwrap();
    let mut syncs: Vec<(String, u64)> = db
        .query_log(
            "SELECT query, ProfileEvents['FileSync'] FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? AND query_kind IN ('Insert', 'Optimize') \
               AND match(query, '^(INSERT INTO|OPTIMIZE TABLE) author_counts_next') ORDER BY event_time_microseconds",
            3,
        )
        .await;
    let after = syncs.split_off(2);
    let own = "REPLACE (18446744073709551615 AS first_ca";
    assert!(after[0].0.contains(own), "{after:?}");
    let synced: u64 = after.iter().map(|(_, files)| files).sum();
    assert!(synced >= files, "{synced} of {files} files: {after:?}");
}

// Property (restricted): a user that may read and insert but not create, drop or alter cannot begin a step nor put one
// in place, and each refusal leaves the table as it was; the same step as the owner of the tables then succeeds. Source
// of truth: the engine's refusal, and the rows of the table read by the test's own client.
#[tokio::test]
async fn a_refused_step_changes_nothing() {
    let db = TempDb::new().await;
    let store = db.store();
    exec(
        &db,
        "CREATE TABLE day (month UInt32, k String, n UInt64) ENGINE = MergeTree ORDER BY (month, k)",
    )
    .await;
    exec(&db, "INSERT INTO day VALUES (202601, 'a', 1)").await;
    let before = months(&db, "day").await;
    let limited = db.store_as("collect").await;
    let denied = |e: bigbrotr_jobs::Error| {
        let e = e.to_string();
        assert!(e.contains("ACCESS_DENIED"), "{e}");
    };
    denied(place::next(&limited, "day").await.unwrap_err());
    for way in 0..3 {
        let next = place::next(store, "day").await.unwrap();
        exec(&db, "INSERT INTO day_next VALUES (202601, 'b', 2)").await;
        let next = place::settle(store, next).await.unwrap();
        let refused = match way {
            0 => place::attach(&limited, next, 0).await,
            1 => place::replace_partition(&limited, next, 202_601, 0).await,
            _ => place::exchange(&limited, next, 0).await,
        };
        denied(refused.unwrap_err());
        assert_eq!(months(&db, "day").await, before);
    }
    let next = place::next(store, "day").await.unwrap();
    exec(&db, "INSERT INTO day_next VALUES (202601, 'b', 2)").await;
    let next = place::settle(store, next).await.unwrap();
    place::attach(store, next, 0).await.unwrap();
    assert_eq!(
        months(&db, "day").await,
        cells(&[(202_601, "a", 1), (202_601, "b", 2)])
    );
}

// Property: an exchange is on the disk before the state of the table is: after it ClickHouse writes the definition of the
// table again and syncs that, which takes the exchange along (docs/spec/code.md#power-cut, form `exchange`, with a disk);
// the exchange itself syncs nothing. The table keeps its settings. Source of truth: the statements that changed the table,
// in the order of the engine, each with its counter `FileSync`, and the rows and settings of the table.
#[tokio::test]
async fn an_exchange_is_on_the_disk() {
    let db = TempDb::new().await;
    let made = "MergeTree ORDER BY (month, k) SETTINGS min_rows_to_fsync_after_merge = 1, index_granularity = 8192";
    let create = format!("CREATE TABLE day (month UInt32, k String, n UInt64) ENGINE = {made}");
    exec(&db, &create).await;
    let next = place::next(db.store(), "day").await.unwrap();
    exec(&db, "INSERT INTO day_next VALUES (202601, 'a', 1)").await;
    let next = place::settle(db.store(), next).await.unwrap();
    place::exchange(db.store(), next, 0).await.unwrap();
    assert_eq!(months(&db, "day").await, cells(&[(202_601, "a", 1)]));
    let engine =
        "SELECT engine_full FROM system.tables WHERE database = currentDatabase() AND name = 'day'";
    let engine: String = db.clickhouse().query(engine).fetch_one().await.unwrap();
    assert_eq!(engine, made);
    let changes: Vec<(String, bool)> = db
        .query_log(
            "SELECT query_kind, ProfileEvents['FileSync'] > 0 FROM system.query_log \
             WHERE type = 'QueryFinish' AND current_database = ? AND match(query, '^(EXCHANGE TABLES day|ALTER TABLE .{0,1}day.{0,1} MODIFY)') \
             ORDER BY event_time_microseconds",
            2,
        )
        .await;
    assert_eq!(
        changes,
        [("Rename".to_owned(), false), ("Alter".to_owned(), true)]
    );
}

// Property: a step passes the drop limits of the engine: for a user whose limits are 1 byte, a plain `DROP TABLE` of a
// `<table>_next` with rows is refused, and `next`, a replaced month, a dropped month and an exchange succeed. Source of
// truth: docs/spec/data.md#drop-limits (the month replace of `prune::drops_pass_engine_limits`), and the engine's
// refusal read here.
#[tokio::test]
async fn place_passes_the_drop_limits() {
    let db = TempDb::new().await;
    let name = db.own("limits");
    for sql in [
        format!("CREATE SETTINGS PROFILE {name} SETTINGS max_partition_size_to_drop = 1, max_table_size_to_drop = 1"),
        format!(
            "CREATE USER {name} IDENTIFIED WITH sha256_password BY '{}' SETTINGS PROFILE {name}",
            db.clickhouse_password()
        ),
        format!("GRANT ALL ON {}.* TO {name}", db.name()),
        "CREATE TABLE monthly (month UInt32, k String, n UInt64) ENGINE = MergeTree PARTITION BY month \
         ORDER BY (month, k)"
            .to_owned(),
        "INSERT INTO monthly VALUES (202601, 'a', 1), (202602, 'a', 1)".to_owned(),
        "CREATE TABLE monthly_next AS monthly".to_owned(),
        "INSERT INTO monthly_next VALUES (202601, 'left', 1)".to_owned(),
    ] {
        exec(&db, &sql).await;
    }
    let store = db.store_as(&name).await;
    let steps = async {
        let plain = db.clickhouse_as(&name);
        let plain = plain.query("DROP TABLE monthly_next").execute().await;
        let next = place::next(&store, "monthly").await?;
        exec(&db, "INSERT INTO monthly_next VALUES (202601, 'b', 2)").await;
        let next = place::settle(&store, next).await?;
        place::replace_partition(&store, next, 202_601, 0).await?;
        let next = place::next(&store, "monthly").await?;
        let next = place::settle(&store, next).await?;
        place::replace_partition(&store, next, 202_602, 0).await?;
        let replaced = months(&db, "monthly").await;
        let next = place::next(&store, "monthly").await?;
        let next = place::settle(&store, next).await?;
        place::exchange(&store, next, 0).await?;
        Ok::<_, bigbrotr_jobs::Error>((plain, replaced))
    }
    .await;
    exec(&db, &format!("DROP USER {name}")).await;
    exec(&db, &format!("DROP SETTINGS PROFILE {name}")).await;
    let (plain, replaced) = steps.unwrap();
    let plain = plain.unwrap_err().to_string();
    assert!(
        plain.contains("TABLE_SIZE_EXCEEDS_MAX_DROP_SIZE_LIMIT"),
        "{plain}"
    );
    assert_eq!(replaced, cells(&[(202_601, "b", 2)]));
    assert_eq!(months(&db, "monthly").await, []);
}
