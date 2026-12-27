-- The runs that a new one is compared with: the newest, and the newest that converged and has its keys
-- (docs/spec/statistics.md#rank). The runs with keys are known by GROUP BY from the parts alone: DISTINCT reads every key.
WITH (SELECT max(run) FROM rank
      WHERE run IN (SELECT run FROM rank_runs FINAL WHERE converged = 1)) AS in_force
SELECT run, as_of, seeds_hash, algorithm, passes, converged, service_key,
  run IN (SELECT run FROM rank GROUP BY run) AS kept
FROM rank_runs FINAL
WHERE run = (SELECT max(run) FROM rank_runs) OR run = in_force
ORDER BY run DESC
