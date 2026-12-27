-- The pairs of an event and a canonical relay with a sighting on the insert days {d1} to {d2}, one slice {a} to {b} of
-- created_at (docs/spec/statistics.md#day-job) with the ids {i} to {j}, every id but in a part of one second
-- (docs/spec/statistics.md#slice-cut). {every}: every pair up to {d2}, as a rebuild reads them; else only those of the
-- events with a sighting on the days. The author is that of the copy of the bodies, or of the ones known before. A
-- pseudo relay of an import makes no pair. Each time is taken on the first insert day that has such a row, so a row
-- that comes later changes no pair of an earlier day. {sightings} and {canon}: the table sightings and the loaded relay
-- map, or those of a repair (docs/spec/statistics.md#moved).
INSERT INTO day_pairs_slice
SELECT p.created_at, p.id, p.canon, p.kind, a.pubkey, p.mi, p.fs, p.fo, p.fl, p.fl_address, p.ll, p.la, p.readded
FROM (
  SELECT created_at, id, dictGetOrDefault({canon:String}, 'canonical', toUInt64(relay), relay) AS canon,
         any(kind) AS kind, min(ins) AS mi,
         argMin(first_seen, (ins, first_seen)) AS fs,
         argMinIfOrNull(first_seen, (ins, first_seen), src = 0) AS fo,
         argMinIfOrNull(first_seen, (ins, first_seen), method IN ('live', 'live_auth') AND src = 0) AS fl,
         argMinIf(relay, (ins, first_seen, relay), method IN ('live', 'live_auth') AND src = 0) AS fl_address,
         minIf(ins, method IN ('live', 'live_auth') AND src = 0) AS ll,
         minIf(ins, method IN ('live', 'req') AND src = 0) AS la,
         has({removed_sg:Array(UInt32)},
             multiIf(created_at < 1577836800, 0, created_at >= 2208988800, 1,
                     toYYYYMM(toDateTime(least(created_at, 4294967295))))) AS readded
  FROM {sightings:Identifier}
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins <= {d2:UInt16}
    AND ({every:Bool} OR (created_at, id) IN (
      SELECT created_at, id FROM {sightings:Identifier}
      WHERE ins BETWEEN {d1:UInt16} AND {d2:UInt16}
        AND created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})))
    AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
  GROUP BY created_at, id, canon
) AS p
LEFT JOIN (
  SELECT created_at, id, any(pubkey) AS pubkey
  FROM (
    SELECT created_at, id, pubkey FROM day_bodies
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    UNION ALL
    SELECT created_at, id, pubkey FROM day_known
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String}))
  GROUP BY created_at, id
) AS a ON a.created_at = p.created_at AND a.id = p.id
SETTINGS optimize_aggregation_in_order = 1
