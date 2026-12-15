//! The memory of the start load of the dedupe map (docs/spec/collect.md#dedupe-map), on the engines of compose.yaml.
//! The measure is the peak resident set of the process, so this test is alone in its test binary: no other test
//! allocates beside it.
#![allow(clippy::unwrap_used, clippy::panic)]

use bigbrotr_store::dedupe::Map;
use bigbrotr_store::testkit::TempDb;

/// 7/8 of 2^20: the most ids that a table of 2^20 slots holds, so the table has no slot of rounding beyond the
/// load factor of the hash table.
const IDS: u64 = 917_504;
/// The start of the 48 h of the load, 2026-12-08 00:00 UTC, and the second the ids hold to.
const FROM: u64 = 1_796_688_000;
const UNTIL_MS: i64 = 1_797_033_600_000;
/// The bound of the peak, per id: the 64 B per entry of the spec (32 B key, 24 B entry, 1 control byte, at 7/8 load:
/// 65.1 B) and 6.9 B for the stream of the read. A sorted list of the ids beside the table costs 48 B more per id,
/// and the old table of a growth 32 B more.
const PEAK_PER_ID: u64 = 72;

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

// Property: the start load costs the entries of the map alone: its peak resident set over the start is at most
// `PEAK_PER_ID` B per id, with two sightings per id. Source of truth: the kernel's peak resident set of the process
// (VmHWM, reset to the resident set by writing 5 to /proc/self/clear_refs), against the per-entry size of
// docs/spec/collect.md#dedupe-map.
#[tokio::test]
async fn start_load_costs_the_entries_alone() {
    let db = TempDb::new().await;
    db.clickhouse()
        .query(
            "INSERT INTO sightings (created_at, id, relay, method, src, first_seen, ins, kind) \
             SELECT ? + intDiv(number, 2) % 172800, SHA256(toString(intDiv(number, 2))), 1 + number % 2, 'live', \
             0, now64(3), 20796, 1 FROM numbers(?)",
        )
        .bind(FROM)
        .bind(2 * IDS)
        .execute()
        .await
        .unwrap();
    let collect = db.store_as("collect").await;
    let mut map = Map::new();
    let base = status("VmRSS");
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    let read = map.load_held(&collect, FROM, UNTIL_MS, true).await.unwrap();
    let peak = status("VmHWM").saturating_sub(base);
    assert_eq!(read, IDS);
    assert!(
        peak <= PEAK_PER_ID * IDS,
        "peak {peak} B over the load: {} B per id",
        peak / IDS
    );
}
