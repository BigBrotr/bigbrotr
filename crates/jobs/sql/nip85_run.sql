-- What the kind 0 of a view says of the run {run} (docs/spec/nip85.md#kind-0).
SELECT as_of, seeds, seeds_hash, algorithm, nodes, listed, dangling, edges, floor,
       toUnixTimestamp64Milli(started) AS started_ms
FROM rank_runs FINAL
WHERE run = {run:UInt32} AND converged = 1
