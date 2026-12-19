//! The memory of the dedupe map (docs/spec/collect.md#dedupe-map), on the engines of compose.yaml. The measure is the
//! peak resident set of a process, so each measure runs in a process of its own: the test runs its own binary again
//! with `MEASURE` set to the id count, and that run does the measure alone and writes the peak to stderr. No other
//! test allocates beside it, and no memory that an earlier measure freed is used again unseen.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::process::Command;

use bigbrotr_core::{Event, EventId, Kind, PubKey};
use bigbrotr_store::dedupe::Map;
use bigbrotr_store::testkit::TempDb;

/// The id count of a measure, set only in the process that measures.
const MEASURE: &str = "BB_DEDUPE_MEMORY_IDS";
/// The start of the 48 h of the load, 2026-12-08 00:00 UTC, and the second the ids hold to.
const FROM: u64 = 1_796_688_000;
const UNTIL_MS: i64 = 1_797_033_600_000;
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

/// Runs `test` of this binary alone in a new process with `ids`, and returns the peak it wrote.
fn measure(test: &str, ids: u64) -> u64 {
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env(MEASURE, ids.to_string())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{test} with {ids} ids: {err}");
    err.lines()
        .find_map(|l| l.strip_prefix("peak="))
        .unwrap_or_else(|| panic!("{test} with {ids} ids wrote no peak: {err}"))
        .parse()
        .unwrap()
}

/// The peak of the start load of `ids` ids, two sightings each, as the SQL user `collect`.
async fn start_load(ids: u64) -> u64 {
    let db = TempDb::new().await;
    db.clickhouse()
        .query(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT ? + intDiv(number, 2) % 172800, SHA256(toString(intDiv(number, 2))), 1 + number % 2, 'live', \
             0, now64(3), 20796, 1 FROM numbers(?)",
        )
        .bind(FROM)
        .bind(2 * ids)
        .execute()
        .await
        .unwrap();
    let collect = db.store_as("collect").await;
    let mut map = Map::new();
    let (read, peak) = peak(map.load_held(&collect, FROM, UNTIL_MS, true)).await;
    assert_eq!(read.unwrap(), ids);
    peak
}

/// 7/8 of 2^20: the most ids that a power-of-two table of 2^20 slots holds, the one count where such a table has no
/// slot of rounding beyond its load factor.
const IDS: u64 = 917_504;
/// The bound of the peak per id at that count, from before the map had a table of its own: 72 B.
const PEAK_PER_ID: u64 = 72;

// Property: the start load costs the entries of the map alone: its peak resident set over the start is at most
// `PEAK_PER_ID` B per id, with two sightings per id. Source of truth: the kernel's peak resident set of the process,
// against the per-entry size of docs/spec/collect.md#dedupe-map.
#[tokio::test]
async fn start_load_costs_the_entries_alone() {
    if let Some(ids) = measuring() {
        eprintln!("peak={}", start_load(ids).await);
        return;
    }
    let peak = measure("start_load_costs_the_entries_alone", IDS);
    assert!(
        peak <= PEAK_PER_ID * IDS,
        "peak {peak} B over the load: {} B per id",
        peak / IDS
    );
}

// Property: the map costs at most 64 B per id plus a fixed bound at any id count: at two counts just above a power of
// two, where a power-of-two table doubles its slots. The table of `dev` before #1403 (std's HashMap of 57 B slots)
// costs 114 B per id at 2^20 + 1 ids, above the bound at both counts. At 2^21 + 1 ids `FIXED` hides at most 4 B per id
// above 64. Source of truth: the kernel's peak resident set of a process that does the start load alone, against
// docs/spec/collect.md#dedupe-map.
#[tokio::test]
async fn map_costs_64_bytes_per_id_at_any_count() {
    if let Some(ids) = measuring() {
        eprintln!("peak={}", start_load(ids).await);
        return;
    }
    for ids in [(1 << 20) + 1, (1 << 21) + 1] {
        let peak = measure("map_costs_64_bytes_per_id_at_any_count", ids);
        assert!(
            peak <= MAP_PER_ID * ids + FIXED,
            "{ids} ids: peak {peak} B, {} B per id",
            peak / ids
        );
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
                assert!(map.skip(&skipped(n), UNTIL_MS));
            }
        })
        .await;
        assert!((0..ids).step_by(4_099).all(|n| map.skipped(&skipped(n).id)));
        eprintln!("peak={peak}");
        return;
    }
    for ids in [(1 << 20) + 1, 3 << 20] {
        let peak = measure("a_flood_of_ids_costs_64_bytes_per_id", ids);
        assert!(
            peak <= MAP_PER_ID * ids + FIXED,
            "{ids} ids: peak {peak} B, {} B per id",
            peak / ids
        );
    }
}
