use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::nip19::{Input, encode};
use bigbrotr_core::{EventId, PubKey};
use bigbrotr_store::door::{Removal, What};

use super::{Item, Named, State, named};

// Property: a removal begins only from a name that says what it is. Source of truth: the forms of NIP-19, by hand.
#[test]
fn a_removal_needs_a_name_that_says_what_goes() {
    let of = |words: &str| {
        let words: Vec<String> = words.split(' ').map(str::to_owned).collect();
        named(&words).ok()
    };
    let (npub, note) = (
        encode(&Input::Author(PubKey([7; 32]))),
        encode(&Input::Event(EventId([9; 32]))),
    );
    let cases = [
        (npub.clone(), Some(Named::Pubkey(PubKey([7; 32])))),
        (note.clone(), Some(Named::Event(EventId([9; 32])))),
        (
            "import 7".into(),
            Some(Named::Import(7.try_into().unwrap())),
        ),
        ("import 0".into(), None),
        ("import 65536".into(), None),
        ("import".into(), None),
        (hex::encode([7; 32]), None),
        (format!("1:{}:", hex::encode([7; 32])), None),
        (format!("{npub} {note}"), None),
        (String::new(), None),
    ];
    for (words, want) in cases {
        assert_eq!(of(&words), want, "{words}");
    }
}

// Property: each removal is in one state, the last thing that happened to it. Source of truth: the steps of the two acts,
// by hand.
#[test]
fn a_removal_is_in_the_state_of_its_last_step() {
    let at = |s: u64| Some(UNIX_EPOCH + Duration::from_secs(s));
    let of = |what, [copies, deletes, done, allowed]: [Option<SystemTime>; 4]| {
        let item = Item::of(&Removal {
            id: 1,
            what,
            asked_at: UNIX_EPOCH,
            epoch: 0,
            rules: 1,
            copies_gone_at: copies,
            deletes_at: deletes,
            done_at: done,
            allowed_at: allowed,
        });
        (item.state, item.since_ms)
    };
    let (pubkey, import) = (
        What::Pubkey(PubKey([7; 32])),
        What::Import(7.try_into().unwrap()),
    );
    let lost = What::Lost(202_611);
    let cases = [
        (pubkey, [None; 4], (State::Goes, 0)),
        (pubkey, [None, None, at(3), None], (State::Gone, 3_000)),
        (pubkey, [None, None, at(3), at(4)], (State::Allowed, 4_000)),
        (import, [None; 4], (State::Goes, 0)),
        (
            import,
            [at(1), None, None, None],
            (State::WaitsForCollect, 1_000),
        ),
        (import, [at(1), at(2), None, None], (State::Goes, 0)),
        (import, [at(1), at(2), at(3), None], (State::Gone, 3_000)),
        (lost, [None; 4], (State::WaitsForCollect, 0)),
        (lost, [None, at(2), None, None], (State::Goes, 0)),
        (lost, [at(3), at(2), at(3), None], (State::Gone, 3_000)),
    ];
    for (what, steps, want) in cases {
        assert_eq!(of(what, steps), want, "{what:?} {steps:?}");
    }
}
