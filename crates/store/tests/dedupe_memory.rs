//! The memory of the dedupe map (docs/spec/collect.md#dedupe-map). The measure is the
//! peak resident set of a process, so each measure runs in a process of its own: the test runs its own binary again
//! with `MEASURE` set to the id count, and that run does the measure alone and writes the peak to stderr. No other
//! test allocates beside it, and no memory that an earlier measure freed is used again unseen.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::process::{Command, Output, Stdio};

use bigbrotr_core::{Event, EventId, Kind, PubKey};
use bigbrotr_replay::cases::Cases;
use bigbrotr_store::dedupe::Recent;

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
