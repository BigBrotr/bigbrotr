//! The runs of the alias test: step 4 of the validation of a candidate (docs/spec/census.md#validation) and the
//! re-tests of a pass (docs/spec/census.md#alias-retest).
//!
//! A pass reads the registry rows of a host again before each of its tests, so a test stands on what the one before
//! wrote; the tests of one host go one after the other, at most `PARALLEL` hosts at once. Each verdict is written as
//! soon as its test ends, on the session of the census lock, and only while its references are `active`
//! (`store::alias`). A test that a pause, a refused answer or the budget stops (`Held`) ends the pass on its host: it
//! runs again in the first pass after the pause, or once the budget is back.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use bigbrotr_core::pace::RELAY_CONNS;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::{RelayId, unix_ms};
use bigbrotr_store::Store;
use bigbrotr_store::alias::{AliasTest, Decision, Step, Verdict, Was, Wrote};
use bigbrotr_store::census::CensusLock;
use bigbrotr_store::chain::Clock;
use bigbrotr_store::pg::rows::endpoint::{Endpoint, Step1};
use bigbrotr_store::pg::{EndpointKey, RelayEndpoint, State};
use futures_util::StreamExt;

use super::plan::{self, Ladder, Memory, Task, View};
use super::{Asks, Held, Rule, Side, measure};
use crate::Error;
use crate::catch_all::{NO_RESULT_MS, RETEST_MS, is_due, random_path};
use crate::checks::{PARALLEL, system_time};
use crate::part::Use;
use crate::validate::{LADDER_MS, Outcome};

/// A pass on a host starts no test, and a validation pass no attempt, this much after the pass began (start value): a
/// host with thousands of paths takes minutes for each, and the hosts of the next pass wait for this one.
pub const PASS_MS: i64 = 300_000;

/// The alias tests of a census run, and what the run keeps of them.
pub struct Tester<'a, A> {
    pub(crate) asks: &'a A,
    memory: Mutex<Memory>,
    /// A host that asks beside the read waits for it.
    separate: tokio::sync::Mutex<Separate>,
}

/// The relays that were the reference of a test that said separate. A test never takes one away.
#[derive(Default)]
struct Separate {
    of: HashSet<RelayId>,
    /// Whether `Store::separate_from` is in it. One read is enough for the run: this census alone makes tests, and `said`
    /// adds each of its own.
    read: bool,
}

impl Separate {
    async fn read(&mut self, store: &Store) -> Result<&HashSet<RelayId>, Error> {
        if !self.read {
            self.of
                .extend(store.separate_from().await.map_err(Error::Store)?);
            self.read = true;
        }
        Ok(&self.of)
    }
}

/// The URL that a test is about.
struct Who {
    is: Is,
    url: RelayUrl,
    key: EndpointKey,
    /// The `doc_norm` of its document, when it was asked for it already.
    doc_norm: Option<Option<[u8; 32]>>,
}

/// What the URL of a test is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Is {
    Candidate,
    /// The random path of an endpoint test.
    Random,
    Active(RelayId),
    Alias(RelayId),
}

impl Who {
    fn relay(&self) -> Option<RelayId> {
        match self.is {
            Is::Active(id) | Is::Alias(id) => Some(id),
            Is::Candidate | Is::Random => None,
        }
    }

    /// The relay whose stored document is that of the URL now: an alias has no checks, so a document stored for it is
    /// of the time when it was a relay.
    fn checked(&self) -> Option<RelayId> {
        match self.is {
            Is::Active(id) => Some(id),
            Is::Candidate | Is::Random | Is::Alias(_) => None,
        }
    }
}

/// A test that a URL gets.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Test {
    Pair,
    /// The path test of a candidate or of an `active` relay.
    Path,
    /// Steps 2 and 3 alone, with no step 1: the own test of a path alias, whose endpoint test did not say alias.
    OwnPath,
}

/// A test that ended.
struct Ended {
    row: AliasTest,
    recheck_ms: i64,
    /// Whether the test compared the two sides, or had no need to.
    answered: bool,
}

/// What the document of a candidate said before its validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum First {
    /// It decides nothing here: the full test. Its `doc_norm`, when it was asked for.
    Full(Option<Option<[u8; 32]>>),
    Ended(Entry),
}

/// How step 4 of the validation of a candidate ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Entry {
    /// No test applies: the candidate enters with no decision.
    NoTest,
    Entered,
    /// Another writer took the candidate meanwhile.
    Taken,
    /// A reference left the `active` state while the test ran: nothing is written, and the next pass tries again.
    Dropped,
    /// No verdict: no attempt counted, the next one comes at this time.
    Held(SystemTime),
}

impl Held {
    /// When a test that was held at `at_ms` can run: after the pause, or once the budget of a relay is back, with the
    /// part of live that a test leaves.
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
            separate: tokio::sync::Mutex::default(),
        }
    }

    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The view of one host, with what the tests before said of its paths.
    async fn seen<'r>(
        &self,
        store: &Store,
        relays: &'r [RelayEndpoint],
        rows: &'r HashMap<EndpointKey, Endpoint>,
    ) -> Result<View<'r>, Error> {
        let mut known = self.separate.lock().await;
        let separate = known.read(store).await?;
        let mut view = View::new(relays, rows);
        view.separate = relays.iter().any(|r| separate.contains(&r.relay.id));
        Ok(view)
    }

    /// Writes the rows of tests that change no relay.
    async fn keep(&self, lock: &CensusLock, rows: &[AliasTest]) -> Result<(), Error> {
        self.said(rows).await;
        lock.alias_tests(rows).await.map_err(Error::Store)
    }

    /// What `tests` said, before the write of their rows: a write that fails after them, or a pass that ends inside it,
    /// would leave a verdict separate that no one here knows. A verdict too many costs its host the full tests.
    async fn said(&self, tests: &[AliasTest]) {
        let of = tests.iter().filter(|t| t.separates()).map(|t| t.reference);
        self.separate.lock().await.of.extend(of);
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
        let separate = self.separate.lock().await.read(store).await?.clone();
        self.read_unproven(store, &relays).await?;
        let mut by_host: BTreeMap<u32, Vec<RelayEndpoint>> = BTreeMap::new();
        for r in relays {
            by_host.entry(r.relay.host).or_default().push(r);
        }
        let due: Vec<(u32, String)> = by_host
            .iter()
            .filter(|(host, relays)| {
                let memory = self.memory();
                let mut view = View::new(relays, &rows);
                view.separate = relays.iter().any(|r| separate.contains(&r.relay.id));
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

    /// Reads once a run which aliases of `relays` have no document of their target.
    async fn read_unproven(&self, store: &Store, relays: &[RelayEndpoint]) -> Result<(), Error> {
        if self.memory().unproven.is_some() {
            return Ok(());
        }
        let tested = store.unproven_aliases().await.map_err(Error::Store)?;
        let unproven: HashMap<RelayId, i64> = relays
            .iter()
            .filter(|r| r.relay.state == State::Alias)
            .filter_map(|r| {
                let last = tested.get(&r.relay.url)?;
                Some((r.relay.id, last.saturating_add(NO_RESULT_MS)))
            })
            .collect();
        if !unproven.is_empty() {
            tracing::info!(
                aliases = unproven.len(),
                "aliases by the document of a random path that their target never gave: each gets a test"
            );
        }
        self.memory().unproven = Some(unproven);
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
            let view = self.seen(store, &relays, &rows).await?;
            let next = {
                let mut memory = self.memory();
                memory.settle(&view, now);
                plan::next(&view, &memory, now, &done)
            };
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

    /// The first question to the candidate `url` at `at_ms`, before its validation: one `GET` of its NIP-11 document. The
    /// document of the random path of a catch-all endpoint, which the reference gives too, on a host of which no test
    /// said separate, makes it an alias with no socket (docs/spec/census.md#one-document).
    pub(crate) async fn first(
        &self,
        store: &Store,
        lock: &CensusLock,
        url: &RelayUrl,
        at_ms: i64,
    ) -> Result<First, Error> {
        let (relays, rows) = store
            .alias_registry(Some(url.host()))
            .await
            .map_err(Error::Store)?;
        let Some(host) = relays.iter().find_map(|r| Some(r.key.as_ref()?.host)) else {
            return Ok(First::Full(None));
        };
        let view = self.seen(store, &relays, &rows).await?;
        let mut who = Who {
            is: Is::Candidate,
            url: url.clone(),
            key: EndpointKey::of_url(host, url),
            doc_norm: None,
        };
        let twin = view.pair(url);
        let pair = twin.is_some_and(|t| t.relay.state == State::Active);
        let reference = view.path_reference(None, &who.key).filter(|_| !pair);
        let (Some(reference), Some(of_random)) = (reference, view.one_document(&who.key, at_ms))
        else {
            return Ok(First::Full(None));
        };
        let ended = match self
            .by_document(store, &mut who, reference, of_random, at_ms)
            .await
        {
            Ok(Some(ended)) => ended,
            Ok(None) => return Ok(First::Full(who.doc_norm)),
            Err(Stop::Held(held)) => {
                let until = system_time(held.until_ms(at_ms));
                return Ok(First::Ended(Entry::Held(until)));
            }
            Err(Stop::Failed(e)) => return Err(e),
        };
        let decision = decision(vec![ended]);
        self.said(&decision.tests).await;
        let wrote = lock.tested(url, system_time(at_ms), &decision).await;
        Ok(First::Ended(wrote.map_err(Error::Store)?.into()))
    }

    /// Asks `who` for its document: the end of its test when that is `of_random` and the one of `reference`, else `who`
    /// keeps it for the full one.
    async fn by_document(
        &self,
        store: &Store,
        who: &mut Who,
        reference: &RelayEndpoint,
        of_random: [u8; 32],
        at_ms: i64,
    ) -> Result<Option<Ended>, Stop> {
        let doc_norm = self.asks.document(&who.url).await?;
        who.doc_norm = Some(doc_norm);
        if doc_norm != Some(of_random) {
            return Ok(None);
        }
        let doc_norm_ref = self.document_of(store, reference).await?;
        Ok((doc_norm_ref == doc_norm).then(|| Ended {
            row: AliasTest {
                step: Step::OneDocument,
                catch_all: Some(true),
                doc_norms: [doc_norm, doc_norm_ref],
                verdict: Verdict::Alias,
                ..empty(who, reference.relay.id, at_ms)
            },
            recheck_ms: at_ms.saturating_add(RETEST_MS),
            answered: true,
        }))
    }

    /// Step 4 of the validation of the candidate `url`, whose steps 1 to 3 passed at `at_ms`: its tests and their
    /// write, which enters it. `doc_norm`: of its document, when `first` asked for it.
    pub(crate) async fn entry(
        &self,
        store: &Store,
        lock: &CensusLock,
        url: &RelayUrl,
        doc_norm: Option<Option<[u8; 32]>>,
        at_ms: i64,
    ) -> Result<Entry, Error> {
        let (relays, rows) = store
            .alias_registry(Some(url.host()))
            .await
            .map_err(Error::Store)?;
        let Some(host) = relays.iter().find_map(|r| Some(r.key.as_ref()?.host)) else {
            return Ok(Entry::NoTest);
        };
        let view = View::new(&relays, &rows);
        let who = Who {
            is: Is::Candidate,
            url: url.clone(),
            key: EndpointKey::of_url(host, url),
            doc_norm,
        };
        let (ended, held) = self
            .tests(store, &view, &who, [Test::Pair, Test::Path], at_ms)
            .await?;
        if let Some(held) = held {
            self.keep(lock, &rows_of(ended)).await?;
            return Ok(Entry::Held(system_time(held.until_ms(at_ms))));
        }
        if ended.is_empty() {
            return Ok(Entry::NoTest);
        }
        let decision = decision(ended);
        self.said(&decision.tests).await;
        let wrote = lock.tested(url, system_time(at_ms), &decision).await;
        Ok(wrote.map_err(Error::Store)?.into())
    }

    /// The tests `order` of `who` at `at_ms`, those that apply, up to the first that says alias; and why they stopped
    /// before their end.
    async fn tests(
        &self,
        store: &Store,
        view: &View<'_>,
        who: &Who,
        order: [Test; 2],
        at_ms: i64,
    ) -> Result<(Vec<Ended>, Option<Held>), Error> {
        let mut ended: Vec<Ended> = Vec::new();
        for test in order {
            let done = match test {
                Test::Pair => match view.pair(&who.url) {
                    Some(twin) if twin.relay.state == State::Active => {
                        self.compared(store, who, twin, None, at_ms).await
                    }
                    // Only a pair alias has a result here: it is no copy of a twin that is not `active`.
                    Some(twin)
                        if twin.relay.state == State::Dormant
                            && view.target(who.relay()) == Some(twin.relay.id) =>
                    {
                        Ok(no_connection(who, twin.relay.id, at_ms))
                    }
                    _ => continue,
                },
                Test::Path | Test::OwnPath => match view.path_reference(who.relay(), &who.key) {
                    Some(reference) => self.path(store, view, who, reference, test, at_ms).await,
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

    /// The path test of `who` against `reference`: step 1, from its row while that is no older than 30 days, then
    /// steps 2 and 3 where the endpoint is catch-all.
    async fn path(
        &self,
        store: &Store,
        view: &View<'_>,
        who: &Who,
        reference: &RelayEndpoint,
        test: Test,
        at_ms: i64,
    ) -> Result<Ended, Stop> {
        let cached = view.rows.get(&who.key).filter(|e| !is_due(Some(e), at_ms));
        if test == Test::OwnPath {
            let step1 = cached.map(|e| &e.step1);
            return self.compared(store, who, reference, step1, at_ms).await;
        }
        let (step1, from_ms) = match cached {
            Some(row) => (row.step1.clone(), row.catch_all_at.map_or(at_ms, unix_ms)),
            None => {
                self.room(reference).await?;
                (self.step1(store, who, at_ms).await?, at_ms)
            }
        };
        let recheck_ms = match &step1 {
            Step1::CatchAll(_) => {
                return self
                    .compared(store, who, reference, Some(&step1), at_ms)
                    .await;
            }
            Step1::ByPath => from_ms.saturating_add(RETEST_MS),
            Step1::NoResult => at_ms.saturating_add(NO_RESULT_MS),
        };
        Ok(Ended {
            row: at_step1(who, reference.relay.id, &step1, at_ms),
            recheck_ms,
            answered: true,
        })
    }

    async fn room(&self, reference: &RelayEndpoint) -> Result<(), Held> {
        // A stored URL that the URL rules refuse has no endpoint, so it is no reference.
        let url = canonical(&reference.relay.url).map_err(|_| Held::Late)?;
        self.asks.room(&url).await
    }

    /// Step 1 for the endpoint and parent path of `who`, whose result goes into its row.
    async fn step1(&self, store: &Store, who: &Who, at_ms: i64) -> Result<Step1, Stop> {
        let Some(url) = random_path(&who.url, &who.key.parent, rand::random()) else {
            return Ok(Step1::NoResult);
        };
        let step1 = self.asks.random(&url).await?;
        write_step1(store, &who.key, &step1, at_ms).await?;
        Ok(step1)
    }

    /// Steps 2 and 3 between `who` and `reference`; `step1` is of a path test.
    async fn compared(
        &self,
        store: &Store,
        who: &Who,
        reference: &RelayEndpoint,
        step1: Option<&Step1>,
        at_ms: i64,
    ) -> Result<Ended, Stop> {
        self.room(reference).await?;
        let doc_norm = match who.doc_norm {
            Some(asked) => asked,
            None => {
                let stored = self.stored(store, who.checked(), reference.relay.host);
                match stored.await? {
                    Some(found) => Some(found),
                    None => self.asks.document(&who.url).await?,
                }
            }
        };
        self.content(store, who, doc_norm, reference, step1, at_ms)
            .await
    }

    /// Step 3 between `who`, whose document has `doc_norm`, and `reference`, with the document rule where `step1` says
    /// catch-all. A relay has its stored document; a reference with none stored is asked for it only when the tested URL
    /// has one, as there is nothing to set beside it else.
    async fn content(
        &self,
        store: &Store,
        who: &Who,
        doc_norm: Option<[u8; 32]>,
        reference: &RelayEndpoint,
        step1: Option<&Step1>,
        at_ms: i64,
    ) -> Result<Ended, Stop> {
        let url = canonical(&reference.relay.url).map_err(|_| Held::Late)?;
        let id = reference.relay.id;
        let doc_norm_ref = match doc_norm {
            Some(_) => self.document_of(store, reference).await?,
            None => self.stored(store, Some(id), reference.relay.host).await?,
        };
        let sides = [
            Side {
                url: &who.url,
                relay: who.relay(),
            },
            Side {
                url: &url,
                relay: Some(id),
            },
        ];
        let doc_norms = [doc_norm, doc_norm_ref];
        let rule = match step1 {
            Some(Step1::CatchAll(random)) => Some(Rule {
                random: (who.is != Is::Random).then_some(random),
                doc_norms,
            }),
            _ => None,
        };
        let measured = measure(self.asks, sides, rule.as_ref(), at_ms).await?;
        let mut row = AliasTest {
            step: Step::Content,
            catch_all: step1.and_then(catch_all),
            doc_norms,
            verdict: measured.verdict,
            ..empty(who, id, at_ms)
        };
        let answered = measured.comparison.is_some();
        if let Some(c) = measured.comparison {
            (row.step, row.events) = (c.step, c.events);
            (row.overlap, row.access) = (c.overlap, c.access);
        }
        let wait = if answered { RETEST_MS } else { NO_RESULT_MS };
        Ok(Ended {
            row,
            recheck_ms: at_ms.saturating_add(wait),
            answered,
        })
    }

    /// The `doc_norm` of the document of `reference`: the stored one, or one `GET` with none stored.
    async fn document_of(
        &self,
        store: &Store,
        reference: &RelayEndpoint,
    ) -> Result<Option<[u8; 32]>, Stop> {
        let of = &reference.relay;
        if let Some(stored) = self.stored(store, Some(of.id), of.host).await? {
            return Ok(Some(stored));
        }
        let url = canonical(&of.url).map_err(|_| Held::Late)?;
        Ok(self.asks.document(&url).await?)
    }

    /// The `doc_norm` of the stored document of `relay`, a relay of `host`.
    async fn stored(
        &self,
        store: &Store,
        relay: Option<RelayId>,
        host: u32,
    ) -> Result<Option<[u8; 32]>, Error> {
        let Some(relay) = relay else { return Ok(None) };
        let found = store.doc_versions(&[(relay, host)]).await;
        let found = found.map_err(Error::Store)?;
        Ok(found.first().map(|(_, version)| version.doc_norm))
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
            is: if is_alias {
                Is::Alias(r.relay.id)
            } else {
                Is::Active(r.relay.id)
            },
            url,
            key,
            doc_norm: None,
        };
        let order = if is_alias && !view.pair_alias(r) {
            [Test::OwnPath, Test::Pair]
        } else {
            [Test::Pair, Test::Path]
        };
        let at_ms = clock.now_ms();
        // An alias of a target that is down is tested as any URL.
        let target = r.alias.of.and_then(|of| view.registry.relay(of));
        let alone = order[0] == Test::OwnPath
            && target.is_some_and(|t| !t.alias.down)
            && !self.memory().own.contains(&who.key);
        let of_random = view.one_document(&who.key, at_ms).filter(|_| alone);
        let reference = view.path_reference(who.relay(), &who.key);
        let by_document = match reference.zip(of_random) {
            Some((reference, of_random)) => {
                self.by_document(store, &mut who, reference, of_random, at_ms)
                    .await
            }
            None => Ok(None),
        };
        let (ended, held) = match by_document {
            Ok(Some(ended)) => (vec![ended], None),
            Ok(None) => self.tests(store, view, &who, order, at_ms).await?,
            Err(Stop::Held(held)) => (Vec::new(), Some(held)),
            Err(Stop::Failed(e)) => return Err(e),
        };
        if let Some(held) = held {
            self.keep(lock, &rows_of(ended)).await?;
            return Ok(Ran::Held(held));
        }
        let Some(first) = ended.first() else {
            return Ok(Ran::Nothing);
        };
        // An alias whose own test got no answer stays one while its target is not down: nothing says that it is
        // another relay. With its target down it is validated as any URL.
        let unanswered = !first.answered && target.is_some_and(|t| !t.alias.down);
        let verdict = verdict(&ended);
        let mut decision = decision(ended);
        if is_alias && verdict != Verdict::Alias {
            let outcome = if unanswered {
                None
            } else {
                Some(self.asks.attempt(&who.url, at_ms).await)
            };
            match outcome {
                Some(Outcome::Passed) => {}
                Some(outcome @ (Outcome::Later(_) | Outcome::Late)) => {
                    self.keep(lock, &decision.tests).await?;
                    return Ok(Ran::Held(match outcome {
                        Outcome::Later(until) => Held::Later(until),
                        _ => Held::Late,
                    }));
                }
                Some(Outcome::Failed(_)) if self.memory().failed(r.relay.id, at_ms) => {
                    self.keep(lock, &decision.tests).await?;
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
        self.said(&decision.tests).await;
        let wrote = lock
            .retested(&who.url, was, system_time(at_ms), &decision)
            .await
            .map_err(Error::Store)?;
        if wrote != Wrote::Written {
            return Ok(Ran::Dropped);
        }
        let mut memory = self.memory();
        memory.ladders.remove(&r.relay.id);
        if let Some(unproven) = &mut memory.unproven
            && unproven.remove(&r.relay.id).is_some()
            && unanswered
        {
            unproven.insert(r.relay.id, at_ms.saturating_add(NO_RESULT_MS));
        }
        Ok(Ran::Ended(verdict))
    }

    /// The endpoint test of `key` (docs/spec/census.md#alias-retest): step 1 on a new random path, then step 3 between
    /// that path and the reference of the endpoint where it is catch-all.
    async fn endpoint(
        &self,
        store: &Store,
        lock: &CensusLock,
        clock: &dyn Clock,
        view: &View<'_>,
        key: &EndpointKey,
    ) -> Result<Ran, Error> {
        let (Some(reference), Some(origin)) = (view.registry.reference(key), view.origin(key))
        else {
            return Ok(Ran::Nothing);
        };
        let at_ms = clock.now_ms();
        let wait = || {
            let at = at_ms.saturating_add(NO_RESULT_MS);
            self.memory().waits.insert(key.clone(), at);
        };
        let Some(url) = random_path(&origin, &key.parent, rand::random()) else {
            tracing::warn!(
                host = key.host,
                "the URL rules refuse the random path of a parent path: no test"
            );
            wait();
            return Ok(Ran::Nothing);
        };
        let who = Who {
            is: Is::Random,
            url,
            key: key.clone(),
            doc_norm: None,
        };
        let step1 = match self.room(reference).await {
            Ok(()) => self.asks.random(&who.url).await,
            Err(held) => Err(held),
        };
        let step1 = match step1 {
            Ok(step1) => step1,
            Err(held) => return Ok(Ran::Held(held)),
        };
        let row = match &step1 {
            Step1::CatchAll(random) => {
                let compared = self
                    .content(store, &who, random.doc_norm, reference, Some(&step1), at_ms)
                    .await;
                match compared {
                    Ok(ended) if ended.answered => ended.row,
                    // The reference or the random path gave no answer this time: it says nothing of the aliases.
                    Ok(ended) => {
                        write_step1(store, key, &step1, at_ms).await?;
                        self.keep(lock, &[ended.row]).await?;
                        wait();
                        return Ok(Ran::Ended(Verdict::Inconclusive));
                    }
                    Err(Stop::Held(held)) => return Ok(Ran::Held(held)),
                    Err(Stop::Failed(e)) => return Err(e),
                }
            }
            Step1::ByPath => at_step1(&who, reference.relay.id, &step1, at_ms),
            Step1::NoResult => {
                let row = at_step1(&who, reference.relay.id, &step1, at_ms);
                self.keep(lock, &[row]).await?;
                wait();
                return Ok(Ran::Ended(Verdict::Inconclusive));
            }
        };
        let stays = row.verdict == Verdict::Alias;
        // Where the document of a path says alone that it is an alias, each one is asked at its own time.
        let each = stays && !view.separate && row.doc_norms[0].is_some();
        let aliases = view.path_aliases(key).filter(|_| !each);
        let aliases: Vec<RelayId> = aliases.map(|r| r.relay.id).collect();
        let at = system_time(at_ms);
        let recheck_at = if stays {
            system_time(at_ms.saturating_add(RETEST_MS))
        } else {
            at
        };
        self.said(std::slice::from_ref(&row)).await;
        let wrote = lock
            .aliases_tested(&row, &aliases, stays.then_some(at), recheck_at)
            .await
            .map_err(Error::Store)?;
        if wrote != Wrote::Written {
            return Ok(Ran::Dropped);
        }
        write_step1(store, key, &step1, at_ms).await?;
        if !stays && !aliases.is_empty() {
            self.memory().own.insert(key.clone());
        }
        Ok(Ran::Ended(row.verdict))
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

impl From<Wrote> for Entry {
    fn from(wrote: Wrote) -> Entry {
        match wrote {
            Wrote::Written => Entry::Entered,
            Wrote::Taken => Entry::Taken,
            Wrote::Dropped => Entry::Dropped,
        }
    }
}

/// Writes `step1` of the endpoint and parent path `key` into its row. No result writes nothing: a row with an older
/// result keeps it.
async fn write_step1(
    store: &Store,
    key: &EndpointKey,
    step1: &Step1,
    at_ms: i64,
) -> Result<(), Error> {
    if *step1 == Step1::NoResult {
        return Ok(());
    }
    let row = Endpoint {
        host: key.host,
        scheme: key.scheme,
        port: key.port,
        parent: key.parent.clone(),
        step1: step1.clone(),
        catch_all_at: Some(system_time(at_ms)),
    };
    store.endpoint_result(&row).await.map_err(Error::Store)
}

fn catch_all(step1: &Step1) -> Option<bool> {
    match step1 {
        Step1::CatchAll(_) => Some(true),
        Step1::ByPath => Some(false),
        Step1::NoResult => None,
    }
}

/// The row of a path test of `who` that ended at step 1.
fn at_step1(who: &Who, reference: RelayId, step1: &Step1, at_ms: i64) -> AliasTest {
    AliasTest {
        step: Step::RandomPath,
        catch_all: catch_all(step1),
        verdict: match step1 {
            Step1::ByPath => Verdict::Separate,
            Step1::NoResult | Step1::CatchAll(_) => Verdict::Inconclusive,
        },
        ..empty(who, reference, at_ms)
    }
}

/// The result of a pair alias whose twin is `dormant`: a `ws` URL whose `wss` twin is not `active` is a normal relay.
fn no_connection(who: &Who, twin: RelayId, at_ms: i64) -> Ended {
    Ended {
        row: AliasTest {
            verdict: Verdict::Separate,
            ..empty(who, twin, at_ms)
        },
        recheck_ms: at_ms.saturating_add(RETEST_MS),
        answered: true,
    }
}

/// The row of a test of `who` that measured nothing.
fn empty(who: &Who, reference: RelayId, at_ms: i64) -> AliasTest {
    AliasTest {
        relay: who.relay(),
        url: who.url.clone(),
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

fn rows_of(ended: Vec<Ended>) -> Vec<AliasTest> {
    ended.into_iter().map(|e| e.row).collect()
}

/// The verdict of the tests of a URL: that of the last one, as a test that says alias is the last.
fn verdict(ended: &[Ended]) -> Verdict {
    ended
        .last()
        .map_or(Verdict::Inconclusive, |e| e.row.verdict)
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
    /// Forgets the own tests of an endpoint of `view` that are all made.
    fn settle(&mut self, view: &View<'_>, now_ms: i64) {
        let Some(host) = view
            .registry
            .relays()
            .iter()
            .find_map(|r| Some(r.key.as_ref()?.host))
        else {
            return;
        };
        self.own.retain(|key| {
            key.host != host || view.path_aliases(key).any(|r| plan::came(r, now_ms))
        });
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
