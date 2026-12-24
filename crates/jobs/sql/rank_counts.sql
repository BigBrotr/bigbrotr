-- What rank_runs says of the graph at the cut {cut}, from rank_nodes, and the follows by both of their ends, which must
-- be equal (docs/spec/statistics.md#rank).
SELECT count() AS nodes, countIf(n.listed = 1) AS listed, countIf(n.follows = 0) AS dangling, sum(n.followers) AS edges,
       sum(n.follows) AS followed,
       countIf(n.listed = 1 AND n.list_at < (toUInt64({cut:UInt16}) + 1 - 365) * 86400) AS aged_lists
FROM rank_nodes AS n
