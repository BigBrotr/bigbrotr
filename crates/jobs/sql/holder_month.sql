-- The events of one slice {a} to {b} of the month {m} with the ids {i} to {j}, each counted once per dim by the set of
-- canonical relays that were seen holding it (docs/spec/statistics.md#holder-month): cover, by the holder with the best
-- place; no_other_host and no_other_network, by the one host or network of every holder. The kinds {restricted} are left
-- out, as in seen_only_here. g: the relays of the rank rows of the run, the place of each, its host, and the number and
-- the name of its network. Every state has a fixed size, so the memory does not follow the relays of an event.
INSERT INTO holder_month_slice
WITH (
  SELECT (groupArray(ranked.relay), groupArray(ranked.position), groupArray(r.host),
          groupArray(toUInt8(r.network)), groupArray(toString(r.network)))
  FROM (
    SELECT toUInt32(key) AS relay, position FROM holder_month_next WHERE month = {m:Date} AND dim = 'rank'
  ) AS ranked
  INNER JOIN (SELECT id, host, network FROM relays FINAL) AS r ON r.id = ranked.relay
) AS g
SELECT {m:Date}, cell.1 AS dim, cell.2 AS key, cell.3 AS position,
       count(), countIf(kind = 1), countIf(holders = 1), {d:UInt16}
FROM (
  SELECT any(kind) AS kind, count() AS holders,
         [('cover', toString(argMin(canon, place)), min(place)),
          ('no_other_host', if(min(host) = max(host), toString(min(host)), ''), 0),
          ('no_other_network', if(min(network) = max(network), transform(min(network), g.4, g.5, ''), ''), 0)] AS cells
  FROM (
    SELECT created_at, id, dictGetOrDefault('canon', 'canonical', toUInt64(relay), relay) AS canon, any(kind) AS kind,
           transform(canon, g.1, g.2, toUInt32(4294967295)) AS place,
           transform(canon, g.1, g.3, toUInt32(0)) AS host,
           transform(canon, g.1, g.4, toUInt8(0)) AS network
    FROM sightings
    WHERE created_at BETWEEN {a:UInt64} AND {b:UInt64} AND id BETWEEN unhex({i:String}) AND unhex({j:String})
      AND ins <= {d:UInt16}
      AND relay NOT IN (SELECT id FROM relays WHERE network = 'import')
    GROUP BY created_at, id, canon)
  GROUP BY created_at, id
  HAVING NOT has({restricted:Array(UInt16)}, kind))
ARRAY JOIN cells AS cell
WHERE cell.2 != ''
GROUP BY dim, key, position
SETTINGS optimize_aggregation_in_order = 1
