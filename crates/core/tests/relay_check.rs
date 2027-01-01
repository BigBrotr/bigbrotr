//! What a connection says of a relay, as tables worked by hand, and random checks against the plain reading of them.

use bigbrotr_core::refusal::Closed;
use bigbrotr_core::relay_check::{Answer, Check, Line, Road, Standing, State, every_ms};
use bigbrotr_core::said;
use proptest::prelude::*;

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;
/// Of a silence beside 99 others that answered.
const CLEAR: f64 = 0.01;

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

fn check(answer: Answer, spoke: bool, weight: f64, at_ms: i64) -> Check {
    Check {
        answer,
        spoke,
        weight,
        at_ms,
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
        let s = Standing::new(0).after(check(Answer::Refuses, spoke, 1.0, 0), every_ms(false, 1));
        assert_eq!((s.state, s.answered_ms.is_some()), (state, spoke));
        // After its first answer a no of its host is its no.
        let s = Standing::new(0).after(check(Answer::Online, true, 1.0, 0), every_ms(false, 1));
        let s = s.after(check(Answer::Refuses, spoke, 1.0, HOUR), every_ms(false, 1));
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
    let stories: [(&str, &[Row]); 9] = [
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
                (Silent, 180, NoAnswer, 60, 420, 300),
                (Silent, 400, NoAnswer, 60, 1_080, 740),
                (Silent, 1_000, NoAnswer, 60, 2_880, 1_940),
                (Silent, 2_800, NoAnswer, 60, 5_680, 4_240),
            ],
        ),
        (
            "we were stopped for a week between two silences: nothing is known of that week",
            &[
                (Online, 0, State::Online, 0, 120, 60),
                (Silent, 60, State::Online, 0, 120, 61),
                (Silent, 7 * day, NotChecked, 120, 120, 7 * day + 1),
                (
                    Silent,
                    7 * day + 1,
                    NoAnswer,
                    7 * day,
                    7 * day + 121,
                    7 * day + 2,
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
                (Silent, 120, NotChecked, 0, 0, 240),
                (Silent, 240, NotChecked, 0, 0, 480),
                (Online, 480, State::Online, 480, 600, 540),
            ],
        ),
        (
            "a host that gives errors answers: it is never silent, and two errors say so",
            &[
                (Online, 0, State::Online, 0, 120, 60),
                (Error, 60, State::Online, 0, 120, 61),
                (Error, 61, State::Error, 60, 181, 62),
                (Error, 120, State::Error, 60, 240, 180),
                (Silent, 180, State::Error, 60, 240, 181),
                (Silent, 181, NoAnswer, 180, 301, 182),
                (Error, 240, NoAnswer, 180, 301, 241),
                (Error, 241, State::Error, 240, 361, 242),
                (Online, 250, State::Online, 250, 370, 310),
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
            s = s.after(
                check(answer, speaks(answer), CLEAR, at * MIN),
                every_ms(false, 1),
            );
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
        let s = Standing::new(0).after(
            check(Answer::Online, true, 1.0, 0),
            every_ms(false, on_host),
        );
        assert_eq!(s.next_ms, minutes * MIN, "{on_host}");
        assert_eq!(s.until_ms, 2 * minutes * MIN, "{on_host}");
    }
}

/// Live hears it on and on: it holds, and its next new connection comes no later for that.
#[test]
fn what_live_hears_is_still_looked_at() {
    let online = check(Answer::Online, true, 1.0, 0);
    let mut s = Standing::new(0).after(online, every_ms(true, 1));
    // At ten hours nothing was known for a while: it is online since then.
    for (at, since, until) in [(1, 0, 4), (2, 0, 4), (3, 0, 5), (4, 0, 6), (10, 10, 12)] {
        s = s.heard(at * HOUR);
        let hours = (s.since_ms / HOUR, s.until_ms / HOUR, s.next_ms / HOUR);
        assert_eq!(
            (s.state, hours),
            (State::Online, (since, until, 2)),
            "hour {at}"
        );
    }
}

/// A silence weighs the share of the other hosts that were silent too, on the road that says least for it.
#[test]
fn what_a_silence_weighs() {
    use Road::{Names, Tor, V4, V6};
    const SILENT: u32 = 0;
    const AT: i64 = 10 * MIN;
    /// The roads of the silence, then the others: how many hosts, their roads, when they were asked, whether silent.
    type Case = (
        &'static str,
        &'static [Road],
        &'static [(u32, &'static [Road], i64, bool)],
        f64,
    );
    let cases: [Case; 12] = [
        ("nobody else was asked", &[Names, V4], &[], 1.0),
        ("no road is known", &[], &[(9, &[V4], AT, false)], 1.0),
        (
            "nine others answer",
            &[Names, V4],
            &[(9, &[Names, V4], AT, false)],
            0.1,
        ),
        (
            "nine others are silent: our line is gone",
            &[V4],
            &[(9, &[V4], AT, true)],
            1.0,
        ),
        (
            "half of them: our line is bad",
            &[V4],
            &[(9, &[V4], AT, true), (10, &[V4], AT, false)],
            0.5,
        ),
        (
            "two minutes before it",
            &[V4],
            &[(9, &[V4], AT - 2 * MIN, false)],
            0.1,
        ),
        (
            "longer ago",
            &[V4],
            &[(9, &[V4], AT - 2 * MIN - 1, false)],
            1.0,
        ),
        (
            "asked at once after it",
            &[V4],
            &[(9, &[V4], AT + 15_000, false)],
            0.1,
        ),
        (
            "over Tor, and our own line works",
            &[Tor],
            &[(9, &[Names, V4], AT, false)],
            1.0,
        ),
        (
            "only IPv6, and nobody else has it",
            &[Names, V6],
            &[(9, &[Names, V4], AT, false)],
            1.0,
        ),
        (
            "both, and IPv6 is broken here",
            &[Names, V4, V6],
            &[(9, &[Names, V4], AT, false), (9, &[V6], AT, true)],
            1.0,
        ),
        (
            "both, and few have IPv6",
            &[Names, V4, V6],
            &[(99, &[Names, V4], AT, false), (1, &[V6], AT, false)],
            0.5,
        ),
    ];
    for (why, roads, others, weight) in cases {
        let mut line = Line::default();
        let mut host = SILENT;
        // Its own host says nothing of our line, however many relays it has.
        line.was_asked(SILENT, &[Names, V4, V6, Tor], AT, false);
        line.was_asked(SILENT, &[Names, V4, V6, Tor], AT, true);
        for &(hosts, over, at, is_silent) in others {
            for _ in 0..hosts {
                host += 1;
                line.was_asked(host, over, at, is_silent);
                line.was_asked(host, over, at, is_silent);
            }
        }
        assert_eq!(line.weight(SILENT, roads, AT).0, weight, "{why}");
        let most: u32 = others.iter().map(|&(hosts, ..)| hosts).sum();
        assert!(line.weight(SILENT, roads, AT).1 <= u64::from(most), "{why}");
        line.forget(AT + MIN, MIN);
        assert_eq!(
            line.weight(SILENT, roads, AT).0,
            weight,
            "nothing is forgotten too soon: {why}"
        );
        line.forget(AT + HOUR, MIN);
        assert_eq!(line.weight(SILENT, roads, AT).0, 1.0, "{why}");
    }
}

/// A host is one, however many relays it has, and the newest connection to it says how our line is now.
#[test]
fn the_newest_connection_speaks_for_its_host() {
    let mut line = Line::default();
    for (at, is_silent, weight) in [
        (0, false, 0.5),
        (1, true, 1.0),
        (1, false, 0.5),
        (3, true, 1.0),
        (2, false, 1.0),
        (4, false, 0.5),
    ] {
        line.was_asked(1, &[Road::V4], at, is_silent);
        assert_eq!(line.weight(2, &[Road::V4], 0).0, weight, "{at}");
    }
}

/// Our line is cut when four hosts were asked within 2 min and none answered, over IPv4 or IPv6; a relay of Tor says
/// nothing of it. The word is that of the newest silence, so the same silences give it once.
#[test]
fn a_line_is_cut_when_nobody_answers() {
    use Road::*;
    let mut line = Line::default();
    for (host, road, at, is_silent, cut) in [
        (1, V4, 0, false, None),
        (1, V4, MIN, true, None),
        (2, V4, MIN, true, None),
        (3, V6, MIN + 1, true, None),
        (4, Tor, MIN + 2, true, None),
        // one answered 2 min before the newest silence
        (4, V4, 2 * MIN, true, None),
        (4, V4, 2 * MIN + 1, true, Some(2 * MIN + 1)),
        (4, V6, 2 * MIN + 1, true, Some(2 * MIN + 1)),
        // and now it is back
        (2, V6, 2 * MIN + 2, false, None),
        (3, V4, 4 * MIN, true, None),
    ] {
        line.was_asked(host, &[road], at, is_silent);
        assert_eq!(line.is_cut(4), cut, "{host} {at}");
    }
}

/// How many silences a minute apart say "no answer": one is never enough, and with nobody else none are.
#[test]
fn fewer_others_need_more_silences() {
    for (weight, silences) in [
        (0.001, Some(2)),
        (1.0 / 100.0, Some(2)),
        (1.0 / 5.0, Some(3)),
        (1.0 / 2.0, Some(7)),
        (1.0, None),
    ] {
        let mut s = Standing::new(0).after(check(Answer::Online, true, 1.0, 0), every_ms(false, 1));
        let told = (1..=60).find(|n| {
            s = s.after(
                check(Answer::Silent, false, weight, n * MIN),
                every_ms(false, 1),
            );
            s.state == State::NoAnswer
        });
        assert_eq!(told, silences, "{weight}");
        assert!(told.is_none() || s.since_ms == MIN, "since the first");
    }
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

    /// Read back from all the checks: the last word is the last answer; a failure changes it only when it is not the first
    /// of its kind in a row, a minute after that first and with no gap in which nothing was known; the next look is a minute
    /// away at least, and what has answered is looked at once a day.
    #[test]
    fn the_state_is_what_the_checks_say(checks in answers()) {
        let (mut s, mut at, mut said) = (Standing::new(0), 0, None);
        // Of the run of failures: what they are and their times.
        let mut run: (Option<Answer>, Vec<i64>) = (None, Vec::new());
        for (answer, gap) in checks {
            at += gap;
            s = s.after(check(answer, speaks(answer), CLEAR, at), every_ms(false, 1));
            let failed = matches!(answer, Answer::Silent | Answer::Error);
            match answer {
                Answer::Later => {}
                Answer::Silent | Answer::Error => {
                    let last = run.1.last().copied();
                    let first = run.1.first().copied();
                    let forgets = last.zip(first).map(|(l, f)| l + (2 * (l - f).min(DAY)).max(2 * HOUR));
                    if run.0 != Some(answer) || forgets.is_some_and(|f| at >= f) {
                        run = (Some(answer), Vec::new());
                    }
                    run.1.push(at);
                }
                _ => { said = Some(answer.word()); run = (None, Vec::new()); }
            }
            let lasts = said.is_some() && run.1.first().is_some_and(|&first| at - first >= MIN);
            if failed && lasts {
                let want = if answer == Answer::Silent { State::NoAnswer } else { State::Error };
                prop_assert_eq!(s.state, want);
                prop_assert!(answer != Answer::Silent || s.since_ms <= run.1[0]);
            }
            prop_assert!(said.is_some() || s.state == State::NotChecked);
            if !failed && answer != Answer::Later {
                prop_assert_eq!(Some(s.state.word()), said);
                prop_assert!(s.failing.is_none());
            }
            prop_assert!(s.since_ms <= at && s.next_ms >= at + MIN);
            prop_assert!(said.is_none() || s.next_ms <= at + DAY);
            let holds = answer != Answer::Later && (!failed || lasts);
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
            "blocked: (<url>), ip=<address>; [<address>]:443 and <address>.",
        ),
        (
            "error: no relay at a.example/k7v2q9m4x1z8c3b6n0p5r2t7w9y3ad: see a.example/inbox",
            "error: no relay at <url> see a.example/inbox",
        ),
        (
            "blocked: token=4f1c8e0a4f1c8e0a4f1c8e0a4f1c8e0a is not known",
            "blocked: <key> is not known",
        ),
        (
            "no: x(1.2.3.4:443/24 node1.2.3.4 ::ffff:1.2.3.4, std::net 1.2.3 12:30",
            "no: x(<address>/24 node<address> <address>, std::net 1.2.3 12:30",
        ),
        ("restricted: members only", "restricted: members only"),
        ("", ""),
    ] {
        assert_eq!(said::clean(said), kept);
    }
    let long = "x ".repeat(1 << 19);
    assert_eq!(said::clean(&long).chars().count(), said::MOST);
}
