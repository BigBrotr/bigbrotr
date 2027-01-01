//! The runs of the ranking, for a reader that needs the newest ones only, and the way of the edges of a run into a graph
//! in memory (docs/spec/statistics.md#rank).

use bigbrotr_core::PubKey;
use bigbrotr_core::rank::Edge;
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::client::RowStream;
use crate::{Error, Store, ch_error};

/// One row of `rank_runs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub run: u32,
    pub seeds_hash: [u8; 32],
    pub algorithm: u16,
    /// The keys with a score above 1 / nodes.
    pub floor: u32,
    /// 32 zero bytes: the run was not published.
    pub service_key: PubKey,
}

/// The newest runs that a change of `[rank]` is compared with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LastRuns {
    /// The newest run that converged.
    pub converged: Option<Run>,
    /// The newest run with a service key: the key that readers know.
    pub published: Option<Run>,
}

impl Store {
    pub async fn last_rank_runs(&self) -> Result<LastRuns, Error> {
        Ok(LastRuns {
            converged: self.newest_run("converged = 1").await?,
            published: self
                .newest_run("service_key != toFixedString('', 32)")
                .await?,
        })
    }

    /// The newest run that `which`, a condition of this file, takes.
    async fn newest_run(&self, which: &str) -> Result<Option<Run>, Error> {
        #[derive(clickhouse::Row, Deserialize)]
        struct R {
            run: u32,
            seeds_hash: [u8; 32],
            algorithm: u16,
            floor: u32,
            service_key: [u8; 32],
        }
        let row: Option<R> = self
            .clickhouse()
            .query(&format!(
                "SELECT run, seeds_hash, algorithm, floor, service_key FROM rank_runs FINAL WHERE {which} \
                 ORDER BY run DESC LIMIT 1"
            ))
            .fetch_optional()
            .await
            .map_err(ch_error("read the runs of the ranking"))?;
        Ok(row.map(|r| Run {
            run: r.run,
            seeds_hash: r.seeds_hash,
            algorithm: r.algorithm,
            floor: r.floor,
            service_key: PubKey(r.service_key),
        }))
    }
}

/// The largest number of addresses that `relay_trust` gives: 100 bytes each in the memory of collect.
const TRUSTED: u32 = 100_000;

impl Store {
    /// How much the pubkeys that list an address now are trusted, by its URL: the sum of their scores in the last ranking,
    /// so a thousand invented pubkeys add nothing. An installation without a ranking has the number of pubkeys.
    pub async fn relay_trust(&self) -> Result<Vec<(String, f64)>, Error> {
        let run = self.newest_run("converged = 1").await?;
        let (weight, known) = match run {
            Some(run) => (
                "sum(k.score)",
                format!(
                    "INNER JOIN (SELECT pubkey, score FROM rank WHERE run = {} AND below = 0) AS k ON k.pubkey = l.pubkey",
                    run.run
                ),
            ),
            None => ("toFloat64(count())", String::new()),
        };
        self.clickhouse()
            .query(&format!(
                "SELECT l.url, {weight} AS trust FROM (SELECT DISTINCT pubkey, url FROM write_relay_span FINAL \
                   WHERE valid_to = 18446744073709551615 AND url != '') AS l {known} \
                 GROUP BY l.url ORDER BY trust DESC, l.url LIMIT {TRUSTED}"
            ))
            .fetch_all()
            .await
            .map_err(ch_error("read who lists which relay"))
    }
}

/// The edges of one message to the thread of a graph, and the messages that wait: 2 MB at most.
const CHUNK: usize = 65_536;
const CHUNKS: usize = 4;

/// A thread of its own that makes a graph of the edges as the engine gives them: the arrays of the graph are the only
/// copy.
pub struct Edges<T> {
    give: mpsc::Sender<Vec<Edge>>,
    thread: JoinHandle<T>,
}

impl<T: Send + 'static> Edges<T> {
    /// `work` gets the edges of every `take`, `count` in all, and its answer is that of `end`. When the reads fail and
    /// this goes, its edges end early, and nobody waits for it.
    pub fn start(count: usize, work: impl FnOnce(Arriving) -> T + Send + 'static) -> Edges<T> {
        let (give, chunks) = mpsc::channel(CHUNKS);
        let edges = Arriving {
            chunks,
            chunk: Vec::new().into_iter(),
            left: count,
        };
        let thread = tokio::task::spawn_blocking(move || work(edges));
        Edges { give, thread }
    }

    /// Gives every row of `pairs`, a source and a target, to the thread.
    pub async fn take(
        &self,
        pairs: &mut RowStream<(u32, u32)>,
    ) -> Result<(), clickhouse::error::Error> {
        let mut chunk = Vec::with_capacity(CHUNK);
        let mut open = true;
        while open {
            let pair = pairs.next().await?;
            open = pair.is_some();
            chunk.extend(pair.map(|(source, target)| Edge { source, target }));
            if chunk.len() == CHUNK || !open {
                let full = std::mem::replace(&mut chunk, Vec::with_capacity(CHUNK));
                // The thread takes no more edges when it ended with an error, which `end` gives.
                open &= self.give.send(full).await.is_ok();
            }
        }
        Ok(())
    }

    /// What the thread made of the edges.
    pub async fn end(self) -> T {
        drop(self.give);
        match self.thread.await {
            Ok(made) => made,
            Err(end) => std::panic::resume_unwind(end.into_panic()),
        }
    }
}

/// The edges as the engine sends them.
pub struct Arriving {
    chunks: mpsc::Receiver<Vec<Edge>>,
    chunk: std::vec::IntoIter<Edge>,
    left: usize,
}

impl Iterator for Arriving {
    type Item = Edge;

    fn next(&mut self) -> Option<Edge> {
        loop {
            if let Some(edge) = self.chunk.next() {
                self.left = self.left.saturating_sub(1);
                return Some(edge);
            }
            self.chunk = self.chunks.blocking_recv()?.into_iter();
        }
    }

    /// The count of the graph: its memory is reserved once.
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, None)
    }
}
