//! The ranking: the runs whose keys are kept, and what the place of one key as another sees it needs, the graph of a run
//! and the two keys in it. A run that did not converge has no keys.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bigbrotr_core::PubKey;
use bigbrotr_core::doc::{RankOver, RankRun, RankStatus, Sought};
use bigbrotr_core::rank::{GraphError, OutGraph, Source, Visits, WALKS, walks};
use bigbrotr_store::lookup::LookupError;
use bigbrotr_store::rank::Edges;
use clickhouse::Row;
use serde::Deserialize;

use crate::doors::{DAILY, Rest, SQL, USE_SQL, refused, unread};
use crate::error::date;
use crate::status::RANK;
use crate::{Budget, Query, ReadError};

/// The edges of one statement of the graph: 8 bytes each, half of the largest answer of `reader` (`max_result_bytes`).
const EDGES: u64 = 62_500_000;

/// A converged run whose keys are kept (`rank_runs`).
#[derive(Clone, Debug, PartialEq, Row, Deserialize)]
pub(crate) struct Run {
    pub(crate) run: u32,
    pub(crate) as_of: u16,
    pub(crate) ended_ms: i64,
    pub(crate) seeds: Vec<[u8; 32]>,
    pub(crate) nodes: u32,
    pub(crate) listed: u32,
    pub(crate) edges: u64,
}

/// A key of a run and its number in the graph (`rank`).
#[derive(Row, Deserialize)]
struct Node {
    pubkey: [u8; 32],
    node: u32,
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

/// The place of the node `of` by the walks from `from` over `graph`, the graph of `run`, and the fewest follows that lead
/// there, on a quarter of the cores (start value). They hold `graph` until their counters are free again. When nobody
/// waits for this any more they end at once.
pub async fn walk<G: AsRef<OutGraph> + Send + 'static>(
    graph: G,
    run: Walked,
    from: Source,
    of: u32,
) -> Result<(Option<u32>, Option<u32>), ReadError> {
    let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let threads = NonZeroUsize::new(cores / 4).unwrap_or(NonZeroUsize::MIN);
    let wanted = Wanted(Arc::new(AtomicBool::new(true)));
    let flag = Arc::clone(&wanted.0);
    let work = tokio::task::spawn_blocking(move || {
        let go_on = || flag.load(Ordering::Relaxed);
        let graph = graph.as_ref();
        let visits = walks(graph, from, run.run, WALKS, threads, go_on)?;
        let place = visits.and_then(|visits| visits.place(of));
        Ok::<_, GraphError>((place, graph.distance(from.node, of, go_on)))
    });
    let done = match work.await {
        Ok(done) => done,
        Err(end) => std::panic::resume_unwind(end.into_panic()),
    };
    drop(wanted);
    done.map_err(|e| ReadError::Row {
        view: "rank_edges",
        detail: e.to_string(),
    })
}

/// True while the walks have a reader.
struct Wanted(Arc<AtomicBool>);

impl Drop for Wanted {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl Query {
    /// The runs whose graphs can be walked now, the newest first and at least one.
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

    /// The numbers of `keys` in the graph of `run`; `None` for a key that is not in it.
    pub async fn nodes<const N: usize>(
        &self,
        run: Walked,
        keys: [PubKey; N],
        budget: Budget,
    ) -> Result<[Option<u32>; N], ReadError> {
        let named = keys.map(|key| format!("unhex('{}')", hex::encode(key.0)));
        let sql = format!(
            "SELECT pubkey, node FROM bigbrotr.rank WHERE run = {} AND pubkey IN ({})",
            run.run,
            named.join(", ")
        );
        let found = self.read(&sql, "keys of the ranking", Rest::of(budget));
        let found: Vec<Node> = found.await.map_err(|e| of_rank(e, budget))?;
        let node = |key: PubKey| found.iter().find(|of| of.pubkey == key.0);
        Ok(keys.map(|key| node(key).map(|of| of.node)))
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
        let sql = "\
             SELECT run, as_of, toUnixTimestamp64Milli(ended) AS ended_ms, seeds, nodes, listed, edges \
             FROM bigbrotr.rank_runs FINAL WHERE converged = 1 AND run IN (SELECT run FROM bigbrotr.rank GROUP BY run) \
             ORDER BY run DESC LIMIT 2";
        self.read(sql, "runs of the ranking", rest).await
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
}

/// The first and the last node of each statement over the `edges` edges of `nodes` nodes, where one gives about `most` of
/// them: an even part of the nodes has about its part of the edges, as a node says nothing about its key.
fn parts(nodes: u32, edges: u64, most: u64) -> impl Iterator<Item = (u32, u32)> {
    let parts = u32::try_from(edges.div_ceil(most)).unwrap_or(u32::MAX);
    let part = nodes.div_ceil(parts.max(1)).max(1);
    let first = (0..nodes).step_by(usize::try_from(part).unwrap_or(usize::MAX));
    first.map(move |first| (first, first.saturating_add(part - 1)))
}

fn of_rank(e: LookupError, budget: Budget) -> ReadError {
    refused(e, Sought::Ranking, Some(budget), vec![USE_SQL.to_owned()])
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
