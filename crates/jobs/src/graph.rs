//! The ranking run (docs/spec/statistics.md#rank): the follow graph at a cut, numbered in ClickHouse, the computation of
//! `core::rank`, and the rows of `rank`, `rank_edges` and `rank_runs`. The row of `rank_runs` comes last and makes the
//! others count: a run that stops before it leaves nothing that a reader takes, and the next run drops its rows.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use bigbrotr_core::rank::{Edge, Graph, NotConverged, Scores, Stop, power, scale};
use bigbrotr_core::sign::{RANK_ALGORITHM, seeds_hash};
use bigbrotr_core::{PubKey, unix_ms};
use bigbrotr_store::ops::doctor::Day;
use bigbrotr_store::pg::rows::derived::{self, State};
use bigbrotr_store::pg::rows::{part_snapshot, rank_run};
use clickhouse::Row;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

use crate::Error;
use crate::nip85::Publishing;
use crate::stats::run::place::{self, Target};
use crate::stats::run::{self, Cut, Job, Session, Statement, between, in_parts, may_start};
use crate::stats::sql;

/// The job lock of a run, and the name of its position (`Position`).
const LOCK: &str = "rank";

/// The tables of the day job that a run reads, at one cut.
const READS: [&str; 2] = ["list_span", "author_counts"];

const SEEDS: &str = "rank_seeds";
const TARGETS: &str = "rank_targets";
const FOLLOWS: &str = "rank_follows";
const NODES: &str = "rank_nodes";
const SCORES: &str = "rank_scores";
const WORKING: [&str; 5] = [SEEDS, TARGETS, FOLLOWS, NODES, SCORES];

const EDGES: &str = "rank_edges";
const RANK: &str = "rank";

/// The edges of one message to the thread of the computation, and the messages that wait: 2 MB at most.
const CHUNK: usize = 65_536;
const CHUNKS: usize = 4;

/// The bytes of one message of an insert.
const BYTES: usize = 1 << 20;

/// Whose point of view a run takes, and what it may use.
#[derive(Debug)]
pub struct View {
    /// In byte order, none twice, at least one.
    pub seeds: Vec<PubKey>,
    /// `None`: no run is published.
    pub publish: Option<Publishing>,
    /// The most memory of the graph, bytes (docs/spec/config.md#rank).
    pub bound: u64,
    pub threads: NonZeroUsize,
    /// `Stop::RUN`; another one is for a test of a run that does not converge.
    pub stop: Stop,
}

impl View {
    fn hash(&self) -> [u8; 32] {
        seeds_hash(&self.seeds)
    }

    /// The key that signs the runs of the view (docs/spec/nip85.md#service-key); `None`: publication is off.
    pub fn service_key(&self) -> Option<PubKey> {
        let signer = self.publish.as_ref()?.signer(RANK_ALGORITHM, &self.hash());
        signer.ok().map(|signer| signer.public_key())
    }

    /// `rank_runs.service_key`.
    fn service(&self) -> [u8; 32] {
        self.service_key().map_or([0; 32], |key| key.0)
    }

    /// Whether `run` is a run of this view at `cut`.
    fn is(&self, run: &Newest, cut: u16) -> bool {
        run.as_of == cut
            && run.seeds_hash == self.hash()
            && run.algorithm == RANK_ALGORITHM
            && run.service_key == self.service()
    }
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Its keys are in `rank`.
    Converged(u32),
    /// It has a row in `rank_runs` and no key in `rank`.
    NotConverged(u32),
    /// The graph does not fit in the bound: nothing was loaded, and the run has no number.
    OverBound(Need),
}

/// The memory of a graph over the bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Need {
    pub nodes: u64,
    pub edges: u64,
    /// 4 bytes an edge and 24 a node: the offsets, the out-degrees and the scores before and after a pass.
    pub need: u64,
    pub bound: u64,
}

impl Need {
    fn of(nodes: u64, edges: u64, bound: u64) -> Need {
        let need = edges
            .saturating_mul(4)
            .saturating_add(nodes.saturating_mul(24));
        Need {
            nodes,
            edges,
            need,
            bound,
        }
    }

    /// The number of the last node and the offset of the last edge are a `u32` too.
    fn is_over(&self) -> bool {
        self.need > self.bound || u32::try_from(self.nodes.max(self.edges)).is_err()
    }
}

/// The position of the job: the graph that was over the bound at the last run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Position {
    over: Option<Over>,
}

/// A graph over the bound, with what decides that the next run is over it too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Over {
    /// The cut, an insert day.
    pub cut: u16,
    pub seeds_hash: String,
    #[serde(flatten)]
    pub need: Need,
}

/// A row of `rank_newest.sql`.
#[derive(Clone, Debug, PartialEq, Eq, Row, Deserialize)]
pub struct Newest {
    pub run: u32,
    pub as_of: u16,
    pub seeds_hash: [u8; 32],
    pub algorithm: u16,
    pub passes: u16,
    pub converged: u8,
    pub service_key: [u8; 32],
}

/// Where the ranking stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// The newest run.
    pub last: Option<Newest>,
    /// The newest run that converged, whose keys are the ranking.
    pub in_force: Option<Newest>,
    /// The graph that was over the bound, when nothing ran after it.
    pub over: Option<Over>,
}

/// Where the ranking stands now. It waits for no go-ahead: a few rows.
pub async fn standing(job: Job<'_>, session: &Session) -> Result<Standing, Error> {
    const FILE: &str = "rank_newest";
    let runs: Vec<Newest> = run::read(job, sql::load(FILE)?, &[], FILE).await?;
    let position = session.position(LOCK).await?;
    let position: Option<Position> = position
        .map(serde_json::from_value)
        .transpose()
        .map_err(Error::Json)?;
    Ok(Standing {
        last: runs.first().cloned(),
        in_force: runs.into_iter().find(|run| run.converged == 1),
        over: position.and_then(|position| position.over),
    })
}

/// The cut of a run now: the last insert day that both tables hold. `None`: one is not built yet, is rebuilt or failed.
async fn cut(session: &Session) -> Result<Option<u16>, Error> {
    let held = held(session).await?;
    let last = held.and_then(|held| held.iter().map(|&(day, _)| day).min());
    Ok(last.and_then(|day| u16::try_from(day).ok()))
}

/// The last insert day and the epoch of each table that a run reads; `None`: one is not whole.
async fn held(session: &Session) -> Result<Option<Vec<(Day, i32)>>, Error> {
    let mut held = Vec::new();
    for table in READS {
        match derived::get(&session.pg, table).await? {
            Some(row) if row.state == State::Ok => held.push((row.done_ins, row.epoch)),
            _ => return Ok(None),
        }
    }
    Ok(Some(held))
}

/// The cut at which `view` has no run yet; `None`: it has the one of now. A run that did not converge is the run of its
/// cut, as is a graph over the bound while the bound is the same: the next one starts from a later cut.
pub async fn due(job: Job<'_>, session: &Session, view: &View) -> Result<Option<u16>, Error> {
    let Some(cut) = cut(session).await? else {
        return Ok(None);
    };
    let standing = standing(job, session).await?;
    let over = standing.over.is_some_and(|over| {
        over.cut == cut
            && over.need.bound == view.bound
            && over.seeds_hash == hex::encode(view.hash())
    });
    let ran = standing.last.is_some_and(|last| view.is(&last, cut));
    Ok((!over && !ran).then_some(cut))
}

/// Computes the ranking of `view` at `cut`, with slices for a memory of `k` rows (docs/spec/statistics.md#slices).
/// `None`: another run, a rebuild or the day job holds a table, or a table that it reads changed, and no reader sees a
/// change.
pub async fn run(
    job: Job<'_>,
    session: &Session,
    view: &View,
    cut: u16,
    k: u64,
) -> Result<Option<Outcome>, Error> {
    // The day job leaves out a table whose lock is held: no day goes in between two statements.
    let mut locks = vec![LOCK.to_owned()];
    locks.extend(READS.iter().map(|table| format!("day:{table}")));
    let mut took = Vec::new();
    for lock in &locks {
        if !session.try_lock(lock).await? {
            break;
        }
        took.push(lock);
    }
    let ran = if took.len() == locks.len() {
        Run {
            job,
            session,
            view,
            cut,
            k,
        }
        .steps()
        .await
    } else {
        Ok(None)
    };
    for lock in took {
        session.unlock(lock).await?;
    }
    ran
}

/// A part of the keys, `p` to `q`, both in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Keys {
    p: [u8; 32],
    q: [u8; 32],
}

impl Keys {
    fn bounds(self) -> Vec<(&'static str, Value)> {
        vec![
            ("p", hex::encode(self.p).into()),
            ("q", hex::encode(self.q).into()),
        ]
    }

    /// The part in two halves of its range; none: it is one key.
    fn halves(self) -> Vec<Keys> {
        between(self.p, self.q).map_or_else(Vec::new, |(q, p)| {
            vec![Keys { q, ..self }, Keys { p, ..self }]
        })
    }
}

/// Every key in parts of the same range, one for each `2 × k` of `rows`: keys look random, so the
/// parts hold about the same rows, and one that does not fit is cut (docs/spec/statistics.md#slice-cut).
fn parts(rows: u64, k: u64) -> Vec<Keys> {
    const FIRSTS: u64 = 1 << 16;
    let parts = rows.div_ceil(k.saturating_mul(2).max(1)).clamp(1, FIRSTS);
    let first = |part: u64| {
        let mut key = [0; 32];
        // Below 2^16, for `part` is below `parts`.
        let head = u16::try_from(part * FIRSTS / parts).unwrap_or(u16::MAX);
        key[..2].copy_from_slice(&head.to_be_bytes());
        key
    };
    (0..parts)
        .map(|part| {
            let mut q = [0xff; 32];
            if part + 1 < parts {
                // The head of the next part is above 0, so this one ends one below it.
                let next = first(part + 1);
                let head = u16::from_be_bytes([next[0], next[1]]) - 1;
                q[..2].copy_from_slice(&head.to_be_bytes());
            }
            Keys { p: first(part), q }
        })
        .collect()
}

/// What `rank_counts.sql` says of the graph.
#[derive(Clone, Copy, Debug, Row, Deserialize)]
struct Found {
    nodes: u64,
    listed: u64,
    dangling: u64,
    edges: u64,
    /// The same edges by the followers.
    followed: u64,
    aged_lists: u64,
}

struct Run<'a> {
    job: Job<'a>,
    session: &'a Session,
    view: &'a View,
    cut: u16,
    k: u64,
}

impl Run<'_> {
    async fn steps(&self) -> Result<Option<Outcome>, Error> {
        let started = SystemTime::now();
        let before = held(self.session).await?;
        if before
            .as_ref()
            .is_none_or(|held| held.iter().any(|&(day, _)| day < Day::from(self.cut)))
        {
            return Ok(None);
        }
        // The rows of a run that stopped.
        self.forget().await?;
        self.renew().await?;
        let seeds: Vec<u8> = self.view.seeds.iter().flat_map(|key| key.0).collect();
        self.send(SEEDS, "(pubkey)", [seeds].into_iter()).await?;

        const ROWS: &str = "rank_rows";
        let rows: Vec<u64> = self.rows(ROWS, &[]).await?;
        let parts = parts(rows.iter().sum(), self.k);
        let cut = [("cut", self.cut.into())];
        self.fill(TARGETS, &parts, &cut).await?;
        self.fill(FOLLOWS, &parts, &cut).await?;
        self.fill(NODES, &parts, &cut).await?;
        const COUNTS: &str = "rank_counts";
        let found: Vec<Found> = self.rows(COUNTS, &cut).await?;
        let found = *found.first().ok_or(Error::GraphChanged)?;
        let need = Need::of(found.nodes, found.edges, self.view.bound);
        if need.is_over() {
            self.renew().await?;
            self.over(Some(need)).await?;
            return Ok(Some(Outcome::OverBound(need)));
        }

        let run = rank_run::next(&self.session.pg).await?;
        let params = [("run", run.into()), ("cut", self.cut.into())];
        self.fill(EDGES, &parts, &params[..1]).await?;
        let (edges, _) = self.written(run).await?;
        if [found.followed, edges] != [found.edges; 2] {
            return Err(Error::GraphChanged);
        }
        let computed = self.compute(run, found).await?;
        let ranking = match &computed {
            Ok(scores) => {
                let order = scores.order();
                self.send(
                    SCORES,
                    "(node, score, rank, position)",
                    rows_of(scores, &order),
                )
                .await?;
                self.fill(RANK, &parts, &params).await?;
                if self.written(run).await?.1 != found.nodes {
                    return Err(Error::GraphChanged);
                }
                (scores.passes, scores.l1, 1_u8, scores.floor())
            }
            Err(NotConverged { passes, l1 }) => (*passes, *l1, 0, 0),
        };
        // A rebuild takes `day_pass` and not `day:<table>`, so it can put another table in place meanwhile.
        if held(self.session).await? != before {
            return Ok(None);
        }
        self.row(run, started, found, ranking).await?;
        self.over(None).await?;
        self.forget().await?;
        self.renew().await?;
        Ok(Some(if computed.is_ok() {
            Outcome::Converged(run)
        } else {
            Outcome::NotConverged(run)
        }))
    }

    /// Fills `table` with the file of its name, a statement for each of `parts`, in their order.
    async fn fill(
        &self,
        table: &'static str,
        parts: &[Keys],
        params: &[(&str, Value)],
    ) -> Result<(), Error> {
        let statement = Statement {
            target: Target::Working(table),
            sql: sql::load(table)?,
            params,
        };
        for &part in parts {
            let cut = |part: Keys| -> Cut<'_, Keys> { Box::pin(async move { Ok(part.halves()) }) };
            in_parts(self.job, self.session, statement, part, Keys::bounds, cut).await?;
        }
        Ok(())
    }

    async fn rows<T: clickhouse::RowOwned + clickhouse::RowRead>(
        &self,
        file: &str,
        params: &[(&str, Value)],
    ) -> Result<Vec<T>, Error> {
        run::rows(self.job, sql::load(file)?, params, file).await
    }

    /// The rows of the run in `rank_edges` and in `rank`.
    async fn written(&self, run: u32) -> Result<(u64, u64), Error> {
        const FILE: &str = "rank_written";
        let rows = self.rows(FILE, &[("run", run.into())]).await?;
        rows.first().copied().ok_or(Error::GraphChanged)
    }

    /// Sends `parts`, rows of `columns` of the working table `table` in the form `RowBinary`.
    async fn send(
        &self,
        table: &'static str,
        columns: &str,
        parts: impl Iterator<Item = Vec<u8>>,
    ) -> Result<(), Error> {
        let _turn = may_start(self.job).await;
        self.session.prove().await?;
        let sql = format!("INSERT INTO {table} {columns} FORMAT RowBinary");
        let mut insert =
            (self.job.store.job_insert(&sql, table)?).with_setting("async_insert", "0");
        for part in parts {
            insert.send(part.into()).await.map_err(run::failed(table))?;
        }
        insert.end().await.map_err(run::failed(table))
    }

    /// The computation over the edges of the run `run`, on a thread of its own, which takes the edges as they come: the
    /// two arrays of the graph are the only copy. When this future ends early, the thread ends before its next pass.
    async fn compute(&self, run: u32, found: Found) -> Result<Result<Scores, NotConverged>, Error> {
        const SEED_NODES: &str = "rank_seed_nodes";
        const PAIRS: &str = "rank_pairs";
        let seeds: Vec<u32> = self.rows(SEED_NODES, &[]).await?;
        let nodes = u32::try_from(found.nodes).map_err(|_| Error::GraphChanged)?;
        let left = usize::try_from(found.edges).map_err(|_| Error::GraphChanged)?;
        let (give, chunks) = mpsc::channel(CHUNKS);
        let wanted = Wanted(Arc::new(AtomicBool::new(true)));
        let (flag, stop, threads) = (Arc::clone(&wanted.0), self.view.stop, self.view.threads);
        let thread = tokio::task::spawn_blocking(move || {
            let edges = Arriving {
                chunks,
                chunk: Vec::new().into_iter(),
                left,
            };
            let graph = Graph::from_pairs(nodes, edges, &seeds)?;
            Ok(power(&graph, stop, threads, || {
                flag.load(Ordering::Relaxed)
            }))
        });
        let params = [("run", run.into())];
        let (turn, mut pairs) =
            run::stream::<(u32, u32)>(self.job, sql::load(PAIRS)?, &params, PAIRS).await?;
        let mut chunk = Vec::with_capacity(CHUNK);
        let mut open = true;
        while open {
            let pair = pairs.next().await.map_err(run::failed(PAIRS))?;
            open = pair.is_some();
            chunk.extend(pair.map(|(source, target)| Edge { source, target }));
            if chunk.len() == CHUNK || !open {
                let full = std::mem::replace(&mut chunk, Vec::with_capacity(CHUNK));
                // The thread takes no more edges when it ended with an error, which it gives below.
                open &= give.send(full).await.is_ok();
            }
        }
        drop((give, turn));
        match thread.await {
            Ok(computed) => computed.map_err(Error::Graph),
            Err(end) => std::panic::resume_unwind(end.into_panic()),
        }
    }

    /// Writes the row of the run, after a proof that this session still holds the lock.
    async fn row(
        &self,
        run: u32,
        started: SystemTime,
        found: Found,
        (passes, l1, converged, floor): (u16, f64, u8, u32),
    ) -> Result<(), Error> {
        const FILE: &str = "rank_runs";
        let params = [
            ("run", run.into()),
            ("cut", self.cut.into()),
            ("started", unix_ms(started).into()),
            ("ended", unix_ms(SystemTime::now()).into()),
            ("seeds_hash", hex::encode(self.view.hash()).into()),
            ("algorithm", RANK_ALGORITHM.into()),
            ("nodes", found.nodes.into()),
            ("listed", found.listed.into()),
            ("dangling", found.dangling.into()),
            ("edges", found.edges.into()),
            ("aged_lists", found.aged_lists.into()),
            ("passes", passes.into()),
            ("l1", l1.into()),
            ("converged", converged.into()),
            ("floor", floor.into()),
            ("service_key", hex::encode(self.view.service()).into()),
        ];
        run::statement(self.job, self.session, sql::load(FILE)?, &params, FILE).await
    }

    /// Drops the rows of every run but the two newest that converged, and the slices of a run: they are tables on the
    /// disks of the record, which the backup and the daily snapshot of the parts copy. The rows of that snapshot go
    /// first: `doctor` takes a partition that is gone with no word for a lost part.
    async fn forget(&self) -> Result<(), Error> {
        const FILE: &str = "rank_old";
        self.session.prove().await?;
        for table in [EDGES, RANK] {
            for name in [table.to_owned(), format!("{table}_slice")] {
                let old: Vec<u32> = self.rows(FILE, &[("tbl", name.as_str().into())]).await?;
                let gone: Vec<String> = old.iter().map(u32::to_string).collect();
                let gone: Vec<&str> = gone.iter().map(String::as_str).collect();
                part_snapshot::forget(&self.session.pg, &name, &gone).await?;
                place::drop_partitions(self.job.store, &name, &old).await?;
            }
            place::drop_slice(self.job.store, table).await?;
        }
        Ok(())
    }

    async fn renew(&self) -> Result<(), Error> {
        self.session.prove().await?;
        for table in WORKING {
            place::renew(self.job.store, table).await?;
        }
        Ok(())
    }

    /// Writes the position of the job.
    async fn over(&self, need: Option<Need>) -> Result<(), Error> {
        let over = need.map(|need| Over {
            cut: self.cut,
            seeds_hash: hex::encode(self.view.hash()),
            need,
        });
        let position = serde_json::to_value(Position { over }).map_err(Error::Json)?;
        self.session.set_position(LOCK, &position).await
    }
}

/// The rows of `rank_scores` as `RowBinary`, by position.
fn rows_of(scores: &Scores, order: &[u32]) -> impl Iterator<Item = Vec<u8>> {
    let score = |node: u32| usize::try_from(node).map_or(0.0, |node| scores.scores[node]);
    let max = order.first().map_or(0.0, |&node| score(node));
    let nodes = u32::try_from(order.len()).unwrap_or(u32::MAX);
    // A row has 17 bytes.
    order
        .chunks(BYTES / 17)
        .zip((1..).step_by(BYTES / 17))
        .map(move |(chunk, first): (_, u32)| {
            let mut bytes = Vec::with_capacity(chunk.len() * 17);
            for (&node, position) in chunk.iter().zip(first..) {
                let score = score(node);
                bytes.extend(node.to_le_bytes());
                bytes.extend(score.to_le_bytes());
                bytes.push(scale(score, nodes, max));
                bytes.extend(position.to_le_bytes());
            }
            bytes
        })
}

/// Says to the thread of the computation, when it goes, that nobody waits for it any more.
struct Wanted(Arc<AtomicBool>);

impl Drop for Wanted {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// The edges as the engine sends them.
struct Arriving {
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

#[cfg(test)]
mod tests {
    use super::{Keys, Need, parts};

    // Property: the parts follow each other over every key, one for each 2 K rows, at most one for each pair of first
    // bytes; a part is cut in two halves without a gap down to one key. Source of truth: the ranges written here.
    #[test]
    fn parts_hold_every_key() {
        let keys = |p: u16, q: u16| {
            let mut keys = Keys {
                p: [0; 32],
                q: [0xff; 32],
            };
            keys.p[..2].copy_from_slice(&p.to_be_bytes());
            keys.q[..2].copy_from_slice(&q.to_be_bytes());
            keys
        };
        assert_eq!(parts(0, 10), [keys(0, 0xffff)]);
        assert_eq!(parts(20, 10), [keys(0, 0xffff)]);
        assert_eq!(parts(21, 10), [keys(0, 0x7fff), keys(0x8000, 0xffff)]);
        let thirds = [keys(0, 0x5554), keys(0x5555, 0xaaa9), keys(0xaaaa, 0xffff)];
        assert_eq!(parts(50, 10), thirds);
        let most = parts(u64::MAX, 1);
        assert_eq!(most.len(), 65_536);
        assert_eq!(most.last(), Some(&keys(0xffff, 0xffff)));
        let halves = keys(0, 0xffff).halves();
        assert_eq!(halves, [keys(0, 0x7fff), keys(0x8000, 0xffff)]);
        let one = Keys {
            p: [7; 32],
            q: [7; 32],
        };
        assert_eq!(one.halves(), []);
    }

    // Property: a graph is over the bound from its first byte above it, and one whose nodes or edges a `u32` cannot number
    // always.
    // Source of truth: 4 bytes an edge and 24 a node (docs/spec/statistics.md#rank, "The job").
    #[test]
    fn need_against_the_bound() {
        let need = |bound| Need::of(3, 5, bound);
        assert_eq!(need(92).need, 92);
        assert!(!need(92).is_over());
        assert!(need(91).is_over());
        assert!(!Need::of((1 << 32) - 1, 0, u64::MAX).is_over());
        assert!(Need::of(1 << 32, 0, u64::MAX).is_over());
        assert!(!Need::of(3, (1 << 32) - 1, u64::MAX).is_over());
        assert!(Need::of(3, 1 << 32, u64::MAX).is_over());
        assert!(Need::of(u64::MAX, u64::MAX, u64::MAX - 1).is_over());
    }
}
