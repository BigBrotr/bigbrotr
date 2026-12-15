//! The order of the seed list (docs/spec/census.md#seeds, "Order"): a pure function over what build read.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// One relay that passes every criterion. Authors are numbers: the same number is the same key in both lists.
pub struct Relay {
    pub url: String,
    pub host: u32,
    /// Distinct events of the window that the relay served.
    pub events: u64,
    /// Authors that declare the relay as a write relay in the window.
    pub declarers: Vec<u32>,
    /// Authors with no stored kind 10002 whose kind 0 the relay served in the window.
    pub kind0: Vec<u32>,
}

/// The list order, as indices into `relays`. First the greedy cover of declaring authors; when no relay adds a
/// declaring author, the greedy cover of kind 0 authors; a tie goes to more distinct events, then to the smaller URL
/// (so that one input gives one list). A relay whose host is already on the list is left out: one URL per host.
/// Every relay of a host that is not yet on the list comes on it: one that adds no author takes its place by the
/// tie rule, at the end.
///
/// Lazy greedy: a gain only falls as authors get covered, so a relay whose gain, computed again, is still the
/// largest key of the heap is the relay that a full scan would choose.
pub fn order(relays: &[Relay]) -> Vec<usize> {
    let mut by_url: Vec<usize> = (0..relays.len()).collect();
    by_url.sort_by(|&a, &b| relays[a].url.cmp(&relays[b].url));
    let mut url_rank = vec![0; relays.len()];
    for (rank, &i) in by_url.iter().enumerate() {
        url_rank[i] = rank;
    }
    let authors = relays
        .iter()
        .flat_map(|r| r.declarers.iter().chain(&r.kind0))
        .max()
        .map_or(0, |&m| m as usize + 1);

    // An author counts once per relay, however often the read named the pair.
    let sets: Vec<[Vec<u32>; 2]> = relays
        .iter()
        .map(|r| {
            [&r.declarers, &r.kind0].map(|s| {
                let mut s = s.clone();
                s.sort_unstable();
                s.dedup();
                s
            })
        })
        .collect();
    let mut list = Vec::new();
    let mut hosts = std::collections::HashSet::new();
    let mut rest: Vec<usize> = (0..relays.len()).collect();
    for phase in [Phase::Declared, Phase::Kind0] {
        let set = |i: usize| &sets[i][phase as usize];
        let mut covered = vec![false; authors];
        let gain =
            |i: usize, covered: &[bool]| set(i).iter().filter(|&&a| !covered[a as usize]).count();
        let mut heap: BinaryHeap<(usize, u64, Reverse<usize>, usize)> = rest
            .iter()
            .map(|&i| (gain(i, &covered), relays[i].events, Reverse(url_rank[i]), i))
            .collect();
        rest.clear();
        while let Some((stored, events, url, i)) = heap.pop() {
            if hosts.contains(&relays[i].host) {
                continue;
            }
            let now = gain(i, &covered);
            if now != stored {
                heap.push((now, events, url, i));
                continue;
            }
            if now == 0 && phase == Phase::Declared {
                // No relay adds a declaring author: the kind 0 cover orders the rest.
                rest.push(i);
                rest.extend(heap.drain().map(|e| e.3));
                break;
            }
            for &a in set(i) {
                covered[a as usize] = true;
            }
            hosts.insert(relays[i].host);
            list.push(i);
        }
    }
    list
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Declared = 0,
    Kind0 = 1,
}

/// The two numbers of each URL line N: the share of the distinct events of the window that lines 1 to N served, and
/// the mean number of those N relays that served each of those events. `first[k]`: the events whose first listed
/// relay is line k + 1; `events[k]`: the distinct events of line k + 1; `total`: the distinct events of the window
/// over the whole registry.
pub fn lines(first: &[u64], events: &[u64], total: u64) -> Vec<(f64, f64)> {
    let (mut covered, mut copies) = (0u64, 0u64);
    first
        .iter()
        .zip(events)
        .map(|(&f, &e)| {
            covered += f;
            copies += e;
            let share = if total == 0 {
                0.0
            } else {
                covered as f64 / total as f64
            };
            let mean = if covered == 0 {
                0.0
            } else {
                copies as f64 / covered as f64
            };
            (share, mean)
        })
        .collect()
}

/// The self-test: `order` against a full scan written apart, on random inputs with shared hosts, shared authors and
/// ties.
pub fn self_test() -> Result<(), String> {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    for case in 0..500 {
        let n = 1 + next(12) as usize;
        let relays: Vec<Relay> = (0..n)
            .map(|i| Relay {
                url: format!("wss://r{:02}.example", next(40)) + &format!("/{i}"),
                host: next(6) as u32,
                events: next(4),
                declarers: (0..next(5)).map(|_| next(8) as u32).collect(),
                kind0: (0..next(4)).map(|_| 8 + next(6) as u32).collect(),
            })
            .collect();
        let got = order(&relays);
        let want = full_scan(&relays);
        if got != want {
            return Err(format!(
                "greedy self-test case {case}: lazy {got:?}, full scan {want:?}"
            ));
        }
    }
    let l = lines(&[6, 2, 0], &[6, 5, 1], 10);
    let close = |a: f64, b: f64| (a - b).abs() < 1e-12;
    if !(close(l[0].0, 0.6)
        && close(l[0].1, 1.0)
        && close(l[1].0, 0.8)
        && close(l[1].1, 11.0 / 8.0)
        && close(l[2].0, 0.8)
        && close(l[2].1, 1.5))
    {
        return Err(format!("greedy self-test: lines {l:?}"));
    }
    Ok(())
}

/// The same order by a full scan of every relay at every step: the reference of the self-test.
fn full_scan(relays: &[Relay]) -> Vec<usize> {
    let mut list: Vec<usize> = Vec::new();
    let mut covered_d = std::collections::HashSet::new();
    let mut covered_k = std::collections::HashSet::new();
    let mut declared_phase = true;
    loop {
        let free: Vec<usize> = (0..relays.len())
            .filter(|&i| !list.iter().any(|&j| relays[j].host == relays[i].host))
            .collect();
        if free.is_empty() {
            return list;
        }
        let key = |i: usize, d: bool| {
            let g = if d {
                relays[i]
                    .declarers
                    .iter()
                    .filter(|a| !covered_d.contains(*a))
                    .collect::<std::collections::HashSet<_>>()
                    .len()
            } else {
                relays[i]
                    .kind0
                    .iter()
                    .filter(|a| !covered_k.contains(*a))
                    .collect::<std::collections::HashSet<_>>()
                    .len()
            };
            (g, relays[i].events, Reverse(relays[i].url.clone()))
        };
        if declared_phase && free.iter().all(|&i| key(i, true).0 == 0) {
            declared_phase = false;
        }
        let best = free
            .iter()
            .copied()
            .max_by_key(|&i| key(i, declared_phase))
            .unwrap_or(0);
        if declared_phase {
            covered_d.extend(relays[best].declarers.iter().copied());
        } else {
            covered_k.extend(relays[best].kind0.iter().copied());
        }
        list.push(best);
    }
}
