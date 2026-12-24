-- The runs with rows in {tbl} that are not one of the two newest converged runs (docs/spec/statistics.md#rank).
SELECT DISTINCT toUInt32(partition) FROM system.parts
WHERE active AND database = currentDatabase() AND table = {tbl:String}
  AND toUInt32(partition) NOT IN (SELECT run FROM rank_runs FINAL WHERE converged = 1 ORDER BY run DESC LIMIT 2)
ORDER BY 1
