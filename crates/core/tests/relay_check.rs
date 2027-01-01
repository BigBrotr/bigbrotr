//! What a connection says of a relay, as tables worked by hand, and random checks against the plain reading of them.

use bigbrotr_core::refusal::Closed;
use bigbrotr_core::relay_check::{Answer, Place, Silences, Standing, State};
use bigbrotr_core::said;
use bigbrotr_core::url::Network;
use proptest::prelude::*;

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;

/// A no is a no, "not now" says nothing of the relay, and every other status is silence: no relay spoke.
#[test]
fn what_an_answer_is() {
    for (status, has_retry_after, want) in [
        (401, false, Answer::Refuses),
        (403, true, Answer::Refuses),
        (429, false, Answer::Later),
        (503, true, Answer::Later),
        (503, false, Answer::Silent),
        (200, false, Answer::Silent),
        (404, false, Answer::Silent),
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

/// Each line: an answer, its minute, then the state, since when, until when, and when to look again, in minutes.
#[test]
fn how_a_relay_stands() {
    use Answer::*;
    use State::{NoAnswer, NotChecked};
    let day = 1_440;
    let stories: [(&str, &[(Answer, i64, State, i64, i64, i64)]); 6] = [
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
            s = s.after(answer, at * MIN, 1);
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
        let s = Standing::new(0).after(Answer::Online, 0, on_host);
        assert_eq!(s.next_ms, minutes * MIN, "{on_host}");
        assert_eq!(s.until_ms, 2 * minutes * MIN, "{on_host}");
    }
}

const fn of(network: Network, host: u32) -> Place {
    Place { network, host }
}

/// A silence counts when another host on the same network answered a connection that was opened while it lasted, before
/// or after the silence is known. Without one it is never told.
#[test]
fn a_silence_needs_a_witness() {
    const SILENT: Place = of(Network::Clearnet, 1);
    for (why, place, opened_ms, counts) in [
        (
            "another host in the same seconds",
            of(Network::Clearnet, 2),
            12_000,
            true,
        ),
        (
            "asked at once after it",
            of(Network::Clearnet, 2),
            24_000,
            true,
        ),
        ("its own host", SILENT, 12_000, false),
        ("another network", of(Network::Tor, 2), 12_000, false),
        (
            "opened before it: the line can have gone since",
            of(Network::Clearnet, 2),
            9_999,
            false,
        ),
        (
            "the line can have come back since",
            of(Network::Clearnet, 2),
            25_001,
            false,
        ),
    ] {
        let mut after = Silences::default();
        assert_eq!(after.silent(SILENT, 10_000, 20_000, "s"), None);
        assert_eq!(
            after.answered(place, opened_ms),
            if counts { vec!["s"] } else { vec![] },
            "{why}"
        );
        assert_eq!(
            after.answered(place, opened_ms),
            Vec::<&str>::new(),
            "told once: {why}"
        );

        let mut before = Silences::default();
        before.answered(place, opened_ms);
        // Others that answered since push no witness out, but of the same host.
        before.answered(SILENT, 15_000);
        assert_eq!(
            before.silent(SILENT, 10_000, 20_000, "s").is_some(),
            counts,
            "{why}"
        );
    }
    let mut s = Silences::default();
    s.silent(SILENT, 10_000, 20_000, "s");
    s.forget(35_000, 10_000);
    assert_eq!(
        s.answered(of(Network::Clearnet, 2), 20_000),
        Vec::<&str>::new()
    );
}

fn answers() -> impl Strategy<Value = Vec<(Answer, i64)>> {
    let answer = prop_oneof![
        3 => Just(Answer::Online),
        1 => Just(Answer::AuthRequired),
        1 => Just(Answer::Refuses),
        1 => Just(Answer::Later),
        4 => Just(Answer::Silent),
    ];
    let gap = prop_oneof![0..3 * MIN, 0..4 * HOUR, 0..3 * DAY];
    prop::collection::vec((answer, gap), 1..40)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(20_000))]

    /// Read back from all the checks: the last word is the last answer; `NoAnswer` stands only after an answer, with two
    /// silences a minute apart and nothing else between them, and begins at the first; the next look is a minute away at
    /// least, and what has answered is looked at once a day.
    #[test]
    fn the_state_is_what_the_checks_say(checks in answers()) {
        let (mut s, mut at, mut said, mut silences) = (Standing::new(0), 0, None, Vec::new());
        for (answer, gap) in checks {
            at += gap;
            s = s.after(answer, at, 1);
            match answer {
                Answer::Later => {}
                Answer::Silent => silences.push(at),
                _ => { said = Some(answer.word()); silences.clear(); }
            }
            let two = silences.first().is_some_and(|&first| at - first >= MIN);
            if answer == Answer::Silent {
                prop_assert_eq!(s.state == State::NoAnswer, two && said.is_some());
            }
            match s.state {
                State::NoAnswer => prop_assert_eq!(Some(&s.since_ms), silences.first()),
                State::NotChecked => {}
                state => prop_assert_eq!(Some(state.word()), said),
            }
            prop_assert!(s.since_ms <= at && s.next_ms >= at + MIN);
            prop_assert!(said.is_none() || s.next_ms <= at + DAY);
            let holds = !matches!(answer, Answer::Later | Answer::Silent) || (two && said.is_some());
            prop_assert!(answer == Answer::Later || !holds || s.until_ms > s.next_ms);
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
