//! The ranking (docs/spec/api.md#res-rank): the newest converged run with a page of its keys, one key of it, and what an
//! estimate from one key reads: the graph of that run, once, and the keys of the answer. A run is shown whole or not at
//! all: a page never holds the keys of two, and a run that did not converge has none.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_core::doc::{
    AuthorRankRun, Cost, EstimateMeaning, EstimateRun, EstimatedKey, Instead, Link, Missing,
    MissingWord, Page, RankDoc, RankEstimateDoc, RankEstimateFormat, RankFormat, RankOver, RankRun,
    RankStatus, RankedKey, Sought,
};
use bigbrotr_core::nip19::{Input, encode};
use bigbrotr_core::rank::{GraphError, OutGraph, Source, Visits, WALKS, scale, walks};
use bigbrotr_core::{Kind, Level, PubKey};
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::periods::Of;
use bigbrotr_store::rank::Edges;
use clickhouse::Row;
use serde::Deserialize;

use crate::cost::costed;
use crate::cursor::{self, Fields, not_one};
use crate::doors::{DAILY, Rest, SQL, USE_SQL, refused, rows, unread};
use crate::error::date;
use crate::reader::Reader;
use crate::status::RANK;
use crate::{Budget, Query, ReadError};

/// The most items of an estimate (start value).
pub const MOST_ESTIMATED: u16 = 1_000;

/// The edges of one statement of the graph: 8 bytes each, half of the largest answer of `reader` (`max_result_bytes`).
const EDGES: u64 = 62_500_000;

/// Which keys of the run a page has.
#[derive(Clone, Debug, Default)]
pub struct RankAsk {
    /// This key alone: `404` when it is not in the graph.
    pub pubkey: Option<PubKey>,
    /// The least scaled rank.
    pub min_rank: Option<u8>,
    /// An insert day: refused, as a ranking keeps only its last state.
    pub as_of: Option<u16>,
}

/// A converged run whose keys are kept (`rank_runs`).
#[derive(Clone, Debug, PartialEq, Row, Deserialize)]
pub(crate) struct Run {
    pub(crate) run: u32,
    pub(crate) as_of: u16,
    pub(crate) started_ms: i64,
    pub(crate) ended_ms: i64,
    pub(crate) seeds: Vec<[u8; 32]>,
    pub(crate) seeds_hash: [u8; 32],
    algorithm: u16,
    pub(crate) nodes: u32,
    pub(crate) listed: u32,
    pub(crate) dangling: u32,
    pub(crate) edges: u64,
    aged_lists: u32,
    pub(crate) passes: u16,
    l1: f64,
    /// The keys with a score above 1 / nodes: those of `below = 0` in `rank`.
    floor: u32,
    max_score: f64,
    /// 32 zero bytes: publication was off.
    service_key: [u8; 32],
}

impl Run {
    /// The seeds as npubs, in the byte order of their keys.
    fn seeds(&self) -> Vec<String> {
        self.seeds.iter().map(|seed| npub(*seed)).collect()
    }
}

/// The run as it stands beside a number that comes from it.
impl From<&Run> for AuthorRankRun {
    fn from(run: &Run) -> AuthorRankRun {
        AuthorRankRun {
            run: run.run,
            as_of: date(run.as_of.into()),
            seeds: run.seeds(),
            seeds_hash: hex::encode(run.seeds_hash),
            nodes: run.nodes,
            listed: run.listed,
            dangling: run.dangling,
            edges: run.edges,
            passes: run.passes,
            converged: true,
        }
    }
}

/// The run whose graph the walks read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Walked {
    pub run: u32,
    /// The cut, an insert day.
    pub as_of: u16,
    pub nodes: u32,
    pub edges: u64,
}

impl Walked {
    /// The memory of the graph, and of the counters of `at_once` estimates beside it.
    pub fn need_bytes(&self, at_once: u64) -> u64 {
        let counters = at_once.saturating_mul(Visits::bytes(self.nodes.into()));
        OutGraph::bytes(self.nodes.into(), self.edges).saturating_add(counters)
    }
}

/// What the walks from one key gave.
#[derive(Clone, Debug, PartialEq)]
pub struct Walks {
    run: Walked,
    from: PubKey,
    /// The most keys of the answer.
    limit: u16,
    /// The nodes of the answer with their scores, the most visited first.
    first: Vec<(u32, f64)>,
    visits: u64,
}

/// The walks from `from` over `graph`, the graph of `run`, for an answer of `limit` keys, on a quarter of the cores
/// (start value). They hold `graph` until their counters are free again. When nobody waits for this any more they end at once.
pub async fn walk<G: AsRef<OutGraph> + Send + 'static>(
    graph: G,
    run: Walked,
    from: Source,
    limit: u16,
) -> Result<Walks, ReadError> {
    let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let threads = NonZeroUsize::new(cores / 4).unwrap_or(NonZeroUsize::MIN);
    let wanted = Wanted(Arc::new(AtomicBool::new(true)));
    let flag = Arc::clone(&wanted.0);
    let work = tokio::task::spawn_blocking(move || {
        let go_on = || flag.load(Ordering::Relaxed);
        let visits = walks(graph.as_ref(), from, run.run, WALKS, threads, go_on)?;
        Ok::<_, GraphError>(visits.map(|visits| {
            let first = visits.first(limit.into()).into_iter();
            Walks {
                run,
                from: from.key,
                limit,
                first: first.map(|node| (node, visits.score(node))).collect(),
                visits: visits.total,
            }
        }))
    });
    let done = match work.await {
        Ok(done) => done.map_err(|e| e.to_string()),
        Err(end) => std::panic::resume_unwind(end.into_panic()),
    };
    drop(wanted);
    let wrong = |detail| ReadError::Row {
        view: "rank_edges",
        detail,
    };
    let done = done.map_err(wrong)?;
    done.ok_or_else(|| wrong("the walks ended early".to_owned()))
}

/// True while the walks have a reader.
struct Wanted(Arc<AtomicBool>);

impl Drop for Wanted {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// A row of `rank`, as an item has it.
#[derive(Clone, Debug, Row, Deserialize)]
struct Key {
    position: u32,
    pubkey: [u8; 32],
    rank: u8,
    score: f64,
    followers: u32,
}

/// The key of a node.
#[derive(Clone, Copy, Debug, Row, Deserialize)]
struct Node {
    node: u32,
    pubkey: [u8; 32],
}

impl Key {
    /// The item of this key; without its followers where the lists that make them are not known.
    fn item(self, knows_lists: bool, names: &Names) -> RankedKey {
        RankedKey {
            pubkey: hex::encode(self.pubkey),
            name: names.get(&self.pubkey),
            position: self.position,
            rank: self.rank,
            score: self.score,
            followers: knows_lists.then_some(self.followers),
        }
    }
}

const PROFILE: u16 = 0;
const FOLLOWS: u16 = 3;

const RUN: &str = "SELECT run, as_of, toUnixTimestamp64Milli(started) AS started_ms, \
                   toUnixTimestamp64Milli(ended) AS ended_ms, seeds, seeds_hash, algorithm, nodes, listed, dangling, \
                   edges, aged_lists, passes, l1, floor, max_score, service_key FROM bigbrotr.rank_runs FINAL";

const KEY: &str = "SELECT position, pubkey, rank, score, followers FROM bigbrotr.rank";

impl Query {
    /// The newest converged run and a page of its keys by position (`bigbrotr rank`, `GET /v1/rank`). A cursor names its
    /// run: a walk that began before a newer run came goes on in its own, as long as its keys are kept, and is
    /// `400 cursor-filter-mismatch` after that.
    pub async fn rank(
        &self,
        ask: &RankAsk,
        limit: u16,
        after: Option<&str>,
        budget: Budget,
    ) -> Result<RankDoc, ReadError> {
        costed(budget, async {
            if let Some(day) = ask.as_of {
                return Err(ReadError::CutNotKept {
                    as_of: date(day.into()),
                    available: None,
                    instead: Instead::Methods("rank"),
                });
            }
            let count = rows(limit)?;
            let limit = u32::try_from(count).unwrap_or(u32::MAX);
            let mut filter = Fields::new();
            if let Some(least) = ask.min_rank {
                filter.insert("min_rank", least.into());
            }
            if let Some(key) = ask.pubkey {
                filter.insert("pubkey", hex::encode(key.0).into());
            }
            let asked = after;
            let after: Option<(u32, u32)> = after.map(|c| cursor::read(c, &filter)).transpose()?;

            let rest = Rest::of(budget);
            let as_of_ms = self.as_of().await?;
            let link = Link::to("/v1/rank").fields(&filter).page(count, asked);
            let mut runs = self.converged(rest).await?;
            let run = match after {
                None => runs.remove(0),
                Some((run, _)) => runs
                    .into_iter()
                    .find(|kept| kept.run == run)
                    .ok_or(ReadError::CursorFilterMismatch)?,
            };
            let least = ask.min_rank.unwrap_or(0);
            let (keys, next) = match ask.pubkey {
                Some(key) => {
                    let key = self.key(run.run, &key, rest).await?;
                    let kept = key.rank >= least;
                    (Vec::from_iter(kept.then_some(key)), None)
                }
                None => {
                    let from = after.map(|(_, position)| position);
                    self.keys(&run, least, from, limit, rest).await?
                }
            };
            let periods = rest.within(self.periods(rest)).await;
            let periods = periods.map_err(|e| refused(e, Sought::Ranking, None, Vec::new()))?;
            let lists = periods.known(
                &self.kinds,
                FOLLOWS,
                Of::TableAt("list_span", run.started_ms),
            );
            let named = keys.iter().map(|key| key.pubkey);
            let names = self.names(named.chain(run.seeds.iter().copied()), rest);
            let names = names.await?;
            let (failed, unknown) = self.failed(rest).await.rank();
            let missing = [
                lists.err().map(|word| ("items.followers".to_owned(), word)),
                names.missing("seed_names", run.seeds.iter()),
                names.missing("items.name", keys.iter().map(|key| &key.pubkey)),
                unknown,
            ];
            Ok(RankDoc {
                format: RankFormat::V1,
                run: run.run,
                as_of: date(run.as_of.into()),
                started_ms: run.started_ms,
                ended_ms: run.ended_ms,
                seeds: run.seeds(),
                seed_names: run.seeds.iter().map(|seed| names.get(seed)).collect(),
                seeds_hash: hex::encode(run.seeds_hash),
                algorithm: run.algorithm,
                nodes: run.nodes,
                listed: run.listed,
                dangling: run.dangling,
                edges: run.edges,
                aged_lists: run.aged_lists,
                passes: run.passes,
                l1: run.l1,
                converged: true,
                floor: run.floor,
                max_score: run.max_score,
                service_key: (run.service_key != [0; 32]).then(|| npub(run.service_key)),
                items: keys
                    .into_iter()
                    .map(|key| key.item(lists.is_ok(), &names))
                    .collect(),
                missing: Missing(missing.into_iter().flatten().collect()),
                failed,
                page: Page {
                    next: next.map(|position| cursor::next(&(run.run, position), &filter)),
                    plan: "rank".to_owned(),
                    cost: Cost::default(),
                    as_of_ms,
                    links: link.into(),
                },
            })
        })
        .await
    }

    /// The runs whose graphs can be walked now, the newest first and at least one: `404` and `503` as `rank`.
    pub async fn walked(&self, budget: Budget) -> Result<Vec<Walked>, ReadError> {
        let runs = self.converged(Rest::of(budget)).await?;
        let walked = runs.iter().map(|run| Walked {
            run: run.run,
            as_of: run.as_of,
            nodes: run.nodes,
            edges: run.edges,
        });
        Ok(walked.collect())
    }

    /// The graph of `run` as the walks read it. One read for every estimate of the run, in the name of the installation
    /// and of no request: its limits are those of SQL.
    pub async fn out_graph(&self, run: Walked) -> Result<OutGraph, ReadError> {
        const WHAT: &str = "graph of the ranking";
        let failed = |source| refused(unread(WHAT, source), Sought::Ranking, None, Vec::new());
        let edges = Edges::start(usize::try_from(run.edges).unwrap_or(usize::MAX), {
            move |edges| {
                let mut taken = 0_u64;
                let graph = OutGraph::from_pairs(run.nodes, edges.inspect(|_| taken += 1))?;
                Ok::<_, GraphError>((graph, taken))
            }
        });
        for (first, last) in parts(run.nodes, run.edges, EDGES) {
            let sql = format!(
                "SELECT source, target FROM bigbrotr.rank_edges WHERE run = {} AND source BETWEEN {first} AND {last} \
                 ORDER BY source, target",
                run.run
            );
            let read = self.statement(&sql, SQL.max_time, None, format!("query {WHAT}"));
            let mut pairs = read.stream();
            edges.take(&mut pairs).await.map_err(failed)?;
        }
        let wrong = |detail: String| ReadError::Row {
            view: "rank_edges",
            detail,
        };
        let (graph, taken) = edges.end().await.map_err(|e| wrong(e.to_string()))?;
        if taken != run.edges {
            // The rows of a run go when two newer ones converged.
            return Err(wrong(format!(
                "{taken} edges of the {} of the run",
                run.edges
            )));
        }
        Ok(graph)
    }

    /// `from` in the graph of `run`: `404 not-found` for a key that is not a node of it.
    pub async fn walk_source(
        &self,
        run: Walked,
        from: PubKey,
        budget: Budget,
    ) -> Result<Source, ReadError> {
        let rest = Rest::of(budget);
        let sql = format!(
            "SELECT node FROM bigbrotr.rank WHERE run = {} AND pubkey = unhex('{}')",
            run.run,
            hex::encode(from.0)
        );
        let found: Result<Vec<u32>, LookupError> =
            self.read(&sql, "node of a key in the ranking", rest).await;
        let node = found
            .map_err(|e| of_rank(e, budget))?
            .first()
            .copied()
            .ok_or(ReadError::NotInTheGraph { run: run.run })?;
        Ok(Source { node, key: from })
    }

    /// The document of these walks.
    pub async fn estimated(
        &self,
        walks: &Walks,
        budget: Budget,
    ) -> Result<RankEstimateDoc, ReadError> {
        let run = walks.run;
        let nodes: Vec<String> = walks.first.iter().map(|(n, _)| n.to_string()).collect();
        let sql = format!(
            "SELECT node, pubkey FROM bigbrotr.rank WHERE run = {} AND node IN ({})",
            run.run,
            nodes.join(", ")
        );
        let rest = Rest::of(budget);
        let found: Result<Vec<Node>, LookupError> =
            self.read(&sql, "keys of an estimate", rest).await;
        let keys: HashMap<u32, [u8; 32]> = found
            .map_err(|e| of_rank(e, budget))?
            .into_iter()
            .map(|n| (n.node, n.pubkey))
            .collect();
        let names = self.names(keys.values().copied(), rest).await?;
        let missing = names.missing("items.name", keys.values());
        let most = walks.first.first().map_or(0.0, |(_, score)| *score);
        let items = (1..).zip(&walks.first).map(|(position, &(node, score))| {
            let key = keys.get(&node).ok_or_else(|| ReadError::Row {
                view: "rank",
                detail: format!("no key of node {node} of the run {}", run.run),
            })?;
            Ok(EstimatedKey {
                pubkey: hex::encode(key),
                name: names.get(key),
                position,
                rank: scale(score, run.nodes, most),
                score,
            })
        });
        Ok(RankEstimateDoc {
            format: RankEstimateFormat::V1,
            meaning: EstimateMeaning::Sentence,
            from: hex::encode(walks.from.0),
            run: EstimateRun {
                run: run.run,
                as_of: date(run.as_of.into()),
                nodes: run.nodes,
                edges: run.edges,
            },
            walks: WALKS.get(),
            visits: walks.visits,
            items: items.collect::<Result<_, ReadError>>()?,
            missing: Missing(missing.into_iter().collect()),
            links: Link::to("/v1/rank")
                .with("from", &hex::encode(walks.from.0))
                .page(walks.limit.into(), None)
                .into(),
        })
    }

    /// `503 rank-unavailable`: the graph of `run` needs `need_bytes` of memory, and the walks may have `bound_bytes`.
    pub async fn too_large(
        &self,
        run: Walked,
        (need_bytes, bound_bytes): (u64, u64),
        budget: Budget,
    ) -> ReadError {
        match self.last_run(Rest::of(budget)).await {
            Ok((last, _)) => ReadError::RankUnavailable {
                last,
                first: None,
                failed: None,
                over: Some(RankOver {
                    as_of: date(run.as_of.into()),
                    nodes: run.nodes.into(),
                    edges: run.edges,
                    need_bytes,
                    bound_bytes,
                }),
            },
            Err(e) => e,
        }
    }

    /// The converged runs whose keys are kept, the newest first: `404 not-found` with no `[rank] seeds`, also when an
    /// earlier file had some, and `503 rank-unavailable` before the first one.
    async fn converged(&self, rest: Rest) -> Result<Vec<Run>, ReadError> {
        if !self.ranks {
            return Err(ReadError::NotFound {
                what: Sought::Ranking,
            });
        }
        let runs = rest.within(self.kept_runs(rest)).await;
        let runs = runs.map_err(|e| of_rank(e, rest.budget))?;
        if runs.is_empty() {
            let (last, over) = self.last_run(rest).await?;
            let (failed, _) = self.failed(rest).await.rank();
            // a graph that was ranked is of days that were counted, also while their tables are built again
            let is_first = last.is_none() && over.is_none();
            let first = async {
                if !is_first || self.last_day(&DAILY, rest).await?.is_ok() {
                    return Ok(None);
                }
                Ok(Some(Box::new(self.first_count(&DAILY, rest).await?)))
            };
            let first = rest.within(first).await;
            let first = first.map_err(|e: LookupError| of_rank(e, rest.budget))?;
            return Err(ReadError::RankUnavailable {
                last,
                over,
                first,
                failed,
            });
        }
        Ok(runs)
    }

    /// The two newest runs that converged and have their keys, as many as `rank` holds (docs/spec/statistics.md#rank).
    /// `GROUP BY` answers from the parts of `rank` alone, where `DISTINCT` reads every key.
    pub(crate) async fn kept_runs(&self, rest: Rest) -> Result<Vec<Run>, LookupError> {
        let sql = format!(
            "{RUN} WHERE converged = 1 AND run IN (SELECT run FROM bigbrotr.rank GROUP BY run) \
             ORDER BY run DESC LIMIT 2"
        );
        self.read(&sql, "runs of the ranking", rest).await
    }

    /// The last run, converged or not, and the graph over the bound for which maintain made none after it. The run is that
    /// of the record: the row of maintain can be a tick older than the loss of its keys, and names none before maintain has
    /// read the runs.
    async fn last_run(&self, rest: Rest) -> Result<(Option<RankRun>, Option<RankOver>), ReadError> {
        let sql = "SELECT run, as_of, passes, converged FROM bigbrotr.rank_runs FINAL ORDER BY run DESC LIMIT 1";
        let run = rest.within(self.read(sql, "the last run of the ranking", rest));
        let run: Vec<(u32, u16, u16, u8)> = run.await.map_err(|e| of_rank(e, rest.budget))?;
        let last = run.first().map(|&(run, as_of, passes, converged)| RankRun {
            run,
            as_of: date(as_of.into()),
            passes,
            converged: converged == 1,
        });
        let status: Option<RankStatus> = self.of_maintain(RANK).await?;
        Ok((last, status.and_then(|status| status.over)))
    }

    async fn key(&self, run: u32, key: &PubKey, rest: Rest) -> Result<Key, ReadError> {
        let sql = format!(
            "{KEY} WHERE run = {run} AND pubkey = unhex('{}')",
            hex::encode(key.0)
        );
        let found: Result<Vec<Key>, LookupError> =
            self.read(&sql, "one key of the ranking", rest).await;
        let found = found.map_err(|e| of_rank(e, rest.budget))?;
        let found = found.into_iter().next();
        found.ok_or(ReadError::NotInTheGraph { run })
    }

    /// The first `limit` keys of `run` after the position `after` with a scaled rank of `least` or more, and the
    /// position of a `next`. The rank falls with the position, so they are one range of positions.
    async fn keys(
        &self,
        run: &Run,
        least: u8,
        after: Option<u32>,
        limit: u32,
        rest: Rest,
    ) -> Result<(Vec<Key>, Option<u32>), ReadError> {
        // The last key of the page before is read again: a position that no page gave has none.
        let from = after.unwrap_or(1);
        let to = after.unwrap_or(0).saturating_add(limit).saturating_add(1);
        // The keys above the floor lie apart, so a page of them reads no other key (docs/spec/statistics.md#rank).
        let part = if to <= run.floor || least > 0 {
            " AND below = 0"
        } else {
            ""
        };
        // Not up to a position: that of an author who was removed can have no key any more (docs/spec/data.md#stays-removed).
        let rows = limit.saturating_add(1 + u32::from(after.is_some()));
        let sql = format!(
            "{KEY} WHERE run = {}{part} AND position >= {from} AND rank >= {least} ORDER BY position LIMIT {rows}",
            run.run
        );
        let found: Result<Vec<Key>, LookupError> =
            self.read(&sql, "keys of the ranking", rest).await;
        let mut keys = found.map_err(|e| of_rank(e, rest.budget))?;
        if after.is_some() {
            let is_given = keys.first().is_some_and(|key| Some(key.position) == after);
            if !is_given {
                return Err(not_one());
            }
            keys.remove(0);
        }
        let most = usize::try_from(limit).unwrap_or(usize::MAX);
        let has_more = keys.len() > most;
        keys.truncate(most);
        let next = keys.last().filter(|_| has_more).map(|key| key.position);
        Ok((keys, next))
    }
}

/// The first and the last node of each statement over the `edges` edges of `nodes` nodes, where one gives about `most` of
/// them: an even part of the nodes has about its part of the edges, as a node says nothing about its key.
fn parts(nodes: u32, edges: u64, most: u64) -> impl Iterator<Item = (u32, u32)> {
    let parts = u32::try_from(edges.div_ceil(most)).unwrap_or(u32::MAX);
    let part = nodes.div_ceil(parts.max(1)).max(1);
    let first = (0..nodes).step_by(usize::try_from(part).unwrap_or(usize::MAX));
    first.map(move |first| (first, first.saturating_add(part - 1)))
}

/// The error of a read of the ranking under `budget`.
/// The names of some keys, and why one that is not here can have a name.
struct Names {
    of: bigbrotr_pages::things::Names,
    word: Option<MissingWord>,
}

impl Names {
    fn get(&self, key: &[u8; 32]) -> Option<String> {
        self.of.get(&hex::encode(key)).cloned()
    }

    /// The word of `missing` for `field`, the names of `keys`: only where one of them can have a name that is not here.
    fn missing<'k>(
        &self,
        field: &str,
        mut keys: impl Iterator<Item = &'k [u8; 32]>,
    ) -> Option<(String, MissingWord)> {
        let word = self.word?;
        let lacks = keys.any(|key| self.get(key).is_none());
        lacks.then(|| (field.to_owned(), word))
    }
}

impl Query {
    /// The names of `keys` by their profiles, in the first half of the time that is left: an answer stands without them,
    /// and then says why.
    async fn names(
        &self,
        keys: impl Iterator<Item = [u8; 32]>,
        rest: Rest,
    ) -> Result<Names, ReadError> {
        let keys: BTreeSet<[u8; 32]> = keys.collect();
        let keys: Vec<PubKey> = keys.into_iter().map(PubKey).collect();
        let read = rest.extra(async |rest| {
            Reader::within(self, Sought::Ranking, rest)
                .names(&keys)
                .await
        });
        Ok(match read.await? {
            Ok(of) => Names {
                of,
                word: match self.kinds.level(Kind(PROFILE)) {
                    Level::Full => None,
                    Level::Skip => Some(MissingWord::NotCollected),
                    _ => Some(MissingWord::NotMeasured),
                },
            },
            Err(word) => Names {
                of: BTreeMap::new(),
                word: Some(word),
            },
        })
    }
}

fn of_rank(e: LookupError, budget: Budget) -> ReadError {
    let fix = vec!["add min_rank".to_owned(), USE_SQL.to_owned()];
    refused(e, Sought::Ranking, Some(budget), fix)
}

fn npub(key: [u8; 32]) -> String {
    encode(&Input::Author(PubKey(key)))
}

#[cfg(test)]
mod tests {
    use super::parts;

    // Property: the parts hold every node once, and there are as many as the edges ask for, one for a small graph and one
    // node at least in each. Source of truth: the nodes counted here.
    #[test]
    fn parts_hold_every_node_once() {
        for (nodes, edges, most, n) in [
            (1, 0, 10, 1),
            (10, 10, 10, 1),
            (10, 11, 10, 2),
            (10, 95, 10, 10),
            (3, 95, 10, 3),
            (u32::MAX, 1 << 40, 1 << 38, 4),
        ] {
            let parts: Vec<(u32, u32)> = parts(nodes, edges, most).collect();
            assert_eq!(parts.len(), n, "{nodes} {edges}");
            let mut next = 0;
            for (first, last) in parts {
                assert_eq!(first, next, "{nodes} {edges}");
                next = last.saturating_add(1);
            }
            assert!(next >= nodes, "{nodes} {edges}");
        }
    }
}
