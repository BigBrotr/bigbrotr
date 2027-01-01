#![allow(clippy::unwrap_used)]

use bigbrotr_pages::event::{Method, State};

use super::copies::{Change, Copy};
use super::thread::{Post, answers, order};
use super::*;

/// One letter for an id.
fn id(letter: char) -> String {
    letter.to_string().repeat(64)
}

fn tag(of: &[&str]) -> Vec<String> {
    of.iter().map(|one| (*one).to_owned()).collect()
}

#[test]
fn the_state_of_a_copy_is_its_last_change_or_the_last_reading_of_its_time() {
    use Method::{Ids, Import, Live, Past};
    use State::{Found, IdOnly, NoLongerFound, NotChecked, NotFound};
    type Case = (
        &'static [(i64, u16, Method)],
        i64,
        State,
        Option<i64>,
        Option<i64>,
        &'static [(i64, bool)],
    );
    // changes, the last reading; state, first and last seen, checks
    let cases: [Case; 9] = [
        (&[], 0, NotChecked, None, None, &[]),
        (&[], 50, NotFound, None, None, &[(50, false)]),
        (
            &[(10, 0, Live)],
            0,
            Found,
            Some(10),
            Some(10),
            &[(10, true)],
        ),
        (
            &[(10, 0, Live)],
            50,
            Found,
            Some(10),
            Some(50),
            &[(10, true)],
        ),
        (
            &[(10, 0, Live), (20, 1, Past)],
            50,
            NoLongerFound,
            Some(10),
            Some(10),
            &[(10, true), (20, false)],
        ),
        (
            &[(30, 2, Past), (10, 0, Live), (20, 1, Past)],
            0,
            Found,
            Some(10),
            Some(30),
            &[(10, true), (20, false), (30, true)],
        ),
        // the relay lists the id, and no reading gave the event
        (
            &[(10, 0, Ids)],
            50,
            IdOnly,
            Some(10),
            Some(10),
            &[(10, true)],
        ),
        (
            &[(10, 0, Ids), (20, 0, Live)],
            0,
            Found,
            Some(10),
            Some(20),
            &[(10, true)],
        ),
        // this installation knows better than an import
        (
            &[(5, 0, Import), (9, 1, Import), (10, 0, Live)],
            0,
            Found,
            Some(10),
            Some(10),
            &[(10, true)],
        ),
    ];
    for (changes, asked_ms, state, first, last, checks) in cases {
        let change = |(at_ms, number, method): &(i64, u16, Method)| Change {
            at_ms: *at_ms,
            number: *number,
            method: *method,
            with_auth: false,
        };
        let changes: Vec<Change> = changes.iter().map(change).collect();
        let copy = Copy::of(&changes, asked_ms);
        let seen = (copy.state, copy.first_seen_ms, copy.last_seen_ms);
        assert_eq!(seen, (state, first, last), "{changes:?}");
        let had: Vec<(i64, bool)> = copy
            .checks
            .iter()
            .map(|check| (check.at_ms, check.found))
            .collect();
        assert_eq!(had, checks, "{changes:?}");
    }
    let change = Change {
        at_ms: 10,
        number: 0,
        method: Live,
        with_auth: true,
    };
    let seen = Copy::of(&[change], 50).last_seen_ms;
    assert_eq!(seen, Some(10), "a reading without auth says nothing of it");
}

#[test]
fn a_reply_names_the_start_of_its_thread_and_the_one_that_it_answers() {
    let (a, b, c) = (&*id('a'), &*id('b'), &*id('c'));
    for (kind, tags, want) in [
        (1, vec![], None),
        (1, vec![tag(&["e", "no id"])], None),
        (7, vec![tag(&["e", a])], None),
        (1, vec![tag(&["e", a, "", "root"])], Some((a, a))),
        (
            1,
            vec![tag(&["e", a, "", "root"]), tag(&["e", b, "", "reply"])],
            Some((a, b)),
        ),
        (1, vec![tag(&["e", c, "", "mention"])], None),
        // the old form: the first is the start, the last is answered
        (
            1,
            vec![tag(&["e", a]), tag(&["e", c]), tag(&["e", b])],
            Some((a, b)),
        ),
        (1111, vec![tag(&["E", a]), tag(&["e", b])], Some((a, b))),
        (1111, vec![tag(&["e", b])], Some((b, b))),
    ] {
        assert_eq!(answers(kind, &tags), want, "{kind} {tags:?}");
    }
}

#[test]
fn a_thread_is_in_the_order_of_reading() {
    let post = |letter, created_at, root: char, parent: char| Post {
        id: id(letter),
        pubkey: id('f'),
        created_at,
        kind: 1,
        tags: vec![
            tag(&["e", &id(root), "", "root"]),
            tag(&["e", &id(parent), "", "reply"]),
        ],
        text: String::new(),
    };
    let steps = |here: &Post, posts: &[Post]| -> Vec<(usize, char, bool)> {
        let steps = order(here, posts);
        let step =
            |step: &thread::Step| (step.depth, step.id.chars().next().unwrap(), step.is_found);
        steps.iter().map(step).collect()
    };
    let start = Post {
        tags: vec![],
        ..post('a', 1, 'a', 'a')
    };
    let replies = [
        post('d', 9, 'a', 'b'),
        post('c', 3, 'a', 'a'),
        post('b', 2, 'a', 'a'),
        post('e', 4, 'a', '9'),
    ];
    assert_eq!(
        steps(&start, &replies),
        [
            (0, 'a', true),
            (1, 'b', true),
            (2, 'd', true),
            (1, 'c', true),
            (1, '9', false),
            (2, 'e', true)
        ]
    );
    // in the middle of a thread: what stands above it, then the event
    assert_eq!(
        steps(&post('d', 9, 'a', 'b'), &[start]),
        [(0, 'a', true), (1, 'b', false), (2, 'd', true)]
    );
    // two that answer each other are no thread of this event, and the walk ends
    let round = [post('b', 2, 'c', 'c'), post('c', 3, 'b', 'b')];
    assert_eq!(steps(&post('a', 1, 'a', 'a'), &round).len(), 2);
}

#[test]
fn versions_are_counted_by_month() {
    let at = |day: &str| u64::try_from(Date::parse_day(day).unwrap().start_ms() / 1_000).unwrap();
    let rows = [
        ("2026-12-20", 9),
        ("2026-12-02", 8),
        ("2026-11-20", 7),
        ("2026-09-01", 5),
    ];
    let versions = |total| Versions {
        rows: rows
            .iter()
            .map(|(day, tags)| (at(day), id('a'), *tags))
            .collect(),
        total,
        since: 0,
    };
    let now = at("2026-12-31");
    let whole = growth(&versions(4), now);
    assert_eq!(
        whole.first_day,
        Date::parse_day("2026-09-01").unwrap().days()
    );
    assert_eq!(whole.new_versions, [1, 0, 1, 2].map(Some));
    assert_eq!(whole.tags, [Some(5), None, Some(7), Some(9)]);
    assert_eq!(
        (
            whole.new_versions_30_days,
            whole.new_versions_30_days_before
        ),
        (2, 1)
    );
    assert_eq!(whole.tags_30_days_ago, Some(7));
    // only the newest were read
    assert_eq!(growth(&versions(9), now).new_versions, [0, 1, 2].map(Some));
}

#[test]
fn a_relay_has_an_older_version_only_when_one_is_older() {
    let rows = [(30, id('c'), 1), (20, id('b'), 1), (10, id('a'), 1)];
    let versions = |read: usize| Versions {
        rows: rows.iter().take(read).cloned().collect(),
        total: 3,
        since: 10,
    };
    let change = Change {
        at_ms: 1,
        number: 0,
        method: Method::Live,
        with_auth: false,
    };
    let relay = Relay {
        number: 7,
        url: "wss://relay.example".to_owned(),
        asked_ms: 5,
        listed: 0,
    };
    // the relay has the version `held`, and the reader looks at `here`
    for (held, here, read, state) in [
        ('a', 'b', 3, State::OlderVersion),
        ('c', 'b', 3, State::NotFound),
        ('c', 'a', 3, State::NotFound),
        // the event is not among the newest ones, which were read
        ('c', 'a', 2, State::NotFound),
        ('b', 'a', 2, State::NotFound),
    ] {
        let event = Signed {
            id: id(here),
            pubkey: id('f'),
            created_at: 10,
            kind: 0,
            tags: Vec::new(),
            content: None,
            sig: String::new(),
        };
        let on = BTreeMap::from([(7, vec![change])]);
        let copies = Copies::from([(id(held), on)]);
        let on = on_relays(
            &event,
            std::slice::from_ref(&relay),
            &copies,
            Some(&versions(read)),
            &[],
        );
        assert_eq!(on[0].state, state, "{held} {here} {read}");
    }
}

#[test]
fn a_list_is_read_in_pages() {
    let asked = |after: Option<&str>| EventAsked {
        after: after.map(str::to_owned),
        limit: 2,
        ..EventAsked::default()
    };
    let page = asked(None).page("relays", vec![1, 2, 3], None);
    assert_eq!(
        (page.total, page.rows, page.next.as_deref()),
        (3, vec![1, 2], Some("relays-2"))
    );
    let last = asked(Some("relays-2")).page("relays", vec![1, 2, 3], None);
    assert_eq!((last.first, last.rows, last.next), (3, vec![3], None));
    assert_eq!(
        asked(Some("relays-2"))
            .page("thread", vec![1, 2], None)
            .first,
        1
    );
    for (after, is_good) in [
        (None, true),
        (Some("follows-50"), true),
        (Some("follows"), false),
        (Some("x-5"), false),
        (Some("relays--1"), false),
    ] {
        assert_eq!(asked(after).check().is_ok(), is_good, "{after:?}");
    }
}
