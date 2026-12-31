//! The memory of the dedupe map and of the coverage read (docs/spec/collect.md#dedupe-map, #coverage-ram). The measure is the
//! peak resident set of a process, so each measure runs in a process of its own: the test runs its own binary again
//! with `MEASURE` set to the id count, and that run does the measure alone and writes the peak to stderr. No other
//! test allocates beside it, and no memory that an earlier measure freed is used again unseen.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::process::{Command, Output, Stdio};
use std::time::{Duration, UNIX_EPOCH};

use bigbrotr_core::{Access, Event, EventId, Kind, PubKey, RelayId};
use bigbrotr_replay::cases::Cases;
use bigbrotr_store::dedupe::{Recent, lost_ids, relay_ids};
use bigbrotr_store::testkit::TempDb;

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

// Property: the read of the coverage at the start of collect holds a day of sessions, never the record: a million closed
// sessions of a year ago, all of one window, leave their coverage and no more in RAM at any time. Source of truth: the
// kernel's peak resident set of a process that does this alone, which 65 B for each session would take to 65 MB.
#[tokio::test]
async fn coverage_read_holds_no_old_session() {
    if let Some(sessions) = measuring() {
        let db = TempDb::new().await;
        let sql = format!(
            "INSERT INTO sessions (id, relay, access, method, filter, t_from, t_to, started, ended, bytes, tls, status) \
             SELECT number + 1, 1, 'anon', 'req', '{{}}', {FROM}, {FROM} + 60, toDateTime64({FROM}, 3) + 100, \
               toDateTime64({FROM}, 3) + 200, 1000, 'none', 'ok' FROM numbers({sessions})"
        );
        db.clickhouse().query(&sql).execute().await.unwrap();
        let at = UNIX_EPOCH + Duration::from_secs(FROM + 365 * 86_400);
        let (coverage, peak) = peak(db.store().coverage(at)).await;
        let of = coverage.unwrap().of(RelayId(1), []);
        assert_eq!(of.covered(None).len(), 1);
        eprintln!("peak={peak}");
        return;
    }
    let mut t = Cases::default();
    for (sessions, peak) in measure("coverage_read_holds_no_old_session", &[1_000_000]) {
        t.case(format!("{sessions} sessions"));
        t.ok(
            peak <= 2 * FIXED,
            format!("peak {peak} B, at most {} B", 2 * FIXED),
        );
    }
}

// Property: what a relay lost costs no RAM: with many `gone` rows in the month of one relay, the read of its local set
// of 1,000 ids and the read of the lost ids of a second stay in the fixed bound, and give the ids that the relay holds
// and the ones that it lost in that second. Source of truth: the kernel's peak resident set of a process that does this
// alone, which the 231 B of a row in a map take to 116 MB; the rows written here.
#[tokio::test]
async fn removals_of_a_relay_cost_no_memory() {
    const MONTH: u64 = 30 * 86_400;
    if let Some(gone) = measuring() {
        let db = TempDb::new().await;
        let lost = "sipHash128(number) || sipHash128(number + 1e9)";
        for sql in [
            format!(
                "INSERT INTO transitions (created_at, id, relay, at, state, session) \
                 SELECT {FROM} + number % {MONTH}, {lost}, 1, toDateTime64({FROM}, 3) + {MONTH}, 'gone', 9 \
                 FROM numbers({gone})"
            ),
            // The ids of the first second that the relay lost, and 1,000 that it holds.
            format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT {FROM}, {lost}, 1, 'neg', 0, toDateTime64({FROM}, 3) + 60, 20796, 1 \
                 FROM numbers({gone}) WHERE number % {MONTH} = 0"
            ),
            format!(
                "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
                 SELECT {FROM} + number * 2000, sipHash128(number + 7e9) || sipHash128(number), 1, 'neg', 0, \
                        toDateTime64({FROM}, 3) + 60, 20796, 1 FROM numbers(1000)"
            ),
        ] {
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        let (relay, range) = ((RelayId(1), Access::Anon), (FROM, FROM + MONTH));
        // The first read of a client opens its connection.
        let before = relay_ids(db.store(), (FROM - 9, FROM), relay, None, 500_000);
        assert_eq!(before.await.unwrap().ids, Some(Vec::new()));
        let ((held, lost), peak) = peak(async {
            let held = relay_ids(db.store(), range, relay, None, 500_000).await;
            let lost = lost_ids(db.store(), relay, range, || [FROM].into()).await;
            (held.unwrap().ids.map(|ids| ids.len()), lost.unwrap().len())
        })
        .await;
        assert_eq!((held, lost), (Some(1_000), 1));
        eprintln!("peak={peak}");
        return;
    }
    let mut t = Cases::default();
    for (gone, peak) in measure("removals_of_a_relay_cost_no_memory", &[500_000]) {
        t.case(format!("{gone} ids gone"));
        t.ok(
            peak <= 2 * FIXED,
            format!("peak {peak} B, at most {} B", 2 * FIXED),
        );
    }
}
