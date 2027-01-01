//! Property: `core::rank` computes the personalized PageRank of docs/spec/statistics.md#rank, algorithm 1, and its
//! estimate by walks: the scores of the fixed point, the pass at which the stop rule holds, the scale, and the same
//! bytes and the same visits for any number of threads.
//! Sources of truth: a dense solve and a dense iteration written here from the text of the section; graphs small
//! enough for a computation by hand; the worked table of the section; and tests/data/rank_reference.py, the whole rule
//! written apart in plain Python, which printed the reference values below.

// clippy.toml allows unwrap and panic in #[test] functions only; the helpers below are test code too.
#![allow(clippy::unwrap_used, clippy::panic)]

// In `mod rank`, so that the names are `rank::<name>`; `rank::walk_vectors` and `rank::walk_rules` are in src/rank.rs.
mod rank {
    use std::num::{NonZeroU32, NonZeroUsize};
    use std::sync::atomic::{AtomicU32, Ordering};

    use bigbrotr_core::PubKey;
    use bigbrotr_core::rank::{
        Edge, Graph, GraphError, NotConverged, OutGraph, Scores, Source, Stop, Visits, WALKS, scale,
    };
    use sha2::{Digest, Sha256};

    const ALPHA: f64 = 0.85;

    /// A stop near the precision of f64: the scores are then those of the fixed point. A score of a run that stops at
    /// the L1 change `l1` is within 0.85 / 0.15 × `l1` of the fixed point, which for `Stop::RUN` is above 10⁻¹².
    const TIGHT: Stop = Stop {
        below: 1e-14,
        passes: 256,
    };

    fn threads(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).unwrap()
    }

    /// The computation that nothing ends early.
    fn power(graph: &Graph, stop: Stop, threads: NonZeroUsize) -> Result<Scores, NotConverged> {
        bigbrotr_core::rank::power(graph, stop, threads, || true)
    }

    /// The walks that nothing ends early.
    fn walks(
        graph: &OutGraph,
        source: Source,
        run: u32,
        walks: NonZeroU32,
        threads: NonZeroUsize,
    ) -> Result<Visits, GraphError> {
        bigbrotr_core::rank::walks(graph, source, run, walks, threads, || true).map(Option::unwrap)
    }

    /// SplitMix64, written apart from the one of `core::rank`: the generator of tests/data/rank_reference.py.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: u32) -> u32 {
            u32::try_from(self.next() % u64::from(n)).unwrap()
        }
    }

    /// `draws` pairs (source, target), each number the next output modulo `nodes`.
    fn random_pairs(seed: u64, nodes: u32, draws: usize) -> Vec<(u32, u32)> {
        let mut rng = Rng(seed);
        (0..draws)
            .map(|_| (rng.below(nodes), rng.below(nodes)))
            .collect()
    }

    fn edge(&(source, target): &(u32, u32)) -> Edge {
        Edge { source, target }
    }

    /// The graph of these pairs in the order of the in-edges, a pair given twice once.
    fn graph(nodes: u32, pairs: &[(u32, u32)], seeds: &[u32]) -> Graph {
        let mut pairs = pairs.to_vec();
        pairs.sort_unstable_by_key(|&(source, target)| (target, source));
        pairs.dedup();
        Graph::from_pairs(nodes, pairs.iter().map(edge), seeds).unwrap()
    }

    /// The graph of these pairs in the order of the out-edges, a pair given twice once.
    fn out_graph(nodes: u32, pairs: &[(u32, u32)]) -> OutGraph {
        let mut pairs = pairs.to_vec();
        pairs.sort_unstable();
        pairs.dedup();
        OutGraph::from_pairs(nodes, pairs.iter().map(edge)).unwrap()
    }

    /// The dense form: M′, `m[to][from]` the share of the score of `from` that moves to `to`, a dangling column sent
    /// to the seeds; and s, uniform over the seeds.
    struct Dense {
        m: Vec<Vec<f64>>,
        s: Vec<f64>,
        dangling: bool,
    }

    fn exactly(n: u64) -> f64 {
        f64::from(u32::try_from(n).unwrap())
    }

    fn at(n: u32) -> usize {
        usize::try_from(n).unwrap()
    }

    fn dense(nodes: u32, pairs: &[(u32, u32)], seeds: &[u32]) -> Dense {
        let n = at(nodes);
        let mut s = vec![0.0; n];
        for &seed in seeds {
            s[at(seed)] = 1.0 / f64::from(u32::try_from(seeds.len()).unwrap());
        }
        let mut m = vec![vec![0.0; n]; n];
        for &(source, target) in pairs {
            m[at(target)][at(source)] = 1.0;
        }
        let mut dangling = false;
        for from in 0..n {
            let degree: f64 = m.iter().map(|row| row[from]).sum();
            dangling |= degree == 0.0;
            for (row, share) in m.iter_mut().zip(&s) {
                row[from] = if degree == 0.0 {
                    *share
                } else {
                    row[from] / degree
                };
            }
        }
        Dense { m, s, dangling }
    }

    impl Dense {
        /// The solve of (I − αM′) r = (1 − α) s, by Gaussian elimination with partial pivoting.
        fn solve(&self) -> Vec<f64> {
            let n = self.s.len();
            let mut a: Vec<Vec<f64>> = (0..n)
                .map(|i| {
                    let mut row: Vec<f64> = self.m[i].iter().map(|x| -ALPHA * x).collect();
                    row[i] += 1.0;
                    row.push((1.0 - ALPHA) * self.s[i]);
                    row
                })
                .collect();
            for col in 0..n {
                let pivot = (col..n)
                    .max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))
                    .unwrap();
                a.swap(col, pivot);
                let (above, below) = a.split_at_mut(col + 1);
                let head = &above[col];
                for row in below {
                    let factor = row[col] / head[col];
                    if factor != 0.0 {
                        for (x, y) in row[col..].iter_mut().zip(&head[col..]) {
                            *x -= factor * y;
                        }
                    }
                }
            }
            let mut r = vec![0.0; n];
            for i in (0..n).rev() {
                let known: f64 = (i + 1..n).map(|j| a[i][j] * r[j]).sum();
                r[i] = (a[i][n] - known) / a[i][i];
            }
            r
        }

        /// r₀ = s, then r ← α M′ r + (1 − α) s until the L1 change is below 10⁻⁸: the scores and the pass.
        fn iterate(&self) -> (Vec<f64>, u16) {
            let mut r = self.s.clone();
            for pass in 1.. {
                let next: Vec<f64> = self
                    .m
                    .iter()
                    .zip(&self.s)
                    .map(|(row, s)| {
                        let moved: f64 = row.iter().zip(&r).map(|(m, r)| m * r).sum();
                        ALPHA * moved + (1.0 - ALPHA) * s
                    })
                    .collect();
                let change = distance(&next, &r);
                r = next;
                if change < 1e-8 {
                    return (r, pass);
                }
            }
            unreachable!()
        }
    }

    /// The L1 distance.
    fn distance(a: &[f64], b: &[f64]) -> f64 {
        a.iter().zip(b).map(|(a, b)| (a - b).abs()).sum()
    }

    /// Asserts that each score is within 10⁻¹² of its reference.
    fn close(scores: &[f64], reference: &[f64], what: &str) {
        assert_eq!(scores.len(), reference.len(), "{what}");
        for (node, (got, want)) in scores.iter().zip(reference).enumerate() {
            assert!(
                (got - want).abs() < 1e-12,
                "{what}: node {node}: {got} for {want}"
            );
        }
    }

    /// Generated graph `number`: 1 to 200 nodes, up to 5 pairs per node, 1 to 5 seeds, and in each second graph the
    /// cycle 0 → 1 → 2 → 0.
    fn generated(number: u64) -> (u32, Vec<(u32, u32)>, Vec<u32>) {
        let mut rng = Rng(number);
        let nodes = if number < 5 {
            u32::try_from(number).unwrap() + 1
        } else {
            1 + rng.below(200)
        };
        let draws = at(rng.below(5 * nodes + 1));
        let mut pairs = random_pairs(rng.next(), nodes, draws);
        if number.is_multiple_of(2) && nodes > 2 {
            pairs.extend([(0, 1), (1, 2), (2, 0)]);
        }
        let mut seeds: Vec<u32> = (0..=rng.below(5)).map(|_| rng.below(nodes)).collect();
        seeds.sort_unstable();
        seeds.dedup();
        (nodes, pairs, seeds)
    }

    #[test]
    fn equals_dense_reference() {
        let mut dangling = 0;
        let mut seed_counts = [0; 6];
        for number in 0..60 {
            let (nodes, pairs, seeds) = generated(number);
            let graph = graph(nodes, &pairs, &seeds);
            let dense = dense(nodes, &pairs, &seeds);
            dangling += u32::from(dense.dangling);
            seed_counts[seeds.len()] += 1;

            let solved = dense.solve();
            let tight = power(&graph, TIGHT, threads(1)).unwrap();
            close(
                &tight.scores,
                &solved,
                &format!("graph {number}, the solve"),
            );

            // The stop of a run ends at the pass of the reference, with its scores.
            let run = power(&graph, Stop::RUN, threads(1)).unwrap();
            let (iterated, passes) = dense.iterate();
            assert_eq!(run.passes, passes, "graph {number}");
            close(
                &run.scores,
                &iterated,
                &format!("graph {number}, the iteration"),
            );
            assert!(
                distance(&run.scores, &solved) <= ALPHA / (1.0 - ALPHA) * run.l1 + 1e-12,
                "graph {number}: the error that the stop rule leaves"
            );
        }
        assert!(dangling >= 20, "{dangling} graphs with a dangling node");
        assert!(seed_counts[1..].iter().all(|&n| n > 0), "{seed_counts:?}");
    }

    /// The two-node cycle from one seed moves the whole change at each pass, so the L1 change of pass t is 2 × 0.85^t:
    /// 1.104 × 10⁻⁸ at pass 117 and 9.386 × 10⁻⁹ at pass 118. No graph has a larger change, as α M′ takes the L1 norm
    /// of a difference times 0.85 at most: with the stop of a run every graph converges by pass 118.
    #[test]
    fn stops_on_convergence() {
        let cycle = graph(2, &[(0, 1), (1, 0)], &[0]);
        let run = power(&cycle, Stop::RUN, threads(1)).unwrap();
        assert_eq!(run.passes, 118);
        assert!((run.l1 - 2.0 * ALPHA.powi(118)).abs() < 1e-15, "{}", run.l1);

        // Below the change of the stop, never at it.
        let exact = Stop {
            below: run.l1,
            passes: 118,
        };
        assert!(power(&cycle, exact, threads(1)).is_err());

        // A limit below the pass that converges: no scores, and the change of the last pass.
        let NotConverged { passes, l1 } = power(
            &cycle,
            Stop {
                passes: 117,
                ..Stop::RUN
            },
            threads(1),
        )
        .unwrap_err();
        assert_eq!(passes, 117);
        assert!((l1 - 2.0 * ALPHA.powi(117)).abs() < 1e-15, "{l1}");

        // No change is below 0, so the run ends at its 256 passes.
        let never = Stop {
            below: 0.0,
            ..Stop::RUN
        };
        let NotConverged { passes, l1 } = power(&cycle, never, threads(1)).unwrap_err();
        assert_eq!(passes, 256);
        assert!(l1 < 1e-15, "{l1}");

        // Scores that the first pass does not move: a follow of itself, and every node a seed of a cycle.
        for still in [
            graph(1, &[(0, 0)], &[0]),
            graph(2, &[(0, 1), (1, 0)], &[0, 1]),
        ] {
            assert_eq!(power(&still, Stop::RUN, threads(1)).unwrap().passes, 1);
        }
        for number in 0..60 {
            let (nodes, pairs, seeds) = generated(number);
            let run = power(&graph(nodes, &pairs, &seeds), Stop::RUN, threads(1)).unwrap();
            assert!(
                run.passes <= 118 && run.l1 < 1e-8,
                "graph {number}: {}",
                run.passes
            );
        }
    }

    /// The lower-case hex of SHA-256 of the 8-byte little-endian numbers.
    fn sha256(numbers: impl Iterator<Item = u64>) -> String {
        let mut hash = Sha256::new();
        numbers.for_each(|n| hash.update(n.to_le_bytes()));
        hex::encode(hash.finalize())
    }

    /// 1 M random edges over 8 chunks of nodes, the last one short: each number of threads gives the bytes of the
    /// reference, whose sums are per chunk of 65,536 nodes, added in chunk order.
    #[test]
    fn threads_same_bytes() {
        let nodes = 520_000;
        let graph = graph(
            nodes,
            &random_pairs(1, nodes, 1_000_000),
            &[7, 70_000, 519_999],
        );
        for n in [1, 2, 8] {
            let run = power(&graph, Stop::RUN, threads(n)).unwrap();
            assert_eq!(run.passes, 51, "{n} threads");
            assert_eq!(run.l1.to_bits(), 0x3e41_087f_920f_809b, "{n} threads");
            assert_eq!(
                sha256(run.scores.iter().map(|s| s.to_bits())),
                "f2c073a1e868246ad42ad7c3aee5d613458b52c5b4dbb1dfa8be1f06dcae59a3",
                "{n} threads"
            );
        }
    }

    #[test]
    fn dangling_mass_to_seeds() {
        for number in 0..60 {
            let (nodes, pairs, seeds) = generated(number);
            for stop in [Stop::RUN, TIGHT] {
                let run = power(&graph(nodes, &pairs, &seeds), stop, threads(1)).unwrap();
                let sum: f64 = run.scores.iter().sum();
                assert!((sum - 1.0).abs() < 1e-12, "graph {number}: {sum}");
            }
        }

        // By hand. Every out-edge points to node 2, which has none: r₂ = α (r₀ + r₁), and r₀ + r₁ = (1 − α) + α r₂, as
        // the seeds get the mass of node 2 back. So r₂ = 0.85 × 0.15 / (1 − 0.85²) = 17/37, and the seeds share 20/37.
        let scores = |seeds: &[u32]| {
            power(&graph(3, &[(0, 2), (1, 2)], seeds), TIGHT, threads(1))
                .unwrap()
                .scores
        };
        close(&scores(&[0]), &[20.0 / 37.0, 0.0, 17.0 / 37.0], "one seed");
        close(
            &scores(&[1, 0]),
            &[10.0 / 37.0, 10.0 / 37.0, 17.0 / 37.0],
            "two seeds",
        );
        // The dangling node is the seed: the whole mass is there from the start.
        close(
            &scores(&[2]),
            &[0.0, 0.0, 1.0],
            "the dangling node is the seed",
        );
        // A seed given twice is one seed.
        assert_eq!(scores(&[0, 1, 0]), scores(&[0, 1]));
    }

    /// The table of the section: the run of the test corpus graph, n = 6,728,225 and s_max = 1.902 × 10⁻².
    #[test]
    fn scale_values() {
        const N: u32 = 6_728_225;
        const MAX: f64 = 1.902e-2;
        for (score, rank) in [
            (1.486e-7, 0),
            (2.973e-7, 5),
            (1e-6, 16),
            (1e-5, 35),
            (1e-4, 55),
            (1e-3, 74),
            (MAX, 100),
        ] {
            assert_eq!(scale(score, N, MAX), rank, "{score:e}");
        }
        // The ends: exactly 1/n is 0, and only the largest score is 100.
        assert_eq!(scale(0.0, N, MAX), 0);
        assert_eq!(scale(1.0 / f64::from(N), N, MAX), 0);
        assert_eq!(scale(MAX.next_down(), N, MAX), 99);
        // The logarithms of these two scores are one f64, so their quotient is 1.
        assert_eq!(scale(0.01_f64.next_down(), N, 0.01), 99);
        // Above 1/n is n × s > 1.000000001, also for the largest score.
        for nodes in [1, 2, 4] {
            let limit = 1.000_000_001 / f64::from(nodes);
            assert_eq!(scale(limit, nodes, limit), 0, "{nodes} nodes");
            assert_eq!(scale(limit.next_up(), nodes, limit.next_up()), 100);
        }
        // The least that a score of seeds alone can be above 1/n: every node but one is a seed and none has an edge.
        for nodes in [2, 40, N, 900_000_000] {
            let score = 1.0 / f64::from(nodes - 1);
            assert_eq!(scale(score, nodes, score), 100, "{nodes} nodes");
        }
    }

    /// Every node is a seed and each node gets back what it gives, so each score is 1/n: with no edge, and with a
    /// circle of follows in which each node follows the next ones. The scores of `power` are then 1/n up to rounding,
    /// some of them a step above it, and no key is above 1/n: the floor set is empty and every rank is 0. With one
    /// node that is no seed the others are above 1/n. The graphs with a step above are those of
    /// tests/data/rank_reference.py.
    #[test]
    fn uniform_scores_are_not_above() {
        // Checks a graph and says whether its largest score is a step above 1/n.
        let step_above = |nodes: u32, follows: u32, n: usize| {
            let pairs: Vec<(u32, u32)> = (0..nodes)
                .flat_map(|a| (1..=follows).map(move |k| (a, (a + k) % nodes)))
                .collect();
            let seeds: Vec<u32> = (0..nodes).collect();
            let run = power(&graph(nodes, &pairs, &seeds), Stop::RUN, threads(n)).unwrap();
            let what = format!("{nodes} nodes, {follows} follows, {n} threads");
            let max = run.scores.iter().copied().fold(0.0, f64::max);
            assert_eq!(run.floor(), 0, "{what}");
            assert!(
                run.scores.iter().all(|&s| scale(s, nodes, max) == 0),
                "{what}: {max}"
            );
            max > 1.0 / f64::from(nodes)
        };
        // One chunk of nodes: 8 threads are more than the chunks.
        for n in [1, 8] {
            let above: Vec<u32> = (1..=40).filter(|&nodes| step_above(nodes, 0, n)).collect();
            assert_eq!(above, [9, 11, 18, 20, 21, 25, 35, 36, 39, 40]);
            for nodes in 1..=40 {
                step_above(nodes, nodes.min(3), n);
            }
        }
        // Long sums: 4 chunks of nodes with no edge, and 400 in-edges for each node.
        step_above(200_000, 0, 2);
        step_above(401, 400, 2);

        for nodes in 2..=40 {
            let seeds: Vec<u32> = (1..nodes).collect();
            let run = power(&graph(nodes, &[], &seeds), Stop::RUN, threads(1)).unwrap();
            assert_eq!(run.floor(), nodes - 1, "{nodes} nodes");
            assert_eq!(scale(run.scores[0], nodes, run.scores[1]), 0);
            assert_eq!(scale(run.scores[1], nodes, run.scores[1]), 100);
        }
    }

    /// The floor of a run counts the scores above 1/n: with node 2 of the graph by hand above, 17/37 and 20/37 are
    /// above 1/3 and 0 is not; above 1/n is n × s > 1.000000001.
    #[test]
    fn floor_counts_above_uniform() {
        let run = power(&graph(3, &[(0, 2), (1, 2)], &[0]), Stop::RUN, threads(1)).unwrap();
        assert_eq!(run.floor(), 2);
        let limit = 0.25 * 1.000_000_001;
        let even = Scores {
            scores: vec![0.25, 0.25_f64.next_up(), limit, limit.next_up()],
            passes: 1,
            l1: 0.0,
        };
        assert_eq!(even.floor(), 1);
    }

    /// An input that is no graph is refused before anything is computed: with no seeds there is no rank, a number
    /// outside the graph has no node, and an edge out of order or given twice would be a weight.
    #[test]
    fn refused_input() {
        let of = |nodes, pairs: &[(u32, u32)], seeds: &[u32]| {
            Graph::from_pairs(nodes, pairs.iter().map(edge), seeds).map(|_| ())
        };
        assert_eq!(of(2, &[(0, 1)], &[]), Err(GraphError::NoSeeds));
        assert_eq!(of(0, &[], &[0]), Err(GraphError::NoSuchNode(0)));
        assert_eq!(of(2, &[(0, 1)], &[0, 2]), Err(GraphError::NoSuchNode(2)));
        assert_eq!(of(2, &[(2, 1)], &[0]), Err(GraphError::NoSuchNode(2)));
        assert_eq!(of(2, &[(0, 3)], &[0]), Err(GraphError::NoSuchNode(3)));
        // Ascending by source, not by target.
        assert_eq!(
            of(2, &[(0, 1), (1, 0)], &[0]),
            Err(GraphError::Unordered(Edge {
                source: 1,
                target: 0
            }))
        );
        assert_eq!(
            of(2, &[(0, 1), (0, 1)], &[0]),
            Err(GraphError::Unordered(Edge {
                source: 0,
                target: 1
            }))
        );

        let of = |nodes, pairs: &[(u32, u32)]| {
            OutGraph::from_pairs(nodes, pairs.iter().map(edge)).map(|_| ())
        };
        assert_eq!(of(2, &[(0, 1), (1, 0)]), Ok(()));
        assert_eq!(
            of(2, &[(1, 0), (0, 1)]),
            Err(GraphError::Unordered(Edge {
                source: 0,
                target: 1
            }))
        );
        assert_eq!(of(2, &[(0, 2)]), Err(GraphError::NoSuchNode(2)));
        // More edges than the offsets count are refused by the size hint, before any memory is taken.
        let endless = (0..).map(|n| Edge {
            source: n,
            target: 0,
        });
        assert_eq!(
            OutGraph::from_pairs(2, endless).map(|_| ()),
            Err(GraphError::TooManyEdges)
        );

        let outside = source(2);
        assert_eq!(
            walks(&out_graph(2, &[(0, 1)]), outside, 412, WALKS, threads(1)),
            Err(GraphError::NoSuchNode(2))
        );
    }

    /// The source key of the vectors of docs/spec/code.md#unit, at `node`.
    fn source(node: u32) -> Source {
        let mut key = [0; 32];
        hex::decode_to_slice(
            "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d",
            &mut key,
        )
        .unwrap();
        Source {
            node,
            key: PubKey(key),
        }
    }

    fn number(walks: u32) -> NonZeroU32 {
        NonZeroU32::new(walks).unwrap()
    }

    /// The visits of every node of a small graph: 12 nodes, 21 follows, a follow of itself, nodes with no out-edge.
    #[test]
    fn walks_equal_reference() {
        let graph = out_graph(12, &random_pairs(3, 12, 24));
        let visits = walks(&graph, source(8), 412, number(1_000), threads(1)).unwrap();
        assert_eq!(
            visits.counts,
            [946, 1206, 0, 392, 0, 822, 0, 0, 2841, 0, 396, 0]
        );
        assert_eq!(visits.total, 6603);
    }

    /// The graph of 100,000 random edges: each number of threads, 7 parts of unequal length included, gives the visits
    /// of the reference.
    #[test]
    fn walks_threads_same_counts() {
        let nodes = 30_000;
        let graph = out_graph(nodes, &random_pairs(2, nodes, 100_000));
        for n in [1, 2, 7, 8] {
            let visits = walks(&graph, source(11), 412, number(200_000), threads(n)).unwrap();
            assert_eq!(visits.total, 1_333_037, "{n} threads");
            assert_eq!(
                sha256(visits.counts.into_iter()),
                "17be9976b775c695091ab683e3510a921fbe15979091ed4b8b1cadc7e4b07c30",
                "{n} threads"
            );
        }
        // More threads than walks.
        let few = walks(&graph, source(11), 412, number(3), threads(8)).unwrap();
        assert_eq!(
            few,
            walks(&graph, source(11), 412, number(3), threads(1)).unwrap()
        );
    }

    /// Property: a caller ends the computation between two passes: `go_on` is asked once before each pass, no pass runs
    /// after its first `false`, and the answer has no scores. Source of truth: the calls counted here.
    #[test]
    fn stops_between_two_passes() {
        let graph = graph(3, &[(0, 1), (1, 0), (1, 2)], &[0]);
        let mut asked = 0;
        let ended = bigbrotr_core::rank::power(&graph, Stop::RUN, threads(2), || {
            asked += 1;
            asked <= 4
        });
        assert_eq!(ended.unwrap_err().passes, 4);
        assert_eq!(asked, 5);
    }

    /// Property: the position of a node: the largest score first, equal scores by node number. Source of truth: the
    /// scores written here (docs/spec/statistics.md#rank, "ties by pubkey ascending").
    #[test]
    fn order_of_the_nodes() {
        let of = |scores: &[f64]| {
            let run = Scores {
                scores: scores.to_vec(),
                passes: 1,
                l1: 0.0,
            };
            run.order()
        };
        assert_eq!(of(&[0.1, 0.3, 0.0, 0.3, 0.3, 0.0]), [1, 3, 4, 0, 2, 5]);
        assert_eq!(of(&[]), Vec::<u32>::new());
    }

    /// Property: a caller that goes away ends the walks: `go_on` is asked before each walk of each thread, no walk begins
    /// after a `false`, and there are no counts. Source of truth: the calls counted here.
    #[test]
    fn walks_stop() {
        let graph = out_graph(3, &[(0, 1), (1, 0), (1, 2)]);
        let ended = |last: u32, threads: NonZeroUsize| {
            let asked = AtomicU32::new(0);
            let go_on = || asked.fetch_add(1, Ordering::Relaxed) < last;
            let visits =
                bigbrotr_core::rank::walks(&graph, source(0), 412, number(1_000), threads, go_on);
            (visits.unwrap().is_none(), asked.into_inner())
        };
        assert_eq!(ended(400, threads(1)), (true, 401));
        // Each of the two threads asks once more than it walks.
        assert_eq!(ended(400, threads(2)), (true, 402));
        assert_eq!(ended(1_000, threads(2)), (false, 1_000));
    }

    /// Property: the place of a key in an estimate: the most visits first, equal visits by node number, none without a
    /// visit. Source of truth: the counts written here, and a sort of random ones.
    #[test]
    fn places_of_the_visits() {
        let of = |counts: &[u64]| {
            let visits = Visits {
                counts: counts.to_vec(),
                total: counts.iter().sum(),
            };
            (0..=u32::try_from(counts.len()).unwrap())
                .map(|node| visits.place(node))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            of(&[4, 9, 0, 4, 9, 1]),
            [Some(3), Some(1), None, Some(4), Some(2), Some(5), None]
        );
        let mut rng = Rng(5);
        let counts: Vec<u64> = (0..500).map(|_| u64::from(1 + rng.below(40))).collect();
        let places = of(&counts);
        let mut sorted: Vec<(u64, usize)> = counts.iter().copied().zip(0..).collect();
        sorted.sort_by_key(|&(count, node)| (u64::MAX - count, node));
        for (place, (_, node)) in (1..).zip(sorted) {
            assert_eq!(places[node], Some(place), "node {node}");
        }
    }

    /// Property: the distance is the number of follows on the shortest way, 0 to itself, and none where no follow leads; a
    /// caller that goes away ends the search. Source of truth: the graph written here.
    #[test]
    fn distance_by_follows() {
        let graph = out_graph(6, &[(0, 1), (1, 2), (2, 3), (0, 2), (3, 0), (4, 0)]);
        let of = |from, to| graph.distance(from, to, || true);
        assert_eq!(
            [of(0, 0), of(0, 1), of(0, 3), of(3, 1), of(4, 3)],
            [Some(0), Some(1), Some(2), Some(2), Some(3)]
        );
        assert_eq!([of(0, 4), of(5, 0), of(9, 0), of(0, 9)], [None; 4]);
        assert_eq!(graph.distance(0, 3, || false), None);
    }

    /// Property: the memory of a graph and of the counters of an estimate is what they hold: with the walks of two
    /// requests at once no more than the need of the ranking of the same graph, so a graph that was ranked under a bound
    /// has its estimates under the same one. Source of truth: 4 bytes an edge and 24 a node
    /// (docs/spec/statistics.md#rank, "The memory").
    #[test]
    fn an_estimate_needs_no_more_than_the_ranking() {
        assert_eq!(OutGraph::bytes(3, 5), 4 * (4 + 5));
        assert_eq!(Visits::bytes(3), 24);
        for (nodes, edges) in [(1, 0), (2, 1), (6_728_225, 50_676_898), (1 << 31, 1 << 31)] {
            let walked = OutGraph::bytes(nodes, edges) + 2 * Visits::bytes(nodes);
            assert!(walked <= 4 * edges + 24 * nodes, "{nodes}, {edges}");
        }
    }

    /// The walks from one key estimate the power iteration from that key: the mean score of 100 runs of 10,000 walks
    /// is within 3 standard errors, taken from the spread of the runs, for every one of 1,000 nodes; a node that the
    /// walks cannot reach has no visit. Right walks leave about 3 of 1,000 nodes past 3 standard errors: of the graphs
    /// 1 to 59 of the generator most have 1 to 9 such nodes, and graph 2 has none. A wrong rule moves many nodes on
    /// any of them.
    #[test]
    fn walks_match_power() {
        const NODES: u32 = 1_000;
        let pairs = random_pairs(2, NODES, 3_000);
        let exact = power(&graph(NODES, &pairs, &[0]), TIGHT, threads(1)).unwrap();
        let graph = out_graph(NODES, &pairs);
        let runs: Vec<_> = (0..100)
            .map(|run| walks(&graph, source(0), run, number(10_000), threads(2)).unwrap())
            .collect();
        let mut reached = 0;
        for (node, &exact) in (0..NODES).zip(&exact.scores) {
            let scores: Vec<f64> = runs
                .iter()
                .map(|run| exactly(run.counts[at(node)]) / exactly(run.total))
                .collect();
            let mean = scores.iter().sum::<f64>() / 100.0;
            let variance = scores.iter().map(|s| (s - mean).powi(2)).sum::<f64>() / 99.0;
            let error = (variance / 100.0).sqrt();
            assert!(
                (mean - exact).abs() <= 3.0 * error,
                "node {node}: {mean} for {exact}, standard error {error}"
            );
            reached += u32::from(exact > 0.0);
        }
        assert!(reached > 900, "{reached}");
    }
}
