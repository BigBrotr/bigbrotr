//! The doors of the alias test (docs/spec/census.md#alias-test): the reference of an endpoint, which the census and
//! collect read by one rule, the `alias_tests` rows, and the registry writes of a verdict on the session of the census
//! lock.
//!
//! A verdict is one transaction (docs/spec/census.md#alias-test, "No alias points to an alias when it is decided"): the
//! URL lock, then the rows of the tested relay and of each reference locked in id order and read again, the registry
//! write, the rows of its tests in `alias_journal`, the commit. So a verdict that is dropped, as a reference is no
//! longer `active`, leaves no row of a test, and a verdict that stands has its rows, whatever ends the census before the
//! next round sends them to ClickHouse (`CensusLock::take_tests`).

use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use bigbrotr_core::RelayId;
use bigbrotr_core::url::RelayUrl;
use serde::{Deserialize, Serialize};
use tokio_postgres::{GenericClient, Transaction};

use crate::canon::{self, RegistryRow};
use crate::census::CensusLock;
use crate::pg::rows::alias_journal;
use crate::pg::rows::candidate::Status;
use crate::pg::rows::endpoint::Scheme;
use crate::pg::rows::get;
use crate::pg::rows::registry as rows;
use crate::pg::rows::relay_state::{self, Decided};
use crate::pg::{Again, EndpointKey, RelayEndpoint, State, deadlock, relay_key};
use crate::registry;
use crate::{Error, Store, ch_error, pg_error};

/// The `alias_method` of a decision of the alias test, and the `method` of its row.
pub const METHOD: &str = "live-v1";

/// The verdict of one run of a test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Alias,
    Separate,
    Inconclusive,
}

/// The step that gave a verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// A result with no connection: the twin of a pair alias is not `active`.
    None,
    RandomPath,
    /// The document rule.
    Document,
    Content,
    /// The document of the tested URL is that of the random path and of the reference: no other step ran.
    OneDocument,
}

/// One run of an alias test: a row of `alias_tests` (docs/spec/census.md#alias-row). In each pair the tested URL is
/// first, then the reference.
#[derive(Clone, Debug, PartialEq)]
pub struct AliasTest {
    /// `None` for a candidate and for the random path of an endpoint test.
    pub relay: Option<RelayId>,
    pub url: RelayUrl,
    pub reference: RelayId,
    pub at_ms: i64,
    pub step: Step,
    /// `None`: no step 1, or no result of it.
    pub catch_all: Option<bool>,
    pub doc_norms: [Option<[u8; 32]>; 2],
    pub events: [u16; 2],
    pub overlap: f32,
    pub access: [String; 2],
    pub verdict: Verdict,
}

impl AliasTest {
    /// Whether it makes its reference one of `Store::separate_from`.
    pub fn separates(&self) -> bool {
        self.verdict == Verdict::Separate && self.step != Step::None
    }
}

/// What the tests of one relay say.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    /// The tests that ran: a row each. Their references must still be `active` when the decision is written.
    pub tests: Vec<AliasTest>,
    /// `Some`: an alias of that relay.
    pub alias_of: Option<RelayId>,
    pub recheck_at: SystemTime,
}

/// What came of the write of a decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrote {
    Written,
    /// Another writer changed the row of the tested URL meanwhile: nothing is written.
    Taken,
    /// A reference is no longer `active`, or PostgreSQL ended the transaction to break a deadlock: nothing is written,
    /// and the test runs again.
    Dropped,
}

// docs/spec/census.md#alias-test.
/// The relays of a read of the registry by id and URL, and the reference of each endpoint: its root URL while that is
/// `active`; else, when the root is an alias, the end of its chain by the rule of the relay map, while that is
/// `active`; else its oldest `active` URL, the one with the lowest id.
pub struct Registry<'r> {
    relays: &'r [RelayEndpoint],
    by_id: HashMap<RelayId, &'r RelayEndpoint>,
    map: canon::Map,
    references: HashMap<(i32, &'static str, i32), Stands>,
}

/// A relay that can be the reference of its endpoint: the least one is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Stands {
    path: bool,
    relay: RelayId,
    /// The relay itself, or the end of the chain of an alias.
    reference: RelayId,
}

impl<'r> Registry<'r> {
    pub fn new(relays: &'r [RelayEndpoint]) -> Registry<'r> {
        let rows: Vec<RegistryRow> = relays
            .iter()
            .map(|r| RegistryRow {
                relay: r.relay.id.0,
                alias_of: r.alias.of.map(|of| of.0),
                state_at_ms: r.alias.state_ms,
            })
            .collect();
        let mut registry = Registry {
            relays,
            by_id: relays.iter().map(|r| (r.relay.id, r)).collect(),
            map: canon::compute(&rows),
            references: HashMap::new(),
        };
        for r in relays {
            if let (Some(key), Some(this)) = (&r.key, registry.stands(r)) {
                let first = registry.references.entry(endpoint(key)).or_insert(this);
                *first = this.min(*first);
            }
        }
        registry
    }

    fn stands(&self, r: &RelayEndpoint) -> Option<Stands> {
        let reference = match r.relay.state {
            State::Active => r.relay.id,
            State::Alias if is_root(r) => {
                let end = RelayId(self.map.of(r.relay.id.0));
                self.relay(end)
                    .filter(|e| e.relay.state == State::Active)?
                    .relay
                    .id
            }
            State::Alias | State::Dormant | State::Blocked => return None,
        };
        Some(Stands {
            path: !is_root(r),
            relay: r.relay.id,
            reference,
        })
    }

    pub fn relays(&self) -> &'r [RelayEndpoint] {
        self.relays
    }

    pub fn relay(&self, id: RelayId) -> Option<&'r RelayEndpoint> {
        self.by_id.get(&id).copied()
    }

    pub fn of_url(&self, url: &RelayUrl) -> Option<&'r RelayEndpoint> {
        self.relays.iter().find(|r| r.relay.url == url.as_str())
    }

    /// The reference of the endpoint of `key`; `None` when no test runs there.
    pub fn reference(&self, key: &EndpointKey) -> Option<&'r RelayEndpoint> {
        self.relay(self.references.get(&endpoint(key))?.reference)
    }

    /// As `reference`, for the re-test of `alias`: with its row left out, as the chain of a root alias gives the
    /// relay that this test asks about.
    pub fn reference_for(&self, alias: RelayId, key: &EndpointKey) -> Option<&'r RelayEndpoint> {
        let of_endpoint = self
            .relays
            .iter()
            .filter(|r| r.relay.id != alias && r.key.as_ref().map(endpoint) == Some(endpoint(key)));
        let first = of_endpoint.filter_map(|r| self.stands(r)).min()?;
        self.relay(first.reference)
    }
}

/// The endpoint of `key`: its host, scheme and port.
fn endpoint(key: &EndpointKey) -> (i32, &'static str, i32) {
    let scheme: Scheme = key.scheme;
    (key.host, scheme.as_str(), key.port)
}

/// Whether the URL of `r` has no path.
fn is_root(r: &RelayEndpoint) -> bool {
    r.relay
        .url
        .split_once("://")
        .is_some_and(|(_, rest)| !rest.contains('/'))
}

/// A row of `alias_tests`, which waits in `alias_journal` until a round sends it. A stop leaves rows there for the next
/// version of the program, so a column that comes later needs a default here.
#[derive(Clone, Debug, PartialEq, clickhouse::Row, Serialize, Deserialize)]
pub(crate) struct TestRow {
    relay: u32,
    url: String,
    reference: u32,
    at: i64,
    method: String,
    step: i8,
    catch_all: Option<u8>,
    doc_norm_relay: Option<[u8; 32]>,
    doc_norm_ref: Option<[u8; 32]>,
    n_relay: u16,
    n_ref: u16,
    overlap: f32,
    access_relay: String,
    access_ref: String,
    verdict: i8,
}

const ALIAS: i8 = 1;
const SEPARATE: i8 = 2;
const NO_STEP: i8 = 0;
const ONE_DOCUMENT: i8 = 4;

impl TestRow {
    /// `AliasTest::separates` of the test.
    fn separates(&self) -> bool {
        self.verdict == SEPARATE && self.step != NO_STEP
    }

    /// The reference and the document of an alias verdict by one document with none of the reference.
    fn unproven(&self) -> Option<Given> {
        let alone =
            self.verdict == ALIAS && self.step == ONE_DOCUMENT && self.doc_norm_ref.is_none();
        Some(Given {
            relay: self.reference,
            doc_norm: self.doc_norm_relay.filter(|_| alone)?,
        })
    }
}

/// A relay and the `doc_norm` of a document of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, clickhouse::Row, Deserialize)]
struct Given {
    relay: u32,
    doc_norm: [u8; 32],
}

/// The most documents in one statement, whose text the engine takes up to 262,144 bytes (`max_query_size`): one takes at
/// most 92 bytes.
const GIVEN: usize = 2_048;

impl From<&AliasTest> for TestRow {
    fn from(t: &AliasTest) -> TestRow {
        let [access_relay, access_ref] = t.access.clone();
        TestRow {
            relay: t.relay.map_or(0, |r| r.0),
            url: t.url.as_str().to_owned(),
            reference: t.reference.0,
            at: t.at_ms,
            method: METHOD.to_owned(),
            step: match t.step {
                Step::None => NO_STEP,
                Step::RandomPath => 1,
                Step::Document => 2,
                Step::Content => 3,
                Step::OneDocument => ONE_DOCUMENT,
            },
            catch_all: t.catch_all.map(u8::from),
            doc_norm_relay: t.doc_norms[0],
            doc_norm_ref: t.doc_norms[1],
            n_relay: t.events[0],
            n_ref: t.events[1],
            overlap: t.overlap,
            access_relay,
            access_ref,
            verdict: match t.verdict {
                Verdict::Alias => ALIAS,
                Verdict::Separate => SEPARATE,
                Verdict::Inconclusive => 3,
            },
        }
    }
}

/// The rows of `tests`, on the session of the census lock, so a census that lost its lock writes none.
async fn journal(c: &impl GenericClient, tests: &[AliasTest]) -> Result<(), Error> {
    let rows: Vec<TestRow> = tests.iter().map(TestRow::from).collect();
    alias_journal::add(c, &rows).await
}

impl Store {
    /// The relays that were the reference of a test that said separate, one with no connection apart
    /// (docs/spec/census.md#one-document): `AliasTest::separates` says the same of one test.
    pub async fn separate_from(&self) -> Result<HashSet<RelayId>, Error> {
        // The journal first: a row leaves it once it is in ClickHouse.
        let waiting = self.waiting_tests().await?;
        let waiting = waiting.iter().filter(|t| t.separates());
        let waiting = waiting.map(|t| t.reference);
        let found: Vec<u32> = self
            .clickhouse()
            .query(
                "SELECT DISTINCT reference FROM alias_tests WHERE verdict = 'separate' AND step != 'none'",
            )
            .fetch_all()
            .await
            .map_err(ch_error("read the hosts with separate paths"))?;
        Ok(found.into_iter().chain(waiting).map(RelayId).collect())
    }

    /// The rows of `alias_journal`, the oldest first.
    async fn waiting_tests(&self) -> Result<Vec<TestRow>, Error> {
        let waiting = self
            .postgres_run(Again::Always, |pg| async move {
                alias_journal::oldest(&*pg, usize::MAX).await
            })
            .await?;
        Ok(waiting.into_iter().map(|(_, test)| test).collect())
    }

    /// The URLs whose last alias verdict stands on the document of the random path alone: its row has no document of the
    /// reference, and no check and no test ever had that one from the reference (docs/spec/census.md#alias-retest). Each with
    /// the time in ms of its last test. The census writes no such verdict: only those of an earlier version are read here.
    pub async fn unproven_aliases(&self) -> Result<HashMap<String, i64>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            url: String,
            reference: u32,
            doc_norm: [u8; 32],
            tested: i64,
        }
        let at = "read the aliases with no document of their reference";
        // The journal first: a row leaves it once it is in ClickHouse.
        let waiting = self.waiting_tests().await?;
        let rows: Vec<R> = self
            .clickhouse()
            .query(
                "SELECT url, last.3 AS reference, assumeNotNull(last.4) AS doc_norm, tested FROM ( \
                   SELECT url, toUnixTimestamp64Milli(max(at)) AS tested, \
                     argMaxIf(tuple(step = 'one-document', isNull(doc_norm_ref), reference, doc_norm_relay), at, \
                       verdict = 'alias') AS last \
                   FROM alias_tests WHERE url IN ( \
                     SELECT url FROM alias_tests WHERE step = 'one-document' AND doc_norm_ref IS NULL) \
                   GROUP BY url) \
                 WHERE last.1 AND last.2 AND isNotNull(last.4)",
            )
            .fetch_all()
            .await
            .map_err(ch_error(at))?;
        let mut found: HashMap<String, (Given, i64)> = rows
            .into_iter()
            .map(|r| {
                let of = Given {
                    relay: r.reference,
                    doc_norm: r.doc_norm,
                };
                (r.url, (of, r.tested))
            })
            .collect();
        let mut given: HashSet<Given> = waiting
            .iter()
            .filter_map(|t| {
                Some(Given {
                    relay: t.reference,
                    doc_norm: t.doc_norm_ref?,
                })
            })
            .collect();
        for test in waiting {
            if let Some(of) = test.unproven() {
                found.insert(test.url, (of, test.at));
            } else if test.verdict == ALIAS {
                found.remove(&test.url);
            } else if let Some((_, tested)) = found.get_mut(&test.url) {
                *tested = test.at;
            }
        }
        let asked: HashSet<Given> = found.values().map(|(of, _)| *of).collect();
        let asked: Vec<Given> = asked.into_iter().collect();
        for part in asked.chunks(GIVEN) {
            let of: Vec<String> = part
                .iter()
                .map(|g| format!("({}, unhex('{}'))", g.relay, hex::encode(g.doc_norm)))
                .collect();
            let rows: Vec<Given> = self
                .clickhouse()
                .query(&format!(
                    "SELECT DISTINCT relay, doc AS doc_norm FROM ( \
                       SELECT relay, assumeNotNull(doc_norm) AS doc FROM checks \
                       WHERE type = 'nip11' AND doc_norm IS NOT NULL \
                       UNION ALL \
                       SELECT reference, assumeNotNull(doc_norm_ref) FROM alias_tests WHERE doc_norm_ref IS NOT NULL) \
                     WHERE (relay, doc) IN ({})",
                    of.join(", ")
                ))
                .fetch_all()
                .await
                .map_err(ch_error(at))?;
            given.extend(rows);
        }
        found.retain(|_, (of, _)| !given.contains(of));
        Ok(found
            .into_iter()
            .map(|(url, (_, tested))| (url, tested))
            .collect())
    }
}

/// A relay as its re-test read it: its decision is written only while it is still that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Was {
    pub relay: RelayId,
    pub state: State,
    pub alias_of: Option<RelayId>,
}

impl CensusLock {
    /// Writes the rows of `tests` that change no relay. Those of a verdict go with it.
    pub async fn alias_tests(&self, tests: &[AliasTest]) -> Result<(), Error> {
        journal(&*self.session().await, tests).await
    }

    /// Enters the `waiting` candidate `url` at `at` by the decision of its alias test: `active`, or an `alias`
    /// (`registry::entered`).
    pub async fn tested(
        &self,
        url: &RelayUrl,
        at: SystemTime,
        decision: &Decision,
    ) -> Result<Wrote, Error> {
        let step = "write the alias test of a candidate";
        let mut pg = self.session().await;
        let written = async {
            let tx = pg.transaction().await.map_err(pg_error(step))?;
            rows::lock(&tx, url).await?;
            if !matches!(
                rows::candidate_for_update(&tx, url).await?,
                Some((Status::Waiting, _))
            ) {
                return Ok(Wrote::Taken);
            }
            if !references_active(&tx, &decision.tests).await? {
                return Ok(Wrote::Dropped);
            }
            registry::entered(&tx, url, at, Some(decision)).await?;
            journal(&tx, &decision.tests).await?;
            tx.commit().await.map_err(pg_error(step))?;
            Ok(Wrote::Written)
        };
        dropped(written.await)
    }

    /// Writes the decision of a re-test of `was`, the relay of `url`, at `at`: an alias of `alias_of`, or `active`, with
    /// the reason `alias-retest` in its log row when that changes it (`relay_state::decide`).
    pub async fn retested(
        &self,
        url: &RelayUrl,
        was: Was,
        at: SystemTime,
        decision: &Decision,
    ) -> Result<Wrote, Error> {
        let step = "write the alias test of a relay";
        let mut pg = self.session().await;
        let written = async {
            let tx = pg.transaction().await.map_err(pg_error(step))?;
            rows::lock(&tx, url).await?;
            let mut ids = references(&decision.tests);
            ids.push(was.relay);
            let locked = lock(&tx, &ids).await?;
            let still = Locked {
                id: was.relay,
                state: was.state,
                alias_of: was.alias_of,
                operator: false,
            };
            if !locked.contains(&still) {
                return Ok(Wrote::Taken);
            }
            if !active(&locked, &decision.tests) {
                return Ok(Wrote::Dropped);
            }
            let alias_of = decision.alias_of.map(relay_key).transpose()?;
            relay_state::decide(
                &tx,
                &Decided {
                    relay: relay_key(was.relay)?,
                    alias_of,
                    method: METHOD,
                    at,
                    recheck_at: Some(decision.recheck_at),
                    reason: "alias-retest",
                },
            )
            .await?;
            journal(&tx, &decision.tests).await?;
            tx.commit().await.map_err(pg_error(step))?;
            Ok(Wrote::Written)
        };
        dropped(written.await)
    }

    /// Writes the end of an endpoint test into `aliases`, the path aliases of its endpoint and parent path that are
    /// still that, and its row: `recheck_at`, and with `alias_at` the time of a test that keeps them aliases.
    pub async fn aliases_tested(
        &self,
        test: &AliasTest,
        aliases: &[RelayId],
        alias_at: Option<SystemTime>,
        recheck_at: SystemTime,
    ) -> Result<Wrote, Error> {
        let step = "write the alias test of an endpoint";
        let ids = aliases
            .iter()
            .map(|r| relay_key(*r))
            .collect::<Result<Vec<i32>, Error>>()?;
        let mut pg = self.session().await;
        let written = async {
            let tx = pg.transaction().await.map_err(pg_error(step))?;
            if !references_active(&tx, std::slice::from_ref(test)).await? {
                return Ok(Wrote::Dropped);
            }
            tx.execute(
                "UPDATE relay SET recheck_at = $2, alias_at = coalesce($3, alias_at), \
                   alias_method = CASE WHEN $3 IS NULL THEN alias_method ELSE $4 END \
                 WHERE id IN (SELECT id FROM relay WHERE id = ANY($1) AND state = 'alias' \
                   AND alias_method IS DISTINCT FROM 'operator' ORDER BY id FOR NO KEY UPDATE)",
                &[&ids, &recheck_at, &alias_at, &METHOD],
            )
            .await
            .map_err(pg_error(step))?;
            journal(&tx, std::slice::from_ref(test)).await?;
            tx.commit().await.map_err(pg_error(step))?;
            Ok(Wrote::Written)
        };
        dropped(written.await)
    }
}

/// A transaction that PostgreSQL ended to break a deadlock is a dropped change (docs/spec/census.md#alias-test).
fn dropped(written: Result<Wrote, Error>) -> Result<Wrote, Error> {
    match written {
        Err(e) if deadlock(&e) => Ok(Wrote::Dropped),
        written => written,
    }
}

/// A `relay` row that a decision locks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Locked {
    id: RelayId,
    state: State,
    alias_of: Option<RelayId>,
    operator: bool,
}

/// The rows of `ids`, locked in id order, as the judgements of a round take them.
async fn lock(tx: &Transaction<'_>, ids: &[RelayId]) -> Result<Vec<Locked>, Error> {
    let at = "lock the relays of an alias test";
    let keys = ids
        .iter()
        .map(|r| relay_key(*r))
        .collect::<Result<Vec<i32>, Error>>()?;
    let rows = tx
        .query(
            "SELECT id, state, CASE WHEN state = 'alias' THEN alias_of END, \
               coalesce(alias_method = 'operator', false) \
             FROM relay WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE",
            &[&keys],
        )
        .await
        .map_err(pg_error(at))?;
    rows.iter()
        .map(|r| {
            Ok(Locked {
                id: registry::relay_id(get(r, 0, at)?),
                state: get(r, 1, at)?,
                alias_of: get::<Option<i32>>(r, 2, at)?.map(registry::relay_id),
                operator: get(r, 3, at)?,
            })
        })
        .collect()
}

/// The references of `tests` that a verdict stands on: a result with no connection has a target that is not `active`.
fn references(tests: &[AliasTest]) -> Vec<RelayId> {
    tests
        .iter()
        .filter(|t| t.step != Step::None)
        .map(|t| t.reference)
        .collect()
}

fn active(locked: &[Locked], tests: &[AliasTest]) -> bool {
    references(tests).iter().all(|r| {
        locked
            .iter()
            .any(|l| l.id == *r && l.state == State::Active)
    })
}

/// Locks the references of `tests` and says whether each is still `active`.
async fn references_active(tx: &Transaction<'_>, tests: &[AliasTest]) -> Result<bool, Error> {
    Ok(active(&lock(tx, &references(tests)).await?, tests))
}
