use super::{Room, TableEntry, Volume, WHOLE};

const GB: u64 = 1_000_000_000;

// Property (docs/spec/deploy.md#restore-room): a backup that leaves 1.1 times its largest month free has a plan, and with
// one byte less it has none; what is missing is the free space at which history stops, 5/3 of 10 GB or of 1.2 times the
// largest month, with the tables that are built again, down to 0. A table with no month is no month. Source of truth:
// the sums done here by hand.
#[test]
fn the_room_of_a_backup() {
    let entry = |partition: &str, gb: u64| TableEntry {
        table: "events".to_owned(),
        partition: partition.to_owned(),
        rows: 1,
        bytes: gb * GB,
        content: String::new(),
        compacted_ms: None,
        piece: String::new(),
        chain: Vec::new(),
    };
    let tables = [entry("202501", 60), entry("202502", 100), entry(WHOLE, 300)];
    let of = |tables: &[TableEntry], rebuilt: u64, free: u64| {
        let total = 4_000 * GB;
        let room = Room::of(tables, rebuilt, Volume { free, total })?;
        assert_eq!((room.free_bytes, room.rebuilt_bytes), (free, rebuilt));
        Some((room.history_guard_bytes, room.missing_bytes))
    };
    // 1.2 x 100 GB x 5/3.
    let guard = 200 * GB;
    for (free, want) in [
        (570 * GB - 1, None),
        (570 * GB, Some((guard, 240 * GB))),
        (810 * GB - 1, Some((guard, 1))),
        (810 * GB, Some((guard, 0))),
        (4_000 * GB, Some((guard, 0))),
    ] {
        assert_eq!(of(&tables, 150 * GB, free), want, "{free}");
    }
    let floor = 16_666_666_666;
    assert_eq!(of(&[], 0, 0), Some((floor, floor)));
}
