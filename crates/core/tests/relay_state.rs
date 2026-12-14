//! Property: the relay life cycle rule of docs/spec/census.md#life-cycle. The round outcomes of
//! docs/spec/census.md#health-evidence (answered, limited, failed, refused, unknown; collect rows judged by `at`; the
//! `live` and 503 rules), the round-driven rows of the transition table (`down-7d`, `refused-30d`), the run of
//! refusals and its words (docs/spec/census.md#refusals), and a `relay_state_log` row exactly when the state, the
//! health or the outcome changes. Source of truth: the rows and start values of those tables, transcribed here by
//! hand, one case each; for the proptest, the definition of a change in docs/spec/census.md#life-cycle ("Every
//! change is logged").

#![allow(clippy::unwrap_used)] // the helpers convert small round numbers

use bigbrotr_core::doc::{CheckStatus, Health, RelayState};
use bigbrotr_core::relay_state::{
    Attempt, Change, ChangeReason, CheckReason, Open, Outcome, Read, Relay, Slice, Words, Writer,
    judge, words,
};
use proptest::prelude::*;

const T0: i64 = 1_765_000_000_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;
/// The length of a round slice (start value).
const SLICE: i64 = 5 * MIN;

fn open(status: CheckStatus, reason: Option<CheckReason>) -> Open {
    Open {
        status,
        reason,
        http_status: None,
        retry_after: false,
        cf_mitigated: false,
        host_sockets: 0,
    }
}

fn read(status: CheckStatus, reason: Option<CheckReason>) -> Read {
    Read {
        status,
        reason,
        auth_challenge: false,
    }
}

/// A census `open` + `read` check whose `REQ` got `EOSE`.
fn answered(at_ms: i64) -> Attempt {
    Attempt {
        at_ms,
        writer: Writer::Census,
        open: open(CheckStatus::Ok, None),
        read: Some(read(CheckStatus::Ok, None)),
    }
}

/// A census check whose `open` timed out; `read` is skipped by the dependency.
fn failed(at_ms: i64) -> Attempt {
    Attempt {
        at_ms,
        writer: Writer::Census,
        open: open(CheckStatus::Fail, Some(CheckReason::Timeout)),
        read: Some(read(CheckStatus::Skip, Some(CheckReason::Dependency))),
    }
}

/// A census check whose upgrade got HTTP `status`.
fn http(
    at_ms: i64,
    status: u16,
    retry_after: bool,
    cf_mitigated: bool,
    host_sockets: u16,
) -> Attempt {
    Attempt {
        at_ms,
        writer: Writer::Census,
        open: Open {
            http_status: Some(status),
            retry_after,
            cf_mitigated,
            host_sockets,
            ..open(CheckStatus::Fail, Some(CheckReason::Http))
        },
        read: Some(read(CheckStatus::Skip, Some(CheckReason::Dependency))),
    }
}

fn refused(at_ms: i64) -> Attempt {
    http(at_ms, 429, false, false, 0)
}

fn collect(a: Attempt) -> Attempt {
    Attempt {
        writer: Writer::Collect,
        ..a
    }
}

fn round_of(from_ms: i64) -> u32 {
    u32::try_from((from_ms - T0).div_euclid(SLICE) + 1).unwrap()
}

/// A slice that starts at `from_ms` and holds `attempts`.
fn slice(from_ms: i64, attempts: Vec<Attempt>) -> Slice {
    Slice {
        round: round_of(from_ms),
        from_ms,
        to_ms: from_ms + SLICE,
        unknown: false,
        live: Vec::new(),
        attempts,
    }
}

/// One slice with one attempt that starts the slice.
fn step(relay: &Relay, a: Attempt) -> (Relay, Vec<Change>) {
    judge(relay, &slice(a.at_ms, vec![a]))
}

/// Folds the attempts one slice each; the relay after them and every change.
fn steps(relay: &Relay, attempts: &[Attempt]) -> (Relay, Vec<Change>) {
    let mut r = relay.clone();
    let mut all = Vec::new();
    for a in attempts {
        let (next, changes) = step(&r, *a);
        r = next;
        all.extend(changes);
    }
    (r, all)
}

fn change(
    at_ms: i64,
    from_state: RelayState,
    to_state: RelayState,
    health: Health,
    outcome: Outcome,
    reason: ChangeReason,
) -> Change {
    Change {
        at_ms,
        round: round_of(at_ms),
        from_state,
        to_state,
        health,
        outcome,
        reason,
    }
}

/// A round change that keeps the state `active`.
fn active(at_ms: i64, health: Health, outcome: Outcome) -> Change {
    change(
        at_ms,
        RelayState::Active,
        RelayState::Active,
        health,
        outcome,
        ChangeReason::Round,
    )
}

/// Validated at T0, `up` from an answered round at T0 + 1 h.
fn up() -> Relay {
    let (r, _) = step(&Relay::validated(T0), answered(T0 + HOUR));
    assert_eq!(r.health, Health::Up);
    r
}

#[test]
fn transition_table() {
    let t = T0 + DAY;

    // active · unknown → active · up: 1 answered round.
    let (r, c) = step(&Relay::validated(T0), answered(t));
    assert_eq!(c, [active(t, Health::Up, Outcome::Answered)]);
    assert_eq!(r.last_answered_ms, Some(t));

    // active · unknown → active · flaky: 1 failed round.
    let (_, c) = step(&Relay::validated(T0), failed(t));
    assert_eq!(c, [active(t, Health::Flaky, Outcome::Failed)]);

    // active · up → active · flaky: 1 failed round.
    let (flaky, c) = step(&up(), failed(t));
    assert_eq!(c, [active(t, Health::Flaky, Outcome::Failed)]);

    // active · flaky → active · up: 1 answered round.
    let (_, c) = step(&flaky, answered(t + HOUR));
    assert_eq!(c, [active(t + HOUR, Health::Up, Outcome::Answered)]);

    // active · flaky → active · down: 3 failed rounds in a row, the one that made it flaky included. The second
    // changes neither health nor outcome, so it writes no row.
    let (_, c) = step(&flaky, failed(t + HOUR));
    assert!(c.is_empty());
    let (down, c) = steps(&flaky, &[failed(t + HOUR), failed(t + 2 * HOUR)]);
    assert_eq!(c, [active(t + 2 * HOUR, Health::Down, Outcome::Failed)]);
    let (_, c) = steps(
        &Relay::validated(T0),
        &[failed(t), failed(t + HOUR), failed(t + 2 * HOUR)],
    );
    assert_eq!(
        c,
        [
            active(t, Health::Flaky, Outcome::Failed),
            active(t + 2 * HOUR, Health::Down, Outcome::Failed)
        ]
    );

    // An unknown connection in a slice not stored `unknown` (a SOCKS5 proxy that failed) neither counts nor ends
    // the run: fail, fail, unknown, fail is 3 failed rounds in a row.
    let monitor = |at| Attempt {
        open: open(CheckStatus::Unknown, Some(CheckReason::Monitor)),
        ..failed(at)
    };
    let (r, c) = steps(
        &Relay::validated(T0),
        &[
            failed(t),
            failed(t + HOUR),
            monitor(t + 2 * HOUR),
            failed(t + 3 * HOUR),
        ],
    );
    assert_eq!((r.health, r.failed_rounds), (Health::Down, 3));
    assert_eq!(
        c,
        [
            active(t, Health::Flaky, Outcome::Failed),
            active(t + 2 * HOUR, Health::Flaky, Outcome::Unknown),
            active(t + 3 * HOUR, Health::Down, Outcome::Failed)
        ]
    );

    // active · down → active · up: 1 answered round.
    let (_, c) = step(&down, answered(t + 3 * HOUR));
    assert_eq!(c, [active(t + 3 * HOUR, Health::Up, Outcome::Answered)]);
    // Only an answered round ends down: a failed round after an unknown one (which ends the run) keeps it.
    let unknown = Slice {
        unknown: true,
        ..slice(t + 3 * HOUR, vec![failed(t + 3 * HOUR)])
    };
    let (r, _) = judge(&down, &unknown);
    let (r, _) = step(&r, failed(t + 4 * HOUR));
    assert_eq!((r.health, r.failed_rounds), (Health::Down, 1));

    // active · down → dormant: down, and the last answered round (T0 + 1 h) 7 days old or more; reason down-7d.
    let last = T0 + HOUR;
    let (r, c) = step(&down, failed(last + 7 * DAY - 1));
    assert_eq!((r.state, c.len()), (RelayState::Active, 0));
    let (dormant, c) = step(&down, failed(last + 7 * DAY));
    assert_eq!(
        c,
        [change(
            last + 7 * DAY,
            RelayState::Active,
            RelayState::Dormant,
            Health::Unknown,
            Outcome::Failed,
            ChangeReason::Down7d
        )]
    );
    assert_eq!(dormant.reason, "down-7d");
    // With no answered round, the validation counts.
    let fails = [
        failed(T0 + 6 * DAY),
        failed(T0 + 6 * DAY + HOUR),
        failed(T0 + 6 * DAY + 2 * HOUR),
    ];
    let (r, _) = steps(&Relay::validated(T0), &fails);
    assert_eq!((r.state, r.health), (RelayState::Active, Health::Down));
    let (r, _) = step(&r, failed(T0 + 7 * DAY));
    assert_eq!(
        (r.state, r.reason.as_str()),
        (RelayState::Dormant, "down-7d")
    );

    // active (any health) → dormant: every round refused for 30 days; reason refused-30d.
    let (r, _) = step(&flaky, refused(t));
    let (r, c) = step(&r, refused(t + 30 * DAY - 1));
    assert_eq!(
        (r.state, r.health, c.len()),
        (RelayState::Active, Health::Flaky, 0)
    );
    let (r, c) = step(&r, refused(t + 30 * DAY));
    assert_eq!(
        c,
        [change(
            t + 30 * DAY,
            RelayState::Active,
            RelayState::Dormant,
            Health::Unknown,
            Outcome::Refused,
            ChangeReason::Refused30d
        )]
    );
    assert_eq!(r.reason, "refused-30d");

    // dormant → active · up: 1 answered round.
    let at = last + 8 * DAY;
    let (r, c) = step(&dormant, answered(at));
    assert_eq!(
        c,
        [change(
            at,
            RelayState::Dormant,
            RelayState::Active,
            Health::Up,
            Outcome::Answered,
            ChangeReason::Round
        )]
    );
    assert_eq!(r.reason, "round");
    // A row never validated must pass validation instead: it stays dormant, and only the outcome is logged.
    let never = Relay {
        state: RelayState::Dormant,
        reason: "relay-unblock".to_owned(),
        last_answered_ms: None,
        ..Relay::validated(T0)
    };
    let (r, c) = step(&never, answered(at));
    assert_eq!(
        c,
        [change(
            at,
            RelayState::Dormant,
            RelayState::Dormant,
            Health::Unknown,
            Outcome::Answered,
            ChangeReason::Round
        )]
    );
    assert_eq!((r.state, r.last_answered_ms), (RelayState::Dormant, None));

    // dormant → dormant: the daily re-check fails, refuses or is unknown.
    for a in [
        failed(at),
        refused(at),
        Attempt {
            open: open(CheckStatus::Unknown, Some(CheckReason::Monitor)),
            ..failed(at)
        },
    ] {
        let (r, _) = step(&dormant, a);
        assert_eq!(
            (r.state, r.health),
            (RelayState::Dormant, Health::Unknown),
            "{a:?}"
        );
    }
    // A dormant relay that refuses for 30 days keeps its reason: refused-30d is a rule of `active` relays.
    let (r, _) = steps(&dormant, &[refused(at), refused(at + 30 * DAY)]);
    assert_eq!(
        (r.state, r.reason.as_str()),
        (RelayState::Dormant, "down-7d")
    );

    // active → no change: a refused, limited or unknown round keeps the health.
    let u = up();
    let (_, c) = step(&u, refused(t));
    assert_eq!(c, [active(t, Health::Up, Outcome::Refused)]);
    let mut limited = slice(t, vec![failed(t)]);
    limited.live = vec![(t - MIN, t + MIN)];
    let (_, c) = judge(&u, &limited);
    assert_eq!(c, [active(t, Health::Up, Outcome::Limited)]);
    let unknown = Slice {
        unknown: true,
        ..slice(t, vec![failed(t)])
    };
    let (_, c) = judge(&u, &unknown);
    assert_eq!(c, [active(t, Health::Up, Outcome::Unknown)]);
    // Neither makes a flaky relay down.
    let (r, _) = steps(
        &flaky,
        &[
            refused(t + HOUR),
            refused(t + 2 * HOUR),
            refused(t + 3 * HOUR),
        ],
    );
    assert_eq!(r.health, Health::Flaky);

    // An `AUTH` challenge, or a `CLOSED` with a prefix other than `rate-limited:`, answers the `REQ`; a `read`
    // timeout or a protocol break is a failed round.
    let challenged = Read {
        auth_challenge: true,
        ..read(CheckStatus::Fail, Some(CheckReason::Timeout))
    };
    for (r, outcome) in [
        (challenged, Outcome::Answered),
        (
            read(CheckStatus::Fail, Some(CheckReason::AuthRequired)),
            Outcome::Answered,
        ),
        (
            read(CheckStatus::Fail, Some(CheckReason::Error)),
            Outcome::Answered,
        ),
        (
            read(CheckStatus::Fail, Some(CheckReason::Timeout)),
            Outcome::Failed,
        ),
        (
            read(CheckStatus::Fail, Some(CheckReason::Protocol)),
            Outcome::Failed,
        ),
    ] {
        let (_, c) = step(
            &Relay::validated(T0),
            Attempt {
                read: Some(r),
                ..answered(t)
            },
        );
        assert_eq!(c.first().map(|c| c.outcome), Some(outcome), "{r:?}");
    }

    // An alias or blocked relay is never judged.
    for state in [RelayState::Alias, RelayState::Blocked] {
        let r = Relay {
            state,
            ..Relay::validated(T0)
        };
        assert_eq!(step(&r, answered(t)), (r.clone(), Vec::new()));
    }
}

#[test]
fn limited_rules() {
    let t = T0 + DAY;
    let u = up();
    let live = |mut s: Slice| {
        s.live = vec![(s.from_ms - 2 * MIN, s.from_ms + MIN)];
        s
    };

    // A failed and a refused attempt with an overlapping `live` row are limited: health stays up.
    for a in [
        failed(t),
        refused(t),
        collect(failed(t)),
        collect(refused(t)),
    ] {
        let (r, c) = judge(&u, &live(slice(t, vec![a])));
        assert_eq!(c, [active(t, Health::Up, Outcome::Limited)], "{a:?}");
        assert_eq!(
            r.collect_failed_run, 0,
            "a limited collect connection does not count toward three"
        );
    }

    // A `live` row that ends before the slice, or starts at its end, does not overlap it.
    for (at, last_at) in [(t - 2 * MIN, t - 1), (t + SLICE, t + SLICE + MIN)] {
        let mut s = slice(t, vec![failed(t)]);
        s.live = vec![(at, last_at)];
        let (_, c) = judge(&u, &s);
        assert_eq!(
            c,
            [active(t, Health::Flaky, Outcome::Failed)],
            "live {at} {last_at}"
        );
    }

    // A `live` row and no fresh connection with an outcome: an answered round at the slice start.
    let flaky = step(&u, failed(t)).0;
    let history = collect(Attempt {
        read: None,
        ..answered(t + HOUR + MIN)
    });
    let (_, c) = judge(&flaky, &live(slice(t + HOUR, vec![history])));
    assert_eq!(c, [active(t + HOUR, Health::Up, Outcome::Answered)]);

    // HTTP 503 without Retry-After, a socket to the host open: limited up to 7 days after the last answered round
    // (T0 + 1 h), failed 1 ms later; failed with no socket open; refused with Retry-After.
    let last = T0 + HOUR;
    let (_, c) = step(&u, http(last + 7 * DAY, 503, false, false, 1));
    assert_eq!(c, [active(last + 7 * DAY, Health::Up, Outcome::Limited)]);
    let (_, c) = step(&u, http(last + 7 * DAY + 1, 503, false, false, 1));
    assert_eq!(
        c,
        [active(last + 7 * DAY + 1, Health::Flaky, Outcome::Failed)]
    );
    let (_, c) = step(&u, http(t, 503, false, false, 0));
    assert_eq!(c, [active(t, Health::Flaky, Outcome::Failed)]);
    let (_, c) = step(&u, http(t, 503, true, false, 1));
    assert_eq!(c, [active(t, Health::Up, Outcome::Refused)]);

    // `blocked-address` with a `live` row is failed: the dial guard wins.
    let guard = Attempt {
        open: open(CheckStatus::Fail, Some(CheckReason::BlockedAddress)),
        ..failed(t)
    };
    let (_, c) = judge(&u, &live(slice(t, vec![guard])));
    assert_eq!(c, [active(t, Health::Flaky, Outcome::Failed)]);

    // A limited round ends the run of failed rounds: 2 failed, 1 limited, 2 failed is never down.
    let s = |at| live(slice(at, vec![failed(at)]));
    let (r, _) = steps(&u, &[failed(t), failed(t + HOUR)]);
    let (r, _) = judge(&r, &s(t + 2 * HOUR));
    let (r, _) = steps(&r, &[failed(t + 3 * HOUR), failed(t + 4 * HOUR)]);
    assert_eq!((r.health, r.failed_rounds), (Health::Flaky, 2));
}

#[test]
fn collect_rows_by_time() {
    let u = up();
    let t = T0 + DAY;
    let fail = |at| collect(failed(at));
    // 9 failed collect connections over 3 slices, split 4, 2, 3: one failed round at each third.
    let at = |i: i64| t + i * MIN;
    let slices = [
        slice(t, vec![fail(at(0)), fail(at(1)), fail(at(2)), fail(at(3))]),
        slice(t + SLICE, vec![fail(at(6)), fail(at(7))]),
        slice(
            t + 2 * SLICE,
            vec![fail(at(11)), fail(at(12)), fail(at(13))],
        ),
    ];
    let mut r = u.clone();
    let mut all = Vec::new();
    for s in &slices {
        let (next, c) = judge(&r, s);
        r = next;
        all.extend(c);
    }
    assert_eq!(
        (r.failed_rounds, r.collect_failed_run, r.health),
        (3, 0, Health::Down)
    );
    let mut flaky = active(at(2), Health::Flaky, Outcome::Failed);
    flaky.round = round_of(t);
    let mut down = active(at(13), Health::Down, Outcome::Failed);
    down.round = round_of(t + 2 * SLICE);
    assert_eq!(all, [flaky, down]);

    // The same 9 in unknown slices give 0 and end the run that came before them.
    let mut r = Relay {
        collect_failed_run: 2,
        ..u.clone()
    };
    let mut all = Vec::new();
    for s in &slices {
        let (next, c) = judge(
            &r,
            &Slice {
                unknown: true,
                ..s.clone()
            },
        );
        r = next;
        all.extend(c);
    }
    assert_eq!(
        (r.failed_rounds, r.collect_failed_run, r.health),
        (0, 0, Health::Up)
    );
    assert_eq!(all, [active(t, Health::Up, Outcome::Unknown)]);

    // An unknown slice with no row of the relay ends both runs too, and logs nothing.
    let runs = Relay {
        failed_rounds: 2,
        collect_failed_run: 2,
        ..u.clone()
    };
    let empty = Slice {
        unknown: true,
        ..slice(t, Vec::new())
    };
    let (r, c) = judge(&runs, &empty);
    assert_eq!((r.failed_rounds, r.collect_failed_run, c.len()), (0, 0, 0));

    // A run of 2 carries into the next slice.
    let (r, c) = judge(&u, &slice(t, vec![fail(at(0)), fail(at(1))]));
    assert_eq!((r.collect_failed_run, c.len()), (2, 0));
    let (r, c) = judge(&r, &slice(t + SLICE, vec![fail(at(6))]));
    let mut flaky = active(at(6), Health::Flaky, Outcome::Failed);
    flaky.round = round_of(t + SLICE);
    assert_eq!((r.collect_failed_run, c), (0, vec![flaky]));

    // An answered collect connection between them ends the run; the rows are judged in the order of `at`, not of
    // the list.
    let ok = collect(answered(at(2)));
    let (r, c) = judge(
        &u,
        &slice(
            t,
            vec![ok, fail(at(4)), fail(at(3)), fail(at(1)), fail(at(0))],
        ),
    );
    assert_eq!(
        (r.collect_failed_run, r.health, c.len()),
        (2, Health::Up, 0)
    );

    // An `open` with no `read` row (history, audit, body fetch) is no round.
    let history = collect(Attempt {
        read: None,
        ..answered(at(0))
    });
    assert_eq!(judge(&u, &slice(t, vec![history])), (u.clone(), Vec::new()));

    // A refused collect connection is a refused round, and neither counts nor ends the run.
    let (r, c) = judge(
        &u,
        &slice(
            t,
            vec![
                fail(at(0)),
                fail(at(1)),
                collect(refused(at(2))),
                fail(at(3)),
            ],
        ),
    );
    let mut refused_round = active(at(2), Health::Up, Outcome::Refused);
    refused_round.round = round_of(t);
    let mut flaky = active(at(3), Health::Flaky, Outcome::Failed);
    flaky.round = round_of(t);
    assert_eq!((r.collect_failed_run, c), (0, vec![refused_round, flaky]));

    // An unknown collect connection in a slice not stored `unknown` neither counts nor ends the run either.
    let monitor = collect(Attempt {
        open: open(CheckStatus::Unknown, Some(CheckReason::Monitor)),
        ..failed(at(2))
    });
    let (r, c) = judge(
        &u,
        &slice(t, vec![fail(at(0)), fail(at(1)), monitor, fail(at(3))]),
    );
    let mut unknown_round = active(at(2), Health::Up, Outcome::Unknown);
    unknown_round.round = round_of(t);
    let mut flaky = active(at(3), Health::Flaky, Outcome::Failed);
    flaky.round = round_of(t);
    assert_eq!(
        (r.failed_rounds, r.collect_failed_run, c),
        (1, 0, vec![unknown_round, flaky])
    );
}

#[test]
fn refusal_run() {
    let u = up();
    let t = T0 + DAY;

    // paused before 7 days, refuses from 7 days; the health stays up.
    let (r, _) = steps(&u, &[refused(t), refused(t + DAY)]);
    assert_eq!((r.refused_since_ms, r.health), (Some(t), Health::Up));
    assert_eq!(words(&r, t + 7 * DAY - 1), Some(Words::Paused));
    assert_eq!(words(&r, t + 7 * DAY), Some(Words::Refuses));
    assert_eq!(words(&u, t), None);

    // bot_protection only when every refused round is HTTP 403 with cf-mitigated; `refused_403_only` keeps whether
    // every one was HTTP 403, for the census's "(HTTP 403)" line.
    let cases = [
        (
            vec![
                http(t, 403, false, true, 0),
                http(t + DAY, 403, false, true, 0),
            ],
            Words::BotProtection,
            true,
        ),
        (
            vec![
                http(t, 403, false, false, 0),
                http(t + DAY, 403, false, false, 0),
            ],
            Words::Refuses,
            true,
        ),
        (
            vec![
                http(t, 403, false, true, 0),
                http(t + DAY, 403, false, false, 0),
            ],
            Words::Refuses,
            true,
        ),
        (
            vec![http(t, 403, false, true, 0), refused(t + DAY)],
            Words::Refuses,
            false,
        ),
        (
            vec![
                http(t, 429, false, true, 0),
                http(t + DAY, 403, false, true, 0),
            ],
            Words::Refuses,
            false,
        ),
        (vec![http(t, 503, true, true, 0)], Words::Refuses, false),
    ];
    for (attempts, expected, only_403) in cases {
        let (r, _) = steps(&u, &attempts);
        assert_eq!(words(&r, t + 7 * DAY), Some(expected), "{attempts:?}");
        assert_eq!(r.refused_403_only, only_403, "{attempts:?}");
    }
    // `CLOSED rate-limited:` or a rate `NOTICE` on the read is refused too.
    let rate = Attempt {
        read: Some(read(CheckStatus::Fail, Some(CheckReason::RateLimited))),
        ..answered(t)
    };
    let (r, c) = step(&u, rate);
    assert_eq!(
        (r.refused_since_ms, c),
        (Some(t), vec![active(t, Health::Up, Outcome::Refused)])
    );

    // dormant with refused-30d at 30 days.
    let (r, _) = steps(&u, &[refused(t), refused(t + 30 * DAY - 1)]);
    assert_eq!(r.state, RelayState::Active);
    let (r, _) = step(&r, refused(t + 30 * DAY));
    assert_eq!(
        (r.state, r.reason.as_str()),
        (RelayState::Dormant, "refused-30d")
    );

    // An unknown round keeps `refused_since`; an answered, limited or failed one clears it.
    let (run, _) = step(&u, refused(t));
    let unknown = Slice {
        unknown: true,
        ..slice(t + DAY, vec![failed(t + DAY)])
    };
    let (r, _) = judge(&run, &unknown);
    assert_eq!(r.refused_since_ms, Some(t));
    let monitor = Attempt {
        open: open(CheckStatus::Unknown, Some(CheckReason::Monitor)),
        ..failed(t + DAY)
    };
    let (r, c) = step(&run, monitor);
    assert_eq!(
        (r.refused_since_ms, c),
        (Some(t), vec![active(t + DAY, Health::Up, Outcome::Unknown)])
    );
    // The run goes on across the unknown round: 30 days from its first refused round.
    let (r, _) = step(&r, refused(t + 30 * DAY));
    assert_eq!(r.state, RelayState::Dormant);

    let mut limited = slice(t + DAY, vec![refused(t + DAY)]);
    limited.live = vec![(t + DAY, t + DAY + MIN)];
    for (name, (r, _)) in [
        ("failed", step(&run, failed(t + DAY))),
        ("answered", step(&run, answered(t + DAY))),
        ("limited", judge(&run, &limited)),
    ] {
        assert_eq!(
            (r.refused_since_ms, words(&r, t + 8 * DAY)),
            (None, None),
            "{name}"
        );
    }
}

/// The serde names of the check reasons are the reason list of docs/spec/census.md#check-result, transcribed here.
#[test]
fn check_reason_names() {
    use CheckReason::*;
    let names = [
        (Timeout, "timeout"),
        (Dns, "dns"),
        (PortClosed, "port-closed"),
        (Unreachable, "unreachable"),
        (Tls, "tls"),
        (Http, "http"),
        (Protocol, "protocol"),
        (AuthRequired, "auth-required"),
        (PaymentRequired, "payment-required"),
        (Pow, "pow"),
        (Restricted, "restricted"),
        (Blocked, "blocked"),
        (RateLimited, "rate-limited"),
        (Invalid, "invalid"),
        (Unsupported, "unsupported"),
        (Duplicate, "duplicate"),
        (Mute, "mute"),
        (Error, "error"),
        (Missing, "missing"),
        (Replaced, "replaced"),
        (AfterAuth, "after-auth"),
        (Disabled, "disabled"),
        (NotApplicable, "not-applicable"),
        (NoDatabase, "no-database"),
        (Dependency, "dependency"),
        (Monitor, "monitor"),
        (BlockedAddress, "blocked-address"),
    ];
    for (reason, name) in names {
        let json = format!("\"{name}\"");
        assert_eq!(serde_json::to_string(&reason).unwrap(), json);
        assert_eq!(serde_json::from_str::<CheckReason>(&json).unwrap(), reason);
    }
}

/// One generated connection: its offset in the slice and its rows.
fn attempt() -> impl Strategy<Value = (i64, Attempt)> {
    let writer = prop_oneof![Just(Writer::Census), Just(Writer::Collect)];
    let status = prop_oneof![
        3 => Just(CheckStatus::Ok),
        3 => Just(CheckStatus::Fail),
        1 => Just(CheckStatus::Unknown),
        1 => Just(CheckStatus::Skip),
    ];
    let open_reason = prop::sample::select(vec![
        CheckReason::Timeout,
        CheckReason::Dns,
        CheckReason::PortClosed,
        CheckReason::Http,
        CheckReason::Http,
        CheckReason::BlockedAddress,
        CheckReason::Monitor,
    ]);
    let read_reason = prop::option::of(prop::sample::select(vec![
        CheckReason::RateLimited,
        CheckReason::Timeout,
        CheckReason::AuthRequired,
        CheckReason::Protocol,
        CheckReason::Error,
    ]));
    let read_row = prop::option::of((status.clone(), read_reason, any::<bool>()).prop_map(
        |(status, reason, auth_challenge)| Read {
            status,
            reason,
            auth_challenge,
        },
    ));
    (
        0..SLICE,
        writer,
        status,
        open_reason,
        prop::sample::select(vec![403u16, 429, 503, 502, 301]),
        any::<bool>(),
        any::<bool>(),
        0u16..2,
        read_row,
    )
        .prop_map(
            |(
                offset,
                writer,
                status,
                reason,
                http_status,
                retry_after,
                cf_mitigated,
                host_sockets,
                read,
            )| {
                let open = Open {
                    status,
                    reason: (status != CheckStatus::Ok).then_some(reason),
                    http_status: (reason == CheckReason::Http).then_some(http_status),
                    retry_after,
                    cf_mitigated,
                    host_sockets,
                };
                (
                    offset,
                    Attempt {
                        at_ms: 0,
                        writer,
                        open,
                        read,
                    },
                )
            },
        )
}

/// One generated slice: the gap before it, `unknown`, the `live` rows as offsets and lengths, the connections.
type SliceSpec = (i64, bool, Vec<(i64, i64)>, Vec<(i64, Attempt)>);

fn slice_spec() -> impl Strategy<Value = SliceSpec> {
    (
        prop::sample::select(vec![0, SLICE, HOUR, 3 * DAY]),
        prop::bool::weighted(0.125),
        prop::collection::vec((-SLICE..SLICE, 0..=SLICE), 0..=2),
        prop::collection::vec(attempt(), 0..=4),
    )
}

/// The slices of the specs, one after the other from T0 + 1 day.
fn slices(specs: &[SliceSpec]) -> Vec<Slice> {
    let mut from_ms = T0 + DAY;
    let mut out = Vec::new();
    for (round, (gap, unknown, live, attempts)) in specs.iter().enumerate() {
        from_ms += gap;
        out.push(Slice {
            round: u32::try_from(round + 1).unwrap(),
            from_ms,
            to_ms: from_ms + SLICE,
            unknown: *unknown,
            live: live
                .iter()
                .map(|&(at, len)| (from_ms + at, from_ms + at + len))
                .collect(),
            attempts: attempts
                .iter()
                .map(|&(offset, a)| Attempt {
                    at_ms: from_ms + offset,
                    ..a
                })
                .collect(),
        });
        from_ms += SLICE;
    }
    out
}

fn start() -> impl Strategy<Value = Relay> {
    prop_oneof![
        4 => Just(Relay::validated(T0)),
        1 => Just(Relay { state: RelayState::Dormant, reason: "down-7d".to_owned(), ..Relay::validated(T0) }),
        1 => Just(Relay {
            state: RelayState::Dormant,
            reason: "relay-unblock".to_owned(),
            last_answered_ms: None,
            ..Relay::validated(T0)
        }),
        1 => Just(Relay { state: RelayState::Alias, reason: "alias-test".to_owned(), ..Relay::validated(T0) }),
    ]
}

fn fold(relay: &Relay, slices: &[Slice]) -> (Relay, Vec<Change>) {
    let mut r = relay.clone();
    let mut all = Vec::new();
    for s in slices {
        let (next, changes) = judge(&r, s);
        r = next;
        all.extend(changes);
    }
    (r, all)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn recompute_is_stable(
        relay in start(),
        specs in prop::collection::vec(slice_spec(), 0..40),
        split in any::<prop::sample::Index>(),
    ) {
        let slices = slices(&specs);
        let (whole, changes) = fold(&relay, &slices);

        // At once, or in two parts from the saved relay: the same relay and the same changes.
        let k = split.index(slices.len() + 1);
        let (saved, mut first) = fold(&relay, &slices[..k]);
        let (rest, second) = fold(&saved, &slices[k..]);
        first.extend(second);
        prop_assert_eq!(&rest, &whole);
        prop_assert_eq!(&first, &changes);

        // A change is emitted exactly when state, health or outcome differs: each change differs from the one
        // before, starts from its state, and after each slice the relay is where the last change left it.
        let mut r = relay.clone();
        let mut seen = (relay.state, relay.health, relay.outcome);
        for s in &slices {
            let (next, slice_changes) = judge(&r, s);
            for c in &slice_changes {
                let to = (c.to_state, c.health, Some(c.outcome));
                prop_assert_eq!(c.from_state, seen.0);
                prop_assert_ne!(to, seen);
                prop_assert_eq!(c.round, s.round);
                prop_assert!(s.from_ms <= c.at_ms && c.at_ms < s.to_ms);
                seen = to;
            }
            prop_assert_eq!((next.state, next.health, next.outcome), seen);
            // Health is `unknown` outside `active`, and the words follow the run of refusals.
            prop_assert!(next.state == RelayState::Active || next.health == Health::Unknown);
            prop_assert_eq!(words(&next, s.to_ms).is_some(), next.refused_since_ms.is_some());
            r = next;
        }
    }
}
