//! A slice that does not fit is cut (docs/spec/statistics.md#slice-cut): the jobs run here with statements that may
//! take little memory, so the real engine refuses a real slice.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::{Pin, pin};
use std::time::Duration;

use bigbrotr_jobs::stats::day;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::run::place::{self, Target};
use bigbrotr_jobs::stats::run::{Cell, Session, Slice, Sliced, count, each_sliced, sliced};
use bigbrotr_store::Store;
use tokio_postgres::Client;

use crate::authors::three_days;
use crate::day_job::{all_at, bounds, session as pg, working};
use crate::monthly::{self as months, TABLE};
use crate::overlap::{REPLICATION, REPLICATION_DIRECT};
use crate::rig::{self, D, DAY, Ev, ONE, Rig, T, WORKING, after, hex32};

const LOWEST: [u8; 32] = [0; 32];
const HIGHEST: [u8; 32] = [0xff; 32];

/// A store of `rig` whose jobs run under `settings`, with two threads and an exact count of the memory: with the
/// threads of the host a statement takes more, and by up to 4 MiB each unseen.
pub(crate) async fn limited(rig: &Rig, settings: &str) -> Store {
    let settings = format!("max_threads = 2, max_untracked_memory = 0, {settings}");
    rig.db.store_limited(&settings).await
}

/// The memory of one statement, with the spill at half of it (docs/spec/flow.md#jobs-limits).
pub(crate) fn memory(bytes: u64) -> String {
    format!(
        "max_memory_usage = {bytes}, max_bytes_before_external_group_by = {0}, \
         max_bytes_before_external_sort = {0}",
        bytes / 2
    )
}

/// The profile of `limited`.
pub(crate) fn jobs(rig: &Rig) -> String {
    rig.db.own("jobs")
}

/// One statement that a job sent to fill a table.
#[derive(Debug)]
pub(crate) struct Sent {
    /// The exception code; 0: it ended well.
    pub(crate) code: i32,
    pub(crate) rows: u64,
    pub(crate) query: String,
    /// The most memory that it had, and its `max_memory_usage`; 0: no limit.
    pub(crate) peak: u64,
    pub(crate) limit: u64,
}

impl Sent {
    /// It ended well, or the engine refused it its memory: one of the two codes of docs/spec/statistics.md#slice-cut.
    pub(crate) fn whole_or_cut(&self) -> bool {
        matches!(self.code, 0 | 241 | 734)
    }

    /// It kept to its limit, up to a tenth. A good end does not say it: the engine does not hold a statement that loads the
    /// dictionary `canon` to its limit.
    pub(crate) fn kept_its_limit(&self) -> bool {
        self.limit > 0 && self.peak <= self.limit + self.limit / 10
    }
}

/// The statements of the kind `kind`, in the order in which they ended, once `n` of them are in the log.
pub(crate) async fn sent(rig: &Rig, kind: &str, n: usize) -> Vec<Sent> {
    let sql = format!(
        "SELECT exception_code, written_rows, query, memory_usage, toUInt64OrZero(Settings['max_memory_usage']) \
         FROM system.query_log \
         WHERE type != 'QueryStart' AND current_database = ? AND match(query_id, '^bulk:[^:]+:{kind}[.][0-9a-f]{{16}}$') \
         ORDER BY event_time_microseconds"
    );
    let rows: Vec<(i32, u64, String, u64, u64)> = rig.db.query_log(&sql, n).await;
    let sent = |(code, rows, query, peak, limit)| Sent {
        code,
        rows,
        query,
        peak,
        limit,
    };
    rows.into_iter().map(sent).collect()
}

/// The bulk statements of `rig` that were refused their memory, or that held over a tenth more than `limit`: the engine
/// does not count each form in time, so a statement can end well above its limit.
pub(crate) async fn over_memory(rig: &Rig, limit: u64) -> Vec<String> {
    let sql = format!(
        "SELECT concat(splitByChar(':', query_id)[3], ' ', toString(exception_code), ' ', \
                       toString(intDiv(memory_usage, 1048576)), ' MiB') FROM system.query_log \
         WHERE type != 'QueryStart' AND current_database = ? AND startsWith(query_id, 'bulk:') \
           AND (exception_code IN (241, 734) OR memory_usage > {limit} + intDiv({limit}, 10)) ORDER BY 1"
    );
    rig.db.query_log(&sql, 0).await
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
    // A slice that is cut can give two rows of one key.
    let sum = "SELECT 'day_tags', count(), sum(cityHash64(toString(tuple(*)))) FROM \
               (SELECT facet, value, pk8, day, kind, fi, sum(n) FROM day_tags GROUP BY ALL)";
    out.extend(rig.read(sum).await);
    out
}

/// `n` events of the insert day `D` with a tag each, the second and the author of each one by its `number`, seen on two
/// relays. The ids end in zero bytes.
async fn heavy(rig: &Rig, n: u64, second: &str, author: &str) {
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
         SELECT 1, toFixedString(char({author}), 32), {second}, toFixedString(unhex(hex(sipHash128(number))), 32), \
                [['p', hex(sipHash128(number, 1))]], 1, 'full', {D} FROM numbers({n})"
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
    day::pass(rig.job_on(store), &session, &WORKING, (day, day), ONE)
        .await
        .map(|_| ())
}

// Property: a day whose pairs do not fit one statement gives the working tables of the pass with no limit, though each
// cut falls inside the events of one author and of both relays, and some inside one second: the whole slice fails with
// code 241, and the statements that end well name parts that do not overlap and hold each pair once. Source of truth:
// the pass with no limit, the number of the pairs written here, and `system.query_log`.
#[tokio::test]
async fn slice_over_the_limit_is_cut() {
    let rig = Rig::new().await;
    heavy(
        &rig,
        120_000,
        &format!("{T} + 3600 * (number % 3)"),
        "number % 2 + 1",
    )
    .await;
    pass(&rig, rig.db.store()).await.unwrap();
    let whole = sums(&rig).await;
    let uncut = sent(&rig, "day_pairs", 1).await.len();
    assert_eq!(uncut, 1);

    let store = limited(&rig, &memory(20_000_000)).await;
    pass(&rig, &store).await.unwrap();
    assert_eq!(sums(&rig).await, whole);

    let sent = sent(&rig, "day_pairs", uncut + 5).await;
    let [first, rest @ ..] = &sent[uncut..] else {
        panic!("{sent:?}");
    };
    assert_eq!(first.code, 241);
    assert_eq!(slice(&first.query), Slice::new(T, T + 3 * 3_600 - 1));
    let done: Vec<&Sent> = rest.iter().filter(|s| s.code == 0).collect();
    assert!(rest.iter().all(Sent::whole_or_cut), "{rest:?}");
    assert_eq!(done.iter().map(|s| s.rows).sum::<u64>(), 240_000);
    let slices: Vec<Slice> = done.iter().map(|s| slice(&s.query)).collect();
    apart(&slices);
    assert!(
        slices.iter().any(|s| s.a == s.b && s.i != LOWEST),
        "{slices:?}"
    );
}

// Property: after a slice that had to be cut the next one begins with the rows that fitted: the statements that found too
// little memory all name rows of the first slice, and the working tables are those of the pass with no limit. Source of
// truth: that pass, the days of the events written here, and `system.query_log`.
#[tokio::test]
async fn a_slice_begins_with_what_fitted() {
    const EVENTS: u64 = 40_000;
    let rig = Rig::new().await;
    let second = format!("{T} + 86400 * intDiv(number, {EVENTS}) + number % 3600");
    heavy(&rig, 4 * EVENTS, &second, "number % 200 + 1").await;
    pass(&rig, rig.db.store()).await.unwrap();
    let whole = sums(&rig).await;
    let uncut = sent(&rig, "day_pairs", 1).await.len();

    // a slice of the pairs takes four times this number: the rows of one day of `created_at`, a body and two sightings for each event
    let store = limited(&rig, &memory(20_000_000)).await;
    let session = Session::open(rig.job()).await.unwrap();
    let day = u16::try_from(D).unwrap();
    let k = 3 * EVENTS / 4;
    let ran = day::pass(rig.job_on(&store), &session, &WORKING, (day, day), k).await;
    ran.unwrap();
    assert_eq!(sums(&rig).await, whole);

    let sent = sent(&rig, "day_pairs", uncut + 9).await;
    let (done, refused): (Vec<&Sent>, Vec<_>) = sent[uncut..].iter().partition(|s| s.code == 0);
    assert_eq!(done.iter().map(|s| s.rows).sum::<u64>(), 8 * EVENTS);
    apart(&done.iter().map(|s| slice(&s.query)).collect::<Vec<_>>());
    assert!(!refused.is_empty() && refused.iter().all(|s| s.whole_or_cut()));
    let last = refused.iter().map(|s| slice(&s.query).b).max();
    assert!(last < Some(T + 86_400), "{refused:?}");
}

/// Holds 8 bytes for each unit of `content_len`, for all the events of a block at once.
const WEIGHED: &str = "INSERT INTO blocks_slice SELECT created_at, id, arraySum(range(toUInt64(content_len))) FROM events \
                       WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} \
                         AND id BETWEEN unhex({i:String}) AND unhex({j:String})";

// Property: one second that a stranger made heavy, and that is cut many times, costs the slices after it nothing: they
// begin with the size of the light parts beside it, so each goes in halves at most, and each statement for it ends well.
// Source of truth: the events written here, and `system.query_log`. Red when a slice begins with its rows divided by the
// number of the statements that the one before it took.
#[tokio::test]
async fn a_heavy_second_costs_its_own_slice() {
    // An hour is a slice: 16 events a minute, or in the first one 64 in one second beside 56 such minutes.
    const AN_HOUR: u64 = 960;
    let rig = Rig::new().await;
    rig.ch(
        "CREATE TABLE blocks (created_at UInt64, id FixedString(32), n UInt64) \
         ENGINE = MergeTree ORDER BY (created_at, id)",
    )
    .await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT 1, toFixedString('a', 32), \
                {T} + if(number < 64, 10, 3600 * intDiv(number, {AN_HOUR}) \
                         + 60 * if(number < {AN_HOUR}, intDiv(number - 64, 16) + 1, intDiv(number % {AN_HOUR}, 16))), \
                toFixedString(unhex(hex(sipHash128(number))), 32), if(number < 64, 125000, 1), 'full', {D} \
         FROM numbers(5 * {AN_HOUR})"
    ))
    .await;
    // The heavy second takes at least 64 MB, and each minute beside it nothing.
    let store = limited(&rig, "max_memory_usage = 20000000").await;
    let job = rig.job_on(&store);
    let day = u16::try_from(D).unwrap();
    let fill = Sliced {
        target: Target::Working("blocks"),
        sql: WEIGHED,
        params: &[],
        tables: &[("events", 1)],
        days: (day, day),
    };
    let hours: Vec<Cell> = (0..5)
        .map(|hour| Cell {
            a: T + 3_600 * hour,
            b: T + 3_600 * hour + 3_599,
            n: AN_HOUR,
        })
        .collect();
    let session = Session::open(job).await.unwrap();
    each_sliced(job, &session, fill, &hours, (AN_HOUR, AN_HOUR))
        .await
        .unwrap();
    let once = "SELECT count(), uniqExact(created_at, id) FROM blocks";
    assert_eq!(rig.read(once).await, ["4800 4800"]);

    let sent = sent(&rig, "blocks", 12).await;
    let of = |hour: &Cell| -> Vec<i32> {
        let in_it = sent
            .iter()
            .filter(|s| (hour.a..=hour.b).contains(&slice(&s.query).a));
        in_it.map(|s| s.code).collect()
    };
    let first = of(&hours[0]);
    assert!(
        first.iter().filter(|code| **code == 0).count() >= 6,
        "{first:?}"
    );
    for hour in &hours[1..] {
        assert_eq!(of(hour), [0, 0]);
    }
}

// Property: a day whose authors do not fit one statement ends in one pass: the steps that hold them are cut, the spill
// that would hide it off, and their tables are those of a run with no limit. Source of truth: that run, and
// `system.query_log`, where the two with the longest rows were refused their memory.
#[tokio::test]
async fn a_day_of_many_authors_is_cut() {
    const STEPS: [&str; 6] = [
        "current",
        "author_counts",
        "author_kind",
        "author_relay",
        "author_day",
        "relay_declared",
    ];
    let rig = Rig::new().await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
         SELECT 30023, SHA256(toString(number)), {T} + number % 7200, SHA256(concat('id', toString(number))), \
                [['d', hex(SHA256(toString(number)))]], 1, 'full', {D} FROM numbers(120000)"
    ))
    .await;
    rig.ch(&format!(
        "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
         SELECT created_at, id, 1, 'live', 0, toDateTime64({T}, 3, 'UTC'), {D}, kind FROM events"
    ))
    .await;
    let sums = async || {
        let mut sums = Vec::new();
        for table in STEPS {
            // A plain MergeTree has no FINAL.
            let last = if table == "relay_declared" {
                ""
            } else {
                "FINAL"
            };
            let sum = format!("SELECT count(), sum(cityHash64(*)) FROM {table} {last}");
            sums.extend(rig.read(&sum).await);
            rig.ch(&format!("TRUNCATE TABLE {table}")).await;
        }
        sums
    };
    rig.run(D).await;
    let whole = sums().await;

    for table in rig::TABLES {
        // With this mark it is counted over all authors again.
        let is_marked = table == "relay_declared";
        let state = if is_marked { "failed" } else { "ok" };
        // the tables of the other steps have the day
        let done = if STEPS.contains(&table) { D - 1 } else { D };
        rig.checkpoint(table, done, state).await;
    }
    rig.ch("TRUNCATE TABLE day_new").await;
    let limit = "max_memory_usage = 40000000, max_bytes_before_external_group_by = 0, \
                 max_bytes_ratio_before_external_group_by = 0";
    let store = limited(&rig, limit).await;
    let report = day::run(rig.job_on(&store), after(D), ONE).await;
    let report = report.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    let passes = report.days.iter().filter(|done| done.pass.is_some());
    assert_eq!(passes.count(), 1);
    assert_eq!(rig.checkpoints().await, all_at(D));
    assert_eq!(sums().await, whole);
    for table in &STEPS[..2] {
        let sent = sent(&rig, table, 4).await;
        assert!(sent.iter().all(Sent::whole_or_cut), "{table}: {sent:?}");
        assert!(sent.iter().any(|sent| sent.code != 0), "{table}: {sent:?}");
    }
}

// Property: 40,000 events with one `created_at`, the last one that a relay can send, give the rows of one slice when that
// slice does not fit: its parts are ranges of the ids that leave none between them. Source of truth: the pass with no
// limit, and `system.query_log`.
#[tokio::test]
async fn one_second_is_cut_by_id() {
    let rig = Rig::new().await;
    heavy(&rig, 40_000, "18446744073709551615", "1").await;
    pass(&rig, rig.db.store()).await.unwrap();
    let whole = sums(&rig).await;

    let store = limited(&rig, &memory(20_000_000)).await;
    pass(&rig, &store).await.unwrap();
    assert_eq!(sums(&rig).await, whole);

    let sent = sent(&rig, "day_pairs", 5).await;
    let [_, first, rest @ ..] = &sent[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(first.code, 241);
    let done = rest.iter().filter(|s| s.code == 0);
    assert_eq!(done.clone().map(|s| s.rows).sum::<u64>(), 80_000);
    let slices: Vec<Slice> = done.map(|s| slice(&s.query)).collect();
    apart(&slices);
    assert_eq!((slices[0].i, slices[slices.len() - 1].j), (LOWEST, HIGHEST));
    for pair in slices.windows(2) {
        assert_eq!((pair[0].a, pair[0].b), (u64::MAX, u64::MAX));
        // The next part begins with the number after the last id of this one.
        let next = pair[1].i;
        let last = next.iter().rposition(|b| *b != 0).unwrap();
        let mut below = next;
        below[last] -= 1;
        below[last + 1..].fill(0xff);
        assert_eq!(pair[0].j, below);
    }
}

// Property (hostile): 40,000 events, each in an hour of its own from 2040 on, and as many before 2020, are two cells for
// maintain, which holds the cells, and not 80,000. Their pairs do not fit one statement, and the working tables are those
// of the pass with no limit: a slice is cut at its middle row, so few statements are refused, wherever a stranger puts the
// events in time. Source of truth: the pass with no limit, the numbers written here, and `system.query_log`.
#[tokio::test]
async fn events_far_from_every_month_are_cut() {
    const EACH: u64 = 40_000;
    let rig = Rig::new().await;
    let second = format!(
        "if(number < {EACH}, 2208988800 + 3600 * number, 1577836799 - 3600 * (number - {EACH}))"
    );
    heavy(&rig, 2 * EACH, &second, "1").await;
    let session = Session::open(rig.job()).await.unwrap();
    let day = u16::try_from(D).unwrap();
    let both = [("sightings", 1), ("events", 1)];
    let counts = count(rig.job(), &both, (day, day), 0..=u64::MAX, 10_000).await;
    let counts = counts.unwrap();
    let cells = BTreeMap::from([(0, 3 * EACH), (2_208_988_800, 3 * EACH)]);
    assert_eq!(counts.hours, cells);
    assert_eq!((counts.minutes.len(), counts.seconds.len()), (0, 0));

    pass(&rig, rig.db.store()).await.unwrap();
    let whole = sums(&rig).await;
    let uncut = sent(&rig, "day_pairs", 1).await.len();
    let store = limited(&rig, &memory(20_000_000)).await;
    let ran = day::pass(rig.job_on(&store), &session, &WORKING, (day, day), 60_000).await;
    ran.unwrap();
    assert_eq!(sums(&rig).await, whole);

    let sent = sent(&rig, "day_pairs", uncut + 4).await;
    let (done, refused): (Vec<&Sent>, Vec<_>) = sent[uncut..].iter().partition(|s| s.code == 0);
    assert_eq!(done.iter().map(|s| s.rows).sum::<u64>(), 4 * EACH);
    apart(&done.iter().map(|s| slice(&s.query)).collect::<Vec<_>>());
    assert!((1..=16).contains(&refused.len()), "{refused:?}");
    assert!(refused.iter().all(|s| s.whole_or_cut()), "{refused:?}");
}

/// Writes the events of `select` on the insert day `D`: the columns `number`, `by` (one author for each value), `kind` and
/// `tags`.
async fn events(rig: &Rig, select: &str) {
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content, content_len, level, ins) \
         SELECT kind, toFixedString(unhex(hex(sipHash128('author', by))), 32), {T} + number % {DAY}, \
                toFixedString(unhex(hex(sipHash128(kind, by, number))), 32), tags, '', 0, 'full', {D} FROM ({select})"
    ))
    .await;
}

/// Rebuilds `table` with no limit, then with half of the memory that its largest statement took and no spill: the rows are
/// the same, and the engine refused a statement. Half, because the peak of one statement moves by a quarter with the timing
/// of its threads: a limit near it can refuse nothing. The events of a test must make a part take much less than the whole,
/// or its parts are refused down to the smallest ones, which takes minutes.
async fn cut_equals_whole(rig: &Rig, table: &str) {
    // A rebuild first counts the days that wait, for every table.
    for table in rig::TABLES {
        rig.checkpoint(table, D, "ok").await;
    }
    let made = async |limit: u64| {
        let store = limited(rig, &format!("max_memory_usage = {limit}")).await;
        let names = [table];
        let run = rebuild::run(rig.job_on(&store), &names, Removed::Keep, after(D), ONE);
        let report = rig.beside_collect(Box::pin(run)).await.unwrap().unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        let of = format!("SELECT count(), sum(cityHash64(*)) FROM {table} FINAL");
        rig.read(&of).await
    };
    let whole = made(0).await;
    let peak: Vec<u64> = (rig.db)
        .query_log(
            &format!(
                "SELECT max(memory_usage) AS peak FROM system.query_log WHERE type = 'QueryFinish' \
                 AND current_database = ? AND match(query_id, '^bulk:[^:]+:{table}[.][0-9a-f]{{16}}$') HAVING peak > 0"
            ),
            1,
        )
        .await;
    assert_eq!(made(peak[0] / 2).await, whole);
    // The whole, the one refused and its two parts.
    let sent = sent(rig, table, 4).await;
    assert!(sent.iter().all(Sent::whole_or_cut), "{sent:?}");
    assert!(sent.iter().any(|sent| sent.code != 0), "{sent:?}");
}

// Property: the most cited events of a day are the same when their count does not fit and goes in ranges of its targets,
// and an event that has a place in one range alone is in no row. Source of truth: the rebuild with no limit, and the codes
// in `system.query_log`.
#[tokio::test]
async fn cited_day_in_parts() {
    let rig = Rig::new().await;
    let id = |n: &str| format!("lower(hex(SHA256(toString({n}))))");
    let quotes = format!(
        "arrayMap(i -> ['q', {}], range(100))",
        id("number * 100 + i")
    );
    let one = format!("[['e', {}]]", id("number % 9973"));
    for select in [
        format!("SELECT number, number AS by, 1 AS kind, {quotes} AS tags FROM numbers(3000)"),
        format!(
            "SELECT number, number AS by, [1, 7][number % 2 + 1] AS kind, {one} AS tags FROM numbers(40000, 40000)"
        ),
    ] {
        events(&rig, &select).await;
    }
    // A third of the authors stand in a ranking.
    rig.ch("INSERT INTO rank_runs (run, converged) VALUES (7, 1)")
        .await;
    rig.ch("INSERT INTO rank (run, below, pubkey) \
         SELECT 7, 0, pubkey FROM events GROUP BY pubkey HAVING cityHash64(pubkey) % 3 = 0")
        .await;
    cut_equals_whole(&rig, "cited_day").await;
    // The count itself was cut, not only the slices that it reads.
    assert!(!sent(&rig, "cited_day_places", 1).await.is_empty());
    // 1,000 events by all references, the replies, the quotes and the reactions.
    let found = "SELECT count(), sum(ranked) > 0 AND sum(ranked) < sum(authors), min(run), max(run) FROM cited_day FINAL";
    assert_eq!(rig.read(found).await, ["4000 1 7 7"]);
}

// Property: the requests to delete and to vanish of a day are the same when their two statements do not fit and go in parts
// of its events, also where one author asks for the same twice and the two events are in two parts: the last one counts.
// Source of truth: the rebuild with no limit, and the codes in `system.query_log`.
#[tokio::test]
async fn deletion_in_parts() {
    let rig = Rig::new().await;
    // Some of the authors ask again, 25 minutes or 4 hours later. The two statements take about the same memory.
    for select in [
        "SELECT number, number % 1500 AS by, 5 AS kind, \
                arrayMap(i -> ['e', lower(hex(SHA256(toString(by * 100 + i))))], range(100)) AS tags \
         FROM numbers(1750)",
        "SELECT number, number % 16000 AS by, 62 AS kind, \
                arrayMap(i -> ['relay', concat('wss://relay', toString((by + i) % 5000), '.example/')], range(20)) AS tags \
         FROM numbers(20000)",
    ] {
        events(&rig, select).await;
    }
    cut_equals_whole(&rig, "deletion").await;
    let sent = sent(&rig, "deletion", 4).await;
    for requests in ["(kind = 5)", "(kind = 62)"] {
        let refused = |s: &Sent| s.code != 0 && s.query.contains(requests);
        assert!(sent.iter().any(refused), "{requests}: {sent:?}");
    }
}

// Property: the relay lists of a day have the same spans when their statement does not fit and goes in parts of its authors.
// No part is smaller than one author, and one has a fifth of the relays. Source of truth: the rebuild with no limit, and
// the codes in `system.query_log`.
#[tokio::test]
async fn write_relay_span_in_parts() {
    let rig = Rig::new().await;
    let lists = |lists: u64, relays: u64, by: &str| {
        format!(
            "SELECT number, {by} AS by, 10002 AS kind, \
                    arrayMap(i -> ['r', concat('WSS://relay', toString((number * 7 + i) % 5000), '.example/'), \
                                   ['', 'read', 'write', 'both'][i % 4 + 1]], range({relays})) AS tags \
             FROM numbers({lists})"
        )
    };
    events(&rig, &lists(80_000, 4, "number")).await;
    events(&rig, &lists(400, 200, "1000000")).await;
    cut_equals_whole(&rig, "write_relay_span").await;
}

// Property: a copy of 35,000 bodies of two months in statements of 10,000 rows at most gives each body once and the rows
// of a copy in one statement: the first month in one, and three ranges of the authors of the other one, each of which reads
// no more than its rows and the granules at its ends. Source of truth: the events written here, the pass in one slice, and
// `system.query_log`.
#[tokio::test]
async fn bodies_are_copied_in_pieces() {
    let rig = Rig::new().await;
    for (n, from) in [(30_000, T), (5_000, T - 40 * DAY)] {
        rig.ch(&format!(
            "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
             SELECT 1, toFixedString(unhex(hex(sipHash128('author', number))), 32), {from} + number % 3600, \
                    toFixedString(unhex(hex(sipHash128({from}, number))), 32), [], 1, 'full', {D} FROM numbers({n})"
        ))
        .await;
    }
    let day = u16::try_from(D).unwrap();
    let session = Session::open(rig.job()).await.unwrap();
    let copied = "SELECT count(), uniqExact(id), sum(cityHash64(*)) FROM day_bodies";
    let mut found = Vec::new();
    for k in [ONE, 1_000] {
        let pass = day::pass(rig.job(), &session, &["day_new"], (day, day), k);
        pass.await.unwrap();
        found.push(rig.read(copied).await);
    }
    assert!(found[0][0].starts_with("35000 35000 "), "{found:?}");
    assert_eq!(found[0], found[1]);
    let sends = "SELECT read_rows, written_rows FROM system.query_log \
                 WHERE type = 'QueryFinish' AND current_database = ? AND match(query_id, '^bulk:[^:]+:day_bodies[.]') \
                   AND written_rows > 0 ORDER BY event_time_microseconds";
    let sends: Vec<(u64, u64)> = rig.db.query_log(sends, 5).await;
    assert_eq!(sends[0].1, 35_000);
    assert_eq!(sends[1..].len(), 4, "{sends:?}");
    assert_eq!(sends[1].1, 5_000);
    for (read, written) in &sends[2..] {
        assert!(
            (9_000..11_000).contains(written) && *read <= written + 4 * 1_024,
            "{sends:?}"
        );
    }
}

// Property: a run of events whose tags are hundreds of times longer than those of the events beside them, in granules
// that the engine took for small ones, stops no copy of the bodies: 256 of these events have 35 MB of tags, which do not
// fit, and the copy that is sent again with fewer events at a time gives each body once. Source of truth: the codes in
// `system.query_log`, and the events written here.
#[tokio::test]
async fn long_tags_in_a_row_fit() {
    let rig = Rig::new().await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content, content_len, level, ins) \
         SELECT 1, toFixedString(unhex(leftPad(hex(intDiv(number, 10)), 64, '0')), 32), {T} + number % 1000, \
                toFixedString(unhex(hex(sipHash128(number))), 32), \
                arrayMap(i -> ['p', lower(hex(SHA256(toString(i))))], range(if(number BETWEEN 100000 AND 101023, 2000, 2))), \
                '', 0, 'full', {D} FROM numbers(200000) \
         SETTINGS max_insert_threads = 1, min_insert_block_size_rows = 1000000, min_insert_block_size_bytes = 0"
    ))
    .await;
    let store = limited(&rig, &memory(250_000_000)).await;
    let run = Box::pin(day::run(rig.job_on(&store), after(D), ONE));
    let report = rig.beside_collect(run).await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    // The one that holds the run finds too little with the blocks of the first send.
    let copies = sent(&rig, "day_bodies", 3).await;
    assert!(copies.iter().all(Sent::whole_or_cut), "{copies:?}");
    assert!(copies.iter().any(|s| s.code != 0), "{copies:?}");
    let bodies = rig
        .read("SELECT count(), uniqExact(id) FROM day_bodies")
        .await;
    assert_eq!(bodies, ["200000 200000"]);
}

// Property: one event that no statement can hold makes the pass fail with code 241, and the checkpoint of no table moves.
// With the memory there, the next run brings every table to the day. Source of truth: the events written here and the
// checkpoints.
#[tokio::test]
async fn one_event_over_the_limit_fails_the_pass() {
    let rig = Rig::new().await;
    let light = (0..3).map(|n| Ev::new(1, &hex32(1, 1), T + n, &hex32(1, n), D));
    rig.write(&light.collect::<Vec<_>>()).await;
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, tags, content_len, level, ins) \
         SELECT 1, toFixedString('a', 32), {T} + 1, toFixedString('b', 32), \
                arrayMap(x -> ['p', hex(sipHash128(x))], range(700000)), 1, 'full', {D}"
    ))
    .await;
    let store = limited(&rig, &memory(40_000_000)).await;
    let error = day::run(rig.job_on(&store), after(D), ONE).await;
    let error = error.unwrap_err().to_string();
    assert!(error.contains("Code: 241."), "{error}");
    assert_eq!(rig.checkpoints().await, all_at(D - 1));

    rig.ch(&format!(
        "ALTER SETTINGS PROFILE {} SETTINGS max_memory_usage = 0",
        jobs(&rig)
    ))
    .await;
    let report = day::run(rig.job_on(&store), after(D), ONE).await;
    assert!(report.unwrap().unwrap().failed.is_empty());
    assert_eq!(rig.checkpoints().await, all_at(D));
    let counts = "SELECT (SELECT sum(n) FROM author_kind), (SELECT count() FROM day_new)";
    assert_eq!(rig.read(counts).await, ["4 4"]);
}

/// The body rows that `day_known` writes: those of the days before `D`.
async fn known(rig: &Rig) -> Vec<String> {
    let rows =
        format!("SELECT created_at, hex(id), ins FROM day_bodies WHERE ins < {D} ORDER BY ALL");
    rig.read(&rows).await
}

/// Makes each working table of the pass of `D` new, and the rows of `known` last, with what `send` does of its fill.
async fn refill(rig: &Rig, send: impl AsyncFn(&Session, Sliced<'_>)) {
    let session = Session::open(rig.job()).await.unwrap();
    let day = u16::try_from(D).unwrap();
    let params = [
        ("d1", day.into()),
        ("d2", day.into()),
        ("every", false.into()),
        ("removed_ev", Vec::<u32>::new().into()),
        ("removed_sg", Vec::<u32>::new().into()),
        ("facets", true.into()),
        ("content", false.into()),
        ("pairs", true.into()),
        ("sightings", "sightings".into()),
        ("canon", "canon".into()),
    ];
    for (file, table) in [
        ("day_pairs", "day_pairs"),
        ("day_events", "day_events"),
        ("day_new", "day_new"),
        ("day_tags", "day_tags"),
        ("day_known", "day_bodies"),
    ] {
        place::renew(rig.db.store(), table).await.unwrap();
        let sql = std::fs::read_to_string(format!("{}/sql/{file}.sql", env!("CARGO_MANIFEST_DIR")));
        let fill = Sliced {
            target: Target::Working(table),
            sql: &sql.unwrap(),
            params: &params,
            tables: &[("sightings", 1), ("events", 1)],
            days: (day, day),
        };
        send(&session, fill).await;
    }
}

// Property: the parts of one second hold the rows that the whole second gives in each working table, with the cut at an
// id that ends in a zero byte, and an id at each end of all ids; an event known from the day before is in one part, once.
// Source of truth: the pass in one slice, and the events written here.
#[tokio::test]
async fn parts_of_a_second_make_it_whole() {
    let rig = Rig::new().await;
    let cut = |last: u8| {
        let mut id = [0xab; 32];
        id[31] = last;
        id
    };
    let hex = |id: [u8; 32]| id.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let event = |id: [u8; 32], ins: i32| {
        Ev::new(3, &hex32(1, 1), u64::MAX, &hex(id), ins)
            .seen(2, "req", T + 9, D)
            .tag(&["p"])
    };
    let mut events: Vec<Ev> = [LOWEST, cut(0), cut(1), HIGHEST]
        .map(|id| event(id, D))
        .into();
    events.extend([[1; 32], [0xfe; 32]].map(|id| event(id, D - 1)));
    rig.write(&events).await;
    pass(&rig, rig.db.store()).await.unwrap();
    let whole = (working(&rig).await, known(&rig).await);
    assert_eq!([12, 6, 4, 1], [0, 1, 2, 3].map(|t: usize| whole.0[t].len()));
    assert_eq!(whole.1.len(), 2);

    let second = Slice::new(u64::MAX, u64::MAX);
    let parts = [
        Slice {
            j: cut(0),
            ..second
        },
        Slice {
            i: cut(1),
            ..second
        },
    ];
    refill(&rig, async |session, fill| {
        for part in parts {
            sliced(rig.job(), session, fill, part).await.unwrap();
        }
    })
    .await;
    assert_eq!((working(&rig).await, known(&rig).await), whole);
}

// Property: an hour that the size cuts, whose rows do not lie evenly in its time, gives each working table the rows of one
// slice; the slices follow each other with no key in two. One in three of the events is known from the day before, and two
// share each second. Source of truth: the pass in one slice, the events written here, and `system.query_log`.
#[tokio::test]
async fn parts_of_an_hour_make_it_whole() {
    const HOUR: u64 = T + 3_600;
    let rig = Rig::new().await;
    let events: Vec<Ev> = (0..60_u64)
        .map(|n| {
            // half of them in the first quarter of the hour
            let at = HOUR + 4 * (n / 2) * (n / 2);
            let id = hex32(u8::try_from(n * 4).unwrap(), n);
            let ins = if n % 3 == 0 { D - 1 } else { D };
            Ev::new(1, &hex32(1, n % 7), at, &id, ins)
                .seen(2, "req", T + 9, D)
                .tag(&["p"])
        })
        .collect();
    rig.write(&events).await;
    pass(&rig, rig.db.store()).await.unwrap();
    let whole = (working(&rig).await, known(&rig).await);
    assert_eq!(
        [whole.0[0].len(), whole.0[2].len(), whole.1.len()],
        [120, 40, 20]
    );
    let one = sent(&rig, "day_pairs", 1).await.len();

    // 40 bodies and 100 sightings of the day
    let hour = [Cell {
        a: HOUR,
        b: HOUR + 3_599,
        n: 140,
    }];
    refill(&rig, async |session, fill| {
        let sizes = (20, 20);
        each_sliced(rig.job(), session, fill, &hour, sizes)
            .await
            .unwrap();
    })
    .await;
    assert_eq!((working(&rig).await, known(&rig).await), whole);
    let sent = sent(&rig, "day_pairs", one + 7).await;
    let slices: Vec<Slice> = sent[one..].iter().map(|s| slice(&s.query)).collect();
    assert!(slices.len() >= 7, "{slices:?}");
    apart(&slices);
    let ends = (slices[0].a, slices[slices.len() - 1].b);
    assert_eq!(ends, (HOUR, HOUR + 3_599));
}

/// A fill of the table `blocks` with a row per event of its slice. The last row makes an array of `{last}` numbers for each
/// row of the slice, so the memory of a statement follows its slice, and it fails after its first blocks.
const BLOCKS: &str = "INSERT INTO blocks_slice \
    WITH (SELECT count() FROM events WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} \
            AND id BETWEEN unhex({i:String}) AND unhex({j:String})) AS n \
    SELECT created_at, id, length(range(if(rowNumberInAllBlocks() = n - 1, n * {last:UInt64}, 0))) FROM events \
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})";

/// Runs `run`, a job under the lock `day_pass`, until the query `reached` of PostgreSQL says so, and drops it there, as a
/// kill of maintain does; then waits until the lock is free.
pub(crate) async fn killed<T>(rig: &Rig, run: impl Future<Output = T>, reached: &str) {
    let mut run = Box::pin(rig.beside_collect(run));
    during(run.as_mut(), async {
        while !rig
            .db
            .postgres()
            .query_one(reached, &[])
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    drop(run);
    let session = Session::open(rig.job()).await.unwrap();
    while !session.try_lock("day_pass").await.unwrap() {}
}

/// Polls `run` until `seen` gives a value.
pub(crate) async fn during<T, S>(
    mut run: Pin<&mut impl Future<Output = T>>,
    seen: impl Future<Output = S>,
) -> S {
    tokio::select! {
        _ = run.as_mut() => panic!("the run ended before the test saw it"),
        seen = seen => seen,
    }
}

/// Polls `run` until it waits for the go-ahead of its next statement, which reads and writes the table `governor`. It
/// waits until the session that comes back sends `COMMIT`.
pub(crate) async fn at_go_ahead<T>(rig: &Rig, run: Pin<&mut impl Future<Output = T>>) -> Client {
    let held = pg(rig).await;
    held.batch_execute("BEGIN; LOCK TABLE governor IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    during(run, async {
        let waiting = "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE relation = 'governor'::regclass AND NOT granted \
                       AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
        while !held.query_one(waiting, &[]).await.unwrap().get::<_, bool>(0) {}
    })
    .await;
    held
}

// Property: a statement that fails after its first blocks leaves no row in the table that the slices fill: each event of
// the slice is there once, and none beside it, also with a slice that begins inside an hour; only a table that a failed
// statement wrote into, or none yet, is made new for the next one. Property (race): a run
// whose PostgreSQL session ends before it cuts its slice ends with the error of the lock, and leaves the
// `<table>_slice` of the run that has the lock now, and the table, as they are. The test lets the statement of the
// first run fail while nobody polls that run, and holds it at the go-ahead of its next statement. Source of truth: the
// events written here, and `system.query_log`.
#[tokio::test]
async fn failed_slice_leaves_no_row() {
    let rig = Rig::new().await;
    rig.ch(
        "CREATE TABLE blocks (created_at UInt64, id FixedString(32), n UInt64) \
         ENGINE = MergeTree ORDER BY (created_at, id)",
    )
    .await;
    // 125 events in each second of two hours.
    rig.ch(&format!(
        "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
         SELECT 1, toFixedString('a', 32), {T} + intDiv(number, 125), \
                toFixedString(unhex(hex(sipHash128(number))), 32), 1, 'full', {D} FROM numbers(900000)"
    ))
    .await;
    // The last row takes 286 MB for the whole slice, and half of it for a half. One thread: the row is in the last block.
    let store = limited(&rig, "max_memory_usage = 250000000").await;
    rig.ch(&format!(
        "ALTER SETTINGS PROFILE {} MODIFY SETTINGS max_threads = 1",
        jobs(&rig)
    ))
    .await;
    let job = rig.job_on(&store);
    let fill = Sliced {
        target: Target::Working("blocks"),
        sql: BLOCKS,
        params: &[("last", 40.into())],
        tables: &[("events", 1)],
        days: (20_796, 20_796),
    };
    // All but the first minute.
    let slice = Slice::new(T + 60, T + 7_199);
    let session = Session::open(job).await.unwrap();
    sliced(job, &session, fill, slice).await.unwrap();
    let once = "SELECT count(), uniqExact(created_at, id), min(created_at) FROM blocks";
    let all = format!("892500 892500 {}", T + 60);
    assert_eq!(rig.read(once).await, [all]);
    let first = &sent(&rig, "blocks", 3).await[0];
    assert_eq!(first.code, 241);
    assert!(first.rows > 0, "no block before the failure");
    let of = |what: &str| format!("blocks[.]{what}_slice");
    // The whole slice, its smallest piece, of which no row is added, then its two halves: only a table that a failed statement
    // wrote into is made new.
    for (what, n) in [("create", 2), ("empty", 2), ("add", 2)] {
        assert_eq!(sent(&rig, &of(what), n).await.len(), n, "{what}");
    }

    // The rows of the last part are still in `blocks_slice`: only those of the next run may let the test go on.
    for table in ["blocks", "blocks_slice"] {
        rig.ch(&format!("TRUNCATE TABLE {table}")).await;
    }
    let before = sent(&rig, "blocks", 3).await.len();
    assert!(session.try_lock("day_pass").await.unwrap());
    let mut run = pin!(sliced(job, &session, fill, slice));
    during(run.as_mut(), async {
        let filled = "SELECT count() FROM system.tables \
                      WHERE database = currentDatabase() AND name = 'blocks_slice' AND total_rows > 0";
        while rig.read(filled).await != ["1"] {}
    })
    .await;
    let held = at_go_ahead(&rig, run.as_mut()).await;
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
    let after = sent(&rig, "blocks", before + 1).await;
    assert_eq!((after.len(), after[before].code), (before + 1, 241));
}

// Property: a statement whose memory does not follow its part ends after the second try, that of the smallest piece, with the
// refusal of the engine, and no row is added. Source of truth: `system.query_log`, and the statement written here, which
// holds two million numbers for one event as for all.
#[tokio::test]
async fn what_no_cut_makes_smaller_ends_at_once() {
    const FIXED: &str = "INSERT INTO blocks_slice \
        SELECT created_at, id, (SELECT uniqExact(number) FROM numbers(2000000)) FROM events \
        WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})";
    let rig = Rig::new().await;
    for sql in [
        "CREATE TABLE blocks (created_at UInt64, id FixedString(32), n UInt64) \
         ENGINE = MergeTree ORDER BY (created_at, id)"
            .to_owned(),
        format!(
            "INSERT INTO events (kind, pubkey, created_at, id, content_len, level, ins) \
             SELECT 1, toFixedString('a', 32), {T} + number % 7200, SHA256(toString(number)), 1, 'full', {D} \
             FROM numbers(20000)"
        ),
    ] {
        rig.ch(&sql).await;
    }
    let store = limited(&rig, "max_memory_usage = 20000000").await;
    let job = rig.job_on(&store);
    let fill = Sliced {
        target: Target::Working("blocks"),
        sql: FIXED,
        params: &[],
        tables: &[("events", 1)],
        days: (20_796, 20_796),
    };
    let session = Session::open(job).await.unwrap();
    let error = sliced(job, &session, fill, Slice::new(T, T + 7_199))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("MEMORY_LIMIT"), "{error}");
    for kind in ["blocks", "blocks[.]smallest"] {
        let codes = sent(&rig, kind, 1).await;
        let codes: Vec<i32> = codes.iter().map(|sent| sent.code).collect();
        assert_eq!(codes, [241], "{kind}");
    }
    assert_eq!(rig.read("SELECT count() FROM blocks").await, ["0"]);
}

// Property: any other error is sent once and nothing after it, and the step is `failed`: here a value that the table
// refuses in the first of two slices. Source of truth: `system.query_log` and the checkpoint.
#[tokio::test]
async fn other_error_is_sent_once() {
    let rig = months::rig().await;
    let events = [(1, T - 30 * DAY), (2, T - 20 * DAY)]
        .map(|(n, at)| Ev::new(1, &hex32(1, 1), at, &hex32(1, n), D));
    rig.write(&events).await;
    rig.checkpoint("relay_day", D, "ok").await;
    rig.ch("ALTER TABLE relay_month ADD CONSTRAINT held CHECK relay > 100")
        .await;
    let session = Session::open(rig.job()).await.unwrap();
    let refused = rig::month(rig.job(), &session, TABLE, 202_611, 1).await;
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("Code: 469."), "{refused}");
    assert_eq!(months::state(&rig).await.1, "failed");
    let sent = sent(&rig, TABLE.name, 1).await;
    assert_eq!(sent.iter().map(|s| s.code).collect::<Vec<_>>(), [469]);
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

/// The day job of one insert day on a workload of `slots` CPU slots, while a join of all sightings runs in the same
/// workload again and again. Each statement of both ends, the job used the workload, and `replication` is the direct
/// query.
async fn day_job_in(slots: u8) {
    let rig = Rig::new().await;
    rig.write(&three_days()).await;
    let workload = format!("{}_slots", rig.db.name());
    rig.ch(&format!(
        "CREATE WORKLOAD {workload} IN all SETTINGS max_concurrent_threads = {slots}"
    ))
    .await;
    let settings = format!("max_threads = 8, workload = '{workload}'");
    let store = rig.db.store_limited(&settings).await;
    let (ended, end) = tokio::sync::watch::channel(false);
    let job = async {
        let report = day::run(rig.job_on(&store), after(D), ONE).await;
        ended.send_replace(true);
        report
    };
    let beside = async {
        let pairs = "SELECT a.relay, b.relay, count() FROM sightings AS a INNER JOIN sightings AS b USING (id) \
                     GROUP BY ALL ORDER BY ALL FORMAT Null";
        let mut ran = 0;
        while !*end.borrow() {
            store.clickhouse().query_raw(pairs).execute().await.unwrap();
            ran += 1;
        }
        ran
    };
    // Far above the time of the job: only a statement that stands gets there.
    let both = async { tokio::join!(job, beside) };
    let both = tokio::time::timeout(Duration::from_secs(300), Box::pin(both)).await;
    rig.ch(&format!("DROP WORKLOAD {workload}")).await;
    let (report, ran) = both.unwrap_or_else(|_| panic!("{slots} slots: a statement stands"));
    let report = report.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(rig.checkpoints().await, all_at(D));
    assert!(ran > 0);
    rig.ch("SYSTEM FLUSH LOGS").await;
    let used = format!(
        "SELECT uniqExact(Settings['workload']), any(Settings['workload']) FROM system.query_log \
         WHERE current_database = '{}' AND type = 'QueryFinish' AND query_kind = 'Insert' \
           AND has(tables, '{0}.day_new')",
        rig.db.name()
    );
    assert_eq!(rig.read(&used).await, [format!("1 {workload}")]);
    let at = |sql: &str| sql.replace("{x}", &D.to_string());
    assert_eq!(
        rig.read(&at(REPLICATION)).await,
        rig.read(&at(REPLICATION_DIRECT)).await
    );
}

// Property: every statement of the day job ends in a workload of one CPU slot, with another statement of the workload
// beside it: one that waits for a slot that it holds itself would never end. Source of truth: the direct query over
// `sightings`, the checkpoints of the job, and the workload of each statement in `system.query_log`;
// docs/spec/flow.md#jobs-limits.
#[tokio::test]
async fn day_job_ends_in_one_slot() {
    Box::pin(day_job_in(1)).await;
}

// Property: as `day_job_ends_in_one_slot`, with the two slots that `jobs` has on a host of 8 cores.
#[tokio::test]
async fn day_job_ends_in_two_slots() {
    Box::pin(day_job_in(2)).await;
}
