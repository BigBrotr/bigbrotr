"""The reference of crates/core/tests/rank.rs: algorithm 1 of docs/spec/statistics.md#rank written apart, from the
text of the section, in plain Python (the standard library only). It prints the values that the tests hold:

    python3 crates/core/tests/data/rank_reference.py

A Python float is an IEEE 754 double and Python never fuses or reorders an operation, so equal bytes here and in
`core::rank` say that both add the same numbers in the order of the section.
"""

import hashlib
import struct

MASK = 2**64 - 1
ALPHA = 0.85
CHUNK = 65536
SOURCE = bytes.fromhex("3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d")


def splitmix(state):
    """The outputs of SplitMix64 from `state` (step 2 of the walks)."""
    while True:
        state = (state + 0x9E3779B97F4A7C15) & MASK
        z = state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & MASK
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & MASK
        yield z ^ (z >> 31)


def random_edges(seed, nodes, draws):
    """`draws` pairs (source, target), each number the next output modulo `nodes`; a pair drawn twice is one edge."""
    out = splitmix(seed)
    return {(next(out) % nodes, next(out) % nodes) for _ in range(draws)}


def power(nodes, edges, seeds, below=1e-8, most=256):
    """The scores, the passes and the last L1 change; sums per chunk of 65,536 nodes, added in chunk order."""
    sources = [[] for _ in range(nodes)]
    degree = [0] * nodes
    for source, target in sorted(edges):
        sources[target].append(source)
        degree[source] += 1
    before = [0.0] * nodes
    for seed in seeds:
        before[seed] = 1.0 / len(seeds)
    dangling = 0.0
    for first in range(0, nodes, CHUNK):
        lost = 0.0
        for node in range(first, min(first + CHUNK, nodes)):
            if degree[node] == 0:
                lost += before[node]
        dangling += lost
    for passes in range(1, most + 1):
        restart = ((1.0 - ALPHA) + ALPHA * dangling) / len(seeds)
        after = []
        for target in range(nodes):
            mass = 0.0
            for source in sources[target]:
                mass += before[source] / degree[source]
            after.append(ALPHA * mass)
        for seed in seeds:
            after[seed] += restart
        change = dangling = 0.0
        for first in range(0, nodes, CHUNK):
            part = lost = 0.0
            for node in range(first, min(first + CHUNK, nodes)):
                part += abs(after[node] - before[node])
                if degree[node] == 0:
                    lost += after[node]
            change += part
            dangling += lost
        before = after
        if change < below:
            return before, passes, change
    raise SystemExit("not converged")


def walks(nodes, edges, source, key, run, number):
    """The visits of each node by `number` walks from `source` (steps 1 to 5)."""
    targets = [[] for _ in range(nodes)]
    for a, b in sorted(edges):
        targets[a].append(b)
    digest = hashlib.sha256(b"bigbrotr/rank-walk/1" + key + run.to_bytes(4, "big")).digest()
    starts = splitmix(int.from_bytes(digest[:8], "little"))
    visits = [0] * nodes
    for _ in range(number):
        draws = splitmix(next(starts))
        node = source
        steps = 0
        while True:
            visits[node] += 1
            steps += 1
            if steps == 1000 or next(draws) < (15 * 2**64) // 100:
                break
            out = targets[node]
            node = out[next(draws) * len(out) >> 64] if out else source
    return visits


def main():
    nodes = 520_000
    scores, passes, change = power(nodes, random_edges(1, nodes, 1_000_000), [7, 70_000, 519_999])
    print("threads_same_bytes: passes", passes, "l1 bits", struct.pack(">d", change).hex())
    print("  sha256 of the scores", hashlib.sha256(struct.pack(f"<{nodes}d", *scores)).hexdigest())

    seeds_only = [n for n in range(1, 41) if max(power(n, [], list(range(n)))[0]) > 1.0 / n]
    print("uniform_scores_are_not_above: a step above 1/n with", seeds_only, "nodes")

    small = random_edges(3, 12, 24)
    print("walks_equal_reference:", walks(12, small, 8, SOURCE, 412, 1_000))

    nodes = 30_000
    counts = walks(nodes, random_edges(2, nodes, 100_000), 11, SOURCE, 412, 200_000)
    print("walks_threads_same_counts: visits", sum(counts))
    print("  sha256 of the counts", hashlib.sha256(struct.pack(f"<{nodes}Q", *counts)).hexdigest())


if __name__ == "__main__":
    main()
