//! What a relay, its host and its address get of one process (`addr::Table`), against a plain log of what the table let
//! through. No socket is here, and the clock moves only when a test moves it.

// clippy.toml allows these in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::refusal::Refusal;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::addr::{Clock, Kind, Reach, SocketSlot, Table, TokioClock, VISIT};
use bigbrotr_net::metrics::NetMetrics;
use futures_util::FutureExt;
use proptest::prelude::*;
use tokio::time::Instant;

/// A clock that moves only when the test moves it.
#[derive(Default)]
struct Hand(Mutex<Duration>);

impl Clock for Hand {
    fn now(&self) -> Duration {
        *self.0.lock().unwrap()
    }

    fn unix_ms(&self) -> i64 {
        1_796_083_200_000 + i64::try_from(self.now().as_millis()).unwrap()
    }

    fn sleep(&self, _: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(std::future::pending())
    }
}

impl Hand {
    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap() += by;
    }
}

fn table() -> (Arc<Hand>, Table) {
    let clock = Arc::new(Hand::default());
    let table = Table::new(clock.clone(), &NetMetrics::default());
    (clock, table)
}

/// Relay `path` of host `host`, and the address of that host: two hosts share one.
fn relay(host: usize, path: usize) -> (RelayUrl, [SocketAddr; 1]) {
    let url = canonical(&format!("wss://h{host}.example.com/{path}")).unwrap();
    let ip = [192, 0, 2, u8::try_from(host / 2).unwrap()];
    (url, [SocketAddr::from((ip, 443))])
}

#[derive(Clone, Copy, Debug)]
enum Do {
    Dial(usize, usize, Kind),
    /// The oldest open sockets close.
    Close(usize),
    Refuse(usize, Refusal, Option<u32>),
    Answer(usize),
    Wait(u64),
}

fn steps() -> impl Strategy<Value = Vec<Do>> {
    let kind = prop_oneof![Just(Kind::Live), Just(Kind::Other)];
    let refusal = prop_oneof![
        Just(Refusal::Http(429)),
        Just(Refusal::Http(503)),
        Just(Refusal::ClosedRateLimited)
    ];
    let own = prop::option::of(1_u32..200_000);
    let step = prop_oneof![
        12 => (0..4_usize, 0..6_usize, kind).prop_map(|(h, p, k)| Do::Dial(h, p, k)),
        2 => (1..9_usize).prop_map(Do::Close),
        1 => (0..4_usize, refusal, own).prop_map(|(h, r, o)| Do::Refuse(h, r, o)),
        1 => (0..4_usize).prop_map(Do::Answer),
        3 => prop_oneof![0..2_000_u64, 0..400_000_u64].prop_map(Do::Wait),
    ];
    prop::collection::vec(step, 1..400)
}

/// One more now beside `before`, when at most `most` go at once and one comes back `every` ms.
fn fits(before: &[u64], now: u64, most: u64, every: u64) -> bool {
    (1_u64..)
        .zip(before.iter().rev())
        .all(|(n, at)| n < most + (now - at).div_ceil(every))
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::with_cases(2_000)
    })]

    // Property: whatever is dialled, closed, refused and answered in any order, a relay sees at most 12 connections and
    // then one in 5 minutes, a host 60 and then one a minute, an address 32 live and 12 other sockets at once, and a
    // host that refused none until its pause ends; history leaves live its part; and what has to wait goes after the
    // waits that the table names. Source of truth: a plain log of what went, and the limits above.
    #[test]
    fn nothing_passes_a_limit(steps in steps()) {
        let (clock, table) = table();
        table.history_pool(1_000);
        let mut of_relay: HashMap<(usize, usize), Vec<u64>> = HashMap::new();
        let mut of_host: HashMap<usize, Vec<u64>> = HashMap::new();
        let mut open: Vec<(IpAddr, Kind, SocketSlot)> = Vec::new();
        let mut paused: HashMap<usize, i64> = HashMap::new();
        for step in steps {
            match step {
                Do::Wait(ms) => clock.advance(Duration::from_millis(ms)),
                Do::Close(n) => drop(open.drain(..n.min(open.len()))),
                Do::Answer(host) => table.on_success(&relay(host, 0).0),
                Do::Refuse(host, refusal, own) => {
                    let pause = table.refused(&relay(host, 0).0, refusal, own, 0);
                    let until = paused.entry(host).or_default();
                    prop_assert!(pause.until_ms >= *until);
                    let own_ms = i64::from(own.unwrap_or(0).min(86_400)) * 1_000;
                    prop_assert!(pause.until_ms >= clock.unix_ms() + own_ms);
                    *until = pause.until_ms;
                }
                Do::Dial(host, path, kind) => {
                    let (url, addrs) = relay(host, path);
                    let ip = addrs[0].ip();
                    let (most, cap) = match kind {
                        Kind::Live => ((12, 59), 32),
                        Kind::Other => ((6, 30), 12),
                    };
                    let reach = table.reach(&url);
                    if kind == Kind::Other && matches!(reach, Reach::Visit | Reach::Open) {
                        // It is asked on the socket that it has.
                        continue;
                    }
                    let mut tries = 0;
                    let slot = loop {
                        let is_paused = table.paused(&url).is_some();
                        let reach = table.reach(&url);
                        match table.try_admit(&url, &addrs, kind) {
                            Ok(mut slots) => {
                                if kind == Kind::Other && !slots.is_empty() {
                                    prop_assert_ne!(reach, Reach::Wait);
                                }
                                break slots.pop().map(|(_, slot)| slot);
                            }
                            // An address is full.
                            Err(None) => break None,
                            Err(Some(wait)) => {
                                prop_assert!(!wait.is_zero());
                                if kind == Kind::Other && !is_paused {
                                    prop_assert_eq!(reach, Reach::Wait);
                                }
                                clock.advance(wait);
                            }
                        }
                        tries += 1;
                        prop_assert!(tries < 6, "it waits for ever");
                    };
                    let held = open.iter().filter(|(at, k, _)| (*at, *k) == (ip, kind));
                    let held = held.count();
                    let Some(slot) = slot else {
                        prop_assert_eq!(held, cap, "a place was free");
                        continue;
                    };
                    prop_assert!(held < cap);
                    let now = u64::try_from(clock.now().as_millis()).unwrap();
                    prop_assert!(paused.get(&host).is_none_or(|end| *end <= clock.unix_ms()));
                    let of_relay = of_relay.entry((host, path)).or_default();
                    prop_assert!(fits(of_relay, now, most.0, 300_000), "the relay");
                    let of_host = of_host.entry(host).or_default();
                    prop_assert!(fits(of_host, now, most.1, 60_000), "the host");
                    of_relay.push(now);
                    of_host.push(now);
                    open.push((ip, kind, slot));
                }
            }
        }
    }

    // Property: an address gets at most 4 new connections in any second, in any order of calls, and the fifth goes when the
    // wait that it is told is over. Source of truth: the times at which they went.
    #[test]
    fn four_a_second_at_an_address(waits in prop::collection::vec(0..700_u64, 1..200)) {
        let (clock, table) = table();
        let ip = IpAddr::from([192, 0, 2, 1]);
        let mut went: Vec<Duration> = Vec::new();
        for wait in waits {
            clock.advance(Duration::from_millis(wait));
            if let Err(wait) = table.try_open(ip) {
                clock.advance(wait);
                prop_assert_eq!(table.try_open(ip), Ok(()));
            }
            let now = clock.now();
            let recent = went.iter().filter(|at| now - **at < Duration::from_secs(1));
            prop_assert!(recent.count() < 4);
            went.push(now);
        }
    }
}

// Property: the opens of a process are a gap apart whatever address they go to, a probe before live and live before the
// others, and those of one kind in the order of the relays. Source of truth: the order given here, and the clock.
#[tokio::test(start_paused = true)]
async fn the_order_of_the_opens() {
    let table = Table::new(Arc::new(TokioClock::default()), &NetMetrics::default());
    let gap = Duration::from_millis(250);
    table.pace(gap);
    let relays: Vec<_> = (0..12).step_by(2).map(|host| relay(host, 0)).collect();
    table.order([4, 3, 2, 1, 0].map(|n: usize| &relays[n].0));
    let went = Mutex::new(Vec::new());
    let open = |name: &'static str, n: usize, kind, is_probe| {
        let table = if is_probe {
            table.ahead()
        } else {
            table.clone()
        };
        let (relay, went) = (&relays[n], &went);
        async move {
            table.open(&relay.0, relay.1[0].ip(), kind).await;
            went.lock().unwrap().push((name, Instant::now()));
        }
    };
    open("first", 0, Kind::Other, false).await;
    tokio::join!(
        open("unknown", 5, Kind::Other, false),
        open("past 1", 1, Kind::Other, false),
        open("past 3", 3, Kind::Other, false),
        open("live 2", 2, Kind::Live, false),
        open("live 4", 4, Kind::Live, false),
        open("probe", 0, Kind::Other, true),
    );
    let went = went.into_inner().unwrap();
    let names: Vec<_> = went.iter().map(|(name, _)| *name).collect();
    let want = [
        "first", "probe", "live 4", "live 2", "past 3", "past 1", "unknown",
    ];
    assert_eq!(names, want);
    assert!(went.windows(2).all(|w| w[1].1 - w[0].1 >= gap));
}

// Property: a server gets two questions at once, however many names it has; the next goes when one is answered, and one
// that waits when the host refuses is told so. A host of the user has no such limit. Source of truth: the slots held.
#[tokio::test(start_paused = true)]
async fn two_questions_at_a_server() {
    let (_, table) = table();
    let (a, own) = (relay(0, 0).0, canonical("ws://box.lan:7777").unwrap());
    let first = table.request(&a).await.unwrap();
    let _second = table.request(&relay(0, 1).0).await.unwrap();
    assert!(table.request(&a).now_or_never().is_none());
    let _elsewhere = table.request(&relay(1, 0).0).await.unwrap();
    let third = table.request(&a);
    tokio::pin!(third);
    assert!(third.as_mut().now_or_never().is_none());
    drop(first);
    let _third = third.now_or_never().unwrap().unwrap();
    let fourth = table.request(&a);
    tokio::pin!(fourth);
    assert!(fourth.as_mut().now_or_never().is_none());
    let pause = table.refused(&a, Refusal::Http(429), None, 0);
    assert_eq!(fourth.now_or_never().unwrap().unwrap_err(), pause);
    table.own_hosts(OwnHosts::new(["box.lan".to_owned()]));
    let many: Vec<_> = (0..50)
        .map(|_| table.request(&own).now_or_never().unwrap().unwrap())
        .collect();
    assert_eq!(many.len(), 50);
}

// Property: each refusal in a row doubles the pause of the host, up to 6 hours, and the run ends only when the host
// answered and then was quiet for as long as its last pause. Source of truth: the waits, by hand.
#[test]
fn a_run_of_refusals() {
    let (clock, table) = table();
    let a = relay(0, 0).0;
    let refuse = || {
        table
            .refused(&relay(0, 1).0, Refusal::Http(403), None, 0)
            .wait_s
    };
    let mut waits = Vec::new();
    for _ in 0..11 {
        waits.push(refuse());
        assert_eq!(refuse(), *waits.last().unwrap(), "one of the same pause");
        clock.advance(Duration::from_secs(u64::from(*waits.last().unwrap())));
        assert!(table.paused(&a).is_none());
    }
    let want = [
        60, 120, 240, 480, 960, 1_920, 3_840, 7_680, 15_360, 21_600, 21_600,
    ];
    assert_eq!(waits, want);
    let quiet = Duration::from_secs(21_600);
    clock.advance(quiet);
    assert_eq!(refuse(), 21_600, "no answer yet");
    clock.advance(quiet);
    table.on_success(&a);
    clock.advance(quiet - Duration::from_secs(1));
    assert_eq!(refuse(), 21_600, "not quiet for long enough");
    clock.advance(quiet);
    table.on_success(&a);
    clock.advance(quiet);
    assert_eq!(refuse(), 60);
}

// Property: the budget of a relay is one for all the roles: what another role took is missing here, what this one took is
// told once, and one that never reached the relay comes back. Source of truth: 12 connections, counted by hand.
#[tokio::test]
async fn a_budget_shared_with_the_other_roles() {
    let (clock, table) = table();
    let mut told = table.new_connections();
    let (a, addrs) = relay(0, 0);
    // Five of the twelve are gone elsewhere.
    let full = |n: i64| clock.unix_ms() + n * 300_000;
    table.told(&a, full(5), 0);
    let dial = || table.try_admit(&a, &addrs, Kind::Live);
    let _open: Vec<_> = (0..7).map(|_| dial().unwrap()).collect();
    assert!(dial().is_err());
    for _ in 0..7 {
        let new = told.try_recv().unwrap();
        assert!(!new.back);
        table.written(&new);
    }
    assert!(told.try_recv().is_err());
    // The role read what it wrote itself.
    table.told(&a, full(12), 0);
    assert!(dial().is_err());
    clock.advance(Duration::from_secs(300));
    let slots = table.admit(&a, &addrs, Kind::Live).await.unwrap();
    assert!(dial().is_err());
    drop(slots);
    let (went, back) = (told.try_recv().unwrap(), told.try_recv().unwrap());
    assert_eq!((went.back, back.back), (false, true));
    assert!(dial().is_ok());
}

// Property: at a host of the user no limit of the host or of its address holds, and the budget of each relay does. Source
// of truth: the 32 live places and the 60 connections of any other host.
#[test]
fn a_host_of_the_user() {
    let (_, table) = table();
    table.own_hosts(OwnHosts::new(["box.lan".to_owned()]));
    let addrs = [SocketAddr::from(([192, 168, 1, 9], 7777))];
    let of = |n: usize| canonical(&format!("ws://box.lan:7777/{n}")).unwrap();
    let open: Vec<_> = (0..100)
        .map(|n| table.try_admit(&of(n), &addrs, Kind::Live).unwrap())
        .collect();
    assert!(open.iter().all(|slots| slots.len() == 1));
    for _ in 1..12 {
        table.try_admit(&of(0), &addrs, Kind::Live).unwrap();
    }
    assert!(table.try_admit(&of(0), &addrs, Kind::Live).is_err());
}

// Property: a relay has a connection left while it used fewer than the 6 of its 12 that are not kept for live, and its host
// fewer than 30 of its 60. Source of truth: the two budgets of docs/spec/collect.md, counted by hand.
#[test]
fn who_has_a_connection_left() {
    let (clock, table) = table();
    table.history_pool(4);
    let (a, _) = relay(0, 0);
    let now = clock.unix_ms();
    for (of_relay, of_host, has) in [(0, 0, true), (5, 29, true), (6, 0, false), (0, 30, false)] {
        table.told(&a, now + of_relay * 300_000, now + of_host * 60_000);
        assert_eq!(table.has_connection(&a), has, "{of_relay} {of_host}");
    }
}

// Property: a relay with an open history socket is asked on it, in its first 15 minutes before the others. Source of truth:
// the times of the dial.
#[test]
fn a_visit() {
    let (clock, table) = table();
    table.history_pool(4);
    let (a, addrs) = relay(0, 0);
    assert_eq!(table.reach(&a), Reach::Dial(30));
    let slots = table.try_admit(&a, &addrs, Kind::Other).unwrap();
    assert_eq!(
        (table.reach(&a), table.history_sockets()),
        (Reach::Visit, 1)
    );
    clock.advance(VISIT);
    assert_eq!(table.reach(&a), Reach::Open);
    drop(slots);
    assert_eq!(table.reach(&a), Reach::Dial(30));
}
