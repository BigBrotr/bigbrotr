-- The pairs of an event and a canonical relay with a sighting on the insert days {d1} to {d2}, one slice {a} to {b} of
-- created_at (docs/spec/statistics.md#day-job) with the ids {i} to {j}, every id but in a part of one second
-- (docs/spec/statistics.md#slice-cut). {every}: every pair up to {d2}, as a rebuild reads them; else only those of the
-- events with a sighting on the days. The author is that of day_bodies. A pseudo relay of an import makes no pair. Each
-- time is taken on the first insert day that has such a row, so a row that comes later changes no pair of an earlier day.
-- Both sides come in the order of their keys, so the statement holds no table of them (docs/spec/statistics.md#streams).
-- {sightings} and {canon}: the table sightings and the loaded relay map, or those of a repair
-- (docs/spec/statistics.md#moved).
INSERT INTO day_pairs_slice
WITH
  -- the insert day and the time of a sighting as one number, whose lowest is the earliest time of the first day: the time
  -- in milliseconds, with 2^47 more, so that one before 1970 has its place too
  bitShiftLeft(toUInt64(ins), 48) + toUInt64(toUnixTimestamp64Milli(first_seen) + 140737488355328) AS seen,
  x -> toUInt16(bitShiftRight(x, 48)) AS day_of,
  x -> fromUnixTimestamp64Milli(toInt64(bitAnd(x, 281474976710655)) - 140737488355328, 'UTC') AS time_of,
  -- of two addresses with one time the lowest id
  bitShiftLeft(toUInt128(seen), 32) + relay AS seen_at,
  -- 0: no sighting of the slice is older than the days, and every pair is one of theirs
  (SELECT count() FROM (
     SELECT 1 FROM {sightings:Identifier}
     WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
       AND ins < {d1:UInt16} LIMIT 1)) AS older
SELECT p.created_at, p.id, p.canon, p.kind, a.pubkey, day_of(p.first), time_of(p.first),
       if(p.first_own = 0, NULL, time_of(p.first_own)), if(p.first_live = 0, NULL, time_of(p.first_live)),
       toUInt32(bitAnd(p.live, 4294967295)), day_of(p.first_live), p.la,
       has({removed_sg:Array(UInt32)},
           multiIf(p.created_at < 1577836800, 0, p.created_at >= 2208988800, 1,
                   toYYYYMM(toDateTime(least(p.created_at, 4294967295))))) AS readded
FROM (
  SELECT created_at, id, dictGetOrDefault({canon:String}, 'canonical', toUInt64(relay), relay) AS canon,
         any(kind) AS kind, min(seen) AS first, minIf(seen, src = 0) AS first_own,
         minIf(seen_at, method IN ('live', 'live_auth') AND src = 0) AS live,
         toUInt64(bitShiftRight(live, 32)) AS first_live,
         minIf(ins, method IN ('live', 'req') AND src = 0) AS la
  FROM {sightings:Identifier}
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins <= {d2:UInt16}
    -- 8 bytes of an id, as in day_known.sql: a pair more has no row on the days. The hours let the engine open only the
    -- granules that the days touch
    AND ({every:Bool} OR older = 0 OR (
      intDiv(created_at, 3600) IN (
        SELECT intDiv(created_at, 3600) FROM {sightings:Identifier}
        WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16}
          AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
      AND reinterpretAsUInt64(id) IN (
        SELECT reinterpretAsUInt64(id) FROM {sightings:Identifier}
        WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16}
          AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))))
    AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
  GROUP BY created_at, id, canon
) AS p
LEFT ANY JOIN (
  SELECT created_at, id, pubkey FROM day_bodies
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
) AS a ON a.created_at = p.created_at AND a.id = p.id
-- the engine sorts the pairs for the join, because it does not know that they come in order: it writes them to disk in
-- small parts. A read in order holds a block of each part of the table, and a fill can meet very many: so the blocks are
-- small too
SETTINGS optimize_aggregation_in_order = 1, join_algorithm = 'full_sorting_merge', max_block_size = 1024,
         max_bytes_before_external_sort = 64000000, aggregation_in_order_max_block_bytes = 100000
