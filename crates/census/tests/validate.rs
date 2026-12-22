//! The validation of candidates by the census on replay relays and the engines of compose.yaml
//! (docs/spec/census.md#validation, #sources, #registry-writes): one database per test, the census user and its lock,
//! the relays on loopback reached by names of a fixed resolver, the time of the census on a clock that the test moves.
//! The checks are SQL and replay counters read here, never values read from the census.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_census::checks::{Checks, Net};
use bigbrotr_census::{cycle, validate};
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_net::addr::{Clock, Table};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_replay::{At, Config, Handle, Hostile, Refusal, Server, fixtures};
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::chain;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::CheckKind;
use tokio::time::Instant as Tick;

/// 2026-12-09 22:00:00 UTC: an hour boundary.
const T0: i64 = 1_796_853_600_000;
const MIN: i64 = 60_000;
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

/// The clock of the table: the time of the census clock plus each wait of the table and of the pass, which ends at
/// once. So the waits of a pass (the pace, the gap between two starts on a host) pass with no sleep, and the pause of
/// a refused answer ends when the census clock passes it.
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

/// The census of a test: its store as the user `census`, its lock, its dialer and its clock.
struct Census {
    store: bigbrotr_store::Store,
    lock: CensusLock,
    net: Net<Fixed>,
    clock: Manual,
}

impl Census {
    /// The census of `db` at `T0`, with `hosts` as its resolver, paced at the census gap of the default key (200 ms,
    /// docs/spec/census.md#pace, rule 6).
    async fn new(db: &TempDb, hosts: Fixed) -> Census {
        let clock = Manual::new(T0);
        let table_clock: Arc<dyn Clock> = Arc::new(Virtual {
            census: clock.clone(),
            waited_ms: AtomicU64::new(0),
        });
        let store = db.store_as("census").await;
        let lock = store.census_lock().await.unwrap();
        let net = Net::new(
            Guard::default(),
            hosts,
            Table::new(Arc::clone(&table_clock), &NetMetrics::default()),
            table_clock,
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            Duration::from_millis(200),
        );
        Census {
            store,
            lock,
            net,
            clock,
        }
    }

    /// Enters `urls` as seed candidates due at `at_ms`, as the seed list of `release`.
    async fn candidates(&self, urls: &[RelayUrl], release: &str, at_ms: i64) {
        self.lock
            .seed(&validate::seeds(urls, at_ms), release, at(at_ms))
            .await
            .unwrap();
    }

    /// One validation pass at `ms`, and its tally.
    async fn pass_at(&self, ms: i64) -> validate::Tally {
        self.clock.set(ms);
        validate::pass(&self.net, &self.store, &self.lock, &self.clock)
            .await
            .unwrap()
    }
}

fn at(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

fn config(relays: usize, hostile: Vec<Hostile>) -> Config {
    Config {
        corpus: Vec::new(),
        relays,
        rate: bigbrotr_replay::Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    }
}

/// The URL of relay `i` of `net` by the name `r<i>.<zone>.test`, which `hosts` resolves to its loopback address.
fn named(net: &Handle, i: usize, zone: &str, hosts: &mut Fixed) -> RelayUrl {
    let name = format!("r{i}.{zone}.test");
    hosts.0.insert(name.clone(), vec![net.addr(i).ip()]);
    canonical(&format!("ws://{name}:{}", net.addr(i).port())).unwrap()
}

/// The row of `url` in `candidate`: attempts, next attempt in Unix ms, last reason and status; `None` with no row.
async fn candidate(
    db: &TempDb,
    url: &RelayUrl,
) -> Option<(i16, Option<i64>, Option<String>, String)> {
    db.postgres()
        .query_opt(
            "SELECT attempts, (extract(epoch FROM next_attempt_at) * 1000)::bigint, last_reason, status \
             FROM candidate WHERE url = $1",
            &[&url.as_str()],
        )
        .await
        .unwrap()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
}

/// The state and health of the relay of `url`, and the `relay_state_log` rows with reason `validated` of it.
async fn relay(db: &TempDb, url: &RelayUrl) -> Option<(String, String, i64)> {
    db.postgres()
        .query_opt(
            "SELECT r.state, r.health, (SELECT count(*) FROM relay_state_log l WHERE l.relay = r.id \
               AND l.reason = 'validated') FROM relay r WHERE r.url = $1",
            &[&url.as_str()],
        )
        .await
        .unwrap()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
}

/// Waits until relay `i` of `net` has a `REQ`.
async fn req_reached(net: &Handle, i: usize) {
    let first = Instant::now();
    while net.counters(i).reqs.is_empty() {
        assert!(first.elapsed() < DEADLINE, "no REQ reached relay {i}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// Property: candidates on replay relays that answer `EOSE`, or an `AUTH` challenge then `EOSE`, become `active` relays
// with health `unknown` and one `validated` log row each, and leave the candidate table; a relay that sends only a
// `NOTICE` (it holds no event, so no `EVENT` answers either), one that sends a valid then a forged copy of an event,
// and one that answers the upgrade with HTTP 502 leave a `waiting` candidate with one attempt and its reason
// (`protocol`, `protocol`, `http 502`), next tried at +10 min. Source of truth: steps 1 to 3 and the ladder of
// docs/spec/census.md#validation, the reason list of docs/spec/census.md#check-result; the rows read here with SQL.
#[tokio::test]
async fn steps_one_to_three() {
    let db = TempDb::new().await;
    let net = Server::spawn(Config {
        corpus: fixtures::synthetic(3),
        ..config(
            1,
            vec![
                Hostile::WriteAuth { challenge: true },
                Hostile::ForgedCopy,
                Hostile::Refuse(Refusal::Upgrade {
                    status: 502,
                    retry_after_s: None,
                    headers: Vec::new(),
                }),
            ],
        )
    })
    .await
    .unwrap();
    let silent = Server::spawn(config(0, vec![Hostile::NoEose]))
        .await
        .unwrap();
    let mut hosts = Fixed::default();
    let mut urls: Vec<RelayUrl> = (0..4)
        .map(|i| named(&net, i, "steps", &mut hosts))
        .collect();
    urls.insert(2, named(&silent, 0, "notice", &mut hosts));
    let census = Census::new(&db, hosts).await;
    census.candidates(&urls, "test", T0).await;

    // The relay with no event sends one NOTICE that is no refusal, then ends the socket: no answer.
    let notice = async {
        req_reached(&silent, 0).await;
        silent.notice(0, "welcome to this relay");
        silent.kill(0).await;
    };
    tokio::join!(census.pass_at(T0), notice);

    for url in &urls[..2] {
        assert_eq!(
            relay(&db, url).await,
            Some(("active".into(), "unknown".into(), 1)),
            "{url}"
        );
        assert_eq!(candidate(&db, url).await, None, "{url}");
    }
    for (url, reason) in urls[2..].iter().zip(["protocol", "protocol", "http 502"]) {
        assert_eq!(relay(&db, url).await, None, "{url}");
        assert_eq!(
            candidate(&db, url).await,
            Some((
                1,
                Some(T0 + 10 * MIN),
                Some(reason.into()),
                "waiting".into()
            )),
            "{url}"
        );
    }
}

// Property: a candidate whose relay always answers HTTP 502 is tried at +0, +10 min, +1 h, +1 day and +7 days, and at no
// time between, then is `expired` and never tried again; after `relay add` makes it `waiting` again the census tries it
// from +10 min after the add, not before. An attempt answered HTTP 429 with `Retry-After: 120` does not count: the
// attempts stay, and the next attempt comes after the pause of the host, which then passes. Source of truth: the ladder
// and the refused answer of docs/spec/census.md#validation, `relay add` (`Coordination::relay_add`, 10 min hold); the
// upgrades that the replay relays counted and the rows read here with SQL.
#[tokio::test]
async fn attempt_ladder() {
    let db = TempDb::new().await;
    let net = Server::spawn(config(
        0,
        vec![
            Hostile::Refuse(Refusal::Upgrade {
                status: 502,
                retry_after_s: None,
                headers: Vec::new(),
            }),
            Hostile::Refuse(Refusal::Upgrade {
                status: 429,
                retry_after_s: Some(120),
                headers: Vec::new(),
            }),
        ],
    ))
    .await
    .unwrap();
    let mut hosts = Fixed::default();
    let failing = named(&net, 0, "ladder", &mut hosts);
    let limited = named(&net, 1, "limited", &mut hosts);
    let census = Census::new(&db, hosts).await;
    census
        .candidates(std::slice::from_ref(&failing), "test", T0)
        .await;
    let tries = || net.counters(0).upgrades.len();

    let ladder = [0, 10 * MIN, 60 * MIN, 1_440 * MIN, 10_080 * MIN];
    for (k, step) in ladder.iter().enumerate() {
        if *step > 0 {
            census.pass_at(T0 + step - 1).await;
            assert_eq!(tries(), k, "a try before +{} min", step / MIN);
        }
        census.pass_at(T0 + step).await;
        assert_eq!(tries(), k + 1, "no try at +{} min", step / MIN);
    }
    assert_eq!(
        candidate(&db, &failing).await,
        Some((5, None, Some("http 502".into()), "expired".into()))
    );
    census.pass_at(T0 + 60 * 1_440 * MIN).await;
    assert_eq!(tries(), 5, "an expired candidate was tried");

    // `relay add` at T1: the CLI's own attempt is not made here; the census tries the URL from +10 min.
    let t1 = T0 + 61 * 1_440 * MIN;
    census.clock.set(t1);
    Coordination::connect(&db.postgres_url())
        .await
        .unwrap()
        .relay_add(&failing, &census.clock)
        .await
        .unwrap();
    census.pass_at(t1 + 10 * MIN - 1).await;
    assert_eq!(tries(), 5);
    census.pass_at(t1 + 10 * MIN).await;
    assert_eq!(tries(), 6);
    assert_eq!(
        candidate(&db, &failing).await,
        Some((
            6,
            Some(t1 + 20 * MIN),
            Some("http 502".into()),
            "waiting".into()
        ))
    );

    // 429 with Retry-After: 120: no attempt counted, the next one after the pause. The clock of the table never goes
    // back, so this part starts after the last pass.
    let t2 = t1 + 11 * MIN;
    census
        .candidates(std::slice::from_ref(&limited), "test-limited", t2)
        .await;
    census.pass_at(t2).await;
    assert_eq!(net.counters(1).upgrades.len(), 1);
    let (attempts, next, reason, status) = candidate(&db, &limited).await.unwrap();
    assert_eq!((attempts, reason, status.as_str()), (0, None, "waiting"));
    let next = next.unwrap();
    assert!(
        (t2 + 120_000..=t2 + 144_000).contains(&next),
        "next attempt {} s after the 429",
        (next - t2) / 1_000
    );
    census.pass_at(next - 1).await;
    assert_eq!(net.counters(1).upgrades.len(), 1, "a try inside the pause");
    net.set_hostile(1, None).unwrap();
    census.pass_at(next).await;
    assert_eq!(net.counters(1).upgrades.len(), 2);
    assert_eq!(
        relay(&db, &limited).await,
        Some(("active".into(), "unknown".into(), 1))
    );
}

// Property: a seed list enters at the first start of a release as candidates with `discovered_source` `seed`, due at
// once; a second start of the same release inserts nothing, also after a candidate was removed; a URL already in
// `relay` or in `candidate` is skipped, and its row stays as it was. Source of truth: the `Seed` row and the rule
// "Seeds" of docs/spec/census.md#sources; the rows read here with SQL.
#[tokio::test]
async fn seeds_once_per_release() {
    let db = TempDb::new().await;
    let pg = db.postgres();
    pg.batch_execute(
        "INSERT INTO host (name, network) VALUES ('known.example.com', 'clearnet'); \
         INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
           discovered_source) \
         SELECT 'wss://known.example.com', 1, id, 'clearnet', 'dormant', 'unknown', now(), now(), 'operator' \
         FROM host; \
         INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, attempts, status) \
         VALUES ('wss://queued.example.com', 'clearnet', now(), 'operator', now(), 3, 'expired')",
    )
    .await
    .unwrap();
    let list: Vec<RelayUrl> = [
        "wss://seed1.example.com",
        "wss://seed2.example.com",
        "wss://known.example.com",
        "wss://queued.example.com",
    ]
    .iter()
    .map(|u| canonical(u).unwrap())
    .collect();
    let store = db.store_as("census").await;

    let held = cycle::start(&store, &Manual::new(T0)).await.unwrap();
    assert_eq!(held.seed(&list, "0.3.0", T0).await.unwrap(), 2);
    drop(held);
    let rows = |sql: &'static str| {
        let pg = db.postgres();
        async move {
            pg.query(sql, &[])
                .await
                .unwrap()
                .iter()
                .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1)))
                .collect::<Vec<_>>()
        }
    };
    let seeded = rows(
        "SELECT url, discovered_source || ' ' || status || ' ' || attempts || ' ' || \
           (next_attempt_at IS NOT DISTINCT FROM discovered_at) FROM candidate ORDER BY url",
    )
    .await;
    assert_eq!(
        seeded,
        [
            (
                "wss://queued.example.com".into(),
                "operator expired 3 false".into()
            ),
            (
                "wss://seed1.example.com".into(),
                "seed waiting 0 true".into()
            ),
            (
                "wss://seed2.example.com".into(),
                "seed waiting 0 true".into()
            ),
        ]
    );
    assert_eq!(
        rows("SELECT url, state FROM relay").await,
        [("wss://known.example.com".into(), "dormant".into())]
    );

    pg.execute(
        "DELETE FROM candidate WHERE url = 'wss://seed1.example.com'",
        &[],
    )
    .await
    .unwrap();
    let held = cycle::start(&store, &Manual::new(T0)).await.unwrap();
    assert_eq!(held.seed(&list, "0.3.0", T0 + MIN).await.unwrap(), 0);
    assert_eq!(
        rows("SELECT url, discovered_source FROM candidate ORDER BY url")
            .await
            .len(),
        2
    );
    // The next release enters its list again.
    assert_eq!(held.seed(&list, "0.3.1", T0 + 2 * MIN).await.unwrap(), 1);
}

// Property: a candidate that the test blocks with `relay block` while its attempt waits for the answer stays a
// `blocked` relay after the attempt passes: the pass writes nothing over it, and there is no `validated` log row.
// Source of truth: docs/spec/census.md#registry-writes (each writer of a URL takes its lock and reads its rows only
// then; a listed URL or `relay block` removes the candidate); the rows read here with SQL.
#[tokio::test]
async fn blocked_meanwhile() {
    let db = TempDb::new().await;
    let net = Server::spawn(config(0, vec![Hostile::NoEose]))
        .await
        .unwrap();
    let mut hosts = Fixed::default();
    let url = named(&net, 0, "blocked", &mut hosts);
    let census = Census::new(&db, hosts).await;
    census
        .candidates(std::slice::from_ref(&url), "test", T0)
        .await;
    let block = async {
        req_reached(&net, 0).await;
        Coordination::connect(&db.postgres_url())
            .await
            .unwrap()
            .relay_block(&url, &census.clock)
            .await
            .unwrap();
        // The answer that passes step 2 comes after the block.
        net.closed(0, "auth-required: members only");
    };
    let (tally, ()) = tokio::join!(census.pass_at(T0), block);
    assert_eq!(
        relay(&db, &url).await,
        Some(("blocked".into(), "unknown".into(), 0))
    );
    assert_eq!(candidate(&db, &url).await, None);
    assert_eq!(
        tally,
        validate::Tally {
            taken: 1,
            ..validate::Tally::default()
        }
    );
}

// Property: a census failure made on the count of a candidate that a `relay add` attempt changed meanwhile is written
// by neither writer: the candidate keeps the one failure of `relay add` (its count, its reason, its next attempt), and
// the tally of the pass counts the census attempt as `taken`, in no other column. Source of truth:
// docs/spec/census.md#registry-writes (each writer of a URL takes its lock and reads its rows only then) and the
// ladder of docs/spec/census.md#validation; the write of `relay add` through `Coordination::relay_added`, the rows
// read here with SQL.
#[tokio::test]
async fn failure_overlapped_by_relay_add() {
    let db = TempDb::new().await;
    let net = Server::spawn(config(0, vec![Hostile::NoEose]))
        .await
        .unwrap();
    let mut hosts = Fixed::default();
    let url = named(&net, 0, "overlap", &mut hosts);
    let census = Census::new(&db, hosts).await;
    census
        .candidates(std::slice::from_ref(&url), "test", T0)
        .await;
    let add = async {
        req_reached(&net, 0).await;
        // The failure of an attempt of `relay add` on the same count 0, written while the census attempt runs.
        let failure = bigbrotr_net::validate::Failure {
            reason: bigbrotr_core::relay_state::CheckReason::Http,
            http_status: Some(502),
        };
        let v = validate::written(0, &validate::Outcome::Failed(failure), T0 + 1).unwrap();
        assert!(
            Coordination::connect(&db.postgres_url())
                .await
                .unwrap()
                .relay_added(&url, &Manual::new(T0 + 1), &v)
                .await
                .unwrap()
        );
        // The census attempt fails after it: the socket ends before an answer.
        net.kill(0).await;
    };
    let (tally, ()) = tokio::join!(census.pass_at(T0), add);
    assert_eq!(
        candidate(&db, &url).await,
        Some((
            1,
            Some(T0 + 1 + 10 * MIN),
            Some("http 502".into()),
            "waiting".into()
        ))
    );
    assert_eq!(
        tally,
        validate::Tally {
            taken: 1,
            ..validate::Tally::default()
        }
    );
}

// Property: the attempts of the census count in the budget it shares with collect: a candidate on a host that has a
// relay row counts its dial in that host's hour, and a candidate on a host at its hourly ceiling (60) is not dialled
// and keeps its row as it was. Source of truth: docs/spec/census.md#pace, rule 2 (every census connection counts in
// the budget of docs/spec/collect.md#limits, 60 per host per hour); `Coordination::host`, the upgrades that the replay
// relays counted, and the rows read here with SQL.
#[tokio::test]
async fn budget_shared() {
    let db = TempDb::new().await;
    let net = Server::spawn(config(2, Vec::new())).await.unwrap();
    let mut hosts = Fixed::default();
    let full: Vec<RelayUrl> = (0..2)
        .map(|i| named(&net, i, "budget", &mut hosts))
        .collect();
    // One registered relay on each host: host 0 has room, host 1 is at its ceiling.
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let mut host_ids = Vec::new();
    for (i, url) in full.iter().enumerate() {
        let host = url.host().to_owned();
        let registered = format!("ws://{host}:{}/known", net.addr(i).port());
        let row = db
            .postgres()
            .query_one(
                "WITH h AS (INSERT INTO host (name, network) VALUES ($2, 'clearnet') RETURNING id) \
                 INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
                   discovered_source) \
                 SELECT $1, 1, h.id, 'clearnet', 'active', 'up', now(), now(), 'seed' FROM h RETURNING id, host",
                &[&registered, &host],
            )
            .await
            .unwrap();
        let (relay, host): (i32, i32) = (row.get(0), row.get(1));
        host_ids.push(u32::try_from(host).unwrap());
        let counts = if i == 1 { 60 } else { 1 };
        for _ in 0..counts {
            coordination
                .count_connection(
                    bigbrotr_core::RelayId(u32::try_from(relay).unwrap()),
                    at(T0),
                )
                .await
                .unwrap();
        }
    }
    let census = Census::new(&db, hosts).await;
    census.candidates(&full, "test", T0).await;
    census.pass_at(T0 + 1).await;
    let hour = |h: u32| {
        let coordination = &coordination;
        async move { coordination.host(h, at(T0 + 2)).await.unwrap().conns_hour }
    };
    assert_eq!((hour(host_ids[0]).await, hour(host_ids[1]).await), (2, 60));
    assert_eq!(
        (
            net.counters(0).upgrades.len(),
            net.counters(1).upgrades.len()
        ),
        (1, 0)
    );
    assert_eq!(
        relay(&db, &full[0]).await,
        Some(("active".into(), "unknown".into(), 1))
    );
    assert_eq!(
        candidate(&db, &full[1]).await,
        Some((0, Some(T0), None, "waiting".into()))
    );
}

// Property: a census that loses its lock while an attempt waits for the relay's answer writes nothing of it: the pass
// ends with an error at the write, the candidate keeps its row as it was (no attempt counted, due at once), and the URL
// gets no relay row and no `validated` log row, though the relay then answers with a pass. Source of truth:
// docs/spec/census.md#registry-writes ("a census that lost its lock commits none"); `pg_terminate_backend` of the
// session that holds the census key in `pg_locks` (the PostgreSQL manual, "Advisory locks"); the rows read with SQL.
#[tokio::test]
async fn lock_lost_mid_attempt() {
    const KEY: i64 = 0x626263656e737573;
    let db = TempDb::new().await;
    let net = Server::spawn(config(0, vec![Hostile::NoEose]))
        .await
        .unwrap();
    let mut hosts = Fixed::default();
    let url = named(&net, 0, "lost", &mut hosts);
    let census = Census::new(&db, hosts).await;
    census
        .candidates(std::slice::from_ref(&url), "test", T0)
        .await;
    let lose = async {
        req_reached(&net, 0).await;
        let pg = db.postgres();
        let ended: bool = pg
            .query_one(
                "SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype = 'advisory' AND granted \
                 AND objsubid = 1 AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
                 AND classid = ($1::bigint >> 32)::oid AND objid = ($1::bigint & 4294967295)::oid",
                &[&KEY],
            )
            .await
            .unwrap()
            .get(0);
        assert!(ended);
        // The answer that passes step 2 comes after the loss.
        net.closed(0, "auth-required: members only");
    };
    let (passed, ()) = tokio::join!(
        validate::pass(&census.net, &census.store, &census.lock, &census.clock),
        lose
    );
    assert!(passed.is_err(), "a pass wrote on a lost lock");
    assert_eq!(relay(&db, &url).await, None);
    assert_eq!(
        candidate(&db, &url).await,
        Some((0, Some(T0), None, "waiting".into()))
    );
}

/// The time of a pass and of its table on tokio's paused clock, from `start`, at `base_ms` of the wall clock. Each sleep
/// of the table keeps its deadline in `waits` until it ends or drops, so the test knows the next turn of the pace.
struct Turns {
    start: Tick,
    base_ms: i64,
    waits: Arc<Mutex<BTreeMap<Tick, usize>>>,
}

impl Turns {
    fn ms(&self) -> i64 {
        self.base_ms + i64::try_from(self.start.elapsed().as_millis()).unwrap()
    }

    /// The wall time of a tokio instant of the pass, in Unix ms.
    fn unix_ms(&self, at: Tick) -> i64 {
        self.base_ms + i64::try_from((at - self.start).as_millis()).unwrap()
    }

    /// The sleeps that run now and the earliest deadline among them.
    fn waiting(&self) -> (usize, Option<Tick>) {
        let waits = self.waits.lock().unwrap();
        (waits.values().sum(), waits.keys().next().copied())
    }
}

/// A sleep of the table, counted in `waits` while it runs.
struct Wait {
    sleep: Pin<Box<tokio::time::Sleep>>,
    deadline: Tick,
    waits: Arc<Mutex<BTreeMap<Tick, usize>>>,
}

impl Future for Wait {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.sleep.as_mut().poll(cx)
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        let mut waits = self.waits.lock().unwrap();
        if let Some(n) = waits.get_mut(&self.deadline) {
            *n -= 1;
            if *n == 0 {
                waits.remove(&self.deadline);
            }
        }
    }
}

impl Clock for Turns {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn unix_ms(&self) -> i64 {
        self.ms()
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let deadline = Tick::now() + wait;
        *self.waits.lock().unwrap().entry(deadline).or_default() += 1;
        Box::pin(Wait {
            sleep: Box::pin(tokio::time::sleep_until(deadline)),
            deadline,
            waits: Arc::clone(&self.waits),
        })
    }
}

impl chain::Clock for Turns {
    fn now_ms(&self) -> i64 {
        self.ms()
    }

    fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let after = Duration::from_millis(u64::try_from(at_ms - self.base_ms).unwrap_or(0));
        Box::pin(tokio::time::sleep_until(self.start + after))
    }
}

/// Tokio's clock, paused from `Paused::start` to `Paused::end`, as the clock of a dialer (`turns`), at `T0`. It moves
/// only by `Paused::drive`: a blocking task that runs keeps the runtime from moving it by itself (tokio::time::pause,
/// "Preventing auto-advance").
struct Paused {
    turns: Arc<Turns>,
    hold: std::sync::mpsc::Sender<()>,
    blocker: tokio::task::JoinHandle<()>,
}

impl Paused {
    fn start() -> Paused {
        let (hold, held) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = held.recv();
        });
        tokio::time::pause();
        let turns = Arc::new(Turns {
            start: Tick::now(),
            base_ms: T0,
            waits: Arc::default(),
        });
        Paused {
            turns,
            hold,
            blocker,
        }
    }

    /// Moves the clock to the earliest deadline of the sleeps of `turns` each time `idle`, given how many of them run,
    /// says that no work in flight waits for anything but a sleep or has a timeout running. Never ends; a test whose
    /// work does not end fails at `DEADLINE`.
    async fn drive(&self, idle: impl Fn(usize) -> bool) {
        let first = Instant::now();
        loop {
            tokio::task::yield_now().await;
            assert!(first.elapsed() < DEADLINE, "the paused work did not end");
            let (sleeping, next) = self.turns.waiting();
            let Some(next) = next else { continue };
            if idle(sleeping) {
                // tokio fires a timer at the end of the ms of its deadline: a deadline reached that has not fired yet
                // takes one ms more.
                let wait = next.saturating_duration_since(Tick::now());
                tokio::time::advance(wait.max(Duration::from_millis(1))).await;
            }
        }
    }

    async fn end(self) {
        tokio::time::resume();
        drop(self.hold);
        self.blocker.await.unwrap();
    }
}

// Property: at the census gap of 200 ms (the key 20), a validation pass over the seed list of a release, 6 candidates
// each on a host and an address of its own, opens them at least 200 ms apart, and each passes: the parallel attempts of
// a pass (up to 200 hosts at once) never open together. The paused clock moves to the next turn only while every
// attempt in flight waits for one or has its answer, so no timeout of an attempt runs while it moves. Source of truth:
// docs/spec/census.md#pace, rule 6 ("Every open of the census, for a check or for a validation attempt, waits for its
// turn ... 200 ms at the default 20"); the instants of the upgrades that the replay relays counted, on the test clock;
// the rows read with SQL.
#[tokio::test]
async fn seeds_paced() {
    const SEEDS: usize = 6;
    let gap = Duration::from_millis(200);
    let db = TempDb::new().await;
    let mut hosts = Fixed::default();
    let mut nets = Vec::new();
    let mut urls = Vec::new();
    for i in 0..SEEDS {
        let ip = Ipv4Addr::new(127, 1, 7, u8::try_from(i + 1).unwrap());
        let net = Server::spawn_on(ip, config(1, Vec::new())).await.unwrap();
        urls.push(named(&net, 0, &format!("seed{i}"), &mut hosts));
        nets.push(net);
    }
    let store = db.store_as("census").await;
    let lock = store.census_lock().await.unwrap();
    lock.seed(&validate::seeds(&urls, T0), "0.3.0", at(T0))
        .await
        .unwrap();
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    let paused = Paused::start();
    let clock: Arc<dyn Clock> = paused.turns.clone();
    let net = Net::new(
        Guard::default(),
        hosts,
        Table::new(Arc::clone(&clock), &NetMetrics::default()),
        clock,
        coordination,
        gap,
    );
    let drive = paused.drive(|sleeping| {
        let (upgraded, eoses) = nets.iter().fold((0, 0), |(u, e), n| {
            let c = n.counters(0);
            (u + c.upgrades.len(), e + usize::try_from(c.eoses).unwrap())
        });
        upgraded == eoses && sleeping + upgraded >= SEEDS
    });
    let tally = tokio::select! {
        tally = validate::pass(&net, &store, &lock, paused.turns.as_ref()) => tally.unwrap(),
        () = drive => unreachable!(),
    };
    let mut upgrades: Vec<i64> = nets
        .iter()
        .flat_map(|n| n.counters(0).upgrades)
        .map(|at| paused.turns.unix_ms(at))
        .collect();
    upgrades.sort_unstable();
    paused.end().await;

    assert_eq!(upgrades.len(), SEEDS);
    for pair in upgrades.windows(2) {
        assert!(pair[1] - pair[0] >= 200, "{upgrades:?}");
    }
    assert_eq!(
        tally,
        validate::Tally {
            passed: 6,
            ..validate::Tally::default()
        }
    );
    for url in &urls {
        assert_eq!(
            relay(&db, url).await,
            Some(("active".into(), "unknown".into(), 1)),
            "{url}"
        );
    }
}

/// Where the relay and the candidate of `two_passes` are on the host `one.test`, and what the budget leaves.
#[derive(Clone, Copy)]
enum Host {
    /// One listener: the relay at the path `/d`, the candidate at `/c`.
    OnePort,
    /// Two listeners of the host, one port each.
    TwoPorts,
    /// One listener, and the relay at its hourly ceiling of 12 connections: its check is late, with no connection.
    RelayFull,
}

/// A round that checks the relay of `one.test` and a validation pass of its candidate, run at once on tokio's paused
/// clock, which moves only while every connection waits for a turn of the table or of the host, or has its answer.
/// Returns the instants of the upgrades that the listeners of the host counted, sorted, in Unix ms of that clock; the
/// status of each `open` row of the round; and the candidates that passed.
async fn two_passes(host: Host) -> (Vec<i64>, Vec<CheckStatus>, u64) {
    let db = TempDb::new().await;
    let (net, relay_url, candidate) = match host {
        Host::OnePort | Host::RelayFull => {
            let paths = vec![(At::Exact("/d".into()), 0), (At::Exact("/c".into()), 1)];
            let net = Server::spawn_with_paths(config(2, Vec::new()), vec![paths])
                .await
                .unwrap();
            let port = net.addr(0).port();
            (
                net,
                format!("ws://one.test:{port}/d"),
                format!("ws://one.test:{port}/c"),
            )
        }
        Host::TwoPorts => {
            let net = Server::spawn(config(2, Vec::new())).await.unwrap();
            let (d, c) = (net.addr(0).port(), net.addr(1).port());
            (
                net,
                format!("ws://one.test:{d}"),
                format!("ws://one.test:{c}"),
            )
        }
    };
    let mut hosts = Fixed::default();
    hosts
        .0
        .insert("one.test".into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    // The relay is `active` `unknown`, so the first round checks it at once; the candidate is due at once.
    let relay: i32 = db
        .postgres()
        .query_one(
            "WITH h AS (INSERT INTO host (name, network) VALUES ('one.test', 'clearnet') RETURNING id) \
             INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
               discovered_source) \
             SELECT $1, 1, h.id, 'clearnet', 'active', 'unknown', now(), now(), 'seed' FROM h RETURNING id",
            &[&relay_url],
        )
        .await
        .unwrap()
        .get(0);
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    if matches!(host, Host::RelayFull) {
        for _ in 0..12 {
            coordination
                .count_connection(bigbrotr_core::RelayId(relay.unsigned_abs()), at(T0))
                .await
                .unwrap();
        }
    }
    let store = db.store_as("census").await;
    let lock = store.census_lock().await.unwrap();
    let candidate = canonical(&candidate).unwrap();
    lock.seed(
        &validate::seeds(std::slice::from_ref(&candidate), T0),
        "0.3.0",
        at(T0),
    )
    .await
    .unwrap();
    let paused = Paused::start();
    let clock: Arc<dyn Clock> = paused.turns.clone();
    let dialer = Net::new(
        Guard::default(),
        hosts,
        Table::new(Arc::clone(&clock), &NetMetrics::default()),
        clock,
        coordination,
        Duration::from_millis(200),
    );
    let mut checks = Checks::new(&dialer, None);
    let connections = if matches!(host, Host::RelayFull) {
        1
    } else {
        2
    };
    let drive = paused.drive(|sleeping| {
        let (upgraded, eoses) = (0..2).fold((0, 0), |(u, e), i| {
            let c = net.counters(i);
            (u + c.upgrades.len(), e + usize::try_from(c.eoses).unwrap())
        });
        upgraded == eoses && sleeping + eoses >= connections
    });
    let both = async {
        tokio::join!(
            checks.round(&store, paused.turns.as_ref(), T0, T0 + 5 * MIN),
            validate::pass(&dialer, &store, &lock, paused.turns.as_ref())
        )
    };
    let (checked, tally) = tokio::select! {
        both = both => both,
        () = drive => unreachable!(),
    };
    let mut starts: Vec<i64> = (0..2)
        .flat_map(|i| net.counters(i).upgrades)
        .map(|at| paused.turns.unix_ms(at))
        .collect();
    starts.sort_unstable();
    paused.end().await;
    let opens = checked
        .unwrap()
        .rows
        .iter()
        .filter(|r| r.kind == CheckKind::Open)
        .map(|r| r.status)
        .collect();
    (starts, opens, tally.unwrap().passed)
}

// Property: two census connections to one host from two passes that run at once, the check of a relay in a round and
// the validation attempt of a candidate, start at least `HOST_GAP` (1 s) apart, whichever comes first: on one
// listener at two paths, and on two listeners of the host at two ports (a host that spreads its relays over ports gets
// no more starts). With a gap inside each pass only, the second would start one pace turn (200 ms) after the first.
// Both reach their relay: the check is `ok`, the candidate passes. Source of truth: docs/spec/census.md#pace, rule 2
// ("at least 1 s between two connection starts", host names compared after the URL rules, so with no port); the
// instants of the upgrades that the listeners of the host counted, on tokio's paused clock.
#[tokio::test]
async fn one_host_gap_across_passes() {
    for host in [Host::OnePort, Host::TwoPorts] {
        let (starts, opens, passed) = two_passes(host).await;
        assert_eq!(starts.len(), 2, "{starts:?}");
        assert!(starts[1] - starts[0] >= 1_000, "{starts:?}");
        assert_eq!((opens, passed), (vec![CheckStatus::Ok], 1));
    }
}

// Property: a check that makes no connection takes no turn of its host: with the relay at its hourly ceiling of 12, its
// check in the round is late (no row) and the validation attempt of the candidate on the same host starts at once, at
// the start of the paused clock, with no gap. Source of truth: docs/spec/census.md#pace, rule 2 (the gap is between two
// connection starts; 12 new connections per relay per hour); the upgrades that the listener counted.
#[tokio::test]
async fn no_turn_without_a_connection() {
    let (starts, opens, passed) = two_passes(Host::RelayFull).await;
    assert_eq!((starts, opens, passed), (vec![T0], Vec::new(), 1));
}
