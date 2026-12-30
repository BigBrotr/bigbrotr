//! The validation of candidates by the census on replay relays and the engines of compose.yaml
//! (docs/spec/census.md#validation, #sources, #registry-writes): one database per test, the census user and its lock,
//! the relays on loopback reached by names of a fixed resolver, the time of the census on a clock that the test moves.
//! Also the turn of a host that the validation, the round and step 1 of the alias test share (#pace, rule 2).
//! The checks are SQL and replay counters read here, never values read from the census.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "common/clock.rs"]
mod clock;

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bigbrotr_census::alias::Tester;
use bigbrotr_census::checks::{Checked, Checks, Net};
use bigbrotr_census::{cycle, validate};
use bigbrotr_core::RelayId;
use bigbrotr_core::doc::CheckStatus;
use bigbrotr_core::relay_state::CheckReason;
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
use clock::{LongWait, STILL, Virtual};
use tokio::sync::watch;

/// 2026-12-09 22:00:00 UTC: an hour boundary.
const T0: i64 = 1_796_853_600_000;
const MIN: i64 = 60_000;
/// A wait on an event that never comes fails the test here: a hang guard, never a measure.
const DEADLINE: Duration = Duration::from_secs(120);

/// The resolver of the test: each host name to its loopback addresses. It gives no answer for `silent.test`, and an
/// error for `servfail.test`.
#[derive(Clone, Default)]
struct Fixed(HashMap<String, Vec<IpAddr>>);

impl Resolve for Fixed {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        match host {
            "silent.test" => Err(Dns::Failed),
            "servfail.test" => Err(Dns::Error),
            _ => self.0.get(host).cloned().ok_or(Dns::NoName),
        }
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
        let table_clock: Arc<dyn Clock> = Arc::new(Virtual::new(&clock));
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
        let tester = Tester::new(&self.net);
        validate::pass(&tester, &self.store, &self.lock, &self.clock)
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

/// Registers `url` as an `active` `unknown` relay of its host, so the first round checks it at once.
async fn register(db: &TempDb, url: &str) -> RelayId {
    let host = canonical(url).unwrap().host().to_owned();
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
             VALUES ($1, 1, (SELECT id FROM host WHERE name = $2), 'clearnet', 'active', 'unknown', now(), now(), \
               'seed') RETURNING id",
            &[&url, &host],
        )
        .await
        .unwrap()
        .get(0);
    RelayId(u32::try_from(id).unwrap())
}

fn number(n: usize) -> u64 {
    u64::try_from(n).unwrap()
}

/// The hosts with an `endpoint` row that says catch-all: what a made-up path of the alias test wrote.
async fn catch_all_hosts(db: &TempDb) -> Vec<String> {
    db.postgres()
        .query(
            "SELECT h.name FROM endpoint e JOIN host h ON h.id = e.host WHERE e.catch_all ORDER BY h.name",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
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

mod candidate {
    use super::*;

    // Property: a candidate whose host name does not exist gets two attempts, now and a day later, and is then `expired`
    // with the reason `no-name`; one for which the resolver gives no answer keeps its count and is asked again an hour
    // later, as often as that is so; an error of the resolver counts on the ladder of any failure, with the reason `dns`.
    // Each URL that becomes `expired` counts once in the row of its day, network and reason, and in the sums from a day on
    // that are not after it. Source of truth: docs/spec/census.md#validation ("Attempts"), the rows read here with SQL.
    #[tokio::test]
    async fn no_such_name() {
        const DAY: i64 = 1_440 * MIN;
        let db = TempDb::new().await;
        let census = Census::new(&db, Fixed::default()).await;
        let [gone, too, silent, servfail] = ["gone", "gone2", "silent", "servfail"]
            .map(|name| canonical(&format!("wss://{name}.test")).unwrap());
        census
            .candidates(
                &[gone.clone(), too.clone(), silent.clone(), servfail.clone()],
                "test",
                T0,
            )
            .await;
        let row = |attempts, next, reason: Option<&str>, status: &str| {
            Some((
                attempts,
                Some(next),
                reason.map(str::to_owned),
                status.to_owned(),
            ))
        };
        census.pass_at(T0).await;
        let (no_name, dns) = (Some("no-name"), Some("dns"));
        assert_eq!(
            candidate(&db, &gone).await,
            row(1, T0 + DAY, no_name, "waiting")
        );
        assert_eq!(
            candidate(&db, &silent).await,
            row(0, T0 + 60 * MIN, None, "waiting")
        );
        assert_eq!(
            candidate(&db, &servfail).await,
            row(1, T0 + 10 * MIN, dns, "waiting")
        );
        census.pass_at(T0 + DAY - 1).await;
        assert_eq!(candidate(&db, &gone).await.unwrap().0, 1);
        census.pass_at(T0 + DAY).await;
        assert_eq!(
            candidate(&db, &gone).await,
            row(2, T0 + 31 * DAY, no_name, "expired")
        );
        assert_eq!(
            candidate(&db, &silent).await,
            row(0, T0 + DAY - 1 + 60 * MIN, None, "waiting")
        );
        let days = db
            .postgres()
            .query(
                "SELECT (extract(epoch FROM day) * 1000)::bigint, network, reason, urls FROM candidate_day",
                &[],
            )
            .await
            .unwrap();
        let days: Vec<(i64, String, String, i32)> = days
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect();
        let day = (T0 + DAY).div_euclid(DAY) * DAY;
        assert_eq!(days, [(day, "clearnet".into(), "no-name".into(), 2)]);
        let since = async |ms| census.store.no_relay_since(at(ms)).await.unwrap();
        assert_eq!(since(day + DAY - 1).await, [("no-name".to_owned(), 2)]);
        assert_eq!(since(day + DAY).await, []);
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
        Some((
            5,
            Some(T0 + 10_080 * MIN + 30 * 1_440 * MIN),
            Some("http 502".into()),
            "expired".into()
        ))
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

    let held = cycle::start(&store, &Manual::new(T0), STILL).await.unwrap();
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
    let held = cycle::start(&store, &Manual::new(T0), STILL).await.unwrap();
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
        let v = validate::written(0, None, &validate::Outcome::Failed(failure), T0 + 1).unwrap();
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
// relay row counts its dial in the budget of that host, and a candidate on a host whose 60 connections are gone is not
// dialled: its alias test waits, with no attempt counted, until its relay has its 12 connections, 60 min for one each
// 5 min. Source of truth: docs/spec/census.md#alias-retest ("Room and time") and #pace, rule 2 (every census
// connection counts in the budget of docs/spec/collect.md#limits); `Coordination::host`, the upgrades that the replay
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
        for _ in 0..60 * i {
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
    let conns = |h: u32| {
        let coordination = &coordination;
        async move { coordination.host(h, at(T0 + 2)).await.unwrap().conns_day }
    };
    // The attempt, and the alias test against `/known`: each upgrade and each `GET` is a connection.
    let dials = |i: usize| net.counters(i).http.len();
    assert!(dials(0) > 1);
    assert_eq!(
        (conns(host_ids[0]).await, conns(host_ids[1]).await),
        (i64::try_from(dials(0)).unwrap(), 60)
    );
    assert_eq!(dials(1), 0);
    assert_eq!(
        relay(&db, &full[0]).await,
        Some(("active".into(), "unknown".into(), 1))
    );
    assert_eq!(
        candidate(&db, &full[1]).await,
        Some((0, Some(T0 + 60 * MIN), None, "waiting".into()))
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
    let tester = Tester::new(&census.net);
    let (passed, ()) = tokio::join!(
        validate::pass(&tester, &census.store, &census.lock, &census.clock),
        lose
    );
    assert!(passed.is_err(), "a pass wrote on a lost lock");
    assert_eq!(relay(&db, &url).await, None);
    assert_eq!(
        candidate(&db, &url).await,
        Some((0, Some(T0), None, "waiting".into()))
    );
}

/// The time of a pass and of its table, `at` after `base_ms`: it moves only by `Paused::drive`. Each sleep of the table
/// keeps its deadline in `waits` until it ends or drops, so the test knows the next turn of the pace.
struct Turns {
    base_ms: i64,
    at: watch::Sender<Duration>,
    waits: Arc<Mutex<BTreeMap<Duration, usize>>>,
}

impl Turns {
    fn ms(&self) -> i64 {
        self.base_ms + i64::try_from(self.at.borrow().as_millis()).unwrap()
    }

    /// The sleeps that run now and the earliest deadline among them.
    fn waiting(&self) -> (usize, Option<Duration>) {
        let waits = self.waits.lock().unwrap();
        (waits.values().sum(), waits.keys().next().copied())
    }

    /// Ends once the time is `deadline`.
    fn reached(&self, deadline: Duration) -> impl Future<Output = ()> + Send + use<> {
        let mut at = self.at.subscribe();
        async move {
            let _ = at.wait_for(|at| *at >= deadline).await;
        }
    }
}

/// The place of a sleep in `Turns::waits`.
struct Wait {
    deadline: Duration,
    waits: Arc<Mutex<BTreeMap<Duration, usize>>>,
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
        *self.at.borrow()
    }

    fn unix_ms(&self) -> i64 {
        self.ms()
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let deadline = Clock::now(self) + wait;
        *self.waits.lock().unwrap().entry(deadline).or_default() += 1;
        let place = Wait {
            deadline,
            waits: Arc::clone(&self.waits),
        };
        let reached = self.reached(deadline);
        Box::pin(async move {
            let _place = place;
            reached.await;
        })
    }
}

impl chain::Clock for Turns {
    fn now_ms(&self) -> i64 {
        self.ms()
    }

    fn until(&self, at_ms: i64) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let after = u64::try_from(at_ms - self.base_ms).unwrap_or(0);
        Box::pin(self.reached(Duration::from_millis(after)))
    }
}

/// The instants at which something was counted, in Unix ms: `look` takes those counted since the look before. The time of
/// `Turns` stands still from one look of `Paused::drive` to the next, so each instant is exact.
#[derive(Default)]
struct Stamps(Mutex<Vec<i64>>);

impl Stamps {
    fn look(&self, counted: usize, at_ms: i64) {
        self.0.lock().unwrap().resize(counted, at_ms);
    }

    fn taken(self) -> Vec<i64> {
        self.0.into_inner().unwrap()
    }
}

/// The clock of a dialer (`turns`), at `T0`, which only `Paused::drive` moves, while tokio's own clock stands still from
/// `Paused::start` to `Paused::end`: no timeout of a dial or of a read ends, however far `turns` goes on while it runs.
/// A blocking task that runs keeps the runtime from moving tokio's clock by itself (tokio::time::pause, "Preventing
/// auto-advance").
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
            base_ms: T0,
            at: watch::Sender::new(Duration::ZERO),
            waits: Arc::default(),
        });
        Paused {
            turns,
            hold,
            blocker,
        }
    }

    /// Moves `turns` to the earliest deadline of its sleeps each time `idle`, given how many of them run and the time to
    /// that deadline, says so. Never ends; a test whose work does not end fails at `DEADLINE`.
    async fn drive(&self, idle: impl Fn(usize, Duration) -> bool) {
        let first = Instant::now();
        loop {
            tokio::task::yield_now().await;
            assert!(first.elapsed() < DEADLINE, "the paused work did not end");
            let (sleeping, next) = self.turns.waiting();
            let now = Clock::now(self.turns.as_ref());
            let next = next.map_or(now, |next| next.max(now));
            // It looks at each turn of the loop, also while nothing sleeps.
            if idle(sleeping, next - now) {
                self.turns.at.send_replace(next);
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
// a pass (up to 200 hosts at once) never open together. The clock moves to the next turn only while every attempt in
// flight waits for one or has its answer. Source of truth:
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
    let upgrades = Stamps::default();
    let drive = paused.drive(|sleeping, _| {
        let (upgraded, eoses) = nets.iter().fold((0, 0), |(u, e), n| {
            let c = n.counters(0);
            (u + c.upgrades.len(), e + usize::try_from(c.eoses).unwrap())
        });
        upgrades.look(upgraded, paused.turns.ms());
        upgraded == eoses && sleeping + upgraded >= SEEDS
    });
    let tester = Tester::new(&net);
    let tally = tokio::select! {
        tally = validate::pass(&tester, &store, &lock, paused.turns.as_ref()) => tally.unwrap(),
        () = drive => unreachable!(),
    };
    let upgrades = upgrades.taken();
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

/// What `two_passes` runs beside the round on the host `one.test`, and where the relays of the host are.
#[derive(Clone, Copy)]
enum Host {
    /// One listener: the relay at the path `/d`, the candidate at `/c`.
    OnePort,
    /// Two listeners of the host, one port each: the relay on one, the candidate on the other.
    TwoPorts,
    /// One listener: the relays `/d` and `/e`, so step 1 of the alias test is due on their endpoint; no candidate.
    Step1,
    /// As `TwoPorts`, with the 12 connections of the relay gone: its check is late, with no connection.
    /// The validation pass starts once the round has ended.
    RelayFull,
}

/// A round that checks the relays of `one.test` and a second pass on that host, a validation pass of its candidate or a
/// pass of step 1, run at once on a clock of the test. The clock stands still until each of the two passes waits for it or
/// had an answer, so both want the host at its start; and while a dial is on its way to its relay it goes on by
/// less than the gap, as for the pace that this dial can wait for, so the instant of its upgrade is that of its start.
/// Returns the instants of the upgrades that the listeners of the host counted, in Unix ms of that clock; the status of
/// each `open` row of the round; and what the second pass wrote: the candidates that passed and the catch-all endpoints.
async fn two_passes(host: Host) -> (Vec<i64>, Vec<CheckStatus>, u64) {
    let db = TempDb::new().await;
    let shared = matches!(host, Host::OnePort | Host::Step1);
    let ports = if shared {
        vec![vec![(At::Exact("/d".into()), 0), (At::Default, 1)]]
    } else {
        Vec::new()
    };
    let net = Server::spawn_with_paths(config(2, Vec::new()), ports)
        .await
        .unwrap();
    let url = |i: usize, path: &str| format!("ws://one.test:{}{path}", net.addr(i).port());
    let mut hosts = Fixed::default();
    hosts
        .0
        .insert("one.test".into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    let relay = register(&db, &url(0, "/d")).await;
    if shared {
        // The reference of the alias test. No check dials it, so the test has the whole budget, whichever comes first.
        register(&db, canonical(&url(1, "/")).unwrap().as_str()).await;
    }
    let candidate = canonical(&url(1, "/c")).unwrap();
    let mut candidates = vec![candidate];
    let mut listed = vec![canonical(&url(0, "/d")).unwrap()];
    if matches!(host, Host::Step1) {
        register(&db, &url(1, "/e")).await;
        listed.push(canonical(&url(1, "/e")).unwrap());
        candidates.clear();
    }
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    if matches!(host, Host::RelayFull) {
        for _ in 0..12 {
            coordination.count_connection(relay, at(T0)).await.unwrap();
        }
    }
    let store = db.store_as("census").await;
    let lock = store.census_lock().await.unwrap();
    lock.seed(&validate::seeds(&candidates, T0), "0.3.0", at(T0))
        .await
        .unwrap();
    let paused = Paused::start();
    let clock: Arc<dyn Clock> = paused.turns.clone();
    let metrics = NetMetrics::default();
    let table = Table::new(Arc::clone(&clock), &metrics);
    let dialer = Net::new(
        Guard::default(),
        hosts,
        table,
        clock,
        coordination,
        Duration::from_millis(200),
    );
    // Only the registered relays: a candidate that passes before the round reads the registry is a relay to check too.
    let mut checks = Checks::new(&dialer, STILL, Some(&listed));
    let tester = Tester::new(&dialer);
    let passes = if matches!(host, Host::RelayFull) {
        1
    } else {
        2
    };
    let starts = Stamps::default();
    let drive = paused.drive(|sleeping, wait| {
        let counted = [0, 1].map(|i| net.counters(i));
        starts.look(
            counted.iter().map(|c| c.upgrades.len()).sum(),
            paused.turns.ms(),
        );
        let eoses: u64 = counted.iter().map(|c| c.eoses).sum();
        let arrived: usize = counted.iter().map(|c| c.http.len()).sum();
        let on_the_way = metrics.connections_opened.get() > u64::try_from(arrived).unwrap();
        sleeping + usize::try_from(eoses).unwrap() >= passes
            && (!on_the_way || wait < Duration::from_secs(1))
    });
    let turns = paused.turns.as_ref();
    let round = Box::pin(checks.round(&store, turns, T0, T0 + 5 * MIN));
    let validated = Box::pin(async {
        let tally = validate::pass(&tester, &store, &lock, turns).await;
        tally.unwrap().passed + number(catch_all_hosts(&db).await.len())
    });
    let both = async {
        match host {
            Host::OnePort | Host::TwoPorts => tokio::join!(round, validated),
            Host::RelayFull => (round.await, validated.await),
            Host::Step1 => {
                let (round, tested) =
                    tokio::join!(round, Box::pin(tester.pass(&store, &lock, turns)));
                tested.unwrap();
                (round, number(catch_all_hosts(&db).await.len()))
            }
        }
    };
    let (checked, second) = tokio::select! {
        both = both => both,
        () = drive => unreachable!(),
    };
    paused.end().await;
    let opens = opens(&checked.unwrap())
        .iter()
        .map(|(_, status, _, _)| *status)
        .collect();
    (starts.taken(), opens, second)
}

/// The `open` rows of a round, in relay id order: the relay, its status, its reason and its `host_sockets`.
fn opens(checked: &Checked) -> Vec<(RelayId, CheckStatus, Option<CheckReason>, u16)> {
    let mut opens: Vec<_> = checked
        .rows
        .iter()
        .filter(|r| r.kind == CheckKind::Open)
        .map(|r| (RelayId(r.relay), r.status, r.reason, r.host_sockets))
        .collect();
    opens.sort_unstable_by_key(|(relay, ..)| *relay);
    opens
}

// Property: two census connections to one host from two passes that run at once, the check of a relay in a round and
// the validation attempt of a candidate or a connection of an alias test, start at least the gap apart (1 s, that of the
// CLI, for this dialer), whichever comes first: on one listener, and on two listeners of the host at two ports (a host
// that spreads its relays over ports gets no more starts). With a gap inside each pass only, the second would start one
// pace turn (200 ms) after the first. Each reaches its relay: the checks are `ok`, the candidates pass, and the made-up path of a
// shared port is answered. Source of truth: docs/spec/census.md#pace, rule 2
// ("in turns", "The CLI keeps 1 s", host names compared after the URL rules, so with no port); the instants of the
// upgrades that the listeners of the host counted, on the clock of the test.
#[tokio::test]
async fn one_host_gap_across_passes() {
    for (host, checks, wrote) in [
        (Host::OnePort, 1, 2),
        (Host::TwoPorts, 1, 1),
        (Host::Step1, 2, 1),
    ] {
        let (starts, opens, second) = two_passes(host).await;
        assert!(
            starts.windows(2).all(|w| w[1] - w[0] >= 1_000),
            "{starts:?}"
        );
        assert!(starts.len() > checks, "{starts:?}");
        assert_eq!((opens, second), (vec![CheckStatus::Ok; checks], wrote));
    }
}

// Property: a check whose room for a request goes to another pass while it waits for the turn of its host gives its turn
// back and opens once there is room again: with two validation attempts and a check of a round at one host at once, the
// attempts open at 0 and 1 s, and the check, which had room when it came, opens 60 s after the first, in the next
// minute. Each `REQ` goes out at the instant of its upgrade: no socket waits open and idle for it. The clock leaves 0
// only once the check waits for the turn: the round comes to `one.test` before `two.test`, whose check has its answer
// then. Source of truth: the census column of docs/spec/collect.md#limits (requests 2 a minute), docs/spec/census.md#pace,
// rule 2 (1 s between two starts on a host); the upgrades and the `REQ`s that the replay relays counted, on the
// clock of the test.
#[tokio::test]
async fn no_socket_waits_for_room() {
    let db = TempDb::new().await;
    let net = Server::spawn(config(2, Vec::new())).await.unwrap();
    let mut hosts = Fixed::default();
    let mut urls = Vec::new();
    for (i, name) in ["one.test", "two.test"].into_iter().enumerate() {
        hosts
            .0
            .insert(name.into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        let url = format!("ws://{name}:{}", net.addr(i).port());
        register(&db, &format!("{url}/a")).await;
        urls.push(url);
    }
    let [first, second] = ["/c", "/e"].map(|p| canonical(&format!("{}{p}", urls[0])).unwrap());
    let store = db.store_as("census").await;
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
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
    let mut checks = Checks::new(&dialer, STILL, None);
    // Until `two.test` answers, its check waits for the pace beside the second attempt, which waits for the gap; then
    // its `GET` waits for the 20 s after its `open` beside the turns of `one.test`.
    let gets = |i: usize| {
        let c = net.counters(i);
        c.http.len() - c.upgrades.len()
    };
    let (starts, reqs) = (Stamps::default(), Stamps::default());
    let drive = paused.drive(|sleeping, _| {
        let (one, at_ms) = (net.counters(0), paused.turns.ms() - T0);
        starts.look(one.upgrades.len(), at_ms);
        reqs.look(one.requests.len(), at_ms);
        let answered = |i: usize| {
            let c = net.counters(i);
            (usize::try_from(c.eoses).unwrap() == c.requests.len()).then_some(c.eoses)
        };
        match (answered(0), answered(1)) {
            (Some(1), Some(0)) => sleeping >= 2,
            (Some(1..), Some(1)) => sleeping > usize::from(gets(1) == 0),
            _ => false,
        }
    });
    let all = async {
        tokio::join!(
            Box::pin(validate::attempt(&dialer, &first, T0)),
            Box::pin(validate::attempt(&dialer, &second, T0)),
            Box::pin(checks.round(&store, paused.turns.as_ref(), T0, T0 + 5 * MIN)),
        )
    };
    let (one, two, checked) = tokio::select! {
        all = all => all,
        () = drive => unreachable!(),
    };
    let (starts, reqs) = (starts.taken(), reqs.taken());
    paused.end().await;
    assert_eq!(
        (one, two),
        (validate::Outcome::Passed, validate::Outcome::Passed)
    );
    assert_eq!(opens(&checked.unwrap()).len(), 2);
    assert_eq!(starts, reqs);
    assert_eq!(starts.len(), 3, "{starts:?}");
    assert!((1_000..2_000).contains(&starts[1]), "{starts:?}");
    assert!((60_000..61_000).contains(&starts[2]), "{starts:?}");
}

// Property: a check that makes no connection leaves no gap on its host: with the 12 connections of the relay gone, its
// check in the round is late (no row), and the validation attempt of the candidate on the same host, after it, starts at
// once, at the start of the clock. Source of truth: docs/spec/census.md#pace, rule 2 (the gap is between two
// connection starts; 12 new connections to a relay, one back each 5 min); the upgrades that the listener counted.
#[tokio::test]
async fn no_gap_without_a_connection() {
    let (starts, opens, passed) = two_passes(Host::RelayFull).await;
    assert_eq!((starts, opens, passed), (vec![T0], Vec::new(), 1));
}

// Property: with Tor off, a pass takes no candidate of an onion host: it ends with the clock where it was, and each
// stays due with no attempt counted. Source of truth: docs/spec/census.md#networks ("Tor off by default"),
// docs/spec/census.md#pace, rule 2 (the gap is between two connection starts); the clock of the test, and the rows read
// with SQL.
#[tokio::test]
async fn no_gap_on_an_overlay_host() {
    let db = TempDb::new().await;
    let host = format!("ws://{}.onion", "a".repeat(56));
    let urls = ["/a", "/b"].map(|p| canonical(&format!("{host}{p}")).unwrap());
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
        Fixed::default(),
        Table::new(Arc::clone(&clock), &NetMetrics::default()),
        clock,
        coordination,
        Duration::from_millis(200),
    );
    let tester = Tester::new(&net);
    let tally = tokio::select! {
        tally = validate::pass(&tester, &store, &lock, paused.turns.as_ref()) => tally.unwrap(),
        () = paused.drive(|_, _| true) => unreachable!(),
    };
    let ended = paused.turns.ms();
    paused.end().await;
    assert_eq!((tally, ended), (validate::Tally::default(), T0));
    for url in &urls {
        assert_eq!(
            candidate(&db, url).await,
            Some((0, Some(T0), None, "waiting".into())),
            "{url}"
        );
    }
}

/// A census with a validation attempt that holds the turn of the host `one.test`: its relay got the `REQ` and answers
/// only at `Held::release`. `one.test` and `two.test` each have the registered relays `/a` and `/b` and the candidate
/// `/c`, which answer at once; nothing holds the turn of `two.test`. Tokio's clock stands still, so no timeout ends the
/// attempt, and each wait of the table or for a turn passes with no sleep.
struct Held {
    db: TempDb,
    net: Handle,
    census: Census,
    /// The relays `/a` and `/b` of `one.test`.
    relays: [RelayId; 2],
    /// The candidate `/c` of `one.test`, then that of `two.test`.
    candidates: [RelayUrl; 2],
    paused: Paused,
}

/// The replay relays of `Held`: those of `one.test`, those of `two.test`, and that of the attempt that holds the turn.
const ONE: usize = 0;
const TWO: usize = 1;
const HOLDER: usize = 2;

impl Held {
    async fn new() -> Held {
        let db = TempDb::new().await;
        let net = Server::spawn_with_paths(
            config(2, vec![Hostile::NoEose]),
            vec![
                vec![(At::Exact("/held".into()), HOLDER), (At::Default, ONE)],
                vec![(At::Default, TWO)],
            ],
        )
        .await
        .unwrap();
        let mut hosts = Fixed::default();
        for name in ["one.test", "two.test"] {
            hosts
                .0
                .insert(name.into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        }
        let url = |i: usize, path: &str| {
            let host = if i == TWO { "two.test" } else { "one.test" };
            format!("ws://{host}:{}{path}", net.addr(i).port())
        };
        // `one.test` first, so each pass comes to it first.
        let relays = [
            register(&db, &url(ONE, "/a")).await,
            register(&db, &url(ONE, "/b")).await,
        ];
        for path in ["/a", "/b"] {
            register(&db, &url(TWO, path)).await;
        }
        let candidates = [ONE, TWO].map(|i| canonical(&url(i, "/c")).unwrap());
        let mut census = Census::new(&db, hosts.clone()).await;
        // A comparison of step 1 sends two requests at one time of this clock, the most of a host in a minute, so the next
        // one waits for the whole minute. No host here is near its 60 connections: that wait is for none of them.
        census.net = strict(&db, hosts, &census.clock, MINUTE).await.0;
        Held {
            db,
            net,
            census,
            relays,
            candidates,
            paused: Paused::start(),
        }
    }

    /// Runs the attempt that holds the turn and, once its `REQ` is out, `waiting` and `meanwhile` at once. Returns how
    /// the attempt ended, and what `waiting` returned.
    async fn run<T>(
        &self,
        waiting: impl Future<Output = T>,
        meanwhile: impl Future<Output = ()>,
    ) -> (validate::Outcome, T) {
        let holder = canonical(&format!(
            "ws://one.test:{}/held",
            self.net.addr(HOLDER).port()
        ))
        .unwrap();
        let held = || !self.net.counters(HOLDER).reqs.is_empty();
        let all = async {
            let (holder, (waited, ())) = tokio::join!(
                Box::pin(validate::attempt(
                    &self.census.net,
                    &holder,
                    self.census.clock.now()
                )),
                async {
                    until(held).await;
                    tokio::join!(waiting, meanwhile)
                }
            );
            (holder, waited)
        };
        tokio::select! {
            all = all => all,
            // The clock of `Census` ends each wait at once, so none is left to move here: this ends a test that hangs.
            () = self.paused.drive(|_, _| false) => unreachable!(),
        }
    }

    /// Waits until `two.test` has answered `n` connections. The passes come to `one.test` first, so a pass that read
    /// the facts of `one.test` before its turn there has read them by then.
    async fn answered(&self, n: u64) {
        until(|| self.net.counters(TWO).eoses >= n).await;
        assert_eq!(self.net.counters(ONE).upgrades, Vec::new());
    }

    /// The relay of the attempt that holds the turn answers: the attempt passes, and its turn ends.
    fn release(&self) {
        self.net.closed(HOLDER, "auth-required: members only");
    }
}

/// Waits until `done`, with no timer.
async fn until(done: impl Fn() -> bool) {
    while !done() {
        tokio::task::yield_now().await;
    }
}

// Property: a check that waits for the turn of its host while a validation attempt has its socket open there stores in
// `host_sockets` the sockets at the start of its own connection, 0 once the attempt has ended, not the 1 of the time at
// which its wait began. Source of truth: docs/spec/census.md#check-result (`host_sockets`: "the sockets of this
// installation open to relays of the same host when the connection started"); the replay relay, which counts no
// upgrade of the checks before the attempt ends.
#[tokio::test]
async fn sockets_read_in_the_turn() {
    let held = Held::new().await;
    let census = &held.census;
    let mut checks = Checks::new(&census.net, STILL, None);
    let (holder, checked) = held
        .run(
            Box::pin(checks.round(&census.store, &census.clock, T0, T0 + 5 * MIN)),
            async {
                held.answered(2).await;
                held.release();
            },
        )
        .await;
    assert_eq!(holder, validate::Outcome::Passed);
    assert_eq!(
        opens(&checked.unwrap())[..2],
        held.relays.map(|r| (r, CheckStatus::Ok, None, 0))
    );
    assert_eq!(held.net.counters(ONE).upgrades.len(), 2);
    held.paused.end().await;
}

/// What collect does to `one.test` while each pass of the census waits for the turn of the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Meanwhile {
    /// A refused answer: it writes a pause of 10 min.
    Pauses,
    /// 2 min go by, and then its connections spend the 60 of the host.
    Fills,
}

// Property: a pause that collect writes while a check, a validation attempt or a test of step 1 waits for the turn of
// its host is obeyed: no connection to the host, the checks are `skip` `monitor`, the attempt comes after the pause and
// the endpoint gets no row. So is the budget: a host whose 60 connections were spent in that wait gets none, and the
// checks and the attempt are late. The same passes connect to a host that nothing holds. Source of truth: docs/spec/census.md#pace, rules 2 and 4 (60 new connections to a host, one back each minute,
// from all roles together; a refused answer always wins over the budget and pauses the host for both roles); the
// upgrades that the replay relays counted and the rows read with SQL.
#[tokio::test]
async fn budget_read_in_the_turn() {
    for meanwhile in [Meanwhile::Pauses, Meanwhile::Fills] {
        let held = Held::new().await;
        let census = &held.census;
        let collect = Coordination::connect(&held.db.postgres_url())
            .await
            .unwrap();
        let start = T0;
        let filled = T0 + 2 * MIN;
        let pause_end = at(start + 10 * MIN);
        census.clock.set(start);
        // The reference of the alias test on `two.test`. No check dials it, so the test has the whole budget, whichever of
        // the four comes first.
        let ports = [ONE, TWO].map(|i| held.net.addr(i).port());
        let root = canonical(&format!("ws://two.test:{}/", ports[TWO])).unwrap();
        register(&held.db, root.as_str()).await;
        let listed: Vec<RelayUrl> = ["one.test", "two.test"]
            .into_iter()
            .zip(ports)
            .flat_map(|(host, port)| ["/a", "/b"].map(|path| format!("ws://{host}:{port}{path}")))
            .map(|url| canonical(&url).unwrap())
            .collect();
        let mut checks = Checks::new(&census.net, STILL, Some(&listed));
        let tester = Tester::new(&census.net);
        let [one, two] = &held.candidates;
        let (holder, (checked, tested, attempt, other)) = held
            .run(
                async {
                    // Boxed: the four on one stack are more than a test thread has.
                    tokio::join!(
                        Box::pin(checks.round(
                            &census.store,
                            &census.clock,
                            start,
                            filled + 3 * MIN
                        )),
                        Box::pin(tester.pass(&census.store, &census.lock, &census.clock)),
                        Box::pin(validate::attempt(&census.net, one, start)),
                        Box::pin(validate::attempt(&census.net, two, start)),
                    )
                },
                async {
                    // Two checks, one made-up path and one attempt.
                    held.answered(4).await;
                    match meanwhile {
                        Meanwhile::Pauses => {
                            collect
                                .pause_host(held.relays[0], at(start), pause_end, 600)
                                .await
                                .unwrap();
                        }
                        Meanwhile::Fills => {
                            census.clock.set(filled);
                            for _ in 0..60 {
                                collect
                                    .count_connection(held.relays[0], at(filled))
                                    .await
                                    .unwrap();
                            }
                        }
                    }
                    held.release();
                },
            )
            .await;
        tested.unwrap();
        assert_eq!(
            (holder, other),
            (validate::Outcome::Passed, validate::Outcome::Passed),
            "{meanwhile:?}"
        );
        let of_one: Vec<_> = opens(&checked.unwrap())
            .into_iter()
            .filter(|(relay, ..)| held.relays.contains(relay))
            .collect();
        let (checks, later) = match meanwhile {
            Meanwhile::Pauses => (
                held.relays
                    .map(|r| (r, CheckStatus::Skip, Some(CheckReason::Monitor), 0))
                    .to_vec(),
                validate::Outcome::Later(pause_end),
            ),
            Meanwhile::Fills => (Vec::new(), validate::Outcome::Late),
        };
        assert_eq!((of_one, attempt), (checks, later), "{meanwhile:?}");
        assert_eq!(held.net.counters(ONE).upgrades, Vec::new(), "{meanwhile:?}");
        assert_eq!(
            catch_all_hosts(&held.db).await,
            ["two.test"],
            "{meanwhile:?}"
        );
        held.paused.end().await;
    }
}

// Property: the checks of a round that has ended do not wait for a turn that an attempt holds: the round returns with no
// row while the attempt still waits for its answer. Source of truth: docs/spec/census.md#canary ("Round": the slices
// tile the time, so a check after the end of its round is none of it); the replay relay, which answers the attempt only
// after the round returned.
#[tokio::test]
async fn an_ended_round_waits_for_no_turn() {
    let held = Held::new().await;
    let census = &held.census;
    let mut checks = Checks::new(&census.net, STILL, None);
    let (holder, ()) = held
        .run(
            async {
                let checked = checks.round(&census.store, &census.clock, T0 - 5 * MIN, T0);
                let checked = Box::pin(checked);
                assert_eq!(checked.await.unwrap().rows, Vec::new());
                held.release();
            },
            async {},
        )
        .await;
    assert_eq!(holder, validate::Outcome::Passed);
    held.paused.end().await;
}

/// The longest wait for the requests of a host: it gets two in a minute.
const MINUTE: Duration = Duration::from_secs(60);
const UNDER_A_MINUTE: Duration = Duration::from_millis(59_999);

/// The clock of a table on which no dial may wait for a new connection: a sleep over `longest` is a `LongWait`. Each
/// shorter one (the pace, the gap between two starts on a host) ends at once and moves the monotonic time only. The wall
/// clock is the census clock, so a connection comes back only when the test says: a host whose last one went at the time
/// of the clock has its next in 1 min, a relay in 5.
struct Strict {
    census: Manual,
    waited_ms: AtomicU64,
    longest: Duration,
}

impl Clock for Strict {
    fn now(&self) -> Duration {
        let ms =
            u64::try_from(self.census.now() - T0).unwrap() + self.waited_ms.load(Ordering::SeqCst);
        Duration::from_millis(ms)
    }

    fn unix_ms(&self) -> i64 {
        self.census.now()
    }

    fn sleep(&self, wait: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        if wait > self.longest {
            return Box::pin(LongWait::default());
        }
        let ms = u64::try_from(wait.as_millis()).unwrap().max(1);
        self.waited_ms.fetch_add(ms, Ordering::SeqCst);
        Box::pin(async {})
    }
}

/// The dialer of a census on `db`, paced as that of `Census::new`, and the clock of its table: `Strict` of `census`.
async fn strict<R>(
    db: &TempDb,
    resolver: R,
    census: &Manual,
    longest: Duration,
) -> (Net<R>, Arc<dyn Clock>) {
    let clock: Arc<dyn Clock> = Arc::new(Strict {
        census: census.clone(),
        waited_ms: AtomicU64::new(0),
        longest,
    });
    let net = Net::new(
        Guard::default(),
        resolver,
        Table::new(Arc::clone(&clock), &NetMetrics::default()),
        Arc::clone(&clock),
        Coordination::connect(&db.postgres_url()).await.unwrap(),
        Duration::from_millis(200),
    );
    (net, clock)
}

/// A relay that refuses each upgrade with HTTP 404: an attempt on it connects and fails `NOT_FOUND`, with no pause.
fn not_found() -> Hostile {
    Hostile::Refuse(Refusal::Upgrade {
        status: 404,
        retry_after_s: None,
        headers: Vec::new(),
    })
}

const NOT_FOUND: validate::Outcome = validate::Outcome::Failed(bigbrotr_net::validate::Failure {
    reason: CheckReason::Http,
    http_status: Some(404),
});

// Property: where collect runs, an attempt on a URL that is no relay leaves the live socket of the relay whose row counts
// it the 6 connections that are its own: with 5 in the row it dials, with 6 it is late and makes no
// connection. In a census with no collect there is no such socket: with 6 it dials. Source of truth:
// docs/spec/collect.md#limits (12 to a relay, 6 of them its live socket's); the upgrades that the replay relays counted.
#[tokio::test]
async fn an_attempt_leaves_a_live_socket_its_part() {
    let db = TempDb::new().await;
    let net = Server::spawn(config(0, vec![not_found(); 3]))
        .await
        .unwrap();
    let mut hosts = Fixed::default();
    let coordination = Coordination::connect(&db.postgres_url()).await.unwrap();
    for (i, (collects, counted, dials)) in [(true, 5, 1), (true, 6, 0), (false, 6, 1)]
        .into_iter()
        .enumerate()
    {
        let url = named(&net, i, "part", &mut hosts);
        let known = format!("ws://{}:{}/known", url.host(), net.addr(i).port());
        let known = register(&db, &known).await;
        for _ in 0..counted {
            let counts = coordination.count_connection(known, at(T0)).await;
            counts.unwrap();
        }
        let (dialer, _) = strict(&db, hosts.clone(), &Manual::new(T0), UNDER_A_MINUTE).await;
        let outcome = validate::attempt(&dialer.in_role(collects), &url, T0).await;
        let want = [validate::Outcome::Late, NOT_FOUND][dials];
        assert_eq!((outcome, net.counters(i).upgrades.len()), (want, dials));
    }
}

// Property: a host with more due candidates than connections stops no pass. `one.test` has no relay and 70
// due candidates: the first passes, a made-up path is refused with HTTP 404, and so is each other candidate. The validation
// pass ends after 60 connections: the 11 candidates left are late, with no connection and their rows as they were. The first of them is late by the
// table of the process alone: the rows of the host count from its first relay on, so they hold 59. The round after the
// pass ends too: `ok` for the relay of `two.test`, and no row and no connection for the new relay of `one.test`. A dial
// that waits for a new connection, with the turn of its host, fails the test on its clock (`Strict`). Source of truth:
// docs/spec/census.md#pace, rule 2 (60 new connections to a host, one back each minute; a check that would wait
// is late); the upgrades that the replay relays counted and the rows read
// with SQL.
#[tokio::test]
async fn a_full_host_stops_no_pass() {
    let db = TempDb::new().await;
    // One listener: the path `/0` answers, each other path is refused.
    let net = Server::spawn_with_paths(
        config(1, vec![not_found()]),
        vec![vec![(At::Exact("/0".into()), 0), (At::Default, 1)]],
    )
    .await
    .unwrap();
    let port = net.addr(0).port();
    let mut hosts = Fixed::default();
    for name in ["one.test", "two.test"] {
        hosts
            .0
            .insert(name.into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    }
    let other = register(&db, &format!("ws://two.test:{port}/0")).await;
    let urls: Vec<RelayUrl> = (0..70)
        .map(|i| canonical(&format!("ws://one.test:{port}/{i}")).unwrap())
        .collect();
    let clock = Manual::new(T0);
    let (dialer, _) = strict(&db, hosts, &clock, UNDER_A_MINUTE).await;
    let store = db.store_as("census").await;
    let lock = store.census_lock().await.unwrap();
    lock.seed(&validate::seeds(&urls, T0), "0.3.0", at(T0))
        .await
        .unwrap();
    let upgrades = || net.counters(0).upgrades.len() + net.counters(1).upgrades.len();

    let tester = Tester::new(&dialer);
    let tally = Box::pin(validate::pass(&tester, &store, &lock, &clock)).await;
    assert_eq!(
        tally.unwrap(),
        validate::Tally {
            passed: 1,
            failed: 58,
            late: 11,
            ..validate::Tally::default()
        }
    );
    assert_eq!(upgrades(), 60);
    assert_eq!(
        relay(&db, &urls[0]).await,
        Some(("active".into(), "unknown".into(), 1))
    );
    let mut rows = Vec::new();
    for url in &urls[1..] {
        rows.push(candidate(&db, url).await);
    }
    let failed = Some((
        1,
        Some(T0 + 10 * MIN),
        Some("http 404".to_owned()),
        "waiting".to_owned(),
    ));
    let as_it_was = Some((0, Some(T0), None, "waiting".to_owned()));
    let count = |row| rows.iter().filter(|r| **r == row).count();
    assert_eq!((count(failed), count(as_it_was)), (58, 11));

    let mut checks = Checks::new(&dialer, STILL, None);
    let checked = Box::pin(checks.round(&store, &clock, T0, T0 + 5 * MIN)).await;
    assert_eq!(
        opens(&checked.unwrap()),
        [(other, CheckStatus::Ok, None, 0)]
    );
    // The 60 of `one.test`, and the check of `two.test`.
    assert_eq!(upgrades(), 61);
}

/// The resolver `hosts` that, at its next lookup, moves the census clock to the time in `to_ms`, once; 0 moves nothing.
/// A lookup is between the budget of a dial and its start.
struct Turning {
    hosts: Fixed,
    clock: Manual,
    to_ms: Arc<AtomicI64>,
}

impl Resolve for Turning {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        match self.to_ms.swap(0, Ordering::SeqCst) {
            0 => {}
            to_ms => self.clock.set(to_ms),
        }
        self.hosts.lookup(host).await
    }
}

// Property: a dial that the table of the process would hold until a connection is back is not made, and holds no turn, on
// each path of the census. `one.test` got its 60 connections while it had no relay, so no row counts them. With two
// relays on it then: a round ends with no row for them and `ok` for those of the free hosts `two.test` and `four.test`; a
// pass of step 1 writes the endpoints of these two only; a validation attempt on `one.test` is late, and one on
// `five.test` passes; and `one.test` gets no connection more. A late dial leaves no gap on its host: the attempt after it
// starts at the same time of the table clock. A URL whose own 12 are gone is late too, while another URL of its host
// connects. The room of a dial is that of its start: the attempt that was late on the full host connects when a minute
// ends between its budget and its dial, at its lookup. A dial that waits for a new
// connection fails the test on its clock (`Strict`); a free host gets at most 2 requests, so none of them waits. Source of
// truth: docs/spec/census.md#pace, rule 2 (12 new connections to a relay, one back each 5 min, and 60 to a host, one back
// each minute; the gap is between two connection starts); the upgrades that the replay relays counted, the clock of the
// table and the rows read with SQL.
#[tokio::test]
async fn no_dial_waits_for_a_connection() {
    let db = TempDb::new().await;
    // Relay 0 answers on every path. Relay 1 refuses each upgrade: `one.test` and `three.test`.
    let net = Server::spawn(config(1, vec![not_found()])).await.unwrap();
    let mut hosts = Fixed::default();
    for name in [
        "one.test",
        "two.test",
        "three.test",
        "four.test",
        "five.test",
    ] {
        hosts
            .0
            .insert(name.into(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    }
    let url = |host: &str, path: &str| {
        let relay = usize::from(matches!(host, "one.test" | "three.test"));
        format!("ws://{host}:{}{path}", net.addr(relay).port())
    };
    let refused = || net.counters(1).upgrades.len();
    let clock = Manual::new(T0);
    let to_ms = Arc::new(AtomicI64::new(0));
    let resolver = Turning {
        hosts,
        clock: clock.clone(),
        to_ms: Arc::clone(&to_ms),
    };
    let (dialer, table_clock) = strict(&db, resolver, &clock, UNDER_A_MINUTE).await;
    let store = db.store_as("census").await;
    // On the heap: the future of an attempt is large.
    let attempt = async |host: &str, path: &str, at_ms: i64| {
        let url = canonical(&url(host, path)).unwrap();
        Box::pin(validate::attempt(&dialer, &url, at_ms)).await
    };
    let late = validate::Outcome::Late;

    for i in 0..60 {
        assert_eq!(attempt("one.test", &format!("/{i}"), T0).await, NOT_FOUND);
    }
    for path in ["/d", "/e"] {
        register(&db, &url("one.test", path)).await;
    }
    let two = [
        register(&db, &url("two.test", "/a")).await,
        register(&db, &url("four.test", "/a")).await,
    ];
    // The alias tests first: each waits for the whole budget of its relay.
    let tester = Tester::new(&dialer);
    let lock = store.census_lock().await.unwrap();
    Box::pin(tester.pass(&store, &lock, &clock)).await.unwrap();
    assert_eq!(catch_all_hosts(&db).await, ["four.test", "two.test"]);
    let mut checks = Checks::new(&dialer, STILL, None);
    let checked = Box::pin(checks.round(&store, &clock, T0, T0 + 5 * MIN)).await;
    assert_eq!(
        opens(&checked.unwrap()),
        two.map(|r| (r, CheckStatus::Ok, None, 0))
    );
    assert_eq!(attempt("one.test", "/c", T0).await, late);
    let first = table_clock.now();
    assert_eq!(attempt("one.test", "/c", T0).await, late);
    assert_eq!(table_clock.now(), first);
    assert_eq!(
        attempt("five.test", "/c", T0).await,
        validate::Outcome::Passed
    );
    assert_eq!(refused(), 60);

    for _ in 0..12 {
        assert_eq!(attempt("three.test", "/x", T0).await, NOT_FOUND);
    }
    assert_eq!(attempt("three.test", "/x", T0).await, late);
    assert_eq!(attempt("three.test", "/y", T0).await, NOT_FOUND);
    assert_eq!(refused(), 73);

    let next = T0 + MIN;
    to_ms.store(next, Ordering::SeqCst);
    assert_eq!(attempt("one.test", "/c", T0).await, NOT_FOUND);
    assert_eq!((refused(), clock.now()), (74, next));
}

// Property: the candidates of hosts with no room hold up no other host. 1,250 due candidates on 5 hosts, beside a
// collect: the first pass makes 10 attempts on each host, its part of the hour, and leaves 1,200, more than a pass reads.
// The next pass reads past them and validates the one candidate of a free host, which is newer than all of them. In
// the next hour the full hosts go on. Source of truth: docs/spec/census.md#host-part ("No room") and #exit-tests
// (`validate::pass_skips_full_hosts`); the rows read with SQL.
#[tokio::test]
async fn pass_skips_full_hosts() {
    let db = TempDb::new().await;
    let net = Server::spawn_with_paths(
        config(1, vec![not_found()]),
        vec![vec![(At::Exact("/free".into()), 0), (At::Default, 1)]],
    )
    .await
    .unwrap();
    let port = net.addr(0).port();
    let mut hosts = Fixed::default();
    let names = (1..=5).map(|i| format!("full{i}.test"));
    for name in names.chain(["free.test".to_owned()]) {
        let local = vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
        hosts.0.insert(name, local);
    }
    let mut census = Census::new(&db, hosts).await;
    census.net = census.net.in_role(true);
    // The oldest ones of each host first, in turn.
    db.postgres()
        .execute(
            "INSERT INTO candidate (url, network, discovered_at, discovered_source, last_mentioned_at, attempts, \
               next_attempt_at, status) \
             SELECT 'ws://full' || h || '.test:' || $1::text || '/' || n, 'clearnet', $2, 'event', $2, 0, \
               $2::timestamptz - (1000 - n) * interval '1 second', 'waiting' \
             FROM generate_series(1, 250) n, generate_series(1, 5) h",
            &[&port.to_string(), &at(T0)],
        )
        .await
        .unwrap();
    let free = canonical(&format!("ws://free.test:{port}/free")).unwrap();
    census
        .candidates(std::slice::from_ref(&free), "0.5.0", T0)
        .await;

    let failed = |n| validate::Tally {
        failed: n,
        ..validate::Tally::default()
    };
    let first = census.pass_at(T0).await;
    assert_eq!((first.passed, first.failed), (0, 50));
    let due = "SELECT count(*) FROM candidate WHERE attempts = 0 AND url LIKE 'ws://full%'";
    let left: i64 = db.postgres().query_one(due, &[]).await.unwrap().get(0);
    assert_eq!(left, 1_200);
    let second = census.pass_at(T0 + 5 * MIN).await;
    assert_eq!(
        second,
        validate::Tally {
            passed: 1,
            ..failed(0)
        }
    );
    assert!(relay(&db, &free).await.is_some());
    let next = census.pass_at(T0 + 65 * MIN).await;
    assert_eq!(next.failed, 50);
}
