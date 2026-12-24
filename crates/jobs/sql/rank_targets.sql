-- The followed keys {p} to {q} of the graph at the cut {cut}, each with its place in byte order and its followers
-- (docs/spec/statistics.md#rank). The parts of the keys go in one after the other, so the places go on.
INSERT INTO rank_targets_slice
SELECT (SELECT count() FROM rank_targets) + row_number() OVER (ORDER BY target ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) - 1,
       target, followers
FROM (
  SELECT target, count() AS followers
  FROM named_at(kind = 3, cut = {cut:UInt16})
  WHERE target BETWEEN unhex({p:String}) AND unhex({q:String})
  GROUP BY target)
SETTINGS optimize_aggregation_in_order = 1
