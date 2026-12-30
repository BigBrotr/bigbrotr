//! The runs of the alias test: before the validation of a candidate (docs/spec/census.md#validation) and the re-tests of
//! a pass (docs/spec/census.md#alias-retest).
//!
//! A pass reads the registry rows of a host again before each of its tests, so a test stands on what the one before
//! wrote; the tests of one host go one after the other, at most `PARALLEL` hosts at once. Each verdict is written as
//! soon as its test ends, on the session of the census lock, and only while its references are `active`
//! (`store::alias`). A test that a pause, a refused answer or the budget stops (`Held`) ends the pass on its host: it
//! runs again in the first pass after the pause, or once the budget is back.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use bigbrotr_core::pace::RELAY_CONNS;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{RelayId, unix_ms};
use bigbrotr_store::Store;
use bigbrotr_store::alias::{AliasTest, Decision, Step, Verdict, Was, Wrote};
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::chain::Clock;
use bigbrotr_store::pg::rows::endpoint::{Endpoint, Random, Step1};
use bigbrotr_store::pg::{EndpointKey, RelayEndpoint, State};
use futures_util::StreamExt;

use super::plan::{self, Ladder, Memory, Task, View};
use super::{Answer, Asks, Comparison, Document, Held, Path, Side, UNTIL_S, by_document, compare};
use crate::Error;
use crate::catch_all::{NO_RESULT_MS, RETEST_MS, is_due, random_path};
use crate::checks::{PARALLEL, system_time};
use crate::part::Use;
use crate::validate::{LADDER_MS, Outcome};

/// A pass on a host starts no test, and a validation pass no attempt, this much after the pass began (start value): a
/// host with thousands of paths takes minutes for each, and the hosts of the next pass wait for this one.
pub const PASS_MS: i64 = 300_000;
/// What a made-up path and its relay answered serves the tests of the endpoint this long (start value,
/// docs/spec/census.md#kept-answers). A test with no room waits an hour at most (`Held::until_ms`), so it finds them when
/// it comes back.
const KEPT_MS: i64 = 7_200_000;
/// The endpoints with kept answers, at most (start value): 5 MB.
const KEPT: usize = 1_000;
/// The connections of the relay that a path test takes: one to the URL, and two for a second look.
const PATH_CONNS: usize = 3;
/// Those of one that asks a made-up path and its relay first. With the 7 of the validation after it they are the whole
/// budget: so a test that finds no kept answers can end in one go, however often they are lost.
const ASK_CONNS: usize = 2 + PATH_CONNS;
/// Those of a pair test, whose looks are two each.
const PAIR_CONNS: usize = 4;
/// The relays of an endpoint that a made-up path is compared with, at most (start value).
const ASKED: usize = 4;
/// Those of them that get a second look when none shows the same, at most (start value): the reference, and the relay with
/// aliases there.
const SECOND: usize = 2;

/// The alias tests of a census run, and what the run keeps of them.
pub struct Tester<'a, A> {
    pub(crate) asks: &'a A,
    memory: Mutex<Memory>,
    kept: Mutex<HashMap<EndpointKey, Shown>>,
}

/// A URL of a test, with what it showed there.
#[derive(Clone)]
struct Shows {
    url: RelayUrl,
    relay: Option<RelayId>,
    /// Its checks store its document. An alias has none: what is stored of it is of the time when it was a relay.
    checked: bool,
    answer: Answer,
    /// `None`: no test needed it yet.
    document: Option<Document>,
}

/// What a made-up path of an endpoint and parent path shows, and the relay that it reaches: kept, so that a URL is
/// compared at the cost of its own connection (docs/spec/census.md#kept-answers).
#[derive(Clone)]
struct Shown {
    at_ms: i64,
    /// The `until` of the answers.
    until: i64,
    random: Shows,
    /// The relay of the endpoint that shows the same; `None`: none of those that were asked does.
    relay: Option<Shows>,
}

/// What the made-up paths say of an endpoint and parent path.
enum Says {
    /// The host refuses them, known since this time: it routes by path.
    ByPath(i64),
    Nothing,
    Kept(Box<Shown>),
    /// Asked in this test, which goes on with the room that it began with.
    Shows(Box<Shown>),
}

/// The relay that a made-up path reaches.
enum Reached {
    Relay(Box<Shows>),
    /// None of those that were asked.
    None,
    /// One of them says nothing now, so nobody can say that it is another.
    Silent,
}

/// The made-up path of a comparison, whose document counts beside the two of it.
enum Made<'a> {
    /// There is none, or it is the other side of the comparison.
    No,
    /// The compared URL itself.
    Itself,
    Path(&'a mut Shows),
}

/// The sides of a comparison that are asked now; what the other one answered is kept.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Url,
    Other,
    /// At the same moment.
    Both,
}

/// The URL that a test is about.
struct Who {
    shows: Shows,
    key: EndpointKey,
    /// The wait after a test that decides nothing.
    undecided_ms: i64,
}

/// A test that a URL gets.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Test {
    Pair,
    Path,
}

/// A test that ended.
struct Ended {
    row: AliasTest,
    recheck_ms: i64,
    /// Whether it says something of the URL: everything that decides gave an answer.
    answered: bool,
}

/// How the test of a candidate ended.
pub(crate) enum Tested {
    /// No test applies: the candidate enters with no decision.
    NoTest,
    Decided(Decision),
    /// No verdict: no attempt counted, the next one comes at this time.
    Held(SystemTime),
}

impl Shows {
    fn new(url: RelayUrl, of: Option<&RelayEndpoint>) -> Shows {
        Shows {
            url,
            relay: of.map(|r| r.relay.id),
            checked: of.is_some_and(|r| r.relay.state == State::Active),
            answer: Answer::default(),
            document: None,
        }
    }

    fn side(&self) -> Side<'_> {
        Side {
            url: &self.url,
            relay: self.relay,
        }
    }

    fn doc_norm(&self) -> Option<[u8; 32]> {
        match self.document {
            Some(Document::Of(doc)) => Some(doc),
            _ => None,
        }
    }

    /// The row of a test of it that measured nothing.
    fn row(&self, reference: RelayId, at_ms: i64) -> AliasTest {
        AliasTest {
            relay: self.relay,
            url: self.url.clone(),
            reference,
            at_ms,
            step: Step::None,
            catch_all: None,
            doc_norms: [None, None],
            events: [0, 0],
            overlap: 0.0,
            access: [String::new(), String::new()],
            verdict: Verdict::Inconclusive,
        }
    }

    /// The row of a test of it that ended at what a made-up path said.
    fn row_at(&self, reference: RelayId, step1: &Step1, at_ms: i64) -> AliasTest {
        AliasTest {
            step: Step::RandomPath,
            catch_all: match step1 {
                Step1::CatchAll(_) => Some(true),
                Step1::ByPath => Some(false),
                Step1::NoResult => None,
            },
            verdict: match step1 {
                Step1::CatchAll(_) | Step1::ByPath => Verdict::Separate,
                Step1::NoResult => Verdict::Inconclusive,
            },
            ..self.row(reference, at_ms)
        }
    }

    /// The row of a comparison of it with `other`, by its `looks`; `other` has no id when it is the made-up path.
    fn row_of(&self, other: &Shows, first: RelayId, looks: &[Comparison], at_ms: i64) -> AliasTest {
        let empty = self.row(other.relay.unwrap_or(first), at_ms);
        let Some(last) = looks.last() else {
            return AliasTest {
                step: Step::Content,
                ..empty
            };
        };
        AliasTest {
            step: last.step,
            doc_norms: [self.doc_norm(), other.doc_norm()],
            events: last.events,
            overlap: last.overlap,
            access: last.access.clone(),
            verdict: verdict(looks),
            ..empty
        }
    }
}

/// The verdict of the looks of a comparison: one decides an alias alone, as a relay does not always give one answer
/// twice; `Separate` needs two that say so.
fn verdict(looks: &[Comparison]) -> Verdict {
    match looks {
        [one] if !one.again => one.verdict,
        [_, second] if second.verdict == Verdict::Alias => Verdict::Alias,
        [first, second] if first.verdict == second.verdict => first.verdict,
        _ => Verdict::Inconclusive,
    }
}

/// The `until` of a comparison at `at_ms`.
fn until(at_ms: i64) -> i64 {
    at_ms.div_euclid(1_000) - UNTIL_S
}

impl Held {
    /// When a test that was held at `at_ms` runs again. One that ran out on its way took more than others do, and nothing
    /// says how much: the whole budget of a relay can be back then.
    fn until_ms(self, at_ms: i64) -> i64 {
        match self {
            Held::Later(until) => unix_ms(until),
            Held::Late => at_ms.saturating_add(RELAY_CONNS.whole_ms()),
        }
    }
}

impl<'a, A: Asks> Tester<'a, A> {
    pub fn new(asks: &'a A) -> Tester<'a, A> {
        Tester {
            asks,
            memory: Mutex::default(),
            kept: Mutex::default(),
        }
    }

    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn kept(&self) -> MutexGuard<'_, HashMap<EndpointKey, Shown>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One pass of the re-tests at the time of `clock`: on each host that has a due test (`plan::next`), its due tests
    /// one after the other. `Err` at the first read or write that fails: the next pass makes the tests it left.
    pub async fn pass(
        &self,
        store: &Store,
        lock: &CensusLock,
        clock: &dyn Clock,
    ) -> Result<(), Error> {
        let start = clock.now_ms();
        let unread = self.memory().earlier.is_none();
        if unread {
            let earlier = store.earlier_verdicts().await.map_err(Error::Store)?;
            tracing::info!(
                addresses = earlier.len(),
                "addresses with a doubtful verdict of the alias tests are tested again"
            );
            self.memory().earlier = Some(earlier);
        }
        {
            let changed = self.asks.changed();
            let mut memory = self.memory();
            memory.waits.retain(|_, at| *at > start);
            memory.held.retain(|_, at| *at > start);
            memory
                .changed
                .retain(|_, at| at.saturating_add(RETEST_MS) > start);
            memory
                .changed
                .extend(changed.into_iter().map(|h| (h, start)));
        }
        let (relays, rows) = store.alias_registry(None).await.map_err(Error::Store)?;
        let mut by_host: BTreeMap<u32, Vec<RelayEndpoint>> = BTreeMap::new();
        for r in relays {
            by_host.entry(r.relay.host).or_default().push(r);
        }
        let due: Vec<(u32, String)> = by_host
            .iter()
            .filter(|(host, relays)| {
                let memory = self.memory();
                let view = View::new(relays, &rows);
                !memory.held.contains_key(host) && plan::next(&view, &memory, start, &[]).is_some()
            })
            .filter_map(|(host, relays)| {
                let url = canonical(&relays.first()?.relay.url).ok()?;
                Some((*host, url.host().to_owned()))
            })
            .collect();
        drop(by_host);
        if due.is_empty() {
            return Ok(());
        }
        let hosts = futures_util::stream::iter(due)
            .map(|(id, host)| self.host(store, lock, clock, (id, host), start))
            .buffer_unordered(PARALLEL)
            .collect::<Vec<_>>()
            .await;
        let mut tally = Tally::default();
        for done in hosts {
            tally.add(&done?);
        }
        tracing::info!(
            alias = tally.alias,
            separate = tally.separate,
            inconclusive = tally.inconclusive,
            held = tally.held,
            dropped = tally.dropped,
            "a pass of the alias tests ended"
        );
        Ok(())
    }

    /// The due tests of a host, its id and its name, in the pass that began at `start`.
    async fn host(
        &self,
        store: &Store,
        lock: &CensusLock,
        clock: &dyn Clock,
        (id, host): (u32, String),
        start: i64,
    ) -> Result<Tally, Error> {
        let mut tally = Tally::default();
        let mut done = Vec::new();
        loop {
            let now = clock.now_ms();
            if now >= start.saturating_add(PASS_MS) {
                return Ok(tally);
            }
            let (relays, rows) = store
                .alias_registry(Some(&host))
                .await
                .map_err(Error::Store)?;
            let view = View::new(&relays, &rows);
            let next = plan::next(&view, &self.memory(), now, &done);
            let Some(task) = next else { return Ok(tally) };
            let Some(_unit) = self.asks.unit(&host, Use::Alias) else {
                tally.held += 1;
                return Ok(tally);
            };
            done.push(task.clone());
            // On the heap: the future of a test holds the dials of its steps.
            let ran = match &task {
                Task::Endpoint(key) => {
                    Box::pin(self.endpoint(store, lock, clock, &view, key)).await?
                }
                Task::Relay(relay) => match view.registry.relay(*relay) {
                    Some(r) => Box::pin(self.relay(store, lock, clock, &view, r)).await?,
                    None => Ran::Nothing,
                },
            };
            tally.count(ran);
            if let Ran::Held(held) = ran {
                self.memory().held.insert(id, held.until_ms(now));
                return Ok(tally);
            }
        }
    }

    /// The tests of the candidate `url` at `at_ms`, before its validation: an alias needs none.
    pub(crate) async fn candidate(
        &self,
        store: &Store,
        lock: &CensusLock,
        url: &RelayUrl,
        at_ms: i64,
    ) -> Result<Tested, Error> {
        let (relays, rows) = store
            .alias_registry(Some(url.host()))
            .await
            .map_err(Error::Store)?;
        let Some(host) = relays.iter().find_map(|r| Some(r.key.as_ref()?.host)) else {
            return Ok(Tested::NoTest);
        };
        let view = View::new(&relays, &rows);
        let mut who = Who {
            shows: Shows::new(url.clone(), None),
            key: EndpointKey::of_url(host, url),
            undecided_ms: NO_RESULT_MS,
        };
        let (ended, held) = self
            .tests(
                store,
                lock,
                &view,
                &mut who,
                [Test::Pair, Test::Path],
                at_ms,
            )
            .await?;
        if let Some(held) = held {
            keep(lock, &rows_of(ended)).await?;
            return Ok(Tested::Held(system_time(held.until_ms(at_ms))));
        }
        Ok(match ended.is_empty() {
            true => Tested::NoTest,
            false => Tested::Decided(decision(ended)),
        })
    }

    /// The tests `order` of `who` at `at_ms`, those that apply, up to the first that says alias; and why they stopped
    /// before their end.
    async fn tests(
        &self,
        store: &Store,
        lock: &CensusLock,
        view: &View<'_>,
        who: &mut Who,
        order: [Test; 2],
        at_ms: i64,
    ) -> Result<(Vec<Ended>, Option<Held>), Error> {
        let mut ended: Vec<Ended> = Vec::new();
        for test in order {
            let done = match test {
                Test::Pair => match view.pair(&who.shows.url) {
                    Some(twin) if twin.relay.state == State::Active => {
                        self.pair(store, who, twin, at_ms).await
                    }
                    // Only a pair alias has a result here: it is no copy of a twin that is not `active`.
                    Some(twin)
                        if twin.relay.state == State::Dormant
                            && view.target(who.shows.relay) == Some(twin.relay.id) =>
                    {
                        Ok(no_connection(who, twin.relay.id, at_ms))
                    }
                    _ => continue,
                },
                Test::Path => match view.registry.reference(&who.key) {
                    Some(r) if Some(r.relay.id) == who.shows.relay => continue,
                    // The twin of the pair test is what the root of a `ws` endpoint stands for.
                    Some(r) if ended.iter().any(|e| e.row.reference == r.relay.id) => continue,
                    Some(r) => self.path(store, lock, view, who, r.relay.id, at_ms).await,
                    None => continue,
                },
            };
            match done {
                Ok(done) => {
                    let alias = done.row.verdict == Verdict::Alias;
                    ended.push(done);
                    if alias {
                        break;
                    }
                }
                Err(Stop::Held(held)) => return Ok((ended, Some(held))),
                Err(Stop::Failed(e)) => return Err(e),
            }
        }
        Ok((ended, None))
    }

    /// The pair test of `who`: with its `active` `wss` twin, and no made-up path.
    async fn pair(
        &self,
        store: &Store,
        who: &mut Who,
        twin: &RelayEndpoint,
        at_ms: i64,
    ) -> Result<Ended, Stop> {
        let url = canonical(&twin.relay.url).map_err(|_| Held::Late)?;
        self.asks.room(&url, PAIR_CONNS).await?;
        let mut other = Shows::new(url, Some(twin));
        let mut looks = Vec::new();
        for _ in 0..2 {
            let sides = [&mut who.shows, &mut other];
            let (host, until) = (who.key.host, until(at_ms));
            let look = self
                .look(store, host, sides, &mut Made::No, Asked::Both, until)
                .await?;
            looks.extend(look);
            if looks.last().is_none_or(|c| !c.again) {
                break;
            }
        }
        let row = who.shows.row_of(&other, twin.relay.id, &looks, at_ms);
        Ok(who.ended(row, &looks))
    }

    /// The path test of `who`: against what a made-up path shows. `reference`: that of its endpoint.
    async fn path(
        &self,
        store: &Store,
        lock: &CensusLock,
        view: &View<'_>,
        who: &mut Who,
        reference: RelayId,
        at_ms: i64,
    ) -> Result<Ended, Stop> {
        let (mut shown, kept) = match self.says(store, lock, view, &who.key, at_ms).await? {
            Says::ByPath(since) => {
                return Ok(Ended {
                    row: who.shows.row_at(reference, &Step1::ByPath, at_ms),
                    recheck_ms: since.saturating_add(RETEST_MS),
                    answered: true,
                });
            }
            Says::Nothing => {
                let row = who.shows.row_at(reference, &Step1::NoResult, at_ms);
                return Ok(who.ended(row, &[]));
            }
            Says::Kept(shown) => (shown, true),
            Says::Shows(shown) => (shown, false),
        };
        let Shown {
            until: at_until,
            random,
            relay,
            ..
        } = &mut *shown;
        let reached = relay.as_ref().and_then(|r| r.relay);
        if reached.is_some() && reached == who.shows.relay {
            return Ok(Ended {
                row: AliasTest {
                    catch_all: Some(true),
                    ..who.shows.row_at(reference, &Step1::ByPath, at_ms)
                },
                recheck_ms: at_ms.saturating_add(RETEST_MS),
                answered: true,
            });
        }
        if kept {
            self.room(view, reached.unwrap_or(reference), PATH_CONNS)
                .await?;
        }
        let mut looks = Vec::new();
        for asked in [Asked::Url, Asked::Both] {
            if asked == Asked::Both {
                *at_until = until(at_ms);
            }
            let (other, mut made) = match relay {
                Some(relay) => (relay, Made::Path(&mut *random)),
                None => (&mut *random, Made::No),
            };
            let sides = [&mut who.shows, other];
            let look = self.look(store, who.key.host, sides, &mut made, asked, *at_until);
            looks.extend(look.await?);
            if looks.last().is_none_or(|c| !c.again) {
                break;
            }
        }
        let mut row = who
            .shows
            .row_of(relay.as_ref().unwrap_or(random), reference, &looks, at_ms);
        row.catch_all = Some(true);
        if relay.is_none() {
            // The other side was the made-up path itself: a URL that shows the same is the relay that it reaches.
            row.step = Step::RandomPath;
            if row.verdict == Verdict::Alias {
                row.verdict = Verdict::Separate;
                *relay = Some(who.shows.clone());
            }
        }
        self.keep(&who.key, *shown);
        Ok(who.ended(row, &looks))
    }

    /// What the made-up paths say of `key`: known for 30 days where the host refuses them, else asked and then kept.
    async fn says(
        &self,
        store: &Store,
        lock: &CensusLock,
        view: &View<'_>,
        key: &EndpointKey,
        at_ms: i64,
    ) -> Result<Says, Stop> {
        if let Some(row) = view.rows.get(key).filter(|e| !is_due(Some(e), at_ms))
            && row.step1 == Step1::ByPath
        {
            return Ok(Says::ByPath(row.catch_all_at.map_or(at_ms, unix_ms)));
        }
        if self.memory().waits.get(key).is_some_and(|at| *at > at_ms) {
            return Ok(Says::Nothing);
        }
        if let Some(shown) = self.shown(view, key, at_ms) {
            return Ok(Says::Kept(Box::new(shown)));
        }
        Ok(match self.ask(store, lock, view, key, at_ms).await? {
            Some((says, _)) => says,
            None => Says::Nothing,
        })
    }

    /// The kept answers of `key`, while the relay that the made-up path reaches is `active`; this run can have entered it
    /// since.
    fn shown(&self, view: &View<'_>, key: &EndpointKey, at_ms: i64) -> Option<Shown> {
        let mut shown = self
            .kept()
            .get(key)
            .filter(|s| at_ms < s.at_ms.saturating_add(KEPT_MS))?
            .clone();
        if let Some(relay) = &mut shown.relay {
            let of = view.registry.of_url(&relay.url);
            let of = of.filter(|r| r.relay.state == State::Active)?;
            (relay.relay, relay.checked) = (Some(of.relay.id), true);
        }
        Some(shown)
    }

    fn keep(&self, key: &EndpointKey, shown: Shown) {
        let mut kept = self.kept();
        if kept.len() >= KEPT && !kept.contains_key(key) {
            let oldest = kept.iter().min_by_key(|(_, s)| s.at_ms);
            if let Some(oldest) = oldest.map(|(key, _)| key.clone()) {
                kept.remove(&oldest);
            }
        }
        kept.insert(key.clone(), shown);
    }

    /// Asks a new made-up path of `key`, then the relays that it can reach (`reaches`); keeps the answers, and writes what
    /// the path said into the `endpoint` row and the row of this test. With its verdict: `Alias` for a path that reaches a
    /// relay. `None`: there is nothing to ask.
    async fn ask(
        &self,
        store: &Store,
        lock: &CensusLock,
        view: &View<'_>,
        key: &EndpointKey,
        at_ms: i64,
    ) -> Result<Option<(Says, Verdict)>, Stop> {
        let relays = view.registry.reached(key, ASKED);
        let (Some(first), Some(origin)) = (relays.first(), view.origin(key)) else {
            return Ok(None);
        };
        let first = first.relay.id;
        let wait = |ms: i64| {
            let at = at_ms.saturating_add(ms);
            self.memory().waits.insert(key.clone(), at);
        };
        let Some(url) = random_path(&origin, &key.parent, rand::random()) else {
            tracing::warn!(
                host = key.host,
                "the URL rules refuse the made-up path of a parent path: no test"
            );
            wait(NO_RESULT_MS);
            return Ok(None);
        };
        self.room(view, first, ASK_CONNS).await?;
        let mut random = Shows::new(url, None);
        let until = until(at_ms);
        let asked = self.asks.random(&random.url, until).await?;
        self.kept().remove(key);
        let (says, row) = match asked {
            Path::ByPath => {
                write_step1(store, key, Step1::ByPath, at_ms).await?;
                let row = random.row_at(first, &Step1::ByPath, at_ms);
                (Says::ByPath(at_ms), row)
            }
            Path::NoResult => {
                wait(NO_RESULT_MS);
                let row = random.row_at(first, &Step1::NoResult, at_ms);
                (Says::Nothing, row)
            }
            Path::CatchAll(answer) => {
                random.answer = answer;
                write_step1(store, key, random.step1(), at_ms).await?;
                let (relay, row) = self
                    .reaches(store, key.host, &mut random, &relays, until, at_ms)
                    .await?;
                if random.doc_norm().is_some() {
                    write_step1(store, key, random.step1(), at_ms).await?;
                }
                let says = match relay {
                    Reached::Silent => {
                        wait(RELAY_CONNS.whole_ms());
                        Says::Nothing
                    }
                    Reached::None | Reached::Relay(_) => {
                        let shown = Shown {
                            at_ms,
                            until,
                            random,
                            relay: match relay {
                                Reached::Relay(relay) => Some(*relay),
                                _ => None,
                            },
                        };
                        self.keep(key, shown.clone());
                        Says::Shows(Box::new(shown))
                    }
                };
                (says, row)
            }
        };
        keep(lock, std::slice::from_ref(&row)).await?;
        Ok(Some((says, row.verdict)))
    }

    /// Which of `relays` the made-up path `random` reaches, the first that shows the same; and the row of the comparison
    /// with it, else with the first of them.
    async fn reaches(
        &self,
        store: &Store,
        host: i32,
        random: &mut Shows,
        relays: &[&RelayEndpoint],
        until: i64,
        at_ms: i64,
    ) -> Result<(Reached, AliasTest), Stop> {
        let row = |random: &Shows, other: &Shows, looks: &[Comparison]| AliasTest {
            catch_all: Some(true),
            ..random.row_of(other, RelayId(0), looks, at_ms)
        };
        let mut looked: Vec<(Shows, Vec<Comparison>)> = Vec::new();
        let mut silent = false;
        for r in relays {
            // No key of an endpoint without a URL that reads.
            let url = canonical(&r.relay.url).map_err(|_| Held::Late)?;
            let mut other = Shows::new(url, Some(r));
            let (sides, made) = ([&mut *random, &mut other], &mut Made::Itself);
            let look = self
                .look(store, host, sides, made, Asked::Other, until)
                .await?;
            let looks: Vec<Comparison> = look.into_iter().collect();
            if verdict(&looks) == Verdict::Alias {
                let row = row(random, &other, &looks);
                return Ok((Reached::Relay(Box::new(other)), row));
            }
            silent |= !r.alias.down && looks.last().is_none_or(|c| c.open && !c.again);
            looked.push((other, looks));
            // With a silent reference the others cannot say more.
            if silent && looked.len() == 1 {
                break;
            }
        }
        let differs = |l: &&mut (Shows, Vec<Comparison>)| l.1.last().is_some_and(|c| c.again);
        for (other, looks) in looked.iter_mut().filter(differs).take(SECOND) {
            let (sides, made) = ([&mut *random, &mut *other], &mut Made::Itself);
            let look = self
                .look(store, host, sides, made, Asked::Both, until)
                .await?;
            silent |= look.as_ref().is_none_or(|c| c.open);
            looks.extend(look);
            if verdict(looks) == Verdict::Alias {
                let row = row(random, other, looks);
                return Ok((Reached::Relay(Box::new(other.clone())), row));
            }
        }
        let (other, looks) = looked.first().ok_or(Held::Late)?;
        let reached = match silent {
            true => Reached::Silent,
            false => Reached::None,
        };
        Ok((reached, row(random, other, looks)))
    }

    /// Whether a test of `conns` connections on the host of `relay` may start.
    async fn room(&self, view: &View<'_>, relay: RelayId, conns: usize) -> Result<(), Held> {
        // A stored URL that the URL rules refuse has no endpoint, so no test asks for it.
        let url = view
            .registry
            .relay(relay)
            .and_then(|r| canonical(&r.relay.url).ok());
        self.asks.room(&url.ok_or(Held::Late)?, conns).await
    }

    /// One comparison of a URL with another at `until`. The documents are asked for only where they decide
    /// (docs/spec/census.md#document-rule). `None`: a side gave no valid answer.
    async fn look(
        &self,
        store: &Store,
        host: i32,
        [url, other]: [&mut Shows; 2],
        made: &mut Made<'_>,
        asked: Asked,
        until: i64,
    ) -> Result<Option<Comparison>, Stop> {
        let answers = match asked {
            Asked::Url => {
                let answer = self.asks.answer(url.side(), until).await?;
                answer.map(|a| [a, other.answer.clone()])
            }
            Asked::Other => {
                let answer = self.asks.answer(other.side(), until).await?;
                answer.map(|a| [url.answer.clone(), a])
            }
            Asked::Both => {
                let sides = [url.side(), other.side()];
                self.asks.content(sides, until).await?
            }
        };
        let Some(answers) = answers else {
            return Ok(None);
        };
        [url.answer, other.answer] = answers;
        if !by_document(&url.answer, &other.answer) {
            return Ok(Some(compare(&url.answer, &other.answer, Some(false))));
        }
        let of_other = self.document(store, host, other).await?;
        let mut same = match of_other {
            Document::Unknown => None,
            Document::None => Some(false),
            Document::Of(_) => match self.document(store, host, url).await? {
                Document::Unknown => None,
                // A server can give its document at the root alone: then the made-up path has none, too.
                Document::None => Some(!matches!(made, Made::No)),
                found => Some(found == of_other),
            },
        };
        if let (Some(true), Made::Path(random)) = (same, made) {
            same = match self.document(store, host, random).await? {
                Document::Unknown => None,
                found => Some(Some(found) == url.document),
            };
        }
        Ok(Some(compare(&url.answer, &other.answer, same)))
    }

    /// The document of `of`: that of its checks, else by one `GET`.
    async fn document(&self, store: &Store, host: i32, of: &mut Shows) -> Result<Document, Stop> {
        if let Some(known) = of.document {
            return Ok(known);
        }
        let mut document = None;
        if let (Some(relay), true, Ok(host)) = (of.relay, of.checked, u32::try_from(host)) {
            let found = store.doc_versions(&[(relay, host)]).await;
            let found = found.map_err(Error::Store)?;
            document = found.first().map(|(_, v)| Document::Of(v.doc_norm));
        }
        let document = match document {
            Some(stored) => stored,
            None => self.asks.document(&of.url).await?,
        };
        of.document = Some(document);
        Ok(document)
    }

    /// The re-test of `r`, an `active` relay or an alias.
    async fn relay(
        &self,
        store: &Store,
        lock: &CensusLock,
        clock: &dyn Clock,
        view: &View<'_>,
        r: &RelayEndpoint,
    ) -> Result<Ran, Error> {
        let (Some(key), Ok(url)) = (r.key.clone(), canonical(&r.relay.url)) else {
            return Ok(Ran::Nothing);
        };
        let is_alias = r.relay.state == State::Alias;
        let mut who = Who {
            shows: Shows::new(url, Some(r)),
            key,
            undecided_ms: plan::undecided_ms(r),
        };
        let order = if is_alias && !view.pair_alias(r) {
            [Test::Path, Test::Pair]
        } else {
            [Test::Pair, Test::Path]
        };
        let at_ms = clock.now_ms();
        let (ended, held) = self
            .tests(store, lock, view, &mut who, order, at_ms)
            .await?;
        if let Some(held) = held {
            keep(lock, &rows_of(ended)).await?;
            return Ok(Ran::Held(held));
        }
        let Some(first) = ended.first() else {
            return Ok(Ran::Nothing);
        };
        // An alias whose own test got no answer stays one while its target is not down: nothing says that it is
        // another relay. With its target down it is validated as any URL.
        let target = r.alias.of.and_then(|of| view.registry.relay(of));
        let unanswered = !first.answered && target.is_some_and(|t| !t.alias.down);
        let verdict = ended
            .last()
            .map_or(Verdict::Inconclusive, |e| e.row.verdict);
        let mut decision = decision(ended);
        if is_alias && verdict != Verdict::Alias {
            let outcome = if unanswered {
                None
            } else {
                Some(self.asks.attempt(&who.shows.url, at_ms).await)
            };
            match outcome {
                Some(Outcome::Passed) => {}
                Some(outcome @ (Outcome::Later(_) | Outcome::Late)) => {
                    keep(lock, &decision.tests).await?;
                    return Ok(Ran::Held(match outcome {
                        Outcome::Later(until) => Held::Later(until),
                        _ => Held::Late,
                    }));
                }
                Some(Outcome::Failed(_)) if self.memory().failed(r.relay.id, at_ms) => {
                    keep(lock, &decision.tests).await?;
                    return Ok(Ran::Ended(verdict));
                }
                // No answer, no dial, or the end of the ladder: the row stays an alias until its next test.
                None | Some(Outcome::Failed(_) | Outcome::NotDialled) => {
                    decision.alias_of = r.alias.of
                }
            }
        }
        let was = Was {
            relay: r.relay.id,
            state: r.relay.state,
            alias_of: r.alias.of,
        };
        let wrote = lock
            .retested(&who.shows.url, was, system_time(at_ms), &decision)
            .await
            .map_err(Error::Store)?;
        if wrote != Wrote::Written {
            return Ok(Ran::Dropped);
        }
        self.memory().decided(r);
        Ok(Ran::Ended(verdict))
    }

    /// The endpoint test of `key` (docs/spec/census.md#alias-retest): what a new made-up path says there.
    async fn endpoint(
        &self,
        store: &Store,
        lock: &CensusLock,
        clock: &dyn Clock,
        view: &View<'_>,
        key: &EndpointKey,
    ) -> Result<Ran, Error> {
        match self.ask(store, lock, view, key, clock.now_ms()).await {
            Ok(Some((_, verdict))) => Ok(Ran::Ended(verdict)),
            Ok(None) => Ok(Ran::Nothing),
            Err(Stop::Held(held)) => Ok(Ran::Held(held)),
            Err(Stop::Failed(e)) => Err(e),
        }
    }
}

/// Writes the rows of tests that change no relay.
async fn keep(lock: &CensusLock, rows: &[AliasTest]) -> Result<(), Error> {
    lock.alias_tests(rows).await.map_err(Error::Store)
}

impl Shows {
    /// What a made-up path that answered so says of its endpoint.
    fn step1(&self) -> Step1 {
        Step1::CatchAll(Random {
            access: self.answer.access.clone(),
            event: !self.answer.ids.is_empty(),
            doc_norm: self.doc_norm(),
        })
    }
}

impl Who {
    /// The end of its test with the `row` of `looks`.
    fn ended(&self, row: AliasTest, looks: &[Comparison]) -> Ended {
        let wait = match row.verdict {
            Verdict::Alias | Verdict::Separate => RETEST_MS,
            Verdict::Inconclusive => self.undecided_ms,
        };
        Ended {
            recheck_ms: row.at_ms.saturating_add(wait),
            answered: looks.last().is_some_and(|c| !c.open),
            row,
        }
    }
}

/// What ends a test before its verdict.
enum Stop {
    Held(Held),
    Failed(Error),
}

impl From<Held> for Stop {
    fn from(held: Held) -> Stop {
        Stop::Held(held)
    }
}

impl From<Error> for Stop {
    fn from(e: Error) -> Stop {
        Stop::Failed(e)
    }
}

/// Writes `step1` of the endpoint and parent path `key` into its row.
async fn write_step1(
    store: &Store,
    key: &EndpointKey,
    step1: Step1,
    at_ms: i64,
) -> Result<(), Error> {
    let row = Endpoint {
        host: key.host,
        scheme: key.scheme,
        port: key.port,
        parent: key.parent.clone(),
        step1,
        catch_all_at: Some(system_time(at_ms)),
    };
    store.endpoint_result(&row).await.map_err(Error::Store)
}

/// The result of a pair alias whose twin is `dormant`: a `ws` URL whose `wss` twin is not `active` is a normal relay.
fn no_connection(who: &Who, twin: RelayId, at_ms: i64) -> Ended {
    Ended {
        row: AliasTest {
            verdict: Verdict::Separate,
            ..who.shows.row(twin, at_ms)
        },
        recheck_ms: at_ms.saturating_add(RETEST_MS),
        answered: true,
    }
}

fn rows_of(ended: Vec<Ended>) -> Vec<AliasTest> {
    ended.into_iter().map(|e| e.row).collect()
}

/// What `ended` says of its URL: an alias of the reference of the test that says so, else a relay; and the time of the
/// next test, the first that one of them asks for.
fn decision(ended: Vec<Ended>) -> Decision {
    let alias = ended
        .last()
        .filter(|e| e.row.verdict == Verdict::Alias)
        .map(|e| (e.row.reference, e.recheck_ms));
    let first = ended.iter().map(|e| e.recheck_ms).min().unwrap_or(0);
    Decision {
        alias_of: alias.map(|a| a.0),
        recheck_at: system_time(alias.map_or(first, |a| a.1)),
        tests: rows_of(ended),
    }
}

/// How a task of a pass ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ran {
    Ended(Verdict),
    /// The row or a reference changed while it ran: it runs again in the next pass.
    Dropped,
    Held(Held),
    /// There is nothing left to test.
    Nothing,
}

/// The tasks of a pass by how they ended, for its log line.
#[derive(Default)]
struct Tally {
    alias: u64,
    separate: u64,
    inconclusive: u64,
    held: u64,
    dropped: u64,
}

impl Tally {
    fn count(&mut self, ran: Ran) {
        match ran {
            Ran::Ended(Verdict::Alias) => self.alias += 1,
            Ran::Ended(Verdict::Separate) => self.separate += 1,
            Ran::Ended(Verdict::Inconclusive) => self.inconclusive += 1,
            Ran::Dropped => self.dropped += 1,
            Ran::Held(_) => self.held += 1,
            Ran::Nothing => {}
        }
    }

    fn add(&mut self, other: &Tally) {
        self.alias += other.alias;
        self.separate += other.separate;
        self.inconclusive += other.inconclusive;
        self.held += other.held;
        self.dropped += other.dropped;
    }
}

impl Memory {
    /// The decision of a test of `r` is written.
    fn decided(&mut self, r: &RelayEndpoint) {
        self.ladders.remove(&r.relay.id);
        if let Some(earlier) = &mut self.earlier {
            earlier.remove(&r.relay.url);
        }
    }

    /// Counts a failed validation of the alias `relay` at `at_ms`; whether its ladder has an attempt left.
    fn failed(&mut self, relay: RelayId, at_ms: i64) -> bool {
        let failed = self.ladders.get(&relay).map_or(0, |l| l.failed) + 1;
        let Some(step) = LADDER_MS.get(failed) else {
            self.ladders.remove(&relay);
            return false;
        };
        let next_ms = at_ms.saturating_add(step - LADDER_MS[failed - 1]);
        self.ladders.insert(relay, Ladder { failed, next_ms });
        true
    }
}
