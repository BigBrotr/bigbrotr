-- The metrics of the current lists (docs/spec/statistics.md#author-dist), from the groups of author_dist_groups in the
-- order of their table, so the memory holds one group at a time. The buckets are those of `events`, and 0: none. A pair
-- of keys is mutual when it has two follows, and each of them counts.
INSERT INTO author_dist_next
WITH n -> toUInt32(if(n = 0, 0, floor(log2(greatest(n, 1))) + 1)) AS bucket
SELECT m.1 AS metric, m.2 AS b, sum(m.3), {d:UInt16}
FROM (
  SELECT multiIf(kind = 0, [('mutual', toUInt32(names = 2), names)],
                 kind = 3, [('followers', bucket(named), 1), ('follows', bucket(names), 1)],
                 [('muted_by', bucket(named), 1)]) AS ms
  FROM (SELECT kind, key, sum(named) AS named, sum(names) AS names FROM author_dist_part GROUP BY kind, key))
ARRAY JOIN ms AS m
GROUP BY metric, b
SETTINGS optimize_aggregation_in_order = 1
