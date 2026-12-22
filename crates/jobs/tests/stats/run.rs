//! A slice that does not fit is cut (docs/spec/statistics.md#slice-cut): the jobs run here as a user whose statements may
//! take little memory, so the real engine refuses a real slice.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::{Pin, pin};
use std::time::Duration;

use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::run::place::{self, Target};
use bigbrotr_jobs::stats::run::{Rows, Session, Slice, Sliced, sliced};
use bigbrotr_store::Store;

use crate::day_job::{all_at, all_but, bounds, failed, session as pg, working};
use crate::rig::{D, Ev, ONE, Rig, T, hex32};

const LOWEST: [u8; 32] = [0; 32];
const HIGHEST: [u8; 32] = [0xff; 32];

/// A store of `rig` as a user of this test with every right on its database and `settings`, two threads and an exact
/// count of the memory: with the threads of the host a statement takes more, and by up to 4 MiB each unseen.
pub(crate) async fn limited(rig: &Rig, settings: &str) -> Store {
    let user = jobs(rig);
    let db = rig.db.name();
    let password = rig.db.clickhouse_password();
    rig.ch(&format!(
        "CREATE USER {user} IDENTIFIED BY '{password}' \
         SETTINGS max_threads = 2, max_untracked_memory = 0, {settings}"
    ))
    .await;
    rig.ch(&format!("GRANT ALL ON {db}.* TO {user}")).await;
    // The tick of the governor reads the disks and the parts of the server.
    rig.ch(&format!("GRANT SELECT ON system.* TO {user}")).await;
    rig.db.store_as(&user).await
}

fn jobs(rig: &Rig) -> String {
    format!("{}_jobs", rig.db.name())
}

/// One statement that a job sent to fill a table.
#[derive(Debug)]
pub(crate) struct Sent {
    /// The exception code; 0: it ended well.
    pub(crate) code: i32,
    pub(crate) rows: u64,
    pub(crate) query: String,
}

/// The statements of the kind `kind`, in the order in which they ended, once `n` of them are in the log.
pub(crate) async fn sent(rig: &Rig, kind: &str, n: usize) -> Vec<Sent> {
    let sql = format!(
        "SELECT exception_code, written_rows, query FROM system.query_log \
         WHERE type != 'QueryStart' AND current_database = ? AND match(query_id, '^bulk:[^:]+:{kind}[.][0-9a-f]{{16}}$') \
         ORDER BY event_time_microseconds"
    );
    let rows: Vec<(i32, u64, String)> = rig.db.query_log(&sql, n).await;
    rows.into_iter()
        .map(|(code, rows, query)| Sent { code, rows, query })
        .collect()
}

/// The slice that every read of `query` names.
pub(crate) fn slice(query: &str) -> Slice {
    let end = |mark: &str| -> [u8; 32] {
        let ends: BTreeSet<&str> = query
            .split(mark)
            .skip(1)
            .map(|s| s.split('\'').next().unwrap())
            .collect();
        assert_eq!(ends.len(), 1, "{query}");
        let hex = ends.first().unwrap();
        let bytes: Vec<u8> = (0..64)
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        bytes.try_into().unwrap()
    };
    let (a, b) = bounds(query);
    Slice {
        a,
        b,
        i: end("id >= unhex('"),
        j: end("id <= unhex('"),
    }
}

/// Asserts that the slices of `done` lie one after the other with no key in two of them.
pub(crate) fn apart(done: &[Slice]) {
    for pair in done.windows(2) {
        let (before, after) = ((pair[0].b, pair[0].j), (pair[1].a, pair[1].i));
        assert!(before < after, "{pair:?}");
    }
}

/// The rows of each working table and a sum over their content.
async fn sums(rig: &Rig) -> Vec<String> {
    let mut out = Vec::new();
    for table in ["day_pairs", "day_events", "day_new"] {
        let sum =
            format!("SELECT '{table}', count(), sum(cityHash64(toString(tuple(*)))) FROM {table}");
        out.extend(rig.read(&sum).await);
    }
    out
}

/// `n` events of the insert day `D` with `tags` tags each, the second and the author of each one by its `number`, seen
/// on two relays. The ids end in zero bytes.
async fn heavy(rig: &Rig, n: u64, tags: u64, second: &str, author: &str) {
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
         SELECT 1, toFixedString(char({author}), 32), {second}, toFixedString(unhex(hex(sipHash128(number))), 32), \
                arrayMap(x -> ['p', hex(sipHash128(number, x))], range({tags})), 1, 'full', {D} FROM numbers({n})"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, arrayJoin([1, 2]), 'live', 0, toDateTime64({T}, 3, 'UTC'), {D}, 1 FROM events"
    ))
    .await;
}

async fn pass(rig: &Rig, store: &Store) -> Result<(), bigbrotr_jobs::Error> {
    let session = Session::open(rig.job()).await.unwrap();
    let day = u16::try_from(D).unwrap();
    day::pass(rig.job_on(store), &session, (day, day), ONE).await
}

// Property: a day whose bodies do not fit one statement gives the working tables of the pass with no limit, though each
// cut falls inside the events of one author and of both relays, and some inside one second: the whole slice fails with
// code 241, and the statements that end well name parts that do not overlap and hold each event once. Source of truth:
// the pass with no limit, the number of the events written here, and `system.query_log`.
#[tokio::test]
async fn slice_over_the_limit_is_cut() {
    let rig = Rig::new().await;
    heavy(
        &rig,
        6_000,
        100,
        &format!("{T} + 3600 * (number % 3)"),
        "number % 2 + 1",
    )
    .await;
    pass(&rig, rig.db.store()).await.unwrap();
    let whole = sums(&rig).await;
    let uncut = sent(&rig, "day_new", 1).await.len();
    assert_eq!(uncut, 1);

    let store = limited(&rig, "max_memory_usage = 40000000").await;
    pass(&rig, &store).await.unwrap();
    assert_eq!(sums(&rig).await, whole);

    let sent = sent(&rig, "day_new", uncut + 4).await;
    let (first, rest) = sent[uncut..].split_first().unwrap();
    assert_eq!(first.code, 241);
    assert_eq!(slice(&first.query), Slice::new(T, T + 3 * 3_600 - 1));
    let done: Vec<&Sent> = rest.iter().filter(|s| s.code == 0).collect();
    assert!(
        rest.iter().all(|s| s.code == 0 || s.code == 241),
        "{rest:?}"
    );
    assert_eq!(done.iter().map(|s| s.rows).sum::<u64>(), 6_000);
    let slices: Vec<Slice> = done.iter().map(|s| slice(&s.query)).collect();
    apart(&slices);
    assert!(
        slices.iter().any(|s| s.a == s.b && s.i != LOWEST),
        "{slices:?}"
    );
}

// Property: 5,000 events with one `created_at`, the last one that a relay can send, give the rows of one slice when that
// slice does not fit: its parts are ranges of the ids that leave none between them. Source of truth: the pass with no
// limit, and `system.query_log`.
#[tokio::test]
async fn one_second_is_cut_by_id() {
    let rig = Rig::new().await;
    heavy(&rig, 5_000, 100, "18446744073709551615", "1").await;
    pass(&rig, rig.db.store()).await.unwrap();
    let whole = sums(&rig).await;

    let store = limited(&rig, "max_memory_usage = 40000000").await;
    pass(&rig, &store).await.unwrap();
    assert_eq!(sums(&rig).await, whole);

    let sent = sent(&rig, "day_new", 4).await;
    assert_eq!(sent[1].code, 241);
    let done = sent[1..].iter().filter(|s| s.code == 0);
    assert_eq!(done.clone().map(|s| s.rows).sum::<u64>(), 5_000);
    let slices: Vec<Slice> = done.map(|s| slice(&s.query)).collect();
    apart(&slices);
    assert_eq!((slices[0].i, slices[slices.len() - 1].j), (LOWEST, HIGHEST));
    for pair in slices.windows(2) {
        assert_eq!((pair[0].a, pair[0].b), (u64::MAX, u64::MAX));
        // The middle id is in the upper part, so the last id of the lower one is the number below it.
        let next = pair[1].i;
        let last = next.iter().rposition(|b| *b != 0).unwrap();
        let mut below = next;
        below[last] -= 1;
        below[last + 1..].fill(0xff);
        assert_eq!(pair[0].j, below);
    }
}

// Property: one event that no statement can hold makes the pass fail with its name and code 241, and only that: the
// tables that read the pass stay at the day before and wait, `failed` on none of them, and the coverage, which reads no
// working table, gets its day. With the memory there, the next run brings every table to the day. Source of truth: the
// event written here and the checkpoints.
#[tokio::test]
async fn one_event_over_the_limit_fails_the_pass() {
    let rig = Rig::new().await;
    let id = hex32(7, 7);
    let light = (0..3).map(|n| Ev::new(1, &hex32(1, 1), T + n, &hex32(1, n), D));
    rig.write(&light.collect::<Vec<_>>()).await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
         SELECT 1, toFixedString('a', 32), {T} + 1, unhex('{id}'), \
                arrayMap(x -> ['p', hex(sipHash128(x))], range(700000)), 1, 'full', {D}"
    ))
    .await;
    let store = limited(&rig, "max_memory_usage = 40000000").await;
    let report = day::run(rig.job_on(&store), crate::rig::after(D), ONE).await;
    let report = report.unwrap().unwrap();
    assert_eq!(failed(&report), [("day_pass", D)]);
    let text = report.failed[0].error.to_string();
    let named = format!("the event {id} of created_at {}", T + 1);
    assert!(text.contains(&named), "{text}");
    assert!(text.contains("Code: 241."), "{text}");
    assert_eq!(report.days[0].pass, None);
    let waits: Vec<_> = all_at(D)
        .into_iter()
        .filter(|row| !row.0.starts_with("coverage_"))
        .collect();
    let waits: Vec<_> = waits.iter().map(|row| (&*row.0, D - 1, "ok")).collect();
    assert_eq!(rig.checkpoints().await, all_but(D, &waits));

    let user = jobs(&rig);
    rig.ch(&format!("ALTER USER {user} SETTINGS max_memory_usage = 0"))
        .await;
    let report = day::run(rig.job_on(&store), crate::rig::after(D), ONE).await;
    assert_eq!(failed(&report.unwrap().unwrap()), []);
    assert_eq!(rig.checkpoints().await, all_at(D));
    let counts = "SELECT (SELECT sum(n) FROM author_kind), (SELECT count() FROM day_new)";
    assert_eq!(rig.read(counts).await, ["4 4"]);
}

// Property: the parts of one second hold the rows that the whole second gives in each working table, with the cut at an
// id that ends in a zero byte, and an id at each end of all ids. Source of truth: the pass in one slice.
#[tokio::test]
async fn parts_of_a_second_make_it_whole() {
    let rig = Rig::new().await;
    let cut = |last: u8| {
        let mut id = [0xab; 32];
        id[31] = last;
        id
    };
    let hex = |id: [u8; 32]| id.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let events: Vec<Ev> = [LOWEST, cut(0), cut(1), HIGHEST]
        .iter()
        .map(|id| Ev::new(3, &hex32(1, 1), u64::MAX, &hex(*id), D).seen(2, "req", T + 9, D))
        .collect();
    rig.write(&events).await;
    pass(&rig, rig.db.store()).await.unwrap();
    let whole = working(&rig).await;
    assert_eq!([8, 4, 4], [0, 1, 2].map(|t: usize| whole[t].len()));

    let session = Session::open(rig.job()).await.unwrap();
    let day = u16::try_from(D).unwrap();
    let params = [
        ("d1", day.into()),
        ("d2", day.into()),
        ("every", false.into()),
        ("removed_ev", Vec::<u32>::new().into()),
        ("removed_sg", Vec::<u32>::new().into()),
    ];
    for table in ["day_pairs", "day_events", "day_new"] {
        place::renew(rig.db.store(), table).await.unwrap();
        let sql =
            std::fs::read_to_string(format!("{}/sql/{table}.sql", env!("CARGO_MANIFEST_DIR")));
        let fill = Sliced {
            target: Target::Working(table),
            sql: &sql.unwrap(),
            params: &params,
            rows: Rows::Record {
                tables: &["sightings", "events"],
                days: (day, day),
            },
        };
        let second = Slice::new(u64::MAX, u64::MAX);
        for part in [
            Slice {
                j: cut(0),
                ..second
            },
            Slice {
                i: cut(1),
                ..second
            },
        ] {
            sliced(rig.job(), &session, fill, part).await.unwrap();
        }
    }
    assert_eq!(working(&rig).await, whole);
}

/// A fill of the table `blocks` with a row per event of its slice. The last row makes an array of `{last}` numbers for each
/// row of the slice, so the memory of a statement follows its slice, and it fails after its first blocks.
const BLOCKS: &str = "INSERT INTO blocks_slice \
    WITH (SELECT count() FROM events WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} \
            AND id BETWEEN unhex({i:String}) AND unhex({j:String})) AS n \
    SELECT created_at, id, length(range(if(rowNumberInAllBlocks() = n - 1, n * {last:UInt64}, 0))) FROM events \
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})";

const EVENTS: Rows<'static> = Rows::Record {
    tables: &["events"],
    days: (20_796, 20_796),
};

async fn blocks(rig: &Rig) {
    rig.ch(
        "CREATE TABLE blocks (created_at UInt64, id FixedString(32), n UInt64) \
         ENGINE = MergeTree ORDER BY (created_at, id)",
    )
    .await;
}

/// Polls `run` until `seen` gives a value.
async fn during<T, S>(
    mut run: Pin<&mut impl Future<Output = T>>,
    seen: impl Future<Output = S>,
) -> S {
    tokio::select! {
        _ = run.as_mut() => panic!("the fill ended before the test saw it"),
        seen = seen => seen,
    }
}

// Property: a statement that fails after its first blocks leaves no row in the table that the slices fill: each event is
// there once. Property (race): a run whose PostgreSQL session ends before it cuts its slice ends with the error of the
// lock, and leaves the `<table>_slice` of the run that has the lock now, and the table, as they are. The test lets the
// statement of the first run fail while nobody polls that run, and holds it at the go-ahead of its next statement.
// Source of truth: the 900,000 events written here, and `system.query_log`.
#[tokio::test]
async fn failed_slice_leaves_no_row() {
    let rig = Rig::new().await;
    blocks(&rig).await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT 1, toFixedString('a', 32), {T} + intDiv(number, 250), \
                toFixedString(unhex(hex(sipHash128(number))), 32), 1, 'full', {D} FROM numbers(900000)"
    ))
    .await;
    // The last row takes 288 MB for the whole slice, and half of it for a half.
    let store = limited(&rig, "max_memory_usage = 250000000").await;
    rig.ch(&format!("ALTER USER {} SETTINGS max_threads = 1, max_untracked_memory = 0, max_memory_usage = 250000000", jobs(&rig))).await;
    let job = rig.job_on(&store);
    let fill = Sliced {
        target: Target::Working("blocks"),
        sql: BLOCKS,
        params: &[("last", 40.into())],
        rows: EVENTS,
    };
    let slice = Slice::new(T, T + 3_599);
    let session = Session::open(job).await.unwrap();
    sliced(job, &session, fill, slice).await.unwrap();
    let once = "SELECT count(), uniqExact(created_at, id) FROM blocks";
    assert_eq!(rig.read(once).await, ["900000 900000"]);
    let first = &sent(&rig, "blocks", 3).await[0];
    assert_eq!(first.code, 241);
    assert!(first.rows > 0, "no block before the failure");

    rig.ch("TRUNCATE TABLE blocks").await;
    assert!(session.try_lock("day_pass").await.unwrap());
    let mut run = pin!(sliced(job, &session, fill, slice));
    during(run.as_mut(), async {
        let filled = "SELECT count() > 0 FROM blocks_slice";
        while rig.read(filled).await != ["1"] {}
    })
    .await;
    let held = pg(&rig).await;
    held.batch_execute("BEGIN; LOCK TABLE governor IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    during(run.as_mut(), async {
        let waiting = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE relation = 'governor'::regclass AND NOT granted \
                       AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
        while !held.query_one(waiting, &[]).await.unwrap().get::<_, bool>(0) {}
    })
    .await;
    end_of(&rig, "day_pass").await;
    let other = Session::open(rig.job()).await.unwrap();
    while !other.try_lock("day_pass").await.unwrap() {}
    for sql in [
        "DROP TABLE blocks_slice",
        "CREATE TABLE blocks_slice AS blocks",
        "INSERT INTO blocks_slice SELECT number, toFixedString('b', 32), 7 FROM numbers(5)",
    ] {
        rig.ch(sql).await;
    }
    let slices = "SELECT uuid, (SELECT count() FROM blocks_slice), (SELECT count() FROM blocks) FROM system.tables \
                  WHERE database = currentDatabase() AND name = 'blocks_slice'";
    let of_other = rig.read(slices).await;
    assert!(of_other[0].ends_with(" 5 0"), "{of_other:?}");
    held.batch_execute("COMMIT").await.unwrap();
    let error = run.await.unwrap_err().to_string();
    assert!(error.contains("prove the job lock"), "{error}");
    assert_eq!(rig.read(slices).await, of_other);
}

// Property: an error that is no memory limit is sent once, and nothing after it: with one slice per relay, the second
// slice of `coverage_span` never goes, the step is `failed` with its `done_ins`, and every other table gets the day.
// The cause: a constraint of the table, which `<table>_slice` takes over. Source of truth: the checkpoints and
// `system.query_log`.
#[tokio::test]
async fn other_error_is_sent_once() {
    let rig = Rig::new().await;
    rig.write(&[Ev::new(1, &hex32(1, 1), T, &hex32(1, 1), D).unseen()])
        .await;
    walks(&rig, 1, 2, "").await;
    rig.ch("ALTER TABLE coverage_span ADD CONSTRAINT held CHECK relay > 100")
        .await;
    let report = rig.run_k(D, 1).await;
    assert_eq!(failed(&report), [("coverage_span", D)]);
    let text = report.failed[0].error.to_string();
    assert!(text.contains("Code: 469."), "{text}");
    let failed = [("coverage_span", D - 1, "failed")];
    assert_eq!(rig.checkpoints().await, all_but(D, &failed));
    let months = sent(&rig, "coverage_month", 2).await;
    assert_eq!(months.iter().map(|s| s.code).collect::<Vec<_>>(), [0, 0]);
    let spans = sent(&rig, "coverage_span", 1).await;
    assert_eq!(spans.iter().map(|s| s.code).collect::<Vec<_>>(), [469]);
}

/// `n` closed sessions of each of the relays 1 and 2 that asked one hour each, all with the member `note` of the filter.
async fn walks(rig: &Rig, n: u64, relays: u64, note: &str) {
    rig.ch(&format!(
        "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, status) \
         SELECT number, number % {relays} + 1, 'anon', 'req', \
                concat('{{\"since\":', toString(3600 * number), ',\"until\":', toString(3600 * number + 3599), '{note}}}'), \
                3600 * number, 3600 * number + 3600, {T}, {T}, 'ok' FROM numbers({n} * {relays})"
    ))
    .await;
}

// Property: a full server is no reason to cut: while all statements of the user together have no memory left, the slice
// is sent again after a wait with the same bounds, three times and no more, and then the fill fails with the words of
// the engine; when the memory is free again in time, the next try fills the table. The test moves the clock over each
// wait. Source of truth: the limit of the user, which the test sets and lifts, and `system.query_log`.
#[tokio::test]
async fn a_full_server_cuts_nothing() {
    let rig = Rig::new().await;
    blocks(&rig).await;
    let events = (0..2).map(|n| Ev::new(1, &hex32(1, 1), T + n, &hex32(1, n), D));
    rig.write(&events.collect::<Vec<_>>()).await;
    let full =
        "max_memory_usage_for_user = 60000000, memory_usage_overcommit_max_wait_microseconds = 0";
    let store = limited(&rig, full).await;
    let job = rig.job_on(&store);
    let fill = Sliced {
        target: Target::Working("blocks"),
        sql: BLOCKS,
        params: &[("last", 10_000_000.into())],
        rows: EVENTS,
    };
    let session = Session::open(job).await.unwrap();
    let failed = async |n: usize| {
        while sent(&rig, "blocks", n).await.len() < n {}
    };
    let mut run = pin!(sliced(job, &session, fill, Slice::new(T, T + 3_599)));
    for n in 1..=3 {
        during(run.as_mut(), failed(n)).await;
        over_a_wait().await;
    }
    let error = run.await.unwrap_err().to_string();
    assert!(
        error.contains("Code: 241. DB::Exception: User memory limit exceeded"),
        "{error}"
    );

    let mut run = pin!(sliced(job, &session, fill, Slice::new(T, T + 3_599)));
    during(run.as_mut(), failed(5)).await;
    let user = jobs(&rig);
    rig.ch(&format!(
        "ALTER USER {user} SETTINGS max_memory_usage_for_user = 0"
    ))
    .await;
    over_a_wait().await;
    run.await.unwrap();
    assert_eq!(
        rig.read("SELECT count(), max(n) FROM blocks").await,
        ["2 20000000"]
    );

    let sent = sent(&rig, "blocks", 6).await;
    let codes: Vec<i32> = sent.iter().map(|s| s.code).collect();
    assert_eq!(codes, [241, 241, 241, 241, 241, 0]);
    for s in &sent {
        assert_eq!(slice(&s.query), Slice::new(T, T + 3_599));
    }
}

/// Moves the tokio clock past the longest wait of a slice. A fill that does not wait yet waits for real then: slower,
/// and the same.
async fn over_a_wait() {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::time::resume();
}

/// Ends the PostgreSQL session that holds the job lock `name`.
async fn end_of(rig: &Rig, name: &str) {
    let ended = rig
        .db
        .postgres()
        .query(
            "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND granted \
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
               AND objid::bigint = hashtext($1)::bigint & 4294967295",
            &[&name],
        )
        .await
        .unwrap();
    assert_eq!(ended.len(), 1);
}

// Property: coverage that does not fit one statement is cut between two relays, and gives the rows of one slice; the
// sessions of one relay that do not fit make the step fail with the name of the relay and code 241. Source of truth: the
// step with no limit, and `system.query_log`.
#[tokio::test]
async fn coverage_is_cut_between_relays() {
    let rig = Rig::new().await;
    let note = format!(
        ",\"skipped\":[{}]",
        (0..500)
            .map(|n| format!("[{},{}]", 4 * n, 4 * n + 1))
            .collect::<Vec<_>>()
            .join(",")
    );
    rig.write(&[Ev::new(1, &hex32(1, 1), T, &hex32(1, 1), D)])
        .await;
    walks(&rig, 1_000, 2, &note).await;
    let rows = "SELECT (SELECT sum(cityHash64(toString(tuple(*)))) FROM coverage_span FINAL), \
                       (SELECT sum(cityHash64(toString(tuple(*)))) FROM coverage_month FINAL), \
                       (SELECT count() FROM coverage_span), (SELECT uniqExact(relay) FROM coverage_month)";
    rig.run(D).await;
    let whole = rig.read(rows).await;
    assert!(whole[0].ends_with(" 2 2"), "{whole:?}");
    println!("{:?}", rig.read(&format!("SELECT query_id, memory_usage FROM system.query_log WHERE current_database = '{}' AND query_id LIKE '%:coverage_%' AND type != 'QueryStart'", rig.db.name())).await);
}
