#![allow(clippy::unwrap_used)]

use bigbrotr_core::reading::Reason;

use super::*;
use crate::status::stages::HostEnd;

fn tally() -> Tally {
    Tally::new(
        1_700_000_000_000,
        "all",
        (1 << 30, Duration::ZERO),
        String::new(),
    )
}

/// An epoch with this W and a number of its own, a slowest locator step of 40 ms and no `Unsure` body.
fn acked(w_ms: i64) -> Ack {
    Ack {
        epoch: w_ms.unsigned_abs(),
        w_ms,
        rows: 0,
        chain_ms: 300,
        copies: 0,
        unsure: UnsureBodies::default(),
        locators_ms: 40,
    }
}

/// The nearest-rank p95 of `lags`, by hand: the value at rank ceil(0.95 n) of the sorted list.
fn p95_by_hand(lags: &[i64]) -> f64 {
    let mut sorted = lags.to_vec();
    sorted.sort_unstable();
    let rank = (sorted.len() * 95).div_ceil(100);
    float(u64::try_from(sorted[rank - 1]).unwrap()) / 1000.0
}

// stages::lag_p95. Property: a tally fed 100 live copies with known receive times, and the acknowledgements whose
// W covers them, gives the nearest-rank p95 of receipt to acknowledgement: each copy counts at the first
// acknowledgement whose W is at or after its receipt, and a copy of another method counts in no live lag. Source of
// truth: the receive times and the four acknowledgements written here, each lag taken by that rule, sorted, rank
// ceil(0.95 × 100) = 95. Race: a copy received after the W of an acknowledgement waits for the next one.
#[test]
fn lag_p95() {
    let t = tally();
    let base = 1_700_000_100_000;
    let recv: Vec<i64> = (0..100).map(|i| base + i * 10 + (i * 7) % 13).collect();
    // (time, W) of each acknowledgement, in order.
    let acks = [
        (base + 1_200, base + 230),
        (base + 1_900, base + 480),
        (base + 2_700, base + 761),
        (base + 4_100, base + 5_000),
    ];
    for r in &recv {
        t.live(*r);
        t.copy(r + 5, *r, Decided::Map);
        t.copy(r + 5, r - 50_000, Decided::New);
    }
    for (at, w) in acks {
        t.ack(at, Lane::Live, &acked(w));
    }
    let lags: Vec<i64> = recv
        .iter()
        .map(|r| {
            let (at, _) = acks.iter().find(|(_, w)| w >= r).unwrap();
            at - r
        })
        .collect();
    let at = base + 4_100;
    let c = t.collect(at, &Reading::default());
    assert_eq!(c.lag.live_p95_s, p95_by_hand(&lags));
    assert_eq!(c.lag.derived_s, 0.04);
    // A minute later no sample is left.
    let c = t.collect(at + 61_000, &Reading::default());
    assert_eq!((c.lag.live_p95_s, c.lag.admit_s), (0.0, 0.0));
}

// Property: the busy share of the verify pool is the time that its threads worked since the tick before over that
// time of every thread, at most 1; the first tick of a run has none, null and never 0, also after a pause, whose
// new pool counts from 0. The time between two ticks is real time: a wall clock that steps back changes nothing.
// Source of truth: docs/spec/flow.md#status (the bottleneck rule, step 2, `admission`),
// docs/spec/api.md#conventions ("a value that was not measured is `null`, never `0`"); the times written here, by
// hand.
#[test]
fn verify_busy_between_two_ticks() {
    let t = tally();
    let start = Instant::now();
    let at = |t: &Tally, at_ms: i64, s: u64, worked: u64| {
        let reading = Reading {
            verify: Some(Worked {
                at: start + Duration::from_secs(s),
                worked: Duration::from_secs(worked),
                threads: 4,
            }),
            ..Reading::default()
        };
        let c = t.collect(at_ms, &reading);
        c.stages.admission.verify_busy_share
    };
    let ms = 1_700_000_100_000;
    assert_eq!(at(&t, ms, 0, 8), None);
    assert_eq!(at(&t, ms + 10_000, 10, 38), Some(0.75));
    assert_eq!(at(&t, ms - 90_000, 20, 38), Some(0.0));
    // A check of 5 s that ended in this span and began before it.
    assert_eq!(at(&t, ms + 30_000, 30, 83), Some(1.0));
    assert_eq!(at(&t, ms + 30_000, 30, 83), None, "no time between");
    let next = t.next_run();
    assert_eq!(at(&next, ms + 40_000, 40, 1), None);
    assert_eq!(at(&next, ms + 50_000, 50, 21), Some(0.5));
    let c = tally().collect(ms, &Reading::default());
    let row = serde_json::to_value(&c).unwrap();
    assert_eq!(
        row["stages"]["admission"].get("verify_busy_share"),
        Some(&serde_json::Value::Null)
    );
}

// Property: `stages.hosts.holding` counts each host once that holds history work that is due: by its pause, as the
// runner finds it, or by a request of a relay with work left that waits for the host at the tick; the wait of a
// relay with no work left (its revisit) is none. The months of those relays go into the summary as they are. Source
// of truth: docs/spec/flow.md#status (the bottleneck rule, step 3; `history.months`).
#[test]
fn hosts_that_hold_work() {
    let t = tally();
    let host = |h: &str| h.to_owned();
    t.history(Progress {
        relays: (1..=4).map(RelayId).collect(),
        left: BTreeMap::from([
            (RelayId(1), Wait::Host),
            (RelayId(2), Wait::Asked),
            (RelayId(3), Wait::Asked),
        ]),
        holding: BTreeSet::from([host("paused.example")]),
        months: Months { all: 340, done: 91 },
        ..Progress::default()
    });
    let mut reading = Reading::default();
    let c = t.collect(1, &reading);
    assert_eq!(c.stages.hosts.holding, 1);
    assert_eq!((c.history.months, c.history.months_done), (340, 91));
    reading.seen.host_waits = BTreeMap::from([
        (RelayId(1), host("paused.example")),
        (RelayId(2), host("full.example")),
        (RelayId(3), host("full.example")),
        (RelayId(4), host("done.example")),
    ]);
    assert_eq!(t.collect(2, &reading).stages.hosts.holding, 2);
}

// Property: each relay with history left counts once, by what the step of the plan found; a request that waits for the
// host at the tick counts for the pace of the host, also of a relay that is asked, but one whose dial waits counts for
// the connections, one that is asked and has its most cold rows for the memory. A relay with nothing left counts
// nowhere. Source of truth: docs/spec/flow.md#history-limit, the relays written here.
#[test]
fn relays_by_what_they_wait_for() {
    let t = tally();
    let waits = [
        Wait::Asked,
        Wait::Asked,
        Wait::Asked,
        Wait::Host,
        Wait::Connection,
        Wait::Relay,
        Wait::Memory,
        Wait::Place,
        Wait::Place,
        Wait::Fault(OwnFault::Clock),
        Wait::Asked,
        Wait::Credit,
        Wait::Fault(OwnFault::Proxy),
        Wait::Fault(OwnFault::Path),
        Wait::Asked,
        Wait::Relay,
    ];
    t.history(Progress {
        relays: (1..=17).map(RelayId).collect(),
        left: (1..).map(RelayId).zip(waits).collect(),
        ..Progress::default()
    });
    let mut reading = Reading::default();
    let host = |relay| (RelayId(relay), "full.example".to_owned());
    reading.seen.host_waits = BTreeMap::from([2, 3, 5, 11, 15, 17].map(host));
    reading.seen.dial_waits = BTreeSet::from([5, 11].map(RelayId));
    reading.seen.cold_full = BTreeSet::from([15, 16].map(RelayId));
    let c = t.collect(1, &reading);
    assert_eq!(
        c.history.waits,
        HistoryWaits {
            asked: 1,
            host_pace: 3,
            hourly_connections: 2,
            relay_wait: 2,
            memory: 2,
            sockets: 2,
            credit: 1,
            own_fault: 3,
            own_fault_clock: 1,
            own_fault_path: 1,
        }
    );
    assert_eq!((c.relays.history, c.relays.history_done), (17, 1));
}

// stages::history_rate_last_hour. Property: the rate of history is the bytes of the last 60 min over those 60 min,
// whatever came before; in the first hour it is that of the time since the start. Live bytes are not in it. Source of
// truth: the bytes of each tick, written here.
#[test]
fn history_rate_last_hour() {
    let t = tally();
    let start = t.inner().since_ms;
    let mut other = 0;
    for tick in 1..=420_i64 {
        // 70 min: 9 MB a tick in the first ten, then 2 MB a tick.
        other += if tick <= 60 { 9_000_000 } else { 2_000_000 };
        let reading = Reading {
            received_live: u64::try_from(tick).unwrap() * 50_000_000,
            received_other: other,
            ..Reading::default()
        };
        let c = t.collect(start + tick * 10_000, &reading);
        let rate = c.history.bytes_per_s_1h;
        let want = match tick {
            30 => 900_000.0,
            // 50 min: 10 min of 9 MB and 40 min of 2 MB.
            300 => (60.0 * 9e6 + 240.0 * 2e6) / 3_000.0,
            420 => 200_000.0,
            _ => continue,
        };
        assert!((rate - want).abs() < 1e-6, "{tick}: {rate}");
    }
}

// Property: the pace of history counts from the start of collect, once that is an hour ago, and never from longer
// than 24 h ago. Source of truth: docs/spec/flow.md#history-days.
#[test]
fn a_pace_after_an_hour() {
    let t = tally();
    let start = t.inner().since_ms;
    assert_eq!(t.paced_since_ms(start + HOUR_MS - 1), None);
    assert_eq!(t.paced_since_ms(start + HOUR_MS), Some(start));
    assert_eq!(t.paced_since_ms(start + DAY_MS), Some(start));
    assert_eq!(t.paced_since_ms(start + DAY_MS + 5), Some(start + 5));
    assert_eq!(t.paced_since_ms(start - 5), None);
}

// Property: a host that refused counts for 24 h, once, and from the tick that sees its pause: the count is never under
// that of the paused hosts, also while the pause goes into the rows, which tells the tally of the host, and after a
// restart. Source of truth: `Hosts::refusing_24h`; the hosts by hand.
#[test]
fn a_paused_host_refused() {
    let t = tally();
    let host = |h: &str| h.to_owned();
    let mut reading = Reading::default();
    reading.seen.paused = BTreeSet::from([host("a.example")]);
    let hosts = |at_ms, reading: &Reading| {
        let c = t.collect(at_ms, reading);
        (c.stages.hosts.paused, c.stages.hosts.refusing_24h)
    };
    assert_eq!(hosts(10_000, &reading), (1, 1));
    t.refused(11_000, [host("a.example"), host("b.example")]);
    assert_eq!(hosts(20_000, &reading), (1, 2));
    reading.seen.paused.clear();
    assert_eq!(hosts(11_000 + DAY_MS - 1, &reading), (0, 2));
    assert_eq!(hosts(11_000 + DAY_MS, &reading), (0, 0));
}

// Property: the time that the first connections take is one gap for each relay before one of them went, then the rate
// since the first tick that saw them wait; more relays than at that tick begin it again; with none there is no time, and it
// is never under a second or over what the field holds. Source of truth: the rule of `first_dial_s`, by hand.
#[test]
fn first_connections_take_the_time_of_the_pace() {
    let gap = Duration::from_millis(67);
    let mut run = Run::default();
    let steps = [
        (0, 0, None),
        // 1,650 relays, one each 67 ms.
        (10_000, 1_650, Some(110)),
        // 100 went in 10 s, not 149, as a relay can take two turns.
        (20_000, 1_550, Some(155)),
        // A clock that stepped back tells no rate.
        (9_000, 1_500, Some(100)),
        (110_000, 650, Some(65)),
        (119_000, 1, Some(1)),
        // More than at the first tick: they begin again.
        (120_000, 1_651, Some(110)),
        (130_000, 0, None),
        (140_000, u32::MAX, Some(287_762_808)),
    ];
    for (at_ms, waiting, want) in steps {
        assert_eq!(
            run.first_dial_s(at_ms, waiting, gap),
            want,
            "{at_ms} {waiting}"
        );
    }
    // The network broke after 40 s at one each 67 ms, and carries one each 1,334 ms now.
    let mut run = Run::default();
    assert_eq!(run.first_dial_s(0, 1_812, gap), Some(121));
    let slower = Duration::from_millis(1_334);
    assert_eq!(run.first_dial_s(40_000, 1_212, slower), Some(1_616));
    let slow = Duration::from_secs(3_600);
    assert_eq!(
        Run::default().first_dial_s(0, u32::MAX, slow),
        Some(u32::MAX)
    );
}

// Property (#2313): the live lag of the summary is the larger of the p95 of the last minute and the age of the oldest
// live copy that no acknowledged W covers. While each epoch is acknowledged with one and the same W, it grows with
// the clock, past the minute of the p95; once W covers the copy, it is the p95; a copy that came since is younger
// than that and changes nothing. Source of truth: the receive times and the acknowledgements written here, by hand.
#[test]
fn live_lag_while_w_stands() {
    let t = tally();
    let base = 1_700_000_100_000;
    let live = |now| t.collect(now, &Reading::default()).lag.live_p95_s;
    t.live(base);
    for s in (10..=300_i64).step_by(10) {
        let epoch = Ack {
            epoch: s.unsigned_abs(),
            ..acked(base - 1)
        };
        t.ack(base + s * 1_000, Lane::Live, &epoch);
        assert_eq!(live(base + s * 1_000), float(s.unsigned_abs()));
    }
    t.ack(base + 301_000, Lane::Live, &acked(base));
    assert_eq!(live(base + 302_000), 301.0);
    t.live(base + 303_000);
    assert_eq!(live(base + 310_000), 301.0);
    assert_eq!(live(base + 363_000), 60.0, "the p95 has left the minute");
}

// Property: the readings of a minute go in one line: at the first tick from 55 s after the line before, or at the stop, each
// end once; a minute with none has no line. Source of truth: the calls of this test.
#[test]
fn readings_of_a_minute() {
    let base = 1_700_000_100_000;
    let t = Tally::new(base, "all", (0, Duration::ZERO), String::new());
    let line = |at_ms, last| {
        let said = t.readings(base + at_ms, last);
        said.map(|r| (r.whole, counts(&r.short)))
    };
    let short = |reason| End::Short { reached: 0, reason };
    assert_eq!(line(60_000, false), None, "nothing happened");
    t.ended(End::Complete);
    t.ended(short(Reason::NoAnswer));
    t.ended(short(Reason::NoAnswer));
    assert_eq!(line(114_999, false), None);
    let two = format!("{} 2", Reason::NoAnswer.word());
    assert_eq!(line(115_000, false), Some((1, two)));
    t.ended(short(Reason::Stopped));
    assert_eq!(line(125_000, false), None);
    let rest = format!("{} 1", Reason::Stopped.word());
    assert_eq!(line(126_000, true), Some((0, rest)));
    assert_eq!(line(127_000, true), None);
    // The clock stepped back a day: the next minute is not a day away.
    t.ended(End::Complete);
    assert_eq!(line(-86_400_000, false), Some((1, "none".to_owned())));
}

// Property: a run of the role after a pause starts with none of what the parts of the run before told of their
// own state, on the one tally of the process: the live copies that no acknowledgement of that run covered count in
// no lag of the next one; the copies that waited in the stage, the plan counts and the wait of the ids without a body are
// gone. What is since the start of the process stays: its start and its copies. Source of truth: the
// receive times and the acknowledgement of the second run written here, each lag by hand (the acknowledgement at
// 191 s less the receipt), rank 95 of 100; a tally that no run told anything, for the values of no state. Race: the
// acknowledgement of the tail never comes here. Hostile: the pause of 120 s is 60 times the real lag; with the tail
// counted, 20 of 120 copies have a lag of 132 s and the p95 is 131.994 s.
#[test]
fn next_run_forgets_the_run_before() {
    let t = tally();
    let base = 1_700_000_100_000;
    for i in 0..100 {
        let r = base + 50_000 + i * 10;
        t.live(r);
        t.copy(r + 5, r, Decided::Map);
    }
    t.ack(base + 52_000, Lane::Live, &acked(base + 51_500));
    // The tail of the clean stop, and the state of the stage and of the runner at that stop.
    for i in 0..20 {
        let r = base + 59_000 + i;
        t.live(r);
        t.copy(r + 5, r, Decided::Map);
    }
    t.queue(Queue {
        waiting: 3,
        fallback_first_ms: Some(base + 58_000),
        bytes: 4_096,
        first_ms: Some(base + 58_000),
    });
    t.history(Progress {
        relays: BTreeSet::from([RelayId(1), RelayId(2)]),
        left: BTreeMap::from([(RelayId(2), Wait::Host)]),
        begun: 1,
        holding: BTreeSet::from(["a.example".to_owned()]),
        months: Months { all: 85, done: 3 },
        received: Some(Received {
            events: 7,
            bytes: 900,
        }),
        reached: Some("2024-03-01".to_owned()),
        ends: Some(Ends {
            slowest: Some(HostEnd {
                host: "a.example".to_owned(),
                days: 3.0,
            }),
            all_days: 1.0,
        }),
        present: Some(PresentLeft {
            before: "2024-03-01".to_owned(),
            relays: 1,
            alone: false,
        }),
    });
    t.waiting_since(Some(base + 57_000));

    // The pause, then the next run: 100 live copies that one acknowledgement covers.
    let next = t.next_run();
    let recv: Vec<i64> = (0..100).map(|i| base + 189_000 + i * 10).collect();
    for r in &recv {
        next.live(*r);
        next.copy(r + 5, *r, Decided::Map);
    }
    next.ack(base + 191_000, Lane::Live, &acked(base + 190_000));
    let lags: Vec<i64> = recv.iter().map(|r| base + 191_000 - r).collect();
    let at = base + 195_000;
    let c = t.collect(at, &Reading::default());
    assert_eq!(c.lag.live_p95_s, p95_by_hand(&lags));
    assert_eq!(c.lag.live_p95_s, 1.95);
    assert_eq!((c.history.months, c.history.months_done), (0, 0));
    assert_eq!((c.relays.history, c.relays.history_done), (0, 0));
    assert_eq!(c.relays.history_begun, 0);
    assert_eq!(c.stages.hosts.holding, 0);
    assert_eq!(c.history.waits, HistoryWaits::default());
    assert_eq!(
        (c.history.received, c.history.reached, c.history.ends),
        (None, None, None)
    );
    assert_eq!(
        (c.stages.admission.queue_bytes, c.stages.admission.oldest_ms),
        (0, 0)
    );
    assert_eq!((c.stages.dedupe.waiting, c.stages.dedupe.oldest_ms), (0, 0));
    assert_eq!(c.stages.wanted.oldest_ms, 0);
    assert_eq!((c.since_ms, next.copies()), (1_700_000_000_000, 220));
}

// Property: the share of copies of known ids that the map answered without a read is since the start; that of the
// repeated bodies, those that the chain writes over a poorer row, is since the chain started, so a run after a pause
// starts at 0; the rates are of the last minute. A live copy that the chain checks is a body or a known id once its
// epoch is acknowledged. Source of truth: the counts by hand (6 by the map, 2 by a read, 2 bodies; of 3 that the
// chain read, 1 stored, 1 stored poorer and 1 new: 4 bodies and 3 reads that found one).
#[test]
fn shares_and_rates() {
    let t = tally();
    let now = 1_700_000_100_000;
    let none = t.collect(now, &Reading::default());
    assert_eq!(
        (
            none.ingest.dedupe_hit_share,
            none.ingest.repeated_bodies_share
        ),
        (1.0, 0.0)
    );
    for (how, n) in [
        (Decided::Map, 6),
        (Decided::Read, 2),
        (Decided::New, 2),
        (Decided::Unsure, 3),
    ] {
        for _ in 0..n {
            t.copy(now, now - 3, how);
        }
    }
    let of_live = Ack {
        unsure: UnsureBodies {
            asked: 3,
            known: 1,
            repeated: 1,
        },
        ..acked(now)
    };
    t.ack(now + 500, Lane::Live, &of_live);
    // Each lane has totals of its own: an epoch of history that read no key is no new start of those of live.
    t.ack(now + 600, Lane::Bulk, &acked(now));
    let next = Ack {
        epoch: of_live.epoch + 1,
        ..of_live
    };
    t.ack(now + 700, Lane::Live, &next);
    let c = t.collect(now + 1_000, &Reading::default());
    let hits = 6.0 / 9.0;
    assert_eq!(c.ingest.dedupe_hit_share, hits);
    assert_eq!(c.ingest.repeated_bodies_share, 0.25);
    assert_eq!(c.stages.admission.new_share, 4.0 / 13.0);
    assert_eq!(c.ingest.received_per_s, 13.0 / 60.0);
    assert_eq!(c.ingest.events_per_s, 4.0 / 60.0);
    let later = t.collect(now + 61_000, &Reading::default());
    assert_eq!(
        (later.ingest.received_per_s, later.ingest.dedupe_hit_share),
        (0.0, hits)
    );
    let resumed = t.next_run().collect(now + 61_000, &Reading::default());
    assert_eq!(
        (
            resumed.ingest.dedupe_hit_share,
            resumed.ingest.repeated_bodies_share
        ),
        (hits, 0.0)
    );
}

// Property: the bytes of history in the 60 s before the tick are the counter of the sockets now less its value
// 60 s before, or less 0 while collect runs for less than 60 s; the read pauses are those of the last 10 min. A
// window edge between two readings takes the counter linear between them. Source of truth: counter readings by
// hand; after 610 s of 4 s of pauses, 600 s hold 4 × 600 / 610 s.
#[test]
fn socket_counters_by_difference() {
    let t = tally();
    let since = 1_700_000_000_000;
    let reading = |other: u64, pause: f64| Reading {
        received_other: other,
        read_pause_s: pause,
        ..Reading::default()
    };
    let c = t.collect(since + 30_000, &reading(1_000, 2.0));
    assert_eq!(c.stages.sockets.history_bytes_60s, 1_000);
    assert_eq!(c.stages.sockets.history_bytes_per_s, 1_000.0 / 30.0);
    let c = t.collect(since + 60_000, &reading(1_500, 2.0));
    assert_eq!(c.stages.sockets.history_bytes_60s, 1_500);
    let c = t.collect(since + 90_000, &reading(4_000, 5.0));
    assert_eq!(c.stages.sockets.history_bytes_60s, 3_000);
    assert_eq!(c.stages.sockets.read_pause_s, 5.0);
    let c = t.collect(since + 700_000, &reading(4_000, 9.0));
    assert_eq!(c.stages.sockets.history_bytes_60s, 0);
    assert!((c.stages.sockets.read_pause_s - 4.0 * 600.0 / 610.0).abs() < 1e-9);
}

// Property: with ticks that are not whole multiples of 10 s apart (a late wake, a slewed wall clock), the 60 s and
// the 10 min windows still hold exactly 60 s and 600 s: history at 80% of `bandwidth` reads 80%, below the 90% of
// step 1 of the bottleneck rule. Source of truth: docs/spec/flow.md#status (step 1: "the 60 s before its tick");
// counters that grow at a constant rate, so each window holds rate × length, by hand: 80 B/s × 60 s = 4,800 B, and
// 0.01 s of pauses a second × 600 s = 6 s. Hostile: the sixth tick back is 1 ms after the window's start, so no
// reading is at or before it (the review of #1893: 5,600 B, read as 93%).
#[test]
fn windows_exact_under_jittered_ticks() {
    let t = Tally::new(0, "all", (0, Duration::ZERO), String::new());
    let reading = |at: i64| Reading {
        received_other: u64::try_from(at * 80 / 1000).unwrap(),
        read_pause_s: f64::from(u32::try_from(at).unwrap()) / 100_000.0,
        ..Reading::default()
    };
    let mut c = t.collect(10_001, &reading(10_001));
    for at in (20_000..=70_000).step_by(10_000) {
        c = t.collect(at, &reading(at));
    }
    assert_eq!(c.stages.sockets.history_bytes_60s, 4_800);
    assert!(
        c.stages.sockets.history_bytes_60s < 5_400,
        "90% of 60 s of 100 B/s"
    );
    assert!(
        (c.stages.sockets.history_bytes_per_s - 80.0).abs() < 0.01,
        "{c:?}"
    );
    // Ticks 0 to 6 ms late for 12 minutes: the edges 60 s and 600 s back fall between two readings.
    let t = Tally::new(0, "all", (0, Duration::ZERO), String::new());
    for k in 1..=72 {
        let at = k * 10_000 + k % 7;
        c = t.collect(at, &reading(at));
    }
    assert!((c.stages.sockets.read_pause_s - 6.0).abs() < 1e-9, "{c:?}");
    assert!(
        (c.stages.sockets.history_bytes_per_s - 80.0).abs() < 0.01,
        "{c:?}"
    );
}

/// One tick of collect, `k` ticks of 10 s (0 to 6 ms late) after its start at `since`, by a wall clock that is
/// `ahead` ms off. Since the start the sockets received 80 B/s of history and paused their reads 0.01 s a second;
/// since the tick before, the stage sent 10 copies, all new, `lag_ms` after their receipt, and 10 bodies came
/// that a session asked by id.
fn tick(t: &Tally, since: i64, k: i64, ahead: i64, lag_ms: i64) -> Collect {
    let real = k * 10_000 + k % 7;
    let wall = since + real + ahead;
    for _ in 0..10 {
        t.copy(wall, wall - lag_ms, Decided::New);
    }
    t.fetched(wall, 10);
    let real = u64::try_from(real).unwrap();
    t.collect(
        wall,
        &Reading {
            received_other: real * 80 / 1000,
            read_pause_s: float(real) / 100_000.0,
            ..Reading::default()
        },
    )
}

// Property: after a step of the wall clock, back or forward, no figure of a window reads above its true value, and
// each reads its true value again once its window (60 s, 10 min) lies after the step: history at 80% of
// `bandwidth` never reads 90%, so step 1 of the bottleneck rule does not answer for a clock step. Source of truth:
// docs/spec/flow.md#status (step 1: "the 60 s before its tick"; the read pauses of 10 min) and constant true rates,
// by hand: 80 B/s × 60 s = 4,800 B, 0.01 × 600 s = 6 s of pauses, 10 copies a tick = 1 a second, and a p95 of
// 3 ms once the copies of the minute all waited 3 ms (5 ms before the step). Hostile: 1 h back after 2 h (the
// review of #1893, round 2: up to 292,800 B for 30 min); 100 s back, where readings from before the step lie
// before the new time; 1 h back after 20 min, to a time before the start. Restricted: 100 s forward, where one
// tick spans 110 s by the clock. Race: the copies of the tick of the step come before its reading, in the new
// time; and a copy whose time was read before the step is told after that tick: it holds no later copy in its
// second. It is left out of the step of 100 s back, where the clock comes to its second within the ticks checked
// and it counts there, once.
#[test]
fn windows_after_a_clock_step() {
    // The start, the tick of the step, the step in ms.
    for (since, stepped, step) in [
        (0, 720, -3_600_000),
        (0, 720, -100_000),
        (1_700_000_000_000, 120, -3_600_000),
        (0, 720, 100_000),
    ] {
        let t = Tally::new(since, "all", (0, Duration::ZERO), String::new());
        for k in 1..stepped {
            tick(&t, since, k, 0, 5);
        }
        for k in stepped..stepped + 72 {
            if k == stepped + 1 && step != -100_000 {
                let before = since + k * 10_000 - 5_000;
                t.copy(before, before - 5, Decided::New);
                t.fetched(before, 1);
            }
            let c = tick(&t, since, k, step, 3);
            let case = format!("step {step} ms, tick {} after it: {c:?}", k - stepped);
            let rates = [
                c.ingest.received_per_s,
                c.ingest.events_per_s,
                c.stages.admission.received_per_s,
                c.stages.wanted.fetch_per_s,
            ];
            let s = &c.stages.sockets;
            // The byte counter is whole: a rate of 60 s is within 1 B / 60 s.
            assert!(s.history_bytes_60s <= 4_800, "{case}");
            assert!(s.history_bytes_per_s < 80.02, "{case}");
            assert!(s.read_pause_s <= 6.0 + 1e-6, "{case}");
            assert!(rates.iter().all(|r| *r <= 1.0), "{case}");
            // From the seventh tick the 60 s before the tick lie after the step, with a reading before their edge.
            if k - stepped >= 7 {
                assert_eq!(s.history_bytes_60s, 4_800, "{case}");
                assert!((s.history_bytes_per_s - 80.0).abs() < 0.02, "{case}");
                assert_eq!(rates, [1.0; 4], "{case}");
                assert_eq!(c.lag.admit_s, 0.003, "{case}");
            }
            if k - stepped >= 61 {
                assert!((s.read_pause_s - 6.0).abs() < 1e-6, "{case}");
            }
        }
    }
}

// Property: a relay is `refusing` when its run of refused rounds is 7 days or more, else `paused`. Source of
// truth: docs/spec/census.md#refusals, the 7 days by hand.
#[test]
fn refused_split_at_seven_days() {
    let at = 1_700_000_000_000;
    let mut s = States::default();
    let week = 7 * 86_400_000;
    s.count(Socket::Refused, None, Some(at - week), at);
    s.count(Socket::Refused, None, Some(at - week + 1), at);
    s.count(Socket::Refused, None, None, at);
    s.count(Socket::Probe, None, None, at);
    assert_eq!((s.refusing, s.paused, s.probe), (1, 2, 1));
    for why in [None, Some(NoLive::AddressCap), Some(NoLive::TrafficLimit)] {
        s.count(Socket::Revisit, why, None, at);
    }
    for why in [
        NoLive::AuthRequired,
        NoLive::Blocked,
        NoLive::BroadFiltersRefused,
    ] {
        s.count(Socket::Probe, Some(why), None, at);
    }
    assert_eq!((s.revisit, s.traffic, s.probe), (2, 1, 1));
    let NoLiveRelays {
        auth_required,
        blocked,
        broad_filters_refused,
    } = s.no_live;
    assert_eq!((auth_required, blocked, broad_filters_refused), (1, 1, 1));
}

// Property: the memory of this process is above 0, and with no limit of its cgroup the collect share is the limit.
// Source of truth: `memory.max` of the root cgroup, which has none.
#[test]
fn memory_of_this_process() {
    let (used, limit) = memory(7);
    assert!(used > 0);
    let own = crate::machine::cgroup(std::path::Path::new("/"), "memory.max");
    assert_eq!(limit, own.unwrap_or(7));
}

// Property: the resident memory is read from `VmRSS` in kB. Source of truth: a status file written by hand.
#[test]
fn resident_of_status() {
    assert_eq!(
        resident("Name:\tbigbrotr\nVmRSS:\t  2048 kB\nThreads:\t9\n"),
        Some(2 * 1024 * 1024)
    );
    assert_eq!(resident("Name:\tbigbrotr\n"), None);
}
