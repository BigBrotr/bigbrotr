// clippy.toml allows unwrap in #[test] functions only; the clock below is test code too.
#![allow(clippy::unwrap_used)]

use bigbrotr_core::path::Tried;
use bigbrotr_core::refusal::{RateWord, Refusal};
use futures_util::FutureExt;

use super::*;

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

    fn sleep(&self, _wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(std::future::ready(()))
    }
}

impl Hand {
    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap() += by;
    }
}

/// `n` relays on hosts and addresses of their own.
fn others(n: u8) -> Vec<(RelayUrl, [SocketAddr; 1])> {
    (0..n)
        .map(|n| {
            let url = bigbrotr_core::url::canonical(&format!("wss://r{n}.example.com"));
            (url.unwrap(), [SocketAddr::from(([192, 0, 2, n], 443))])
        })
        .collect()
}

/// Property: the counts of the dials hold each turn, and the end of each race by family: a relay that refuses its port
/// was reached, a family that the race did not try counts nothing, and neither does IPv6 with no route on this host.
/// Each case by hand.
#[test]
fn dials_are_counted() {
    let table = Table::new(Arc::new(Hand::default()), &NetMetrics::default());
    assert_eq!(table.opens(), Opens::default());
    for n in 0..3 {
        table.try_open(IpAddr::from([192, 0, 2, n])).unwrap();
    }
    let relay = &others(1)[0].0;
    let race = |v4, v6| table.raced(relay, Outcomes { v4, v6 });
    race(Some(Tcp::Ok), Some(Tcp::Timeout));
    race(Some(Tcp::NotTried), Some(Tcp::Ok));
    race(Some(Tcp::PortClosed), None);
    race(Some(Tcp::Timeout), Some(Tcp::Monitor));
    race(Some(Tcp::Unreachable), Some(Tcp::Unreachable));
    race(Some(Tcp::Monitor), None);
    for failed in [
        None,
        Some(DialError::Timeout),
        Some(DialError::Dns(crate::dial::Dns::NoName)),
    ] {
        table.fresh(relay, failed);
    }
    let tor = format!("ws://{}d.onion", "c".repeat(55));
    table.fresh(&bigbrotr_core::url::canonical(&tor).unwrap(), None);
    let tried = |asked, passed| Tried { asked, passed };
    let want = Opens {
        turns: 3,
        v4: tried(5, 2),
        v6: tried(3, 1),
        fresh: tried(2, 1),
        live: 0,
    };
    assert_eq!(table.opens(), want);
}

/// Property: on a host that reaches relays over IPv6 and never one over IPv4, a relay that has IPv4 alone counts
/// nowhere; with no relay reached, or after one was over IPv4, the missing route is a failed dial. Each case by hand.
#[test]
fn a_host_with_ipv6_alone() {
    let table = Table::new(Arc::new(Hand::default()), &NetMetrics::default());
    let relays: Vec<RelayUrl> = others(3).into_iter().map(|(url, _)| url).collect();
    let tried = |asked, passed| Tried { asked, passed };
    let dial = |relay: usize, v4, v6, failed| {
        table.raced(&relays[relay], Outcomes { v4, v6 });
        table.fresh(&relays[relay], failed);
        let opens = table.opens();
        (opens.v4, opens.v6, opens.fresh)
    };
    let (no_route, monitor) = (Some(Tcp::Monitor), Some(DialError::Monitor));
    let down = dial(0, no_route, None, monitor);
    assert_eq!(down, (tried(1, 0), tried(0, 0), tried(1, 0)));
    let over_v6 = (tried(1, 0), tried(1, 1), tried(2, 1));
    assert_eq!(dial(1, None, Some(Tcp::Ok), None), over_v6);
    assert_eq!(dial(0, no_route, None, monitor), over_v6);
    let over_v4 = (tried(2, 1), tried(1, 1), tried(3, 2));
    assert_eq!(dial(2, Some(Tcp::Ok), None, None), over_v4);
    let lost = (tried(3, 1), tried(1, 1), tried(4, 2));
    assert_eq!(dial(0, no_route, None, monitor), lost);
}

/// Property: from a probe that finds the path broken a relay is asked on the socket that it has and on no new one,
/// until a dial or a later probe passes; an IPv6 that passes ends no break of IPv4, a probe that was told before
/// changes nothing, and a relay behind the proxy or at a host of the user has no part in it. Each case by hand.
#[tokio::test(start_paused = true)]
async fn a_broken_path_takes_no_new_connection() {
    let table = Table::new(Arc::new(Hand::default()), &NetMetrics::default());
    table.history_pool(4);
    let url = |u: &str| bigbrotr_core::url::canonical(u).unwrap();
    let own = url("ws://box.lan:7777");
    table.own_hosts(OwnHosts::new(["box.lan".to_owned()]));
    let relays = others(2);
    let (a, open) = (&relays[0].0, &relays[1].0);
    let _socket = table.try_admit(open, &relays[1].1, Kind::Other).unwrap();
    let onion = url(&format!("ws://{}.onion", "a".repeat(56)));
    let waits = |relay: &RelayUrl| table.reach(relay) == Reach::Wait;
    let way = table.path_to(a).unwrap();
    assert!(!waits(a) && !way.is_down());

    table.path(Some((10, Path::Broken)));
    assert!(waits(a) && !waits(open) && !waits(&own) && !waits(&onion));
    assert!(table.path_to(&own).is_none() && table.path_to(&onion).is_none());
    let race = |v4, v6| table.raced(a, Outcomes { v4, v6 });
    race(Some(Tcp::Timeout), None);
    assert!(waits(a));
    table.raced(
        &own,
        Outcomes {
            v4: Some(Tcp::Ok),
            v6: None,
        },
    );
    assert!(waits(a), "a host of the user passes no path");
    race(None, Some(Tcp::Ok));
    assert!(!waits(a) && !way.is_down());
    table.path(Some((10, Path::Broken)));
    assert!(!way.is_down(), "the probe of before");

    // IPv4 alone broke: a relay that answered over IPv6 is asked, until it answers there no more; the others wait.
    let b = &url("wss://b.example.com");
    table.path(Some((11, Path::BrokenV4)));
    assert!(!waits(a) && waits(b));
    race(None, Some(Tcp::Ok));
    assert!(!waits(a) && waits(b) && way.is_down());
    race(None, Some(Tcp::Timeout));
    assert!(waits(a));
    race(Some(Tcp::PortClosed), None);
    assert!(!waits(a) && !waits(b));
    // The clock of the census was set back meanwhile.
    table.path(Some((9, Path::Broken)));
    assert!(waits(a));
    table.path(Some((12, Path::Broken)));
    table.path(Some((13, Path::Works)));
    assert!(!waits(a));
    table.path(Some((14, Path::Broken)));
    table.path(None);
    assert!(!waits(a));
    // One try is due after a while, of whoever asks then.
    table.path(Some((15, Path::Broken)));
    tokio::time::advance(Duration::from_secs(60)).await;
    assert!(!waits(a) && way.is_down());
    race(Some(Tcp::Timeout), None);
    assert!(waits(a));
}

/// Property: at most the sockets of the pool hold a place at one time, a dial and a socket behind a proxy too; a dial
/// over it asks the socket idle longest to close and gets its place, one socket for one dial. Work that comes to a
/// socket which was asked keeps it, and the next idle one is asked. A lower bound closes the idle sockets over it at
/// once. A live socket and a table with no pool have no part in it. Source of truth: the places held here, by hand.
#[test]
fn pool_closes_the_idle_longest() {
    use futures_util::FutureExt;
    let table = Table::new(Arc::new(Hand::default()), &NetMetrics::default());
    let relays = others(6);
    let dial = |n: usize| table.try_admit(&relays[n].0, &relays[n].1, Kind::Other);
    let asked = |idle: &Idle| idle.asked().now_or_never().is_some();
    let held = || table.inner.state().pool.held;
    let unbounded: Vec<_> = (0..3).map(|n| dial(n).unwrap()).collect();
    assert_eq!(held(), 3);
    drop(unbounded);
    assert_eq!(held(), 0);

    table.history_pool(2);
    let a = dial(0).unwrap();
    let proxied = table.admit_proxied(&relays[1].0, Kind::Other);
    let b = proxied.now_or_never().unwrap().unwrap();
    assert_eq!(dial(2).unwrap_err(), None, "a full pool");
    assert!(
        table
            .try_admit(&relays[2].0, &relays[2].1, Kind::Live)
            .is_ok()
    );
    assert_eq!(held(), 2);

    // B is idle first: one waiting dial asks it, and only it.
    let (idle_b, idle_a) = (table.idle(None), table.idle(None));
    for _ in 0..2 {
        assert_eq!(dial(2).unwrap_err(), None);
    }
    assert_eq!((asked(&idle_b), asked(&idle_a)), (true, false));
    // Work came to B first: its socket stays, and the dial asks A.
    drop(idle_b);
    assert_eq!(dial(2).unwrap_err(), None);
    assert!(asked(&idle_a));
    drop(a);
    let c = dial(2).unwrap();
    // The guard of A drops after its place: the pool is full again, and nothing is idle.
    assert_eq!(dial(3).unwrap_err(), None);
    drop(idle_a);
    assert_eq!((held(), dial(3).unwrap_err()), (2, None));

    // A bound of 1 with both idle: one closes; a higher one asks nothing.
    let (idle_b, idle_c) = (table.idle(None), table.idle(None));
    table.history_pool(1);
    assert_eq!((asked(&idle_b), asked(&idle_c)), (true, false));
    drop((b, idle_b));
    table.history_pool(3);
    let rest = [dial(3).unwrap(), dial(4).unwrap()];
    assert_eq!(held(), 3);
    assert!(!asked(&idle_c));
    drop((c, idle_c, rest));
    assert_eq!(held(), 0);
    assert!(table.inner.state().pool.idle.is_empty());
}

/// Property: a relay never waits for a place of its address that a socket with no work holds: the one idle longest there closes,
/// one for one dial, and no socket of another address. Source of truth: the places held here, by hand.
#[test]
fn an_address_closes_the_idle_longest() {
    use futures_util::FutureExt;
    let table = Table::new(Arc::new(Hand::default()), &NetMetrics::default());
    table.history_pool(1_000);
    let relays = others(30);
    let dial = |n: usize, at: usize| table.try_admit(&relays[n].0, &relays[at].1, Kind::Other);
    let asked = |idle: &Idle| idle.asked().now_or_never().is_some();
    let other = dial(20, 20).unwrap();
    let _other = table.idle(Some(&other[0].1));
    let mut full: Vec<_> = (0..OTHER_SOCKETS).map(|n| dial(n, 0).unwrap()).collect();
    assert_eq!(dial(21, 0).unwrap_err(), None, "all of them work");
    let idle = |n: usize| table.idle(Some(&full[n][0].1));
    let (fifth, second) = (idle(5), idle(2));
    for _ in 0..2 {
        assert_eq!(dial(21, 0).unwrap_err(), None);
    }
    assert_eq!(
        (asked(&fifth), asked(&second), asked(&_other)),
        (true, false, false)
    );
    drop(full.remove(5));
    let _came = dial(21, 0).unwrap();
    drop(fifth);
    assert!(!asked(&second), "nobody waits");
    assert_eq!(dial(22, 0).unwrap_err(), None);
    assert!(asked(&second));
}

/// Property: the CDN ranges that this build ships parse, so `Table::new` has them all. Source of truth: the file
/// itself, read again here, with one range per line that is not a comment or blank.
#[test]
fn shipped_ranges_parse() {
    let shipped = CdnRanges::shipped();
    let lines = SHIPPED_CDN
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim().starts_with('#'))
        .count();
    assert_eq!(shipped.ranges.len(), lines);
}

/// A flood of refusals within one pause holds one pause end: memory grows with the ends the pause had, not
/// with the refusals a relay sends. A refusal that lengthens the pause adds its end once; the ends go at the pause
/// end, with the gauge. Source of truth: the count of refusals sent, by hand.
#[test]
fn refusal_flood_holds_one_end() {
    let clock = Arc::new(Hand::default());
    let metrics = NetMetrics::default();
    let table = Table::new(clock.clone(), &metrics);
    let ends = || table.inner.state().ends.len();
    let (r, other) = (
        bigbrotr_core::url::canonical("wss://a.example.com/1").unwrap(),
        bigbrotr_core::url::canonical("wss://a.example.com/2").unwrap(),
    );
    let first = table.refused(&r, Refusal::Http(429), None, 0);
    for n in 0..100_000 {
        let refusal = [Refusal::Notice(RateWord::Rate), Refusal::ClosedRateLimited][n % 2];
        // Values made to look like another class: an own value shorter than the rest of the pause.
        let own = (n % 3 == 0).then_some(30);
        assert_eq!(table.refused(&other, refusal, own, 0), first);
    }
    assert_eq!(ends(), 1);
    assert_eq!(metrics.hosts_paused.get(), 1);
    // A longer own value moves the end once; the same value in the same instant moves nothing.
    let longer = table.refused(&r, Refusal::Http(503), Some(120), 0);
    for _ in 0..1_000 {
        assert_eq!(table.refused(&r, Refusal::Http(503), Some(120), 0), longer);
    }
    assert_eq!(ends(), 2);
    // The first end leaves at its time; the host counts until the second.
    clock.advance(Duration::from_secs(60));
    assert!(table.paused(&r).is_some());
    assert_eq!((ends(), metrics.hosts_paused.get()), (1, 1));
    clock.advance(Duration::from_secs(60));
    assert!(table.paused(&r).is_none());
    assert_eq!((ends(), metrics.hosts_paused.get()), (0, 0));
    // At the end the next refusal starts a doubled pause with one end; the same pause set again, by hand, adds
    // none; a pause that is over, set again, counts no host and holds no end.
    let doubled = table.refused(&r, Refusal::Http(429), None, 0);
    table.pause(&other, doubled);
    assert_eq!((ends(), metrics.hosts_paused.get()), (1, 1));
    clock.advance(Duration::from_secs(240));
    table.pause(&r, doubled);
    assert_eq!((ends(), metrics.hosts_paused.get()), (0, 0));
}

/// The entries of each map that a name of a stranger can fill.
fn entries(table: &Table) -> [usize; 7] {
    let s = table.inner.state();
    [
        s.hosts.len(),
        s.relays.len(),
        s.opens.len(),
        s.sockets.len(),
        s.over_v6.len(),
        s.ends.len(),
        s.questions.len(),
    ]
}

/// The relay `n` of a stranger with a name in the DNS for every host, and its address.
fn made_up(n: u32) -> (RelayUrl, [SocketAddr; 1]) {
    let url = bigbrotr_core::url::canonical(&format!("wss://r{n}.example.com/{n}"));
    let ip = std::net::Ipv6Addr::from((0x2600_u128 << 112) | u128::from(n));
    (url.unwrap(), [SocketAddr::from((ip, 443))])
}

/// Property: hosts that were dialled and that nothing is left to remember of leave no entry in any map, however many
/// names one stranger makes. The names made here, counted by hand.
#[test]
fn names_of_a_stranger_leave_nothing() {
    const NAMES: u32 = 2_000;
    let clock = Arc::new(Hand::default());
    let table = Table::new(clock.clone(), &NetMetrics::default());
    table.part(Part::CENSUS);
    for n in 0..NAMES {
        let (url, addrs) = made_up(n);
        assert!(table.paused(&url).is_none());
        let slots = table.try_admit(&url, &addrs, Kind::Other).unwrap();
        table.try_open(addrs[0].ip()).unwrap();
        drop(table.request(&url).now_or_never().unwrap().unwrap());
        table.on_success(&url);
        drop(slots);
    }
    clock.advance(Duration::from_hours(2));
    let (url, addrs) = made_up(NAMES);
    drop(table.try_admit(&url, &addrs, Kind::Other).unwrap());
    assert_eq!(entries(&table), [1, 1, 0, 0, 0, 0, 0]);
}

/// One more dial, `wait` later: what nobody needs leaves.
fn later(table: &Table, clock: &Hand, wait: Duration) {
    clock.advance(wait);
    let (url, addrs) = made_up(1_000_000);
    drop(table.try_admit(&url, &addrs, Kind::Other).unwrap());
}

/// Property: what decides a later connection or question stays when the others leave: an open socket, the connections of a
/// budget that are not back, one that the role has not written yet, the gap of a host that told us to slow down, a run of
/// refusals, the way over IPv6, and the count of a dial under way. Once they are over they leave too, all but the runs and
/// the way. Source of truth: each case by hand.
#[test]
fn what_decides_stays() {
    let clock = Arc::new(Hand::default());
    let table = Table::new(clock.clone(), &NetMetrics::default());
    table.part(Part::CENSUS);
    let dial = |n| {
        let (url, addrs) = made_up(n);
        table.try_admit(&url, &addrs, Kind::Other)
    };
    let name = |n| made_up(n).0;
    let mut socket = dial(1).unwrap();
    socket[0].1.opened(&name(1));
    for _ in 0..RELAY_CONNS.size {
        drop(dial(2).unwrap());
    }
    assert_eq!(
        table.refused(&name(3), Refusal::Http(429), None, 0).wait_s,
        60
    );
    let way = Outcomes {
        v4: None,
        v6: Some(Tcp::Ok),
    };
    table.raced(&name(4), way);
    table.path(Some((1, Path::BrokenV4)));
    clock.advance(Duration::from_secs(31));
    table.refused(&name(5), Refusal::ClosedRateLimited, None, 0);

    later(&table, &clock, Duration::from_secs(30));
    assert_eq!(table.host_sockets(&name(1)), 1);
    assert_eq!(entries(&table)[3], 1);
    assert!(dial(2).is_err(), "a minute gives no connection back");
    assert_eq!(
        table.refused(&name(3), Refusal::Http(429), None, 0).wait_s,
        120
    );
    assert!(table.has_way(&name(4)));
    assert!(table.gap_of(&name(5)).is_some());

    // It has a count of 1 from before, which leaves while its next dial waits for its turn.
    drop(dial(6).unwrap());
    clock.advance(Duration::from_hours(1));
    let counting = table.counting(&name(6));
    later(&table, &clock, Duration::from_mins(2));
    assert!(!counting.reached());
    drop(dial(6).unwrap());
    assert!(counting.reached());
    drop((counting, socket));
    later(&table, &clock, Duration::from_hours(25));
    // The last dial, and the runs of refusals of the two hosts that never answered.
    assert_eq!(entries(&table), [3, 1, 0, 0, 1, 0, 0]);
    table.part(Part::default());

    // The role has not written a connection yet, and what it reads does not have it.
    let mut reported = table.new_connections();
    drop(dial(8).unwrap());
    assert_eq!(reported.try_recv().unwrap().relay, name(8));
    later(&table, &clock, Duration::from_hours(25));
    table.told(&name(8), 0, 0);
    let left = (0..RELAY_CONNS.size).filter(|_| dial(8).is_ok()).count();
    assert_eq!(left, RELAY_CONNS.size - 1);
}

/// Property: the table remembers the refusals of `RUNS` hosts and the way of `OVER_V6` relays, the last ones, whether a
/// pause runs or not; the gauge and the ends of the pauses follow. The hosts, counted by hand.
#[test]
fn the_last_refusals_stay() {
    let clock = Arc::new(Hand::default());
    let metrics = NetMetrics::default();
    let table = Table::new(clock.clone(), &metrics);
    table.part(Part::CENSUS);
    let runs = u32::try_from(RUNS).unwrap();
    let refuse = |n, own| {
        clock.advance(Duration::from_millis(1));
        table
            .refused(&made_up(n).0, Refusal::Http(429), own, 0)
            .wait_s
    };
    for n in 0..runs {
        assert_eq!(refuse(n, None), 60);
    }
    later(&table, &clock, Duration::from_mins(2));
    assert_eq!(entries(&table)[0], RUNS + 1);
    assert_eq!(refuse(0, None), 120, "as many as the bound: none left");
    assert_eq!(refuse(runs, None), 60);
    later(&table, &clock, Duration::from_mins(3));
    assert_eq!(entries(&table)[0], RUNS + 1);
    assert_eq!((refuse(1, None), refuse(2, None)), (60, 120));

    let hour = Some(3_600);
    for n in 0..=runs {
        refuse(n, hour);
    }
    later(&table, &clock, Duration::from_mins(2));
    let paused = |n| table.paused(&made_up(n).0).is_some();
    assert_eq!((paused(0), paused(1), paused(runs)), (false, true, true));
    assert_eq!(metrics.hosts_paused.get(), i64::from(runs));
    assert_eq!(entries(&table)[5], RUNS);

    let reached = Outcomes {
        v4: None,
        v6: Some(Tcp::Ok),
    };
    for n in 0..=u32::try_from(OVER_V6).unwrap() {
        clock.advance(Duration::from_millis(1));
        table.raced(&made_up(n).0, reached);
    }
    table.path(Some((1, Path::BrokenV4)));
    later(&table, &clock, Duration::from_mins(2));
    assert_eq!(entries(&table)[4], OVER_V6);
    assert!(!table.has_way(&made_up(0).0) && table.has_way(&made_up(1).0));
}
