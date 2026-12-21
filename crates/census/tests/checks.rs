//! The `open` + `read` checks of the census on replay relays and the engines of compose.yaml
//! (docs/spec/census.md#checks, #check-result, #pace; docs/spec/collect.md#limits): one database per test, the census
//! user, the relays on loopback reached by names of a fixed resolver, the time of the census on a clock that the test
//! moves. The checks are SQL and replay counters read here, never values read from the census.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_census::checks::{Checked, Checks, Net};
use bigbrotr_census::cycle::Held;
use bigbrotr_core::RelayId;
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_net::addr::{CdnRanges, Clock, Table};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::{At, Config, Handle, Header, Hostile, Rate, Refusal, Server};
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::{CheckKind, CheckRow, Family, Round, RoundRow, Tcp};

/// 2026-12-09 22:00:00 UTC: an hour boundary and a slice boundary.
const T0: i64 = 1_796_853_600_000;
const MIN: i64 = 60_000;
/// One whole interval of 30 min: every `active` relay of a host of up to 30 relays is due once in it.
const PERIOD: i64 = 30 * MIN;
/// A wait on an event that never comes fails the test here: a hang guard, never a measure.
const DEADLINE: Duration = Duration::from_secs(120);

/// The resolver of the test: each host name to its loopback addresses.
#[derive(Default)]
struct Fixed(HashMap<String, Vec<IpAddr>>);

impl Resolve for Fixed {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        self.0.get(host).cloned().ok_or(Dns::NoName)
    }
}

/// The clock of the table of the process: the time of the census clock plus each wait of the table and of the
/// checks, which ends at once. So the waits of a round (the opens of an address in a second, the gap between two
/// starts on a host) pass with no sleep, and the hourly counts of the table follow the census clock.
struct Virtual {
    census: Manual,
    waited_ms: AtomicU64,
}

impl Clock for Virtual {
    fn now(&self) -> Duration {
        let ms =
            u64::try_from(self.census.now() - T0).unwrap() + self.waited_ms.load(Ordering::SeqCst);
        Duration::from_millis(ms)
    }

    fn unix_ms(&self) -> i64 {
        self.census.now() + i64::try_from(self.waited_ms.load(Ordering::SeqCst)).unwrap()
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let ms = u64::try_from(wait.as_millis()).unwrap().max(1);
        self.waited_ms.fetch_add(ms, Ordering::SeqCst);
        Box::pin(async {})
    }
}

/// The dialer of the checks of a census on `db` at the clock `census`, with `hosts` as the resolver and `cdn` as the
/// CDN ranges.
async fn dialer(db: &TempDb, census: &Manual, hosts: Fixed, cdn: CdnRanges) -> Net<Fixed> {
    let clock = Arc::new(Virtual {
        census: census.clone(),
        waited_ms: AtomicU64::new(0),
    });
    net_on(db, clock, hosts, cdn).await
}

/// The dialer of a census on `db` whose table and waits run on `clock`, with `hosts` as the resolver and `cdn` as the
/// CDN ranges.
async fn net_on(db: &TempDb, clock: Arc<dyn Clock>, hosts: Fixed, cdn: CdnRanges) -> Net<Fixed> {
    // Paced at the census gap of the default key: 200 ms (docs/spec/census.md#pace, rule 6).
    Net::new(
        Guard::default(),
        hosts,
        Table::with_cdn(Arc::clone(&clock), &NetMetrics::default(), cdn),
        clock,
        Coordination::connect(&db.postgres_url()).await.unwrap(),
        Duration::from_millis(200),
    )
}

fn config(relays: usize, hostile: Vec<Hostile>) -> Config {
    Config {
        corpus: Vec::new(),
        relays,
        rate: Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    }
}

/// Registers `url` as a relay of its host with this state and health; returns its id.
async fn relay(db: &TempDb, url: &str, state: &str, health: &str) -> RelayId {
    let host = bigbrotr_core::url::canonical(url)
        .unwrap()
        .host()
        .to_owned();
    let pg = db.postgres();
    pg.execute(
        "INSERT INTO host (name, network) VALUES ($1, 'clearnet') ON CONFLICT (name) DO NOTHING",
        &[&host],
    )
    .await
    .unwrap();
    let id: i32 = pg
        .query_one(
            "INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             VALUES ($1, 1, (SELECT id FROM host WHERE name = $2), 'clearnet', $3, $4, now(), now(), 'seed') \
             RETURNING id",
            &[&url, &host, &state, &health],
        )
        .await
        .unwrap()
        .get(0);
    RelayId(u32::try_from(id).unwrap())
}

/// The rows of each relay, by relay: [open, read] in the order of the round.
fn by_relay(c: &Checked) -> HashMap<u32, Vec<&CheckRow>> {
    let mut out: HashMap<u32, Vec<&CheckRow>> = HashMap::new();
    for r in &c.rows {
        out.entry(r.relay).or_default().push(r);
    }
    out
}

fn kinds(rows: &[&CheckRow]) -> Vec<(CheckKind, CheckStatus, Option<CheckReason>)> {
    rows.iter().map(|r| (r.kind, r.status, r.reason)).collect()
}

/// `refused_until` of the `relay_status` row of `relay`, as SQL reads it.
async fn refused_until(db: &TempDb, relay: RelayId) -> Option<SystemTime> {
    db.postgres()
        .query_one(
            "SELECT refused_until FROM relay_status WHERE relay = $1",
            &[&i32::try_from(relay.0).unwrap()],
        )
        .await
        .unwrap()
        .get(0)
}

fn at(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

/// Writes `checked` as round `number`, `[started, finished)`, through the census writer: the epoch of the loop of
/// rounds (`Held::epoch`, the copies read on the session of the census lock), then its `rounds` row.
async fn commit(
    db: &TempDb,
    held: &Held,
    checked: Checked,
    number: u32,
    started: i64,
    finished: i64,
) {
    let round = Round::open(number, bigbrotr_census::cycle::MONITOR);
    let mut e = held.epoch(&round, checked.rows).await.unwrap();
    e.push_round(
        round,
        RoundRow {
            started_ms: started,
            finished_ms: finished,
            canary_ok: true,
            unknown: false,
            subjects: 0,
            families: None,
            vantage: String::new(),
            vantage_asn: None,
        },
    );
    db.census_writer()
        .await
        .commit_census(&mut e)
        .await
        .unwrap();
}

mod monitor {
    use super::*;

    // Property: replay relays that answer `EOSE`, an `AUTH` challenge with `EOSE`, `CLOSED auth-required:`, TCP refused,
    // HTTP 502, HTTP 429 with `Retry-After`, and silence give the rows of docs/spec/census.md#check-result: `open` `ok`
    // with its phases, family and address, or `fail` with its reason, HTTP status and kept headers; `read` `ok` with its
    // time and events, `auth_challenge` 1 after a challenge, `fail` `auth-required` with the text, `fail` `timeout` for
    // silence (10 s), and `skip` `dependency` after a failed `open`. The 429 pauses its host in PostgreSQL for at
    // least its 120 s. Source of truth: the field table, the reason list and the `refused` table of
    // docs/spec/census.md#check-result; the `read` row of docs/spec/census.md#checks; `relay_status` read with SQL.
    // The replay set has no mode that sends an `AUTH` challenge and then `CLOSED auth-required:` (#669): the two
    // halves are two relays.
    #[tokio::test]
    async fn rows_match_answers() {
        let db = TempDb::new().await;
        let net = Server::spawn(config(
            2,
            vec![
                Hostile::WriteAuth { challenge: true },
                Hostile::NoEose,
                Hostile::NoEose,
                Hostile::Refuse(Refusal::Upgrade {
                    status: 502,
                    retry_after_s: None,
                    headers: Vec::new(),
                }),
                Hostile::Refuse(Refusal::Upgrade {
                    status: 429,
                    retry_after_s: Some(120),
                    headers: vec![(Header::Server, "nginx".to_owned())],
                }),
            ],
        ))
        .await
        .unwrap();
        // 0 EOSE, 1 port closed, 2 AUTH and EOSE, 3 CLOSED auth-required, 4 silence, 5 HTTP 502, 6 HTTP 429.
        net.kill(1).await;
        let mut hosts = Fixed::default();
        let mut ids = Vec::new();
        for i in 0..7 {
            let name = format!("r{i}.test");
            hosts
                .0
                .insert(name.clone(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
            let url = format!("ws://{name}:{}", net.addr(i).port());
            ids.push(relay(&db, &url, "active", "up").await);
        }
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, None);
        let store = db.store_as("census").await;

        let close = async {
            let first = Instant::now();
            while net.counters(3).reqs.is_empty() {
                assert!(first.elapsed() < DEADLINE, "no REQ reached relay 3");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            net.closed(3, "auth-required: this relay is for members");
        };
        let (checked, ()) = tokio::join!(census.round(&store, &clock, T0, T0 + PERIOD), close);
        let checked = checked.unwrap();
        let rows = by_relay(&checked);
        let of = |i: usize| {
            rows.get(&ids[i].0)
                .unwrap_or_else(|| panic!("no rows of relay {i}"))
        };
        use CheckKind::{Open, Read};
        use CheckReason as R;
        use CheckStatus::{Fail, Ok, Skip};

        let eose = of(0);
        assert_eq!(kinds(eose), [(Open, Ok, None), (Read, Ok, None)]);
        let (o, r) = (eose[0], eose[1]);
        assert_eq!(o.ms, Some(o.tcp_ms.unwrap() + o.upgrade_ms.unwrap()));
        assert_eq!(
            (o.tls_ms, o.family, o.tcp_v4, o.tcp_v6),
            (None, Some(Family::V4), Some(Tcp::Ok), None)
        );
        assert_eq!(o.ip, Some(Ipv4Addr::LOCALHOST.to_ipv6_mapped()));
        assert_eq!(
            (o.method, o.at_ms, r.events, r.auth_challenge),
            (1, T0, Some(0), false)
        );
        assert!(r.ms.is_some());

        let closed = of(1);
        assert_eq!(
            kinds(closed),
            [
                (Open, Fail, Some(R::PortClosed)),
                (Read, Skip, Some(R::Dependency))
            ]
        );
        assert_eq!(closed[0].tcp_v4, Some(Tcp::PortClosed));

        let auth = of(2);
        assert_eq!(kinds(auth), [(Open, Ok, None), (Read, Ok, None)]);
        assert!(auth[1].auth_challenge);

        let refused = of(3);
        assert_eq!(
            kinds(refused),
            [(Open, Ok, None), (Read, Fail, Some(R::AuthRequired))]
        );
        assert_eq!(
            refused[1].reason_text,
            "auth-required: this relay is for members"
        );

        assert_eq!(
            kinds(of(4)),
            [(Open, Ok, None), (Read, Fail, Some(R::Timeout))]
        );
        assert_eq!(of(4)[1].ms, None);

        let bad_gateway = of(5);
        assert_eq!(
            kinds(bad_gateway),
            [
                (Open, Fail, Some(R::Http)),
                (Read, Skip, Some(R::Dependency))
            ]
        );
        assert_eq!(bad_gateway[0].http_status, Some(502));
        assert_eq!(
            refused_until(&db, ids[5]).await,
            None,
            "a 502 is no refusal"
        );

        let limited = of(6);
        assert_eq!(
            kinds(limited),
            [
                (Open, Fail, Some(R::Http)),
                (Read, Skip, Some(R::Dependency))
            ]
        );
        let o = limited[0];
        assert_eq!(
            (o.http_status, o.retry_after.as_deref(), o.server.as_deref()),
            (Some(429), Some("120"), Some("nginx"))
        );
        assert!(refused_until(&db, ids[6]).await.unwrap() >= at(T0 + 120_000));

        // The census time of each check, and its host.
        assert!(checked.rows.iter().all(|r| r.at_ms == T0 && r.host != 0));
    }
}

mod dial {
    use super::*;

    // Property: under replay mode `BrokenAaaa` (an AAAA address that refuses TCP, an A address that serves) every
    // census `open` row of three rounds has `tcp_v6 = port-closed`, `tcp_v4 = ok`, family v4, and `ms` equal to
    // `tcp_ms + tls_ms + upgrade_ms` (no TLS on `ws`). Source of truth: docs/spec/census.md#check-result (`ms`,
    // `tcp_v4`, `tcp_v6`), the outcome of each family that the operating system answered (RFC 8305 race).
    #[tokio::test]
    async fn both_families() {
        let db = TempDb::new().await;
        let net = Server::spawn(config(0, vec![Hostile::BrokenAaaa]))
            .await
            .unwrap();
        let (host, v6, v4) = net.broken_aaaa(0).unwrap();
        let mut hosts = Fixed::default();
        hosts.0.insert(host.clone(), vec![v6.ip(), v4.ip()]);
        relay(&db, &format!("ws://{host}:{}", v4.port()), "active", "up").await;
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, None);
        let store = db.store_as("census").await;
        let mut opens = Vec::new();
        for k in 0..3 {
            clock.set(T0 + k * PERIOD);
            let checked = census
                .round(&store, &clock, T0 + k * PERIOD, T0 + (k + 1) * PERIOD)
                .await
                .unwrap();
            opens.extend(
                checked
                    .rows
                    .into_iter()
                    .filter(|r| r.kind == CheckKind::Open),
            );
        }
        assert_eq!(opens.len(), 3);
        for o in &opens {
            assert_eq!(
                (o.status, o.tcp_v6, o.tcp_v4, o.family),
                (
                    CheckStatus::Ok,
                    Some(Tcp::PortClosed),
                    Some(Tcp::Ok),
                    Some(Family::V4)
                )
            );
            assert_eq!(
                o.ms,
                Some(o.tcp_ms.unwrap() + o.tls_ms.unwrap_or(0) + o.upgrade_ms.unwrap()),
                "{o:?}"
            );
            assert_eq!(
                o.ip,
                Some(match v4.ip() {
                    IpAddr::V4(a) => a.to_ipv6_mapped(),
                    IpAddr::V6(a) => a,
                })
            );
        }
    }
}

mod host {
    use super::*;

    // Property: a replay host with 40 relays, both roles, 2 simulated hours of 5-min rounds, each round stored as the
    // loop of rounds stores it: the census interval of the host is 60 min (each relay checked once in the first hour,
    // which collect leaves alone); in the second hour collect counts 12 connections to one relay and 1 to each of 30
    // others, and the census opens only what the host has left: 18, none to the relay at its 12 (a budget at 0 for
    // that relay). In each UTC clock hour the stored census `open` rows and the connections of collect are at most 12
    // per relay and 60 for the host, and together they are the hourly count of the budget. Source of truth:
    // docs/spec/census.md#pace, rules 2 and 6 (the 40-relay example; the connections of a clock hour counted from
    // `checks` are those of the budget), docs/spec/collect.md#limits, docs/EXIT.md#v0.3 row 11; the `checks` rows
    // counted with SQL, the hourly counts of `relay_status` read with `Coordination::host`, and the upgrades that the
    // replay relays counted.
    #[tokio::test]
    async fn budget_enforced() {
        let db = TempDb::new().await;
        let paths = (0..40).map(|i| (At::Exact(format!("/r{i}")), i)).collect();
        let net = Server::spawn_with_paths(config(40, Vec::new()), vec![paths])
            .await
            .unwrap();
        let port = net.addr(0).port();
        let mut hosts = Fixed::default();
        hosts
            .0
            .insert("many.test".into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        let mut ids = Vec::new();
        for i in 0..40 {
            ids.push(relay(&db, &format!("ws://many.test:{port}/r{i}"), "active", "up").await);
        }
        let host: u32 = u32::try_from(
            db.postgres()
                .query_one("SELECT id FROM host WHERE name = 'many.test'", &[])
                .await
                .unwrap()
                .get::<_, i32>(0),
        )
        .unwrap();
        let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, None);
        let store = db.store_as("census").await;
        let held = bigbrotr_census::cycle::start(&store).await.unwrap();

        let slice = 5 * MIN;
        let mut budget = Vec::new();
        for k in 0..24 {
            let started = T0 + k * slice;
            if k == 12 {
                // The end of hour 1, as the budget columns count it: the census alone.
                budget.push(coordination.host(host, at(started - 1)).await.unwrap());
                // collect, in the second hour: 12 to relay 0, 1 to each of relays 1 to 30.
                for _ in 0..12 {
                    coordination
                        .count_connection(ids[0], at(started))
                        .await
                        .unwrap();
                }
                for id in &ids[1..=30] {
                    coordination
                        .count_connection(*id, at(started))
                        .await
                        .unwrap();
                }
            }
            clock.set(started);
            let checked = census
                .round(&store, &clock, started, started + slice)
                .await
                .unwrap();
            let number = u32::try_from(k + 1).unwrap();
            commit(&db, &held, checked, number, started, started + slice).await;
        }
        budget.push(coordination.host(host, at(T0 + 119 * MIN)).await.unwrap());
        let collect = |relay: u32| {
            if relay == ids[0].0 {
                12
            } else if ids[1..=30].iter().any(|i| i.0 == relay) {
                1
            } else {
                0
            }
        };

        // The stored census rows: (relay, host, UTC hour, `open` rows, `skip` among them, `read` rows).
        let rows: Vec<(u32, u32, i64, u64, u64, u64)> = db
            .clickhouse()
            .query(
                "SELECT relay, host, intDiv(toUnixTimestamp64Milli(at), 3600000) * 3600000 AS hour, \
                   countIf(type = 'open'), countIf(type = 'open' AND status = 'skip'), countIf(type = 'read') \
                 FROM checks WHERE method < 128 GROUP BY relay, host, hour ORDER BY hour, relay",
            )
            .fetch_all()
            .await
            .unwrap();
        assert!(
            rows.iter().all(|r| r.1 == host && r.4 == 0 && r.5 == r.3),
            "{rows:?}"
        );
        let hour = |h: i64| rows.iter().filter(move |r| r.2 == h);
        // Hour 1: each relay once, 60 min apart in the interval; hour 2: 60 - 42 for the census, none to relay 0.
        assert_eq!(hour(T0).count(), 40);
        assert!(hour(T0).all(|r| r.3 == 1));
        assert!(hour(T0 + 60 * MIN).all(|r| r.0 != ids[0].0 && r.3 + collect(r.0) <= 12));
        let opens = |h: i64| hour(h).map(|r| r.3).sum::<u64>();
        assert_eq!((opens(T0), opens(T0 + 60 * MIN)), (40, 18));
        assert_eq!(rows.iter().map(|r| r.2).max(), Some(T0 + 60 * MIN));
        // The host in each hour: the census rows and collect's 42 are the count of the budget, at its ceiling of 60.
        let counted = |h: i64, collect: u64| i64::try_from(opens(h) + collect).unwrap();
        assert_eq!(
            (budget[0].conns_hour, budget[1].conns_hour),
            (counted(T0, 0), counted(T0 + 60 * MIN, 42))
        );
        assert_eq!(budget[1].conns_hour, 60);
        // Each stored `open` row reached its relay once: the counts are real connections.
        let upgrades: usize = (0..40).map(|i| net.counters(i).upgrades.len()).sum();
        assert_eq!(upgrades, 58);
    }

    // Property: after a 429 with `Retry-After: 120` the census opens nothing to that host for 120 s, whatever budget
    // is left: the other relays of the host in the same round, and every relay of the host in a round 60 s later, get
    // `open` and `read` `skip` `monitor` and reach no relay; after the pause the host is checked again. The pause is in
    // the rows of every relay of the host in PostgreSQL, for collect, from 120 s to 144 s (the spread of 20% never
    // shortens the relay's own value). Source of truth: docs/spec/census.md#refused, #pace rule 4, #cadence;
    // docs/spec/collect.md#backoff; `relay_status` read with SQL and the upgrades that the replay relays counted.
    #[tokio::test]
    async fn refused_wins() {
        pause_rounds().await;
    }
}

mod retry {
    use super::*;

    // Property: a pause that collect wrote for a host (`Coordination::pause_host`, as collect writes it) holds the
    // census too: its relays get `skip` `monitor` and no connection until the pause ends; and the pause that the census
    // writes after a refused answer is the one that collect reads (`Coordination::host`). Source of truth:
    // docs/spec/collect.md#backoff, rule 1 ("collect and census both obey"); the upgrades that the replay relays
    // counted.
    #[tokio::test]
    async fn pause_shared_by_roles() {
        pause_rounds().await;
    }
}

/// The rounds of `host::refused_wins` and `retry::pause_shared_by_roles`: one host refused by its relay `a` (429,
/// `Retry-After: 120`) with two more relays `b` and `c`, and one host `other` paused by collect for 120 s.
async fn pause_rounds() {
    let db = TempDb::new().await;
    let paths = vec![
        (At::Exact("/a".into()), 3),
        (At::Exact("/b".into()), 0),
        (At::Exact("/c".into()), 1),
    ];
    let net = Server::spawn_with_paths(
        config(
            3,
            vec![Hostile::Refuse(Refusal::Upgrade {
                status: 429,
                retry_after_s: Some(120),
                headers: Vec::new(),
            })],
        ),
        vec![paths],
    )
    .await
    .unwrap();
    let mut hosts = Fixed::default();
    for name in ["paused.test", "other.test"] {
        hosts
            .0
            .insert(name.into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    }
    let port = net.addr(3).port();
    // Registered in this order, so `a` has the lowest id and is checked first on its host.
    let a = relay(&db, &format!("ws://paused.test:{port}/a"), "active", "up").await;
    let b = relay(&db, &format!("ws://paused.test:{port}/b"), "active", "up").await;
    let c = relay(&db, &format!("ws://paused.test:{port}/c"), "active", "up").await;
    let other = relay(
        &db,
        &format!("ws://other.test:{}", net.addr(2).port()),
        "active",
        "up",
    )
    .await;
    let upgrades = |i: usize| net.counters(i).upgrades.len();
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    // collect's pause of `other`, as collect writes it.
    coordination
        .pause_host(other, at(T0), at(T0 + 120_000), 120)
        .await
        .unwrap();
    let clock = Manual::new(T0);
    let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
    let mut census = Checks::new(&dialer, None);
    let store = db.store_as("census").await;
    let paused = [
        (
            CheckKind::Open,
            CheckStatus::Skip,
            Some(CheckReason::Monitor),
        ),
        (
            CheckKind::Read,
            CheckStatus::Skip,
            Some(CheckReason::Monitor),
        ),
    ];

    let checked = census.round(&store, &clock, T0, T0 + PERIOD).await.unwrap();
    let rows = by_relay(&checked);
    assert_eq!(rows[&a.0][0].http_status, Some(429));
    for r in [b, c, other] {
        assert_eq!(kinds(&rows[&r.0]), paused, "{r:?}");
    }
    assert_eq!(
        (upgrades(3), upgrades(0), upgrades(1), upgrades(2)),
        (1, 0, 0, 0)
    );
    // The census pause, in every row of the host, as collect reads it.
    let until = refused_until(&db, b).await.unwrap();
    assert!(
        until >= at(T0 + 120_000) && until <= at(T0 + 144_000),
        "{until:?}"
    );
    assert_eq!(refused_until(&db, a).await, Some(until));
    let read = coordination.host(rows[&a.0][0].host, at(T0)).await.unwrap();
    assert_eq!(read.refused_until, Some(until));

    // 60 s later: both pauses run; nothing reaches either host.
    clock.set(T0 + MIN);
    let checked = census
        .round(&store, &clock, T0 + MIN, T0 + MIN + PERIOD)
        .await
        .unwrap();
    let rows = by_relay(&checked);
    for r in [a, b, c, other] {
        assert_eq!(kinds(&rows[&r.0]), paused, "{r:?}");
    }
    assert_eq!(
        (upgrades(3), upgrades(0), upgrades(1), upgrades(2)),
        (1, 0, 0, 0)
    );

    // After both pauses, and with `a` serving again: every relay is checked.
    net.set_hostile(3, None).unwrap();
    clock.set(T0 + 150_000);
    let checked = census
        .round(&store, &clock, T0 + 150_000, T0 + 150_000 + PERIOD)
        .await
        .unwrap();
    let rows = by_relay(&checked);
    for r in [a, b, c, other] {
        assert_eq!(rows[&r.0][0].status, CheckStatus::Ok, "{r:?}");
        assert_eq!(rows[&r.0][1].status, CheckStatus::Ok, "{r:?}");
    }
    assert_eq!(
        (upgrades(3), upgrades(0), upgrades(1), upgrades(2)),
        (2, 1, 1, 1)
    );
}

mod cycle {
    use bigbrotr_census::status;

    use super::*;

    // Property: 6 replay relays on 2 addresses and 3 relays on an address of a test CDN ranges file, each checked once
    // and stored through the census writer: the `census status` document counts 9 relays, 2 addresses and 1 CDN
    // address for the `active` relays, and none for the `dormant` ones. Source of truth: docs/spec/census.md#reading
    // (the addresses of the latest `open`, CDN apart) and #pace rule 3; the addresses typed here.
    #[tokio::test]
    async fn address_counts() {
        let db = TempDb::new().await;
        let mut hosts = Fixed::default();
        let mut nets: Vec<Handle> = Vec::new();
        for (n, ip) in [
            (1u8, Ipv4Addr::new(127, 0, 0, 1)),
            (2, Ipv4Addr::new(127, 0, 0, 2)),
            (3, Ipv4Addr::new(127, 0, 0, 3)),
        ] {
            let net = Server::spawn_on(ip, config(3, Vec::new())).await.unwrap();
            for i in 0..3 {
                let name = format!("a{n}r{i}.test");
                hosts.0.insert(name.clone(), vec![IpAddr::V4(ip)]);
                relay(
                    &db,
                    &format!("ws://{name}:{}", net.addr(i).port()),
                    "active",
                    "up",
                )
                .await;
            }
            nets.push(net);
        }
        let cdn = CdnRanges::parse("127.0.0.3/32 testcdn https://cdn.example/ranges\n").unwrap();
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, cdn).await;
        let mut census = Checks::new(&dialer, None);
        let store = db.store_as("census").await;
        let checked = census.round(&store, &clock, T0, T0 + PERIOD).await.unwrap();
        let opens: Vec<&CheckRow> = checked
            .rows
            .iter()
            .filter(|r| r.kind == CheckKind::Open)
            .collect();
        assert_eq!(opens.len(), 9);
        assert!(opens.iter().all(|r| r.status == CheckStatus::Ok));
        assert_eq!(opens.iter().filter(|r| r.cdn == "testcdn").count(), 3);
        let held = bigbrotr_census::cycle::start(&store).await.unwrap();
        commit(&db, &held, checked, 1, T0, T0 + PERIOD).await;

        let addresses = status::addresses(&store).await.unwrap();
        let read = store.census_status().await.unwrap();
        let doc = status::document(&read, &addresses, T0);
        assert_eq!(doc.registry.relays, 9);
        assert_eq!((doc.active.addresses, doc.active.addresses_cdn), (2, 1));
        assert_eq!((doc.dormant.addresses, doc.dormant.addresses_cdn), (0, 0));
    }
}

mod scope {
    use bigbrotr_core::url::{RelayUrl, canonical};

    use super::*;

    /// One interval of 30 min of a census on three replay relays, each on a host of its own: 0 and 1 `active`, 2
    /// `dormant` with its re-check 10 min into the interval. `listed` names the relays of the list of `[collect]
    /// relays`; `None` is `"discovered"`. The 6 rounds of 5 min of the interval are stored as the loop of rounds stores
    /// them. Returns, for each relay, its stored `open` rows, its stored `read` rows and the upgrades that its replay
    /// relay counted.
    async fn interval(listed: Option<&[usize]>) -> Vec<(u64, u64, usize)> {
        let db = TempDb::new().await;
        let net = Server::spawn(config(3, Vec::new())).await.unwrap();
        let mut hosts = Fixed::default();
        let mut ids = Vec::new();
        let mut urls: Vec<RelayUrl> = Vec::new();
        for (i, (state, health)) in [("active", "up"), ("active", "up"), ("dormant", "down")]
            .into_iter()
            .enumerate()
        {
            let name = format!("s{i}.test");
            hosts
                .0
                .insert(name.clone(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
            let url = format!("ws://{name}:{}", net.addr(i).port());
            ids.push(relay(&db, &url, state, health).await);
            urls.push(canonical(&url).unwrap());
        }
        db.postgres()
            .execute(
                "UPDATE relay SET recheck_at = $1 WHERE id = $2",
                &[&at(T0 + 10 * MIN), &i32::try_from(ids[2].0).unwrap()],
            )
            .await
            .unwrap();
        let list: Option<Vec<RelayUrl>> =
            listed.map(|l| l.iter().map(|i| urls[*i].clone()).collect());
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, list.as_deref());
        let store = db.store_as("census").await;
        let held = bigbrotr_census::cycle::start(&store).await.unwrap();
        let slice = 5 * MIN;
        for k in 0..6 {
            let started = T0 + k * slice;
            clock.set(started);
            let mut checked = census
                .round(&store, &clock, started, started + slice)
                .await
                .unwrap();
            let dormant = std::mem::take(&mut checked.dormant);
            let number = u32::try_from(k + 1).unwrap();
            commit(&db, &held, checked, number, started, started + slice).await;
            census.stored(dormant);
        }
        let rows: Vec<(u32, u64, u64)> = db
            .clickhouse()
            .query(
                "SELECT relay, countIf(type = 'open'), countIf(type = 'read') FROM checks WHERE method < 128 \
                 GROUP BY relay",
            )
            .fetch_all()
            .await
            .unwrap();
        ids.iter()
            .enumerate()
            .map(|(i, id)| {
                let (open, read) = rows
                    .iter()
                    .find(|r| r.0 == id.0)
                    .map_or((0, 0), |r| (r.1, r.2));
                (open, read, net.counters(i).upgrades.len())
            })
            .collect()
    }

    // Property: with `relays = [list]` the rounds of one interval of 30 min check only the listed relays: the listed
    // `active` relay has one `open` and one `read` row and its replay relay one upgrade; the `active` relay and the
    // `dormant` relay that the list does not name, both due in that interval, have no row and no upgrade. Source of
    // truth: docs/spec/census.md#scope ("the census measures only the listed relays"), #cadence (every 30 min, the
    // dormant re-check at its `recheck_at`), #pace rule 1; the rows counted with SQL and the upgrades that the replay
    // relays counted.
    #[tokio::test]
    async fn a_list_checks_only_its_relays() {
        assert_eq!(
            interval(Some(&[0])).await,
            [(1, 1, 1), (0, 0, 0), (0, 0, 0)]
        );
    }

    // Property: a listed `dormant` relay gets its re-check under a list, and the `active` relays that the list does not
    // name get no check. Source of truth: docs/spec/census.md#scope (the listed relays are measured), #cadence (the
    // dormant re-check at its `recheck_at`); the rows counted with SQL and the upgrades that the replay relays counted.
    #[tokio::test]
    async fn a_listed_dormant_relay_is_checked_again() {
        assert_eq!(
            interval(Some(&[2])).await,
            [(0, 0, 0), (0, 0, 0), (1, 1, 1)]
        );
    }

    // Property: with `relays = "discovered"` the same rounds check every `active` relay once and the `dormant` relay
    // once, at its re-check. Source of truth: docs/spec/census.md#scope ("measures every active relay of the registry,
    // and runs the dormant re-check on dormant relays"), #cadence; the rows counted with SQL and the upgrades that the
    // replay relays counted.
    #[tokio::test]
    async fn discovered_checks_every_relay() {
        assert_eq!(interval(None).await, [(1, 1, 1), (1, 1, 1), (1, 1, 1)]);
    }
}

/// The part of the census in the limits that it shares with collect (docs/spec/census.md#pace, rules 2 and 3): the
/// sockets of one address and the requests of one host, for the checks of a round and for a validation attempt.
mod pace {
    use std::pin::pin;

    use bigbrotr_census::validate::{self, Outcome};
    use bigbrotr_core::url::{RelayUrl, canonical};
    use tokio::sync::watch;
    use tokio::time::Instant as Tick;

    use super::*;

    /// A clock that moves only in `Stepped::run`, and only while the work that it runs waits on a sleep of the clock.
    struct Stepped {
        now: watch::Sender<Duration>,
        /// The end of each sleep that waits now.
        ends: Arc<watch::Sender<Vec<Duration>>>,
    }

    impl Stepped {
        fn new() -> Arc<Stepped> {
            Arc::new(Stepped {
                now: watch::Sender::new(Duration::ZERO),
                ends: Arc::new(watch::Sender::new(Vec::new())),
            })
        }

        /// Runs `work` to its end. Each time it waits on a sleep of the clock, `read` reads the relays and the clock
        /// moves to the end of the first sleep. Returns the output of `work` and each reading with the time of the
        /// clock at it, the last one at the end of `work`. The clock stands still between two readings, so an upgrade
        /// or a request that a reading shows for the first time came at the time of that reading: the work sleeps, or
        /// ends, only after the answer of its relay, which the relay counts before it sends it.
        async fn run<T, S>(
            &self,
            work: impl Future<Output = T>,
            mut read: impl FnMut() -> S,
        ) -> (T, Vec<(Duration, S)>) {
            let mut work = pin!(work);
            let mut ends = self.ends.subscribe();
            let mut seen = Vec::new();
            loop {
                let step = async {
                    tokio::select! {
                        biased;
                        out = &mut work => Some(out),
                        _ = ends.wait_for(|e| !e.is_empty()) => None,
                    }
                };
                let step = tokio::time::timeout(DEADLINE, step)
                    .await
                    .unwrap_or_else(|_| panic!("the work neither ended nor slept"));
                seen.push((self.now(), read()));
                let Some(out) = step else {
                    let first = self.ends.borrow().iter().copied().min().unwrap();
                    self.now.send_replace(first);
                    continue;
                };
                return (out, seen);
            }
        }
    }

    impl Clock for Stepped {
        fn now(&self) -> Duration {
            *self.now.borrow()
        }

        fn unix_ms(&self) -> i64 {
            T0 + i64::try_from(self.now().as_millis()).unwrap()
        }

        fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let end = self.now() + wait;
            let mut now = self.now.subscribe();
            self.ends.send_modify(|e| e.push(end));
            let asleep = Asleep {
                ends: Arc::clone(&self.ends),
                end,
            };
            Box::pin(async move {
                let _asleep = asleep;
                // The sender lives as long as the clock, which the table holds.
                let _ = now.wait_for(|now| *now >= end).await;
            })
        }
    }

    /// A sleep of `Stepped` that waits: its end leaves the list when the sleep ends or is dropped.
    struct Asleep {
        ends: Arc<watch::Sender<Vec<Duration>>>,
        end: Duration,
    }

    impl Drop for Asleep {
        fn drop(&mut self) {
            self.ends.send_modify(|e| {
                if let Some(i) = e.iter().position(|end| *end == self.end) {
                    e.swap_remove(i);
                }
            });
        }
    }

    /// The upgrades of the three relays of `one_host`, then their `REQ`s, as the relays counted them.
    fn upgrades_and_reqs(net: &Handle) -> Vec<usize> {
        let counters: Vec<_> = (0..3).map(|i| net.counters(i)).collect();
        let upgrades = counters.iter().map(|c| c.upgrades.len());
        upgrades
            .chain(counters.iter().map(|c| c.reqs.len()))
            .collect()
    }

    /// The time of the first reading that shows each count above 0, in ms of the clock.
    fn first_times(seen: &[(Duration, Vec<usize>)]) -> Vec<u128> {
        (0..seen[0].1.len())
            .map(|i| {
                seen.iter()
                    .find(|(_, counts)| counts[i] > 0)
                    .map(|(at, _)| at.as_millis())
                    .unwrap_or_else(|| panic!("count {i} stayed 0"))
            })
            .collect()
    }

    /// Three replay relays on the paths `/a`, `/b` and `/c` of one host, `one.test` on 127.0.0.1, and their URLs.
    async fn one_host() -> (Handle, Fixed, Vec<RelayUrl>) {
        let paths = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(i, p)| (At::Exact(format!("/{p}")), i))
            .collect();
        let net = Server::spawn_with_paths(config(3, Vec::new()), vec![paths])
            .await
            .unwrap();
        let mut hosts = Fixed::default();
        hosts
            .0
            .insert("one.test".into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        let port = net.addr(0).port();
        let urls = ["a", "b", "c"]
            .iter()
            .map(|p| canonical(&format!("ws://one.test:{port}/{p}")).unwrap())
            .collect();
        (net, hosts, urls)
    }

    /// The most sockets that the checks of one round held at once to 12 silent relays, each on a host of its own on
    /// 127.0.0.1 and each due; the address is in the CDN ranges when `cdn`. A relay holds its socket from its upgrade
    /// until the test ends its read with a `CLOSED`. The test sends it to the relays that got their `REQ` once every
    /// check counted its connection in PostgreSQL, which a check does before its dial, and `wave` relays wait, or every
    /// relay got its `REQ`. Counted at each upgrade: the relays upgraded by then whose read the test had not ended, the
    /// relay of the upgrade with them.
    async fn held_at_once(cdn: bool, wave: usize) -> usize {
        const RELAYS: usize = 12;
        let db = TempDb::new().await;
        let net = Server::spawn(config(0, vec![Hostile::NoEose; RELAYS]))
            .await
            .unwrap();
        let mut hosts = Fixed::default();
        for i in 0..RELAYS {
            let name = format!("h{i}.test");
            hosts
                .0
                .insert(name.clone(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
            relay(
                &db,
                &format!("ws://{name}:{}", net.addr(i).port()),
                "active",
                "up",
            )
            .await;
        }
        let ranges = if cdn {
            CdnRanges::parse("127.0.0.1/32 testcdn https://cdn.example/ranges\n").unwrap()
        } else {
            CdnRanges::default()
        };
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, ranges).await;
        let mut census = Checks::new(&dialer, None);
        let store = db.store_as("census").await;
        // The instant just before the test ended the read of each relay, on the clock of the upgrades of replay.
        let mut ended: Vec<Option<Tick>> = vec![None; RELAYS];
        let end_reads = async {
            let first = Instant::now();
            while ended.iter().any(Option::is_none) {
                assert!(first.elapsed() < DEADLINE, "a relay got no REQ");
                let waiting: Vec<usize> = (0..RELAYS)
                    .filter(|i| ended[*i].is_none() && !net.counters(*i).reqs.is_empty())
                    .collect();
                let asked = RELAYS - ended.iter().filter(|e| e.is_none()).count() + waiting.len();
                let counted: i64 = db
                    .postgres()
                    .query_one(
                        "SELECT count(*) FROM relay_status WHERE conns_hour > 0",
                        &[],
                    )
                    .await
                    .unwrap()
                    .get(0);
                let dialing = usize::try_from(counted).unwrap() == RELAYS;
                if dialing && (waiting.len() >= wave || asked == RELAYS) {
                    for i in waiting {
                        ended[i] = Some(Tick::now());
                        net.closed(i, "error: the test ends the read");
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let (checked, ()) = tokio::join!(census.round(&store, &clock, T0, T0 + PERIOD), end_reads);
        let opened = checked
            .unwrap()
            .rows
            .iter()
            .filter(|r| r.kind == CheckKind::Open && r.status == CheckStatus::Ok)
            .count();
        assert_eq!(opened, RELAYS);
        let upgraded: Vec<Tick> = (0..RELAYS)
            .map(|i| {
                let upgrades = net.counters(i).upgrades;
                assert_eq!(upgrades.len(), 1, "relay {i}");
                upgrades[0]
            })
            .collect();
        let ended: Vec<Tick> = ended.into_iter().map(Option::unwrap).collect();
        upgraded
            .iter()
            .map(|at| {
                (0..RELAYS)
                    .filter(|i| upgraded[*i] <= *at && ended[*i] > *at)
                    .count()
            })
            .max()
            .unwrap()
    }

    // Property: the checks of a round hold at most 4 sockets on one address outside the CDN ranges: 12 due relays,
    // each on a host of its own on 127.0.0.1 and each holding its socket until the test ends its read, are never more
    // than 4 open at once, and 4 are. Source of truth: docs/spec/census.md#pace rule 3 (census 4 other sockets per
    // address), docs/spec/collect.md#limits (the census column); the upgrades that the replay relays counted, against
    // the instants at which the test ended each read.
    #[tokio::test]
    async fn four_sockets_on_one_address() {
        assert_eq!(held_at_once(false, 4).await, 4);
    }

    // Property: on an address inside the CDN ranges the same 12 relays are open at once: the address has no socket
    // cap. Source of truth: docs/spec/census.md#pace rule 3 ("exempt from the per-address socket cap"); the upgrades
    // that the replay relays counted.
    #[tokio::test]
    async fn a_cdn_address_has_no_socket_cap() {
        assert_eq!(held_at_once(true, 12).await, 12);
    }

    // Property: the checks of a round give one host at most 2 requests in any minute: of three due relays of one host,
    // checked 1 s apart, the third gets its `REQ` 60 s after the first, in the next minute. Each relay upgrades at the
    // instant of its `REQ`: no socket waits open and idle for its request, which a relay or a proxy can close. Source
    // of truth: the census column of docs/spec/collect.md#limits (requests 2 a minute), docs/spec/census.md#pace rule 2
    // (1 s between two starts on a host); the upgrades and `REQ`s that the replay relays counted, read at each time of a
    // clock that moves only while the census waits on it.
    #[tokio::test]
    async fn two_requests_a_minute_to_one_host() {
        let db = TempDb::new().await;
        let (net, hosts, urls) = one_host().await;
        for url in &urls {
            relay(&db, url.as_str(), "active", "up").await;
        }
        let clock = Stepped::new();
        let dialer = net_on(&db, clock.clone(), hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, None);
        let store = db.store_as("census").await;
        let census_clock = Manual::new(T0);
        let reqs = || upgrades_and_reqs(&net);
        let (checked, seen) = clock
            .run(census.round(&store, &census_clock, T0, T0 + PERIOD), reqs)
            .await;
        let checked = checked.unwrap();
        assert_eq!(checked.rows.len(), 6);
        assert!(checked.rows.iter().all(|r| r.status == CheckStatus::Ok));
        assert_eq!(seen.last().unwrap().1, [1; 6]);
        // Each relay upgrades at the instant of its `REQ`: the third waits for the room of its `REQ` before its open.
        assert_eq!(first_times(&seen), [0, 1_000, 60_000, 0, 1_000, 60_000]);
    }

    // Property: a validation attempt of the census takes its request under the same ceiling: three attempts in a row
    // on three URLs of one host send their `REQ`s at 0, 200 ms (the pace of the census opens) and 60 s, each at the
    // instant of its upgrade, and all pass. Source of truth: the census column of docs/spec/collect.md#limits (requests
    // 2 a minute), docs/spec/census.md#pace rule 6 (one open every 200 ms at the default key); the upgrades and `REQ`s
    // that the replay relays counted, read at each time of a clock that moves only while the census waits on it.
    #[tokio::test]
    async fn a_validation_attempt_takes_the_census_ceiling() {
        let db = TempDb::new().await;
        let (net, hosts, urls) = one_host().await;
        let clock = Stepped::new();
        let dialer = net_on(&db, clock.clone(), hosts, CdnRanges::default()).await;
        // On the heap: three attempts in a row make a future of 21 kB.
        let attempts = Box::pin(async {
            let mut outcomes = Vec::new();
            for url in &urls {
                outcomes.push(validate::attempt(&dialer, url, T0).await);
            }
            outcomes
        });
        let reqs = || upgrades_and_reqs(&net);
        let (outcomes, seen) = clock.run(attempts, reqs).await;
        assert_eq!(outcomes, [Outcome::Passed; 3]);
        assert_eq!(seen.last().unwrap().1, [1; 6]);
        assert_eq!(first_times(&seen), [0, 200, 60_000, 0, 200, 60_000]);
    }
}
