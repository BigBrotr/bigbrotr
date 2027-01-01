#![allow(clippy::unwrap_used)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use proptest::prelude::*;

use super::{
    Bulk, Disk, DiskFreeMin, GiveWay, Guards, History, Live, Look, PartitionSize, Refused, Sizes,
    State, Volume, decide,
};

/// History stops under 300 GB free and goes on at 312, live under 240 and 252.
const GUARDS: Guards = Guards {
    refuse: 180,
    collection: 240,
    history: 300,
    alert: 360,
    resume: 12,
};

fn time(s: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(s)
}

fn seen(parts: u64, disk_free: u64) -> Option<(Look, Guards)> {
    Some((Look { parts, disk_free }, GUARDS))
}

// Property: history goes, or says the one thing that it waits for: the disk before the parts before the traffic. One that goes
// waits above 600 parts, one that waited goes on at 300, whatever it waited for. A job starts at 300 parts or fewer;
// under the guard of history only the statistics of a day do, and under that of live nothing does and live is closed.
// ClickHouse that does not answer proves no room, and the guard that held then holds on. Source of truth: the four numbers
// of `GUARDS` and the two of the parts, by hand.
#[test]
fn decides_by_the_table() {
    use Bulk::{Days, MayStart, Pause, Stop};
    use History::{Engine, Goes, Parts, Traffic};
    let of = |history, bulk, disk| State {
        history,
        bulk,
        disk,
    };
    let goes = of(Goes, MayStart, Disk::None);
    let history_guard = of(History::Disk, Days, Disk::History);
    let live_guard = of(History::Disk, Stop, Disk::Collection);
    let cases = [
        ("the first look", State::START, seen(0, 1_000), false, goes),
        (
            "the first look finds parts",
            State::START,
            seen(301, 1_000),
            false,
            of(Parts, Pause, Disk::None),
        ),
        ("no first look", State::START, None, false, State::START),
        (
            "it goes at the lower number",
            goes,
            seen(300, 1_000),
            false,
            goes,
        ),
        (
            "no job above it",
            goes,
            seen(301, 1_000),
            false,
            of(Goes, Pause, Disk::None),
        ),
        (
            "it goes at the higher number",
            goes,
            seen(600, 1_000),
            false,
            of(Goes, Pause, Disk::None),
        ),
        (
            "it waits above it",
            goes,
            seen(601, 1_000),
            false,
            of(Parts, Pause, Disk::None),
        ),
        (
            "it waits down to the lower number",
            of(Parts, Pause, Disk::None),
            seen(301, 1_000),
            false,
            of(Parts, Pause, Disk::None),
        ),
        (
            "it goes on there",
            of(Parts, Pause, Disk::None),
            seen(300, 1_000),
            false,
            goes,
        ),
        (
            "the traffic is used",
            goes,
            seen(0, 1_000),
            true,
            of(Traffic, MayStart, Disk::None),
        ),
        (
            "the next part of the traffic comes",
            of(Traffic, MayStart, Disk::None),
            seen(0, 1_000),
            false,
            goes,
        ),
        ("the disk at its guard", goes, seen(0, 300), false, goes),
        ("the disk under it", goes, seen(0, 299), true, history_guard),
        (
            "a little space more",
            history_guard,
            seen(0, 311),
            false,
            history_guard,
        ),
        ("space enough", history_guard, seen(0, 312), false, goes),
        (
            "no statistics on many parts",
            history_guard,
            seen(601, 299),
            false,
            of(History::Disk, Pause, Disk::History),
        ),
        (
            "the guard of live",
            history_guard,
            seen(0, 239),
            false,
            live_guard,
        ),
        (
            "a little more for live",
            live_guard,
            seen(0, 251),
            false,
            live_guard,
        ),
        (
            "live again, history not",
            live_guard,
            seen(0, 252),
            false,
            history_guard,
        ),
        (
            "no answer",
            goes,
            None,
            false,
            of(Engine, Pause, Disk::None),
        ),
        (
            "no answer on a full disk",
            live_guard,
            None,
            true,
            of(Engine, Stop, Disk::Collection),
        ),
        (
            "an answer again",
            of(Engine, Pause, Disk::None),
            seen(400, 1_000),
            false,
            of(Parts, Pause, Disk::None),
        ),
    ];
    for (case, now, seen, quota_used, want) in cases {
        let next = decide(seen, now, quota_used.then_some(Traffic));
        assert_eq!(next, want, "{case}");
        let is_closed = next.live() == Live::Closed;
        assert_eq!(is_closed, next.disk == Disk::Collection, "{case}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20_000))]

    // Property: over any run of looks history goes exactly when a plain model says so, which remembers two things alone:
    // whether the disk guard held, and whether history went.
    #[test]
    fn history_goes_as_the_model_says(
        ticks in prop::collection::vec((prop::option::of((0..900_u64, 200..400_u64)), any::<bool>()), 1..60)
    ) {
        let mut state = State::START;
        let (mut guarded, mut went) = (false, false);
        for (look, quota_used) in ticks {
            state = decide(look.and_then(|(parts, free)| seen(parts, free)), state, quota_used.then_some(History::Traffic));
            went = look.is_some_and(|(parts, free)| {
                guarded = free < 300 || guarded && free < 312;
                !guarded && !quota_used && parts <= if went { 600 } else { 300 }
            });
            prop_assert_eq!(state.history == History::Goes, went);
            let starts = look.is_some_and(|(parts, _)| parts <= 300 && !guarded);
            prop_assert_eq!(state.bulk == Bulk::MayStart, starts);
        }
    }
}

// Property: a live over its target of 5 s stops no job up to 15 s, three times the target; past them the jobs wait until
// it is back at the target, and one whose lag nobody knows holds them no longer. A live that is late for good holds them
// for 10 min, then lets them go for 5 min, again and again; and whatever live does, also when it is in time for one tick
// now and then, the jobs have a third of the time less one wait. Source of truth: docs/spec/flow.md#jobs-wait, the ticks
// counted here by hand.
#[test]
fn the_wait_for_live_has_a_bound() {
    const FALLS: [f64; 7] = [2.0, 10.0, 16.0, 14.0, 5.1, 5.0, 14.0];
    let of = |lag_s: &dyn Fn(u64) -> Option<f64>| -> Vec<bool> {
        let mut way = GiveWay::default();
        let ticks = 0..6 * 60 * 6_u64;
        ticks.map(|n| way.tick(time(n * 10), lag_s(n))).collect()
    };
    let waits = |late: &dyn Fn(u64) -> bool| of(&|n| Some(if late(n) { 15.1 } else { 5.0 }));
    let lengths = |waits: &[bool]| -> Vec<(bool, usize)> {
        let same = waits.chunk_by(|a, b| a == b);
        same.map(|c| (c[0], c.len())).take(4).collect()
    };
    assert_eq!(lengths(&waits(&|_| false)), [(false, 2_160)]);
    assert_eq!(lengths(&of(&|_| Some(15.0))), [(false, 2_160)]);
    let falls = |n: u64| FALLS.get(usize::try_from(n).unwrap()).copied();
    assert_eq!(
        lengths(&of(&|n| falls(n).or(Some(10.0)))),
        [(false, 2), (true, 3), (false, 2_155)]
    );
    let ends = |n: u64| (n < 4).then_some(16.0);
    assert_eq!(lengths(&of(&ends)), [(true, 4), (false, 2_156)]);
    assert_eq!(
        lengths(&waits(&|n| (6..9).contains(&n))),
        [(false, 6), (true, 3), (false, 2_151)]
    );
    assert_eq!(
        lengths(&waits(&|_| true)),
        [(true, 60), (false, 30), (true, 60), (false, 30)]
    );
    for every in [1, 2, 3, 7, 59, 60, 61, 400] {
        for in_time in [1, 5, 30] {
            let all = waits(&|n| n % (every + in_time) >= in_time);
            let go = all.iter().filter(|waits| !*waits).count();
            assert!((all.len() - go) <= 60 + 2 * go, "{every} {in_time}: {go}");
        }
    }
    // The clock of the host goes 8 h ahead in a wait: the jobs go on for their 5 min, not for 4 h.
    let mut way = GiveWay::default();
    let ahead = |n: u64| if n < 30 { 0 } else { 8 * 3_600 };
    let waits: Vec<bool> = (0..200)
        .map(|n| way.tick(time(n * 10 + ahead(n)), Some(15.1)))
        .collect();
    assert_eq!(
        lengths(&waits),
        [(true, 30), (false, 30), (true, 60), (false, 30)]
    );
}

// Property: the `store` part of a reading holds the bytes of every table, the volume, `disk_free_min` with the
// partition that `"auto"` follows (the largest one of a record table, also when the 10 GB floor is above it), the
// partition with the most parts, and the whole months before the current one of `events` and `copy_changes`: their
// count and sizes, and the oldest three by name. A size, a percent and a record with no partition name no largest
// partition; the partition from 2040, the current month and the months of other tables are no month to drop. Each
// table has its rows and its bytes, the largest first, and a table of a step of a run has none.
// Source of truth: the first column of the table of docs/spec/flow.md#disk (150 GB gives 180 GB), its 10 GB floor,
// the keys of docs/spec/flow.md#status; the sums and 15% of 1 TB by hand.
#[test]
fn sizes_of_a_reading() {
    const GB: u64 = 1_000_000_000;
    // 2027-05-12.
    let at = UNIX_EPOCH + Duration::from_millis(1_810_112_043_000);
    let volume = Volume {
        free: 400 * GB,
        total: 1_000 * GB,
    };
    let part = |table: &str, partition: &str, parts, gb: u64, record| PartitionSize {
        table: table.to_owned(),
        partition: partition.to_owned(),
        parts,
        rows: gb * 10,
        bytes: gb * GB,
        record,
    };
    let full = [
        part("events", "0", 1, 1, true),
        part("events", "1", 1, 2, true),
        part("events", "202701", 1, 10, true),
        part("events", "202702", 1, 20, true),
        part("events", "202704", 1, 90, true),
        part("events", "202705", 4, 150, true),
        part("copy_changes", "202702", 1, 7, true),
        part("copy_changes", "202705", 9, 40, true),
        part("wanted_log", "202701", 1, 3, true),
        part("author_kind", "tuple()", 2, 200, false),
        part("lists", "202705", 5, 500, false),
        part("author_kind_next", "202705", 1, 900, false),
    ];
    let small = [part("events", "202705", 2, 5, true)];
    let none =
        serde_json::json!({ "count": 0, "events_bytes": 0, "copies_bytes": 0, "oldest": [] });
    let month = |month: &str, events: u64, copies: u64| serde_json::json!({ "month": month, "events_bytes": events * GB, "copies_bytes": copies * GB });
    let largest = |bytes: u64| serde_json::json!({ "table": "events", "partition": "202705", "bytes": bytes * GB });
    let most = |table: &str| serde_json::json!({ "table": table, "partition": "202705" });
    let table = |name: &str, gb: u64| serde_json::json!([name, gb * 10, gb * GB]);
    let one = [table("events", 5)];
    let cases = [
        (
            DiskFreeMin::Auto,
            &full[..],
            serde_json::json!({ "tables_bytes": 1_023 * GB, "volume_bytes": 1_000 * GB,
                "disk_free_min_bytes": 180 * GB, "largest_partition": largest(150), "most_parts": most("copy_changes"),
                "months": { "count": 4, "events_bytes": 121 * GB, "copies_bytes": 7 * GB,
                            "oldest": [month("before 2020", 1, 0), month("2027-01", 10, 0), month("2027-02", 20, 7)] },
                "tables": [table("lists", 500), table("events", 273), table("author_kind", 200),
                           table("copy_changes", 47), table("wanted_log", 3)] }),
        ),
        (
            DiskFreeMin::Auto,
            &small[..],
            serde_json::json!({ "tables_bytes": 5 * GB, "volume_bytes": 1_000 * GB,
                "disk_free_min_bytes": 10 * GB, "largest_partition": largest(5), "most_parts": most("events"),
                "months": none, "tables": one }),
        ),
        (
            DiskFreeMin::Auto,
            &[],
            serde_json::json!({ "tables_bytes": 0, "volume_bytes": 1_000 * GB, "disk_free_min_bytes": 10 * GB,
                "months": none, "tables": [] }),
        ),
        (
            DiskFreeMin::Bytes(200 * GB),
            &small[..],
            serde_json::json!({ "tables_bytes": 5 * GB, "volume_bytes": 1_000 * GB,
                "disk_free_min_bytes": 200 * GB, "most_parts": most("events"), "months": none,
                "tables": one }),
        ),
        (
            DiskFreeMin::Percent(15),
            &small[..],
            serde_json::json!({ "tables_bytes": 5 * GB, "volume_bytes": 1_000 * GB,
                "disk_free_min_bytes": 150 * GB, "most_parts": most("events"), "months": none,
                "tables": one }),
        ),
    ];
    for (min, parts, want) in cases {
        let got = serde_json::to_value(Sizes::of(min, volume, parts, at)).unwrap();
        assert_eq!(got, want, "{min:?}");
    }
}

// Property: the inserts refused since the last look are the growth of the count of the server; after a restart of the server
// (a lower uptime, or a lower count) they are all that it counts now. Source of truth: ClickHouse counts `system.events` and
// `uptime()` from 0 at each start.
#[test]
fn refused_inserts_since_the_last_look() {
    let at = |uptime, inserts| Refused { uptime, inserts };
    for (last, now, want) in [
        (at(100, 1), at(110, 1), 0),
        (at(100, 1), at(110, 3), 2),
        (at(100, 1), at(5, 9), 9),
        (at(100, 7), at(200, 3), 3),
    ] {
        assert_eq!(now.since(last), want, "{now:?} after {last:?}");
    }
}
