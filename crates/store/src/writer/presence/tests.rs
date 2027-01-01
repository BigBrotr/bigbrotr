use bigbrotr_core::keep::{Keep, Removed, Rule};
use bigbrotr_core::reading::Reason;
use bigbrotr_core::{Access, Kind, KindRuns, RelayId, Window};

use super::{Judged, Reading, ReadingRow, Stop, What};

// Property: a reading of the past is written as whole when it read all of the time of which events are kept, and else as
// it ended, with its reason: the record refuses a row that says both. Source of truth: the cases by hand, with the oldest
// time that is kept at 100.
#[test]
fn a_reading_is_whole_when_it_read_all_that_is_kept() {
    let rule = Rule::new(&Keep::ALL, 100, 0, Removed::default()).unwrap();
    let (short, open) = (Stop::Short(Reason::NoAnswer), Stop::Open);
    let whole = (1, String::new());
    let silent = (2, Reason::NoAnswer.word());
    let cases = [
        // (asked, read down to, how it stopped), (from, read back to, outcome and reason)
        (((50, 200), 50, Stop::Whole), (100, 100, whole.clone())),
        (((50, 200), 80, short), (100, 100, whole.clone())),
        (((50, 200), 100, open), (100, 100, whole.clone())),
        (((50, 200), 101, short), (100, 101, silent.clone())),
        (((50, 200), 200, open), (100, 200, (4, String::new()))),
        (((120, 200), 150, short), (120, 150, silent.clone())),
        (((50, 90), 70, short), (50, 70, silent)),
        (((50, 90), 50, Stop::Whole), (50, 50, whole)),
    ];
    for (((t_from, t_to), reached, stop), want) in cases {
        let mut row = ReadingRow::from(&Reading {
            relay: RelayId(1),
            started_ms: 1,
            ended_ms: 2,
            of: What::Past {
                listed: None,
                window: Window { t_from, t_to },
                reached,
                stop,
                judged: Judged::default(),
            },
            access: Access::Anon,
            kinds: [Kind(1)].into_iter().collect::<KindRuns>(),
            received: 0,
            rejected: Vec::new(),
            bytes: 0,
        });
        row.obey(&rule);
        let is = (
            row.created_from,
            row.read_back_to,
            (row.outcome, row.reason),
        );
        assert_eq!(is, want, "{t_from}..{t_to} down to {reached}, {stop:?}");
    }
}
