-- The runs that a new one is compared with: the newest, and the newest that converged (docs/spec/statistics.md#rank).
SELECT run, as_of, seeds_hash, algorithm, passes, converged, service_key
FROM rank_runs FINAL
WHERE run = (SELECT max(run) FROM rank_runs) OR run = (SELECT max(run) FROM rank_runs FINAL WHERE converged = 1)
ORDER BY run DESC
