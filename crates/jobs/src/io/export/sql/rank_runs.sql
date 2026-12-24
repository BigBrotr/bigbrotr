-- The runs of the ranking at the cuts up to that of the folder: the columns of `bb.rank_runs` (docs/spec/data.md#views).
-- A run after `{run}` is of a time after the plan of this export.
SELECT
  r.run AS k1,
  300 + 72 * length(r.seeds) AS weight,
  toUInt16(0) AS src,
  toUInt64(0) AS created_at,
  r.run AS run,
  toDate(r.as_of) AS as_of,
  r.started AS started,
  r.ended AS ended,
  arrayMap(s -> lower(hex(s)), r.seeds) AS seeds,
  lower(hex(r.seeds_hash)) AS seeds_hash,
  r.algorithm AS algorithm,
  r.nodes AS nodes,
  r.listed AS listed,
  r.dangling AS dangling,
  r.edges AS edges,
  r.aged_lists AS aged_lists,
  r.passes AS passes,
  r.l1 AS l1,
  toBool(r.converged) AS converged,
  r.floor AS floor,
  r.max_score AS max_score,
  nullIf(lower(hex(r.service_key)), repeat('0', 64)) AS service_key
FROM rank_runs AS r FINAL
WHERE r.as_of <= {as_of:UInt16} AND r.run <= {last_run:UInt32}
