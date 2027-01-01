//! The personalized PageRank of docs/spec/statistics.md#rank, algorithm 1: the graph from node-number pairs, the
//! power iteration, the scale 0 to 100, and the seeded walks that estimate the rank from one key. The job and serve
//! read and write; this module only computes, and its result is the same for any number of threads.

use std::cmp::Reverse;
use std::fmt;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ScopedJoinHandle;

use sha2::{Digest, Sha256};

use crate::PubKey;

/// The share of a node's score that goes to its out-edges; the rest goes back to the seeds.
const ALPHA: f64 = 0.85;

/// The nodes of one partial sum. The partial sums are added in the order of the chunks, so the order of the float
/// additions, and with it every byte of the result, does not depend on the threads.
const CHUNK: usize = 65_536;

/// A follow: `source` lists `target`. Both are node numbers, 0 to n - 1 in the byte order of the keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub source: u32,
    pub target: u32,
}

/// The input of a graph that is not one: node numbers or an order that the caller's query cannot give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphError {
    /// No seeds, no rank.
    NoSeeds,
    /// A node number that is not below the number of nodes.
    NoSuchNode(u32),
    /// The edge is not after the one before it in the order of the graph: out of order, or given twice.
    Unordered(Edge),
    /// More edges than an offset of 4 bytes counts.
    TooManyEdges,
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GraphError::NoSeeds => f.write_str("no seeds"),
            GraphError::NoSuchNode(node) => write!(f, "no node {node} in the graph"),
            GraphError::Unordered(e) => {
                write!(f, "edge {} to {} out of order or twice", e.source, e.target)
            }
            GraphError::TooManyEdges => write!(f, "more than {} edges", u32::MAX),
        }
    }
}

impl std::error::Error for GraphError {}

/// The edges by row: `ends[offsets[row]..offsets[row + 1]]` are the other ends of the edges of `row`, ascending.
#[derive(Debug)]
struct Rows {
    offsets: Vec<u32>,
    ends: Vec<u32>,
}

impl Rows {
    /// `edges` ascend by `(row, end)`, the two numbers that `sides` takes from an edge. The memory of the ends is
    /// reserved from the lower bound of the size hint.
    fn build(
        nodes: u32,
        edges: impl IntoIterator<Item = Edge>,
        sides: impl Fn(Edge) -> (u32, u32),
    ) -> Result<Rows, GraphError> {
        let edges = edges.into_iter();
        let known = edges.size_hint().0;
        if u32::try_from(known).is_err() {
            return Err(GraphError::TooManyEdges);
        }
        let mut offsets = Vec::with_capacity(index(nodes) + 1);
        let mut ends = Vec::with_capacity(known);
        let mut count: u32 = 0;
        let mut last = None;
        for edge in edges {
            let (row, end) = sides(edge);
            if row.max(end) >= nodes {
                return Err(GraphError::NoSuchNode(row.max(end)));
            }
            if last >= Some((row, end)) {
                return Err(GraphError::Unordered(edge));
            }
            last = Some((row, end));
            // The rows after the last one, up to this one, start here.
            offsets.resize(index(row) + 1, count);
            ends.push(end);
            count = count.checked_add(1).ok_or(GraphError::TooManyEdges)?;
        }
        offsets.resize(index(nodes) + 1, count);
        Ok(Rows { offsets, ends })
    }

    fn row(&self, node: usize) -> &[u32] {
        &self.ends[index(self.offsets[node])..index(self.offsets[node + 1])]
    }
}

/// The follow graph of a run as the power iteration reads it: the in-edges of each node, its out-degree, the seeds.
#[derive(Debug)]
pub struct Graph {
    sources: Rows,
    out_degrees: Vec<u32>,
    /// Ascending, no duplicates, at least one.
    seeds: Vec<u32>,
}

impl Graph {
    /// The graph of `nodes` nodes. `edges` ascend by (target, source) and no edge is given twice: the graph is
    /// unweighted. A seed given twice is one seed.
    pub fn from_pairs(
        nodes: u32,
        edges: impl IntoIterator<Item = Edge>,
        seeds: &[u32],
    ) -> Result<Graph, GraphError> {
        let mut seeds = seeds.to_vec();
        seeds.sort_unstable();
        seeds.dedup();
        match seeds.last() {
            None => return Err(GraphError::NoSeeds),
            Some(&seed) if seed >= nodes => return Err(GraphError::NoSuchNode(seed)),
            Some(_) => {}
        }
        let sources = Rows::build(nodes, edges, |e| (e.target, e.source))?;
        let mut out_degrees = vec![0; index(nodes)];
        for &source in &sources.ends {
            out_degrees[index(source)] += 1;
        }
        Ok(Graph {
            sources,
            out_degrees,
            seeds,
        })
    }

    /// One pass over the nodes of a chunk, the first of them `first`: their scores after the pass go into `after`.
    fn pull(&self, before: &[f64], restart: f64, first: usize, after: &mut [f64]) -> Sums {
        let nodes = first..first + after.len();
        for (node, score) in nodes.clone().zip(after.iter_mut()) {
            // From 0.0, not `sum()`: an empty float sum is -0.0.
            let mut mass = 0.0;
            for &source in self.sources.row(node) {
                let source = index(source);
                mass += before[source] / f64::from(self.out_degrees[source]);
            }
            *score = ALPHA * mass;
        }
        let from = self.seeds.partition_point(|&s| index(s) < nodes.start);
        for &seed in self.seeds[from..]
            .iter()
            .take_while(|&&s| index(s) < nodes.end)
        {
            after[index(seed) - first] += restart;
        }
        let mut sums = Sums::default();
        for (node, score) in nodes.zip(after.iter()) {
            sums.change += (score - before[node]).abs();
            if self.out_degrees[node] == 0 {
                sums.dangling += score;
            }
        }
        sums
    }

    /// One pass over every node, on at most `threads` threads.
    fn pass(
        &self,
        before: &[f64],
        dangling: f64,
        after: &mut [f64],
        threads: NonZeroUsize,
    ) -> Sums {
        let restart = ((1.0 - ALPHA) + ALPHA * dangling) / float(self.seeds.len());
        let part = after.len().div_ceil(CHUNK).div_ceil(threads.get()) * CHUNK;
        let sums = std::thread::scope(|scope| {
            let running: Vec<_> = (0..)
                .step_by(part)
                .zip(after.chunks_mut(part))
                .map(|(start, part)| {
                    scope.spawn(move || {
                        (start..)
                            .step_by(CHUNK)
                            .zip(part.chunks_mut(CHUNK))
                            .map(|(first, chunk)| self.pull(before, restart, first, chunk))
                            .collect::<Vec<Sums>>()
                    })
                })
                .collect();
            running.into_iter().flat_map(joined).collect::<Vec<Sums>>()
        });
        sums.into_iter().fold(Sums::default(), |all, chunk| Sums {
            change: all.change + chunk.change,
            dangling: all.dangling + chunk.dangling,
        })
    }
}

/// The sums of one pass over a chunk, or over every node.
#[derive(Default)]
struct Sums {
    /// The L1 change of the scores.
    change: f64,
    /// The score of the nodes with no out-edge, after the pass.
    dangling: f64,
}

/// When the power iteration ends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stop {
    /// Converged: the L1 change of the last pass is below this.
    pub below: f64,
    /// Not converged after this many passes.
    pub passes: u16,
}

impl Stop {
    /// The stop of a ranking run. No graph reaches its 256 passes: each pass takes the L1 change times 0.85 or less,
    /// so it is below 10⁻⁸ after at most 118 passes; the limit ends a run whose arithmetic is wrong.
    pub const RUN: Stop = Stop {
        below: 1e-8,
        passes: 256,
    };
}

/// The scores of a converged run, by node number; they sum to 1.
#[derive(Clone, Debug, PartialEq)]
pub struct Scores {
    pub scores: Vec<f64>,
    pub passes: u16,
    /// The L1 change of the last pass.
    pub l1: f64,
}

impl Scores {
    /// The floor of the run: the number of keys with a score above 1/n, by the comparison of [`scale`].
    pub fn floor(&self) -> u32 {
        let n = float(self.scores.len());
        self.scores
            .iter()
            .map(|&score| u32::from(above_uniform(score, n)))
            .sum()
    }

    /// The nodes by position: the largest score first, equal scores by number, which is the byte order of the keys.
    pub fn order(&self) -> Vec<u32> {
        let mut nodes: Vec<u32> = (0..).take(self.scores.len()).collect();
        nodes.sort_unstable_by(|&a, &b| {
            let of = |node| self.scores[index(node)];
            of(b).total_cmp(&of(a)).then(a.cmp(&b))
        });
        nodes
    }
}

/// The run stopped at its last pass with the L1 change still at `Stop::below` or more: it has no scores.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NotConverged {
    pub passes: u16,
    pub l1: f64,
}

impl fmt::Display for NotConverged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "not converged: L1 change {:e} after {} passes",
            self.l1, self.passes
        )
    }
}

impl std::error::Error for NotConverged {}

/// The personalized PageRank from the seeds of `graph`, the same bytes for any `threads`. `go_on` is asked before each
/// pass: at `false` the run ends there, with no scores, so a role that stops never waits for a whole computation.
pub fn power(
    graph: &Graph,
    stop: Stop,
    threads: NonZeroUsize,
    mut go_on: impl FnMut() -> bool,
) -> Result<Scores, NotConverged> {
    let mut before = vec![0.0; graph.out_degrees.len()];
    for &seed in &graph.seeds {
        before[index(seed)] = 1.0 / float(graph.seeds.len());
    }
    // In chunks as each later sum: one sum over millions of seeds would drift.
    let mut dangling = before
        .chunks(CHUNK)
        .zip(graph.out_degrees.chunks(CHUNK))
        .map(|(scores, degrees)| {
            let lost = scores
                .iter()
                .zip(degrees)
                .filter(|(_, degree)| **degree == 0);
            lost.fold(0.0, |sum, (score, _)| sum + score)
        })
        .fold(0.0, |sum, chunk| sum + chunk);
    let mut after = vec![0.0; before.len()];
    let mut l1 = f64::INFINITY;
    for passes in 1..=stop.passes {
        if !go_on() {
            return Err(NotConverged {
                passes: passes - 1,
                l1,
            });
        }
        let sums = graph.pass(&before, dangling, &mut after, threads);
        std::mem::swap(&mut before, &mut after);
        (l1, dangling) = (sums.change, sums.dangling);
        if l1 < stop.below {
            return Ok(Scores {
                scores: before,
                passes,
                l1,
            });
        }
    }
    Err(NotConverged {
        passes: stop.passes,
        l1,
    })
}

/// n times a score that is 1/n up to rounding is at most this. The rounding of a run is below 1.3 × 10⁻¹⁰ of 1/n; the
/// margin is far below the error that the stop leaves (docs/spec/statistics.md#rank, "The scale").
const UNIFORM: f64 = 1.000_000_001;

/// Whether `score` is above 1/n. When every node is a seed and gets back what it gives, as in a graph with no edge,
/// each score is 1/n and can be computed a step above it.
fn above_uniform(score: f64, n: f64) -> bool {
    n * score > UNIFORM
}

/// The scaled rank of a key with `score`, in a run or an answer of `nodes` nodes whose largest score is `max`: 0 for a
/// score that is not above 1/n, 100 at `max` and only there, a logarithmic scale between.
#[allow(clippy::as_conversions)] // a float to u8 has no TryFrom; `as` saturates, and NaN is 0
pub fn scale(score: f64, nodes: u32, max: f64) -> u8 {
    let n = f64::from(nodes);
    if !above_uniform(score, n) {
        0
    } else if score == max {
        100
    } else {
        // Rounding can take a score next to `max` to 100.
        ((100.0 * (n * score).ln() / (n * max).ln()) as u8).min(99)
    }
}

/// The follow graph of a run as the walks read it: the out-edges of each node by target number.
#[derive(Debug)]
pub struct OutGraph {
    targets: Rows,
}

impl AsRef<OutGraph> for OutGraph {
    fn as_ref(&self) -> &OutGraph {
        self
    }
}

impl OutGraph {
    /// The bytes of the graph of `nodes` nodes and `edges` edges: the offsets and the ends.
    pub fn bytes(nodes: u64, edges: u64) -> u64 {
        nodes
            .saturating_add(1)
            .saturating_add(edges)
            .saturating_mul(4)
    }

    /// The graph of `nodes` nodes. `edges` ascend by (source, target) and no edge is given twice.
    pub fn from_pairs(
        nodes: u32,
        edges: impl IntoIterator<Item = Edge>,
    ) -> Result<OutGraph, GraphError> {
        Ok(OutGraph {
            targets: Rows::build(nodes, edges, |e| (e.source, e.target))?,
        })
    }

    /// The fewest follows that lead from `from` to `to`; `None`: none do. It takes about the memory of the
    /// counters of an estimate, and goes on only while `go_on` says so.
    pub fn distance(&self, from: u32, to: u32, go_on: impl Fn() -> bool) -> Option<u32> {
        let mut is_met = vec![false; self.targets.offsets.len() - 1];
        *is_met.get_mut(index(from))? = true;
        let (mut nodes, mut follows) = (vec![from], 0);
        while !nodes.is_empty() {
            if nodes.contains(&to) {
                return Some(follows);
            }
            let mut next = Vec::new();
            for node in nodes {
                if !go_on() {
                    return None;
                }
                for &target in self.targets.row(index(node)) {
                    if !std::mem::replace(&mut is_met[index(target)], true) {
                        next.push(target);
                    }
                }
            }
            (nodes, follows) = (next, follows + 1);
        }
        None
    }

    /// One walk (step 4 of the rule): `visit` gets each node it is at, `draw` gives r₁ and r₂.
    fn walk(&self, source: u32, mut draw: impl FnMut() -> u64, mut visit: impl FnMut(usize)) {
        let mut node = index(source);
        for visits in 1..=MAX_VISITS {
            visit(node);
            if visits == MAX_VISITS || draw() < STOP_BELOW {
                return;
            }
            let targets = self.targets.row(node);
            node = index(if targets.is_empty() {
                source
            } else {
                targets[scaled(draw(), targets.len())]
            });
        }
    }
}

/// The walks of one estimate (step 5).
pub const WALKS: NonZeroU32 = match NonZeroU32::new(1_000_000) {
    Some(walks) => walks,
    None => NonZeroU32::MIN,
};

/// The visits after which a walk stops.
const MAX_VISITS: u32 = 1_000;

/// ⌊0.15 × 2⁶⁴⌋: a walk stops at a draw below it.
const STOP_BELOW: u64 = 2_767_011_611_056_432_742;

/// The key that the walks start from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source {
    /// Its node number in the graph of the run.
    pub node: u32,
    /// Its key, which seeds the walks with the number of the run.
    pub key: PubKey,
}

/// The visits of the walks from one key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visits {
    /// By node number.
    pub counts: Vec<u64>,
    pub total: u64,
}

impl Visits {
    /// The bytes of the counters of one estimate over a graph of `nodes` nodes.
    pub fn bytes(nodes: u64) -> u64 {
        nodes.saturating_mul(8)
    }

    /// The place of `node`, 1 for the most visited: equal visits by number, which is the byte order of the keys. A node
    /// that no walk visited has none.
    pub fn place(&self, node: u32) -> Option<u32> {
        let visits = *self.counts.get(index(node)).filter(|visits| **visits > 0)?;
        let is_before =
            |(other, count): &(u32, &u64)| (Reverse(**count), *other) < (Reverse(visits), node);
        let before = (0..).zip(&self.counts).filter(is_before).count();
        u32::try_from(before + 1).ok()
    }
}

/// `walks` walks from `source` over the graph of `run`, on at most `threads` threads. A walk is fixed by the key, the
/// run and its own number, and the counters are integers, so any split of the walks gives the same counts. `go_on` is
/// asked before each walk: at `false` the walks end, with no counts (`None`), so nobody pays for an answer that nobody
/// waits for.
pub fn walks(
    graph: &OutGraph,
    source: Source,
    run: u32,
    walks: NonZeroU32,
    threads: NonZeroUsize,
    go_on: impl Fn() -> bool + Sync,
) -> Result<Option<Visits>, GraphError> {
    let walks = walks.get();
    let nodes = graph.targets.offsets.len() - 1;
    if index(source.node) >= nodes {
        return Err(GraphError::NoSuchNode(source.node));
    }
    let seed = walk_seed(&source.key, run);
    let counts: Vec<AtomicU64> = (0..nodes).map(|_| AtomicU64::new(0)).collect();
    let part = index(walks).div_ceil(threads.get());
    let is_whole = std::thread::scope(|scope| {
        let running: Vec<_> = (0..walks)
            .step_by(part)
            .map(|first| {
                let (counts, go_on) = (&counts, &go_on);
                scope.spawn(move || {
                    for number in (first..walks).take(part) {
                        if !go_on() {
                            return false;
                        }
                        let mut draws = SplitMix64(walk_start(seed, number));
                        graph.walk(
                            source.node,
                            || draws.next(),
                            |node| {
                                counts[node].fetch_add(1, Ordering::Relaxed);
                            },
                        );
                    }
                    true
                })
            })
            .collect();
        running.into_iter().all(joined)
    });
    if !is_whole {
        return Ok(None);
    }
    let counts: Vec<u64> = counts.into_iter().map(AtomicU64::into_inner).collect();
    let total = counts.iter().sum();
    Ok(Some(Visits { counts, total }))
}

/// The first 8 bytes, little-endian, of SHA-256 of the tag, the source key and the run, 4 bytes big-endian (step 3).
fn walk_seed(source: &PubKey, run: u32) -> u64 {
    let digest = Sha256::new()
        .chain_update("bigbrotr/rank-walk/1")
        .chain_update(source.0)
        .chain_update(run.to_be_bytes())
        .finalize();
    let mut first = [0; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_le_bytes(first)
}

/// The start state of walk `number`: output `number`, from 0, of a SplitMix64 started at `seed`.
fn walk_start(seed: u64, number: u32) -> u64 {
    SplitMix64(seed.wrapping_add(GAMMA.wrapping_mul(u64::from(number)))).next()
}

const GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;

/// The generator of the walks (step 2).
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(GAMMA);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
}

/// The result of a thread; its panic goes on in the caller.
fn joined<T>(thread: ScopedJoinHandle<'_, T>) -> T {
    thread
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

#[allow(clippy::as_conversions)] // a usize of the 64-bit targets holds every u32
fn index(node: u32) -> usize {
    node as usize
}

#[allow(clippy::as_conversions)] // a length of nodes or seeds is far below 2⁵³, so it is exact
fn float(length: usize) -> f64 {
    length as f64
}

/// ⌊`draw` × `length` / 2⁶⁴⌋, below `length`.
#[allow(clippy::as_conversions)] // the shift leaves a number below `length`
fn scaled(draw: u64, length: usize) -> usize {
    ((u128::from(draw) * length as u128) >> 64) as usize
}

/// Property: the generator, the seed of the walks and the states they start from are the vectors of
/// docs/spec/code.md#unit, which tests/data/rank_reference.py gives too. A test of this module, not of tests/rank.rs,
/// because the generator is private.
#[cfg(test)]
#[test]
fn walk_vectors() {
    fn first<const N: usize>(seed: u64) -> [u64; N] {
        let mut draws = SplitMix64(seed);
        std::array::from_fn(|_| draws.next())
    }
    assert_eq!(
        first(0),
        [
            0xe220_a839_7b1d_cdaf,
            0x6e78_9e6a_a1b9_65f4,
            0x06c4_5d18_8009_454f
        ]
    );
    assert_eq!(
        first(1_234_567),
        [
            6_457_827_717_110_365_317,
            3_203_168_211_198_807_973,
            9_817_491_932_198_370_423
        ]
    );
    let mut key = [0; 32];
    hex::decode_to_slice(
        "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d",
        &mut key,
    )
    .unwrap();
    let seed = walk_seed(&PubKey(key), 412);
    assert_eq!(seed, 1_948_377_002_774_608_401);
    let starts = [0xe1cd_a20f_ee3b_a5f5, 0xb730_19c6_2a8b_af33];
    assert_eq!([walk_start(seed, 0), walk_start(seed, 1)], starts);
    // The state of a later walk is reached with no walk before it: output w is the one that w + 1 steps give.
    let mut in_turn = SplitMix64(seed);
    for number in 0..1_000 {
        assert_eq!(walk_start(seed, number), in_turn.next(), "walk {number}");
    }
}

/// Property: one walk does step 4 of docs/spec/statistics.md#rank and nothing else, by hand on scripted draws: no draw
/// at a node with no out-edge, none after visit 1,000. A test of this module, because no seed gives a walk of 1,000
/// visits (its chance is 0.85⁹⁹⁹) and the draws of `walks` cannot be scripted.
#[cfg(test)]
#[test]
fn walk_rules() {
    const GO: u64 = STOP_BELOW;
    const STOP: u64 = STOP_BELOW - 1;

    fn graph(nodes: u32, edges: &[(u32, u32)]) -> OutGraph {
        let edges = edges
            .iter()
            .map(|&(source, target)| Edge { source, target });
        OutGraph::from_pairs(nodes, edges).unwrap()
    }
    // The nodes of one walk from node 0; every scripted draw is taken, and no other.
    fn visited(graph: &OutGraph, script: &[u64]) -> Vec<usize> {
        let mut draws = script.iter();
        let mut nodes = Vec::new();
        graph.walk(0, || *draws.next().unwrap(), |node| nodes.push(node));
        assert_eq!(draws.len(), 0, "draws left");
        nodes
    }

    // The first draw can end the walk: the source is always visited.
    let single = graph(2, &[(0, 1)]);
    assert_eq!(visited(&single, &[STOP]), [0]);
    assert_eq!(visited(&single, &[0]), [0]);
    // Node 1 has no out-edge: the walk is back at the source with no draw of r₂.
    assert_eq!(
        visited(&single, &[GO, 0, GO, GO, u64::MAX, STOP]),
        [0, 1, 0, 1]
    );
    // r₂ picks out-edge ⌊r₂ × 3 / 2⁶⁴⌋ by target number: 2⁶⁴ / 3 = 6148914691236517205.33.
    let fan = graph(6, &[(0, 1), (0, 3), (0, 5)]);
    for (r2, node) in [
        (0, 1),
        (6_148_914_691_236_517_205, 1),
        (6_148_914_691_236_517_206, 3),
        (12_297_829_382_473_034_410, 3),
        (12_297_829_382_473_034_411, 5),
        (u64::MAX, 5),
    ] {
        assert_eq!(visited(&fan, &[GO, r2, STOP]), [0, node], "{r2}");
    }

    // A walk that no draw ends has 1,000 visits: r₁ and r₂ after each but the last.
    let cycle = graph(2, &[(0, 1), (1, 0)]);
    let nodes = visited(&cycle, &[u64::MAX; 1_998]);
    assert_eq!(nodes.len(), 1_000);
    assert!(nodes.iter().enumerate().all(|(i, node)| *node == i % 2));

    // On a cycle of one edge every visit is at its node, one for each r₁ of the walk, so the counts follow from the
    // draws alone: r₁ is each second output of the generator of the walk.
    let key = PubKey([7; 32]);
    let seed = walk_seed(&key, 1);
    let lengths = (0..500).map(|number| {
        let mut draws = SplitMix64(walk_start(seed, number));
        let mut visits = 1;
        while draws.next() >= STOP_BELOW {
            draws.next();
            visits += 1;
        }
        visits
    });
    let source = Source { node: 1, key };
    let around = graph(3, &[(1, 1)]);
    let (many, threads) = (NonZeroU32::new(500).unwrap(), NonZeroUsize::MIN);
    let visits = walks(&around, source, 1, many, threads, || true).unwrap();
    assert_eq!(visits.unwrap().counts, [0, lengths.sum(), 0]);
}
