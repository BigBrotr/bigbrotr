//! What a connection says of a relay, as tables worked by hand, and random checks against the plain reading of them.

use bigbrotr_core::refusal::Closed;
use bigbrotr_core::relay_check::{Answer, Road, Silences, Standing, State};
use bigbrotr_core::said;
use proptest::prelude::*;

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;

/// A no is a no, "not now" says nothing of the relay, and every other status is an error of a host that answered.
#[test]
fn what_an_answer_is() {
    for (status, has_retry_after, want) in [
        (401, false, Answer::Refuses),
        (403, true, Answer::Refuses),
        (429, false, Answer::Later),
        (503, true, Answer::Later),
        (503, false, Answer::Error),
        (200, false, Answer::Error),
        (404, false, Answer::Error),
    ] {
        assert_eq!(Answer::of_http(status, has_retry_after), want, "{status}");
    }
    for (text, want) in [
        ("auth-required: prove it", Answer::AuthRequired),
        ("blocked: not you", Answer::Refuses),
        ("restricted: members", Answer::Refuses),
        ("rate-limited: slow down", Answer::Later),
        ("error: no kinds given", Answer::Online),
        ("", Answer::Online),
    ] {
        assert_eq!(Answer::of_closed(Closed::parse(text)), want, "{text}");
    }
}

/// A relay says each of its answers itself; an error is the word of its host alone.
fn speaks(answer: Answer) -> bool {
    !matches!(answer, Answer::Silent | Answer::Error)
}

/// A web site that forbids us is no relay, and a relay that does is one.
#[test]
fn only_words_of_the_protocol_make_a_relay() {
    for (spoke, state) in [(false, State::NotChecked), (true, State::Refuses)] {
        let s = Standing::new(0).after(Answer::Refuses, spoke, 0, 1);
        assert_eq!((s.state, s.answered_ms.is_some()), (state, spoke));
        // After its first answer a no of its host is its no.
        let s = Standing::new(0).after(Answer::Online, true, 0, 1);
        let s = s.after(Answer::Refuses, spoke, HOUR, 1);
        assert_eq!(s.state, State::Refuses);
    }
}

/// An answer, its minute, then the state, since when, until when, and when to look again, in minutes.
type Row = (Answer, i64, State, i64, i64, i64);

#[test]
fn how_a_relay_stands() {
    use Answer::*;
    use State::{NoAnswer, NotChecked};
    let day = 1_440;
    let stories: [(&str, &[Row]); 8] = [
        (
            "one silence changes nothing, the second tells since the first, an answer ends it at once",
            &[
                (Online, 0, State::Online, 0, 120, 60),
                (Online, 60, State::Online, 0, 180, 120),
                (Silent, 120, State::Online, 0, 180, 121),
                (Silent, 121, NoAnswer, 120, 241, 122),
                (Silent, 180, NoAnswer, 120, 300, 240),
                (Online, 240, State::Online, 240, 360, 300),
            ],
        ),
        (
            "a silence between two answers leaves no mark",
            &[
                (Online, 0, State::Online, 0, 120, 60),
                (Silent, 60, State::Online, 0, 120, 61),
                (Online, 61, State::Online, 0, 181, 121),
                (Silent, 121, State::Online, 0, 181, 122),
            ],
        ),
        (
            "what is silent for long is looked at once a day, and that holds for two",
            &[
                (Online, 0, State::Online, 0, 120, 60),
                (Silent, 60, State::Online, 0, 120, 61),
                (Silent, 61, NoAnswer, 60, 181, 62),
                (
                    Silent,
                    60 + 9 * day,
                    NoAnswer,
                    60,
                    60 + 11 * day,
                    60 + 10 * day,
                ),
            ],
        ),
        (
            "a state ends when nobody looked, and an answer after that begins a new one",
            &[
                (Online, 0, State::Online, 0, 120, 60),
                (Online, 130, State::Online, 130, 250, 190),
            ],
        ),
        (
            "what never answered is not checked, and is looked at ever more rarely",
            &[
                (Silent, 0, NotChecked, 0, 0, 60),
                (Silent, 60, NotChecked, 0, 0, 120),
                (Silent, 9 * day, NotChecked, 0, 0, 18 * day),
                (
                    Online,
                    18 * day,
                    State::Online,
                    18 * day,
                    18 * day + 120,
                    18 * day + 60,
                ),
            ],
        ),
        (
            "a host that gives errors answers: it is never silent, and two errors are a no",
            &[
                (Online, 0, State::Online, 0, 120, 60),
                (Error, 60, State::Online, 0, 120, 61),
                (Error, 61, State::Refuses, 60, 181, 62),
                (Error, 120, State::Refuses, 60, 240, 180),
                (Silent, 180, NoAnswer, 180, 420, 300),
                (Error, 300, State::Refuses, 300, 780, 540),
                (Online, 310, State::Online, 310, 430, 370),
            ],
        ),
        (
            "what gave only errors never was a relay",
            &[
                (Error, 0, NotChecked, 0, 0, 60),
                (Error, 60, NotChecked, 0, 0, 120),
            ],
        ),
        (
            "a no holds like a silence; not now changes nothing",
            &[
                (AuthRequired, 0, State::AuthRequired, 0, 120, 60),
                (Refuses, 60, State::Refuses, 60, 180, 61),
                (Later, 61, State::Refuses, 60, 180, 121),
                (Refuses, 121, State::Refuses, 60, 243, 182),
            ],
        ),
    ];
    for (story, lines) in stories {
        let mut s = Standing::new(0);
        for &(answer, at, state, since, until, next) in lines {
            s = s.after(answer, speaks(answer), at * MIN, 1);
            assert_eq!(
                (s.state, s.since_ms / MIN, s.until_ms / MIN, s.next_ms / MIN),
                (state, since, until, next),
                "{story}: minute {at}"
            );
        }
    }
}

/// A host with a thousand relays is not asked more than one of them every two minutes.
#[test]
fn a_host_of_many_is_asked_slowly() {
    for (on_host, minutes) in [(0, 60), (1, 60), (30, 60), (31, 62), (1_000, 2_000)] {
        let s = Standing::new(0).after(Answer::Online, true, 0, on_host);
        assert_eq!(s.next_ms, minutes * MIN, "{on_host}");
        assert_eq!(s.until_ms, 2 * minutes * MIN, "{on_host}");
    }
}

/// A silence counts when another host answered over the same road a connection that was opened while it lasted, before or
/// after the silence is known. Without one it is never told.
#[test]
fn a_silence_needs_a_witness_on_each_of_its_roads() {
    use Road::{Names, Tor, V4, V6};
    const SILENT: u32 = 1;
    /// The roads of the silence, then the witnesses: host, roads, when it was opened.
    type Case = (
        &'static str,
        &'static [Road],
        &'static [(u32, &'static [Road], i64)],
        bool,
    );
    let cases: [Case; 11] = [
        (
            "another host in the same seconds",
            &[Names, V4],
            &[(2, &[Names, V4], 12_000)],
            true,
        ),
        ("asked at once after it", &[V4], &[(2, &[V4], 24_000)], true),
        ("its own host", &[V4], &[(SILENT, &[V4], 12_000)], false),
        (
            "opened before it: the line can have gone since",
            &[V4],
            &[(2, &[V4], 9_999)],
            false,
        ),
        (
            "the line can have come back since",
            &[V4],
            &[(2, &[V4], 25_001)],
            false,
        ),
        ("over Tor", &[Tor], &[(2, &[Tor], 12_000)], true),
        (
            "over Tor, and our own line works",
            &[Tor],
            &[(2, &[Names, V4], 12_000)],
            false,
        ),
        (
            "only IPv6, and that is broken here",
            &[Names, V6],
            &[(2, &[Names, V4], 12_000)],
            false,
        ),
        (
            "both, and one of them is broken here",
            &[Names, V4, V6],
            &[(2, &[Names, V4], 12_000)],
            false,
        ),
        (
            "both, each with a witness",
            &[Names, V4, V6],
            &[(2, &[Names, V4], 12_000), (3, &[V6], 13_000)],
            true,
        ),
        (
            "its name was not found, and our name server works",
            &[Names],
            &[(2, &[Names, V6], 12_000)],
            true,
        ),
    ];
    for (why, roads, witnesses, counts) in cases {
        let mut after = Silences::default();
        assert_eq!(
            after.silent(SILENT, roads.to_vec(), (10_000, 20_000), "s"),
            None
        );
        let mut told = Vec::new();
        for &(host, of, opened_ms) in witnesses.iter().chain(witnesses) {
            told.extend(after.answered(host, of, opened_ms));
        }
        assert_eq!(told, if counts { vec!["s"] } else { vec![] }, "once: {why}");

        let mut before = Silences::default();
        for &(host, of, opened_ms) in witnesses {
            before.answered(host, of, opened_ms);
        }
        // Others that answered since push no witness out, but of the same host.
        before.answered(SILENT, roads, 15_000);
        let told = before.silent(SILENT, roads.to_vec(), (10_000, 20_000), "s");
        assert_eq!(told.is_some(), counts, "{why}");
    }
    let mut s = Silences::default();
    s.silent(SILENT, vec![V4], (10_000, 20_000), "s");
    s.forget(35_000, 10_000);
    assert_eq!(s.answered(2, &[V4], 20_000), Vec::<&str>::new());
}

fn answers() -> impl Strategy<Value = Vec<(Answer, i64)>> {
    let answer = prop_oneof![
        3 => Just(Answer::Online),
        1 => Just(Answer::AuthRequired),
        1 => Just(Answer::Refuses),
        1 => Just(Answer::Later),
        2 => Just(Answer::Error),
        4 => Just(Answer::Silent),
    ];
    let gap = prop_oneof![0..3 * MIN, 0..4 * HOUR, 0..3 * DAY];
    prop::collection::vec((answer, gap), 1..40)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20_000))]

    /// Read back from all the checks: the last word is the last answer; `NoAnswer` stands only after an answer, with two
    /// failures a minute apart and nothing else between them, of which the last is a silence; the next look is a minute
    /// away at least, and what has answered is looked at once a day.
    #[test]
    fn the_state_is_what_the_checks_say(checks in answers()) {
        let (mut s, mut at, mut said, mut failures) = (Standing::new(0), 0, None, Vec::new());
        for (answer, gap) in checks {
            at += gap;
            s = s.after(answer, speaks(answer), at, 1);
            let failed = matches!(answer, Answer::Silent | Answer::Error);
            match answer {
                Answer::Later => {}
                Answer::Silent | Answer::Error => failures.push(at),
                _ => { said = Some(answer.word()); failures.clear(); }
            }
            let two = said.is_some() && failures.first().is_some_and(|&first| at - first >= MIN);
            if failed && two {
                let want = if answer == Answer::Silent { State::NoAnswer } else { State::Refuses };
                prop_assert_eq!(s.state, want);
            } else if failed {
                prop_assert!(s.state != State::NoAnswer);
            }
            match s.state {
                State::NoAnswer => prop_assert!(failures.contains(&s.since_ms)),
                State::NotChecked => {}
                State::Refuses if !failures.is_empty() => {}
                state => prop_assert_eq!(Some(state.word()), said),
            }
            prop_assert!(s.since_ms <= at && s.next_ms >= at + MIN);
            prop_assert!(said.is_none() || s.next_ms <= at + DAY);
            let holds = answer != Answer::Later && (!failed || two);
            prop_assert!(!holds || s.until_ms > s.next_ms);
            prop_assert_eq!(s.at(s.until_ms).state, State::NotChecked);
        }
    }
}

/// What a relay says can hold our own address and a secret path: neither is kept, and no more than 200 characters are.
#[test]
fn the_text_of_a_relay_gives_no_address_away() {
    for (said, kept) in [
        (
            "blocked: (wss://a.example/x?y=1), ip=203.0.113.9; [2001:db8::1]:443 and 2001:db8::2.",
            "blocked: (<url>), <address>; <address> and <address>.",
        ),
        ("restricted: members only", "restricted: members only"),
        ("", ""),
    ] {
        assert_eq!(said::clean(said), kept);
    }
    let long = "x ".repeat(1 << 19);
    assert_eq!(said::clean(&long).chars().count(), said::MOST);
}
