//! Property: the relay life cycle rule of docs/spec/census.md#life-cycle. The round outcomes of
//! docs/spec/census.md#health-evidence (answered, limited, failed, refused, unknown; collect rows judged by `at`; the
//! `live` and 503 rules), the round-driven rows of the transition table (`down-7d`, `refused-30d`), the run of
//! refusals and its words (docs/spec/census.md#refusals), and a `relay_state_log` row exactly when the state, the
//! health or the outcome changes. Source of truth: the rows and start values of those tables, transcribed here by
//! hand, one case each; for the proptests, the definition of a change in docs/spec/census.md#life-cycle ("Every
//! change is logged") and of a round in docs/spec/census.md#health-evidence.

#![allow(clippy::unwrap_used)] // the helpers convert small round numbers

use bigbrotr_core::doc::{CheckStatus, Health, Network, RelayState};
use bigbrotr_core::relay_state::{
    Attempt, Change, ChangeReason, CheckReason, Failing, NotAsked, Open, Outcome, Read, Relay,
    Round, Slice, Standing, Words, Writer, evidence_ms, is_imported, judge, sentence, skipped_ms,
    words,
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

/// One slice with one attempt that starts the slice: the relay after it and its changes.
fn step(relay: &Relay, a: Attempt) -> (Relay, Vec<Change>) {
    let (r, _, c) = judge(relay, &slice(a.at_ms, vec![a]));
    (r, c)
}

fn round(at_ms: i64, outcome: Outcome) -> Round {
    Round {
        at_ms,
        outcome,
        evidence_ms: at_ms,
    }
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

    // A failed round keeps the health and is logged: `unknown` stays `unknown`, `up` stays `up`.
    let (_, c) = step(&Relay::validated(T0), failed(t));
    assert_eq!(c, [active(t, Health::Unknown, Outcome::Failed)]);
    let (failing, c) = step(&up(), failed(t));
    assert_eq!(c, [active(t, Health::Up, Outcome::Failed)]);
    let (_, c) = step(&failing, answered(t + HOUR));
    assert_eq!(c, [active(t + HOUR, Health::Up, Outcome::Answered)]);

    // active · up or unknown → active · down: 3 failed rounds in a row. The second changes neither health nor outcome,
    // so it writes no row; it is still a failed round.
    let (_, rounds, c) = judge(&failing, &slice(t + HOUR, vec![failed(t + HOUR)]));
    assert!(c.is_empty());
    assert_eq!(rounds, [round(t + HOUR, Outcome::Failed)]);
    let (down, c) = steps(&failing, &[failed(t + HOUR), failed(t + 2 * HOUR)]);
    assert_eq!(c, [active(t + 2 * HOUR, Health::Down, Outcome::Failed)]);
    let (_, c) = steps(
        &Relay::validated(T0),
        &[failed(t), failed(t + HOUR), failed(t + 2 * HOUR)],
    );
    assert_eq!(
        c,
        [
            active(t, Health::Unknown, Outcome::Failed),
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
            active(t, Health::Unknown, Outcome::Failed),
            active(t + 2 * HOUR, Health::Unknown, Outcome::Unknown),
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
    let (r, _, _) = judge(&down, &unknown);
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
    let (r, _) = step(&failing, refused(t));
    let (r, c) = step(&r, refused(t + 30 * DAY - 1));
    assert_eq!(
        (r.state, r.health, c.len()),
        (RelayState::Active, Health::Up, 0)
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
    let (_, _, c) = judge(&u, &limited);
    assert_eq!(c, [active(t, Health::Up, Outcome::Limited)]);
    let unknown = Slice {
        unknown: true,
        ..slice(t, vec![failed(t)])
    };
    let (_, _, c) = judge(&u, &unknown);
    assert_eq!(c, [active(t, Health::Up, Outcome::Unknown)]);
    // Neither makes a relay whose last round failed down.
    let (r, _) = steps(
        &failing,
        &[
            refused(t + HOUR),
            refused(t + 2 * HOUR),
            refused(t + 3 * HOUR),
        ],
    );
    assert_eq!(r.health, Health::Up);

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
        assert_eq!(
            judge(&r, &slice(t, vec![answered(t)])),
            (r.clone(), Vec::new(), Vec::new())
        );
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
        let (r, _, c) = judge(&u, &live(slice(t, vec![a])));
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
        let (_, _, c) = judge(&u, &s);
        assert_eq!(
            c,
            [active(t, Health::Up, Outcome::Failed)],
            "live {at} {last_at}"
        );
    }

    // A `live` row and no fresh connection with an outcome: an answered round at the slice start, whose evidence is the
    // `last_at` of the row (docs/spec/nip66.md#rules, G1).
    let failing = step(&u, failed(t)).0;
    let history = collect(Attempt {
        read: None,
        ..answered(t + HOUR + MIN)
    });
    let (_, rounds, c) = judge(&failing, &live(slice(t + HOUR, vec![history])));
    assert_eq!(c, [active(t + HOUR, Health::Up, Outcome::Answered)]);
    let by_live = Round {
        evidence_ms: t + HOUR + MIN,
        ..round(t + HOUR, Outcome::Answered)
    };
    assert_eq!(rounds, [by_live]);

    // HTTP 503 without Retry-After, a socket to the host open: limited up to 7 days after the last answered round
    // (T0 + 1 h), failed 1 ms later; failed with no socket open; refused with Retry-After.
    let last = T0 + HOUR;
    let (_, c) = step(&u, http(last + 7 * DAY, 503, false, false, 1));
    assert_eq!(c, [active(last + 7 * DAY, Health::Up, Outcome::Limited)]);
    let (_, c) = step(&u, http(last + 7 * DAY + 1, 503, false, false, 1));
    assert_eq!(c, [active(last + 7 * DAY + 1, Health::Up, Outcome::Failed)]);
    let (_, c) = step(&u, http(t, 503, false, false, 0));
    assert_eq!(c, [active(t, Health::Up, Outcome::Failed)]);
    let (_, c) = step(&u, http(t, 503, true, false, 1));
    assert_eq!(c, [active(t, Health::Up, Outcome::Refused)]);

    // `blocked-address` with a `live` row is failed: the dial guard wins.
    let guard = Attempt {
        open: open(CheckStatus::Fail, Some(CheckReason::BlockedAddress)),
        ..failed(t)
    };
    let (_, _, c) = judge(&u, &live(slice(t, vec![guard])));
    assert_eq!(c, [active(t, Health::Up, Outcome::Failed)]);

    // A limited round ends the run of failed rounds: 2 failed, 1 limited, 2 failed is never down.
    let s = |at| live(slice(at, vec![failed(at)]));
    let (r, _) = steps(&u, &[failed(t), failed(t + HOUR)]);
    let (r, _, _) = judge(&r, &s(t + 2 * HOUR));
    let (r, _) = steps(&r, &[failed(t + 3 * HOUR), failed(t + 4 * HOUR)]);
    assert_eq!((r.health, r.failed_rounds), (Health::Up, 2));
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
    let mut rounds = Vec::new();
    for s in &slices {
        let (next, slice_rounds, c) = judge(&r, s);
        r = next;
        rounds.extend(slice_rounds);
        all.extend(c);
    }
    assert_eq!(
        (r.failed_rounds, r.collect_failed_run, r.health),
        (3, 0, Health::Down)
    );
    // Three failed rounds; the second changes nothing, so it writes no change.
    assert_eq!(
        rounds,
        [
            round(at(2), Outcome::Failed),
            round(at(7), Outcome::Failed),
            round(at(13), Outcome::Failed)
        ]
    );
    let mut failing = active(at(2), Health::Up, Outcome::Failed);
    failing.round = round_of(t);
    let mut down = active(at(13), Health::Down, Outcome::Failed);
    down.round = round_of(t + 2 * SLICE);
    assert_eq!(all, [failing, down]);

    // The same 9 in unknown slices give 0 and end the run that came before them.
    let mut r = Relay {
        collect_failed_run: 2,
        ..u.clone()
    };
    let mut all = Vec::new();
    let mut rounds = Vec::new();
    for s in &slices {
        let (next, slice_rounds, c) = judge(
            &r,
            &Slice {
                unknown: true,
                ..s.clone()
            },
        );
        r = next;
        rounds.extend(slice_rounds);
        all.extend(c);
    }
    assert_eq!(
        (r.failed_rounds, r.collect_failed_run, r.health),
        (0, 0, Health::Up)
    );
    assert_eq!(all, [active(t, Health::Up, Outcome::Unknown)]);
    // One unknown round per slice, not one per row; only the first is a change.
    assert_eq!(
        rounds,
        slices
            .iter()
            .map(|s| round(s.from_ms, Outcome::Unknown))
            .collect::<Vec<_>>()
    );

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
    let (r, rounds, c) = judge(&runs, &empty);
    assert_eq!(
        (r.failed_rounds, r.collect_failed_run, rounds.len(), c.len()),
        (0, 0, 0, 0)
    );

    // A run of 2 carries into the next slice.
    let (r, _, c) = judge(&u, &slice(t, vec![fail(at(0)), fail(at(1))]));
    assert_eq!((r.collect_failed_run, c.len()), (2, 0));
    let (r, _, c) = judge(&r, &slice(t + SLICE, vec![fail(at(6))]));
    let mut failing = active(at(6), Health::Up, Outcome::Failed);
    failing.round = round_of(t + SLICE);
    assert_eq!((r.collect_failed_run, c), (0, vec![failing]));

    // An answered collect connection between them ends the run; the rows are judged in the order of `at`, not of
    // the list.
    let ok = collect(answered(at(2)));
    let (r, _, c) = judge(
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
    assert_eq!(
        judge(&u, &slice(t, vec![history])),
        (u.clone(), Vec::new(), Vec::new())
    );

    // A refused collect connection is a refused round, and neither counts nor ends the run.
    let (r, _, c) = judge(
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
    let mut failing = active(at(3), Health::Up, Outcome::Failed);
    failing.round = round_of(t);
    assert_eq!((r.collect_failed_run, c), (0, vec![refused_round, failing]));

    // An unknown collect connection in a slice not stored `unknown` neither counts nor ends the run either.
    let monitor = collect(Attempt {
        open: open(CheckStatus::Unknown, Some(CheckReason::Monitor)),
        ..failed(at(2))
    });
    let (r, _, c) = judge(
        &u,
        &slice(t, vec![fail(at(0)), fail(at(1)), monitor, fail(at(3))]),
    );
    let mut unknown_round = active(at(2), Health::Up, Outcome::Unknown);
    unknown_round.round = round_of(t);
    let mut failing = active(at(3), Health::Up, Outcome::Failed);
    failing.round = round_of(t);
    assert_eq!(
        (r.failed_rounds, r.collect_failed_run, c),
        (1, 0, vec![unknown_round, failing])
    );
}

/// Rounds that meet: a `live` row across the end of one slice and the start of the next, judged in two calls, is one
/// answered round in each; two connections in one slice, the second while the first is open, are two rounds.
#[test]
fn rounds_that_meet() {
    let failing = step(&up(), failed(T0 + DAY)).0;
    let t = T0 + DAY + HOUR;
    let across = (t + SLICE - MIN, t + SLICE + MIN);
    let mut first = slice(t, Vec::new());
    first.live = vec![across];
    let mut second = slice(t + SLICE, Vec::new());
    second.live = vec![across];
    let (r, rounds, _) = judge(&failing, &first);
    let by_live = |at_ms| Round {
        evidence_ms: t + SLICE + MIN,
        ..round(at_ms, Outcome::Answered)
    };
    assert_eq!(rounds, [by_live(t)]);
    let (_, rounds, c) = judge(&r, &second);
    assert_eq!((rounds, c.len()), (vec![by_live(t + SLICE)], 0));

    let (_, rounds, c) = judge(
        &failing,
        &slice(
            t,
            vec![failed(t + MIN), answered(t), collect(answered(t + 1))],
        ),
    );
    assert_eq!(
        rounds,
        [
            round(t, Outcome::Answered),
            round(t + 1, Outcome::Answered),
            round(t + MIN, Outcome::Failed)
        ]
    );
    assert_eq!(
        c.len(),
        2,
        "answered, then failed: the second answered round is no change"
    );
}

/// What a surface says of `r` with `checks`, the last ones of the census.
fn says(r: &Relay, checks: &[Round]) -> String {
    let failed = |c: &Round| match c.outcome {
        Outcome::Answered => Some((c.at_ms, false)),
        Outcome::Failed => Some((c.at_ms, true)),
        _ => None,
    };
    let tried: Vec<(i64, bool)> = checks.iter().filter_map(failed).collect();
    sentence(&Standing {
        state: r.state,
        reason: "",
        health: Some(r.health),
        not_asked: None,
        copy_of: Some("wss://real.example"),
        silent_since_ms: tried.iter().find(|c| c.1).map(|c| c.0),
        refused: r.refused_since_ms.map(|since| (since, "HTTP 402")),
        login: false,
        failing: Failing::of(&tried),
    })
}

/// A relay that nothing asks has one word for it, and no sentence that speaks of its answers, whatever an old row says of
/// its health: brought by an import and never checked, or on a network that `[collect] networks` does not hold. A failed
/// round, a turn of the network or `relay unblock` ends the first; an alias and a blocked relay keep their own
/// sentence. Source of truth: docs/spec/census.md#sentence.
#[test]
fn not_asked_has_one_word() {
    use RelayState::{Active, Alias, Blocked, Dormant};
    let (import, off) = (Some(NotAsked::Imported), Some(NotAsked::NetworkOff));
    let cases = [
        (Dormant, "import:3", true, false, import),
        (Dormant, "import:3", true, true, None),
        (Dormant, "import:3", false, false, off),
        (Dormant, "down-7d", true, true, None),
        (Dormant, "down-7d", true, false, None),
        (Dormant, "refused-30d", true, false, None),
        (Dormant, "relay-unblock", true, false, None),
        (Dormant, "", true, false, None),
        (Active, "import:3", true, false, None),
        (Active, "validated", false, false, off),
        (Active, "validated", false, true, off),
        (Alias, "import:3", false, false, None),
        (Blocked, "import:3", false, false, None),
    ];
    for (state, reason, is_on, was_asked, want) in cases {
        let not_asked = NotAsked::of(state, is_on, is_imported(reason) && !was_asked);
        assert_eq!(not_asked, want, "{state:?} {reason} {is_on} {was_asked}");
        let Some(why) = not_asked else { continue };
        for health in [None, Some(Health::Up), Some(Health::Unknown)] {
            let said = sentence(&Standing {
                state,
                reason,
                health,
                not_asked: Some((why, Network::Tor)),
                copy_of: None,
                silent_since_ms: was_asked.then_some(T0),
                refused: Some((T0, "HTTP 403")),
                login: true,
                failing: None,
            });
            assert_eq!(said, why.says(Network::Tor));
        }
    }
    let says = NotAsked::Imported.says(Network::Clearnet);
    assert_eq!(says, "not asked by this installation");
    let turns_on = "[collect] networks turns it on";
    let says = |network| NotAsked::NetworkOff.says(network).contains(turns_on);
    let turns = [Network::Tor, Network::I2p, Network::Loki].map(says);
    assert_eq!(
        turns,
        [true, false, false],
        "a network of a later release has no key"
    );
}

/// Health has the words `up`, `down` and `unknown`. A relay that fails every second round stays `up`, and what it is
/// says so each time; a relay that answers each round has no such fact. HTTP 401, 402, 403 and 451 never give `down`,
/// whatever their number, and read as a refusal; as many timeouts give `down`. Each other standing has its one sentence
/// (docs/spec/census.md#sentence, the times by hand: `T0` is 2025-12-06 05:46:40 UTC).
#[test]
fn three_words() {
    let t = T0 + DAY;
    let day = |fails: fn(i64) -> bool| -> (Relay, Vec<Round>) {
        let mut r = up();
        let mut rounds = Vec::new();
        for i in 0..48 {
            let at = t + i * HOUR / 2;
            let a = if fails(i) { failed(at) } else { answered(at) };
            let (next, judged, _) = judge(&r, &slice(at, vec![a]));
            assert_eq!(next.health, Health::Up, "round {i}");
            r = next;
            rounds.extend(judged);
            if fails(0) {
                let said = says(&r, &rounds);
                assert!(said.contains(" failed since "), "round {i}: {said}");
            }
        }
        (r, rounds)
    };
    let (r, rounds) = day(|i| i % 2 == 0);
    assert_eq!(
        says(&r, &rounds),
        "it answers, but 24 of 48 checks failed since 2025-12-07 05:46 UTC"
    );
    assert_eq!(
        says(&r, &rounds[..1]),
        "it answers, but 1 of 1 check failed since 2025-12-07 05:46 UTC"
    );
    let (r, rounds) = day(|_| false);
    assert_eq!(says(&r, &rounds), "it answers");

    for status in [401, 402, 403, 451] {
        let refusals: Vec<Attempt> = (0..20)
            .map(|i| http(t + i * HOUR, status, false, false, 0))
            .collect();
        let (r, _) = steps(&up(), &refusals);
        assert_eq!((r.state, r.health), (RelayState::Active, Health::Up));
        let said = "it refuses this installation since 2025-12-07 05:46 UTC (HTTP 402)";
        assert_eq!(says(&r, &[]), said, "{status}");
    }
    let timeouts: Vec<Attempt> = (0..20).map(|i| failed(t + i * HOUR)).collect();
    let (r, _) = steps(&up(), &timeouts);
    assert_eq!(r.health, Health::Down);
    let first = round(t, Outcome::Failed);
    let silent = "it does not answer since 2025-12-07 05:46 UTC";
    assert_eq!(says(&r, &[first]), silent);

    let of = |state| Relay {
        state,
        ..Relay::validated(T0)
    };
    for (state, said) in [
        (RelayState::Active, "not known yet"),
        (RelayState::Dormant, silent),
        (RelayState::Alias, "it is a copy of wss://real.example"),
        (RelayState::Blocked, "you blocked it"),
    ] {
        assert_eq!(says(&of(state), &[first]), said);
    }
    assert_eq!(says(&of(RelayState::Dormant), &[]), "it does not answer");
    let census_off = sentence(&Standing {
        state: RelayState::Active,
        reason: "",
        health: None,
        not_asked: None,
        copy_of: None,
        silent_since_ms: None,
        refused: None,
        login: false,
        failing: None,
    });
    assert_eq!(
        census_off,
        "its health is not measured by this installation"
    );
    // The answer of the relay says more than a health that no check measured, and less than a relay that is down.
    let asks = |health| {
        let of = Standing {
            state: RelayState::Active,
            reason: "",
            health,
            not_asked: None,
            copy_of: None,
            silent_since_ms: None,
            refused: None,
            login: true,
            failing: None,
        };
        sentence(&of)
    };
    for health in [None, Some(Health::Unknown), Some(Health::Up)] {
        let login = "it asks for a login (NIP-42): nothing can be read without it";
        assert_eq!(asks(health), login, "{health:?}");
    }
    assert_eq!(asks(Some(Health::Down)), "it does not answer");
    // `relay unblock` says it until a check: no text says before it that the relay gave no answer.
    let unblocked = |state, health, silent_since_ms| {
        sentence(&Standing {
            state,
            reason: "relay-unblock",
            health,
            not_asked: None,
            copy_of: None,
            silent_since_ms,
            refused: None,
            login: false,
            failing: None,
        })
    };
    let (unknown, waits) = (Some(Health::Unknown), "unblocked, being checked");
    assert_eq!(unblocked(RelayState::Active, unknown, None), waits);
    assert_eq!(unblocked(RelayState::Dormant, unknown, None), waits);
    // No check comes for a relay that nothing measures.
    for state in [RelayState::Active, RelayState::Dormant] {
        let none = "its health is not measured by this installation";
        assert_eq!(unblocked(state, None, None), none);
    }
    for (state, health, since, said) in [
        (RelayState::Active, Some(Health::Up), None, "it answers"),
        (
            RelayState::Dormant,
            unknown,
            Some(T0),
            "it does not answer since 2025-12-06 05:46 UTC",
        ),
    ] {
        assert_eq!(unblocked(state, health, since), said);
    }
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

    // One connection a day only when every refused round is a flat no (HTTP 401, 402, 403 or 451), bot_protection only
    // when each is a 403 with cf-mitigated.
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
            Words::RefusesDaily,
            true,
        ),
        (
            vec![
                http(t, 403, false, true, 0),
                http(t + DAY, 403, false, false, 0),
            ],
            Words::RefusesDaily,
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
        (
            vec![http(t, 401, false, false, 0)],
            Words::RefusesDaily,
            true,
        ),
        (
            vec![
                http(t, 402, false, true, 0),
                http(t + DAY, 403, false, true, 0),
                http(t + 2 * DAY, 451, false, true, 0),
            ],
            Words::RefusesDaily,
            true,
        ),
    ];
    for (attempts, expected, only_no) in cases {
        let (r, _) = steps(&u, &attempts);
        assert_eq!(words(&r, t + 7 * DAY), Some(expected), "{attempts:?}");
        assert_eq!(expected.daily(), only_no, "{attempts:?}");
        assert!(expected.refuses(), "{attempts:?}");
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
    let (r, _, _) = judge(&run, &unknown);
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
        ("limited", (judge(&run, &limited).0, Vec::new())),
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
    // Odd rows too: a failure with no reason, `http` with no status.
    let open_reason = prop::sample::select(vec![
        Some(CheckReason::Timeout),
        Some(CheckReason::Dns),
        Some(CheckReason::PortClosed),
        Some(CheckReason::Http),
        Some(CheckReason::Http),
        Some(CheckReason::BlockedAddress),
        Some(CheckReason::Monitor),
        None,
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
        prop::sample::select(vec![
            Some(403u16),
            Some(429),
            Some(503),
            Some(502),
            Some(301),
            None,
        ]),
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
                    reason: reason.filter(|_| status != CheckStatus::Ok),
                    http_status: http_status.filter(|_| reason == Some(CheckReason::Http)),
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

/// The outcome of one connection by the table of docs/spec/census.md#health-evidence and the refused class of
/// docs/spec/census.md#check-result, before the `live` and 503 rules; `None`: no round (a skipped check, an `open`
/// with no `read` row). Transcribed here, not called from the rule.
fn table_outcome(a: &Attempt) -> Option<Outcome> {
    use CheckReason::*;
    match a.open.status {
        CheckStatus::Skip => None,
        CheckStatus::Unknown => Some(Outcome::Unknown),
        CheckStatus::Fail => Some(
            match (a.open.reason, a.open.http_status, a.open.retry_after) {
                (Some(Http), Some(401 | 402 | 403 | 429 | 451), _)
                | (Some(Http), Some(503), true) => Outcome::Refused,
                _ => Outcome::Failed,
            },
        ),
        CheckStatus::Ok => {
            let read = a.read?;
            match (read.status, read.reason) {
                (CheckStatus::Skip, _) => None,
                (CheckStatus::Unknown, _) => Some(Outcome::Unknown),
                (CheckStatus::Ok, _) => Some(Outcome::Answered),
                _ if read.auth_challenge => Some(Outcome::Answered),
                (_, Some(RateLimited)) => Some(Outcome::Refused),
                (
                    _,
                    Some(
                        AuthRequired | PaymentRequired | Pow | Restricted | Blocked | Invalid
                        | Unsupported | Duplicate | Mute | Error,
                    ),
                ) => Some(Outcome::Answered),
                _ => Some(Outcome::Failed),
            }
        }
    }
}

/// The outcomes of the rounds of each slice by the definition of a round in docs/spec/census.md#health-evidence
/// ("Three sources of rounds"): each fresh connection with an outcome is one; three failed collect connections in a
/// row are one, the run carried across slices and ended by an answered or `limited` round or a slice stored
/// `unknown`; a slice with a `live` row and no other round is one answered round; a slice stored `unknown` is one
/// unknown round when it holds a row of the relay. An `alias` or `blocked` relay has none.
fn table_rounds(relay: &Relay, slices: &[Slice]) -> Vec<Vec<Outcome>> {
    let judged = !matches!(relay.state, RelayState::Alias | RelayState::Blocked);
    let mut last_answered = relay.last_answered_ms;
    let mut collect_run = relay.collect_failed_run;
    let mut out = Vec::new();
    for s in slices {
        let mut rounds = Vec::new();
        let live = s
            .live
            .iter()
            .any(|&(at, last_at)| at < s.to_ms && last_at >= s.from_ms);
        let mut conns: Vec<&Attempt> = s.attempts.iter().collect();
        conns.sort_by_key(|a| a.at_ms);
        let conns: Vec<(&Attempt, Outcome)> = conns
            .into_iter()
            .filter_map(|a| table_outcome(a).map(|o| (a, o)))
            .collect();
        if judged && s.unknown {
            collect_run = 0;
            if live || !conns.is_empty() {
                rounds.push(Outcome::Unknown);
            }
        } else if judged {
            for (a, o) in conns {
                let guard = a.open.reason == Some(CheckReason::BlockedAddress);
                let rule_503 = a.open.status == CheckStatus::Fail
                    && a.open.reason == Some(CheckReason::Http)
                    && a.open.http_status == Some(503)
                    && !a.open.retry_after
                    && a.open.host_sockets > 0
                    && last_answered.is_some_and(|t| a.at_ms - t <= 7 * DAY);
                let o = match o {
                    Outcome::Refused if live => Outcome::Limited,
                    Outcome::Failed if !guard && (live || rule_503) => Outcome::Limited,
                    o => o,
                };
                if o == Outcome::Failed && a.writer == Writer::Collect {
                    collect_run += 1;
                    if collect_run < 3 {
                        continue;
                    }
                    collect_run = 0;
                }
                if matches!(o, Outcome::Answered | Outcome::Limited) {
                    collect_run = 0;
                }
                // The last answer moves only for a validated relay: one never validated must pass validation.
                if o == Outcome::Answered && last_answered.is_some() {
                    last_answered = Some(a.at_ms);
                }
                rounds.push(o);
            }
            if live && rounds.is_empty() {
                rounds.push(Outcome::Answered);
                collect_run = 0;
                if last_answered.is_some() {
                    last_answered = Some(s.from_ms);
                }
            }
        }
        out.push(rounds);
    }
    out
}

fn fold(relay: &Relay, slices: &[Slice]) -> (Relay, Vec<Change>) {
    let mut r = relay.clone();
    let mut all = Vec::new();
    for s in slices {
        let (next, _, changes) = judge(&r, s);
        r = next;
        all.extend(changes);
    }
    (r, all)
}

/// The rounds and the changes of each slice that `judge` gives, folded from `relay`.
fn fold_rounds(relay: &Relay, slices: &[Slice]) -> Vec<(Vec<Round>, Vec<Change>)> {
    let mut r = relay.clone();
    slices
        .iter()
        .map(|s| {
            let (next, rounds, changes) = judge(&r, s);
            r = next;
            (rounds, changes)
        })
        .collect()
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
            let (next, _, slice_changes) = judge(&r, s);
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

    /// Property: the rounds that `judge` gives are the rounds of the slices, slice by slice and outcome by outcome,
    /// so the five outcomes of `relay_health_day` add up to its `rounds` (docs/spec/data.md#census-derived); each
    /// change is one of them, in order; and a fold cut at any slice gives the same rounds. Source of truth:
    /// `table_rounds`, the definition of a round transcribed from docs/spec/census.md#health-evidence.
    #[test]
    fn rounds_add_up(
        relay in start(),
        specs in prop::collection::vec(slice_spec(), 0..40),
        split in any::<prop::sample::Index>(),
    ) {
        let slices = slices(&specs);
        let judged = fold_rounds(&relay, &slices);
        let expected = table_rounds(&relay, &slices);
        for ((s, (rounds, changes)), want) in slices.iter().zip(&judged).zip(&expected) {
            let outcomes: Vec<Outcome> = rounds.iter().map(|r| r.outcome).collect();
            prop_assert_eq!(&outcomes, want, "round {}", s.round);
            for r in rounds {
                prop_assert!(s.from_ms <= r.at_ms && r.at_ms < s.to_ms);
            }
            let mut rest = rounds.iter();
            for c in changes {
                prop_assert!(
                    rest.any(|r| (r.at_ms, r.outcome) == (c.at_ms, c.outcome)),
                    "change {:?} is no round of {:?}", c, rounds
                );
            }
        }

        let k = split.index(slices.len() + 1);
        let (saved, _) = fold(&relay, &slices[..k]);
        let mut cut = fold_rounds(&relay, &slices[..k]);
        cut.extend(fold_rounds(&saved, &slices[k..]));
        prop_assert_eq!(&cut, &judged);
    }
}

// relay_state::the_evidence_of_a_slice. Property: the evidence of a slice is its newest row that says something of the
// relay: a census check that it answered, failed or refused, a `read` of collect, a message on a socket at its last
// time. An `open` with no `read`, a check stored `unknown` and one that a pause skipped say nothing; a failed `open` of
// collect says something of a `down` relay alone. A slice stored `unknown` has none. A skipped check is the turn that
// the census kept, and only one with the reason `monitor` of the census is it. Source of truth:
// docs/spec/census.md#health-word, one case each by hand.
#[test]
fn the_evidence_of_a_slice() {
    use Health::{Down, Up};
    let at = T0 + MIN;
    let pause = |writer| Attempt {
        writer,
        open: open(CheckStatus::Skip, Some(CheckReason::Monitor)),
        ..failed(at)
    };
    let opened = Attempt {
        read: None,
        ..answered(at)
    };
    let unknown = Attempt {
        open: open(CheckStatus::Unknown, Some(CheckReason::Monitor)),
        ..failed(at)
    };
    for (what, attempts, of_up, of_down) in [
        ("no row", vec![], None, None),
        ("answered", vec![answered(at)], Some(at), Some(at)),
        ("failed", vec![failed(at)], Some(at), Some(at)),
        ("refused", vec![refused(at)], Some(at), Some(at)),
        (
            "the newest",
            vec![failed(at), answered(T0)],
            Some(at),
            Some(at),
        ),
        ("an open with no read", vec![opened], None, None),
        ("stored unknown", vec![unknown], None, None),
        ("skipped", vec![pause(Writer::Census)], None, None),
        (
            "a read of collect",
            vec![collect(answered(at))],
            Some(at),
            Some(at),
        ),
        (
            "a failed open of collect",
            vec![collect(failed(at))],
            None,
            Some(at),
        ),
    ] {
        let of = slice(T0, attempts);
        assert_eq!(evidence_ms(&of, Up), of_up, "up: {what}");
        assert_eq!(evidence_ms(&of, Down), of_down, "down: {what}");
        let unknown = Slice {
            unknown: true,
            ..of
        };
        assert_eq!(evidence_ms(&unknown, Down), None, "unknown: {what}");
    }
    let live = Slice {
        live: vec![
            (T0 - MIN, at),
            (T0 - 3 * MIN, T0 - 1),
            (T0 + SLICE, T0 + 2 * SLICE),
        ],
        ..slice(T0, vec![answered(T0)])
    };
    assert_eq!(evidence_ms(&live, Up), Some(at));
    let skipped = |writer| skipped_ms(&slice(T0, vec![pause(writer), answered(T0)]));
    assert_eq!(skipped(Writer::Census), Some(at));
    assert_eq!(skipped(Writer::Collect), None);
    assert_eq!(skipped_ms(&slice(T0, vec![failed(at)])), None);
}
