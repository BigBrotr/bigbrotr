-- The followed keys {p} to {q} of the graph at the cut {cut}, each with its place in byte order and its followers
-- (docs/spec/statistics.md#rank). The parts of the keys go in one after the other, so the places go on. A one-time key at
-- the cut, every event of which up to that day is of one_time_kinds, is no node: a follow that names it gives no edge.
-- Only a followed key is asked for: each gift wrap has
-- a new one-time key, and nobody follows most of them.
INSERT INTO rank_targets_slice
SELECT (SELECT count() FROM rank_targets) + row_number() OVER (ORDER BY target ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) - 1,
       target, followers
FROM (
  SELECT target, count() AS followers
  FROM named_at(kind = 3, cut = {cut:UInt16})
  WHERE target BETWEEN unhex({p:String}) AND unhex({q:String})
    AND target NOT IN (
      SELECT pubkey FROM author_kind
      WHERE pubkey BETWEEN unhex({p:String}) AND unhex({q:String}) AND first_insert_day <= {cut:UInt16}
        AND pubkey IN (SELECT target FROM list_span WHERE kind = 3 AND target BETWEEN unhex({p:String}) AND unhex({q:String}))
      GROUP BY pubkey HAVING countIf(kind NOT IN one_time_kinds) = 0)
  GROUP BY target)
SETTINGS optimize_aggregation_in_order = 1
