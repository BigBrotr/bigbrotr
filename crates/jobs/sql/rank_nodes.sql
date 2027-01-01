-- The nodes {p} to {q} of the graph at the cut {cut}: the keys of a follow and the seeds, each with its number in byte
-- order, its two degrees and its list at the cut (docs/spec/statistics.md#rank). The parts of the keys go in one after the
-- other, so the numbers go on.
INSERT INTO rank_nodes_slice
SELECT (SELECT count() FROM rank_nodes) + row_number() OVER (ORDER BY pubkey ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) - 1,
       pubkey, followers, place, follows, listed, list_at
FROM (
  SELECT pubkey, sum(i) AS followers, max(at) AS place, sum(o) AS follows, max(known) AS listed, max(valid_from) AS list_at
  FROM (
    SELECT target AS pubkey, followers AS i, place AS at, 0 AS o, 0 AS known, toUInt64(0) AS valid_from, 0 AS seed
    FROM rank_targets WHERE target BETWEEN unhex({p:String}) AND unhex({q:String})
    UNION ALL
    SELECT author, 0, 0, count(), 0, 0, 0
    FROM rank_follows WHERE author BETWEEN unhex({p:String}) AND unhex({q:String}) GROUP BY author
    UNION ALL
    SELECT author, 0, 0, 0, 1, w.valid_from, 0
    FROM lists_at(kind = 3, cut = {cut:UInt16}) AS w WHERE author BETWEEN unhex({p:String}) AND unhex({q:String}) AND w.known = 1
    UNION ALL
    SELECT pubkey, 0, 0, 0, 0, 0, 1 FROM rank_seeds WHERE pubkey BETWEEN unhex({p:String}) AND unhex({q:String}))
  GROUP BY pubkey
  HAVING followers + follows + max(seed) > 0)
SETTINGS optimize_aggregation_in_order = 1
