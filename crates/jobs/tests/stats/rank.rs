//! The ranking run (docs/spec/statistics.md#rank) on real engines. The source of truth of the scores is a computation
//! written here from the text of the section, over the edges of a direct query on the record.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;

use bigbrotr_core::PubKey;
use bigbrotr_core::rank::Stop;
use bigbrotr_jobs::graph::{self, Due, Outcome, View};
use bigbrotr_jobs::stats::failed;
use bigbrotr_jobs::stats::rebuild::{self, Removed};
use bigbrotr_jobs::stats::run::Session;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::ops::prune::Poorer;
use bigbrotr_store::ops::{compact, doctor};

use crate::graph::direct_at;
use crate::rebuild::{rig as whole_rig, trigger};
use crate::rig::{D, DAY, Ev, ONE, Rig, T, after, hex32};

const NONE: u64 = u64::MAX;

fn key(hex: &str) -> PubKey {
    PubKey(hex::decode(hex).unwrap().try_into().unwrap())
}

/// The view of the seeds `seeds`, with room for every graph of a test and publication off.
pub(crate) fn view(seeds: &[String]) -> View {
    let mut seeds: Vec<PubKey> = seeds.iter().map(|seed| key(seed)).collect();
    seeds.sort_unstable();
    seeds.dedup();
    View {
        seeds,
        publish: None,
        bound: 1 << 30,
        threads: NonZeroUsize::MIN,
        stop: Stop::RUN,
    }
}

/// Another `View` with the values of `view`.
fn view_again(view: &View) -> View {
    View {
        seeds: view.seeds.clone(),
        publish: None,
        ..*view
    }
}

async fn session(rig: &Rig) -> Session {
    Session::open(rig.job()).await.unwrap()
}

/// One run at the insert day `cut`; `None`: a table was held or changed.
async fn run_k(rig: &Rig, view: &View, cut: i32, k: u64) -> Option<Outcome> {
    let session = session(rig).await;
    let cut = cut.try_into().unwrap();
    let run = Box::pin(graph::run(rig.job(), &session, view, cut, k));
    rig.beside_collect(run).await.unwrap()
}

/// The number of a run that converges.
async fn run(rig: &Rig, view: &View, cut: i32) -> u32 {
    match run_k(rig, view, cut, ONE).await {
        Some(Outcome::Converged(run)) => run,
        other => panic!("{other:?}"),
    }
}

/// The cut at which `view` is due.
async fn due(rig: &Rig, view: &View) -> Option<i32> {
    let session = session(rig).await;
    let due = graph::due(rig.job(), &session, view).await.unwrap();
    due.map(|due| due.cut.into())
}

/// The rows of a run by key: `node`, the bits of the score, `rank`, `position` and `followers`.
async fn keys(rig: &Rig, run: u32) -> Vec<String> {
    let sql = format!(
        "SELECT lower(hex(pubkey)), node, reinterpretAsUInt64(score), rank, position, followers FROM rank \
         WHERE run = {run} ORDER BY pubkey"
    );
    rig.read(&sql).await
}

/// `Edge`s as text, follower and followed key, as `direct_at` gives them.
fn pairs(edges: &[String]) -> Vec<(&str, &str)> {
    edges.iter().map(|e| e.split_once(' ').unwrap()).collect()
}

/// The keys whose every event that came up to `cut` and that every reader may see is a group message, from the record.
fn one_time(cut: i32) -> String {
    format!(
        "SELECT lower(hex(pubkey)) FROM events FINAL WHERE ins <= {cut} AND kind NOT IN (4, 78, 1059, 30078) \
         GROUP BY pubkey HAVING countIf(kind != 445) = 0"
    )
}

/// The scores by the text of docs/spec/statistics.md#rank: s uniform over the seeds, r = s, then 0.85 of each score
/// evenly over its follows, and the rest and the scores of the keys that follow nobody back to the seeds, until the
/// scores together move by less than 10^-8.
fn reference<'a>(edges: &[(&'a str, &'a str)], seeds: &'a [String]) -> BTreeMap<&'a str, f64> {
    let nodes: BTreeSet<&str> = edges
        .iter()
        .flat_map(|&(a, b)| [a, b])
        .chain(seeds.iter().map(String::as_str))
        .collect();
    let seeds: BTreeSet<&str> = seeds.iter().map(String::as_str).collect();
    let share = 1.0 / f64::from(u32::try_from(seeds.len()).unwrap());
    let s = |node: &str| if seeds.contains(node) { share } else { 0.0 };
    let mut r: BTreeMap<&str, f64> = nodes.iter().map(|&n| (n, s(n))).collect();
    loop {
        let mut next: BTreeMap<&str, f64> = nodes.iter().map(|&n| (n, 0.15 * s(n))).collect();
        for &node in &nodes {
            let follows: Vec<&str> = edges
                .iter()
                .filter(|(from, _)| *from == node)
                .map(|&(_, to)| to)
                .collect();
            if follows.is_empty() {
                for &seed in &seeds {
                    *next.get_mut(seed).unwrap() += 0.85 * r[node] * share;
                }
            }
            let each = f64::from(u32::try_from(follows.len()).unwrap());
            for to in follows {
                *next.get_mut(to).unwrap() += 0.85 * r[node] / each;
            }
        }
        let moved: f64 = nodes.iter().map(|n| (next[n] - r[n]).abs()).sum();
        r = next;
        if moved < 1e-8 {
            return r;
        }
    }
}

/// The scale of the section, from its text.
fn scaled(score: f64, n: f64, most: f64) -> u8 {
    let above = n * score;
    if above <= 1.000_000_001 {
        return 0;
    }
    if score >= most {
        return 100;
    }
    let part = 100.0 * above.ln() / (n * most).ln();
    (0..=99_u8).rev().find(|&r| f64::from(r) <= part).unwrap()
}

/// The events of the graph of these tests: the lists of the insert day `D`, then those of `D + 1`.
///
/// A follows B, C twice, D, H, and values that are no key; B and A follow each other, and B follows C, which has no list;
/// D follows E, whose newest list is empty; H has a list at `meta`; R, S and U follow each other in a ring and nobody
/// else knows them; O has a list of 2024. On the next day comes a first list of F, a second one of G, a list of B that is
/// older than the one it has, and there is a list of A dated after the cut. U also follows W, a key with a gift wrap and a
/// group message alone up to the second day, when it signs a note, and V, a key with a gift wrap alone.
fn events() -> [Vec<Ev>; 2] {
    let [a, b, c, d, e, f, g, h] = keys8();
    let [r, s, u, o, w, v] = [0xa1, 0x02, 0xb3, 0x7f, 0x4c, 0x4d].map(|first| hex32(first, 9));
    let id = |n: u64| hex32(0x40, n);
    let old = T - 400 * DAY;
    let first = vec![
        Ev::new(3, &a, T + 10, &id(1), D)
            .tag(&["p", &b])
            .tag(&["p", &c, "wss://hint.example"])
            .tag(&["p", &c])
            .tag(&["p", &d])
            .tag(&["p", &h])
            .tag(&["p", &"g".repeat(64)])
            .tag(&["p", &b[..63]])
            .tag(&["p", &a])
            .tag(&["p"]),
        Ev::new(3, &b, T + 11, &id(2), D)
            .tag(&["p", &a])
            .tag(&["p", &c]),
        Ev::new(3, &d, T + 12, &id(3), D).tag(&["p", &e]),
        Ev::new(3, &e, T + 13, &id(4), D).tag(&["p", &a]),
        Ev::new(3, &e, T + 14, &id(5), D),
        Ev::new(3, &g, T + 15, &id(6), D).tag(&["p", &d]),
        Ev::new(3, &h, T + 16, &id(7), D)
            .tag(&["d", ""])
            .level("meta"),
        Ev::new(3, &r, T + 17, &id(8), D).tag(&["p", &s]),
        Ev::new(3, &s, T + 18, &id(9), D).tag(&["p", &u]),
        Ev::new(3, &u, T + 19, &id(10), D)
            .tag(&["p", &r])
            .tag(&["p", &w])
            .tag(&["p", &v]),
        Ev::new(1059, &w, T + 24, &id(17), D).tag(&["p", &a]),
        Ev::new(445, &w, T + 25, &id(18), D),
        Ev::new(1059, &v, T + 26, &id(19), D).tag(&["p", &a]),
        Ev::new(3, &o, old, &id(11), D).tag(&["p", &b]),
        // Arrives on the insert day of the cut with a date after it.
        Ev::new(3, &a, T + DAY + 5, &id(12), D)
            .tag(&["p", &e])
            .arrives(T + DAY - 5),
        // What the counts of B are made of.
        Ev::new(1, &b, T + 20, &id(13), D),
        Ev::new(1, &b, T + 21, &id(14), D).tag(&["e", &id(13)]),
        Ev::new(7, &a, T + 22, &id(15), D).tag(&["p", &b]),
        Ev::new(1984, &a, T + 23, &id(16), D).tag(&["p", &b]),
    ];
    let next = vec![
        Ev::new(3, &f, T + 30, &id(20), D + 1).tag(&["p", &a]),
        Ev::new(3, &g, T + DAY + 31, &id(21), D + 1).tag(&["p", &f]),
        Ev::new(3, &b, T + 1, &id(22), D + 1).tag(&["p", &d]),
        Ev::new(1, &b, T + DAY + 32, &id(23), D + 1),
        Ev::new(1, &w, T + DAY + 33, &id(24), D + 1),
    ];
    [first, next]
}

/// The keys A to H of `events`.
fn keys8() -> [String; 8] {
    [0x31, 0x11, 0xc3, 0x54, 0x25, 0x76, 0xe7, 0x98].map(|first| hex32(first, 1))
}

// Property: a run equals the ranking of the section at its cut: the scores, the scale, the positions (equal scores by
// key), the node numbers in byte order, the followers and the counts of each key, and what its row says of the graph.
// A one-time key at the cut is no node, and a follow of it no edge; with its first note it is one, and a key with a gift
// wrap alone is one, as a key with no event is: the ranking tells nobody of a restricted event. Another day of lists,
// with a late version, changes no run at the cut before it. Source of truth: `reference` and `scaled` over the edges of
// `direct_at` less those to the `one_time` keys, the lists of `events`, and counts by hand.
#[tokio::test]
async fn rank_equals_reference() {
    let rig = Rig::new().await;
    let [_, b, c, _, _, _, _, h] = keys8();
    // C has no list, and nobody follows this seed, which has none either.
    let alone = hex32(0x66, 6);
    let seeds = [c.clone(), alone.clone()];
    let [first, next] = events();
    rig.write(&first).await;
    rig.run(D).await;
    rig.write(&next).await;
    rig.run(D + 1).await;

    for (cut, listed, aged) in [(D, 9, 1), (D + 1, 10, 1)] {
        let edges = rig.read(&direct_at(cut)).await;
        let one_time = rig.read(&one_time(cut)).await;
        assert_eq!(one_time.len(), usize::from(cut == D));
        let mut edges = pairs(&edges);
        let declared = edges.len();
        edges.retain(|(_, to)| !one_time.iter().any(|key| key == to));
        assert_eq!(edges.len(), declared - one_time.len());
        let expected = reference(&edges, &seeds);
        let run = run(&rig, &view(&seeds), cut).await;

        let n = f64::from(u32::try_from(expected.len()).unwrap());
        let most = expected.values().copied().fold(0.0, f64::max);
        let rows = keys(&rig, run).await;
        assert_eq!(rows.len(), expected.len(), "{cut}");
        let mut by_position = BTreeMap::new();
        for ((node, row), (&key, &score)) in rows.iter().enumerate().zip(&expected) {
            let row: Vec<&str> = row.split(' ').collect();
            let found = f64::from_bits(row[2].parse().unwrap());
            assert!(
                (found - score).abs() < 1e-12,
                "{cut} {key}: {found} {score}"
            );
            let followers = edges.iter().filter(|(_, to)| *to == key).count();
            let [node, rank, followers] = [
                node.to_string(),
                scaled(score, n, most).to_string(),
                followers.to_string(),
            ];
            assert_eq!(
                [row[0], row[1], row[3], row[5]],
                [key, &node, &rank, &followers]
            );
            by_position.insert(row[4].parse::<usize>().unwrap(), (found, key));
        }
        let mut order: Vec<_> = by_position.values().copied().collect();
        assert!(by_position.keys().copied().eq(1..=expected.len()));
        order.sort_by(|(a, x), (b, y)| b.total_cmp(a).then(x.cmp(y)));
        assert!(by_position.values().copied().eq(order), "{by_position:?}");

        let followers: BTreeSet<&str> = edges.iter().map(|&(from, _)| from).collect();
        let above = expected.values().filter(|s| n * **s > 1.000_000_001);
        let says = rig
            .read(&format!(
                "SELECT as_of, nodes, listed, dangling, edges, aged_lists, floor, converged, algorithm, \
                        lower(hex(seeds_hash)), length(seeds), max_score = (SELECT max(score) FROM rank WHERE run = {run}), \
                        lower(hex(service_key)) FROM rank_runs WHERE run = {run}"
            ))
            .await;
        let hash = hex::encode(bigbrotr_core::sign::seeds_hash(&[key(&c), key(&alone)]));
        assert_eq!(
            says,
            [format!(
                "{cut} {} {listed} {} {} {aged} {} 1 1 {hash} 2 1 {}",
                expected.len(),
                expected.len() - followers.len(),
                edges.len(),
                above.count(),
                "0".repeat(64)
            )]
        );
        let counts = rig
            .read(&format!(
                "SELECT first_ca, posts, replies, reactions_recd, reports_recd, reports_sent FROM rank \
                 WHERE run = {run} AND pubkey IN (unhex('{b}'), unhex('{h}'), unhex('{alone}')) ORDER BY pubkey"
            ))
            .await;
        let first_of_b = if cut == D { T + 11 } else { T + 1 };
        let posts = if cut == D { 1 } else { 2 };
        let mut of_the_keys = vec![
            format!("{first_of_b} {posts} 1 1 1 0"),
            format!("{NONE} 0 0 0 0 0"),
        ];
        // The next list of A does not name H, so H is no key of the graph.
        of_the_keys.extend((cut == D).then(|| format!("{} 0 0 0 0 0", T + 16)));
        assert_eq!(counts, of_the_keys, "{cut}");
    }
}

// Property: a run at an earlier cut, after more insert days were stored, gives the rows of the run of that day, and two
// runs at one cut the same rows, whatever the number of parts that the keys go in. Source of truth: the run of the day
// itself (docs/spec/statistics.md#rank, "The cut").
#[tokio::test]
async fn rank_at_past_cut() {
    let rig = Rig::new().await;
    let [a, b, ..] = keys8();
    let view = view(&[a, b]);
    let [first, next] = events();
    rig.write(&first).await;
    rig.run(D).await;
    let of_the_day = run(&rig, &view, D).await;
    let expected = keys(&rig, of_the_day).await;

    rig.write(&next).await;
    rig.run(D + 1).await;
    let Some(Outcome::Converged(later)) = run_k(&rig, &view, D, 2).await else {
        panic!("a run at a past cut converges");
    };
    assert_eq!(keys(&rig, later).await, expected);
    let newest = run(&rig, &view, D + 1).await;
    assert_ne!(keys(&rig, newest).await, expected);
}

// Property: a follow list with a deletion request keeps its follows. Lowered by `prune --marked --to meta` it names nobody
// from the rebuild on: its author follows no one, the list before it does not come back, and a key that it alone named
// is no node. The run of its cut stands until the next cut, and the next list of the author counts again. Source of
// truth: the lists written here, by hand (docs/spec/statistics.md#rank, "The graph").
#[tokio::test]
async fn a_lowered_list_follows_nobody() {
    let rig = whole_rig().await;
    let [a, b, c, d, ..] = keys8();
    let id = |n: u64| hex32(0x40, n);
    let view = view(std::slice::from_ref(&d));
    // The followers of each key, then what the run says of its graph: listed, dangling, edges.
    let graph = async |run: u32| {
        let of_run = format!(
            "SELECT lower(hex(pubkey)), followers FROM rank WHERE run = {run} ORDER BY pubkey"
        );
        let says = format!("SELECT listed, dangling, edges FROM rank_runs WHERE run = {run}");
        [rig.read(&of_run).await, rig.read(&says).await].concat()
    };
    let [of_a, of_b, of_c, of_d] =
        [(&a, 1), (&b, 1), (&c, 1), (&d, 0)].map(|(key, n)| format!("{key} {n}"));
    let list = |author: &str, at: u64, n: u64, day: i32| Ev::new(3, author, at, &id(n), day);
    rig.write(&[
        list(&d, T, 1, D).tag(&["p", &a]),
        list(&a, T, 2, D).tag(&["p", &b]).tag(&["p", &c]),
        list(&a, T + 10, 3, D).tag(&["p", &b]),
        Ev::new(5, &a, T + 20, &id(4), D).tag(&["e", &id(3)]),
    ])
    .await;
    rig.run(D).await;
    let first = run(&rig, &view, D).await;
    let whole = [&of_b, &of_a, &of_d, "2 1 2"];
    assert_eq!(graph(first).await, whole);

    let lowered = hex::decode(id(3)).unwrap().try_into().unwrap();
    rig.db
        .lower_to(&[bigbrotr_core::EventId(lowered)], Poorer::Meta)
        .await;
    rig.ch(
        "INSERT INTO prune_log VALUES (8, now64(3), 'level', '{\"marked\":true,\"to\":\"meta\"}', ['events'], 'done', \
         3, 1, now64(3))",
    )
    .await;
    assert!(trigger(&rig, D).await.is_some());
    assert_eq!(due(&rig, &view).await, None);
    let second = run(&rig, &view, D).await;
    assert_eq!(graph(second).await, [&of_a, &of_d, "1 1 1"]);

    rig.write(&[list(&a, T + DAY, 5, D + 1).tag(&["p", &c])])
        .await;
    rig.run(D + 1).await;
    let third = run(&rig, &view, D + 1).await;
    assert_eq!(graph(third).await, [&of_a, &of_d, &of_c, "2 1 2"]);
}

/// Rows of `list_span` for authors with one list each: the follower and what it follows.
async fn lists(rig: &Rig, lists: &[(String, Vec<String>)]) {
    for (n, (author, follows)) in lists.iter().enumerate() {
        let row = |target: &str| {
            format!(
                "(3, unhex('{target}'), unhex('{author}'), {}, unhex('{}'), {NONE}, {D}, 1, {D}, 0)",
                T + 1,
                hex32(0x40, u64::try_from(n).unwrap())
            )
        };
        let zero = "0".repeat(64);
        let rows: Vec<String> = std::iter::once(zero.as_str())
            .chain(follows.iter().map(String::as_str))
            .map(row)
            .collect();
        rig.ch(&format!("INSERT INTO list_span VALUES {}", rows.join(", ")))
            .await;
    }
}

/// The tables of the day job that a run reads.
const READS: [&str; 3] = ["list_span", "author_kind", "author_counts"];

/// The insert day `day` in each of `READS`.
async fn day_done(rig: &Rig, day: i32) {
    for table in READS {
        rig.checkpoint(table, day, "ok").await;
    }
}

/// The two keys of a cycle, each the only follow of the other.
fn cycle() -> [(String, Vec<String>); 2] {
    let [a, b] = [hex32(1, 1), hex32(2, 2)];
    [(a.clone(), vec![b.clone()]), (b, vec![a])]
}

async fn partitions(rig: &Rig, table: &str) -> Vec<String> {
    let sql = format!(
        "SELECT DISTINCT toUInt32(partition) AS p FROM system.parts \
         WHERE active AND database = currentDatabase() AND table = '{table}' ORDER BY p"
    );
    rig.read(&sql).await
}

// Property: a run that does not converge writes its row with `converged = 0` and no key and no edge, the newest run that
// converged stays in force, and the cut has had its run. Source of truth: docs/spec/statistics.md#rank ("Without
// convergence"); the graph of two keys that follow each other takes 118 passes (docs/spec/code.md#unit).
#[tokio::test]
async fn rank_no_output_without_convergence() {
    let rig = Rig::new().await;
    let cycle = cycle();
    lists(&rig, &cycle).await;
    day_done(&rig, D).await;
    let view = view(&[cycle[0].0.clone()]);
    let converged = run(&rig, &view, D).await;

    day_done(&rig, D + 1).await;
    assert_eq!(due(&rig, &view).await, Some(D + 1));
    let short = View {
        stop: Stop {
            passes: 117,
            ..Stop::RUN
        },
        ..view_again(&view)
    };
    let ended = run_k(&rig, &short, D + 1, ONE).await;
    let Some(Outcome::NotConverged(run)) = ended else {
        panic!("{ended:?}");
    };
    assert_eq!(
        rig.read(
            "SELECT run, passes, converged, l1 > 1e-8, floor, max_score > 0, abs(max_score - 1 / 1.85) < 1e-7 \
             FROM rank_runs ORDER BY run"
        )
        .await,
        [
            format!("{converged} 118 1 0 1 1 1"),
            format!("{run} 117 0 1 0 0 0")
        ]
    );
    for table in ["rank", "rank_edges"] {
        assert_eq!(partitions(&rig, table).await, [converged.to_string()]);
    }
    let standing = graph::standing(rig.job(), &session(&rig).await)
        .await
        .unwrap();
    let number = |run: Option<graph::Newest>| run.map(|run| run.run);
    assert_eq!(
        (number(standing.last), number(standing.in_force)),
        (Some(run), Some(converged))
    );
    assert_eq!(due(&rig, &view).await, None, "the cut has had its run");
}

// Property: a graph that needs more than the bound is not loaded: no run gets a number, no row is written, and the
// outcome holds the counts, the need and the bound. It is not tried again while the cut, the seeds and the bound stay,
// and at a bound of exactly its need it runs. Source of truth: 4 bytes an edge and 24 a node (docs/spec/statistics.md#rank,
// "The job"), by hand for 3 nodes and 2 edges.
#[tokio::test]
async fn rank_over_bound_does_not_run() {
    let rig = Rig::new().await;
    let cycle = cycle();
    lists(&rig, &cycle).await;
    day_done(&rig, D).await;
    let seed = hex32(9, 9);
    let mut view = view(std::slice::from_ref(&seed));
    assert_eq!(due(&rig, &view).await, Some(D));
    view.bound = 79;
    let need = graph::Need {
        nodes: 3,
        edges: 2,
        need: 80,
        bound: 79,
    };
    let ended = run_k(&rig, &view, D, ONE).await;
    assert_eq!(ended, Some(Outcome::OverBound(need)));
    for table in ["rank_runs", "rank", "rank_edges"] {
        let rows = rig.read(&format!("SELECT count() FROM {table}")).await;
        assert_eq!(rows, ["0"], "{table}");
    }
    let standing = graph::standing(rig.job(), &session(&rig).await)
        .await
        .unwrap();
    assert_eq!(standing.last, None);
    assert_eq!(standing.over.unwrap().need, need);
    assert_eq!(due(&rig, &view).await, None);
    let other = View {
        seeds: vec![key(&cycle[0].0)],
        ..view_again(&view)
    };
    assert_eq!(due(&rig, &other).await, Some(D), "other seeds");

    view.bound = 80;
    assert_eq!(due(&rig, &view).await, Some(D), "another bound");
    let run = run(&rig, &view, D).await;
    let standing = graph::standing(rig.job(), &session(&rig).await)
        .await
        .unwrap();
    assert_eq!((standing.in_force.unwrap().run, standing.over), (run, None));
}

// Property: `rank` and `rank_edges` hold the two newest runs that converged, and the rows of a run that was killed
// before its row in `rank_runs` go with the next run, so no reader takes them; `rank_runs` keeps every run, also through
// a rebuild of the tables that a run reads. A view is due once at each cut; other seeds are another view, and so is the
// first one again after them. Source of truth: docs/spec/statistics.md#rank.
#[tokio::test]
async fn the_two_newest_runs_are_kept() {
    let rig = Rig::new().await;
    let cycle = cycle();
    lists(&rig, &cycle).await;
    day_done(&rig, D).await;
    let [one, two] = [view(&[cycle[0].0.clone()]), view(&[cycle[1].0.clone()])];
    let mut runs = Vec::new();
    runs.push(run(&rig, &one, D).await);
    assert_eq!(due(&rig, &one).await, None);
    assert_eq!(due(&rig, &two).await, Some(D));
    rig.ch("INSERT INTO rank_edges VALUES (4000000000, 0, 1)")
        .await;
    rig.ch("INSERT INTO rank SELECT * REPLACE (4000000000 AS run) FROM rank")
        .await;
    runs.push(run(&rig, &two, D).await);
    assert_eq!(due(&rig, &one).await, Some(D), "the first view again");
    runs.push(run(&rig, &one, D).await);

    let newest: Vec<String> = runs[1..].iter().map(ToString::to_string).collect();
    for table in ["rank", "rank_edges"] {
        assert_eq!(partitions(&rig, table).await, newest, "{table}");
    }
    let all: Vec<String> = runs.iter().map(ToString::to_string).collect();
    let kept = "SELECT run FROM rank_runs ORDER BY run";
    assert_eq!(rig.read(kept).await, all);
    // A rebuild needs a closed insert day, and an event gives one.
    let note = Ev::new(1, &cycle[0].0, T + 1, &hex32(0x41, 1), D);
    rig.write(&[note]).await;
    let rebuilt = Box::pin(rebuild::run(
        rig.job(),
        &READS,
        Removed::Keep,
        after(D),
        ONE,
    ));
    let report = rig.beside_collect(rebuilt).await.unwrap().unwrap();
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert_eq!(rig.read(kept).await, all);
    for table in ["rank", "rank_edges"] {
        assert_eq!(partitions(&rig, table).await, newest, "{table}");
    }
}

// Property: a run is no loss of a part. The next run drops the older of the two runs, and `doctor` finds no block range
// that is gone without a word. Of what a run writes only its row in `rank_runs` is a table of the record, which the backup
// and the daily snapshot of the parts copy. Source of truth:
// docs/spec/data.md#postgresql (`part_snapshot`), docs/spec/cli.md#doctor (`parts`), the tables of the storage policy.
#[tokio::test]
async fn a_run_is_no_lost_part() {
    let rig = Rig::with_views().await;
    let cycle = cycle();
    lists(&rig, &cycle).await;
    day_done(&rig, D).await;
    let [one, two] = [view(&[cycle[0].0.clone()]), view(&[cycle[1].0.clone()])];
    run(&rig, &one, D).await;
    run(&rig, &two, D).await;
    let record = "SELECT name FROM system.tables WHERE database = currentDatabase() AND storage_policy = 'record' \
                  AND startsWith(name, 'rank') ORDER BY name";
    compact::snapshot(rig.db.store()).await.unwrap();
    run(&rig, &one, D).await;
    let args = doctor::Args::waiting(std::time::Duration::ZERO);
    let doc = doctor::run_with(rig.db.store(), args).await.unwrap();
    assert_eq!(doc.parts.unwrap().uncovered, 0);
    assert_eq!(rig.read(record).await, ["rank_runs"]);
}

// Property: a run whose keys are gone, as after a restore, is no run: its cut is due again, at once, and the run before it
// is in force as long as it has its keys. The new run puts the ranking in force and is not due twice. Source of truth:
// docs/spec/statistics.md#rank, "The job".
#[tokio::test]
async fn a_run_with_no_keys_is_due_again() {
    let rig = Rig::new().await;
    let cycle = cycle();
    lists(&rig, &cycle).await;
    day_done(&rig, D).await;
    let [one, two] = [view(&[cycle[0].0.clone()]), view(&[cycle[1].0.clone()])];
    let first = run(&rig, &one, D).await;
    let second = run(&rig, &two, D).await;
    assert_eq!(due(&rig, &two).await, None);
    let numbers = async || {
        let session = session(&rig).await;
        let standing = graph::standing(rig.job(), &session).await.unwrap();
        [standing.last, standing.in_force].map(|run| run.map(|run| run.run))
    };
    let again = Due {
        cut: D.try_into().unwrap(),
        at_once: true,
    };
    for (lost, in_force) in [(second, Some(first)), (first, None)] {
        for table in ["rank", "rank_edges"] {
            rig.ch(&format!("ALTER TABLE {table} DROP PARTITION {lost}"))
                .await;
        }
        assert_eq!(numbers().await, [Some(second), in_force]);
        let due = graph::due(rig.job(), &session(&rig).await, &two).await;
        assert_eq!(due.unwrap(), Some(again));
    }
    let third = run(&rig, &two, D).await;
    assert_eq!(numbers().await, [Some(third), Some(third)]);
    assert_eq!(due(&rig, &two).await, None);
}

// Property: an installation with no list has a ranking of its seeds alone, each at 1/n and so at rank 0, none above the
// floor, although 9 times the computed 1/9 can be a step above 1. Source of truth: docs/spec/statistics.md#rank, "The
// scale".
#[tokio::test]
async fn seeds_with_no_list() {
    let rig = Rig::new().await;
    day_done(&rig, D).await;
    let seeds: Vec<String> = (1..=9).map(|n| hex32(n * 0x11, 7)).collect();
    let run = run(&rig, &view(&seeds), D).await;
    let says = "SELECT nodes, listed, dangling, edges, floor, passes FROM rank_runs";
    assert_eq!(rig.read(says).await, ["9 0 9 0 0 1"]);
    let ranks = format!("SELECT count(), max(rank), max(followers) FROM rank WHERE run = {run}");
    assert_eq!(rig.read(&ranks).await, ["9 0 0"]);
}

// Property: while another run holds the lock, or the day job or a rebuild holds a table that a run reads, or one of them
// is not whole, a run changes nothing, and it is not due while a table is not whole; a cut that the tables do not hold
// yet has no run. Source of truth: docs/spec/statistics.md#rank, "The job".
#[tokio::test]
async fn no_run_on_a_held_table() {
    let rig = Rig::new().await;
    let cycle = cycle();
    lists(&rig, &cycle).await;
    day_done(&rig, D).await;
    let view = view(&[cycle[0].0.clone()]);
    let locks = READS.map(|table| format!("day:{table}"));
    for lock in locks.iter().map(String::as_str).chain(["rank"]) {
        let other = session(&rig).await;
        assert!(other.try_lock(lock).await.unwrap());
        assert_eq!(run_k(&rig, &view, D, ONE).await, None, "{lock}");
        other.unlock(lock).await.unwrap();
    }
    assert_eq!(run_k(&rig, &view, D + 1, ONE).await, None);
    for table in READS {
        rig.checkpoint(table, D - 1, "ok").await;
        let cut = due(&rig, &view).await;
        assert_eq!(cut, Some(D - 1), "the day that all of them hold: {table}");
        rig.checkpoint(table, D, "rebuilding").await;
        assert_eq!(due(&rig, &view).await, None, "{table}");
        assert_eq!(run_k(&rig, &view, D, ONE).await, None, "{table}");
        rig.checkpoint(table, D, "ok").await;
    }
    assert_eq!(rig.read("SELECT count() FROM rank_runs").await, ["0"]);
}

// Property: a key that follows very many keys, ten times what a slice holds, is ranked as any other: its follows share
// its score evenly. Source of truth: the closed form for one seed with n - 1 follows that follow nobody: the seed has
// 1 / 1.85, each other key 0.85 / 1.85 / (n - 1).
#[tokio::test]
async fn a_key_with_very_many_follows() {
    const FOLLOWS: u64 = 50_000;
    let rig = Rig::new().await;
    let seed = hex32(0x77, 1);
    lists(&rig, &[(seed.clone(), Vec::new())]).await;
    rig.ch(&format!(
        "INSERT INTO list_span SELECT 3, SHA256(toString(number)), unhex('{seed}'), {}, unhex('{}'), {NONE}, {D}, 1, {D}, 0 \
         FROM numbers({FOLLOWS})",
        T + 1,
        hex32(0x40, 0)
    ))
    .await;
    day_done(&rig, D).await;
    let ended = run_k(&rig, &view(&[seed]), D, 5_000).await;
    let Some(Outcome::Converged(run)) = ended else {
        panic!("{ended:?}");
    };
    let each = 0.85 / 1.85 / 50_000.0;
    let sql = format!(
        "SELECT count(), countIf(abs(score - {each}) < 1e-11), countIf(position = 1 AND abs(score - {}) < 1e-7), \
                uniqExact(position), min(position), max(position) FROM rank WHERE run = {run}",
        1.0 / 1.85
    );
    assert_eq!(rig.read(&sql).await, ["50001 50000 1 50001 1 50001"]);
}

/// What maintain reads of the ranking, one line for each failed table: its job, the table, what it waits for, its reason.
async fn standing(rig: &Rig) -> Vec<String> {
    let coordination = Coordination::connect(&rig.db.postgres_url()).await.unwrap();
    let standing = failed::standing(&coordination, after(D)).await.unwrap();
    let line = |f: &failed::Standing| {
        let waits_for = f.table.waits_for.as_deref().unwrap_or("-");
        format!(
            "{} {} {waits_for} {}: {}",
            f.job, f.table.table, f.table.tries, f.table.reason
        )
    };
    standing.iter().map(line).collect()
}

// Property: a run that fails is in the list of the failed tables when it ends, with its reason and its tries, and it stays
// due; it leaves with the run that is made. One that failed for other seeds leaves when the view has its run, for no try of
// it comes. While a table that a run reads is failed, the ranking waits for that table. Source of truth:
// docs/spec/statistics.md#failed; the constraint that no key meets, set here.
#[tokio::test]
async fn a_failed_run_is_said() {
    const REFUSED: &str = "ClickHouse refused a statement (VIOLATED_CONSTRAINT, code 469)";
    let rig = Rig::new().await;
    let cycle = cycle();
    lists(&rig, &cycle).await;
    day_done(&rig, D).await;
    let one = view(&[hex32(9, 9)]);
    let fails = async |view: &View| {
        let session = session(&rig).await;
        let run = graph::run(rig.job(), &session, view, D.try_into().unwrap(), ONE);
        let ran = rig.beside_collect(Box::pin(run)).await;
        assert!(ran.is_err(), "{ran:?}");
    };
    let refuse = "ALTER TABLE rank ADD CONSTRAINT none CHECK position = 0";
    let allow = "ALTER TABLE rank DROP CONSTRAINT none";
    rig.ch(refuse).await;
    for tries in 1..=2 {
        fails(&one).await;
        assert_eq!(
            standing(&rig).await,
            [format!("rank rank - {tries}: {REFUSED}")]
        );
        assert_eq!(due(&rig, &one).await, Some(D));
    }
    rig.ch(allow).await;
    run(&rig, &one, D).await;
    assert_eq!(standing(&rig).await, [""; 0]);

    rig.ch(refuse).await;
    fails(&view(std::slice::from_ref(&cycle[0].0))).await;
    rig.ch(allow).await;
    assert_eq!(standing(&rig).await.len(), 1);
    assert_eq!(due(&rig, &one).await, None);
    assert_eq!(standing(&rig).await, [""; 0]);

    let noted = r#"{"day": {"since_ms": 1, "tries": 1, "tried_ms": 1, "why": "time", "reason": "it took longer than it may", "waits_for": null}}"#;
    rig.pg(&format!(
        "INSERT INTO job (name, state, checkpoint) VALUES ('failed:author_kind', 'done', '{noted}')"
    ))
    .await;
    let waits = "statistics rank author_kind 1: it took longer than it may".to_owned();
    assert!(standing(&rig).await.contains(&waits));
}
