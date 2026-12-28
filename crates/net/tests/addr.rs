//! The per-address table and the host budget. Sources of truth: the tables of docs/spec/collect.md#limits (a
//! hand-written copy, and the rows of the spec file itself), a model of the limits written from that text, which
//! the property checks every answer of the table against, and the upgrade counts of replay relays on real sockets.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

// The tests sit in `mod addr` so that their names are `addr::<name>`, the names of the issue.
mod addr {
    use std::collections::{HashMap, VecDeque};
    use std::future::{Future, poll_fn};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::pin::{Pin, pin};
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::task::Poll;
    use std::time::Duration;

    use bigbrotr_core::pace::{OwnHosts, Pace};
    use bigbrotr_core::refusal::{Pause, RateWord, Refusal};
    use bigbrotr_core::url::{RelayUrl, canonical};
    use bigbrotr_net::addr::{
        CONNECTIONS_PER_HOST, CONNECTIONS_PER_RELAY, CdnError, CdnRanges, Clock, Kind,
        LIVE_PER_HOST, LIVE_PER_RELAY, LIVE_SOCKETS, NewConnection, OPENS_PER_SECOND,
        OTHER_SOCKETS, Part, REQUESTS_PER_MINUTE, REQUESTS_PER_MINUTE_MAX, Reach, SocketSlot,
        Table, TokioClock, VISIT,
    };
    use bigbrotr_net::dial::{DialError, Dns, Guard, Resolve, Socket, dial};
    use bigbrotr_net::metrics::{AnswerLabel, NetMetrics};
    use proptest::prelude::*;
    use tokio::sync::watch;
    use tokio::task::JoinSet;
    use tokio::time::Instant;

    use crate::common::{At, LOOPBACK};

    const SECOND: Duration = Duration::from_secs(1);
    const MINUTE: Duration = Duration::from_secs(60);
    const HOUR: Duration = Duration::from_secs(3600);
    /// The wall clock of the fake clock at its start: 2026-12-01T00:00:00Z.
    const UNIX0_MS: i64 = 1_796_083_200_000;

    /// A clock that moves only when the test moves it.
    struct FakeClock {
        now: watch::Sender<Duration>,
        /// The sum of the steps of the wall clock (`step`).
        stepped_ms: AtomicI64,
    }

    impl FakeClock {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                now: watch::Sender::new(Duration::ZERO),
                stepped_ms: AtomicI64::new(0),
            })
        }

        fn advance(&self, by: Duration) {
            self.now.send_modify(|now| *now += by);
        }

        /// The wall clock jumps by `ms` (back when negative) and the monotonic clock does not, as the system clock
        /// does at an NTP step.
        fn step(&self, ms: i64) {
            self.stepped_ms.fetch_add(ms, Ordering::SeqCst);
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Duration {
            *self.now.borrow()
        }

        fn unix_ms(&self) -> i64 {
            UNIX0_MS
                + i64::try_from(self.now().as_millis()).unwrap()
                + self.stepped_ms.load(Ordering::SeqCst)
        }

        fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let until = self.now() + wait;
            let mut now = self.now.subscribe();
            Box::pin(async move {
                // The sender lives as long as the clock, which the table holds.
                let _ = now.wait_for(|now| *now >= until).await;
            })
        }
    }

    fn table(clock: &Arc<FakeClock>) -> (Table, NetMetrics) {
        let metrics = NetMetrics::default();
        (Table::new(clock.clone(), &metrics), metrics)
    }

    fn relay(n: usize, host: usize) -> RelayUrl {
        canonical(&format!("wss://h{host}.example.com/r{n}")).unwrap()
    }

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(93, 184, 215, n))
    }

    fn at(n: u8) -> [SocketAddr; 1] {
        [SocketAddr::new(ip(n), 443)]
    }

    /// The section `<a id="limits">` of docs/spec/collect.md.
    fn limits_section() -> String {
        let spec = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/spec/collect.md"),
        )
        .unwrap();
        let head = "<a id=\"limits\"></a>\n## ";
        let rest = &spec[spec.find(head).unwrap() + head.len()..];
        let end = rest.find("\n## ").unwrap_or(rest.len());
        rest[..end].to_owned()
    }

    #[test]
    fn table_matches_spec() {
        // The hand-written copy of docs/spec/collect.md#limits: each spec row, its value, and the value in the code.
        // The new connections of a relay and of a host are the "Together" column: the table counts those that the
        // role read for the other roles beside its own (`shared_budget_refills`); the census column of the other sockets
        // and of the requests is the part of the census (`Part::CENSUS`), the collect column the part of every other
        // table.
        let n = |v: u32| usize::try_from(v).unwrap();
        let collect = Part::default();
        assert_eq!(
            (collect.other_sockets, collect.requests_per_minute),
            (OTHER_SOCKETS, REQUESTS_PER_MINUTE)
        );
        let refusal_row = "| after a refusal | the pace halves (down to 1 a minute) and stays below the refused one for \
                           24 h | — | the host pause ([#backoff](#backoff)) | nothing new goes out |";
        let part_of_live = "| of these, the part of live | 6 to a relay, 30 to a host | — | — |";
        let rows: [(&str, usize, usize); 13] = [
            (
                "| connection opens | 4 a second, shared |",
                4,
                OPENS_PER_SECOND,
            ),
            ("| live sockets | 32 |", 32, LIVE_SOCKETS),
            (
                "| other sockets (history, audit; census checks) | 12 | 4 |",
                12,
                OTHER_SOCKETS,
            ),
            (
                "| other sockets (history, audit; census checks) | 12 | 4 |",
                4,
                Part::CENSUS.other_sockets,
            ),
            (
                "| new connections per relay | the rest | 3 an hour | 12, one back each 5 min |",
                12,
                CONNECTIONS_PER_RELAY,
            ),
            (
                "| new connections per host, all relays of the host | the rest | 10 an hour, 50 where collect does not run ([census.md#host-part](census.md#host-part)) | 60, one back each minute |",
                60,
                CONNECTIONS_PER_HOST,
            ),
            (part_of_live, 6, LIVE_PER_RELAY),
            (part_of_live, 30, LIVE_PER_HOST),
            (
                "| requests (`REQ`, `COUNT`, `NEG-OPEN`, requests by ids) | 18 a minute at the start, up to 60 |",
                18,
                n(REQUESTS_PER_MINUTE),
            ),
            (
                "| requests (`REQ`, `COUNT`, `NEG-OPEN`, requests by ids) | 18 a minute at the start, up to 60 | 2 a minute | up to 62 a minute |",
                2,
                n(Part::CENSUS.requests_per_minute),
            ),
            (
                "| requests (`REQ`, `COUNT`, `NEG-OPEN`, requests by ids) | 18 a minute at the start, up to 60 | 2 a minute | up to 62 a minute |",
                62,
                n(REQUESTS_PER_MINUTE_MAX + Part::CENSUS.requests_per_minute),
            ),
            // The collect cell halves; the census cell is "—": a refusal gives the census only the host pause.
            (refusal_row, 1, usize::from(collect.learns)),
            (refusal_row, 0, usize::from(Part::CENSUS.learns)),
        ];
        let section = limits_section();
        for (row, written, code) in rows {
            assert!(section.contains(row), "the spec has no row {row:?}");
            assert_eq!(code, written, "{row}");
        }
    }

    /// The steps of the pace of a host by hand: (complete answers, a refusal after them, the pace after both). 18 at the
    /// start; an eighth more after each run of as many complete answers as the pace has requests, up to 60; half at a
    /// refusal, down to 1, and then below the refused pace for 24 h. Source of truth: docs/spec/collect.md#pace.
    #[test]
    fn pace_follows_the_answers() {
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        let (refuser, other, elsewhere) = (relay(0, 0), relay(1, 0), relay(0, 1));
        let full = |answers: u32| {
            for n in 0..answers {
                // Two relays of one host share its pace.
                let relay = if n % 2 == 0 { &refuser } else { &other };
                while let Err(wait) = table.try_request(relay) {
                    clock.advance(wait);
                }
                table.on_success(relay);
            }
        };
        let grows = [20, 22, 24, 27, 30, 33, 37, 41, 46, 51, 57, 60];
        let (mut before, mut pace) = (18, 18);
        for next in grows {
            // The requests go out at once: first those that the last step added, then a full minute of them.
            full(pace - before + pace - 1);
            assert_eq!(table.pace_of(&refuser), pace, "one answer before {next}");
            full(1);
            assert_eq!(table.pace_of(&refuser), next);
            (before, pace) = (pace, next);
        }
        full(200);
        assert_eq!(table.pace_of(&refuser), 60);
        assert_eq!(table.pace_of(&other), 60);
        assert_eq!(table.pace_of(&elsewhere), 18, "another host");
        // A higher key helps the host that is at the key, unless the key has its most.
        assert!(table.held_by_key(&refuser, 61) && !table.held_by_key(&refuser, 60));
        assert!(!table.held_by_key(&elsewhere, 61));

        for half in [30, 15, 7, 3, 1, 1] {
            table.on_refused(&refuser);
            assert_eq!(table.pace_of(&refuser), half);
        }
        // Refused at 1 a minute, it stays there for 24 h.
        full(30);
        assert_eq!(table.pace_of(&refuser), 1);
        clock.advance(Duration::from_secs(86_400));
        full(4);
        assert_eq!(table.pace_of(&refuser), 3);
        assert_eq!(table.pace_of(&elsewhere), 18);
    }

    /// The day after a refusal: the pace comes back up to one below the refused one and stays there for 24 h, then it
    /// tries more. A run of answers that the requests of a minute do not fill moves nothing, and a refusal ends the run.
    /// Source of truth: as `pace_follows_the_answers`.
    #[test]
    fn refused_pace_holds_a_day() {
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        let r = relay(0, 0);
        let answer = || {
            while let Err(wait) = table.try_request(&r) {
                clock.advance(wait);
            }
            table.on_success(&r);
        };
        table.on_refused(&r);
        assert_eq!(table.pace_of(&r), 9);
        let refused = clock.now();
        while clock.now() - refused < Duration::from_secs(86_400 - 120) {
            answer();
            assert!(table.pace_of(&r) < 18);
        }
        assert_eq!(table.pace_of(&r), 17);
        clock.advance(Duration::from_secs(120));
        (0..17).for_each(|_| answer());
        assert_eq!(table.pace_of(&r), 19);

        // One request each 10 s: 6 a minute say nothing of 19.
        for _ in 0..100 {
            clock.advance(Duration::from_secs(10));
            answer();
        }
        assert_eq!(table.pace_of(&r), 19);
        (0..10).for_each(|_| answer());
        table.on_refused(&r);
        assert_eq!(table.pace_of(&r), 9);
        (0..8).for_each(|_| answer());
        assert_eq!(table.pace_of(&r), 9, "the run began after the refusal");
    }

    /// What a restart takes over (`paces`, `told_pace`): each change once, and the pace of the earlier process, which one
    /// that this process found replaces.
    #[test]
    fn paces_go_out_and_come_back() {
        let clock = FakeClock::new();
        let (first, _) = table(&clock);
        let r = relay(0, 0);
        assert_eq!(first.paces(), []);
        first.on_refused(&r);
        first.on_refused(&r);
        let until_ms = clock.unix_ms() + 86_400_000;
        let pace = Pace {
            per_minute: 4,
            refused: Some((9, until_ms)),
        };
        assert_eq!(first.paces(), [(r.host().to_owned(), pace)]);
        assert_eq!(first.paces(), []);

        let (second, _) = table(&clock);
        second.told_pace(&r, pace);
        assert_eq!((second.pace_of(&r), second.paces()), (4, Vec::new()));
        second.on_refused(&r);
        second.told_pace(&r, pace);
        assert_eq!(second.pace_of(&r), 2);

        // The key is lower than the pace that the process before found with another value of it.
        let (third, _) = table(&clock);
        third.part(Part {
            requests_per_minute_max: 30,
            ..Part::default()
        });
        let faster = Pace {
            per_minute: 60,
            refused: None,
        };
        third.told_pace(&r, faster);
        assert_eq!(third.pace_of(&r), 30);
    }

    #[test]
    fn pause_holds_everything() {
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        let r = relay(0, 0);
        let pause = Pause {
            until_ms: UNIX0_MS + 120_000,
            wait_s: 120,
        };
        // The pause is of the host: the other relay of the host has it, a relay of another host does not.
        let (other, elsewhere) = (relay(1, 0), relay(0, 1));
        table.pause(&r, pause);
        assert_eq!(table.paused(&r), Some(pause));
        assert_eq!(table.paused(&other), Some(pause));
        assert_eq!(table.paused(&elsewhere), None);
        assert_eq!(
            table.try_request(&other).unwrap_err(),
            Duration::from_secs(120)
        );
        assert_eq!(
            table.try_admit(&r, &at(0), Kind::Live).unwrap_err(),
            Some(Duration::from_secs(120))
        );
        assert!(table.try_request(&elsewhere).is_ok());
        clock.advance(Duration::from_secs(120));
        assert_eq!(table.paused(&r), None);
        assert!(table.try_request(&r).is_ok());
        assert_eq!(table.try_admit(&r, &at(0), Kind::Live).unwrap().len(), 1);
    }

    fn own() -> OwnHosts {
        OwnHosts::new([relay(0, 0).host().to_owned()])
    }

    /// Property: on a host of the user 100 relays at one address have a live and a history socket each, at once and with the
    /// 60 connections of the host taken by the others, and 500 requests go out in one minute; each relay keeps its own
    /// budget of 12. Beside them a host of somebody else at the same address has all its own limits, with
    /// nothing of the host of the user in them. Source of truth: docs/spec/collect.md#own-hosts and #limits.
    #[test]
    fn own_host_has_no_limit() {
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        table.history_pool(100);
        table.own_hosts(own());
        told(&table, &clock, &relay(0, 0), 0, CONNECTIONS_PER_HOST);
        let mut open = Vec::new();
        for n in 0..100 {
            for kind in [Kind::Live, Kind::Other] {
                assert_eq!(table.reach(&relay(n, 0)), Reach::Dial(usize::MAX));
                open.extend(table.try_admit(&relay(n, 0), &at(0), kind).unwrap());
            }
        }
        assert_eq!(open.len(), 200);
        for _ in 0..500 {
            drop(table.try_request(&relay(0, 0)).unwrap());
        }
        assert_eq!(metrics.requests.get(), 500);
        let left = std::iter::from_fn(|| table.try_admit(&relay(0, 0), &at(0), Kind::Live).ok());
        assert_eq!(left.count(), CONNECTIONS_PER_RELAY - 2);

        let live: Vec<_> = (0..=LIVE_SOCKETS)
            .map(|n| table.try_admit(&relay(n, 1), &at(0), Kind::Live))
            .collect();
        assert!(live[..LIVE_SOCKETS].iter().all(Result::is_ok));
        assert!(live[LIVE_SOCKETS].as_ref().unwrap().is_empty());
        for _ in 0..table.pace_of(&relay(0, 1)) {
            drop(table.try_request(&relay(0, 1)).unwrap());
        }
        assert_eq!(table.try_request(&relay(0, 1)).unwrap_err(), MINUTE);
    }

    /// Property: a live dial to a host of the user waits for the budget of its relay alone, and says so: 30 s, where the
    /// spent budget of any other host makes it 60 s. Source of truth: docs/spec/collect.md#own-hosts, a count by hand.
    #[tokio::test]
    async fn own_host_waits_for_its_relay_alone() {
        for (host, wait_ms) in [(0, 30_000), (1, 60_000)] {
            let clock = FakeClock::new();
            let (table, _) = table(&clock);
            table.own_hosts(own());
            let r = relay(0, host);
            told(&table, &clock, &r, CONNECTIONS_PER_RELAY, 0);
            clock.advance(Duration::from_secs(270));
            // The budget of the relay has 55.5 min to go, and the others take all of the host now.
            table.told(&r, clock.unix_ms() + 3_330_000, clock.unix_ms() + 3_600_000);
            let waiter = tokio::spawn({
                let (table, r) = (table.clone(), r.clone());
                async move { table.admit(&r, &at(0), Kind::Live).await.map(|s| s.len()) }
            });
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            let until = Some(clock.unix_ms() + wait_ms);
            assert_eq!(table.spent_until(&r), until, "host {host}");
            waiter.abort();
        }
    }

    /// Property: a refusal of a host of the user pauses it, and then its requests have a pace: half of the one before, 9 a
    /// minute the first time. Requests that do not fill it leave it as it is, and it ends 24 h after the refusal. Source of
    /// truth: docs/spec/collect.md#own-hosts and #pace.
    #[test]
    fn own_host_that_refuses_waits() {
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        table.own_hosts(own());
        let r = relay(0, 0);
        let pause = Pause {
            until_ms: UNIX0_MS + 120_000,
            wait_s: 120,
        };
        let wait = Duration::from_secs(120);
        table.on_refused(&r);
        table.pause(&r, pause);
        assert_eq!(table.try_request(&relay(1, 0)).unwrap_err(), wait);
        assert_eq!(
            table.try_admit(&r, &at(0), Kind::Live).unwrap_err(),
            Some(wait)
        );
        clock.advance(wait);
        for _ in 0..9 {
            drop(table.try_request(&r).unwrap());
        }
        assert_eq!(table.try_request(&r).unwrap_err(), MINUTE);
        let day = Duration::from_secs(86_400) - wait;
        clock.advance(day - MINUTE);
        for _ in 0..9 {
            drop(table.try_request(&r).unwrap());
        }
        assert_eq!(table.try_request(&r).unwrap_err(), MINUTE);
        clock.advance(MINUTE);
        for _ in 0..100 {
            drop(table.try_request(&r).unwrap());
        }
    }

    /// Property: a host of the user that refused gets its pace back within the hour while it answers: the pace grows past
    /// the one that was refused, by an eighth for as many answers as it has requests a minute, and at the most of the part
    /// no limit holds; a second refusal then starts at half of that most. A host of another person stays one below the
    /// refused pace. Source of truth: docs/spec/collect.md#own-hosts, the steps by hand: 9, 10, ... 16, 18, 20, ... 54, 60.
    #[test]
    fn own_host_that_answers_gets_its_pace_back() {
        for (mine, end) in [(true, None), (false, Some(17))] {
            let clock = FakeClock::new();
            let (table, _) = table(&clock);
            if mine {
                table.own_hosts(own());
            }
            let r = relay(0, 0);
            table.on_refused(&r);
            let mut paces = vec![table.pace_of(&r)];
            // Each minute the host answers as many requests as it lets through; 200 are more than any pace here.
            let free = (0..40).find(|_| {
                let went = (0..200)
                    .take_while(|_| table.try_request(&r).is_ok())
                    .count();
                for _ in 0..went {
                    table.on_success(&r);
                }
                paces.push(table.pace_of(&r));
                clock.advance(MINUTE);
                went == 200
            });
            paces.dedup();
            assert_eq!(free.is_some(), mine, "{paces:?}");
            assert_eq!(paces[..3], [9, 10, 11], "{paces:?}");
            assert_eq!(paces.last().copied(), Some(end.unwrap_or(60)), "{paces:?}");
            if mine {
                table.on_refused(&r);
                assert_eq!(table.pace_of(&r), 30);
                for _ in 0..30 {
                    drop(table.try_request(&r).unwrap());
                }
                assert_eq!(table.try_request(&r).unwrap_err(), MINUTE);
            }
        }
    }

    /// Property: the opens to a host of the user wait for the pace of the process alone, and those to another host at
    /// the same address for the 4 a second of the address too. Source of truth: the instants on the paused tokio clock,
    /// against docs/spec/collect.md#own-hosts.
    #[tokio::test(start_paused = true)]
    async fn own_host_opens_at_the_pace() {
        let gap = Duration::from_millis(10);
        for (host, want) in [(0, gap * 7), (1, SECOND + gap * 3)] {
            let clock = Arc::new(TokioClock::default());
            let table = Table::new(clock.clone(), &NetMetrics::default());
            table.pace(gap);
            table.own_hosts(own());
            for n in 0..8 {
                table.open(&relay(n, host), ip(0), Kind::Other).await;
            }
            assert_eq!(clock.now(), want, "host {host}");
        }
    }

    #[tokio::test]
    async fn live_connection_goes_first() {
        // The other roles took the 60 connections of the host: one comes back each minute.
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        told(&table, &clock, &relay(0, 0), 0, CONNECTIONS_PER_HOST);
        let mut waiting = JoinSet::new();
        for (n, kind) in [(100, Kind::Other), (101, Kind::Live)] {
            let table = table.clone();
            waiting.spawn(async move {
                for (_, slot) in table.admit(&relay(n, 0), &at(0), kind).await.unwrap() {
                    slot.reached();
                }
                kind
            });
        }
        // Both wait: on this one-thread runtime each yield runs every ready task once, so both are on the host
        // before the count changes.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        // The live one says until when.
        assert_eq!(table.spent_until(&relay(101, 0)), Some(UNIX0_MS + 60_000));
        assert_eq!(table.spent_until(&relay(100, 0)), None);
        // One is back. Before any waiter runs, a new history dial finds it kept for the live waiter: this check does not
        // depend on the order in which the runtime wakes the two waiters.
        clock.advance(MINUTE);
        assert_eq!(
            table
                .try_admit(&relay(102, 0), &at(0), Kind::Other)
                .unwrap_err(),
            Some(MINUTE)
        );
        assert_eq!(waiting.join_next().await.unwrap().unwrap(), Kind::Live);
        assert_eq!(table.spent_until(&relay(101, 0)), None);
        assert!(
            waiting.try_join_next().is_none(),
            "the other connection took a second place"
        );
        clock.advance(MINUTE);
        assert_eq!(waiting.join_next().await.unwrap().unwrap(), Kind::Other);
        assert_eq!(metrics.connections_opened.get(), 2);
    }

    /// The role read that `of_relay` connections of `url` and `of_host` of its host are not back yet, all taken now.
    fn told(table: &Table, clock: &FakeClock, url: &RelayUrl, of_relay: usize, of_host: usize) {
        let full =
            |n: usize, minutes: i64| clock.unix_ms() + i64::try_from(n).unwrap() * minutes * 60_000;
        table.told(url, full(of_relay, 5), full(of_host, 1));
    }

    /// The connections of `kind` that the table lets through now, one dial after the other to each of `to` in turn,
    /// until none goes; each socket closes at once.
    fn opened(table: &Table, to: &[RelayUrl], kind: Kind) -> usize {
        let mut n = 0;
        loop {
            let before = n;
            for url in to {
                match table.try_admit(url, &at(0), kind) {
                    Ok(places) => n += places.len(),
                    Err(wait) => assert!(wait.is_some()),
                }
            }
            if n == before {
                return n;
            }
        }
    }

    /// Property: with a history pool, history opens a connection only while it leaves 6 of the 12 to a relay and 30 of
    /// the 60 to a host, whatever came before it; live opens what the others and history left but one of the host, which
    /// is the census's; and an hour later all are back. Source of truth: docs/spec/collect.md#limits, each count by hand.
    /// Hostile: every history socket closes at once, so each request of history dials. Race: live dials before history
    /// and after it. Restricted: the CLI took
    /// most of the budget, or all of it.
    #[test]
    fn history_leaves_the_part_of_live() {
        // What the others opened; then the dials of live, of history, and of live again.
        let one = |others, live| (vec![relay(0, 0)], (others, 0), live);
        let ten = |on_host, live| {
            let relays = (0..10).map(|n| relay(n, 0)).collect();
            (relays, (0, on_host), live)
        };
        for ((relays, (of_relay, of_host), live), history, after) in [
            (one(0, 0), 6, 6),
            (one(2, 0), 4, 6),
            (one(2, 1), 3, 6),
            (one(2, 6), 0, 4),
            (one(5, 1), 0, 6),
            (one(7, 0), 0, 5),
            (one(12, 0), 0, 0),
            (ten(10, 0), 20, 29),
            (ten(10, 10), 10, 29),
            (ten(10, 40), 0, 9),
            (ten(40, 0), 0, 19),
        ] {
            let clock = FakeClock::new();
            let (table, _) = table(&clock);
            let mut changes = table.new_connections();
            table.history_pool(1);
            let case = format!("others {of_relay} {of_host}, live {live}");
            for _ in 0..2 {
                for url in &relays {
                    told(&table, &clock, url, of_relay, of_host);
                }
                for n in 0..live {
                    let url = &relays[n % relays.len()];
                    assert_eq!(table.try_admit(url, &at(0), Kind::Live).unwrap().len(), 1);
                }
                let got = opened(&table, &relays, Kind::Other);
                assert_eq!(got, history, "{case}: history");
                let got = opened(&table, &relays, Kind::Live);
                assert_eq!(got, after, "{case}: live after it");
                while let Ok(new) = changes.try_recv() {
                    table.written(&new);
                }
                clock.advance(HOUR);
            }
        }
    }

    /// Property: a history request goes out on the socket of its relay while that has its place, in a visit for 15 min
    /// from its dial and also behind an idle time, and else on a new connection while the relay and its host have one
    /// left for history; a live socket carries none. Source of truth: docs/spec/collect.md#limits ("History sockets",
    /// "The part of live"), the counts by hand: 60 of a host less 30 of live and those that are not back.
    #[test]
    fn reach_of_a_history_request() {
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        table.history_pool(2);
        let (a, b) = (relay(0, 0), relay(1, 1));
        let dial = |url, kind| table.try_admit(url, &at(0), kind).unwrap();
        let live = dial(&a, Kind::Live);
        assert_eq!(table.reach(&a), Reach::Dial(29));
        let first = dial(&a, Kind::Other);
        clock.advance(VISIT - Duration::from_millis(1));
        let second = dial(&b, Kind::Other);
        assert_eq!(
            (table.reach(&a), table.reach(&b)),
            (Reach::Visit, Reach::Visit)
        );
        clock.advance(Duration::from_millis(1));
        assert_eq!(
            (table.reach(&a), table.reach(&b)),
            (Reach::Open, Reach::Visit)
        );
        drop((first, second));
        assert_eq!(
            (table.reach(&a), table.reach(&b)),
            (Reach::Dial(30), Reach::Dial(29))
        );
        let again = dial(&a, Kind::Other);
        assert_eq!(table.reach(&a), Reach::Visit);
        drop((again, live));
    }

    /// Property: `reach` says `Wait` exactly when a history dial would wait for a new connection, and a dial that does not
    /// wait has as many left on the host as the host then lets through. The budget of the relay and that of its host are
    /// each spent; time, or a sooner reading of the role, ends it. Hostile: another relay of the host takes the last one.
    /// Restricted: a table with no history pool, whose dials leave live no part. Source of truth: the dials of
    /// `try_admit` at the same instant.
    #[test]
    fn reach_agrees_with_the_dial() {
        for pool in [Some(100), None] {
            for (relay_conns, host_conns) in [
                (0, 0),
                (5, 5),
                (6, 6),
                (11, 11),
                (12, 12),
                (2, 29),
                (2, 30),
                (2, 59),
                (2, 60),
            ] {
                let case = format!("pool {pool:?}, others {relay_conns} and {host_conns}");
                let clock = FakeClock::new();
                let (table, _) = table(&clock);
                if let Some(sockets) = pool {
                    table.history_pool(sockets);
                }
                let url = relay(0, 0);
                let mut changes = table.new_connections();
                told(&table, &clock, &url, relay_conns, host_conns);
                let reach = table.reach(&url);
                // Other relays of the host open what it has left, each its first connection.
                let mut open = 0;
                for n in 1..100 {
                    match table.try_admit(&relay(n, 0), &at(0), Kind::Other) {
                        Ok(slots) => {
                            assert_eq!(slots.len(), 1, "{case}");
                            open += 1;
                        }
                        Err(wait) => {
                            assert!(wait.is_some(), "{case}: no wait for a connection");
                            break;
                        }
                    }
                }
                match reach {
                    Reach::Dial(left) => assert_eq!(left, open, "{case}"),
                    // The budget of the relay alone can be spent.
                    Reach::Wait => {
                        let dial = table.try_admit(&url, &at(0), Kind::Other);
                        assert!(dial.is_err(), "{case}");
                        assert!(open == 0 || relay_conns >= 6, "{case}: {open} left");
                    }
                    other => panic!("{case}: {other:?} with no socket"),
                }
                assert_eq!(
                    table.reach(&url),
                    Reach::Wait,
                    "{case}: the host is used up"
                );
                clock.advance(HOUR);
                assert!(
                    matches!(table.reach(&url), Reach::Dial(_)),
                    "{case}: all are back"
                );
                while let Ok(new) = changes.try_recv() {
                    table.written(&new);
                }
                told(&table, &clock, &url, 12, 12);
                assert_eq!(table.reach(&url), Reach::Wait, "{case}");
                told(&table, &clock, &url, 2, 2);
                assert!(
                    matches!(table.reach(&url), Reach::Dial(_)),
                    "{case}: a sooner reading"
                );
            }
        }
    }

    #[derive(Clone, Debug)]
    enum Op {
        Open(u8),
        Socket(u8, bool),
        Drop(usize),
        Request(usize),
        /// A relay, live or not, and the address of its dial; relay `n` is on host `n % HOSTS`.
        Connection(usize, bool, u8),
        Refuse(usize),
        AdvanceMs(u64),
        /// The role read that so many connections of a relay and of its host are not back.
        Tell(usize, usize, usize),
    }

    const ADDRS: u8 = 2;
    const HOSTS: usize = 2;
    /// 6 relays a host have 72 connections, so the budget of the host binds before those of the relays.
    const RELAYS: usize = 12;

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            3 => (0..ADDRS).prop_map(Op::Open),
            5 => (0..ADDRS, any::<bool>()).prop_map(|(a, live)| Op::Socket(a, live)),
            2 => any::<usize>().prop_map(Op::Drop),
            4 => (0..HOSTS).prop_map(Op::Request),
            4 => (0..RELAYS, any::<bool>(), 0..ADDRS).prop_map(|(r, live, a)| Op::Connection(r, live, a)),
            1 => (0..HOSTS).prop_map(Op::Refuse),
            3 => prop_oneof![0..2_000u64, 0..120_000u64, 0..1_800_000u64].prop_map(Op::AdvanceMs),
            2 => (0..RELAYS, 0..13usize, 0..61usize).prop_map(|(r, n, h)| Op::Tell(r, n, h)),
        ]
    }

    /// The count of `stamps` in the span that ends at `now`: the opens and the requests hold for every span, not
    /// aligned ones.
    fn in_span(stamps: &VecDeque<Duration>, now: Duration, span: Duration) -> usize {
        stamps.iter().filter(|s| **s + span > now).count()
    }

    /// A budget of the spec text as the instants at which its connections come back, the first one first: each comes back
    /// `every` after the one taken before it, or after its own dial when all are back.
    #[derive(Default)]
    struct Returns(VecDeque<Duration>);

    impl Returns {
        fn take(&mut self, now: Duration, every: Duration) {
            let last = self.0.back().copied().unwrap_or(now).max(now);
            self.0.push_back(last + every);
        }

        /// `None` when one of `size` can go at `now`, else the wait for the first one.
        fn wait(&mut self, now: Duration, size: usize) -> Option<Duration> {
            while self.0.front().is_some_and(|back| *back <= now) {
                self.0.pop_front();
            }
            (self.0.len() >= size).then(|| self.0[0] - now)
        }

        /// The role read `n` that were taken at `now`.
        fn told(&mut self, now: Duration, every: Duration, n: usize) {
            self.0.clear();
            (0..n).for_each(|_| self.take(now, every));
        }
    }

    proptest! {
        #[test]
        fn caps_hold(ops in proptest::collection::vec(op(), 1..600)) {
            let clock = FakeClock::new();
            let (table, metrics) = table(&clock);
            let mut changes = table.new_connections();
            let mut opens: HashMap<u8, VecDeque<Duration>> = HashMap::new();
            let mut held: Vec<(u8, Kind, SocketSlot)> = Vec::new();
            let mut requests: HashMap<usize, VecDeque<Duration>> = HashMap::new();
            // The pace of each host from the spec text: 18, halved at each refusal down to 1; no answer here makes it grow
            // (`pace_follows_the_answers`).
            let mut paces = [18; HOSTS];
            let mut by_relay: HashMap<usize, Returns> = HashMap::new();
            let mut by_host: HashMap<usize, Returns> = HashMap::new();
            let (mut sent, mut connected) = (0u64, 0u64);
            for op in ops {
                let now = clock.now();
                match op {
                    Op::Open(a) => {
                        let stamps = opens.entry(a).or_default();
                        let room = in_span(stamps, now, SECOND) < 4;
                        prop_assert_eq!(table.try_open(ip(a)).is_ok(), room, "open {} at {:?}", a, now);
                        if room {
                            stamps.push_back(now);
                        }
                    }
                    Op::Socket(a, live) => {
                        let (kind, cap) = if live { (Kind::Live, 32) } else { (Kind::Other, 12) };
                        let count = held.iter().filter(|(x, k, _)| *x == a && *k == kind).count();
                        let got = table.socket(ip(a), kind);
                        prop_assert_eq!(got.is_some(), count < cap, "{:?} on {} holding {}", kind, a, count);
                        if let Some(slot) = got {
                            held.push((a, kind, slot));
                        }
                    }
                    Op::Drop(i) => {
                        if !held.is_empty() {
                            held.swap_remove(i % held.len());
                        }
                    }
                    Op::Request(h) => {
                        let stamps = requests.entry(h).or_default();
                        let room = in_span(stamps, now, MINUTE) < paces[h];
                        prop_assert_eq!(table.try_request(&relay(0, h)).is_ok(), room, "request {} at {:?}", h, now);
                        if room {
                            stamps.push_back(now);
                            sent += 1;
                        }
                    }
                    Op::Connection(r, live, a) => {
                        let h = r % HOSTS;
                        let (kind, cap) = if live { (Kind::Live, 32) } else { (Kind::Other, 12) };
                        let place = held.iter().filter(|(x, k, _)| *x == a && *k == kind).count() < cap;
                        let ours = by_relay.entry(r).or_default();
                        let host = by_host.entry(h).or_default();
                        // The step of a dial, in one answer: a live dial with no place gets none and counts
                        // nothing; else the budgets decide, that of the relay first, and a spent one waits until a
                        // connection is back; then a dial that is not live and has no place waits for a returned
                        // place. Ok(places given), or Err(the wait).
                        let wait = ours.wait(now, 12).or(host.wait(now, 60));
                        let want = match (live, place, wait) {
                            (true, false, _) => Ok(0),
                            (_, _, Some(wait)) => Err(Some(wait)),
                            (false, false, None) => Err(None),
                            (_, true, None) => Ok(1),
                        };
                        let got = table.try_admit(&relay(r, h), &at(a), kind);
                        prop_assert_eq!(
                            got.as_ref().map(Vec::len).map_err(|e| *e), want,
                            "{:?} relay {} on {} at {:?}", kind, r, a, now
                        );
                        if let Some((_, slot)) = got.ok().and_then(|mut places| places.pop()) {
                            held.push((a, kind, slot));
                            ours.take(now, 5 * MINUTE);
                            host.take(now, MINUTE);
                            table.written(&changes.try_recv().unwrap());
                            connected += 1;
                        }
                    }
                    Op::Refuse(h) => {
                        // Another relay of the host than the one of the requests: the pace is of the host.
                        table.on_refused(&relay(1, h));
                        paces[h] = (paces[h] / 2).max(1);
                    }
                    Op::AdvanceMs(ms) => clock.advance(Duration::from_millis(ms)),
                    Op::Tell(r, n, on_host) => {
                        told(&table, &clock, &relay(r, r % HOSTS), n, on_host);
                        by_relay.entry(r).or_default().told(now, 5 * MINUTE, n);
                        by_host.entry(r % HOSTS).or_default().told(now, MINUTE, on_host);
                    }
                }
            }
            prop_assert_eq!(metrics.requests.get(), sent);
            prop_assert_eq!(metrics.connections_opened.get(), connected);
            // Every slot returns when dropped: with none held, each address has its whole caps again.
            drop(held);
            for a in 0..ADDRS {
                for (kind, cap) in [(Kind::Live, LIVE_SOCKETS), (Kind::Other, OTHER_SOCKETS)] {
                    let slots: Vec<_> = (0..cap).map_while(|_| table.socket(ip(a), kind)).collect();
                    prop_assert_eq!(slots.len(), cap);
                    prop_assert!(table.socket(ip(a), kind).is_none());
                }
            }
        }
    }

    /// Property: the gap of the global pace and the 4 opens a second of each address hold together, and neither
    /// counts an open that the other refused. Source of truth: the opens worked out by hand from the two rules
    /// (docs/spec/collect.md#limits, a sliding second; docs/spec/config.md#resources, the gap).
    #[test]
    fn pace_gap_with_address_limit() {
        let gap = Duration::from_millis(100);
        // A new table and its clock, paced at `gap`.
        let paced = || {
            let clock = FakeClock::new();
            let (table, _) = table(&clock);
            table.pace(gap);
            (clock, table)
        };
        let (clock, table) = paced();
        // A try every 10 ms on one address for 3 s. The gap lets one open through each 100 ms, the address 4 in any
        // second; a refused try that counted in either would move every open after it.
        let mut opened = Vec::new();
        for ms in (0..3_000).step_by(10) {
            clock.advance(Duration::from_millis(ms) - clock.now());
            if table.try_open(ip(1)).is_ok() {
                opened.push(ms);
            }
        }
        let want = [
            0, 100, 200, 300, 1_000, 1_100, 1_200, 1_300, 2_000, 2_100, 2_200, 2_300,
        ];
        assert_eq!(opened, want);

        // Each refusal names its own wait. A try that the pace refused takes no stamp of its address (the 4 on
        // address 2), and one that its address refused takes no turn of the pace.
        let (clock, table) = paced();
        for _ in 0..OPENS_PER_SECOND {
            assert_eq!(table.try_open(ip(1)), Ok(()));
            assert_eq!(table.try_open(ip(2)), Err(gap));
            clock.advance(gap);
        }
        // 400 ms: the first open of address 1 leaves its second at 1 s.
        assert_eq!(table.try_open(ip(1)), Err(SECOND - 4 * gap));
        assert_eq!(table.try_open(ip(2)), Ok(()));
        clock.advance(gap / 2);
        assert_eq!(table.try_open(ip(3)), Err(gap / 2));

        // A gap of zero is no pace, also after a gap: each address opens what it allows, at once.
        let (_clock, table) = paced();
        table.pace(Duration::ZERO);
        for a in 1..=2 {
            for _ in 0..OPENS_PER_SECOND {
                assert_eq!(table.try_open(ip(a)), Ok(()));
            }
            assert_eq!(table.try_open(ip(a)), Err(SECOND));
        }
    }

    /// Race: threads that ask for an open at the same instant, each on its own address, get one open a gap: the
    /// check of the gap and the count of the open are one step. Source of truth: the count of the answers `Ok`, and
    /// the gap the test set.
    #[test]
    fn pace_one_open_a_gap_across_threads() {
        const THREADS: u8 = 16;
        let gap = Duration::from_millis(200);
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        table.pace(gap);
        let start = Barrier::new(usize::from(THREADS));
        for round in 0..100 {
            let opened = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for t in 0..THREADS {
                    let (table, start, opened) = (&table, &start, &opened);
                    s.spawn(move || {
                        start.wait();
                        if table.try_open(ip(t)).is_ok() {
                            opened.fetch_add(1, Ordering::SeqCst);
                        }
                    });
                }
            });
            assert_eq!(opened.into_inner(), 1, "round {round}");
            clock.advance(gap - Duration::from_millis(1));
            assert_eq!(table.try_open(ip(THREADS)), Err(Duration::from_millis(1)));
            clock.advance(Duration::from_millis(1));
        }
    }

    /// Hostile and restricted: 100 opens that wait at once on 100 addresses take every turn of the pace, one a
    /// gap, and an open that is cancelled while it waits for its turn frees it: the first waiter opens one gap after
    /// the open before, not two. Source of truth: the multiples of the gap, against the instants at which the opens
    /// returned on the paused tokio clock (`TokioClock`, the clock of the binary).
    #[tokio::test(start_paused = true)]
    async fn pace_waiting_opens_take_each_turn() {
        const OPENS: u32 = 100;
        let gap = Duration::from_millis(200);
        let clock = Arc::new(TokioClock::default());
        let table = Table::new(clock.clone(), &NetMetrics::default());
        table.pace(gap);
        assert_eq!(table.try_open(ip(0)), Ok(()));
        {
            let of = relay(0, 0);
            let mut cancelled = pin!(table.open(&of, ip(1), Kind::Other));
            let waits = poll_fn(|cx| Poll::Ready(cancelled.as_mut().poll(cx).is_pending())).await;
            assert!(waits, "an open that did not wait for its turn");
        }
        let mut opens = JoinSet::new();
        for n in 0..OPENS {
            let (table, clock) = (table.clone(), clock.clone());
            opens.spawn(async move {
                table
                    .open(&relay(0, 0), ip(u8::try_from(n + 2).unwrap()), Kind::Other)
                    .await;
                clock.now()
            });
        }
        let mut at = opens.join_all().await;
        at.sort();
        let want: Vec<Duration> = (1..=OPENS).map(|k| gap * k).collect();
        assert_eq!(at, want);
    }

    /// Property: the turns of the pace go to the waiting opens in the order of the relays, whatever the order in which
    /// they came; two opens of one relay, and those of the relays with no place in the order, go as they came, after the
    /// others; an open whose address is full lets the next one go and takes its place again when the address has room;
    /// a cancelled one at the head holds up nobody; and the pace itself does not change. Source of truth: the turns by
    /// hand, one each 100 ms from the first open on.
    #[tokio::test(start_paused = true)]
    async fn pace_turns_follow_the_order() {
        const FULL: u8 = 99;
        let gap = Duration::from_millis(100);
        let clock = Arc::new(TokioClock::default());
        let table = Table::new(clock.clone(), &NetMetrics::default());
        // The four opens of the full address at 0, before the pace begins: it has room again at 1 s.
        for _ in 0..OPENS_PER_SECOND {
            assert_eq!(table.try_open(ip(FULL)), Ok(()));
        }
        table.pace(gap);
        assert_eq!(table.try_open(ip(0)), Ok(()));
        table.order(&[relay(5, 0), relay(1, 0), relay(9, 0), relay(3, 0)]);
        // The head of the queue at the moment it goes: relay 5 waits first and is cancelled.
        let gone = relay(5, 0);
        let mut cancelled = Box::pin(table.open(&gone, ip(50), Kind::Other));
        let waits = poll_fn(|cx| Poll::Ready(cancelled.as_mut().poll(cx).is_pending())).await;
        assert!(waits, "an open that did not wait for its turn");
        let mut opens = JoinSet::new();
        let came = [
            (7, 1, "7"),
            (3, 2, "3"),
            (1, 3, "1 first"),
            (8, 4, "8"),
            (1, 5, "1 second"),
            (9, FULL, "9 on the full address"),
        ];
        for (host, address, name) in came {
            let (table, clock) = (table.clone(), clock.clone());
            opens.spawn(async move {
                table.open(&relay(host, 0), ip(address), Kind::Other).await;
                (clock.now().as_millis(), name)
            });
            // The next one comes after this one.
            tokio::task::yield_now().await;
        }
        drop(cancelled);
        let mut at = opens.join_all().await;
        at.sort_unstable();
        let want = [
            (100, "1 first"),
            (200, "1 second"),
            (300, "3"),
            (400, "7"),
            (500, "8"),
            (1_000, "9 on the full address"),
        ];
        assert_eq!(at, want);
    }

    /// Property: the open of a probe goes before every other one that waits for the pace, and a live socket before a history
    /// socket of a relay with an earlier place, whatever came first; `in_line` says who waits, and no longer once the
    /// open has its turn. Source of truth: docs/spec/collect.md#limits, "The order of the turns"; the turns by hand.
    #[tokio::test(start_paused = true)]
    async fn a_probe_goes_first_and_live_before_history() {
        let gap = Duration::from_millis(100);
        let clock = Arc::new(TokioClock::default());
        let table = Table::new(clock.clone(), &NetMetrics::default());
        table.pace(gap);
        assert_eq!(table.try_open(ip(0)), Ok(()));
        table.order(&[relay(1, 0), relay(2, 0)]);
        let mut opens = JoinSet::new();
        let came = [
            (1, Kind::Other, false, "history of 1"),
            (3, Kind::Live, false, "live of 3"),
            (2, Kind::Live, false, "live of 2"),
            (4, Kind::Other, true, "the probe"),
        ];
        for (n, kind, ahead, name) in came {
            let clock = clock.clone();
            let table = if ahead { table.ahead() } else { table.clone() };
            opens.spawn(async move {
                table.open(&relay(n.into(), 0), ip(n), kind).await;
                (clock.now().as_millis(), name)
            });
            tokio::task::yield_now().await;
        }
        assert!((1..5).all(|n| table.in_line(&relay(n, 0))) && !table.in_line(&relay(5, 0)));
        let mut at = Vec::new();
        while let Some(done) = opens.join_next().await {
            at.push(done.unwrap());
        }
        let want = [
            (100, "the probe"),
            (200, "live of 2"),
            (300, "live of 3"),
            (400, "history of 1"),
        ];
        assert_eq!(at, want);
        assert!((1..5).all(|n| !table.in_line(&relay(n, 0))));
    }

    /// Hostile: a gap far beyond every part of the key (the longest, 4 s, at a key of 1) makes the next open wait,
    /// and neither the table nor the wait overflows the clock; a gap of zero then lifts the pace. Source of truth:
    /// `Duration::MAX` and the time that the paused tokio clock moved.
    #[tokio::test(start_paused = true)]
    async fn pace_huge_gap_waits_without_overflow() {
        let day = Duration::from_secs(crate::common::DAY);
        let table = Table::new(Arc::new(TokioClock::default()), &NetMetrics::default());
        table.pace(Duration::MAX);
        // An open after the start of the clock: its instant and the gap pass `Duration::MAX` together.
        tokio::time::advance(SECOND).await;
        assert_eq!(table.try_open(ip(1)), Ok(()));
        assert_eq!(table.try_open(ip(2)), Err(Duration::MAX - SECOND));
        assert!(
            tokio::time::timeout(day, table.open(&relay(0, 0), ip(2), Kind::Other))
                .await
                .is_err()
        );
        assert_eq!(table.try_open(ip(2)), Err(Duration::MAX - SECOND - day));
        table.pace(Duration::ZERO);
        assert_eq!(table.try_open(ip(2)), Ok(()));
    }

    #[tokio::test]
    async fn forty_relays_on_one_address() {
        const RELAYS: usize = 40;
        let net = bigbrotr_replay::Server::spawn(bigbrotr_replay::Config {
            corpus: Vec::new(),
            relays: RELAYS,
            rate: bigbrotr_replay::Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap();
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        let resolver = Arc::new(At(LOOPBACK));
        let mut dials = JoinSet::new();
        // The second `n` of the fake clock starts at `marks[n]` of the tokio clock, which the server stamps with.
        let mut marks = vec![Instant::now()];
        for n in 0..RELAYS {
            let url = canonical(&format!("ws://relay{n}.test:{}", net.addr(n).port())).unwrap();
            let (table, resolver) = (table.clone(), resolver.clone());
            dials.spawn(async move {
                // The WebSocket message limit at the start value of `max_event_size`.
                let limits = 513 * 1024;
                let got = dial(
                    &url,
                    &Guard::default(),
                    &*resolver,
                    &table,
                    Kind::Live,
                    limits,
                )
                .await;
                (n, got)
            });
        }
        let mut open: Vec<(usize, Socket)> = Vec::new();
        let mut revisit = Vec::new();
        // Each second of the fake clock lets 4 opens through; the clock moves only when those 4 have their socket.
        for second in 1..=LIVE_SOCKETS / OPENS_PER_SECOND {
            while open.len() < second * OPENS_PER_SECOND || revisit.len() < RELAYS - LIVE_SOCKETS {
                match dials.join_next().await.unwrap().unwrap() {
                    (n, Ok(dialed)) => open.push((n, dialed.socket)),
                    (n, Err(failed)) if failed.reason == DialError::Revisit => revisit.push(n),
                    (n, Err(e)) => panic!("relay {n}: {e}"),
                }
            }
            marks.push(Instant::now());
            clock.advance(SECOND);
        }
        assert!(dials.join_next().await.is_none());
        assert_eq!(open.len(), LIVE_SOCKETS);
        assert_eq!(revisit.len(), RELAYS - LIVE_SOCKETS);
        assert_eq!(DialError::Revisit.to_string(), "revisit");
        // What the server saw: one upgrade per relay with a socket, none for a relay in `revisit`, 4 a second.
        let mut upgrades = Vec::new();
        for n in 0..RELAYS {
            let seen = net.counters(n).upgrades;
            let want = usize::from(open.iter().any(|(m, _)| *m == n));
            assert_eq!(seen.len(), want, "relay {n}");
            upgrades.extend(seen);
        }
        assert_eq!(upgrades.len(), LIVE_SOCKETS);
        for pair in marks.windows(2) {
            let in_second = upgrades
                .iter()
                .filter(|at| **at >= pair[0] && **at < pair[1])
                .count();
            assert_eq!(in_second, OPENS_PER_SECOND);
        }
        // A socket that closes gives its place to a relay in `revisit`.
        let (_, socket) = open.pop().unwrap();
        drop(socket);
        let n = revisit[0];
        let url = canonical(&format!("ws://relay{n}.test:{}", net.addr(n).port())).unwrap();
        // The WebSocket message limit at the start value of `max_event_size`.
        let limits = 513 * 1024;
        let socket = dial(
            &url,
            &Guard::default(),
            &At(LOOPBACK),
            &table,
            Kind::Live,
            limits,
        )
        .await;
        assert!(socket.is_ok(), "{:?}", socket.err());
        assert_eq!(net.counters(n).upgrades.len(), 1);
    }

    #[tokio::test]
    async fn paused_host_holds_no_place() {
        let net = bigbrotr_replay::Server::spawn(bigbrotr_replay::Config {
            corpus: Vec::new(),
            relays: 1,
            rate: bigbrotr_replay::Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap();
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        let url = canonical(&format!("ws://relay0.test:{}", net.addr(0).port())).unwrap();
        table.pause(
            &url,
            Pause {
                until_ms: UNIX0_MS + 120_000,
                wait_s: 120,
            },
        );
        let dialling = {
            let table = table.clone();
            tokio::spawn(async move {
                // The WebSocket message limit at the start value of `max_event_size`.
                let limits = 513 * 1024;
                dial(
                    &url,
                    &Guard::default(),
                    &At(LOOPBACK),
                    &table,
                    Kind::Live,
                    limits,
                )
                .await
            })
        };
        // On this one-thread runtime each yield runs the dial once more: it reaches its wait for the pause.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        // Waiting for the pause, the dial holds none of the 32 live places of the address and counts nothing.
        let places: Vec<_> = (0..LIVE_SOCKETS)
            .map_while(|_| table.socket(IpAddr::V4(Ipv4Addr::LOCALHOST), Kind::Live))
            .collect();
        assert_eq!(places.len(), LIVE_SOCKETS);
        drop(places);
        assert_eq!(metrics.connections_opened.get(), 0);
        assert!(net.counters(0).upgrades.is_empty());
        clock.advance(Duration::from_secs(120));
        let socket = dialling.await.unwrap();
        assert!(socket.is_ok(), "{:?}", socket.err());
        assert_eq!(metrics.connections_opened.get(), 1);
        assert_eq!(net.counters(0).upgrades.len(), 1);
    }

    #[tokio::test]
    async fn relay_at_its_ceiling_keeps_no_host_place() {
        // Relay r1 took its 12 and the host 59 of 60. The live dial of r1 waits on its own relay, not on the host, so
        // the last connection of the host goes to another relay of the host.
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        for _ in 0..CONNECTIONS_PER_RELAY {
            table.try_admit(&relay(1, 0), &at(0), Kind::Live).unwrap();
        }
        for n in 2..CONNECTIONS_PER_HOST - CONNECTIONS_PER_RELAY + 1 {
            table.try_admit(&relay(n, 0), &at(0), Kind::Live).unwrap();
        }
        assert_eq!(metrics.connections_opened.get(), 59);
        let waiting = {
            let table = table.clone();
            tokio::spawn(async move {
                table
                    .admit(&relay(1, 0), &at(0), Kind::Live)
                    .await
                    .unwrap()
                    .len()
            })
        };
        // On this one-thread runtime each yield runs the waiting task once: it is in its wait.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            table
                .try_admit(&relay(100, 0), &at(0), Kind::Other)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(metrics.connections_opened.get(), 60);
        assert!(!waiting.is_finished());
        // After 5 min the relay and the host have room again: the live dial gets its place.
        clock.advance(5 * MINUTE);
        assert_eq!(waiting.await.unwrap(), 1);
        assert_eq!(metrics.connections_opened.get(), 61);
    }

    #[tokio::test]
    async fn host_at_its_ceiling_leaves_the_address() {
        // Host a.test took its 60 connections, and 12 history and 32 live dials of it wait. They hold no
        // place on 127.0.0.1, so host b.test on the same address gets a live and a history socket at once.
        let net = bigbrotr_replay::Server::spawn(bigbrotr_replay::Config {
            corpus: Vec::new(),
            relays: 1,
            rate: bigbrotr_replay::Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap();
        let port = net.addr(0).port();
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        let on_a = |n: usize| canonical(&format!("ws://a.test:{port}/r{n}")).unwrap();
        let loopback = [SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)];
        for n in 0..CONNECTIONS_PER_HOST {
            table.try_admit(&on_a(n), &loopback, Kind::Live).unwrap();
        }
        // The WebSocket message limit at the start value of `max_event_size`.
        let limits = 513 * 1024;
        let mut waiting = JoinSet::new();
        let kinds = [(OTHER_SOCKETS, Kind::Other), (LIVE_SOCKETS, Kind::Live)];
        for (n, kind) in kinds
            .into_iter()
            .flat_map(|(cap, kind)| (0..cap).map(move |_| kind))
            .enumerate()
        {
            let (table, url) = (table.clone(), on_a(100 + n));
            waiting.spawn(async move {
                dial(&url, &Guard::default(), &At(LOOPBACK), &table, kind, limits)
                    .await
                    .map(drop)
            });
        }
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        let on_b = canonical(&format!("ws://b.test:{port}")).unwrap();
        let mut sockets = Vec::new();
        for kind in [Kind::Live, Kind::Other] {
            let got = dial(
                &on_b,
                &Guard::default(),
                &At(LOOPBACK),
                &table,
                kind,
                limits,
            )
            .await;
            sockets.push(got.unwrap_or_else(|e| panic!("{kind:?}: {e}")));
        }
        assert_eq!(net.counters(0).upgrades.len(), 2);
        assert_eq!(metrics.connections_opened.get(), 62);
        assert!(
            waiting.try_join_next().is_none(),
            "a dial of a.test went past its host"
        );
    }

    /// One dial of `kind` to `url` on loopback, through the guard of the tests and the table: its error, if any.
    async fn dial_with(
        url: &RelayUrl,
        guard: &Guard,
        resolver: &impl Resolve,
        table: &Table,
        kind: Kind,
    ) -> Option<DialError> {
        // The WebSocket message limit at the start value of `max_event_size`.
        let limits = 513 * 1024;
        dial(url, guard, resolver, table, kind, limits)
            .await
            .err()
            .map(|failed| failed.reason)
    }

    /// A resolver whose every lookup gets NXDOMAIN.
    struct Nowhere;

    impl Resolve for Nowhere {
        async fn lookup(&self, _host: &str) -> Result<Vec<IpAddr>, Dns> {
            Err(Dns::NoName)
        }
    }

    /// The budgets refill (docs/spec/collect.md#limits): the role read that the other roles took 10 connections of relay R
    /// and 55 of its host just now. The table admits 2 more dials to R and 5 to the host; then the next dial to R waits
    /// 5 min, to the millisecond, and the next to the host 1 min, and an hour later R has its 12 again and the host its
    /// 60. Source of truth: the start values of the spec, by hand (12 - 10 = 2, 60 - 55 = 5). The tokio clock, paused,
    /// moves only the hang guard.
    #[tokio::test(start_paused = true)]
    async fn shared_budget_refills() {
        const MS: Duration = Duration::from_millis(1);
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        let r = relay(0, 0);
        let (of_relay, of_host) = (Some(5 * MINUTE), Some(MINUTE));
        told(&table, &clock, &r, 10, 55);
        let dial = |url: &RelayUrl, kind| table.try_admit(url, &at(0), kind).map(|s| s.len());
        for _ in 0..2 {
            assert_eq!(dial(&r, Kind::Other), Ok(1));
        }
        assert_eq!(dial(&r, Kind::Live), Err(of_relay));
        for n in 1..=3 {
            assert_eq!(dial(&relay(n, 0), Kind::Live), Ok(1));
        }
        assert_eq!(dial(&relay(4, 0), Kind::Live), Err(of_host));
        // Only the host of R is spent.
        assert_eq!(dial(&relay(0, 1), Kind::Other), Ok(1));
        assert_eq!(metrics.connections_opened.get(), 6);

        let waiting = {
            let (table, r) = (table.clone(), r.clone());
            tokio::spawn(async move { table.admit(&r, &at(0), Kind::Other).await.unwrap().len() })
        };
        // On this one-thread runtime each yield runs the waiting task once.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        clock.advance(5 * MINUTE - MS);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(!waiting.is_finished(), "a dial before one is back");
        clock.advance(MS);
        let woke = tokio::time::timeout(HOUR, waiting).await;
        assert_eq!(woke.unwrap().unwrap(), 1, "one that is back woke no dial");

        clock.advance(HOUR);
        for _ in 0..CONNECTIONS_PER_RELAY {
            assert_eq!(dial(&r, Kind::Other), Ok(1));
        }
        assert_eq!(dial(&r, Kind::Other), Err(of_relay));
        for n in 1..=CONNECTIONS_PER_HOST - CONNECTIONS_PER_RELAY {
            assert_eq!(dial(&relay(n, 0), Kind::Live), Ok(1));
        }
        assert_eq!(dial(&relay(100, 0), Kind::Live), Err(of_host));
        assert_eq!(metrics.connections_opened.get(), 7 + 60);
    }

    /// Hostile readings of the budgets: a time far away (a row of a clock that stepped back, or written wrong) lets one
    /// connection go and then holds the relay for 5 min, never longer, with no overflow; a time long past is a whole
    /// budget. Race: a sooner reading wakes a dial that waits, with the clock held; and what the role has not written yet
    /// counts beside what it read, until it is `written`. Source of truth: the start values of the spec, by hand. The
    /// tokio clock, paused, moves only the hang guard.
    #[tokio::test(start_paused = true)]
    async fn told_of_any_time() {
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        let mut changes = table.new_connections();
        let r = relay(0, 0);
        let dial = || table.try_admit(&r, &at(0), Kind::Other).map(|s| s.len());
        let wait = Err(Some(5 * MINUTE));
        table.told(&r, i64::MAX, i64::MAX);
        assert_eq!((dial(), dial()), (Ok(1), wait));

        let waiting = {
            let (table, r) = (table.clone(), r.clone());
            tokio::spawn(async move {
                let slots = table.admit(&r, &at(0), Kind::Other).await.unwrap();
                slots.iter().for_each(|(_, slot)| slot.reached());
                slots.len()
            })
        };
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(!waiting.is_finished());
        table.written(&changes.try_recv().unwrap());
        told(&table, &clock, &r, CONNECTIONS_PER_RELAY - 1, 0);
        let woke = tokio::time::timeout(HOUR, waiting).await;
        assert_eq!(woke.unwrap().unwrap(), 1, "the sooner reading woke no dial");
        assert_eq!(clock.now(), Duration::ZERO);
        assert_eq!(dial(), wait);

        // The connection of the woken dial is not written: a reading without it holds one less.
        told(&table, &clock, &r, CONNECTIONS_PER_RELAY - 2, 0);
        assert_eq!((dial(), dial()), (Ok(1), wait));
        while let Ok(new) = changes.try_recv() {
            table.written(&new);
        }
        table.told(&r, i64::MIN, i64::MIN);
        for _ in 0..CONNECTIONS_PER_RELAY {
            assert_eq!(dial(), Ok(1));
        }
        assert_eq!(dial(), wait);
    }

    /// Race: threads that dial one relay at the same instant, with 10 of its 12 connections read for the other roles, get
    /// 2 dials through; threads on 16 relays of a host with 55 of its 60 read get 5: each check and its count are one
    /// step. Source of truth: the count of the answers `Ok`, and the budget by hand.
    #[test]
    fn shared_budget_one_count_across_threads() {
        const THREADS: usize = 16;
        for round in 0..50 {
            let clock = FakeClock::new();
            let (table, _) = table(&clock);
            told(&table, &clock, &relay(0, 0), 10, 0);
            told(&table, &clock, &relay(0, 1), 0, 55);
            let start = Barrier::new(2 * THREADS);
            let (one, host) = (AtomicUsize::new(0), AtomicUsize::new(0));
            std::thread::scope(|s| {
                for t in 0..THREADS {
                    let addr = at(u8::try_from(t).unwrap());
                    for (relay, admitted) in [(relay(0, 0), &one), (relay(t + 1, 1), &host)] {
                        let (table, start) = (&table, &start);
                        s.spawn(move || {
                            start.wait();
                            if table.try_admit(&relay, &addr, Kind::Other).is_ok() {
                                admitted.fetch_add(1, Ordering::SeqCst);
                            }
                        });
                    }
                }
            });
            assert_eq!(
                (one.into_inner(), host.into_inner()),
                (2, 5),
                "round {round}"
            );
        }
    }

    /// Restricted clock: the wall clock steps back after the relay took its 12. By 2 s, the next one is 5 min away as
    /// before; by 2 h, one goes at once and the next is 5 min away: the relay does not wait until the clock is where it
    /// was. Source of truth: the steps, by hand.
    #[test]
    fn step_back_holds_no_relay() {
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        let r = relay(0, 0);
        let dial = || table.try_admit(&r, &at(0), Kind::Other).map(|s| s.len());
        let wait = Err(Some(5 * MINUTE));
        for _ in 0..CONNECTIONS_PER_RELAY {
            assert_eq!(dial(), Ok(1));
        }
        clock.step(-2_000);
        assert_eq!(dial(), wait);
        clock.step(-7_200_000);
        assert_eq!((dial(), dial()), (Ok(1), wait));
        clock.advance(5 * MINUTE);
        assert_eq!((dial(), dial()), (Ok(1), wait));
    }

    /// Each dial that the table lets through goes once to `new_connections`, with its relay and time: a live and a history
    /// dial that open their socket, and one that waited for a connection, with the time it went. One that finds no TCP
    /// (nothing listens on its port) goes there and comes back, so a relay that is down costs nothing of the budget: 20
    /// dials in 20 s go. A dial that ends before the table counts it gives none: the dial guard refused its address, its
    /// lookup failed, the pause of its host runs, its address has no live place. Restricted: a dropped receiver takes
    /// nothing more, the table still counts, and a new receiver gets the next. Source of truth: the upgrades that the
    /// replay relay counts, the test's clock, and the dials of the test.
    #[tokio::test]
    async fn new_connections_reported() {
        let net = bigbrotr_replay::Server::spawn(bigbrotr_replay::Config {
            corpus: Vec::new(),
            relays: 1,
            rate: bigbrotr_replay::Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        })
        .await
        .unwrap();
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        let mut counted = table.new_connections();
        let port = net.addr(0).port();
        let url = |name: &str, port: u16| canonical(&format!("ws://{name}:{port}")).unwrap();
        let tests = Guard::default();
        let open = url("open.test", port);
        for kind in [Kind::Live, Kind::Other] {
            assert_eq!(
                dial_with(&open, &tests, &At(LOOPBACK), &table, kind).await,
                None
            );
            assert_eq!(
                counted.try_recv().unwrap(),
                NewConnection {
                    relay: open.clone(),
                    at_ms: UNIX0_MS,
                    back: false
                }
            );
        }
        assert_eq!(net.counters(0).upgrades.len(), 2);
        let closed = std::net::TcpListener::bind((LOOPBACK, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let refused = url("closed.test", closed);
        for n in 0..20 {
            assert_eq!(
                dial_with(&refused, &tests, &At(LOOPBACK), &table, Kind::Other).await,
                Some(DialError::PortClosed),
                "dial {n}"
            );
            for back in [false, true] {
                let new = counted.try_recv().unwrap();
                assert_eq!((&new.relay, new.back), (&refused, back));
            }
            // An address opens 4 in any second.
            clock.advance(SECOND);
        }
        let now_ms = UNIX0_MS + 20_000;

        let pause = Pause {
            until_ms: now_ms + 60_000,
            wait_s: 60,
        };
        table.pause(&url("paused.test", port), pause);
        let places: Vec<_> = (0..LIVE_SOCKETS)
            .map_while(|_| table.socket(LOOPBACK, Kind::Live))
            .collect();
        assert_eq!(places.len(), LIVE_SOCKETS);
        let ended = [
            dial_with(
                &url("blocked.test", port),
                &Guard::strict(),
                &At(LOOPBACK),
                &table,
                Kind::Other,
            )
            .await,
            dial_with(
                &url("unknown.test", port),
                &tests,
                &Nowhere,
                &table,
                Kind::Other,
            )
            .await,
            dial_with(
                &url("paused.test", port),
                &tests,
                &At(LOOPBACK),
                &table,
                Kind::Other,
            )
            .await,
            dial_with(
                &url("full.test", port),
                &tests,
                &At(LOOPBACK),
                &table,
                Kind::Live,
            )
            .await,
        ];
        drop(places);
        assert!(
            matches!(ended[0], Some(DialError::Blocked { .. })),
            "{ended:?}"
        );
        assert_eq!(
            ended[1..],
            [
                Some(DialError::Dns(Dns::NoName)),
                Some(DialError::Paused(pause)),
                Some(DialError::Revisit)
            ]
        );
        assert!(
            counted.try_recv().is_err(),
            "a dial that the table did not count"
        );
        assert_eq!(metrics.connections_opened.get(), 22);
        assert_eq!(net.counters(0).upgrades.len(), 2);

        let late = url("late.test", port);
        told(&table, &clock, &late, CONNECTIONS_PER_RELAY, 0);
        let waiting = {
            let (table, late) = (table.clone(), late.clone());
            tokio::spawn(async move {
                dial_with(&late, &Guard::default(), &At(LOOPBACK), &table, Kind::Other).await
            })
        };
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(counted.try_recv().is_err());
        clock.advance(5 * MINUTE);
        assert_eq!(waiting.await.unwrap(), None);
        assert_eq!(
            counted.try_recv().unwrap(),
            NewConnection {
                relay: late,
                at_ms: now_ms + 300_000,
                back: false
            }
        );

        drop(counted);
        assert_eq!(
            dial_with(&open, &tests, &At(LOOPBACK), &table, Kind::Other).await,
            None
        );
        let mut again = table.new_connections();
        assert_eq!(
            dial_with(&open, &tests, &At(LOOPBACK), &table, Kind::Other).await,
            None
        );
        assert_eq!(again.try_recv().unwrap().relay, open);
        assert!(again.try_recv().is_err());
        assert_eq!(metrics.connections_opened.get(), 25);
        assert_eq!(net.counters(0).upgrades.len(), 5);
    }

    /// The refusals of one host, by the rules of docs/spec/collect.md#backoff: a refusal pauses the host for the
    /// larger of 60 s and the relay's own value and halves its request rate; a refusal while the pause runs answers
    /// a request sent before it, so it doubles nothing and halves nothing (two sessions refused in one instant make
    /// one refusal) and lengthens the pause only to its own value; the first refusal at or after the pause end
    /// doubles the pause and halves the rate again. Source of truth: the start values of that section, by hand.
    #[test]
    fn refusals_of_one_pause() {
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        let (r, other) = (relay(0, 0), relay(1, 0));
        let at = |s: i64| UNIX0_MS + s * 1000;

        // Two relays of the host refused in the same instant: one pause of 60 s, the rate halved once.
        let first = table.refused(&r, Refusal::Http(429), None, 0);
        let second = table.refused(&other, Refusal::ClosedRateLimited, None, 0);
        assert_eq!(
            first,
            Pause {
                until_ms: at(60),
                wait_s: 60
            }
        );
        assert_eq!(second, first);
        assert_eq!(table.pace_of(&r), REQUESTS_PER_MINUTE / 2);
        // A relay's own value during the pause lengthens it to that value, from now; the wait of the run stays.
        clock.advance(Duration::from_secs(30));
        let longer = table.refused(&other, Refusal::Http(503), Some(90), 0);
        assert_eq!(
            longer,
            Pause {
                until_ms: at(120),
                wait_s: 60
            }
        );
        assert_eq!(
            table.refused(&r, Refusal::Notice(RateWord::Rate), None, 0),
            longer
        );
        assert_eq!(table.paused(&other), Some(longer));
        assert_eq!(table.pace_of(&r), REQUESTS_PER_MINUTE / 2);

        // One millisecond before the end the pause still runs; at the end the next refusal doubles it.
        clock.advance(Duration::from_millis(89_999));
        assert_eq!(table.refused(&r, Refusal::Http(403), None, 0), longer);
        clock.advance(Duration::from_millis(1));
        assert_eq!(table.paused(&r), None);
        let doubled = table.refused(&r, Refusal::Http(403), None, 0);
        assert_eq!(
            doubled,
            Pause {
                until_ms: at(240),
                wait_s: 120
            }
        );
        assert_eq!(table.pace_of(&r), REQUESTS_PER_MINUTE / 4);

        // Every refused answer counts, by its answer; the host counts once in the paused hosts.
        let count = |answer: &str| {
            metrics
                .refused
                .get_or_create(&AnswerLabel {
                    answer: answer.to_owned(),
                })
                .get()
        };
        let counts: Vec<u64> = ["429", "403", "503", "rate-limited", "notice_rate"]
            .into_iter()
            .map(count)
            .collect();
        assert_eq!(counts, [1, 2, 1, 1, 1]);
        assert_eq!(metrics.hosts_paused.get(), 1);
    }

    /// A relay that answers between its refusals to keep its rate: the answer leaves a pause that runs as it is, and
    /// the run of refusals goes on until the host has been quiet for the wait of its last pause, to the millisecond;
    /// then the next refusal starts at the first wait. A host that answered nothing since its pause began goes on
    /// with its run, however long ago that was. The halved rate does not come back by an answer, only by its rise of
    /// 1 a minute every 10 min. Source of truth: docs/spec/collect.md#backoff and #limits, by hand.
    #[test]
    fn answer_between_refusals() {
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        let r = relay(0, 0);
        let refused = |own_s| table.refused(&r, Refusal::Http(429), own_s, 0).wait_s;
        assert_eq!(refused(None), 60);
        let pause = table.paused(&r);
        table.on_success(&r);
        assert_eq!(table.paused(&r), pause);
        clock.advance(MINUTE);
        assert_eq!(refused(None), 120, "at the end of the pause");
        assert_eq!(table.pace_of(&r), REQUESTS_PER_MINUTE / 4);

        // The pause of 120 s, then its quiet time less 1 ms.
        clock.advance(2 * MINUTE);
        table.on_success(&r);
        clock.advance(2 * MINUTE - Duration::from_millis(1));
        assert_eq!(refused(None), 240);
        // A refusal in the pause makes it longer, to 300 s here; it takes no answer back.
        table.on_success(&r);
        clock.advance(2 * MINUTE);
        assert_eq!(refused(Some(180)), 240);
        clock.advance(3 * MINUTE + 4 * MINUTE);
        assert_eq!(refused(None), 60, "240 s after the longer pause");
        // No answer since that pause began: a refusal in a row, also a day later.
        clock.advance(24 * HOUR);
        assert_eq!(refused(None), 120);
    }

    /// The pause that another role wrote with a longer wait raises the wait of the run: an answer of before it ends
    /// nothing, and the next refusal doubles that wait. Source of truth: docs/spec/collect.md#backoff, by hand.
    #[test]
    fn pause_of_another_role_goes_on_with_its_run() {
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        let r = relay(0, 0);
        table.on_success(&r);
        let pause = Pause {
            until_ms: UNIX0_MS + 1_000,
            wait_s: 480,
        };
        table.pause(&r, pause);
        clock.advance(Duration::from_secs(1 + 480));
        assert_eq!(table.refused(&r, Refusal::Http(429), None, 0).wait_s, 960);
    }

    /// The census counts a run of its own, so its first refusal writes 60 s while collect is at 3,840 s: the wait of
    /// the run stays, though a request succeeded and half an hour was quiet before that refusal. Once the run ended by
    /// its quiet time, a pause of 60 s starts the new one. Source of truth: docs/spec/collect.md#backoff, by hand.
    #[test]
    fn shorter_pause_of_another_role_keeps_the_run() {
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        let r = relay(0, 0);
        let secs = Duration::from_secs;
        let refused = || {
            let wait_s = table.refused(&r, Refusal::Http(429), None, 0).wait_s;
            clock.advance(secs(u64::from(wait_s)));
            wait_s
        };
        // The first refusal of the census now, to its end.
        let census = || {
            let until_ms = clock.unix_ms() + 60_000;
            table.pause(
                &r,
                Pause {
                    until_ms,
                    wait_s: 60,
                },
            );
            assert_eq!(table.paused(&r).unwrap().until_ms, until_ms);
            clock.advance(secs(60));
        };
        let waits: Vec<u32> = (0..7).map(|_| refused()).collect();
        assert_eq!(waits, [60, 120, 240, 480, 960, 1_920, 3_840]);
        table.on_success(&r);
        clock.advance(secs(1_800));
        census();
        assert_eq!(refused(), 7_680);

        table.on_success(&r);
        clock.advance(secs(7_680));
        census();
        assert_eq!(refused(), 120);
    }

    /// The end of the 403 rule: the run of refusals ends at once, with no quiet time, in its pause of 24 h and after
    /// it, and the next refusal of the host waits 60 s. A request that waited for its host goes on, and the host leaves
    /// the paused hosts once. Source of truth: docs/spec/collect.md#backoff, rule 7 ("ends the run of refusals of the
    /// host ... with no quiet time (the one exception)"), by hand.
    #[test]
    fn a_run_ends_at_once() {
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        let r = relay(0, 0);
        let day = || Pause {
            until_ms: clock.unix_ms() + 86_400_000,
            wait_s: 86_400,
        };
        let refused = || table.refused(&r, Refusal::Http(429), None, 0).wait_s;
        table.pause(&r, day());
        assert!(table.try_request(&r).is_err());
        table.end_refusals(&r);
        assert_eq!(table.paused(&r), None);
        assert_eq!(metrics.hosts_paused.get(), 0);
        assert!(table.try_request(&r).is_ok());
        assert_eq!(refused(), 60);
        assert_eq!(metrics.hosts_paused.get(), 1);

        // The pause of 24 h ran out before the answer that ends the rule.
        table.pause(&r, day());
        clock.advance(24 * HOUR);
        table.end_refusals(&r);
        assert_eq!(metrics.hosts_paused.get(), 0);
        assert_eq!(refused(), 60);
        // A host with no refusal has nothing to end.
        table.end_refusals(&relay(0, 1));
        assert_eq!(metrics.hosts_paused.get(), 1);
    }

    /// `bb_net_hosts_paused` counts the hosts whose pause runs: a host leaves it at the first call of the table at
    /// or after its end, and a pause that a refusal made longer keeps it in until the longer end.
    #[test]
    fn paused_hosts_gauge() {
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        let (a, b) = (relay(0, 0), relay(0, 1));
        table.refused(&a, Refusal::Http(429), None, 0);
        table.refused(&b, Refusal::Http(429), Some(300), 0);
        assert_eq!(metrics.hosts_paused.get(), 2);
        clock.advance(MINUTE);
        assert!(table.try_request(&relay(0, 2)).is_ok());
        assert_eq!(metrics.hosts_paused.get(), 1);
        // Lengthened to 600 s from 60 s: still in at 300 s, out at 660 s.
        table.refused(&b, Refusal::Http(429), Some(600), 0);
        clock.advance(Duration::from_secs(240));
        assert!(table.paused(&a).is_none());
        assert_eq!(metrics.hosts_paused.get(), 1);
        clock.advance(Duration::from_secs(360));
        assert!(table.paused(&b).is_none());
        assert_eq!(metrics.hosts_paused.get(), 0);
        // A pause set that has already ended never counts.
        table.pause(
            &a,
            Pause {
                until_ms: UNIX0_MS,
                wait_s: 60,
            },
        );
        assert_eq!(metrics.hosts_paused.get(), 0);
    }

    /// A request that waits for the ceiling of its host while a refusal pauses the host cannot go out: `request`
    /// ends with the pause, not after it (docs/spec/collect.md#backoff, rule 3).
    #[tokio::test]
    async fn pause_ends_a_waiting_request() {
        let clock = FakeClock::new();
        let (table, _) = table(&clock);
        let r = relay(0, 0);
        for _ in 0..REQUESTS_PER_MINUTE {
            let _slot = table.try_request(&r).unwrap();
        }
        let waiting = tokio::spawn({
            let (table, r) = (table.clone(), r.clone());
            async move { table.request(&r).await.err() }
        });
        tokio::task::yield_now().await;
        // The ceiling has room again at 60 s; the pause runs from 10 s to 70 s.
        clock.advance(Duration::from_secs(10));
        let pause = table.refused(&relay(1, 0), Refusal::Http(429), None, 0);
        clock.advance(Duration::from_secs(50));
        assert_eq!(waiting.await.unwrap(), Some(pause));
        assert!(table.request(&r).await.is_err());
    }

    /// A connection that is not live and waits for a place of its address, or for a new connection of
    /// its relay, ends with the pause of its host when the pause begins, with the clock where it was: not at the end
    /// of the pause, and not when a place or a connection comes back. So does a request that waits for the ceiling of its
    /// host. One that meets a pause that runs ends at once, with no place and no count. A live connection waits for
    /// the end (`paused_host_holds_no_place`). Source of truth: docs/spec/collect.md#backoff, rule 3 (a request
    /// cannot go out in the pause), and the counters of the table. The tokio clock, paused, moves only the hang guard.
    #[tokio::test(start_paused = true)]
    async fn pause_ends_a_waiting_dial() {
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        let (r, by_place, by_hour) = (relay(0, 0), relay(1, 0), relay(2, 0));
        let places: Vec<SocketSlot> = (0..OTHER_SOCKETS)
            .map(|_| table.socket(ip(0), Kind::Other).unwrap())
            .collect();
        for _ in 0..CONNECTIONS_PER_RELAY {
            drop(table.try_admit(&by_hour, &at(1), Kind::Other).unwrap());
        }
        for _ in 0..REQUESTS_PER_MINUTE {
            let _slot = table.try_request(&r).unwrap();
        }
        let opened = metrics.connections_opened.get();
        let mut waiting = JoinSet::new();
        for (relay, addr) in [(by_place, at(0)), (by_hour, at(1))] {
            let table = table.clone();
            waiting.spawn(async move { table.admit(&relay, &addr, Kind::Other).await.err() });
        }
        let request = tokio::spawn({
            let (table, r) = (table.clone(), r.clone());
            async move { table.request(&r).await.err() }
        });
        // On this one-thread runtime each yield runs every waiting task once: all three are in their waits.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(waiting.len(), 2);
        assert!(waiting.try_join_next().is_none() && !request.is_finished());
        let pause = table.refused(&r, Refusal::Http(429), None, 0);
        let ended = async {
            let first = waiting.join_next().await.unwrap().unwrap();
            let second = waiting.join_next().await.unwrap().unwrap();
            [first, second, request.await.unwrap()]
        };
        let ended = tokio::time::timeout(HOUR, ended).await;
        assert_eq!(
            ended.unwrap(),
            [Some(pause); 3],
            "a wait outlived the pause"
        );
        assert_eq!(
            table.admit(&r, &at(2), Kind::Other).await.err(),
            Some(pause)
        );
        assert_eq!(clock.now(), Duration::ZERO);
        assert_eq!(metrics.connections_opened.get(), opened);
        // The places of the address are as the test holds them: the dials took none.
        assert!(table.socket(ip(0), Kind::Other).is_none());
        drop(places);
    }

    /// Property: a table with the part of the census gives 4 `Kind::Other` places on an address outside the CDN ranges
    /// (a dial beyond waits for a returned place), no cap on a CDN address, and still 32 live places; and 2
    /// requests to a host in any minute, the third one minute after the first, each host its own 2. A refusal pauses
    /// the host and halves nothing: after the pause, 2 requests at once. Restricted: a lower part while 6 places are
    /// held gives no place until 3 are held. Race: a dial that waits for a place gets one when the part is raised,
    /// with no place returned. Source of truth: the census column of docs/spec/collect.md#limits (other sockets 4,
    /// requests 2 a minute, "—" after a refusal, CDN addresses exempt), docs/spec/census.md#pace rules 3 and 4 (a
    /// refusal pauses the host); the counts worked out by hand.
    #[tokio::test]
    async fn census_part() {
        let clock = FakeClock::new();
        let table = Table::with_cdn(clock.clone(), &NetMetrics::default(), test_ranges());
        table.part(Part::CENSUS);
        let cdn: IpAddr = "104.16.0.1".parse().unwrap();
        let mut held: Vec<SocketSlot> = (0..4)
            .map(|_| table.socket(ip(0), Kind::Other).unwrap())
            .collect();
        assert!(table.socket(ip(0), Kind::Other).is_none());
        assert_eq!(
            table
                .try_admit(&relay(0, 0), &at(0), Kind::Other)
                .unwrap_err(),
            None,
            "a check beyond the 4 waits for a place"
        );
        for _ in 0..OTHER_SOCKETS + 1 {
            held.push(table.socket(cdn, Kind::Other).unwrap());
        }
        for _ in 0..LIVE_SOCKETS {
            held.push(table.socket(ip(0), Kind::Live).unwrap());
        }
        assert!(table.socket(ip(0), Kind::Live).is_none());
        held.clear();

        let (r, same_host, elsewhere) = (relay(0, 0), relay(1, 0), relay(0, 1));
        let _first = table.try_request(&r).unwrap();
        clock.advance(SECOND);
        let _second = table.try_request(&same_host).unwrap();
        clock.advance(SECOND);
        assert_eq!(table.try_request(&r).unwrap_err(), MINUTE - 2 * SECOND);
        for _ in 0..2 {
            let _slot = table.try_request(&elsewhere).unwrap();
        }
        clock.advance(MINUTE - 2 * SECOND);
        let _third = table.try_request(&r).unwrap();
        assert!(table.try_request(&r).is_err());

        // A refusal gives the census only the pause of its host: the ceiling stays 2, and when the pause has ended
        // both requests of the minute go out at once.
        let refuser = relay(0, 3);
        let pause = table.refused(&refuser, Refusal::Http(429), None, 0);
        table.on_refused(&refuser);
        assert_eq!(table.pace_of(&refuser), 2);
        let left = u64::try_from(pause.until_ms - clock.unix_ms()).unwrap();
        clock.advance(Duration::from_millis(left) + SECOND);
        assert_eq!(table.paused(&refuser), None);
        for _ in 0..2 {
            let _slot = table.try_request(&refuser).unwrap();
        }
        assert_eq!(table.try_request(&refuser).unwrap_err(), MINUTE);
        assert_eq!(table.pace_of(&refuser), 2);

        // A collect table lowered to the part of the census while it holds 6 places of an address.
        let lowered = Table::new(clock.clone(), &NetMetrics::default());
        let mut six: Vec<SocketSlot> = (0..6)
            .map(|_| lowered.socket(ip(1), Kind::Other).unwrap())
            .collect();
        lowered.part(Part::CENSUS);
        for left in [5, 4] {
            six.pop();
            assert!(lowered.socket(ip(1), Kind::Other).is_none(), "{left} held");
        }
        six.pop();
        let fourth = lowered.socket(ip(1), Kind::Other).unwrap();
        assert!(lowered.socket(ip(1), Kind::Other).is_none());

        // A dial that waits for a place on the full address gets one when the part goes back to collect's.
        let waiting = tokio::spawn({
            let lowered = lowered.clone();
            async move {
                lowered
                    .admit(&relay(2, 2), &at(1), Kind::Other)
                    .await
                    .unwrap()
                    .len()
            }
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(!waiting.is_finished());
        lowered.part(Part::default());
        assert_eq!(waiting.await.unwrap(), 1);
        drop((six, fourth));
    }

    /// Property: `request_room` waits for room under the ceiling of the host and takes none. With room it returns at
    /// once and counts no request; with the 2 of the census part taken in the minute it returns when the first leaves
    /// the minute, and the request after it gets that room; a pause of the host that begins during the wait ends it.
    /// Source of truth: the census column of docs/spec/collect.md#limits (2 a minute); docs/spec/collect.md#backoff,
    /// rule 3 (nothing goes out in the pause); the counts worked out by hand.
    #[tokio::test]
    async fn request_room_takes_nothing() {
        let clock = FakeClock::new();
        let (table, metrics) = table(&clock);
        table.part(Part::CENSUS);
        let r = relay(0, 0);
        table.request_room(&r).await;
        assert_eq!(metrics.requests.get(), 0);
        let _first = table.try_request(&r).unwrap();
        clock.advance(SECOND);
        let _second = table.try_request(&r).unwrap();
        let room = |table: &Table| {
            let (table, r) = (table.clone(), r.clone());
            tokio::spawn(async move { table.request_room(&r).await })
        };
        let waiting = room(&table);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        clock.advance(MINUTE - 2 * SECOND);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(
            !waiting.is_finished(),
            "room before the first left the minute"
        );
        clock.advance(SECOND);
        waiting.await.unwrap();
        assert_eq!(metrics.requests.get(), 2);
        let _third = table.try_request(&r).unwrap();

        let waiting = room(&table);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(!waiting.is_finished());
        let pause = table.refused(&relay(1, 0), Refusal::Http(429), None, 0);
        waiting.await.unwrap();
        assert_eq!(table.paused(&r), Some(pause));
        assert_eq!(clock.now(), MINUTE);
    }

    /// The ranges of the test file, in the form that `gates/seeds/` writes.
    fn test_ranges() -> CdnRanges {
        let text = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/cdn-ranges.txt"),
        )
        .unwrap();
        CdnRanges::parse(&text).unwrap()
    }

    /// Property: an address inside a range of the file has no socket cap of either kind and keeps the open rate of
    /// every address, 4 a second; an address outside has both caps; the provider of the range names the `cdn` field.
    /// Sources of truth: the ranges of tests/data/cdn-ranges.txt (104.16.0.0/13 is 104.16.0.0 to 104.23.255.255) and
    /// the table of docs/spec/collect.md#limits ("exempt from the socket caps, not from the open rate").
    #[test]
    fn cdn_exempt() {
        let clock = FakeClock::new();
        let table = Table::with_cdn(clock.clone(), &NetMetrics::default(), test_ranges());
        let cdn: IpAddr = "104.23.255.254".parse().unwrap();
        let outside: IpAddr = "104.24.0.1".parse().unwrap();
        assert_eq!(table.cdn(cdn), Some("cloudflare"));
        assert_eq!(
            table.cdn("::ffff:104.16.0.1".parse().unwrap()),
            Some("cloudflare")
        );
        assert_eq!(
            table.cdn("2606:4700::1".parse().unwrap()),
            Some("cloudflare")
        );
        assert_eq!(table.cdn(outside), None);
        assert_eq!(table.cdn("2606:4701::1".parse().unwrap()), None);

        let mut held = Vec::new();
        for kind in [Kind::Live, Kind::Other] {
            for _ in 0..3 * LIVE_SOCKETS {
                held.push(table.socket(cdn, kind).expect("a CDN address has no cap"));
            }
        }
        // A live dial to the CDN address still gets its place: no `revisit`.
        let relay = relay(0, 0);
        let places = table
            .try_admit(&relay, &[SocketAddr::new(cdn, 443)], Kind::Live)
            .unwrap();
        assert_eq!(places.len(), 1);
        for (kind, cap) in [(Kind::Live, LIVE_SOCKETS), (Kind::Other, OTHER_SOCKETS)] {
            for _ in 0..cap {
                held.push(table.socket(outside, kind).unwrap());
            }
            assert!(
                table.socket(outside, kind).is_none(),
                "{kind:?} past its cap"
            );
        }
        for ip in [cdn, outside] {
            for _ in 0..OPENS_PER_SECOND {
                table.try_open(ip).unwrap();
            }
            assert_eq!(table.try_open(ip), Err(SECOND), "{ip}");
        }
        clock.advance(SECOND);
        assert_eq!(table.try_open(cdn), Ok(()));
        // A table with no ranges caps every address.
        let plain = Table::with_cdn(clock.clone(), &NetMetrics::default(), CdnRanges::default());
        assert_eq!(plain.cdn(cdn), None);
    }

    /// Property: the parse refuses the whole file at its first bad line and names the line, counted from 1 with the
    /// comments and the blank lines; a line with no source is refused. Source of truth: the line form
    /// `<CIDR> <provider> <source URL>` of docs/spec/census.md#seeds, "Refresh".
    #[test]
    fn cdn_ranges_parse() {
        let head =
            "# date: 2026-12-17\n\n104.16.0.0/13 cloudflare https://www.cloudflare.com/ips-v4\n";
        let bad = [
            ("104.16.0.0/13 cloudflare", "no source"),
            ("104.16.0.0/13", "no provider"),
            (
                "104.16.0.0/13 cloudflare https://a.example/ips extra",
                "more than three fields",
            ),
            (
                "104.16.0.0/13 cloudflare http://a.example/ips",
                "the source is not an https URL",
            ),
            (
                "104.16.0.0 cloudflare https://a.example/ips",
                "not a CIDR range",
            ),
            (
                "104.16.0/13 cloudflare https://a.example/ips",
                "not an address",
            ),
            (
                "104.16.0.0/x cloudflare https://a.example/ips",
                "not a prefix length",
            ),
            (
                "104.16.0.0/33 cloudflare https://a.example/ips",
                "prefix length too long",
            ),
            (
                "2606:4700::/129 cloudflare https://a.example/ips",
                "prefix length too long",
            ),
            (
                "104.16.0.1/13 cloudflare https://a.example/ips",
                "host bits set",
            ),
            (
                "2606:4700::1/32 cloudflare https://a.example/ips",
                "host bits set",
            ),
        ];
        for (line, why) in bad {
            let got = CdnRanges::parse(&format!("{head}{line}\n# after\n"));
            assert_eq!(got, Err(CdnError { line: 4, why }), "{line}");
            assert_eq!(got.unwrap_err().to_string(), format!("line 4: {why}"));
        }
        // Only comments and blank lines: no range, every address capped.
        assert_eq!(
            CdnRanges::parse("# date: 2026-12-17\n\n"),
            Ok(CdnRanges::default())
        );
        assert_ne!(test_ranges(), CdnRanges::default());
    }
}
