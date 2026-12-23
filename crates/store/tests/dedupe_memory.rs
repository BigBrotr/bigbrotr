//! The memory of the dedupe map (docs/spec/collect.md#dedupe-map), on the engines of compose.yaml. The measure is the
//! peak resident set of a process, so each measure runs in a process of its own: the test runs its own binary again
//! with `MEASURE` set to the id count, and that run does the measure alone and writes the peak to stderr. No other
//! test allocates beside it, and no memory that an earlier measure freed is used again unseen.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::process::{Command, Output, Stdio};
use std::sync::RwLock;

use bigbrotr_core::{Event, EventId, Kind, PubKey};
use bigbrotr_replay::cases::Cases;
use bigbrotr_store::dedupe::{Map, load_live};
use bigbrotr_store::testkit::TempDb;

/// The id count of a measure, set only in the process that measures.
const MEASURE: &str = "BB_DEDUPE_MEMORY_IDS";
/// The first second of the ids, 2026-12-08 00:00 UTC, and the start 48 h later: its live range holds them all.
const FROM: u64 = 1_796_688_000;
const START_MS: i64 = 1_796_860_800_000;
/// The bound of the map, per id: the 64 B per entry of docs/spec/collect.md#dedupe-map.
const MAP_PER_ID: u64 = 64;
/// The fixed bound beside it: the part of the last chunk of entries that no id uses (3.7 MB), the fewest slots of the
/// index, and the buffers of the stream of the read. It does not grow with the ids.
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

/// The peak of the start load of `ids` ids, as the SQL user `collect`.
async fn start_load(ids: u64) -> u64 {
    let db = TempDb::new().await;
    db.clickhouse()
        .query(
            "INSERT INTO events (kind, pubkey, created_at, id, sig, tags, content, content_len, level, ins) \
             SELECT 1, SHA256(toString(number % 1000)), ? + number % 172800, SHA256(toString(number)), \
             unhex(repeat('00', 64)), [], '', 0, 'full', 20796 FROM numbers(?)",
        )
        .bind(FROM)
        .bind(ids)
        .execute()
        .await
        .unwrap();
    let collect = db.store_as("collect").await;
    let map = RwLock::new(Map::new());
    let (read, peak) = peak(load_live(&collect, &map, START_MS)).await;
    read.unwrap();
    assert_eq!(u64::try_from(map.read().unwrap().len()).unwrap(), ids);
    peak
}

/// The most ids that a power-of-two table of 2^20 slots holds at a load factor of 7/8, the one count where such a table
/// has no slot of rounding beyond its load factor; and the bound of the peak per id at that count, from before the map
/// had a table of its own.
const FULL: (u64, u64) = (917_504, 72);

/// Judges the peak of `ids` ids against `bound`.
fn at_most(t: &mut Cases, ids: u64, peak: u64, bound: u64) {
    t.case(format!("{ids} ids, at most {bound} B"));
    t.ok(
        peak <= bound,
        format!("peak {peak} B, {} B per id", peak / ids),
    );
}

// Property: the start load costs the entries of the map alone, at most 64 B per id plus a fixed bound at any id count:
// at two counts just above a power of two, where a power-of-two table doubles its slots, and
// at the count `FULL`, where one is full, at most 72 B per id. A HashMap of std, with 57 B a slot, costs
// 114 B per id at 2^20 + 1 ids, above the bound at the first two counts. At 2^21 + 1 ids `FIXED` hides at most 4 B per
// id above 64. Source of truth: the kernel's peak resident set of a process that does the start load alone, against
// docs/spec/collect.md#dedupe-map.
#[tokio::test]
async fn map_costs_64_bytes_per_id_at_any_count() {
    if let Some(ids) = measuring() {
        eprintln!("peak={}", start_load(ids).await);
        return;
    }
    let counts = [FULL.0, (1 << 20) + 1, (1 << 21) + 1];
    let mut t = Cases::default();
    for (ids, peak) in measure("map_costs_64_bytes_per_id_at_any_count", &counts) {
        // At `FULL` its own bound is the lower one.
        let full = if ids == FULL.0 {
            FULL.1 * ids
        } else {
            u64::MAX
        };
        at_most(&mut t, ids, peak, full.min(MAP_PER_ID * ids + FIXED));
    }
}

/// A copy of kind 20000 (a kind at `skip` in the test) whose id is the hash of its content, as `Map::skip` takes it.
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

// Property: a flood of ids far above the count the start load sized the map for (a relay that sends skipped copies,
// which enter with no signature check) grows the map one id at a time, and it still costs at most 64 B per id plus
// the fixed bound, at a count just above a power of two and at three times more. Source of truth: the kernel's peak
// resident set of a process that does the flood alone, against docs/spec/collect.md#dedupe-map.
#[tokio::test]
async fn a_flood_of_ids_costs_64_bytes_per_id() {
    if let Some(ids) = measuring() {
        let mut map = Map::new();
        let ((), peak) = peak(async {
            for n in 0..ids {
                assert!(map.skip(&skipped(n), START_MS));
            }
        })
        .await;
        assert!((0..ids).step_by(4_099).all(|n| map.skipped(&skipped(n).id)));
        eprintln!("peak={peak}");
        return;
    }
    let counts = [(1 << 20) + 1, 3 << 20];
    let mut t = Cases::default();
    for (ids, peak) in measure("a_flood_of_ids_costs_64_bytes_per_id", &counts) {
        at_most(&mut t, ids, peak, MAP_PER_ID * ids + FIXED);
    }
}
