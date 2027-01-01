#![allow(clippy::unwrap_used, clippy::panic)]

//! The dialer of the role in this process: a round of `cycle::run` on the engines of compose.yaml, with the engine
//! addresses resolved as the role resolves them.

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use bigbrotr_census::discover::Options;
use bigbrotr_census::metrics::CensusMetrics;
use bigbrotr_net::dial::Dns;
use bigbrotr_replay::{Config, Handle, Rate, Server};
use bigbrotr_store::chain;
use bigbrotr_store::testkit::TempDb;

use super::*;

use crate::config::{Census, Publish, Vantage};
use crate::record;

#[path = "../../../census/tests/common/mmdb.rs"]
pub(crate) mod mmdb;

/// The resolver of this test: each relay name to its address.
struct Fixed(HashMap<String, Vec<IpAddr>>);

impl Resolve for Fixed {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        self.0.get(host).cloned().ok_or(Dns::NoName)
    }
}

/// The clock of the rounds: a wait moves it to its end at once, so a round closes when its checks end and the next
/// one starts at its end.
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

/// The clock of the dialer: a wait ends at once and moves it, as the 20 s from an `open` to its `GET`.
#[derive(Default)]
pub(crate) struct Skip(TokioClock, Mutex<Duration>);

impl Clock for Skip {
    fn now(&self) -> Duration {
        self.0.now() + *self.1.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn unix_ms(&self) -> i64 {
        self.0.unix_ms()
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        *self.1.lock().unwrap_or_else(PoisonError::into_inner) += wait;
        Box::pin(std::future::ready(()))
    }
}

/// The address of the relay that a canary asks.
const CANARY: Ipv4Addr = Ipv4Addr::new(127, 1, 4, 3);

fn canary_url(relay: &Handle) -> RelayUrl {
    canonical(&format!("ws://canary.dial.test:{}", relay.addr(0).port())).unwrap()
}

fn canary_name() -> std::io::Result<Fixed> {
    let ip = IpAddr::V4(CANARY);
    Ok(Fixed(HashMap::from([(
        "canary.dial.test".into(),
        vec![ip],
    )])))
}

/// A relay on `ip` that answers and holds no event.
async fn replay(ip: Ipv4Addr) -> Handle {
    let config = Config {
        corpus: Vec::new(),
        relays: 1,
        rate: Rate::off(),
        hostile: Vec::new(),
        classes: Vec::new(),
        served_log: None,
    };
    Server::spawn_on(ip, config).await.unwrap()
}

/// The addresses of the engines of `db`, resolved as the role does.
async fn engines(db: &TempDb) -> Vec<IpAddr> {
    let ch = std::env::var("BB_TEST_CLICKHOUSE")
        .unwrap_or_else(|_| "http://bigbrotr:bigbrotr@127.0.0.1:18123".into());
    let hosts = engine_hosts(&ch, &db.postgres_url()).unwrap();
    engine_addresses(&hosts, &Resolver::new().unwrap(), Duration::ZERO)
        .await
        .unwrap()
}

// Property: the census of an installation that only measures relays needs no other role: with the file that `init
// --store nothing --relay URL` writes, on a database where no role ever ran, the first round is due in the slice of the
// start, checks the one relay of the file and is stored at the end of the slice; no event, sighting or session is
// written. Source of truth: docs/spec/census.md#rounds (a round ends at the next multiple of 5 minutes), #scope (a
// listed relay is entered at the start and is due at once), docs/spec/config.md#questions (the answer `nothing`), and
// the rows read here. What its connections received counts in its row, on top of what the run before left there
// (docs/spec/flow.md#transfer).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_round_of_an_installation_that_stores_nothing() {
    let db = record::database().await;
    let now = record::now_ms();
    let ip = Ipv4Addr::new(127, 1, 4, 1);
    let relay = replay(ip).await;
    let url = format!("ws://only.dial.test:{}", relay.addr(0).port());
    let names = HashMap::from([("only.dial.test".to_owned(), vec![IpAddr::V4(ip)])]);
    let answering = replay(CANARY).await;
    let list = [canary_url(&answering)];

    let checked = crate::init::tests::checked_file(&["--store", "nothing", "--relay", &url]);
    assert!(checked.errors.is_empty(), "{:?}", checked.errors);
    let (config, _) = checked.valid.unwrap();
    assert!(!config.collects());
    let Relays::Listed(listed) = &config.relays else {
        panic!("{:?}", config.relays);
    };
    for table in ["governor", "role_status", "relay_url"] {
        let sql = format!("SELECT count(*) FROM {table}");
        let rows = db.postgres().query_one(&sql, &[]).await.unwrap();
        assert_eq!(rows.get::<_, i64>(0), 0, "{table}");
    }

    let received = Arc::<AtomicU64>::default();
    let guard = config.identity.guard(engines(&db).await);
    let net = net(
        guard.counts(Arc::clone(&received)),
        Fixed(names),
        Arc::new(Skip::default()),
        &NetMetrics::default(),
        Coordination::connect(&db.postgres_url()).await.unwrap(),
        bigbrotr_core::path::census_gap(config.new_connections_per_second),
    );
    let store = db.store_as("census").await;
    let of = Installation::read(&store).await.unwrap();
    let held = cycle::start(&store, &Wall, of).await.unwrap();
    // The run before left 1,000 bytes in this month.
    let before = MonthCount::start(clock::now()).add(0, 1_000);
    let fields = with_transfer(held.fields(), before, received);
    let used = || fields()["transfer"]["used"].as_u64().unwrap();
    assert_eq!(used(), 1_000);
    held.seed(&list, env!("CARGO_PKG_VERSION"), now)
        .await
        .unwrap();
    let metrics = CensusMetrics::default();
    let ends = cycle::slice_end(now);
    let stop = async {
        while metrics.last_round_timestamp_seconds.get() < ends / 1_000 {
            tokio::task::yield_now().await;
        }
    };
    let directories = config.census.directories.iter();
    cycle::run(
        &store,
        held,
        &net,
        Some(listed),
        places(&config),
        Options {
            directories: directories.filter_map(Directory::source).collect(),
            subscribe: true, // no kind is stored
            own: None,
        },
        Canary::new(&config.census.canary, &list, Box::new(canary_name)),
        &Jump(AtomicI64::new(now)),
        &metrics,
        bigbrotr_store::governor::Every::new(),
        stop,
    )
    .await
    .unwrap();

    let ch = db.clickhouse();
    let round: (i64, String, String, u32) = ch
        .query(
            "SELECT toUnixTimestamp64Milli(finished), toString(canary), toString(status), subjects FROM rounds \
             WHERE round = 1",
        )
        .fetch_one()
        .await
        .unwrap();
    assert_eq!(round, (ends, "ok".into(), "ok".into(), 1));
    let checks: Vec<(String, String)> = ch
        .query(
            "SELECT DISTINCT toString(type), toString(status) FROM checks WHERE round = 1 AND type IN ('open', 'read') \
             ORDER BY 1",
        )
        .fetch_all()
        .await
        .unwrap();
    let ok = |kind: &str| (kind.to_owned(), "ok".to_owned());
    assert_eq!(checks, [ok("open"), ok("read")]);
    let written: Vec<u64> = ch
        .query(
            "SELECT count() FROM events UNION ALL SELECT count() FROM sightings UNION ALL SELECT count() FROM sessions",
        )
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(written, [0, 0, 0]);
    // At least the upgrade and the `EOSE` of the two relays, the one of the file and the canary, which count once.
    let of_round = used();
    assert!(of_round > 1_000 + 2 * 100, "{of_round}");
    assert_eq!(used(), of_round);
}

// Property: the dialer of the role (`census::net`, with the engine addresses that the role resolves from the engine
// URLs) runs a round of `cycle::run` whose open and read checks of two replay relays are stored `ok`, and their `nip11`
// check `fail` with `http`, as they have no document; it refuses the relay whose name resolves to the engine address
// 127.0.0.1: its `open` and its `nip11` row fail with `blocked-address` and its listener gets no TCP connection, on a
// port that is no engine port. A `test-dial` build allows all of loopback, so the refusal is the engine rule. The round
// has the vantage of the file, and looks the address of each answering relay up in the two databases that the file
// names. Source of truth: docs/spec/census.md#dial-guard (step 8), #check-result, #geo and #rounds (the vantage), the
// rows read here, the databases written here and the kernel queue of the listener.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checks_dial() {
    let db = record::database().await;
    let now = record::now_ms();
    let mut names = HashMap::new();
    let mut nets = Vec::new();
    let mut relays = Vec::new();
    for i in 0..2u8 {
        let ip = Ipv4Addr::new(127, 1, 4, i + 1);
        let net = replay(ip).await;
        let name = format!("r{i}.dial.test");
        names.insert(name.clone(), vec![IpAddr::V4(ip)]);
        let id = u32::from(i) + 1;
        relays.push(record::R::active(
            id,
            &format!("ws://{name}:{}", net.addr(0).port()),
            id,
            "unknown",
        ));
        nets.push(net);
    }
    let answering = replay(CANARY).await;
    let canary = Canary::new(&[canary_url(&answering)], &[], Box::new(canary_name));
    let trap = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    trap.set_nonblocking(true).unwrap();
    names.insert(
        "trap.dial.test".into(),
        vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
    );
    let trap_url = format!("ws://trap.dial.test:{}", trap.local_addr().unwrap().port());
    relays.push(record::R::active(3, &trap_url, 3, "unknown"));
    record::registry(&db, &relays, now).await;
    // The endpoints of the two answering relays are tested: each connection to them is one of a check. The test of the
    // third is due, so the guard refuses its dials too.
    let port = |n: usize| i32::from(nets[n].addr(0).port());
    db.postgres()
        .execute(
            "INSERT INTO endpoint (host, scheme, port, catch_all, catch_all_at) \
             SELECT r.host, 'ws', p.port, false, to_timestamp($3::bigint / 1000) \
             FROM relay_url r JOIN (VALUES (1, $1::int), (2, $2::int)) AS p (id, port) ON p.id = r.id",
            &[&port(0), &port(1), &now],
        )
        .await
        .unwrap();

    let engines = engines(&db).await;
    assert!(
        engines.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)),
        "{engines:?}"
    );
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let clock: Arc<dyn Clock> = Arc::new(Skip::default());
    let gap = Duration::from_millis(200);
    let net = net(
        crate::config::Identity::default().guard(engines),
        Fixed(names),
        clock,
        &NetMetrics::default(),
        coordination,
        gap,
    );
    let store = db.store_as("census").await;
    let held = cycle::start(&store, &Wall, Installation::new(1))
        .await
        .unwrap();
    let metrics = CensusMetrics::default();
    let dir = std::env::temp_dir().join(format!("{}-databases", db.name()));
    std::fs::create_dir_all(&dir).unwrap();
    let database = |name: &'static str, prefixes: &[(Ipv4Addr, u8, mmdb::Value)]| {
        let path = dir.join(format!("{name}.mmdb"));
        std::fs::write(&path, mmdb::file(name, 1_796_083_200, prefixes)).unwrap();
        Some(path.display().to_string())
    };
    let relays_at = Ipv4Addr::new(127, 1, 4, 0);
    let place = mmdb::Value::Map(vec![
        (
            "country",
            mmdb::Value::Map(vec![("iso_code", mmdb::Value::Text("IT"))]),
        ),
        (
            "location",
            mmdb::Value::Map(vec![
                ("latitude", mmdb::Value::Double(41.5)),
                ("longitude", mmdb::Value::Double(12.5)),
            ]),
        ),
    ]);
    let network = mmdb::Value::Map(vec![("autonomous_system_number", mmdb::Value::U32(64_500))]);
    // The country file is damaged at the address of the third relay, which its `dns` check sees.
    let places_of = [
        (relays_at, 24, place),
        (Ipv4Addr::LOCALHOST, 32, mmdb::Value::Lost),
    ];
    let of_file = crate::config::Config {
        census: Census {
            geo_database: database("Test-Country", &places_of),
            asn_database: database("Test-ASN", &[(relays_at, 24, network)]),
            ..Census::default()
        },
        publish: Publish {
            vantage: Vantage::Cell("u0".into()),
            ..Publish::default()
        },
        ..crate::config::Config::default()
    };
    // An `active` `unknown` relay is due at once, so the first round checks the three.
    let last = cycle::slice_end(now) / 1_000;
    let stop = async {
        while metrics.last_round_timestamp_seconds.get() < last {
            tokio::task::yield_now().await;
        }
    };
    cycle::run(
        &store,
        held,
        &net,
        None,
        places(&of_file),
        Options::default(),
        canary,
        &Jump(AtomicI64::new(now)),
        &metrics,
        bigbrotr_store::governor::Every::new(),
        stop,
    )
    .await
    .unwrap();

    let rows: Vec<(u32, String, String, String)> = db
        .clickhouse()
        .query("SELECT relay_url_id, toString(type), toString(status), toString(reason) FROM checks ORDER BY relay_url_id, type")
        .fetch_all()
        .await
        .unwrap();
    let of = |relay: u32| -> Vec<(String, String, String)> {
        rows.iter()
            .filter(|r| r.0 == relay)
            .map(|r| (r.1.clone(), r.2.clone(), r.3.clone()))
            .collect()
    };
    for (relay, n) in [(1, &nets[0]), (2, &nets[1])] {
        let kinds = of(relay);
        let opens = kinds.iter().filter(|k| k.0 == "open").count();
        assert!(opens >= 1, "{rows:?}");
        assert!(
            kinds.contains(&("nip11".into(), "fail".into(), "http".into())),
            "{rows:?}"
        );
        assert!(
            kinds.iter().all(|k| k.0 == "nip11" || k.1 == "ok"),
            "{rows:?}"
        );
        assert_eq!(
            kinds.iter().filter(|k| k.0 == "read").count(),
            opens,
            "{rows:?}"
        );
        let c = n.counters(0);
        assert_eq!(
            (c.upgrades.len(), usize::try_from(c.eoses).unwrap()),
            (opens, opens)
        );
    }
    let trapped = of(3);
    for kind in ["open", "nip11"] {
        assert!(
            trapped.contains(&(kind.into(), "fail".into(), "blocked-address".into())),
            "{rows:?}"
        );
    }
    let looked: Vec<String> = db
        .clickhouse()
        .query(
            "SELECT concat(replaceOne(toString(ip), '::ffff:', ''), ' ', edition, ' ', if(country = '', '-', toString(country)), \
               ' ', ifNull(toString(lat), '-'), ' ', ifNull(toString(asn), '-')) AS row \
             FROM ip_info FINAL ORDER BY row",
        )
        .fetch_all()
        .await
        .unwrap();
    // The damaged entry gives no row, and the file with no entry for that address a row with no value.
    let (geo, net) = ("Test-Country 2026-12-01", "Test-ASN 2026-12-01");
    assert_eq!(
        looked,
        [
            format!("127.0.0.1 {net} - - -"),
            format!("127.1.4.1 {net} - - 64500"),
            format!("127.1.4.1 {geo} IT 41.5 -"),
            format!("127.1.4.2 {net} - - 64500"),
            format!("127.1.4.2 {geo} IT 41.5 -"),
        ]
    );
    let vantage: Vec<String> = db
        .clickhouse()
        .query("SELECT DISTINCT toString(vantage) FROM rounds")
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(vantage, ["u0"]);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        matches!(trap.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
        "the engine address got a connection"
    );
}
