//! The memory of the dedupe map and of the reads that a start and a reading go through. The measure is the
//! peak resident set of a process, so each measure runs in a process of its own: the test runs its own binary again
//! with `MEASURE` set to the id count, and that run does the measure alone and writes the peak to stderr. No other
//! test allocates beside it, and no memory that an earlier measure freed is used again unseen.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::process::{Command, Output, Stdio};

use bigbrotr_core::{Event, EventId, Kind, KindRuns, PubKey, RelayId};
use bigbrotr_replay::cases::Cases;
use bigbrotr_store::dedupe::Recent;
use bigbrotr_store::presence;
use bigbrotr_store::testkit::TempDb;
use futures_util::TryStreamExt;

/// The id count of a measure, set only in the process that measures.
const MEASURE: &str = "BB_DEDUPE_MEMORY_IDS";
/// The first second of the ids.
const FROM: u64 = 1_796_688_000;
/// The bound of the map, per id: the 64 B per entry of docs/spec/collect.md#dedupe-map.
const MAP_PER_ID: u64 = 64;
/// The fixed bound beside it: the part of the last chunk of entries of each half that no id uses (3.7 MB), and the
/// fewest slots of the index. It does not grow with the ids.
const FIXED: u64 = 8 << 20;

/// A value of /proc/self/status, in bytes.
fn status(name: &str) -> u64 {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
        .unwrap();
    let kb: u64 = line.trim().trim_end_matches(" kB").parse().unwrap();
    kb * 1_024
}

/// The peak resident set over `f` above the resident set before it (VmHWM, reset to the resident set by writing 5
/// to /proc/self/clear_refs).
async fn peak<T>(f: impl Future<Output = T>) -> (T, u64) {
    let base = status("VmRSS");
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let out = f.await;
    (out, status("VmHWM").saturating_sub(base))
}

/// The id count of this process when it is the one that measures.
fn measuring() -> Option<u64> {
    Some(std::env::var(MEASURE).ok()?.parse().unwrap())
}

/// Runs `test` of this binary alone in a new process for each of `counts`, all at once, and returns each count with the
/// peak that its process wrote.
fn measure(test: &str, counts: &[u64]) -> Vec<(u64, u64)> {
    let runs: Vec<_> = counts
        .iter()
        .map(|ids| {
            Command::new(std::env::current_exe().unwrap())
                .args([test, "--exact", "--nocapture", "--test-threads=1"])
                .env(MEASURE, ids.to_string())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    // Every process has ended before the first failure is told.
    let outs: Vec<_> = runs
        .into_iter()
        .map(|run| run.wait_with_output().unwrap())
        .collect();
    let peak = |ids: u64, out: Output| {
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{test} with {ids} ids: {err}");
        err.lines()
            .find_map(|l| l.strip_prefix("peak="))
            .unwrap_or_else(|| panic!("{test} with {ids} ids wrote no peak: {err}"))
            .parse()
            .unwrap()
    };
    let peaks = counts.iter().zip(outs);
    peaks.map(|(ids, out)| (*ids, peak(*ids, out))).collect()
}

/// A copy of kind 20000 (a kind at `skip` in the test) whose id is the hash of its content, as `Recent::skip` takes it.
fn skipped(n: u64) -> Event {
    let mut e = Event {
        id: EventId([0; 32]),
        pubkey: PubKey([7; 32]),
        created_at: FROM + n % 172_800,
        kind: Kind(20_000),
        tags: Vec::new(),
        content: n.to_string(),
        sig: [0; 64],
    };
    e.id = e.computed_id();
    e
}

// Property: the map stays in its bytes, however many ids come: 64 B an id for two halves, plus the fixed bound, after
// three times as many ids as it holds, at two sizes just above a power of two and below the next one. Source of truth:
// the kernel's peak resident set of a process that does this alone, against docs/spec/collect.md#dedupe-map.
#[tokio::test]
async fn map_stays_in_its_bytes() {
    if let Some(ids) = measuring() {
        let mut map = Recent::new(ids * MAP_PER_ID);
        let ((), peak) = peak(async {
            for n in 0..3 * ids {
                assert!(map.skip(&skipped(n)));
                drop(map.turn(None));
            }
        })
        .await;
        // The young half and the one before it.
        assert!((5 * ids / 2 + 1..3 * ids).all(|n| map.skipped(&skipped(n).id)));
        assert!((0..2 * ids - 1).all(|n| !map.skipped(&skipped(n).id)));
        eprintln!("peak={peak}");
        return;
    }
    let counts = [(1 << 20) + 2, 3 << 19];
    let mut t = Cases::default();
    for (ids, peak) in measure("map_stays_in_its_bytes", &counts) {
        t.case(format!("a map of {ids} ids"));
        let bound = MAP_PER_ID * ids + FIXED;
        t.ok(peak <= bound, format!("peak {peak} B, at most {bound} B"));
    }
}

// Property: a start folds what was looked at in a fixed memory, however many readings the record has, and so does whoever
// goes through what a relay has: the rows flow, relay by relay and by `created_at`, and no side holds them. Source of
// truth: the kernel's peak resident set of a process that does this alone, which 72 B for each row would take to 144 MB,
// and the number of rows written here.
#[tokio::test]
async fn the_past_of_a_relay_flows() {
    if let Some(rows) = measuring() {
        let db = TempDb::new().await;
        let at = format!("toDateTime64({FROM}, 3)");
        let readings = format!(
            "INSERT INTO readings (relay_url_id, started_at, looks_at, with_login, kinds, created_from, created_to, read_back_to, ended_at, outcome) \
             SELECT number % 10, {at} + number, 'past', false, [(0, 65535)], number, number + 60, number, \
                    {at} + number + 1, 'complete' FROM numbers({rows})"
        );
        let copies = format!(
            "INSERT INTO copy_changes \
             (created_at, id, relay_url_id, change_number, method, with_login, noticed_at, insert_day, kind) \
             SELECT {FROM} + number % 1000, SHA256(toString(number)), 1, number % 2, 'neg', false, {at}, 20796, 1 \
             FROM numbers({rows})"
        );
        for sql in [readings, copies] {
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        // The first read of a client opens its connection.
        let count: u64 = db
            .clickhouse()
            .query("SELECT count() FROM readings")
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(count, rows);
        let (seen, peak) = peak(async {
            let looked = presence::looked(db.store())
                .try_fold(0, async |n, _| Ok(n + 1))
                .await;
            let above = (FROM + 1_000, EventId([0; 32]));
            let copies = presence::copies(db.store(), RelayId(1), FROM, above, &KindRuns::all());
            let copies = copies.try_fold(0, async |n, _| Ok(n + 1)).await;
            (looked.unwrap(), copies.unwrap())
        })
        .await;
        assert_eq!(seen, (rows, rows));
        eprintln!("peak={peak}");
        return;
    }
    let mut t = Cases::default();
    for (rows, peak) in measure("the_past_of_a_relay_flows", &[1_000_000]) {
        t.case(format!("{rows} readings and as many copies"));
        t.ok(
            peak <= 2 * FIXED,
            format!("peak {peak} B, at most {} B", 2 * FIXED),
        );
    }
}
