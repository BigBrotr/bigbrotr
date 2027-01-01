use super::*;

const GB: u64 = 1_000_000_000;

// Property: what frees the disk always runs; what reads runs at any free space; what takes little stays above the point at
// which live stops, what writes much above that at which history stops, and the rest is told to the byte. Source of
// truth: the table.
#[test]
fn what_may_run_at_a_free_disk() {
    let at = |free| Machine {
        free: free * GB,
        collection: 14 * GB,
        history: 18 * GB,
        is_live_late: false,
        is_engine_behind: false,
    };
    let room = |gb| Some(Waits::Room(gb * GB));
    let (little, much) = (Writes::Little(GB), Writes::Much(40 * GB));
    for (free, frees, nothing, little_waits, much_waits) in [
        (0, None, None, room(15), room(58)),
        (14, None, None, room(1), room(44)),
        (15, None, None, None, room(43)),
        (57, None, None, None, room(1)),
        (58, None, None, None, None),
    ] {
        let got = [Writes::Frees, Writes::Nothing, little, much].map(|w| at(free).holds(w));
        assert_eq!(
            got,
            [frees, nothing, little_waits, much_waits],
            "{free} GB free"
        );
    }
    // a size that no disk has is no room
    assert!(matches!(
        at(58).holds(Writes::Much(u64::MAX)),
        Some(Waits::Room(_))
    ));
}

// Property: a live that is late, and merges that do not keep up, hold back everything but what frees the disk, and the word
// is the one whose end starts the act. Source of truth: the table.
#[test]
fn live_goes_first() {
    for (late, behind, free, wait) in [
        (true, false, 100, Waits::Live),
        (false, true, 100, Waits::Engine),
        (true, true, 100, Waits::Live),
        (true, false, 10, Waits::Room(48 * GB)),
    ] {
        let on = Machine {
            free: free * GB,
            collection: 14 * GB,
            history: 18 * GB,
            is_live_late: late,
            is_engine_behind: behind,
        };
        assert_eq!(on.holds(Writes::Much(40 * GB)), Some(wait));
        assert_eq!(on.holds(Writes::Frees), None);
        assert!(on.holds(Writes::Nothing).is_some());
    }
}
