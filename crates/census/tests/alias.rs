//! The alias test of the census (docs/spec/census.md#alias-test, #alias-retest, #validation step 4), one database per
//! test, as the user `census`. The rules run on recorded answers (`Recorded`), which also write down what each test
//! asked; the dials run on replay relays and on a listener of the test, reached by names of a fixed resolver. The
//! checks are SQL and the requests that the relays counted, never values read from the census.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "common/clock.rs"]
mod clock;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_census::alias::{Answer, Asks, Document, Held, Path, Side, Tester, compare};
use bigbrotr_census::checks::Net;
use bigbrotr_census::validate::{self, Outcome};
use bigbrotr_core::pace::RELAY_CONNS;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::{Event, Kind, RelayId};
use bigbrotr_net::addr::{Clock, Table};
use bigbrotr_net::dial::{Dns, Guard, Resolve};
use bigbrotr_net::metrics::NetMetrics;
use bigbrotr_net::validate::Failure;
use bigbrotr_replay::{
    At, Config, Handle, Hostile, HttpRequest, Pair, Rate, Redirect, Refusal, Server, fixtures,
};
use bigbrotr_store::alias::Verdict;
use bigbrotr_store::canon::{self, Daily};
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::lookup;
use bigbrotr_store::ops::reconcile;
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
            format!("GRANT SELECT ON {}.relay_of_url TO canon_loader", db.name()),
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
                "INSERT INTO relay_url (url, norm_version, host, network, state, health, state_at, discovered_at, \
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

    async fn relay(&self, url: &str) -> Option<(RelayId, Decided)> {
        let r = self
            .db
            .postgres()
            .query_opt(
                "SELECT id, state, alias_of, alias_method, (extract(epoch FROM alias_at) * 1000)::bigint, \
                   (extract(epoch FROM recheck_at) * 1000)::bigint FROM relay_url WHERE url = $1",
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
                "SELECT toJSONString(tuple(relay_url_id, reference, toUnixTimestamp64Milli(at), method, toString(step), \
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
                 JOIN relay_url r ON r.id = l.relay_url_id WHERE r.url = $1 ORDER BY l.at",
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
                "SELECT count(*) FROM relay_state_log l JOIN relay_url t ON t.id = l.alias_of \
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

/// What a URL shows to one `REQ`.
type Shown = Result<Option<Answer>, Held>;

/// Recorded answers, by URL; a made-up path is named up to its `/bb-`. The root of a host and its made-up paths show the
/// same 20 events, each other path 20 of its own; no URL has a document, by an answer of the host; an attempt passes.
struct Recorded<'a> {
    db: &'a TempDb,
    attempts: Answers<Outcome>,
    /// The made-up paths that are not catch-all.
    made_up: Answers<Path>,
    shows: Answers<Shown>,
    /// What the reference shows at the same moment as the named URL, where that is another answer.
    beside: Answers<Shown>,
    documents: Answers<Document>,
    /// A statement that runs while the named URL is asked.
    meanwhile: Mutex<Option<(String, String)>>,
    asked: Mutex<Vec<String>>,
}

/// `url`, a made-up path without its random part.
fn name(url: &RelayUrl) -> &str {
    let url = url.as_str();
    url.find("/bb-").map_or(url, |at| &url[..at + 4])
}

impl<'a> Recorded<'a> {
    fn new(db: &'a TempDb) -> Recorded<'a> {
        Recorded {
            db,
            attempts: Answers(Mutex::default()),
            made_up: Answers(Mutex::default()),
            shows: Answers(Mutex::default()),
            beside: Answers(Mutex::default()),
            documents: Answers(Mutex::default()),
            meanwhile: Mutex::default(),
            asked: Mutex::default(),
        }
    }

    /// `url` always shows `answer`.
    fn show(&self, url: &str, answer: Answer) {
        self.shows.put(url, vec![Ok(Some(answer))]);
    }

    /// `paths` show what a made-up path shows by default.
    fn copies(&self, paths: &[&str]) {
        for path in paths {
            self.show(path, answer("", 0..20));
        }
    }

    fn doc(&self, url: &str, document: Document) {
        self.documents.put(url, vec![document]);
    }

    async fn shown(&self, url: &RelayUrl) -> Shown {
        let meanwhile = self.meanwhile.lock().unwrap().take();
        if let Some((of, sql)) = meanwhile {
            match of == url.as_str() {
                true => self.db.postgres().batch_execute(&sql).await.unwrap(),
                false => *self.meanwhile.lock().unwrap() = Some((of, sql)),
            }
        }
        let name = name(url);
        self.shows.next(name).unwrap_or_else(|| {
            let own = match url.path().is_empty() || name.ends_with("/bb-") {
                true => 0,
                // Another path, other events.
                false => {
                    let of = name.bytes().fold(1, |n, b| (n * 31 + u32::from(b)) % 3_000);
                    20 * u16::try_from(of).unwrap()
                }
            };
            Ok(Some(answer("", own..own + 20)))
        })
    }

    fn note(&self, what: &str, urls: &[&RelayUrl]) {
        let urls: Vec<&str> = urls.iter().map(|u| name(u)).collect();
        let mut asked = self.asked.lock().unwrap();
        asked.push(format!("{what} {}", urls.join(" ")));
    }

    /// What the tests asked of the URLs of `host` since the last call: a connection each, but two for a `both`.
    fn asked(&self, host: &str) -> Vec<String> {
        let mut asked = self.asked.lock().unwrap();
        let of_host = |a: &String| {
            let url = a.split(' ').nth(1).unwrap();
            canonical(url.trim_end_matches("/bb-")).unwrap().host() == host
        };
        let (of, rest) = std::mem::take(&mut *asked).into_iter().partition(of_host);
        *asked = rest;
        of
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

    async fn random(&self, url: &RelayUrl, _: i64) -> Result<Path, Held> {
        self.note("made-up", &[url]);
        match self.made_up.next(name(url)) {
            Some(path) => Ok(path),
            None => Ok(self
                .shown(url)
                .await?
                .map_or(Path::NoResult, Path::CatchAll)),
        }
    }

    async fn document(&self, url: &RelayUrl) -> Result<Document, Held> {
        self.note("document", &[url]);
        Ok(self.documents.next(name(url)).unwrap_or(Document::None))
    }

    async fn answer(&self, side: Side<'_>, _: i64) -> Shown {
        self.note("one", &[side.url]);
        self.shown(side.url).await
    }

    async fn content(&self, sides: [Side<'_>; 2], _: i64) -> Result<Option<[Answer; 2]>, Held> {
        let [url, reference] = sides.map(|s| s.url);
        assert_eq!(url.host(), reference.host());
        self.note("both", &[url, reference]);
        let one = self.shown(url).await?;
        let other = match self.beside.next(name(url)) {
            Some(shown) => shown?,
            None => self.shown(reference).await?,
        };
        Ok(one.zip(other).map(|(one, other)| [one, other]))
    }

    fn changed(&self) -> HashSet<u32> {
        HashSet::new()
    }
}

fn answer(access: &str, range: Range<u16>) -> Answer {
    let ids = range.map(|n| {
        let mut id = [0; 32];
        id[..2].copy_from_slice(&n.to_be_bytes());
        id
    });
    Answer {
        access: access.to_owned(),
        ids: ids.collect(),
    }
}

/// 20 ids, of which `answer("", 0..20)` holds as many as make an overlap of `tenths` tenths over both.
fn overlap(tenths: u16) -> Answer {
    // `both` of 20 + 20 - `both`: 0.9 is 19 of 21 and 0.5 is 14 of 26.
    let both = [0, 4, 7, 10, 12, 14, 15, 17, 18, 19, 20][usize::from(tenths)];
    answer("", 20 - both..40 - both)
}

// Property: other access answers are another relay; with 10 events or more on both sides an overlap of 0.9 is an alias,
// one under 0.5 another relay, whatever the documents say, and one between them undecided. With fewer events on a side and
// equal ids the documents decide, and with one that did not come nothing is said. What says no alias is asked again where
// the two gave other answers. Source of truth: "The comparison" and "Where events prove nothing" of
// docs/spec/census.md#alias-test; the overlaps counted by hand.
#[test]
fn what_two_answers_say() {
    use Verdict::{Alias, Inconclusive, Separate};
    let root = || answer("", 0..20);
    let (same, other) = (Some(true), Some(false));
    for (url, reference, documents, want, again) in [
        (answer("auth", 0..20), root(), same, Separate, true),
        (answer("", 1..20), root(), other, Alias, false),
        (answer("", 0..18), root(), other, Alias, false),
        (answer("", 0..17), root(), other, Inconclusive, true),
        (answer("", 0..10), root(), other, Inconclusive, true),
        (answer("", 10..30), root(), other, Separate, true),
        (answer("", 40..60), root(), same, Separate, true),
        (answer("", 0..9), answer("", 0..9), same, Alias, false),
        (
            answer("", 0..9),
            answer("", 0..9),
            other,
            Inconclusive,
            false,
        ),
        (
            answer("", 0..0),
            answer("", 0..0),
            None,
            Inconclusive,
            false,
        ),
        (answer("", 0..8), answer("", 0..9), same, Inconclusive, true),
        (
            answer("", 0..20),
            answer("", 0..9),
            same,
            Inconclusive,
            true,
        ),
    ] {
        let got = compare(&url, &reference, documents);
        let what = format!("{} {} of {}", url.access, got.events[0], got.events[1]);
        assert_eq!(
            (got.verdict, got.again),
            (want, again),
            "{what}, {documents:?}"
        );
    }
}

/// The rows of the last test of `url` as (step, verdict).
async fn said(c: &Census, url: &str) -> (String, String) {
    let row = c.tests(url).await.pop().unwrap();
    (row.step, row.verdict)
}

fn is(step: &str, verdict: &str) -> (String, String) {
    (step.to_owned(), verdict.to_owned())
}

// Property: against the kept answer of its relay an alias costs one connection and no validation. What does not match is
// asked once more, both sides at the same moment: an alias then is one, and only what says "another" twice is separate. A
// URL that is no alias is validated, and tested again in 30 days, or in a day when the test left it undecided. Source of
// truth: "The comparison" and "The cost" of docs/spec/census.md#alias-test; what the recorded relays were asked and SQL.
#[tokio::test]
async fn a_second_look_decides() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let silent = || vec![Ok(Some(overlap(4))), Ok(None)];
    let looks = |of: [u16; 2]| of.map(|n| Ok(Some(overlap(n)))).to_vec();
    let (alias, separate, open) = ("alias", "separate", "inconclusive");
    let cases = [
        (looks([10, 0]), alias, 1),
        (looks([9, 0]), alias, 1),
        (looks([4, 10]), alias, 2),
        (looks([4, 4]), separate, 2),
        (looks([7, 7]), open, 2),
        (looks([4, 7]), open, 2),
        (looks([7, 4]), open, 2),
        (silent(), open, 2),
        (vec![Ok(None)], open, 1),
    ];
    let url = |i: usize| format!("wss://c{i}.test/x");
    for (i, (looks, ..)) in cases.iter().enumerate() {
        c.put(active(&format!("wss://c{i}.test"))).await;
        asks.shows.put(&url(i), looks.clone());
    }
    let urls: Vec<String> = (0..cases.len()).map(url).collect();
    c.candidates(&urls.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    c.validate(&tester, T0).await;
    for (i, (_, verdict, looks)) in cases.iter().enumerate() {
        let (x, root) = (url(i), format!("wss://c{i}.test"));
        let mut want = vec![
            format!("made-up {root}/bb-"),
            format!("one {root}"),
            format!("one {x}"),
        ];
        want.extend((*looks == 2).then(|| format!("both {x} {root}")));
        want.extend((*verdict != alias).then(|| format!("attempt {x}")));
        assert_eq!(asks.asked(&format!("c{i}.test")), want, "case {i}");
        assert_eq!(said(&c, &x).await, is("content", verdict), "case {i}");
        let (state, _, _, at, next) = c.decided(&x).await;
        let wait = if *verdict == open { DAY } else { MONTH };
        assert_eq!((at, next), (Some(T0), Some(T0 + wait)), "case {i}");
        let want = if *verdict == alias { alias } else { "active" };
        assert_eq!(state, want, "case {i}");
    }
}

// Property: where events prove nothing the access answer and the documents decide: an alias has the document of the
// made-up path and of its relay, or none, by an answer of the host, where the made-up path has none and the relay has
// one. One that does not come decides nothing. Where each of the three shows other events, one document of all three
// makes no alias. Source of truth: docs/spec/census.md#document-rule; the cases built by hand and the rows read with SQL.
#[tokio::test]
async fn documents_where_events_prove_nothing() {
    use Document::{None as Without, Of, Unknown};
    const CLOSED: &str = "auth-required";
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let (one, other) = (Of([1; 32]), Of([2; 32]));
    let closed = || answer(CLOSED, 0..0);
    let (alias, open) = (("document", "alias"), ("content", "inconclusive"));
    // What the made-up path shows, the root and the URL; the document of each.
    let cases = [
        ([closed(), closed(), closed()], [one, one, one], alias),
        (
            [closed(), closed(), closed()],
            [Without, one, Without],
            alias,
        ),
        (
            [answer("", 0..9), answer("", 0..9), answer("", 0..9)],
            [one; 3],
            alias,
        ),
        (
            [answer("", 20..40), answer("", 0..20), answer("", 40..60)],
            [one; 3],
            ("random-path", "separate"),
        ),
        ([closed(), closed(), closed()], [one, one, other], open),
        ([closed(), closed(), closed()], [one, one, Without], open),
        ([closed(), closed(), closed()], [one, one, Unknown], open),
        ([closed(), closed(), closed()], [Without, one, one], open),
        (
            [closed(), closed(), closed()],
            [Without, one, Unknown],
            open,
        ),
        (
            [answer("", 0..9), answer("", 0..9), answer("", 3..12)],
            [one; 3],
            open,
        ),
    ];
    let mut paths = Vec::new();
    for (i, ([made_up, root, url], documents, _)) in cases.iter().enumerate() {
        let of = format!("wss://c{i}.test");
        c.put(active(&of)).await;
        let urls = [format!("{of}/bb-"), of.clone(), format!("{of}/x")];
        for (n, shown) in [made_up, root, url].into_iter().enumerate() {
            asks.show(&urls[n], shown.clone());
            asks.doc(&urls[n], documents[n]);
        }
        let [.., x] = urls;
        paths.push(x);
    }
    c.candidates(&paths.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    c.validate(&tester, T0).await;
    for (i, (_, _, (step, verdict))) in cases.iter().enumerate() {
        assert_eq!(said(&c, &paths[i]).await, is(step, verdict), "case {i}");
    }
}

// Property: a pair of `ws` and `wss` with too few events is one relay when both give one document, and undecided when
// they do not: it has no made-up path. Source of truth: "Pair test" of docs/spec/census.md#alias-test; rows by SQL.
#[tokio::test]
async fn documents_of_a_pair() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let cases = [
        ("one.test", Document::Of([1; 32]), ("document", "alias")),
        (
            "two.test",
            Document::Of([2; 32]),
            ("content", "inconclusive"),
        ),
        ("none.test", Document::None, ("content", "inconclusive")),
    ];
    for (host, of_ws, _) in cases {
        let (ws, wss) = (format!("ws://{host}"), format!("wss://{host}"));
        c.put(active(&wss)).await;
        for url in [&ws, &wss] {
            asks.show(url, answer("auth-required", 0..0));
        }
        asks.doc(&ws, of_ws);
        asks.doc(&wss, Document::Of([1; 32]));
        c.candidates(&[&ws]).await;
    }
    c.validate(&tester, T0).await;
    for (host, _, (step, verdict)) in cases {
        let got = said(&c, &format!("ws://{host}")).await;
        assert_eq!(got, is(step, verdict), "{host}");
    }
}

// Property: a made-up path is asked for what it reaches, not for who came first: with `/inbox` older than the root, and
// other events there, the made-up paths and the other URLs that show the root are aliases of the root, and the root is
// never one of `/inbox`, whatever the order in which they come. Source of truth: "The relay that a made-up path reaches"
// of docs/spec/census.md#alias-test, the hosts of haven; rows by SQL.
#[tokio::test]
async fn an_older_path_is_not_the_root() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    // One document everywhere, as a program gives it: it says nothing.
    for path in ["", "/inbox", "/echo", "/bb-"] {
        asks.doc(&format!("wss://haven.test{path}"), Document::Of([1; 32]));
        asks.doc(&format!("wss://late.test{path}"), Document::Of([1; 32]));
    }
    let inbox = c.put(active("wss://haven.test/inbox")).await;
    asks.copies(&["wss://haven.test/echo", "wss://late.test/echo"]);
    c.candidates(&["wss://haven.test/echo", "wss://haven.test"])
        .await;
    c.validate(&tester, T0).await;
    let root = c.relay("wss://haven.test").await.unwrap();
    assert_eq!((root.1.0.as_str(), root.1.1), ("active", None));
    let echo = c.state("wss://haven.test/echo").await;
    assert_eq!(echo, Some(("alias".into(), Some(root.0))));
    assert_eq!(c.state("wss://haven.test/inbox").await.unwrap().0, "active");

    // The path came a day before the root: it is the relay that a made-up path reaches, and the root its alias.
    let inbox_late = c.put(active("wss://late.test/inbox")).await;
    c.candidates(&["wss://late.test/echo"]).await;
    c.validate(&tester, T0 + HOUR).await;
    c.candidates(&["wss://late.test"]).await;
    c.validate(&tester, T0 + DAY).await;
    let echo = c.relay("wss://late.test/echo").await.unwrap();
    assert_eq!(echo.1.0, "active");
    let root = c.state("wss://late.test").await;
    assert_eq!(root, Some(("alias".into(), Some(echo.0))));
    assert_ne!(root.unwrap().1, Some(inbox_late));
    assert_ne!(inbox, inbox_late);
}

// Property: a host whose made-up paths give an empty relay that no known one is: the root and two paths with events of
// their own are three relays, and the empty addresses are one, the first of them, however many come and also when more
// relays than a test asks are older than it. Source of truth: "The relay that a made-up path reaches" of
// docs/spec/census.md#alias-test; rows by SQL.
#[tokio::test]
async fn empty_addresses_are_one_relay() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let (host, one) = ("wss://many.test", Document::Of([1; 32]));
    let empty = ["/e1", "/e2", "/e3", "/e4"].map(|p| format!("{host}{p}"));
    let made_up = format!("{host}/bb-");
    for url in empty.iter().chain([&made_up]) {
        asks.show(url, answer("", 0..0));
        asks.doc(url, one);
    }
    let own = ["", "/a", "/b", "/c", "/d", "/f"].map(|p| format!("{host}{p}"));
    for url in &own {
        asks.doc(url, one);
    }
    c.candidates(&own.each_ref().map(String::as_str)).await;
    c.validate(&tester, T0).await;
    for (day, url) in empty.iter().enumerate() {
        c.candidates(&[url]).await;
        let at = T0 + (1 + i64::try_from(day).unwrap()) * DAY;
        c.validate(&tester, at).await;
    }
    for url in &own {
        assert_eq!(c.state(url).await, Some(("active".into(), None)), "{url}");
    }
    let (first, decided) = c.relay(&empty[0]).await.unwrap();
    assert_eq!(decided.0, "active");
    for url in &empty[1..] {
        assert_eq!(
            c.state(url).await,
            Some(("alias".into(), Some(first))),
            "{url}"
        );
    }
}

// Property: what a made-up path and its relay answered serves the tests of the endpoint for two hours, those of the
// candidates and the re-tests: 6 URLs of a host cost 2 connections and one each, and after that time both are asked
// again. Real names go before those of bot words. Source of truth: docs/spec/census.md#kept-answers; what the recorded
// relays were asked.
#[tokio::test]
async fn answers_are_kept_for_two_hours() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let root = c.put(active("wss://kept.test")).await;
    let url = |p: &str| format!("wss://kept.test/{p}");
    let paths = ["golf", "north", "south", "old", "older", "late"].map(url);
    asks.copies(&paths.each_ref().map(String::as_str));
    for path in &paths[3..5] {
        c.put(alias_of(path, root)).await;
    }
    let one = |p: &str| format!("one {}", url(p));
    let both = [
        format!("made-up {}", url("bb-")),
        "one wss://kept.test".to_owned(),
    ];
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    c.candidates(&paths[..3]).await;
    c.validate(&tester, T0).await;
    let want = [&both[..], &[one("north"), one("south"), one("golf")]].concat();
    assert_eq!(asks.asked("kept.test"), want);
    c.retest(&tester, T0 + 5 * MIN).await;
    assert_eq!(asks.asked("kept.test"), [one("old"), one("older")]);
    c.candidates(&paths[5..]).await;
    c.validate(&tester, T0 + 2 * HOUR).await;
    assert_eq!(
        asks.asked("kept.test"),
        [&both[..], &[one("late")]].concat()
    );
    for path in paths {
        assert_eq!(c.state(path).await, Some(("alias".into(), Some(root))));
    }
}

// Property: a test that is held goes on with its next question, and what was answered is not asked again: held at the
// relay of the made-up path, at the second look and at the attempt, it takes four passes and one connection for each
// answer. Source of truth: docs/spec/census.md#kept-answers ("nothing is asked twice"); what the recorded relays were asked.
#[tokio::test]
async fn a_held_test_asks_nothing_twice() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let (root, x) = ("wss://held.test", "wss://held.test/x");
    c.put(active(root)).await;
    let later = |pass: i64| at(T0 + pass * 5 * MIN);
    let of_root = || Ok(Some(answer("", 0..20)));
    let own = || Ok(Some(answer("", 40..60)));
    asks.shows
        .put(root, vec![Err(Held::Later(later(1))), of_root()]);
    let answers = vec![own(), Err(Held::Later(later(2))), own()];
    asks.shows.put(x, answers);
    asks.attempts
        .put(x, vec![Outcome::Later(later(3)), Outcome::Passed]);
    c.candidates(&[x]).await;
    let both = format!("both {x} {root}");
    let (one, own) = (format!("one {root}"), format!("one {x}"));
    let (made_up, attempt) = (format!("made-up {root}/bb-"), format!("attempt {x}"));
    for (pass, want) in [
        vec![&made_up, &one],
        vec![&one, &own, &both],
        vec![&both, &attempt],
        vec![&attempt],
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(c.state(x).await, None);
        let now = T0 + i64::try_from(pass).unwrap() * 5 * MIN;
        c.validate(&tester, now).await;
        let asked = asks.asked("held.test");
        assert_eq!(asked.iter().collect::<Vec<_>>(), want, "pass {pass}");
    }
    assert_eq!(c.state(x).await, Some(("active".into(), None)));
}

// Property: a test whose budget was not read goes on in the next pass, that of a candidate and that of a relay. Source of
// truth: "35 min away at most" of docs/spec/census.md#alias-room, which only a budget that was read gives; the state read
// with SQL.
#[tokio::test]
async fn a_test_with_no_budget_read_goes_on_in_the_next_pass() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let [root, x, y] = ["", "/x", "/y"].map(|p| format!("wss://unread.test{p}"));
    let of = c.put(active(&root)).await;
    asks.show(&root, answer("", 0..20));
    let once_late = || vec![Err(Held::Late), Ok(Some(answer("", 0..20)))];
    asks.shows.put(&x, once_late());
    asks.shows.put(&y, once_late());
    c.candidates(&[&x]).await;
    c.validate(&tester, T0).await;
    assert_eq!(c.state(&x).await, None);
    c.validate(&tester, T0 + 5 * MIN).await;
    let alias = Some(("alias".to_owned(), Some(of)));
    assert_eq!(c.state(&x).await, alias);
    c.put(active(&y)).await;
    c.retest(&tester, T0 + 10 * MIN).await;
    assert_eq!(c.state(&y).await, Some(("active".into(), None)));
    c.retest(&tester, T0 + 15 * MIN).await;
    assert_eq!(c.state(&y).await, alias);
}

// Property: two addresses of one relay asked hours apart are one, whatever the relay got between, and two relays stay
// two: the later address is asked up to the moment at which the kept answers were. The made-up path and the root are
// asked at T0; each relay then gets 60 events, more than an answer holds; `/x` of the first relay and `/other` of the
// second are asked 100 min later, and one connection decides `/x`. Source of truth: "One window" of
// docs/spec/census.md#kept-answers; the state read with SQL and the `REQ`s that the replay relay counted.
#[tokio::test]
async fn looks_hours_apart_compare_one_window() {
    let c = Census::new().await;
    let unknown = vec![(At::Default, 0), (At::Exact("/other".into()), 1)];
    let net = on_paths(0, unknown).await;
    let publish = |relay: usize, from_ms: i64| {
        for event in fixtures::synthetic_at(60, u64::try_from(from_ms / 1_000).unwrap()) {
            net.publish(relay, event);
        }
    };
    publish(0, T0 - 2 * HOUR);
    publish(1, T0 - 3 * HOUR);
    let root = format!("ws://apart.test:{}", net.addr(0).port());
    let dialer = c.net(&["apart.test"]).await;
    let tester = Tester::new(&dialer);
    let of = c.put(active(&root)).await;
    c.retest(&tester, T0).await;
    publish(0, T0 + MIN);
    publish(1, T0 + 10 * MIN);
    let [x, other] = ["/x", "/other"].map(|p| format!("{root}{p}"));
    let (asked, then) = (reqs(&net, 0), T0 + 100 * MIN);
    c.candidates(&[&x]).await;
    c.validate(&tester, then).await;
    assert_eq!(c.state(&x).await, Some(("alias".into(), Some(of))));
    assert_eq!(reqs(&net, 0), asked + 1);
    c.candidates(&[&other]).await;
    c.validate(&tester, then + 5 * MIN).await;
    assert_eq!(c.state(&other).await, Some(("active".into(), None)));
}

// Property: a relay whose first events are newer than the kept answers is no alias of an empty one. The made-up paths and
// `/a` reach an empty relay, `/new` one with the same document, which gets its events 30 min after the made-up path was
// asked and is named 70 min later. Source of truth: the events that the test publishes to one of the two relays alone; the
// state read with SQL.
#[tokio::test]
async fn a_relay_with_new_events_is_no_alias_of_an_empty_one() {
    let c = Census::new().await;
    let paths = vec![
        (At::Exact("/".into()), 0),
        (At::Default, 1),
        (At::Exact("/new".into()), 2),
    ];
    let net = on_paths(0, paths).await;
    for relay in [1, 2] {
        net.set_nip11(relay, Some(serde_json::json!({"name": "the default"})));
    }
    let publish = |relay: usize, n: usize, from_ms: i64| {
        for event in fixtures::synthetic_at(n, u64::try_from(from_ms / 1_000).unwrap()) {
            net.publish(relay, event);
        }
    };
    publish(0, 60, T0 - 2 * HOUR);
    let root = format!("ws://young.test:{}", net.addr(0).port());
    let dialer = c.net(&["young.test"]).await;
    let tester = Tester::new(&dialer);
    c.put(active(&root)).await;
    let [a, new] = ["/a", "/new"].map(|p| format!("{root}{p}"));
    c.candidates(&[&a]).await;
    c.validate(&tester, T0).await;
    assert_eq!(c.state(&a).await, Some(("active".into(), None)));
    publish(2, 30, T0 + 30 * MIN);
    c.candidates(&[&new]).await;
    c.validate(&tester, T0 + 100 * MIN).await;
    assert_eq!(c.state(&new).await, Some(("active".into(), None)));
}

/// A host of two relays with one document, which ask each socket for a login. `/` and the unknown paths reach the first,
/// `/other` the second. Each gives its message to a `REQ`: the verb and what follows the id of the subscription. `None`
/// closes the socket.
fn login_host(first: Option<[&'static str; 2]>, second: Option<[&'static str; 2]>) -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let serve = move |tcp: TcpStream| {
        let mut head = [0; 2_048];
        let n = tcp.peek(&mut head).unwrap_or_default();
        let head = String::from_utf8_lossy(&head[..n]).to_lowercase();
        if !head.contains("upgrade: websocket") {
            let _ = (&tcp).read(&mut [0; 2_048]);
            let doc = r#"{"name":"one program"}"#;
            let length = doc.len();
            let head = "HTTP/1.1 200 OK\r\ncontent-type: application/nostr+json";
            let answer = format!("{head}\r\ncontent-length: {length}\r\n\r\n{doc}");
            let _ = (&tcp).write_all(answer.as_bytes());
            return;
        }
        let gives = match head.starts_with("get /other ") {
            true => second,
            false => first,
        };
        let Ok(mut ws) = tokio_tungstenite::tungstenite::accept(tcp) else {
            return;
        };
        let _ = ws.send(Message::text(r#"["AUTH","a challenge"]"#));
        while let Ok(message) = ws.read() {
            let Message::Text(text) = message else {
                continue;
            };
            let req: serde_json::Value = serde_json::from_str(&text).unwrap();
            let answer = match gives {
                Some(["EOSE", _]) => serde_json::json!(["EOSE", req[1]]),
                Some([verb, text]) => serde_json::json!([verb, req[1], text]),
                None => return,
            };
            if req[0] == "REQ" {
                let _ = ws.send(Message::text(answer.to_string()));
            }
        }
    };
    std::thread::spawn(move || {
        for tcp in listener.incoming().flatten() {
            std::thread::spawn(move || serve(tcp));
        }
    });
    port
}

// Property: a relay that gives no answer to the `REQ`, no reason for its `CLOSED`, a fault of its own, or a text with no
// prefix, said nothing of its events: it is no alias of another one with the same document, which is empty or says the same. The unknown paths of
// an empty relay are its aliases. Source of truth: the frames that the host of the test sends; NIP-01, whose example of
// `error:` is a database that does not answer; the state read with SQL.
#[tokio::test]
async fn a_relay_that_does_not_answer_is_no_empty_one() {
    let c = Census::new().await;
    let empty = Some(["EOSE", ""]);
    let fault = Some(["CLOSED", "error: could not connect to the database"]);
    let unnamed = Some(["CLOSED", "try later"]);
    let hosts = [
        ("drops.test", empty, None),
        ("no-reason.test", empty, Some(["CLOSED", ""])),
        ("fault.test", fault, fault),
        ("unnamed.test", unnamed, unnamed),
    ];
    let dialer = c.net(&hosts.map(|(host, ..)| host)).await;
    let tester = Tester::new(&dialer);
    let mut states = Vec::new();
    for (host, first, second) in hosts {
        let root = format!("ws://{host}:{}", login_host(first, second));
        let of = c.put(active(&root)).await;
        let [other, x] = ["/other", "/x"].map(|p| format!("{root}{p}"));
        // One pass for each, as both take more connections than the root has for a test at once.
        for (hour, url) in [&other, &x].into_iter().enumerate() {
            c.candidates(&[url]).await;
            let at = T0 + i64::try_from(hour).unwrap() * HOUR;
            c.validate(&tester, at).await;
        }
        if first == empty {
            assert_eq!(
                c.state(&x).await,
                Some(("alias".into(), Some(of))),
                "{host}"
            );
        }
        states.push((host, c.state(&other).await.map(|(state, _)| state)));
    }
    let active = Some("active".to_owned());
    assert_eq!(states, hosts.map(|(host, ..)| (host, active.clone())));
}

// Property: an address that no test decides is a relay, so its events are collected; it is tested again a day later and
// then once a week, and is an alias as soon as a test says so. Source of truth: "Undecided" of
// docs/spec/census.md#alias-test; `state` and `recheck_at` read with SQL.
#[tokio::test]
async fn an_undecided_address_is_a_relay() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let (x, root) = (
        "wss://doubt.test/x",
        c.put(active("wss://doubt.test")).await,
    );
    for url in ["wss://doubt.test", "wss://doubt.test/bb-", x] {
        asks.show(url, answer("auth-required", 0..0));
    }
    c.candidates(&[x]).await;
    c.validate(&tester, T0).await;
    let mut at = T0;
    for wait in [DAY, 7 * DAY, 7 * DAY] {
        let (state, of, _, tested, next) = c.decided(x).await;
        assert_eq!((state.as_str(), of), ("active", None));
        assert_eq!((tested, next), (Some(at), Some(at + wait)));
        c.retest(&tester, at + wait - 1).await;
        assert_eq!(c.decided(x).await.3, Some(at), "not before its time");
        at += wait;
        c.retest(&tester, at).await;
    }
    asks.doc("wss://doubt.test", Document::Of([1; 32]));
    c.retest(&tester, at + 7 * DAY).await;
    assert_eq!(c.state(x).await, Some(("alias".into(), Some(root))));
}

// Property: the verdicts of the rule before that can be wrong are tested once more by themselves, one host after the
// other in the order of a pass, the root first: an alias by the document alone, and an undecided relay. A stop in the
// middle loses none and asks none twice; an alias by its events, one of a person, and one tested since are not asked.
// Here a server gives one document for all: the root, an alias of `/inbox` by it alone, is a relay again, and so is
// `/private`, whose events nobody had compared. Source of truth: "What the rule before left" of
// docs/spec/census.md#alias-retest; rows by SQL and what the recorded relays were asked.
#[tokio::test]
async fn doubtful_verdicts_of_before_heal() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let host = "wss://old.test";
    let url = |p: &str| format!("{host}{p}");
    let decided = |method| Some((method, T0 - DAY, T0 + 29 * DAY));
    let inbox = c.put(active(&url("/inbox"))).await;
    let mut ids = HashMap::new();
    for (path, state, method) in [
        ("", "alias", "live-v1"),
        ("/echo", "alias", "live-v1"),
        ("/private", "alias", "live-v1"),
        ("/sure", "alias", "live-v1"),
        ("/by-hand", "alias", "operator"),
        ("/doubt", "active", "live-v1"),
    ] {
        let at = url(path);
        let row = Row {
            url: &at,
            state,
            of: (state == "alias").then_some(inbox),
            decided: decided(method),
        };
        ids.insert(path, c.put(row).await);
        asks.doc(&at, Document::Of([1; 32]));
    }
    c.catch_all(host, true, T0 - DAY).await;
    asks.copies(&[&url("/echo")]);
    // What the build before wrote: `/echo` still waits in the journal, with an older row of another verdict.
    let row = |path: &str, at: i64, step: &str, verdict: &str| {
        format!(
            "(0, '{}', {}, fromUnixTimestamp64Milli({at}), 'live-v1', '{step}', '{verdict}')",
            url(path),
            inbox.0
        )
    };
    let of_before = [
        row("", T0 - DAY, "one-document", "alias"),
        row("/private", T0 - DAY, "one-document", "alias"),
        row("/by-hand", T0 - DAY, "one-document", "alias"),
        row("/echo", T0 - 2 * DAY, "content", "separate"),
        row("/sure", T0 - 2 * DAY, "one-document", "alias"),
        row("/sure", T0 - DAY, "content", "alias"),
        row("/doubt", T0 - DAY, "content", "inconclusive"),
    ];
    let sql = format!(
        "INSERT INTO alias_tests (relay_url_id, url, reference, at, method, step, verdict) VALUES {}",
        of_before.join(", ")
    );
    c.db.clickhouse().query(&sql).execute().await.unwrap();
    let test = serde_json::json!({
        "relay": 0, "url": url("/echo"), "reference": inbox.0, "at": T0 - DAY, "method": "live-v1", "step": 4,
        "catch_all": 1, "doc_norm_relay": null, "doc_norm_ref": null, "n_relay": 0, "n_ref": 0,
        "overlap": 0.0, "access_relay": "", "access_ref": "", "verdict": 1,
    });
    let sql = "INSERT INTO alias_journal (test) VALUES ($1::text::jsonb)";
    c.db.postgres()
        .execute(sql, &[&test.to_string()])
        .await
        .unwrap();

    // A stop in the middle: after the root and `/inbox`, the test of `/private` finds its host paused.
    let pause = Held::Later(at(T0 + MIN));
    asks.shows.put(
        &url("/private"),
        vec![Err(pause), Ok(Some(answer("", 40..60)))],
    );
    c.retest(&Tester::new(&asks), T0).await;
    let one = |p: &str| format!("one {}", url(p));
    let first = asks.asked("old.test");
    let tested: Vec<String> = first.into_iter().filter(|a| a.starts_with("one")).collect();
    assert_eq!(
        tested,
        ["/inbox", "/doubt", "", "/inbox", "/private"].map(one)
    );
    let root = (ids[""], "active".to_owned(), None);
    let state = async |p: &str| {
        let (id, d) = c.relay(&url(p)).await.unwrap();
        (id, d.0, d.1)
    };
    assert_eq!(state("").await, root);

    // The next run asks the three that are left, and the one after it none.
    c.retest(&Tester::new(&asks), T0 + 2 * HOUR).await;
    let second = asks.asked("old.test").join("; ");
    for (path, asked) in [
        ("/private", true),
        ("/echo", true),
        ("/doubt", true),
        ("/sure", false),
        ("/by-hand", false),
    ] {
        assert_eq!(second.contains(&url(path)), asked, "{path}: {second}");
    }
    c.retest(&Tester::new(&asks), T0 + 4 * HOUR).await;
    assert_eq!(asks.asked("old.test"), Vec::<String>::new());
    assert_eq!(state("").await, root);
    assert_eq!(
        state("/private").await,
        (ids["/private"], "active".into(), None)
    );
    assert_eq!(
        state("/echo").await,
        (ids["/echo"], "alias".into(), Some(ids[""]))
    );
    let doubt = c.decided(&url("/doubt")).await;
    let next = T0 + 2 * HOUR + MONTH;
    assert_eq!((doubt.0.as_str(), doubt.4), ("active", Some(next)));
    for path in ["/sure", "/by-hand"] {
        assert_eq!(
            state(path).await,
            (ids[path], "alias".into(), Some(inbox)),
            "{path}"
        );
    }
}

/// An endpoint of the records of the live run (`alias/records.json`): its answers with the ids as numbers, its documents
/// as numbers too, 0 for an answer with none and `null` for no answer.
#[derive(Deserialize)]
struct Endpoint {
    root: (String, String),
    made_up: (String, String),
    made_up_root: (String, String),
    #[serde(default)]
    docs: Option<[Option<u8>; 2]>,
    paths: Vec<OfPath>,
}

/// A path there: what it is by its name, what it showed, and the root at the same moment.
#[derive(Deserialize)]
struct OfPath {
    is: String,
    path: (String, String),
    root: (String, String),
    #[serde(default)]
    doc: Option<u8>,
}

// Property: on a sample of what real relays answered on 2026-12-13, 85 endpoints with no names, no path that is a relay
// of its own (the real paths of haven) becomes an alias, and the paths made of bot words do. Source of truth: the names
// of the paths, which the bots and haven chose; docs/spec/census.md#alias-measured says how they were asked.
#[tokio::test]
async fn the_records_of_the_live_run() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let ends: Vec<Endpoint> = serde_json::from_str(include_str!("alias/records.json")).unwrap();
    let shown = |(access, ids): &(String, String)| {
        let ids = ids.split_whitespace().flat_map(|part| {
            let (from, to) = part.split_once('-').unwrap_or((part, part));
            from.parse::<u16>().unwrap()..to.parse::<u16>().unwrap() + 1
        });
        let mut shown = answer(access, 0..0);
        for n in ids {
            shown.ids.extend(answer("", n..n + 1).ids);
        }
        Ok(Some(shown))
    };
    let document = |doc: Option<u8>| match doc {
        None => Document::Unknown,
        Some(0) => Document::None,
        Some(n) => Document::Of([n; 32]),
    };
    let mut paths = Vec::new();
    for (i, end) in ends.iter().enumerate() {
        let root = format!("wss://r{i}.test");
        let made_up = format!("{root}/bb-");
        c.put(active(&root)).await;
        let [of_root, of_made_up] = end.docs.unwrap_or_default().map(document);
        asks.doc(&root, of_root);
        asks.doc(&made_up, of_made_up);
        asks.shows.put(&root, vec![shown(&end.root)]);
        asks.shows.put(&made_up, vec![shown(&end.made_up)]);
        asks.beside.put(&made_up, vec![shown(&end.made_up_root)]);
        for (n, p) in end.paths.iter().enumerate() {
            let url = format!("{root}/p{n}");
            asks.shows.put(&url, vec![shown(&p.path)]);
            asks.beside.put(&url, vec![shown(&p.root)]);
            asks.doc(&url, document(p.doc));
            paths.push((url, p.is.clone()));
        }
    }
    let urls: Vec<&str> = paths.iter().map(|(url, _)| url.as_str()).collect();
    c.candidates(&urls).await;
    c.validate(&tester, T0).await;
    let mut found: BTreeMap<(&str, String), usize> = BTreeMap::new();
    for (url, is) in &paths {
        let (state, _) = c.state(url).await.unwrap();
        *found.entry((is, state)).or_default() += 1;
    }
    let n = |is, state: &str| found.get(&(is, state.to_owned())).copied();
    assert_eq!(n("relay", "alias"), None, "{found:?}");
    assert_eq!(n("relay", "active"), Some(54), "{found:?}");
    assert!(n("alias", "alias").unwrap() >= 217, "{found:?}");
}

// Property: a re-test of an alias costs one connection and moves its time by 30 days; a row of a person gets none. A
// made-up path that says nothing leaves each alias an alias and is asked again in a day; an endpoint with no reference
// gets no test. An alias that shows other events, or whose host refuses a made-up path now, is validated again: a failed
// attempt leaves it an alias until the next step of the ladder, a passed one makes it `active` with its id. An `active`
// relay that shows what the made-up path shows becomes an alias, so that collect stops its connections
// (`collect::scheduler::registry::stops` on the state `alias`), and one new mapping version holds the changes. Source of
// truth: docs/spec/census.md#alias-retest and #validation (the ladder: +10 min); the rows read with SQL and the asks that
// the recorded relays wrote down.
#[tokio::test]
async fn retest() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let old = T0 - 31 * DAY;

    let still = c.put(active("wss://still.test")).await;
    for path in ["wss://still.test/x", "wss://still.test/y"] {
        c.put(alias_of(path, still)).await;
        asks.copies(&[path]);
    }
    let of_a_person = Some(("operator", old, T0 - DAY));
    c.put(Row {
        decided: of_a_person,
        ..alias_of("wss://still.test/o", still)
    })
    .await;
    c.put(Row {
        decided: of_a_person,
        ..active("wss://still.test/undone")
    })
    .await;
    c.catch_all("wss://still.test", true, old).await;

    let none = c.put(active("wss://none.test")).await;
    c.put(alias_of("wss://none.test/x", none)).await;
    c.catch_all("wss://none.test", true, old).await;
    asks.made_up
        .put("wss://none.test/bb-", vec![Path::NoResult]);

    let gone = c
        .put(Row {
            state: "dormant",
            ..active("wss://gone.test")
        })
        .await;
    c.put(alias_of("wss://gone.test/x", gone)).await;

    let apart = c.put(active("wss://apart.test")).await;
    let x = c.put(alias_of("wss://apart.test/x", apart)).await;
    c.put(alias_of("wss://apart.test/y", apart)).await;
    asks.copies(&["wss://apart.test/y"]);
    let broken = Outcome::Failed(Failure {
        reason: CheckReason::Timeout,
        http_status: None,
    });
    asks.attempts
        .put("wss://apart.test/x", vec![broken, Outcome::Passed]);

    let copied = c.put(active("wss://copied.test")).await;
    let copy = c.put(active("wss://copied.test/copy")).await;
    c.catch_all("wss://copied.test", true, T0 - DAY).await;
    asks.copies(&["wss://copied.test/copy"]);

    // Tested 10 days ago and not due: what the made-up path says today asks for the test.
    let routes = c.put(active("wss://routes.test")).await;
    let real = c
        .put(Row {
            decided: Some(("live-v1", T0 - 10 * DAY, T0 + 20 * DAY)),
            ..alias_of("wss://routes.test/real", routes)
        })
        .await;
    c.catch_all("wss://routes.test", true, old).await;
    asks.made_up
        .put("wss://routes.test/bb-", vec![Path::ByPath]);

    // The map before the tests holds the aliases of the registry.
    assert!(matches!(
        canon::daily(c.db.store(), at(T0 - DAY)).await.unwrap(),
        Daily::Reloaded { version: 1, .. }
    ));
    c.retest(&tester, T0).await;

    assert_eq!(
        asks.asked("still.test"),
        [
            "made-up wss://still.test/bb-",
            "one wss://still.test",
            "one wss://still.test/x",
            "one wss://still.test/y",
        ]
    );
    let alias = |of, tested, wait| {
        (
            "alias".to_owned(),
            Some(of),
            Some("live-v1".to_owned()),
            Some(tested),
            Some(tested + wait),
        )
    };
    for path in ["wss://still.test/x", "wss://still.test/y"] {
        assert_eq!(c.decided(path).await, alias(still, T0, MONTH), "{path}");
        assert_eq!(c.log(path).await, [], "{path}");
    }
    let (.., method, alias_at, _) = c.decided("wss://still.test/o").await;
    assert_eq!((method.as_deref(), alias_at), (Some("operator"), Some(old)));
    let rows = c.tests("wss://still.test/bb-").await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!((row.relay, row.reference), (0, still.0));
    assert_eq!((row.catch_all, row.verdict.as_str()), (Some(1), "alias"));
    let known = c.endpoint("wss://still.test").await;
    assert_eq!(known, Some((Some(true), Some(T0))));

    assert_eq!(asks.asked("none.test"), ["made-up wss://none.test/bb-"]);
    let x_of_none = c.decided("wss://none.test/x").await;
    assert_eq!(x_of_none, alias(none, T0, DAY));
    let known = c.endpoint("wss://none.test").await;
    assert_eq!(known, Some((Some(true), Some(old))));
    let rows = c.tests("wss://none.test/bb-").await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!((row.step.as_str(), row.catch_all), ("random-path", None));
    assert_eq!(row.verdict, "inconclusive");

    assert_eq!(asks.asked("gone.test"), Vec::<String>::new());

    let again = "both wss://apart.test/x wss://apart.test";
    let mut want = vec![
        "made-up wss://apart.test/bb-",
        "one wss://apart.test",
        "one wss://apart.test/x",
        again,
        "attempt wss://apart.test/x",
        "one wss://apart.test/y",
    ];
    assert_eq!(asks.asked("apart.test"), want);
    // `x` is another relay but failed its attempt: an alias until +10 min.
    let state = c.state("wss://apart.test/x").await;
    assert_eq!(state, Some(("alias".into(), Some(apart))));
    let y = c.decided("wss://apart.test/y").await;
    assert_eq!(y, alias(apart, T0, MONTH));

    assert_eq!(asks.asked("copied.test").len(), 3);
    let (id, decided) = c.relay("wss://copied.test/copy").await.unwrap();
    assert_eq!(id, copy, "the id stays");
    assert_eq!((decided.0.as_str(), decided.1), ("alias", Some(copied)));
    let changed = |from: &str, to: &str, of: Option<RelayId>| {
        (
            Some(from.to_owned()),
            to.to_owned(),
            of.map(|of| of.0.cast_signed()),
            "alias-retest".to_owned(),
        )
    };
    assert_eq!(
        c.log("wss://copied.test/copy").await,
        [changed("active", "alias", Some(copied))]
    );

    assert_eq!(
        asks.asked("routes.test"),
        [
            "made-up wss://routes.test/bb-",
            "attempt wss://routes.test/real"
        ]
    );
    let (id, decided) = c.relay("wss://routes.test/real").await.unwrap();
    assert_eq!((id, decided.0.as_str(), decided.1), (real, "active", None));
    assert_eq!(
        said(&c, "wss://routes.test/real").await,
        is("random-path", "separate")
    );

    c.retest(&tester, T0 + 10 * MIN - 1).await;
    assert_eq!(asks.asked("apart.test"), Vec::<String>::new());
    c.retest(&tester, T0 + 10 * MIN).await;
    want.drain(..2);
    want.pop();
    assert_eq!(asks.asked("apart.test"), want, "the answers are kept");
    let (id, decided) = c.relay("wss://apart.test/x").await.unwrap();
    assert_eq!((id, decided.0.as_str(), decided.1), (x, "active", None));
    assert_eq!(
        c.log("wss://apart.test/x").await,
        [changed("alias", "active", None)]
    );

    c.retest(&tester, T0 + DAY - 1).await;
    assert_eq!(asks.asked("none.test"), Vec::<String>::new());
    c.retest(&tester, T0 + DAY).await;
    assert_eq!(asks.asked("none.test"), ["made-up wss://none.test/bb-"]);

    // One version for the three relays that changed sides; the map then equals the registry.
    let later = at(T0 + 8 * DAY);
    assert_eq!(
        canon::daily(c.db.store(), later).await.unwrap(),
        Daily::Reloaded {
            version: 2,
            changes: 3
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

// Property: a `ws` candidate is tested against its `active` `wss` twin first, with no made-up path; another port on a side
// or another host makes no pair, and neither does a twin that is a candidate, `dormant` or an alias. A pair that says
// separate, or nothing, goes on to the path test. Where the root of the `ws` endpoint is an alias, its paths are compared
// with the relay that it stands for. Source of truth: the row `alias::pair_rules` of docs/spec/census.md#exit-tests and
// "Pair test" of #alias-test; the asks of the recorded relays and the rows read with SQL.
#[tokio::test]
async fn pair_rules() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let twin = c.put(active("wss://one.test")).await;
    c.put(active("wss://ports.test:8443")).await;
    c.put(active("wss://tls.test")).await;
    let odd = [
        "ws://ports.test:8080",
        "ws://tls.test:443",
        "ws://alone.test",
    ];
    let hosts = [
        "waits.test",
        "sleeps.test",
        "copies.test",
        "apart.test",
        "unsure.test",
    ];
    let mut roots = HashMap::new();
    for host in hosts {
        roots.insert(host, c.put(active(&format!("ws://{host}"))).await);
        asks.copies(&[&format!("ws://{host}/p"), &format!("wss://{host}/p")]);
    }
    c.put(Row {
        state: "dormant",
        ..active("wss://sleeps.test/p")
    })
    .await;
    let root = c.put(active("wss://copies.test")).await;
    c.put(alias_of("wss://copies.test/p", root)).await;
    for (host, tenths) in [("apart.test", 4), ("unsure.test", 7)] {
        c.put(active(&format!("wss://{host}/p"))).await;
        let looks = [tenths, tenths, 10].map(|n| Ok(Some(overlap(n))));
        asks.shows.put(&format!("ws://{host}/p"), looks.to_vec());
    }
    let chain = c.put(active("wss://chain.test")).await;
    c.put(Row {
        decided: Some(("live-v1", T0 - DAY, T0 + MONTH)),
        ..alias_of("ws://chain.test", chain)
    })
    .await;
    asks.copies(&["ws://chain.test/y"]);

    c.candidates(&["ws://one.test", "ws://chain.test/y"]).await;
    c.candidates(&odd).await;
    let paths = hosts.map(|host| format!("ws://{host}/p"));
    c.candidates(&paths.each_ref().map(String::as_str)).await;
    c.candidates(&["wss://waits.test/p"]).await;
    c.sql(&format!(
        "UPDATE candidate SET next_attempt_at = to_timestamp({}) WHERE url = 'wss://waits.test/p'",
        (T0 + DAY) / 1_000
    ))
    .await;
    c.validate(&tester, T0).await;

    let alias = |of| Some(("alias".to_owned(), Some(of)));
    assert_eq!(
        asks.asked("one.test"),
        ["both ws://one.test wss://one.test"]
    );
    assert_eq!(c.state("ws://one.test").await, alias(twin));
    let rows = c.tests("ws://one.test").await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!((row.step.as_str(), row.catch_all), ("content", None));
    assert_eq!(c.endpoint("ws://one.test").await, None);
    for u in odd {
        assert_eq!(asks.asked(url(u).host()), [format!("attempt {u}")], "{u}");
        assert_eq!(c.state(u).await, Some(("active".into(), None)), "{u}");
        assert_eq!(c.tests(u).await, [], "{u}");
    }
    let of_path = |root: &str, path: &str| {
        let made_up = format!("made-up {}/bb-", path.rsplit_once('/').unwrap().0);
        [made_up, format!("one {root}"), format!("one {path}")]
    };
    for host in hosts {
        let (p, root) = (format!("ws://{host}/p"), format!("ws://{host}"));
        let pair = format!("both {p} wss://{host}/p");
        let pairs = match host {
            "apart.test" => Some("separate"),
            "unsure.test" => Some("inconclusive"),
            _ => None,
        };
        let mut want = match pairs {
            Some(_) => vec![pair.clone(), pair],
            None => Vec::new(),
        };
        want.extend(of_path(&root, &p));
        assert_eq!(asks.asked(host), want);
        assert_eq!(c.state(&p).await, alias(roots[host]), "{host}");
        let rows = c.tests(&p).await;
        let mut verdicts: Vec<(Option<u8>, &str)> = rows
            .iter()
            .map(|t| (t.catch_all, t.verdict.as_str()))
            .collect();
        verdicts.sort();
        let mut want: Vec<_> = pairs.map(|verdict| (None, verdict)).into_iter().collect();
        want.push((Some(1), "alias"));
        assert_eq!(verdicts, want, "{host}");
    }
    assert_eq!(
        asks.asked("chain.test"),
        of_path("wss://chain.test", "ws://chain.test/y")
    );
    assert_eq!(c.state("ws://chain.test/y").await, alias(chain));
}

// Property: the pair test of a re-test goes first, so the paths of the `ws` endpoint are tested against what its root
// stands for then. It runs before its time when the state of either side changed since, or with no test yet; not for a
// row of a person, a `blocked` twin, or a twin that is an alias. An alias of a twin that is `dormant` is a relay again
// with its id, validated and never compared. The document of the relay lists its aliases and its twin. Source of truth:
// "Pair test" of docs/spec/census.md#alias-retest; the asks of the recorded relays, the rows read with SQL and
// docs/spec/data.md#canonical.
#[tokio::test]
async fn pair_retests() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let now = T0 + DAY;
    let nothing = Vec::<String>::new;

    let to = c.put(active("wss://moves.test")).await;
    let from = c.put(active("ws://moves.test")).await;
    let x = c.put(alias_of("ws://moves.test/x", from)).await;
    let mut twins = HashMap::new();
    for (host, state) in [("sleep.test", "dormant"), ("stop.test", "excluded")] {
        let twin = c
            .put(Row {
                state,
                ..active(&format!("wss://{host}"))
            })
            .await;
        let ws = c.put(alias_of(&format!("ws://{host}"), twin)).await;
        twins.insert(host, (ws, twin));
    }
    let (sleeper, asleep) = twins["sleep.test"];
    let under = c.put(alias_of("ws://sleep.test/x", sleeper)).await;
    let end = c.put(active("wss://twice.test")).await;
    let middle = c.put(alias_of("wss://twice.test/p", end)).await;
    c.put(alias_of("ws://twice.test/p", middle)).await;
    asks.copies(&[
        "ws://moves.test/x",
        "ws://sleep.test/x",
        "wss://twice.test/p",
    ]);
    // Not due by their time: a change of the twin, of the relay itself, or no test yet asks for one; and none does.
    let tested = Some(("live-v1", T0 - DAY, T0 + 20 * DAY));
    for (host, decided) in [
        ("woken.test", tested),
        ("back.test", tested),
        ("first.test", None),
        ("quiet.test", tested),
        ("mine.test", Some(("operator", T0 - 31 * DAY, T0 - DAY))),
    ] {
        c.put(active(&format!("wss://{host}"))).await;
        let ws = format!("ws://{host}");
        c.put(Row {
            decided,
            ..active(&ws)
        })
        .await;
        asks.show(&ws, answer("", 100..120));
    }
    for url in ["wss://woken.test", "ws://back.test"] {
        let at = T0 / 1_000;
        let sql = format!("UPDATE relay_url SET state_at = to_timestamp({at}) WHERE url = '{url}'");
        c.sql(&sql).await;
    }
    for host in [
        "moves", "sleep", "twice", "woken", "back", "first", "quiet", "mine",
    ] {
        for scheme in ["ws", "wss"] {
            c.catch_all(&format!("{scheme}://{host}.test"), true, T0)
                .await;
        }
    }
    c.retest(&tester, now).await;

    let moves = [
        "both ws://moves.test wss://moves.test",
        "made-up ws://moves.test/bb-",
        "one wss://moves.test",
        "one ws://moves.test/x",
    ];
    assert_eq!(asks.asked("moves.test"), moves);
    let alias = |of| Some(("alias".to_owned(), Some(of)));
    assert_eq!(c.state("ws://moves.test").await, alias(to));
    assert_eq!(c.state("ws://moves.test/x").await, alias(to));
    assert_eq!(counts_for(&c, x).await, to);
    assert_eq!(
        asks.asked("sleep.test"),
        [
            "attempt ws://sleep.test",
            "made-up ws://sleep.test/bb-",
            "one ws://sleep.test",
            "one ws://sleep.test/x",
        ]
    );
    let (id, decided) = c.relay("ws://sleep.test").await.unwrap();
    assert_eq!((id, decided.0.as_str()), (sleeper, "active"));
    let rows = c.tests("ws://sleep.test").await;
    let [row] = &rows[..] else { panic!("{rows:?}") };
    assert_eq!((&row.step[..], &row.verdict[..]), ("none", "separate"));
    let row = (row.relay, row.reference, row.n);
    assert_eq!(row, (sleeper.0, asleep.0, (0, 0)));
    assert_eq!(counts_for(&c, under).await, sleeper);
    assert_eq!(asks.asked("stop.test"), nothing());
    let blocked = c.state("ws://stop.test").await;
    assert_eq!(blocked, alias(twins["stop.test"].1));
    assert_eq!(
        asks.asked("twice.test"),
        [
            "made-up wss://twice.test/bb-",
            "one wss://twice.test",
            "one wss://twice.test/p",
        ]
    );
    assert_eq!(c.state("ws://twice.test/p").await, alias(middle));
    for host in ["woken.test", "back.test", "first.test"] {
        let pair = format!("both ws://{host} wss://{host}");
        assert_eq!(asks.asked(host), [pair.clone(), pair], "{host}");
    }
    assert_eq!(asks.asked("quiet.test"), nothing());
    assert_eq!(asks.asked("mine.test"), nothing());

    // A month later the made-up path and the alias are asked again, and the pair not before its own time.
    c.sql(&format!(
        "UPDATE relay_url SET recheck_at = to_timestamp({}) WHERE url = 'ws://moves.test'",
        (T0 + 60 * DAY) / 1_000
    ))
    .await;
    c.retest(&tester, now + 31 * DAY).await;
    let of_wss = ["made-up wss://moves.test/bb-", "one wss://moves.test"];
    let later = [&moves[1..3], &of_wss[..], &moves[3..]].concat();
    assert_eq!(asks.asked("moves.test"), later);
    assert_eq!(c.decided("ws://moves.test").await.3, Some(now));
    let tested = c.decided("ws://moves.test/x").await.3;
    assert_eq!(tested, Some(now + 31 * DAY));

    // The documents, once the copy of the registry holds the relays and the map the decisions.
    let later = now + 32 * DAY;
    reconcile::relays(c.db.store()).await.unwrap();
    canon::daily(c.db.store(), at(later)).await.unwrap();
    let reader = c.db.store_as(&c.db.reader().await).await;
    let collect = lookup::Collect {
        runs: true,
        networks: bigbrotr_core::url::Network::ALL.to_vec(),
        own_hosts: Default::default(),
        relays: lookup::Relays::Discovered,
    };
    let doc = async |u: &str| {
        lookup::relay(&reader, &url(u), &collect, later)
            .await
            .unwrap()
    };
    let one = doc("wss://moves.test").await;
    assert_eq!(one.aliases, ["ws://moves.test", "ws://moves.test/x"]);
    assert_eq!(one.twin, None);
    let two = doc("wss://woken.test").await;
    assert_eq!(two.aliases, Vec::<String>::new());
    assert_eq!(two.twin.as_deref(), Some("ws://woken.test"));
}

// Property (race): a verdict whose reference became an alias while the test ran is not written: no attempt counted, and
// the next pass compares with the relay that the reference stands for, also where the answers of the old one are still
// kept. Source of truth: docs/spec/census.md#alias-row ("only while its reference is `active`"); rows by SQL.
#[tokio::test]
async fn a_reference_that_changes_drops_the_verdict() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let y = "ws://race.test/y";
    let new = c.put(active("wss://race.test")).await;
    let was = c
        .put(Row {
            decided: Some(("live-v1", T0 - DAY, T0 + DAY)),
            ..active("ws://race.test")
        })
        .await;
    asks.copies(&[y]);
    *asks.meanwhile.lock().unwrap() = Some((
        y.into(),
        format!(
            "UPDATE relay_url SET state = 'alias', alias_of = {}, alias_method = 'live-v1' WHERE id = {}",
            new.0, was.0
        ),
    ));
    c.candidates(&[y]).await;
    c.validate(&tester, T0).await;
    let asked = |of: &str| {
        [
            "made-up ws://race.test/bb-".to_owned(),
            format!("one {of}"),
            format!("one {y}"),
        ]
    };
    assert_eq!(asks.asked("race.test"), asked("ws://race.test"));
    assert_eq!(c.relay(y).await, None);
    assert_eq!(c.tests(y).await, []);
    let waits = Some((0, Some(T0), "waiting".into()));
    assert_eq!(c.candidate(y).await, waits);
    c.validate(&tester, T0 + 5 * MIN).await;
    assert_eq!(asks.asked("race.test"), asked("wss://race.test"));
    assert_eq!(c.state(y).await, Some(("alias".into(), Some(new))));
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
// budget nothing: their host has one connection left, and the next one a minute later, which is when the test comes back.
// Source of truth: docs/spec/collect.md#limits (a connection that never reached the relay is given back; one back each
// minute); the time by hand: 59 of the 60 of a host are back in 59 min.
#[tokio::test]
async fn a_comparison_with_no_room_costs_nothing() {
    let c = Census::new().await;
    let net = on_paths(1, vec![(At::Default, 0)]).await;
    let root = format!("ws://room.test:{}", net.addr(0).port());
    let dialer = c.net(&["room.test"]).await;
    let of = c.put(active(&root)).await;
    let full = at(T0 + 59 * MIN);
    let (db, relay) = (c.db.postgres(), of.0.cast_signed());
    let set =
        "UPDATE host SET conns_full = $2 WHERE id = (SELECT host FROM relay_url WHERE id = $1)";
    assert_eq!(db.execute(set, &[&relay, &full]).await.unwrap(), 1);
    let [url, reference] = [format!("{root}/x"), root].map(|u| canonical(&u).unwrap());
    let sides = [(&url, None), (&reference, Some(of))].map(|(url, relay)| Side { url, relay });
    let held = dialer.content(sides, T0 / 1_000).await;
    assert_eq!(held, Err(Held::Later(at(T0 + MIN))));
    dialer.write_asks().await;
    assert_eq!(net.counters(0).upgrades.len(), 0);
    let get = "SELECT h.conns_full FROM relay_url r JOIN host h ON h.id = r.host WHERE r.id = $1";
    let left: SystemTime = db.query_one(get, &[&relay]).await.unwrap().get(0);
    assert_eq!(left, full);
}

// Property: with 5 events, a path of a replay `CatchAll` relay that gives its document only at `/`, and one that gives it
// on every path, each with a new `created_at_lower_limit` on each request, is an alias of the root by the document: the
// candidate enters as `alias` with one row of the test, one log row and the time of the next test, after 3 `REQ`s, one
// each of the made-up path, the root and the path, and no attempt. A redirect of the document to another host is not
// followed: no document says anything, so the path is a relay. Source of truth: docs/spec/census.md#document-rule and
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
    let net = Server::spawn(Config {
        corpus: notes(5),
        ..config(vec![
            volatile(true),
            volatile(false),
            Hostile::Rebind(Redirect::To(away)),
        ])
    })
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
    assert_eq!(c.state(&paths[2]).await, Some(("active".into(), None)));
    assert_eq!(said(&c, &paths[2]).await, is("random-path", "inconclusive"));
    for i in 0..2 {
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
            "document".to_owned(),
            (5, 5),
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
        assert_eq!(reqs(&net, i), 3, "{path}");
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

/// A host whose known paths `/`, `/a` and `/b` answer a `REQ` with `EOSE`, but `/b` with HTTP 429 where every unknown path
/// answers. It has no document. It keeps the path of each upgrade.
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
        let mut head = [0; 2_048];
        // The head of a request comes in one segment here.
        let n = tcp.peek(&mut head).unwrap_or_default();
        let head = String::from_utf8_lossy(&head[..n]).to_lowercase();
        if !head.contains("upgrade: websocket") {
            // An unread request makes the close a reset, which can take the answer with it.
            let _ = (&tcp).read(&mut [0; 2_048]);
            let _ = (&tcp).write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n");
            return;
        }
        let refused = |status: u16| -> ErrorResponse {
            Response::builder().status(status).body(None).unwrap()
        };
        let mut silent = false;
        #[allow(clippy::result_large_err, reason = "the callback type of tungstenite")]
        let up = accept_hdr(tcp, |req: &Request, answer: Response| {
            let path = req.uri().path().to_owned();
            let mut paths = self.paths.lock().unwrap();
            paths.push(path.clone());
            match (path.as_str(), self.unknown) {
                ("/b", Unknown::Answer) => Err(refused(429)),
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

// Property: a host that refuses a made-up path with HTTP 404 or 403 routes by path: each path that answers is a relay of
// its own, nothing is compared, and the next candidate there costs no connection to a made-up path for 30 days. HTTP
// 429, HTTP 502, a silent upgrade and a failed connection say nothing: the path is a relay, tested again in a day, and
// the next one asks a made-up path again. A refused made-up path pauses its host as every refused answer does, so the
// path is validated after the pause. A URL that answers its own test with HTTP 429 gets no verdict: no relay, no row, no
// attempt counted, and the next attempt after the pause. Source of truth: "The made-up path" of
// docs/spec/census.md#alias-test and the table of #alias-row; the rows read with SQL and the upgrades that the host of
// the test counted.
#[tokio::test]
async fn verdicts() {
    let c = Census::new().await;
    let cases = [
        ("notfound.test", Unknown::Status(404), true, false),
        ("forbidden.test", Unknown::Status(403), true, true),
        ("busy.test", Unknown::Status(429), false, true),
        ("broken.test", Unknown::Status(502), false, false),
        ("silent.test", Unknown::Silent, false, false),
        ("dropped.test", Unknown::Drop, false, false),
    ];
    let mut hosts: Vec<&str> = cases.iter().map(|k| k.0).collect();
    hosts.push("limited.test");
    let dialer = c.net(&hosts).await;
    let tester = Tester::new(&dialer);
    let mut gates = Vec::new();
    for (host, unknown, by_path, paused) in cases {
        let (port, gate) = Gate::spawn(unknown);
        let root = c.put(active(&format!("ws://{host}:{port}"))).await;
        let first = format!("ws://{host}:{port}/a");
        c.candidates(&[&first]).await;
        gates.push((host, port, gate, root, by_path, paused));
    }
    let (port, limited) = Gate::spawn(Unknown::Answer);
    c.put(active(&format!("ws://limited.test:{port}"))).await;
    let refused = format!("ws://limited.test:{port}/b");
    c.candidates(&[&refused]).await;

    // The first pause after a refused answer is a minute long.
    let pause = 5 * MIN;
    c.validate(&tester, T0).await;
    c.validate(&tester, T0 + pause).await;
    assert_eq!(limited.upgrades("/b").0, 1, "the answers are kept");
    assert_eq!(c.relay(&refused).await, None);
    assert_eq!(c.tests(&refused).await, []);
    let (attempts, next, status) = c.candidate(&refused).await.unwrap();
    assert_eq!((attempts, status.as_str()), (0, "waiting"));
    assert!(next.is_some_and(|n| n > T0 + pause), "{next:?}");

    for (host, port, ..) in &gates {
        let next = format!("ws://{host}:{port}/b");
        c.candidates(&[&next]).await;
    }
    c.validate(&tester, T0 + 2 * DAY).await;
    c.validate(&tester, T0 + 2 * DAY + pause).await;
    for (host, port, gate, root, by_path, paused) in &gates {
        let first = if *paused { T0 + pause } else { T0 };
        // Only a made-up path that is asked again is refused again.
        let second = if *paused && !by_path { pause } else { 0 };
        for (path, time) in [("a", first), ("b", T0 + 2 * DAY + second)] {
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

    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let (late, now) = ("wss://late.test/x", T0 + 3 * DAY);
    c.put(active("wss://late.test")).await;
    asks.shows
        .put(late, vec![Err(Held::Later(at(now + 5 * MIN)))]);
    c.candidates(&[late]).await;
    c.validate(&tester, now).await;
    assert_eq!(c.relay(late).await, None);
    assert_eq!(c.tests(late).await, []);
    assert_eq!(
        c.candidate(late).await,
        Some((0, Some(now + 5 * MIN), "waiting".into()))
    );
}

/// The census dialer with the URLs of an endpoint sent to a listener of replay, which has no TLS and no port 80.
struct Listeners<'a> {
    net: &'a Net<Fixed>,
    /// The start of a URL, and that of its listener.
    of: Vec<(String, String)>,
}

impl Listeners<'_> {
    fn on(&self, u: &RelayUrl) -> RelayUrl {
        let to = self.of.iter().find_map(|(from, to)| {
            Some(format!("{to}{}", u.as_str().strip_prefix(from.as_str())?))
        });
        url(&to.unwrap())
    }
}

impl Asks for Listeners<'_> {
    fn dials(&self, _: Network) -> bool {
        true
    }

    async fn attempt(&self, url: &RelayUrl, at_ms: i64) -> Outcome {
        self.net.attempt(&self.on(url), at_ms).await
    }

    async fn room(&self, url: &RelayUrl) -> Result<(), Held> {
        self.net.room(&self.on(url)).await
    }

    async fn random(&self, url: &RelayUrl, until: i64) -> Result<Path, Held> {
        self.net.random(&self.on(url), until).await
    }

    async fn document(&self, url: &RelayUrl) -> Result<Document, Held> {
        self.net.document(&self.on(url)).await
    }

    async fn answer(&self, side: Side<'_>, until: i64) -> Shown {
        let url = self.on(side.url);
        self.net.answer(Side { url: &url, ..side }, until).await
    }

    async fn content(&self, sides: [Side<'_>; 2], until: i64) -> Result<Option<[Answer; 2]>, Held> {
        let urls = sides.each_ref().map(|s| self.on(s.url));
        let [one, other] = &urls;
        let [a, b] = sides;
        let sides = [Side { url: one, ..a }, Side { url: other, ..b }];
        self.net.content(sides, until).await
    }

    fn changed(&self) -> HashSet<u32> {
        self.net.changed()
    }
}

// Property: a `ws` candidate and its `active` `wss` twin on the two listeners of a replay `TwoPorts` relay: one relay on
// both is an alias by its events, with an empty `catch_all`; other events on the second listener, or an `AUTH` challenge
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
        of: Vec::new(),
    };
    let mut twins = Vec::new();
    for (i, host) in hosts.into_iter().enumerate() {
        let on = |port: u16| format!("ws://{host}:{port}");
        let second = net.second_addr(i).unwrap().port();
        asks.of
            .push((format!("ws://{host}"), on(net.addr(i).port())));
        asks.of.push((format!("wss://{host}"), on(second)));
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

/// Every name is on 127.0.0.1. The second lookup of a comparison ends once 4 sockets are open, all that the address has,
/// or after 500 ms where fewer can be.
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
        if nth > 1 {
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
// comparison ask for together, all end, and never more than 4 sockets are open at once. Source of truth:
// docs/spec/census.md#pace, rule 3 (4 sockets of the census per address); the open connections in the table of the
// kernel, read at each upgrade.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn comparisons_share_an_address() {
    let c = Census::new().await;
    let sockets = Arc::new(Sockets::default());
    let dialer = c
        .net_on(SecondLate {
            seen: Mutex::default(),
            sockets: Arc::clone(&sockets),
        })
        .await;
    let mut sides = Vec::new();
    for i in 0..12 {
        let port = Gate::counted(Unknown::Answer, &sockets).0;
        let root = format!("ws://h{i}.test:{port}");
        let relay = c.put(active(&root)).await;
        sides.push([(url(&format!("{root}/a")), None), (url(&root), Some(relay))]);
    }
    let comparisons = sides.iter().map(|sides| {
        let sides = sides
            .each_ref()
            .map(|(url, relay)| Side { url, relay: *relay });
        dialer.content(sides, T0 / 1_000)
    });
    let all = futures_util::future::join_all(comparisons);
    let ended = tokio::time::timeout(Duration::from_secs(60), all)
        .await
        .expect("the comparisons wait for each other");
    for answers in ended {
        assert_eq!(answers, Ok(Some([answer("", 0..0), answer("", 0..0)])));
    }
    let most = sockets.most.load(Ordering::SeqCst);
    assert!((2..=4).contains(&most), "{most}");
}

// Property: the rows of the tests of a round are one insert into ClickHouse, however many tests its passes made: here two
// for each of 12 hosts, a made-up path and the test of the alias, and that of a candidate. The registry says each
// verdict before the round ends, at the time that the row of its test has. A round with no test inserts nothing. The
// run reads the verdicts of the rule before once for all its passes. Source of truth: docs/spec/census.md#alias-journal
// and #alias-retest; `system.query_log` as the admin user, and the rows of both engines.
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
    let reads = "query LIKE 'SELECT url FROM alias_tests%'";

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
                    "SELECT max(l.at) FROM relay_state_log l JOIN relay_url r ON r.id = l.relay_url_id WHERE r.url = $1",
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

/// `n` events (`notes`) on each relay of `ports`, which share one listener.
async fn on_paths(n: usize, ports: Vec<(At, usize)>) -> Handle {
    let config = Config {
        corpus: notes(n),
        relays: ports.len(),
        ..config(Vec::new())
    };
    Server::spawn_with_paths(config, vec![ports]).await.unwrap()
}

/// The requests that relay `i` of `net` received on a made-up path, upgrades and `GET`s.
fn random_requests(net: &Handle, i: usize) -> usize {
    let http = net.counters(i).http;
    http.iter().filter(|r| r.path.contains("/bb-")).count()
}

// Property: on a host of the haven form with fewer than 10 events, `/x` and `/inbox/x`, which reach the relay of the
// root, are aliases of the root by the document, each with one version of the relay map; `/inbox`, which gives
// another document and the same events, is an `active` relay with an undecided test. Each `REQ` of a comparison to
// the root is in its day counters; a candidate has none. The `endpoint` row holds what the made-up path answered.
// Source of truth: docs/spec/census.md#document-rule (haven gives another document on each real path) and
// docs/spec/code.md#replay-paths; docs/spec/collect.md#limits (the refusal measure); the rows read with SQL and the
// upgrades that the replay relays counted.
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
    c.validate(&tester, T0).await;
    dialer.write_asks().await;
    let http = net.counters(0).http;
    let to_root = |r: &&HttpRequest| r.path == "/" && r.header("upgrade").is_some();
    let requests: i32 =
        c.db.postgres()
            .query_one(
                "SELECT requests_day FROM relay_status WHERE relay_url_id = $1",
                &[&of.0.cast_signed()],
            )
            .await
            .unwrap()
            .get(0);
    assert!(requests > 0);
    assert_eq!(
        usize::try_from(requests).unwrap(),
        http.iter().filter(to_root).count()
    );
    // Each test waits until the root has the connections that it needs.
    for pass in 1..=8 {
        c.validate(&tester, T0 + pass * 15 * MIN).await;
    }

    let [x, inbox, below] = &paths;
    for (path, state, step, verdict) in [
        (x, "alias", "document", "alias"),
        (inbox, "active", "content", "inconclusive"),
        (below, "alias", "document", "alias"),
    ] {
        let target = (state == "alias").then_some(of);
        assert_eq!(c.state(path).await, Some((state.into(), target)), "{path}");
        let rows = c.tests(path).await;
        let [row] = &rows[..] else {
            panic!("{path}: {rows:?}")
        };
        assert_eq!(
            (row.step.as_str(), row.verdict.as_str(), row.n),
            (step, verdict, (6, 6)),
            "{path}"
        );
        assert_eq!(row.doc_relay == row.doc_ref, state == "alias", "{path}");
    }
    let doc = c.tests(x).await[0].doc_ref.clone();
    assert!(doc.is_some());
    let step1 = c.step1(&root, "").await.unwrap();
    assert_eq!(
        (step1.0, step1.2, step1.3, step1.4),
        (Some(true), Some(String::new()), Some(true), doc)
    );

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
                .query("SELECT relay_id FROM relay_of_url WHERE relay_url_id = ? ORDER BY version")
                .bind(id.0)
                .fetch_all()
                .await
                .unwrap();
        assert_eq!(versions, [of.0], "{path}");
    }
}

// Property: other events are never an alias, whatever the documents say. The relay of this host gives other events at each
// request; `/x` reaches it, and `/private` is another relay there with events of its own. All give one document. Both
// enter as relays and stay so at their next tests, and nobody loses `/private` to a document that it shares. Source of
// truth: "A document alone never decides" of docs/spec/census.md#alias-test; the answers made here; rows by SQL.
#[tokio::test]
async fn other_events_are_never_an_alias() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let root = "wss://changes.test";
    let [x, private, made_up] = ["/x", "/private", "/bb-"].map(|p| format!("{root}{p}"));
    for (n, url) in (0_u16..).zip([root, &made_up, &x]) {
        let events = |request: u16| 1_000 * n + 20 * request..1_000 * n + 20 * (request + 1);
        let each = (0..50).map(|request| Ok(Some(answer("", events(request)))));
        asks.shows.put(url, each.collect());
    }
    asks.show(&private, answer("", 5_000..5_020));
    for url in [root, &made_up, &x, &private] {
        asks.doc(url, Document::Of([1; 32]));
    }
    c.put(active(root)).await;
    c.candidates(&[&x, &private]).await;
    c.validate(&tester, T0).await;
    for month in 0..3 {
        c.retest(&tester, T0 + 5 * MIN + month * MONTH).await;
        for url in [root, &x, &private] {
            assert_eq!(c.state(url).await, Some(("active".into(), None)), "{url}");
        }
    }
    assert_eq!(said(&c, &private).await.1, "separate");
}

// Property: two relays of one host with one document, as two of one program have it, are two relays when their events
// differ, whichever of them, or which made-up path, was tested first. Source of truth: "A document alone never decides" of
// docs/spec/census.md#alias-test; the events of the two replay relays, which share none; rows by SQL.
#[tokio::test]
async fn one_document_is_no_proof() {
    let c = Census::new().await;
    let net = on_paths(0, vec![(At::Default, 0), (At::Exact("/private".into()), 1)]).await;
    let events = notes(60);
    for (relay, events) in events.chunks(30).enumerate() {
        for event in events {
            net.publish(relay, event.clone());
        }
        net.set_nip11(relay, Some(serde_json::json!({"name": "the default"})));
    }
    let port = net.addr(0).port();
    let dialer = c.net(&["one.test", "two.test"]).await;
    let tester = Tester::new(&dialer);
    for (host, [first, then]) in [
        ("one.test", ["/private", "/x"]),
        ("two.test", ["/x", "/private"]),
    ] {
        let root = format!("ws://{host}:{port}");
        let of = c.put(active(&root)).await;
        c.candidates(&[&format!("{root}{first}")]).await;
        c.validate(&tester, T0).await;
        c.candidates(&[&format!("{root}{then}")]).await;
        c.validate(&tester, T0 + HOUR).await;
        let private = c.state(&format!("{root}/private")).await;
        assert_eq!(private, Some(("active".into(), None)), "{host}");
        let x = c.state(&format!("{root}/x")).await;
        assert_eq!(x, Some(("alias".into(), Some(of))), "{host}");
    }
}

// Property: one look that fails of the relay that a made-up path reaches makes no second relay of it. The root has events of
// its own; the made-up paths reach `/main`, which has an alias there. At the first test `/main` gives no answer, or other
// events once; from then on it answers as ever, and an address named after that test is its alias in the next pass, not
// an undecided relay for a day. Source of truth: "The relay that it reaches" of
// docs/spec/census.md#alias-test; rows by SQL.
#[tokio::test]
async fn one_failed_look_makes_no_second_relay() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let mut hosts = Vec::new();
    for (host, first) in [("silent", Ok(None)), ("moved", Ok(Some(overlap(7))))] {
        let root = format!("wss://{host}.test");
        let paths = ["/main", "/old", "/copy", "/next"];
        let [main, old, copy, next] = paths.map(|p| format!("{root}{p}"));
        c.put(active(&root)).await;
        asks.show(&root, answer("", 500..520));
        let of = c.put(active(&main)).await;
        asks.shows
            .put(&main, vec![first, Ok(Some(answer("", 0..20)))]);
        c.put(alias_of(&old, of)).await;
        asks.copies(&[&old, &copy, &next]);
        c.candidates(&[&copy]).await;
        hosts.push((of, [main, old, copy], next));
    }
    c.validate(&tester, T0).await;
    for (of, _, next) in &hosts {
        c.candidates(&[next]).await;
        c.validate(&tester, T0 + 5 * MIN).await;
        assert_eq!(c.state(next).await, Some(("alias".into(), Some(*of))));
    }
    for day in 0..3 {
        c.retest(&tester, T0 + 5 * MIN + day * DAY).await;
    }
    for (of, [main, old, copy], _) in hosts {
        assert_eq!(c.state(&main).await, Some(("active".into(), None)));
        for url in [old, copy] {
            assert_eq!(
                c.state(&url).await,
                Some(("alias".into(), Some(of))),
                "{url}"
            );
        }
    }
}

// Property: the document of a made-up path is that of today. The made-up paths of the host had the document of the root;
// from the next month on they have another one, and `/private` has that of the root. All refuse a reader. Source of truth:
// docs/spec/census.md#document-rule ("each by an answer of the host") and #kept-answers; rows by SQL.
#[tokio::test]
async fn the_document_of_a_made_up_path_is_that_of_today() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let host = "wss://changed.test";
    let [early, private, made_up] = ["/early", "/private", "/bb-"].map(|p| format!("{host}{p}"));
    c.put(active(host)).await;
    for url in [host, &early, &private, &made_up] {
        asks.show(url, answer("auth-required", 0..0));
        asks.doc(url, Document::Of([1; 32]));
    }
    c.candidates(&[&early]).await;
    c.validate(&tester, T0).await;
    assert_eq!(c.state(&early).await.unwrap().0, "alias");
    asks.doc(&made_up, Document::Of([2; 32]));
    c.retest(&tester, T0 + MONTH).await;
    c.candidates(&[&private]).await;
    c.validate(&tester, T0 + MONTH + DAY).await;
    assert_eq!(c.state(&private).await, Some(("active".into(), None)));
}

/// What the others take of the relay `of` in the pass `pass`, one each 5 min from `T0`: 2 checks and 1 connection of live
/// an hour, and 4 of history while more than the 6 of live are left.
async fn others_take(c: &Census, others: &Coordination, of: RelayId, pass: i64) {
    let now = at(T0 + pass * 5 * MIN);
    let sql = "SELECT conns_full FROM relay_status WHERE relay_url_id = $1";
    let row =
        c.db.postgres()
            .query_opt(sql, &[&of.0.cast_signed()])
            .await
            .unwrap();
    let spent: Option<SystemTime> = row.and_then(|r| r.get(0));
    let history = pass % 3 == 0 && RELAY_CONNS.room_at(spent, now, 6).is_ok();
    if history || [1, 5, 7].contains(&(pass % 12)) {
        others.count_connection(of, now).await.unwrap();
    }
}

// Property: beside a collect that uses the budget of the root, a path with events of its own is a relay within hours, also
// where no known relay is what a made-up path reaches, so that its test and its validation do not fit in one budget: the
// answers of the made-up path are still there when the test comes back. In each hour the others take 2 checks, 1
// connection of live and up to 4 of history. Source of truth: docs/spec/census.md#kept-answers, docs/spec/collect.md#limits
// (12 connections, one back each 5 min; 4 dials of history an hour); the state read with SQL.
#[tokio::test]
async fn a_relay_of_its_own_enters_beside_a_busy_root() {
    let c = Census::new().await;
    let ports = [At::Default, At::Exact("/".into()), At::Exact("/a".into())];
    let ports = ports.into_iter().enumerate().map(|(i, at)| (at, i));
    let net = on_paths(0, ports.collect()).await;
    for (relay, events) in notes(60).chunks(30).enumerate() {
        for event in events {
            net.publish(relay + 1, event.clone());
        }
    }
    let root = format!("ws://busy.test:{}", net.addr(0).port());
    let dialer = c.net(&["busy.test"]).await.beside_live(true);
    let tester = Tester::new(&dialer);
    let of = c.put(active(&root)).await;
    let a = format!("{root}/a");
    c.candidates(&[&a]).await;
    let others = Coordination::connect(&c.db.postgres_url()).await.unwrap();
    let mut entered = None;
    for pass in 0..12 * 12 {
        let now = T0 + pass * 5 * MIN;
        others_take(&c, &others, of, pass).await;
        c.validate(&tester, now).await;
        if c.state(&a).await.is_some() {
            entered = Some(now - T0);
            break;
        }
    }
    assert!(entered.is_some_and(|ms| ms <= 4 * HOUR), "{entered:?}");
}

// Property: a relay with events of its own enters beside a host in normal use, below another parent path of a host that
// routes by path, and beside the root of a catch-all one: the root has 2 checks, 1 connection of live and up to 4 of history
// an hour, and the network names two new paths of the host an hour, as many as the cap of a day lets in. Source of truth:
// docs/spec/census.md#alias-room and #sources (50 names a day); the state read with SQL.
#[tokio::test]
async fn names_on_a_host_hold_no_relay_back() {
    let mut times = Vec::new();
    for (host, unknown, path) in [
        ("paths.test", At::Exact("/".into()), "/sub/x"),
        ("answers.test", At::Default, "/private"),
    ] {
        let c = Census::new().await;
        let net = on_paths(0, vec![(unknown, 0), (At::Exact(path.into()), 1)]).await;
        for (relay, events) in notes(60).chunks(30).enumerate() {
            for event in events {
                net.publish(relay, event.clone());
            }
        }
        let root = format!("ws://{host}:{}", net.addr(0).port());
        let dialer = c.net(&[host]).await.beside_live(true);
        let tester = Tester::new(&dialer);
        let of = c.put(active(&root)).await;
        let x = format!("{root}{path}");
        let others = Coordination::connect(&c.db.postgres_url()).await.unwrap();
        let named = async |name: &str, ms: i64| {
            let seeds = validate::seeds(&[url(name)], ms);
            c.lock.seed(&seeds, name, at(ms)).await.unwrap();
        };
        let mut entered = None;
        for pass in 0..24 * 12 {
            let now = T0 + pass * 5 * MIN;
            others_take(&c, &others, of, pass).await;
            if pass % 6 == 0 {
                named(&format!("{root}/name{pass}"), now).await;
            }
            if pass == 24 {
                named(&x, now).await;
            }
            c.validate(&tester, now).await;
            if c.state(&x).await.is_some() {
                entered = Some(now - T0 - 120 * MIN);
                break;
            }
        }
        times.push((host, entered.map(|ms| ms / MIN)));
    }
    assert!(
        times.iter().all(|(_, m)| m.is_some_and(|m| m <= 240)),
        "{times:?}"
    );
}

// Property: the first address that shows what a made-up path shows enters, also when its validation has to wait for room:
// what its test learned is still there then. The root has events of its own, every other path of the host reaches one relay
// more, and in each hour others take 2 checks, 1 connection of live and up to 4 of history. The next address of that relay
// is its alias. Source of truth: docs/spec/census.md#kept-answers; the state read with SQL and the made-up paths that the
// replay relay counted.
#[tokio::test]
async fn the_relay_of_the_made_up_path_enters_beside_a_busy_root() {
    let c = Census::new().await;
    let net = on_paths(0, vec![(At::Exact("/".into()), 0), (At::Default, 1)]).await;
    for (relay, events) in notes(60).chunks(30).enumerate() {
        for event in events {
            net.publish(relay, event.clone());
        }
    }
    let root = format!("ws://unknown.test:{}", net.addr(0).port());
    let dialer = c.net(&["unknown.test"]).await.beside_live(true);
    let tester = Tester::new(&dialer);
    let of = c.put(active(&root)).await;
    let [x, y] = ["x", "y"].map(|p| format!("{root}/{p}"));
    let others = Coordination::connect(&c.db.postgres_url()).await.unwrap();
    // The budget of the root as 5 connections in one minute leave it.
    for _ in 0..5 {
        others.count_connection(of, at(T0)).await.unwrap();
    }
    c.candidates(&[&x]).await;
    let mut entered = None;
    for pass in 0..12 * 12 {
        others_take(&c, &others, of, pass).await;
        c.validate(&tester, T0 + pass * 5 * MIN).await;
        if c.state(&x).await.is_some() {
            entered = Some(pass * 5);
            break;
        }
    }
    let made_up = random_requests(&net, 1);
    assert!(entered.is_some_and(|m| m <= 240), "{entered:?}");
    assert!(made_up <= 2, "{made_up}");
    c.candidates(&[&y]).await;
    for pass in 0..12 {
        c.validate(&tester, T0 + 12 * HOUR + pass * 5 * MIN).await;
    }
    let of = c.relay(&x).await.unwrap().0;
    assert_eq!(c.state(&y).await, Some(("alias".into(), Some(of))));
}

// Property: an alias of before that shows what a made-up path shows, and not what the root does, is a relay after one
// validation; one that waits asks nothing else again. Source of truth: docs/spec/census.md#kept-answers; what the recorded
// relays were asked, and the state read with SQL.
#[tokio::test]
async fn an_alias_that_waits_for_its_validation_asks_nothing_again() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let [root, x, made_up] = ["", "/x", "/bb-"].map(|p| format!("wss://before.test{p}"));
    let of = c.put(active(&root)).await;
    asks.show(&root, answer("", 0..20));
    asks.show(&made_up, answer("", 40..60));
    asks.show(&x, answer("", 40..60));
    let later = Outcome::Later(at(T0 + 5 * MIN));
    asks.attempts.put(&x, vec![later, Outcome::Passed]);
    c.put(alias_of(&x, of)).await;
    c.retest(&tester, T0).await;
    assert_eq!(c.state(&x).await, Some(("alias".into(), Some(of))));
    asks.asked("before.test");
    c.retest(&tester, T0 + 5 * MIN).await;
    assert_eq!(asks.asked("before.test"), [format!("attempt {x}")]);
    assert_eq!(c.state(&x).await, Some(("active".into(), None)));
}

// Property: a document of the made-up path that did not come decides nothing for the address that asked for it, and
// nothing for the next one, which asks again. The root has events of its own, the made-up paths reach an empty relay, and
// so do three addresses. Source of truth: "HTTP 429, a status of 500 or more or no answer says nothing of a document" of
// docs/spec/census.md#document-rule; the state read with SQL.
#[tokio::test]
async fn a_document_that_did_not_come_is_asked_again() {
    let c = Census::new().await;
    let asks = Recorded::new(&c.db);
    let tester = Tester::new(&asks);
    let root = "wss://late-document.test";
    let [a, b, d, made_up] = ["/a", "/b", "/d", "/bb-"].map(|p| format!("{root}{p}"));
    c.put(active(root)).await;
    asks.show(root, answer("", 0..20));
    for url in [&a, &b, &d, &made_up] {
        asks.show(url, answer("", 0..0));
        asks.doc(url, Document::Of([1; 32]));
    }
    asks.doc(&made_up, Document::Unknown);
    c.candidates(&[&a]).await;
    c.validate(&tester, T0).await;
    assert_eq!(said(&c, &a).await.1, "inconclusive");
    asks.doc(&made_up, Document::Of([1; 32]));
    c.candidates(&[&b, &d]).await;
    c.validate(&tester, T0 + 5 * MIN).await;
    let states = [c.state(&a).await, c.state(&b).await, c.state(&d).await];
    let active = Some(("active".to_owned(), None));
    let of_b = c.relay(&b).await.unwrap().0;
    assert_eq!(
        states,
        [active.clone(), active, Some(("alias".into(), Some(of_b)))]
    );
}

// Property: a `ws` path whose `wss` twin is another relay gets its path test after its pair test, on a host that nobody
// else asks. Source of truth: "The pair test" of docs/spec/census.md#alias-test; the state read with SQL.
#[tokio::test]
async fn a_path_test_follows_a_pair_test() {
    let c = Census::new().await;
    let events = notes(60);
    let plain = on_paths(0, vec![(At::Default, 0)]).await;
    let tls = on_paths(0, vec![(At::Default, 0), (At::Exact("/p".into()), 1)]).await;
    for event in &events[..20] {
        plain.publish(0, event.clone());
    }
    for event in &events[20..40] {
        tls.publish(0, event.clone());
    }
    for event in &events[40..] {
        tls.publish(1, event.clone());
    }
    let dialer = c.net(&["two.test"]).await.beside_live(true);
    let to = |net: &Handle| format!("ws://two.test:{}", net.addr(0).port());
    let asks = Listeners {
        net: &dialer,
        of: vec![
            ("ws://two.test".into(), to(&plain)),
            ("wss://two.test".into(), to(&tls)),
        ],
    };
    let tester = Tester::new(&asks);
    c.put(active("wss://two.test")).await;
    let of = c.put(active("ws://two.test")).await;
    c.put(active("wss://two.test/p")).await;
    c.candidates(&["ws://two.test/p"]).await;
    for pass in 0..12 {
        c.validate(&tester, T0 + pass * 5 * MIN).await;
    }
    let alias = Some(("alias".into(), Some(of)));
    assert_eq!(c.state("ws://two.test/p").await, alias);
}

// Property: on a host that answers 404 at the root and one relay on every path below `/relay`, the made-up path of
// `/relay/x` is one below `/relay`, and makes it an alias of `/relay`; the endpoint test at the root adds the row of the
// root, which routes by path. A second candidate there costs its own connection alone. Source of truth: "The made-up
// path" and "The parent path" of docs/spec/census.md#alias-test; the rows read with SQL and the requests that the replay
// relay counted.
#[tokio::test]
async fn parent_path() {
    let c = Census::new().await;
    let net = on_paths(60, vec![(At::Below("/relay".into()), 0)]).await;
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
    let step1 = Some((Some(true), Some(T0), Some(String::new()), Some(true), None));
    assert_eq!(c.step1(&host, "/relay").await, step1);
    assert_eq!(c.step1(&host, "").await, None);
    assert_eq!(random_requests(&net, 0), 1, "events decide, no document");

    let dials = net.counters(0).http.len();
    c.candidates(&[&y]).await;
    c.validate(&tester, T0 + 15 * MIN).await;
    assert_eq!(c.state(&y).await, alias);
    assert_eq!(net.counters(0).http.len(), dials + 1);

    c.retest(&tester, T0 + HOUR).await;
    let by_path = Some((Some(false), Some(T0 + HOUR), None, None, None));
    assert_eq!(c.step1(&host, "").await, by_path);
    assert_eq!(c.step1(&host, "/relay").await, step1);
}

// Property: the re-tests below `/relay` compare with a made-up path below it; when the host then answers 404 to a path
// there that it does not know, each alias there is due: `/relay/x`, now a real path, is validated again and becomes
// `active` with its id, and `/relay/y`, which gets the 404 itself, fails its validation, so it stays an alias. Source of
// truth: "Routes by path" of docs/spec/census.md#alias-retest; the rows read with SQL.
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

    // Each test waits until the relay has the connections that it needs.
    let retests = async |from: i64| {
        for pass in 0..=8 {
            c.retest(&tester, from + pass * 15 * MIN).await;
        }
    };
    retests(T0).await;
    let alias = Some(("alias".to_owned(), Some(of)));
    for path in [&x, &y] {
        assert_eq!(c.state(path).await, alias, "{path}");
        assert_eq!(said(&c, path).await, is("document", "alias"), "{path}");
    }
    let of_made_up = said(&c, &format!("{relay}/bb-")).await;
    assert_eq!(of_made_up, is("document", "alias"));

    let not_found = Hostile::Refuse(Refusal::Upgrade {
        status: 404,
        retry_after_s: None,
        headers: Vec::new(),
    });
    net.set_hostile(1, Some(not_found)).unwrap();
    retests(T0 + MONTH).await;
    let step1 = c.step1(&relay, "/relay").await.unwrap();
    assert_eq!(step1.0, Some(false), "it routes by path now");
    let (now, decided) = c.relay(&x).await.unwrap();
    assert_eq!((now, decided.0.as_str(), decided.1), (id, "active", None));
    for path in [&x, &y] {
        assert_eq!(said(&c, path).await, is("random-path", "separate"));
    }
    assert_eq!(c.state(&y).await, alias);
}
