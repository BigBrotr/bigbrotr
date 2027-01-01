//! The `open` + `read` checks of the census on replay relays and the engines of compose.yaml
//! (docs/spec/census.md#checks, #check-result, #pace; docs/spec/collect.md#limits): one database per test, the census
//! user, the relays on loopback reached by names of a fixed resolver, the time of the census on a clock that the test
//! moves. The checks are SQL and replay counters read here, never values read from the census.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "common/clock.rs"]
mod clock;

use std::collections::HashMap;
use std::future::Future;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_census::alias::Tester;
use bigbrotr_census::checks::{Checked, Checks, Net};
use bigbrotr_census::cycle::Held;
use bigbrotr_census::epochs::Epochs;
use bigbrotr_core::RelayId;
use bigbrotr_core::doc::{CheckStatus, Health, Verdict};
use bigbrotr_core::pace::{OPEN_READ_MS, OwnHosts};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_net::addr::{CdnRanges, Clock, Table};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::{At, Config, Handle, Header, Hostile, RATE_NOTICE, Rate, Refusal, Server};
use bigbrotr_store::chain;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup::Relays;
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::{CheckKind, CheckRow, Family, RoundRow, Tcp};
use clock::{Going, STILL, Virtual};
use tokio::sync::{mpsc, watch};

/// 2026-12-09 22:00:00 UTC: an hour boundary and a slice boundary.
const T0: i64 = 1_796_853_600_000;
const SEC: i64 = 1_000;
const MIN: i64 = 60 * SEC;
/// One whole interval of 30 min: every `active` relay of a host of up to 20 relays is due once in it.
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

/// The dialer of the checks of a census on `db` at the clock `census`, with `hosts` as the resolver and `cdn` as the
/// CDN ranges.
async fn dialer(db: &TempDb, census: &Manual, hosts: Fixed, cdn: CdnRanges) -> Net<Fixed> {
    net_on(db, Arc::new(Virtual::new(census)), hosts, cdn).await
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
            "INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, discovered_at, \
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

/// The rows of each relay, by relay: `open`, `read`, `http` when it is due, `nip11`, in the order of the round. The rows
/// of a host, which name no relay, are for the tests of `monitor.rs`.
fn by_relay(c: &Checked) -> HashMap<u32, Vec<&CheckRow>> {
    let mut out: HashMap<u32, Vec<&CheckRow>> = HashMap::new();
    for r in c.rows.iter().filter(|r| r.relay != 0) {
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
            "SELECT refused_until FROM relay_status WHERE relay_url_id = $1",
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
/// rounds (`Epochs`, the copies read on the session of the census lock) with its `rounds` row. No relay of these tests
/// has a NIP-11 document.
async fn commit(
    db: &TempDb,
    held: &Held,
    checked: Checked,
    number: u32,
    started: i64,
    finished: i64,
) {
    assert!(checked.documents.is_empty());
    let (rows, mut sent) = mpsc::channel(1);
    let mut epochs = Epochs::new(rows, watch::channel(None).1, number);
    let mut round = epochs.open().await.unwrap();
    round.checks(held.lock(), checked.rows).await.unwrap();
    let row = RoundRow {
        started_ms: started,
        finished_ms: finished,
        canary_ok: true,
        unknown: false,
        subjects: round.subjects(),
        families: None,
        vantage: String::new(),
        vantage_asn: None,
        clock_offset_s: None,
    };
    round.send(row, |_| Health::Unknown).await.unwrap();
    db.census_writer()
        .await
        .commit_census(&mut sent.try_recv().unwrap())
        .await
        .unwrap();
}

mod monitor {
    use super::*;

    // Property: replay relays that answer `EOSE`, an `AUTH` challenge with `EOSE`, `CLOSED auth-required:`, TCP
    // refused, HTTP 502, HTTP 429 with `Retry-After`, and silence give the rows of docs/spec/census.md#check-result:
    // `open` `ok` with its phases, family and address, or `fail` with its reason, HTTP status and kept headers; `read`
    // `ok` with its time and events, `auth_challenge` 1 after a challenge, `fail` `auth-required` with the text, `fail`
    // `timeout` for silence (10 s), and `skip` `dependency` after a failed `open`. The 429 pauses its host in
    // PostgreSQL for at least its 120 s. Each relay has its `nip11` check too, whatever its `open` gave: a document,
    // `fail` with HTTP 404 of a relay with none, with the reason of a closed port, and `skip` `monitor` in the pause.
    // Source of truth: the field table, the reason list and the `refused` table of docs/spec/census.md#check-result;
    // the `read` and `nip11` rows of docs/spec/census.md#checks; `relay_status` read with SQL. The replay set has no
    // mode that sends an `AUTH` challenge and then `CLOSED auth-required:` (#669): the two halves are two relays.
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
            ids.push(relay(&db, &url, "active", "unknown").await);
        }
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, STILL, None);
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
        let of = |i: usize| &rows[&ids[i].0][..2];
        use CheckKind::{Http, Nip11, Open, Read};
        use CheckReason as R;
        use CheckStatus::{Fail, Ok, Skip};
        let nip11: Vec<_> = [0, 1, 3, 4, 5, 6]
            .map(|i| rows[&ids[i].0][3])
            .map(|r| (r.kind, r.status, r.reason.unwrap(), r.http_status))
            .into();
        // The `http` row: the status of the upgrade, or `skip` `dependency` after a failed `open`.
        let http: Vec<_> = (0..7)
            .map(|i| rows[&ids[i].0][2])
            .map(|r| (r.kind, r.status, r.reason, r.http_status))
            .collect();
        let upgraded = (Http, Ok, None, Some(101));
        let no_open = (Http, Skip, Some(R::Dependency), None);
        assert_eq!(
            http,
            [
                upgraded, no_open, upgraded, upgraded, upgraded, no_open, no_open
            ]
        );
        let none = (Nip11, Fail, R::Http, Some(404));
        let closed = (Nip11, Fail, R::PortClosed, None);
        let paused = (Nip11, Skip, R::Monitor, None);
        assert_eq!(nip11, [none, closed, none, none, none, paused]);
        // The replay relay that asks for `AUTH` says so in a document.
        let found: Vec<_> = checked.documents.iter().map(|f| f.row().relay).collect();
        assert_eq!(found, [ids[2].0]);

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

    // Property: the `read` of a check asks for kinds, as a client does: a relay that refuses a filter with no kinds
    // with `CLOSED blocked:` gives a `read` `ok` with its time, the time of `rtt-read`, and its one event. Source of
    // truth: the `read` row of docs/spec/census.md#checks; the filter that the relay read, from its counters; the
    // relay refuses the open filter by the policy of khatru.
    #[tokio::test]
    async fn read_asks_with_kinds() {
        let db = TempDb::new().await;
        let net = Server::spawn(Config {
            corpus: bigbrotr_replay::fixtures::synthetic(3),
            ..config(0, vec![Hostile::RefuseOpen])
        })
        .await
        .unwrap();
        let hosts = Fixed(HashMap::from([(
            "haven.test".to_owned(),
            vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
        )]));
        let url = format!("ws://haven.test:{}", net.addr(0).port());
        let id = relay(&db, &url, "active", "unknown").await;
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, STILL, None);
        let store = db.store_as("census").await;
        let checked = census.round(&store, &clock, T0, T0 + PERIOD).await.unwrap();
        let read = by_relay(&checked)[&id.0][1];
        assert_eq!((read.kind, read.status), (CheckKind::Read, CheckStatus::Ok));
        assert_eq!((read.ms.is_some(), read.events), (true, Some(1)));
        let asked = &net.counters(0).reqs[0].filters[0];
        let kinds = asked.kinds.as_ref().unwrap();
        assert_eq!(
            kinds.iter().map(|k| k.0).collect::<Vec<_>>(),
            [0, 1, 3, 10002]
        );
        assert_eq!(asked.limit, Some(1));
    }

    // Property: the `open` `fail` row of a dial that connected TCP and then failed (HTTP 429; an answer to the
    // `ClientHello` that is no TLS) holds the address that the relay serves on, its family, and the provider of the CDN
    // range that holds it, empty outside every range; a dial that reached no address (a closed port, a name that does
    // not exist) holds none of the three. Source of truth: the `open` row of docs/spec/census.md#checks, the `family`,
    // `ip` and `cdn` rows of docs/spec/census.md#check-result; the addresses and the range typed here. Hostile: the
    // refusal and the answer that is no TLS.
    #[tokio::test]
    async fn failed_open_holds_its_address() {
        let db = TempDb::new().await;
        let refuse = || {
            Hostile::Refuse(Refusal::Upgrade {
                status: 429,
                retry_after_s: None,
                headers: Vec::new(),
            })
        };
        let (a, b) = (Ipv4Addr::new(127, 0, 0, 2), Ipv4Addr::new(127, 0, 0, 3));
        let plain = Server::spawn_on(a, config(0, vec![refuse()]))
            .await
            .unwrap();
        // 0 is closed, 1 refuses.
        let edge = Server::spawn_on(b, config(1, vec![refuse()]))
            .await
            .unwrap();
        edge.kill(0).await;
        // It answers the `ClientHello` with no TLS record and holds the socket until the client ends it.
        let no_tls = TcpListener::bind((b, 0)).unwrap();
        let tls = no_tls.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut socket, _) = no_tls.accept().unwrap();
            let _ = socket.read(&mut [0; 512]);
            let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
            let _ = socket.read_to_end(&mut Vec::new());
        });
        use CheckReason as R;
        let port = |net: &Handle, i| net.addr(i).port();
        // Scheme, port, address of the name (`None`: no such name), reason, address and `cdn` of the row.
        let cases = [
            ("ws", port(&plain, 0), Some(a), R::Http, Some((a, ""))),
            ("ws", port(&edge, 1), Some(b), R::Http, Some((b, "testcdn"))),
            ("wss", tls, Some(b), R::Tls, Some((b, "testcdn"))),
            ("ws", port(&edge, 0), Some(b), R::PortClosed, None),
            ("ws", port(&edge, 1), None, R::NoName, None),
        ];
        let mut hosts = Fixed::default();
        let mut ids = Vec::new();
        for (i, (scheme, port, ip, ..)) in cases.iter().enumerate() {
            let name = format!("f{i}.test");
            let url = format!("{scheme}://{name}:{port}");
            hosts.0.extend(ip.map(|ip| (name, vec![IpAddr::V4(ip)])));
            ids.push(relay(&db, &url, "active", "up").await);
        }
        let cdn = CdnRanges::parse("127.0.0.3/32 testcdn https://cdn.example/ranges\n").unwrap();
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, cdn).await;
        let store = db.store_as("census").await;
        let checked = Checks::new(&dialer, STILL, None)
            .round(&store, &Going(&clock), T0, T0 + PERIOD)
            .await
            .unwrap();
        let rows = by_relay(&checked);
        for (id, (.., reason, address)) in ids.iter().zip(cases) {
            let open = rows[&id.0][0];
            assert_eq!(
                (open.kind, open.status, open.reason),
                (CheckKind::Open, CheckStatus::Fail, Some(reason)),
                "{open:?}"
            );
            assert_eq!(
                (open.ip, open.family, open.cdn.as_str()),
                match address {
                    Some((ip, cdn)) => (Some(ip.to_ipv6_mapped()), Some(Family::V4), cdn),
                    None => (None, None, ""),
                },
                "{open:?}"
            );
        }
    }
}

/// The day counters of the refusal measure (docs/spec/collect.md#limits) that the checks write.
mod counters {
    use super::*;

    /// `requests_day` and `refusals_day` as JSON text of the `relay_status` row of `relay`.
    async fn day(db: &TempDb, relay: RelayId) -> (i32, Option<String>) {
        let row = db
            .postgres()
            .query_one(
                "SELECT requests_day, refusals_day::text FROM relay_status WHERE relay_url_id = $1",
                &[&i32::try_from(relay.0).unwrap()],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    }

    /// The rows with a request or a refusal.
    async fn asked_rows(db: &TempDb) -> i64 {
        db.postgres()
            .query_one(
                "SELECT count(*) FROM relay_status WHERE requests_day > 0 OR refusals_day IS NOT NULL",
                &[],
            )
            .await
            .unwrap()
            .get(0)
    }

    // Property: each `REQ` of a check counts one request of its relay that day, and each refused answer one refusal by
    // its answer: `rate-limited` for a `CLOSED rate-limited:` on the open socket, `notice_rate` for a `NOTICE` about
    // the rate, and `429`, `403` or `503` (with `Retry-After`) for a refused upgrade. A failed upgrade (HTTP 502) and a
    // closed port count no request and no refusal. The checks send no statement for them: the rows get them with
    // `Net::write_asks`. Hostile: the refusals themselves; restricted: the census store is the ClickHouse user
    // `census`. Source of truth: docs/spec/collect.md#limits, the refusal measure (the answers counted); the day
    // counters of docs/spec/data.md#postgresql; `relay_status` read with SQL.
    #[tokio::test]
    async fn day_counters() {
        let db = TempDb::new().await;
        let refuse = |status| {
            Hostile::Refuse(Refusal::Upgrade {
                status,
                retry_after_s: Some(120),
                headers: Vec::new(),
            })
        };
        // What each relay does, and its counts; relay 4 has its port closed.
        let relays = [
            (Hostile::NoEose, 1, None),
            (
                Hostile::Refuse(Refusal::RateLimited { per_minute: 0 }),
                1,
                Some("rate-limited"),
            ),
            (refuse(429), 0, Some("429")),
            (refuse(502), 0, None),
            (Hostile::NoEose, 0, None),
            (refuse(403), 0, Some("403")),
            (refuse(503), 0, Some("503")),
            (
                Hostile::Refuse(Refusal::Notice(RATE_NOTICE)),
                1,
                Some("notice_rate"),
            ),
        ];
        let modes = relays.iter().map(|(mode, ..)| mode.clone()).collect();
        let net = Server::spawn(config(0, modes)).await.unwrap();
        net.kill(4).await;
        net.set_hostile(0, None).unwrap();
        let mut hosts = Fixed::default();
        let mut ids = Vec::new();
        for i in 0..relays.len() {
            let name = format!("c{i}.test");
            hosts
                .0
                .insert(name.clone(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
            let url = format!("ws://{name}:{}", net.addr(i).port());
            ids.push(relay(&db, &url, "active", "up").await);
        }
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let store = db.store_as("census").await;
        let checked = Checks::new(&dialer, STILL, None)
            .round(&store, &Going(&clock), T0, T0 + PERIOD)
            .await
            .unwrap();
        // `open`, `read`, `http` and `nip11`.
        assert!(by_relay(&checked).values().all(|rows| rows.len() == 4));
        assert_eq!(by_relay(&checked).len(), relays.len());
        assert_eq!(asked_rows(&db).await, 0, "a statement of a check");
        dialer.write_asks().await;
        for (id, (mode, requests, answer)) in ids.iter().zip(&relays) {
            let refused = answer.map(|a| format!("{{\"{a}\": 1}}"));
            assert_eq!(day(&db, *id).await, (*requests, refused), "{mode:?}");
        }
    }

    // Property: a check whose dial never reached the relay costs nothing of the budgets of the relay and its host, and
    // stays in the count of the day: the name has no address, the dial guard refuses the address, nobody listens at the
    // port. One that the relay answers with HTTP 502 costs its connections. Source of truth: docs/spec/collect.md#limits
    // ("A connection whose dial never reached the relay"); the rows read with SQL, and the time of the clock.
    #[tokio::test]
    async fn a_dial_that_reaches_nothing_costs_nothing() {
        let db = TempDb::new().await;
        let bad = Hostile::Refuse(Refusal::Upgrade {
            status: 502,
            retry_after_s: None,
            headers: Vec::new(),
        });
        let net = Server::spawn(config(0, vec![bad.clone(), bad]))
            .await
            .unwrap();
        net.kill(1).await;
        let mut hosts = Fixed::default();
        let ip = |i: usize| net.addr(i).ip();
        let private = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let mut ids = Vec::new();
        for (name, ip, i) in [
            ("answers", Some(ip(0)), 0),
            ("closed", Some(ip(1)), 1),
            ("private", Some(private), 0),
            ("nowhere", None, 0),
        ] {
            let host = format!("{name}.test");
            let url = format!("ws://{host}:{}", net.addr(i).port());
            hosts.0.extend(ip.map(|ip| (host, vec![ip])));
            ids.push(relay(&db, &url, "active", "up").await);
        }
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let store = db.store_as("census").await;
        Checks::new(&dialer, STILL, None)
            .round(&store, &Going(&clock), T0, T0 + PERIOD)
            .await
            .unwrap();
        dialer.write_asks().await;
        for (id, takes) in ids.iter().zip([true, false, false, false]) {
            let row = db
                .postgres()
                .query_one(
                    "SELECT s.conns_day, s.conns_full > $2, h.conns_full > $2 FROM relay_status s \
                     JOIN relay_url r ON r.id = s.relay_url_id JOIN host h ON h.id = r.host WHERE r.id = $1",
                    &[&i32::try_from(id.0).unwrap(), &at(clock.now())],
                )
                .await
                .unwrap();
            assert!(row.get::<_, i32>(0) >= 1, "{id:?}");
            assert_eq!((row.get(1), row.get(2)), (takes, takes), "{id:?}");
        }
    }

    // Property: a check of a relay that was up counts among the dials by which the census knows a path that works: one
    // that the relay answers and one whose port is closed passed. One that made no connection does not count, and neither
    // does the check of a relay that was down or that nobody checked yet. Source of truth:
    // docs/spec/collect.md#learned-pace ("The counts"), by hand.
    #[tokio::test]
    async fn the_checks_of_relays_that_were_up_are_counted() {
        let db = TempDb::new().await;
        let net = Server::spawn(config(2, Vec::new())).await.unwrap();
        net.kill(1).await;
        let mut hosts = Fixed::default();
        for (name, i, health) in [
            ("answers", 0, "up"),
            ("closed", 1, "up"),
            ("nowhere", 0, "up"),
            ("down", 0, "down"),
            ("new", 0, "unknown"),
        ] {
            let host = format!("{name}.test");
            let url = format!("ws://{host}:{}", net.addr(i).port());
            if name != "nowhere" {
                hosts.0.insert(host, vec![net.addr(i).ip()]);
            }
            relay(&db, &url, "active", health).await;
        }
        let census = Manual::new(T0);
        let clock: Arc<dyn Clock> = Arc::new(Virtual::new(&census));
        let table = Table::new(Arc::clone(&clock), &NetMetrics::default());
        let dialer = Net::new(
            Guard::default(),
            hosts,
            table.clone(),
            clock,
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            Duration::from_millis(200),
        );
        let store = db.store_as("census").await;
        let checked = Checks::new(&dialer, STILL, None)
            .round(&store, &Going(&census), T0, T0 + PERIOD)
            .await
            .unwrap();
        assert_eq!(by_relay(&checked).len(), 5);
        let fresh = table.opens().fresh;
        assert_eq!((fresh.asked, fresh.passed), (2, 2));
    }
}

/// When a relay is due (docs/spec/census.md#cadence).
mod cadence {
    use super::*;

    const SLICE: i64 = 5 * MIN;

    /// Writes the health of `relay` as a test fixture: the judgement of a later issue writes it in production.
    async fn health(db: &TempDb, relay: RelayId, health: &str) {
        db.postgres()
            .execute(
                "UPDATE relay_url SET health = $2 WHERE id = $1",
                &[&i32::try_from(relay.0).unwrap(), &health],
            )
            .await
            .unwrap();
    }

    /// The `open` rows of a round by relay.
    fn opens(c: &Checked) -> Vec<u32> {
        let mut out: Vec<u32> = c
            .rows
            .iter()
            .filter(|r| r.kind == CheckKind::Open)
            .map(|r| r.relay)
            .collect();
        out.sort_unstable();
        out
    }

    // Property: an `active` `unknown` relay is checked in the first round of a run, whatever its offset; a round that
    // is not stored does not count, so it is checked again in the next one; once a stored round checked it, it waits
    // for its offset like an `up` relay of the same registry, which is checked only at its offset. Health `up` and back
    // to `unknown` (as `relay alias --none` makes it) gives a first round at once again. Source of truth:
    // docs/spec/census.md#life-cycle ("`active` · `unknown` ... first round as soon as possible"; the transition
    // `alias` → `active` · `unknown`: "the first round comes as soon as possible") and #pace rule 1; the rows of the
    // rounds. The slices are chosen with `Installation::point` so that no offset of either relay falls in them.
    #[tokio::test]
    async fn unknown_first_at_once() {
        let db = TempDb::new().await;
        let net = Server::spawn(config(2, Vec::new())).await.unwrap();
        let mut hosts = Fixed::default();
        let mut ids = Vec::new();
        for (i, health) in [(0, "unknown"), (1, "up")] {
            let name = format!("u{i}.test");
            hosts
                .0
                .insert(name.clone(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
            let url = format!("ws://{name}:{}", net.addr(i).port());
            ids.push(relay(&db, &url, "active", health).await);
        }
        let (unknown, up) = (ids[0], ids[1]);
        // The slices of two periods from `from` on with the offset of `unknown` (`own`) or of neither relay.
        let is_due = |r: RelayId, s: i64| STILL.point(r, OPEN_READ_MS, s, s + SLICE).is_some();
        let slices = |from: i64| (0..12).map(move |k| from + k * SLICE);
        let quiet = |from: i64| -> Vec<i64> {
            slices(from)
                .filter(|s| !is_due(unknown, *s) && !is_due(up, *s))
                .take(3)
                .collect()
        };
        let first = quiet(T0);
        let own = slices(first[2] + SLICE)
            .find(|s| is_due(unknown, *s) && !is_due(up, *s))
            .unwrap();
        let later = quiet(own + SLICE);
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, STILL, None);
        let store = db.store_as("census").await;
        let round = async |census: &mut Checks<'_, Fixed>, started: i64| {
            clock.set(started);
            census
                .round(&store, &Going(&clock), started, started + SLICE)
                .await
                .unwrap()
        };

        // Not stored: still due.
        assert_eq!(opens(&round(&mut census, first[0]).await), [unknown.0]);
        let stored = round(&mut census, first[1]).await;
        assert_eq!(opens(&stored), [unknown.0]);
        census.stored(stored.seen);
        assert!(opens(&round(&mut census, first[2]).await).is_empty());
        assert_eq!(opens(&round(&mut census, own).await), [unknown.0]);

        health(&db, unknown, "up").await;
        assert!(opens(&round(&mut census, later[0]).await).is_empty());
        health(&db, unknown, "unknown").await;
        assert_eq!(opens(&round(&mut census, later[1]).await), [unknown.0]);
        let upgrades = |i: usize| net.counters(i).upgrades.len();
        assert_eq!((upgrades(0), upgrades(1)), (4, 0));
    }

    // Property: a relay that a user unblocks while a round is open is checked in that round, before the clock comes to its
    // end, once, whether it was `active` or `dormant` before its block; one that stays blocked is not asked. Source of
    // truth: docs/spec/census.md#life-cycle (`relay unblock`); the clock of the test, which stands still until both checks
    // reached their relays, the upgrades that the replay relays counted, and the rows of the round.
    #[tokio::test]
    async fn unblocked_in_the_open_round() {
        let db = TempDb::new().await;
        let net = Server::spawn(config(3, Vec::new())).await.unwrap();
        let clock = Manual::new(T0);
        let user = Coordination::connect(&db.postgres_url()).await.unwrap();
        // the clock of the person: the block was before the round
        let hand = Manual::new(T0 - SLICE);
        let (mut hosts, mut relays) = (Fixed::default(), Vec::new());
        for (i, state) in [(0, "active"), (1, "dormant"), (2, "active")] {
            let name = format!("b{i}.test");
            let here = vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
            hosts.0.insert(name.clone(), here);
            let url = format!("ws://{name}:{}", net.addr(i).port());
            let id = relay(&db, &url, state, "unknown").await;
            let url = bigbrotr_core::url::canonical(&url).unwrap();
            user.relay_block(&url, &hand).await.unwrap();
            relays.push((id, url));
        }
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let census = Checks::new(&dialer, STILL, None);
        let mut census = census.with_unblocked(Duration::from_millis(50));
        let store = db.store_as("census").await;
        let end = T0 + SLICE;
        let person = async {
            // The round read the registry: it has nothing to check, and waits for its end.
            let mut asked = clock.deadline();
            asked.wait_for(|at| *at == Some(end)).await.unwrap();
            hand.set(T0 + 1_000);
            for (_, url) in &relays[..2] {
                user.relay_unblock(url, &hand).await.unwrap();
            }
            while (0..2).any(|i| net.counters(i).reqs.is_empty()) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            clock.set(end);
        };
        let round = census.round(&store, &clock, T0, end);
        let both = async { tokio::join!(round, person) };
        let (checked, ()) = tokio::time::timeout(DEADLINE, both).await.unwrap();
        let mut want = [relays[0].0.0, relays[1].0.0];
        want.sort_unstable();
        assert_eq!(opens(&checked.unwrap()), want);
        let upgrades: Vec<usize> = (0..3).map(|i| net.counters(i).upgrades.len()).collect();
        assert_eq!(upgrades, [1, 1, 0]);
    }

    // Property: an `active` `unknown` relay whose host is paused after a refusal gets `skip` rows with reason `monitor`
    // and no connection in every round of the pause. A stored round of such rows is no first round: the relay stays
    // due in each next round, and the first round after the pause checks it. Source of truth: docs/spec/census.md#cadence
    // ("A relay whose host is paused after a `refused` answer gets `skip` with reason `monitor` until the pause ends")
    // and #life-cycle (`active` · `unknown`: "first round as soon as possible"); the rows of the rounds and the upgrades
    // that the replay relay counted.
    #[tokio::test]
    async fn unknown_skipped_stays_due() {
        let db = TempDb::new().await;
        let net = Server::spawn(config(1, Vec::new())).await.unwrap();
        let mut hosts = Fixed::default();
        hosts
            .0
            .insert("k0.test".to_owned(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        let url = format!("ws://k0.test:{}", net.addr(0).port());
        let id = relay(&db, &url, "active", "unknown").await;
        // The pause of the host, as a refusal of collect writes it: until T0 + 10 min.
        db.postgres()
            .execute(
                "INSERT INTO relay_status (relay_url_id, at, socket, attempts, refused_until, refused_wait) \
                 VALUES ($1, $2, 'probe', 0, $3, 600)",
                &[&i32::try_from(id.0).unwrap(), &at(T0), &at(T0 + 2 * SLICE)],
            )
            .await
            .unwrap();
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, STILL, None);
        let store = db.store_as("census").await;
        let skip = (CheckStatus::Skip, Some(CheckReason::Monitor));
        for k in 0..3 {
            let started = T0 + k * SLICE;
            clock.set(started);
            let checked = census
                .round(&store, &Going(&clock), started, started + SLICE)
                .await
                .unwrap();
            let got: Vec<(CheckKind, CheckStatus, Option<CheckReason>)> =
                kinds(&by_relay(&checked)[&id.0])
                    .into_iter()
                    .filter(|r| r.0 != CheckKind::Http)
                    .collect();
            let [open, read, nip11] = if k < 2 {
                [skip; 3]
            } else {
                let ok = (CheckStatus::Ok, None);
                [ok, ok, (CheckStatus::Fail, Some(CheckReason::Http))]
            };
            let want = [
                (CheckKind::Open, open.0, open.1),
                (CheckKind::Read, read.0, read.1),
                (CheckKind::Nip11, nip11.0, nip11.1),
            ];
            assert_eq!(got, want, "round {k}");
            census.stored(checked.seen);
        }
        assert_eq!(net.counters(0).upgrades.len(), 1);
    }

    // Property: an `active` `down` relay that collect does not read follows the stages of the failure ladder from the
    // change that made it `down`, at its fixed offset in each stage: 4 checks in the first hour (15 min, the largest
    // wait of the first hour), one an hour from 2 h to 24 h, one in 6 h from 26 h to 50 h; a `down` relay that collect
    // reads (socket state `backoff`, or `spent` while its next connection attempt waits for the budget) gets no census
    // check. Source of truth: docs/spec/census.md#cadence ("An `active` ·
    // `down` relay": "the largest wait of the stage of the retry ladder at its age: 15 min in the first hour, 1 h up to
    // 24 h, then 6 h", the age from the newest row of its state log; only for relays that collect does not read) and the
    // failure ladder of docs/spec/collect.md#backoff; the rows of the rounds, counted per stage.
    #[tokio::test]
    async fn down_ladder() {
        let db = TempDb::new().await;
        let net = Server::spawn(config(3, Vec::new())).await.unwrap();
        net.kill(0).await;
        let mut hosts = Fixed::default();
        let mut ids = Vec::new();
        for i in 0..3 {
            let name = format!("d{i}.test");
            hosts
                .0
                .insert(name.clone(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
            let url = format!("ws://{name}:{}", net.addr(i).port());
            ids.push(relay(&db, &url, "active", "down").await);
        }
        let down = ids[0];
        let pg = db.postgres();
        for id in &ids {
            pg.execute(
                "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, round_outcome, reason, round)                  VALUES ($1, $2, 'active', 'active', 'down', 'failed', 'round', 3)",
                &[&i32::try_from(id.0).unwrap(), &at(T0)],
            )
            .await
            .unwrap();
        }
        for (read, socket) in [(ids[1], "backoff"), (ids[2], "spent")] {
            pg.execute(
                "INSERT INTO relay_status (relay_url_id, at, socket, attempts) VALUES ($1, now(), $2, 1)",
                &[&i32::try_from(read.0).unwrap(), &socket],
            )
            .await
            .unwrap();
        }
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, STILL, None);
        let store = db.store_as("census").await;
        let step = 15 * MIN;
        let mut checked: Vec<i64> = Vec::new();
        for k in 0..(50 * 4) {
            let started = T0 + k * step;
            clock.set(started);
            let c = census
                .round(&store, &Going(&clock), started, started + step)
                .await
                .unwrap();
            // The checks of a host name no relay.
            let of_relays = |r: &CheckRow| r.relay == 0 || r.relay == down.0;
            assert!(c.rows.iter().all(of_relays), "{:?}", c.rows);
            checked.extend(
                c.rows
                    .iter()
                    .filter(|r| r.kind == CheckKind::Open)
                    .map(|r| r.at_ms),
            );
        }
        let hour = 60 * MIN;
        let within = |from: i64, to: i64| {
            checked
                .iter()
                .filter(|a| (T0 + from * hour..T0 + to * hour).contains(*a))
                .count()
        };
        assert_eq!(
            (within(0, 1), within(2, 24), within(26, 50)),
            (4, 22, 4),
            "{checked:?}"
        );
        assert_eq!([1, 2].map(|i| net.counters(i).upgrades.len()), [0, 0]);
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
        let mut census = Checks::new(&dialer, STILL, None);
        let store = db.store_as("census").await;
        let mut opens = Vec::new();
        for k in 0..3 {
            clock.set(T0 + k * PERIOD);
            let checked = census
                .round(
                    &store,
                    &Going(&clock),
                    T0 + k * PERIOD,
                    T0 + (k + 1) * PERIOD,
                )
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
    // loop of rounds stores it: in the first hour, which collect leaves alone, the census opens its part, 5 first checks
    // and their `GET`s; at the start of the second one collect takes the 60 of the host, 12 at each of the two relays that
    // are next in the line and 1 at each of 36 others. No check goes in the next 5 min; then each of the two has a
    // connection back for its `open`, and none for its `GET`, which leaves live the last 5, and the line goes on: by the
    // end of the hour the census has had its part again. In any time the stored census `open` and `nip11` rows and the connections of collect are at most 12 to a relay and one
    // more each 5 min, and 60 to the host and one more each minute, and together they are the count of the budget rows.
    // Source of truth: docs/spec/census.md#pace, rules 2 and 6 (the connections counted from `checks` are those of the
    // budget) and #host-part (the part of 10), docs/spec/collect.md#limits; the `checks` rows
    // read with SQL, the counts of `relay_status` read with `Coordination::host`, and the upgrades that the replay relays
    // counted.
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
        let dialer = dialer.in_role(true);
        let mut census = Checks::new(&dialer, STILL, None);
        let store = db.store_as("census").await;
        let held = bigbrotr_census::cycle::start(&store, &clock, STILL)
            .await
            .unwrap();
        let collect = |relay: u32| match ids.iter().position(|i| i.0 == relay) {
            Some(5 | 6) => 12,
            Some(0..38) => 1,
            _ => 0,
        };
        let slice = 5 * MIN;
        let mut budget = Vec::new();
        for k in 0..24 {
            let started = T0 + k * slice;
            if k == 12 {
                // The end of the first hour, as the rows count it: the census alone.
                budget.push(coordination.host(host, at(started - 1)).await.unwrap());
                // collect, in the second hour.
                for id in &ids {
                    for _ in 0..collect(id.0) {
                        let count = coordination.count_connection(*id, at(started));
                        count.await.unwrap();
                    }
                }
            }
            clock.set(started);
            let mut checked = census
                .round(&store, &Going(&clock), started, started + slice)
                .await
                .unwrap();
            census.settle(&store, &mut checked).await.unwrap();
            census.stored(std::mem::take(&mut checked.seen));
            let number = u32::try_from(k + 1).unwrap();
            commit(&db, &held, checked, number, started, started + slice).await;
        }
        budget.push(coordination.host(host, at(T0 + 119 * MIN)).await.unwrap());
        // The stored census connections: (relay, instant, whether it is an `open`).
        let rows: Vec<(u32, i64, bool)> = db
            .clickhouse()
            .query(
                "SELECT relay_url_id, toUnixTimestamp64Milli(at), type = 'open' FROM checks \
                 WHERE type IN ('open', 'nip11') AND status != 'skip' AND written_by < 128 AND relay_url_id != 0 ORDER BY at, relay_url_id",
            )
            .fetch_all()
            .await
            .unwrap();
        let second = T0 + 60 * MIN;
        let made = |from: i64, to: i64| rows.iter().filter(move |r| (from..to).contains(&r.1));
        assert_eq!(made(T0, second).count(), 10);
        assert_eq!(made(T0, second).filter(|r| r.2).count(), 5);
        assert_eq!(made(second, second + 60 * MIN).count(), 10);
        assert_eq!(made(second, second + slice).count(), 0);
        let line: Vec<_> = made(second, T0 + 120 * MIN).map(|r| (r.0, r.2)).collect();
        let next = [5, 6, 7].map(|i: usize| (ids[i].0, true));
        assert_eq!(line[..3], next);
        // The connections of both, in the order of their time.
        let mut all: Vec<(i64, u32)> = rows.iter().map(|r| (r.1, r.0)).collect();
        for id in &ids {
            all.extend((0..collect(id.0)).map(|_| (second, id.0)));
        }
        all.sort_unstable();
        for (i, first) in all.iter().enumerate() {
            let mut of = HashMap::new();
            for (n, (at_ms, relay)) in (1..).zip(&all[i..]) {
                let minutes = (at_ms - first.0) / MIN;
                assert!(n <= 60 + minutes, "{n} in {minutes} min");
                let of_relay = of.entry(relay).or_insert(0);
                *of_relay += 1;
                assert!(
                    *of_relay <= 12 + minutes / 5,
                    "relay {relay}: {of_relay} in {minutes} min"
                );
            }
        }
        assert_eq!((budget[0].conns_day, budget[1].conns_day), (10, 80));
        // Each stored `open` and `nip11` row reached its relay once: the counts are real connections.
        let reached: usize = (0..40).map(|i| net.counters(i).http.len()).sum();
        assert_eq!(reached, 20);
    }

    // Property: after a 429 with `Retry-After: 120` the census opens nothing to that host for 120 s, whatever budget is
    // left: the other relays of the host in the same round, and every relay of the host in a round 60 s later, get
    // `open`, `read`, `http` and `nip11` `skip` `monitor` and reach no relay; after the pause the host is checked again. The
    // pause is in the rows of every relay of the host in PostgreSQL, for collect, from 120 s to 144 s (the spread of
    // 20% never shortens the relay's own value). Source of truth: docs/spec/census.md#refused, #pace rule 4, #cadence;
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

/// A census clock that goes on to the next check once each relay with a point up to now has its connection to `net`.
struct AfterEach<'a> {
    clock: &'a Manual,
    net: &'a Handle,
    points: Vec<i64>,
}

impl chain::Clock for AfterEach<'_> {
    fn now_ms(&self) -> i64 {
        self.clock.now()
    }

    fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            let now = self.clock.now();
            let started = self.points.iter().filter(|p| **p <= now).count();
            let first = Instant::now();
            while self.net.counters(0).upgrades.len() < started {
                assert!(
                    first.elapsed() < DEADLINE,
                    "a check that started does not dial"
                );
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            self.clock.set(now.max(at_ms));
        })
    }
}

// Property: the 300 relays with a check point in one round of 5 min, each on a host of its own, start their checks at
// these points: each `open`, `read` and `http` row has the point of its relay as its `at`, inside the round, no second holds
// more than 5 starts, and each relay gets one connection. Source of truth: docs/spec/census.md#pace, rule 1 ("its check
// starts at that point of its round, not at the round start") and rule 6 (20 / 4 = 5 opens a second at the default
// pace); the upgrades that the replay relay counted.
#[tokio::test]
async fn spread_inside_round() {
    const SLICE: i64 = 5 * MIN;
    let db = TempDb::new().await;
    let net = Server::spawn(config(1, Vec::new())).await.unwrap();
    let points: HashMap<u32, i64> = (1..)
        .filter_map(|id| Some((id, STILL.point(RelayId(id), OPEN_READ_MS, T0, T0 + SLICE)?)))
        .take(300)
        .collect();
    let ids: Vec<i32> = points.keys().map(|id| id.cast_signed()).collect();
    db.postgres()
        .execute(
            "WITH h AS (INSERT INTO host (name, network) SELECT 'p' || id || '.test', 'clearnet' \
                        FROM unnest($1::int[]) AS id RETURNING id, name) \
             INSERT INTO relay_url (id, url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) OVERRIDING SYSTEM VALUE \
             SELECT r, 'ws://p' || r || '.test:' || $2, 1, h.id, 'clearnet', 'active', 'up', now(), now(), 'seed' \
             FROM unnest($1::int[]) AS r JOIN h ON h.name = 'p' || r || '.test'",
            &[&ids, &net.addr(0).port().to_string()],
        )
        .await
        .unwrap();
    let local = vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
    let hosts = Fixed(
        ids.iter()
            .map(|id| (format!("p{id}.test"), local.clone()))
            .collect(),
    );
    let clock = Manual::new(T0);
    let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
    let store = db.store_as("census").await;
    let each = AfterEach {
        clock: &clock,
        net: &net,
        points: points.values().copied().collect(),
    };
    let checked = Checks::new(&dialer, STILL, None)
        .round(&store, &each, T0, T0 + SLICE)
        .await
        .unwrap();

    let rows = by_relay(&checked);
    assert_eq!(rows.len(), 300);
    assert!(rows.values().all(|of| of.len() == 4));
    let mut starts: HashMap<i64, usize> = HashMap::new();
    for r in rows
        .values()
        .flatten()
        .filter(|r| r.kind != CheckKind::Nip11)
    {
        assert_eq!((r.status, r.at_ms), (CheckStatus::Ok, points[&r.relay]));
        assert!((T0..T0 + SLICE).contains(&r.at_ms));
        if r.kind == CheckKind::Open {
            *starts.entry(r.at_ms / SEC).or_default() += 1;
        }
    }
    assert!(starts.values().all(|n| *n <= 5), "{starts:?}");
    assert_eq!(net.counters(0).upgrades.len(), 300);
}

/// The rounds of `host::refused_wins` and `retry::pause_shared_by_roles`: one host refused by its relay `a` (429,
/// `Retry-After: 120`) with two more relays `b` and `c`, and one host `other` paused by collect for 120 s. No relay has
/// had a round, so all are due at once in each.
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
    let a = relay(
        &db,
        &format!("ws://paused.test:{port}/a"),
        "active",
        "unknown",
    )
    .await;
    let b = relay(
        &db,
        &format!("ws://paused.test:{port}/b"),
        "active",
        "unknown",
    )
    .await;
    let c = relay(
        &db,
        &format!("ws://paused.test:{port}/c"),
        "active",
        "unknown",
    )
    .await;
    let other = relay(
        &db,
        &format!("ws://other.test:{}", net.addr(2).port()),
        "active",
        "unknown",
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
    let mut census = Checks::new(&dialer, STILL, None);
    let store = db.store_as("census").await;
    let paused = [
        CheckKind::Open,
        CheckKind::Read,
        CheckKind::Http,
        CheckKind::Nip11,
    ]
    .map(|kind| (kind, CheckStatus::Skip, Some(CheckReason::Monitor)));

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
    use bigbrotr_census::canary::Pools;
    use bigbrotr_census::status;

    use super::*;

    // Property: 6 replay relays on 2 addresses and 3 relays on an address of a test CDN ranges file, each checked once
    // and stored through the census writer: the `status census` document counts 9 relays, 2 addresses and 1 CDN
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
        let mut census = Checks::new(&dialer, STILL, None);
        let store = db.store_as("census").await;
        let checked = census
            .round(&store, &Going(&clock), T0, T0 + PERIOD)
            .await
            .unwrap();
        let opens: Vec<&CheckRow> = checked
            .rows
            .iter()
            .filter(|r| r.kind == CheckKind::Open)
            .collect();
        assert_eq!(opens.len(), 9);
        assert!(opens.iter().all(|r| r.status == CheckStatus::Ok));
        assert_eq!(opens.iter().filter(|r| r.cdn == "testcdn").count(), 3);
        let held = bigbrotr_census::cycle::start(&store, &clock, STILL)
            .await
            .unwrap();
        commit(&db, &held, checked, 1, T0, T0 + PERIOD).await;

        let now = SystemTime::UNIX_EPOCH + Duration::from_millis(T0.unsigned_abs());
        let read = store
            .census_status(
                &Relays::Discovered,
                &bigbrotr_core::url::Network::ALL,
                now,
                false,
            )
            .await
            .unwrap();
        let mut pools = Pools::new(&[], &[]);
        let off = (&status::Outward::default(), &Relays::Discovered);
        let beside = status::beside(&store, &read, &mut pools, off, T0).await;
        let beside = beside.unwrap();
        let doc = status::document(&read, &beside, true, Some(Verdict::ok()), T0);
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
                "UPDATE relay_url SET recheck_at = $1 WHERE id = $2",
                &[&at(T0 + 10 * MIN), &i32::try_from(ids[2].0).unwrap()],
            )
            .await
            .unwrap();
        let list: Option<Vec<RelayUrl>> =
            listed.map(|l| l.iter().map(|i| urls[*i].clone()).collect());
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, STILL, list.as_deref());
        let store = db.store_as("census").await;
        let held = bigbrotr_census::cycle::start(&store, &clock, STILL)
            .await
            .unwrap();
        let slice = 5 * MIN;
        for k in 0..6 {
            let started = T0 + k * slice;
            clock.set(started);
            let mut checked = census
                .round(&store, &Going(&clock), started, started + slice)
                .await
                .unwrap();
            let seen = std::mem::take(&mut checked.seen);
            let number = u32::try_from(k + 1).unwrap();
            commit(&db, &held, checked, number, started, started + slice).await;
            census.stored(seen);
        }
        let rows: Vec<(u32, u64, u64)> = db
            .clickhouse()
            .query(
                "SELECT relay_url_id, countIf(type = 'open'), countIf(type = 'read') FROM checks WHERE written_by < 128 \
                 GROUP BY relay_url_id",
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
            Box::pin(interval(Some(&[0]))).await,
            [(1, 1, 1), (0, 0, 0), (0, 0, 0)]
        );
    }

    // Property: a listed `dormant` relay gets its re-check under a list, and the `active` relays that the list does not
    // name get no check. Source of truth: docs/spec/census.md#scope (the listed relays are measured), #cadence (the
    // dormant re-check at its `recheck_at`); the rows counted with SQL and the upgrades that the replay relays counted.
    #[tokio::test]
    async fn a_listed_dormant_relay_is_checked_again() {
        assert_eq!(
            Box::pin(interval(Some(&[2]))).await,
            [(0, 0, 0), (0, 0, 0), (1, 1, 1)]
        );
    }

    // Property: with `relays = "discovered"` the same rounds check every `active` relay once and the `dormant` relay
    // once, at its re-check. Source of truth: docs/spec/census.md#scope ("measures every active relay of the registry,
    // and runs the dormant re-check on dormant relays"), #cadence; the rows counted with SQL and the upgrades that the
    // replay relays counted.
    #[tokio::test]
    async fn discovered_checks_every_relay() {
        assert_eq!(
            Box::pin(interval(None)).await,
            [(1, 1, 1), (1, 1, 1), (1, 1, 1)]
        );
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

    /// What opens the sockets of `held_at_once`.
    #[derive(Clone, Copy)]
    enum Opens {
        /// The checks of one round: one due relay on each host.
        Checks,
        /// One pass of the alias tests: two `active` relays in the root of each host, so one due endpoint. An empty
        /// `CLOSED` is no result of step 1, so each test ends with its first connection.
        Step1,
    }

    /// The most sockets that `opens` held at once to 12 silent relays, each on a host of its own on 127.0.0.1; the
    /// address is in the CDN ranges when `cdn`. A relay holds its socket from its upgrade until the test ends its read
    /// with a `CLOSED`. The test sends it to the relays that got their `REQ` once every connection is counted in
    /// PostgreSQL, which the census does before each dial, and `wave` relays wait, or every relay got its `REQ`.
    /// Counted at each upgrade: the relays upgraded by then whose read the test had not ended, the relay of the upgrade
    /// with them.
    async fn held_at_once(opens: Opens, cdn: bool, wave: usize) -> usize {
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
            let paths: &[&str] = match opens {
                Opens::Checks => &[""],
                Opens::Step1 => &["/a", "/b"],
            };
            for path in paths {
                let url = format!("ws://{name}:{}{path}", net.addr(i).port());
                relay(&db, &url, "active", "up").await;
            }
        }
        let ranges = if cdn {
            CdnRanges::parse("127.0.0.1/32 testcdn https://cdn.example/ranges\n").unwrap()
        } else {
            CdnRanges::default()
        };
        let clock = Manual::new(T0);
        let dialer = dialer(&db, &clock, hosts, ranges).await;
        let store = db.store_as("census").await;
        // The sockets that opened, as the census wrote them.
        let work = async {
            match opens {
                Opens::Checks => {
                    let mut census = Checks::new(&dialer, STILL, None);
                    let checked = census
                        .round(&store, &Going(&clock), T0, T0 + PERIOD)
                        .await
                        .unwrap();
                    let ok =
                        |r: &&CheckRow| r.kind == CheckKind::Open && r.status == CheckStatus::Ok;
                    checked.rows.iter().filter(ok).count()
                }
                Opens::Step1 => {
                    let lock = store.census_lock().await.unwrap();
                    let tester = Tester::new(&dialer);
                    tester.pass(&store, &lock, &clock).await.unwrap();
                    // The rows of `random-path` (1) with no result; no round ends here, so they wait in PostgreSQL.
                    let tests = "SELECT count(*) FROM alias_journal \
                        WHERE test->>'step' = '1' AND test->>'catch_all' IS NULL";
                    let rows: i64 = db.postgres().query_one(tests, &[]).await.unwrap().get(0);
                    usize::try_from(rows).unwrap()
                }
            }
        };
        let message = match opens {
            Opens::Checks => "error: the test ends the read",
            Opens::Step1 => "",
        };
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
                    .query_one("SELECT count(*) FROM relay_status WHERE conns_day > 0", &[])
                    .await
                    .unwrap()
                    .get(0);
                let dialing = usize::try_from(counted).unwrap() == RELAYS;
                if dialing && (waiting.len() >= wave || asked == RELAYS) {
                    for i in waiting {
                        ended[i] = Some(Tick::now());
                        net.closed(i, message);
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let (opened, ()) = tokio::join!(work, end_reads);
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

    /// The `endpoint` rows that say catch-all, as SQL reads them.
    async fn catch_all_rows(db: &TempDb) -> usize {
        let n: i64 = db
            .postgres()
            .query_one("SELECT count(*) FROM endpoint WHERE catch_all", &[])
            .await
            .unwrap()
            .get(0);
        usize::try_from(n).unwrap()
    }

    // Property: the checks of a round hold at most 4 sockets on one address outside the CDN ranges: 12 due relays,
    // each on a host of its own on 127.0.0.1 and each holding its socket until the test ends its read, are never more
    // than 4 open at once, and 4 are. Source of truth: docs/spec/census.md#pace rule 3 (census 4 other sockets per
    // address), docs/spec/collect.md#limits (the census column); the upgrades that the replay relays counted, against
    // the instants at which the test ended each read.
    #[tokio::test]
    async fn four_sockets_on_one_address() {
        assert_eq!(held_at_once(Opens::Checks, false, 4).await, 4);
    }

    // Property: the tests of step 1 of the alias test keep to the same 4 sockets: on 12 such hosts, each with one due
    // endpoint, never more than 4 are open at once, and 4 are. Source of truth: as for the checks.
    #[tokio::test]
    async fn step_1_holds_four_sockets_on_one_address() {
        assert_eq!(held_at_once(Opens::Step1, false, 4).await, 4);
    }

    // Property: on an address inside the CDN ranges the same 12 relays are open at once: the address has no socket
    // cap. Source of truth: docs/spec/census.md#pace rule 3 ("exempt from the per-address socket cap"); the upgrades
    // that the replay relays counted.
    #[tokio::test]
    async fn a_cdn_address_has_no_socket_cap() {
        assert_eq!(held_at_once(Opens::Checks, true, 12).await, 12);
    }

    // Property: the checks of a round give one host at most 2 requests in any minute, and are turns of it: of three due
    // relays of one host the second is checked 1 s after the `GET` of the first, which came 20 s after its `open`, and
    // the third gets its `REQ` 60 s after the first, in the next minute. Each relay upgrades at the instant of its
    // `REQ`: no socket waits open and idle for its request, which a relay or a proxy can close. Source of truth: the
    // census column of docs/spec/collect.md#limits (requests 2 a minute), docs/spec/census.md#pace rule 2 (1 s between
    // two starts on a host, 20 s from an `open` to its `GET`); the upgrades and `REQ`s that the replay relays counted,
    // read at each time of a clock that moves only while the census waits on it.
    #[tokio::test]
    async fn two_requests_a_minute_to_one_host() {
        let db = TempDb::new().await;
        let (net, hosts, urls) = one_host().await;
        for url in &urls {
            relay(&db, url.as_str(), "active", "unknown").await;
        }
        let clock = Stepped::new();
        let dialer = net_on(&db, clock.clone(), hosts, CdnRanges::default()).await;
        let mut census = Checks::new(&dialer, STILL, None);
        let store = db.store_as("census").await;
        let census_clock = Manual::new(T0);
        let reqs = || upgrades_and_reqs(&net);
        let (checked, seen) = clock
            .run(census.round(&store, &census_clock, T0, T0 + PERIOD), reqs)
            .await;
        let checked = checked.unwrap();
        let rows = by_relay(&checked);
        assert_eq!(rows.len(), 3);
        // `open`, `read` and `http`; the relays have no NIP-11 document.
        let ok = |r: &&&CheckRow| r.status == CheckStatus::Ok;
        assert!(
            rows.values()
                .all(|of| of.len() == 4 && of.iter().filter(ok).count() == 3)
        );
        assert_eq!(seen.last().unwrap().1, [1; 6]);
        // Each relay upgrades at the instant of its `REQ`: the third waits for the room of its `REQ` before its open.
        assert_eq!(first_times(&seen), [0, 21_000, 60_000, 0, 21_000, 60_000]);
    }

    // Property: a validation attempt of the census takes its request under the same ceiling: three attempts in a row
    // on three URLs of one host send their `REQ`s at 0, 1 s (the gap between two starts on a host) and 60 s, each at the
    // instant of its upgrade, and all pass. Source of truth: the census column of docs/spec/collect.md#limits (requests
    // 2 a minute), docs/spec/census.md#pace rule 2 (1 s between two starts on a host); the upgrades and `REQ`s that the
    // replay relays counted, read at each time of a clock that moves only while the census waits on it.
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
        assert_eq!(first_times(&seen), [0, 1_000, 60_000, 0, 1_000, 60_000]);
    }

    // Property: the alias tests take their requests under the same ceiling: the first four `REQ`s of a due endpoint, of
    // its made-up path, of the relay that it reaches and of two addresses there, go out two a minute, each at the instant
    // of its upgrade, and the endpoint gets its row. Source of truth: the census column of
    // docs/spec/collect.md#limits (requests 2 a minute); the upgrades and `REQ`s that the replay relay counted, read at
    // each time of a clock that moves only while the census waits on it, and the rows read with SQL.
    #[tokio::test]
    async fn step_1_takes_the_census_ceiling() {
        let db = TempDb::new().await;
        // Enough events that one look decides.
        let net = Server::spawn(Config {
            corpus: bigbrotr_replay::fixtures::synthetic(100),
            ..config(1, Vec::new())
        })
        .await
        .unwrap();
        let mut hosts = Fixed::default();
        hosts
            .0
            .insert("one.test".into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        let port = net.addr(0).port();
        for path in ["/a", "/b", "/c"] {
            let url = format!("ws://one.test:{port}{path}");
            relay(&db, &url, "active", "up").await;
        }
        let clock = Stepped::new();
        let dialer = net_on(&db, clock.clone(), hosts, CdnRanges::default()).await;
        let tester = Tester::new(&dialer);
        let store = db.store_as("census").await;
        let lock = store.census_lock().await.unwrap();
        let census_clock = Manual::new(T0);
        // Whether each of the first four upgrades has come, then the same of the `REQ`s.
        let came = || {
            let counters = net.counters(0);
            let nth = |got: usize| (1..=4).map(move |n| usize::from(got >= n));
            nth(counters.upgrades.len())
                .chain(nth(counters.reqs.len()))
                .collect()
        };
        let (passed, seen) = clock
            .run(tester.pass(&store, &lock, &census_clock), came)
            .await;
        passed.unwrap();
        let at = first_times(&seen);
        assert_eq!(at[..4], at[4..]);
        assert!(at[0] == 0 && at[1] < 60_000, "{at:?}");
        for (first, third) in [(at[0], at[2]), (at[1], at[3])] {
            assert!((60_000..122_000).contains(&(third - first)), "{at:?}");
        }
        assert_eq!(catch_all_rows(&db).await, 1);
    }
}

/// The part of the census in the connections of a host, and the line of its relays (docs/spec/census.md#host-part,
/// #cadence).
mod line {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicI64, Ordering};

    use bigbrotr_census::by_hand::{Counts, Named};
    use bigbrotr_census::canary::Canary;
    use bigbrotr_census::validate;
    use bigbrotr_core::url::canonical;
    use bigbrotr_store::Store;

    use super::*;

    const SLICE: i64 = 5 * MIN;
    const HOUR: i64 = 60 * MIN;

    /// The one time of a simulation, of the rounds and of the dialer: each wait ends at once and moves it on.
    #[derive(Clone)]
    struct Sim(Arc<AtomicI64>);

    impl Sim {
        fn new(at_ms: i64) -> Sim {
            Sim(Arc::new(AtomicI64::new(at_ms)))
        }

        fn at_least(&self, at_ms: i64) {
            self.0.fetch_max(at_ms, Ordering::SeqCst);
        }

        fn ms(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    impl Clock for Sim {
        fn now(&self) -> Duration {
            Duration::from_millis(u64::try_from(self.ms() - T0 + 400 * 24 * HOUR).unwrap())
        }

        fn unix_ms(&self) -> i64 {
            self.ms()
        }

        fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let ms = i64::try_from(wait.as_millis()).unwrap().max(1);
            self.0.fetch_add(ms, Ordering::SeqCst);
            Box::pin(async {})
        }
    }

    impl chain::Clock for Sim {
        fn now_ms(&self) -> i64 {
            self.ms()
        }

        fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            self.at_least(at_ms);
            Box::pin(std::future::ready(()))
        }
    }

    /// The host `many.test` with the paths `/0` to `/<n - 1>`, each a relay of the replay server, and its dialer in the
    /// role of a census beside a collect (`collects`) or without one.
    struct Many {
        relays: usize,
        db: TempDb,
        net: Handle,
        sim: Sim,
        dialer: Net<Fixed>,
        store: Store,
    }

    impl Many {
        async fn new(n: usize, collects: bool) -> Many {
            let db = TempDb::new().await;
            let paths = (0..n).map(|i| (At::Exact(format!("/{i}")), i)).collect();
            let net = Server::spawn_with_paths(config(n, Vec::new()), vec![paths])
                .await
                .unwrap();
            let sim = Sim::new(T0);
            let local = vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
            let hosts = Fixed(HashMap::from([("many.test".to_owned(), local)]));
            let dialer = net_on(&db, Arc::new(sim.clone()), hosts, CdnRanges::default()).await;
            let store = db.store_as("census").await;
            Many {
                relays: n,
                dialer: dialer.in_role(collects),
                db,
                net,
                sim,
                store,
            }
        }

        fn url(&self, path: &str) -> String {
            format!("ws://many.test:{}/{path}", self.net.addr(0).port())
        }

        async fn relay(&self, i: usize, state: &str, health: &str) -> RelayId {
            relay(&self.db, &self.url(&i.to_string()), state, health).await
        }

        /// The connections and `GET`s that reached the relays.
        fn reached(&self) -> usize {
            let relays = 0..self.relays;
            relays.map(|i| self.net.counters(i).http.len()).sum()
        }

        /// The round that starts at `started`, stored: its `open` rows, as relay and time. `live`: the relays with a
        /// `live` row in it, which the loop of rounds reads from the record.
        async fn round(
            &self,
            census: &mut Checks<'_, Fixed>,
            started: i64,
            live: &[RelayId],
        ) -> Vec<(u32, i64)> {
            self.sim.at_least(started);
            let round = census.round(&self.store, &self.sim, started, started + SLICE);
            let mut checked = round.await.unwrap();
            census.settle(&self.store, &mut checked).await.unwrap();
            checked.seen.live = (started, live.iter().copied().collect::<HashSet<_>>());
            census.stored(checked.seen);
            let opens = checked.rows.iter().filter(|r| r.kind == CheckKind::Open);
            opens.map(|r| (r.relay, r.at_ms)).collect()
        }
    }

    // Property: in a day a relay whose socket delivers in each round gets 16 new connections of the census, 12 checks
    // and 4 `GET`s; without collect 52, 48 and 4. The first round with no `live` row brings the interval of 30 min back:
    // 4 checks in the 2 h after it. Source of truth: docs/spec/census.md#cadence (the table and "An `active` relay whose
    // socket delivers"), #costs; the connections that the replay relay counted.
    #[tokio::test]
    async fn rare_while_live() {
        for (collects, day) in [(true, 16), (false, 52)] {
            let w = Many::new(1, collects).await;
            let id = w.relay(0, "active", "up").await;
            let live: &[RelayId] = if collects { &[id] } else { &[] };
            let mut census = Checks::new(&w.dialer, STILL, None);
            let mut at = T0;
            // The first day has the first `GET` of the run beside the one of its interval.
            let mut reached = Vec::new();
            for _ in 0..2 {
                let before = w.reached();
                for _ in 0..288 {
                    w.round(&mut census, at, live).await;
                    at += SLICE;
                }
                reached.push(w.reached() - before);
            }
            assert_eq!(reached[1], day, "collect runs: {collects}, {reached:?}");
            if collects {
                w.round(&mut census, at, &[]).await;
                let mut opens = Vec::new();
                for k in 1..=24 {
                    opens.extend(w.round(&mut census, at + k * SLICE, &[]).await);
                }
                assert_eq!(opens.len(), 4, "{opens:?}");
            }
        }
    }

    // Property: where collect runs, the census leaves an `active` relay its last 5 new connections for the live socket, but
    // for its `open` checks: over 1 h in which each round finds 7 left, its checks and their `GET`s go; with 6 and with 1
    // left the checks alone; with none left nothing reaches the relay. With no collect there is no such socket, and both
    // go. Source of truth: docs/spec/collect.md#limits, the row "of these, for live only"; the connections that the
    // replay relay counted.
    #[tokio::test]
    async fn a_check_leaves_live_the_last_connections() {
        for (collects, used, checks, gets) in [
            (true, 5, true, true),
            (true, 6, true, false),
            (true, 11, true, false),
            (true, 12, false, false),
            (false, 8, true, true),
        ] {
            let w = Many::new(1, collects).await;
            let id = w.relay(0, "active", "up").await;
            let coordination = Coordination::connect(&w.db.postgres_url()).await.unwrap();
            coordination.count_connection(id, at(T0)).await.unwrap();
            let mut census = Checks::new(&w.dialer, STILL, None);
            let mut opens = 0;
            for round in 0..12 {
                let started = T0 + round * SLICE;
                // One new connection comes back each 5 min.
                let full = at(started + used * 5 * MIN);
                let sql = "UPDATE relay_status SET conns_full = $1";
                w.db.postgres().execute(sql, &[&full]).await.unwrap();
                opens += w.round(&mut census, started, &[]).await.len();
            }
            let found = (opens > 0, w.reached() > opens);
            assert_eq!(found, (checks, gets), "collect: {collects}, {used} used");
        }
    }

    // Property: a check by hand of a relay with no new connection left opens none, and each of its checks is a `skip`; with
    // some left each check runs, also on a relay that the user blocked, which no round checks. A relay on a network that is
    // not dialled is a `skip` too, and says nothing of Tor. Source of truth: docs/spec/census.md#checks ("One relay by
    // hand") and docs/spec/collect.md#limits (12 an hour); what reached the replay relay.
    #[tokio::test]
    async fn by_hand_in_any_state_and_in_the_budget() {
        let w = Many::new(1, false).await;
        let id = w.relay(0, "excluded", "unknown").await;
        let coordination = Coordination::connect(&w.db.postgres_url()).await.unwrap();
        coordination.count_connection(id, at(T0)).await.unwrap();
        let host = "SELECT host FROM relay_url";
        let host = w.db.postgres().query_one(host, &[]).await.unwrap();
        let host: i32 = host.get(0);
        let named = |url: &str, counts| Named {
            url: canonical(url).unwrap(),
            counts,
            write_probe: false,
            seeds: Vec::new(),
        };
        let counts = Counts {
            relay: id,
            host: u32::try_from(host).unwrap(),
            live: false,
        };
        let relay = named(&w.url("0"), Some(counts));
        let onion = "ws://2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion";
        let dialer = w.dialer.by_hand(Some(counts));
        let mut census = Checks::new(&dialer, STILL, None);
        let mut canary = Canary::new(&[], &[], Box::new(|| Ok(Fixed::default())));
        for (of, used, status, reaches) in [
            (relay.clone(), 12, CheckStatus::Skip, false),
            (relay, 0, CheckStatus::Ok, true),
            (named(onion, None), 0, CheckStatus::Skip, false),
        ] {
            let full = at(w.sim.ms() + used * 5 * MIN + MIN);
            let sql = "UPDATE relay_status SET conns_full = $1";
            w.db.postgres().execute(sql, &[&full]).await.unwrap();
            let reached = || w.net.counters(0).http.len();
            let before = reached();
            let found = Box::pin(census.by_hand(&w.store, &mut canary, &of, &w.sim));
            let found = found.await.unwrap();
            let open = &found.rows[0];
            assert_eq!(
                (open.kind, open.status),
                (CheckKind::Open, status),
                "{found:?}"
            );
            assert_eq!(reached() > before, reaches, "{found:?}");
            assert_eq!(found.tor, None);
            let kinds: HashSet<String> =
                found.rows.iter().map(|r| format!("{:?}", r.kind)).collect();
            assert_eq!(kinds.len(), 9, "{kinds:?}");
        }
    }

    // Property: a host with 20 `active` relays, 20 `dormant` ones and candidates that never end, over 48 simulated hours
    // beside a collect: the census opens at most 10 new connections in a UTC hour and the end of one attempt (1: the
    // `GET` of a `dormant` relay that answered); no `active` relay waits more than its interval of 4 h and 1 h; each
    // `dormant` relay and in each day some candidate gets its turn; a relay that joins gets its first check within the
    // hour. Without collect the same relays wait 2 h at most, their interval of 60 min and 1 h. Source of truth:
    // docs/spec/census.md#exit-tests (`checks::host_part`) and the table of #host-part; the connections of each hour
    // that PostgreSQL counted, the rows of the rounds and the attempts read with SQL.
    #[tokio::test]
    async fn host_part() {
        let w = Many::new(41, true).await;
        let mut active = Vec::new();
        for i in 0..20 {
            active.push(w.relay(i, "active", "up").await);
        }
        let mut dormant = Vec::new();
        for i in 20..40 {
            dormant.push(w.relay(i, "dormant", "down").await);
        }
        let host: i32 =
            w.db.postgres()
                .query_one("SELECT id FROM host", &[])
                .await
                .unwrap()
                .get(0);
        let sql = "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, attempts, \
                     next_attempt_at, status) \
                   SELECT $1 || n, 'clearnet', $2, 'event', $2, 0, $2, 'waiting' FROM generate_series(1, 2000) n";
        w.db.postgres()
            .execute(sql, &[&w.url("none/"), &at(T0)])
            .await
            .unwrap();
        let held = bigbrotr_census::cycle::start(&w.store, &w.sim, STILL)
            .await
            .unwrap();
        let coordination = Coordination::connect(&w.db.postgres_url()).await.unwrap();
        let tester = Tester::new(&w.dialer);
        let mut census = Checks::new(&w.dialer, STILL, None);
        let mut opens: HashMap<u32, Vec<i64>> = HashMap::new();
        let (mut hours, mut counted) = (Vec::new(), 0);
        let mut tried = Vec::new();
        let (mut joined, mut joins) = (None, 0);
        for k in 0..576 {
            let started = T0 + k * SLICE;
            if k == 288 {
                joins = started;
                joined = Some(w.relay(40, "active", "unknown").await);
            }
            for (relay, at_ms) in w.round(&mut census, started, &[]).await {
                opens.entry(relay).or_default().push(at_ms);
            }
            let pass = validate::pass(&tester, &w.store, held.lock(), &w.sim).await;
            tried.push(pass.unwrap().failed);
            // Both read the day of the simulation: a pass can end some seconds into the next one.
            if k % 12 == 11 {
                let host = u32::try_from(host).unwrap();
                let day = coordination.host(host, at(started)).await.unwrap();
                hours.push(day.conns_day - counted);
                // The count of a day begins at its midnight.
                counted = if (started + SLICE) % (24 * HOUR) == 0 {
                    0
                } else {
                    day.conns_day
                };
            }
        }
        assert!(hours.iter().all(|n| (1..=11).contains(n)), "{hours:?}");
        let end = T0 + 48 * HOUR;
        for id in &active {
            let of = &opens[&id.0];
            let mut times = vec![T0];
            times.extend(of);
            times.push(end);
            let longest = times.windows(2).map(|t| t[1] - t[0]).max().unwrap();
            assert!(longest <= 5 * HOUR, "{longest} ms: {of:?}");
        }
        assert!(dormant.iter().all(|id| opens.contains_key(&id.0)));
        for day in tried.chunks(288) {
            assert!(day.iter().sum::<u64>() > 0, "{tried:?}");
        }
        let first = opens[&joined.unwrap().0][0];
        assert!((joins..joins + HOUR).contains(&first), "{}", first - joins);

        let w = Many::new(20, false).await;
        for i in 0..20 {
            w.relay(i, "active", "up").await;
        }
        let mut census = Checks::new(&w.dialer, STILL, None);
        let mut opens: HashMap<u32, Vec<i64>> = HashMap::new();
        for k in 0..72 {
            for (relay, at_ms) in w.round(&mut census, T0 + k * SLICE, &[]).await {
                opens.entry(relay).or_default().push(at_ms);
            }
        }
        assert_eq!(opens.len(), 20);
        for of in opens.values() {
            assert!((5..=6).contains(&of.len()), "{of:?}");
            assert!(of.windows(2).all(|t| t[1] - t[0] <= 2 * HOUR), "{of:?}");
        }
    }

    // Property: beside a collect each of 40 `active` relays on a host of the user has a check every 30 min, as a relay
    // alone on its host, its `GET` and an attempt on a candidate there, all with the 60 connections of the host taken by
    // the others at each moment; the same 40 on another host have one in 7.5 h, so at most one each in the same 2 h, and
    // with nothing left on the host no attempt. Source of truth: docs/spec/collect.md#own-hosts, the row of 40 in the
    // table of docs/spec/census.md#host-part, the rows of the rounds and what reached the relays.
    #[tokio::test]
    async fn own_host_each_as_alone() {
        for (own, want) in [(true, 4..=4), (false, 0..=1)] {
            let w = Many::new(40, true).await;
            let names = own.then(|| "many.test".to_owned());
            let w = Many {
                dialer: w.dialer.with_own_hosts(OwnHosts::new(names)),
                ..w
            };
            for i in 0..40 {
                w.relay(i, "active", "up").await;
            }
            // From `from` on the host gives no connection for an hour.
            let spend = async |from: i64| {
                let full = at(from + HOUR);
                let sql = "UPDATE host SET conns_full = $1";
                w.db.postgres().execute(sql, &[&full]).await.unwrap();
            };
            let mut census = Checks::new(&w.dialer, STILL, None);
            let mut opens: HashMap<u32, usize> = HashMap::new();
            let mut all = 0;
            for k in 0..36 {
                if own {
                    spend(T0 + k * SLICE).await;
                }
                for (relay, _) in w.round(&mut census, T0 + k * SLICE, &[]).await {
                    all += 1;
                    // From the second hour on: the first has the first check of each relay.
                    *opens.entry(relay).or_default() += usize::from(k >= 12);
                }
            }
            assert!(opens.values().all(|n| want.contains(n)), "{own}: {opens:?}");
            assert_eq!(opens.len() == 40, own, "{opens:?}");
            if own {
                assert_eq!(all, 240, "one check in 30 min");
                let gets = (0..40).filter(|i| w.net.counters(*i).http.len() > 6);
                assert_eq!(gets.count(), 40, "a `GET` beside the 6 checks");
            }
            let end = T0 + 36 * SLICE;
            let candidate = "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, \
                               attempts, next_attempt_at, status) \
                             VALUES ($1, 'clearnet', $2, 'event', $2, 0, $2, 'waiting')";
            let new = w.url("none");
            let pg = w.db.postgres();
            pg.execute(candidate, &[&new, &at(T0)]).await.unwrap();
            let held = bigbrotr_census::cycle::start(&w.store, &w.sim, STILL);
            let held = held.await.unwrap();
            w.sim.at_least(end);
            spend(end).await;
            let tester = Tester::new(&w.dialer);
            let pass = validate::pass(&tester, &w.store, held.lock(), &w.sim).await;
            assert_eq!(pass.unwrap().failed, u64::from(own), "attempts");
        }
    }

    // Property: a host with more `dormant` relays than its rest has room for in a day asks each of them in turn: the
    // one whose last check is the oldest goes first, so none waits for ever. 20 `active` relays beside a collect leave
    // 2 connections an hour, 48 a day, and 60 `dormant` ones are due each day: in 3 days each has a check. Source of
    // truth: docs/spec/census.md#host-part ("The rest is for everything else"); the rows of the rounds.
    #[tokio::test]
    async fn dormant_oldest_first() {
        let w = Many::new(80, true).await;
        for i in 0..20 {
            w.relay(i, "active", "up").await;
        }
        let mut dormant = Vec::new();
        for i in 20..80 {
            dormant.push(w.relay(i, "dormant", "down").await);
            w.net
                .set_hostile(
                    i,
                    Some(Hostile::Refuse(Refusal::Upgrade {
                        status: 502,
                        retry_after_s: None,
                        headers: Vec::new(),
                    })),
                )
                .unwrap();
        }
        let pg = w.db.postgres();
        pg.execute(
            "UPDATE relay_url SET recheck_at = $1 WHERE state = 'dormant'",
            &[&at(T0)],
        )
        .await
        .unwrap();
        let mut census = Checks::new(&w.dialer, STILL, None);
        let mut opens: HashMap<u32, usize> = HashMap::new();
        for k in 0..864 {
            for (relay, at_ms) in w.round(&mut census, T0 + k * SLICE, &[]).await {
                *opens.entry(relay).or_default() += 1;
                // As the end of a round writes it (`cycle::close`).
                pg.execute(
                    "UPDATE relay_url SET recheck_at = $2 WHERE id = $1 AND state = 'dormant'",
                    &[&relay.cast_signed(), &at(at_ms + 24 * HOUR)],
                )
                .await
                .unwrap();
            }
        }
        let ids = dormant.iter().map(|id| id.0);
        let never: Vec<u32> = ids.filter(|id| !opens.contains_key(id)).collect();
        assert_eq!(never, Vec::<u32>::new());
    }

    // Property: on a host with an interval above 30 min (5 relays beside a collect: 60 min) the relay with the oldest
    // check is next, also in a census that starts again and reads the checks from the record; a relay that joins goes
    // before all; a `down` relay is not checked again before the step of its ladder has passed, 6 h from the second day
    // on, while the others go on. Source of truth: docs/spec/census.md#host-part ("One line per host"), #cadence ("An
    // `active` · `down` relay"); the rows of the rounds.
    #[tokio::test]
    async fn line_of_a_host() {
        let w = Many::new(6, true).await;
        let mut ids = Vec::new();
        for i in 0..5 {
            ids.push(w.relay(i, "active", "up").await);
        }
        let held = bigbrotr_census::cycle::start(&w.store, &w.sim, STILL)
            .await
            .unwrap();
        let mut order = Vec::new();
        let mut started = T0;
        // 40 min, 12 min from one check to the next: 3 or 4 relays, each in a round of its own.
        let mut census = Checks::new(&w.dialer, STILL, None);
        for k in 0..8 {
            w.sim.at_least(started);
            let round = census.round(&w.store, &w.sim, started, started + SLICE);
            let mut checked = round.await.unwrap();
            census.settle(&w.store, &mut checked).await.unwrap();
            census.stored(std::mem::take(&mut checked.seen));
            let opens = checked.rows.iter().filter(|r| r.kind == CheckKind::Open);
            order.extend(opens.map(|r| r.relay));
            commit(&w.db, &held, checked, k + 1, started, started + SLICE).await;
            started += SLICE;
        }
        drop(census);
        assert!((3..=4).contains(&order.len()), "{order:?}");

        // Started again: the relays with no check first, then those with the oldest one.
        let mut census = Checks::new(&w.dialer, STILL, None);
        let mut next = async |census: &mut Checks<'_, Fixed>, n: usize| {
            let mut got = Vec::new();
            while got.len() < n {
                let opens = w.round(census, started, &[]).await;
                got.extend(opens.iter().map(|(relay, _)| *relay));
                started += SLICE;
                assert!(started < T0 + 24 * HOUR, "{got:?}");
            }
            got
        };
        let rest = next(&mut census, 5 - order.len()).await;
        assert!(rest.iter().all(|r| !order.contains(r)), "{rest:?}");
        order.extend(rest);
        assert_eq!(next(&mut census, 5).await, order);

        let new = w.relay(5, "active", "unknown").await;
        assert_eq!(next(&mut census, 1).await, [new.0]);
        order.push(new.0);

        // Down for two days: its step is 6 h.
        let down = RelayId(order[0]);
        let pg = w.db.postgres();
        let id = i32::try_from(down.0).unwrap();
        pg.execute("UPDATE relay_url SET health = 'down' WHERE id = $1", &[&id])
            .await
            .unwrap();
        pg.execute(
            "INSERT INTO relay_state_log (relay_url_id, at, from_state, to_state, health, round_outcome, reason, round) \
             VALUES ($1, $2, 'active', 'active', 'down', 'failed', 'round', 3)",
            &[&id, &at(T0 - 48 * HOUR)],
        )
        .await
        .unwrap();
        let of_others: Vec<u32> = order[1..5].to_vec();
        let got = next(&mut census, 10).await;
        assert_eq!(got[..4], of_others);
        assert!(!got.contains(&down.0), "{got:?}");
    }
}
