//! The alias test of the census (docs/spec/census.md#alias-test, #alias-retest, #validation step 4), one database per
//! test, as the user `census`. The rules run on recorded answers (`Recorded`), which also write down what each test
//! asked; the dials run on replay relays and on a listener of the test, reached by names of a fixed resolver. The
//! checks are SQL and the requests that the relays counted, never values read from the census.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "common/clock.rs"]
mod clock;

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_census::alias::{self, Answer, Asks, Held, Side, Tester};
use bigbrotr_census::checks::Net;
use bigbrotr_census::validate::{self, Outcome};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::{Event, Kind, RelayId};
use bigbrotr_net::addr::{Clock, Table};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::validate::Failure;
use bigbrotr_replay::{
    At, Config, Handle, Hostile, Pair, Rate, Redirect, Refusal, Server, fixtures,
};
use bigbrotr_store::alias::{AliasTest, Step, Verdict};
use bigbrotr_store::canon::{self, Daily};
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup;
use bigbrotr_store::ops::reconcile;
use bigbrotr_store::pg::rows::endpoint::{Random, Step1};
use bigbrotr_store::testkit::{Manual, TempDb};
use bigbrotr_store::writer::CensusEpoch;
use clock::Virtual;
use serde::Deserialize;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::{Message, WebSocket, accept_hdr};

/// 2026-12-09 22:00:00 UTC: an hour boundary.
const T0: i64 = 1_796_853_600_000;
const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 86_400_000;
const MONTH: i64 = 30 * DAY;

fn at(ms: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap())
}

fn url(s: &str) -> RelayUrl {
    canonical(s).unwrap()
}

/// The census of a test: its database, its store and its lock.
struct Census {
    db: TempDb,
    store: bigbrotr_store::Store,
    lock: CensusLock,
    clock: Manual,
}

/// A relay of the registry as a test writes it, last changed 40 days before `T0`.
struct Row<'a> {
    url: &'a str,
    state: &'a str,
    of: Option<RelayId>,
    /// `alias_method`, `alias_at` and `recheck_at`.
    decided: Option<(&'a str, i64, i64)>,
}

fn active(url: &str) -> Row<'_> {
    Row {
        url,
        state: "active",
        of: None,
        decided: None,
    }
}

/// An alias of `of`, whose test is due: decided 31 days ago for 30 days.
fn alias_of(url: &str, of: RelayId) -> Row<'_> {
    Row {
        url,
        state: "alias",
        of: Some(of),
        decided: Some(("live-v1", T0 - 31 * DAY, T0 - DAY)),
    }
}

/// The columns of a `relay` row that a verdict writes: state, `alias_of`, `alias_method`, `alias_at`, `recheck_at`.
type Decided = (
    String,
    Option<RelayId>,
    Option<String>,
    Option<i64>,
    Option<i64>,
);

/// The columns of an `endpoint` row that step 1 writes (`Census::step1`).
type Step1Row = (
    Option<bool>,
    Option<i64>,
    Option<String>,
    Option<bool>,
    Option<String>,
);

/// One `alias_tests` row, as SQL reads it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Test {
    relay: u32,
    reference: u32,
    at: i64,
    method: String,
    step: String,
    catch_all: Option<u8>,
    doc_relay: Option<String>,
    doc_ref: Option<String>,
    n: (u16, u16),
    overlap: f32,
    access: (String, String),
    verdict: String,
}

impl Census {
    async fn new() -> Census {
        let db = TempDb::new().await;
        // The user that loads the relay map.
        for sql in [
            "CREATE USER IF NOT EXISTS canon_loader IDENTIFIED WITH no_password HOST IP '127.0.0.1', IP '::1'".to_owned(),
            format!("GRANT SELECT ON {}.relay_canon TO canon_loader", db.name()),
        ] {
            db.clickhouse().query(&sql).execute().await.unwrap();
        }
        let store = db.store_as("census").await;
        let lock = store.census_lock().await.unwrap();
        Census {
            db,
            store,
            lock,
            clock: Manual::new(T0),
        }
    }

    async fn put(&self, r: Row<'_>) -> RelayId {
        let pg = self.db.postgres();
        let host = url(r.url).host().to_owned();
        pg.execute(
            "INSERT INTO host (name, network) VALUES ($1, 'clearnet') ON CONFLICT (name) DO NOTHING",
            &[&host],
        )
        .await
        .unwrap();
        let of = r.of.map(|of| i32::try_from(of.0).unwrap());
        let (method, alias_at, recheck_at) = match r.decided {
            Some((m, a, c)) => (Some(m), Some(at(a)), Some(at(c))),
            None => (None, None, None),
        };
        let id: i32 = pg
            .query_one(
                "INSERT INTO relay (url, norm_version, host, network, state, health, state_at, discovered_at, \
                   discovered_source, alias_of, alias_method, alias_at, recheck_at) \
                 VALUES ($1, 1, (SELECT id FROM host WHERE name = $2), 'clearnet', $3, 'up', $4, $4, 'seed', \
                   $5, $6, $7, $8) RETURNING id",
                &[&r.url, &host, &r.state, &at(T0 - 40 * DAY), &of, &method, &alias_at, &recheck_at],
            )
            .await
            .unwrap()
            .get(0);
        RelayId(u32::try_from(id).unwrap())
    }

    /// The `endpoint` row of the root of `of`: catch-all since `at_ms`, or routes by path.
    async fn catch_all(&self, of: &str, catch_all: bool, at_ms: i64) {
        let u = url(of);
        let scheme = if u.tls() { "wss" } else { "ws" };
        let (access, event) = match catch_all {
            true => (Some(""), Some(true)),
            false => (None, None),
        };
        self.db
            .postgres()
            .execute(
                "INSERT INTO endpoint (host, scheme, port, parent, catch_all, catch_all_at, random_access, \
                   random_event) \
                 VALUES ((SELECT id FROM host WHERE name = $1), $2, $3, '', $4, $5, $6, $7)",
                &[&u.host(), &scheme, &i32::from(u.port()), &catch_all, &at(at_ms), &access, &event],
            )
            .await
            .unwrap();
    }

    /// The time of step 1 of the root of `of` and its answer.
    async fn endpoint(&self, of: &str) -> Option<(Option<bool>, Option<i64>)> {
        let u = url(of);
        let scheme = if u.tls() { "wss" } else { "ws" };
        self.db
            .postgres()
            .query_opt(
                "SELECT e.catch_all, (extract(epoch FROM e.catch_all_at) * 1000)::bigint \
                 FROM endpoint e JOIN host h ON h.id = e.host \
                 WHERE h.name = $1 AND e.scheme = $2 AND e.port = $3 AND e.parent = ''",
                &[&u.host(), &scheme, &i32::from(u.port())],
            )
            .await
            .unwrap()
            .map(|r| (r.get(0), r.get(1)))
    }

    /// What step 1 wrote for the endpoint of `of` and the parent path `parent`: `catch_all`, its time, then the answer of
    /// the random path (its access answer, whether it returned an event, the `doc_norm` of its document).
    async fn step1(&self, of: &str, parent: &str) -> Option<Step1Row> {
        self.db
            .postgres()
            .query_opt(
                "SELECT e.catch_all, (extract(epoch FROM e.catch_all_at) * 1000)::bigint, e.random_access, \
                   e.random_event, encode(e.random_doc_norm, 'hex') \
                 FROM endpoint e JOIN host h ON h.id = e.host WHERE h.name = $1 AND e.port = $2 AND e.parent = $3",
                &[&url(of).host(), &i32::from(url(of).port()), &parent],
            )
            .await
            .unwrap()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
    }

    /// Stores a `nip11` check of `relay` with a document of `doc_norm`.
    async fn stored_document(&self, relay: RelayId, doc_norm: [u8; 32]) {
        let host: i32 = self
            .db
            .postgres()
            .query_one(
                "SELECT host FROM relay WHERE id = $1",
                &[&i32::try_from(relay.0).unwrap()],
            )
            .await
            .unwrap()
            .get(0);
        let hex: String = doc_norm.iter().map(|b| format!("{b:02x}")).collect();
        self.db
            .clickhouse()
            .query(&format!(
                "INSERT INTO checks (type, host, relay, at, method, status, doc, doc_norm) SELECT 'nip11', {host}, {}, \
                 fromUnixTimestamp64Milli({}), 1, 'ok', unhex('{hex}'), unhex('{hex}')",
                relay.0,
                T0 - 35 * DAY,
            ))
            .execute()
            .await
            .unwrap();
    }

    async fn relay(&self, url: &str) -> Option<(RelayId, Decided)> {
        let r = self
            .db
            .postgres()
            .query_opt(
                "SELECT id, state, alias_of, alias_method, (extract(epoch FROM alias_at) * 1000)::bigint, \
                   (extract(epoch FROM recheck_at) * 1000)::bigint FROM relay WHERE url = $1",
                &[&url],
            )
            .await
            .unwrap()?;
        let id = |id: i32| RelayId(u32::try_from(id).unwrap());
        Some((
            id(r.get(0)),
            (
                r.get(1),
                r.get::<_, Option<i32>>(2).map(id),
                r.get(3),
                r.get(4),
                r.get(5),
            ),
        ))
    }

    async fn decided(&self, url: &str) -> Decided {
        self.relay(url).await.unwrap().1
    }

    async fn state(&self, url: &str) -> Option<(String, Option<RelayId>)> {
        self.relay(url).await.map(|(_, d)| (d.0, d.1))
    }

    /// Attempts, next attempt and status of the candidate `url`.
    async fn candidate(&self, url: &str) -> Option<(i16, Option<i64>, String)> {
        self.db
            .postgres()
            .query_opt(
                "SELECT attempts, (extract(epoch FROM next_attempt_at) * 1000)::bigint, status \
                 FROM candidate WHERE url = $1",
                &[&url],
            )
            .await
            .unwrap()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
    }

    async fn sql(&self, sql: &str) {
        self.db.postgres().batch_execute(sql).await.unwrap();
    }

    /// What the end of a round does with the rows of the tests (docs/spec/census.md#alias-journal): one insert of all.
    async fn round_end(&self) {
        let mut epoch = CensusEpoch::new();
        self.lock.take_tests(&mut epoch).await.unwrap();
        if !epoch.is_empty() {
            let mut writer = self.db.census_writer().await;
            writer.commit_census(&mut epoch).await.unwrap();
        }
    }

    /// The `alias_tests` rows of `url`, in time order; of the random paths below it for a URL that ends with `/bb-`.
    /// The round has ended for it.
    async fn tests(&self, url: &str) -> Vec<Test> {
        self.round_end().await;
        let rows: Vec<String> = self
            .db
            .clickhouse()
            .query(
                "SELECT toJSONString(tuple(relay, reference, toUnixTimestamp64Milli(at), method, toString(step), \
                   catch_all, lower(hex(doc_norm_relay)), lower(hex(doc_norm_ref)), tuple(n_relay, n_ref), overlap, \
                   tuple(toString(access_relay), toString(access_ref)), toString(verdict))) \
                 FROM alias_tests WHERE url = ? OR (endsWith(?, '/bb-') AND startsWith(url, ?)) ORDER BY at, step, \
                   verdict SETTINGS output_format_json_quote_64bit_integers = 0",
            )
            .bind(url)
            .bind(url)
            .bind(url)
            .fetch_all()
            .await
            .unwrap();
        rows.iter()
            .map(|r| serde_json::from_str(r).unwrap())
            .collect()
    }

    /// The `relay_state_log` rows of `url` in order: from, to, target, reason.
    async fn log(&self, url: &str) -> Vec<(Option<String>, String, Option<i32>, String)> {
        self.db
            .postgres()
            .query(
                "SELECT l.from_state, l.to_state, l.alias_of, l.reason FROM relay_state_log l \
                 JOIN relay r ON r.id = l.relay WHERE r.url = $1 ORDER BY l.at",
                &[&url],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect()
    }

    /// The new decisions of the alias test at `at_ms` whose target is not `active`.
    async fn chained(&self, at_ms: i64) -> i64 {
        self.db
            .postgres()
            .query_one(
                "SELECT count(*) FROM relay_state_log l JOIN relay t ON t.id = l.alias_of \
                 WHERE l.at = $1 AND l.reason IN ('alias-test', 'alias-retest') AND t.state <> 'active'",
                &[&at(at_ms)],
            )
            .await
            .unwrap()
            .get(0)
    }

    /// Enters `urls` as candidates due at once.
    async fn candidates(&self, urls: &[&str]) {
        let urls: Vec<RelayUrl> = urls.iter().map(|u| url(u)).collect();
        let seeds = validate::seeds(&urls, T0);
        // The list of a release enters once.
        let release = urls[0].as_str();
        self.lock.seed(&seeds, release, at(T0)).await.unwrap();
    }

    /// One validation pass at `ms`.
    async fn validate<A: Asks>(&self, tester: &Tester<'_, A>, ms: i64) {
        self.clock.set(ms);
        validate::pass(tester, &self.store, &self.lock, &self.clock)
            .await
            .unwrap();
        assert_eq!(
            self.chained(ms).await,
            0,
            "an alias of a relay that is not active"
        );
    }

    /// One pass of the re-tests at `ms`.
    async fn retest<A: Asks>(&self, tester: &Tester<'_, A>, ms: i64) {
        self.clock.set(ms);
        tester
            .pass(&self.store, &self.lock, &self.clock)
            .await
            .unwrap();
        assert_eq!(
            self.chained(ms).await,
            0,
            "an alias of a relay that is not active"
        );
    }

    /// The dialer of a census on this database, with every name of `hosts` on 127.0.0.1.
    async fn net(&self, hosts: &[&str]) -> Net<Fixed> {
        self.net_on(Fixed(hosts.iter().map(|h| (*h).to_owned()).collect()))
            .await
    }

    async fn net_on<R>(&self, hosts: R) -> Net<R> {
        let clock: Arc<dyn Clock> = Arc::new(Virtual::new(&self.clock));
        Net::new(
            Guard::default(),
            hosts,
            Table::new(Arc::clone(&clock), &NetMetrics::default()),
            clock,
            Coordination::connect(&self.db.postgres_url())
                .await
                .unwrap(),
            Duration::from_millis(200),
        )
    }
}

/// The resolver of a test: these names are on 127.0.0.1.
struct Fixed(HashSet<String>);

impl Resolve for Fixed {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        match self.0.contains(host) {
            true => Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
            false => Err(Dns::NoName),
        }
    }
}

/// What the two sides of one comparison answer.
type Reply = Result<Option<[Answer; 2]>, Held>;

/// A list of answers for one URL, taken in order; the last one stays.
struct Answers<T>(Mutex<HashMap<String, VecDeque<T>>>);

impl<T: Clone> Answers<T> {
    fn next(&self, key: &str) -> Option<T> {
        let mut all = self.0.lock().unwrap();
        let of = all.get_mut(key)?;
        match of.len() {
            1 => of.front().cloned(),
            _ => of.pop_front(),
        }
    }

    fn put(&self, key: &str, answers: Vec<T>) {
        self.0
            .lock()
            .unwrap()
            .insert(key.to_owned(), answers.into());
    }
}

/// Recorded answers. A URL with none passes its attempt, has no document, and is another relay than its reference; a
/// random path is catch-all.
struct Recorded<'a> {
    db: &'a TempDb,
    attempts: Answers<Outcome>,
    /// By the host of the random path.
    random: Answers<Result<Step1, Held>>,
    documents: Answers<Option<[u8; 32]>>,
    /// By the tested URL, by its host for a random path.
    content: Answers<Reply>,
    /// A statement that runs while the named URL is compared.
    meanwhile: Mutex<Option<(String, String)>>,
    asked: Mutex<Vec<String>>,
}

/// Step 1 of a catch-all endpoint that answers `EOSE` with an event.
fn answered() -> Step1 {
    Step1::CatchAll(Random {
        access: String::new(),
        event: true,
        doc_norm: None,
    })
}

fn is_random(url: &RelayUrl) -> bool {
    url.path().contains("/bb-")
}

impl<'a> Recorded<'a> {
    fn new(db: &'a TempDb) -> Recorded<'a> {
        Recorded {
            db,
            attempts: Answers(Mutex::default()),
            random: Answers(Mutex::default()),
            documents: Answers(Mutex::default()),
            content: Answers(Mutex::default()),
            meanwhile: Mutex::default(),
            asked: Mutex::default(),
        }
    }

    fn note(&self, what: &str, urls: &[&RelayUrl]) {
        let urls: Vec<&str> = urls
            .iter()
            .map(|u| match u.as_str().split_once("bb-") {
                Some((parent, _)) => parent,
                None => u.as_str(),
            })
            .collect();
        self.asked
            .lock()
            .unwrap()
            .push(format!("{what} {}", urls.join(" ")));
    }

    /// What the tests asked of the URLs of `host` since the last call, documents left out.
    fn asked(&self, host: &str) -> Vec<String> {
        let mut asked = self.asked.lock().unwrap();
        let (of, rest): (Vec<String>, Vec<String>) =
            std::mem::take(&mut *asked).into_iter().partition(|a| {
                a.split(' ')
                    .skip(1)
                    .any(|u| url(u.trim_end_matches('/')).host() == host)
            });
        *asked = rest;
        of.into_iter()
            .filter(|a| !a.starts_with("document"))
            .collect()
    }
}

impl Asks for Recorded<'_> {
    fn dials(&self, _: Network) -> bool {
        true
    }

    async fn attempt(&self, url: &RelayUrl, _: i64) -> Outcome {
        self.note("attempt", &[url]);
        self.attempts.next(url.as_str()).unwrap_or(Outcome::Passed)
    }

    async fn room(&self, _: &RelayUrl) -> Result<(), Held> {
        Ok(())
    }

    async fn random(&self, url: &RelayUrl) -> Result<Step1, Held> {
        self.note("random", &[url]);
        self.random.next(url.host()).unwrap_or(Ok(answered()))
    }

    async fn document(&self, url: &RelayUrl) -> Result<Option<[u8; 32]>, Held> {
        self.note("document", &[url]);
        Ok(self.documents.next(url.as_str()).flatten())
    }

    async fn content(&self, sides: [Side<'_>; 2], until: i64) -> Reply {
        let [tested, reference] = sides.map(|s| s.url);
        assert!(reference.host() == tested.host() && until <= T0 / 1_000 + 400 * 86_400);
        self.note("content", &[tested, reference]);
        let meanwhile = self.meanwhile.lock().unwrap().take();
        if let Some((of, sql)) = meanwhile {
            if of == tested.as_str() {
                self.db.postgres().batch_execute(&sql).await.unwrap();
            } else {
                *self.meanwhile.lock().unwrap() = Some((of, sql));
            }
        }
        let key = if is_random(tested) {
            tested.host()
        } else {
            tested.as_str()
        };
        self.content.next(key).unwrap_or_else(|| overlap(4))
    }

    fn changed(&self) -> HashSet<u32> {
        HashSet::new()
    }
}

fn ids(range: Range<u16>) -> BTreeSet<[u8; 32]> {
    range
        .map(|n| {
            let mut id = [0; 32];
            id[..2].copy_from_slice(&n.to_be_bytes());
            id
        })
        .collect()
}

fn answer(access: &str, range: Range<u16>) -> Answer {
    Answer {
        access: access.to_owned(),
        ids: ids(range),
    }
}

/// Two answers of 20 ids in all, of which both hold `tenths` tenths.
fn overlap(tenths: u16) -> Reply {
    let own = 10 - tenths;
    Ok(Some([answer("", 0..20 - own), answer("", own..20)]))
}

fn same() -> Vec<Reply> {
    vec![overlap(10)]
}

// Property: a comparison that says 0.4 is made a second time, and one that says 1.0 decides alone: 0.4 then 1.0 is an
// alias after 4 `REQ`s, 0.4 twice is separate, 0.7 twice, 0.4 then 0.7 and 0.7 then 0.4 are inconclusive, 1.0 sends 2
// `REQ`s. The limits belong to the side that the rule names: 0.9 is an alias and 0.5 is not separate; 9 events on a side
// say nothing whatever the overlap and ask for no second comparison, and other access answers do; a side with no answer
// says nothing. Source of truth: step 3 of docs/spec/census.md#alias-test; the overlaps built here by hand.
#[tokio::test]
async fn second_comparison() {
    let db = TempDb::postgres_only().await;
    let (tested, reference) = (url("wss://h.example/x"), url("wss://h.example"));
    let nine = || Ok(Some([answer("", 0..9), answer("", 0..20)]));
    let auth = || Ok(Some([answer("auth", 0..20), answer("", 0..20)]));
    let (alias, separate, open) = (Verdict::Alias, Verdict::Separate, Verdict::Inconclusive);
    for (replies, verdict, reqs) in [
        (vec![overlap(4), overlap(10)], alias, 4),
        (vec![overlap(4), overlap(4)], separate, 4),
        (vec![overlap(7), overlap(7)], open, 4),
        (vec![overlap(4), overlap(7)], open, 4),
        (vec![overlap(7), overlap(4)], open, 4),
        (vec![overlap(10)], alias, 2),
        (vec![overlap(9)], alias, 2),
        (vec![overlap(5), overlap(5)], open, 4),
        (vec![nine()], open, 2),
        (vec![auth(), auth()], separate, 4),
        (vec![auth(), overlap(10)], alias, 4),
        (vec![Ok(None)], open, 2),
        (vec![overlap(4), Ok(None)], open, 4),
    ] {
        let asks = Recorded::new(&db);
        let what = format!("{replies:?}");
        asks.content.put(tested.as_str(), replies);
        let sides = [&tested, &reference].map(|url| Side { url, relay: None });
        let got = alias::measure(&asks, sides, None, T0).await.unwrap();
        assert_eq!(got.verdict, verdict, "{what}");
        assert_eq!(asks.asked("h.example").len() * 2, reqs, "{what}");
    }
    let held = Held::Later(at(T0 + MIN));
    let asks = Recorded::new(&db);
    asks.content
        .put(tested.as_str(), vec![overlap(4), Err(held)]);
    let sides = [&tested, &reference].map(|url| Side { url, relay: None });
    assert_eq!(alias::measure(&asks, sides, None, T0).await, Err(held));
}

/// `n` generated events of a kind that the comparison asks for.
fn notes(n: usize) -> Vec<Event> {
    let events = fixtures::synthetic(8 * n).into_iter();
    let notes: Vec<Event> = events.filter(|e| e.kind == Kind(1)).take(n).collect();
    assert_eq!(notes.len(), n);
    notes
}

fn config(hostile: Vec<Hostile>) -> Config {
    Config {
        corpus: notes(60),
        relays: 0,
        rate: Rate::off(),
        hostile,
        classes: Vec::new(),
        served_log: None,
    }
}

/// `CLOSED` and `EOSE` aside, the filters of the `REQ`s that relay `i` of `net` received.
fn reqs(net: &Handle, i: usize) -> usize {
    net.counters(i).reqs.len()
}

// Property: a comparison that finds room for its reference and none for the tested URL dials nothing and costs the
// budget nothing: their host has one connection left. Source of truth: docs/spec/collect.md#limits (a connection that
// never reached the relay is given back); the time by hand: 59 of the 60 of a host are back in 59 min.
#[tokio::test]
async fn a_comparison_with_no_room_costs_nothing() {
    let c = Census::new().await;
    let net = on_paths(1, vec![(At::Default, 0)]).await;
    let root = format!("ws://room.test:{}", net.addr(0).port());
    let dialer = c.net(&["room.test"]).await;
    let of = c.put(active(&root)).await;
    let full = at(T0 + 59 * MIN);
    let (db, relay) = (c.db.postgres(), of.0.cast_signed());
    let set = "UPDATE host SET conns_full = $2 WHERE id = (SELECT host FROM relay WHERE id = $1)";
    assert_eq!(db.execute(set, &[&relay, &full]).await.unwrap(), 1);
    let [url, reference] = [format!("{root}/x"), root].map(|u| canonical(&u).unwrap());
    let sides = [(&url, None), (&reference, Some(of))].map(|(url, relay)| Side { url, relay });
    let held = dialer.content(sides, T0 / 1_000).await;
    assert!(matches!(held, Err(Held::Late)), "{held:?}");
    dialer.write_asks().await;
    assert_eq!(net.counters(0).upgrades.len(), 0);
    let get = "SELECT h.conns_full FROM relay r JOIN host h ON h.id = r.host WHERE r.id = $1";
    let left: SystemTime = db.query_one(get, &[&relay]).await.unwrap().get(0);
    assert_eq!(left, full);
}

// Property: a path of a replay `CatchAll` relay that gives its document only at `/`, and one that gives it on every path,
// each with a new `created_at_lower_limit` on each request, is an alias of the root at step 3: the candidate enters as
// `alias` with one row of the test, one log row and the times of the next test, after 4 `REQ`s (its attempt, step 1,
// step 3 on both sides); the two documents on every path have one `doc_norm`. A redirect of the document to another host
// is not followed. Source of truth: docs/spec/census.md#alias-test (the table, and "Why step 2 decides nothing"),
// #alias-row; the rows read with SQL and the requests that the replay relays counted.
#[tokio::test]
async fn volatile_nip11() {
    let c = Census::new().await;
    let other = Server::spawn(config(vec![Hostile::KindAllowList]))
        .await
        .unwrap();
    let away = format!("http://other.test:{}/", other.addr(0).port());
    let volatile = |nip11_root_only| Hostile::CatchAll {
        nip11_root_only,
        volatile_limit: true,
    };
    let net = Server::spawn(config(vec![
        volatile(true),
        volatile(false),
        Hostile::Rebind(Redirect::To(away)),
    ]))
    .await
    .unwrap();
    let names = ["root.test", "every.test", "away.test"];
    let dialer = c
        .net(&["root.test", "every.test", "away.test", "other.test"])
        .await;
    let tester = Tester::new(&dialer);
    let root = |i: usize| format!("ws://{}:{}", names[i], net.addr(i).port());
    let mut ids = Vec::new();
    let mut paths = Vec::new();
    for i in 0..3 {
        ids.push(c.put(active(&root(i))).await);
        paths.push(format!("{}/xenon", root(i)));
    }
    c.candidates(&paths.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    c.validate(&tester, T0).await;
    for i in 0..3 {
        let path = &paths[i];
        assert_eq!(
            c.decided(path).await,
            (
                "alias".into(),
                Some(ids[i]),
                Some("live-v1".into()),
                Some(T0),
                Some(T0 + MONTH)
            ),
            "{path}"
        );
        let target = i32::try_from(ids[i].0).unwrap();
        assert_eq!(
            c.log(path).await,
            [(None, "alias".into(), Some(target), "alias-test".into())]
        );
        assert_eq!(c.candidate(path).await, None);
        let rows = c.tests(path).await;
        let [row] = &rows[..] else { panic!("{rows:?}") };
        let (step, n, access) = (
            "content".to_owned(),
            (50, 50),
            (String::new(), String::new()),
        );
        assert_eq!(
            (
                row.relay,
                row.reference,
                row.at,
                &row.method,
                &row.step,
                row.catch_all,
                row.n,
                row.overlap
            ),
            (
                0,
                ids[i].0,
                T0,
                &"live-v1".to_owned(),
                &step,
                Some(1),
                n,
                1.0
            )
        );
        assert_eq!((&row.access, &row.verdict), (&access, &"alias".to_owned()));
        assert_eq!(row.doc_relay.is_some(), i == 1, "{path}: {row:?}");
        assert!(i != 1 || row.doc_relay == row.doc_ref, "{row:?}");
        assert_eq!(reqs(&net, i), 4, "{path}");
        assert_eq!(c.endpoint(&root(i)).await, Some((Some(true), Some(T0))));
    }
    assert!(
        other.counters(0).http.is_empty(),
        "a redirect left the host"
    );
}

/// What a `Gate` does with an upgrade of a path that it does not know.
#[derive(Clone, Copy)]
enum Unknown {
    Status(u16),
    /// The upgrade, then no answer.
    Silent,
    /// The end of the TCP connection.
    Drop,
    Answer,
}

/// The connections of the census to the listeners that share it.
#[derive(Default)]
struct Sockets {
    /// The WebSocket connections that the threads of the listeners serve. A thread sees the end of one after the census
    /// closed it and has gone on, so this can be over what the census holds.
    open: AtomicUsize,
    /// The ports of the listeners.
    ports: Mutex<HashSet<u16>>,
    /// The most that the census held open at an upgrade (`held`).
    most: AtomicUsize,
}

impl Sockets {
    /// The connections that the census holds open to the listeners now, a `GET` too, by its own ends in the table of the
    /// kernel: an end leaves the states read here in the call that closes it. The kernel gives its table in parts, so
    /// one listing can hold an end that closed before another one of it opened: only those that two listings in a row
    /// both have were open together, between the two. The whole address counts: a relay of a test beside this one can
    /// have the same port on another loopback address.
    fn held(&self) -> usize {
        let ip = u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets());
        let ports = self.ports.lock().unwrap().clone();
        let gates: HashSet<String> = ports.iter().map(|p| format!("{ip:08X}:{p:04X}")).collect();
        let listing = || -> HashSet<String> {
            let tcp = std::fs::read_to_string("/proc/self/net/tcp").unwrap();
            let ends = tcp.lines().filter_map(|line| {
                let mut fields = line.split_whitespace().skip(1);
                let (local, peer, state) = (fields.next()?, fields.next()?, fields.next()?);
                // ESTABLISHED, and CLOSE_WAIT: the listener closed first and the census did not close yet.
                (matches!(state, "01" | "08") && gates.contains(peer))
                    .then(|| format!("{local} {peer}"))
            });
            ends.collect()
        };
        let before = listing();
        before.intersection(&listing()).count()
    }
}

/// A host whose known paths `/`, `/a` and `/b` answer a `REQ` with `EOSE`, but `/b` its second upgrade and each after
/// it with HTTP 429. It keeps the path of each upgrade.
struct Gate {
    unknown: Unknown,
    paths: Mutex<Vec<String>>,
    sockets: Arc<Sockets>,
}

impl Gate {
    /// Listens on a port of 127.0.0.1, one thread per connection.
    fn spawn(unknown: Unknown) -> (u16, Arc<Gate>) {
        Gate::counted(unknown, &Arc::default())
    }

    fn counted(unknown: Unknown, sockets: &Arc<Sockets>) -> (u16, Arc<Gate>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        sockets.ports.lock().unwrap().insert(port);
        let gate = Arc::new(Gate {
            unknown,
            paths: Mutex::default(),
            sockets: Arc::clone(sockets),
        });
        let of = Arc::clone(&gate);
        std::thread::spawn(move || {
            for tcp in listener.incoming() {
                let Ok(tcp) = tcp else { return };
                let of = Arc::clone(&of);
                std::thread::spawn(move || of.serve(tcp));
            }
        });
        (port, gate)
    }

    fn serve(&self, tcp: TcpStream) {
        let hung = tcp.try_clone().unwrap();
        let refused = |status: u16| -> ErrorResponse {
            Response::builder().status(status).body(None).unwrap()
        };
        let mut silent = false;
        #[allow(clippy::result_large_err, reason = "the callback type of tungstenite")]
        let up = accept_hdr(tcp, |req: &Request, answer: Response| {
            let path = req.uri().path().to_owned();
            let mut paths = self.paths.lock().unwrap();
            let before = paths.iter().filter(|p| **p == path).count();
            paths.push(path.clone());
            match (path.as_str(), self.unknown) {
                ("/b", Unknown::Answer) if before > 0 => Err(refused(429)),
                ("/" | "/a" | "/b", _) | (_, Unknown::Answer) => Ok(answer),
                (_, Unknown::Status(status)) => Err(refused(status)),
                (_, Unknown::Silent) => {
                    silent = true;
                    Ok(answer)
                }
                (_, Unknown::Drop) => {
                    let _ = hung.shutdown(std::net::Shutdown::Both);
                    Err(refused(500))
                }
            }
        });
        let Ok(mut ws) = up else { return };
        self.sockets.open.fetch_add(1, Ordering::SeqCst);
        // Before the answer: until then the census closes neither this connection nor the other one of its comparison.
        let held = self.sockets.held();
        self.sockets.most.fetch_max(held, Ordering::SeqCst);
        self.answers(&mut ws, silent);
        self.sockets.open.fetch_sub(1, Ordering::SeqCst);
    }

    fn answers(&self, ws: &mut WebSocket<TcpStream>, silent: bool) {
        while let Ok(message) = ws.read() {
            let Message::Text(text) = message else {
                continue;
            };
            let req: serde_json::Value = serde_json::from_str(&text).unwrap();
            if req[0] == "REQ" && !silent {
                let eose = serde_json::json!(["EOSE", req[1]]).to_string();
                if ws.send(Message::text(eose)).is_err() {
                    return;
                }
            }
        }
    }

    /// The upgrades of random paths, and those of `path`.
    fn upgrades(&self, path: &str) -> (usize, usize) {
        let paths = self.paths.lock().unwrap();
        let random = paths.iter().filter(|p| p.starts_with("/bb-")).count();
        (random, paths.iter().filter(|p| *p == path).count())
    }
}

// Property, step 1: a random path answered with HTTP 404 or 403 routes by path: the candidate enters as `active` with
// the row `random-path`, `catch_all = 0`, `separate`, and the next candidate of the endpoint gets that row with no
// connection to a random path. HTTP 429, HTTP 502, a silent upgrade and a failed connection cache nothing: the
// candidate enters as `active` with an empty `catch_all`, `inconclusive`, and the next one asks a random path again.
// Property, step 3: a URL whose second connection gets HTTP 429 gives no verdict: no relay, no row, no attempt counted,
// and the next attempt after the pause. On recorded answers: a challenge on one side in both comparisons is separate, 9
// events on both sides are inconclusive, each `active`, tested again within 30 days. Source of truth: the steps of
// docs/spec/census.md#alias-test and the table of #alias-row; the rows read with SQL and the upgrades that the host of
// the test counted.
#[tokio::test]
async fn verdicts() {
    let c = Census::new().await;
    let cases = [
        ("notfound.test", Unknown::Status(404), true),
        ("forbidden.test", Unknown::Status(403), true),
        ("busy.test", Unknown::Status(429), false),
        ("broken.test", Unknown::Status(502), false),
        ("silent.test", Unknown::Silent, false),
        ("dropped.test", Unknown::Drop, false),
    ];
    let mut hosts: Vec<&str> = cases.iter().map(|k| k.0).collect();
    hosts.push("limited.test");
    let dialer = c.net(&hosts).await;
    let tester = Tester::new(&dialer);
    let mut gates = Vec::new();
    for (host, unknown, by_path) in cases {
        let (port, gate) = Gate::spawn(unknown);
        let root = c.put(active(&format!("ws://{host}:{port}"))).await;
        let first = format!("ws://{host}:{port}/a");
        c.candidates(&[&first]).await;
        gates.push((host, port, gate, root, by_path));
    }
    let (port, limited) = Gate::spawn(Unknown::Answer);
    c.put(active(&format!("ws://limited.test:{port}"))).await;
    let refused = format!("ws://limited.test:{port}/b");
    c.candidates(&[&refused]).await;

    c.validate(&tester, T0).await;
    // A pause of a refused answer has ended by then; the results of step 1 are 2 days old.
    for (host, port, ..) in &gates {
        let next = format!("ws://{host}:{port}/b");
        c.candidates(&[&next]).await;
    }
    c.validate(&tester, T0 + 2 * DAY).await;
    for (host, port, gate, root, by_path) in &gates {
        for (path, time) in [("a", T0), ("b", T0 + 2 * DAY)] {
            let url = format!("ws://{host}:{port}/{path}");
            let (catch_all, verdict, recheck) = match by_path {
                true => (Some(0), "separate", T0 + MONTH),
                false => (None, "inconclusive", time + DAY),
            };
            assert_eq!(
                c.decided(&url).await,
                (
                    "active".into(),
                    None,
                    Some("live-v1".into()),
                    Some(time),
                    Some(recheck)
                ),
                "{url}"
            );
            assert_eq!(
                c.tests(&url).await,
                [Test {
                    relay: 0,
                    reference: root.0,
                    at: time,
                    method: "live-v1".into(),
                    step: "random-path".into(),
                    catch_all,
                    doc_relay: None,
                    doc_ref: None,
                    n: (0, 0),
                    overlap: 0.0,
                    access: (String::new(), String::new()),
                    verdict: verdict.into(),
                }],
                "{url}"
            );
        }
        let random = if *by_path { 1 } else { 2 };
        assert_eq!(gate.upgrades("/a"), (random, 1), "{host}");
        let cached = c.endpoint(&format!("ws://{host}:{port}")).await;
        assert_eq!(cached, by_path.then_some((Some(false), Some(T0))), "{host}");
    }

    assert_eq!(limited.upgrades("/b").0, 1, "step 1 is cached");
    assert_eq!(c.relay(&refused).await, None);
    assert_eq!(c.tests(&refused).await, []);
    let (attempts, next, status) = c.candidate(&refused).await.unwrap();
    assert_eq!((attempts, status.as_str()), (0, "waiting"));
    assert!(next.is_some_and(|n| n > T0), "{next:?}");

    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let mut roots = Vec::new();
    for root in ["wss://auth.test", "wss://few.test", "wss://late.test"] {
        roots.push(c.put(active(root)).await);
        c.catch_all(root, true, T0 - DAY).await;
    }
    let auth = || Ok(Some([answer("auth", 0..20), answer("", 0..20)]));
    asks.content.put("wss://auth.test/x", vec![auth(), auth()]);
    asks.content.put(
        "wss://few.test/x",
        vec![Ok(Some([answer("", 0..9), answer("", 0..9)]))],
    );
    let until = at(T0 + 3 * DAY + 5 * MIN);
    asks.content
        .put("wss://late.test/x", vec![Err(Held::Later(until))]);
    c.candidates(&["wss://auth.test/x", "wss://few.test/x", "wss://late.test/x"])
        .await;
    let now = T0 + 3 * DAY;
    c.validate(&tester, now).await;
    for (host, verdict, access, n) in [
        ("auth.test", "separate", "auth", (20, 20)),
        ("few.test", "inconclusive", "", (9, 9)),
    ] {
        let url = format!("wss://{host}/x");
        let (state, of, _, _, recheck) = c.decided(&url).await;
        assert_eq!((state.as_str(), of), ("active", None), "{url}");
        assert!(
            recheck.is_some_and(|r| r > now && r <= now + MONTH),
            "{url}"
        );
        let rows = c.tests(&url).await;
        let [row] = &rows[..] else { panic!("{rows:?}") };
        assert_eq!((row.step.as_str(), row.catch_all), ("content", Some(1)));
        assert_eq!((row.verdict.as_str(), row.n), (verdict, n));
        assert_eq!(row.access, (access.to_owned(), String::new()));
    }
    let late = "wss://late.test/x";
    assert_eq!(c.relay(late).await, None);
    assert_eq!(c.tests(late).await, []);
    assert_eq!(
        c.candidate(late).await,
        Some((0, Some(now + 5 * MIN), "waiting".into()))
    );
}

// Property: an endpoint that is still catch-all moves the times of its path aliases with one test of its own and none of
// theirs, and leaves an `operator` alias; no result at step 1 writes its row alone and waits 1 day; an endpoint with no
// reference gets no test; an endpoint test that says separate gives each path alias its own test, and a separate verdict
// validates the alias again: a failed attempt leaves it an alias until the next step of the ladder, a passed one makes
// it `active` with its id; an alias verdict for an `active` relay makes it an alias, so that collect stops its
// connections (`collect::scheduler::registry::stops` on the state `alias`), and one new mapping version holds the
// changes; no `operator` row is tested. Source of truth: docs/spec/census.md#alias-retest and #validation (the ladder:
// +10 min); the rows read with SQL and the asks that the recorded relays wrote down.
#[tokio::test]
async fn retest() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let old = T0 - 31 * DAY;

    let still = c.put(active("wss://still.test")).await;
    c.put(alias_of("wss://still.test/x", still)).await;
    c.put(alias_of("wss://still.test/y", still)).await;
    c.put(Row {
        decided: Some(("operator", old, T0 - DAY)),
        ..alias_of("wss://still.test/o", still)
    })
    .await;
    c.put(Row {
        decided: Some(("operator", old, T0 - DAY)),
        ..active("wss://still.test/undone")
    })
    .await;
    c.catch_all("wss://still.test", true, old).await;
    asks.content.put("still.test", same());

    let none = c.put(active("wss://none.test")).await;
    c.put(alias_of("wss://none.test/x", none)).await;
    c.catch_all("wss://none.test", true, old).await;
    asks.random.put("none.test", vec![Ok(Step1::NoResult)]);

    let gone = c
        .put(Row {
            state: "dormant",
            ..active("wss://gone.test")
        })
        .await;
    c.put(alias_of("wss://gone.test/x", gone)).await;

    let apart = c.put(active("wss://apart.test")).await;
    let x = c.put(alias_of("wss://apart.test/x", apart)).await;
    let y = c.put(alias_of("wss://apart.test/y", apart)).await;
    asks.content.put("wss://apart.test/y", same());
    let broken = Outcome::Failed(Failure {
        reason: CheckReason::Timeout,
        http_status: None,
    });
    asks.attempts
        .put("wss://apart.test/x", vec![broken, Outcome::Passed]);

    let copied = c.put(active("wss://copied.test")).await;
    let copy = c.put(active("wss://copied.test/copy")).await;
    c.catch_all("wss://copied.test", true, T0 - DAY).await;
    asks.content.put("wss://copied.test/copy", same());

    // The map before the tests holds the aliases of the registry.
    assert!(matches!(
        canon::daily(c.db.store(), at(T0 - DAY)).await.unwrap(),
        Daily::Reloaded { version: 1, .. }
    ));
    c.retest(&tester, T0).await;

    assert_eq!(
        asks.asked("still.test"),
        [
            "random wss://still.test/",
            "content wss://still.test/ wss://still.test"
        ]
    );
    let moved = (
        "alias".into(),
        Some(still),
        Some("live-v1".into()),
        Some(T0),
        Some(T0 + MONTH),
    );
    assert_eq!(c.decided("wss://still.test/x").await, moved);
    assert_eq!(c.decided("wss://still.test/y").await, moved);
    let (.., method, alias_at, _) = c.decided("wss://still.test/o").await;
    assert_eq!((method.as_deref(), alias_at), (Some("operator"), Some(old)));
    let rows = c.tests("wss://still.test/bb-").await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!((row.relay, row.reference), (0, still.0));
    assert_eq!((row.catch_all, row.verdict.as_str()), (Some(1), "alias"));
    assert_eq!(
        c.endpoint("wss://still.test").await,
        Some((Some(true), Some(T0)))
    );
    assert_eq!(c.log("wss://still.test/x").await, []);

    assert_eq!(asks.asked("none.test"), ["random wss://none.test/"]);
    let unchanged = (
        "alias".into(),
        Some(none),
        Some("live-v1".into()),
        Some(old),
        Some(T0 - DAY),
    );
    assert_eq!(c.decided("wss://none.test/x").await, unchanged);
    assert_eq!(
        c.endpoint("wss://none.test").await,
        Some((Some(true), Some(old)))
    );
    let rows = c.tests("wss://none.test/bb-").await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!((row.step.as_str(), row.catch_all), ("random-path", None));
    assert_eq!(row.verdict, "inconclusive");

    assert_eq!(asks.asked("gone.test"), Vec::<String>::new());

    let own = |p: &str| format!("content wss://apart.test/{p} wss://apart.test");
    let first = asks.asked("apart.test");
    assert_eq!(
        first,
        [
            "random wss://apart.test/".to_owned(),
            own(""),
            own(""),
            own("x"),
            own("x"),
            "attempt wss://apart.test/x".to_owned(),
            own("y"),
        ]
    );
    // `x` is another relay but failed its attempt: an alias until +10 min; `y` has a new decision.
    assert_eq!(
        c.state("wss://apart.test/x").await,
        Some(("alias".into(), Some(apart)))
    );
    let (.., alias_at, recheck) = c.decided("wss://apart.test/y").await;
    assert_eq!((alias_at, recheck), (Some(T0), Some(T0 + MONTH)));

    assert_eq!(
        asks.asked("copied.test"),
        ["content wss://copied.test/copy wss://copied.test"]
    );
    assert_eq!(
        c.relay("wss://copied.test/copy").await.unwrap().0,
        copy,
        "the id stays"
    );
    assert_eq!(
        c.state("wss://copied.test/copy").await,
        Some(("alias".into(), Some(copied)))
    );
    let target = Some(i32::try_from(copied.0).unwrap());
    assert_eq!(
        c.log("wss://copied.test/copy").await,
        [(
            Some("active".into()),
            "alias".into(),
            target,
            "alias-retest".into()
        )]
    );

    c.retest(&tester, T0 + 10 * MIN - 1).await;
    assert_eq!(asks.asked("apart.test"), Vec::<String>::new());
    c.retest(&tester, T0 + 10 * MIN).await;
    assert_eq!(
        asks.asked("apart.test"),
        [own("x"), own("x"), "attempt wss://apart.test/x".to_owned()]
    );
    let (id, decided) = c.relay("wss://apart.test/x").await.unwrap();
    assert_eq!((id, decided.0.as_str(), decided.1), (x, "active", None));
    assert_eq!(
        c.log("wss://apart.test/x").await,
        [(
            Some("alias".into()),
            "active".into(),
            None,
            "alias-retest".into()
        )]
    );
    assert_ne!(x, y);

    // The wait after no result is a day.
    c.retest(&tester, T0 + DAY - 1).await;
    assert_eq!(asks.asked("none.test"), Vec::<String>::new());
    c.retest(&tester, T0 + DAY).await;
    assert_eq!(asks.asked("none.test"), ["random wss://none.test/"]);

    // One version for the two relays that changed sides; the map then equals the registry.
    let later = at(T0 + 8 * DAY);
    assert_eq!(
        canon::daily(c.db.store(), later).await.unwrap(),
        Daily::Reloaded {
            version: 2,
            changes: 2
        }
    );
    assert_eq!(
        canon::daily(c.db.store(), later).await.unwrap(),
        Daily::Equal
    );
    let loaded = canon::loaded(c.db.store()).await.unwrap();
    assert_eq!(loaded.get(&copy.0), Some(&copied.0));
    assert_eq!(loaded.get(&x.0).copied().unwrap_or(x.0), x.0);
}

/// The canonical relay of the relay `id` by the registry of `c` now (docs/spec/data.md#canonical).
async fn counts_for(c: &Census, id: RelayId) -> RelayId {
    let rows = canon::registry(c.db.store()).await.unwrap();
    RelayId(canon::compute(&rows).of(id.0))
}

// Property: each case of the row `alias::pair_rules` of docs/spec/census.md#exit-tests, one host a case, on registry
// rows and recorded answers: what each test asked, and the rows after it. No pass leaves an alias whose target was not
// `active` when it was decided (`Census::validate`, `Census::retest`). Source of truth: that row, and
// docs/spec/census.md#alias-test and #alias-retest; the asks written down by the recorded relays and the rows read with
// SQL.
#[tokio::test]
async fn pair_rules() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let nothing = Vec::<String>::new;
    let attempt = |u: &str| format!("attempt {u}");
    let content = |u: &str, r: &str| format!("content {u} {r}");

    // A `ws` candidate with an `active` twin: the pair test alone.
    let twin = c.put(active("wss://one.test")).await;
    asks.content.put("ws://one.test", same());
    // No pair: another port on either side, another host.
    c.put(active("wss://ports.test:8443")).await;
    c.put(active("wss://tls.test")).await;
    let odd = [
        "ws://ports.test:8080",
        "ws://tls.test:443",
        "ws://alone.test",
    ];
    // A twin that is a candidate, `dormant` or an alias: the path test on the catch-all endpoint.
    let mut roots = HashMap::new();
    for host in ["waits.test", "sleeps.test", "copies.test"] {
        roots.insert(host, c.put(active(&format!("ws://{host}"))).await);
        c.catch_all(&format!("ws://{host}"), true, T0 - DAY).await;
        asks.content.put(&format!("ws://{host}/p"), same());
    }
    c.put(Row {
        state: "dormant",
        ..active("wss://sleeps.test/p")
    })
    .await;
    let root = c.put(active("wss://copies.test")).await;
    c.put(alias_of("wss://copies.test/p", root)).await;
    // Separate and inconclusive go on to the path test.
    for host in ["apart.test", "unsure.test"] {
        roots.insert(host, c.put(active(&format!("ws://{host}"))).await);
        c.put(active(&format!("wss://{host}/p"))).await;
        c.catch_all(&format!("ws://{host}"), true, T0 - DAY).await;
    }
    let both = |first: u16| vec![overlap(first), overlap(first), overlap(10)];
    asks.content.put("ws://apart.test/p", both(4));
    asks.content.put("ws://unsure.test/p", both(7));
    // The root of the `ws` endpoint is a pair alias: a path of it has the `wss` relay as reference.
    let chain = c.put(active("wss://chain.test")).await;
    c.put(Row {
        decided: Some(("live-v1", T0 - DAY, T0 + MONTH)),
        ..alias_of("ws://chain.test", chain)
    })
    .await;
    c.catch_all("ws://chain.test", true, T0 - DAY).await;
    asks.content.put("ws://chain.test/y", same());

    c.candidates(&["ws://one.test", "ws://chain.test/y"]).await;
    c.candidates(&odd).await;
    c.candidates(&[
        "ws://waits.test/p",
        "ws://sleeps.test/p",
        "ws://copies.test/p",
        "ws://apart.test/p",
        "ws://unsure.test/p",
    ])
    .await;
    c.candidates(&["wss://waits.test/p"]).await;
    c.sql(&format!(
        "UPDATE candidate SET next_attempt_at = to_timestamp({}) WHERE url = 'wss://waits.test/p'",
        (T0 + DAY) / 1_000
    ))
    .await;
    c.validate(&tester, T0).await;

    assert_eq!(
        asks.asked("one.test"),
        [
            attempt("ws://one.test"),
            content("ws://one.test", "wss://one.test")
        ]
    );
    assert_eq!(
        c.state("ws://one.test").await,
        Some(("alias".into(), Some(twin)))
    );
    let rows = c.tests("ws://one.test").await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!((row.step.as_str(), row.catch_all), ("content", None));
    assert_eq!(c.endpoint("ws://one.test").await, None);
    for u in odd {
        assert_eq!(asks.asked(url(u).host()), [attempt(u)], "{u}");
        assert_eq!(c.state(u).await, Some(("active".into(), None)), "{u}");
        assert_eq!(c.tests(u).await, [], "{u}");
    }
    for host in ["waits.test", "sleeps.test", "copies.test"] {
        let (p, root) = (format!("ws://{host}/p"), format!("ws://{host}"));
        assert_eq!(asks.asked(host), [attempt(&p), content(&p, &root)]);
        let to = Some(("alias".into(), Some(roots[host])));
        assert_eq!(c.state(&p).await, to, "{host}");
    }
    for (host, verdict) in [("apart.test", "separate"), ("unsure.test", "inconclusive")] {
        let (p, root) = (format!("ws://{host}/p"), format!("ws://{host}"));
        let pair = content(&p, &format!("wss://{host}/p"));
        assert_eq!(
            asks.asked(host),
            [attempt(&p), pair.clone(), pair, content(&p, &root)]
        );
        let to = Some(("alias".into(), Some(roots[host])));
        assert_eq!(c.state(&p).await, to, "{host}");
        let mut verdicts: Vec<_> = c
            .tests(&p)
            .await
            .into_iter()
            .map(|t| (t.catch_all, t.verdict))
            .collect();
        verdicts.sort();
        assert_eq!(
            verdicts,
            [(None, verdict.to_owned()), (Some(1), "alias".to_owned())]
        );
    }
    assert_eq!(
        asks.asked("chain.test"),
        [
            attempt("ws://chain.test/y"),
            content("ws://chain.test/y", "wss://chain.test")
        ]
    );
    assert_eq!(
        c.state("ws://chain.test/y").await,
        Some(("alias".into(), Some(chain)))
    );

    // The re-tests. The rows of the first part are tested already or not due; `other` counts nothing here.
    c.sql(&format!(
        "UPDATE relay SET alias_at = to_timestamp({0}), recheck_at = to_timestamp({1}), alias_method = 'operator'",
        T0 / 1_000,
        (T0 + 90 * DAY) / 1_000
    ))
    .await;
    let day = T0 + DAY;
    let moved = "wss://moves.test";
    let to = c.put(active(moved)).await;
    let from = c.put(active("ws://moves.test")).await;
    let x = c.put(alias_of("ws://moves.test/x", from)).await;
    asks.content.put("ws://moves.test", same());
    asks.content.put("moves.test", same());
    asks.content.put("sleep.test", same());
    asks.content.put("twice.test", same());
    let mut kept = Vec::new();
    for (host, state) in [("sleep.test", "dormant"), ("stop.test", "blocked")] {
        let twin = c
            .put(Row {
                state,
                ..active(&format!("wss://{host}"))
            })
            .await;
        kept.push((c.put(alias_of(&format!("ws://{host}"), twin)).await, twin));
    }
    c.put(alias_of("ws://sleep.test/x", kept[0].0)).await;
    let end = c.put(active("wss://twice.test")).await;
    let middle = c.put(alias_of("wss://twice.test/p", end)).await;
    c.put(alias_of("ws://twice.test/p", middle)).await;
    // Not due by their time, but by a change of the twin, of the relay itself, or with no test yet; and one with none.
    let tested = Some(("live-v1", T0 - DAY, T0 + 20 * DAY));
    for host in [
        "woken.test",
        "back.test",
        "first.test",
        "quiet.test",
        "mine.test",
    ] {
        c.put(active(&format!("wss://{host}"))).await;
        let decided = match host {
            "first.test" => None,
            "mine.test" => Some(("operator", T0 - 31 * DAY, T0 - DAY)),
            _ => tested,
        };
        c.put(Row {
            decided,
            ..active(&format!("ws://{host}"))
        })
        .await;
    }
    let changed = |u: &str| {
        format!(
            "UPDATE relay SET state_at = to_timestamp({}) WHERE url = '{u}'",
            T0 / 1_000
        )
    };
    c.sql(&changed("wss://woken.test")).await;
    c.sql(&changed("ws://back.test")).await;
    for host in [
        "moves", "sleep", "twice", "woken", "back", "first", "quiet", "mine",
    ] {
        for scheme in ["ws", "wss"] {
            c.catch_all(&format!("{scheme}://{host}.test"), false, T0)
                .await;
        }
    }
    c.retest(&tester, day).await;

    let pair = |host: &str| content(&format!("ws://{host}"), &format!("wss://{host}"));
    // The pair test comes first; then the endpoint test of the alias `x`, against the end of the chain.
    assert_eq!(
        asks.asked("moves.test"),
        [
            pair("moves.test"),
            "random ws://moves.test/".to_owned(),
            content("ws://moves.test/", moved),
        ]
    );
    let own = c.decided("ws://moves.test").await;
    assert_eq!(
        (own.0.as_str(), own.1, own.3),
        ("alias", Some(to), Some(day))
    );
    assert_eq!(
        c.state("ws://moves.test/x").await,
        Some(("alias".into(), Some(from)))
    );
    assert_eq!(counts_for(&c, x).await, to);
    // A pair alias with a `dormant` twin: separate with no connection, validated again, the same id.
    // Its path alias is tested against it in the same pass, and stays.
    assert_eq!(
        asks.asked("sleep.test"),
        [
            attempt("ws://sleep.test"),
            "random ws://sleep.test/".to_owned(),
            content("ws://sleep.test/", "ws://sleep.test"),
        ]
    );
    let (id, decided) = c.relay("ws://sleep.test").await.unwrap();
    assert_eq!((id, decided.0.as_str()), (kept[0].0, "active"));
    let rows = c.tests("ws://sleep.test").await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!(
        (row.step.as_str(), row.verdict.as_str()),
        ("none", "separate")
    );
    assert_eq!(
        (row.relay, row.reference, row.n),
        (id.0, kept[0].1.0, (0, 0))
    );
    let under = c.relay("ws://sleep.test/x").await.unwrap().0;
    assert_eq!(counts_for(&c, under).await, id);
    // A `blocked` twin, a twin that is an alias.
    assert_eq!(asks.asked("stop.test"), nothing());
    let alias_of = |u: &'static str| {
        let c = &c;
        async move { c.state(u).await.unwrap() }
    };
    assert_eq!(
        alias_of("ws://stop.test").await,
        ("alias".into(), Some(kept[1].1))
    );
    assert_eq!(
        asks.asked("twice.test"),
        [
            "random wss://twice.test/",
            "content wss://twice.test/ wss://twice.test"
        ]
    );
    assert_eq!(
        alias_of("ws://twice.test/p").await,
        ("alias".into(), Some(middle))
    );
    // What starts a pair test before its time, and what does not.
    for host in ["woken.test", "back.test", "first.test"] {
        assert_eq!(asks.asked(host), [pair(host), pair(host)], "{host}");
    }
    assert_eq!(asks.asked("quiet.test"), nothing());
    assert_eq!(asks.asked("mine.test"), nothing());

    // The endpoint test of the `ws` endpoint a month later leaves the pair alias to its own test.
    c.sql(&format!(
        "UPDATE relay SET recheck_at = to_timestamp({}) WHERE url = 'ws://moves.test'",
        (T0 + 60 * DAY) / 1_000
    ))
    .await;
    c.retest(&tester, day + 31 * DAY).await;
    assert_eq!(
        asks.asked("moves.test")[..2],
        [
            "random ws://moves.test/".to_owned(),
            content("ws://moves.test/", moved)
        ]
    );
    assert_eq!(c.decided("ws://moves.test").await.3, Some(day));
    assert_eq!(c.decided("ws://moves.test/x").await.3, Some(day + 31 * DAY));

    // The documents, once the copy of the registry holds the relays and the map the decisions.
    reconcile::relays(c.db.store()).await.unwrap();
    canon::daily(c.db.store(), at(day + 32 * DAY))
        .await
        .unwrap();
    let reader = c.db.store_as(&c.db.reader().await).await;
    let collect = lookup::Collect {
        runs: true,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: lookup::Relays::Discovered,
    };
    let doc = async |u: &str| {
        lookup::relay(&reader, &url(u), &collect, day + 32 * DAY)
            .await
            .unwrap()
    };
    let one = doc(moved).await;
    assert_eq!(one.aliases, ["ws://moves.test", "ws://moves.test/x"]);
    assert_eq!(one.twin, None);
    let two = doc("wss://woken.test").await;
    assert_eq!(two.aliases, Vec::<String>::new());
    assert_eq!(two.twin.as_deref(), Some("ws://woken.test"));

    // A path verdict whose reference became an alias while the test ran is not written: no attempt counted, and the
    // next pass compares with the new reference.
    let late = day + 40 * DAY;
    let new = c.put(active("wss://race.test")).await;
    let was = c
        .put(Row {
            decided: Some(("live-v1", T0, late + DAY)),
            ..active("ws://race.test")
        })
        .await;
    c.catch_all("ws://race.test", true, late - DAY).await;
    asks.content.put("ws://race.test/y", same());
    *asks.meanwhile.lock().unwrap() = Some((
        "ws://race.test/y".into(),
        format!(
            "UPDATE relay SET state = 'alias', alias_of = {}, alias_method = 'live-v1' WHERE id = {}",
            new.0, was.0
        ),
    ));
    c.candidates(&["ws://race.test/y"]).await;
    c.validate(&tester, late).await;
    assert_eq!(
        asks.asked("race.test"),
        [
            attempt("ws://race.test/y"),
            content("ws://race.test/y", "ws://race.test")
        ]
    );
    assert_eq!(c.relay("ws://race.test/y").await, None);
    assert_eq!(c.tests("ws://race.test/y").await, []);
    assert_eq!(
        c.candidate("ws://race.test/y").await,
        Some((0, Some(T0), "waiting".into()))
    );
    c.validate(&tester, late + 5 * MIN).await;
    assert_eq!(
        c.state("ws://race.test/y").await,
        Some(("alias".into(), Some(new)))
    );
}

/// The census dialer with the URLs of a scheme pair sent to the two listeners of a replay relay: replay has no TLS.
struct Listeners<'a> {
    net: &'a Net<Fixed>,
    of: HashMap<String, RelayUrl>,
}

impl Asks for Listeners<'_> {
    fn dials(&self, _: Network) -> bool {
        true
    }

    async fn attempt(&self, url: &RelayUrl, at_ms: i64) -> Outcome {
        self.net.attempt(&self.of[url.as_str()], at_ms).await
    }

    async fn room(&self, url: &RelayUrl) -> Result<(), Held> {
        self.net.room(&self.of[url.as_str()]).await
    }

    async fn random(&self, url: &RelayUrl) -> Result<Step1, Held> {
        panic!("a pair test has no step 1: {}", url.as_str())
    }

    async fn document(&self, url: &RelayUrl) -> Result<Option<[u8; 32]>, Held> {
        self.net.document(&self.of[url.as_str()]).await
    }

    async fn content(&self, sides: [Side<'_>; 2], until: i64) -> Reply {
        let sides = sides.map(|s| Side {
            url: &self.of[s.url.as_str()],
            relay: s.relay,
        });
        self.net.content(sides, until).await
    }

    fn changed(&self) -> HashSet<u32> {
        self.net.changed()
    }
}

// Property: a `ws` candidate and its `active` `wss` twin on the two listeners of a replay `TwoPorts` relay: one relay on
// both is an alias at step 3, with an empty `catch_all`; other events on the second listener, or an `AUTH` challenge
// there alone, are separate, and the candidate enters as `active`; no case writes an `endpoint` row. Source of truth:
// the row `alias::pair_same_server` of docs/spec/census.md#exit-tests; the rows read with SQL.
#[tokio::test]
async fn pair_same_server() {
    let c = Census::new().await;
    let net = Server::spawn(config(vec![
        Hostile::TwoPorts(Pair::Same),
        Hostile::TwoPorts(Pair::Split),
        Hostile::TwoPorts(Pair::AuthSecond),
    ]))
    .await
    .unwrap();
    let hosts = ["same.test", "split.test", "auth.test"];
    let dialer = c.net(&hosts).await;
    let mut asks = Listeners {
        net: &dialer,
        of: HashMap::new(),
    };
    let mut twins = Vec::new();
    for (i, host) in hosts.into_iter().enumerate() {
        let on = |port: u16| url(&format!("ws://{host}:{port}"));
        let second = net.second_addr(i).unwrap().port();
        asks.of
            .insert(format!("ws://{host}"), on(net.addr(i).port()));
        asks.of.insert(format!("wss://{host}"), on(second));
        twins.push(c.put(active(&format!("wss://{host}"))).await);
    }
    c.candidates(&["ws://same.test", "ws://split.test", "ws://auth.test"])
        .await;
    c.validate(&Tester::new(&asks), T0).await;
    for (i, (host, verdict)) in hosts
        .into_iter()
        .zip(["alias", "separate", "separate"])
        .enumerate()
    {
        let ws = format!("ws://{host}");
        let want = match verdict {
            "alias" => ("alias".to_owned(), Some(twins[i])),
            _ => ("active".to_owned(), None),
        };
        assert_eq!(c.state(&ws).await, Some(want), "{host}");
        let rows = c.tests(&ws).await;
        let [row] = &rows[..] else { panic!("{rows:?}") };
        assert_eq!((row.step.as_str(), row.catch_all), ("content", None));
        assert_eq!((row.verdict.as_str(), row.reference), (verdict, twins[i].0));
        let access = if host == "auth.test" { "auth" } else { "" };
        assert_eq!(row.access.0, "", "{host}");
        assert!(row.access.1.starts_with(access), "{host}: {row:?}");
    }
    let endpoints: i64 =
        c.db.postgres()
            .query_one("SELECT count(*) FROM endpoint", &[])
            .await
            .unwrap()
            .get(0);
    assert_eq!(endpoints, 0);
}

/// Every name is on 127.0.0.1. The second lookup of the comparison of each host, its third in all after the one of its
/// document, ends once 4 sockets are open, all that the address has, or after 500 ms where fewer can be.
struct SecondLate {
    seen: Mutex<HashMap<String, u32>>,
    sockets: Arc<Sockets>,
}

impl Resolve for SecondLate {
    async fn lookup(&self, host: &str) -> Result<Vec<IpAddr>, Dns> {
        let nth = {
            let mut seen = self.seen.lock().unwrap();
            let nth = seen.entry(host.to_owned()).or_default();
            *nth += 1;
            *nth
        };
        if nth > 2 {
            for _ in 0..100 {
                if self.sockets.open.load(Ordering::SeqCst) >= 4 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
    }
}

// Property (race): comparisons of 12 hosts on one address, whose 4 census sockets are fewer than the two of each
// comparison ask for together, all end in one pass, and never more than 4 sockets are open at once. Source of truth:
// docs/spec/census.md#pace, rule 3 (4 sockets of the census per address); the rows read with SQL and the open
// connections in the table of the kernel, read at each upgrade.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn comparisons_share_an_address() {
    let c = Census::new().await;
    let hosts: Vec<String> = (0..12).map(|i| format!("h{i}.test")).collect();
    let sockets = Arc::new(Sockets::default());
    let late = SecondLate {
        seen: Mutex::default(),
        sockets: Arc::clone(&sockets),
    };
    let dialer = c.net_on(late).await;
    let mut paths = Vec::new();
    for host in &hosts {
        let root = format!("ws://{host}:{}", Gate::counted(Unknown::Answer, &sockets).0);
        c.put(active(&root)).await;
        c.catch_all(&root, true, T0 - DAY).await;
        paths.push(format!("{root}/a"));
        c.put(active(&paths[paths.len() - 1])).await;
    }
    let tester = Tester::new(&dialer);
    let pass = c.retest(&tester, T0);
    tokio::time::timeout(Duration::from_secs(60), pass)
        .await
        .expect("the comparisons wait for each other");
    for path in &paths {
        let rows = c.tests(path).await;
        let [row] = &rows[..] else { panic!("{rows:?}") };
        assert_eq!((row.step.as_str(), row.catch_all), ("content", Some(1)));
        assert_eq!((c.decided(path).await.4, row.n), (Some(T0 + MONTH), (0, 0)));
    }
    let most = sockets.most.load(Ordering::SeqCst);
    assert!((2..=4).contains(&most), "{most}");
}

/// `n` events (`notes`) on each relay of `ports`, which share one listener.
async fn on_paths(n: usize, ports: Vec<(At, usize)>) -> Handle {
    let config = Config {
        corpus: notes(n),
        relays: ports.len(),
        ..config(Vec::new())
    };
    Server::spawn_with_paths(config, vec![ports]).await.unwrap()
}

/// The requests that relay `i` of `net` received on a random path, upgrades and `GET`s.
fn random_requests(net: &Handle, i: usize) -> usize {
    let http = net.counters(i).http;
    http.iter().filter(|r| r.path.contains("/bb-")).count()
}

// Property: with fewer than 10 events on a side and equal access answers, a URL is an alias with `step = 'document'`
// when both sides returned the same ids, the random path answered as the URL did, and the three documents have one
// `doc_norm`; each condition alone, when it does not hold, gives inconclusive and an `active` relay, no document
// anywhere included. A second comparison can say so too. With 10 events or more on both sides, and in a pair test, the
// events alone decide, whatever the documents. Source of truth: the three conditions of
// docs/spec/census.md#document-rule and the table of #alias-no-event (`CLOSED` or no event on the three URLs, the same
// 9 ids); the answers built here by hand and the rows read with SQL.
#[tokio::test]
async fn document_rule() {
    const CLOSED: &str = "auth-required";
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let (one, other) = (Some([1; 32]), Some([2; 32]));
    let random = |access: &str, event, doc_norm| Random {
        access: access.to_owned(),
        event,
        doc_norm,
    };
    let both = |access: &str, ids: Range<u16>| {
        vec![Ok(Some([answer(access, ids.clone()), answer(access, ids)]))]
    };
    let sides = |url: Range<u16>, reference: Range<u16>| {
        vec![Ok(Some([answer("", url), answer("", reference)]))]
    };
    let (alias, open) = (("document", "alias"), ("content", "inconclusive"));
    let none = || random("", false, one);
    let some = || random("", true, one);
    // The answers of the random path, the documents of the URL and of the reference, the answers of step 3.
    let cases = [
        (
            random(CLOSED, false, one),
            [one, one],
            both(CLOSED, 0..0),
            alias,
        ),
        (none(), [one, one], both("", 0..0), alias),
        (some(), [one, one], both("", 0..9), alias),
        (
            random(CLOSED, false, one),
            [other, one],
            both(CLOSED, 0..0),
            open,
        ),
        (
            random(CLOSED, false, None),
            [one, one],
            both(CLOSED, 0..0),
            open,
        ),
        (
            random(CLOSED, false, one),
            [None, one],
            both(CLOSED, 0..0),
            open,
        ),
        (
            random(CLOSED, false, one),
            [one, None],
            both(CLOSED, 0..0),
            open,
        ),
        (
            random(CLOSED, false, None),
            [None, None],
            both(CLOSED, 0..0),
            open,
        ),
        (
            random("auth", false, one),
            [one, one],
            both(CLOSED, 0..0),
            open,
        ),
        (some(), [one, one], both("", 0..0), open),
        (none(), [one, one], both("", 0..9), open),
        (some(), [one, one], sides(0..3, 5..8), open),
        (some(), [one, one], sides(0..50, 0..6), open),
        (
            random(CLOSED, false, one),
            [one, one],
            vec![
                Ok(Some([answer(CLOSED, 0..0), answer("", 0..0)])),
                Ok(Some([answer(CLOSED, 0..0), answer(CLOSED, 0..0)])),
            ],
            alias,
        ),
        (some(), [one, one], both("", 0..10), ("content", "alias")),
        (some(), [one, one], vec![overlap(7)], open),
        (
            some(),
            [one, one],
            vec![overlap(4)],
            ("content", "separate"),
        ),
    ];
    let mut candidates = Vec::new();
    for (i, (random, [doc, of_reference], replies, _)) in cases.iter().enumerate() {
        let root = format!("wss://c{i}.test");
        let path = format!("{root}/x");
        c.put(active(&root)).await;
        let step1 = Step1::CatchAll(random.clone());
        asks.random.put(&format!("c{i}.test"), vec![Ok(step1)]);
        asks.documents.put(&path, vec![*doc]);
        asks.documents.put(&root, vec![*of_reference]);
        asks.content.put(&path, replies.clone());
        candidates.push(path);
    }
    let twin = c.put(active("wss://pair.test")).await;
    for u in ["ws://pair.test", "wss://pair.test"] {
        asks.documents.put(u, vec![one]);
    }
    asks.content.put("ws://pair.test", both(CLOSED, 0..0));
    candidates.push("ws://pair.test".to_owned());
    c.candidates(&candidates.iter().map(String::as_str).collect::<Vec<_>>())
        .await;

    c.validate(&tester, T0).await;

    for (i, (.., (step, verdict))) in cases.iter().enumerate() {
        let rows = c.tests(&candidates[i]).await;
        let [row] = &rows[..] else {
            panic!("case {i}: {rows:?}")
        };
        assert_eq!(
            (row.step.as_str(), row.verdict.as_str(), row.catch_all),
            (*step, *verdict, Some(1)),
            "case {i}"
        );
        let state = if *verdict == "alias" {
            "alias"
        } else {
            "active"
        };
        assert_eq!(c.decided(&candidates[i]).await.0, state, "case {i}");
    }
    let rows = c.tests("ws://pair.test").await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!((row.reference, row.catch_all), (twin.0, None));
    assert_eq!((row.step.as_str(), row.verdict.as_str()), open);
    assert!(row.doc_relay.is_some() && row.doc_relay == row.doc_ref);
}

// Property: on an endpoint known as catch-all, on a host of which no test said separate, one `GET` of a candidate that
// gives the document of the random path and of the reference ends its test: an alias of the reference with
// `step = 'one-document'` and no socket; the row has both documents, also when none of the reference is stored and one
// more `GET` asks for it. Each other case takes the full test, and asks for no document of a candidate twice: another
// document, none, a random path with none, a reference with another or none, a step 1 of 31 days ago, one verdict
// separate on the host, by an event of a path or by a path that is refused. The same `GET` tests the alias again after 30 days, and another document then brings its own test. Source of
// truth: docs/spec/census.md#one-document; what the test asked, in order, and the rows read with SQL.
#[tokio::test]
async fn same_document_ends_the_test() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let (one, other) = (Some([1; 32]), Some([2; 32]));
    let step1 = |doc_norm| {
        vec![Ok(Step1::CatchAll(Random {
            access: String::new(),
            event: true,
            doc_norm,
        }))]
    };
    let asked = |host: &str| -> Vec<String> {
        let mut all = asks.asked.lock().unwrap();
        let (of, rest) = std::mem::take(&mut *all)
            .into_iter()
            .partition(|a| a.contains(&format!("//{host}")));
        *all = rest;
        of
    };
    // The host, the document of its random path, of its `/y`, of its root, and whether a `/x` is separate there first.
    let hosts = [
        ("same.test", one, one, one, false),
        ("asked.test", one, one, one, false),
        ("another.test", one, other, one, false),
        ("none.test", one, None, one, false),
        ("silent.test", None, one, one, false),
        ("root.test", one, one, other, false),
        ("bare.test", one, one, None, false),
        ("separate.test", one, one, one, true),
    ];
    let mut roots = HashMap::new();
    for (host, random, of_y, of_root, separate) in hosts {
        let root = format!("wss://{host}");
        let id = c.put(active(&root)).await;
        roots.insert(host, id);
        match of_root {
            Some(doc) if host != "asked.test" => c.stored_document(id, doc).await,
            found => asks.documents.put(&root, vec![found]),
        }
        asks.random.put(host, step1(random));
        for path in ["/x", "/y"] {
            let own = if separate { overlap(4) } else { overlap(10) };
            asks.content.put(&format!("{root}{path}"), vec![own]);
        }
        asks.documents.put(&format!("{root}/x"), vec![one]);
        asks.documents.put(&format!("{root}/y"), vec![of_y]);
    }
    let all = |path: &str| -> Vec<String> {
        let urls = hosts.iter().map(|(host, ..)| format!("wss://{host}{path}"));
        urls.collect()
    };
    let first = all("/x");
    c.candidates(&first.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    c.validate(&tester, T0).await;
    for (host, ..) in hosts {
        let asked = asked(host);
        assert!(asked[0].starts_with("attempt"), "{asked:?}: not known yet");
    }

    let second = all("/y");
    c.candidates(&second.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    c.validate(&tester, T0 + HOUR).await;
    for (host, _, of_y, _, separate) in hosts {
        let y = format!("wss://{host}/y");
        let rows = c.tests(&y).await;
        let [row] = &rows[..] else {
            panic!("{host}: {rows:?}")
        };
        let state = c.state(&y).await.unwrap();
        let asked = asked(host);
        if ["same.test", "asked.test"].contains(&host) {
            let mut wanted = vec![format!("document {y}")];
            if host == "asked.test" {
                wanted.push(format!("document wss://{host}"));
            }
            assert_eq!(asked, wanted);
            assert_eq!(state, ("alias".into(), Some(roots[host])));
            assert_eq!(
                (row.step.as_str(), row.verdict.as_str()),
                ("one-document", "alias")
            );
            assert_eq!((row.catch_all, row.n), (Some(1), (0, 0)));
            assert_eq!(row.doc_relay.as_deref(), Some(&*"01".repeat(32)));
            assert_eq!(row.doc_ref, row.doc_relay);
            continue;
        }
        assert_eq!(row.step, "content", "{host}");
        let documents = asked.iter().filter(|a| **a == format!("document {y}"));
        assert_eq!(documents.count(), 1, "{host}: {asked:?}");
        assert!(asked.contains(&format!("attempt {y}")), "{host}: {asked:?}");
        let alias = (!separate).then_some(roots[host]);
        assert_eq!(state.1, alias, "{host}: {of_y:?}");
    }

    // 30 days later the endpoint test comes first, then each alias at its own time.
    let later = T0 + HOUR + MONTH;
    asks.content.put("same.test", same());
    c.retest(&tester, later).await;
    let [x, y] = ["wss://same.test/x", "wss://same.test/y"];
    let of_host = asked("same.test");
    for path in [x, y] {
        let of: Vec<_> = of_host.iter().filter(|a| a.contains(path)).collect();
        assert_eq!(of, [&format!("document {path}")]);
        let rows = c.tests(path).await;
        assert_eq!(rows.last().unwrap().step, "one-document");
        let decided = c.decided(path).await;
        assert_eq!(
            (decided.1, decided.4),
            (Some(roots["same.test"]), Some(later + MONTH))
        );
    }
    asks.documents.put(y, vec![other]);
    asks.content.put(y, vec![overlap(4)]);
    c.retest(&tester, later + MONTH).await;
    let of_host = asked("same.test");
    let content = format!("content {y} wss://same.test");
    assert!(of_host.contains(&content), "{of_host:?}");
    assert_eq!(c.state(y).await, Some(("active".into(), None)));
    assert_eq!(c.state(x).await.unwrap().0, "alias");

    // A step 1 of 31 days ago says nothing of today, and one that a refused path answers is a verdict separate.
    let old = c.put(active("wss://old.test")).await;
    for (host, known) in [("old.test", T0), ("part.test", T0 + 2 * MONTH)] {
        let root = format!("wss://{host}");
        let id = match host {
            "old.test" => old,
            _ => c.put(active(&root)).await,
        };
        c.stored_document(id, [1; 32]).await;
        c.catch_all(&root, true, known).await;
        let doc = "UPDATE endpoint SET random_doc_norm = decode(repeat('01', 32), 'hex')";
        c.sql(doc).await;
        asks.documents.put(&format!("{root}/y"), vec![one]);
        asks.content.put(&format!("{root}/y"), same());
    }
    asks.random.put("part.test", vec![Ok(Step1::ByPath)]);
    c.candidates(&["wss://part.test/a/b"]).await;
    let now = later + MONTH + HOUR;
    c.validate(&tester, now).await;
    asked("part.test");
    c.candidates(&["wss://old.test/y", "wss://part.test/y"])
        .await;
    c.validate(&tester, now + HOUR).await;
    for host in ["old.test", "part.test"] {
        let of_host = asked(host);
        let attempt = format!("attempt wss://{host}/y");
        assert!(of_host.contains(&attempt), "{of_host:?}");
    }
    assert_eq!(c.state("wss://old.test/y").await.unwrap().1, Some(old));
}

// Property: the candidate of a catch-all replay relay that gives the document of the random path costs the relay one
// `GET` and no upgrade, and one `GET` of the reference while no document of that is stored. Source of truth: docs/spec/census.md#one-document; the requests that the replay relay counted.
#[tokio::test]
async fn same_document_is_one_connection() {
    let c = Census::new().await;
    let net = on_paths(60, vec![(At::Default, 0)]).await;
    net.set_nip11(0, Some(serde_json::json!({"name": "one"})));
    let root = format!("ws://one.test:{}", net.addr(0).port());
    let dialer = c.net(&["one.test"]).await;
    let tester = Tester::new(&dialer);
    let of = c.put(active(&root)).await;
    let [x, y] = ["x", "y"].map(|p| format!("{root}/{p}"));
    c.candidates(&[&x]).await;
    c.validate(&tester, T0).await;
    let before = net.counters(0);
    c.candidates(&[&y]).await;
    c.validate(&tester, T0 + HOUR).await;
    assert_eq!(c.state(&y).await, Some(("alias".into(), Some(of))));
    let counters = net.counters(0);
    assert_eq!(counters.upgrades.len(), before.upgrades.len());
    let asked: Vec<&str> = counters.http[before.http.len()..]
        .iter()
        .map(|r| r.path.as_str())
        .collect();
    assert_eq!(asked, ["/y", "/"]);
}

// Property: on a server whose root and made-up paths are one relay and whose `/inbox` is another, `/inbox` is the first
// address that the registry knows, so it is the reference. Neither a made-up path nor the root is an alias of it, though
// each gives the document of the random path: the events decide, and a made-up path that comes after the root is an
// alias of the root. Source of truth: docs/spec/census.md#one-document ("and the reference gives it too"); what the test
// asked, and the rows read with SQL.
#[tokio::test]
async fn the_reference_gives_the_document_too() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let inbox = c.put(active("wss://two.test/inbox")).await;
    c.stored_document(inbox, [2; 32]).await;
    c.catch_all("wss://two.test", true, T0 - DAY).await;
    c.sql("UPDATE endpoint SET random_doc_norm = decode(repeat('01', 32), 'hex')")
        .await;
    let [early, root, late] = ["/xray", "", "/yankee"].map(|p| format!("wss://two.test{p}"));
    for (url, tenths) in [(&early, 4), (&root, 4), (&late, 10)] {
        asks.documents.put(url, vec![Some([1; 32])]);
        asks.content.put(url, vec![overlap(tenths)]);
    }
    for (hour, url) in [&early, &root, &late].into_iter().enumerate() {
        c.candidates(&[url]).await;
        c.validate(&tester, T0 + i64::try_from(hour).unwrap() * HOUR)
            .await;
    }
    let of_root = c.relay(&root).await.unwrap().0;
    let relay = Some(("active".to_owned(), None));
    assert_eq!(c.state(&early).await, relay);
    assert_eq!(c.state(&root).await, relay);
    assert_eq!(
        c.state(&late).await,
        Some(("alias".to_owned(), Some(of_root)))
    );
    let asked = asks.asked("two.test");
    for (url, reference) in [
        (&early, "wss://two.test/inbox"),
        (&root, "wss://two.test/inbox"),
        (&late, "wss://two.test"),
    ] {
        let content = format!("content {url} {reference}");
        assert!(asked.contains(&content), "{asked:?}");
    }
}

/// The verdict of a version that asked no document of the reference: `path` an alias of `of` by the document `[1; 32]`
/// of the random path.
fn with_no_proof(path: &str, of: RelayId) -> AliasTest {
    AliasTest {
        relay: None,
        url: url(path),
        reference: of,
        at_ms: T0 - DAY,
        step: Step::OneDocument,
        catch_all: Some(true),
        doc_norms: [Some([1; 32]), None],
        events: [0, 0],
        overlap: 0.0,
        access: [String::new(), String::new()],
        verdict: Verdict::Alias,
    }
}

// Property: an alias by the document of a random path, whose target never gave that document, is tested again in the
// first passes of a census, long before its time, and neither a stop nor a held test loses one or asks one twice. On each
// host the root, another relay than its target `/inbox`, is `active` again, and its paths, asked after it, are aliases of
// the root. `two.test` does it in one pass, and `/inbox`, no reference any more, gets its own test there. On `cut.test`
// the test of `/y` is held, and the census that starts after it asks `/y` alone. On `held.test` the root gives no answer:
// its paths wait, and it is asked again a day later, also after the restart, not before. What a person decided stays, with
// no test, and so does an alias whose target gave the document in a check, in an endpoint test or in the test of the
// alias. Source of truth: docs/spec/census.md#alias-retest; the rows as the earlier version wrote them, what the tests
// asked, in order, and the states read with SQL.
#[tokio::test]
async fn an_alias_with_no_proof_is_tested_again() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let decided = |by| Some((by, T0 - DAY, T0 + 29 * DAY));
    let mut ids = HashMap::new();
    for host in ["two.test", "cut.test", "held.test", "user.test"] {
        let [inbox, root, x, y] = ["/inbox", "", "/x", "/y"].map(|p| format!("wss://{host}{p}"));
        let of = Row {
            decided: decided("live-v1").filter(|_| host != "two.test"),
            ..active(&inbox)
        };
        let of = c.put(of).await;
        c.stored_document(of, [2; 32]).await;
        ids.insert(inbox.clone(), of);
        let by = if host == "user.test" {
            "operator"
        } else {
            "live-v1"
        };
        for path in [&x, &y, &root] {
            let alias = Row {
                decided: decided(by),
                ..alias_of(path, of)
            };
            ids.insert(path.clone(), c.put(alias).await);
            asks.documents.put(path, vec![Some([1; 32])]);
            asks.content.put(path, same());
        }
        asks.content.put(&root, vec![overlap(4)]);
        c.catch_all(&root, true, T0 - DAY).await;
        let rows = [&x, &y, &root].map(|path| with_no_proof(path, of));
        c.lock.alias_tests(&rows).await.unwrap();
        if host == "two.test" {
            c.round_end().await;
        }
    }
    asks.content
        .put("wss://held.test", vec![Ok(None), overlap(4)]);
    let held = Err(Held::Later(at(T0 + MIN)));
    asks.content
        .put("wss://cut.test/y", vec![held, overlap(10)]);
    // The target gave the document in a check, in the endpoint test, and in the test of the alias.
    for host in ["check.test", "random.test", "row.test"] {
        let root = format!("wss://{host}");
        let of = c.put(active(&root)).await;
        let path = format!("{root}/x");
        let alias = Row {
            decided: decided("live-v1"),
            ..alias_of(&path, of)
        };
        c.put(alias).await;
        c.catch_all(&root, true, T0 - DAY).await;
        let mut rows = vec![with_no_proof(&path, of)];
        let both = [Some([1; 32]); 2];
        match host {
            "check.test" => c.stored_document(of, [1; 32]).await,
            "random.test" => rows.push(AliasTest {
                step: Step::Document,
                doc_norms: both,
                ..with_no_proof(&format!("{root}/bb-0"), of)
            }),
            _ => rows[0].doc_norms = both,
        }
        c.lock.alias_tests(&rows).await.unwrap();
    }
    c.sql("UPDATE endpoint SET random_doc_norm = decode(repeat('01', 32), 'hex')")
        .await;
    let of_root = |host: &str| {
        let content = format!("content wss://{host} wss://{host}/inbox");
        vec![content.clone(), content, format!("attempt wss://{host}")]
    };
    let of_path = |host: &str, path: &str| format!("content wss://{host}{path} wss://{host}");
    let relay = async |host: &str| {
        let state = c.state(&format!("wss://{host}")).await;
        assert_eq!(state, Some(("active".to_owned(), None)), "{host}");
    };
    let alias = async |host: &str, path: &str, of: &str| {
        let state = c.state(&format!("wss://{host}{path}")).await;
        let of = ids[&format!("wss://{host}{of}")];
        assert_eq!(state, Some(("alias".to_owned(), Some(of))), "{host}{path}");
    };

    c.retest(&Tester::new(&asks), T0).await;
    let mut two = of_root("two.test");
    two.extend(["/inbox", "/inbox", "/x", "/y"].map(|p| of_path("two.test", p)));
    assert_eq!(asks.asked("two.test"), two);
    let mut cut = of_root("cut.test");
    cut.extend(["/x", "/y"].map(|p| of_path("cut.test", p)));
    assert_eq!(asks.asked("cut.test"), cut);
    assert_eq!(asks.asked("held.test"), of_root("held.test")[..1]);
    relay("cut.test").await;
    alias("cut.test", "/y", "/inbox").await;
    for path in ["", "/x", "/y"] {
        alias("held.test", path, "/inbox").await;
    }

    let tester = Tester::new(&asks);
    c.retest(&tester, T0 + HOUR).await;
    assert_eq!(asks.asked("cut.test"), [of_path("cut.test", "/y")]);
    for host in ["two.test", "held.test"] {
        assert_eq!(asks.asked(host), Vec::<String>::new(), "{host}");
    }
    c.retest(&tester, T0 + DAY).await;
    let mut held = of_root("held.test");
    held.extend(["/x", "/y"].map(|p| of_path("held.test", p)));
    assert_eq!(asks.asked("held.test"), held);
    for host in ["two.test", "cut.test", "held.test"] {
        relay(host).await;
        for path in ["/x", "/y"] {
            alias(host, path, "").await;
        }
    }

    c.round_end().await;
    c.retest(&Tester::new(&asks), T0 + DAY + HOUR).await;
    // With the documents, of every host and every pass.
    assert_eq!(*asks.asked.lock().unwrap(), Vec::<String>::new());
    for path in ["", "/x", "/y"] {
        alias("user.test", path, "/inbox").await;
    }
}

// Property: the endpoint test uses the rule too, where the tested URL is the random path, so its answer in step 1, an
// event newer than the window of step 3, does not count against it; then its aliases are asked for their document alone.
// An alias that gets its own test is asked for its document: the one stored from the time when it was a relay says
// nothing of it now. Source of truth: docs/spec/census.md#document-rule ("In an endpoint test the tested URL is the
// random path of that test") and #alias-row (an alias has no checks); the rows read with SQL.
#[tokio::test]
async fn document_rule_of_a_retest() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let (now, before) = ([1; 32], [2; 32]);
    let step1 = |event| {
        vec![Ok(Step1::CatchAll(Random {
            access: String::new(),
            event,
            doc_norm: Some(now),
        }))]
    };
    let nothing = || Ok(Some([answer("", 0..0), answer("", 0..0)]));

    let still = c.put(active("wss://still.test")).await;
    c.stored_document(still, now).await;
    c.put(alias_of("wss://still.test/x", still)).await;
    asks.random.put("still.test", step1(true));
    asks.documents.put("wss://still.test/x", vec![Some(now)]);
    asks.content.put("still.test", vec![nothing()]);

    let own = c.put(active("wss://own.test")).await;
    c.stored_document(own, now).await;
    let x = c.put(alias_of("wss://own.test/x", own)).await;
    c.stored_document(x, before).await;
    asks.random.put("own.test", step1(false));
    asks.content.put(
        "own.test",
        vec![Ok(Some([answer("", 0..3), answer("", 5..8)]))],
    );
    asks.documents.put("wss://own.test/x", vec![Some(now)]);
    asks.content.put("wss://own.test/x", vec![nothing()]);

    c.retest(&tester, T0).await;

    let moved = |of| {
        (
            "alias".into(),
            Some(of),
            Some("live-v1".into()),
            Some(T0),
            Some(T0 + MONTH),
        )
    };
    let step = |rows: Vec<Test>| {
        let [row] = &rows[..] else { panic!("{rows:?}") };
        (row.step.clone(), row.verdict.clone())
    };
    let by_document = ("document".to_owned(), "alias".to_owned());
    assert_eq!(c.decided("wss://still.test/x").await, moved(still));
    assert_eq!(step(c.tests("wss://still.test/bb-").await), by_document);
    let alone = ("one-document".to_owned(), "alias".to_owned());
    assert_eq!(step(c.tests("wss://still.test/x").await), alone);
    assert_eq!(
        step(c.tests("wss://own.test/bb-").await),
        ("content".to_owned(), "inconclusive".to_owned())
    );
    assert_eq!(step(c.tests("wss://own.test/x").await), by_document);
    assert_eq!(c.decided("wss://own.test/x").await, moved(own));
}

// Property: the rows of the tests of a round are one insert into ClickHouse, however many tests its passes made: here two
// for each of 12 hosts, an endpoint test and the own test of the alias, and that of a candidate. The registry says each
// verdict before the round ends, at the time that the row of its test has. A round with no test inserts nothing. The
// run reads the relays with separate paths once for all its passes. Source of truth: docs/spec/census.md#alias-journal
// and #one-document; `system.query_log` as the admin user, and the rows of both engines.
#[tokio::test]
async fn the_tests_of_a_round_are_one_insert() {
    const HOSTS: usize = 12;
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let mut aliases = Vec::new();
    for n in 0..HOSTS {
        let of = c.put(active(&format!("wss://h{n}.test"))).await;
        let url = format!("wss://h{n}.test/x");
        c.put(alias_of(&url, of)).await;
        aliases.push(url);
    }
    let seen = async |what: &str, n: usize| -> Vec<u64> {
        let sql = format!(
            "SELECT written_rows FROM system.query_log WHERE current_database = ? AND type != 'QueryStart' AND {what} \
             ORDER BY event_time_microseconds"
        );
        c.db.query_log(&sql, n).await
    };
    let inserts = "query_kind = 'Insert' AND query LIKE '%alias_tests%'";
    let reads = "query LIKE 'SELECT DISTINCT reference FROM alias_tests%'";

    c.retest(&tester, T0).await;
    c.candidates(&["wss://h0.test/y"]).await;
    c.validate(&tester, T0 + 1_000).await;
    aliases.push("wss://h0.test/y".to_owned());
    for url in &aliases {
        assert_eq!(c.state(url).await.unwrap().0, "active", "{url}");
    }
    c.round_end().await;
    c.round_end().await;
    assert_eq!(seen(inserts, 1).await, [25]);

    for (n, url) in aliases.iter().enumerate() {
        let of_url = c.tests(url).await;
        let verdicts: Vec<&str> = of_url.iter().map(|t| t.verdict.as_str()).collect();
        assert_eq!(verdicts, ["separate"], "{url}");
        assert_eq!(of_url[0].at, T0 + if n == HOSTS { 1_000 } else { 0 });
        let logged: SystemTime =
            c.db.postgres()
                .query_one(
                    "SELECT max(l.at) FROM relay_state_log l JOIN relay r ON r.id = l.relay WHERE r.url = $1",
                    &[url],
                )
                .await
                .unwrap()
                .get(0);
        assert_eq!(logged, at(of_url[0].at), "{url}");
    }
    for n in 0..HOSTS {
        let of_root = c.tests(&format!("wss://h{n}.test/bb-")).await;
        assert_eq!(of_root.len(), 1);
    }
    c.retest(&tester, T0 + 2_000).await;
    assert_eq!(seen(reads, 1).await, [0]);
    assert_eq!(seen(inserts, 1).await.len(), 1);
}

// Property: a census that is stopped before its round ends keeps what its tests said: the next run knows that a test of the
// host said separate, before any row of it is in ClickHouse, so a candidate there, whose document would say alias
// alone, gets its full test; and the round of the next run sends the rows of both. Source of truth:
// docs/spec/census.md#one-document ("no test of this host ever said separate") and #alias-journal; the rows read with SQL.
#[tokio::test]
async fn a_verdict_before_the_round_ends_counts_after_a_stop() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let one = Some([1; 32]);
    let root = c.put(active("wss://stop.test")).await;
    c.stored_document(root, [1; 32]).await;
    c.put(alias_of("wss://stop.test/x", root)).await;
    c.catch_all("wss://stop.test", true, T0 - DAY).await;
    c.sql("UPDATE endpoint SET random_doc_norm = decode(repeat('01', 32), 'hex')")
        .await;
    c.retest(&Tester::new(&asks), T0).await;
    assert_eq!(c.state("wss://stop.test/x").await.unwrap().0, "active");
    let stored = async || -> u64 {
        let rows = c.db.clickhouse().query("SELECT count() FROM alias_tests");
        rows.fetch_one().await.unwrap()
    };
    assert_eq!(stored().await, 0);

    asks.documents.put("wss://stop.test/y", vec![one]);
    asks.content.put("wss://stop.test/y", same());
    c.candidates(&["wss://stop.test/y"]).await;
    c.validate(&Tester::new(&asks), T0 + 1_000).await;
    assert_eq!(stored().await, 0);
    assert_eq!(c.tests("wss://stop.test/y").await[0].step, "content");
    assert_eq!(c.tests("wss://stop.test/x").await[0].verdict, "separate");
}

// Property: a verdict separate of this pass counts for the next alias of its host, whose document would say alias alone:
// it gets its full test, with a comparison. On `two.test` it is the verdict of an alias: `/x`, asked first by its older
// test, has another document and other events. On `part.test` it is that of the endpoint test of the root: `/x` is an
// alias by its own test, so `/a/y`, below another parent path, has only that verdict against its document. Source of
// truth: docs/spec/census.md#one-document ("no test of this host ever said separate"); the rows read with SQL.
#[tokio::test]
async fn a_verdict_of_the_pass_counts_in_it() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let one = Some([1; 32]);
    let root = c.put(active("wss://two.test")).await;
    c.stored_document(root, [1; 32]).await;
    for (path, of_path, days) in [("/x", None, 2), ("/y", one, 1)] {
        let url = format!("wss://two.test{path}");
        c.put(Row {
            decided: Some(("live-v1", T0 - 31 * DAY, T0 - days * DAY)),
            ..alias_of(&url, root)
        })
        .await;
        asks.documents.put(&url, vec![of_path]);
    }
    c.catch_all("wss://two.test", true, T0 - DAY).await;
    c.sql("UPDATE endpoint SET random_doc_norm = decode(repeat('01', 32), 'hex')")
        .await;
    asks.content.put("wss://two.test/y", same());

    let root = c.put(active("wss://part.test")).await;
    c.stored_document(root, [1; 32]).await;
    c.put(alias_of("wss://part.test/x", root)).await;
    c.put(alias_of("wss://part.test/a/y", root)).await;
    c.sql(
        "INSERT INTO endpoint (host, scheme, port, parent, catch_all, catch_all_at, random_access, random_event, \
           random_doc_norm) \
         SELECT h.id, e.scheme, e.port, '/a', e.catch_all, e.catch_all_at, e.random_access, e.random_event, \
           e.random_doc_norm FROM endpoint e, host h WHERE h.name = 'part.test'",
    )
    .await;
    asks.content.put("wss://part.test/x", same());
    asks.documents.put("wss://part.test/a/y", vec![one]);
    asks.content.put("wss://part.test/a/y", same());

    c.retest(&tester, T0).await;

    let step = async |url: &str| -> Vec<(String, String)> {
        let rows = c.tests(url).await.into_iter();
        rows.map(|t| (t.step, t.verdict)).collect()
    };
    let content = |verdict: &str| vec![("content".to_owned(), verdict.to_owned())];
    assert_eq!(step("wss://two.test/x").await, content("separate"));
    assert_eq!(step("wss://two.test/y").await, content("alias"));
    let of_random = step("wss://part.test/bb-").await;
    assert_eq!(of_random, content("separate"));
    assert_eq!(step("wss://part.test/x").await, content("alias"));
    assert_eq!(step("wss://part.test/a/y").await, content("alias"));
}

// Property: a verdict separate whose commit fails counts for its host in the same run, and leaves no row of its test: the
// next candidate there, with the document of the random path, is not an alias by that document alone. Source of truth:
// docs/spec/census.md#one-document and #alias-row; neither `alias_tests` nor `relay` holds a row of the first one.
#[tokio::test]
async fn a_verdict_with_no_commit_counts() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let root = c.put(active("wss://cut.test")).await;
    c.stored_document(root, [1; 32]).await;
    c.catch_all("wss://cut.test", true, T0 - DAY).await;
    c.sql(
        "UPDATE endpoint SET random_doc_norm = decode(repeat('01', 32), 'hex'); \
         CREATE FUNCTION cut() RETURNS trigger LANGUAGE plpgsql AS \
           $$ BEGIN RAISE EXCEPTION 'no commit of %', NEW.url; END $$; \
         CREATE CONSTRAINT TRIGGER cut AFTER INSERT ON relay DEFERRABLE INITIALLY DEFERRED \
           FOR EACH ROW WHEN (NEW.url LIKE '%/x') EXECUTE FUNCTION cut()",
    )
    .await;
    asks.documents.put("wss://cut.test/y", vec![Some([1; 32])]);
    asks.content.put("wss://cut.test/y", same());

    c.candidates(&["wss://cut.test/x"]).await;
    c.clock.set(T0);
    let cut = validate::pass(&tester, &c.store, &c.lock, &c.clock).await;
    assert!(cut.is_err());
    assert_eq!(c.tests("wss://cut.test/x").await, []);
    assert_eq!(c.state("wss://cut.test/x").await, None);

    c.sql("DELETE FROM candidate WHERE url = 'wss://cut.test/x'")
        .await;
    c.candidates(&["wss://cut.test/y"]).await;
    c.validate(&tester, T0 + 1_000).await;
    assert_eq!(c.tests("wss://cut.test/y").await[0].step, "content");
}

// Property: on a host of the haven form with fewer than 10 events, `/x` and `/inbox/x`, which reach the relay of the
// root, are aliases of the root by the document rule, each with one version of the relay map; `/inbox`, which gives
// another document and the same events, is an `active` relay with an inconclusive test. Each `REQ` of a comparison to
// the root is in its day counters; a candidate has none. Source of truth: docs/spec/census.md#document-rule ("Why":
// haven gives another document on each real path), #one-document and docs/spec/code.md#replay-paths;
// docs/spec/collect.md#limits (the refusal measure); the rows read with SQL and the `REQ`s that the replay relays counted.
#[tokio::test]
async fn document_rule_replay() {
    let c = Census::new().await;
    let net = on_paths(6, vec![(At::Default, 0), (At::Exact("/inbox".into()), 1)]).await;
    net.set_nip11(0, Some(serde_json::json!({"name": "outbox"})));
    net.set_nip11(1, Some(serde_json::json!({"name": "inbox"})));
    let root = format!("ws://haven.test:{}", net.addr(0).port());
    let dialer = c.net(&["haven.test"]).await;
    let tester = Tester::new(&dialer);
    let of = c.put(active(&root)).await;
    assert!(matches!(
        canon::daily(c.db.store(), at(T0 - DAY)).await.unwrap(),
        Daily::Reloaded { version: 1, .. } | Daily::Equal
    ));
    let paths = ["/x", "/inbox", "/inbox/x"].map(|p| format!("{root}{p}"));
    c.candidates(&paths.each_ref().map(String::as_str)).await;
    // One test an hour has its room on the host (docs/spec/census.md#alias-retest).
    c.validate(&tester, T0).await;
    dialer.write_asks().await;
    // A comparison sends one `REQ` with `until` to each of its two sides, and only the root is in the registry.
    let of_comparisons: usize = (0..2)
        .flat_map(|i| net.counters(i).reqs)
        .filter(|r| r.filters.iter().any(|f| f.until.is_some()))
        .count();
    let requests: i32 =
        c.db.postgres()
            .query_one(
                "SELECT requests_day FROM relay_status WHERE relay = $1",
                &[&of.0.cast_signed()],
            )
            .await
            .unwrap()
            .get(0);
    assert!(of_comparisons > 0);
    assert_eq!(2 * usize::try_from(requests).unwrap(), of_comparisons);
    for hour in 1..4 {
        c.validate(&tester, T0 + hour * HOUR).await;
    }

    let [x, inbox, below] = &paths;
    // `/inbox` goes first and makes step 1 at the root, so the document of `/x` ends its test.
    for (path, state, step, verdict, n) in [
        (x, "alias", "one-document", "alias", (0, 0)),
        (inbox, "active", "content", "inconclusive", (6, 6)),
        (below, "alias", "document", "alias", (6, 6)),
    ] {
        let target = (state == "alias").then_some(of);
        assert_eq!(c.state(path).await, Some((state.into(), target)), "{path}");
        let rows = c.tests(path).await;
        let [row] = &rows[..] else {
            panic!("{path}: {rows:?}")
        };
        assert_eq!(
            (row.step.as_str(), row.verdict.as_str(), row.n),
            (step, verdict, n),
            "{path}"
        );
        assert_eq!(row.doc_relay == row.doc_ref, state == "alias", "{path}");
    }

    let later = at(T0 + 8 * DAY);
    assert!(matches!(
        canon::daily(c.db.store(), later).await.unwrap(),
        Daily::Reloaded { changes: 2, .. }
    ));
    assert_eq!(
        canon::daily(c.db.store(), later).await.unwrap(),
        Daily::Equal
    );
    for path in [x, below] {
        let id = c.relay(path).await.unwrap().0;
        let versions: Vec<u32> =
            c.db.clickhouse()
                .query("SELECT canonical FROM relay_canon WHERE relay = ? ORDER BY version")
                .bind(id.0)
                .fetch_all()
                .await
                .unwrap();
        assert_eq!(versions, [of.0], "{path}");
    }
}

// Property: on a host that answers 404 at the root and one relay on every path below `/relay`, step 1 of `/relay/x` runs
// below `/relay` and makes it an alias of `/relay`; the row of `/relay` has what the random path answered, and the
// endpoint test at the root adds the row of the root, which routes by path. A second candidate there makes no
// connection and no `GET` of a random path. Source of truth: docs/spec/census.md#alias-test ("Why step 1 runs in the
// parent path") and #alias-row ("A cached step 1 is step 1"); the rows read with SQL and the requests that the replay
// relay counted.
#[tokio::test]
async fn parent_path() {
    let c = Census::new().await;
    let net = on_paths(60, vec![(At::Below("/relay".into()), 0)]).await;
    net.set_nip11(0, Some(serde_json::json!({"name": "below"})));
    let host = format!("ws://below.test:{}", net.addr(0).port());
    let relay = format!("{host}/relay");
    let dialer = c.net(&["below.test"]).await;
    let tester = Tester::new(&dialer);
    let of = c.put(active(&relay)).await;
    let [x, y] = ["x", "y"].map(|p| format!("{relay}/{p}"));

    c.candidates(&[&x]).await;
    c.validate(&tester, T0).await;
    let alias = Some(("alias".to_owned(), Some(of)));
    assert_eq!(c.state(&x).await, alias);
    let doc = c.tests(&x).await[0].doc_ref.clone();
    assert!(doc.is_some());
    let step1 = Some((Some(true), Some(T0), Some(String::new()), Some(true), doc));
    assert_eq!(c.step1(&host, "/relay").await, step1);
    assert_eq!(c.step1(&host, "").await, None);
    assert_eq!(random_requests(&net, 0), 2, "the upgrade and the GET");

    c.retest(&tester, T0 + HOUR).await;
    let by_path = Some((Some(false), Some(T0 + HOUR), None, None, None));
    assert_eq!(c.step1(&host, "").await, by_path);
    assert_eq!(c.step1(&host, "/relay").await, step1);

    c.candidates(&[&y]).await;
    c.validate(&tester, T0 + 2 * HOUR).await;
    assert_eq!(c.state(&y).await, alias);
    assert_eq!(random_requests(&net, 0), 2, "a cached step 1");
}

// Property: the endpoint test below `/relay` keeps its aliases with one test and moves their times; when the host then
// answers 404 to a path below `/relay` that it does not know, each alias there gets its own test: `/relay/x`, now a real
// path with a document of its own, is validated again and becomes `active` with its id, and `/relay/y`, which gets the 404
// itself, gave no answer to compare, so it stays an alias. Source of truth: docs/spec/census.md#alias-retest; the rows
// read with SQL.
#[tokio::test]
async fn retest_parent_path() {
    let c = Census::new().await;
    let net = on_paths(
        6,
        vec![
            (At::Exact("/relay".into()), 0),
            (At::Below("/relay".into()), 1),
            (At::Exact("/relay/x".into()), 2),
        ],
    )
    .await;
    for i in 0..3 {
        net.set_nip11(i, Some(serde_json::json!({"name": "below"})));
    }
    let relay = format!("ws://below.test:{}/relay", net.addr(0).port());
    let [x, y] = ["x", "y"].map(|p| format!("{relay}/{p}"));
    let dialer = c.net(&["below.test"]).await;
    let tester = Tester::new(&dialer);
    let of = c.put(active(&relay)).await;
    let id = c.put(alias_of(&x, of)).await;
    c.put(alias_of(&y, of)).await;

    c.retest(&tester, T0).await;
    let random = format!("{relay}/bb-");
    let kept = |time| {
        (
            "alias".to_owned(),
            Some(of),
            Some("live-v1".to_owned()),
            Some(time),
            Some(time + MONTH),
        )
    };
    for path in [&x, &y] {
        assert_eq!(c.decided(path).await, kept(T0), "{path}");
        assert_eq!(c.tests(path).await, [], "{path}");
    }
    let rows = c.tests(&random).await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!(
        (row.step.as_str(), row.verdict.as_str()),
        ("document", "alias")
    );

    let not_found = Hostile::Refuse(Refusal::Upgrade {
        status: 404,
        retry_after_s: None,
        headers: Vec::new(),
    });
    net.set_hostile(1, Some(not_found)).unwrap();
    net.set_nip11(2, Some(serde_json::json!({"name": "a relay of its own"})));
    // The own tests of the two aliases need an hour of room each.
    for hour in 0..3 {
        c.retest(&tester, T0 + MONTH + hour * HOUR).await;
    }

    assert_eq!(
        c.step1(&relay, "/relay").await.unwrap().0,
        Some(false),
        "it routes by path now"
    );
    let (now, decided) = c.relay(&x).await.unwrap();
    assert_eq!((now, decided.0.as_str(), decided.1), (id, "active", None));
    let rows = c.tests(&x).await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!(
        (row.reference, row.step.as_str(), row.verdict.as_str()),
        (of.0, "content", "inconclusive")
    );
    assert_eq!(c.state(&y).await, Some(("alias".into(), Some(of))));
    let rows = c.tests(&y).await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!((row.n, row.verdict.as_str()), ((0, 0), "inconclusive"));
}
