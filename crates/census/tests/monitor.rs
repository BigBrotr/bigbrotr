//! The `http`, `dns`, `ssl`, `net` and `geo` checks (docs/spec/census.md#checks, #cadence, #geo) and the vantage of a
//! round (#canary) against local relays, TLS fronts, a SOCKS5 proxy and the engines of compose.yaml. The rows are read
//! with SQL. Every address is of 127.0.0.0/8, every certificate is one of crates/net/tests/data/tls, and the address
//! databases are files that the test writes.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "common/clock.rs"]
mod clock;
#[path = "common/mmdb.rs"]
mod mmdb;
#[allow(dead_code, reason = "the tests of `net` use the rest of it")]
#[path = "../../net/tests/common/socks.rs"]
mod socks;
#[path = "../../net/tests/common/tls.rs"]
mod tls;

mod monitor {
    use std::collections::{BTreeMap, HashMap};
    use std::future::Future;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::path::{Path, PathBuf};
    use std::pin::Pin;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    use bigbrotr_census::alias::Tester;
    use bigbrotr_census::canary::Canary;
    use bigbrotr_census::checks::{Checks, Net};
    use bigbrotr_census::cycle::{self, Held};
    use bigbrotr_census::discover::Options;
    use bigbrotr_census::epochs::Epochs;
    use bigbrotr_census::metrics::CensusMetrics;
    use bigbrotr_census::places::{Places, Vantage};
    use bigbrotr_census::validate::{self, Tally};
    use bigbrotr_core::doc::{CheckStatus, Health};
    use bigbrotr_core::sign::Signer;
    use bigbrotr_core::url::{Network, RelayUrl, canonical};
    use bigbrotr_net::addr::{CdnRanges, Clock, Table};
    use bigbrotr_net::dial::{Dns, Guard, Resolve};
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_net::socks::Proxy as Tor;
    use bigbrotr_replay::{Config, Handle, Rate, Server};
    use bigbrotr_store::coordination::Coordination;
    use bigbrotr_store::migrations::Target;
    use bigbrotr_store::testkit::{Manual, TempDb};
    use bigbrotr_store::writer::{CheckKind, CheckRow, RoundRow};
    use bigbrotr_store::{Store, chain, governor};
    use tokio::io::AsyncWriteExt;
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{mpsc, watch};

    use crate::clock::{Going, STILL, Virtual};
    use crate::mmdb::{self, Value};
    use crate::socks::Proxy;
    use crate::tls::{EXPIRED, Front, LEAF, SELF_SIGNED, roots};

    /// 2026-12-09 22:00:00 UTC: an hour boundary and a slice boundary.
    const T0: i64 = 1_796_853_600_000;
    const HOUR: i64 = 3_600_000;
    /// One interval of the `open` + `read` check: an `up` relay is due once in it.
    const HALF: i64 = HOUR / 2;
    const ONION: &str = "2gzyxa5ihm7nsggfxnu52rck2vv4rvmdlkiu3zzui5du4xyclen53wid.onion";
    /// A wait on an event that never comes fails the test here: a hang guard, never a measure.
    const DEADLINE: Duration = Duration::from_secs(120);

    /// The resolver of a test: each host name to its loopback addresses, and the names that it was asked for.
    #[derive(Clone, Default)]
    struct Hosts(
        Arc<Mutex<HashMap<String, Vec<IpAddr>>>>,
        Arc<Mutex<Vec<String>>>,
    );

    impl Hosts {
        fn set(&self, host: &str, ips: &[Ipv4Addr]) {
            let ips = ips.iter().copied().map(IpAddr::V4).collect();
            self.0.lock().unwrap().insert(host.to_owned(), ips);
        }
    }

    impl Resolve for Hosts {
        async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
            self.1.lock().unwrap().push(host.to_owned());
            self.0.lock().unwrap().get(host).cloned().ok_or(Dns::NoName)
        }
    }

    /// The database and the time of a census whose rounds a test makes one by one.
    struct World {
        db: TempDb,
        clock: Manual,
        hosts: Hosts,
        store: Store,
        held: Held,
        net: Net<Hosts>,
    }

    impl World {
        async fn new(guard: Guard, cdn: &str) -> World {
            let db = TempDb::new().await;
            let clock = Manual::new(T0);
            let store = db.store_as("census").await;
            let held = cycle::start(&store, &clock, STILL).await.unwrap();
            let hosts = Hosts::default();
            let net = dialer(&db, &clock, &hosts, guard, cdn).await;
            World {
                db,
                clock,
                hosts,
                store,
                held,
                net,
            }
        }

        /// The census starts again with `guard`: a new dialer on the same record.
        async fn restarts(&mut self, guard: Guard) {
            self.net = dialer(&self.db, &self.clock, &self.hosts, guard, "").await;
        }

        /// Enters `urls` as candidates that are due now.
        async fn candidates(&self, urls: &[RelayUrl]) {
            let due = validate::seeds(urls, self.clock.now());
            let at = SystemTime::UNIX_EPOCH + Duration::from_millis(T0.cast_unsigned());
            self.held.lock().seed(&due, "test", at).await.unwrap();
        }

        async fn validate(&self) -> Tally {
            let tester = Tester::new(&self.net);
            validate::pass(&tester, &self.store, self.held.lock(), &self.clock)
                .await
                .unwrap()
        }

        /// The checks of a census that starts now: what it knows of the checks before is in the store.
        fn checks(&self, places: Places) -> Checks<'_, Hosts> {
            Checks::new(&self.net, STILL, None).with_places(places)
        }

        /// Registers `url`, a relay that is `active` with this health. A name of clearnet gets the address 127.0.0.1.
        async fn relay(&self, url: &str, health: &str) -> u32 {
            let url = canonical(url).unwrap();
            if url.ip().is_none() && url.network() == Network::Clearnet {
                self.hosts.set(url.host(), &[Ipv4Addr::LOCALHOST]);
            }
            let sql = "WITH new AS (INSERT INTO host (name, network) VALUES ($1, $3) ON CONFLICT DO NOTHING RETURNING id), \
                 h AS (SELECT id FROM new UNION ALL SELECT id FROM host WHERE name = $1) \
                 INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
                   discovered_source) \
                 SELECT $2, 1, h.id, $3, 'active', $4, now(), now(), 'seed' FROM h RETURNING id";
            let network = url.network().as_str();
            let row = self
                .db
                .postgres()
                .query_one(sql, &[&url.host(), &url.as_str(), &network, &health])
                .await
                .unwrap();
            row.get::<_, i32>(0).cast_unsigned()
        }

        /// The round of the 30 min from `from`, stored as the loop of rounds stores it.
        async fn round(&self, checks: &mut Checks<'_, Hosts>, number: u32, from: i64) {
            self.clock.set(from);
            let to = from + HALF;
            let mut checked = checks
                .round(&self.store, &Going(&self.clock), from, to)
                .await
                .unwrap();
            let contents = checks.settle(&self.store, &mut checked).await.unwrap();
            let (sender, mut sent) = mpsc::channel(1);
            let mut epochs = Epochs::new(sender, watch::channel(None).1, number);
            let mut round = epochs.open().await.unwrap();
            round.contents(contents);
            let lock = self.held.lock();
            round.copies(lock, &checked.through).await.unwrap();
            round.checks(lock, checked.rows).await.unwrap();
            let row = RoundRow {
                started_ms: from,
                finished_ms: to,
                canary_ok: true,
                unknown: false,
                subjects: round.subjects(),
                families: None,
                vantage: String::new(),
                vantage_asn: None,
                clock_offset_s: None,
            };
            round.send(row, |_| Health::Up).await.unwrap();
            let mut writer = self.db.census_writer().await;
            writer
                .commit_census(&mut sent.try_recv().unwrap())
                .await
                .unwrap();
            checks.stored(checked.seen);
        }

        /// The one text that `sql` selects from each row.
        async fn texts(&self, sql: &str) -> Vec<String> {
            texts(&self.db, sql).await
        }

        /// `texts` of `sql` over the views of `bb`. The dictionary that they read logs in as a user that an installation
        /// defines in `deploy/clickhouse/users.d`.
        async fn view(&self, sql: &str) -> Vec<String> {
            for sql in [
                "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'"
                    .to_owned(),
                format!("GRANT SELECT ON {}.relay_canon TO canon_loader", self.db.name()),
            ] {
                self.db.clickhouse().query(&sql).execute().await.unwrap();
            }
            let names = Target {
                database: self.db.name().to_owned(),
                reads_threads: 1,
            };
            self.texts(&names.statement(sql)).await
        }
    }

    /// A clock that goes on by 10 s each time it is read.
    struct Passing(AtomicI64);

    impl chain::Clock for Passing {
        fn now_ms(&self) -> i64 {
            self.0.fetch_add(10_000, Ordering::SeqCst)
        }

        fn until(&self, _at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            Box::pin(std::future::ready(()))
        }
    }

    async fn dialer(
        db: &TempDb,
        clock: &Manual,
        hosts: &Hosts,
        guard: Guard,
        cdn: &str,
    ) -> Net<Hosts> {
        // No dial of a check waits for a new connection.
        let time: Arc<dyn Clock> = Arc::new(Virtual::new(clock).a_minute_at_most());
        let cdn = CdnRanges::parse(cdn).unwrap();
        Net::new(
            guard,
            hosts.clone(),
            Table::with_cdn(Arc::clone(&time), &NetMetrics::default(), cdn),
            time,
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            Duration::from_millis(200),
        )
    }

    /// The guard of a census with Tor on, behind `proxy`.
    fn tor(proxy: &Proxy) -> Guard {
        Guard::default().with_tor(Tor::parse(&proxy.url()).unwrap())
    }

    /// The Tor relay number `n` of 1,024 on port 80.
    fn onion(n: usize) -> RelayUrl {
        const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
        let [a, b] = [n / 32, n % 32].map(|d| char::from(BASE32[d]));
        canonical(&format!("ws://{a}{b}{}d.onion", "a".repeat(53))).unwrap()
    }

    /// Each kind of row in `checks`, with the number of its rows.
    const KINDS: &str = "SELECT concat(toString(type), ' ', toString(status), ' ', toString(reason), ' ', \
        toString(count())) AS row FROM checks GROUP BY type, status, reason ORDER BY toString(type), row";

    async fn texts(db: &TempDb, sql: &str) -> Vec<String> {
        db.clickhouse().query(sql).fetch_all().await.unwrap()
    }

    async fn replay(relays: usize) -> Handle {
        let config = Config {
            corpus: Vec::new(),
            relays,
            rate: Rate::off(),
            hostile: Vec::new(),
            classes: Vec::new(),
            served_log: None,
        };
        Server::spawn(config).await.unwrap()
    }

    /// An empty directory of this test.
    fn directory(name: &str) -> PathBuf {
        let of = format!("monitor-{name}-{}", std::process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(of);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// Writes `bytes` to `path` with the modification time `n` s after the epoch, another one for each version.
    fn write(path: &Path, bytes: &[u8], n: u64) {
        std::fs::write(path, bytes).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(n))
            .unwrap();
    }

    /// 2026-12-01 and 2027-01-01, 12:00 UTC.
    const DECEMBER: u64 = 1_796_126_400;
    const JANUARY: u64 = 1_798_804_800;

    /// What a city database says of a place, with the fields that the census must not read.
    fn place(country: &'static str, lat: f64, lon: f64, radius: u16) -> Value {
        Value::Map(vec![
            (
                "city",
                Value::Map(vec![(
                    "names",
                    Value::Map(vec![("en", Value::Text("SomeTown"))]),
                )]),
            ),
            (
                "country",
                Value::Map(vec![("iso_code", Value::Text(country))]),
            ),
            (
                "location",
                Value::Map(vec![
                    ("accuracy_radius", Value::U16(radius)),
                    ("latitude", Value::Double(lat)),
                    ("longitude", Value::Double(lon)),
                    ("time_zone", Value::Text("Some/Zone")),
                ]),
            ),
            (
                "postal",
                Value::Map(vec![("code", Value::Text("SomePostal"))]),
            ),
            (
                "subdivisions",
                Value::List(vec![Value::Map(vec![(
                    "iso_code",
                    Value::Text("SomeRegion"),
                )])]),
            ),
        ])
    }

    fn asn(number: u32, name: &'static str) -> Value {
        Value::Map(vec![
            ("autonomous_system_number", Value::U32(number)),
            ("autonomous_system_organization", Value::Text(name)),
        ])
    }

    const fn lo(n: u8) -> Ipv4Addr {
        Ipv4Addr::new(127, 0, 0, n)
    }

    /// Each `ssl` row: port, status, reason, `verify`, protocol and fingerprint.
    const SSL: &str = "SELECT concat(toString(port), ' ', toString(status), ' ', toString(reason), ' ', \
         toString(verify), ' ', ifNull(tls_version, '-'), ' ', ifNull(lower(hex(cert)), '-')) FROM checks \
         WHERE type = 'ssl' AND relay = 0 ORDER BY at, port";

    fn sha256(bytes: &[u8]) -> String {
        use bigbrotr_core::{Digest, Sha256};
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    // Property: one `ssl` check per port of a host reads the certificate, the verdict and the protocol from one
    // handshake: an expired, a self-signed and a wrong-host certificate give `fail` `tls` with their `verify` word, a
    // valid one `ok`. A port that answers plain HTTP ends the handshake with no certificate: `tls` with `error`. A port
    // that takes no connection fails with the reason of the dial and no `verify`; a paused host gives `skip` `monitor`.
    // Each certificate has one `certs` row with its fields, also when two checks and a check of the next interval of
    // 6 h got it. Source of truth: the DER files and their README; the word list of docs/spec/census.md#checks; SHA-256
    // of the files, by the test.
    #[tokio::test]
    async fn ssl_one_handshake() {
        let net = replay(1).await;
        let fronts = [LEAF, EXPIRED, SELF_SIGNED, LEAF, LEAF];
        let mut ports = Vec::new();
        let mut running = Vec::new();
        for cert in fronts {
            let front = Front::spawn(cert, net.addr(0)).await.unwrap();
            ports.push(front.addr.port());
            running.push(front);
        }
        // A port that nothing listens on: its listener is gone.
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        ports.push(closed.local_addr().unwrap().port());
        drop(closed);
        let plain = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        ports.push(plain.local_addr().unwrap().port());
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = plain.accept().await.unwrap();
                tokio::spawn(async move {
                    // The client can be gone before the answer.
                    let _ = stream
                        .write_all(b"HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\n\r\n")
                        .await;
                    // A close with bytes unread is a reset, which can take the answer from the client.
                    let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
                });
            }
        });

        let w = World::new(Guard::default().with_roots(roots()), "").await;
        let names = [
            "relay.test",
            "relay.test",
            "relay.test",
            "other.test",
            "paused.test",
            "relay.test",
            "plain.test",
        ];
        let mut ids = Vec::new();
        for (name, port) in names.into_iter().zip(&ports) {
            ids.push(w.relay(&format!("wss://{name}:{port}"), "up").await);
        }
        w.db.postgres()
            .execute(
                "INSERT INTO relay_status (relay, at, socket, attempts, refused_until, refused_wait) \
                 VALUES ($1, now(), 'probe', 0, to_timestamp($2::bigint / 1000.0), 600)",
                &[&ids[4].cast_signed(), &(T0 + 24 * HOUR)],
            )
            .await
            .unwrap();

        let mut checks = w.checks(Places::default());
        w.round(&mut checks, 1, T0).await;
        let (leaf, expired, own) = (sha256(LEAF), sha256(EXPIRED), sha256(SELF_SIGNED));
        let want = [
            format!("ok  ok TLSv1.3 {leaf}"),
            format!("fail tls expired TLSv1.3 {expired}"),
            format!("fail tls self-signed TLSv1.3 {own}"),
            format!("fail tls hostname TLSv1.3 {leaf}"),
            "skip monitor  - -".to_owned(),
            "fail port-closed  - -".to_owned(),
            "fail tls error - -".to_owned(),
        ];
        let mut want: Vec<String> = want
            .iter()
            .zip(&ports)
            .map(|(row, port)| format!("{port} {row}"))
            .collect();
        want.sort_unstable();
        let mut got = w.texts(SSL).await;
        got.sort_unstable();
        assert_eq!(got, want);
        // The `open`, the `GET` and the handshake: one connection each.
        let conns: i64 =
            w.db.postgres()
                .query_one(
                    "SELECT conns_day::bigint FROM relay_status WHERE relay = $1",
                    &[&ids[0].cast_signed()],
                )
                .await
                .unwrap()
                .get(0);
        assert_eq!(conns, 3);

        let certs = "SELECT concat(lower(hex(fingerprint)), ' ', subject_cn, ' ', arrayStringConcat(san, ','), ' ', \
             issuer_cn, ' ', issuer_org, ' ', toString(toUnixTimestamp(not_after)), ' ', key_type, ' ', \
             toString(length(der))) FROM certs ORDER BY issuer_cn, not_after";
        let ca = "relay.test relay.test BigBrotr test CA ";
        let end = u32::MAX;
        let stored = [
            // 2000-01-02 00:00:00 UTC.
            format!("{expired} {ca} 946771200 ecdsa-p256 {}", EXPIRED.len()),
            format!("{leaf} {ca} {end} ecdsa-p256 {}", LEAF.len()),
            format!(
                "{own} relay.test relay.test relay.test  {end} ecdsa-p256 {}",
                SELF_SIGNED.len()
            ),
        ];
        assert_eq!(w.texts(certs).await, stored);
        w.round(&mut checks, 2, T0 + 6 * HOUR).await;
        assert_eq!(w.texts(SSL).await.len(), 14);
        assert_eq!(w.texts(certs).await, stored);
    }

    /// The `net` and `geo` rows of the round `round`: type, status, reason, address and edition.
    fn looked(round: u32) -> String {
        format!(
            "SELECT concat(toString(type), ' ', toString(status), toString(reason), ' ', \
             ifNull(replaceOne(toString(ip), '::ffff:', ''), '-'), ' ', ifNull(ip_edition, '-')) AS row FROM checks \
             WHERE type IN ('net', 'geo') AND relay = 0 AND round = {round} ORDER BY row"
        )
    }

    // Property: with both databases `net` and `geo` run once for each new address of an `open` or a `dns` answer, also
    // when two hosts have it, and not again in the next round nor after a restart; a new `build_epoch` runs them again
    // for the addresses that a check sees from then on; a changed file that is no database leaves the edition before.
    // A database that fails on an address gives `unknown` and no `ip_info` row, in each round that sees the address.
    // An address that a database does not hold is `ok` with no value, one of the test ranges has its `cdn`, and no column
    // holds the city, the region, the postal code or the time zone of the file. Without a file the host gets `skip`
    // `no-database` with its `dns` check. Source of truth: the files that this test writes; docs/spec/census.md#geo.
    #[tokio::test]
    async fn address_checks_on_change() {
        let net = replay(2).await;
        let w = World::new(
            Guard::default(),
            "127.0.0.2/32 test-cdn https://cdn.example/ranges\n",
        )
        .await;
        for (i, name) in ["one", "two"].into_iter().enumerate() {
            w.relay(&format!("ws://{name}.test:{}", net.addr(i).port()), "up")
                .await;
        }
        let dir = directory("address");
        let (geo, asns) = (dir.join("geo.mmdb"), dir.join("asn.mmdb"));
        let city = |build| {
            let prefixes = [
                (lo(1), 32, place("IT", 41.9, 12.5, 20)),
                (lo(2), 32, place("DE", 50.5, 8.25, 200)),
            ];
            mmdb::file("Test-City", build, &prefixes)
        };
        write(&geo, &city(DECEMBER), 1);
        let prefixes = [(lo(0), 30, asn(64_500, "An org"))];
        write(&asns, &mmdb::file("Test-ASN", DECEMBER, &prefixes), 1);
        let places = || Places::new(Some(geo.clone()), Some(asns.clone()), Vantage::Off);

        let mut checks = w.checks(places());
        w.round(&mut checks, 1, T0).await;
        let row = |kind, ip, edition: &str| format!("{kind} ok {ip} {edition}");
        let both = |ip, build: &str| {
            [
                row("geo", ip, &format!("Test-City {build}")),
                row("net", ip, "Test-ASN 2026-12-01"),
            ]
        };
        assert_eq!(w.texts(&looked(1)).await, both("127.0.0.1", "2026-12-01"));
        w.round(&mut checks, 2, T0 + HALF).await;
        assert_eq!(w.texts(&looked(2)).await, [""; 0]);

        // A changed address of a `dns` answer, and one that no database holds.
        w.hosts.set("one.test", &[lo(2), lo(9)]);
        let mut checks = w.checks(places());
        w.round(&mut checks, 3, T0 + 6 * HOUR).await;
        let mut want = both("127.0.0.2", "2026-12-01").to_vec();
        want.extend(both("127.0.0.9", "2026-12-01"));
        want.sort_unstable();
        assert_eq!(w.texts(&looked(3)).await, want);

        // A file that is cut short, as in the middle of a copy: nothing changes.
        let next = city(JANUARY);
        write(&geo, &next[..next.len() / 2], 2);
        w.round(&mut checks, 4, T0 + 6 * HOUR + HALF).await;
        assert_eq!(w.texts(&looked(4)).await, [""; 0]);
        write(&geo, &next, 3);
        w.round(&mut checks, 5, T0 + 7 * HOUR).await;
        assert_eq!(
            w.texts(&looked(5)).await,
            [row("geo", "127.0.0.1", "Test-City 2027-01-01")]
        );

        // A database that fails on an address says nothing of it: `unknown`, no `ip_info` row, and it is looked up again
        // when a check sees it next.
        let lost = mmdb::file("Test-City", JANUARY + 86_400, &[(lo(1), 32, Value::Lost)]);
        write(&geo, &lost, 4);
        for round in [6, 7] {
            w.round(&mut checks, round, T0 + (8 + i64::from(round)) * HALF)
                .await;
            assert_eq!(
                w.texts(&looked(round)).await,
                ["geo unknownmonitor 127.0.0.1 Test-City 2027-01-02"]
            );
        }

        let info = "SELECT concat(replaceOne(toString(ip), '::ffff:', ''), ' ', edition, ' ', \
             ifNull(toString(asn), '-'), ' ', as_org, ' ', prefix, ' ', if(toStringCutToZero(country) = '', '-', toStringCutToZero(country)), ' ', \
             ifNull(toString(lat), '-'), ' ', ifNull(toString(lon), '-'), ' ', \
             ifNull(toString(accuracy_km), '-'), ' ', cdn) AS row FROM ip_info ORDER BY row";
        assert_eq!(
            w.texts(info).await,
            [
                "127.0.0.1 Test-ASN 2026-12-01 64500 An org 127.0.0.0/30 - - - - ",
                "127.0.0.1 Test-City 2026-12-01 -   IT 41.9 12.5 20 ",
                "127.0.0.1 Test-City 2027-01-01 -   IT 41.9 12.5 20 ",
                "127.0.0.2 Test-ASN 2026-12-01 64500 An org 127.0.0.0/30 - - - - test-cdn",
                "127.0.0.2 Test-City 2026-12-01 -   DE 50.5 8.25 200 test-cdn",
                "127.0.0.9 Test-ASN 2026-12-01 -   - - - - ",
                "127.0.0.9 Test-City 2026-12-01 -   - - - - ",
            ]
        );
        for table in ["ip_info", "checks", "relay_latest"] {
            let all = dump(&w.db, table).await;
            for word in ["SomeTown", "SomeRegion", "SomePostal", "Some/Zone"] {
                assert!(!all.contains(word), "{table} holds {word}");
            }
        }

        let mut checks = w.checks(Places::new(Some(dir.join("none.mmdb")), None, Vantage::Off));
        w.round(&mut checks, 8, T0 + 12 * HOUR).await;
        assert_eq!(
            w.texts(&looked(8)).await,
            [
                "geo skipno-database - -",
                "geo skipno-database - -",
                "net skipno-database - -",
                "net skipno-database - -"
            ]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Every row of `table` as text.
    async fn dump(db: &TempDb, table: &str) -> String {
        let bytes = db
            .clickhouse()
            .query(&format!("SELECT * FROM {table}"))
            .fetch_bytes("TSV")
            .unwrap()
            .collect()
            .await
            .unwrap();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    // Property: in 24 h `dns` and `ssl` run 4 times for each host, once per interval of 6 h whatever its relays, `http`
    // 4 times for each relay, from its `open`; a relay without `wss` gets `skip` `not-applicable` for `ssl`, and an
    // overlay relay for `dns`, `ssl`, `net` and `geo`. The counts start after the first round, which checks each subject
    // once. Source of truth: the table of docs/spec/census.md#cadence; the count of the rows by SQL.
    #[tokio::test]
    async fn cadence_per_type() {
        let net = replay(2).await;
        let front = Front::spawn(LEAF, net.addr(0)).await.unwrap();
        let proxy = Proxy::to(net.addr(1)).await;
        let guard = Guard::default()
            .with_roots(roots())
            .with_tor(Tor::parse(&proxy.url()).unwrap());
        let w = World::new(guard, "").await;
        let plain = net.addr(0).port();
        for url in [
            format!("ws://plain.test:{plain}/a"),
            format!("ws://plain.test:{plain}/b"),
            format!("wss://relay.test:{}", front.addr.port()),
            format!("ws://{ONION}"),
        ] {
            w.relay(&url, "up").await;
        }
        let mut checks = w.checks(Places::default());
        let counts = |from: i64, to: i64| {
            format!(
                "SELECT concat(h.name, ' ', toString(c.type), ' ', toString(c.status), toString(c.reason), ' ', \
                 toString(count()), ' of ', toString(uniqExact(c.relay))) AS row FROM checks AS c \
                 JOIN hosts AS h ON h.id = c.host WHERE c.type IN ('http', 'dns', 'ssl', 'net', 'geo') \
                 AND c.at >= fromUnixTimestamp64Milli({from}) AND c.at < fromUnixTimestamp64Milli({to}) \
                 GROUP BY h.name, c.type, c.status, c.reason ORDER BY row"
            )
        };
        w.round(&mut checks, 1, T0).await;
        for n in 1..=48 {
            w.round(&mut checks, n + 1, T0 + i64::from(n) * HALF).await;
        }
        let want = |each: u32| {
            let mut want = vec![
                format!("{ONION} dns skipnot-applicable {each} of 1"),
                format!("{ONION} geo skipnot-applicable {each} of 1"),
                format!("{ONION} http ok {each} of 1"),
                format!("{ONION} net skipnot-applicable {each} of 1"),
                format!("{ONION} ssl skipnot-applicable {each} of 1"),
                format!("plain.test dns ok {each} of 1"),
                format!("plain.test geo skipno-database {each} of 1"),
                format!("plain.test http ok {} of 2", 2 * each),
                format!("plain.test net skipno-database {each} of 1"),
                format!("plain.test ssl skipnot-applicable {each} of 1"),
                format!("relay.test dns ok {each} of 1"),
                format!("relay.test geo skipno-database {each} of 1"),
                format!("relay.test http ok {each} of 1"),
                format!("relay.test net skipno-database {each} of 1"),
                format!("relay.test ssl ok {each} of 1"),
            ];
            want.sort_unstable();
            want
        };
        assert_eq!(w.texts(&counts(T0, T0 + HALF)).await, want(1));
        let day = T0 + HALF..T0 + HALF + 24 * HOUR;
        assert_eq!(w.texts(&counts(day.start, day.end)).await, want(4));
        // The proxy resolved the overlay name, and no other name went to it.
        assert!(proxy.requests().iter().all(|r| r.name == ONION));
    }

    // Property: a Tor relay has its `open`, `read`, `nip11`, `http` and write probe `ok` through the proxy, and `dns`,
    // `ssl`, `net` and `geo` as `skip` `not-applicable`; the proxy gets its name as a name, and the resolver never does.
    // Source of truth: the table of docs/spec/census.md#networks; the requests that the proxy read (RFC 1928, 5: 3 is a
    // domain name); the rows by SQL.
    #[tokio::test]
    async fn tor_checks_through_proxy() {
        let net = replay(1).await;
        net.set_nip11(0, Some(serde_json::json!({ "name": "hidden" })));
        let proxy = Proxy::to(net.addr(0)).await;
        let mut w = World::new(tor(&proxy), "").await;
        w.net = w
            .net
            .with_probe(Some(Signer::from_secret([7; 32]).unwrap()));
        w.relay(&format!("ws://{ONION}"), "up").await;
        let mut checks = w.checks(Places::default());
        // The write probe of the relay has its time in this day.
        for n in 0..48 {
            w.round(&mut checks, n + 1, T0 + i64::from(n) * HALF).await;
        }
        let rows = w.texts(KINDS).await;
        let of = |kind: &str| rows.iter().filter(|r| r.starts_with(kind)).count();
        for (kind, said) in [
            ("open ", "ok  48"),
            ("read ", "ok  48"),
            ("nip11 ", "ok  "),
            ("http ", "ok  "),
            ("write ", "ok  1"),
            ("stored ", "ok  1"),
            ("dns ", "skip not-applicable "),
            ("ssl ", "skip not-applicable "),
            ("net ", "skip not-applicable "),
            ("geo ", "skip not-applicable "),
        ] {
            assert_eq!(of(kind), 1, "{kind}: {rows:?}");
            assert_eq!(of(&format!("{kind}{said}")), 1, "{kind}: {rows:?}");
        }
        for r in proxy.requests() {
            assert_eq!((r.name.as_str(), r.head[3], r.port), (ONION, 3, 80));
        }
        assert_eq!(*w.hosts.1.lock().unwrap(), Vec::<String>::new());
    }

    // Property: with Tor off a Tor relay of the registry is not dialled, and each of its checks is `skip`
    // `not-applicable` once per interval; a Tor candidate stays due with no attempt. Once Tor is on, the next pass
    // validates the candidate and the next round checks the relay. Source of truth: docs/spec/census.md#networks ("Tor
    // off by default") and #dial-guard (the vector `x.onion` with Tor off); the rows by SQL.
    #[tokio::test]
    async fn tor_off_skips() {
        let net = replay(1).await;
        let proxy = Proxy::to(net.addr(0)).await;
        let mut w = World::new(Guard::default(), "").await;
        w.relay(&format!("ws://{ONION}"), "up").await;
        w.candidates(&[onion(1)]).await;
        let waiting = "SELECT count(*) FROM candidate WHERE status = 'waiting' AND attempts = 0 AND last_reason IS NULL \
            AND next_attempt_at = $1";
        let due = std::time::UNIX_EPOCH + Duration::from_millis(T0.unsigned_abs());
        let candidates = async |w: &World| -> i64 {
            let row = w.db.postgres().query_one(waiting, &[&due]).await;
            row.unwrap().get(0)
        };
        {
            let mut checks = w.checks(Places::default());
            for n in 0..4 {
                w.round(&mut checks, n + 1, T0 + i64::from(n) * HALF).await;
            }
        }
        assert_eq!(w.validate().await, Tally::default());
        assert_eq!(candidates(&w).await, 1);
        let rows = w.texts(KINDS).await;
        let kinds: Vec<&str> = rows.iter().filter_map(|r| r.split(' ').next()).collect();
        let all = ["dns", "geo", "http", "net", "nip11", "open", "read", "ssl"];
        assert_eq!(kinds, all, "{rows:?}");
        assert!(rows.iter().all(|r| r.contains(" skip not-applicable ")));
        assert!(rows.contains(&"open skip not-applicable 4".to_owned()));

        w.restarts(tor(&proxy)).await;
        assert_eq!(w.validate().await.passed, 1);
        assert_eq!(candidates(&w).await, 0);
        let mut checks = w.checks(Places::default());
        w.round(&mut checks, 5, T0 + 4 * HALF).await;
        let open = "SELECT concat(toString(status), ' ', toString(count())) AS row FROM checks \
            WHERE type = 'open' AND round = 5 GROUP BY status";
        assert_eq!(w.texts(open).await, ["ok 2"]);
        assert_eq!(*w.hosts.1.lock().unwrap(), Vec::<String>::new());
    }

    // Property: 60 Tor relays due at once and 30 Tor candidates beside them, whose connections the proxy holds, never
    // have more than 20 connections together, and each gets its check. Source of truth: docs/spec/census.md#pace, rule
    // 5 (20 parallel checks on Tor); the connections that the proxy counted.
    #[tokio::test]
    async fn overlay_parallel_cap() {
        let net = replay(1).await;
        let proxy = Proxy::to(net.addr(0)).await;
        let w = World::new(tor(&proxy), "").await;
        for n in 0..60 {
            w.relay(onion(n).as_str(), "unknown").await;
        }
        let new: Vec<RelayUrl> = (60..90).map(onion).collect();
        w.candidates(&new).await;
        proxy.hold();
        let mut checks = w.checks(Places::default());
        let clock = Going(&w.clock);
        let round = checks.round(&w.store, &clock, T0, T0 + HALF);
        let release = async {
            for turn in 1..=4 {
                let first = std::time::Instant::now();
                while proxy.open().0 < 20 || proxy.requests().len() < turn * 20 {
                    assert!(
                        first.elapsed() < DEADLINE,
                        "turn {turn}: {:?}",
                        proxy.open()
                    );
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                proxy.reply(20);
            }
            proxy.reply(1_000);
        };
        let (checked, tally, ()) = tokio::join!(Box::pin(round), w.validate(), release);
        let opened = |r: &&CheckRow| r.kind == CheckKind::Open && r.status == CheckStatus::Ok;
        assert_eq!(checked.unwrap().rows.iter().filter(opened).count(), 60);
        assert_eq!(tally.passed, 30);
        assert_eq!(proxy.open().1, 20);
    }

    // Property: a backlog of Tor candidates, as a time with Tor off leaves it, holds back no clearnet candidate: with
    // 1,000 older ones due, as many as a pass takes, the next pass validates it. Source of truth:
    // docs/spec/census.md#networks ("Tor off by default": they stay due); the tally of the pass.
    #[tokio::test]
    async fn tor_backlog_beside_clearnet() {
        let net = replay(1).await;
        let proxy = Proxy::to(net.addr(0)).await;
        let w = World::new(tor(&proxy), "").await;
        // Each dial ends at once: no proxy takes it.
        drop(proxy);
        w.hosts.set("new.test", &[Ipv4Addr::LOCALHOST]);
        let new = canonical(&format!("ws://new.test:{}", net.addr(0).port())).unwrap();
        w.candidates(&[new]).await;
        let onions: Vec<String> = (0..1_000).map(|n| onion(n).as_str().to_owned()).collect();
        let before = SystemTime::UNIX_EPOCH + Duration::from_millis((T0 - HALF).cast_unsigned());
        let sql = "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, \
              next_attempt_at, status) SELECT unnest($1::text[]), 'tor', $2, 'seed', $2, $2, 'waiting'";
        w.db.postgres()
            .execute(sql, &[&onions, &before])
            .await
            .unwrap();
        // The pass ends after 30 attempts: each one takes 10 s, as one on Tor can.
        let clock = Passing(AtomicI64::new(T0));
        let tester = Tester::new(&w.net);
        let tally = validate::pass(&tester, &w.store, w.held.lock(), &clock).await;
        assert_eq!(tally.unwrap().passed, 1);
    }

    // Property: a database that the census may not open is read as soon as it may, though the time of the file is the same:
    // no restart and no new file is asked for. Source of truth: `chmod` changes no modification time (POSIX);
    // docs/spec/census.md#geo.
    #[tokio::test]
    async fn a_closed_database_is_read_once_it_opens() {
        use std::os::unix::fs::PermissionsExt;
        let net = replay(1).await;
        let w = World::new(Guard::default(), "").await;
        w.relay(&format!("ws://one.test:{}", net.addr(0).port()), "up")
            .await;
        let dir = directory("closed");
        let geo = dir.join("geo.mmdb");
        let places = [(lo(0), 24, place("IT", 41.9, 12.5, 20))];
        write(&geo, &mmdb::file("Test-City", DECEMBER, &places), 1);
        let mode = |bits| {
            std::fs::set_permissions(&geo, std::fs::Permissions::from_mode(bits)).unwrap();
        };
        mode(0o000);
        assert!(std::fs::read(&geo).is_err(), "root reads every file");
        let mut checks = w.checks(Places::new(Some(geo.clone()), None, Vantage::Off));
        let looked = |round: u32| {
            format!(
                "SELECT DISTINCT concat(toString(status), toString(reason), ' ', ifNull(ip_edition, '-')) AS row \
                 FROM checks WHERE type = 'geo' AND round = {round} ORDER BY row"
            )
        };
        w.round(&mut checks, 1, T0).await;
        assert_eq!(w.texts(&looked(1)).await, ["skipno-database -"]);
        mode(0o644);
        w.round(&mut checks, 2, T0 + 6 * HOUR).await;
        assert_eq!(w.texts(&looked(2)).await, ["ok Test-City 2026-12-01"]);
    }

    // Property: a relay that is `down` and that collect reads gets no `open` of the census, and the checks of its host
    // go on: the expired certificate that stops collect has its `ssl` row, and the host its copy. The probe of the
    // canary gives a relay its `http` row, with no second `open`, also when it asked the relay twice, once per address
    // family: the first of two rows alike, and the one with a verdict before one with none. An answer over one family is
    // an answer, so a `down` relay that did not answer over the other one has its `nip11` check. Source of truth:
    // docs/spec/census.md#cadence and #canary; SQL.
    #[tokio::test]
    async fn host_of_a_relay_not_opened() {
        use bigbrotr_census::monitor::METHOD;
        use bigbrotr_core::doc::CheckStatus;
        use bigbrotr_core::relay_state::CheckReason;
        use bigbrotr_store::writer::{CheckKind, CheckRow};
        let net = replay(1).await;
        let front = Front::spawn(EXPIRED, net.addr(0)).await.unwrap();
        let w = World::new(Guard::default().with_roots(roots()), "").await;
        let url = format!("wss://relay.test:{}", front.addr.port());
        let down = w.relay(&url, "down").await;
        w.db.postgres()
            .execute(
                "INSERT INTO relay_status (relay, at, socket, attempts) VALUES ($1, now(), 'backoff', 1)",
                &[&down.cast_signed()],
            )
            .await
            .unwrap();
        let (yes, no, none) = (CheckStatus::Ok, CheckStatus::Fail, CheckStatus::Unknown);
        let mut of_probe = Vec::new();
        let mut ids = Vec::new();
        // Each relay with its health and the `open`, the `read` and the `http` of its two questions.
        for (name, health, sets) in [
            ("probed", "up", [[yes, yes, yes], [yes, yes, yes]]),
            ("half", "up", [[yes, yes, yes], [none, none, none]]),
            ("late", "up", [[none, none, none], [yes, yes, yes]]),
            ("once", "down", [[yes, yes, yes], [yes, no, yes]]),
        ] {
            let relay = w
                .relay(&format!("ws://{name}.test:{}", net.addr(0).port()), health)
                .await;
            let host: i32 =
                w.db.postgres()
                    .query_one(
                        "SELECT host FROM relay WHERE id = $1",
                        &[&relay.cast_signed()],
                    )
                    .await
                    .unwrap()
                    .get(0);
            for (n, set) in (0..).zip(sets) {
                let kinds = [CheckKind::Open, CheckKind::Read, CheckKind::Http];
                for (kind, status) in kinds.into_iter().zip(set) {
                    let mut row = CheckRow::new(kind, host.cast_unsigned(), relay, T0 + n, status);
                    row.method = METHOD;
                    row.reason = match status {
                        CheckStatus::Fail => Some(CheckReason::Timeout),
                        CheckStatus::Unknown => Some(CheckReason::Monitor),
                        CheckStatus::Ok | CheckStatus::Skip => None,
                    };
                    of_probe.push(row);
                }
            }
            ids.push(relay);
        }
        let mut checks = w.checks(Places::default());
        checks.probed(&mut of_probe);
        assert_eq!(of_probe.len(), 4 * 2 * 2);
        w.round(&mut checks, 1, T0).await;
        let rows = "SELECT concat(h.name, ' ', toString(c.type), ' ', toString(c.relay), ' ', toString(c.status), \
             toString(c.reason), ' ', toString(c.verify)) AS row FROM checks AS c JOIN hosts AS h ON h.id = c.host \
             WHERE c.type NOT IN ('net', 'geo') ORDER BY row";
        let mut want = vec![
            "relay.test dns 0 ok ".to_owned(),
            "relay.test ssl 0 failtls expired".to_owned(),
        ];
        for (name, id) in ["probed", "half", "late", "once"].into_iter().zip(ids) {
            want.extend([
                format!("{name}.test dns 0 ok "),
                format!("{name}.test http {id} ok "),
                format!("{name}.test nip11 {id} failhttp "),
                format!("{name}.test ssl 0 skipnot-applicable "),
            ]);
        }
        want.sort_unstable();
        assert_eq!(w.texts(rows).await, want);
        assert_eq!(net.counters(0).upgrades.len(), 0);
    }

    // Property: after one round with every check, `bb.relay_check_latest` has one row per type for each relay: its own
    // `open`, `read`, `nip11` and `http`, and the `dns`, `ssl`, `net` and `geo` of its host, that of `ssl` by its port.
    // Source of truth: the eight types of docs/spec/census.md#checks that a round makes; the relays of this test.
    #[tokio::test]
    async fn relay_latest_every_type() {
        let net = replay(1).await;
        let w = World::new(Guard::default().with_roots(roots()), "").await;
        let mut urls = vec![format!("ws://relay.test:{}", net.addr(0).port())];
        let mut fronts = Vec::new();
        for _ in 0..2 {
            let front = Front::spawn(LEAF, net.addr(0)).await.unwrap();
            urls.push(format!("wss://relay.test:{}", front.addr.port()));
            fronts.push(front);
        }
        for url in &urls {
            w.relay(url, "up").await;
        }
        let mut checks = w.checks(Places::default());
        w.round(&mut checks, 1, T0).await;
        let of_host = |ssl: &str| {
            format!(
                "dns ok, geo skip no-database, http ok, net skip no-database, nip11 fail http, open ok, read ok, {ssl}"
            )
        };
        let mut want: Vec<String> = urls
            .iter()
            .map(|url| {
                let ssl = match url.starts_with("wss:") {
                    true => "ssl ok",
                    false => "ssl skip not-applicable",
                };
                format!("{url}: {}", of_host(ssl))
            })
            .collect();
        want.sort();
        let rows = "SELECT concat(relay, ': ', arrayStringConcat(arraySort(groupArray( \
               concat(toString(type), ' ', toString(status), if(reason IS NULL, '', concat(' ', reason))))), ', ')) AS row \
             FROM bb.relay_check_latest GROUP BY relay ORDER BY row";
        assert_eq!(w.view(rows).await, want);
        // each `wss` relay has the row of its own port
        for front in &fronts {
            let port = front.addr.port();
            let same = format!(
                "SELECT toString(v.checked_at = l.at) FROM bb.relay_check_latest AS v, relay_latest AS l \
                 WHERE v.relay = 'wss://relay.test:{port}' AND v.type = 'ssl' AND l.type = 'ssl' AND l.port = {port}"
            );
            assert_eq!(w.view(&same).await, ["1"]);
        }
    }

    /// The clock of a census run that is at each time it is asked to wait for.
    struct Jump(AtomicI64);

    impl chain::Clock for Jump {
        fn now_ms(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }

        fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
            self.0.fetch_max(at_ms, Ordering::SeqCst);
            Box::pin(std::future::ready(()))
        }
    }

    /// Forwards each connection to a port of 127.0.0.2 to `relay`: the address that this host goes out with is then
    /// another one than the address of the relay.
    async fn beside(relay: SocketAddr) -> SocketAddr {
        let listener = TcpListener::bind((lo(2), 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut relay = TcpStream::connect(relay).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut relay).await;
                });
            }
        });
        addr
    }

    // Property: each `rounds` row holds the vantage of the run: with `auto` the 2-character cell and the AS number of
    // the address that the canary connections leave from, not those of the relays; with a cell set by hand that cell and
    // the AS number; with `""` neither. No column of the tables that the run writes holds the address. Source of truth:
    // the place 57.64911 10.40744, whose geohash is `u4pruydqqvj`; the databases that this test writes.
    #[tokio::test]
    async fn vantage_in_rounds() {
        let net = replay(4).await;
        let w = World::new(Guard::default(), "").await;
        let mut urls: Vec<RelayUrl> = Vec::new();
        for i in 0..4 {
            let addr = beside(net.addr(i)).await;
            let name = format!("c{i}.test");
            let url = format!("ws://{name}:{}", addr.port());
            if i == 3 {
                // Due at once.
                w.relay(&url, "unknown").await;
            } else {
                urls.push(canonical(&url).unwrap());
            }
            w.hosts.set(&name, &[lo(2)]);
        }
        let dir = directory("vantage");
        let (geo, asns) = (dir.join("geo.mmdb"), dir.join("asn.mmdb"));
        let prefixes = [
            (lo(1), 32, place("DK", 57.64911, 10.40744, 20)),
            (lo(2), 32, place("BR", -23.5, -46.6, 20)),
        ];
        write(&geo, &mmdb::file("Test-City", DECEMBER, &prefixes), 1);
        let prefixes = [
            (lo(1), 32, asn(64_500, "Egress")),
            (lo(2), 32, asn(64_501, "Relays")),
        ];
        write(&asns, &mmdb::file("Test-ASN", DECEMBER, &prefixes), 1);

        let World {
            db,
            hosts,
            store,
            held,
            net: dialer,
            ..
        } = w;
        let mut held = Some(held);
        let mut now = T0;
        for vantage in [Vantage::Auto, Vantage::Cell("s0".to_owned()), Vantage::Off] {
            let held = match held.take() {
                Some(held) => held,
                None => cycle::start(&store, &Jump(AtomicI64::new(now)), STILL)
                    .await
                    .unwrap(),
            };
            let of_canary = hosts.clone();
            let canary = Canary::new(&urls, &[], Box::new(move || Ok(of_canary.clone())));
            let metrics = CensusMetrics::default();
            let end = cycle::slice_end(now);
            let stop = async {
                while metrics.last_round_timestamp_seconds.get() < end / 1_000 {
                    tokio::task::yield_now().await;
                }
            };
            let places = Places::new(Some(geo.clone()), Some(asns.clone()), vantage);
            let jump = Jump(AtomicI64::new(now));
            let run = cycle::run(
                &store,
                held,
                &dialer,
                None,
                places,
                Options::default(),
                canary,
                &jump,
                &metrics,
                governor::Every::new(),
                stop,
            );
            tokio::time::timeout(DEADLINE, Box::pin(run))
                .await
                .unwrap()
                .unwrap();
            now += HOUR;
        }
        let rows = "SELECT concat(toString(toUnixTimestamp64Milli(started)), ' ', vantage, ' ', \
             ifNull(toString(vantage_asn), '-')) FROM rounds ORDER BY started";
        let mut by_run: BTreeMap<i64, String> = BTreeMap::new();
        for row in texts(&db, rows).await {
            let (at, said) = row.split_once(' ').unwrap();
            by_run
                .entry((at.parse::<i64>().unwrap() - T0) / HOUR)
                .or_insert(said.to_owned());
        }
        let said: Vec<&str> = by_run.values().map(String::as_str).collect();
        assert_eq!(said, ["u4 64500", "s0 64500", " -"]);

        for table in ["rounds", "checks", "ip_info", "relay_latest"] {
            let all = dump(&db, table).await;
            assert!(!all.is_empty(), "{table} is empty");
            assert!(!all.contains("127.0.0.1"), "{table} holds the address");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
