use std::collections::{HashMap, HashSet};

use bigbrotr_core::{Access, EventId, Kind, Window};

use super::{Asked, Changes, IDS, Known, Missing};

const NOTE: Kind = Kind(1);
const PROFILE: Kind = Kind(0);

fn known(n: u32, kind: Kind) -> Known {
    let mut id = [0; 32];
    id[..4].copy_from_slice(&n.to_le_bytes());
    Known {
        created_at: u64::from(n),
        id: EventId(id),
        kind,
        seq: 0,
        noticed_at_ms: 5,
        access: Access::Anon,
        only_announced: false,
    }
}

fn asked() -> Asked {
    let window = Window {
        t_from: 0,
        t_to: 100_000,
    };
    Asked {
        window,
        kinds: None,
        access: Access::Anon,
        by_neg: false,
        started_ms: 10,
    }
}

fn came<'a>(of: impl IntoIterator<Item = &'a Known>) -> HashMap<EventId, (u64, Kind)> {
    of.into_iter()
        .map(|k| (k.id, (k.created_at, k.kind)))
        .collect()
}

/// All that is asked by id is answered with those of `holds`. Returns the changes and how many ids were asked.
fn ends(mut missing: Missing, holds: &HashSet<EventId>) -> (Changes, usize) {
    let mut asked = 0;
    while let Some(ids) = missing.ask() {
        assert!(!ids.is_empty() && ids.len() <= IDS);
        asked += ids.len();
        let given = ids.into_iter().filter(|id| holds.contains(id)).collect();
        missing.answered(&given);
    }
    (missing.changes(99), asked)
}

#[test]
fn an_event_vanishes_and_appears_again() {
    let all = [
        known(1, NOTE),
        known(2, NOTE),
        Known {
            seq: 1,
            ..known(3, NOTE)
        },
    ];
    let (changes, asked) = ends(
        Missing::new(&asked(), &all, &came(&all[1..])),
        &HashSet::new(),
    );
    let states: Vec<_> = changes
        .copies
        .iter()
        .map(|k| (k.created_at, k.seq, k.noticed_at_ms))
        .collect();
    assert_eq!((states, asked), (vec![(1, 1, 99), (3, 2, 99)], 1));
}

#[test]
fn what_comes_by_id_did_not_vanish() {
    let all: Vec<Known> = (0..1_200).map(|n| known(n, NOTE)).collect();
    // The first one came, so nothing was dropped below it.
    let missing = Missing::new(&asked(), &all, &came(&all[..1]));
    let holds = all
        .iter()
        .filter(|k| k.created_at % 2 == 0)
        .map(|k| k.id)
        .collect();
    let (changes, asked) = ends(missing, &holds);
    assert_eq!(
        (changes.copies.len(), changes.served_by_id, asked),
        (600, 599, 1_199)
    );
    assert!(changes.copies.iter().all(|k| k.created_at % 2 == 1));
}

#[test]
fn an_answer_says_nothing_of_what_it_would_not_have() {
    let kept = known(1, NOTE);
    let of = |k: Known, asked: Asked| Missing::new(&asked, &[k], &HashMap::new()).ask().is_some();
    assert!(of(kept, asked()));
    for private in [4, 1059, 78, 30078] {
        assert!(!of(known(1, Kind(private)), asked()));
    }
    let login = Known {
        access: Access::Auth,
        ..kept
    };
    assert!(
        !of(login, asked())
            && of(
                login,
                Asked {
                    access: Access::Auth,
                    ..asked()
                }
            )
    );
    let listed = Known {
        only_announced: true,
        ..kept
    };
    assert!(
        !of(listed, asked())
            && of(
                listed,
                Asked {
                    by_neg: true,
                    ..asked()
                }
            )
    );
    assert!(!of(Known { seq: 1, ..kept }, asked()), "it is gone already");
    assert!(
        !of(
            Known {
                noticed_at_ms: 10,
                ..kept
            },
            asked()
        ),
        "it came after the question"
    );
    assert!(!of(
        kept,
        Asked {
            kinds: Some([PROFILE].into()),
            ..asked()
        }
    ));
    assert!(!of(
        kept,
        Asked {
            window: Window { t_from: 2, t_to: 9 },
            ..asked()
        }
    ));
}

/// 500 of them speak for all, as nothing that is older came.
#[test]
fn a_relay_that_dropped_what_is_old_is_not_asked_for_each_event() {
    let all: Vec<Known> = (0..5_000).map(|n| known(n, NOTE)).collect();
    let missing = || Missing::new(&asked(), &all, &came(&all[4_000..]));
    let (changes, asked) = ends(missing(), &HashSet::new());
    assert_eq!((changes.copies.len(), asked), (4_000, IDS));

    // It gives one of those asked for all of them: then each one is asked.
    let (changes, asked) = ends(missing(), &HashSet::from([all[0].id]));
    assert_eq!((changes.copies.len(), changes.served_by_id), (3_999, 1));
    assert_eq!(asked, IDS + 3_999);
}

/// It keeps the profiles of all times and the notes of the last days.
#[test]
fn a_relay_that_drops_one_kind_is_asked_for_some_of_the_kind() {
    let kind = |n| if n % 10 == 0 { PROFILE } else { NOTE };
    let all: Vec<Known> = (0..10_000).map(|n| known(n, kind(n))).collect();
    let left = all
        .iter()
        .filter(|k| k.kind == PROFILE || k.created_at > 8_000);
    let (changes, asked) = ends(Missing::new(&asked(), &all, &came(left)), &HashSet::new());
    assert_eq!(changes.copies.len(), 7_200);
    assert!(asked <= IDS && changes.copies.iter().all(|k| k.kind == NOTE && k.seq == 1));
}

#[test]
fn a_relay_that_shows_nothing_has_lost_all() {
    let all = [known(1, NOTE), known(2, PROFILE)];
    let (changes, asked) = ends(
        Missing::new(&asked(), &all, &HashMap::new()),
        &HashSet::new(),
    );
    assert_eq!((changes.copies.len(), asked), (2, 2));
}
