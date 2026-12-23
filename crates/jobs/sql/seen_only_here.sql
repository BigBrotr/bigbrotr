-- The events seen on one canonical relay only, per relay and per whether the author declared it as a write relay at
-- created_at, for one slice {a} to {b} of the month {m} with the ids {i} to {j}
-- (docs/spec/statistics.md#seen-only-here). A relay serves an event of the kinds {restricted} only to a party, so they
-- are left out. The version of a list that held at created_at is the last one before it: the spans of an author touch.
-- An author with no such version, or one that is stored with no tags, declared nothing that is known.
INSERT INTO seen_only_here_slice
SELECT one.r AS relay, {m:UInt32},
       multiIf(list.known = 0, 'unknown', has(list.relays, one.r), 'yes', 'no') AS declared, count(), {d:UInt16}
FROM (
  SELECT created_at, id, any(dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canon) AS r
  FROM sightings
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins <= {d:UInt16}
    AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
  GROUP BY created_at, id
  HAVING uniqExact(canon) = 1 AND NOT has({restricted:Array(UInt16)}, any(kind))
) AS one
INNER JOIN (
  SELECT DISTINCT created_at, id, pubkey FROM events
  WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
    AND ins <= {d:UInt16}
) AS e ON e.created_at = one.created_at AND e.id = one.id
ASOF LEFT JOIN (
  SELECT w.pubkey AS pubkey, w.t_from AS t_from, max(w.tags_known) AS known,
         groupUniqArrayIf(dictGetOrDefault('canon', 'canonical', toUInt64(r.id), r.id), r.id != 0) AS relays
  FROM write_relay_span AS w FINAL LEFT JOIN relays AS r ON r.url = w.url
  WHERE w.t_from < w.t_to AND w.marker != 'read' AND w.pubkey IN (
    SELECT pubkey FROM events
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND ins <= {d:UInt16})
  GROUP BY w.pubkey, w.t_from
) AS list ON list.pubkey = e.pubkey AND list.t_from <= e.created_at
GROUP BY relay, declared
SETTINGS optimize_aggregation_in_order = 1
